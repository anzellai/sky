//go:build !js

package rt

// Gate: the runtime parses a JWT in exactly one file, jwt_strict.go.
//
// A `jwt.Parse` written anywhere else would accept whatever its key callback
// allows (any HMAC alg, a token with no exp), which is the weakness the strict
// parser closed. This scans every non-test Go file under runtime-go for a
// call to golang-jwt's Parse / ParseWithClaims / NewParser through the
// package's import name.
//
// Falsifier: TestJwtParseGateFindsAPlantedCall plants such a call in a
// fixture tree and requires the scanner to report it.

import (
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

const jwtModulePath = "github.com/golang-jwt/jwt/v5"

// jwtParseSites returns "file:line" for every golang-jwt parse call in the
// non-test Go files under root, except in jwt_strict.go.
func jwtParseSites(t *testing.T, root string) []string {
	t.Helper()
	var sites []string
	fset := token.NewFileSet()
	err := filepath.Walk(root, func(p string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		if info.IsDir() || !strings.HasSuffix(p, ".go") || strings.HasSuffix(p, "_test.go") {
			return nil
		}
		if filepath.Base(p) == "jwt_strict.go" {
			return nil
		}
		f, perr := parser.ParseFile(fset, p, nil, parser.SkipObjectResolution)
		if perr != nil {
			return perr
		}
		alias := ""
		for _, imp := range f.Imports {
			if path, _ := strconv.Unquote(imp.Path.Value); path == jwtModulePath {
				alias = "jwt"
				if imp.Name != nil {
					alias = imp.Name.Name
				}
			}
		}
		if alias == "" {
			return nil
		}
		ast.Inspect(f, func(n ast.Node) bool {
			sel, ok := n.(*ast.SelectorExpr)
			if !ok {
				return true
			}
			id, ok := sel.X.(*ast.Ident)
			if !ok || id.Name != alias {
				return true
			}
			switch sel.Sel.Name {
			case "Parse", "ParseWithClaims", "NewParser":
				rel, _ := filepath.Rel(root, p)
				sites = append(sites, rel+":"+strconv.Itoa(fset.Position(sel.Pos()).Line))
			}
			return true
		})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	sort.Strings(sites)
	return sites
}

func TestJwtIsParsedOnlyInJwtStrict(t *testing.T) {
	if sites := jwtParseSites(t, ".."); len(sites) != 0 {
		t.Fatalf("golang-jwt parse calls outside rt/jwt_strict.go (route them through parseHS256Strict):\n  %s",
			strings.Join(sites, "\n  "))
	}
}

func TestJwtParseGateFindsAPlantedCall(t *testing.T) {
	root := t.TempDir()
	src := "package rt\n\nimport jwtlib \"" + jwtModulePath + "\"\n\nvar _, _ = jwtlib.Parse(\"x\", nil)\n"
	if err := os.WriteFile(filepath.Join(root, "planted.go"), []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	if sites := jwtParseSites(t, root); len(sites) != 1 || sites[0] != "planted.go:5" {
		t.Fatalf("the gate missed a planted jwt.Parse: %v", sites)
	}
}
