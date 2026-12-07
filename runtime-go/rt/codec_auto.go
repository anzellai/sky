// Package rt — Codec.auto: derive a codec from a record type by reflection.
//
// Reads the `sky:"name,type"` field tags (emitted by codegen S3) to recover
// field names and drive encode/decode. Handles scalars, Maybe (↔null), nested
// records, lists, and nullary enums (as their ordinal int). A custom type with
// data is a tagged object read back by each variant's payload types
// (codecAutoDecodeVariant); one whose payload type is erased is a builder
// problem (codecAutoTypeProblem) and needs an explicit `taggedUnion` codec.
package rt

import (
	"encoding/json"
	"fmt"
	"reflect"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

// skyTagName returns the Sky field name from a struct field's `sky:"name,type"`
// tag, falling back to lower-casing the Go field name.
func skyTagName(f reflect.StructField) string {
	if tag := f.Tag.Get("sky"); tag != "" {
		if i := strings.IndexByte(tag, ','); i >= 0 {
			return tag[:i]
		}
		return tag
	}
	if f.Name == "" {
		return ""
	}
	return strings.ToLower(f.Name[:1]) + f.Name[1:]
}

// camelToSnake converts a camelCase identifier to snake_case
// (priceMinor → price_minor). Single-word names are unchanged.
func camelToSnake(s string) string {
	var b strings.Builder
	for i, r := range s {
		if r >= 'A' && r <= 'Z' {
			if i > 0 {
				b.WriteByte('_')
			}
			b.WriteRune(r - 'A' + 'a')
		} else {
			b.WriteRune(r)
		}
	}
	return b.String()
}

// Db_snakeName is the Std.Db.Store kernel behind `Store.snakeName` — it exposes
// the exact `camelToSnake` used for column derivation so the query builder can
// resolve a record FIELD name (`priceMinor`) to its snake column (`price_minor`).
func Db_snakeName(s any) any { return camelToSnake(AsString(s)) }

// skyColKey is the DB column / JSON key a record field maps to under `Codec.auto`
// — snake_case by default (the DB convention), so `priceMinor` → `price_minor`
// with no hand-written codec. `Codec.autoCamel` keeps the raw camelCase name.
func skyColKey(f reflect.StructField, snake bool) string {
	name := skyTagName(f)
	if snake {
		return camelToSnake(name)
	}
	return name
}

// skyTagType returns the declared Go type from a field's `sky:"name,type"` tag,
// or "" if absent — this is the metadata enum fields need (their Go kind is a
// bare int that reflection can't map to the enum registry without it).
func skyTagType(f reflect.StructField) string {
	tag := f.Tag.Get("sky")
	if i := strings.IndexByte(tag, ','); i >= 0 {
		return tag[i+1:]
	}
	return ""
}

func isRecordType(t reflect.Type) bool {
	return t.Kind() == reflect.Struct && !isSkyMaybeType(t) && !isSkyAdtType(t)
}

// ── Encode: value → JSON raw ─────────────────────────────────────────────────

func codecAutoEncodeVal(rv reflect.Value, snake bool) (any, error) {
	return codecAutoEncodeValAt(rv, snake, nil)
}

func codecAutoEncodeValAt(rv reflect.Value, snake bool, snapshot *codecEnumRegistrySnapshot) (any, error) {
	StackGuard()
	switch rv.Kind() {
	case reflect.String:
		return rv.String(), nil
	case reflect.Bool:
		return rv.Bool(), nil
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		return rv.Int(), nil
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		return int64(rv.Uint()), nil
	case reflect.Float32, reflect.Float64:
		return rv.Float(), nil
	case reflect.Slice, reflect.Array:
		out := make([]any, rv.Len())
		for i := 0; i < rv.Len(); i++ {
			e, err := codecAutoEncodeValAt(rv.Index(i), snake, snapshot)
			if err != nil {
				return nil, err
			}
			out[i] = e
		}
		return out, nil
	case reflect.Map:
		// Dict k v → JSON object. `Dict String v` keys are already `string`
		// (encodeDictKey verbatim); other key types are stringified. Sorted for
		// determinism (Dict's own sorted-key contract). Before this arm a Dict
		// field hit `default:` → the whole record silently encoded as `null`.
		type kvpair struct {
			k string
			v reflect.Value
		}
		pairs := make([]kvpair, 0, rv.Len())
		for _, mk := range rv.MapKeys() {
			pairs = append(pairs, kvpair{fmt.Sprintf("%v", stackShallow(mk.Interface())), rv.MapIndex(mk)})
		}
		sort.Slice(pairs, func(i, j int) bool { return pairs[i].k < pairs[j].k })
		obj := jsonOrderedObject{}
		for _, p := range pairs {
			ev, err := codecAutoEncodeValAt(p.v, snake, snapshot)
			if err != nil {
				return nil, err
			}
			obj.keys = append(obj.keys, p.k)
			obj.vals = append(obj.vals, ev)
		}
		return obj, nil
	case reflect.Struct:
		t := rv.Type()
		if isSkyMaybeType(t) {
			if rv.FieldByName("Tag").Int() != 0 { // Nothing
				return nil, nil
			}
			return codecAutoJust(codecAutoEncodeValAt(rv.FieldByName("JustValue"), snake, snapshot))
		}
		// Dict k v → JSON object, keyed by the runtime's encoded keys exactly
		// as the Go map it replaced was (sorted for determinism).
		if isSkyDictType(t) && rv.CanInterface() {
			return codecAutoEncodeDictAt(rv.Interface().(skyDictAny), "", snake, snapshot)
		}
		// Set a → JSON array (sorted, deterministic via Set_toList). Before this
		// its sole unexported `items` field was skipped by codecAutoEncodeStruct
		// → `{}` (elements silently vanished).
		if t == reflect.TypeOf(SkySet{}) {
			elems := AsList(Set_toList(rv.Interface()))
			out := make([]any, len(elems))
			for i, e := range elems {
				ev, err := codecAutoEncodeValAt(reflect.ValueOf(e), snake, snapshot)
				if err != nil {
					return nil, err
				}
				out[i] = ev
			}
			return out, nil
		}
		// A data-carrying ADT (legacy `SkyADT` OR sealed-iface variant —
		// `unwrapADTShape` normalises both; a plain record returns ok=false).
		// Before this these fell to an error (→ null record) or, for a sealed
		// variant, were mis-read as a record (`{"v0":7}`, untagged, undecodable).
		if name, _, fields, ok := unwrapADTShape(rv.Interface()); ok {
			if codecIsHandleADT(rv.Interface()) {
				return nil, codecUnencodableError("the runtime handle " + name)
			}
			if encoded, handled, err := codecAutoEncodeNominalADTAt(rv, "", snapshot); handled {
				return encoded, err
			}
			// General payload ADT → TAGGED `{"tag":<name>,"v0":…,…}`: nullary arms
			// are distinguished by tag and the whole thing decodes via
			// BuildAdtFromWire. (Nullary REGISTERED enums never reach here — they
			// lower to `int` and take the enum path — so this changes only the
			// data-carrying encoding, which previously did not round-trip at all.)
			obj := jsonOrderedObject{keys: []string{"tag"}, vals: []any{name}}
			for i, f := range fields {
				// A payload field that holds a Set is written by its declared
				// type, which names the element (codec_auto_set.go).
				if declared := codecVariantFieldDeclared(rv, i, len(fields)); strings.Contains(declared, "rt.SkySet[") {
					ev, err := codecAutoEncodeTypedAt(rv.Field(i), declared, snake, snapshot)
					if err != nil {
						return nil, err
					}
					obj.keys = append(obj.keys, fmt.Sprintf("v%d", i))
					obj.vals = append(obj.vals, ev)
					continue
				}
				ev, err := codecAutoEncodeValAt(reflect.ValueOf(f), snake, snapshot)
				if err != nil {
					return nil, err
				}
				obj.keys = append(obj.keys, fmt.Sprintf("v%d", i))
				obj.vals = append(obj.vals, ev)
			}
			return obj, nil
		}
		// A Json.Value field carries its JSON as it is.
		if t == reflect.TypeOf(JsonValue{}) {
			return rv.Interface().(JsonValue).raw, nil
		}
		if codecOpaqueStruct(t) {
			return nil, codecUnencodableError(codecOpaqueTypeName(t))
		}
		return codecAutoEncodeStructAt(rv, snake, snapshot)
	case reflect.Func:
		return nil, codecUnencodableError("a function")
	case reflect.Interface:
		if rv.IsNil() {
			return nil, nil
		}
		return codecAutoEncodeValAt(rv.Elem(), snake, snapshot)
	default:
		return nil, fmt.Errorf("Codec.auto: cannot encode kind %s", rv.Kind())
	}
}

// codecOverrideMap turns a Sky `List (String, x)` into a col→x map (used for the
// per-field enc-closure / dec-JsonDecoder override lists that `Codec.autoWith`
// passes down).
func codecOverrideMap(arg any) map[string]any {
	m := map[string]any{}
	for _, e := range AsList(arg) {
		t := AsTuple2(e)
		m[AsString(t.V0)] = t.V1
	}
	return m
}

func codecDerefStruct(v any) reflect.Value {
	rv := reflect.ValueOf(v)
	for rv.Kind() == reflect.Interface || rv.Kind() == reflect.Ptr {
		if rv.IsNil() {
			return reflect.Value{}
		}
		rv = rv.Elem()
	}
	return rv
}

// Only ordinary records have columns eligible for field overrides. Runtime
// wrappers and sealed variants must retain the canonical encoder's semantics.
// Keep this local to autoWith: isRecordType has unrelated legacy callers.
func codecAutoOverrideRecord(rv reflect.Value) bool {
	if !rv.IsValid() || rv.Kind() != reflect.Struct {
		return false
	}
	t := rv.Type()
	if isSkyAdtType(t) || isSkyValueContainerType(t) || isSkyDictType(t) ||
		t == reflect.TypeOf(SkySet{}) || t == reflect.TypeOf(JsonValue{}) || codecOpaqueStruct(t) {
		return false
	}
	if rv.CanInterface() {
		if _, ok := rv.Interface().(SkyVariant); ok {
			return false
		}
	}
	return true
}

// Codec_autoEncOverrides is `Codec.autoWith`'s encoder: like Codec_autoEnc, but a
// top-level field whose column is in `encs` is encoded by CALLING that field's
// override enc-closure (`b -> Value`) instead of the reflection default.
func Codec_autoEncOverrides(snakeArg, encsArg, record any) any {
	snake := AsBool(snakeArg)
	ov := codecOverrideMap(encsArg)
	rv := codecDerefStruct(record)
	// An empty override set is exactly the canonical writer for every value,
	// including wrappers added in future versions of the runtime.
	if len(ov) == 0 || !codecAutoOverrideRecord(rv) {
		return Codec_autoEnc(snakeArg, record)
	}
	t := rv.Type()
	obj := jsonOrderedObject{}
	for i := 0; i < t.NumField(); i++ {
		f := t.Field(i)
		if f.PkgPath != "" {
			continue
		}
		col := skyColKey(f, snake)
		var raw any
		if enc, ok := ov[col]; ok {
			jv, isJV := SkyCall(enc, rv.Field(i).Interface()).(JsonValue)
			if !isJV {
				// Fail loud, never a silent null in the column (see Codec_autoEnc).
				panic("Codec.auto: cannot encode field " + col + " — its Codec.autoWith override returned no JSON value")
			}
			raw = jv.raw
		} else {
			r, err := codecAutoEncodeTyped(rv.Field(i), skyTagType(f), snake)
			if err != nil {
				// Fail loud, never silently null the whole record (see Codec_autoEnc).
				panic("Codec.auto: cannot encode field " + col + " — " + err.Error())
			}
			raw = r
		}
		obj.keys = append(obj.keys, col)
		obj.vals = append(obj.vals, raw)
	}
	return JsonValue{raw: obj}
}

// Codec_autoDecoderOverrides is `Codec.autoWith`'s decoder: like Codec_autoDecoder,
// but a top-level field whose column is in `decs` is decoded by RUNNING that
// field's override `JsonDecoder` on the column's JSON value.
func Codec_autoDecoderOverrides(snakeArg, decsArg, witness any) any {
	snake := AsBool(snakeArg)
	ov := codecOverrideMap(decsArg)
	wt := reflect.TypeOf(witness)
	wv := reflect.ValueOf(witness)
	for wt != nil && wt.Kind() == reflect.Ptr {
		wt = wt.Elem()
		wv = wv.Elem()
	}
	return JsonDecoder{run: func(raw any) any {
		StackGuard()
		m, ok := raw.(map[string]any)
		if !ok || wt == nil || wt.Kind() != reflect.Struct || isSkyAdtType(wt) {
			return Err[any, any](ErrDecode("Codec.autoWith: expected object"))
		}
		out := reflect.New(wt).Elem()
		for i := 0; i < wt.NumField(); i++ {
			f := wt.Field(i)
			if f.PkgPath != "" {
				continue
			}
			col := skyColKey(f, snake)
			if dec, ok := ov[col]; ok {
				jd, isJD := dec.(JsonDecoder)
				if !isJD {
					return Err[any, any](ErrDecode("Codec.autoWith: override for " + col + " is not a decoder"))
				}
				res := jd.run(m[col])
				r, isRes := res.(SkyResult[any, any])
				if !isRes || r.Tag != 0 {
					return res // propagate the override's Err verbatim
				}
				fv, ok := codecNarrowOverride(reflect.ValueOf(r.OkValue), f.Type)
				if !ok {
					return Err[any, any](ErrDecode(fmt.Sprintf(
						"Codec.autoWith: the override for %q decoded a value that is not the field's type %s", col, skyTagType(f))))
				}
				out.Field(i).Set(fv)
			} else {
				key := skyColKey(f, snake)
				val, present := m[key]
				if !present && !codecFieldOptional(f) {
					return Err[any, any](ErrDecode(fmt.Sprintf("Codec.autoWith: missing required field %q", key)))
				}
				fv, err := codecAutoDecodeTypedW(f.Type, skyTagType(f), val, snake, codecWitnessField(wv, wt, i))
				if err != nil {
					return Err[any, any](ErrDecode(err.Error()))
				}
				out.Field(i).Set(fv)
			}
		}
		return Ok[any, any](out.Interface())
	}}
}

// codecNarrowOverride turns the value a `Codec.autoWith` override decoded into
// the record field's Go type, or reports false. An override's decoder returns
// erased values: `Codec.maybe Codec.int` yields `SkyMaybe[any]` holding an
// `int`, and the field is `SkyMaybe[int]`. Go sees two unrelated generic
// instances, so the value is neither assignable nor convertible. It is rebuilt
// here, the `Just` value narrowed in turn. A value that does not fit is false,
// so the decoder returns an Err. Before v0.29.1 the field silently kept its
// zero value (`Just 0`), so 3000 and NULL both read as `Just 0`.
func codecNarrowOverride(v reflect.Value, target reflect.Type) (reflect.Value, bool) {
	StackGuard()
	for v.IsValid() && v.Kind() == reflect.Interface {
		if v.IsNil() {
			v = reflect.Value{}
			break
		}
		v = v.Elem()
	}
	if target.Kind() == reflect.Interface {
		out := reflect.New(target).Elem()
		if !v.IsValid() {
			return out, true
		}
		if !v.Type().Implements(target) {
			return reflect.Value{}, false
		}
		out.Set(v)
		return out, true
	}
	if !v.IsValid() {
		return reflect.Value{}, false
	}
	if v.Type().AssignableTo(target) {
		return v, true
	}
	switch target.Kind() {
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		switch v.Kind() {
		case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
			// Exact or false (an Err): 300 into an int8 field is not 44.
			if numericNarrowingLoss(v, target) != "" {
				return reflect.Value{}, false
			}
			return v.Convert(target), true
		}
		return reflect.Value{}, false
	case reflect.Float32, reflect.Float64:
		switch v.Kind() {
		case reflect.Float32, reflect.Float64:
			if numericNarrowingLoss(v, target) != "" {
				return reflect.Value{}, false
			}
			return v.Convert(target), true
		}
		return reflect.Value{}, false
	case reflect.String, reflect.Bool:
		if v.Kind() == target.Kind() {
			return v.Convert(target), true
		}
		return reflect.Value{}, false
	case reflect.Slice:
		if v.Kind() != reflect.Slice {
			return reflect.Value{}, false
		}
		out := reflect.MakeSlice(target, v.Len(), v.Len())
		for i := 0; i < v.Len(); i++ {
			e, ok := codecNarrowOverride(v.Index(i), target.Elem())
			if !ok {
				return reflect.Value{}, false
			}
			out.Index(i).Set(e)
		}
		return out, true
	case reflect.Struct:
		if isSkyMaybeType(target) {
			if !isSkyMaybeType(v.Type()) {
				return reflect.Value{}, false
			}
			out := reflect.New(target).Elem()
			tag := v.FieldByName("Tag").Int()
			out.FieldByName("Tag").SetInt(tag)
			if tag == 0 {
				inner, ok := codecNarrowOverride(v.FieldByName("JustValue"), codecMaybeJustType(target))
				if !ok {
					return reflect.Value{}, false
				}
				out.FieldByName("JustValue").Set(inner)
			}
			return out, true
		}
	}
	// Any other shape (a Dict, a record, a tuple, a custom type): the runtime's
	// one narrowing. It returns the zero Value when it cannot narrow.
	if n := narrowReflectValue(v, target); n.IsValid() {
		return n, true
	}
	return reflect.Value{}, false
}

func codecAutoEncodeStruct(rv reflect.Value, snake bool) (any, error) {
	return codecAutoEncodeStructAt(rv, snake, nil)
}

func codecAutoEncodeStructAt(rv reflect.Value, snake bool, snapshot *codecEnumRegistrySnapshot) (any, error) {
	StackGuard()
	plan := codecAutoFields(rv.Type(), snake)
	obj := plan.newObject()
	for ordinal, field := range plan.fields {
		// Value reads and every canonical conversion stay at their original
		// declaration-order position; earlier foreign FX may mutate later data.
		raw, err := codecAutoEncodeTypedAt(rv.Field(field.index), field.declared, snake, snapshot)
		if err != nil {
			return nil, err
		}
		obj.keys[ordinal] = field.key
		obj.vals[ordinal] = raw
	}
	return obj, nil
}

// codecAutoEncodeTyped encodes a value using its declared Sky type (from the
// field tag): a registered enum → its readable name; Maybe[T]/[]T unwrap the
// inner type; everything else falls back to value-based encoding.
func codecAutoEncodeTyped(rv reflect.Value, declaredType string, snake bool) (any, error) {
	return codecAutoEncodeTypedAt(rv, declaredType, snake, nil)
}

func codecAutoEncodeTypedAt(rv reflect.Value, declaredType string, snake bool, snapshot *codecEnumRegistrySnapshot) (any, error) {
	StackGuard()
	return codecAutoEncodeTypedTupleArgsAt(rv, declaredType, snake, snapshot, nil)
}

// tupleArgs is private, invocation-local immutable parsing metadata only.
// The full canonical dispatch prefix remains below and executes per value.
// Direct callers and supplied mutable TupleAt args retain their original paths.
func codecAutoEncodeTypedTupleArgsAt(rv reflect.Value, declaredType string, snake bool, snapshot *codecEnumRegistrySnapshot, tupleArgs []string) (any, error) {
	StackGuard()
	return codecAutoEncodeTypedMemoAt(rv, declaredType, snake, snapshot, tupleArgs, nil, nil)
}

func codecAutoEncodeTypedMemoAt(rv reflect.Value, declaredType string, snake bool, snapshot *codecEnumRegistrySnapshot, tupleArgs []string, ownerMemo *codecDeclaredOwnerMemo, fieldMemo *codecTupleFieldMemo) (any, error) {
	StackGuard()
	if err := codecAutoCheckDeclaredOwner(rv, codecAutoDeclaredOwnerMemoAt(declaredType, snapshot, ownerMemo)); err != nil {
		return nil, err
	}
	if owner := codecAutoDeclaredOwnerMemoAt(declaredType, snapshot, ownerMemo); owner == skyDecimalOwner || owner == skyMoneyOwner {
		if encoded, handled, err := codecAutoEncodeNominalADTAt(rv, declaredType, snapshot); handled {
			return encoded, err
		}
		return nil, fmt.Errorf("Codec.auto: expected nominal %s", declaredType)
	}
	// A Currency is its code (`"GBP"`), as Codec.isoCurrency writes it
	// (v0.29.2 sixth Judge: the tagged object it was written as never read).
	if codecAutoDeclaredOwnerMemoAt(declaredType, snapshot, ownerMemo) == skyCurrencyOwner {
		return codecAutoCurrencyCodeExpected(rv)
	}
	// Std.I18n's Text and Locale (codec_i18n.go).
	if owner := codecAutoDeclaredOwnerMemoAt(declaredType, snapshot, ownerMemo); isI18nOwner(owner) {
		return codecI18nEncode(rv, owner)
	}
	if declaredType != "" {
		// A Set: each element by its declared type (codec_auto_set.go).
		if elem, ok := codecDeclaredSet(declaredType); ok {
			if set, ok := codecSkySetOf(rv); ok {
				return codecAutoEncodeSetAt(set, elem, snake, snapshot)
			}
		}
		if _, val, ok := codecDeclaredDict(declaredType); ok && rv.IsValid() && rv.CanInterface() {
			if d, ok := rv.Interface().(skyDictAny); ok {
				return codecAutoEncodeDictAt(d, val, snake, snapshot)
			}
		}
		if inner, ok := strings.CutPrefix(declaredType, "map["); ok && rv.IsValid() && rv.Kind() == reflect.Map {
			if close := strings.IndexByte(inner, ']'); close >= 0 {
				// Sort the encoded keys: enum ordinals and their wire names
				// need not have the same order.
				values := map[string]any{}
				keys := make([]string, 0, rv.Len())
				for _, key := range rv.MapKeys() {
					k, err := codecAutoEncodeTypedAt(key, inner[:close], snake, snapshot)
					if err != nil {
						return nil, err
					}
					v, err := codecAutoEncodeTypedAt(rv.MapIndex(key), inner[close+1:], snake, snapshot)
					if err != nil {
						return nil, err
					}
					wireKey := fmt.Sprint(stackShallow(k))
					if _, exists := values[wireKey]; exists {
						return nil, fmt.Errorf("duplicate encoded map key %q", wireKey)
					}
					keys = append(keys, wireKey)
					values[wireKey] = v
				}
				sort.Strings(keys)
				out := jsonOrderedObject{keys: keys}
				for _, key := range keys {
					out.vals = append(out.vals, values[key])
				}
				return out, nil
			}
		}
		if codecAutoEnumRegisteredAt(declaredType, snapshot) {
			// An enum in an `any` slot (an element of a tuple read back
			// into a Set) is written by its name too.
			ev := rv
			for ev.IsValid() && ev.Kind() == reflect.Interface && !ev.IsNil() {
				ev = ev.Elem()
			}
			switch ev.Kind() {
			case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
				if name, ok := codecAutoEnumNameAt(declaredType, int(ev.Int()), snapshot); ok {
					return name, nil
				}
			}
		}
		if inner, ok := strings.CutPrefix(declaredType, "rt.SkyMaybe["); ok && rv.Kind() == reflect.Struct && isSkyMaybeType(rv.Type()) {
			if rv.FieldByName("Tag").Int() != 0 {
				return nil, nil
			}
			return codecAutoJust(codecAutoEncodeTypedAt(rv.FieldByName("JustValue"), strings.TrimSuffix(inner, "]"), snake, snapshot))
		}
		args := tupleArgs
		if args == nil {
			args = codecDeclaredTupleArgs(declaredType)
		}
		if args != nil && rv.Kind() == reflect.Struct && !isSkyAdtType(rv.Type()) && rv.NumField() == len(args) {
			return codecAutoEncodeTupleMemoAt(rv, args, snake, snapshot, fieldMemo)
		}
		if elem, ok := strings.CutPrefix(declaredType, "[]"); ok && rv.Kind() == reflect.Slice {
			// elem is a by-value string fixed for this invocation. Parse its
			// tuple syntax once; no registry state, values or external args
			// enter this local metadata, and it never escapes to a cache.
			elemTupleArgs := codecDeclaredTupleArgs(elem)
			// Only this fixed list-element declaration owns this one-entry memo.
			elemOwnerMemo := codecDeclaredOwnerMemo{declared: elem}
			var elemFieldMemo codecTupleFieldMemo
			out := make([]any, rv.Len())
			for i := 0; i < rv.Len(); i++ {
				e, err := codecAutoEncodeTypedMemoAt(rv.Index(i), elem, snake, snapshot, elemTupleArgs, &elemOwnerMemo, &elemFieldMemo)
				if err != nil {
					return nil, err
				}
				out[i] = e
			}
			return out, nil
		}
	}
	return codecAutoEncodeValAt(rv, snake, snapshot)
}

// currencyCodeOf renders a `Std.Money.Currency` value as its code string: a
// nullary arm (`USD`) → its name; a `CurrencyRaw "XYZ"` → the raw string
// in upper case, as Money.currencyCode gives it (v0.29.2 sixth Judge).
func currencyCodeOf(cur any) string {
	name, _, fields, _ := unwrapADTShape(cur)
	if len(fields) > 0 {
		if s, ok := fields[0].(string); ok {
			return strings.ToUpper(s)
		}
	}
	return name
}

// sqlCodeToCurrency builds the Sky-side Currency ADT for a 3-letter ISO code.
// Named variants (USD/EUR/.../USDC) get a dedicated ADT with that SkyName;
// unknown codes fall through to `CurrencyRaw String`. Matches
// Std.Money.currencyFromCode's variants but lives at the runtime layer so the
// decoder doesn't reflect-call into Sky kernel code. It lives HERE (not in the
// `//go:build !js` db_decoder.go) because Codec.auto's Money JSON decode runs
// on the Sky.Spa wasm client too, and the function is a pure code→ADT switch
// with no DB dependency. The DB decoder (also !js) calls it from here.
func sqlCodeToCurrency(code string) SkyADT {
	// The Tag is the constructor's index in `Std.Money.Currency`: a Sky
	// `case` on a Currency matches the Tag. Every named code used to get
	// Tag 0, so a decoded GBP matched the `USD` arm (and printed as USD).
	if tag, ok := currencyTags[code]; ok {
		return SkyADT{SkyOwner: skyCurrencyOwner, Tag: tag, SkyName: code, Fields: []any{}}
	}
	return SkyADT{SkyOwner: skyCurrencyOwner, Tag: len(currencyOrder), SkyName: "CurrencyRaw", Fields: []any{code}}
}

// currencyOrder is the constructor order of `Std.Money.Currency`
// (sky-stdlib/Std/Money.sky); `CurrencyRaw` follows it.
var currencyOrder = []string{
	"USD", "EUR", "GBP", "JPY", "CHF", "AUD", "CAD", "NZD", "SEK", "NOK",
	"DKK", "CNY", "HKD", "SGD", "KRW", "TWD", "INR", "THB", "MYR", "IDR",
	"PHP", "VND", "BRL", "MXN", "ARS", "CLP", "ZAR", "TRY", "RUB", "UAH",
	"PLN", "CZK", "HUF", "RON", "BGN", "AED", "SAR", "QAR", "KWD", "BHD",
	"OMR", "JOD", "ILS", "EGP", "NGN", "KES", "GHS", "MAD", "TND", "DZD",
	"PKR", "BDT", "LKR", "NPR",
	"BTC", "ETH", "USDT", "USDC",
}

var currencyTags = func() map[string]int {
	m := make(map[string]int, len(currencyOrder))
	for i, c := range currencyOrder {
		m[c] = i
	}
	return m
}()

// Codec_autoEnc : a -> Value. Reflects the record into a JSON object Value.
func Codec_autoEnc(snakeArg, record any) any {
	StackGuard()
	snake := AsBool(snakeArg)
	// A compiler-generated codec for this record type gives the same tree
	// without reflection (codec_auto_gen.go).
	if gen, ctx := autoCodecFor(reflect.TypeOf(record), snake); gen != nil {
		if raw, err := gen.tree(record, ctx); err == nil {
			return JsonValue{raw: raw}
		}
	}
	raw, err := codecAutoEncodeVal(reflect.ValueOf(record), snake)
	if err != nil {
		// FAIL LOUD, never silently null. Encoding can't return a `Result` (the
		// Sky signature is `a -> Value`), and returning `null` here silently threw
		// away the ENTIRE record — the pinned persistence default writing null to
		// the DB with zero signal (a Money/Decimal/Dict field did exactly this).
		// A genuinely underivable field is a data-loss bug in well-typed code, so
		// a classified panic (surfaced by the runtime's panic net) is strictly
		// better than silent corruption. After the Dict/Set/Decimal/Money/ADT arms
		// this fires only for a truly un-encodable type.
		panic("Codec.auto: cannot encode this value — " + err.Error())
	}
	return JsonValue{raw: raw}
}

// ── Decode: JSON raw → value ─────────────────────────────────────────────────

// codecStrictInt decodes a JSON number to int64, matching
// Sky.Core.Json.Decode.int: the value must be a float64 (JSON has no
// int/float distinction) with no fractional part. Rejects strings, bools,
// null, and fractional numbers — this is conformance finding C2 (the
// reflective record decoder must reject a wrong-typed field, not coerce it
// to a zero-value default). Match the explicit object/field decoder.
func codecStrictInt(raw any) (int64, error) {
	// Shares the exact-text, platform-deterministic int decode with the
	// hand-written Codec.int (jsonDecodeInt): json.Number preserves the full
	// int64 range losslessly, and an out-of-range/fractional value errors the
	// same way on every platform. Re-prefix with "Codec.auto:" for the
	// reflective-decoder context.
	i, err := jsonDecodeInt(raw)
	if err != nil {
		return 0, fmt.Errorf("Codec.auto: %s", err.Error())
	}
	return i, nil
}

func codecAutoDecodeVal(rt reflect.Type, raw any, snake bool) (reflect.Value, error) {
	StackGuard()
	return codecAutoDecodeValW(rt, raw, snake, reflect.Value{})
}

// codecWitnessIsJSON reports whether the blank's value at this slot is a JSON
// value. A `Json.Value` record field lowers to `any` with the declared type
// `any` (goty erases the kernel `Value` handle), and so do other erased types
// (a crypto key, a Go FFI handle). The blank is the only thing that tells
// them apart: `Codec.auto { data = Json.Encode.null }` holds a JsonValue in
// the slot. An `any` slot whose blank holds anything else is never built from
// JSON.
func codecWitnessIsJSON(w reflect.Value) bool {
	for w.IsValid() && w.Kind() == reflect.Interface {
		if w.IsNil() {
			return false
		}
		w = w.Elem()
	}
	return w.IsValid() && w.Type() == reflect.TypeOf(JsonValue{})
}

// codecWitnessField is field i of the blank `w` of struct type `rt`, or the
// zero Value when there is no blank.
func codecWitnessField(w reflect.Value, rt reflect.Type, i int) reflect.Value {
	for w.IsValid() && w.Kind() == reflect.Interface && !w.IsNil() {
		w = w.Elem()
	}
	if !w.IsValid() || w.Kind() != reflect.Struct || w.Type() != rt {
		return reflect.Value{}
	}
	return w.Field(i)
}

// codecWitnessJust is the `Just` value of a Maybe blank, or the zero Value.
func codecWitnessJust(w reflect.Value) reflect.Value {
	for w.IsValid() && w.Kind() == reflect.Interface && !w.IsNil() {
		w = w.Elem()
	}
	if !w.IsValid() || w.Kind() != reflect.Struct || !isSkyMaybeType(w.Type()) {
		return reflect.Value{}
	}
	if w.FieldByName("Tag").Int() != 0 {
		return reflect.Value{}
	}
	return w.FieldByName("JustValue")
}

// codecAutoDecodeValW is codecAutoDecodeVal with the blank's value at this
// slot (`w`, possibly the zero Value), see codecWitnessIsJSON.
// codecExactNumber converts a decoded number to the field's Go type when the
// conversion is exact, else it is a decode error: an int8 field does not take
// 300 as 44, a uint field does not take -1 as 2^64-1, and a float32 field does
// not take 1e300 as +Inf (numericNarrowingLoss, v0.33.0).
func codecExactNumber(v reflect.Value, rt reflect.Type) (reflect.Value, error) {
	if why := numericNarrowingLoss(v, rt); why != "" {
		return reflect.Value{}, fmt.Errorf("Codec.auto: %v does not fit %s: %s", stackShallow(v.Interface()), rt, why)
	}
	return v.Convert(rt), nil
}

func codecAutoDecodeValW(rt reflect.Type, raw any, snake bool, w reflect.Value) (reflect.Value, error) {
	StackGuard()
	switch rt.Kind() {
	case reflect.Interface:
		if rt.NumMethod() == 0 && codecWitnessIsJSON(w) {
			out := reflect.New(rt).Elem()
			out.Set(reflect.ValueOf(JsonValue{raw: raw}))
			return out, nil
		}
		if rt.NumMethod() > 0 {
			return codecAutoDecodeVariant(rt, raw, snake)
		}
		return reflect.Value{}, fmt.Errorf("Codec.auto: cannot decode kind %s", rt.Kind())
	case reflect.String:
		s, err := AutoDecString(raw)
		if err != nil {
			return reflect.Value{}, err
		}
		return reflect.ValueOf(s).Convert(rt), nil
	case reflect.Bool:
		b, err := AutoDecBool(raw)
		if err != nil {
			return reflect.Value{}, err
		}
		return reflect.ValueOf(b).Convert(rt), nil
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		n, err := AutoDecInt(raw)
		if err != nil {
			return reflect.Value{}, err
		}
		return codecExactNumber(reflect.ValueOf(n), rt)
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		n, err := AutoDecInt(raw)
		if err != nil {
			return reflect.Value{}, err
		}
		// From the signed value: -1 is an Err, not 2^64-1.
		return codecExactNumber(reflect.ValueOf(n), rt)
	case reflect.Float32, reflect.Float64:
		f, err := AutoDecFloat(raw)
		if err != nil {
			return reflect.Value{}, err
		}
		return codecExactNumber(reflect.ValueOf(f), rt)
	case reflect.Slice:
		items, err := AutoDecList(raw)
		if err != nil {
			return reflect.Value{}, err
		}
		out := reflect.MakeSlice(rt, len(items), len(items))
		for i, it := range items {
			ev, err := codecAutoDecodeValW(rt.Elem(), it, snake, codecWitnessElem(w))
			if err != nil {
				return reflect.Value{}, err
			}
			out.Index(i).Set(ev)
		}
		return out, nil
	case reflect.Map:
		// Dict k v ← JSON object. The witness carries the concrete element type
		// (`map[string]int`), so values decode without a declaredType. Keys are
		// JSON strings decoded to the key type.
		m, ok := raw.(map[string]any)
		if !ok {
			return reflect.Value{}, fmt.Errorf("Codec.auto: expected object for Dict, got %s", jsonValueKind(raw))
		}
		out := reflect.MakeMapWithSize(rt, len(m))
		for k, v := range m {
			vv, err := codecAutoDecodeVal(rt.Elem(), v, snake)
			if err != nil {
				return reflect.Value{}, err
			}
			kv, err := codecAutoDecodeVal(rt.Key(), k, snake)
			if err != nil {
				return reflect.Value{}, err
			}
			out.SetMapIndex(kv, vv)
		}
		return out, nil
	case reflect.Struct:
		if isSkyDictType(rt) {
			return codecAutoDecodeDict(rt, "", raw, snake, w)
		}
		if isSkyMaybeType(rt) {
			out := reflect.New(rt).Elem()
			just, err := AutoDecMaybe(raw)
			if err != nil {
				return reflect.Value{}, err
			}
			if !just {
				out.FieldByName("Tag").SetInt(1) // Nothing
				return out, nil
			}
			out.FieldByName("Tag").SetInt(0) // Just
			inner, err := codecAutoDecodeValW(out.FieldByName("JustValue").Type(), raw, snake, codecWitnessJust(w))
			if err != nil {
				return reflect.Value{}, err
			}
			out.FieldByName("JustValue").Set(inner)
			return out, nil
		}
		if isSkyAdtType(rt) {
			return reflect.Value{}, fmt.Errorf("Codec.auto: cannot derive data-carrying ADT %q", rt.Name())
		}
		return codecAutoDecodeStruct(rt, raw, snake, w)
	default:
		return reflect.Value{}, fmt.Errorf("Codec.auto: cannot decode kind %s", rt.Kind())
	}
}

// codecFieldOptional reports whether a record field may be omitted from the
// JSON object (or be null) without a decode error — true only for Maybe-typed
// fields, which decode an absent/null value to Nothing. Every other field is
// required, matching the explicit object/field/buildObject decoder. C2.
func codecFieldOptional(f reflect.StructField) bool {
	return isSkyMaybeType(f.Type)
}

func codecAutoDecodeStruct(rt reflect.Type, raw any, snake bool, w reflect.Value) (reflect.Value, error) {
	StackGuard()
	if rt == reflect.TypeOf(JsonValue{}) {
		return reflect.ValueOf(JsonValue{raw: raw}), nil
	}
	if codecOpaqueStruct(rt) {
		return reflect.Value{}, codecUndecodableError(codecOpaqueTypeName(rt))
	}
	m, err := AutoDecObject(raw, rt.Name())
	if err != nil {
		return reflect.Value{}, err
	}
	out := reflect.New(rt).Elem()
	for i := 0; i < rt.NumField(); i++ {
		f := rt.Field(i)
		if f.PkgPath != "" {
			continue
		}
		// A required (non-Maybe) field absent from the object is a decode
		// error, no silent zero-value fill (C2). A Maybe field may be
		// omitted: val is nil, which codecAutoDecodeTyped decodes to Nothing.
		val, err := AutoDecField(m, skyColKey(f, snake), codecFieldOptional(f))
		if err != nil {
			return reflect.Value{}, err
		}
		fv, err := codecAutoDecodeTypedW(f.Type, skyTagType(f), val, snake, codecWitnessField(w, rt, i))
		if err != nil {
			return reflect.Value{}, err
		}
		out.Field(i).Set(fv)
	}
	return out, nil
}

// codecAutoDecodeTyped decodes using the declared Sky type (from the field tag):
// a registered enum decodes its name back to the ordinal; Maybe[T]/[]T unwrap.
func codecAutoDecodeTyped(gt reflect.Type, declaredType string, raw any, snake bool) (reflect.Value, error) {
	StackGuard()
	return codecAutoDecodeTypedW(gt, declaredType, raw, snake, reflect.Value{})
}

// codecAutoDecodeTypedW is codecAutoDecodeTyped with the blank's value at
// this slot (`w`, possibly the zero Value), see codecWitnessIsJSON.
func codecAutoDecodeTypedW(gt reflect.Type, declaredType string, raw any, snake bool, w reflect.Value) (reflect.Value, error) {
	StackGuard()
	if gt.Kind() == reflect.Interface && gt.NumMethod() == 0 && codecWitnessIsJSON(w) {
		return codecAutoDecodeValW(gt, raw, snake, w)
	}
	if codecHandleDeclared(declaredType) {
		return reflect.Value{}, codecUndecodableError("the runtime handle " + declaredType)
	}
	if declaredType != "" && gt.Kind() == reflect.Interface && gt.NumMethod() == 0 {
		// A Set, whose Go slot is `any`: each element by its declared type.
		if elem, ok := codecDeclaredSet(declaredType); ok {
			return codecAutoDecodeSet(gt, elem, raw, snake)
		}
		// Another `any` slot whose declared type names the value (an element
		// of a tuple read back into a Set) is read by that type.
		if v, handled, err := codecAutoDecodeDeclaredAny(gt, declaredType, raw, snake); handled {
			return v, err
		}
	}
	if declaredType != "" {
		if isRegisteredEnum(declaredType) {
			switch gt.Kind() {
			case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
				ord, err := AutoDecEnumName(declaredType, raw)
				if err != nil {
					return reflect.Value{}, err
				}
				return reflect.ValueOf(ord).Convert(gt), nil
			}
		}
		if inner, ok := strings.CutPrefix(declaredType, "rt.SkyMaybe["); ok && isSkyMaybeType(gt) {
			out := reflect.New(gt).Elem()
			just, err := AutoDecMaybe(raw)
			if err != nil {
				return reflect.Value{}, err
			}
			if !just {
				out.FieldByName("Tag").SetInt(1)
				return out, nil
			}
			out.FieldByName("Tag").SetInt(0)
			iv, err := codecAutoDecodeTypedW(out.FieldByName("JustValue").Type(), strings.TrimSuffix(inner, "]"), raw, snake, codecWitnessJust(w))
			if err != nil {
				return reflect.Value{}, err
			}
			out.FieldByName("JustValue").Set(iv)
			return out, nil
		}
		if elem, ok := strings.CutPrefix(declaredType, "[]"); ok && gt.Kind() == reflect.Slice {
			items, err := AutoDecList(raw)
			if err != nil {
				return reflect.Value{}, err
			}
			out := reflect.MakeSlice(gt, len(items), len(items))
			for i, it := range items {
				ev, err := codecAutoDecodeTypedW(gt.Elem(), elem, it, snake, codecWitnessElem(w))
				if err != nil {
					return reflect.Value{}, err
				}
				out.Index(i).Set(ev)
			}
			return out, nil
		}
		// Dict k v ← JSON object. The declared type is `map[<key>]<value>`; the
		// FIRST `]` closes the key, the rest is the value type. Threading BOTH
		// declared types down is what lets a Dict VALUE that is itself a
		// data-carrying ADT — `Dict String Money`, `Dict String Decimal`, a Dict
		// of a user ADT — decode: without this arm the Dict fell to the reflect
		// path (codecAutoDecodeVal), which sees every such value as the erased
		// `rt.SkyADT` alias and cannot tell Money from Decimal from a user ADT,
		// so it errored "cannot derive data-carrying ADT". List/Maybe already
		// threaded their element type; Dict was the gap.
		if kind, val, ok := codecDeclaredDict(declaredType); ok && isSkyDictType(gt) {
			return codecAutoDecodeDictKeyed(gt, kind, val, raw, snake, w)
		}
		if inner, ok := strings.CutPrefix(declaredType, "map["); ok && gt.Kind() == reflect.Map {
			close := strings.IndexByte(inner, ']')
			if close < 0 {
				return reflect.Value{}, fmt.Errorf("Codec.auto: malformed Dict type %q", declaredType)
			}
			keyType := inner[:close]
			valType := inner[close+1:]
			m, isObj := raw.(map[string]any)
			if !isObj {
				return reflect.Value{}, fmt.Errorf("Codec.auto: expected object for Dict, got %s", jsonValueKind(raw))
			}
			out := reflect.MakeMapWithSize(gt, len(m))
			for k, v := range m {
				kv, err := codecAutoDecodeTyped(gt.Key(), keyType, k, snake)
				if err != nil {
					return reflect.Value{}, err
				}
				vv, err := codecAutoDecodeTyped(gt.Elem(), valType, v, snake)
				if err != nil {
					return reflect.Value{}, err
				}
				out.SetMapIndex(kv, vv)
			}
			return out, nil
		}
		if args := codecDeclaredTupleArgs(declaredType); args != nil && gt.Kind() == reflect.Struct && !isSkyAdtType(gt) && gt.NumField() == len(args) {
			return codecAutoDecodeTuple(gt, args, raw, snake, w)
		}
		// Std.Decimal — a JSON string; rebuild via decimalBox (round-trips the
		// canonical `Decimal.String()` the encoder emitted).
		if codecAutoDeclaredOwner(declaredType) == skyDecimalOwner {
			// The strict grammar (decimal_strict.go): no exponent, at most
			// 1000 characters, so a request body cannot make String() write
			// out billions of digits.
			d, err := decimalFromJSONRaw(raw)
			if err != nil {
				return reflect.Value{}, fmt.Errorf("Codec.auto: Decimal: %v", err)
			}
			return reflect.ValueOf(decimalBox(d)).Convert(gt), nil
		}
		// Std.Money — `{"amount":"12.99","currency":"USD"}`. Both keys are
		// required (a missing currency used to read as `CurrencyRaw ""`), the
		// code is read in upper case (`gbp` is GBP), and the amount is a strict
		// decimal string or an exact JSON number.
		if codecAutoDeclaredOwner(declaredType) == skyMoneyOwner {
			money, err := moneyFromJSONRaw(raw)
			if err != nil {
				return reflect.Value{}, fmt.Errorf("Codec.auto: %v", err)
			}
			return reflect.ValueOf(money).Convert(gt), nil
		}
		// Std.Money.Currency — its code, `"USD"` (`Codec.isoCurrency`'s
		// form, read under `Money.currencyFromCode`'s grammar). Before
		// v0.29.2 (sixth Judge) it was written as a tagged object
		// (`{"tag":"USD"}`) that no read rebuilt; that form is read too, so
		// a row stored then reads.
		if codecAutoDeclaredOwner(declaredType) == skyCurrencyOwner {
			code, ok := raw.(string)
			if obj, isObj := jsonObjectMap(raw); isObj {
				tag, _ := obj["tag"].(string)
				code, ok = tag, tag != ""
				if tag == "CurrencyRaw" {
					code, ok = obj["v0"].(string)
				}
			}
			if !ok {
				return reflect.Value{}, fmt.Errorf("Codec.auto: expected a currency code, got %s", jsonValueKind(raw))
			}
			cur, err := currencyFromCodeStrict(code)
			if err != nil {
				return reflect.Value{}, fmt.Errorf("Codec.auto: %v", err)
			}
			return reflect.ValueOf(cur).Convert(gt), nil
		}
		// Std.I18n's Text and Locale (codec_i18n.go).
		switch codecAutoDeclaredOwner(declaredType) {
		case skyI18nTextOwner:
			return codecI18nDecodeValue(gt, raw, skyI18nTextOwner)
		case skyI18nLocaleOwner:
			return codecI18nDecodeValue(gt, raw, skyI18nLocaleOwner)
		}
	}
	// A custom type's value — the tagged `{"tag":<name>,"v0":…}` the encoder
	// writes. GUARD: only when the TARGET type is genuinely a custom type (a
	// sealed-variant interface, or the stdlib's SkyADT). A plain RECORD may
	// carry a field NAMED `tag` (`Inner = { tag : String, n : Int }`) and must
	// decode field by field (CodecConformanceTest pins this).
	if gt.Kind() == reflect.Interface && gt.NumMethod() > 0 {
		return codecAutoDecodeVariant(gt, raw, snake)
	}
	if isSkyAdtType(gt) && !codecAutoDeclaredReadable(declaredType) {
		// A stdlib custom type other than Decimal, Money and Currency: its
		// payload types are erased, so it is a builder problem
		// (codecAutoTypeProblem) and never read as a guess.
		return reflect.Value{}, fmt.Errorf("Codec.auto: %s is a standard-library custom type Codec.auto does not read back", codecAutoNameOr(declaredType, "this field"))
	}
	return codecAutoDecodeValW(gt, raw, snake, w)
}

// codecDeclaredTupleArgs is the declared element types of a declared tuple
// type (`rt.T2[Std_Decimal_Decimal, int]` → `Std_Decimal_Decimal`, `int`),
// or nil when `declared` is not one. A tuple's Go fields (V0, V1, …) carry no
// tag, so a Decimal, Money or Currency in a tuple is the erased rt.SkyADT and
// only the field's declared type names it (v0.29.2 eighth Judge: a
// `( Decimal, Int )` field was refused with a garbled message).
func codecDeclaredTupleArgs(declared string) []string {
	rest, ok := strings.CutPrefix(declared, "rt.T")
	if !ok || !strings.HasSuffix(rest, "]") {
		return nil
	}
	open := strings.IndexByte(rest, '[')
	if open < 1 {
		return nil
	}
	n, err := strconv.Atoi(rest[:open])
	if err != nil || n < 2 {
		return nil
	}
	args := codecSplitTopLevel(rest[open+1 : len(rest)-1])
	if len(args) != n {
		return nil
	}
	return args
}

// codecSplitTopLevel splits a Go type-argument list on the commas outside
// brackets, braces and parentheses, trimming each part.
func codecSplitTopLevel(s string) []string {
	var out []string
	depth, start := 0, 0
	for i := 0; i < len(s); i++ {
		switch s[i] {
		case '[', '{', '(':
			depth++
		case ']', '}', ')':
			depth--
		case ',':
			if depth == 0 {
				out = append(out, strings.TrimSpace(s[start:i]))
				start = i + 1
			}
		}
	}
	return append(out, strings.TrimSpace(s[start:]))
}

// codecTupleFieldDeclared is the declared type of field i of the struct t:
// its tag's type, or, for a tuple field (no tag), the i-th element type of
// the tuple's declared type `declared`.
func codecTupleFieldDeclared(t reflect.Type, i int, declared string) string {
	if d := skyTagType(t.Field(i)); d != "" {
		return d
	}
	if args := codecDeclaredTupleArgs(declared); args != nil && t.NumField() == len(args) {
		return args[i]
	}
	return ""
}

// codecAutoEncodeTuple writes a tuple as the object the value encoder writes
// (`{"v0":…,"v1":…}`), each element by its declared type.
func codecAutoEncodeTuple(rv reflect.Value, args []string, snake bool) (any, error) {
	return codecAutoEncodeTupleAt(rv, args, snake, nil)
}

func codecAutoEncodeTupleAt(rv reflect.Value, args []string, snake bool, snapshot *codecEnumRegistrySnapshot) (any, error) {
	return codecAutoEncodeTupleMemoAt(rv, args, snake, snapshot, nil)
}

func codecAutoEncodeTupleMemoAt(rv reflect.Value, args []string, snake bool, snapshot *codecEnumRegistrySnapshot, memo *codecTupleFieldMemo) (any, error) {
	StackGuard()
	if isSkyAdtType(rv.Type()) {
		return nil, fmt.Errorf("Codec.auto: an ADT is not a tuple")
	}
	plan := codecAutoTupleFieldsMemo(rv.Type(), snake, memo)
	obj := plan.newObject()
	for ordinal, field := range plan.fields {
		// args are invocation data, not schema: read by ORIGINAL physical
		// index here, after any earlier conversion FX, without prevalidation.
		raw, err := codecAutoEncodeTypedAt(rv.Field(field.index), args[field.index], snake, snapshot)
		if err != nil {
			return nil, err
		}
		obj.keys[ordinal] = field.key
		obj.vals[ordinal] = raw
	}
	return obj, nil
}

// codecAutoDecodeTuple reads what codecAutoEncodeTuple writes, each element by
// its declared type.
func codecAutoDecodeTuple(gt reflect.Type, args []string, raw any, snake bool, w reflect.Value) (reflect.Value, error) {
	StackGuard()
	if isSkyAdtType(gt) {
		return reflect.Value{}, fmt.Errorf("Codec.auto: an ADT is not a tuple")
	}
	m, ok := jsonObjectMap(raw)
	if !ok {
		return reflect.Value{}, fmt.Errorf("Codec.auto: expected object for a tuple, got %s", jsonValueKind(raw))
	}
	out := reflect.New(gt).Elem()
	for i := 0; i < gt.NumField(); i++ {
		f := gt.Field(i)
		if f.PkgPath != "" {
			continue
		}
		key := skyColKey(f, snake)
		val, present := m[key]
		if !present && !codecFieldOptional(f) {
			return reflect.Value{}, fmt.Errorf("Codec.auto: missing tuple element %q", key)
		}
		fv, err := codecAutoDecodeTypedW(f.Type, args[i], val, snake, codecWitnessField(w, gt, i))
		if err != nil {
			return reflect.Value{}, err
		}
		out.Field(i).Set(fv)
	}
	return out, nil
}

func codecAutoNameOr(declared, fallback string) string {
	if n := codecAutoShortName(declared); n != "" {
		return n
	}
	return fallback
}

// codecAutoDecodeVariant reads the tagged object of a custom type `gt` (a
// sealed-variant interface): the tag picks the variant, and each payload
// `v<i>` is decoded by the variant struct's own field type, strictly (a wrong
// kind is an error, never a zero value). The wire factory it replaces
// unmarshalled each payload with Go's json and dropped the error, so a
// `Maybe Int` payload read as `Just 0` and a Decimal as a broken value
// (v0.29.2 sixth Judge). A payload whose Go type does not say what it holds
// (a Decimal, a type variable) is refused by codecAutoDecodeValW, and is a
// builder problem of the field (codecAutoTypeProblem).
func codecAutoDecodeVariant(gt reflect.Type, raw any, snake bool) (reflect.Value, error) {
	StackGuard()
	obj, ok := jsonObjectMap(raw)
	if !ok {
		return reflect.Value{}, fmt.Errorf("Codec.auto: expected a tagged object for %s, got %s", codecAutoShortName(gt.Name()), jsonValueKind(raw))
	}
	tag, ok := obj["tag"].(string)
	if !ok {
		return reflect.Value{}, fmt.Errorf("Codec.auto: the object for %s has no \"tag\"", codecAutoShortName(gt.Name()))
	}
	factory, found := LookupAdtVariant(gt.String(), tag)
	if !found {
		return reflect.Value{}, fmt.Errorf("Codec.auto: %s has no variant %q", codecAutoShortName(gt.Name()), tag)
	}
	zero := factory(nil)
	if codecIsHandleADT(zero) {
		return reflect.Value{}, codecUndecodableError("the runtime handle " + tag)
	}
	vt := reflect.TypeOf(zero)
	out := reflect.New(vt).Elem()
	if vt.Kind() == reflect.Struct {
		for i := 0; i < vt.NumField(); i++ {
			f := vt.Field(i)
			if f.PkgPath != "" {
				continue
			}
			key := fmt.Sprintf("v%d", i)
			v, present := obj[key]
			if !present && !isSkyMaybeType(f.Type) {
				return reflect.Value{}, fmt.Errorf("Codec.auto: the variant %s has no %q", tag, key)
			}
			var fv reflect.Value
			var err error
			if declared := skyTagType(f); strings.Contains(declared, "rt.SkySet[") {
				// A payload field that holds a Set is read by its declared
				// type, which names the element (codec_auto_set.go).
				fv, err = codecAutoDecodeTypedW(f.Type, declared, v, snake, reflect.Value{})
			} else {
				fv, err = codecAutoDecodeValW(f.Type, v, snake, reflect.Value{})
			}
			if err != nil {
				return reflect.Value{}, fmt.Errorf("%v (in the variant %s)", err, tag)
			}
			// The payload was read by its Go type, which erases a Dict's key
			// kind: convert its keys by the field's declared type.
			out.Field(i).Set(codecRetagDicts(fv, skyTagType(f)))
		}
	}
	res := reflect.New(gt).Elem()
	if !vt.AssignableTo(gt) {
		return reflect.Value{}, fmt.Errorf("Codec.auto: the variant %s is not a %s", tag, codecAutoShortName(gt.Name()))
	}
	res.Set(out)
	return res, nil
}

// Codec_autoDecoder : a -> Decoder a. A JSON decoder that reflection-builds the
// witness's type.
func Codec_autoDecoder(snakeArg, witness any) any {
	// Two fields that become one key, in the record or in any record nested in
	// it (or carried by a variant of a custom-type blank): no value reads back.
	if dup := codecAutoDuplicateKey(reflect.TypeOf(witness), AsBool(snakeArg)); dup != "" {
		return JsonDecoder{run: func(any) any { return Err[any, any](ErrDecode(dup)) }}
	}
	// C-3: a union blank (`Codec.auto Red`) is a sealed VARIANT value. Its
	// reflect type is that one variant's struct, so decoding against it
	// turned every object into the blank's variant. Decode against the
	// union instead: read the tag and build the variant it names.
	if adt, ok := codecVariantUnion(witness); ok {
		snake := AsBool(snakeArg)
		return JsonDecoder{run: func(raw any) any {
			v, err := codecAutoDecodeUnion(adt, raw, snake)
			if err != nil {
				return Err[any, any](ErrDecode(err.Error()))
			}
			return Ok[any, any](v)
		}}
	}
	wt := reflect.TypeOf(witness)
	wv := reflect.ValueOf(witness)
	snake := AsBool(snakeArg)
	// A compiler-generated codec reads the same value and the same errors
	// without reflection (codec_auto_gen.go). The blank only matters for a
	// Json.Value slot, which a generated codec never has.
	if gen, _ := autoCodecFor(wt, snake); gen != nil {
		return JsonDecoder{run: func(raw any) any {
			StackGuard()
			if gen, ctx := autoCodecFor(wt, snake); gen != nil {
				v, err := gen.dec(raw, ctx)
				if err != nil {
					return Err[any, any](ErrDecode(err.Error()))
				}
				return Ok[any, any](v)
			}
			v, err := codecAutoDecodeValW(wt, raw, snake, wv)
			if err != nil {
				return Err[any, any](ErrDecode(err.Error()))
			}
			return Ok[any, any](v.Interface())
		}}
	}
	return JsonDecoder{run: func(raw any) any {
		v, err := codecAutoDecodeValW(wt, raw, AsBool(snakeArg), wv)
		if err != nil {
			return Err[any, any](ErrDecode(err.Error()))
		}
		return Ok[any, any](v.Interface())
	}}
}

// Codec_autoCols : a -> List (String, String). The (name, kind) columns for the
// DB shape, derived from the record's fields. Returns an empty list if the
// witness is not a record.
func Codec_autoCols(snakeArg, witness any) any {
	snake := AsBool(snakeArg)
	wt := reflect.TypeOf(witness)
	if wt == nil || !isRecordType(wt) {
		return []any{}
	}
	wv := reflect.ValueOf(witness)
	out := []any{}
	keys := map[string]string{}
	for i := 0; i < wt.NumField(); i++ {
		f := wt.Field(i)
		if f.PkgPath != "" {
			continue
		}
		kind := codecColKindTyped(f.Type, skyTagType(f))
		if isSkyMaybeType(f.Type) { // Maybe field → nullable column (marked with `?`)
			kind += "?"
		}
		if codecAutoTypePartial(f.Type, skyTagType(f), 0) {
			// A partial field (codec_auto_check.go): Std.Codec checks it on a
			// write. The flag is read by Codec.kindToColType as no flag it
			// knows, so the column type is unchanged.
			kind += "|check"
		}
		// Builder problems (v0.29.2 sixth Judge), read by Codec.problems from
		// a `|problem=` flag: a field whose type the codec cannot read back,
		// and a second field that becomes the same key.
		if p := codecAutoTypeProblem(f.Type, skyTagType(f)); p != "" {
			kind += "|problem=Codec.auto: the field \"" + skyTagName(f) + "\" cannot be read back: " +
				strings.ReplaceAll(p, "|", "/") +
				". Give the field its own codec with Codec.autoWith (a Codec.taggedUnion, Codec.decimal, ...)"
		}
		if p := codecAutoNestedDuplicateKey(f.Type, snake, 0, map[reflect.Type]bool{}); p != "" {
			kind += "|problem=" + strings.ReplaceAll(p, "|", "/") + " (in the field \"" + skyTagName(f) + "\")"
		}
		if p := codecAutoBlankProblemDeclared(f.Type, skyTagType(f), wv.Field(i), 0); p != "" {
			kind += "|problem=Codec.auto: the field \"" + skyTagName(f) + "\" cannot be read back: " + strings.ReplaceAll(p, "|", "/")
		}
		key := skyColKey(f, snake)
		if first, dup := keys[key]; dup {
			kind += "|problem=Codec.auto: the fields \"" + first + "\" and \"" + skyTagName(f) +
				"\" both become the key \"" + key + "\", so one would overwrite the other; rename one, or use Codec.autoCamel"
		}
		keys[key] = skyTagName(f)
		out = append(out, T2[any, any]{V0: key, V1: kind})
	}
	return out
}

// codecColKindTyped: an enum column (registered type, incl. inside Maybe) is
// stored as its readable name → "text"; otherwise fall back to the Go type.
func codecColKindTyped(t reflect.Type, declaredType string) string {
	if declaredType != "" {
		if isRegisteredEnum(declaredType) {
			return "text"
		}
		if inner, ok := strings.CutPrefix(declaredType, "rt.SkyMaybe["); ok {
			if isRegisteredEnum(strings.TrimSuffix(inner, "]")) {
				return "text"
			}
		}
	}
	return codecColKind(t)
}

func codecColKind(t reflect.Type) string {
	StackGuard()
	switch t.Kind() {
	case reflect.String:
		return "text"
	case reflect.Bool:
		return "bool"
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64,
		reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		return "int"
	case reflect.Float32, reflect.Float64:
		return "real"
	case reflect.Struct:
		if isSkyMaybeType(t) {
			if jv, ok := t.FieldByName("JustValue"); ok {
				return codecColKind(jv.Type) // nullable scalar keeps its kind
			}
		}
		return "blob"
	default:
		return "blob"
	}
}

// ── raw coercion helpers ─────────────────────────────────────────────────────

func codecRawStr(raw any) string {
	if raw == nil {
		return ""
	}
	if s, ok := raw.(string); ok {
		return s
	}
	return fmt.Sprintf("%v", stackShallow(raw))
}

func codecRawInt(raw any) int64 {
	switch v := raw.(type) {
	case json.Number:
		if n, err := strconv.ParseInt(v.String(), 10, 64); err == nil {
			return n
		}
	case float64:
		return int64(v)
	case int64:
		return v
	case int:
		return int64(v)
	case string:
		if n, err := strconv.ParseInt(v, 10, 64); err == nil {
			return n
		}
	}
	return 0
}

func codecRawFloat(raw any) float64 {
	switch v := raw.(type) {
	case json.Number:
		if f, err := strconv.ParseFloat(v.String(), 64); err == nil {
			return f
		}
	case float64:
		return v
	case int64:
		return float64(v)
	case string:
		if f, err := strconv.ParseFloat(v, 64); err == nil {
			return f
		}
	}
	return 0
}

// ── Enum registry (populated by codegen init()s) ─────────────────────────────

// codecEnumRegistrySnapshot is immutable after publication. The snapshot
// pointer is also the encoding-cache epoch: a live cache retains its snapshot,
// so pointer reuse cannot produce an ABA hit and no counter can wrap.
type codecEnumRegistrySnapshot struct {
	names  map[string][]string
	owners map[string]string
}

var emptyCodecEnumRegistry = &codecEnumRegistrySnapshot{names: map[string][]string{}, owners: map[string]string{}}
var enumRegistry atomic.Pointer[codecEnumRegistrySnapshot]
var enumRegistryWriter sync.Mutex

func codecEnumRegistry() *codecEnumRegistrySnapshot {
	if snapshot := enumRegistry.Load(); snapshot != nil {
		return snapshot
	}
	return emptyCodecEnumRegistry
}

// RegisterEnum records an enum type's variant names in ordinal order. The
// registration captures a copy: later mutation of the caller's slice cannot
// change a type's wire representation. Re-registration replaces the names and
// invalidates encoding certificates, even when the names are identical.
func RegisterEnum(name string, variants []string) { setEnumRegistration(name, variants, true) }

func setEnumRegistration(name string, variants []string, present bool) {
	var owned []string
	if variants != nil {
		owned = append(make([]string, 0, len(variants)), variants...)
	}
	enumRegistryWriter.Lock()
	defer enumRegistryWriter.Unlock()
	previous := codecEnumRegistry()
	next := &codecEnumRegistrySnapshot{names: make(map[string][]string, len(previous.names)+1), owners: previous.owners}
	for key, names := range previous.names {
		next.names[key] = names
	}
	if present {
		next.names[name] = owned
	} else {
		delete(next.names, name)
	}
	enumRegistry.Store(next)
}

// Internal immutable view; callers must never modify the returned names.
func enumVariantsForType(typeName string) ([]string, bool) {
	variants, ok := codecEnumRegistry().names[typeName]
	return variants, ok
}

// EnumName is the constructor name of ordinal `ord` of the enum `typeName`
// (a union whose constructors all take no arguments), or "" when unknown.
// The generated `SkyEnumName` method of every such union calls it, so
// `toString` prints `Red`, not `0`.
func EnumName(typeName string, ord int) string {
	name, _ := enumNameForOrdinal(typeName, ord)
	return name
}

func isRegisteredEnum(typeName string) bool { _, ok := enumVariantsForType(typeName); return ok }

func enumNameForOrdinal(typeName string, ord int) (string, bool) {
	vs, ok := enumVariantsForType(typeName)
	if !ok || ord < 0 || ord >= len(vs) {
		return "", false
	}
	return vs[ord], true
}

func enumOrdinalForName(typeName, name string) (int, bool) {
	vs, ok := enumVariantsForType(typeName)
	if !ok {
		return 0, false
	}
	for i, v := range vs {
		if v == name {
			return i, true
		}
	}
	return 0, false
}

// codecVariantUnion returns the registry name of the union a sealed variant
// value belongs to (`main.Main_Color` for a `main.Main_Color_Red_V`), when the
// union's constructors are registered for wire decoding.
func codecVariantUnion(v any) (string, bool) {
	sv, ok := v.(SkyVariant)
	if !ok {
		return "", false
	}
	suffix := "_" + sv.SkyVariantName() + "_V"
	tname := reflect.TypeOf(v).String()
	if !strings.HasSuffix(tname, suffix) {
		return "", false
	}
	adt := strings.TrimSuffix(tname, suffix)
	if _, found := LookupAdtVariant(adt, sv.SkyVariantName()); !found {
		return "", false
	}
	return adt, true
}

// codecAutoDecodeUnion decodes the tagged `{"tag":<ctor>,"v0":…}` the encoder
// writes for a union value. The variant is built by the union's own wire
// factory, and then encoded back: a payload the factory could not take (a
// wrong JSON type, a missing argument, an extra one) does not match the input,
// so it is an Err, never a zero value.
func codecAutoDecodeUnion(adt string, raw any, snake bool) (any, error) {
	obj, ok := raw.(map[string]any)
	if !ok {
		return nil, fmt.Errorf("Codec.auto: expected a tagged object for %s, got %s", adt, jsonValueKind(raw))
	}
	tag, ok := obj["tag"].(string)
	if !ok {
		return nil, fmt.Errorf("Codec.auto: the object for %s has no \"tag\"", adt)
	}
	if _, found := LookupAdtVariant(adt, tag); !found {
		return nil, fmt.Errorf("Codec.auto: %s has no variant %q", adt, tag)
	}
	var rawArgs []json.RawMessage
	for i := 0; ; i++ {
		v, present := obj[fmt.Sprintf("v%d", i)]
		if !present {
			break
		}
		b, err := json.Marshal(stackShallow(v))
		if err != nil {
			return nil, fmt.Errorf("Codec.auto: %s argument %d: %v", tag, i, err)
		}
		rawArgs = append(rawArgs, b)
	}
	val, built := BuildAdtFromWire(adt, tag, rawArgs, -1)
	if !built {
		return nil, fmt.Errorf("Codec.auto: cannot build %s variant %q", adt, tag)
	}
	back, err := codecAutoEncodeVal(reflect.ValueOf(val), snake)
	if err != nil {
		return nil, fmt.Errorf("Codec.auto: %s variant %q: %v", adt, tag, err)
	}
	if !codecSameJSON(back, raw) {
		return nil, fmt.Errorf("Codec.auto: the payload of %s variant %q does not match its type", adt, tag)
	}
	return val, nil
}

// codecSameJSON reports whether two JSON-shaped values are the same JSON
// (object key order and number representation aside).
func codecSameJSON(a, b any) bool {
	StackGuard()
	norm := func(v any) (any, bool) {
		bs, err := json.Marshal(stackShallow(v))
		if err != nil {
			return nil, false
		}
		var out any
		if err := json.Unmarshal(bs, &out); err != nil {
			return nil, false
		}
		return out, true
	}
	na, okA := norm(a)
	nb, okB := norm(b)
	return okA && okB && reflect.DeepEqual(stackShallow(na), stackShallow(nb))
}

// codecAutoEncodeDict writes a Dict as a JSON object keyed by its encoded
// keys, sorted (the shape the Go map it replaced produced).
func codecAutoEncodeDict(d skyDictAny, valType string, snake bool) (any, error) {
	return codecAutoEncodeDictAt(d, valType, snake, nil)
}

func codecAutoEncodeDictAt(d skyDictAny, valType string, snake bool, snapshot *codecEnumRegistrySnapshot) (any, error) {
	StackGuard()
	type kv struct {
		k string
		v any
	}
	// Each key is written in its JSON form (dictJSONKey: `"10"` for an Int
	// key, never the stored `"\u0001i10"`), and the entries are sorted
	// byte-wise by it. The generated codecs (AutoDictSorted) write the same.
	pairs := make([]kv, 0, d.dictLen())
	d.dictRangeAny(func(k string, v any) bool {
		pairs = append(pairs, kv{dictJSONKey(k), v})
		return true
	})
	sort.Slice(pairs, func(i, j int) bool { return pairs[i].k < pairs[j].k })
	vt := d.dictValueType()
	obj := jsonOrderedObject{}
	for _, p := range pairs {
		rv := reflect.ValueOf(p.v)
		if !rv.IsValid() {
			rv = reflect.Zero(vt)
		}
		ev, err := codecAutoEncodeTypedAt(rv, valType, snake, snapshot)
		if err != nil {
			return nil, err
		}
		obj.keys = append(obj.keys, p.k)
		obj.vals = append(obj.vals, ev)
	}
	return obj, nil
}

// codecAutoDecodeDict reads a JSON object into the Dict type gt. valType is
// the declared value type when the caller has one ("" decodes by the Go
// value type alone).
func codecAutoDecodeDict(gt reflect.Type, valType string, raw any, snake bool, w reflect.Value) (reflect.Value, error) {
	StackGuard()
	return codecAutoDecodeDictKeyed(gt, 0, valType, raw, snake, w)
}

// codecAutoDecodeDictKeyed is codecAutoDecodeDict for a Dict whose key kind
// the declared type names (codecDeclaredDict): each object key becomes the
// stored key of that kind (dictKeysFromJSON).
func codecAutoDecodeDictKeyed(gt reflect.Type, kind byte, valType string, raw any, snake bool, w reflect.Value) (reflect.Value, error) {
	StackGuard()
	// A value of the blank Dict is each value's blank: a `Dict String
	// Json.Value` with a JSON blank value reads its values as JSON (v0.29.2
	// sixth Judge).
	wElem := codecWitnessDictValue(w)
	// Entries are read in sorted key order (AutoDecDict), so the first
	// failing entry does not depend on Go's map order.
	keys, raws, err := AutoDecDict(raw)
	if err != nil {
		return reflect.Value{}, err
	}
	proto := reflect.Zero(gt).Interface().(skyDictAny)
	vt := proto.dictValueType()
	vals := make([]any, 0, len(keys))
	for _, v := range raws {
		var vv reflect.Value
		var err error
		if valType != "" {
			vv, err = codecAutoDecodeTypedW(vt, valType, v, snake, wElem)
		} else {
			vv, err = codecAutoDecodeValW(vt, v, snake, wElem)
		}
		if err != nil {
			return reflect.Value{}, err
		}
		if vv.IsValid() {
			vals = append(vals, vv.Interface())
		} else {
			vals = append(vals, nil)
		}
	}
	out, err := proto.dictFromEntries(dictKeysFromJSON(kind, keys), vals, true)
	if err != nil {
		return reflect.Value{}, err
	}
	return reflect.ValueOf(out), nil
}

// codecMaybeJustType is the `Just` value type of a SkyMaybe type.
func codecMaybeJustType(t reflect.Type) reflect.Type {
	f, _ := t.FieldByName("JustValue")
	return f.Type
}
