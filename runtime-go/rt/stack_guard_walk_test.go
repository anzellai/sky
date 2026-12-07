package rt

import (
	"strings"
	"testing"
)

// A value built by a fold (no Sky recursion at all) can be nested as deep as
// memory allows. Every runtime walk of such a value (==, Debug.toString,
// Json.encode, a view render, a session's gob encoding) must end in the
// classified RecursionLimit, never in Go's `fatal error: stack overflow`.
//
// Under a 4 MiB budget a 200,000-deep value is far past the budget for a
// guarded walk, and far below Go's stack cap for an unguarded one, so a walk
// that lost its guard RETURNS here (and the test fails) instead of killing
// the test process.
const deepWalkDepth = 200_000

func deepList(n int) any {
	var v any = []any{}
	for i := 0; i < n; i++ {
		v = []any{v}
	}
	return v
}

func deepVNode(n int) VNode {
	v := VNode{Kind: "text", Text: "x"}
	for i := 0; i < n; i++ {
		v = VNode{Kind: "element", Tag: "div", Children: []VNode{v}}
	}
	return v
}

func TestEveryRuntimeWalkOfADeepValueIsClassified(t *testing.T) {
	cases := map[string]func(){
		"Eq":              func() { Eq(deepList(deepWalkDepth), deepList(deepWalkDepth)) },
		"Json.encode":     func() { JsonEnc_encode(0, JsonValue{raw: deepList(deepWalkDepth)}) },
		"view render":     func() { var sb strings.Builder; renderVNodeInto(&sb, deepVNode(deepWalkDepth), nil) },
		"Json.Value gob":  func() { _, _ = JsonValue{raw: deepList(deepWalkDepth)}.GobEncode() },
		"fmt of a value":  func() { _ = JsonEnc_string(deepList(deepWalkDepth)) },
		"Codec.auto JSON": func() { _, _ = jsonEncodeTree(deepList(deepWalkDepth), 0) },
	}
	for name, f := range cases {
		msg := withStackBudget(t, 4<<20, f)
		if !strings.HasPrefix(msg, "rt.RecursionLimit: ") {
			t.Errorf("%s of a %d-deep value: want the classified RecursionLimit, got %q", name, deepWalkDepth, msg)
			continue
		}
		if kind, _ := classifyPanic(msg); kind != "RecursionLimit" {
			t.Errorf("%s: classifyPanic gave %q", name, kind)
		}
	}
}

// Debug.toString stops at its own depth (skyShowDepth): a deep value prints
// cut off, with no panic.
func TestDebugToStringOfADeepValueIsCutOff(t *testing.T) {
	var out any
	msg := withStackBudget(t, 4<<20, func() { out = Debug_toString(deepList(deepWalkDepth)) })
	if msg != "" || len(out.(string)) > 4096 {
		t.Fatalf("Debug.toString of a deep value: panic %q, %d bytes", msg, len(out.(string)))
	}
}

// A shallow value under the same budget walks as before.
func TestAShallowValueWalksUnderTheBudget(t *testing.T) {
	msg := withStackBudget(t, 4<<20, func() {
		if Eq(deepList(100), deepList(100)) != true {
			panic("Eq of equal values")
		}
		if s := JsonEnc_encode(0, JsonValue{raw: deepList(3)}); s != "[[[[]]]]" {
			panic("Json.encode: " + s.(string))
		}
	})
	if msg != "" {
		t.Fatal(msg)
	}
}
