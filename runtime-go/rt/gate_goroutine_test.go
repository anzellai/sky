package rt

// gate_goroutine_test.go — every goroutine the runtime starts recovers a
// panic (v0.33.0 P15a2).
//
// A panic that unwinds to the top of a goroutine ends the whole Go process,
// whatever the goroutine that started it does: Go has no cross-goroutine
// recover. One unguarded `go` statement in a background loop, a stream
// reader or a child-process waiter therefore turns any panic on that path
// into the death of the server and every session it holds.
//
// The gate parses every non-test Go file under runtime-go/ (rt and its
// subpackages, cmd/, and the js/wasm files whatever their build tag) and
// classifies each `go` statement. A statement passes when the goroutine it
// starts recovers before it can run anything that may panic:
//
//   - `go func() { defer …recover()…; … }()` — a function literal whose
//     statement list opens with defers and one of them recovers. Statements
//     before the recovering defer must themselves be defers, since anything
//     else runs unprotected.
//   - `go f(…)` / `go x.m(…)` where every function or method of that name in
//     the same package has that shape.
//   - `go periodic.Every(…)` / `go periodic.Guard(…)`, which recover per
//     cycle (rt/periodic).
//
// A recover counts only where Go honours it: called DIRECTLY by the deferred
// function. `defer func() { helper() }()` with the recover inside `helper`
// recovers nothing (recover returns nil there), so the gate does not accept
// it; `defer helper()` with the recover in `helper`'s own body does.
//
// The runtime's own launchers (goSky / goSkyWith / goSkyFrom in task_go.go,
// goRecovered in go_recovered.go, safeGo in tui_safety.go) pass by the same
// rule, so a call through one of them is a call, not a `go` statement, and
// needs no entry here.
//
// Anything else is an offender, unless it is in goroutineAllowed with the
// reason it cannot panic or must not be recovered. A stale entry fails too.

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/printer"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"
	"time"
)

// goroutineAllowed — `go` statements that start an unrecovered goroutine on
// purpose. Keyed "<file>:<enclosing func>:<callee>". Each entry states why.
var goroutineAllowed = map[string]string{}

type goStmtSite struct {
	key  string // file:func:callee
	pos  string // file:line, for the message
	ok   bool
	why  string // why it failed
	pkg  string
	stmt *ast.GoStmt
}

type goGateFunc struct {
	body *ast.BlockStmt
}

// goGatePkg indexes one package directory: every function and method body by
// name, and the names whose own body calls recover() directly (recover
// helpers usable as `defer helper()`).
type goGatePkg struct {
	funcs          map[string][]*ast.BlockStmt
	methods        map[string][]*ast.BlockStmt // "Type.name"
	recoverHelpers map[string]bool
}

// scanGoroutines parses the given files (path → source; a nil source reads
// the file) grouped by package directory and classifies every go statement.
func scanGoroutines(t *testing.T, root string, files map[string][]byte) []goStmtSite {
	t.Helper()
	fset := token.NewFileSet()
	type parsed struct {
		rel string
		dir string
		f   *ast.File
	}
	var all []parsed
	pkgs := map[string]*goGatePkg{}
	names := make([]string, 0, len(files))
	for p := range files {
		names = append(names, p)
	}
	sort.Strings(names)
	for _, path := range names {
		var src any
		if files[path] != nil {
			src = files[path]
		}
		f, err := parser.ParseFile(fset, path, src, 0)
		if err != nil {
			t.Fatalf("parse %s: %v", path, err)
		}
		rel, _ := filepath.Rel(root, path)
		dir := filepath.Dir(rel)
		all = append(all, parsed{rel: rel, dir: dir, f: f})
		pk := pkgs[dir]
		if pk == nil {
			pk = &goGatePkg{funcs: map[string][]*ast.BlockStmt{}, methods: map[string][]*ast.BlockStmt{}, recoverHelpers: map[string]bool{}}
			pkgs[dir] = pk
		}
		for _, d := range f.Decls {
			fd, ok := d.(*ast.FuncDecl)
			if !ok || fd.Body == nil {
				continue
			}
			pk.funcs[fd.Name.Name] = append(pk.funcs[fd.Name.Name], fd.Body)
			if rt := recvTypeName(fd); rt != "" {
				k := rt + "." + fd.Name.Name
				pk.methods[k] = append(pk.methods[k], fd.Body)
			}
			if callsRecoverDirectly(fd.Body) {
				pk.recoverHelpers[fd.Name.Name] = true
			}
		}
	}

	var sites []goStmtSite
	for _, p := range all {
		pk := pkgs[p.dir]
		for _, d := range p.f.Decls {
			fd, ok := d.(*ast.FuncDecl)
			if !ok || fd.Body == nil {
				continue
			}
			ast.Inspect(fd.Body, func(n ast.Node) bool {
				gs, ok := n.(*ast.GoStmt)
				if !ok {
					return true
				}
				callee := exprText(fset, gs.Call.Fun)
				if _, lit := gs.Call.Fun.(*ast.FuncLit); lit {
					callee = "func literal"
				}
				site := goStmtSite{
					key:  fmt.Sprintf("%s:%s:%s", filepath.ToSlash(p.rel), fd.Name.Name, callee),
					pos:  fmt.Sprintf("%s:%d", filepath.ToSlash(p.rel), fset.Position(gs.Pos()).Line),
					pkg:  p.dir,
					stmt: gs,
				}
				site.ok, site.why = goStmtRecovers(gs, pk, fd)
				sites = append(sites, site)
				return true
			})
		}
	}
	return sites
}

func exprText(fset *token.FileSet, e ast.Expr) string {
	var b strings.Builder
	_ = printer.Fprint(&b, fset, e)
	return b.String()
}

// goStmtRecovers reports whether the goroutine `gs` starts recovers a panic.
func goStmtRecovers(gs *ast.GoStmt, pk *goGatePkg, encl *ast.FuncDecl) (bool, string) {
	switch fn := gs.Call.Fun.(type) {
	case *ast.FuncLit:
		if bodyOpensWithRecover(fn.Body, pk) {
			return true, ""
		}
		return false, "the function literal does not open with a recovering defer"
	case *ast.SelectorExpr:
		if x, ok := fn.X.(*ast.Ident); ok && x.Name == "periodic" &&
			(fn.Sel.Name == "Every" || fn.Sel.Name == "Guard") {
			return true, ""
		}
		if x, ok := fn.X.(*ast.Ident); ok {
			if typ := localTypeOf(x.Name, encl); typ != "" {
				if bodies := pk.methods[typ+"."+fn.Sel.Name]; len(bodies) > 0 {
					return bodiesRecover(typ+"."+fn.Sel.Name, bodies, pk)
				}
			}
		}
		return namedRecovers(fn.Sel.Name, pk)
	case *ast.Ident:
		if pk != nil && (fn.Name == "Every" || fn.Name == "Guard") && pk.funcs["Guard"] != nil && pk.funcs["Every"] != nil {
			return true, "" // inside rt/periodic itself
		}
		return namedRecovers(fn.Name, pk)
	}
	return false, "the callee is not a function literal or a named function of this package"
}

func namedRecovers(name string, pk *goGatePkg) (bool, string) {
	bodies := pk.funcs[name]
	if len(bodies) == 0 {
		return false, fmt.Sprintf("%s is not a function of this package, so nothing proves it recovers", name)
	}
	return bodiesRecover(name, bodies, pk)
}

func bodiesRecover(name string, bodies []*ast.BlockStmt, pk *goGatePkg) (bool, string) {
	for _, b := range bodies {
		if !bodyOpensWithRecover(b, pk) {
			return false, fmt.Sprintf("%s does not open with a recovering defer", name)
		}
	}
	return true, ""
}

// recvTypeName is the base type name of a method's receiver ("" for a
// function).
func recvTypeName(fd *ast.FuncDecl) string {
	if fd.Recv == nil || len(fd.Recv.List) == 0 {
		return ""
	}
	return baseTypeName(fd.Recv.List[0].Type)
}

func baseTypeName(e ast.Expr) string {
	switch t := e.(type) {
	case *ast.StarExpr:
		return baseTypeName(t.X)
	case *ast.Ident:
		return t.Name
	case *ast.IndexExpr:
		return baseTypeName(t.X)
	case *ast.IndexListExpr:
		return baseTypeName(t.X)
	case *ast.UnaryExpr:
		return baseTypeName(t.X)
	case *ast.CompositeLit:
		return baseTypeName(t.Type)
	}
	return ""
}

// localTypeOf finds the type of a variable named `name` in the enclosing
// function: its receiver, a parameter, `var name T`, or `name := T{…}` /
// `&T{…}`. "" when it cannot tell; the caller then requires every method of
// that name in the package to recover.
func localTypeOf(name string, fd *ast.FuncDecl) string {
	if fd == nil {
		return ""
	}
	fields := []*ast.FieldList{fd.Recv, fd.Type.Params}
	for _, fl := range fields {
		if fl == nil {
			continue
		}
		for _, f := range fl.List {
			for _, n := range f.Names {
				if n.Name == name {
					return baseTypeName(f.Type)
				}
			}
		}
	}
	typ := ""
	ast.Inspect(fd.Body, func(n ast.Node) bool {
		if typ != "" {
			return false
		}
		switch s := n.(type) {
		case *ast.AssignStmt:
			for i, l := range s.Lhs {
				if id, ok := l.(*ast.Ident); ok && id.Name == name && i < len(s.Rhs) && len(s.Lhs) == len(s.Rhs) {
					typ = baseTypeName(s.Rhs[i])
				}
			}
		case *ast.ValueSpec:
			for _, n := range s.Names {
				if n.Name == name && s.Type != nil {
					typ = baseTypeName(s.Type)
				}
			}
		}
		return true
	})
	return typ
}

// bodyOpensWithRecover: the statement list opens with defers, and one of
// them recovers, before any other statement.
func bodyOpensWithRecover(body *ast.BlockStmt, pk *goGatePkg) bool {
	if body == nil {
		return false
	}
	for _, s := range body.List {
		d, ok := s.(*ast.DeferStmt)
		if !ok {
			return false
		}
		if deferRecovers(d, pk) {
			return true
		}
	}
	return false
}

// deferRecovers: the deferred function itself calls recover().
func deferRecovers(d *ast.DeferStmt, pk *goGatePkg) bool {
	switch fn := d.Call.Fun.(type) {
	case *ast.FuncLit:
		return callsRecoverDirectly(fn.Body)
	case *ast.Ident:
		return pk != nil && pk.recoverHelpers[fn.Name]
	case *ast.SelectorExpr:
		return pk != nil && pk.recoverHelpers[fn.Sel.Name]
	}
	return false
}

// callsRecoverDirectly: body calls recover() outside any nested literal.
func callsRecoverDirectly(body *ast.BlockStmt) bool {
	found := false
	ast.Inspect(body, func(n ast.Node) bool {
		if found {
			return false
		}
		if lit, ok := n.(*ast.FuncLit); ok && lit.Body != body {
			return false
		}
		if c, ok := n.(*ast.CallExpr); ok {
			if id, ok := c.Fun.(*ast.Ident); ok && id.Name == "recover" && len(c.Args) == 0 {
				found = true
			}
		}
		return true
	})
	return found
}

// runtimeGoFiles lists every non-test .go file under runtime-go/.
func runtimeGoFiles(t *testing.T) (string, map[string][]byte) {
	t.Helper()
	root := runtimeGoRoot(t)
	files := map[string][]byte{}
	err := filepath.Walk(root, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		if info.IsDir() {
			if _, skip := excludedDirs[info.Name()]; skip || info.Name() == "testdata" {
				return filepath.SkipDir
			}
			return nil
		}
		if strings.HasSuffix(path, ".go") && !strings.HasSuffix(path, "_test.go") {
			files[path] = nil
		}
		return nil
	})
	if err != nil {
		t.Fatalf("walk %s: %v", root, err)
	}
	return root, files
}

// TestEveryGoroutineRecovers — the gate.
func TestEveryGoroutineRecovers(t *testing.T) {
	root, files := runtimeGoFiles(t)
	sites := scanGoroutines(t, root, files)
	if len(sites) < 50 {
		t.Fatalf("found only %d go statements under %s; the scan is broken", len(sites), root)
	}
	var bad []string
	for _, s := range sites {
		if s.ok {
			continue
		}
		if _, ok := goroutineAllowed[s.key]; ok {
			continue
		}
		bad = append(bad, fmt.Sprintf("%s  (%s)  %s", s.pos, s.key, s.why))
	}
	sort.Strings(bad)
	if len(bad) > 0 {
		t.Fatalf("%d goroutine(s) start without a recover; a panic in any of them ends the process.\n"+
			"Start it through goSky / goRecovered (rt), go periodic.Guard / periodic.Every (other packages),\n"+
			"or open its body with `defer func() { if r := recover(); r != nil { … } }()`.\n"+
			"A goroutine that must not recover goes in goroutineAllowed with the reason.\n\n  %s",
			len(bad), strings.Join(bad, "\n  "))
	}
	t.Logf("%d go statements checked", len(sites))
}

// TestGoroutineAllowlistHasNoStaleEntries — an entry must still name an
// unrecovered go statement.
func TestGoroutineAllowlistHasNoStaleEntries(t *testing.T) {
	root, files := runtimeGoFiles(t)
	live := map[string]bool{}
	for _, s := range scanGoroutines(t, root, files) {
		if !s.ok {
			live[s.key] = true
		}
	}
	var stale []string
	for k, why := range goroutineAllowed {
		if strings.TrimSpace(why) == "" {
			stale = append(stale, k+" (no reason)")
		} else if !live[k] {
			stale = append(stale, k)
		}
	}
	sort.Strings(stale)
	if len(stale) > 0 {
		t.Fatalf("goroutineAllowed entries match no unrecovered go statement:\n  %s", strings.Join(stale, "\n  "))
	}
}

// TestGoroutineGateClassifier — the classifier on fixed fixtures, so a
// change to it that accepts an unguarded goroutine goes red here even when
// the tree happens to have none.
func TestGoroutineGateClassifier(t *testing.T) {
	const src = `package fx

import "periodic"

func helper() {
	if r := recover(); r != nil {
	}
}

func notHelper() { helper() }

func guarded() {
	defer func() { _ = recover() }()
	work()
}

func unguarded() { work() }

func late() {
	work()
	defer func() { _ = recover() }()
}

func work() {}

type A struct{}
type B struct{}

func (A) run() { defer helper(); work() }
func (*B) run() { work() }

func Methods(b *B) {
	a := &A{}
	go a.run()                                            // ok: A.run recovers
	go b.run()                                            // bad: B.run does not
}

func Sites() {
	go func() { work() }()                              // bad: no recover
	go func() { defer func() { _ = recover() }(); work() }() // ok
	go func() { defer helper(); work() }()                // ok: helper recovers directly
	go func() { defer func() { helper() }(); work() }()   // bad: recover not called by the deferred fn
	go func() { defer notHelper(); work() }()             // bad
	go guarded()                                          // ok
	go unguarded()                                        // bad
	go late()                                             // bad: work runs before the defer
	go periodic.Every(nil)                                // ok
	go external.Run()                                     // bad: not of this package
}
`
	root := "/fx"
	sites := scanGoroutines(t, root, map[string][]byte{"/fx/pkg/fx.go": []byte(src)})
	want := []bool{true, false, false, true, true, false, false, true, false, false, true, false} // Methods, then Sites
	if len(sites) != len(want) {
		t.Fatalf("got %d sites, want %d", len(sites), len(want))
	}
	for i, s := range sites {
		if s.ok != want[i] {
			t.Errorf("site %d (%s): ok=%v, want %v (%s)", i, s.pos, s.ok, want[i], s.why)
		}
	}
}

// TestGoRecoveredSurvivesPanic — the helpers recover for real: a panic in a
// goroutine started through goRecovered, or opening with
// recoverGoroutine, would otherwise end this test binary.
func TestGoRecoveredSurvivesPanic(t *testing.T) {
	done := make(chan struct{}, 2)
	goRecovered("gate test", func() {
		defer func() { done <- struct{}{} }()
		panic("planted")
	})
	go func() {
		defer recoverGoroutine("gate test")
		defer func() { done <- struct{}{} }()
		var m map[string]int
		m["x"] = 1 // nil map write
	}()
	for i := 0; i < 2; i++ {
		select {
		case <-done:
		case <-time.After(5 * time.Second):
			t.Fatal("goroutine did not finish")
		}
	}
}
