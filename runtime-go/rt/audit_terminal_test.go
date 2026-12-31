//go:build !js

package rt

// #556: while a terminal loop (Sky.Tui, Sky.Cli) owns the screen, the
// runtime's own audit events never reach stdout, where they would draw over
// the UI. They go to stderr when stderr is redirected, else to a file of the
// run's own, with the same chain, and an event that cannot be written still
// fails its action.

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func auditTerminalForTest(t *testing.T, stderrIsTerminal bool) (*syncBuf, string) {
	t.Helper()
	buf := auditStdoutForTest(t)
	home := t.TempDir()
	t.Setenv("SKY_HOME", home)
	prevActive, prevTerm, prevErr := auditTerminalLoopActive, auditStderrIsTerminal, auditStderr
	auditTerminalLoopActive = func() bool { return true }
	auditStderrIsTerminal = func() bool { return stderrIsTerminal }
	auditResetTerminalSink()
	t.Cleanup(func() {
		auditTerminalLoopActive, auditStderrIsTerminal, auditStderr = prevActive, prevTerm, prevErr
		auditResetTerminalSink()
	})
	return buf, home
}

func TestAuditTerminalLoopNeverWritesStdout(t *testing.T) {
	buf, home := auditTerminalForTest(t, true)
	d := auditOpenSqliteFile(t)
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", Secret{v: "correct horse battery"})), "register")
	if got := buf.lines(); len(got) != 0 {
		t.Fatalf("a terminal loop must not get audit lines on stdout: %v", got)
	}
	files, _ := filepath.Glob(filepath.Join(home, "audit", "terminal", "*.jsonl"))
	if len(files) != 1 {
		t.Fatalf("want one audit file for the run, got %v", files)
	}
	b, _ := os.ReadFile(files[0])
	if !strings.Contains(string(b), `"auth.register"`) {
		t.Fatalf("the run's file must hold the event: %s", b)
	}
	v, err := verifyAuditFile(files[0], nil)
	if err != nil || !v.ok || v.events != 1 {
		t.Fatalf("the run's file must be one intact chain: %+v %v", v, err)
	}
	if r := auditTerminalReport(); !strings.Contains(r, filepath.Base(files[0])) {
		t.Fatalf("the exit line must name the file: %q", r)
	}
}

func TestAuditTerminalLoopUsesRedirectedStderr(t *testing.T) {
	buf, home := auditTerminalForTest(t, false)
	errFile, err := os.Create(filepath.Join(t.TempDir(), "stderr"))
	if err != nil {
		t.Fatal(err)
	}
	defer errFile.Close()
	auditStderr = func() *os.File { return errFile }
	d := auditOpenSqliteFile(t)
	mustOk(t, runTaskRes(t, Auth_register(d, "ada@example.com", Secret{v: "correct horse battery"})), "register")
	if got := buf.lines(); len(got) != 0 {
		t.Fatalf("no audit line on stdout: %v", got)
	}
	b, _ := os.ReadFile(errFile.Name())
	if !strings.Contains(string(b), `"auth.register"`) || !strings.Contains(string(b), `"hash"`) {
		t.Fatalf("the event must be a chained line on the redirected stderr: %s", b)
	}
	if files, _ := filepath.Glob(filepath.Join(home, "audit", "terminal", "*")); len(files) != 0 {
		t.Fatalf("no file when stderr is redirected: %v", files)
	}
}

// An event that cannot be written still fails its action (the guarantee of
// every audit sink).
func TestAuditTerminalUnwritableDirFailsTheAction(t *testing.T) {
	_, home := auditTerminalForTest(t, true)
	if err := os.WriteFile(filepath.Join(home, "audit"), []byte("not a dir"), 0o600); err != nil {
		t.Fatal(err)
	}
	d := auditOpenSqliteFile(t)
	r := runTaskRes(t, Auth_register(d, "ada@example.com", Secret{v: "correct horse battery"})).(SkyResult[any, any])
	if r.Tag == 0 {
		t.Fatal("an audit event that cannot be written must fail its action")
	}
	if msg, _ := renderSkyError(r.ErrValue); !strings.Contains(msg, "SKY_AUDIT_PATH") {
		t.Fatalf("the error must name the fix: %s", msg)
	}
}

func TestAuditTerminalPruneKeepsNewestRuns(t *testing.T) {
	dir := t.TempDir()
	for i := 1; i <= 5; i++ {
		base := filepath.Join(dir, "kite-"+strings.Repeat("1", i)+"-42.jsonl")
		_ = os.WriteFile(base, nil, 0o600)
		_ = os.WriteFile(base+".1", nil, 0o600)
	}
	_ = os.WriteFile(filepath.Join(dir, "other-1-1.jsonl"), nil, 0o600)
	auditTerminalPrune(dir, "kite", 2)
	left, _ := filepath.Glob(filepath.Join(dir, "*"))
	if len(left) != 5 {
		t.Fatalf("want the 2 newest kite runs (2 files each) and the other program: %v", left)
	}
	for _, f := range left {
		b := filepath.Base(f)
		if strings.HasPrefix(b, "kite-1-") || strings.HasPrefix(b, "kite-11-") || strings.HasPrefix(b, "kite-111-") {
			t.Fatalf("an old run survived: %s", f)
		}
	}
}
