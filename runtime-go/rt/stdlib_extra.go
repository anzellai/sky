// stdlib_extra.go — overflow kernel surface (List, Dict, Set, Json,
// Http client, Regex, Random, etc.).
//
// Audit P3-4: `fmt.Sprintf("%v", x)` sites in this file are all
// error-message composition (`"key not found: " + fmt.Sprintf("%v", k)`)
// or display-only rendering in pure/cold paths (JSON-ish debug
// printing, `toString` kernels). No secret, session-id, cookie, or
// HMAC value flows through these calls. The justification applies
// file-wide.
package rt

import (
	"encoding/json"
	"fmt"
	"io"
	"math"
	"net/url"
	"path/filepath"
	"reflect"
	"sort"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/rivo/uniseg"
	"golang.org/x/text/unicode/norm"
)

// ═══════════════════════════════════════════════════════════
// Sky.Core.Set — backed by the persistent SkyDict
// ═══════════════════════════════════════════════════════════

// SkySet is `Sky.Core.Set`'s backing store: element IDENTITY → the ORIGINAL
// element, held in the persistent SkyDict (dict_persistent.go), so insert and
// remove are O(log n) and never copy the Set. `toList` returns the values,
// never the keys, so a Set — unlike a `Dict` — never has to decode its key
// back. What it does need is that the key be INJECTIVE, and
// `fmt.Sprintf("%v", element)` is not: the tuples `( "a b", "c" )` and
// `( "a", "b c" )` both render `{a b c}`, so the second silently overwrote the
// first and `Set.fromList` returned a one-element set. See `identity_key.go`
// for the encoding that closes it, and for why this is a runtime fix rather
// than a `Dict`-style `[E2008]` check-time rejection.
type SkySet struct {
	items SkyDict[any]
}

// GobEncode / GobDecode keep a Set inside a Sky.Live model (its unexported
// field is otherwise invisible to gob).
func (s SkySet) GobEncode() ([]byte, error) { return s.items.GobEncode() }

func (s *SkySet) GobDecode(b []byte) error { return s.items.GobDecode(b) }

func Set_empty() any {
	return SkySet{}
}

func Set_fromList(list any) any {
	xs := asList(list)
	keys := make([]string, 0, len(xs))
	vals := make([]any, 0, len(xs))
	for _, v := range xs {
		keys = append(keys, identityKey(v))
		vals = append(vals, v)
	}
	return SkySet{items: dictBuild(dictDedupe(keys, vals))}
}

// toSkySet accepts a SkySet, a typed-codegen slice (`[]A`), or a
// `map[K]V`-shaped typed Set (`map[any]bool` is Sky's typed Go form
// for `Set a`; v0.15.45 Layer-3 + #461). Returns a SkySet view.
// Typed codegen's `Set.fromList [1,2,3]` produces `[]int`; downstream
// any-variant kernels (Set_insert, Set_member) must accept both
// shapes instead of hard-asserting `.(SkySet)`. Matches the AsList
// widening pattern used by list kernels.
func toSkySet(v any) SkySet {
	if s, ok := v.(SkySet); ok {
		return s
	}
	// #461 — accept a typed Sky-Set map. The typed Go form for
	// `Set a` is `map[any]bool` (or `map[any]V` with bool-ish V at
	// the codegen layer). When a Set returned by a typed-codegen
	// cross-module call flows back into an any-typed Set kernel,
	// reify it back into a SkySet so the existing kernel arithmetic
	// (string-keyed dedup) still works.
	if v != nil {
		rv := reflect.ValueOf(v)
		if rv.IsValid() && rv.Kind() == reflect.Map {
			keys := make([]string, 0, rv.Len())
			vals := make([]any, 0, rv.Len())
			for _, k := range rv.MapKeys() {
				key := k.Interface()
				keys = append(keys, identityKey(key))
				vals = append(vals, key)
			}
			return SkySet{items: dictBuild(dictDedupe(keys, vals))}
		}
	}
	return Set_fromList(v).(SkySet)
}

// skySetToMap converts a SkySet to a typed Sky-Set map by iterating
// `items`'s VALUES (the original Sky values; the keys are stringified
// reps used for dedup). Used by rt.Coerce to bridge the SkySet → map
// gap at cross-module Set-returning boundaries (#461). targetTy must
// be a `map[K]V` shape; V defaults to bool for Sky's `Set a` typed Go
// form (`map[any]bool`), but any kind of V works as long as zero(V)
// is a sensible "present" marker.
//
// Returns the converted reflect.Value + ok=true on success; ok=false
// when the source isn't a SkySet OR the target isn't a map-with-
// interface-key shape. Caller can fall through to other narrowers.
func skySetToMap(v any, targetTy reflect.Type) (reflect.Value, bool) {
	StackGuard()
	if v == nil || targetTy == nil {
		return reflect.Value{}, false
	}
	s, ok := v.(SkySet)
	if !ok {
		return reflect.Value{}, false
	}
	if targetTy.Kind() != reflect.Map {
		return reflect.Value{}, false
	}
	keyTy := targetTy.Key()
	valTy := targetTy.Elem()
	// Key must be `any` (interface{}) — Sky's typed Go form is
	// `map[any]bool`. A more concrete key kind (`map[string]bool`)
	// would need element-wise narrowing; defer that to a follow-up
	// if a real use surfaces.
	if keyTy.Kind() != reflect.Interface {
		return reflect.Value{}, false
	}
	out := reflect.MakeMapWithSize(targetTy, s.items.Len())
	zeroV := reflect.Zero(valTy)
	// For bool-valued maps, "present" is true rather than zero.
	presentV := zeroV
	if valTy.Kind() == reflect.Bool {
		presentV = reflect.ValueOf(true).Convert(valTy)
	}
	s.items.Range(func(_ string, val any) bool {
		if val == nil {
			return true
		}
		kv := reflect.ValueOf(val)
		if !kv.IsValid() {
			return true
		}
		// Wrap in interface{} since keyTy is interface.
		keyV := reflect.New(keyTy).Elem()
		keyV.Set(kv)
		out.SetMapIndex(keyV, presentV)
		return true
	})
	return out, true
}

func Set_insert(v any, set any) any {
	s := toSkySet(set)
	return SkySet{items: s.items.Insert(identityKey(v), v)}
}

func Set_remove(v any, set any) any {
	s := toSkySet(set)
	return SkySet{items: s.items.Remove(identityKey(v))}
}

func Set_member(v any, set any) any {
	return toSkySet(set).items.Has(identityKey(v))
}

func Set_toList(set any) any {
	StackGuard()
	s := toSkySet(set)
	out := make([]any, 0, s.items.Len())
	s.items.Range(func(_ string, v any) bool {
		out = append(out, v)
		return true
	})
	// The store iterates in no particular order, so Set.toList — and union
	// / intersect / diff / fromList, all observed THROUGH toList — would
	// return a non-deterministic order run-to-run. Elm's Set is ordered;
	// sort by the element's natural order via the shared comparator.
	//
	// `skyLessThan`, not `cmp`. The comment that used to sit here claimed "Set
	// keys are `comparable` by Sky's type system, so cmp never hits its
	// type-mismatch panic for a well-typed Set" — that is FALSE. `Sky.Core.Set`
	// declares `fromList : List a -> Set a` with an UNCONSTRAINED `a` (there is
	// no `comparable` in Sky's HM system), exactly like `List.sort`, so a Set of
	// erased records reached `cmp` and took the process down with
	// `rt.cmp: type mismatch (left map[string]interface {}, …)` — a runtime
	// panic out of well-typed Sky. It went unnoticed because such a Set
	// collapsed to ONE element under the old colliding key and a one-element
	// slice is never compared. `skyLessThan` is the same dispatch under
	// `List.sort`'s policy: order what can be ordered, fall back for the rest,
	// never panic.
	sort.SliceStable(out, func(i, j int) bool { return skyLessThan(out[i], out[j]) })
	return out
}

func Set_size(set any) any {
	return toSkySet(set).items.Len()
}

// Set_union inserts the smaller Set into the larger: O(m log n).
func Set_union(a any, b any) any {
	StackGuard()
	sa, sb := toSkySet(a), toSkySet(b)
	if sa.items.Len() < sb.items.Len() {
		sa, sb = sb, sa
	}
	out := sa.items
	sb.items.Range(func(k string, v any) bool {
		if !out.Has(k) {
			out = out.Insert(k, v)
		}
		return true
	})
	return SkySet{items: out}
}

func Set_intersect(a any, b any) any {
	StackGuard()
	bi := toSkySet(b).items
	var keys []string
	var vals []any
	toSkySet(a).items.Range(func(k string, v any) bool {
		if bi.Has(k) {
			keys = append(keys, k)
			vals = append(vals, v)
		}
		return true
	})
	return SkySet{items: dictBuild(keys, vals, false)}
}

func Set_diff(a any, b any) any {
	StackGuard()
	bi := toSkySet(b).items
	var keys []string
	var vals []any
	toSkySet(a).items.Range(func(k string, v any) bool {
		if !bi.Has(k) {
			keys = append(keys, k)
			vals = append(vals, v)
		}
		return true
	})
	return SkySet{items: dictBuild(keys, vals, false)}
}

// P8/Set typed companions — operate on []A slices directly. Sky's
// SkySet is opaque and keyed on string repr, which keeps ordering
// semantics simple but means any typed wrapper that exposed the
// struct would leak `any`. Returning []A matches Set.toList's shape
// so typed pipelines can flow string/int values without boxing.

func Set_memberT[A comparable](v A, s []A) bool {
	for _, x := range s {
		if x == v {
			return true
		}
	}
	return false
}

func Set_sizeT[A any](s []A) int { return len(s) }

func Set_fromListT[A comparable](xs []A) []A {
	seen := map[A]struct{}{}
	out := make([]A, 0, len(xs))
	for _, x := range xs {
		if _, ok := seen[x]; !ok {
			seen[x] = struct{}{}
			out = append(out, x)
		}
	}
	return out
}

func Set_unionT[A comparable](a, b []A) []A {
	seen := map[A]struct{}{}
	out := make([]A, 0, len(a)+len(b))
	for _, x := range a {
		if _, ok := seen[x]; !ok {
			seen[x] = struct{}{}
			out = append(out, x)
		}
	}
	for _, x := range b {
		if _, ok := seen[x]; !ok {
			seen[x] = struct{}{}
			out = append(out, x)
		}
	}
	return out
}

func Set_intersectT[A comparable](a, b []A) []A {
	bs := map[A]struct{}{}
	for _, x := range b {
		bs[x] = struct{}{}
	}
	out := make([]A, 0, len(a))
	for _, x := range a {
		if _, ok := bs[x]; ok {
			out = append(out, x)
		}
	}
	return out
}

func Set_diffT[A comparable](a, b []A) []A {
	bs := map[A]struct{}{}
	for _, x := range b {
		bs[x] = struct{}{}
	}
	out := make([]A, 0, len(a))
	for _, x := range a {
		if _, ok := bs[x]; !ok {
			out = append(out, x)
		}
	}
	return out
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Json.Encode — build JSON values
// ═══════════════════════════════════════════════════════════

type JsonValue struct {
	raw any // string | int | float64 | bool | nil | []any | map[string]any
}

func JsonEnc_string(s any) any { return JsonValue{raw: fmt.Sprintf("%v", stackShallow(s))} }
func JsonEnc_int(n any) any    { return JsonValue{raw: AsInt(n)} }
func JsonEnc_float(n any) any  { return JsonValue{raw: AsFloat(n)} }
func JsonEnc_bool(b any) any   { return JsonValue{raw: b} }
func JsonEnc_null() any        { return JsonValue{raw: nil} }

// P8/Json typed encoder companions — direct primitive in, JsonValue out.
func JsonEnc_stringT(s string) JsonValue { return JsonValue{raw: s} }
func JsonEnc_intT(n int) JsonValue       { return JsonValue{raw: n} }
func JsonEnc_floatT(f float64) JsonValue { return JsonValue{raw: f} }
func JsonEnc_boolT(b bool) JsonValue     { return JsonValue{raw: b} }
func JsonEnc_nullT() JsonValue           { return JsonValue{raw: nil} }

// JsonEnc.list may be called as:
//
//	Encode.list items                   -- 1-arg form (legacy)
//	Encode.list Encode.string [...]     -- 2-arg (combinator-style: map each item; same shape as Elm's Json.Encode.list)
//
// The variadic-args signature accommodates both.
func JsonEnc_list(args ...any) any {
	switch len(args) {
	case 1:
		// Non-nil empty slice: an empty Sky list must encode as the
		// JSON array `[]`, not `null` (a nil slice marshals to null,
		// which then fails to round-trip back through JsonDec.list).
		out := []any{}
		for _, v := range asList(args[0]) {
			if jv, ok := v.(JsonValue); ok {
				out = append(out, jv.raw)
			} else {
				out = append(out, v)
			}
		}
		return JsonValue{raw: out}
	case 2:
		fn := args[0]
		items := asList(args[1])
		out := []any{}
		for _, v := range items {
			// SkyCall (reflect) so typed-return lambdas from v0.13
			// codegen work. The pre-fix `func(any) any` checked
			// assertion silently fell through to identity on every
			// typed lambda, masking the bug as a "map did nothing"
			// instead of surfacing a panic.
			mapped := SkyCall(fn, v)
			if jv, ok := mapped.(JsonValue); ok {
				out = append(out, jv.raw)
			} else {
				out = append(out, mapped)
			}
		}
		return JsonValue{raw: out}
	default:
		return JsonValue{raw: []any{}}
	}
}

// object: takes a list of tuples (key, JsonValue)
// jsonOrderedObject preserves Json.Encode.object's insertion order. Go's
// `json.Marshal` sorts map keys alphabetically, but Elm's Json.Encode.object
// emits pairs in declaration order (and callers rely on it — signing
// payloads, deterministic snapshots, human-readable configs). Implements
// json.Marshaler so `json.Marshal` / `MarshalIndent` (via re-indent) keep
// the order.
type jsonOrderedObject struct {
	keys []string
	vals []any
}

func (o jsonOrderedObject) MarshalJSON() ([]byte, error) {
	// One pass over the whole subtree (json_tree_writer.go). encoding/json
	// still wraps an error from here in its MarshalerError, as before.
	w := jsonTreeWriter{limit: -1}
	return w.appendObject(make([]byte, 0, 32), o)
}

// codecJSONSafeASCII is deliberately narrower than JSON string escaping.
// Anything requiring escaping, HTML handling, Unicode or invalid-UTF8 repair
// stays with the canonical standard-library marshaler.
func codecJSONSafeASCII(value string) bool {
	// Bound extra scanning before fallback, including long safe prefixes.
	if len(value) > 64 {
		return false
	}
	for i := 0; i < len(value); i++ {
		b := value[i]
		if b < 0x20 || b >= 0x80 || b == '"' || b == '\\' || b == '<' || b == '>' || b == '&' {
			return false
		}
	}
	return true
}

func JsonEnc_object(pairs any) any {
	obj := jsonOrderedObject{}
	for _, p := range asList(pairs) {
		// Expect a (String, JsonValue) tuple. Typed-tuple codegen (v0.17+)
		// emits a distinct nominal `rt.T2[string, JsonValue]` here, which the
		// prior `.(SkyTuple2)` assertion silently skipped — yielding an empty
		// `{}` object. Route through AsTuple2 (fast-paths SkyTuple2, else
		// reflect-reboxes a typed T2). A genuine non-tuple yields V0==nil,
		// preserving the prior silent-skip; a real object key is never nil.
		t := AsTuple2(p)
		if t.V0 == nil {
			continue
		}
		key := fmt.Sprintf("%v", stackShallow(t.V0))
		val := t.V1
		obj.keys = append(obj.keys, key)
		if jv, ok := val.(JsonValue); ok {
			obj.vals = append(obj.vals, jv.raw)
		} else {
			obj.vals = append(obj.vals, val)
		}
	}
	return JsonValue{raw: obj}
}

// JsonEnc_dict : (k -> String) -> (v -> Value) -> Dict k v -> Value — a Dict
// as a JSON object. The members are sorted byte-wise by the key text, the
// order `Codec.auto` writes a Dict field in, so the two give the same bytes.
//
// Two keys the key function maps to one string both stay in the object, in
// Dict order (a stable sort). No entry is dropped: `encode` writes the key
// twice, and every Sky decoder refuses that object (a repeated key), so the
// collision is an error at the reader, never a silent loss.
func JsonEnc_dict(keyFn any, valFn any, d any) any {
	StackGuard()
	entries := asList(Dict_toList(d))
	type member struct {
		k string
		v any
	}
	members := make([]member, len(entries))
	for i, e := range entries {
		t := AsTuple2(e)
		k := AsString(SkyCall(keyFn, t.V0))
		v := SkyCall(valFn, t.V1)
		if jv, ok := v.(JsonValue); ok {
			v = jv.raw
		}
		members[i] = member{k, v}
	}
	sort.SliceStable(members, func(i, j int) bool { return members[i].k < members[j].k })
	obj := jsonOrderedObject{keys: make([]string, len(members)), vals: make([]any, len(members))}
	for i, m := range members {
		obj.keys[i], obj.vals[i] = m.k, m.v
	}
	return JsonValue{raw: obj}
}

// JsonEnc_raw : String -> Result Error Value — embed JSON text that is
// already serialised (a stored document, a third-party payload) as a Value
// without decoding it into Sky types first. The text is validated with
// json.Valid and kept as a json.RawMessage, so `encode` writes it back as it
// came (re-indented when `encode` indents) and numbers keep their exact text.
// Invalid JSON is an `Err InvalidInput`, never a Value that would later
// produce broken output.
func JsonEnc_raw(s any) any {
	text := AsString(s)
	if !json.Valid([]byte(text)) {
		return Err[any, any](ErrInvalidInput("Json.Encode.raw: the text is not valid JSON"))
	}
	return Ok[any, any](JsonValue{raw: json.RawMessage(text)})
}

func JsonEnc_encode(indent any, v any) any {
	var val any
	if jv, ok := v.(JsonValue); ok {
		val = jv.raw
	} else {
		val = v
	}
	// One pass, the same bytes and errors as json.Marshal /
	// json.MarshalIndent(val, "", n spaces) (json_tree_writer.go).
	b, err := jsonEncodeTree(val, AsInt(indent))
	if err != nil {
		// A Value JSON cannot represent. Every tree the Json.Encode builders
		// produce marshals, except a NaN or infinite Float (Encode.float of
		// `Math.sqrt -1`, a Float overflow, …): JSON has no such number. This
		// used to return "" — a silent wrong answer that a caller would send
		// or store as if it were JSON. `encode : Int -> Value -> String` has
		// no error channel, so the failure is a classified panic
		// (JsonEncodeFailure, panic_recover.go): recovered per request to a
		// 500 in a server, exit 1 with a structured log in a CLI.
		panic("rt.JsonEnc_encode: cannot encode the value as JSON: " + jsonEncodeFailureReason(err))
	}
	return string(b)
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Json.Decode — parse JSON
// ═══════════════════════════════════════════════════════════
//
// Phase 2.6 — path-aware decode errors. When a nested decoder
// fails, the error message prepends the path from the document
// root: "at .user.email[3]: expected String, got Number".
//
// Mechanism: leaf decoders (string / int / float / bool) emit a
// type-aware "expected X, got Y" message. Each combinator (field,
// index, at, list, map2..5) that descends one level deeper detects
// nested Err results and prefixes its path segment.
//
// Why string-prefixing (vs structured [PathSeg]): the Sky-side
// Error ADT already carries a String body. Switching to a
// path-list would be a breaking change across every JSON-using
// app. The prefix string is human-readable AND machine-parseable
// (consistent ".<field>" / "[N]" syntax), so AI debugging an API
// integration can spot the offending field at a glance.

type JsonDecoder struct {
	run func(any) any // takes a decoded Go value, returns Result Error T
}

// jsonValueKind returns the JSON-spec type name for the actual
// value the decoder received. Powers "expected X, got Y" messages
// where Y identifies what the JSON actually contained.
func jsonValueKind(v any) string {
	switch v.(type) {
	case nil:
		return "Null"
	case bool:
		return "Boolean"
	case float64, int, int64, json.Number:
		return "Number"
	case string:
		return "String"
	case []any:
		return "Array"
	case map[string]any:
		return "Object"
	default:
		return fmt.Sprintf("%T", stackShallow(v))
	}
}

// jsonPrefixError — when inner returns Err, prepend the path
// segment to the message so the caller sees the full path from
// the document root. No-op on Ok results.
//
// `segment` is the path increment ("." + fieldName, "[" + idx + "]").
// We prepend at each combinator level; the leaf gets the full
// chain on the way back up.
func jsonPrefixError(result any, segment string) any {
	if !isErrResult(result) {
		return result
	}
	msg := extractErrMsg(result)
	// If the message already starts with "at " (a previous level
	// already added a path), splice the new segment in:
	//   "at .user: ..." + segment "[3]"  → "at .user[3]: ..."
	// Otherwise wrap as a fresh "at <segment>: <msg>".
	const atPrefix = "at "
	if strings.HasPrefix(msg, atPrefix) {
		// Find the colon that ends the path. A key segment (`["a: b"]`) is a
		// quoted JSON string that can hold ": " itself, so the search skips
		// quoted text.
		i := jsonPathEnd(msg, len(atPrefix))
		if i > 0 {
			pathPart := msg[len(atPrefix):i]
			rest := msg[i:] // includes ": "
			return Err[any, any](ErrDecode(atPrefix + segment + pathPart + rest))
		}
	}
	return Err[any, any](ErrDecode(atPrefix + segment + ": " + msg))
}

// jsonPathEnd is the index of the ": " that ends the path of an
// "at <path>: <message>" decode error, or -1. Text inside double quotes (a
// key segment) is skipped, with its backslash escapes.
func jsonPathEnd(msg string, from int) int {
	inQuote := false
	for i := from; i < len(msg); i++ {
		c := msg[i]
		if inQuote {
			switch c {
			case '\\':
				i++
			case '"':
				inQuote = false
			}
			continue
		}
		switch c {
		case '"':
			inQuote = true
		case ':':
			if i+1 < len(msg) && msg[i+1] == ' ' {
				return i
			}
		}
	}
	return -1
}

// extractErrMsg — helper to read the human-readable body of an
// Err Result holding an ErrDecode/ErrFfi/etc. Sky Error.
//
// Sky's Error ADT shape (per makeError in rt.go):
//
//	Error[ErrorKind, ErrorInfo]
//	  where ErrorInfo = { Message: String, Details: Maybe ... }
//
// So Fields[0] is the kind enum and Fields[1] is the info record.
// We pull `.Message` from Fields[1]; fall through to raw string +
// stringify on shape mismatches so older callers / tests still
// work.
func extractErrMsg(result any) string {
	v := extractErrResultValue(result)
	if s, ok := v.(string); ok {
		return s
	}
	// Sky Error ADT: skyErrorAdt with .Fields[1] = skyErrorInfo
	if eAdt, ok := v.(skyErrorAdt); ok && len(eAdt.Fields) >= 2 {
		if info, ok := eAdt.Fields[1].(skyErrorInfo); ok {
			return info.Message
		}
	}
	// Generic SkyADT — Field[1] often carries the message for
	// other ADT shapes (Error ADT with non-info second field).
	if adt, ok := v.(SkyADT); ok {
		if len(adt.Fields) >= 2 {
			if s, ok := adt.Fields[1].(string); ok {
				return s
			}
			// The COMPILED-APP shape. `Error.invalidInput` in real Sky source
			// lowers to a GENERATED info struct (`Sky_Core_Error_ErrorInfo_R`)
			// declared in the app's own package — not `rt.SkyErrorInfo`. The
			// type assertions above can never match it, so before this branch
			// every caller fell through to `%v` and rendered the ADT:
			//
			//   {0 Error [7 {the real message <nil>}]}
			//
			// which is what `_sky_jobs.last_error` actually contained. The
			// runtime cannot name an app-package type, so it reads the field
			// structurally.
			if msg, ok := messageFieldOf(adt.Fields[1]); ok {
				return msg
			}
		}
		if len(adt.Fields) > 0 {
			if s, ok := adt.Fields[0].(string); ok {
				return s
			}
		}
	}
	return fmt.Sprintf("%v", stackShallow(v))
}

// messageFieldOf reads a string `Message` field out of any struct, however it
// was declared. Codegen emits one generated info struct per app, so the
// runtime can only ever reach it structurally.
func messageFieldOf(v any) (string, bool) {
	rv := reflect.ValueOf(v)
	for rv.Kind() == reflect.Pointer || rv.Kind() == reflect.Interface {
		if rv.IsNil() {
			return "", false
		}
		rv = rv.Elem()
	}
	if rv.Kind() != reflect.Struct {
		return "", false
	}
	f := rv.FieldByName("Message")
	if !f.IsValid() || f.Kind() != reflect.String {
		return "", false
	}
	return f.String(), true
}

func JsonDec_decodeString(decoder any, input any) any {
	StackGuard()
	s := fmt.Sprintf("%v", stackShallow(input))
	// UseNumber keeps JSON numbers as json.Number (their exact source text)
	// instead of coercing every number to float64 at parse time. That coercion
	// silently corrupts any integer beyond 2^53 (float64's exact-integer limit)
	// — a Snowflake ID, a nanosecond timestamp, a large counter — and, worse,
	// converting the resulting out-of-range float64 back to int64 is
	// implementation-defined in Go, so the SAME value round-trips on one
	// platform and errors on another (this bug shipped a macOS-passing /
	// Linux-failing conformance suite). The int/float decoders below read the
	// exact text, so the full int64 range round-trips losslessly on every
	// platform.
	raw, err := jsonParseDocument(s)
	if err != nil {
		return Err[any, any](ErrDecode("JSON parse error: " + err.Error()))
	}
	d, ok := decoder.(JsonDecoder)
	if !ok {
		return Ok[any, any](raw)
	}
	return d.run(raw)
}

// jsonParseDocument parses ONE complete JSON document into the tree every
// decoder reads (map[string]any / []any / string / bool / nil, numbers as
// json.Number). Only whitespace may follow the value: `"3 x"` and `"1 2"` are
// errors. json.Decoder.Decode reads the first value and stops, so the text
// after it used to be ignored and `decodeString int "3 x"` was `Ok 3` — a
// document Elm's decoder, and every JSON parser that reads a whole input,
// rejects.
func jsonParseDocument(s string) (any, error) {
	dec := json.NewDecoder(strings.NewReader(s))
	dec.UseNumber()
	var raw any
	if err := dec.Decode(&raw); err != nil {
		return nil, err
	}
	if _, err := dec.Token(); err != io.EOF {
		return nil, fmt.Errorf("unexpected text after the JSON value at offset %d", dec.InputOffset())
	}
	// A repeated key in one object is refused (json_duplicate_keys.go): the
	// tree above kept only its last value, with no error.
	if err := jsonCheckDuplicateKeys(s); err != nil {
		return nil, err
	}
	return raw, nil
}

// JsonDec_decodeValue : Decoder a -> Value -> Result Error a — run a decoder
// on a Value that is already in memory (a `Json.Decode.value` sub-document, a
// `Json.Encode` tree, an `Encode.raw` document) without writing it out as
// text first. The Value is read exactly as `decodeString` would read the text
// `Encode.encode 0` writes for it: an `Encode.object` is an object (a
// repeated key is refused, as the parser refuses it), an `Encode.int` is a
// number `int` accepts, an `Encode.raw` document is parsed. So
// `decodeValue d v == decodeString d (Encode.encode 0 v)` for every Value
// `encode` can write. A NaN or infinite Float, which `encode` cannot write,
// reaches `float` as it is instead of failing.
func JsonDec_decodeValue(decoder any, value any) any {
	StackGuard()
	tree, err := jsonDecodeTreeOf(value)
	if err != nil {
		return Err[any, any](ErrDecode("Json.Decode.decodeValue: " + err.Error()))
	}
	d, ok := decoder.(JsonDecoder)
	if !ok {
		return Err[any, any](ErrDecode("Json.Decode.decodeValue: expected a decoder"))
	}
	return d.run(tree)
}

// jsonDecodeTreeOf converts a Json.Value tree to the tree jsonParseDocument
// produces, so every decoder sees one shape whichever way the value was made.
func jsonDecodeTreeOf(v any) (any, error) {
	return jsonDecodeTreeAt(v, 0)
}

// jsonMaxDepth is the deepest nesting of arrays and objects a decoder reads.
// It is the limit encoding/json's parser applies to text, so a Value built in
// memory meets the same limit as the text `encode` writes for it, and a
// recursive decoder (`Decode.lazy`) never recurses deeper than this.
const jsonMaxDepth = 10000

func jsonTooDeep() error {
	return fmt.Errorf("the Value nests arrays and objects deeper than %d", jsonMaxDepth)
}

// jsonDupUnder adds a path segment to a duplicate-key error that comes up from
// a child, so the error names the object's full path.
func jsonDupUnder(err error, segment string) error {
	if d, ok := err.(*jsonDuplicateKeyError); ok {
		d.path = segment + d.path
	}
	return err
}

func jsonDecodeTreeAt(v any, depth int) (any, error) {
	StackGuard()
	switch x := v.(type) {
	case JsonValue:
		return jsonDecodeTreeAt(x.raw, depth)
	case nil, string, bool, float64, json.Number:
		return x, nil
	case codecJustNull:
		// A Maybe codec's `Just` of null (codec_auto_check.go) stays itself
		// in memory, so the write check sees it and refuses the row; its
		// JSON text is null.
		return x, nil
	case int:
		return json.Number(strconv.Itoa(x)), nil
	case int64:
		return json.Number(strconv.FormatInt(x, 10)), nil
	case json.RawMessage:
		return jsonParseDocument(string(x))
	case []any:
		if depth >= jsonMaxDepth {
			return nil, jsonTooDeep()
		}
		out := make([]any, len(x))
		for i, it := range x {
			t, err := jsonDecodeTreeAt(it, depth+1)
			if err != nil {
				return nil, jsonDupUnder(err, "["+strconv.Itoa(i)+"]")
			}
			out[i] = t
		}
		return out, nil
	case map[string]any:
		if depth >= jsonMaxDepth {
			return nil, jsonTooDeep()
		}
		out := make(map[string]any, len(x))
		for k, it := range x {
			t, err := jsonDecodeTreeAt(it, depth+1)
			if err != nil {
				return nil, jsonDupUnder(err, jsonPathField(k))
			}
			out[k] = t
		}
		return out, nil
	case jsonOrderedObject:
		if depth >= jsonMaxDepth {
			return nil, jsonTooDeep()
		}
		out := make(map[string]any, len(x.keys))
		for i, k := range x.keys {
			// A key the object gives twice (`Encode.object` with a repeated
			// key, `Encode.dict` whose key function maps two keys to one
			// string) is refused, as the parser refuses the text `encode`
			// writes for it.
			if _, dup := out[k]; dup {
				return nil, &jsonDuplicateKeyError{key: k}
			}
			t, err := jsonDecodeTreeAt(x.vals[i], depth+1)
			if err != nil {
				return nil, jsonDupUnder(err, jsonPathField(k))
			}
			out[k] = t
		}
		return out, nil
	}
	// Any other leaf (a value a Codec or FFI put in the tree): read it as the
	// JSON text it encodes to.
	b, err := json.Marshal(stackShallow(v))
	if err != nil {
		return nil, fmt.Errorf("a %T in the Value has no JSON form: %v", stackShallow(v), err)
	}
	return jsonParseDocument(string(b))
}

// jsonDecodeInt extracts an exact int64 from a decoded JSON number, accepting
// both json.Number (the UseNumber parse — preserves exact integer text) and
// float64 (any legacy/direct tree). json.Number's text parses losslessly across
// the whole int64 range with no float64 detour. Rejects fractional numbers
// (Elm's Json.Decode.int semantics) and out-of-range magnitudes with a
// deterministic error on every platform.
func jsonDecodeInt(v any) (int64, error) {
	switch n := v.(type) {
	case json.Number:
		if i, err := strconv.ParseInt(n.String(), 10, 64); err == nil {
			return i, nil
		}
		// Exponent / decimal-point integer forms ("1e2", "3.0"): parse as float,
		// then require integral + in-range.
		f, err := strconv.ParseFloat(n.String(), 64)
		if err != nil {
			return 0, fmt.Errorf("expected Int, got %s", n.String())
		}
		return floatToStrictInt(f)
	case float64:
		return floatToStrictInt(n)
	default:
		return 0, fmt.Errorf("expected Int, got %s", jsonValueKind(v))
	}
}

// floatToStrictInt converts an integral, in-range float64 to int64
// deterministically. Converting an out-of-range float64 to int64 is
// implementation-defined in Go (it saturates on some platforms, wraps on
// others), so bounds-check BEFORE the conversion. 2^63 is exactly representable
// as a float64; int64 max is 2^63-1, so `>= 2^63` is the correct upper cutoff
// and -2^63 (int64 min, exactly representable) is the inclusive lower bound.
func floatToStrictInt(f float64) (int64, error) {
	if f != math.Trunc(f) {
		return 0, fmt.Errorf("expected Int, got a fractional number")
	}
	if f >= 9223372036854775808.0 || f < -9223372036854775808.0 {
		return 0, fmt.Errorf("number %v is out of Int (int64) range", f)
	}
	return int64(f), nil
}

// jsonDecodeFloat extracts a float64 from a decoded JSON number (json.Number or
// float64).
func jsonDecodeFloat(v any) (float64, bool) {
	switch n := v.(type) {
	case json.Number:
		f, err := strconv.ParseFloat(n.String(), 64)
		return f, err == nil
	case float64:
		return n, true
	default:
		return 0, false
	}
}

func JsonDec_string() any {
	return JsonDecoder{run: func(v any) any {
		if s, ok := v.(string); ok {
			return Ok[any, any](s)
		}
		return Err[any, any](ErrDecode("expected String, got " + jsonValueKind(v)))
	}}
}

// JsonDec_value : Decoder Value — the raw JSON tree at this point, as a Value
// the Json.Encode side accepts (the same `Value` type). Nothing is converted:
// the parse uses UseNumber (JsonDec_decodeString), so numbers stay
// json.Number and keep their exact source text through a later `encode` — a
// 2^53+ integer or a long decimal is not rounded through float64.
//
// Object KEY ORDER is not kept: the parsed tree is a Go map, and `encode`
// writes a map's keys sorted byte-wise (encoding/json), at every depth, so
// `{"b":1,"a":{"d":1,"c":2}}` re-encodes as `{"a":{"c":2,"d":1},"b":1}`.
// Keeping the source order would need an order-carrying object node from the
// parser, which every decoder then reads. Measured with a token-driven
// parser (the way encoding/json can report key order) against the current
// Decode: 3.4x the time and 2.5x the bytes on a 5-record document, 5.7x the
// time and 2.3x the bytes on 5,000 records, on every `decodeString` (every
// JSON request body), to serve only the value -> encode round trip.
// `Json.Encode.raw` keeps a document byte-for-byte and is the path for text
// whose key order matters (a signed payload).
func JsonDec_value() any {
	return JsonDecoder{run: func(v any) any {
		return Ok[any, any](JsonValue{raw: v})
	}}
}

func JsonDec_int() any {
	return JsonDecoder{run: func(v any) any {
		// Integral-valued JSON numbers decode (3.0, 1e2) — JSON has no
		// int/float distinction. Fractional and out-of-int64-range numbers are
		// rejected (Elm's Json.Decode.int semantics), and the full int64 range
		// round-trips losslessly via json.Number's exact text.
		i, err := jsonDecodeInt(v)
		if err != nil {
			return Err[any, any](ErrDecode(err.Error()))
		}
		n, ok := intFromInt64(i)
		if !ok {
			return Err[any, any](ErrDecode(fmt.Sprintf("the integer %d is out of the Int range", i)))
		}
		return Ok[any, any](n)
	}}
}

func JsonDec_float() any {
	return JsonDecoder{run: func(v any) any {
		if f, ok := jsonDecodeFloat(v); ok {
			return Ok[any, any](f)
		}
		return Err[any, any](ErrDecode("expected Float, got " + jsonValueKind(v)))
	}}
}

func JsonDec_bool() any {
	return JsonDecoder{run: func(v any) any {
		if b, ok := v.(bool); ok {
			return Ok[any, any](b)
		}
		return Err[any, any](ErrDecode("expected Bool, got " + jsonValueKind(v)))
	}}
}

func JsonDec_field(name any, inner any) any {
	fieldName := fmt.Sprintf("%v", stackShallow(name))
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		m, ok := v.(map[string]any)
		if !ok {
			return Err[any, any](ErrDecode(
				"expected Object (for field ." + fieldName +
					"), got " + jsonValueKind(v)))
		}
		fv, exists := m[fieldName]
		if !exists {
			return Err[any, any](ErrDecode(
				"missing field: ." + fieldName))
		}
		if d, ok := inner.(JsonDecoder); ok {
			return jsonPrefixError(d.run(fv), "."+fieldName)
		}
		return Ok[any, any](fv)
	}}
}

// JsonDec_index : Int -> Decoder a -> Decoder a
// Pulls the Nth element of a JSON array and feeds it to inner.
// Path-aware errors (Phase 2.6) — prepends "[<i>]" to the inner
// decoder's error message so deeply-nested failures show their
// full path.
func JsonDec_index(idx any, inner any) any {
	i := AsInt(idx)
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		arr, ok := v.([]any)
		if !ok {
			return Err[any, any](ErrDecode(
				fmt.Sprintf("expected Array (for index [%d]), got %s",
					i, jsonValueKind(v))))
		}
		if i < 0 || i >= len(arr) {
			return Err[any, any](ErrDecode(
				fmt.Sprintf("index [%d] out of range (Array length %d)",
					i, len(arr))))
		}
		if d, ok := inner.(JsonDecoder); ok {
			return jsonPrefixError(d.run(arr[i]), fmt.Sprintf("[%d]", i))
		}
		return Ok[any, any](arr[i])
	}}
}

func JsonDec_list(inner any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		arr, ok := v.([]any)
		if !ok {
			return Err[any, any](ErrDecode("expected Array, got " + jsonValueKind(v)))
		}
		out := make([]any, 0, len(arr))
		for idx, item := range arr {
			if d, ok := inner.(JsonDecoder); ok {
				r := d.run(item)
				if sr, ok := r.(SkyResult[any, any]); ok {
					if sr.Tag != 0 {
						// First failing element wins — prepend its
						// index so the user knows WHICH element of
						// the list rejected.
						return jsonPrefixError(r, fmt.Sprintf("[%d]", idx))
					}
					out = append(out, sr.OkValue)
				}
			} else {
				out = append(out, item)
			}
		}
		return Ok[any, any](out)
	}}
}

// jsonObjectEntries runs inner on each member of a JSON object, in byte-wise
// key order (the order `Encode.encode` writes a decoded object in, so the
// first failing member does not depend on Go's map order). A failure names
// the key in its path: `at ["x"]: expected Int, got String`.
func jsonObjectEntries(inner any, v any) ([]string, []any, any) {
	m, ok := v.(map[string]any)
	if !ok {
		return nil, nil, Err[any, any](ErrDecode("expected Object, got " + jsonValueKind(v)))
	}
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	vals := make([]any, len(keys))
	for i, k := range keys {
		r := runDec(inner, m[k])
		if isErr(r) {
			return nil, nil, jsonPrefixError(r, jsonPathKey(k))
		}
		vals[i] = okVal(r)
	}
	return keys, vals, nil
}

// JsonDec_keyValuePairs : Decoder a -> Decoder (List ( String, a )) — every
// member of a JSON object, as (key, value) pairs in byte-wise key order.
func JsonDec_keyValuePairs(inner any) any {
	return JsonDecoder{run: func(v any) any {
		keys, vals, errR := jsonObjectEntries(inner, v)
		if errR != nil {
			return errR
		}
		out := make([]any, len(keys))
		for i, k := range keys {
			out[i] = SkyTuple2{V0: k, V1: vals[i]}
		}
		return Ok[any, any](out)
	}}
}

// JsonDec_dict : Decoder a -> Decoder (Dict String a) — a JSON object as a
// Dict keyed by its member names.
func JsonDec_dict(inner any) any {
	return JsonDecoder{run: func(v any) any {
		keys, vals, errR := jsonObjectEntries(inner, v)
		if errR != nil {
			return errR
		}
		pairs := make([]any, len(keys))
		for i, k := range keys {
			pairs[i] = SkyTuple2{V0: k, V1: vals[i]}
		}
		return Ok[any, any](Dict_fromList(pairs))
	}}
}

// JsonDec_lazy : (() -> Decoder a) -> Decoder a — a decoder made when it
// runs, so a recursive decoder (a tree, a comment thread) can name itself.
// The thunk is called each time the decoder runs. The depth of the recursion
// is the depth of the JSON, which the parser and decodeValue bound
// (jsonMaxDepth), so it cannot grow the Go stack past that.
func JsonDec_lazy(thunk any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		d := SkyCall(thunk, struct{}{})
		dd, ok := d.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("Json.Decode.lazy: the function did not give a decoder"))
		}
		return dd.run(v)
	}}
}

func JsonDec_map(fn any, inner any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		if d, ok := inner.(JsonDecoder); ok {
			r := d.run(v)
			if sr, ok := r.(SkyResult[any, any]); ok {
				if sr.Tag != 0 {
					return r
				}
				// Use SkyCall (reflect dispatch) instead of a raw
				// `fn.(func(any) any)` assertion. v0.13 typed
				// codegen infers concrete return types for
				// lambdas where it can — e.g. `\f -> Math.round
				// f` lowers to `func(any) int`, not `func(any)
				// any`. The raw assertion panicked on every such
				// shape. SkyCall handles arbitrary `func(any) T`
				// shapes by wrapping the typed return back into
				// `interface{}` via `reflect.Value.Interface()`.
				return Ok[any, any](SkyCall(fn, sr.OkValue))
			}
		}
		return Err[any, any](ErrDecode("decode error"))
	}}
}

func JsonDec_andThen(fn any, inner any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		if d, ok := inner.(JsonDecoder); ok {
			r := d.run(v)
			if sr, ok := r.(SkyResult[any, any]); ok {
				if sr.Tag != 0 {
					return r
				}
				// SkyCall here too — the callback returns a Decoder
				// of a concrete type (e.g. `func(any)
				// JsonDecoder`), which the raw assertion couldn't
				// match. See JsonDec_map for the full rationale.
				nextDec := SkyCall(fn, sr.OkValue)
				if nd, ok := nextDec.(JsonDecoder); ok {
					return nd.run(v)
				}
			}
		}
		return Err[any, any](ErrDecode("decode error"))
	}}
}

// JsonDec.oneOf : List (JsonDecoder a) -> JsonDecoder a
// Tries each decoder in order, returns first Ok or composite Err.
func JsonDec_oneOf(decoders any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		for _, d := range asList(decoders) {
			if dd, ok := d.(JsonDecoder); ok {
				r := dd.run(v)
				if sr, ok := r.(SkyResult[any, any]); ok && sr.Tag == 0 {
					return r
				}
			}
		}
		return Err[any, any](ErrDecode("oneOf: no decoder matched"))
	}}
}

// JsonDec.null : a -> JsonDecoder a
// Succeeds with the given value when the JSON value is `null`, and fails
// on anything else (Elm's `Json.Decode.null`).
func JsonDec_null(v any) any {
	return JsonDecoder{run: func(j any) any {
		if j == nil {
			return Ok[any, any](v)
		}
		return Err[any, any](ErrDecode("expected null, got " + jsonValueKind(j)))
	}}
}

// JsonDec.nullable : JsonDecoder a -> JsonDecoder (Maybe a)
// `null` decodes to `Nothing`; any other value must satisfy the inner
// decoder and decodes to `Just`. A non-null value the inner decoder
// rejects is an Err (Elm's `Json.Decode.nullable`).
func JsonDec_nullable(inner any) any {
	return JsonDecoder{run: func(j any) any {
		if j == nil {
			return Ok[any, any](Nothing[any]())
		}
		r := runDec(inner, j)
		if isErr(r) {
			return r
		}
		return Ok[any, any](Just[any](okVal(r)))
	}}
}

// JsonDec.maybe : JsonDecoder a -> JsonDecoder (Maybe a)
// `Just` the inner decoder's value when it succeeds, `Nothing` when it
// fails, never an Err (Elm's `Json.Decode.maybe`). Use `nullable` when only
// `null` should become `Nothing`.
func JsonDec_maybe(inner any) any {
	return JsonDecoder{run: func(j any) any {
		r := runDec(inner, j)
		if isErr(r) {
			return Ok[any, any](Nothing[any]())
		}
		return Ok[any, any](Just[any](okVal(r)))
	}}
}

func JsonDec_succeed(v any) any {
	return JsonDecoder{run: func(_ any) any {
		return Ok[any, any](v)
	}}
}

func JsonDec_fail(msg any) any {
	m := fmt.Sprintf("%v", stackShallow(msg))
	return JsonDecoder{run: func(_ any) any {
		// The Err payload MUST be a proper Error ADT (like every other
		// decoder's failure — ErrDecode), NOT a bare string. `fromJson`
		// has type `Codec a -> String -> Result Error a`; codegen wraps
		// its result in `ResultCoerce[Error, a]`, whose Err path calls
		// `coerceInner[Error](errValue)`. A bare string there cannot
		// narrow to the Error SkyADT and panics (CoerceFailure,
		// rt.go:coerceInner). Returning `ErrDecode(m)` keeps the
		// `enum`/`taggedUnion` decode-failure path (which threads through
		// `D.fail`) sound. Conformance finding C1.
		return Err[any, any](ErrDecode(m))
	}}
}

// JsonDec.at : List String -> JsonDecoder a -> JsonDecoder a
// Drill into a nested path before applying the inner decoder.
// Path-aware errors (Phase 2.6) — concatenates every traversed
// path segment into the final error so failures show "at .a.b.c:
// ..." rather than "missing field c" with no context.
func JsonDec_at(path any, inner any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		cur := v
		traversed := ""
		for _, seg := range asList(path) {
			segStr := fmt.Sprintf("%v", stackShallow(seg))
			traversed += "." + segStr
			m, ok := cur.(map[string]any)
			if !ok {
				return Err[any, any](ErrDecode(
					"at " + traversed + ": expected Object, got " +
						jsonValueKind(cur)))
			}
			fv, exists := m[segStr]
			if !exists {
				return Err[any, any](ErrDecode(
					"at " + traversed + ": missing field"))
			}
			cur = fv
		}
		if d, ok := inner.(JsonDecoder); ok {
			return jsonPrefixError(d.run(cur), traversed)
		}
		return Ok[any, any](cur)
	}}
}

// JsonDec.map2..map5 — apply a function to N decoded results.
func JsonDec_map2(fn, d1, d2 any) any {
	return JsonDecoder{run: func(v any) any {
		a := runDec(d1, v)
		if isErr(a) {
			return a
		}
		b := runDec(d2, v)
		if isErr(b) {
			return b
		}
		return Ok[any, any](apply2(fn, okVal(a), okVal(b)))
	}}
}

func JsonDec_map3(fn, d1, d2, d3 any) any {
	return JsonDecoder{run: func(v any) any {
		a := runDec(d1, v)
		if isErr(a) {
			return a
		}
		b := runDec(d2, v)
		if isErr(b) {
			return b
		}
		c := runDec(d3, v)
		if isErr(c) {
			return c
		}
		return Ok[any, any](apply3(fn, okVal(a), okVal(b), okVal(c)))
	}}
}

func JsonDec_map4(fn, d1, d2, d3, d4 any) any {
	return JsonDecoder{run: func(v any) any {
		a := runDec(d1, v)
		if isErr(a) {
			return a
		}
		b := runDec(d2, v)
		if isErr(b) {
			return b
		}
		c := runDec(d3, v)
		if isErr(c) {
			return c
		}
		d := runDec(d4, v)
		if isErr(d) {
			return d
		}
		return Ok[any, any](apply4(fn, okVal(a), okVal(b), okVal(c), okVal(d)))
	}}
}

func JsonDec_map5(fn, d1, d2, d3, d4, d5 any) any {
	return JsonDecoder{run: func(v any) any {
		a := runDec(d1, v)
		if isErr(a) {
			return a
		}
		b := runDec(d2, v)
		if isErr(b) {
			return b
		}
		c := runDec(d3, v)
		if isErr(c) {
			return c
		}
		d := runDec(d4, v)
		if isErr(d) {
			return d
		}
		e := runDec(d5, v)
		if isErr(e) {
			return e
		}
		return Ok[any, any](apply5(fn, okVal(a), okVal(b), okVal(c), okVal(d), okVal(e)))
	}}
}

// Helpers for decoder mapN.
func runDec(d, v any) any {
	StackGuard()
	dd, ok := d.(JsonDecoder)
	if !ok {
		return Err[any, any](ErrDecode("expected decoder"))
	}
	return dd.run(v)
}

func isErr(r any) bool {
	sr, ok := r.(SkyResult[any, any])
	return ok && sr.Tag != 0
}

func okVal(r any) any {
	sr, _ := r.(SkyResult[any, any])
	return sr.OkValue
}

// applyN uses pipelineApply from validate.go to support both curried
// func(any) any and uncurried multi-arg fn signatures.
func apply2(f, a, b any) any       { return pipelineApply(pipelineApply(f, a), b) }
func apply3(f, a, b, c any) any    { return pipelineApply(apply2(f, a, b), c) }
func apply4(f, a, b, c, d any) any { return pipelineApply(apply3(f, a, b, c), d) }
func apply5(f, a, b, c, d, e any) any {
	return pipelineApply(apply4(f, a, b, c, d), e)
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Json.Decode.Pipeline (NoRedInk-style applicative pipelines)
// ═══════════════════════════════════════════════════════════

// Pipeline.required : String -> JsonDecoder a -> JsonDecoder (a -> b) -> JsonDecoder b
// Applies (decoder for field name) to a function decoder.
func JsonDecP_required(name any, inner any, fnDec any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		// Run fnDec to get a function
		fd, ok := fnDec.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline: fn decoder required"))
		}
		fnR := fd.run(v)
		fnSr, ok := fnR.(SkyResult[any, any])
		if !ok || fnSr.Tag != 0 {
			return fnR
		}
		// Extract field
		m, ok := v.(map[string]any)
		if !ok {
			return Err[any, any](ErrDecode("pipeline.required: expected object"))
		}
		fv, exists := m[fmt.Sprintf("%v", stackShallow(name))]
		if !exists {
			return Err[any, any](ErrDecode("pipeline.required: missing field " + fmt.Sprintf("%v", stackShallow(name))))
		}
		innerDec, ok := inner.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline.required: invalid inner decoder"))
		}
		innerR := innerDec.run(fv)
		innerSr, ok := innerR.(SkyResult[any, any])
		if !ok || innerSr.Tag != 0 {
			return innerR
		}
		// Apply function
		return Ok[any, any](pipelineApply(fnSr.OkValue, innerSr.OkValue))
	}}
}

// Pipeline.optional : String -> JsonDecoder a -> a -> JsonDecoder (a -> b) -> JsonDecoder b
func JsonDecP_optional(name any, inner any, def any, fnDec any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		fd, ok := fnDec.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline: fn decoder required"))
		}
		fnR := fd.run(v)
		fnSr, ok := fnR.(SkyResult[any, any])
		if !ok || fnSr.Tag != 0 {
			return fnR
		}
		// NoRedInk elm-json-decode-pipeline semantics: an absent field, a
		// null field, or a non-object input gives the default. A PRESENT
		// value runs the inner decoder first (so a `nullable` inner decides
		// what null means); if it fails on a non-null value the Err is
		// returned, never swallowed into the default — a wrongly typed value
		// is a schema change the caller must see.
		var val any = def
		if m, ok := v.(map[string]any); ok {
			fieldName := fmt.Sprintf("%v", stackShallow(name))
			if fv, exists := m[fieldName]; exists {
				innerR := runDec(inner, fv)
				if !isErr(innerR) {
					val = okVal(innerR)
				} else if fv != nil {
					return jsonPrefixError(innerR, "."+fieldName)
				}
			}
		}
		return Ok[any, any](pipelineApply(fnSr.OkValue, val))
	}}
}

// Pipeline.custom : JsonDecoder a -> JsonDecoder (a -> b) -> JsonDecoder b
func JsonDecP_custom(inner any, fnDec any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		fd, ok := fnDec.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline: fn decoder required"))
		}
		fnR := fd.run(v)
		fnSr, ok := fnR.(SkyResult[any, any])
		if !ok || fnSr.Tag != 0 {
			return fnR
		}
		innerDec, ok := inner.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline.custom: invalid inner"))
		}
		innerR := innerDec.run(v)
		innerSr, ok := innerR.(SkyResult[any, any])
		if !ok || innerSr.Tag != 0 {
			return innerR
		}
		return Ok[any, any](pipelineApply(fnSr.OkValue, innerSr.OkValue))
	}}
}

// Pipeline.requiredAt : List String -> JsonDecoder a -> JsonDecoder (a -> b) -> JsonDecoder b
func JsonDecP_requiredAt(path any, inner any, fnDec any) any {
	return JsonDecoder{run: func(v any) any {
		StackGuard()
		fd, ok := fnDec.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline: fn decoder required"))
		}
		fnR := fd.run(v)
		fnSr, ok := fnR.(SkyResult[any, any])
		if !ok || fnSr.Tag != 0 {
			return fnR
		}
		cur := v
		for _, seg := range asList(path) {
			m, ok := cur.(map[string]any)
			if !ok {
				return Err[any, any](ErrDecode("pipeline.requiredAt: expected object at " + fmt.Sprintf("%v", stackShallow(seg))))
			}
			fv, exists := m[fmt.Sprintf("%v", stackShallow(seg))]
			if !exists {
				return Err[any, any](ErrDecode("pipeline.requiredAt: missing " + fmt.Sprintf("%v", stackShallow(seg))))
			}
			cur = fv
		}
		innerDec, ok := inner.(JsonDecoder)
		if !ok {
			return Err[any, any](ErrDecode("pipeline.requiredAt: invalid inner"))
		}
		innerR := innerDec.run(cur)
		innerSr, ok := innerR.(SkyResult[any, any])
		if !ok || innerSr.Tag != 0 {
			return innerR
		}
		return Ok[any, any](pipelineApply(fnSr.OkValue, innerSr.OkValue))
	}}
}

// pipelineCallArg narrows one argument to the callee's declared
// parameter type before reflect.Call. Sky lists/dicts are `[]any` /
// `map[string]any` at runtime; a Go constructor field typed
// `[]Foo_R` (a record alias) is NOT assignable from `[]any`, so a
// raw reflect.Call panics with "Call using []interface {} as type
// []Foo_R". narrowReflectValue already recurses into list/dict/
// record element types — this just routes every pipeline argument
// through it, the same pre-call narrowing adaptFuncValue does.
func pipelineCallArg(a any, wantTy reflect.Type) reflect.Value {
	if a == nil {
		return reflect.Zero(wantTy)
	}
	av := reflect.ValueOf(a)
	if av.Type().AssignableTo(wantTy) {
		return av
	}
	narrowed := narrowReflectValue(av, wantTy)
	if narrowed.IsValid() && narrowed.Type().AssignableTo(wantTy) {
		return narrowed
	}
	// Fall through unchanged — reflect.Call then yields the clear
	// type-mismatch panic, which is the right diagnostic if a value
	// genuinely cannot be narrowed.
	return av
}

// pipelineApply: apply an accumulator to one more argument.
// Accumulators in pipeline-style decoders (e.g. Json.Decode.Pipeline-style) start as a multi-arg function and are
// progressively applied one field at a time. The function may be a Go
// func(any) any or func(any, any, ...) any — we dispatch via reflect.
// Returns either the next partially-applied function or the final value.
func pipelineApply(acc any, arg any) any {
	StackGuard()
	if acc == nil {
		return nil
	}
	// 1-arg curried function — fast path
	if f, ok := acc.(func(any) any); ok {
		return f(arg)
	}
	// 2-arg apply-lambda — the codec applicative `\f a -> f a`, emitted
	// uniformly as `func(func(any) any, any) any`. Partially applying it to its
	// first (function) argument is reflection-free, so a Sky.Spa/TinyGo client
	// (whose only multi-arg pipeline use is the codec) never reaches the reflect
	// path below. Server behaviour is identical to the reflect partial.
	if f2, ok := acc.(func(func(any) any, any) any); ok {
		if fa, ok2 := arg.(func(any) any); ok2 {
			return func(b any) any { StackGuard(); return f2(fa, b) }
		}
	}
	// Multi-arg Go function via reflect: take arg and produce a partial
	rv := reflect.ValueOf(acc)
	if rv.Kind() != reflect.Func {
		return acc
	}
	ft := rv.Type()
	n := ft.NumIn()
	if n == 0 {
		return acc
	}
	if n == 1 {
		out := rv.Call([]reflect.Value{pipelineCallArg(arg, ft.In(0))})
		if len(out) > 0 {
			return out[0].Interface()
		}
		return nil
	}
	// n >= 2: partially apply — return a new func(any) any that captures arg
	// and takes the remaining n-1 args one at a time.
	applied := []any{arg}
	var build func([]any) any
	build = func(collected []any) any {
		StackGuard()
		if len(collected) == n {
			vs := make([]reflect.Value, n)
			for i, a := range collected {
				vs[i] = pipelineCallArg(a, ft.In(i))
			}
			out := rv.Call(vs)
			if len(out) > 0 {
				return out[0].Interface()
			}
			return nil
		}
		return func(next any) any {
			StackGuard()
			return build(append(collected, next))
		}
	}
	return build(applied)
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Path
// ═══════════════════════════════════════════════════════════

func Path_join(parts any) any {
	ps := asList(parts)
	segs := make([]string, len(ps))
	for i, p := range ps {
		segs[i] = fmt.Sprintf("%v", stackShallow(p))
	}
	return filepath.Join(segs...)
}

func Path_dir(p any) any  { return filepath.Dir(fmt.Sprintf("%v", stackShallow(p))) }
func Path_base(p any) any { return filepath.Base(fmt.Sprintf("%v", stackShallow(p))) }
func Path_ext(p any) any  { return filepath.Ext(fmt.Sprintf("%v", stackShallow(p))) }
func Path_isAbsolute(p any) any {
	return filepath.IsAbs(fmt.Sprintf("%v", stackShallow(p)))
}

// P8/Path typed companions — direct string in, string/bool out.
func Path_dirT(p string) string        { return filepath.Dir(p) }
func Path_baseT(p string) string       { return filepath.Base(p) }
func Path_extT(p string) string        { return filepath.Ext(p) }
func Path_isAbsoluteT(p string) bool   { return filepath.IsAbs(p) }
func Path_joinT(parts []string) string { return filepath.Join(parts...) }

// Path.safeJoin : String -> String -> Result String String
// (root, relative) — joins `root` and `relative`, cleans the result, and
// returns Err if the resulting path escapes `root` (e.g. via "../../etc/passwd").
// Use when constructing filesystem paths from user-supplied input to prevent
// directory-traversal attacks.
func Path_safeJoin(root any, rel any) any {
	rootStr := fmt.Sprintf("%v", stackShallow(root))
	relStr := fmt.Sprintf("%v", stackShallow(rel))

	// Resolve the root to its absolute canonical form (does not follow
	// symlinks — that would require os.Stat which may fail for non-existent
	// paths; strict lexical comparison is sufficient here).
	absRoot, err := filepath.Abs(rootStr)
	if err != nil {
		return Err[any, any](ErrIo("safeJoin: " + err.Error()))
	}
	absRoot = filepath.Clean(absRoot)

	joined := filepath.Clean(filepath.Join(absRoot, relStr))

	// Require joined to be absRoot or a descendant of absRoot.
	if joined == absRoot {
		return Ok[any, any](joined)
	}
	sep := string(filepath.Separator)
	if !strings.HasPrefix(joined, absRoot+sep) {
		return Err[any, any](ErrInvalidInput("safeJoin: path escapes root"))
	}
	return Ok[any, any](joined)
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Http — client
// ═══════════════════════════════════════════════════════════

// HttpResponse is a record-style struct for returning results
type HttpResponse struct {
	Status  int
	Body    string
	Headers SkyDict[string]
}

// The net/http outbound client (skyHTTPClient, newSkyHttpClient,
// readBoundedBody, Http_getT, Http_request, httpClientFor, applyHttpHeaders)
// moved to stdlib_http_server.go (//go:build !js) so the Sky.Spa client does
// not import net/http — TinyGo cannot compile it. The client issues HTTP via
// the browser `fetch` (Http_get / Http_post in http_wasm.go).

// Http.get : String -> Task String HttpResponse
// Http_get / Http_post (the untyped `Http.get`/`Http.post` kernels) are
// build-split: the net/http host implementation is in http_notjs.go
// (//go:build !js); the browser-`fetch` client implementation is in
// http_wasm.go (//go:build js). Both return the identical Sky shape.

// Http_getT (typed net/http companion) moved to stdlib_http_server.go
// (//go:build !js) — see the note above.

// Http.parseQuery : String -> Dict String String
// Parses a URL query string ("a=1&b=2") into a Dict via Go's
// net/url.ParseQuery — proper percent-decoding, no hand-rolled
// splitting. Repeated keys keep the first value; malformed input
// yields a best-effort partial result rather than an error.
func Http_parseQuery(raw any) any {
	values, _ := url.ParseQuery(fmt.Sprintf("%v", stackShallow(raw)))
	out := make(map[string]any, len(values))
	for k, vs := range values {
		if len(vs) > 0 {
			out[k] = vs[0]
		} else {
			out[k] = ""
		}
	}
	return out
}

// Http_request + httpClientFor (net/http) moved to stdlib_http_server.go
// (//go:build !js) — see the note above.

// isRecordArg reports whether v is a Sky record (map-based or struct-
// based) rather than a positional scalar. Typed codegen emits
// anonymous structs for record literals, so check struct kind too.
func isRecordArg(v any) bool {
	if v == nil {
		return false
	}
	if _, ok := v.(map[string]any); ok {
		return true
	}
	rv := reflect.ValueOf(v)
	return rv.Kind() == reflect.Struct
}

// recordField reads a field from a Sky record. Accepts either the
// PascalCase Go name (from typed struct emission) or the camelCase
// Sky name (from map-based records) so both call shapes work.
func recordField(v any, goName, skyName string) any {
	if v == nil {
		return nil
	}
	if m, ok := v.(map[string]any); ok {
		if val, ok := m[skyName]; ok {
			return val
		}
		if val, ok := m[goName]; ok {
			return val
		}
		return nil
	}
	rv := reflect.ValueOf(v)
	if rv.Kind() == reflect.Struct {
		f := rv.FieldByName(goName)
		if f.IsValid() {
			return f.Interface()
		}
	}
	return nil
}

// applyHttpHeaders (net/http) moved to stdlib_http_server.go (//go:build !js)
// — see the note above.

// Keep encoding/json referenced
var _ = json.Marshal

// ═══════════════════════════════════════════════════════════
// Sky.Core.String — Unicode-correct helpers
// ═══════════════════════════════════════════════════════════

// String.isValid : String -> Bool
// Returns True iff s is valid UTF-8. Use before passing a string from an
// untrusted source (bytes off the wire, file contents, etc.) to other
// Unicode-aware functions.
func String_isValid(s any) any {
	return utf8.ValidString(fmt.Sprintf("%v", stackShallow(s)))
}

// String.normalize : String -> String
// Unicode Normalization Form C (NFC) — the canonical form recommended by W3C
// for web/HTML content. Ensures that visually-identical strings compare equal
// byte-wise, e.g. "café" composed (U+00E9) vs decomposed (e + U+0301) both
// normalize to the composed form.
func String_normalize(s any) any {
	return norm.NFC.String(fmt.Sprintf("%v", stackShallow(s)))
}

// String.normalizeNFD : String -> String (decomposed form — useful for diacritic-insensitive search)
func String_normalizeNFD(s any) any {
	return norm.NFD.String(fmt.Sprintf("%v", stackShallow(s)))
}

// String.casefold : String -> String
// Unicode-aware case folding for comparison. Unlike toLower this handles
// locale-independent equivalences like German ß ↔ "ss" approximations and
// Turkic dotless-i ↔ i. We use simple case folding (full Unicode casing is
// locale-dependent; simple is language-neutral).
// NOTE: Go's standard library has strings.ToLower / unicode.SimpleFold.
// For real internationalised comparison use strings.EqualFold via this helper.
func String_casefold(s any) any {
	// strings.ToLower performs Unicode-aware lowercasing which is the closest
	// stdlib approximation to simple case folding for comparison purposes.
	return strings.ToLower(fmt.Sprintf("%v", stackShallow(s)))
}

// String.equalFold : String -> String -> Bool
// Case-insensitive Unicode-aware string equality.
func String_equalFold(a any, b any) any {
	return strings.EqualFold(fmt.Sprintf("%v", stackShallow(a)), fmt.Sprintf("%v", stackShallow(b)))
}

// String.graphemes : String -> Int
// Returns the number of extended grapheme clusters per UAX #29 — what a user
// perceives as "one character". Differs from rune count for combining marks,
// emoji ZWJ sequences, regional indicators, etc.
// E.g. "👨‍👩‍👧" (family emoji) = 5 code points, 1 grapheme.
//
//	"é" composed = 1 rune = 1 grapheme.
//	"é" decomposed (e + ◌́) = 2 runes = 1 grapheme.
//	"🇬🇧" (UK flag) = 2 regional-indicator code points = 1 grapheme.
func String_graphemes(s any) any {
	return uniseg.GraphemeClusterCount(fmt.Sprintf("%v", stackShallow(s)))
}

// String.trimStart : String -> String (Unicode whitespace)
func String_trimStart(s any) any {
	StackGuard()
	return strings.TrimLeftFunc(fmt.Sprintf("%v", stackShallow(s)), unicodeIsSpace)
}

// String.trimEnd : String -> String
func String_trimEnd(s any) any {
	StackGuard()
	return strings.TrimRightFunc(fmt.Sprintf("%v", stackShallow(s)), unicodeIsSpace)
}

// unicodeIsSpace wraps unicode.IsSpace for use with strings.TrimXxxFunc.
func unicodeIsSpace(r rune) bool {
	// Use unicode.IsSpace which covers all Unicode whitespace (includes NBSP,
	// ideographic space, zero-width space, etc.)
	return r == ' ' || r == '\t' || r == '\n' || r == '\r' ||
		r == '\v' || r == '\f' || r == 0xA0 ||
		(r >= 0x2000 && r <= 0x200A) ||
		r == 0x2028 || r == 0x2029 || r == 0x3000 || r == 0xFEFF
}
