package rt

import (
	"encoding/json"
	"math"
	"reflect"
	"testing"
)

// v0.33.0: the sky_call / sky_call2 argument coercion (coerceReflectArg), the
// Codec.auto decoders and the Std.Db column decode converted numbers with
// reflect.Value.Convert. sky_call(func(n int64) int64, 1.5) ran with 1,
// 1e300 ran with the largest int64, a Codec.auto int8 field took 300 as 44
// and a uint field took -1 as 2^64-1. Each is now exact or loud: a
// NumericOverflow panic on a call path, an Err on a decode path.

func TestCoerceReflectArgNumericNarrowingIsExactOrLoud(t *testing.T) {
	i64 := reflect.TypeOf(int64(0))
	lossy := []struct {
		name string
		run  func()
	}{
		{"coerceReflectArg 2.75 to int64", func() { _ = coerceReflectArg(reflect.ValueOf(2.75), i64) }},
		{"coerceReflectArg 1e300 to int64", func() { _ = coerceReflectArg(reflect.ValueOf(1e300), i64) }},
		{"coerceReflectArg NaN to int64", func() { _ = coerceReflectArg(reflect.ValueOf(math.NaN()), i64) }},
		{"coerceReflectArg 300 to int8", func() { _ = coerceReflectArg(reflect.ValueOf(int64(300)), reflect.TypeOf(int8(0))) }},
		{"sky_call 1.5 into an int64 parameter", func() { _ = sky_call(func(n int64) int64 { return n }, 1.5) }},
		{"sky_call 1e300 into an int64 parameter", func() { _ = sky_call(func(n int64) int64 { return n }, 1e300) }},
		{"sky_call NaN into an int64 parameter", func() { _ = sky_call(func(n int64) int64 { return n }, math.NaN()) }},
		{"sky_call +Inf into an int parameter", func() { _ = sky_call(func(n int) int { return n }, math.Inf(1)) }},
		{"sky_call2 1.5 into an int64 parameter", func() {
			_ = sky_call2(func(m int64, n int64) int64 { return m + n }, int64(1), 1.5)
		}},
		{"struct field 2.5 into an int64 field", func() {
			type from struct{ N float64 }
			type to struct{ N int64 }
			_ = coerceReflectArg(reflect.ValueOf(from{N: 2.5}), reflect.TypeOf(to{}))
		}},
	}
	for _, c := range lossy {
		msg := numericNarrowPanic(c.run)
		if msg == "" {
			t.Errorf("%s: narrowed silently, want a NumericOverflow failure", c.name)
			continue
		}
		if kind, _ := classifyPanic(msg); kind != "NumericOverflow" {
			t.Errorf("%s: panic %q classified %q, want NumericOverflow", c.name, msg, kind)
		}
	}

	// Exact conversions keep working.
	if got := sky_call(func(n int64) int64 { return n * 2 }, 3.0); got != int64(6) {
		t.Errorf("sky_call(double, 3.0) = %v, want 6", got)
	}
	if got := coerceReflectArg(reflect.ValueOf(3.0), i64); got.Int() != 3 {
		t.Errorf("coerceReflectArg(3.0, int64) = %v, want 3", got)
	}
	if got := sky_call(func(f float64) float64 { return f }, int64(7)); got != 7.0 {
		t.Errorf("sky_call(id, Int 7) into a Float parameter = %v, want 7", got)
	}
}

func TestCodecAutoNumericDecodeIsExactOrErr(t *testing.T) {
	bad := []struct {
		name string
		rt   reflect.Type
		raw  any
	}{
		{"300 into int8", reflect.TypeOf(int8(0)), json.Number("300")},
		{"-129 into int8", reflect.TypeOf(int8(0)), json.Number("-129")},
		{"-1 into uint", reflect.TypeOf(uint(0)), json.Number("-1")},
		{"-1 into uint8", reflect.TypeOf(uint8(0)), json.Number("-1")},
		{"256 into uint8", reflect.TypeOf(uint8(0)), json.Number("256")},
		{"1e300 into float32", reflect.TypeOf(float32(0)), json.Number("1e300")},
	}
	for _, c := range bad {
		var (
			v   reflect.Value
			err error
		)
		msg := numericNarrowPanic(func() { v, err = codecAutoDecodeVal(c.rt, c.raw, false) })
		if msg != "" {
			t.Errorf("%s: panicked %q, want an Err", c.name, msg)
			continue
		}
		if err == nil {
			t.Errorf("%s: decoded %v, want an Err", c.name, v)
		}
	}
	good := []struct {
		name string
		rt   reflect.Type
		raw  any
		want any
	}{
		{"127 into int8", reflect.TypeOf(int8(0)), json.Number("127"), int8(127)},
		{"255 into uint8", reflect.TypeOf(uint8(0)), json.Number("255"), uint8(255)},
		{"1.5 into float32", reflect.TypeOf(float32(0)), json.Number("1.5"), float32(1.5)},
	}
	for _, c := range good {
		v, err := codecAutoDecodeVal(c.rt, c.raw, false)
		if err != nil || v.Interface() != c.want {
			t.Errorf("%s: got (%v, %v), want %v", c.name, v, err, c.want)
		}
	}

	// An override's decoded value narrowed to the field's Go type.
	if _, ok := codecNarrowOverride(reflect.ValueOf(int64(300)), reflect.TypeOf(int8(0))); ok {
		t.Errorf("codecNarrowOverride(300, int8) = ok, want false")
	}
	if _, ok := codecNarrowOverride(reflect.ValueOf(1e300), reflect.TypeOf(float32(0))); ok {
		t.Errorf("codecNarrowOverride(1e300, float32) = ok, want false")
	}
	if v, ok := codecNarrowOverride(reflect.ValueOf(int64(42)), reflect.TypeOf(int32(0))); !ok || v.Int() != 42 {
		t.Errorf("codecNarrowOverride(42, int32) = (%v, %v), want 42", v, ok)
	}
}

func TestDbDecodeIntoNumericIsExactOrErr(t *testing.T) {
	table := map[string]any{
		"Codecs": []any{map[string]any{
			"Col": "n",
			"Dec": func(any) any { return 1.5 },
		}},
		"Enums": []any{map[string]any{
			"Col":   "e",
			"Pairs": []any{map[string]any{"V0": int64(300), "V1": "Big"}},
		}},
	}
	i64 := reflect.New(reflect.TypeOf(int64(0))).Elem()
	if err := dbDecodeInto(table, "n", i64, "1.5", true); err == nil {
		t.Errorf("a codec column decoded 1.5 into an int64 field as %d, want an Err", i64.Int())
	}
	i8 := reflect.New(reflect.TypeOf(int8(0))).Elem()
	if err := dbDecodeInto(table, "e", i8, "Big", true); err == nil {
		t.Errorf("an enum column put 300 into an int8 field as %d, want an Err", i8.Int())
	}
}
