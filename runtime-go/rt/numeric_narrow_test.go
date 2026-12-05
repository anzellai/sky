package rt

import (
	"fmt"
	"math"
	"reflect"
	"testing"
)

// v0.32.6: a numeric narrowing at a typed boundary (Coerce, narrowReflectValue)
// is exact or it fails loudly as the classified NumericOverflow. Before the fix
// reflect.Convert truncated 1.5 to 1 and turned 1e300 into an undefined Int.

func numericNarrowPanic(f func()) (msg string) {
	defer func() {
		if r := recover(); r != nil {
			msg = fmt.Sprint(r)
		}
	}()
	f()
	return ""
}

func TestCoerceNumericNarrowingIsExactOrLoud(t *testing.T) {
	lossy := []struct {
		name string
		run  func()
	}{
		{"1.5 to int", func() { _ = Coerce[int](1.5) }},
		{"-0.25 to int", func() { _ = Coerce[int](-0.25) }},
		{"1e300 to int", func() { _ = Coerce[int](1e300) }},
		{"NaN to int", func() { _ = Coerce[int](math.NaN()) }},
		{"+Inf to int", func() { _ = Coerce[int](math.Inf(1)) }},
		{"2^63 to int", func() { _ = Coerce[int](9223372036854775808.0) }},
		{"300 to int8", func() { _ = Coerce[int8](300) }},
		{"-1 to uint", func() { _ = Coerce[uint](-1) }},
		{"maxUint64 to int", func() { _ = Coerce[int](uint64(math.MaxUint64)) }},
		{"1e300 to float32", func() { _ = Coerce[float32](1e300) }},
		{"narrowReflectValue 2.5 to int", func() {
			_ = narrowReflectValue(reflect.ValueOf(2.5), reflect.TypeOf(0))
		}},
		{"narrowReflectValue 1e300 to int64", func() {
			_ = narrowReflectValue(reflect.ValueOf(1e300), reflect.TypeOf(int64(0)))
		}},
	}
	for _, c := range lossy {
		msg := numericNarrowPanic(c.run)
		if msg == "" {
			t.Errorf("%s: narrowed silently, want a NumericOverflow failure", c.name)
			continue
		}
		if kind, _ := classifyPanic(msg); kind != "NumericOverflow" {
			t.Errorf("%s: panic %q classified %q, want NumericOverflow", c.name, msg, kind)
		}
	}

	// Exact conversions keep working.
	if got := Coerce[int](3.0); got != 3 {
		t.Errorf("Coerce[int](3.0) = %d, want 3", got)
	}
	if got := Coerce[int](-9223372036854775808.0); got != math.MinInt64 {
		t.Errorf("Coerce[int](-2^63) = %d", got)
	}
	if got := Coerce[float64](7); got != 7.0 {
		t.Errorf("Coerce[float64](7) = %v, want 7", got)
	}
	if got := Coerce[int](int64(42)); got != 42 {
		t.Errorf("Coerce[int](int64 42) = %d", got)
	}
	if got := Coerce[int64](12); got != 12 {
		t.Errorf("Coerce[int64](12) = %d", got)
	}
	if got := Coerce[uint8](255); got != 255 {
		t.Errorf("Coerce[uint8](255) = %d", got)
	}
	if got := Coerce[float32](1.5); got != 1.5 {
		t.Errorf("Coerce[float32](1.5) = %v", got)
	}
	if got := narrowReflectValue(reflect.ValueOf(4.0), reflect.TypeOf(0)); got.Int() != 4 {
		t.Errorf("narrowReflectValue(4.0, int) = %v", got)
	}
}
