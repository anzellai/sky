package rt

import "testing"

// An Error anywhere inside a value the Sky.Spa backend sends to the client is
// redacted (v0.32.6): the first-paint model seed and auto-derived record
// codecs used Codec.auto, which encoded an Error's text as it was.
type redactDeepModel struct {
	LastError SkyMaybe[SkyADT]
	History   []any
	ByKey     SkyDict[SkyADT]
	Pair      T2[any, any]
	Wrapped   SkyADT
	Name      string
}

func redactDeepErr(msg string) SkyADT {
	return SkyADT{SkyOwner: errorADTOwner, Tag: 0, SkyName: "Error", Fields: []any{"Io", msg}}
}

func TestErrorRedactDeepReplacesEveryErrorAndKeepsTheInput(t *testing.T) {
	in := redactDeepModel{
		LastError: SkyMaybe[SkyADT]{Tag: 0, JustValue: redactDeepErr("db password wrong")},
		History:   []any{redactDeepErr("h1"), "text"},
		ByKey:     SkyDict[SkyADT]{}.Insert("k", redactDeepErr("d1")),
		Pair:      T2[any, any]{V0: 1, V1: redactDeepErr("p1")},
		Wrapped:   SkyADT{SkyOwner: "sky:Main.Status", SkyName: "Failed", Fields: []any{redactDeepErr("w1")}},
		Name:      "keep",
	}
	calls := 0
	redact := func(e any) any {
		calls++
		adt := e.(SkyADT)
		return SkyADT{SkyOwner: adt.SkyOwner, Tag: adt.Tag, SkyName: adt.SkyName, Fields: []any{"Io", "redacted"}}
	}
	out := Error_redactDeep(redact, in).(redactDeepModel)
	if calls != 5 {
		t.Fatalf("the redactor ran %d times, want 5", calls)
	}
	msg := func(v any) string { return v.(SkyADT).Fields[1].(string) }
	if msg(out.LastError.JustValue) != "redacted" || msg(out.History[0]) != "redacted" ||
		msg(out.Pair.V1) != "redacted" || msg(out.Wrapped.Fields[0]) != "redacted" {
		t.Fatalf("an Error was not redacted: %#v", out)
	}
	if v, _ := out.ByKey.Lookup("k"); msg(v) != "redacted" {
		t.Fatalf("a Dict value was not redacted: %#v", v)
	}
	if out.Name != "keep" || out.History[1] != "text" {
		t.Fatalf("a non-Error part changed: %#v", out)
	}
	if msg(in.LastError.JustValue) != "db password wrong" || msg(in.History[0]) != "h1" {
		t.Fatal("the input was changed in place")
	}
}

func TestErrorRedactDeepLeavesAValueWithNoErrorAsItIs(t *testing.T) {
	in := []any{"a", int64(1)}
	out := Error_redactDeep(func(e any) any { t.Fatal("no Error here"); return e }, in).([]any)
	if &out[0] != &in[0] {
		t.Fatal("a value with no Error was copied")
	}
}
