package rt

import "math"

// Checked integer conversions (v0.32.6). A Sky Int is a Go int, which is 64
// bits on every target Sky builds (amd64, arm64, wasm), so an int64 always
// fits today. The checks make that an explicit contract instead of a silent
// wrap: on a 32-bit GOARCH an out-of-range value is refused (or, for a
// measured quantity such as a byte count, saturated), never truncated.

// intFromInt64 is n as an int, or false when it does not fit.
func intFromInt64(n int64) (int, bool) {
	if n > math.MaxInt || n < math.MinInt {
		return 0, false
	}
	return int(n), true
}

// int64FromUint64Sat is n as an int64, saturating at math.MaxInt64.
func int64FromUint64Sat(n uint64) int64 {
	if n > math.MaxInt64 {
		return math.MaxInt64
	}
	return int64(n)
}

// intFromInt64Sat is n as an int, saturating at the int range.
func intFromInt64Sat(n int64) int {
	if n > math.MaxInt {
		return math.MaxInt
	}
	if n < math.MinInt {
		return math.MinInt
	}
	return int(n)
}

// runeFromInt is n as a Char (a Unicode code point), or false when n is not
// one: negative, or above U+10FFFF.
func runeFromInt(n int) (rune, bool) {
	if n < 0 || n > 0x10FFFF {
		return 0, false
	}
	return rune(n), true
}
