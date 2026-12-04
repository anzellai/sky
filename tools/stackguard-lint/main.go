// Command stackguard-lint checks that every runtime function that can take
// part in a recursion bounds its stack (v0.32.6 C4).
//
// Go stops the whole process with `fatal error: stack overflow` when a
// goroutine passes its stack cap, and no recover sees it. The runtime's stack
// byte guard (runtime-go/rt/stack_guard.go) turns that into the classified
// RecursionLimit panic, but only where it is called. This lint finds every
// place it must be called and fails when one is missing.
//
// It type-checks every package under runtime-go/rt (testdata excluded) for
// each target the runtime builds for (linux/amd64, darwin/arm64 with cgo,
// windows/amd64, js/wasm), so a file behind a build tag is checked too. A
// unit is a function declaration or a function literal (a closure is its own
// unit: it may run later, from anywhere). A unit needs a guard when
//
//   - it is a function declaration in a recursive group of the package's
//     call graph: direct calls, method calls, and interface calls resolved to
//     every method of the package that implements the interface;
//   - it calls a function value: a parameter, a local, a field, a method
//     value, the result of a call, reflect.Value.Call or CallSlice;
//   - it hands a function to another package (sort.Slice, sync.Once.Do,
//     strings.Map, ...), which may call it back.
//
// Every cycle of calls through runtime code passes such a unit, so a guard
// in each one bounds every recursion (rust/crates/lower/src/lower/rec_depth.rs
// makes the same argument for emitted code). A unit passes when its first
// statement is StackGuard() (package rt; rt.StackGuard() in emitted code),
// stackhi.Guard() (a package rt imports) or RecGuard(...), or when a `// sky:depth-bound <reason>` comment
// sits on the line of its `func` keyword or the line above it, stating why
// its depth is bounded.
//
// It also lists the calls into standard-library code that recurses over a
// value with no depth bound of its own: reflect.DeepEqual, encoding/gob,
// encoding/json and encoding/xml marshalling, text/template and html/template
// execution, and the fmt print family. A call passes when no argument can be
// deep (every argument's type is finite: no interface but error, no
// recursive type), or when a `// sky:depth-bound <reason>` comment sits on
// its line or the line above it.
//
// Usage:
//
//	stackguard-lint [-fix] [-v] <runtime-go dir>
//
// It also compiles the runtime for linux/amd64 with -S and reads every
// function's frame size (`locals=`): none may pass 64 KiB. The guard leaves
// 1/8 of the 512 MiB stack cap for the frames between two checks, so one
// frame of megabytes (an array local) would jump over it.
//
// A unit whose every indirect call is a call of its own parameter (a list
// kernel's `fn(x)`) carries no guard: every caller that hands it a function
// is guarded instead, so the kernel stays small enough for the Go inliner and
// its callback stays a direct call. The lint fails on a guard in such a unit.
//
// -fix inserts the missing guards (StackGuard() in rt, stackhi.Guard() with
// its import elsewhere) and gofmts the files; the stdlib calls are left for a
// person to judge. The exit status is 1 when an offender remains.
package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"go/ast"
	"go/format"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"sync"
)

const rtPath = "sky-app/rt"

// target is one build configuration the runtime is checked for.
type target struct {
	goos, goarch, cgo string
}

var targets = []target{
	{"linux", "amd64", "0"},
	{"darwin", "arm64", "1"},
	{"windows", "amd64", "0"},
	{"js", "wasm", "0"},
}

type listedPkg struct {
	ImportPath string
	Dir        string
	Export     string
	GoFiles    []string
	CgoFiles   []string
	Standard   bool
}

// finding is one offender, keyed by position so the same unit seen under
// several targets is reported once.
type finding struct {
	pos     token.Position
	pkgPath string
	kind    string // "guard" or "stdlib"
	what    string
	// For "guard": the offset of the body's opening brace, for -fix.
	lbrace int
	// For "stdlib": the deep arguments to wrap, for -fix.
	wraps []wrap
	// For "unneeded": the guard statement to remove, for -fix.
	stmt [2]int
}

// wrap is one argument to pass through Shallow: [start, end) offsets, and
// whether it is spread (`args...`).
type wrap struct {
	start, end int
	spread     bool
}

func main() {
	fix := flag.Bool("fix", false, "insert the missing guards")
	verbose := flag.Bool("v", false, "print per-target counts")
	flag.Parse()
	if flag.NArg() != 1 {
		fmt.Fprintln(os.Stderr, "usage: stackguard-lint [-fix] [-v] <runtime-go dir>")
		os.Exit(2)
	}
	root, err := filepath.Abs(flag.Arg(0))
	if err != nil {
		fail(err)
	}
	all := map[string]finding{}
	var mu sync.Mutex
	var wg sync.WaitGroup
	errs := make([]error, len(targets))
	for i, t := range targets {
		wg.Add(1)
		go func(i int, t target) {
			defer wg.Done()
			fs, n, err := checkTarget(root, t)
			if err != nil {
				errs[i] = fmt.Errorf("%s/%s: %w", t.goos, t.goarch, err)
				return
			}
			if *verbose {
				fmt.Fprintf(os.Stderr, "%s/%s: %d units, %d offenders\n", t.goos, t.goarch, n, len(fs))
			}
			mu.Lock()
			for _, f := range fs {
				all[fmt.Sprintf("%s:%d:%d:%s", f.pos.Filename, f.pos.Line, f.pos.Column, f.kind)] = f
			}
			mu.Unlock()
		}(i, t)
	}
	wg.Wait()
	for _, e := range errs {
		if e != nil {
			fail(e)
		}
	}
	list := make([]finding, 0, len(all))
	for _, f := range all {
		list = append(list, f)
	}
	sort.Slice(list, func(i, j int) bool {
		a, b := list[i].pos, list[j].pos
		if a.Filename != b.Filename {
			return a.Filename < b.Filename
		}
		return a.Offset < b.Offset
	})
	if *fix {
		if err := applyFixes(root, list); err != nil {
			fail(err)
		}
		fmt.Println("stackguard-lint: guards inserted; run again to check")
		return
	}
	frames, err := checkFrames(root)
	if err != nil {
		fail(err)
	}
	for _, f := range frames {
		fmt.Println(f)
	}
	guards, stdlib, unneeded := 0, 0, 0
	for _, f := range list {
		rel, _ := filepath.Rel(root, f.pos.Filename)
		fmt.Printf("%s:%d: %s\n", rel, f.pos.Line, f.what)
		switch f.kind {
		case "guard":
			guards++
		case "unneeded":
			unneeded++
		default:
			stdlib++
		}
	}
	fmt.Printf("STACKGUARD-LINT units-missing-a-guard=%d unbounded-stdlib-walks=%d frames-over-64KiB=%d guards-in-param-only-kernels=%d\n", guards, stdlib, len(frames), unneeded)
	if len(list) > 0 || len(frames) > 0 {
		os.Exit(1)
	}
}

// maxFrameBytes is the largest stack frame the stack guard allows for.
const maxFrameBytes = 64 << 10

// checkFrames compiles the runtime with -S and lists every function whose
// frame is larger than maxFrameBytes.
func checkFrames(root string) ([]string, error) {
	cmd := exec.Command("go", "build", "-gcflags="+rtPath+"/...=-S", "-o", os.DevNull, "./rt/...")
	cmd.Dir = root
	cmd.Env = append(os.Environ(), "GOOS=linux", "GOARCH=amd64", "CGO_ENABLED=0", "GOFLAGS=-mod=mod")
	stderr, err := cmd.StderrPipe()
	if err != nil {
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		return nil, err
	}
	var over []string
	seen := 0
	sc := bufio.NewScanner(stderr)
	sc.Buffer(make([]byte, 1<<20), 1<<26)
	var tail []string
	for sc.Scan() {
		line := sc.Text()
		if !strings.Contains(line, " STEXT ") {
			if len(tail) < 20 && !strings.HasPrefix(line, "\t") {
				tail = append(tail, line)
			}
			continue
		}
		i := strings.Index(line, " locals=0x")
		if i < 0 {
			continue
		}
		seen++
		var locals int
		if _, err := fmt.Sscanf(line[i+len(" locals=0x"):], "%x", &locals); err != nil {
			continue
		}
		if locals > maxFrameBytes {
			name := strings.Fields(line)[0]
			over = append(over, fmt.Sprintf("%s: a frame of %d bytes, over the %d-byte cap", name, locals, maxFrameBytes))
		}
	}
	if err := cmd.Wait(); err != nil {
		return nil, fmt.Errorf("go build -S: %v\n%s", err, strings.Join(tail, "\n"))
	}
	if seen == 0 {
		return nil, fmt.Errorf("go build -S printed no function frames")
	}
	sort.Strings(over)
	return over, nil
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "stackguard-lint:", err)
	os.Exit(2)
}

// goList runs `go list -json` for the runtime packages under one target.
func goList(root string, t target, cgo string, export bool) ([]listedPkg, error) {
	args := []string{"list", "-json", "-deps"}
	if export {
		args = append(args, "-export")
	}
	args = append(args, "./rt/...")
	cmd := exec.Command("go", args...)
	cmd.Dir = root
	cmd.Env = append(os.Environ(), "GOOS="+t.goos, "GOARCH="+t.goarch, "CGO_ENABLED="+cgo, "GOFLAGS=-mod=mod")
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		return nil, fmt.Errorf("go %s: %v\n%s", strings.Join(args, " "), err, stderr.String())
	}
	var pkgs []listedPkg
	dec := json.NewDecoder(bytes.NewReader(out))
	for {
		var p listedPkg
		if err := dec.Decode(&p); err == io.EOF {
			break
		} else if err != nil {
			return nil, err
		}
		pkgs = append(pkgs, p)
	}
	return pkgs, nil
}

// isRuntimePkg: a package of the runtime this lint checks. Two are left
// out: rt/stackhi (the guard itself), and rt/console_app, which is compiled
// Sky (scripts/regenerate-console.sh): the compiler places its guards
// (rust/crates/lower/src/lower/rec_depth.rs), and the eta-adapters codegen
// writes around a coerced function value are only ever called through a
// function value, so the frame that calls one is guarded.
func isRuntimePkg(p listedPkg) bool {
	return (p.ImportPath == rtPath || strings.HasPrefix(p.ImportPath, rtPath+"/")) &&
		!strings.Contains(p.ImportPath, "/testdata") &&
		p.ImportPath != rtPath+"/stackhi" && p.ImportPath != rtPath+"/console_app"
}

// checkTarget type-checks every runtime package for t and returns its
// offenders and the number of units seen.
func checkTarget(root string, t target) ([]finding, int, error) {
	// Export data for the imports: always without cgo (a cross build of a cgo
	// package needs a C toolchain; the cgo files themselves are type-checked
	// from source with "C" faked).
	exp, err := goList(root, t, "0", true)
	if err != nil {
		return nil, 0, err
	}
	exports := map[string]string{}
	for _, p := range exp {
		exports[p.ImportPath] = p.Export
	}
	files := exp
	if t.cgo != "0" {
		if files, err = goList(root, t, t.cgo, false); err != nil {
			return nil, 0, err
		}
	}
	var out []finding
	units := 0
	for _, p := range files {
		if !isRuntimePkg(p) {
			continue
		}
		fs, n, err := checkPkg(p, exports)
		if err != nil {
			return nil, 0, fmt.Errorf("%s: %w", p.ImportPath, err)
		}
		out = append(out, fs...)
		units += n
	}
	return out, units, nil
}

// unit is one function body.
type unit struct {
	name    string // FullName for a declaration, "" for a literal
	node    ast.Node
	body    *ast.BlockStmt
	funcPos token.Pos
}

func checkPkg(p listedPkg, exports map[string]string) ([]finding, int, error) {
	fset := token.NewFileSet()
	var files []*ast.File
	for _, name := range append(append([]string{}, p.GoFiles...), p.CgoFiles...) {
		f, err := parser.ParseFile(fset, filepath.Join(p.Dir, name), nil, parser.ParseComments)
		if err != nil {
			return nil, 0, err
		}
		files = append(files, f)
	}
	info := &types.Info{
		Types:      map[ast.Expr]types.TypeAndValue{},
		Defs:       map[*ast.Ident]types.Object{},
		Uses:       map[*ast.Ident]types.Object{},
		Selections: map[*ast.SelectorExpr]*types.Selection{},
	}
	var typeErrs []string
	missing := map[string]bool{}
	conf := types.Config{
		Importer: lenientImporter{importer.ForCompiler(fset, "gc", func(path string) (io.ReadCloser, error) {
			e, ok := exports[path]
			if !ok || e == "" {
				return nil, fmt.Errorf("no export data for %s", path)
			}
			return os.Open(e)
		}), missing},
		FakeImportC: true,
		Error: func(err error) {
			if len(typeErrs) < 5 {
				typeErrs = append(typeErrs, err.Error())
			}
		},
	}
	pkg, _ := conf.Check(p.ImportPath, fset, files, info)
	if len(typeErrs) > 0 && !onlyCgoErrors(typeErrs, missing) {
		return nil, 0, fmt.Errorf("type errors:\n  %s", strings.Join(typeErrs, "\n  "))
	}
	a := &analysis{fset: fset, info: info, pkg: pkg, files: files}
	return a.run()
}

// onlyCgoErrors: FakeImportC types every C.x as invalid, and a cgo package
// with no export data (a cross build without a C toolchain) is an empty
// stand-in, so expressions that use one fail to check. Those files are still
// walked: a call into such a package is a call into another package.
func onlyCgoErrors(errs []string, missing map[string]bool) bool {
	for _, e := range errs {
		if strings.Contains(e, "C.") || strings.Contains(e, "invalid") || strings.Contains(e, "cgo") {
			continue
		}
		ok := false
		for m := range missing {
			if strings.Contains(e, filepath.Base(m)) || strings.Contains(e, "undefined: ") {
				ok = true
			}
		}
		if !ok {
			return false
		}
	}
	return true
}

// lenientImporter stands in an empty package for an import with no export
// data (a cgo package of another OS), and records it.
type lenientImporter struct {
	types.Importer
	missing map[string]bool
}

func (l lenientImporter) Import(path string) (*types.Package, error) {
	p, err := l.Importer.Import(path)
	if err == nil {
		return p, nil
	}
	if !strings.Contains(err.Error(), "no export data") {
		return nil, err
	}
	l.missing[path] = true
	name := filepath.Base(path)
	if i := strings.LastIndexAny(name, "-."); i >= 0 {
		name = name[:i]
	}
	fake := types.NewPackage(path, name)
	fake.MarkComplete()
	return fake, nil
}

type analysis struct {
	fset  *token.FileSet
	info  *types.Info
	pkg   *types.Package
	files []*ast.File
	// comments by file: lines that carry a sky:depth-bound marker.
	bound map[string]map[int]bool
	// inline: function literals that run in their enclosing frame (an IIFE,
	// a deferred closure). goLit: the body of a `go func(){…}()`.
	inline, goLit map[*ast.FuncLit]bool
}

func (a *analysis) markers() {
	a.bound = map[string]map[int]bool{}
	for _, f := range a.files {
		name := a.fset.Position(f.Pos()).Filename
		lines := map[int]bool{}
		for _, cg := range f.Comments {
			for _, c := range cg.List {
				if strings.Contains(c.Text, "sky:depth-bound ") {
					lines[a.fset.Position(c.Pos()).Line] = true
				}
			}
		}
		a.bound[name] = lines
	}
}

// marked: a sky:depth-bound comment on pos's line or the line above.
func (a *analysis) marked(pos token.Pos) bool {
	p := a.fset.Position(pos)
	l := a.bound[p.Filename]
	return l[p.Line] || l[p.Line-1]
}

func (a *analysis) run() ([]finding, int, error) {
	a.markers()
	a.inline = map[*ast.FuncLit]bool{}
	a.goLit = map[*ast.FuncLit]bool{}
	var out []finding
	var units []unit
	for _, f := range a.files {
		for _, d := range f.Decls {
			fd, ok := d.(*ast.FuncDecl)
			if !ok || fd.Body == nil {
				continue
			}
			name := ""
			if obj, ok := a.info.Defs[fd.Name].(*types.Func); ok {
				name = obj.Origin().FullName()
			}
			units = append(units, unit{name: name, node: fd, body: fd.Body, funcPos: fd.Pos()})
		}
		ast.Inspect(f, func(n ast.Node) bool {
			switch n := n.(type) {
			case *ast.CallExpr:
				if fl, ok := ast.Unparen(n.Fun).(*ast.FuncLit); ok {
					a.inline[fl] = true // an IIFE runs in its caller's frame
				}
			case *ast.DeferStmt:
				if fl, ok := ast.Unparen(n.Call.Fun).(*ast.FuncLit); ok {
					a.inline[fl] = true // a deferred closure runs in its frame
				}
			case *ast.GoStmt:
				if fl, ok := ast.Unparen(n.Call.Fun).(*ast.FuncLit); ok {
					a.goLit[fl] = true // a new goroutine starts a new stack
				}
			case *ast.FuncLit:
				if !a.inline[n] && !a.goLit[n] {
					units = append(units, unit{node: n, body: n.Body, funcPos: n.Pos()})
				}
			}
			return true
		})
		ast.Inspect(f, func(n ast.Node) bool {
			if c, ok := n.(*ast.CallExpr); ok {
				a.stdlibCall(c, &out)
			}
			return true
		})
	}
	impls := a.methodIndex()
	graph := map[string]map[string]bool{}
	indirect := map[*ast.BlockStmt]string{}
	// paramOnly: every indirect call of the unit calls one of its own
	// parameters (List.map's `fn(x)`). Such a unit needs no guard of its own
	// when every caller that hands it a function is guarded instead: a caller
	// through a function value is (it makes an indirect call), emitted code
	// is (rec_depth.rs guards a call into the runtime with a function
	// argument), and a runtime caller is checked below. This keeps the small
	// list kernels inlinable, so their callback stays a direct call.
	paramOnly := map[*ast.BlockStmt]bool{}
	for _, u := range units {
		edges := map[string]bool{}
		params := a.paramObjs(u)
		only := true
		a.frame(u.body, func(c *ast.CallExpr, inGo bool) {
			if inGo {
				return
			}
			why := a.classify(c, edges, impls)
			if why == "" {
				return
			}
			if !a.callsParam(c, params) {
				only = false
			}
			if indirect[u.body] == "" {
				indirect[u.body] = why
			}
		})
		paramOnly[u.body] = indirect[u.body] != "" && only
		if u.name != "" {
			graph[u.name] = edges
		}
	}
	inGroup := sccMembers(graph)
	callerGuarded := map[string]bool{}
	for _, u := range units {
		if u.name != "" && paramOnly[u.body] && !inGroup[u.name] {
			callerGuarded[u.name] = true
		}
	}
	// A call that hands a function to a caller-guarded function of this
	// package needs a guard in the caller.
	handoff := map[*ast.BlockStmt]string{}
	for _, u := range units {
		a.frame(u.body, func(c *ast.CallExpr, inGo bool) {
			if inGo || handoff[u.body] != "" {
				return
			}
			fn, _ := a.calleeObj(c.Fun).(*types.Func)
			if fn == nil || fn.Pkg() != a.pkg || !callerGuarded[fn.Origin().FullName()] {
				return
			}
			if r := a.handoff(c, fn); r != "" {
				handoff[u.body] = r + ", which calls it with no guard of its own"
			}
		})
	}
	for _, u := range units {
		why := indirect[u.body]
		if paramOnly[u.body] && (u.name == "" || !inGroup[u.name]) {
			why = ""
		}
		if why == "" && u.name != "" && inGroup[u.name] {
			why = "is in a recursive group of the call graph"
		}
		if why == "" {
			why = handoff[u.body]
		}
		if why == "" {
			if g := a.openingGuard(u); g != nil && paramOnly[u.body] {
				out = append(out, finding{
					pos:     a.fset.Position(u.funcPos),
					pkgPath: a.pkg.Path(),
					kind:    "unneeded",
					what:    "calls only its own function parameters; its callers hold the guard",
					stmt:    [2]int{a.fset.Position(g.Pos()).Offset, a.fset.Position(g.End()).Offset},
				})
			}
			continue
		}
		if a.guarded(u) {
			continue
		}
		label := u.name
		if label == "" {
			label = "a function literal"
		}
		out = append(out, finding{
			pos:     a.fset.Position(u.funcPos),
			pkgPath: a.pkg.Path(),
			kind:    "guard",
			what:    fmt.Sprintf("%s %s and does not open with a stack guard", label, why),
			lbrace:  a.insertAt(u.body),
		})
	}
	return out, len(units), nil
}

// insertAt: the offset a guard goes after, for -fix: the opening brace, or
// the end of the leading defers.
func (a *analysis) insertAt(b *ast.BlockStmt) int {
	if n := leadingDefers(b); n > 0 {
		return a.fset.Position(b.List[n-1].End()).Offset - 1
	}
	return a.fset.Position(b.Lbrace).Offset
}

// paramObjs: the unit's parameters.
func (a *analysis) paramObjs(u unit) map[types.Object]bool {
	var ft *ast.FuncType
	switch n := u.node.(type) {
	case *ast.FuncDecl:
		ft = n.Type
	case *ast.FuncLit:
		ft = n.Type
	}
	out := map[types.Object]bool{}
	if ft == nil || ft.Params == nil {
		return out
	}
	for _, f := range ft.Params.List {
		for _, n := range f.Names {
			if o := a.info.Defs[n]; o != nil {
				out[o] = true
			}
		}
	}
	return out
}

// callsParam: the call's callee is one of the given parameters.
func (a *analysis) callsParam(c *ast.CallExpr, params map[types.Object]bool) bool {
	id, ok := ast.Unparen(c.Fun).(*ast.Ident)
	return ok && params[a.info.Uses[id]]
}

// guarded: the unit opens with a guard call or carries a depth-bound marker.
func (a *analysis) guarded(u unit) bool {
	return a.marked(u.funcPos) || a.openingGuard(u) != nil || a.opensWithRecGuard(u)
}

// openingGuard is the unit's first statement after its leading defers when
// it is a StackGuard() / rt.StackGuard() / stackhi.Guard() call. A defer
// runs nothing until the function returns, and a goroutine's recovering
// defer must come first (TestEveryGoroutineRecovers).
func (a *analysis) openingGuard(u unit) ast.Stmt {
	name := firstCallName(u)
	if name == "StackGuard" || name == "rt.StackGuard" || name == "stackhi.Guard" {
		return u.body.List[leadingDefers(u.body)]
	}
	return nil
}

// leadingDefers: how many defer statements open the block.
func leadingDefers(b *ast.BlockStmt) int {
	n := 0
	for n < len(b.List) {
		if _, ok := b.List[n].(*ast.DeferStmt); !ok {
			break
		}
		n++
	}
	return n
}

func (a *analysis) opensWithRecGuard(u unit) bool {
	name := firstCallName(u)
	return name == "RecGuard" || name == "rt.RecGuard"
}

// firstCallName names the function the unit's first statement calls.
func firstCallName(u unit) string {
	i := leadingDefers(u.body)
	if i >= len(u.body.List) {
		return ""
	}
	es, ok := u.body.List[i].(*ast.ExprStmt)
	if !ok {
		return ""
	}
	c, ok := es.X.(*ast.CallExpr)
	if !ok {
		return ""
	}
	switch fn := c.Fun.(type) {
	case *ast.Ident:
		return fn.Name
	case *ast.SelectorExpr:
		if x, ok := fn.X.(*ast.Ident); ok {
			return x.Name + "." + fn.Sel.Name
		}
	}
	return ""
}

// frame visits every call made in body's own frame: nested function
// literals are their own units and are not entered. inGo is true for the
// call of a `go` statement, which runs on a new goroutine's stack.
func (a *analysis) frame(body *ast.BlockStmt, visit func(*ast.CallExpr, bool)) {
	goCalls := map[*ast.CallExpr]bool{}
	ast.Inspect(body, func(n ast.Node) bool {
		switch n := n.(type) {
		case *ast.FuncLit:
			return a.inline[n]
		case *ast.GoStmt:
			goCalls[n.Call] = true
		case *ast.CallExpr:
			visit(n, goCalls[n])
		}
		return true
	})
}

// methodIndex: the package's concrete methods by name, for resolving an
// interface call to its possible callees.
func (a *analysis) methodIndex() map[string][]*types.Func {
	idx := map[string][]*types.Func{}
	scope := a.pkg.Scope()
	for _, name := range scope.Names() {
		tn, ok := scope.Lookup(name).(*types.TypeName)
		if !ok {
			continue
		}
		named, ok := tn.Type().(*types.Named)
		if !ok || types.IsInterface(named) {
			continue
		}
		for i := 0; i < named.NumMethods(); i++ {
			m := named.Method(i)
			idx[m.Name()] = append(idx[m.Name()], m)
		}
	}
	return idx
}

// classify a call: it adds the call-graph edges of a direct, method or
// interface call to edges, and returns why the call needs a guard in its
// frame ("" when it does not).
func (a *analysis) classify(c *ast.CallExpr, edges map[string]bool, impls map[string][]*types.Func) string {
	fun := ast.Unparen(c.Fun)
	if tv, ok := a.info.Types[fun]; ok && tv.IsType() {
		return "" // a conversion
	}
	if _, ok := fun.(*ast.FuncLit); ok {
		return "" // an IIFE: its body is part of this frame
	}
	// Strip explicit instantiation: f[T](...).
	switch ix := fun.(type) {
	case *ast.IndexExpr:
		if _, isFn := a.calleeObj(ix.X).(*types.Func); isFn {
			fun = ix.X
		}
	case *ast.IndexListExpr:
		fun = ix.X
	}
	if id, ok := fun.(*ast.Ident); ok {
		if _, isB := a.info.Uses[id].(*types.Builtin); isB {
			return ""
		}
	}
	if sel, ok := fun.(*ast.SelectorExpr); ok {
		if s := a.info.Selections[sel]; s != nil {
			switch s.Kind() {
			case types.MethodVal:
				m := s.Obj().(*types.Func)
				if types.IsInterface(s.Recv()) {
					a.interfaceEdges(s.Recv(), m, edges, impls)
					return a.handoff(c, m)
				}
				if m.Pkg() != nil && m.Pkg().Path() == "reflect" && (m.Name() == "Call" || m.Name() == "CallSlice") {
					return "calls reflect.Value." + m.Name()
				}
				if m.Pkg() == a.pkg {
					edges[m.Origin().FullName()] = true
					return ""
				}
				return a.handoff(c, m)
			case types.FieldVal:
				return "calls the func-typed field ." + sel.Sel.Name
			case types.MethodExpr:
				return "calls a method expression"
			}
		}
	}
	if sel, ok := fun.(*ast.SelectorExpr); ok {
		if x, ok := sel.X.(*ast.Ident); ok {
			if _, isPkg := a.info.Uses[x].(*types.PkgName); isPkg && a.info.Uses[sel.Sel] == nil {
				return "" // a call into a package with no type information here
			}
		}
	}
	switch obj := a.calleeObj(fun).(type) {
	case *types.Func:
		if obj.Pkg() == a.pkg {
			edges[obj.Origin().FullName()] = true
			return ""
		}
		return a.handoff(c, obj)
	case nil:
		return "calls the result of an expression"
	default:
		return "calls the function value " + types.ExprString(fun)
	}
}

func (a *analysis) calleeObj(e ast.Expr) types.Object {
	switch e := ast.Unparen(e).(type) {
	case *ast.Ident:
		return a.info.Uses[e]
	case *ast.SelectorExpr:
		if s := a.info.Selections[e]; s != nil {
			return s.Obj()
		}
		return a.info.Uses[e.Sel]
	}
	return nil
}

// handoff: a call into another package with a function argument may call
// that function back.
func (a *analysis) handoff(c *ast.CallExpr, callee *types.Func) string {
	for _, arg := range c.Args {
		if t := a.info.TypeOf(arg); t != nil {
			if _, ok := t.Underlying().(*types.Signature); ok {
				return "hands a function to " + callee.FullName()
			}
		}
	}
	return ""
}

func (a *analysis) interfaceEdges(recv types.Type, m *types.Func, edges map[string]bool, impls map[string][]*types.Func) {
	iface, _ := recv.Underlying().(*types.Interface)
	for _, cand := range impls[m.Name()] {
		sig := cand.Type().(*types.Signature)
		rt := sig.Recv().Type()
		if iface == nil || types.Implements(rt, iface) || types.Implements(types.NewPointer(derefType(rt)), iface) {
			edges[cand.Origin().FullName()] = true
		}
	}
}

func derefType(t types.Type) types.Type {
	if p, ok := t.(*types.Pointer); ok {
		return p.Elem()
	}
	return t
}

// sccMembers: the functions in a recursive group (a cycle of two or more, or
// a self-call). Iterative Tarjan over sorted names.
func sccMembers(graph map[string]map[string]bool) map[string]bool {
	names := make([]string, 0, len(graph))
	for n := range graph {
		names = append(names, n)
	}
	sort.Strings(names)
	idx := map[string]int{}
	for i, n := range names {
		idx[n] = i
	}
	succ := make([][]int, len(names))
	for i, n := range names {
		for m := range graph[n] {
			if j, ok := idx[m]; ok {
				succ[i] = append(succ[i], j)
			}
		}
		sort.Ints(succ[i])
	}
	n := len(names)
	index := make([]int, n)
	low := make([]int, n)
	on := make([]bool, n)
	for i := range index {
		index[i] = -1
	}
	var stack []int
	next := 0
	out := map[string]bool{}
	type frame struct{ v, pos int }
	for root := 0; root < n; root++ {
		if index[root] != -1 {
			continue
		}
		work := []frame{{root, 0}}
		index[root], low[root] = next, next
		next++
		stack = append(stack, root)
		on[root] = true
		for len(work) > 0 {
			top := &work[len(work)-1]
			v := top.v
			if top.pos < len(succ[v]) {
				w := succ[v][top.pos]
				top.pos++
				if index[w] == -1 {
					index[w], low[w] = next, next
					next++
					stack = append(stack, w)
					on[w] = true
					work = append(work, frame{w, 0})
				} else if on[w] && index[w] < low[v] {
					low[v] = index[w]
				}
				continue
			}
			work = work[:len(work)-1]
			if len(work) > 0 {
				p := work[len(work)-1].v
				if low[v] < low[p] {
					low[p] = low[v]
				}
			}
			if low[v] == index[v] {
				var comp []int
				for {
					w := stack[len(stack)-1]
					stack = stack[:len(stack)-1]
					on[w] = false
					comp = append(comp, w)
					if w == v {
						break
					}
				}
				self := false
				for _, s := range succ[v] {
					if s == v {
						self = true
					}
				}
				if len(comp) > 1 || self {
					for _, w := range comp {
						out[names[w]] = true
					}
				}
			}
		}
	}
	return out
}

// ---- standard-library walks with no depth bound ---------------------------

// deepWalkers: package path -> function or "Type.Method" names that recurse
// over a value with no depth bound.
var deepWalkers = map[string]map[string]bool{
	"reflect":       {"DeepEqual": true},
	"encoding/gob":  {"Encoder.Encode": true, "Encoder.EncodeValue": true},
	"encoding/json": {"Marshal": true, "MarshalIndent": true, "Encoder.Encode": true},
	"encoding/xml":  {"Marshal": true, "MarshalIndent": true, "Encoder.Encode": true, "Encoder.EncodeElement": true},
	"text/template": {"Template.Execute": true, "Template.ExecuteTemplate": true},
	"html/template": {"Template.Execute": true, "Template.ExecuteTemplate": true},
	"fmt": {"Print": true, "Println": true, "Printf": true, "Sprint": true, "Sprintln": true, "Sprintf": true,
		"Fprint": true, "Fprintln": true, "Fprintf": true, "Errorf": true, "Append": true, "Appendf": true, "Appendln": true},
}

func (a *analysis) stdlibCall(c *ast.CallExpr, out *[]finding) {
	fn, _ := a.calleeObj(c.Fun).(*types.Func)
	if fn == nil || fn.Pkg() == nil {
		return
	}
	names := deepWalkers[fn.Pkg().Path()]
	if names == nil {
		return
	}
	key := fn.Name()
	if sig, ok := fn.Type().(*types.Signature); ok && sig.Recv() != nil {
		if named, ok := derefType(sig.Recv().Type()).(*types.Named); ok {
			key = named.Obj().Name() + "." + fn.Name()
		}
	}
	if !names[key] {
		return
	}
	args := c.Args
	if fn.Pkg().Path() == "fmt" {
		args = fmtValueArgs(fn.Name(), args)
	}
	deep := ""
	var wraps []wrap
	isFmt := fn.Pkg().Path() == "fmt"
	for i, arg := range args {
		t := a.info.TypeOf(arg)
		if t == nil || a.shallowed(arg) || !deepCapable(t, isFmt, map[types.Type]bool{}) {
			continue
		}
		if deep == "" {
			deep = types.TypeString(t, types.RelativeTo(a.pkg))
		}
		spread := c.Ellipsis.IsValid() && i == len(args)-1
		wraps = append(wraps, wrap{a.fset.Position(arg.Pos()).Offset, a.fset.Position(arg.End()).Offset, spread})
	}
	if deep == "" || a.marked(c.Pos()) {
		return
	}
	*out = append(*out, finding{
		pos:     a.fset.Position(c.Pos()),
		pkgPath: a.pkg.Path(),
		kind:    "stdlib",
		what:    fmt.Sprintf("%s.%s walks a %s with no depth bound", fn.Pkg().Name(), key, deep),
		wraps:   wraps,
	})
}

// shallowed: the argument already goes through the depth check
// (stackShallow / stackShallowAll in rt, stackhi.Shallow / ShallowAll).
func (a *analysis) shallowed(arg ast.Expr) bool {
	c, ok := ast.Unparen(arg).(*ast.CallExpr)
	if !ok {
		return false
	}
	fn, _ := a.calleeObj(c.Fun).(*types.Func)
	if fn == nil || fn.Pkg() == nil {
		return false
	}
	switch fn.Pkg().Path() + "." + fn.Name() {
	case rtPath + ".stackShallow", rtPath + ".stackShallowAll",
		rtPath + "/stackhi.Shallow", rtPath + "/stackhi.ShallowAll":
		return true
	}
	return false
}

// fmtValueArgs drops the writer and the format string.
func fmtValueArgs(name string, args []ast.Expr) []ast.Expr {
	skip := 0
	if strings.HasPrefix(name, "F") || strings.HasPrefix(name, "Append") {
		skip++
	}
	if strings.HasSuffix(name, "f") {
		skip++
	}
	if skip > len(args) {
		return nil
	}
	return args[skip:]
}

// deepCapable: a value of type t can be nested without a bound: t reaches an
// interface or a recursive type. For fmt (isFmt), an interface with a
// String() or Error() method is printed through that method, not walked.
func deepCapable(t types.Type, isFmt bool, seen map[types.Type]bool) bool {
	if seen[t] {
		return true
	}
	switch u := t.(type) {
	case *types.Named:
		if u.Obj().Pkg() == nil && u.Obj().Name() == "error" {
			return false
		}
		seen[t] = true
		defer delete(seen, t)
		return deepCapable(u.Underlying(), isFmt, seen)
	case *types.Alias:
		return deepCapable(types.Unalias(u), isFmt, seen)
	case *types.Interface:
		if isFmt {
			for i := 0; i < u.NumMethods(); i++ {
				if n := u.Method(i).Name(); n == "String" || n == "Error" {
					return false
				}
			}
		}
		return true
	case *types.Pointer:
		return deepCapable(u.Elem(), isFmt, seen)
	case *types.Slice:
		return deepCapable(u.Elem(), isFmt, seen)
	case *types.Array:
		return deepCapable(u.Elem(), isFmt, seen)
	case *types.Map:
		return deepCapable(u.Key(), isFmt, seen) || deepCapable(u.Elem(), isFmt, seen)
	case *types.Chan:
		return false
	case *types.Struct:
		for i := 0; i < u.NumFields(); i++ {
			if deepCapable(u.Field(i).Type(), isFmt, seen) {
				return true
			}
		}
		return false
	case *types.TypeParam:
		return true
	}
	return false
}

// ---- -fix ------------------------------------------------------------------

func applyFixes(root string, list []finding) error {
	byFile := map[string][]finding{}
	for _, f := range list {
		byFile[f.pos.Filename] = append(byFile[f.pos.Filename], f)
	}
	for file, fs := range byFile {
		src, err := os.ReadFile(file)
		if err != nil {
			return err
		}
		pkgPath := fs[0].pkgPath
		call, shallow, shallowAll := "StackGuard()", "stackShallow(", "stackShallowAll("
		if pkgPath != rtPath {
			call, shallow, shallowAll = "stackhi.Guard()", "stackhi.Shallow(", "stackhi.ShallowAll("
		}
		// Every edit as (offset, text), applied from the end of the file.
		type edit struct {
			at   int
			text string
			del  int
		}
		var edits []edit
		seen := map[int]bool{}
		for _, f := range fs {
			switch f.kind {
			case "guard":
				if seen[f.lbrace] {
					continue
				}
				seen[f.lbrace] = true
				at := f.lbrace + 1
				ins := "\n" + call + "\n"
				if at < len(src) && src[at] != '\n' {
					ins = " " + call + ";"
				}
				edits = append(edits, edit{at: at, text: ins})
			case "unneeded":
				end := f.stmt[1]
				for end < len(src) && (src[end] == ';' || src[end] == ' ') {
					end++
				}
				edits = append(edits, edit{at: f.stmt[0], del: end - f.stmt[0]})
			case "stdlib":
				for _, w := range f.wraps {
					if seen[-1-w.start] {
						continue
					}
					seen[-1-w.start] = true
					open := shallow
					if w.spread {
						open = shallowAll
					}
					edits = append(edits, edit{at: w.end, text: ")"}, edit{at: w.start, text: open})
				}
			}
		}
		sort.SliceStable(edits, func(i, j int) bool { return edits[i].at > edits[j].at })
		for _, e := range edits {
			src = append(src[:e.at], append([]byte(e.text), src[e.at+e.del:]...)...)
		}
		if pkgPath != rtPath && !bytes.Contains(src, []byte(`"sky-app/rt/stackhi"`)) {
			src = addImport(src, "sky-app/rt/stackhi")
		}
		out, err := format.Source(src)
		if err != nil {
			return fmt.Errorf("%s: %w", file, err)
		}
		if err := os.WriteFile(file, out, 0o644); err != nil {
			return err
		}
	}
	return nil
}

// addImport adds an import to the first import declaration (or after the
// package clause).
func addImport(src []byte, path string) []byte {
	sc := bufio.NewScanner(bytes.NewReader(src))
	sc.Buffer(make([]byte, 1<<20), 1<<26)
	var b bytes.Buffer
	done := false
	for sc.Scan() {
		line := sc.Text()
		b.WriteString(line)
		b.WriteByte('\n')
		if done {
			continue
		}
		switch {
		case strings.HasPrefix(line, "package ") && !bytes.Contains(src, []byte("\nimport ")):
			fmt.Fprintf(&b, "\nimport %q\n", path)
			done = true
		case line == "import (":
			fmt.Fprintf(&b, "\t%q\n", path)
			done = true
		case strings.HasPrefix(line, "import \""):
			fmt.Fprintf(&b, "import %q\n", path)
			done = true
		}
	}
	return b.Bytes()
}
