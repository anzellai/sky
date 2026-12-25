package rt

// Sky.Core.File additions for durable and private saves (v0.34.4):
// File.fsync (#461), File.writeAtomic (#461), File.writeFileWithMode (#463).

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
)

// File_fsync : String -> Task Error () — flush the file's data to disk
// (os.File.Sync, fsync(2)).
func File_fsync(pathArg any) any {
	return func() any {
		StackGuard()
		p := AsString(pathArg)
		f, err := os.Open(p) // #nosec G304 -- a path the Sky program or the project named on purpose
		if err != nil {
			return Err[any, any](fileError("File.fsync", err))
		}
		defer f.Close()
		if err := f.Sync(); err != nil {
			return Err[any, any](fileError("File.fsync", err))
		}
		return Ok[any, any](struct{}{})
	}
}

// File_writeFileWithMode : Int -> String -> String -> Task Error () — write
// the file, creating it with `mode` (there is no moment with the default
// 0644), and set `mode` on a file that already exists. Modes as File.chmod.
func File_writeFileWithMode(modeArg, pathArg, contentArg any) any {
	return func() any {
		StackGuard()
		if r := ssrSuppressedWrite("file.writeFileWithMode"); r != nil {
			return r
		}
		mode := AsInt(modeArg)
		if mode < 0 || mode > 0o7777 {
			return Err[any, any](ErrInvalidInput(fmt.Sprintf(
				"File.writeFileWithMode: mode %#o is outside 0 .. 0o7777", mode)))
		}
		p := AsString(pathArg)
		fm := fileModeOf(mode)
		f, err := os.OpenFile(p, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, fm.Perm()) // #nosec G304 -- a path the Sky program or the project named on purpose
		if err != nil {
			return Err[any, any](fileError("File.writeFileWithMode", err))
		}
		// The umask narrows the mode of a new file, and an existing file
		// keeps its own: set it, before any byte is written.
		if err := f.Chmod(fm); err != nil {
			f.Close()
			return Err[any, any](fileError("File.writeFileWithMode", err))
		}
		if _, err := f.WriteString(AsString(contentArg)); err != nil {
			f.Close()
			return Err[any, any](fileError("File.writeFileWithMode", err))
		}
		if err := f.Close(); err != nil {
			return Err[any, any](fileError("File.writeFileWithMode", err))
		}
		return Ok[any, any](struct{}{})
	}
}

// File_writeAtomic : String -> String -> Task Error () — replace the file so
// that a reader (or a crash) sees the old content or the new, never a part:
// write a temporary file in the same directory, give it the old file's mode
// (0644 for a new file), fsync it, rename it over the target, then fsync the
// directory so the rename is on disk too. A hard link to the old file keeps
// the old content (File.linkCount tells it apart).
func File_writeAtomic(pathArg, contentArg any) any {
	return func() any {
		StackGuard()
		if r := ssrSuppressedWrite("file.writeAtomic"); r != nil {
			return r
		}
		p := AsString(pathArg)
		dir := filepath.Dir(p)
		perm := os.FileMode(0o644)
		if st, err := os.Stat(p); err == nil {
			perm = st.Mode().Perm()
		}
		tmp, err := os.CreateTemp(dir, "."+filepath.Base(p)+".sky-tmp-*")
		if err != nil {
			return Err[any, any](fileError("File.writeAtomic", err))
		}
		tmpName := tmp.Name()
		fail := func(err error) any {
			tmp.Close()
			os.Remove(tmpName)
			return Err[any, any](fileError("File.writeAtomic", err))
		}
		if err := tmp.Chmod(perm); err != nil {
			return fail(err)
		}
		if _, err := tmp.WriteString(AsString(contentArg)); err != nil {
			return fail(err)
		}
		if err := tmp.Sync(); err != nil {
			return fail(err)
		}
		if err := tmp.Close(); err != nil {
			os.Remove(tmpName)
			return Err[any, any](fileError("File.writeAtomic", err))
		}
		if err := os.Rename(tmpName, p); err != nil {
			os.Remove(tmpName)
			return Err[any, any](fileError("File.writeAtomic", err))
		}
		// A directory cannot be fsynced on Windows; its rename is durable
		// through the file system's own journal there.
		if runtime.GOOS != "windows" {
			if d, err := os.Open(dir); err == nil { // #nosec G304 -- the directory of a path the Sky program named on purpose
				d.Sync()
				d.Close()
			}
		}
		return Ok[any, any](struct{}{})
	}
}
