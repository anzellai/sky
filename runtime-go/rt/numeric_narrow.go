package rt

import (
	"fmt"
	"math"
	"reflect"
)

// ─── Exact numeric narrowing at a typed boundary (v0.32.6) ───────────────
//
// rt.Coerce, coerceInner and narrowReflectValue bridge two numeric Go types
// (int64 from a kernel into an int slot, a float64 into an int slot) with
// reflect.Value.Convert. Convert truncates a Float to an Int (1.5 gave 1) and
// gives an undefined value for NaN, an Infinity or a number outside the
// target's range (1e300 gave minInt): a silent wrong value. convertValue does
// the same conversion only when it is exact. A Float with a fraction, NaN, an
// Infinity or a value outside the target's range fails as the classified
// NumericOverflow (panic_loud.go, marker "rt.Numeric: "). Int to Float stays
// allowed (Sky's toFloat), and so does Float64 to Float32 when the value is
// in the Float32 range.

// numericNarrowHint is the recipe every numeric narrowing failure carries.
const numericNarrowHint = ". There is no exact value of that type. " +
	"Convert on purpose with round, floor, ceiling or truncate, or check the range first."

// numericNarrowFail raises the classified NumericOverflow for a narrowing of
// `v` to `t` that loses information.
//
//go:noinline
func numericNarrowFail(v reflect.Value, t reflect.Type, why string) {
	panic(numericNarrowMessage(v, t, why))
}

func numericNarrowMessage(v reflect.Value, t reflect.Type, why string) string {
	return fmt.Sprintf("rt.Numeric: %v (%s) does not convert to %s: %s%s", stackShallow(v.Interface()), v.Type(), t, why, numericNarrowHint)
}

func isFloatKind(k reflect.Kind) bool { return k == reflect.Float32 || k == reflect.Float64 }

func isUintKind(k reflect.Kind) bool {
	switch k {
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64, reflect.Uintptr:
		return true
	}
	return false
}

// convertValue is v.Convert(t), except that a numeric to numeric conversion
// must be exact (numericNarrowingLoss). Every reflect conversion the coerce
// paths make goes through it.
func convertValue(v reflect.Value, t reflect.Type) reflect.Value {
	if isNumericKind(v.Kind()) && isNumericKind(t.Kind()) {
		if why := numericNarrowingLoss(v, t); why != "" {
			numericNarrowFail(v, t, why)
		}
	}
	return v.Convert(t)
}

// convertValueOrErr is convertValue for an Ffi boundary, where a lossy
// numeric conversion is an `Err` (the message) rather than a panic.
func convertValueOrErr(v reflect.Value, t reflect.Type) (reflect.Value, string) {
	if isNumericKind(v.Kind()) && isNumericKind(t.Kind()) {
		if why := numericNarrowingLoss(v, t); why != "" {
			return reflect.Value{}, numericNarrowMessage(v, t, why)
		}
	}
	return v.Convert(t), ""
}

// numericNarrowingLoss names how converting the numeric v to the numeric
// type t loses information, or is "" when the conversion is exact.
func numericNarrowingLoss(v reflect.Value, t reflect.Type) string {
	const outside = "it is outside the range of that type"
	zero := reflect.Zero(t)
	src, dst := v.Kind(), t.Kind()
	switch {
	case isFloatKind(src):
		f := v.Float()
		if isFloatKind(dst) {
			if dst == reflect.Float32 && !math.IsNaN(f) && !math.IsInf(f, 0) && zero.OverflowFloat(f) {
				return "it is outside the Float32 range"
			}
			return ""
		}
		if math.IsNaN(f) || math.IsInf(f, 0) {
			return "a Float with no value (NaN or Infinity) has no whole number"
		}
		if f != math.Trunc(f) {
			return "the Float has a fractional part"
		}
		if isUintKind(dst) {
			// 2^64 is the first float64 above the uint64 range.
			if !(f >= 0 && f < 18446744073709551616.0) || zero.OverflowUint(uint64(f)) {
				return outside
			}
			return ""
		}
		// -2^63 is exact and in range; 2^63 is the first value above.
		if !(f >= -9223372036854775808.0 && f < 9223372036854775808.0) || zero.OverflowInt(int64(f)) {
			return outside
		}
	case isUintKind(src):
		u := v.Uint()
		switch {
		case isFloatKind(dst):
		case isUintKind(dst):
			if zero.OverflowUint(u) {
				return outside
			}
		default:
			if u > math.MaxInt64 || zero.OverflowInt(int64(u)) {
				return outside
			}
		}
	default: // signed integer
		i := v.Int()
		switch {
		case isFloatKind(dst):
		case isUintKind(dst):
			if i < 0 || zero.OverflowUint(uint64(i)) {
				return outside
			}
		default:
			if zero.OverflowInt(i) {
				return outside
			}
		}
	}
	return ""
}
