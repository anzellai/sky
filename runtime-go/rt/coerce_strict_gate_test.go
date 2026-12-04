//go:build !js

package rt

import (
	"fmt"
	"testing"
)

// TestStrictNarrowingGate is the harness gate `strict-runtime-narrowing`
// (rust/crates/xtask/src/harness/registry.rs). It runs every P13 strict
// narrowing test (doc 14 §9.9) as a subtest and prints `ASSERTIONS: <n>`, one
// per subtest that passed, so the harness can require the exact count. Its
// falsifying mutation restores the old `continue` on a missing Maybe field
// (the field stays the zero SkyMaybe, `Just` of the zero value), which
// TestStrictNarrowing_MaybeMissingOrNullIsNothing must catch.
func TestStrictNarrowingGate(t *testing.T) {
	cases := []struct {
		name string
		run  func(*testing.T)
	}{
		{"MaybeMissingOrNullIsNothing", TestStrictNarrowing_MaybeMissingOrNullIsNothing},
		{"RequiredMissingOrNullNamesTheField", TestStrictNarrowing_RequiredMissingOrNullNamesTheField},
		{"FieldCaseLookup", TestStrictNarrowing_FieldCaseLookup},
		{"OkJustIsNotItsPayload", TestStrictNarrowing_OkJustIsNotItsPayload},
		{"NoSilentDropOrRender", TestStrictNarrowing_NoSilentDropOrRender},
		{"Counters", TestStrictNarrowing_Counters},
		{"ReportModeCountsAndContinues", TestStrictNarrowing_ReportModeCountsAndContinues},
		{"DbQueryRows", TestStrictNarrowing_DbQueryRows},
		{"AsHelpersRefuseOkAndJust", TestValueConversionsRefuseOkAndJust},
		{"AsHelpersFailOnErrAndNothing", TestValueConversionsFailOnErrAndNothing},
	}
	passed := 0
	for _, c := range cases {
		if t.Run(c.name, c.run) {
			passed++
		}
	}
	fmt.Printf("ASSERTIONS: %d\n", passed)
}
