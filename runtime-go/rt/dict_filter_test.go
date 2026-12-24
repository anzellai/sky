package rt

import (
	"slices"
	"testing"
)

// #454: Dict.filter keeps the entries whose test is True; the key reaches the
// test as its Sky type (an Int key as an int, not its string form), through
// the routed entry point and through the untyped one.
func TestDictFilter(t *testing.T) {
	d := Dict_fromList([]any{SkyTuple2{V0: 1, V1: "a"}, SkyTuple2{V0: 2, V1: "b"}, SkyTuple2{V0: 10, V1: "c"}})
	bigKey := func(k any) any { return func(_ any) any { return k.(int) > 1 } }
	for name, out := range map[string]any{
		"routed":  Dict_filterIntKey(bigKey, d),
		"untyped": Dict_filter(func(k int) func(any) bool { return func(_ any) bool { return k > 1 } }, d),
	} {
		keys := AsList(Dict_keysIntKey(out))
		got := make([]int, len(keys))
		for i, k := range keys {
			got[i] = k.(int)
		}
		if !slices.Equal(got, []int{2, 10}) {
			t.Fatalf("%s: keys %v, want [2 10]", name, got)
		}
	}
	// The value reaches the test too; the old dict is unchanged.
	byVal := func(_ any) any { return func(v any) any { return v.(string) != "b" } }
	if n := Dict_size(Dict_filter(byVal, Dict_fromList([]any{SkyTuple2{V0: "x", V1: "a"}, SkyTuple2{V0: "y", V1: "b"}}))); n != 1 {
		t.Fatalf("filter by value: size %v", n)
	}
	if Dict_size(d) != 3 {
		t.Fatal("the old dict changed")
	}
	if Dict_size(Dict_filter(bigKey, Dict_empty())) != 0 {
		t.Fatal("filter of the empty dict")
	}
}
