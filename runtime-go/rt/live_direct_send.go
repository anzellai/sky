//go:build !js

package rt

import (
	"fmt"
	"os"
	"reflect"
	"sort"
	"sync"
	"unicode/utf8"
)

// Direct-send allowlist (App.withDirectSend / Live.withDirectSendAllowed).
//
// A POST /_sky/event with a Msg name and no handler id is a direct-send: the
// page's own JavaScript called `window.__sky_send("Name", args)` (an auth
// callback, an external widget). The runtime builds that Msg from the
// client-supplied name and JSON arguments. Before this allowlist it accepted
// ANY constructor of the app's Msg type, so a client could also send a Msg
// that the app only ever makes on the server (the result of a Task, such as
// `Saved (Ok record)`), or an action whose payload the app trusts because it
// came from its own rendered view.
//
// Now direct-send accepts only the constructors the app names. The default is
// none. Events with a handler id (every event the view binds) and the
// runtime's own `__sky*` sentinels do not go through this check.

// Live_withDirectSendAllowed stores the constructor-name list under
// "DirectSend". Std.App.withDirectSend sets it.
func Live_withDirectSendAllowed(names, cfg any) any {
	return liveCfgSet(cfg, "DirectSend", names)
}

// directSendSet is the set of the names in a Sky `List String`, or nil.
func directSendSet(v any) map[string]struct{} {
	names := spaStringList(v)
	if len(names) == 0 {
		return nil
	}
	out := make(map[string]struct{}, len(names))
	for _, n := range names {
		if n != "" {
			out[n] = struct{}{}
		}
	}
	return out
}

// directSendAllowed reports whether the app declared `name` for direct-send.
func (app *liveApp) directSendAllowed(name string) bool {
	_, ok := app.directSend[name]
	return ok
}

// directSendRefusedLog is the stderr line for a refused direct-send. It names
// the constructor and the fix, never the arguments (they can hold user data).
func directSendRefusedLog(name, path string) string {
	return fmt.Sprintf("[sky.live] direct-send of Msg constructor %q refused (%s): the app does not declare it. "+
		"If the page's JavaScript must send it, add App.withDirectSend [ %q ]\n", name, path, name)
}

// directSendRefusedBody is the HTTP 403 body for a refused direct-send.
func directSendRefusedBody(name string) string {
	return fmt.Sprintf("Msg constructor %q is not accepted by direct-send. Declare it with App.withDirectSend [ %q ]", name, name)
}

// logDirectSendRefused writes the refusal line once per constructor name for
// this app. Only names that are real constructors of the app's Msg type reach
// it (an unknown name is refused before, with 400), so the set is bounded by
// the Msg type.
func (app *liveApp) logDirectSendRefused(name, path string) {
	if _, seen := app.directSendRefused.LoadOrStore(name, struct{}{}); seen {
		return
	}
	fmt.Fprint(os.Stderr, directSendRefusedLog(name, path))
}

// The "unknown Msg constructor" line names a string the client chose, so it is
// bounded: each name is cut to unknownMsgNameMax bytes (at a UTF-8 boundary),
// each distinct name is logged once, and after unknownMsgDistinctMax names one
// last line says that more are not logged. So a client cannot flood the log,
// and the app keeps at most unknownMsgDistinctMax short names in memory. The
// HTTP reply (400) does not change.
const (
	unknownMsgNameMax     = 64
	unknownMsgDistinctMax = 64
)

type unknownMsgLogState struct {
	mu     sync.Mutex
	seen   map[string]struct{}
	capped bool
}

// truncateLogName cuts s to at most max bytes without splitting a UTF-8
// sequence, and marks a cut with "…".
func truncateLogName(s string, max int) string {
	if len(s) <= max {
		return s
	}
	cut := max
	for cut > 0 && !utf8.RuneStart(s[cut]) {
		cut--
	}
	return s[:cut] + "…"
}

// unknownMsgLogLine is the line to write for an unknown constructor name, or ""
// when the bound says to write nothing.
func (st *unknownMsgLogState) line(name, path string) string {
	short := truncateLogName(name, unknownMsgNameMax)
	st.mu.Lock()
	defer st.mu.Unlock()
	if _, ok := st.seen[short]; ok {
		return ""
	}
	if len(st.seen) >= unknownMsgDistinctMax {
		if st.capped {
			return ""
		}
		st.capped = true
		return fmt.Sprintf("[sky.live] more than %d different unknown Msg constructor names; further ones are not logged\n", unknownMsgDistinctMax)
	}
	if st.seen == nil {
		st.seen = make(map[string]struct{})
	}
	st.seen[short] = struct{}{}
	return fmt.Sprintf("[sky.live] unknown Msg constructor %q (%s); dropping event\n", short, path)
}

// logUnknownMsg logs an event whose Msg name is not a constructor of the app's
// Msg type, within the bound above.
func (app *liveApp) logUnknownMsg(name, path string) {
	if l := app.unknownMsgLog.line(name, path); l != "" {
		fmt.Fprint(os.Stderr, l)
	}
}

// checkDirectSendNames warns about a declared name that is not a constructor
// of the app's Msg type (a typo, or a constructor that was renamed). Such a
// name has no effect: a direct-send of it is refused as an unknown Msg
// constructor. It runs at boot, where expectedMsgAdt knows the Msg type from
// update's signature or from the compiler's witness (std_app_live_msg.go), and
// otherwise once the type is learned (msgAdtFor). It returns the names it
// warned about, sorted.
func (app *liveApp) checkDirectSendNames() []string {
	return app.checkDirectSendNamesIn(app.expectedMsgAdt())
}

func (app *liveApp) checkDirectSendNamesIn(adt string) []string {
	if adt == "" || len(app.directSend) == 0 {
		return nil
	}
	var unknown []string
	for n := range app.directSend {
		if _, ok := LookupAdtVariant(adt, n); ok {
			continue
		}
		if _, ok := LookupAdtTag(adt, n); ok {
			continue
		}
		unknown = append(unknown, n)
	}
	sort.Strings(unknown)
	for _, n := range unknown {
		fmt.Fprintf(os.Stderr, "[sky.live] App.withDirectSend names %q, which is not a constructor of the app's Msg type; it has no effect\n", n)
	}
	return unknown
}

// msgAdtFor is the app's Msg ADT for a direct-send in this session.
//
// expectedMsgAdt reads it from update's signature, else from the witness the
// compiler hands over at config time (`App.app` / `App.web` / `Live.config`
// with a concrete sealed Msg type, std_app_live_msg.go). So it is known at boot
// in every app shape the compiler can see.
//
// The fallback covers what the compiler cannot see: an App built inside a
// helper that is polymorphic in `msg`. It reads the ADT from a Msg value of
// the app's own: one that reached update, else one in this session's current
// handler map (the server's own render of the view, whose type is `Html msg`
// for the same `msg`). Both are server-made values, never client input, and
// the ADT is found by the variant's exact Go type (adtOfVariant), so a wire
// string still resolves only within the app's own Msg type.
func (app *liveApp) msgAdtFor(sess *liveSession) string {
	if adt := app.expectedMsgAdt(); adt != "" {
		return adt
	}
	if adt, _ := app.learnedMsgAdt.Load().(string); adt != "" {
		return adt
	}
	if sess != nil {
		for _, h := range sess.handlers {
			if adt := app.learnMsgAdt(h); adt != "" {
				return adt
			}
		}
	}
	return ""
}

// learnMsgAdt records the ADT of msg when it is a sealed variant of a
// registered ADT and no ADT is known yet. It returns the ADT it found, or "".
func (app *liveApp) learnMsgAdt(msg any) string {
	StackGuard()
	if app.expectedMsgAdt() != "" {
		return ""
	}
	if adt, _ := app.learnedMsgAdt.Load().(string); adt != "" {
		return adt
	}
	adt := adtOfVariant(msg)
	if adt == "" {
		return ""
	}
	app.learnedMsgAdt.CompareAndSwap(nil, adt)
	known, _ := app.learnedMsgAdt.Load().(string)
	app.learnedCheckOnce.Do(func() { app.checkDirectSendNamesIn(known) })
	return known
}

// adtOfVariantCache maps a variant struct's Go type to its owning ADT ("" for
// a type no registered ADT owns).
var adtOfVariantCache sync.Map // reflect.Type -> string

// adtOfVariant is the package-qualified ADT whose registered factory makes a
// value of exactly v's Go type, or "". Matching the Go type, not the
// constructor name, keeps two ADTs that share a constructor name apart
// (`Tick` in a user `State_Msg` and in the console's).
func adtOfVariant(v any) string {
	StackGuard()
	sv, ok := v.(SkyVariant)
	if !ok {
		return ""
	}
	t := reflect.TypeOf(v)
	if c, ok := adtOfVariantCache.Load(t); ok {
		return c.(string)
	}
	name := sv.SkyVariantName()
	adtVariantRegistryMu.RLock()
	var candidates []string
	for adt, ctors := range adtVariantCtors {
		for _, c := range ctors {
			if c == name {
				candidates = append(candidates, adt)
				break
			}
		}
	}
	adtVariantRegistryMu.RUnlock()
	found := ""
	for _, adt := range candidates {
		if f, ok := LookupAdtVariant(adt, name); ok && reflect.TypeOf(f(nil)) == t {
			found = adt
			break
		}
	}
	adtOfVariantCache.Store(t, found)
	return found
}
