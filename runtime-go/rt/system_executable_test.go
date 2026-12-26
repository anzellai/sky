package rt

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestSystemExecutableIsTheTestBinary(t *testing.T) {
	r := System_executable(nil).(func() any)()
	got, ok := execResult(r)
	if !ok {
		t.Fatalf("System.executable: want Ok, got %#v", r)
	}
	if !filepath.IsAbs(got) {
		t.Fatalf("System.executable = %q, want an absolute path", got)
	}
	want, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	want, err = filepath.EvalSymlinks(want)
	if err != nil {
		t.Fatal(err)
	}
	if got != want {
		t.Fatalf("System.executable = %q, want the test binary %q", got, want)
	}
	st, err := os.Stat(got)
	if err != nil || st.IsDir() {
		t.Fatalf("System.executable = %q: not a file (%v)", got, err)
	}
	if resolved, _ := filepath.EvalSymlinks(got); resolved != got {
		t.Fatalf("System.executable = %q still holds a symlink (resolves to %q)", got, resolved)
	}
}

func TestSystemExecutableResolvesASymlink(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(dir, "real-app")
	if err := os.WriteFile(target, []byte("x"), 0o755); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "app-link")
	symlinkOrSkip(t, target, link)
	r := systemExecutable("linux", func() (string, error) { return link, nil })
	got, ok := execResult(r)
	want, _ := filepath.EvalSymlinks(target)
	if !ok || got != want {
		t.Fatalf("want Ok %q, got %#v", want, r)
	}
}

func TestSystemExecutableIsUnavailableInTheBrowser(t *testing.T) {
	for _, goos := range []string{"js", "wasip1"} {
		r := systemExecutable(goos, func() (string, error) { return "/never", nil })
		if _, ok := execResult(r); ok {
			t.Fatalf("%s: want Err Unavailable, got %#v", goos, r)
		}
		if kind := errKindOf(r.(SkyResult[any, any]).ErrValue); kind != "Unavailable" {
			t.Fatalf("%s: want Unavailable, got %q (%#v)", goos, kind, r)
		}
	}
	r := systemExecutable("linux", func() (string, error) { return "", errors.New("no proc") })
	if _, ok := execResult(r); ok {
		t.Fatalf("an os.Executable error must be Err, got %#v", r)
	}
}

func execResult(r any) (string, bool) {
	res, ok := r.(SkyResult[any, any])
	if !ok || res.Tag != 0 {
		return "", false
	}
	s, ok := res.OkValue.(string)
	return s, ok
}
