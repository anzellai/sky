package rt

import (
	"fmt"
	"reflect"
	"strings"
)

// loudPanicClass is the class and hint of a panic the runtime raises on
// purpose as one of the classified LOUD failures of well-typed code
// (AGENTS.md, "the one honest carve-out"): DivisionByZero, NumericOverflow,
// RecursionLimit and JsonEncodeFailure. It returns "" for any other panic. classifyPanic
// asks it first, so the markers live in one place, and it is built for every
// target (an Ffi boundary in a wasm client re-raises these too).
func loudPanicClass(msg string) (kind, hint string) {
	switch {
	case strings.Contains(msg, "rt.IntDiv: integer division by zero"),
		strings.Contains(msg, "rt.Rem: modulo by zero"),
		strings.Contains(msg, "rt.Div: division by zero"),
		strings.Contains(msg, "rt.Decimal.fromFloat: "),
		strings.Contains(msg, "rt.Money.allocate: "):
		return "DivisionByZero",
			"Integer or float division by zero, a Float with no value (NaN or Infinity) given to Decimal.fromFloat, or Money.allocate into fewer than one part. Guard the divisor with `if d == 0 then Err … else Ok (n // d)` before the operation."
	case strings.Contains(msg, "rt.Decimal.toInt: "),
		strings.Contains(msg, "rt.Decimal.toMinor: "),
		strings.Contains(msg, "rt.Decimal.toFloat: "),
		strings.Contains(msg, "rt.Decimal.range: "):
		return "NumericOverflow",
			"A Decimal too large for an Int (64 bits) or a Float was given to Decimal.toInt, Decimal.toMinor, Money.toMinor or Decimal.toFloat, or a Decimal operation left the Decimal range: a `places` argument outside -100000 to 100000, a result whose exponent is outside that range, or a Money.allocate into more than 10000000 parts. There is no value of the result type. Compare the Decimal with the bound first, or keep it as a Decimal (store it with Codec.decimal or Codec.moneyIn)."
	case strings.Contains(msg, "rt.Int: "):
		return "NumericOverflow",
			"Int arithmetic left the 64-bit Int range (-9223372036854775808 to 9223372036854775807): `+`, `-`, `*`, `^`, unary minus, `//` of minInt by -1, `abs` of minInt, a List.range span, or a Float with no Int (NaN, Infinity or out of range) given to round, floor, ceil or trunc. There is no Int answer. Check the operands first, or use Math.wrapAdd / wrapSub / wrapMul / wrapNegate where wrap-around is intended (a hash, a seed)."
	case strings.Contains(msg, "rt.Numeric: "):
		return "NumericOverflow",
			"A number reached a typed slot whose type cannot hold it exactly: a Float with a fractional part, NaN or Infinity where an Int is expected, or a number outside the range of the slot's type. Before v0.33.0 it was truncated or wrapped silently. There is no exact value. Convert on purpose with round, floor, ceiling or truncate, or check the range first."
	case strings.Contains(msg, "rt.RecursionLimit: "):
		return "RecursionLimit",
			"A recursion used more stack than its budget (min(448 MiB, GOMEMLIMIT / 4)), where Go would otherwise stop the whole process with a stack overflow. A recursive call not in tail position (`x + sum rest`), a recursion through a callback (`List.map render children`), or a value nested too deep for ==, Json.encode or a view render keeps one stack frame per level. Make the recursion tail-recursive with an accumulator (`go (acc + x) rest`), use a List / Dict fold, or loop with Task.loop. App.withRecursionLimit raises the budget in code; SKY_RECURSION_LIMIT can only lower the depth limit."
	case strings.Contains(msg, "Codec.auto: cannot encode"):
		return "JsonEncodeFailure",
			"Codec.auto was given a value with no JSON form: a function, a Secret, a key, a crypto state or a runtime handle (Process, WebSocket, Cache, ...). Keep it out of records you save or send, or write the field's codec by hand."
	case strings.Contains(msg, "rt.JsonEnc_encode: cannot encode"):
		return "JsonEncodeFailure",
			"Json.Encode.encode was given a value JSON cannot represent: a NaN or infinite Float (`Math.nan`, `Math.inf`, `Math.sqrt` of a negative number, a Float overflow). JSON has no such number. Check the Float (`Math.isNaN`) before you encode it."
	}
	return "", ""
}

// isLoudByDesignPanic is true for a loud-by-design panic (loudPanicClass).
// Such a panic must reach the panic net (a 500 in a server, exit 1 in a CLI)
// and is never turned into an `Err` by an Ffi call boundary (runWithRecover)
// or a transaction body (Db.withTransaction rolls back, then re-raises it).
func isLoudByDesignPanic(r any) bool {
	kind, _ := loudPanicClass(fmt.Sprintf("%v", stackShallow(r)))
	return kind != ""
}

// skyErrorMessage is the message of a Sky `Error` value (its ErrorInfo's
// `message`), for a log line; any other value is printed as it is.
func skyErrorMessage(v any) string {
	ev := reflect.ValueOf(derefPointer(unwrapAny(v)))
	if ev.IsValid() && ev.Kind() == reflect.Struct {
		if fields := ev.FieldByName("Fields"); fields.IsValid() && fields.Kind() == reflect.Slice && fields.Len() == 2 {
			if info := reflectElem(fields.Index(1)); info.IsValid() && info.Kind() == reflect.Struct {
				if m := info.FieldByName("Message"); m.IsValid() && m.Kind() == reflect.String {
					return m.String()
				}
			}
		}
	}
	return fmt.Sprintf("%v", stackShallow(v))
}

// failOnValuelessContainer panics when v is an `Err` or a `Nothing`: a Sky
// Result or Maybe that holds no value. Every value conversion (AsString,
// AsInt, AsList, AsTuple2, …) calls it once its own shapes and the `Ok` /
// `Just` unwrap have not answered, so such a container never becomes a value.
// Before v0.29.2 AsString printed it (`{1 <nil> {…}}`, so a `callPure` String
// kernel that panicked made the app show text) and the list, dict, rune and
// tuple conversions answered an empty value: a silent wrong answer.
//
// The panic is CoerceFailure ("rt.Coerce: expected"), the class of a value of
// the wrong shape at a typed slot. An `Err` whose message carries a
// loud-by-design marker (loudPanicClass) keeps that class, because
// classifyPanic asks loudPanicClass first and the message is in the panic.
func failOnValuelessContainer(want string, v any) {
	if !isSkyContainer(v) || reflect.ValueOf(v).FieldByName("Tag").Int() == 0 {
		return
	}
	if ev := reflect.ValueOf(v).FieldByName("ErrValue"); ev.IsValid() {
		panic(fmt.Sprintf("rt.Coerce: expected %s, got an Err, which has no value: %s",
			want, skyErrorMessage(ev.Interface())))
	}
	panic(fmt.Sprintf("rt.Coerce: expected %s, got Nothing, which has no value", want))
}
