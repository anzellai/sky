package rt

import (
	"strings"
	"testing"
)

// An `Err` or a `Nothing` that reaches a value conversion has no value to give.
// Every As* / Coerce helper must then fail as a classified panic: the loud
// class the Err carries (an Ffi boundary turned an unclassified kernel panic
// into an `Err`, and a loud one is re-raised before that, but an Err made from
// a loud message by other code keeps its class), else CoerceFailure. Before
// v0.29.2 `AsString(Err …)` printed the container (`{1 <nil> {…}}`), so a
// `callPure` String kernel that panicked made the app show text silently, and
// AsList / AsListT / AsMapT / AsMapAny / AsDict / AsRune / AsTuple* answered an
// empty value: a silent wrong answer.
func TestValueConversionsFailOnErrAndNothing(t *testing.T) {
	empties := map[string]any{
		"Err":             Err[any, any](ErrFfi(`Ffi "String_x" panicked: boom`)),
		"Err of string":   Err[any, any]("boom"),
		"typed Err":       Err[skyErrorAdt, string](makeErrorT(2, "Ffi", "boom")),
		"Nothing":         Nothing[any](),
		"typed Nothing":   Nothing[string](),
		"Err in an Ok":    Ok[any, any](Err[any, any](ErrFfi("boom"))),
		"Nothing in Ok":   Ok[any, any](Nothing[any]()),
		"Nothing in Just": Just[any](Nothing[any]()),
	}
	helpers := map[string]func(v any){
		"AsString":       func(v any) { _ = AsString(v) },
		"CoerceString":   func(v any) { _ = CoerceString(v) },
		"AsInt":          func(v any) { _ = AsInt(v) },
		"AsFloat":        func(v any) { _ = AsFloat(v) },
		"AsBool":         func(v any) { _ = AsBool(v) },
		"AsRune":         func(v any) { _ = AsRune(v) },
		"AsList":         func(v any) { _ = AsList(v) },
		"AsListAny":      func(v any) { _ = AsListAny(v) },
		"AsListT":        func(v any) { _ = AsListT[int](v) },
		"AsMapT":         func(v any) { _ = AsMapT[int](v) },
		"AsMapAny":       func(v any) { _ = AsMapAny(v) },
		"AsDict":         func(v any) { _ = AsDict(v) },
		"asSkyDict":      func(v any) { _ = asSkyDict(v) },
		"AsTuple2":       func(v any) { _ = AsTuple2(v) },
		"AsTuple3":       func(v any) { _ = AsTuple3(v) },
		"AsTuple2T":      func(v any) { _ = AsTuple2T[int, int](v) },
		"AsTuple3T":      func(v any) { _ = AsTuple3T[int, int, int](v) },
		"Coerce[string]": func(v any) { _ = Coerce[string](v) },
		"Coerce[int]":    func(v any) { _ = Coerce[int](v) },
		"Coerce[[]any]":  func(v any) { _ = Coerce[[]any](v) },
		"Coerce[SkyADT]": func(v any) { _ = Coerce[SkyADT](v) },
	}
	for label, v := range empties {
		for name, run := range helpers {
			msg, panicked := recoverMsg(func() { run(v) })
			if !panicked {
				t.Errorf("%s(%s) passed silently; an Err or a Nothing must fail", name, label)
				continue
			}
			if kind, _ := classifyPanic(msg); kind != "CoerceFailure" {
				t.Errorf("%s(%s): panic %q is %s, want CoerceFailure", name, label, msg, kind)
			}
		}
	}
}

// An Err whose message carries a loud-by-design class keeps that class when it
// reaches a value conversion, so the panic net reports it as what it is.
func TestValueConversionOfLoudErrKeepsItsClass(t *testing.T) {
	loud := Err[any, any](ErrFfi(`Ffi "Decimal_toInt" panicked: rt.Decimal.toInt: 1e30 is out of the Int range`))
	for name, run := range map[string]func(){
		"AsString":  func() { _ = AsString(loud) },
		"AsInt":     func() { _ = AsInt(loud) },
		"AsList":    func() { _ = AsList(loud) },
		"Coerce[T]": func() { _ = Coerce[string](loud) },
	} {
		msg, panicked := recoverMsg(run)
		if !panicked {
			t.Errorf("%s(loud Err) passed silently", name)
			continue
		}
		if kind, _ := classifyPanic(msg); kind != "NumericOverflow" {
			t.Errorf("%s(loud Err): panic %q is %s, want NumericOverflow", name, msg, kind)
		}
	}
}

// An Ok / a Just is not its payload. Before v0.33.0 every As* helper took the
// payload out (v0.29.2, for the Ok that `Ffi.callPure` wrapped around every
// kernel value); P13 stopped that wrap, and the unwrap is refused like the
// other `ok-unwrap` branches: a classified CoerceFailure that names the
// expected type (doc 14 §9.9).
func TestValueConversionsRefuseOkAndJust(t *testing.T) {
	full := map[string]any{
		"Ok":       Ok[any, any]("a"),
		"Just":     Just[any]("b"),
		"Ok list":  Ok[any, any]([]any{1, 2}),
		"Just 1":   Just[any](1),
		"typed Ok": Ok[string, int](1),
		"Just tup": Just[any](SkyTuple2{V0: 1, V1: 2}),
	}
	helpers := map[string]struct {
		run  func(v any)
		want string
	}{
		"AsString":  {func(v any) { _ = AsString(v) }, "a String"},
		"AsInt":     {func(v any) { _ = AsInt(v) }, "an Int"},
		"AsFloat":   {func(v any) { _ = AsFloat(v) }, "a Float"},
		"AsBool":    {func(v any) { _ = AsBool(v) }, "a Bool"},
		"AsRune":    {func(v any) { _ = AsRune(v) }, "a Char"},
		"AsList":    {func(v any) { _ = AsList(v) }, "a List"},
		"AsListAny": {func(v any) { _ = AsListAny(v) }, "a List"},
		"AsListT":   {func(v any) { _ = AsListT[int](v) }, "a List"},
		"AsMapAny":  {func(v any) { _ = AsMapAny(v) }, "a Dict"},
		"asSkyDict": {func(v any) { _ = asSkyDict(v) }, "a Dict"},
		"AsTuple2":  {func(v any) { _ = AsTuple2(v) }, "a Tuple2"},
		"AsTuple3":  {func(v any) { _ = AsTuple3(v) }, "a Tuple3"},
		"AsTuple2T": {func(v any) { _ = AsTuple2T[int, int](v) }, "a Tuple2"},
		"AsTuple3T": {func(v any) { _ = AsTuple3T[int, int, int](v) }, "a Tuple3"},
	}
	for label, v := range full {
		for name, h := range helpers {
			msg, panicked := recoverMsg(func() { h.run(v) })
			if !panicked {
				t.Errorf("%s(%s) took the payload; an Ok / Just must be refused", name, label)
				continue
			}
			if kind, _ := classifyPanic(msg); kind != "CoerceFailure" {
				t.Errorf("%s(%s): panic %q is %s, want CoerceFailure", name, label, msg, kind)
			}
			if !strings.Contains(msg, "expected "+h.want) {
				t.Errorf("%s(%s): panic %q does not name %q", name, label, msg, h.want)
			}
		}
	}
	// An Ok / Just is not a number, so ordering it is not numeric ordering.
	if isNumeric(Just[any](1)) || isNumeric(Ok[any, any](2.5)) {
		t.Error("isNumeric still unwraps an Ok / Just")
	}
}

// The values a conversion legitimately takes still pass: a Result or Maybe
// target keeps its container, an `any` target takes the container as it is,
// and a nil list / dict is empty.
func TestValueConversionsKeepContainersForContainerSlots(t *testing.T) {
	if m := Coerce[SkyMaybe[any]](Nothing[any]()); m.Tag != 1 {
		t.Errorf("Coerce to a Maybe lost the Nothing: %v", m)
	}
	if r := Coerce[SkyResult[any, any]](Err[any, any]("e")); r.Tag != 1 {
		t.Errorf("Coerce to a Result lost the Err: %v", r)
	}
	if a := Coerce[any](Err[any, any]("e")); a == nil {
		t.Error("Coerce[any] dropped the Err")
	}
	if AsList(nil) != nil || len(AsMapAny(nil)) != 0 {
		t.Error("a nil list / dict is no longer empty")
	}
	if _, panicked := recoverMsg(func() { _ = AsString(SkyADT{Tag: 1, SkyName: "Red"}) }); panicked {
		t.Error("AsString of a custom type value panics")
	}
}
