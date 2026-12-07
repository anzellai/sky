package rt

// spa_error_redact.go — the two kernels behind `Sky.Core.Error.redactForClient`
// (v0.33.0). The policy itself is Sky source (sky-stdlib/Sky/Core/Error.sky):
// which kinds lose their message, which details are dropped. These kernels
// answer the two questions Sky source cannot:
//
//   - Error_clientDetail: may the client see the full text? Yes in
//     development (System.isProduction is False) and when the app set
//     `App.withRpcErrorDetail` (AppSecurityConfig().RpcErrorDetail). It is code
//     only: no environment variable turns it on, because it weakens a default.
//   - Error_logForRef: write the full text to the server log under a new
//     random reference, and return the reference the client gets in its
//     place ("internal error (ref <id>)"), so an operator can find the line.
//
// A Sky.Spa split backend calls redactForClient for every Error it encodes
// into an RPC answer (the wire codec of an `Error` field) and for the text of a
// guard refusal (spa_split.rs). In the wasm client System.isProduction is
// always False, so the client never redacts (and never logs).

import (
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"reflect"
	"sync/atomic"
)

// Error_clientDetail : () -> Bool
func Error_clientDetail(_ any) any { return errorClientDetail() }

func errorClientDetail() bool {
	if prod, _ := System_isProduction(nil).(bool); !prod {
		return true
	}
	return AppSecurityConfig().RpcErrorDetail
}

// Error_logForRef : String -> String
func Error_logForRef(full any) any {
	text, _ := full.(string)
	if text == "" && full != nil {
		text = fmt.Sprint(stackShallow(full))
	}
	ref := newErrorRef()
	logEmit(logLevelError, "error", "sky.spa: error redacted for the client", map[string]any{
		"ref":   ref,
		"error": text,
	})
	return ref
}

// errorRefSeq keeps references distinct when the random source fails.
var errorRefSeq atomic.Uint64

// newErrorRef is 12 hex digits from crypto/rand (48 bits), so two failures
// within one log retention window do not share a reference.
func newErrorRef() string {
	var b [6]byte
	if _, err := rand.Read(b[:]); err != nil {
		return fmt.Sprintf("seq%09d", errorRefSeq.Add(1))
	}
	return hex.EncodeToString(b[:])
}

// errorADTOwner is the SkyOwner of a `Sky.Core.Error.Error` value.
const errorADTOwner = "sky:Sky.Core.Error.Error"

// Error_redactDeep : (Error -> Error) -> a -> a
//
// Returns `value` with every `Error` inside it, at any depth (a record field,
// a Maybe, a List, a Dict value, an Array, a tuple, a custom type's
// payload), replaced by `redact err`. The value is not changed in place: a
// container is copied only when something in it changed. A Sky.Spa backend
// runs it, with `Error.redactForClient`, over every value it encodes for the
// client with a codec that does not redact by itself: the first-paint model
// seed and an auto-derived record codec (spa_split.rs, v0.33.0). The wire
// codec of an `Error` field redacts too (`SPA_ERROR_WIRE_CODEC`), and the two
// never meet: a value goes through one encoder.
func Error_redactDeep(redact any, value any) any {
	f, ok := redact.(func(any) any)
	if !ok || value == nil {
		return value
	}
	out, changed := redactDeepValue(reflect.ValueOf(value), f, 0)
	if !changed {
		return value
	}
	return out.Interface()
}

func redactDeepValue(v reflect.Value, f func(any) any, depth int) (reflect.Value, bool) {
	StackGuard()

	if !v.IsValid() {
		return v, false
	}
	if depth%64 == 63 {
		StackGuard()
	}
	switch v.Kind() {
	case reflect.Interface:
		if v.IsNil() {
			return v, false
		}
		inner, changed := redactDeepValue(v.Elem(), f, depth+1)
		if !changed {
			return v, false
		}
		nv := reflect.New(v.Type()).Elem()
		nv.Set(inner)
		return nv, true
	case reflect.Pointer:
		if v.IsNil() {
			return v, false
		}
		inner, changed := redactDeepValue(v.Elem(), f, depth+1)
		if !changed {
			return v, false
		}
		p := reflect.New(v.Type().Elem())
		p.Elem().Set(inner)
		return p, true
	case reflect.Slice:
		if v.IsNil() {
			return v, false
		}
		var nv reflect.Value
		for i := 0; i < v.Len(); i++ {
			e, changed := redactDeepValue(v.Index(i), f, depth+1)
			if !changed {
				continue
			}
			if !nv.IsValid() {
				nv = reflect.MakeSlice(v.Type(), v.Len(), v.Len())
				reflect.Copy(nv, v)
			}
			nv.Index(i).Set(e)
		}
		if nv.IsValid() {
			return nv, true
		}
		return v, false
	case reflect.Map:
		if v.IsNil() {
			return v, false
		}
		var nv reflect.Value
		iter := v.MapRange()
		for iter.Next() {
			e, changed := redactDeepValue(iter.Value(), f, depth+1)
			if !changed {
				continue
			}
			if !nv.IsValid() {
				nv = reflect.MakeMapWithSize(v.Type(), v.Len())
				it2 := v.MapRange()
				for it2.Next() {
					nv.SetMapIndex(it2.Key(), it2.Value())
				}
			}
			nv.SetMapIndex(iter.Key(), e)
		}
		if nv.IsValid() {
			return nv, true
		}
		return v, false
	case reflect.Struct:
		if v.Type() == skyADTType {
			adt := v.Interface().(SkyADT)
			if adt.SkyOwner == errorADTOwner {
				out := reflect.ValueOf(f(adt))
				if !out.IsValid() || !out.Type().AssignableTo(v.Type()) {
					// Never send the unredacted error: fail loud.
					panic("Error.redactDeep: the redactor did not return an Error")
				}
				return out, true
			}
		}
		if d, ok := v.Interface().(skyDictAny); ok {
			return redactDeepDict(v, d, f, depth)
		}
		if a, ok := v.Interface().(SkyArray); ok {
			items := a.t.toSlice()
			nv, changed := redactDeepValue(reflect.ValueOf(items), f, depth+1)
			if !changed {
				return v, false
			}
			return reflect.ValueOf(SkyArray{t: arrayFromSlice(nv.Interface().([]any))}), true
		}
		var nv reflect.Value
		for i := 0; i < v.NumField(); i++ {
			if !v.Type().Field(i).IsExported() {
				continue
			}
			e, changed := redactDeepValue(v.Field(i), f, depth+1)
			if !changed {
				continue
			}
			if !nv.IsValid() {
				nv = reflect.New(v.Type()).Elem()
				nv.Set(v)
			}
			nv.Field(i).Set(e)
		}
		if nv.IsValid() {
			return nv, true
		}
		return v, false
	default:
		return v, false
	}
}

// redactDeepDict redacts the values of a Sky Dict (its keys are comparable,
// so they hold no Error).
func redactDeepDict(v reflect.Value, d skyDictAny, f func(any) any, depth int) (reflect.Value, bool) {
	StackGuard()

	out := d
	changed := false
	d.dictRangeAny(func(k string, val any) bool {
		nv, ch := redactDeepValue(reflect.ValueOf(val), f, depth+1)
		if ch {
			out = out.dictInsertAny(k, nv.Interface())
			changed = true
		}
		return true
	})
	if !changed {
		return v, false
	}
	rv := reflect.ValueOf(out)
	if !rv.Type().AssignableTo(v.Type()) {
		// Never send the unredacted error: fail loud.
		panic("Error.redactDeep: a Dict changed its type while redacting")
	}
	return rv, true
}
