package rt

import (
	"fmt"
	"math"
	"reflect"
	"strings"
	"testing"
)

// Every typed twin the lowerer routes to (lower.rs `kernel_typed_return_twin`)
// returns exactly what its erased kernel returns, on the same inputs.

var twinStrings = []string{"", "a", "héllo wörld", "ÀÉÎ", "a b&c=d/e?f", "日本語テキスト", " spaced "}

func TestStringTwinsMatchErased(t *testing.T) {
	for _, s := range twinStrings {
		if got, want := String_toUpperT(s), String_toUpper(s); got != want {
			t.Errorf("toUpper %q: %q vs %q", s, got, want)
		}
		if got, want := String_toLowerT(s), String_toLower(s); got != want {
			t.Errorf("toLower %q: %q vs %q", s, got, want)
		}
		if got, want := Encoding_urlEncodeT(s), Encoding_urlEncode(s); got != want {
			t.Errorf("urlEncode %q: %q vs %q", s, got, want)
		}
		for _, sub := range []string{"", "a", "lo", "wörld", "x"} {
			if got, want := String_endsWithT(sub, s), String_endsWith(sub, s); got != want {
				t.Errorf("endsWith %q %q", sub, s)
			}
			if got, want := String_startsWithT(sub, s), String_startsWith(sub, s); got != want {
				t.Errorf("startsWith %q %q", sub, s)
			}
			if got, want := String_containsT(sub, s), String_contains(sub, s); got != want {
				t.Errorf("contains %q %q", sub, s)
			}
		}
		for _, n := range []int{-3, 0, 1, 2, 5, 100} {
			if got, want := String_leftT(n, s), String_left(n, s); got != want {
				t.Errorf("left %d %q", n, s)
			}
			if got, want := String_rightT(n, s), String_right(n, s); got != want {
				t.Errorf("right %d %q", n, s)
			}
			if got, want := String_dropLeftT(n, s), String_dropLeft(n, s); got != want {
				t.Errorf("dropLeft %d %q", n, s)
			}
			if got, want := String_dropRightT(n, s), String_dropRight(n, s); got != want {
				t.Errorf("dropRight %d %q", n, s)
			}
		}
	}
	for _, n := range []int{0, 1, -1, 42, math.MaxInt64, math.MinInt64} {
		if got, want := String_fromIntT(n), String_fromInt(n); got != want {
			t.Errorf("fromInt %d: %q vs %q", n, got, want)
		}
	}
	for _, parts := range [][]string{nil, {}, {"a"}, {"a", "", "c"}} {
		for _, sep := range []string{"", ", ", "·"} {
			if got, want := String_joinT(sep, parts), String_join(sep, parts); got != want {
				t.Errorf("join %q %v: %q vs %q", sep, parts, got, want)
			}
		}
	}
	for _, b := range []bool{true, false} {
		if got, want := Basics_notT(b), Basics_not(b); got != want {
			t.Errorf("not %v", b)
		}
	}
}

func TestJsonEncodeTwinMatchesErased(t *testing.T) {
	values := []any{
		JsonEnc_object([]any{SkyTuple2{V0: "model", V1: JsonEnc_string("m")}, SkyTuple2{V0: "n", V1: JsonEnc_int(3)}}),
		JsonEnc_list(func(x any) any { return JsonEnc_string(x) }, []any{"a", "b"}),
		JsonEnc_null(),
	}
	for _, v := range values {
		for _, indent := range []int{0, 2} {
			if got, want := JsonEnc_encodeT(indent, v), JsonEnc_encode(indent, v); got != want {
				t.Errorf("encode %d: %q vs %q", indent, got, want)
			}
		}
	}
	// A NaN still fails loudly, as the erased kernel does.
	defer func() {
		r := recover()
		if r == nil || !strings.Contains(r.(string), "JsonEnc_encode") {
			t.Fatalf("NaN must panic with the classified message, got %v", r)
		}
	}()
	JsonEnc_encodeT(0, JsonEnc_float(math.NaN()))
}

func TestMathAndListTwinsMatchErased(t *testing.T) {
	floats := []float64{0, 1, -1, 0.5, 2.75, -3.5, 1e9, math.Inf(1), math.Inf(-1), math.NaN()}
	same := func(a, b float64) bool { return a == b || (math.IsNaN(a) && math.IsNaN(b)) }
	for _, x := range floats {
		pairs := []struct {
			name string
			typ  float64
			era  any
		}{
			{"sqrt", Math_sqrtT(x), Math_sqrt(x)},
			{"sin", Math_sinT(x), Math_sin(x)},
			{"cos", Math_cosT(x), Math_cos(x)},
			{"tan", Math_tanT(x), Math_tan(x)},
			{"log", Math_logT(x), Math_log(x)},
			{"exp", Math_expT(x), Math_exp(x)},
		}
		for _, p := range pairs {
			if !same(p.typ, p.era.(float64)) {
				t.Errorf("%s %v: %v vs %v", p.name, x, p.typ, p.era)
			}
		}
		if !math.IsNaN(x) && !math.IsInf(x, 0) {
			if Math_floorT(x) != Math_floor(x) || Math_ceilT(x) != Math_ceil(x) || Math_roundT(x) != Math_round(x) {
				t.Errorf("floor/ceil/round %v", x)
			}
		}
		for _, y := range floats {
			if !same(Math_powT(x, y), Math_pow(x, y).(float64)) {
				t.Errorf("pow %v %v", x, y)
			}
			if !same(Math_minFloatT(x, y), Math_min(x, y).(float64)) || !same(Math_maxFloatT(x, y), Math_max(x, y).(float64)) {
				t.Errorf("min/max %v %v", x, y)
			}
		}
	}
	ints := []int{0, 1, -1, 3, -7, 100, math.MaxInt32}
	for _, a := range ints {
		if Math_absT(a) != Math_abs(a) {
			t.Errorf("abs %d", a)
		}
		for _, b := range ints {
			if Math_minT(a, b) != Math_min(a, b) || Math_maxT(a, b) != Math_max(a, b) {
				t.Errorf("min/max %d %d", a, b)
			}
			if Basics_modByT(a, b) != Basics_modBy(a, b) {
				t.Errorf("modBy %d %d", a, b)
			}
		}
	}
	for _, r := range [][2]int{{1, 5}, {0, 0}, {3, 1}, {-2, 2}} {
		got := List_rangeT(r[0], r[1])
		want := List_range(r[0], r[1]).([]any)
		if len(got) != len(want) {
			t.Fatalf("range %v: %v vs %v", r, got, want)
		}
		for i := range got {
			if got[i] != want[i] {
				t.Fatalf("range %v: %v vs %v", r, got, want)
			}
		}
	}
	for _, f := range []float64{0, 1.5, -2.25, 1e21, 123456789.125} {
		if String_fromFloatAnyT(f) != String_fromFloat(f) {
			t.Errorf("fromFloat %v", f)
		}
	}
	for _, c := range [][3]string{{"a+", "X", "caaab"}, {"(", "x", "a(b"}, {"```\\w*", "", "```json {}```"}} {
		re := regexForTest(c[0])
		if Regex_replaceT(re, c[1], c[2]) != Regex_replace(re, c[1], c[2]) {
			t.Errorf("regex replace %v", c)
		}
	}
}

// v0.28.0: the length, trim, replace and regex-match twins.
func TestStringLengthTrimReplaceMatchTwinsMatchErased(t *testing.T) {
	for _, s := range twinStrings {
		if got, want := String_lengthT(s), String_length(s); got != want {
			t.Errorf("length %q: %v vs %v", s, got, want)
		}
		if got, want := String_trimT(s), String_trim(s); got != want {
			t.Errorf("trim %q: %q vs %q", s, got, want)
		}
		for _, old := range []string{"", "a", "ö", " "} {
			if got, want := String_replaceT(old, "_", s), String_replace(old, "_", s); got != want {
				t.Errorf("replace %q in %q: %q vs %q", old, s, got, want)
			}
		}
		for _, p := range []string{"^a", "\\s", "[", "ö", "^$"} {
			re := regexForTest(p)
			if got, want := Regex_containsT(re, s), Regex_contains(re, s); got != want {
				t.Errorf("contains %q %q: %v vs %v", p, s, got, want)
			}
		}
	}
}

// The phase 4 twins: String.split / isEmpty / lines over proven strings, and
// System.getenvOr / Secret.reveal / Crypto.sha256 over erased arguments.
func TestSplitLinesEnvSecretShaTwinsMatchErased(t *testing.T) {
	asStrings := func(v any) []string {
		xs := v.([]any)
		out := make([]string, len(xs))
		for i, x := range xs {
			out[i] = x.(string)
		}
		return out
	}
	eq := func(a, b []string) bool {
		return strings.Join(a, "\x00") == strings.Join(b, "\x00") && len(a) == len(b)
	}
	for _, s := range append(twinStrings, "a\nb\n", "\n", "x/y/z", "a://b") {
		if got, want := String_isEmptyT(s), String_isEmpty(s).(bool); got != want {
			t.Errorf("isEmpty %q", s)
		}
		if got, want := String_linesT(s), asStrings(String_lines(s)); !eq(got, want) {
			t.Errorf("lines %q: %q vs %q", s, got, want)
		}
		for _, sep := range []string{"", "/", "://", " ", "ö"} {
			if got, want := String_splitT(sep, s), asStrings(String_split(sep, s)); !eq(got, want) {
				t.Errorf("split %q %q: %q vs %q", sep, s, got, want)
			}
		}
		if got, want := Crypto_sha256T(s), Crypto_sha256(s).(string); got != want {
			t.Errorf("sha256 %q", s)
		}
		if got, want := Secret_revealT(Secret{v: s}), Secret_reveal(Secret{v: s}).(string); got != want {
			t.Errorf("reveal %q", s)
		}
		if got, want := Secret_revealT(s), Secret_reveal(s).(string); got != want {
			t.Errorf("reveal plain %q", s)
		}
	}
	if got, want := System_getenvOrT("TWIN_TEST_UNSET_VARIABLE_Q", "fallback"), System_getenvOr("TWIN_TEST_UNSET_VARIABLE_Q", "fallback").(string); got != want || got != "fallback" {
		t.Errorf("getenvOr default: %q vs %q", got, want)
	}
}

// regexForTest compiles a pattern the way Regex.fromString does, and an
// invalid one to Regex.never (what `Result.withDefault Regex.never` gives).
func regexForTest(p string) any {
	if r, ok := Regex_fromString(p).(SkyResult[any, any]); ok && r.Tag == 0 {
		return r.OkValue
	}
	return Regex_never()
}

// `Result.withDefault` over a proven `SkyResult[E, A]` is lowered to
// `Result_withDefaultT[E, A]` (v0.29.0, lower.rs `result_with_default_plan`).
// It agrees with the erased kernel on an Ok and on an Err.
func TestResultWithDefaultTwinMatchesErased(t *testing.T) {
	ok := Ok[SkyADT, string]("v")
	bad := Err[SkyADT, string](makeErrorT(7, "InvalidInput", "x"))
	for _, r := range []SkyResult[SkyADT, string]{ok, bad} {
		if got, want := Result_withDefaultT("d", r), AsString(Result_withDefault("d", r)); got != want {
			t.Fatalf("withDefaultT %#v: %q, erased %q", r, got, want)
		}
	}
}

// `Maybe.andThen` / `Result.andThen` over a proven argument and continuation
// are lowered to `Maybe_andThenT[A, B]` / `Result_andThenT[E, A, B]` (v0.32.0,
// lower.rs `and_then_plan`). Each runs the continuation on Just / Ok, passes
// Nothing / the Err through, and never calls the continuation then.
func TestAndThenTwinsChainAndShortCircuit(t *testing.T) {
	calls := 0
	half := func(n int) SkyMaybe[int] {
		calls++
		if n%2 == 0 {
			return Just[int](n / 2)
		}
		return Nothing[int]()
	}
	if got := Maybe_andThenT(half, Just[int](8)); got.Tag != 0 || got.JustValue != 4 {
		t.Fatalf("Maybe_andThenT Just 8: %#v", got)
	}
	if got := Maybe_andThenT(half, Just[int](3)); got.Tag != 1 {
		t.Fatalf("Maybe_andThenT Just 3: %#v", got)
	}
	before := calls
	if got := Maybe_andThenT(half, Nothing[int]()); got.Tag != 1 || calls != before {
		t.Fatalf("Maybe_andThenT Nothing: %#v, calls %d -> %d", got, before, calls)
	}
	inc := func(n int) SkyResult[string, int] {
		calls++
		return Ok[string, int](n + 1)
	}
	if got := Result_andThenT(inc, Ok[string, int](1)); got.Tag != 0 || got.OkValue != 2 {
		t.Fatalf("Result_andThenT Ok 1: %#v", got)
	}
	before = calls
	if got := Result_andThenT(inc, Err[string, int]("no")); got.Tag != 1 || got.ErrValue != "no" || calls != before {
		t.Fatalf("Result_andThenT Err: %#v, calls %d -> %d", got, before, calls)
	}
}

// #230: each erased-argument twin returns exactly what its erased kernel
// returns, on typed and erased inputs.
func TestErasedArgumentTwinsMatchErased(t *testing.T) {
	type rec struct {
		Name  string
		Count int
	}
	for _, s := range twinStrings {
		for _, n := range []any{-2, 0, 1, 3, 7} {
			if got, want := String_padLeftT(n, '·', s), String_padLeft(n, '·', s); got != want {
				t.Errorf("padLeft %v %q", n, s)
			}
			if got, want := String_padRightT(n, "x", s), String_padRight(n, "x", s); got != want {
				t.Errorf("padRight %v %q", n, s)
			}
			if got, want := String_repeatT(n, s), String_repeat(n, s); got != want {
				t.Errorf("repeat %v %q", n, s)
			}
			if got, want := Time_formatT(s, n), Time_format(s, n); got != want {
				t.Errorf("format %q %v", s, n)
			}
		}
		if got, want := Char_toCodeAnyT(s), Char_toCode(s); got != want {
			t.Errorf("toCode %q", s)
		}
		if got, want := Encoding_base64EncodeAnyT(s), Encoding_base64Encode(s); got != want {
			t.Errorf("base64Encode %q", s)
		}
		if got, want := Bytes_lengthT(s), Bytes_length(s); got != want {
			t.Errorf("Bytes.length %q", s)
		}
		if got, want := Db_snakeNameT(s+"FieldName"), Db_snakeName(s+"FieldName"); got != want {
			t.Errorf("snakeName %q", s)
		}
		for _, k := range []string{"", "k", "ÀÉÎ"} {
			if got, want := Crypto_hmacSha256T(k, s), Crypto_hmacSha256(k, s); got != want {
				t.Errorf("hmac %q %q", k, s)
			}
			if got, want := Crypto_constantTimeEqualT(k, s), Crypto_constantTimeEqual(k, s); got != want {
				t.Errorf("constantTimeEqual %q %q", k, s)
			}
		}
	}
	for _, c := range []any{'a', 'é', '日', rune(0)} {
		if got, want := Char_toCodeAnyT(c), Char_toCode(c); got != want {
			t.Errorf("toCode %v", c)
		}
	}
	for _, n := range []any{0, -1, 42, math.MaxInt64, math.MinInt64} {
		if got, want := String_fromIntAnyT(n), String_fromInt(n); got != want {
			t.Errorf("fromInt %v", n)
		}
		for _, d := range []any{1, 3, -3, 0} {
			if got, want := Basics_modByAnyT(d, n), Basics_modBy(d, n); got != want {
				t.Errorf("modBy %v %v", d, n)
			}
		}
	}
	for _, f := range []any{0.0, 1.5, -1.5, 2.4999, -0.5} {
		if got, want := Math_roundAnyT(f), Math_round(f); got != want {
			t.Errorf("round %v", f)
		}
	}
	for _, b := range []any{true, false} {
		if got, want := Basics_notAnyT(b), Basics_not(b); got != want {
			t.Errorf("not %v", b)
		}
	}
	for _, parts := range []any{[]string{}, []string{"a", "b"}, []any{"x", "y"}} {
		if got, want := String_joinAnyT(", ", parts), String_join(", ", parts); got != want {
			t.Errorf("join %v", parts)
		}
	}
	for _, conn := range []any{nil, &SkyDb{driver: "pgx"}, &SkyDb{driver: "sqlite"}} {
		if got, want := Db_dialectT(conn), Db_dialect(conn); got != want {
			t.Errorf("dialect %v", conn)
		}
	}
	if got, want := Db_storeProblemT("twin_t", "twin problem"), "twin problem"; got != want {
		t.Errorf("storeProblem %q", got)
	}
	for _, w := range []any{nil, rec{}, 3} {
		for _, snake := range []any{true, false} {
			if got, want := Codec_autoSchemaT(snake, w), Codec_autoSchema(snake, w); got != want {
				t.Errorf("autoSchema %v %v", snake, w)
			}
		}
	}
	for _, ct := range []any{nil, SkyADT{SkyName: "CText"}, SkyADT{SkyName: "CInt"}, &SkyADT{SkyName: "CBool"}, 5} {
		if got, want := Codec_colTypeKindT(ct), Codec_colTypeKind(ct); got != want {
			t.Errorf("colTypeKind %v", ct)
		}
	}
	for _, e := range []any{"plain", fmt.Errorf("go error"), 3} {
		if got, want := Basics_errorToStringT(e), Basics_errorToString(e); got != want {
			t.Errorf("errorToString %v", e)
		}
	}
}

// #230: the typed list twins instantiated at an `any` element (a `[]any`
// list, the list of an erased def) return what the erased kernels return.
func TestListTwinsAtAnyElementMatchErased(t *testing.T) {
	lists := [][]any{nil, {}, {1}, {1, "a", 2.5, true, []any{3}}, {3, 1, 2, 5, 4}}
	for _, xs := range lists {
		same := func(what string, got, want any) {
			t.Helper()
			if !reflect.DeepEqual(listOrValue(got), listOrValue(want)) {
				t.Errorf("%s %v: %#v vs %#v", what, xs, got, want)
			}
		}
		same("reverse", List_reverseT[any](xs), List_reverseAny(xs))
		for _, n := range []int{-1, 0, 2, 9} {
			same("take", List_takeT[any](n, xs), List_take(n, xs))
			same("drop", List_dropT[any](n, xs), List_drop(n, xs))
		}
		same("length", List_lengthT[any](xs), List_length(xs))
		same("isEmpty", List_isEmptyT[any](xs), List_isEmpty(xs))
		show := func(x any) string { return fmt.Sprint(x) }
		same("map", List_mapT[any, string](show, xs), List_mapAny(func(x any) any { return show(x) }, xs))
		isInt := func(x any) bool { _, ok := x.(int); return ok }
		same("filter", List_filterT[any](isInt, xs), List_filterAny(func(x any) any { return isInt(x) }, xs))
		half := func(x any) SkyMaybe[string] {
			if isInt(x) {
				return Just[string](show(x))
			}
			return Nothing[string]()
		}
		// The erased call site narrows the erased result to the slot's type;
		// compare with that, as the typed call site has no narrowing.
		twin, erased := List_filterMapT[any, string](half, xs), AsListT[string](List_filterMap(func(x any) any { return half(x) }, xs))
		if !reflect.DeepEqual(twin, erased) {
			t.Errorf("filterMap %v: %#v vs %#v", xs, twin, erased)
		}
		at := func(i int, x any) string { return fmt.Sprint(i, x) }
		same("indexedMap", List_indexedMapT[any, string](at, xs), List_indexedMap(func(i, x any) any { return at(AsInt(i), x) }, xs))
	}
}
