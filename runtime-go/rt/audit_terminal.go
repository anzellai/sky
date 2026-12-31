//go:build !js

package rt

// audit_terminal.go — where the runtime's own audit events go while a
// terminal loop owns the screen (#556).
//
// With no Audit.install and no SKY_AUDIT_PATH the default sink writes one
// JSON line per event to stdout (audit_bounds.go). A Sky.Tui or Sky.Cli loop
// draws its view on that terminal, so a line there is drawn over the UI.
// While a terminal loop runs, the default sink writes instead to:
//
//   - stderr, when stderr is not a terminal (`app 2>>audit.jsonl`): one JSON
//     line per event, one chain per process, as on stdout;
//   - else a file of its own for this run, under
//     <SKY_HOME or ~/.sky>/audit/terminal/<program>-<start ms>-<pid>.jsonl,
//     with the rotation of every audit file (SKY_AUDIT_MAX_MB / SKY_AUDIT_KEEP)
//     and only the newest auditTerminalRunsKept runs of the program kept.
//
// The guarantees do not change: every event is written before its action
// counts as done, none is sampled or dropped, and an event that cannot be
// written fails its action with an error that names the fix. The loop
// prints where the events went once it has given the screen back.

import (
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"golang.org/x/term"
)

// auditTerminalRunsKept is how many runs of one program keep their file.
const auditTerminalRunsKept = 16

var (
	auditTerminalMu   sync.Mutex
	auditTerminalSink auditSink
	auditTerminalUsed bool
	// Seams for tests.
	auditTerminalLoopActive = func() bool {
		tuiStateMu.Lock()
		defer tuiStateMu.Unlock()
		return tuiActive != nil
	}
	auditStderrIsTerminal = func() bool { return term.IsTerminal(int(os.Stderr.Fd())) }
	auditStderr           = func() *os.File { return os.Stderr }
)

// auditTerminalSinkIfActive is the sink of the default log while a terminal
// loop owns the screen, else nil. It is made once per process.
func auditTerminalSinkIfActive() auditSink {
	StackGuard()

	if !auditTerminalLoopActive() {
		return nil
	}
	auditTerminalMu.Lock()
	defer auditTerminalMu.Unlock()
	auditTerminalUsed = true
	if auditTerminalSink != nil {
		return auditTerminalSink
	}
	if !auditStderrIsTerminal() {
		auditTerminalSink = &auditStdoutSink{w: auditStderr()}
		return auditTerminalSink
	}
	auditTerminalSink = &auditTerminalFile{}
	return auditTerminalSink
}

// auditTerminalFile opens its file at the first event, so a terminal app
// that records nothing writes nothing.
type auditTerminalFile struct {
	mu   sync.Mutex
	file *auditFileSink
}

func (t *auditTerminalFile) describe() string {
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.file != nil {
		return t.file.describe()
	}
	return "jsonLines " + auditTerminalDir()
}

func (t *auditTerminalFile) write(evs []auditEvent) error {
	t.mu.Lock()
	if t.file == nil {
		f, err := openAuditTerminalFile()
		if err != nil {
			t.mu.Unlock()
			return err
		}
		t.file = f
	}
	f := t.file
	t.mu.Unlock()
	return f.write(evs)
}

func auditTerminalDir() string {
	return filepath.Join(skyHomeDir(), "audit", "terminal")
}

// auditTerminalProgram is the program's name in the file name.
func auditTerminalProgram() string {
	exe, err := os.Executable()
	if err != nil {
		return "app"
	}
	b := strings.TrimSuffix(filepath.Base(exe), filepath.Ext(exe))
	var out strings.Builder
	for _, r := range b {
		if r == '-' || r == '_' || r == '.' || (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') {
			out.WriteRune(r)
		}
	}
	if out.Len() == 0 {
		return "app"
	}
	return out.String()
}

func openAuditTerminalFile() (*auditFileSink, error) {
	dir := auditTerminalDir()
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, auditTerminalOpenErr(dir, err)
	}
	prog := auditTerminalProgram()
	auditTerminalPrune(dir, prog, auditTerminalRunsKept-1)
	path := filepath.Join(dir, fmt.Sprintf("%s-%d-%d.jsonl", prog, time.Now().UnixMilli(), os.Getpid()))
	maxBytes, keep, err := auditFileLimits(0, 0)
	if err != nil {
		return nil, err
	}
	s, err := openAuditFileWith(path, nil, maxBytes, keep)
	if err != nil {
		return nil, auditTerminalOpenErr(dir, err)
	}
	return s, nil
}

func auditTerminalOpenErr(dir string, err error) error {
	return fmt.Errorf("a terminal app writes its audit events to %s, which cannot be written (%v); "+
		"make it writable, set SKY_AUDIT_PATH to a file, run with stderr redirected (2>>audit.jsonl), "+
		"or call Audit.install with a sink of your own", dir, err)
}

// auditTerminalPrune keeps the newest `keep` runs of prog in dir (a run is
// its file and the files it rotated into).
func auditTerminalPrune(dir, prog string, keep int) {
	StackGuard()

	entries, err := os.ReadDir(dir)
	if err != nil {
		return
	}
	type run struct {
		ms    int64
		files []string
	}
	runs := map[string]*run{}
	for _, e := range entries {
		name := e.Name()
		rest, ok := strings.CutPrefix(name, prog+"-")
		if !ok || e.IsDir() {
			continue
		}
		stem, _, _ := strings.Cut(rest, ".jsonl")
		msText, pid, ok := strings.Cut(stem, "-")
		if !ok || strings.Contains(pid, "-") {
			continue
		}
		var ms int64
		if _, err := fmt.Sscanf(msText, "%d", &ms); err != nil {
			continue
		}
		r := runs[stem]
		if r == nil {
			r = &run{ms: ms}
			runs[stem] = r
		}
		r.files = append(r.files, filepath.Join(dir, name))
	}
	if len(runs) <= keep {
		return
	}
	all := make([]*run, 0, len(runs))
	for _, r := range runs {
		all = append(all, r)
	}
	sort.Slice(all, func(i, j int) bool { return all[i].ms > all[j].ms })
	for _, r := range all[keep:] {
		for _, f := range r.files {
			_ = os.Remove(f)
		}
	}
}

// auditTerminalReport is the line a terminal loop prints once it has given
// the screen back, when the default log wrote an event during the loop:
// where the events are. Empty otherwise.
func auditTerminalReport() string {
	auditTerminalMu.Lock()
	defer auditTerminalMu.Unlock()
	if !auditTerminalUsed || auditTerminalSink == nil {
		return ""
	}
	if f, ok := auditTerminalSink.(*auditTerminalFile); ok {
		f.mu.Lock()
		defer f.mu.Unlock()
		if f.file == nil {
			return ""
		}
		return "audit events: " + f.file.path + " (no Audit.install; SKY_AUDIT_PATH or Audit.install chooses the place)"
	}
	return ""
}

// auditResetTerminalSink forgets the terminal sink (tests).
func auditResetTerminalSink() {
	auditTerminalMu.Lock()
	auditTerminalSink, auditTerminalUsed = nil, false
	auditTerminalMu.Unlock()
}
