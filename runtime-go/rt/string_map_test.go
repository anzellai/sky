package rt

import (
	"testing"
	"unicode"
)

// #452: String.map applies a Char function to each code point, in order.
func TestStringMap(t *testing.T) {
	up := func(c any) any { return unicode.ToUpper(c.(rune)) }
	for in, want := range map[string]string{"": "", "abc": "ABC", "héllo wörld": "HÉLLO WÖRLD", "a🙂b": "A🙂B"} {
		if got := String_map(up, in); got != want {
			t.Fatalf("String.map toUpper %q = %q, want %q", in, got, want)
		}
	}
	var seen []rune
	rec := func(c any) any { seen = append(seen, c.(rune)); return '.' }
	if got := String_map(rec, "xyz"); got != "..." || string(seen) != "xyz" {
		t.Fatalf("order or result: %q %q", got, string(seen))
	}
	// A typed Char function (func(rune) rune) is called too.
	if got := String_map(func(r rune) rune { return r + 1 }, "abc"); got != "bcd" {
		t.Fatalf("typed function: %q", got)
	}
}
