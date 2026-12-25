//go:build unix

package rt

import (
	"os"
	"path/filepath"
	"testing"
)

// The Sky.Core.File additions for durable, private saves (#461, #462, #463).

func fileOk(t *testing.T, what string, r any) any {
	t.Helper()
	res, ok := r.(func() any)
	if !ok {
		t.Fatalf("%s: not a Task: %T", what, r)
	}
	out := res().(SkyResult[any, any])
	if out.Tag != 0 {
		t.Fatalf("%s: Err %+v", what, out.ErrValue)
	}
	return out.OkValue
}

// #463: writeFileWithMode creates the file with the mode (no window where it
// has the default 0644), and sets it on a file that already exists.
func TestFileWriteFileWithMode(t *testing.T) {
	p := filepath.Join(t.TempDir(), "recovery.txt")
	fileOk(t, "create", File_writeFileWithMode(0o600, p, "unsaved"))
	st, _ := os.Stat(p)
	if st.Mode().Perm() != 0o600 {
		t.Fatalf("mode %o, want 600", st.Mode().Perm())
	}
	os.Chmod(p, 0o644)
	fileOk(t, "overwrite", File_writeFileWithMode(0o600, p, "again"))
	st, _ = os.Stat(p)
	b, _ := os.ReadFile(p)
	if st.Mode().Perm() != 0o600 || string(b) != "again" {
		t.Fatalf("overwrite: mode %o, content %q", st.Mode().Perm(), b)
	}
	if r := File_writeFileWithMode(0o10000, p, "x").(func() any)().(SkyResult[any, any]); r.Tag == 0 {
		t.Fatal("a mode outside 0 .. 4095 must be refused")
	}
}

// #461: fsync and writeAtomic. writeAtomic replaces the file in one rename,
// keeps the old file's mode, and leaves no temporary file behind.
func TestFileFsyncAndWriteAtomic(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "notes.txt")
	os.WriteFile(p, []byte("old"), 0o640)
	fileOk(t, "fsync", File_fsync(p))
	if r := File_fsync(filepath.Join(dir, "missing")).(func() any)().(SkyResult[any, any]); r.Tag == 0 {
		t.Fatal("fsync of a missing file must be an Err")
	}
	fileOk(t, "writeAtomic", File_writeAtomic(p, "new text"))
	b, _ := os.ReadFile(p)
	if string(b) != "new text" {
		t.Fatalf("content %q", b)
	}
	{
		st, _ := os.Stat(p)
		if st.Mode().Perm() != 0o640 {
			t.Fatalf("writeAtomic must keep the mode: %o", st.Mode().Perm())
		}
	}
	entries, _ := os.ReadDir(dir)
	if len(entries) != 1 {
		t.Fatalf("a temporary file was left behind: %v", entries)
	}
	fresh := filepath.Join(dir, "fresh.txt")
	fileOk(t, "writeAtomic new", File_writeAtomic(fresh, "x"))
	if b, _ := os.ReadFile(fresh); string(b) != "x" {
		t.Fatalf("new file content %q", b)
	}
}

// #462: linkCount tells a hard-linked file from a plain one.
func TestFileLinkCount(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "a")
	os.WriteFile(p, []byte("x"), 0o644)
	if n := fileOk(t, "one", File_linkCount(p)); n != 1 {
		t.Fatalf("link count %v, want 1", n)
	}
	if err := os.Link(p, filepath.Join(dir, "b")); err != nil {
		t.Fatal(err)
	}
	if n := fileOk(t, "two", File_linkCount(p)); n != 2 {
		t.Fatalf("link count %v, want 2", n)
	}
	if r := File_linkCount(filepath.Join(dir, "missing")).(func() any)().(SkyResult[any, any]); r.Tag == 0 {
		t.Fatal("a missing file must be an Err")
	}
}
