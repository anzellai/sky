package rt

import (
	"encoding/json"
	"runtime"
	"testing"
)

// The outlined forms the compiler emits for a large function (shape.rs) mean
// what the inline code meant: a returned value, a fall-through to the next
// chunk, and a TCO jump whose parameter assignment reaches the caller.
func TestOutlineAndStepKeepTheInlineMeaning(t *testing.T) {
	x := 1
	if got := Outline(func() int { x = 2; return x + 40 }); got != 42 || x != 2 {
		t.Fatalf("Outline = %d, x = %d", got, x)
	}
	if s := OutlineStep(func() Step[string] { return StepNext[string]() }); s.K != 0 || s.V != "" {
		t.Fatalf("StepNext = %+v", s)
	}
	if s := OutlineStep(func() Step[string] { return StepReturn("arm") }); s.K != 1 || s.V != "arm" {
		t.Fatalf("StepReturn = %+v", s)
	}
	param := "old"
	if s := OutlineStep(func() Step[string] { param = "new"; return StepJump[string]() }); s.K != 2 || param != "new" {
		t.Fatalf("StepJump = %+v, param = %q", s, param)
	}
}

// __skyMemStats returns numbers only, as one JSON object with fixed keys.
func TestSpaMemStatsJSONIsNumbersOnly(t *testing.T) {
	var m runtime.MemStats
	runtime.ReadMemStats(&m)
	var got map[string]any
	if err := json.Unmarshal([]byte(spaMemStatsJSON(&m)), &got); err != nil {
		t.Fatal(err)
	}
	for _, k := range []string{"goSys", "heapAlloc", "heapInuse", "heapIdle", "heapReleased", "heapSys", "stackSys", "otherSys", "totalAlloc", "numGC"} {
		if _, ok := got[k].(float64); !ok {
			t.Fatalf("key %q missing or not a number in %v", k, got)
		}
	}
	if len(got) != 10 {
		t.Fatalf("unexpected keys: %v", got)
	}
}
