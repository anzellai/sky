package rt

// Codec.auto and a `Set a` field.
//
// A Sky `Set a` is the runtime's SkySet at every Go slot, so its Go type is
// `any` and carries no element type. The writer wrote a Set as a JSON array
// (codecAutoEncodeValAt), but the reader saw only `any` and refused it
// ("cannot decode kind interface"): a record with a Set field was written
// and never read back, in Codec.auto, a Std.Db.Store JSON column and the
// Sky.Spa wire.
//
// The compiler now names the element in the field's declared type, the
// `sky:"name,rt.SkySet[<elem>]"` tag (`lower::ir::declared_ty`), on a record
// field and on a custom type's payload field. The writer writes each element
// by that declared type (an enum element by its name) and the reader reads
// each element back by it, then builds the Set with Set.fromList.

import (
	"fmt"
	"reflect"
	"strings"
	"sync"
)

// codecDeclaredSet is the declared element type of a declared Set type
// (`rt.SkySet[int]` gives `int`).
func codecDeclaredSet(declared string) (string, bool) {
	inner, ok := strings.CutPrefix(declared, "rt.SkySet[")
	if !ok || !strings.HasSuffix(inner, "]") {
		return "", false
	}
	return inner[:len(inner)-1], true
}

// codecSkySetOf is the SkySet a Set slot holds: the SkySet itself, or the
// typed map form toSkySet also accepts.
func codecSkySetOf(rv reflect.Value) (SkySet, bool) {
	for rv.IsValid() && rv.Kind() == reflect.Interface {
		if rv.IsNil() {
			return SkySet{}, false
		}
		rv = rv.Elem()
	}
	if !rv.IsValid() || !rv.CanInterface() {
		return SkySet{}, false
	}
	switch v := rv.Interface().(type) {
	case SkySet:
		return v, true
	default:
		if rv.Kind() == reflect.Map {
			return toSkySet(v), true
		}
	}
	return SkySet{}, false
}

// codecAutoEncodeSetAt writes a Set as a JSON array of its elements, in the
// Set's own order, each element by its declared type `elem`.
func codecAutoEncodeSetAt(set SkySet, elem string, snake bool, snapshot *codecEnumRegistrySnapshot) (any, error) {
	StackGuard()
	elems := AsList(Set_toList(set))
	out := make([]any, len(elems))
	for i, e := range elems {
		ev, err := codecAutoEncodeTypedAt(reflect.ValueOf(e), elem, snake, snapshot)
		if err != nil {
			return nil, err
		}
		out[i] = ev
	}
	return out, nil
}

// codecAutoDecodeSet reads what codecAutoEncodeSetAt writes: a JSON array whose
// items are read by the declared element type `elem`. Two items that are the
// same element are one element of the Set, as Set.fromList keeps them.
func codecAutoDecodeSet(gt reflect.Type, elem string, raw any, snake bool) (reflect.Value, error) {
	StackGuard()
	items, err := AutoDecList(raw)
	if err != nil {
		return reflect.Value{}, err
	}
	et, ok := codecDeclaredGoType(elem)
	if !ok {
		return reflect.Value{}, fmt.Errorf("Codec.auto: cannot read a Set of %s", codecAutoNameOr(elem, elem))
	}
	vals := make([]any, 0, len(items))
	for _, it := range items {
		ev, err := codecAutoDecodeTypedW(et, elem, it, snake, reflect.Value{})
		if err != nil {
			return reflect.Value{}, err
		}
		vals = append(vals, ev.Interface())
	}
	set := reflect.ValueOf(Set_fromList(vals))
	if !set.Type().AssignableTo(gt) {
		return reflect.Value{}, fmt.Errorf("Codec.auto: a Set does not fit %s", gt)
	}
	out := reflect.New(gt).Elem()
	out.Set(set)
	return out, nil
}

// codecAnyType is the Go type `any`.
var codecAnyType = reflect.TypeOf((*any)(nil)).Elem()

// codecAnyTupleTypes are the tuple types whose elements are `any`, by arity.
// A Set element is held as `any`, so a tuple element read back is one of
// these; its elements are read by their declared types.
var codecAnyTupleTypes = map[int]reflect.Type{
	2: reflect.TypeOf(T2[any, any]{}),
	3: reflect.TypeOf(T3[any, any, any]{}),
	4: reflect.TypeOf(T4[any, any, any, any]{}),
	5: reflect.TypeOf(T5[any, any, any, any, any]{}),
	6: reflect.TypeOf(T6[any, any, any, any, any, any]{}),
	7: reflect.TypeOf(T7[any, any, any, any, any, any, any]{}),
	8: reflect.TypeOf(T8[any, any, any, any, any, any, any, any]{}),
	9: reflect.TypeOf(T9[any, any, any, any, any, any, any, any, any]{}),
}

// codecEnumGoTypes holds the Go type of each generated enum by its name
// (`Main_Status`), recorded when its init registers it with gob
// (GobRegister). A Set element of an enum type is read back as that type.
var codecEnumGoTypes sync.Map

func codecRecordEnumGoType(value any) {
	t := reflect.TypeOf(value)
	if t == nil || t.Kind() != reflect.Int || t.Name() == "" || t.PkgPath() == "" {
		return
	}
	codecEnumGoTypes.Store(t.Name(), t)
}

// codecDeclaredGoType is the Go type a value of the declared type `declared`
// is read into when its slot is `any`: a scalar, a generated enum, a list,
// a tuple (of `any` elements, each read by its declared type), or a Set (the
// `any` it is held as). False for a declared type it does not know.
func codecDeclaredGoType(declared string) (reflect.Type, bool) {
	StackGuard()
	switch declared {
	case "int":
		return reflect.TypeOf(int(0)), true
	case "float64":
		return reflect.TypeOf(float64(0)), true
	case "string":
		return reflect.TypeOf(""), true
	case "bool":
		return reflect.TypeOf(false), true
	case "rune", "int32":
		return reflect.TypeOf(rune(0)), true
	}
	if _, ok := codecDeclaredSet(declared); ok {
		return codecAnyType, true
	}
	if elem, ok := strings.CutPrefix(declared, "[]"); ok {
		if et, ok := codecDeclaredGoType(elem); ok {
			return reflect.SliceOf(et), true
		}
		return nil, false
	}
	if args := codecDeclaredTupleArgs(declared); args != nil {
		for _, a := range args {
			if _, ok := codecDeclaredGoType(a); !ok {
				return nil, false
			}
		}
		t, ok := codecAnyTupleTypes[len(args)]
		return t, ok
	}
	if isRegisteredEnum(declared) {
		if t, ok := codecEnumGoTypes.Load(declared); ok {
			return t.(reflect.Type), true
		}
	}
	return nil, false
}

// codecAutoDecodeDeclaredAny reads a value into an `any` slot by its declared
// type: false when the declared type is not one codecDeclaredGoType knows.
func codecAutoDecodeDeclaredAny(gt reflect.Type, declared string, raw any, snake bool) (reflect.Value, bool, error) {
	StackGuard()
	if declared == "" || declared == "any" {
		return reflect.Value{}, false, nil
	}
	t, ok := codecDeclaredGoType(declared)
	if !ok || t == codecAnyType {
		return reflect.Value{}, false, nil
	}
	v, err := codecAutoDecodeTypedW(t, declared, raw, snake, reflect.Value{})
	if err != nil {
		return reflect.Value{}, true, err
	}
	out := reflect.New(gt).Elem()
	out.Set(v)
	return out, true, nil
}

// codecVariantFieldDeclared is the declared type of payload field i of the
// variant struct rv, or "" when rv is not a variant struct of n fields.
func codecVariantFieldDeclared(rv reflect.Value, i, n int) string {
	if rv.Kind() != reflect.Struct || rv.NumField() != n || i >= n {
		return ""
	}
	return skyTagType(rv.Type().Field(i))
}

// codecDeclaredReadable reports whether a value of the declared type
// `declared` is read back into an `any` slot by that type alone: a Set of a
// known element, or a type codecDeclaredGoType knows.
func codecDeclaredReadable(declared string) bool {
	if elem, ok := codecDeclaredSet(declared); ok {
		_, known := codecDeclaredGoType(elem)
		return known
	}
	t, ok := codecDeclaredGoType(declared)
	return ok && t != codecAnyType
}
