//go:build !js

package rt

// auth_audit.go — the Std.Audit events Std.Auth writes itself (#410).
//
// Every sign-in (success, failure, refusal by a limit), sign-out,
// registration, role change, revocation, lock-out and unlock writes one
// event to the installed audit log (Audit.install), else to the process
// default: stdout, or the SKY_AUDIT_PATH file (audit_bounds.go). A table is
// written only when the installed log names one. The queue place is reserved
// before the action runs, so back-pressure refuses the action rather than
// drop its event, and the event is written before the Task answers.

import "strings"

// authAudited runs an Auth action with its audit event. A value that is not
// a Db runs without one: the action fails on it at once anyway.
func authAudited(capDb any, action string, run func() any, describe func(res any) auditFields) any {
	StackGuard()

	d, ok := capDb.(*SkyDb)
	if !ok || d == nil {
		return run()
	}
	return auditAround(d, action, run, describe)
}

// authUserTarget is the target text of an event about one user.
func authUserTarget(uid any) string {
	if s := canonicalSub(uid); s != "" {
		return "user:" + s
	}
	return ""
}

// authAccountChange describes an account change done by the app (a role,
// a revocation, a lock-out): the runtime does not know which admin asked,
// so the actor is "app" and the app records its own event with the admin.
func authAccountChange(uid any, detail [][2]string) func(res any) auditFields {
	return func(res any) auditFields {
		return auditFields{actor: "app", target: authUserTarget(uid), outcome: auditOutcomeOf(res), detail: detail}
	}
}

// AuthK_signOut : Db -> String -> String -> Task Error ()
// (userId, client address). It writes the auth.signOut event. Ending the
// app's own session (a model field, a cookie) stays the app's step; to end
// every session of the user, call Auth.revokeUser.
func AuthK_signOut(db any, userId any, clientIp any) any {
	capDb, capUid, capIp := db, userId, clientIp
	return func() any {
		StackGuard()

		d, ok := capDb.(*SkyDb)
		if !ok || d == nil {
			return Err[any, any](ErrInvalidInput("auth.signOut: not a Db"))
		}
		uid := canonicalSub(capUid)
		if strings.TrimSpace(uid) == "" {
			return Err[any, any](ErrInvalidInput("auth.signOut: empty user id"))
		}
		return auditAround(d, "auth.signOut", func() any { return Ok[any, any](struct{}{}) },
			func(res any) auditFields {
				return auditFields{actor: "user:" + uid, target: "user:" + uid, outcome: auditOutcomeOf(res),
					source: AsString(capIp)}
			})
	}
}

// authAccountExists reports whether an account with this email exists. A
// refused sign-in writes the typed id as text only then (auditLoginActor).
func authAccountExists(capDb any, email string) bool {
	d, ok := capDb.(*SkyDb)
	if !ok || d == nil || d.conn == nil || strings.TrimSpace(email) == "" {
		return false
	}
	var one int
	err := d.conn.QueryRow("SELECT 1 FROM users WHERE email = "+d.placeholder(1), email).Scan(&one) // #nosec G202 -- a fixed statement and a dialect placeholder
	return err == nil
}
