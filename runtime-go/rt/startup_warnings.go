//go:build !js

package rt

// startup_warnings.go — lines a subsystem adds to the start-up report before
// the listener announces itself (for example a Sky.Spa signing key that
// production cannot persist, spa_session_secret.go, or a database connection
// that is not verified TLS, data_tls.go). They are printed under the bind
// line in every mode, production included. A warning names a deployment
// problem an operator must fix. A note names a security choice the
// deployment declared (an informational posture finding).

import "sync"

type startupLine struct{ label, text string }

var (
	startupWarningsMu sync.Mutex
	startupWarnings   []startupLine
)

// addStartupWarning records one warning line (deduplicated).
func addStartupWarning(line string) { addStartupLine("warning", line) }

// addStartupNote records one informational line (deduplicated).
func addStartupNote(line string) { addStartupLine("note", line) }

func addStartupLine(label, line string) {
	startupWarningsMu.Lock()
	defer startupWarningsMu.Unlock()
	for _, l := range startupWarnings {
		if l.label == label && l.text == line {
			return
		}
	}
	startupWarnings = append(startupWarnings, startupLine{label, line})
}

// startupWarningLines returns the recorded lines, formatted as report lines.
func startupWarningLines() []string {
	startupWarningsMu.Lock()
	defer startupWarningsMu.Unlock()
	out := make([]string, 0, len(startupWarnings))
	for _, l := range startupWarnings {
		out = append(out, "  "+l.label+padTo(l.label, 11)+"  "+l.text)
	}
	return out
}

func padTo(s string, n int) string {
	if len(s) >= n {
		return ""
	}
	b := make([]byte, n-len(s))
	for i := range b {
		b[i] = ' '
	}
	return string(b)
}
