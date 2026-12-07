package rt

import (
	"fmt"
	"math"
	"math/bits"
)

// Checked integer conversions (v0.33.0). A Sky Int is a Go int, which is 64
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

// ─── Checked Int arithmetic (v0.33.0 P6) ──────────────────────────────
//
// A Sky Int is a 64-bit Go int. Arithmetic whose exact result is outside
// -9223372036854775808 to 9223372036854775807 has no Int answer, so it fails
// as the classified NumericOverflow (panic_loud.go, marker "rt.Int: "), the
// same loud class as Decimal.toInt past the Int range: a 500 in a server,
// exit 1 in a CLI, never a silently wrapped number. Code that wants
// two's-complement wrap-around (a hash, a seed, a checksum) says so with
// Math.wrapAdd / wrapSub / wrapMul / wrapNegate.
//
// The lowerer emits AddInt / SubInt / MulInt / NegInt for an Int `+ - *` and
// unary minus whose operands are Go ints (lower.rs lower_binop), and the
// erased rt.Add / Sub / Mul / Negate / IntDiv / Pow route their Int branch
// through the same functions. Each fast path is small enough for the Go
// inliner; the failure is a separate function.

// intOverflowHint is the recipe every Int overflow message carries.
const intOverflowHint = " is outside the Int range (-9223372036854775808 to 9223372036854775807). " +
	"Check the operands first, or use Math.wrapAdd / wrapSub / wrapMul / wrapNegate when wrap-around is intended (a hash, a seed)."

// intOverflow raises the classified NumericOverflow for `a op b`.
//
//go:noinline
func intOverflow(op string, a, b int) {
	panic(fmt.Sprintf("rt.Int: %d %s %d%s", a, op, b, intOverflowHint))
}

// intOverflowUnary raises the classified NumericOverflow for `op a`.
//
//go:noinline
func intOverflowUnary(op string, a any) {
	panic(fmt.Sprintf("rt.Int: %s %v%s", op, stackShallow(a), intOverflowHint))
}

// AddInt is the checked Int `a + b`.
func AddInt(a, b int) int {
	c := a + b
	if (c > a) != (b > 0) {
		intOverflow("+", a, b)
	}
	return c
}

// SubInt is the checked Int `a - b`.
func SubInt(a, b int) int {
	c := a - b
	if (c < a) != (b > 0) {
		intOverflow("-", a, b)
	}
	return c
}

// MulInt is the checked Int `a * b`. On a 64-bit target two operands in the
// 32-bit range cannot overflow, which is the inlined fast path; anything else
// goes to mulIntWide. On a 32-bit target (Go's int is 32 bits there) the
// 64-bit product is exact and must fit an int. The arithmetic is written in
// int64 so the file compiles for every GOARCH (v0.33.0 wrote `a+0x80000000`,
// which does not compile where int is 32 bits).
func MulInt(a, b int) int {
	if intIs64 {
		if uint64(int64(a)+0x80000000)|uint64(int64(b)+0x80000000) < 1<<32 {
			return a * b
		}
		return mulIntWide(a, b)
	}
	p := int64(a) * int64(b)
	if p != int64(int(p)) {
		intOverflow("*", a, b)
	}
	return int(p)
}

// intIs64 is true where Go's int has 64 bits.
const intIs64 = ^uint(0)>>63 == 1

// mulIntWide is MulInt past the 32-bit range on a 64-bit target: the 128-bit
// product's high word must be the sign extension of its low word.
func mulIntWide(a, b int) int {
	x, y := int64(a), int64(b)
	hi, lo := bits.Mul64(uint64(x), uint64(y))
	// The signed high word: subtract y when x < 0 and x when y < 0 (x>>63 is
	// all ones exactly when x is negative), with no branch.
	hi -= uint64(x>>63)&uint64(y) + uint64(y>>63)&uint64(x)
	if hi != uint64(int64(lo)>>63) {
		intOverflow("*", a, b)
	}
	return int(int64(lo))
}

// NegInt is the checked Int `-a`: -minInt has no Int.
func NegInt(a int) int {
	if a == math.MinInt {
		intOverflowUnary("negate", a)
	}
	return -a
}

// DivInt is the checked, total Int `a // b`: a zero divisor gives 0 (Elm),
// and minInt // -1 (whose answer is maxInt + 1) is NumericOverflow.
func DivInt(a, b int) int {
	if b == 0 {
		return 0
	}
	if b == -1 && a == math.MinInt {
		intOverflow("//", a, b)
	}
	return a / b
}

// absInt is the checked `abs a`: abs minInt has no Int.
func absInt(a int) int {
	if a < 0 {
		return NegInt(a)
	}
	return a
}

// powInt is the checked Int `base ^ exp` for exp >= 0, by squaring, so a
// large exponent costs O(log exp) multiplications. A square is taken only
// while a higher exponent bit remains, so it overflows only when the result
// does.
func powInt(base, exp int) int {
	result := 1
	for exp > 0 {
		if exp&1 == 1 {
			result = MulInt(result, base)
		}
		exp >>= 1
		if exp > 0 {
			base = MulInt(base, base)
		}
	}
	return result
}

// intFromFloat is the whole Float f (already floored, rounded or truncated)
// as an Int; NaN, an Infinity or a value outside the Int range is
// NumericOverflow naming `op`.
func intFromFloat(op string, f float64) int {
	// -2^63 is exact as a float64 and in range; 2^63 is the first value above.
	if !(f >= -9223372036854775808.0 && f < 9223372036854775808.0) {
		intOverflowUnary(op, f)
	}
	return int(f)
}

// rangeLen is the number of elements of `List.range lo hi` (hi >= lo); a span
// past the Int range is NumericOverflow.
func rangeLen(lo, hi int) int {
	span := hi - lo
	if span < 0 || span == math.MaxInt {
		intOverflow("List.range", lo, hi)
	}
	return span + 1
}

// The wrap* kernels (Sky.Core.Math): two's-complement wrap-around, on purpose.
func Math_wrapAddT(a, b int) int { return a + b }
func Math_wrapSubT(a, b int) int { return a - b }
func Math_wrapMulT(a, b int) int { return a * b }
func Math_wrapNegateT(a int) int { return -a }
func Math_wrapAdd(a, b any) any  { return AsInt(a) + AsInt(b) }
func Math_wrapSub(a, b any) any  { return AsInt(a) - AsInt(b) }
func Math_wrapMul(a, b any) any  { return AsInt(a) * AsInt(b) }
func Math_wrapNegate(a any) any  { return -AsInt(a) }
