package rt

// coerce_metrics.go — the count of every lenient or refused branch of the
// runtime narrowers (rt.Coerce / coerceInner / narrowReflectValue and the
// record rebuilds narrowMapToStruct / narrowStructToStruct, plus the
// emitted field read rt.Field).
//
// v0.33.0 P13 made the narrowers strict: a branch that used to hand back a
// wrong value (a zero for a missing record field, a zero for a null in a
// non-Maybe slot, the payload of an Ok/Just in a slot that is not a
// container, a value dropped because it did not narrow) now fails with a
// classified CoerceFailure that names the field. The branches that stay
// lenient (a case-insensitive key match that is unique, a nil in a slot whose
// Go zero IS nil) are counted, with the reason in
// docs/rust-rewrite/14-runtime-narrowing-taxonomy.md §9.9.
//
// There is no off switch. The one extra mode is the count-only report, and it
// exists only in test mode (SKY_TEST_MODE) with SKY_COERCE_REPORT naming a
// file: a refused branch then records itself there and continues with the
// old lenient value, so one run surveys every site instead of stopping at the
// first. Outside test mode SKY_COERCE_REPORT is not read.

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"sort"
	"sync"
	"sync/atomic"
)

// coerceBranch names one lenient or refused narrowing branch.
type coerceBranch int

const (
	// coerceOkUnwrap: the payload of an Ok / Just taken out for a slot that
	// is not a Result / Maybe. Refused.
	coerceOkUnwrap coerceBranch = iota
	// coerceNilToZero: a nil (JSON null, SQL NULL, an absent payload) for a
	// slot whose Go zero is not nil and that is not a Maybe. Refused.
	coerceNilToZero
	// coerceMissingField: a record slot whose field the source (a map or
	// another struct) does not carry. Refused.
	coerceMissingField
	// coerceNarrowFailed: a value that did not narrow to its slot and used
	// to be left at the slot's zero (or dropped from a map). Refused.
	coerceNarrowFailed
	// coerceStringify: a non-string value rendered with %v for a String
	// slot. Refused.
	coerceStringify
	// coerceAmbiguousField: a field name that matches two or more keys of a
	// map case-insensitively and none exactly. Refused.
	coerceAmbiguousField
	// coerceMaybeAbsent: a missing or null key for a Maybe field, now
	// Nothing (it was the zero SkyMaybe, which is Just of the zero value).
	// Correct, counted so a survey shows where the answer changed.
	coerceMaybeAbsent
	// coerceCaseFold: a field found by a case-insensitive key match that is
	// unique. Stays lenient (doc 14 §9.9).
	coerceCaseFold
	// coerceNilNillable: a nil for a slot whose Go zero is nil (a pointer,
	// an interface, a function, a Go map or slice of an FFI type) or for
	// Unit. Stays lenient: nil IS that value.
	coerceNilNillable
	// coerceAsUnwrap: an Ok / Just reached an As* helper (AsString, AsInt,
	// AsList, …), which used to take its payload. Refused since v0.33.0
	// (doc 14 §9.9).
	coerceAsUnwrap
	// coerceOkWrap: ResultCoerce read a value that is not a Result as `Ok`.
	// Stays lenient (doc 14 §9.9); counted.
	coerceOkWrap
	coerceBranchCount
)

var coerceBranchNames = [coerceBranchCount]string{
	"ok-unwrap",
	"nil-to-zero",
	"missing-field",
	"narrow-failed",
	"stringify",
	"ambiguous-field",
	"maybe-absent",
	"case-fold",
	"nil-nillable",
	"as-unwrap",
	"ok-wrap",
}

func (b coerceBranch) String() string {
	if b >= 0 && b < coerceBranchCount {
		return coerceBranchNames[b]
	}
	return fmt.Sprintf("coerceBranch(%d)", int(b))
}

// coerceBranchHits counts every time a branch is taken, in every mode.
var coerceBranchHits [coerceBranchCount]atomic.Int64

// coerceBranchCounts returns a snapshot of the counters, keyed by branch
// name. Tests read it.
func coerceBranchCounts() map[string]int64 {
	out := make(map[string]int64, coerceBranchCount)
	for i := coerceBranch(0); i < coerceBranchCount; i++ {
		out[i.String()] = coerceBranchHits[i].Load()
	}
	return out
}

// resetCoerceBranchCounts zeroes the counters. Tests only.
func resetCoerceBranchCounts() {
	for i := range coerceBranchHits {
		coerceBranchHits[i].Store(0)
	}
}

// coerceReport is the count-only report state (test mode only).
var (
	coerceReportOnce sync.Once
	coerceReportPath string
	coerceReportMu   sync.Mutex
	coerceReportSeen = map[string]bool{}
	// coerceReportForTest turns the report mode on in a Go test without the
	// environment. Tests only.
	coerceReportForTest atomic.Bool
)

func coerceReportActive() bool {
	StackGuard()
	if coerceReportForTest.Load() {
		return true
	}
	coerceReportOnce.Do(func() {
		StackGuard()
		if !coerceTestModeProbe() {
			return
		}
		coerceReportPath = coerceEnvLookup("SKY_COERCE_REPORT")
	})
	return coerceReportPath != ""
}

// The report mode reads the environment through function VALUES. The read is
// lazy (at the first counted narrowing, inside coerceReportOnce, never at
// init), but every narrower reaches this file, and the env-init audit
// (env_init_order_audit_test.go) resolves a method call by its name alone:
// `new(big.Int).Sub(…)` in a package-level var initialiser
// (crypto_sign_kx.go) resolves to the arithmetic kernel rt.Sub, which counts
// a narrowing. A direct call here was a false red on those vars.
var (
	coerceTestModeProbe = testModeActive
	coerceEnvLookup     = os.Getenv
	// The file append too: `f.Write` / `f.Close` resolve by name to runtime
	// methods that read the environment.
	coerceReportAppend = appendCoerceReportLine
)

// coerceSite is one report line: the branch, the slot's Go type, the field
// (empty when the slot is not a record field) and the source's Go type.
type coerceSite struct {
	Branch string `json:"branch"`
	Target string `json:"target"`
	Field  string `json:"field,omitempty"`
	Source string `json:"source"`
}

func recordCoerceSite(s coerceSite) {
	StackGuard()
	if coerceReportPath == "" {
		return
	}
	key := s.Branch + "\x00" + s.Target + "\x00" + s.Field + "\x00" + s.Source
	coerceReportMu.Lock()
	defer coerceReportMu.Unlock()
	if coerceReportSeen[key] {
		return
	}
	coerceReportSeen[key] = true
	b, err := json.Marshal(s)
	if err != nil {
		return
	}
	coerceReportAppend(coerceReportPath, append(b, '\n'))
}

// appendCoerceReportLine appends one report line to the report file.
func appendCoerceReportLine(path string, line []byte) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600) // #nosec G304 -- a runtime-owned path (project directory or an operator setting)
	if err != nil {
		return
	}
	_, _ = f.Write(line)
	_ = f.Close()
}

// coerceLenient counts a branch that stays lenient and returns.
func coerceLenient(b coerceBranch, target, field string, src any) {
	coerceBranchHits[b].Add(1)
	if coerceReportActive() {
		recordCoerceSite(coerceSite{Branch: b.String(), Target: target, Field: field, Source: typeName(src)})
	}
}

// coerceRefuse counts a refused branch and fails with a classified
// CoerceFailure (the message starts "rt.Coerce: expected", which
// classifyPanic buckets). In the test-mode count-only report it records the
// site and returns, so the caller continues with the old lenient value.
func coerceRefuse(b coerceBranch, target, field string, src any, why string) {
	coerceBranchHits[b].Add(1)
	if coerceReportActive() {
		recordCoerceSite(coerceSite{Branch: b.String(), Target: target, Field: field, Source: typeName(src)})
		return
	}
	if field != "" {
		panic(fmt.Sprintf("rt.Coerce: expected %s for the field %q, %s (got %s)", target, field, why, typeName(src)))
	}
	panic(fmt.Sprintf("rt.Coerce: expected %s, %s (got %s)", target, why, typeName(src)))
}

func typeName(v any) string {
	if v == nil {
		return "nil"
	}
	return fmt.Sprintf("%T", stackShallow(v))
}

// coerceReportSummary renders the counters as sorted "name=count" pairs.
// Tests and the survey script print it.
func coerceReportSummary() []string {
	counts := coerceBranchCounts()
	keys := make([]string, 0, len(counts))
	for k := range counts {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	out := make([]string, 0, len(keys))
	for _, k := range keys {
		out = append(out, fmt.Sprintf("%s=%d", k, counts[k]))
	}
	return out
}

// strictContainerElem prepares one element of a list or map for narrowing
// into elemTy (v0.33.0 P13). An Ok / Just is not its payload unless the slot
// is itself a container or `any`; a nil is Nothing for a Maybe slot, the nil
// for a slot whose zero is nil, and refused for any other slot. It returns
// the value to narrow, or nil for "leave the slot at its zero". `where` names
// the element (`[3]`, `[key]`).
func strictContainerElem(elem any, elemTy reflect.Type, target, where string) any {
	if elem == nil {
		switch {
		case isSkyMaybeType(elemTy):
			coerceLenient(coerceMaybeAbsent, target, where, nil)
			return nothingValue(elemTy).Interface()
		case nilIsZeroOf(elemTy):
			coerceLenient(coerceNilNillable, target, where, nil)
		default:
			coerceRefuse(coerceNilToZero, target, where, nil, "the element is null")
		}
		return nil
	}
	if elemTy.Kind() != reflect.Interface && !isSkyValueContainerType(elemTy) && isUnwrappableSkyContainer(elem) {
		coerceRefuse(coerceOkUnwrap, target, where, elem, "a Result or Maybe element is not its payload")
		return unwrapAny(elem)
	}
	return elem
}

// narrowTupleField narrows field i of a tuple (rt.T2..rt.T9) into dst,
// strictly: a nil is Nothing for a Maybe slot, kept for a slot whose zero is
// nil, refused otherwise; a value that does not narrow is refused.
func narrowTupleField(dst, srcF reflect.Value, target string, i int) {
	StackGuard()
	var iv any
	if srcF.IsValid() && !(srcF.Kind() == reflect.Interface && srcF.IsNil()) {
		iv = srcF.Interface()
	}
	where := fmt.Sprintf("V%d", i)
	if iv == nil {
		switch {
		case isSkyMaybeType(dst.Type()):
			coerceLenient(coerceMaybeAbsent, target, where, nil)
			dst.Set(nothingValue(dst.Type()))
		case nilIsZeroOf(dst.Type()):
			coerceLenient(coerceNilNillable, target, where, nil)
		default:
			coerceRefuse(coerceNilToZero, target, where, nil, "the tuple element is null")
		}
		return
	}
	if narrowed := narrowReflectValue(reflect.ValueOf(iv), dst.Type()); narrowed.IsValid() && narrowed.Type().AssignableTo(dst.Type()) {
		dst.Set(narrowed)
		return
	}
	coerceRefuse(coerceNarrowFailed, target, where, iv, "the tuple element does not narrow")
}

// setContainerPayload narrows one payload (a Just / Ok / Err payload, a list
// element, a map value) into dst, strictly (v0.33.0 P13): a nil is Nothing
// for a Maybe slot, the nil for a slot whose zero is nil, and refused for any
// other slot; a value that does not narrow is refused, never left at the
// slot's zero. `where` names the payload in the failure.
func setContainerPayload(dst reflect.Value, payload any, target, where string) {
	StackGuard()
	if payload == nil {
		switch {
		case isSkyMaybeType(dst.Type()):
			coerceLenient(coerceMaybeAbsent, target, where, nil)
			dst.Set(nothingValue(dst.Type()))
		case nilIsZeroOf(dst.Type()):
			coerceLenient(coerceNilNillable, target, where, nil)
		default:
			coerceRefuse(coerceNilToZero, target, where, nil, "the value is null")
		}
		return
	}
	pv := reflect.ValueOf(payload)
	if pv.Type().AssignableTo(dst.Type()) {
		dst.Set(pv)
		return
	}
	if narrowed := narrowReflectValue(pv, dst.Type()); narrowed.IsValid() && narrowed.Type().AssignableTo(dst.Type()) {
		dst.Set(narrowed)
		return
	}
	coerceRefuse(coerceNarrowFailed, target, where, payload, "the value does not narrow to its slot")
}

// coerceInnerNil is coerceInner's answer for a nil source (non-generic, so
// it compiles once). It returns (Nothing, true) for a Maybe target; (nil,
// false) for a target whose zero is nil, so the caller returns its zero; and
// for any other target it refuses (in the test-mode count-only report it
// returns (nil, false), so the caller keeps the old zero).
func coerceInnerNil(t reflect.Type) (any, bool) {
	switch {
	case isSkyMaybeType(t):
		coerceLenient(coerceMaybeAbsent, t.String(), "", nil)
		return nothingValue(t).Interface(), true
	case nilIsZeroOf(t):
		return nil, false
	default:
		coerceRefuse(coerceNilToZero, t.String(), "", nil, "the value is null")
		return nil, false
	}
}
