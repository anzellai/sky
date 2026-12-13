//go:build !js

package rt

import (
	"strings"
	"testing"
	"time"
)

// auditRows reads (action, outcome, actor, target, source) in order.
func auditRows(t *testing.T, d *SkyDb) []string {
	t.Helper()
	rows, err := d.conn.Query(`SELECT action, outcome, actor, target, source FROM sky_audit_events ORDER BY seq`)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	var out []string
	for rows.Next() {
		var a, o, ac, tg, src string
		if err := rows.Scan(&a, &o, &ac, &tg, &src); err != nil {
			t.Fatal(err)
		}
		out = append(out, strings.Join([]string{a, o, ac, tg, src}, " "))
	}
	return out
}

// Std.Auth writes an event for every sign-in, sign-out and account change,
// to the installed log (here a store on its own database; with no log
// installed the events go to stdout, audit_bounds_test.go).
func TestAuthWritesAuditEvents(t *testing.T) {
	auditInstalled.Store(nil)
	d := auditOpenSqliteFile(t)
	auditInstallStoreForTest(t, d)
	pw := Secret{v: "correct horse battery"}
	id := mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", pw)), "register")
	mustOk(t, runTaskRes(t, Auth_login(d, "ada@example.com", pw)), "login")
	mustErr(t, runTaskRes(t, Auth_login(d, "ada@example.com", Secret{v: "wrong password!"})), "bad login")
	mustOk(t, runTaskRes(t, AuthK_loginWith(d, "ada@example.com", pw, "198.51.100.7", 0, 0)), "loginWith")
	mustOk(t, runTaskRes(t, Auth_setRole(d, id, "admin")), "setRole")
	mustOk(t, runTaskRes(t, Auth_disableUser(d, id)), "disable")
	mustErr(t, runTaskRes(t, Auth_login(d, "ada@example.com", pw)), "login while disabled")
	mustOk(t, runTaskRes(t, Auth_enableUser(d, id)), "enable")
	mustOk(t, runTaskRes(t, Auth_revokeUser(d, id)), "revoke")
	mustOk(t, runTaskRes(t, AuthK_signOut(d, id, "198.51.100.7")), "signOut")

	got := auditRows(t, d)
	want := []string{
		"auth.register success ada@example.com user:1 ",
		"auth.signIn success ada@example.com user:1 ",
		"auth.signIn denied ada@example.com  ",
		"auth.signIn success ada@example.com user:1 198.51.100.7",
		"auth.roleChange success app user:1 ",
		"auth.disable success app user:1 ",
		"auth.signIn denied ada@example.com  ",
		"auth.enable success app user:1 ",
		"auth.revoke success app user:1 ",
		"auth.signOut success user:1 user:1 198.51.100.7",
	}
	if strings.Join(got, "\n") != strings.Join(want, "\n") {
		t.Fatalf("audit rows:\n%s\nwant:\n%s", strings.Join(got, "\n"), strings.Join(want, "\n"))
	}
	if v, err := verifyAuditStore(d, nil); err != nil || !v.ok || v.events != int64(len(want)) {
		t.Fatalf("the chain must verify: %+v %v", v, err)
	}
}

// blockSink never finishes a write until released, so the queue fills.
type blockSink struct{ release chan struct{} }

func (b blockSink) describe() string { return "block" }
func (b blockSink) write([]auditEvent) error {
	<-b.release
	return nil
}

// Back-pressure refuses a sign-in BEFORE it runs: no session is granted
// without its event, and no failed attempt is counted for a refused one.
func TestAuthSignInRefusedUnderAuditBackpressure(t *testing.T) {
	d := auditOpenSqliteFile(t)
	pw := Secret{v: "correct horse battery"}
	mustOk(t, runTaskRes(t, Auth_register(d, "bo@example.com", pw)), "register")

	block := blockSink{release: make(chan struct{})}
	l := auditTestLog(1, block)
	_ = l.setPressure("*", auditPressure{failAfter: 20 * time.Millisecond})
	auditInstalled.Store(l)
	defer func() {
		close(block.release)
		auditInstalled.Store(nil)
	}()
	// The first sign-in takes the one place and waits in the blocked sink.
	go func() { _ = Auth_login(d, "bo@example.com", pw).(func() any)() }()
	deadline := time.Now().Add(2 * time.Second)
	for len(l.slots) < 1 && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	res := runTaskRes(t, Auth_login(d, "bo@example.com", pw))
	_, _, e := anyResultView(res)
	if f, ok := DomainOf(e); !ok || f.Domain != "audit" || f.Code != "Backpressure" {
		t.Fatalf("a sign-in with a full audit queue must fail with audit/Backpressure, got %v", res)
	}
}
