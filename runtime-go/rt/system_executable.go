package rt

import (
	"os"
	"path/filepath"
	"runtime"
)

// System.executable : () -> Task Error String
//
// The absolute path of the running program, with symlinks resolved. A
// self-updating CLI (an upgrade command) must replace the binary that is
// running, and only the process knows where that is: `System.args` holds
// the name it was started by, which may be relative, a PATH lookup or a
// symlink. Go's os.Executable gives the path, filepath.EvalSymlinks resolves
// it. In a browser (js/wasm) and under WASI there is no program file, so the
// answer is Err Unavailable, never an empty string.
func System_executable(_ any) any {
	return func() any {
		return systemExecutable(runtime.GOOS, os.Executable)
	}
}

func systemExecutable(goos string, executable func() (string, error)) any {
	if goos == "js" || goos == "wasip1" {
		return Err[any, any](ErrUnavailable("System.executable: a " + goos + " program has no executable file"))
	}
	p, err := executable()
	if err != nil {
		return Err[any, any](ErrFfi("System.executable: " + err.Error()))
	}
	resolved, err := filepath.EvalSymlinks(p)
	if err != nil {
		return Err[any, any](ErrFfi("System.executable: " + p + ": " + err.Error()))
	}
	abs, err := filepath.Abs(resolved)
	if err != nil {
		return Err[any, any](ErrFfi("System.executable: " + resolved + ": " + err.Error()))
	}
	return Ok[any, any](abs)
}
