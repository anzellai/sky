package rt

// log_out.go — one lock for whole lines on stdout and stderr.

import (
	"io"
	"sync"
)

// logOutMu orders whole lines on stdout and stderr: the structured log
// (logEmit) and the audit stdout sink take it, so an audit line never
// interleaves with an app log line on a pipe. A reader that stops reading
// stdout blocks the writers, as it blocks all logging.
var logOutMu sync.Mutex

// logWriteLine writes one line (a newline is added) under logOutMu.
func logWriteLine(w io.Writer, line string) error {
	logOutMu.Lock()
	defer logOutMu.Unlock()
	_, err := io.WriteString(w, line+"\n")
	return err
}
