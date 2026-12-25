//go:build !unix

package rt

// File_linkCount on a platform with no POSIX link count (Windows, the wasm
// client): Err Unavailable (#462).
func File_linkCount(pathArg any) any {
	return func() any {
		return Err[any, any](ErrUnavailable("File.linkCount: this platform reports no link count"))
	}
}
