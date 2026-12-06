//go:build !js

package rt

// Gate: math/rand stays out of the runtime except where predictability is
// harmless or required, and each such file says why.
//
// Sky.Core.Random, session ids, tokens, salts and nonces must come from
// crypto/rand. math/rand (and math/rand/v2) is fine for retry jitter, a seeded
// fuzz run and seeded test fixtures, where nobody gains from predicting the
// next value. Every non-test file under runtime-go that imports it must be on
// the allowlist below with its reason; rt.go (the Random kernels) is not.
//
// Falsifier: TestMathRandGateFindsAPlantedImport plants an import in a fixture
// tree and requires the scanner to report it, and planting
// `mrand.Intn` in Random_int turns TestMathRandIsAllowlisted red.

import (
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
)

// mathRandAllowlist: runtime file (relative to runtime-go) → why a
// predictable generator is acceptable there.
var mathRandAllowlist = map[string]string{
	"rt/task_retry.go":       "jitter: spreads Task.retry backoff; predicting it gains nothing",
	"rt/ai_endpoint.go":      "jitter: spreads the local engine's restart backoff",
	"rt/http_wasm.go":        "jitter: full-jitter backoff of the Sky.Spa client's re-sends",
	"rt/jobs/jobs.go":        "jitter: spreads Std.Jobs retry backoff",
	"rt/session_state.go":    "jitter: full-jitter wait between Std.Session compare and swap retries",
	"rt/spa_fuzz.go":         "seeded fuzz: `sky fuzz` must replay a run from its seed",
	"rt/test_mode.go":        "seeded fixtures: test mode's SKY_TEST_SEED makes Random repeatable",
	"rt/ai_tiny_gguf.go":     "seeded fixtures: fixed weights of the tiny test model",
	"rt/spa_tags_vectors.go": "seeded fixtures: the signed-value hash vectors the native and wasm tests share",
}

// mathRandImporters returns every non-test Go file under root that imports
// math/rand or math/rand/v2, relative to root.
func mathRandImporters(t *testing.T, root string) []string {
	t.Helper()
	var files []string
	fset := token.NewFileSet()
	err := filepath.Walk(root, func(p string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		if info.IsDir() || !strings.HasSuffix(p, ".go") || strings.HasSuffix(p, "_test.go") {
			return nil
		}
		f, perr := parser.ParseFile(fset, p, nil, parser.ImportsOnly)
		if perr != nil {
			return perr
		}
		for _, imp := range f.Imports {
			path, _ := strconv.Unquote(imp.Path.Value)
			if path == "math/rand" || path == "math/rand/v2" {
				rel, _ := filepath.Rel(root, p)
				files = append(files, filepath.ToSlash(rel))
				break
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	sort.Strings(files)
	return files
}

func TestMathRandIsAllowlisted(t *testing.T) {
	if _, listed := mathRandAllowlist["rt/rt.go"]; listed {
		t.Fatal("rt/rt.go holds the Random kernels and may never use math/rand")
	}
	var bad []string
	for _, f := range mathRandImporters(t, "..") {
		if _, ok := mathRandAllowlist[f]; !ok {
			bad = append(bad, f)
		}
	}
	if len(bad) != 0 {
		t.Fatalf("math/rand imported outside the allowlist (use crypto/rand, or add the file with its reason):\n  %s",
			strings.Join(bad, "\n  "))
	}
}

func TestMathRandGateFindsAPlantedImport(t *testing.T) {
	root := t.TempDir()
	if err := os.MkdirAll(filepath.Join(root, "rt"), 0o755); err != nil {
		t.Fatal(err)
	}
	src := "package rt\n\nimport mrand \"math/rand/v2\"\n\nvar _ = mrand.IntN\n"
	if err := os.WriteFile(filepath.Join(root, "rt", "rt.go"), []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	got := mathRandImporters(t, root)
	if len(got) != 1 || got[0] != "rt/rt.go" {
		t.Fatalf("the gate missed a planted math/rand import: %v", got)
	}
}
