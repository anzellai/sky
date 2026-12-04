package rt

// coerce_strict_test.go — v0.32.6 P13: strict runtime narrowing.
//
// The runtime narrowers rebuild a record from a map (a JSON object, a
// Db.query row) or from another struct, and narrow container payloads. They
// used to answer a wrong value where the source did not fit: a missing or
// null key left the field at its Go zero, and the zero SkyMaybe is `Just` of
// the zero value, so an absent optional field read as PRESENT. Each such
// branch is now Nothing (a Maybe slot) or a classified CoerceFailure that
// names the field. See docs/rust-rewrite/14-runtime-narrowing-taxonomy.md §9.9.

import (
	"strings"
	"testing"
)

type strictUser struct {
	Name     string            `sky:"name,string"`
	Nickname SkyMaybe[string]  `sky:"nickname,Maybe String"`
	Age      int               `sky:"age,int"`
	Tags     []any             `sky:"tags,List String"`
	Extra    SkyMaybe[float64] `sky:"extra,Maybe Float"`
}

type strictRuntimeUser struct {
	Name     string
	Nickname any
	Age      int
	Tags     []any
	Extra    any
}

// mustCoerceFail runs f and returns the panic message, failing the test when
// f returns or panics with another class.
func mustCoerceFail(t *testing.T, label string, f func()) string {
	t.Helper()
	msg, panicked := recoverMsg(f)
	if !panicked {
		t.Fatalf("%s returned a value; it must fail as a CoerceFailure", label)
	}
	if kind, _ := classifyPanic(msg); kind != "CoerceFailure" {
		t.Fatalf("%s panicked %q, classified %s; want CoerceFailure", label, msg, kind)
	}
	return msg
}

func TestStrictNarrowing_MaybeMissingOrNullIsNothing(t *testing.T) {
	// Missing key.
	u := Coerce[strictUser](map[string]any{"name": "Ada", "age": 40, "tags": []any{}, "extra": 1.5})
	if u.Nickname.Tag != 1 {
		t.Fatalf("a missing Maybe key read as %+v, want Nothing", u.Nickname)
	}
	if u.Extra.Tag != 0 || u.Extra.JustValue != 1.5 {
		t.Fatalf("a present Maybe key = %+v, want Just 1.5", u.Extra)
	}
	// Null value.
	u = Coerce[strictUser](map[string]any{"name": "Ada", "age": 40, "tags": []any{}, "nickname": nil, "extra": nil})
	if u.Nickname.Tag != 1 || u.Extra.Tag != 1 {
		t.Fatalf("a null Maybe key read as %+v / %+v, want Nothing", u.Nickname, u.Extra)
	}
	// Struct to struct: a nil any field into a Maybe field.
	u = Coerce[strictUser](strictRuntimeUser{Name: "Ada", Age: 40, Tags: []any{}})
	if u.Nickname.Tag != 1 || u.Extra.Tag != 1 {
		t.Fatalf("a nil struct field into a Maybe read as %+v / %+v, want Nothing", u.Nickname, u.Extra)
	}
	// A nil for a Maybe slot at the top level (rt.Field of a null key).
	if m := Coerce[SkyMaybe[int]](nil); m.Tag != 1 {
		t.Fatalf("Coerce[Maybe Int](nil) = %+v, want Nothing", m)
	}
	if m := coerceInner[SkyMaybe[int]](nil); m.Tag != 1 {
		t.Fatalf("coerceInner[Maybe Int](nil) = %+v, want Nothing", m)
	}
}

func TestStrictNarrowing_RequiredMissingOrNullNamesTheField(t *testing.T) {
	msg := mustCoerceFail(t, "a missing required key", func() {
		_ = Coerce[strictUser](map[string]any{"name": "Ada", "tags": []any{}})
	})
	if !strings.Contains(msg, `"age"`) {
		t.Fatalf("the failure %q does not name the field", msg)
	}
	msg = mustCoerceFail(t, "a null required key", func() {
		_ = Coerce[strictUser](map[string]any{"name": nil, "age": 1, "tags": []any{}})
	})
	if !strings.Contains(msg, `"name"`) || !strings.Contains(msg, "null") {
		t.Fatalf("the failure %q does not name the null field", msg)
	}
	msg = mustCoerceFail(t, "a value that does not narrow", func() {
		_ = Coerce[strictUser](map[string]any{"name": "Ada", "age": []any{1}, "tags": []any{}})
	})
	if !strings.Contains(msg, `"age"`) {
		t.Fatalf("the failure %q does not name the field", msg)
	}
	type narrow struct{ Name string }
	type wide struct {
		Name string
		Age  int
	}
	msg = mustCoerceFail(t, "a struct without a target field", func() {
		_ = Coerce[wide](narrow{Name: "Ada"})
	})
	if !strings.Contains(msg, `"age"`) {
		t.Fatalf("the failure %q does not name the field", msg)
	}
}

func TestStrictNarrowing_FieldCaseLookup(t *testing.T) {
	// Exact first.
	m := map[string]any{"path": "/lower", "Path": "/upper"}
	if got := Field(m, "Path"); got != "/upper" {
		t.Fatalf("Field(Path) = %v, want the exact key", got)
	}
	// A unique case-insensitive match is taken.
	if got := Field(map[string]any{"path": "/x"}, "Path"); got != "/x" {
		t.Fatalf("Field(Path) over {path} = %v", got)
	}
	// Ambiguous (two case-insensitive matches, no exact one) is refused.
	msg := mustCoerceFail(t, "an ambiguous field read", func() {
		_ = Field(map[string]any{"path": "/a", "PATH": "/b"}, "Path")
	})
	if !strings.Contains(msg, `"Path"`) {
		t.Fatalf("the failure %q does not name the field", msg)
	}
	// The record rebuild follows the same rule.
	type rec struct {
		UserId string `sky:"userId,string"`
	}
	if r := Coerce[rec](map[string]any{"USERID": "u1"}); r.UserId != "u1" {
		t.Fatalf("a unique case-insensitive key = %+v", r)
	}
	mustCoerceFail(t, "an ambiguous record key", func() {
		_ = Coerce[rec](map[string]any{"userid": "a", "USERID": "b"})
	})
	if r := Coerce[rec](map[string]any{"userid": "a", "USERID": "b", "userId": "exact"}); r.UserId != "exact" {
		t.Fatalf("the exact Sky name did not win: %+v", r)
	}
}

func TestStrictNarrowing_OkJustIsNotItsPayload(t *testing.T) {
	mustCoerceFail(t, "Coerce[int](Ok 5)", func() { _ = Coerce[int](Ok[any, any](5)) })
	mustCoerceFail(t, "Coerce[string](Just s)", func() { _ = Coerce[string](Just[any]("s")) })
	mustCoerceFail(t, "Coerce[[]int]([Ok 1])", func() { _ = Coerce[[]int]([]any{Ok[any, any](1)}) })
	mustCoerceFail(t, "Field(Ok record)", func() { _ = Field(Ok[any, any](map[string]any{"a": 1}), "a") })
	// A container slot keeps its container.
	if r := ResultCoerce[any, int](Ok[any, any](5)); r.Tag != 0 || r.OkValue != 5 {
		t.Fatalf("Coerce[Result](Ok 5) = %+v", r)
	}
}

func TestStrictNarrowing_NoSilentDropOrRender(t *testing.T) {
	mustCoerceFail(t, "a list element that does not narrow", func() {
		_ = Coerce[[][]int]([]any{[]any{1, "two"}})
	})
	mustCoerceFail(t, "an Int rendered into a String slot", func() {
		_ = Coerce[strictUser](map[string]any{"name": 42, "age": 1, "tags": []any{}})
	})
	mustCoerceFail(t, "a null list element for an Int slot", func() {
		_ = Coerce[[]int]([]any{1, nil})
	})
	mustCoerceFail(t, "a null Just payload for an Int slot", func() {
		_ = MaybeCoerce[int](Just[any](nil))
	})
	mustCoerceFail(t, "a null tuple element for an Int slot", func() {
		_ = Coerce[T2[int, int]](T2[any, any]{V0: 1})
	})
	// Unit and the slots whose zero IS nil still take a nil.
	if r := ResultCoerce[any, struct{}](Ok[any, any](nil)); r.Tag != 0 {
		t.Fatalf("Ok () = %+v", r)
	}
	if xs := Coerce[[]any]([]any{nil}); len(xs) != 1 || xs[0] != nil {
		t.Fatalf("[nil] into []any = %v", xs)
	}
}

func TestStrictNarrowing_Counters(t *testing.T) {
	resetCoerceBranchCounts()
	defer resetCoerceBranchCounts()
	_ = Coerce[strictUser](map[string]any{"NAME": "Ada", "age": 40, "tags": []any{}})
	_, _ = recoverMsg(func() { _ = Coerce[int](Ok[any, any](5)) })
	_, _ = recoverMsg(func() { _ = Coerce[strictUser](map[string]any{"name": "Ada"}) })
	c := coerceBranchCounts()
	if c["maybe-absent"] != 3 {
		t.Errorf("maybe-absent = %d, want 3 (nickname and extra, then nickname before the refused age)", c["maybe-absent"])
	}
	if c["case-fold"] != 1 {
		t.Errorf("case-fold = %d, want 1 (NAME)", c["case-fold"])
	}
	if c["ok-unwrap"] != 1 {
		t.Errorf("ok-unwrap = %d, want 1", c["ok-unwrap"])
	}
	if c["missing-field"] != 1 {
		t.Errorf("missing-field = %d, want 1 (the first refusal stops the rebuild)", c["missing-field"])
	}
	if len(coerceReportSummary()) != int(coerceBranchCount) {
		t.Errorf("the summary lists %d branches, want %d", len(coerceReportSummary()), coerceBranchCount)
	}
}

// The count-only report (test mode only) records a refused branch and
// continues with the old lenient value, so one run surveys every site.
func TestStrictNarrowing_ReportModeCountsAndContinues(t *testing.T) {
	resetCoerceBranchCounts()
	coerceReportForTest.Store(true)
	defer func() {
		coerceReportForTest.Store(false)
		resetCoerceBranchCounts()
	}()
	u := Coerce[strictUser](map[string]any{"name": "Ada", "tags": []any{}})
	if u.Age != 0 || u.Name != "Ada" {
		t.Fatalf("report mode answered %+v", u)
	}
	if got := Coerce[int](Ok[any, any](5)); got != 5 {
		t.Fatalf("report mode Coerce[int](Ok 5) = %d", got)
	}
	c := coerceBranchCounts()
	if c["missing-field"] != 1 || c["ok-unwrap"] != 1 {
		t.Fatalf("report mode counts = %v", c)
	}
}
