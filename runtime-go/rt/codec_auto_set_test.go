package rt

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"
)

// Codec.auto writes a `Set a` field as a JSON array and reads it back as the
// same Set. A Set's Go slot is `any`; the field's declared type
// (`rt.SkySet[<elem>]`, emitted by the compiler) names the element, so each
// element is read back as its own type. Before v0.33.0 the reader refused
// the field: "Codec.auto: cannot decode kind interface".

type setTestColour int

const (
	setTestRed setTestColour = iota
	setTestGreen
	setTestBlue
)

type setRec struct {
	Name    string        `sky:"name,string"`
	Tags    any           `sky:"tags,rt.SkySet[string]"`
	Nums    any           `sky:"nums,rt.SkySet[int]"`
	Ratios  any           `sky:"ratios,rt.SkySet[float64]"`
	Letters any           `sky:"letters,rt.SkySet[rune]"`
	Colours any           `sky:"colours,rt.SkySet[setTestColour]"`
	Pairs   any           `sky:"pairs,rt.SkySet[rt.T2[int, string]]"`
	Paths   any           `sky:"paths,rt.SkySet[[]int]"`
	Empty   any           `sky:"empty,rt.SkySet[int]"`
	Maybe   SkyMaybe[any] `sky:"maybe,rt.SkyMaybe[rt.SkySet[string]]"`
	Nested  []any         `sky:"nested,[]rt.SkySet[int]"`
}

func setRecSample() setRec {
	RegisterEnum("setTestColour", []string{"Red", "Green", "Blue"})
	GobRegister(setTestColour(0))
	return setRec{
		Name:    "x",
		Tags:    Set_fromList([]any{"b", "a", "c"}),
		Nums:    Set_fromList([]any{3, -1, 10}),
		Ratios:  Set_fromList([]any{1.5, 0.25}),
		Letters: Set_fromList([]any{'z', 'a'}),
		Colours: Set_fromList([]any{setTestBlue, setTestRed}),
		Pairs:   Set_fromList([]any{T2[int, string]{V0: 2, V1: "b"}, T2[int, string]{V0: 1, V1: "a"}}),
		Paths:   Set_fromList([]any{[]int{1, 2}, []int{3}}),
		Empty:   Set_empty(),
		Maybe:   Just[any](Set_fromList([]any{"m"})),
		Nested:  []any{Set_fromList([]any{7, 8})},
	}
}

func setRoundTrip(t *testing.T, v setRec) (string, setRec) {
	t.Helper()
	tree, err := codecAutoEncodeVal(reflect.ValueOf(v), false)
	if err != nil {
		t.Fatal(err)
	}
	b, err := json.Marshal(tree)
	if err != nil {
		t.Fatal(err)
	}
	var generic any
	if err := json.Unmarshal(b, &generic); err != nil {
		t.Fatal(err)
	}
	back, err := codecAutoDecodeVal(reflect.TypeOf(setRec{}), generic, false)
	if err != nil {
		t.Fatalf("read back %s: %v", b, err)
	}
	return string(b), back.Interface().(setRec)
}

func TestCodecAutoReadsBackASetField(t *testing.T) {
	want := setRecSample()
	doc, back := setRoundTrip(t, want)
	for _, part := range []string{
		`"tags":["a","b","c"]`,
		`"nums":[-1,3,10]`,
		`"colours":["Red","Blue"]`,
		`"empty":[]`,
		`"maybe":["m"]`,
		`"nested":[[7,8]]`,
	} {
		if !strings.Contains(doc, part) {
			t.Fatalf("written %s, want it to hold %s", doc, part)
		}
	}
	if !deepEq(back, want) {
		t.Fatalf("read back %#v, want %#v", back, want)
	}
	for _, f := range []struct {
		name      string
		got, want any
	}{
		{"tags", back.Tags, want.Tags}, {"nums", back.Nums, want.Nums},
		{"ratios", back.Ratios, want.Ratios}, {"letters", back.Letters, want.Letters},
		{"colours", back.Colours, want.Colours}, {"pairs", back.Pairs, want.Pairs},
		{"paths", back.Paths, want.Paths}, {"empty", back.Empty, want.Empty},
	} {
		if _, ok := f.got.(SkySet); !ok {
			t.Fatalf("%s read back as %T, want a SkySet", f.name, f.got)
		}
		if !deepEq(f.got, f.want) {
			t.Fatalf("%s read back %#v, want %#v", f.name, f.got, f.want)
		}
	}
	// Each element is its own type again: an Int is an int, a Char a rune,
	// an enum its named type.
	if got := AsList(Set_toList(back.Nums))[0]; reflect.TypeOf(got) != reflect.TypeOf(0) {
		t.Fatalf("an Int element read back as %T", got)
	}
	if got := AsList(Set_toList(back.Letters))[0]; reflect.TypeOf(got) != reflect.TypeOf(rune(0)) {
		t.Fatalf("a Char element read back as %T", got)
	}
	if got := AsList(Set_toList(back.Colours))[0]; reflect.TypeOf(got) != reflect.TypeOf(setTestColour(0)) {
		t.Fatalf("an enum element read back as %T", got)
	}
	if Set_member(setTestBlue, back.Colours) != true || Set_member(3, back.Nums) != true {
		t.Fatalf("membership must hold after the read")
	}
	// Written again, the Set gives the same text.
	again, _ := setRoundTrip(t, back)
	if again != doc {
		t.Fatalf("written again %s, first %s", again, doc)
	}
}

func TestCodecAutoRefusesAWrongSetElement(t *testing.T) {
	setRecSample()
	var generic any
	doc := `{"name":"x","tags":["a",1],"nums":[],"ratios":[],"letters":[],"colours":[],"pairs":[],"paths":[],"empty":[],"maybe":null,"nested":[]}`
	if err := json.Unmarshal([]byte(doc), &generic); err != nil {
		t.Fatal(err)
	}
	if _, err := codecAutoDecodeVal(reflect.TypeOf(setRec{}), generic, false); err == nil {
		t.Fatalf("a number in a Set String must be refused")
	}
	generic = nil
	doc = strings.Replace(doc, `["a",1]`, `{"a":1}`, 1)
	if err := json.Unmarshal([]byte(doc), &generic); err != nil {
		t.Fatal(err)
	}
	if _, err := codecAutoDecodeVal(reflect.TypeOf(setRec{}), generic, false); err == nil {
		t.Fatalf("an object for a Set must be refused")
	}
}

// Two Sets with the same elements are equal, however they were built. The
// trie a Set is held in is not part of its value (v0.33.0: `==` compared it,
// so a Set read back by Codec.auto was never equal to the Set written).
func TestTwoSetsWithTheSameElementsAreEqual(t *testing.T) {
	a := Set_fromList([]any{3, 1, 2})
	b := Set_insert(2, Set_fromList([]any{1, 3}))
	if Eq(a, b) != true || NotEq(a, b) != false {
		t.Fatalf("two Sets of 1, 2, 3 must be equal")
	}
	if Eq(a, Set_fromList([]any{1, 2})) != false {
		t.Fatalf("a Set of 1, 2, 3 must not equal a Set of 1, 2")
	}
	if Eq(a, Set_fromList([]any{1, 2, 4})) != false {
		t.Fatalf("a Set of 1, 2, 3 must not equal a Set of 1, 2, 4")
	}
	c := Set_fromList([]any{T2[int, string]{V0: 1, V1: "a"}})
	d := Set_fromList([]any{T2[any, any]{V0: 1, V1: "a"}})
	if Eq(c, d) != true {
		t.Fatalf("a tuple element is equal whatever its Go instantiation")
	}
}
