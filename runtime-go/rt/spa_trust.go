//go:build !js

// spa_trust.go — the server kernels of Sky.Spa signed values (v0.33.0,
// docs/skyspa/auto-split.md §30). spa_tags.go has the hash and the MAC,
// spa_page.go the keys and the page token, spa_version_record.go the
// per-page versions.
//
// The generated backend calls four kernels:
//
//   - Spa_trustBoot (main, before the server listens): resolves the session
//     secret, derives the keys, fixes the build id from the wire hash and the
//     source table, and says whether the app has a signed session.
//   - Spa_trustSeed (the server render): mints a page token and tags every
//     signed value of the first paint at version 0, as two <meta> tags.
//   - Spa_trustCheck (each RPC, before the model overlay): checks the page
//     token, reads the version record, and checks each signed value the
//     request carries against its tag. It answers the refusal (400 for a
//     value the server did not send, 409 for a stale one or a bad token) or
//     an opaque context for Spa_trustIssue.
//   - Spa_trustClaim (an RPC that changes a tracked source, after the guard,
//     before `update`): claims the request id (`?rid=`) in the version
//     record, so the arm's effect runs at most once for that id on every
//     replica that shares the store (v0.33.0 P3).
//   - Spa_trustIssue (each RPC answer): bumps the version of each signed
//     value the answer changes and, for a claimed id, saves the answer (one
//     compare-and-swap of the record), and adds the tags and the reissued
//     page token to the answer.
//
// At-most-once. A request whose id the record holds runs nothing: a done id
// gets its saved answer again (`X-Sky-Rpc-Replayed: 1`), or a reload when the
// answer was not kept; a pending id gets 503 with `Retry-After` while the
// first run may still be going, and a reload after spaRidPendingFresh. An RPC
// that changes no tracked source claims nothing: the process cache of
// spa_rpc_dedupe.go is its only replay guard.
//
// Caps (v0.33.0 P3, spa_caps.go): a request with more than spaTagsMax tags,
// a tags header over spaTagsHeaderMax bytes, a page token over
// spaPageHeaderMax bytes or a witness over its bounds is refused (400 or 413)
// with no values, and the cap is logged.
//
// Wire. The page token travels in `X-Sky-Page`, the tags in `X-Sky-Tags` as
// a comma list of `<sourceId>.<version>.<base64url tag>`, both ways. A value
// with no tag passes only when it is the value `init` gives the field and the
// page never changed that source (a page with no server render, before its
// first answer).

package rt

import (
	"crypto/hmac"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"hash/fnv"
	"net/textproto"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const (
	spaPageHeader = "X-Sky-Page"
	spaTagsHeader = "X-Sky-Tags"
	// spaTagsMax bounds the tags a request may carry.
	spaTagsMax = 512
	// spaTagsHeaderMax bounds the bytes of the tags header.
	spaTagsHeaderMax = 24 << 10
	// spaPageHeaderMax bounds the bytes of the page token header.
	spaPageHeaderMax = 256
	// spaCasRetries bounds the compare-and-swap retries of one answer.
	spaCasRetries = 6
	// spaPushVersion is the version of a tag a server push carries
	// (spa_push.go, Spa_streamTopicSigned): bound to the session, not to a
	// page, and accepted with no version check.
	spaPushVersion = ^uint64(0)
	// spaRidPendingFresh is how long a claimed id counts as still running.
	// Past it the first run is taken as lost: a retry reloads the page and
	// never runs the effect again.
	spaRidPendingFresh = 2 * time.Minute
)

// spaTrustWithSession: the app signs a session (Spa_trustBoot).
var spaTrustWithSession atomic.Bool

// spaTrustSources is the source table, id to name (for the forge log).
var spaTrustSources atomic.Value // map[uint16]string

// spaTrustForgeCount counts refused forged values (tests and the forge oracle).
var spaTrustForgeCount atomic.Int64

// spaTrustStaleCount counts refused stale values.
var spaTrustStaleCount atomic.Int64

// Spa_trustBoot — `Spa_trustBoot : String -> Bool -> Task Error ()`. The
// source table ("<id> <kind>:<name>" entries, `;`-separated) and whether the
// app has a signed session. Runs after Spa_setWireHash.
func Spa_trustBoot(table, withSession any) any {
	return func() any {
		StackGuard()
		t := AsString(table)
		ws, _ := withSession.(bool)
		secret := secretReveal(Spa_sessionSecret(nil))
		keys, err := spaDeriveTrustKeys([]byte(secret), spaBuildID(currentSpaWireHash(), t))
		if err != nil {
			return Err[any, any](ErrUnavailable("Sky.Spa signed values: " + err.Error()))
		}
		setSpaTrustKeys(keys)
		spaTrustWithSession.Store(ws)
		names := map[uint16]string{}
		for _, line := range strings.FieldsFunc(t, func(r rune) bool { return r == ';' || r == '\n' }) {
			id, name, ok := strings.Cut(strings.TrimSpace(line), " ")
			if !ok {
				continue
			}
			if n, err := strconv.ParseUint(id, 10, 16); err == nil {
				names[uint16(n)] = name
			}
		}
		spaTrustSources.Store(names)
		return Ok[any, any](struct{}{})
	}
}

func spaSourceName(id uint16) string {
	if m, ok := spaTrustSources.Load().(map[uint16]string); ok {
		if n, ok := m[id]; ok {
			return n
		}
	}
	return "source " + strconv.Itoa(int(id))
}

// Spa_trustRoot — `Spa_trustRoot : String -> String`. The canonical root of a
// value's Codec.auto JSON text, hex; "" when the text is not JSON.
func Spa_trustRoot(jsonText any) any {
	return SpaTagRoot(AsString(jsonText))
}

// spaRequestSid is the request's signed session id, "" when the app has no
// signed session or the cookie does not verify (signature and expiry only:
// the version record load answers the sign-out check).
func spaRequestSid(cookies map[string]string) (string, time.Time) {
	if !spaTrustWithSession.Load() {
		return "", time.Time{}
	}
	secret := Spa_sessionSecret(nil)
	tok, _ := spaEffectiveToken(secret, cookies)
	if tok == "" {
		return "", time.Time{}
	}
	claims, ok := okClaims(Auth_verifyToken(secret, tok))
	if !ok {
		return "", time.Time{}
	}
	return claimString(claims, "sid"), claimExp(claims)
}

// spaHeader reads one request header, case-insensitively.
func spaHeader(r SkyRequest, name string) string {
	canon := textproto.CanonicalMIMEHeaderKey(name)
	for k, v := range r.Headers {
		if textproto.CanonicalMIMEHeaderKey(k) == canon {
			return strings.TrimSpace(AsString(v))
		}
	}
	return ""
}

// spaTagEntry is one tag of a request.
type spaTagEntry struct {
	id      uint16
	version uint64
	mac     [spaTagLen]byte
}

func (e spaTagEntry) String() string {
	return strconv.Itoa(int(e.id)) + "." + strconv.FormatUint(e.version, 10) + "." +
		base64.RawURLEncoding.EncodeToString(e.mac[:])
}

// parseSpaTags reads an X-Sky-Tags value. A malformed entry is dropped (its
// value then has no tag, which the check refuses unless it is init's value).
// over is true when the header holds more than spaTagsMax entries.
func parseSpaTags(h string) (out []spaTagEntry, over bool) {
	if strings.Count(h, ",") >= spaTagsMax {
		return nil, true
	}
	for _, part := range strings.Split(h, ",") {
		part = strings.TrimSpace(part)
		a, rest, ok := strings.Cut(part, ".")
		if !ok {
			continue
		}
		b, c, ok := strings.Cut(rest, ".")
		if !ok {
			continue
		}
		id, err1 := strconv.ParseUint(a, 10, 16)
		ver, err2 := strconv.ParseUint(b, 10, 64)
		mac, err3 := base64.RawURLEncoding.DecodeString(c)
		if err1 != nil || err2 != nil || err3 != nil || len(mac) != spaTagLen {
			continue
		}
		var e spaTagEntry
		e.id, e.version = uint16(id), ver
		copy(e.mac[:], mac)
		out = append(out, e)
	}
	return out, false
}

// spaTrustCtx is what Spa_trustCheck hands Spa_trustClaim and
// Spa_trustIssue, as an opaque text the generated code passes on (encode /
// decodeSpaTrustCtx). The record body rides as its raw bytes, last, so the
// three kernels of one RPC never re-encode it (v0.33.0 P3: it was JSON with
// the body in hex, a third of the added cost).
type spaTrustCtx struct {
	Sid    string
	Page   string // hex
	V      uint64
	Cas    int64
	Body   string // the record body, raw bytes ("" no record)
	Loaded bool   // the record was read (authoritative)
	Exp    int64  // the signed session's expiry (unix s, 0 none)
	Rid    string // the request id (`?rid=`), "" none
	// Claimed: Spa_trustClaim holds Rid pending in the record; the answer
	// must commit it.
	Claimed bool
}

const spaTrustCtxVersion = "c1"

// encode is the context's text: the fields joined by NUL, the body last.
func (c spaTrustCtx) encode() string {
	StackGuard()
	b2s := func(b bool) string {
		if b {
			return "1"
		}
		return "0"
	}
	return strings.Join([]string{spaTrustCtxVersion, c.Sid, c.Page,
		strconv.FormatUint(c.V, 10), strconv.FormatInt(c.Cas, 10), b2s(c.Loaded),
		strconv.FormatInt(c.Exp, 10), c.Rid, b2s(c.Claimed), c.Body}, "\x00")
}

func decodeSpaTrustCtx(text string) (spaTrustCtx, bool) {
	f := strings.SplitN(text, "\x00", 10)
	if len(f) != 10 || f[0] != spaTrustCtxVersion {
		return spaTrustCtx{}, false
	}
	v, err1 := strconv.ParseUint(f[3], 10, 64)
	cas, err2 := strconv.ParseInt(f[4], 10, 64)
	exp, err3 := strconv.ParseInt(f[6], 10, 64)
	if err1 != nil || err2 != nil || err3 != nil {
		return spaTrustCtx{}, false
	}
	return spaTrustCtx{Sid: f[1], Page: f[2], V: v, Cas: cas, Loaded: f[5] == "1",
		Exp: exp, Rid: f[7], Claimed: f[8] == "1", Body: f[9]}, true
}

// spaRequestRid is the request's id (`?rid=`), "" when it has none or it is
// not a well-formed id.
func spaRequestRid(r SkyRequest) string {
	rid := strings.TrimSpace(AsString(r.Query["rid"]))
	if rid == "" || len(rid) > spaRidMaxLen {
		return ""
	}
	for _, c := range rid {
		ok := c == '-' || c == '_' || c == '.' || (c >= '0' && c <= '9') ||
			(c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')
		if !ok {
			return ""
		}
	}
	return rid
}

// spaRecordExp is when a record written now expires: 24 hours, never past
// the signed session's own expiry.
func spaRecordExp(ctx spaTrustCtx, now time.Time) time.Time {
	exp := now.Add(spaPageRecordTTL)
	if ctx.Exp > 0 && time.Unix(ctx.Exp, 0).Before(exp) {
		exp = time.Unix(ctx.Exp, 0)
	}
	return exp
}

// spaRidAnswer is the answer to a request whose id the record already holds:
// the effect never runs again.
func spaRidAnswer(route string, slot *spaRidSlot, now time.Time) any {
	switch {
	case slot.state == spaRidDone && slot.answer != nil:
		spaTrustReplayCount.Add(1)
		a := slot.answer
		resp := SkyResponse{Status: a.status, ContentType: a.contentType, Body: a.body}
		for _, h := range a.headers {
			resp = withResponseHeader(resp, h[0], h[1])
		}
		logStructured("info", "spa.rid.replayed", "route", route)
		return withResponseHeader(resp, "X-Sky-Rpc-Replayed", "1")
	case slot.state == spaRidPending && now.Sub(time.Unix(int64(slot.at), 0)) < spaRidPendingFresh:
		resp := spaRefusal(503, "spa_running", "this request is still running", false)
		return withResponseHeader(resp.(SkyResponse), "Retry-After", "1")
	default:
		// Done without a saved answer, or a run that never committed: the
		// effect may have run, so it never runs again. The page loads again
		// and reads the current state.
		spaTrustReplayCount.Add(1)
		logStructured("info", "spa.rid.reload", "route", route)
		return spaRefusal(409, "spa_done", "this request already ran; the page loads again", true)
	}
}

// spaTrustReplayCount counts requests answered from the record (tests).
var spaTrustReplayCount atomic.Int64

// spaRefusal is an RPC refusal answer.
func spaRefusal(status int, code, reason string, reload bool) any {
	resp := SkyResponse{Status: status, ContentType: "application/json",
		Body: `{"status":"` + code + `","reason":` + strconv.Quote(reason) + `}`}
	resp = withResponseHeader(resp, "Cache-Control", "no-store")
	if reload {
		resp = withResponseHeader(resp, "X-Sky-Status", "reload")
	}
	return resp
}

// spaCheckEntry is one signed value of a request: its source, the root of
// the value the request carries, and the root of init's value.
type spaCheckEntry struct {
	id             uint16
	root, initRoot [32]byte
	rootOK         bool
	// overCap: the value's witness is over its bounds (spaWitnessRoot "!").
	overCap bool
}

func parseSpaCheckEntries(list any) []spaCheckEntry {
	var out []spaCheckEntry
	for _, x := range AsList(list) {
		// Split on each space, never strings.Fields: an empty root ("", a
		// value whose JSON did not encode) must stay in its place and be
		// refused, not let init's root move up and pass as the value's
		// (v0.33.0 P2).
		f := strings.Split(AsString(x), " ")
		if len(f) < 2 {
			continue
		}
		id, err := strconv.ParseUint(f[0], 10, 16)
		if err != nil {
			continue
		}
		e := spaCheckEntry{id: uint16(id), overCap: f[1] == spaWitnessOverCap}
		if b, err := hex.DecodeString(f[1]); err == nil && len(b) == 32 {
			copy(e.root[:], b)
			e.rootOK = true
		}
		if len(f) > 2 {
			if b, err := hex.DecodeString(f[2]); err == nil && len(b) == 32 {
				copy(e.initRoot[:], b)
			}
		}
		out = append(out, e)
	}
	return out
}

// Spa_trustCheck — `Spa_trustCheck : Request -> List String -> Result Response
// String`. Each entry is "<sourceId> <root hex> <init root hex>".
func Spa_trustCheck(req, entries any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	r, ok := asSkyRequest(req)
	if keys == nil || !ok {
		return Err[any, any](spaRefusal(503, "spa_trust", "signed values are not set up", false))
	}
	resp, ctx := spaTrustCheckAt(keys, r, parseSpaCheckEntries(entries), time.Now())
	if resp != nil {
		return Err[any, any](resp)
	}
	return Ok[any, any](ctx.encode())
}

func spaTrustCheckAt(keys *spaTrustKeys, r SkyRequest, entries []spaCheckEntry, now time.Time) (any, spaTrustCtx) {
	route := r.Path
	pageHdr, tagsHdr := spaHeader(r, spaPageHeader), spaHeader(r, spaTagsHeader)
	if len(pageHdr) > spaPageHeaderMax {
		return spaCapRefusal(400, route, "page-token"), spaTrustCtx{}
	}
	if len(tagsHdr) > spaTagsHeaderMax {
		return spaCapRefusal(413, route, "tags-bytes"), spaTrustCtx{}
	}
	tags, over := parseSpaTags(tagsHdr)
	if over {
		return spaCapRefusal(400, route, "tags-count"), spaTrustCtx{}
	}
	for _, e := range entries {
		if e.overCap {
			return spaCapRefusal(413, route, "witness"), spaTrustCtx{}
		}
	}
	sid, sidExp := spaRequestSid(r.Cookies)
	tok, err := keys.verifyPageToken(sid, pageHdr, now)
	if errors.Is(err, errSpaPageMissing) && len(entries) == 0 {
		// A request that carries no signed value and has no page yet (the
		// init RPC of a page with no server render) starts a page. A page
		// that holds a signed value has its token: the server render, or the
		// shell the backend serves, carries it.
		tok = spaPageToken{pageID: newSpaPageID(), issuedAt: uint32(now.Unix())}
		err = nil
	}
	if err != nil {
		logStructured("info", "spa.page.reseed", "route", route, "reason", err.Error())
		return spaRefusal(409, "spa_page", "this page must load again: "+err.Error(), true), spaTrustCtx{}
	}
	ctx := spaTrustCtx{Sid: sid, Page: hexLower(tok.pageID[:]), V: tok.v, Rid: spaRequestRid(r)}
	if !sidExp.IsZero() {
		ctx.Exp = sidExp.Unix()
	}
	rec := spaPageRecord{sources: map[uint16]spaSourceVersion{}}
	st, serr := spaPageVersions(spaTrustWithSession.Load())
	if serr == nil {
		ended := ""
		if sid != "" {
			ended = spaRevocationKeyPrefix + sid
		}
		row, found, isEnded, lerr := st.loadPageVersion(spaPageRecordKey(sid, tok.pageID), ended)
		if lerr == nil && sid != "" {
			// The session check of this request takes this answer
			// instead of a second store read (spa_session_revocation.go).
			spaNoteEnded(sid, isEnded, now)
		}
		switch {
		case lerr != nil:
			serr = lerr
		case isEnded:
			// The cookie's session was signed out: the page's tags died
			// with it. The page loads again, signed out.
			logStructured("info", "spa.page.reseed", "route", route, "reason", "the session was signed out")
			return spaRefusal(409, "spa_page", "this page must load again: the session was signed out", true), spaTrustCtx{}
		case found:
			d, derr := decodeSpaPageRecord(row.version, row.body)
			if derr != nil {
				serr = derr
			} else {
				rec = d
				ctx.Cas, ctx.Body = row.version, string(row.body)
			}
		}
		_, memory := st.(*memoryStore)
		ctx.Loaded = serr == nil && (found || !memory || spaTrustWithSession.Load())
	}
	if serr != nil {
		logStructured("error", "spa.trust.store-failed",
			"detail", "the signed-value version record could not be read; the request is refused (fail closed)",
			"error", serr.Error())
		return spaRefusal(503, "spa_trust", "the session store is unavailable", false), spaTrustCtx{}
	}
	if ctx.Rid != "" {
		// A retry of a request this page already sent: never run again.
		// Before the value checks, which the first run's own writes would
		// now refuse as stale.
		if slot := rec.rid(ctx.Rid); slot != nil {
			return spaRidAnswer(route, slot, now), spaTrustCtx{}
		}
	}
	for _, e := range entries {
		if !e.rootOK {
			// The value has no root (its JSON did not encode): nothing can
			// vouch for it.
			return spaForge(route, e.id), spaTrustCtx{}
		}
		cur, changed := rec.sources[e.id]
		matched, pushed := false, false
		var ver uint64
		for _, t := range tags {
			if t.id != e.id {
				continue
			}
			if t.version == spaPushVersion {
				// A value a server push sent this session (P3): no page,
				// no version. Pushed values are accepted as seen.
				want := keys.tag(sid, [16]byte{}, e.id, spaPushVersion, e.root)
				if pushed = hmac.Equal(want[:], t.mac[:]); pushed {
					break
				}
				continue
			}
			want := keys.tag(sid, tok.pageID, e.id, t.version, e.root)
			if hmac.Equal(want[:], t.mac[:]) {
				matched, ver = true, t.version
				if !changed || t.version == cur.version {
					break
				}
			}
		}
		if pushed {
			continue
		}
		if !matched {
			if e.root == e.initRoot && (!changed || cur.version == 0) {
				continue // init's value, never changed on this page
			}
			if e.root == e.initRoot {
				return spaStale(route, e.id), spaTrustCtx{}
			}
			return spaForge(route, e.id), spaTrustCtx{}
		}
		switch {
		case changed && (ver == cur.version || hmac.Equal(e.root[:16], cur.root[:])):
		case changed:
			return spaStale(route, e.id), spaTrustCtx{}
		case ctx.Loaded && ver != 0:
			// The record is authoritative and says this page never changed
			// the source: a tag past version 0 is from a lost record.
			return spaStale(route, e.id), spaTrustCtx{}
		case !ctx.Loaded && ver > tok.v:
			return spaStale(route, e.id), spaTrustCtx{}
		}
	}
	return nil, ctx
}

// spaTrustUnsentCount counts refused unsent Msgs and literals outside the
// view's set (tests and the forge oracle).
var spaTrustUnsentCount atomic.Int64

// Spa_trustUnsent — `Spa_trustUnsent : String -> Response`. The answer to a
// server Msg nothing in the app builds (v0.33.0 P2, auto-split §30): the page
// never sends it, so the backend refuses it with 400 and runs no arm. Logged
// with the route, never the body.
func Spa_trustUnsent(route any) any {
	spaTrustUnsentCount.Add(1)
	logStructured("warn", "spa.unsent", "route", AsString(route))
	return spaRefusal(400, "spa_unsent", "this Msg is not sent by the page", false)
}

// Spa_trustLiteral — `Spa_trustLiteral : String -> Bool -> Bool`. Whether a
// Msg argument is one of the literals the view sends (`member` is the
// generated `List.member` test). A value outside the set is logged with the
// route; the handler then refuses it (400) and runs no arm.
func Spa_trustLiteral(route, member any) any {
	ok, _ := member.(bool)
	if !ok {
		spaTrustUnsentCount.Add(1)
		logStructured("warn", "spa.literal", "route", AsString(route))
	}
	return ok
}

// spaForge refuses a value the server did not send: 400, logged with the
// route and the source, never the value.
func spaForge(route string, id uint16) any {
	spaTrustForgeCount.Add(1)
	logStructured("warn", "spa.forge", "route", route, "source", spaSourceName(id))
	return spaRefusal(400, "spa_forge", "a signed value does not match its tag", false)
}

// spaStale refuses a value the server has since replaced: 409, no values.
func spaStale(route string, id uint16) any {
	spaTrustStaleCount.Add(1)
	logStructured("info", "spa.stale", "route", route, "source", spaSourceName(id))
	return spaRefusal(409, "spa_stale", "a signed value is out of date; reload the page", true)
}

// spaIssueEntry is one signed value of an answer.
type spaIssueEntry struct {
	id   uint16
	root [32]byte
}

func parseSpaIssueEntries(list any) []spaIssueEntry {
	// The last value of a source wins: the client applies the write set,
	// then the follow-ups, in order.
	idx := map[uint16]int{}
	var out []spaIssueEntry
	for _, x := range AsList(list) {
		// Split on each space, never strings.Fields: an empty root ("", a
		// value whose JSON did not encode) must stay in its place and be
		// refused, not let init's root move up and pass as the value's
		// (v0.33.0 P2).
		f := strings.Split(AsString(x), " ")
		if len(f) < 2 {
			continue
		}
		id, err := strconv.ParseUint(f[0], 10, 16)
		b, herr := hex.DecodeString(f[1])
		if err != nil || herr != nil || len(b) != 32 {
			continue
		}
		e := spaIssueEntry{id: uint16(id)}
		copy(e.root[:], b)
		if i, ok := idx[e.id]; ok {
			out[i] = e
			continue
		}
		idx[e.id] = len(out)
		out = append(out, e)
	}
	return out
}

// spaResponseSid is the session id an answer leaves the client with: the new
// `sky_spa` cookie's, "" when it clears the cookie, else the request's.
func spaResponseSid(resp SkyResponse, reqSid string) string {
	if !spaTrustWithSession.Load() {
		return ""
	}
	lines := resp.Cookies
	if len(lines) == 0 {
		if h, ok := canonicalHeaders(resp.Headers)["Set-Cookie"]; ok && h != "" {
			lines = strings.Split(h, setCookieSep)
		}
	}
	sid, set := reqSid, false
	for _, l := range lines {
		name, rest, ok := strings.Cut(strings.TrimSpace(l), "=")
		if !ok || name != "sky_spa" {
			continue
		}
		val, _, _ := strings.Cut(rest, ";")
		set = true
		if val == "" {
			sid = ""
			continue
		}
		claims, ok := okClaims(Auth_verifyToken(Spa_sessionSecret(nil), val))
		if !ok {
			sid = ""
			continue
		}
		sid = claimString(claims, "sid")
	}
	_ = set
	return sid
}

// Spa_trustClaim — `Spa_trustClaim : String -> Result Response String`. The
// context from Spa_trustCheck; the generated backend calls it after the guard
// and before `update`, on a route whose answer changes a tracked source. It
// holds the request id pending in the version record (one compare-and-swap)
// and answers the new context, or the answer to a retry (see the file
// comment). A request with no id claims nothing.
func Spa_trustClaim(ctxText any) any {
	StackGuard()
	ctx, ok := decodeSpaTrustCtx(AsString(ctxText))
	if !ok {
		return Err[any, any](spaRefusal(409, "spa_page", "this page must load again", true))
	}
	resp, next := spaTrustClaimAt(ctx, "", time.Now())
	if resp != nil {
		return Err[any, any](resp)
	}
	return Ok[any, any](next.encode())
}

func spaTrustClaimAt(ctx spaTrustCtx, route string, now time.Time) (any, spaTrustCtx) {
	StackGuard()
	if ctx.Rid == "" || ctx.Claimed {
		return nil, ctx
	}
	pageID, ok := spaCtxPage(ctx)
	if !ok {
		return spaRefusal(409, "spa_page", "this page must load again", true), ctx
	}
	st, err := spaPageVersions(spaTrustWithSession.Load())
	key := spaPageRecordKey(ctx.Sid, pageID)
	defer spaLockRecord(key)()
	rec := spaCtxRecord(ctx)
	for attempt := 0; err == nil; attempt++ {
		if slot := rec.rid(ctx.Rid); slot != nil {
			return spaRidAnswer(route, slot, now), ctx
		}
		next, room := spaWithRid(rec, spaRidSlot{rid: ctx.Rid, state: spaRidPending, at: uint32(now.Unix())}, now)
		if !room {
			resp := spaRefusal(503, "spa_running", "too many requests of this page are running", false)
			return withResponseHeader(resp.(SkyResponse), "Retry-After", "1"), ctx
		}
		body := next.encode()
		var won bool
		won, err = st.casPageVersion(key, rec.cas, body, spaRecordExp(ctx, now))
		if err != nil {
			break
		}
		if won {
			ctx.Cas, ctx.Body, ctx.Claimed = rec.cas+1, string(body), true
			return nil, ctx
		}
		if attempt >= spaCasRetries {
			err = errors.New("the version record kept changing")
			break
		}
		rec, err = spaReloadRecord(st, key)
	}
	logStructured("error", "spa.trust.store-failed",
		"detail", "the request id could not be claimed; the request is refused (fail closed)",
		"error", err.Error())
	return spaRefusal(503, "spa_trust", "the session store is unavailable", false), ctx
}

// spaWithRid adds a slot to a record's request ids: a pending id past
// spaRidPendingFresh becomes done without an answer, and only the newest
// spaRidDoneMax done ids are kept. room is false when spaRidPendingMax ids
// are still pending.
func spaWithRid(rec spaPageRecord, slot spaRidSlot, now time.Time) (spaPageRecord, bool) {
	var pending, done []spaRidSlot
	for _, x := range rec.rids {
		if x.rid == slot.rid {
			continue
		}
		if x.state == spaRidPending && now.Sub(time.Unix(int64(x.at), 0)) >= spaRidPendingFresh {
			x.state, x.answer = spaRidDoneNoAnswer, nil
		}
		if x.state == spaRidPending {
			pending = append(pending, x)
		} else {
			done = append(done, x)
		}
	}
	if slot.state == spaRidPending {
		if len(pending) >= spaRidPendingMax {
			return rec, false
		}
		pending = append(pending, slot)
	} else {
		done = append(done, slot)
	}
	if len(done) > spaRidDoneMax {
		done = done[len(done)-spaRidDoneMax:]
	}
	out := rec
	out.sources = rec.sources
	out.rids = append(done, pending...)
	return out, true
}

// spaSaveAnswer is the answer a retry of this request gets again, or nil
// when it is not kept (it sets a cookie, streams, or is over
// spaRidAnswerMax): the retry then reloads the page.
func spaSaveAnswer(resp SkyResponse) *spaSavedAnswer {
	if len(resp.Cookies) > 0 || resp.StreamHandler != nil {
		return nil
	}
	a := &spaSavedAnswer{status: resp.Status, contentType: resp.ContentType, body: resp.Body}
	if a.status == 0 {
		a.status = 200
	}
	for k, v := range canonicalHeaders(resp.Headers) {
		if k == "Set-Cookie" {
			return nil
		}
		if len(k) > 255 || len(v) > 65535 {
			return nil
		}
		a.headers = append(a.headers, [2]string{k, v})
	}
	sortHeaderPairs(a.headers)
	if a.size() > spaRidAnswerMax || len(a.headers) > 255 {
		return nil
	}
	return a
}

func sortHeaderPairs(a [][2]string) {
	for i := 1; i < len(a); i++ {
		for j := i; j > 0 && a[j][0] < a[j-1][0]; j-- {
			a[j], a[j-1] = a[j-1], a[j]
		}
	}
}

func spaCtxPage(ctx spaTrustCtx) ([16]byte, bool) {
	var pageID [16]byte
	b, err := hex.DecodeString(ctx.Page)
	if err != nil || len(b) != 16 {
		return pageID, false
	}
	copy(pageID[:], b)
	return pageID, true
}

// spaCtxRecord is the record the check read (an empty one when none).
func spaCtxRecord(ctx spaTrustCtx) spaPageRecord {
	rec := spaPageRecord{cas: ctx.Cas, sources: map[uint16]spaSourceVersion{}}
	if ctx.Body != "" {
		if d, err := decodeSpaPageRecord(ctx.Cas, []byte(ctx.Body)); err == nil {
			rec = d
		}
	}
	return rec
}

func spaReloadRecord(st spaPageVersionStore, key string) (spaPageRecord, error) {
	row, found, _, err := st.loadPageVersion(key, "")
	if err != nil {
		return spaPageRecord{}, err
	}
	rec := spaPageRecord{sources: map[uint16]spaSourceVersion{}}
	if found {
		d, derr := decodeSpaPageRecord(row.version, row.body)
		if derr != nil {
			return rec, derr
		}
		rec = d
	}
	return rec, nil
}

// Spa_trustIssue — `Spa_trustIssue : String -> List String -> Response ->
// Response`. The context from Spa_trustCheck (or Spa_trustClaim) and, per
// signed value the answer gives the client, "<sourceId> <root hex>".
func Spa_trustIssue(ctxText, entries, resp any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	out, ok := asSkyResponse(resp)
	if keys == nil || !ok {
		return resp
	}
	ctx, ok := decodeSpaTrustCtx(AsString(ctxText))
	if !ok {
		return spaRefusal(409, "spa_page", "this page must load again", true)
	}
	return spaTrustIssueAt(keys, ctx, parseSpaIssueEntries(entries), out, time.Now())
}

func spaTrustIssueAt(keys *spaTrustKeys, ctx spaTrustCtx, entries []spaIssueEntry, out SkyResponse, now time.Time) any {
	StackGuard()
	pageID, ok := spaCtxPage(ctx)
	if !ok {
		return spaRefusal(409, "spa_page", "this page must load again", true)
	}
	sid := spaResponseSid(out, ctx.Sid)
	if sid != ctx.Sid {
		// The answer signed the visitor in, out, or into another account:
		// every tag of the page is bound to the old session. The page loads
		// again under the new one (its write set is applied first). A
		// claimed id is closed in the old session's record with no answer:
		// a retry with the old cookie reloads.
		if ctx.Claimed {
			spaCommitRid(ctx, spaRidSlot{rid: ctx.Rid, state: spaRidDoneNoAnswer, at: uint32(now.Unix())}, now)
		}
		return withResponseHeader(out, "X-Sky-Status", "reseed")
	}
	rec := spaCtxRecord(ctx)
	if rec.v < ctx.V {
		rec.v = ctx.V
	}
	// answer builds the client's answer for a record state.
	answer := func(next spaPageRecord) SkyResponse {
		tags := make([]string, 0, len(entries))
		for _, e := range entries {
			ver := next.sources[e.id].version
			mac := keys.tag(sid, pageID, e.id, ver, e.root)
			tags = append(tags, spaTagEntry{id: e.id, version: ver, mac: mac}.String())
		}
		tok := keys.mintPageToken(sid, spaPageToken{pageID: pageID, v: next.v, issuedAt: uint32(now.Unix())})
		res := withResponseHeader(out, spaPageHeader, tok)
		if len(tags) > 0 {
			res = withResponseHeader(res, spaTagsHeader, strings.Join(tags, ","))
		}
		return res
	}
	if len(entries) == 0 && !ctx.Claimed {
		return answer(rec)
	}
	st, err := spaPageVersions(spaTrustWithSession.Load())
	key := spaPageRecordKey(sid, pageID)
	defer spaLockRecord(key)()
	for attempt := 0; err == nil; attempt++ {
		next, changed := spaBump(rec, entries)
		res := answer(next)
		if !changed && !ctx.Claimed {
			return res
		}
		if ctx.Claimed {
			done := spaRidSlot{rid: ctx.Rid, state: spaRidDoneNoAnswer, at: uint32(now.Unix())}
			if saved := spaSaveAnswer(res); saved != nil {
				done.state, done.answer = spaRidDone, saved
			}
			next, _ = spaWithRid(next, done, now)
		}
		var won bool
		won, err = st.casPageVersion(key, rec.cas, next.encode(), spaRecordExp(ctx, now))
		if err != nil {
			break
		}
		if won {
			return res
		}
		if attempt >= spaCasRetries {
			err = errors.New("the version record kept changing")
			break
		}
		rec, err = spaReloadRecord(st, key)
		if rec.v < ctx.V {
			rec.v = ctx.V
		}
	}
	logStructured("error", "spa.trust.store-failed",
		"detail", "the signed-value version record could not be written; the page loads again",
		"error", err.Error())
	return spaRefusal(409, "spa_page", "this page must load again", true)
}

// spaRecordLocks serialise the compare-and-swap writes of one version record
// inside this process. Without them, concurrent answers of one page (async
// RPCs in flight together) race on the same record and one of them can lose
// every bounded retry, which reloads the page. The compare and swap still
// orders writers on other replicas. The locks are striped: two records may
// share a stripe, which costs only waiting, never a wrong answer.
var spaRecordLocks [256]sync.Mutex

// spaLockRecord locks the stripe of a record key and returns its unlock.
func spaLockRecord(key string) func() {
	h := fnv.New32a()
	_, _ = h.Write([]byte(key))
	mu := &spaRecordLocks[h.Sum32()%uint32(len(spaRecordLocks))]
	mu.Lock()
	return mu.Unlock
}

// spaCommitRid closes a claimed id with no version change (best effort: a
// failure leaves it pending, which a retry reads as "may have run").
func spaCommitRid(ctx spaTrustCtx, slot spaRidSlot, now time.Time) {
	StackGuard()
	pageID, ok := spaCtxPage(ctx)
	if !ok {
		return
	}
	st, err := spaPageVersions(spaTrustWithSession.Load())
	key := spaPageRecordKey(ctx.Sid, pageID)
	defer spaLockRecord(key)()
	rec := spaCtxRecord(ctx)
	for attempt := 0; err == nil && attempt <= spaCasRetries; attempt++ {
		next, _ := spaWithRid(rec, slot, now)
		var won bool
		if won, err = st.casPageVersion(key, rec.cas, next.encode(), spaRecordExp(ctx, now)); err != nil || won {
			return
		}
		rec, err = spaReloadRecord(st, key)
	}
}

// spaBump gives each entry whose value changed a new version: V+1 for the
// first, V+2 for the next, and so on. An entry whose root is the source's
// current root keeps its version.
func spaBump(rec spaPageRecord, entries []spaIssueEntry) (spaPageRecord, bool) {
	next := spaPageRecord{cas: rec.cas, v: rec.v, rids: rec.rids,
		sources: make(map[uint16]spaSourceVersion, len(rec.sources)+len(entries))}
	for k, v := range rec.sources {
		next.sources[k] = v
	}
	changed := false
	for _, e := range entries {
		cur, ok := next.sources[e.id]
		if ok && hmac.Equal(cur.root[:], e.root[:16]) {
			continue
		}
		next.v++
		var s spaSourceVersion
		s.version = next.v
		copy(s.root[:], e.root[:16])
		next.sources[e.id] = s
		changed = true
	}
	return next, changed
}

// Spa_trustSeed — `Spa_trustSeed : Request -> List String -> String`. The
// server render's page token and version-0 tags, as two <meta> tags for the
// document head. Each entry is "<sourceId> <root hex>". A GET writes nothing.
func Spa_trustSeed(req, entries any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	r, ok := asSkyRequest(req)
	if keys == nil || !ok {
		return ""
	}
	sid, _ := spaRequestSid(r.Cookies)
	if sid != "" {
		if ended, err := spaSessionEnded(sid); err != nil || ended {
			sid = ""
		}
	}
	now := time.Now()
	pageID := newSpaPageID()
	tok := keys.mintPageToken(sid, spaPageToken{pageID: pageID, issuedAt: uint32(now.Unix())})
	var tags []string
	for _, e := range parseSpaIssueEntries(entries) {
		mac := keys.tag(sid, pageID, e.id, 0, e.root)
		tags = append(tags, spaTagEntry{id: e.id, mac: mac}.String())
	}
	return `<meta name="sky-page" content="` + tok + `"><meta name="sky-tags" content="` +
		strings.Join(tags, ",") + `"><meta name="sky-signed" content="` + spaSignedFieldList() + `">`
}

// spaSignedFieldList is the enforced field names, space-separated, sorted:
// the fields whose stored value a full load offers to carry
// (spa_trust_carry.go). Names are Sky identifiers, so no escaping is needed.
func spaSignedFieldList() string {
	ids := spaSourceIDs()
	names := make([]string, 0, len(ids))
	for n := range ids {
		names = append(names, n)
	}
	sort.Strings(names)
	return strings.Join(names, " ")
}
