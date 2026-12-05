package rt

import (
	"math"
	"testing"
)

// A Char Dict key is stored as its decimal code point ("97" is 'a'). A key
// that is a number but not a code point is malformed, and decodes to the
// zero value like any other malformed key. Before v0.33.0 it was cut to 32
// bits: "4294967393" (2^32 + 97) decoded as 'a'.
func TestDecodeDictKeyCharRefusesANumberThatIsNotACodePoint(t *testing.T) {
	for _, s := range []string{"4294967393", "-1", "1114112"} {
		if got := decodeDictKey(dictKeyChar, s); got != rune(0) {
			t.Errorf("Char key %q decoded as %q, want the zero value", s, got)
		}
	}
	if got := decodeDictKey(dictKeyChar, "97"); got != 'a' {
		t.Errorf("Char key \"97\" decoded as %q, want 'a'", got)
	}
}

func TestCheckedIntConversions(t *testing.T) {
	if n, ok := intFromInt64(math.MaxInt64); !ok || int64(n) != math.MaxInt64 {
		t.Errorf("intFromInt64(MaxInt64) = %d, %v on a 64-bit int", n, ok)
	}
	if got := int64FromUint64Sat(math.MaxUint64); got != math.MaxInt64 {
		t.Errorf("int64FromUint64Sat(MaxUint64) = %d", got)
	}
	if got := int64FromUint64Sat(42); got != 42 {
		t.Errorf("int64FromUint64Sat(42) = %d", got)
	}
	if got := intFromInt64Sat(-5); got != -5 {
		t.Errorf("intFromInt64Sat(-5) = %d", got)
	}
	if r, ok := runeFromInt(0x10FFFF); !ok || r != 0x10FFFF {
		t.Errorf("runeFromInt(0x10FFFF) = %d, %v", r, ok)
	}
	if _, ok := runeFromInt(0x110000); ok {
		t.Error("runeFromInt(0x110000) accepted a value above U+10FFFF")
	}
}
