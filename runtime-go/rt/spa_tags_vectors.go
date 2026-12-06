package rt

// spa_tags_vectors.go — inputs for the signed-value hash tests that the
// native tests (spa_tags_test.go) and the wasm client test
// (noisewasm/tags_js_test.go) share, so both builds hash the same texts.

import (
	"encoding/hex"
	"math/rand"
	"strconv"
	"strings"
)

// SpaTagRootVectors is fixed (text, root hex) pairs.
func SpaTagRootVectors() [][2]string {
	return [][2]string{
		{`[]`, "dbc1b4c900ffe48d575b5da5c638040125f65db0fe3e24494b76ea986457d986"},
		{`[1]`, "2215e8ac4e2b871c2a48189e79738c956c081e23ac2f2415bf77da199dfd920c"},
		{`[1,2,3]`, "fe6e9d4604f578602851a2c15ef3894ca07b9517f7d5f7dedc28179ca888580d"},
		{`{"b":2,"a":"x"}`, "dfe570e15587357e999a3eab68a0cf76f19d88d942797ec5acc29eb318a30489"},
		{`"Pro"`, "129a4104a9fafb1660dbfa48623d8c2b87adf3ebb9f7be1c7580045d6f3ecf81"},
		{`null`, "2e623e456c8dc0fc473a55bc8ffd85fb5d4f7c8c3f6a1ef42d8a40bc7274494f"},
		{`[{"id":1,"title":"a"},{"id":2,"title":"b"}]`, "a86233255173dbf138683473340a1db18c4cbbe3d7263a478fe3acff0214d2ff"},
		{`{"plan":{"tag":"Pro"},"note":"<&> é 日"}`, "c5e6a9aa7b720907d2d411c10f2e94bed0cc16b7821d6477b26abc35155a0059"},
	}
}

// spaRandomJSON builds a random JSON text from r (the wasm test builds the
// same texts from the same seed).
func spaRandomJSON(r *rand.Rand, depth int) string {
	StackGuard()
	switch k := r.Intn(7); {
	case depth > 3 || k == 0:
		return strconv.Itoa(r.Intn(2000) - 1000)
	case k == 1:
		return strconv.Quote(spaRandomWord(r))
	case k == 2:
		return []string{"true", "false", "null"}[r.Intn(3)]
	case k == 3:
		return strconv.FormatFloat(r.Float64()*1000, 'g', -1, 64)
	case k == 4:
		n := r.Intn(9)
		parts := make([]string, n)
		for i := range parts {
			parts[i] = spaRandomJSON(r, depth+1)
		}
		return "[" + strings.Join(parts, ", ") + "]"
	default:
		n := r.Intn(5)
		seen := map[string]bool{}
		var parts []string
		for i := 0; i < n; i++ {
			k := spaRandomWord(r)
			if seen[k] {
				continue
			}
			seen[k] = true
			parts = append(parts, strconv.Quote(k)+": "+spaRandomJSON(r, depth+1))
		}
		return "{" + strings.Join(parts, ", ") + "}"
	}
}

func spaRandomWord(r *rand.Rand) string {
	const alpha = "abcxyz<>&é\"\\ \n日"
	rs := []rune(alpha)
	n := 1 + r.Intn(6)
	var b strings.Builder
	for i := 0; i < n; i++ {
		b.WriteRune(rs[r.Intn(len(rs))])
	}
	return b.String()
}

// SpaTagRandomRoots is "text\troot" lines for n texts from seed: the native
// test and the wasm test compare them.
func SpaTagRandomRoots(seed int64, n int) []string {
	r := rand.New(rand.NewSource(seed)) // #nosec G404 -- a seeded generator for reproducible hash vectors, not a secret
	out := make([]string, 0, n)
	for i := 0; i < n; i++ {
		txt := spaRandomJSON(r, 0)
		out = append(out, hex.EncodeToString([]byte(txt))+"\t"+SpaTagRoot(txt))
	}
	return out
}
