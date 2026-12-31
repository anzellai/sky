//go:build sky_passkey && !js

package rt

// auth_passkey.go — Std.Auth.Passkey: WebAuthn passkeys (#411).
//
// The ceremonies are github.com/go-webauthn/webauthn (BSD-3-Clause): it
// builds the options, and it checks the client data (type, challenge,
// origin), the authenticator data (RP id hash, flags, sign count) and the
// signature. This file keeps the state between the two halves of a ceremony
// and the credentials, in the app's database:
//
//   - sky_auth_passkey_users: one random 32-byte user handle per user (the
//     WebAuthn user id; the app's own id never reaches the authenticator);
//   - sky_auth_passkeys: one row per credential (the library's Credential as
//     JSON), keyed by the credential id;
//   - sky_auth_webauthn_challenges: a begun ceremony, keyed by a random id,
//     used once (a finish deletes the row first and goes on only when it
//     deleted it), expiring after 5 minutes.
//
// A finish that fails counts against the user (5 per 15 minutes, shared
// with the TOTP limit), and every registration, sign-in and removal writes
// a Std.Audit event (auth.passkey.*). A credential whose sign count goes
// backwards (a cloned authenticator) is refused.
//
// Built only with the `sky_passkey` tag, which the build sets when the
// program calls a Passkey kernel (project/src/i18n.rs, FEATURE_TAGS): a
// program that does not use passkeys links no WebAuthn code.
//
// The browser half is a same-origin script, /_sky/passkey.js (passkey_client.go),
// that registers the widget island "sky-passkey". It runs under the strict
// Content-Security-Policy: no inline script, no eval.

import (
	"bytes"
	"crypto/rand"
	"database/sql"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/go-webauthn/webauthn/protocol"
	"github.com/go-webauthn/webauthn/webauthn"
)

const (
	passkeyChallengeTTL = 5 * time.Minute
	passkeyMaxBody      = 64 << 10
	passkeyMaxName      = 120
)

func ensurePasskeyTables(d *SkyDb) error {
	if err := authEnsureSchema(d); err != nil {
		return err
	}
	return runDDLOnce(d.conn, "sky_auth_passkeys", func() error {
		for _, q := range []string{
			`CREATE TABLE IF NOT EXISTS sky_auth_passkey_users (
				user_id TEXT PRIMARY KEY,
				handle TEXT NOT NULL UNIQUE
			)`,
			`CREATE TABLE IF NOT EXISTS sky_auth_passkeys (
				credential_id TEXT PRIMARY KEY,
				user_id TEXT NOT NULL,
				name TEXT NOT NULL,
				data TEXT NOT NULL,
				created_at BIGINT NOT NULL,
				last_used_at BIGINT NOT NULL
			)`,
			`CREATE INDEX IF NOT EXISTS sky_auth_passkeys_user ON sky_auth_passkeys (user_id)`,
			`CREATE TABLE IF NOT EXISTS sky_auth_webauthn_challenges (
				id TEXT PRIMARY KEY,
				user_id TEXT NOT NULL,
				kind TEXT NOT NULL,
				data TEXT NOT NULL,
				expires_at BIGINT NOT NULL
			)`,
		} {
			if _, err := d.conn.Exec(q); err != nil {
				return err
			}
		}
		return nil
	})
}

// passkeyUser is the go-webauthn view of one user.
type passkeyUser struct {
	uid    string
	handle []byte
	name   string
	creds  []webauthn.Credential
}

func (u *passkeyUser) WebAuthnID() []byte                         { return u.handle }
func (u *passkeyUser) WebAuthnName() string                       { return u.name }
func (u *passkeyUser) WebAuthnDisplayName() string                { return u.name }
func (u *passkeyUser) WebAuthnCredentials() []webauthn.Credential { return u.creds }

var b64u = base64.RawURLEncoding

// passkeyRP builds the relying party from the Sky RelyingParty fields.
func passkeyRP(idArg, nameArg, originsArg any) (*webauthn.WebAuthn, any) {
	var origins []string
	for _, o := range AsList(originsArg) {
		origins = append(origins, AsString(o))
	}
	wa, err := webauthn.New(&webauthn.Config{
		RPID:          AsString(idArg),
		RPDisplayName: AsString(nameArg),
		RPOrigins:     origins,
	})
	if err != nil {
		return nil, ErrInvalidInput("Passkey.relyingParty: " + err.Error())
	}
	return wa, nil
}

// passkeyHandle returns the user's WebAuthn handle, making one when create.
func passkeyHandle(d *SkyDb, uid string, create bool) ([]byte, error) {
	var h string
	err := d.conn.QueryRow(fmt.Sprintf("SELECT handle FROM sky_auth_passkey_users WHERE user_id = %s", d.placeholder(1)), uid).Scan(&h)
	if err == nil {
		return b64u.DecodeString(h)
	}
	if !errors.Is(err, sql.ErrNoRows) || !create {
		return nil, err
	}
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		return nil, err
	}
	if _, err := d.conn.Exec(fmt.Sprintf("INSERT INTO sky_auth_passkey_users (user_id, handle) VALUES (%s, %s)", d.placeholder(1), d.placeholder(2)),
		uid, b64u.EncodeToString(raw)); err != nil {
		// Another request made it first: read that one.
		var again string
		if e := d.conn.QueryRow(fmt.Sprintf("SELECT handle FROM sky_auth_passkey_users WHERE user_id = %s", d.placeholder(1)), uid).Scan(&again); e == nil {
			return b64u.DecodeString(again)
		}
		return nil, err
	}
	return raw, nil
}

// passkeyLoad reads a user's credentials.
func passkeyLoad(d *SkyDb, uid, name string, create bool) (*passkeyUser, error) {
	handle, err := passkeyHandle(d, uid, create)
	if err != nil {
		return nil, err
	}
	rows, err := d.conn.Query(fmt.Sprintf("SELECT data FROM sky_auth_passkeys WHERE user_id = %s ORDER BY created_at", d.placeholder(1)), uid)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	u := &passkeyUser{uid: uid, handle: handle, name: name}
	for rows.Next() {
		var data string
		if err := rows.Scan(&data); err != nil {
			return nil, err
		}
		var c webauthn.Credential
		if err := json.Unmarshal([]byte(data), &c); err != nil {
			return nil, err
		}
		u.creds = append(u.creds, c)
	}
	return u, rows.Err()
}

// passkeyStoreChallenge keeps a begun ceremony and returns its id.
func passkeyStoreChallenge(d *SkyDb, uid, kind string, s *webauthn.SessionData) (string, error) {
	raw := make([]byte, 24)
	if _, err := rand.Read(raw); err != nil {
		return "", err
	}
	id := b64u.EncodeToString(raw)
	data, err := json.Marshal(s)
	if err != nil {
		return "", err
	}
	now := totpNow()
	// Expired ceremonies are removed as new ones begin. A failed sweep does
	// not stop this ceremony (an expired row is refused when taken), but it
	// is logged: a table that never sweeps grows without bound.
	if _, err := d.conn.Exec(fmt.Sprintf("DELETE FROM sky_auth_webauthn_challenges WHERE expires_at < %s", d.placeholder(1)), now.Unix()); err != nil {
		logStructured("warn", "auth.passkey-challenge-sweep-failed", "error", err.Error())
	}
	_, err = d.conn.Exec(fmt.Sprintf("INSERT INTO sky_auth_webauthn_challenges (id, user_id, kind, data, expires_at) VALUES (%s, %s, %s, %s, %s)", // #nosec G201 -- dialect placeholders only
		d.placeholder(1), d.placeholder(2), d.placeholder(3), d.placeholder(4), d.placeholder(5)),
		id, uid, kind, string(data), now.Add(passkeyChallengeTTL).Unix())
	return id, err
}

// passkeyTakeChallenge reads a ceremony and deletes it, once. A second take
// of the same id, an expired one and one of another kind fail.
func passkeyTakeChallenge(d *SkyDb, id, kind string) (string, *webauthn.SessionData, error) {
	var uid, k, data string
	var exp int64
	err := d.conn.QueryRow(fmt.Sprintf("SELECT user_id, kind, data, expires_at FROM sky_auth_webauthn_challenges WHERE id = %s", d.placeholder(1)), id).
		Scan(&uid, &k, &data, &exp)
	if err != nil {
		return "", nil, errors.New("no such ceremony (it was used, or it expired)")
	}
	res, err := d.conn.Exec(fmt.Sprintf("DELETE FROM sky_auth_webauthn_challenges WHERE id = %s", d.placeholder(1)), id)
	if err != nil {
		return "", nil, err
	}
	if n, _ := res.RowsAffected(); n != 1 {
		return "", nil, errors.New("the ceremony was already used")
	}
	if k != kind || totpNow().Unix() > exp {
		return "", nil, errors.New("the ceremony expired, or it is of another kind")
	}
	var s webauthn.SessionData
	if err := json.Unmarshal([]byte(data), &s); err != nil {
		return "", nil, err
	}
	return uid, &s, nil
}

func passkeyDb(op string, dbArg any) (*SkyDb, any) {
	d, ok := dbArg.(*SkyDb)
	if !ok || d == nil {
		return nil, ErrInvalidInput("Passkey." + op + ": not a Db")
	}
	if err := ensurePasskeyTables(d); err != nil {
		return nil, ErrFfi("Passkey." + op + ": " + err.Error())
	}
	return d, nil
}

func passkeyDenied(why string) any {
	return Err[any, any](ErrPermissionDenied("Passkey: " + why))
}

// ── Kernels ──────────────────────────────────────────────────────────

// Passkey_beginRegistration : Db -> String -> String -> List String -> String -> String -> Task Error ( String, String )
// (db, rp id, rp name, origins, user id, user name) → (ceremony id, options JSON).
func Passkey_beginRegistration(dbArg, rpID, rpName, origins, uidArg, nameArg any) any {
	spaForgeKernel("Passkey_beginRegistration")
	return func() any {
		d, e := passkeyDb("beginRegistration", dbArg)
		if e != nil {
			return Err[any, any](e)
		}
		wa, e := passkeyRP(rpID, rpName, origins)
		if e != nil {
			return Err[any, any](e)
		}
		uid := canonicalSub(uidArg)
		name := AsString(nameArg)
		if strings.TrimSpace(uid) == "" || strings.TrimSpace(name) == "" {
			return Err[any, any](ErrInvalidInput("Passkey.beginRegistration: the user id and the user name must not be empty"))
		}
		u, err := passkeyLoad(d, uid, name, true)
		if err != nil {
			return Err[any, any](ErrFfi("Passkey.beginRegistration: " + err.Error()))
		}
		exclude := make([]protocol.CredentialDescriptor, 0, len(u.creds))
		for _, c := range u.creds {
			exclude = append(exclude, c.Descriptor())
		}
		opts, session, err := wa.BeginRegistration(u,
			webauthn.WithExclusions(exclude),
			webauthn.WithResidentKeyRequirement(protocol.ResidentKeyRequirementPreferred),
			webauthn.WithAuthenticatorSelection(protocol.AuthenticatorSelection{
				ResidentKey:      protocol.ResidentKeyRequirementPreferred,
				UserVerification: protocol.VerificationRequired,
			}))
		if err != nil {
			return Err[any, any](ErrInvalidInput("Passkey.beginRegistration: " + err.Error()))
		}
		id, err := passkeyStoreChallenge(d, uid, "register", session)
		if err != nil {
			return Err[any, any](ErrFfi("Passkey.beginRegistration: " + err.Error()))
		}
		js, err := json.Marshal(opts)
		if err != nil {
			return Err[any, any](ErrFfi("Passkey.beginRegistration: " + err.Error()))
		}
		return Ok[any, any](SkyTuple2{V0: id, V1: string(js)})
	}
}

// Passkey_finishRegistration : Db -> String -> String -> List String -> String -> String -> String -> Task Error String
// (db, rp id, rp name, origins, ceremony id, credential name, response JSON) → credential id.
func Passkey_finishRegistration(dbArg, rpID, rpName, origins, idArg, credName, respArg any) any {
	spaForgeKernel("Passkey_finishRegistration")
	return func() any {
		d, e := passkeyDb("finishRegistration", dbArg)
		if e != nil {
			return Err[any, any](e)
		}
		wa, e := passkeyRP(rpID, rpName, origins)
		if e != nil {
			return Err[any, any](e)
		}
		name := strings.TrimSpace(AsString(credName))
		if name == "" || len(name) > passkeyMaxName {
			return Err[any, any](ErrInvalidInput(fmt.Sprintf("Passkey.finishRegistration: the passkey name is 1 to %d bytes", passkeyMaxName)))
		}
		resp := AsString(respArg)
		if len(resp) > passkeyMaxBody {
			return Err[any, any](ErrInvalidInput("Passkey.finishRegistration: the response is too large"))
		}
		uid, session, err := passkeyTakeChallenge(d, AsString(idArg), "register")
		if err != nil {
			return auditAround(d, "auth.passkey.register", func() any { return passkeyDenied(err.Error()) },
				func(res any) auditFields {
					return auditFields{actor: "anonymous", outcome: auditOutcomeOf(res)}
				})
		}
		return mfaAudit(d, uid, "auth.passkey.register", func() any {
			return mfaLimited(d, uid, func() any {
				u, err := passkeyLoad(d, uid, "", false)
				if err != nil {
					return Err[any, any](ErrFfi("Passkey.finishRegistration: " + err.Error()))
				}
				parsed, err := protocol.ParseCredentialCreationResponseBytes([]byte(resp))
				if err != nil {
					return passkeyDenied("the response does not read: " + err.Error())
				}
				cred, err := wa.CreateCredential(u, *session, parsed)
				if err != nil {
					return passkeyDenied("the registration does not verify: " + err.Error())
				}
				data, err := json.Marshal(cred)
				if err != nil {
					return Err[any, any](ErrFfi("Passkey.finishRegistration: " + err.Error()))
				}
				credID := b64u.EncodeToString(cred.ID)
				now := totpNow().Unix()
				if _, err := d.conn.Exec(fmt.Sprintf("INSERT INTO sky_auth_passkeys (credential_id, user_id, name, data, created_at, last_used_at) VALUES (%s, %s, %s, %s, %s, %s)", // #nosec G201 -- dialect placeholders only
					d.placeholder(1), d.placeholder(2), d.placeholder(3), d.placeholder(4), d.placeholder(5), d.placeholder(6)),
					credID, uid, name, string(data), now, now); err != nil {
					return Err[any, any](authWriteError("Passkey.finishRegistration", err, "the credential is already registered"))
				}
				return Ok[any, any](credID)
			})
		})
	}
}

// Passkey_beginSignIn : Db -> String -> String -> List String -> String -> Task Error ( String, String )
// (db, rp id, rp name, origins, user id or "" for a discoverable sign-in).
func Passkey_beginSignIn(dbArg, rpID, rpName, origins, uidArg any) any {
	spaForgeKernel("Passkey_beginSignIn")
	return func() any {
		d, e := passkeyDb("beginSignIn", dbArg)
		if e != nil {
			return Err[any, any](e)
		}
		wa, e := passkeyRP(rpID, rpName, origins)
		if e != nil {
			return Err[any, any](e)
		}
		uid := canonicalSub(uidArg)
		var opts *protocol.CredentialAssertion
		var session *webauthn.SessionData
		var err error
		uv := webauthn.WithUserVerification(protocol.VerificationRequired)
		if uid == "" {
			opts, session, err = wa.BeginDiscoverableLogin(uv)
		} else {
			u, lerr := passkeyLoad(d, uid, uid, false)
			if lerr != nil || len(u.creds) == 0 {
				// The same answer for no user and no passkey.
				return passkeyDenied("no passkey for this user")
			}
			opts, session, err = wa.BeginLogin(u, uv)
		}
		if err != nil {
			return Err[any, any](ErrInvalidInput("Passkey.beginSignIn: " + err.Error()))
		}
		id, err := passkeyStoreChallenge(d, uid, "signIn", session)
		if err != nil {
			return Err[any, any](ErrFfi("Passkey.beginSignIn: " + err.Error()))
		}
		js, err := json.Marshal(opts)
		if err != nil {
			return Err[any, any](ErrFfi("Passkey.beginSignIn: " + err.Error()))
		}
		return Ok[any, any](SkyTuple2{V0: id, V1: string(js)})
	}
}

// passkeyUserByHandle finds the user that owns a WebAuthn user handle.
func passkeyUserByHandle(d *SkyDb, handle []byte) (string, error) {
	var uid string
	err := d.conn.QueryRow(fmt.Sprintf("SELECT user_id FROM sky_auth_passkey_users WHERE handle = %s", d.placeholder(1)), b64u.EncodeToString(handle)).Scan(&uid)
	return uid, err
}

// Passkey_finishSignIn : Db -> String -> String -> List String -> String -> String -> Task Error String
// (db, rp id, rp name, origins, ceremony id, response JSON) → the user id.
func Passkey_finishSignIn(dbArg, rpID, rpName, origins, idArg, respArg any) any {
	spaForgeKernel("Passkey_finishSignIn")
	return func() any {
		d, e := passkeyDb("finishSignIn", dbArg)
		if e != nil {
			return Err[any, any](e)
		}
		wa, e := passkeyRP(rpID, rpName, origins)
		if e != nil {
			return Err[any, any](e)
		}
		resp := AsString(respArg)
		if len(resp) > passkeyMaxBody {
			return Err[any, any](ErrInvalidInput("Passkey.finishSignIn: the response is too large"))
		}
		parsed, perr := protocol.ParseCredentialRequestResponseBytes([]byte(resp))
		boundUID, session, cerr := passkeyTakeChallenge(d, AsString(idArg), "signIn")
		// The user: the one the ceremony named, else the owner of the user
		// handle the authenticator returned (a discoverable sign-in).
		uid := boundUID
		if uid == "" && perr == nil {
			if found, err := passkeyUserByHandle(d, parsed.Response.UserHandle); err == nil {
				uid = found
			}
		}
		run := func() any {
			if cerr != nil {
				return passkeyDenied(cerr.Error())
			}
			if perr != nil {
				return passkeyDenied("the response does not read: " + perr.Error())
			}
			if uid == "" {
				return passkeyDenied("no user owns this passkey")
			}
			u, err := passkeyLoad(d, uid, uid, false)
			if err != nil {
				return passkeyDenied("no user owns this passkey")
			}
			var cred *webauthn.Credential
			if boundUID != "" {
				cred, err = wa.ValidateLogin(u, *session, parsed)
			} else {
				cred, err = wa.ValidateDiscoverableLogin(func(rawID, userHandle []byte) (webauthn.User, error) {
					if !bytes.Equal(userHandle, u.handle) {
						return nil, errors.New("the user handle does not match")
					}
					return u, nil
				}, *session, parsed)
			}
			if err != nil {
				return passkeyDenied("the sign-in does not verify: " + err.Error())
			}
			if cred.Authenticator.CloneWarning {
				return passkeyDenied("the authenticator's sign count went backwards (a cloned authenticator?)")
			}
			data, err := json.Marshal(cred)
			if err != nil {
				return Err[any, any](ErrFfi("Passkey.finishSignIn: " + err.Error()))
			}
			if _, err := d.conn.Exec(fmt.Sprintf("UPDATE sky_auth_passkeys SET data = %s, last_used_at = %s WHERE credential_id = %s AND user_id = %s", // #nosec G201 -- dialect placeholders only
				d.placeholder(1), d.placeholder(2), d.placeholder(3), d.placeholder(4)),
				string(data), totpNow().Unix(), b64u.EncodeToString(cred.ID), uid); err != nil {
				return Err[any, any](ErrFfi("Passkey.finishSignIn: " + err.Error()))
			}
			return Ok[any, any](uid)
		}
		if uid == "" {
			return auditAround(d, "auth.passkey.signIn", run, func(res any) auditFields {
				return auditFields{actor: "anonymous", outcome: auditOutcomeOf(res)}
			})
		}
		return mfaAudit(d, uid, "auth.passkey.signIn", func() any { return mfaLimited(d, uid, run) })
	}
}

// Passkey_list : Db -> String -> Task Error (List ( String, String, Int ))
// (credential id, name, created at in Unix seconds), oldest first.
func Passkey_list(dbArg, uidArg any) any {
	spaForgeKernel("Passkey_list")
	return func() any {
		d, e := passkeyDb("list", dbArg)
		if e != nil {
			return Err[any, any](e)
		}
		rows, err := d.conn.Query(fmt.Sprintf("SELECT credential_id, name, created_at FROM sky_auth_passkeys WHERE user_id = %s ORDER BY created_at, credential_id", d.placeholder(1)), canonicalSub(uidArg))
		if err != nil {
			return Err[any, any](ErrFfi("Passkey.list: " + err.Error()))
		}
		defer rows.Close()
		out := []any{}
		for rows.Next() {
			var id, name string
			var at int64
			if err := rows.Scan(&id, &name, &at); err != nil {
				return Err[any, any](ErrFfi("Passkey.list: " + err.Error()))
			}
			out = append(out, SkyTuple3{V0: id, V1: name, V2: int(at)})
		}
		return Ok[any, any](out)
	}
}

// Passkey_remove : Db -> String -> String -> Task Error ()
// (db, user id, credential id). A credential of another user is NotFound.
func Passkey_remove(dbArg, uidArg, credArg any) any {
	spaForgeKernel("Passkey_remove")
	return func() any {
		d, e := passkeyDb("remove", dbArg)
		if e != nil {
			return Err[any, any](e)
		}
		uid := canonicalSub(uidArg)
		if uid == "" {
			return Err[any, any](ErrInvalidInput("Passkey.remove: empty user id"))
		}
		return mfaAudit(d, uid, "auth.passkey.remove", func() any {
			res, err := d.conn.Exec(fmt.Sprintf("DELETE FROM sky_auth_passkeys WHERE credential_id = %s AND user_id = %s", d.placeholder(1), d.placeholder(2)),
				AsString(credArg), uid)
			if err != nil {
				return Err[any, any](ErrFfi("Passkey.remove: " + err.Error()))
			}
			if n, _ := res.RowsAffected(); n != 1 {
				return Err[any, any](ErrNotFound())
			}
			return Ok[any, any](struct{}{})
		})
	}
}
