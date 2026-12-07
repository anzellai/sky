package stackhi

import (
	"reflect"
	"unsafe"
)

// ShallowMaxDepth is the deepest nesting a value handed to a recursive
// standard-library walk may have (fmt printing, encoding/json, encoding/gob,
// encoding/xml, reflect.DeepEqual, text/template). Those walks have no depth
// bound and no stack guard of their own, so a deeper value would stop the
// process with a Go stack overflow (or, on wasm, overflow the host engine's
// stack). It is 10000 on native targets, encoding/json's own decode limit,
// and 2000 on wasm (shallow_limit_wasm.go, shallow_limit_other.go).
const ShallowMaxDepth = shallowMaxDepth

// DepthPanic is the panic Shallow raises past ShallowMaxDepth. Its
// "rt.RecursionLimit: " prefix is what the runtime's panic net classifies.
const DepthPanic = "rt.RecursionLimit: a value nested more than " + shallowMaxDepthText + " levels deep cannot be printed, encoded or compared by the Go standard library"

// Shallow returns v unchanged after checking that it nests at most
// ShallowMaxDepth levels. The check walks v with a stack guard at each level,
// so it never overflows itself; past the bound it raises DepthPanic. The
// stackguard-lint gate (tools/stackguard-lint) requires it on every argument
// of a recursive standard-library walk whose type can nest without a bound.
func Shallow(v any) any {
	if v != nil {
		w := shallowWalk{seen: nil}
		w.walk(reflect.ValueOf(v), 0)
	}
	return v
}

// ShallowAll is Shallow for a spread argument list (`fmt.Sprintf(f, args...)`).
func ShallowAll(vs []any) []any {
	for _, v := range vs {
		Shallow(v)
	}
	return vs
}

type shallowWalk struct {
	// seen holds the pointers, maps and slice arrays already walked.
	seen map[unsafe.Pointer]bool
}

func (w *shallowWalk) walk(v reflect.Value, depth int) {
	Guard()
	if depth > ShallowMaxDepth {
		panic(DepthPanic)
	}
	switch v.Kind() {
	case reflect.Interface:
		if !v.IsNil() {
			w.walk(v.Elem(), depth+1)
		}
	case reflect.Pointer:
		if v.IsNil() {
			return
		}
		if w.visited(v.UnsafePointer()) {
			return
		}
		w.walk(v.Elem(), depth+1)
	case reflect.Slice, reflect.Array:
		if leafKind(v.Type().Elem().Kind()) {
			return
		}
		if v.Kind() == reflect.Slice && v.Len() > 0 && w.visited(v.UnsafePointer()) {
			return
		}
		for i := 0; i < v.Len(); i++ {
			w.walk(v.Index(i), depth+1)
		}
	case reflect.Map:
		if leafKind(v.Type().Key().Kind()) && leafKind(v.Type().Elem().Kind()) {
			return
		}
		if v.IsNil() || w.visited(v.UnsafePointer()) {
			return
		}
		it := v.MapRange()
		for it.Next() {
			w.walk(it.Key(), depth+1)
			w.walk(it.Value(), depth+1)
		}
	case reflect.Struct:
		for i := 0; i < v.NumField(); i++ {
			w.walk(v.Field(i), depth+1)
		}
	}
}

// visited marks p as walked and reports whether it already was. A pointer, a
// map and a slice's backing array are each walked once, so a cycle (which a
// Go value may have, a Sky value never) ends the walk: the standard-library
// call then reports the cycle itself, as it did before.
func (w *shallowWalk) visited(p unsafe.Pointer) bool {
	if w.seen == nil {
		w.seen = map[unsafe.Pointer]bool{}
	}
	if w.seen[p] {
		return true
	}
	w.seen[p] = true
	return false
}

// leafKind: a kind with nothing to walk inside.
func leafKind(k reflect.Kind) bool {
	switch k {
	case reflect.Bool, reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64,
		reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64, reflect.Uintptr,
		reflect.Float32, reflect.Float64, reflect.Complex64, reflect.Complex128, reflect.String,
		reflect.Func, reflect.Chan, reflect.UnsafePointer:
		return true
	}
	return false
}
