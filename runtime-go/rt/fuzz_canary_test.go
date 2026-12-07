//go:build skyfuzzcanary

package rt

// fuzz_canary_test.go — the falsifier of the fuzz gates (v0.33.0 P15a1).
//
// canaryDecode is a decoder with a planted bug: an input that starts "SKY"
// indexes past the end of a slice. FuzzCanaryDecoder seeds that input, so a
// fuzz run that includes it MUST go red. It is built only with the tag
// `skyfuzzcanary`:
//
//	SKY_FUZZ_TAGS=skyfuzzcanary scripts/ci/fuzz-targets.sh --only FuzzCanaryDecoder 5s   # red
//
// and the harness gate `fuzz-decoder-seeds` declares the mutation that drops
// the tag (rust/crates/xtask/src/harness/registry.rs). A gate that stays green
// with the canary in it is not running the targets.

import (
	"errors"
	"strings"
	"testing"
)

func canaryDecode(s string) (int, error) {
	if strings.HasPrefix(s, "SKY") {
		var cells []int
		return cells[len(s)], nil
	}
	return 0, errors.New("canary: not a canary message")
}

func FuzzCanaryDecoder(f *testing.F) {
	f.Add("hello")
	f.Add("SKY!")
	f.Fuzz(func(t *testing.T, s string) {
		fuzzAnswer(t, "canaryDecode", func() { _, _ = canaryDecode(s) })
	})
}
