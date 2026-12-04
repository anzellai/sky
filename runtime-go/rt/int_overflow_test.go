package rt

import (
	"fmt"
	"math"
	"strings"
	"testing"
)

// Checked Int arithmetic (v0.32.6 P6). A Sky Int that leaves the 64-bit range
// fails as the classified NumericOverflow, never a wrapped number. The wrap*
// kernels (Math.wrapAdd / wrapSub / wrapMul / wrapNegate) keep two's-complement
// wrap-around for hashes and seeds.

// overflowClass runs f and returns the class of the panic it raised, or ""
// when it returned normally.
func overflowClass(t *testing.T, f func()) (kind string) {
	t.Helper()
	defer func() {
		if r := recover(); r != nil {
			kind, _ = classifyPanic(fmt.Sprintf("%v", r))
			if kind == "" {
				kind = "unclassified: " + fmt.Sprintf("%v", r)
			}
		}
	}()
	f()
	return ""
}

func mustOverflow(t *testing.T, what string, f func()) {
	t.Helper()
	if k := overflowClass(t, f); k != "NumericOverflow" {
		t.Errorf("%s: want a NumericOverflow panic, got %q", what, k)
	}
}

func mustNotPanic(t *testing.T, what string, f func()) {
	t.Helper()
	if k := overflowClass(t, f); k != "" {
		t.Errorf("%s: want no panic, got %q", what, k)
	}
}

func TestIntChecked_AddSubMulBoundaries(t *testing.T) {
	mustOverflow(t, "maxInt + 1", func() { AddInt(math.MaxInt, 1) })
	mustOverflow(t, "minInt + -1", func() { AddInt(math.MinInt, -1) })
	mustOverflow(t, "minInt - 1", func() { SubInt(math.MinInt, 1) })
	mustOverflow(t, "0 - minInt", func() { SubInt(0, math.MinInt) })
	mustOverflow(t, "maxInt * 2", func() { MulInt(math.MaxInt, 2) })
	mustOverflow(t, "minInt * -1", func() { MulInt(math.MinInt, -1) })
	mustOverflow(t, "-1 * minInt", func() { MulInt(-1, math.MinInt) })
	mustOverflow(t, "2^32 * 2^31", func() { MulInt(1<<32, 1<<31) })
	mustOverflow(t, "-(2^32) * 2^32", func() { MulInt(-(1 << 32), 1<<32) })

	if AddInt(math.MaxInt-1, 1) != math.MaxInt || SubInt(math.MinInt+1, 1) != math.MinInt {
		t.Error("an in-range result at the edge must be exact")
	}
	if MulInt(math.MinInt, 1) != math.MinInt || MulInt(-(1<<31), 1<<32) != math.MinInt {
		t.Error("minInt is a product in range")
	}
	if MulInt(-3, 7) != -21 || MulInt(0, math.MinInt) != 0 || MulInt(-1, math.MaxInt) != -math.MaxInt {
		t.Error("ordinary products")
	}
}

func TestIntChecked_NegateDivAbs(t *testing.T) {
	mustOverflow(t, "negate minInt", func() { NegInt(math.MinInt) })
	mustOverflow(t, "minInt // -1", func() { DivInt(math.MinInt, -1) })
	mustOverflow(t, "abs minInt (typed)", func() { Math_absT(math.MinInt) })
	mustOverflow(t, "abs minInt (erased)", func() { Math_abs(math.MinInt) })
	mustOverflow(t, "rt.Negate minInt", func() { Negate(math.MinInt) })
	mustOverflow(t, "rt.IntDiv minInt -1", func() { IntDiv(math.MinInt, -1) })
	if NegInt(math.MaxInt) != -math.MaxInt || DivInt(7, 0) != 0 || DivInt(-7, 2) != -3 {
		t.Error("ordinary negate / divide")
	}
	if Rem(math.MinInt, -1) != 0 {
		t.Error("minInt % -1 is 0, not an overflow")
	}
}

func TestIntChecked_ErasedPathsAreChecked(t *testing.T) {
	mustOverflow(t, "rt.Add", func() { Add(math.MaxInt, 1) })
	mustOverflow(t, "rt.Sub", func() { Sub(math.MinInt, 1) })
	mustOverflow(t, "rt.Mul", func() { Mul(math.MaxInt, 2) })
	mustOverflow(t, "rt.Pow", func() { Pow(2, 63) })
	if Pow(2, 62) != 1<<62 || Pow(-2, 63) != math.MinInt || Pow(1, math.MaxInt) != 1 || Pow(-1, math.MaxInt) != -1 {
		t.Error("Pow in range")
	}
	mustNotPanic(t, "Float add", func() { Add(math.MaxFloat64, 1.0) })
}

// Every Int-returning Float or Int kernel, by name. A new one that converts
// a Float to an Int must join this list and refuse NaN, Infinity and a value
// outside the Int range.
func TestIntChecked_EveryFloatToIntKernel(t *testing.T) {
	kernels := map[string]func(float64) any{
		"Math_floor":  func(f float64) any { return Math_floor(f) },
		"Math_ceil":   func(f float64) any { return Math_ceil(f) },
		"Math_round":  func(f float64) any { return Math_round(f) },
		"Math_trunc":  func(f float64) any { return Math_trunc(f) },
		"Math_floorT": func(f float64) any { return Math_floorT(f) },
		"Math_ceilT":  func(f float64) any { return Math_ceilT(f) },
		"Math_roundT": func(f float64) any { return Math_roundT(f) },
		"Math_truncT": func(f float64) any { return Math_truncT(f) },
	}
	for name, k := range kernels {
		for _, bad := range []float64{math.NaN(), math.Inf(1), math.Inf(-1), 1e300, -1e300, 9223372036854775808.0} {
			mustOverflow(t, fmt.Sprintf("%s(%g)", name, bad), func() { k(bad) })
		}
		if got := k(-9223372036854775808.0); got != math.MinInt {
			t.Errorf("%s(-2^63) = %v, want minInt", name, got)
		}
		if got := k(2.0); got != 2 {
			t.Errorf("%s(2.0) = %v", name, got)
		}
	}
}

func TestIntChecked_ListRange(t *testing.T) {
	mustOverflow(t, "List.range minInt maxInt", func() { List_rangeT(math.MinInt, math.MaxInt) })
	mustOverflow(t, "List.range (erased) minInt maxInt", func() { List_range(math.MinInt, math.MaxInt) })
	// The last element is maxInt: the loop must stop, not wrap past it.
	got := List_rangeT(math.MaxInt-2, math.MaxInt)
	if len(got) != 3 || got[2] != math.MaxInt {
		t.Fatalf("range to maxInt: %v", got)
	}
	er := AsList(List_range(math.MaxInt-1, math.MaxInt))
	if len(er) != 2 || er[1] != math.MaxInt {
		t.Fatalf("erased range to maxInt: %v", er)
	}
	if len(List_rangeT(5, 1)) != 0 {
		t.Fatal("hi < lo is empty")
	}
}

func TestIntChecked_StringToIntOverflowIsNothing(t *testing.T) {
	for _, s := range []string{"9223372036854775808", "-9223372036854775809", "99999999999999999999"} {
		if m := String_toIntT(s); m.Tag != 1 {
			t.Errorf("String.toInt %q (typed) must be Nothing", s)
		}
		if m := String_toInt(s).(SkyMaybe[any]); m.Tag != 1 {
			t.Errorf("String.toInt %q (erased) must be Nothing", s)
		}
	}
	if m := String_toIntT("9223372036854775807"); m.Tag != 0 || m.JustValue != math.MaxInt {
		t.Error("maxInt parses")
	}
}

func TestIntChecked_WrapKernels(t *testing.T) {
	if Math_wrapAddT(math.MaxInt, 1) != math.MinInt || Math_wrapSubT(math.MinInt, 1) != math.MaxInt {
		t.Error("wrapAdd / wrapSub wrap")
	}
	if Math_wrapMulT(math.MaxInt, 2) != -2 || Math_wrapNegateT(math.MinInt) != math.MinInt {
		t.Error("wrapMul / wrapNegate wrap")
	}
	if Math_wrapAdd(math.MaxInt, 1) != math.MinInt || Math_wrapMul(16777619, 2166136261) != 16777619*2166136261 {
		t.Error("erased wrap kernels")
	}
	if Math_wrapSub(1, 2) != -1 || Math_wrapNegate(5) != -5 {
		t.Error("erased wrapSub / wrapNegate")
	}
}

func TestIntChecked_MessageNamesTheOperation(t *testing.T) {
	defer func() {
		r := recover()
		msg := fmt.Sprintf("%v", r)
		if !strings.Contains(msg, "9223372036854775807 + 1") || !strings.Contains(msg, "wrapAdd") {
			t.Fatalf("message %q must name the operation and the wrap recipe", msg)
		}
	}()
	AddInt(math.MaxInt, 1)
}

func TestIntChecked_ModByFollowsTheDivisorSign(t *testing.T) {
	cases := []struct{ d, n, want int }{
		{3, -1, 2}, {3, 4, 1}, {-3, -1, -1}, {-3, 1, -2}, {-3, 4, -2},
		{math.MinInt, -1, -1}, {math.MinInt, 1, math.MinInt + 1}, {0, 5, 0}, {-1, math.MinInt, 0},
	}
	for _, c := range cases {
		if got := Basics_modByT(c.d, c.n); got != c.want {
			t.Errorf("modBy %d %d = %d, want %d", c.d, c.n, got, c.want)
		}
	}
}
