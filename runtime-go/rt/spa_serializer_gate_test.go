package rt

import (
	"fmt"
	"go/ast"
	"go/build/constraint"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"
)

// spa_serializer_gate_test.go — the Sky.Spa wasm client has ONE way into its
// TEA loop from outside it: spaAfterIdle.entry / spaAfterIdle.after and the
// Msg funnel spaDispatchThrough (spa_after_idle.go). Since v0.32.6 the stack
// guard yields on wasm, so a goroutine runs at any yield inside a step, and a
// callback a step fires runs inside it. This gate reads the client's source
// and fails when a concurrent site reaches loop state outside the serializer:
//
//   - a `go` statement,
//   - a js.FuncOf callback (a DOM event, a timer, an EventSource frame, a
//     page lifecycle event, a Promise answer),
//   - a time.AfterFunc callback,
//   - a goRecovered goroutine.
//
// "Reaches loop state" is computed, not listed per site: a function touches
// the loop when it names a loop-state variable (spaLoopState) or calls a
// function (or a hook variable assigned one) that does. Code inside an
// argument of spaAfterIdle.entry / after or spaDispatchThrough is serialized
// and does not count. A site that cannot be resolved (a function value passed
// in) fails unless spaSerializerAllowed names it with a reason.
//
// To prove the gate red on an older tree, point it at a copy of that tree's
// runtime-go/rt: SKY_SPA_SERIALIZER_GATE_DIR=<dir> go test -run Gate ./rt/

// spaLoopState is the client loop's state: the model and the update, view and
// subscription functions, the scheduler and its queue, the rendered tree and
// its handler table, the subscription tables, the render's scroll queue,
// select hold and view memo, the retry queue and the island command queue.
// step and spaNavigate are the loop's own entries.
var spaLoopState = []string{
	"spaModel", "spaUpdate", "spaView", "spaSubs", "spaSch",
	"spaPrev", "spaNodeHandlers", "spaEventViews", "spaViewMemoState",
	"spaScrollCommands", "spaSettledSelect", "spaHeldSelect",
	"spaFragmentToMsg", "spaConnToMsg", "spaBreakpointToMsg",
	"spaViewportToMsg", "spaQueryToMsg", "spaTimers", "spaTopics",
	"spaRetryQueue", "spaIslandPending",
	"step", "spaNavigate",
}

// spaSerializerAllowed lists the concurrent sites that may stay outside the
// serializer, keyed "file:function:kind", each with its reason.
var spaSerializerAllowed = map[string]string{
	"spa_after_idle.go:spaAfterIdle:goRecovered": "the serializer's own runner: it runs queued work only while no entry runs",
	"http_wasm.go:spaCoord:time.AfterFunc":       "the retry coordinator's timer: its state is mutex-guarded and its one loop touch, change, is spaConnNotify through spaAfterIdle.entry (http_wasm.go init)",
	"native_wasm.go:blockOnJsPromise:js.FuncOf":  "a Std.Native Promise answer: onResolve converts the browser's value for the waiting task (every caller passes a literal that reads only its arguments) and sends it on a channel",
}

// spaSerializerFinding is one concurrent site that reaches loop state outside
// the serializer.
type spaSerializerFinding struct {
	key, pos, why string
}

// spaGateScope is the local names of one top-level function (its params and
// every name it declares, at any depth) and the closures assigned to them.
type spaGateScope struct {
	names map[string]bool
	lits  map[string][]*ast.FuncLit
	// funcParams: the function's parameters of function type. A callback
	// that calls one runs code the gate cannot see.
	funcParams map[string]bool
}

func newSpaGateScope(d *ast.FuncDecl) *spaGateScope {
	sc := &spaGateScope{names: map[string]bool{}, lits: map[string][]*ast.FuncLit{}, funcParams: map[string]bool{}}
	if d.Type.Params != nil {
		for _, f := range d.Type.Params.List {
			if _, ok := f.Type.(*ast.FuncType); ok {
				for _, n := range f.Names {
					sc.funcParams[n.Name] = true
				}
			}
		}
	}
	addFields := func(fl *ast.FieldList) {
		if fl == nil {
			return
		}
		for _, f := range fl.List {
			for _, n := range f.Names {
				sc.names[n.Name] = true
			}
		}
	}
	addFields(d.Recv)
	addFields(d.Type.Params)
	addFields(d.Type.Results)
	ast.Inspect(d.Body, func(n ast.Node) bool {
		switch n := n.(type) {
		case *ast.FuncLit:
			addFields(n.Type.Params)
			addFields(n.Type.Results)
		case *ast.AssignStmt:
			for i, l := range n.Lhs {
				id, ok := l.(*ast.Ident)
				if !ok {
					continue
				}
				if n.Tok == token.DEFINE {
					sc.names[id.Name] = true
				}
				if i < len(n.Rhs) && len(n.Lhs) == len(n.Rhs) {
					if lit, ok := n.Rhs[i].(*ast.FuncLit); ok && sc.names[id.Name] {
						sc.lits[id.Name] = append(sc.lits[id.Name], lit)
					}
				}
			}
		case *ast.ValueSpec:
			for i, id := range n.Names {
				sc.names[id.Name] = true
				if i < len(n.Values) {
					if lit, ok := n.Values[i].(*ast.FuncLit); ok {
						sc.lits[id.Name] = append(sc.lits[id.Name], lit)
					}
				}
			}
		case *ast.RangeStmt:
			for _, e := range []ast.Expr{n.Key, n.Value} {
				if id, ok := e.(*ast.Ident); ok && n.Tok == token.DEFINE {
					sc.names[id.Name] = true
				}
			}
		}
		return true
	})
	return sc
}

type spaGateFunc struct {
	file string
	body *ast.BlockStmt
}

type spaSerializerGate struct {
	fset  *token.FileSet
	files map[string]*ast.File
	// funcs: top-level functions by name. methods: methods of client types by
	// method name. foreign: method names that a type outside the client also
	// declares (a call x.M() with such an M cannot be told apart, so it is
	// not followed: s.peer.finish() is the websocket peer's, not a render's).
	funcs   map[string][]spaGateFunc
	methods map[string][]spaGateFunc
	foreign map[string]bool
	// hooks: a function-valued variable or field ("spaDispatch", "change")
	// and the function values assigned to it in the client.
	hooks    map[string][]ast.Expr
	hookFile map[ast.Expr]string
	seeds    map[string]bool
	// scope: the local names of the function a body belongs to (a local
	// closure `finish := func…` is not the top-level finish).
	scope    map[*ast.BlockStmt]*spaGateScope
	memo     map[*ast.BlockStmt]int // 0 unknown, 1 visiting, 2 clean, 3 touches
	why      map[*ast.BlockStmt]string
	sites    int
	siteKeys map[string]bool
}

// spaIsClientFile reports whether a runtime file is compiled into the Sky.Spa
// wasm client and belongs to it: a file the js/wasm build includes that is
// either tagged for js/wasm or a portable spa_* file.
func spaIsClientFile(name string, src []byte) bool {
	if strings.HasSuffix(name, "_test.go") || !strings.HasSuffix(name, ".go") {
		return false
	}
	tagged := false
	for _, line := range strings.Split(string(src), "\n") {
		line = strings.TrimSpace(line)
		if strings.HasPrefix(line, "package ") {
			break
		}
		if !constraint.IsGoBuild(line) {
			continue
		}
		expr, err := constraint.Parse(line)
		if err != nil {
			return false
		}
		if !expr.Eval(func(tag string) bool { return tag == "js" || tag == "wasm" }) {
			return false
		}
		tagged = strings.Contains(line, "js") || strings.Contains(line, "wasm")
	}
	if strings.HasSuffix(name, "_notjs.go") {
		return false
	}
	return tagged || strings.HasPrefix(name, "spa_") || strings.HasSuffix(name, "_wasm.go") || strings.HasSuffix(name, "_js.go")
}

func newSpaSerializerGate(fset *token.FileSet, files map[string]*ast.File) *spaSerializerGate {
	g := &spaSerializerGate{
		fset: fset, files: files,
		funcs: map[string][]spaGateFunc{}, hooks: map[string][]ast.Expr{},
		hookFile: map[ast.Expr]string{}, seeds: map[string]bool{},
		scope: map[*ast.BlockStmt]*spaGateScope{}, methods: map[string][]spaGateFunc{},
		foreign: map[string]bool{},
		memo:    map[*ast.BlockStmt]int{}, why: map[*ast.BlockStmt]string{},
	}
	for _, s := range spaLoopState {
		g.seeds[s] = true
	}
	for name, f := range files {
		for _, d := range f.Decls {
			switch d := d.(type) {
			case *ast.FuncDecl:
				if d.Body != nil {
					if d.Recv != nil {
						g.methods[d.Name.Name] = append(g.methods[d.Name.Name], spaGateFunc{name, d.Body})
					} else {
						g.funcs[d.Name.Name] = append(g.funcs[d.Name.Name], spaGateFunc{name, d.Body})
					}
					sc := newSpaGateScope(d)
					g.scope[d.Body] = sc
					ast.Inspect(d.Body, func(n ast.Node) bool {
						if lit, ok := n.(*ast.FuncLit); ok {
							g.scope[lit.Body] = sc
						}
						return true
					})
				}
			case *ast.GenDecl:
				for _, sp := range d.Specs {
					vs, ok := sp.(*ast.ValueSpec)
					if !ok {
						continue
					}
					for i, n := range vs.Names {
						if i < len(vs.Values) {
							g.addHook(n.Name, vs.Values[i], name)
						}
					}
				}
			}
		}
		ast.Inspect(f, func(n ast.Node) bool {
			as, ok := n.(*ast.AssignStmt)
			if !ok || len(as.Lhs) != len(as.Rhs) {
				return true
			}
			for i, l := range as.Lhs {
				switch l := l.(type) {
				case *ast.Ident:
					g.addHook(l.Name, as.Rhs[i], name)
				case *ast.SelectorExpr:
					g.addHook(l.Sel.Name, as.Rhs[i], name)
				}
			}
			return true
		})
	}
	return g
}

// addHook records a function value assigned to a variable or field.
func (g *spaSerializerGate) addHook(name string, v ast.Expr, file string) {
	switch v := v.(type) {
	case *ast.FuncLit:
		g.hooks[name] = append(g.hooks[name], v)
		g.hookFile[v] = file
	case *ast.Ident:
		if _, ok := g.funcs[v.Name]; ok || v.Name != name {
			g.hooks[name] = append(g.hooks[name], v)
			g.hookFile[v] = file
		}
	}
}

// isSerializerCall reports a call whose arguments run inside the serializer.
func isSerializerCall(c *ast.CallExpr) bool {
	switch f := c.Fun.(type) {
	case *ast.SelectorExpr:
		if x, ok := f.X.(*ast.Ident); ok && x.Name == "spaAfterIdle" {
			return f.Sel.Name == "entry" || f.Sel.Name == "after"
		}
	case *ast.Ident:
		return f.Name == "spaDispatchThrough"
	}
	return false
}

// touches reports whether body reaches loop state outside the serializer,
// and how.
func (g *spaSerializerGate) touches(body *ast.BlockStmt) (bool, string) {
	switch g.memo[body] {
	case 1, 2:
		return false, "" // a cycle is decided by its other paths
	case 3:
		return true, g.why[body]
	}
	g.memo[body] = 1
	found, why := g.scan(body, g.scope[body])
	if found {
		g.memo[body] = 3
		g.why[body] = why
	} else {
		g.memo[body] = 2
	}
	return found, why
}

// scan walks n, skipping serializer arguments and nested function literals
// that are themselves concurrent sites (they are checked as sites).
func (g *spaSerializerGate) scan(n ast.Node, sc *spaGateScope) (bool, string) {
	found, why := false, ""
	ast.Inspect(n, func(x ast.Node) bool {
		if found {
			return false
		}
		switch x := x.(type) {
		case *ast.GoStmt:
			return false // a site of its own
		case *ast.CallExpr:
			if isSerializerCall(x) {
				return false // its arguments run inside the serializer
			}
			if spaSiteKind(x) != "" {
				return false // a callback: a site of its own
			}
			name, cands := "", []spaGateFunc(nil)
			switch f := x.Fun.(type) {
			case *ast.Ident:
				if sc != nil && sc.names[f.Name] {
					// A local closure: its own body, never a top-level name.
					for _, lit := range sc.lits[f.Name] {
						if t, w := g.touches(lit.Body); t {
							found, why = true, "calls local "+f.Name+" ("+w+")"
							return false
						}
					}
					return true
				}
				name, cands = f.Name, g.funcs[f.Name]
			case *ast.SelectorExpr:
				if id, ok := f.X.(*ast.Ident); ok && g.seeds[id.Name] && (sc == nil || !sc.names[id.Name]) {
					found, why = true, "uses "+id.Name
					return false
				}
				name = f.Sel.Name
				if !g.foreign[name] {
					cands = g.methods[name]
				}
			}
			if g.seeds[name] {
				found, why = true, "calls "+name
				return false
			}
			for _, fn := range cands {
				if t, w := g.touches(fn.body); t {
					found, why = true, "calls "+name+" ("+w+")"
					return false
				}
			}
			for _, h := range g.hooks[name] {
				if t, w := g.hookTouches(h); t {
					found, why = true, "calls hook "+name+" ("+w+")"
					return false
				}
			}
		case *ast.SelectorExpr:
			if id, ok := x.X.(*ast.Ident); ok && g.seeds[id.Name] {
				found, why = true, "uses "+id.Name
				return false
			}
			ast.Inspect(x.X, func(y ast.Node) bool {
				if found {
					return false
				}
				if c, ok := y.(*ast.CallExpr); ok {
					if t, w := g.scan(c, sc); t {
						found, why = true, w
					}
					return false
				}
				return true
			})
			return false // never the field name
		case *ast.Ident:
			if g.seeds[x.Name] && (sc == nil || !sc.names[x.Name]) {
				found, why = true, "uses "+x.Name
				return false
			}
		}
		return true
	})
	return found, why
}

func (g *spaSerializerGate) hookTouches(h ast.Expr) (bool, string) {
	switch h := h.(type) {
	case *ast.FuncLit:
		return g.touches(h.Body)
	case *ast.Ident:
		if g.seeds[h.Name] {
			return true, "is " + h.Name
		}
		for _, fn := range g.funcs[h.Name] {
			if t, w := g.touches(fn.body); t {
				return true, h.Name + ": " + w
			}
		}
	}
	return false, ""
}

// callsFuncParam reports a callback that calls a function-typed parameter of
// the function that built it, outside the serializer: the gate cannot see
// what that runs (spaInstallRecovery's `on(target, name, f)` once called f
// bare from every page lifecycle event).
func (g *spaSerializerGate) callsFuncParam(body *ast.BlockStmt) (bool, string) {
	sc := g.scope[body]
	if sc == nil {
		return false, ""
	}
	found, why := false, ""
	ast.Inspect(body, func(x ast.Node) bool {
		if found {
			return false
		}
		switch x := x.(type) {
		case *ast.GoStmt, *ast.FuncLit:
			return false
		case *ast.CallExpr:
			if isSerializerCall(x) || spaSiteKind(x) != "" {
				return false
			}
			if id, ok := x.Fun.(*ast.Ident); ok && sc.funcParams[id.Name] {
				found, why = true, "calls the function parameter "+id.Name+", which the gate cannot resolve"
				return false
			}
		}
		return true
	})
	return found, why
}

// spaSiteKind names a concurrent callback site, "" for any other call.
func spaSiteKind(c *ast.CallExpr) string {
	switch f := c.Fun.(type) {
	case *ast.SelectorExpr:
		if x, ok := f.X.(*ast.Ident); ok {
			switch {
			case x.Name == "js" && f.Sel.Name == "FuncOf":
				return "js.FuncOf"
			case x.Name == "time" && f.Sel.Name == "AfterFunc":
				return "time.AfterFunc"
			}
		}
	case *ast.Ident:
		if f.Name == "goRecovered" {
			return "goRecovered"
		}
	}
	return ""
}

// check walks every concurrent site of every client file.
func (g *spaSerializerGate) check() []spaSerializerFinding {
	var out []spaSerializerFinding
	names := make([]string, 0, len(g.files))
	for n := range g.files {
		names = append(names, n)
	}
	sort.Strings(names)
	for _, name := range names {
		f := g.files[name]
		for _, d := range f.Decls {
			encl := ""
			var root ast.Node = d
			switch d := d.(type) {
			case *ast.FuncDecl:
				encl = d.Name.Name
				if d.Recv != nil && len(d.Recv.List) > 0 {
					encl = spaRecvName(d.Recv.List[0].Type) + "." + encl
				}
			case *ast.GenDecl:
				for _, sp := range d.Specs {
					if vs, ok := sp.(*ast.ValueSpec); ok && len(vs.Names) > 0 {
						encl = vs.Names[0].Name
					}
				}
			}
			ast.Inspect(root, func(x ast.Node) bool {
				var kind string
				var target ast.Expr
				switch x := x.(type) {
				case *ast.GoStmt:
					kind, target = "go", x.Call.Fun
					if lit, ok := target.(*ast.FuncLit); ok {
						target = lit
					}
				case *ast.CallExpr:
					kind = spaSiteKind(x)
					if kind == "" {
						return true
					}
					target = x.Args[len(x.Args)-1]
				default:
					return true
				}
				g.sites++
				key := name + ":" + encl + ":" + kind
				if g.siteKeys == nil {
					g.siteKeys = map[string]bool{}
				}
				g.siteKeys[key] = true
				pos := g.fset.Position(x.Pos()).String()
				if t, why := g.siteTouches(target); t {
					if _, ok := spaSerializerAllowed[key]; !ok {
						out = append(out, spaSerializerFinding{key, pos, why})
					}
				}
				return true
			})
		}
	}
	return out
}

func spaRecvName(e ast.Expr) string {
	switch e := e.(type) {
	case *ast.StarExpr:
		return spaRecvName(e.X)
	case *ast.Ident:
		return e.Name
	}
	return "?"
}

// siteTouches resolves a site's function value and reports whether running
// it reaches loop state outside the serializer. A value the gate cannot see
// (a parameter, a field) counts as reaching it.
func (g *spaSerializerGate) siteTouches(target ast.Expr) (bool, string) {
	switch t := target.(type) {
	case *ast.FuncLit:
		if ok, why := g.touches(t.Body); ok {
			return true, why
		}
		return g.callsFuncParam(t.Body)
	case *ast.Ident:
		if fns := g.funcs[t.Name]; len(fns) > 0 {
			for _, fn := range fns {
				if ok, why := g.touches(fn.body); ok {
					return true, "runs " + t.Name + ": " + why
				}
			}
			return false, ""
		}
		if hs := g.hooks[t.Name]; len(hs) > 0 {
			for _, h := range hs {
				if ok, why := g.hookTouches(h); ok {
					return true, "runs " + t.Name + ": " + why
				}
			}
			return false, ""
		}
		return true, "runs " + t.Name + ", a function value the gate cannot resolve"
	case *ast.SelectorExpr:
		if g.foreign[t.Sel.Name] {
			return true, "runs " + t.Sel.Name + ", a method the gate cannot resolve"
		}
		for _, fn := range g.methods[t.Sel.Name] {
			if ok, why := g.touches(fn.body); ok {
				return true, "runs " + t.Sel.Name + ": " + why
			}
		}
		return false, ""
	}
	return true, "a function value the gate cannot resolve"
}

func spaGateParseDir(t *testing.T, dir string) (*token.FileSet, map[string]*ast.File, map[string]bool) {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	fset := token.NewFileSet()
	files := map[string]*ast.File{}
	foreign := map[string]bool{}
	for _, e := range entries {
		src, err := os.ReadFile(filepath.Join(dir, e.Name()))
		if err != nil || !strings.HasSuffix(e.Name(), ".go") || strings.HasSuffix(e.Name(), "_test.go") {
			continue
		}
		if !spaIsClientFile(e.Name(), src) {
			// Another runtime file: only its method names matter.
			if f, err := parser.ParseFile(token.NewFileSet(), e.Name(), src, parser.SkipObjectResolution); err == nil {
				for _, d := range f.Decls {
					if fd, ok := d.(*ast.FuncDecl); ok && fd.Recv != nil {
						foreign[fd.Name.Name] = true
					}
				}
			}
			continue
		}
		f, err := parser.ParseFile(fset, e.Name(), src, parser.SkipObjectResolution)
		if err != nil {
			t.Fatal(err)
		}
		files[e.Name()] = f
	}
	return fset, files, foreign
}

func TestSpaSerializerGateNoClientSiteBypassesTheSerializer(t *testing.T) {
	dir := "."
	if d := os.Getenv("SKY_SPA_SERIALIZER_GATE_DIR"); d != "" {
		dir = d
	}
	fset, files, foreign := spaGateParseDir(t, dir)
	for _, must := range []string{"live_wasm.go", "dom_render_wasm.go", "spa_rpcqueue.go", "spa_after_idle.go", "http_wasm.go", "spa_perform.go"} {
		if files[must] == nil {
			t.Fatalf("the client file set lost %s: the gate would read nothing", must)
		}
	}
	g := newSpaSerializerGate(fset, files)
	g.foreign = foreign
	// Every loop-state name must still exist, or a rename empties the gate.
	declared := map[string]bool{}
	for _, f := range files {
		for _, d := range f.Decls {
			switch d := d.(type) {
			case *ast.FuncDecl:
				declared[d.Name.Name] = true
			case *ast.GenDecl:
				for _, sp := range d.Specs {
					if vs, ok := sp.(*ast.ValueSpec); ok {
						for _, n := range vs.Names {
							declared[n.Name] = true
						}
					}
				}
			}
		}
	}
	for _, s := range spaLoopState {
		if !declared[s] {
			t.Errorf("loop-state name %s is not declared in the client: update spaLoopState", s)
		}
	}
	findings := g.check()
	// The client has dozens of callbacks and goroutines; far fewer means the
	// walk stopped seeing them.
	if g.sites < 40 {
		t.Fatalf("the gate saw only %d concurrent sites", g.sites)
	}
	for k := range spaSerializerAllowed {
		if !g.siteKeys[k] {
			t.Errorf("spaSerializerAllowed names %s, which is no longer a site: remove it", k)
		}
	}
	if len(findings) > 0 {
		var b strings.Builder
		for _, f := range findings {
			fmt.Fprintf(&b, "\n  %s  [%s]  %s", f.pos, f.key, f.why)
		}
		t.Fatalf("%d client sites reach loop state outside spaAfterIdle.entry / after / spaDispatchThrough (spa_after_idle.go). Wrap the loop work in spaAfterIdle.entry, or add a reasoned spaSerializerAllowed entry:%s", len(findings), b.String())
	}
	t.Logf("%d concurrent client sites, all serialized or allowed", g.sites)
}

// The gate's falsifier: a bare goroutine that steps, a callback that writes
// the model and a callback that calls a helper that drains are found; the same
// work inside spaAfterIdle.entry is not.
func TestSpaSerializerGateFindsABypass(t *testing.T) {
	src := `package rt
import ("syscall/js"; "time")
var spaModel any
var spaSch *spaSched
func step(m any) {}
func helper() { spaSch.drain(step) }
func badGo() { go func() { step(nil) }() }
func badCallback() { js.FuncOf(func(this js.Value, a []js.Value) any { spaModel = 1; return nil }) }
func badHelper() { js.FuncOf(func(this js.Value, a []js.Value) any { helper(); return nil }) }
func badTimer() { time.AfterFunc(0, helper) }
func badHook() { go spaHook() }
var spaHook = func() { helper() }
func good() {
	go func() { spaAfterIdle.entry(func() { step(nil) }) }()
	js.FuncOf(func(this js.Value, a []js.Value) any { spaAfterIdle.entry(helper); return nil })
	go func() { spaDispatchThrough(spaAfterIdle, spaSch, 1, nil, step) }()
}
`
	fset := token.NewFileSet()
	f, err := parser.ParseFile(fset, "spa_fake.go", src, parser.SkipObjectResolution)
	if err != nil {
		t.Fatal(err)
	}
	g := newSpaSerializerGate(fset, map[string]*ast.File{"spa_fake.go": f})
	got := map[string]bool{}
	for _, fd := range g.check() {
		got[fd.key] = true
	}
	want := []string{
		"spa_fake.go:badGo:go", "spa_fake.go:badCallback:js.FuncOf",
		"spa_fake.go:badHelper:js.FuncOf", "spa_fake.go:badTimer:time.AfterFunc",
		"spa_fake.go:badHook:go",
	}
	for _, w := range want {
		if !got[w] {
			t.Errorf("the gate missed %s (found %v)", w, got)
		}
	}
	if got["spa_fake.go:good:go"] || got["spa_fake.go:good:js.FuncOf"] {
		t.Errorf("the gate flagged serialized work: %v", got)
	}
}
