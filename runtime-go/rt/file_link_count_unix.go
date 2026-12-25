//go:build unix

package rt

import (
	"os"
	"syscall"
)

// File_linkCount : String -> Task Error Int — the number of hard links to the
// file (st_nlink), following a symlink (#462).
func File_linkCount(pathArg any) any {
	return func() any {
		StackGuard()
		st, err := os.Stat(AsString(pathArg))
		if err != nil {
			return Err[any, any](fileError("File.linkCount", err))
		}
		if sys, ok := st.Sys().(*syscall.Stat_t); ok {
			return Ok[any, any](int(sys.Nlink))
		}
		return Ok[any, any](1)
	}
}
