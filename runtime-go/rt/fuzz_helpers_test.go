package rt

// fuzz_helpers_test.go — shared helpers for the untrusted-input decoder fuzz
// targets (v0.33.0 P15a1, fuzz_*_test.go).
//
// Every target feeds bytes an attacker controls (a request body, a cookie, an
// uploaded file, a frame, a token) to one decoder and asserts the decoder
// ANSWERS: an Ok, an Err, or a refusal. A panic of any class is a failure: a
// decoder of untrusted input must never let the input choose to end a
// request with a panic, classified or not. A target may add a property that
// the answer must hold (a round trip, a refusal of a known-bad shape).
//
// CI: `go test ./rt/...` runs every target's seeds (f.Add plus
// testdata/fuzz/<Target>/) on every commit; the release runs each target for
// 60 s (gate-fuzz-1..3, scripts/ci/fuzz-targets.sh) and the nightly for
// 10 min. A crash the fuzzer finds is written to testdata/fuzz/<Target>/ and
// committed with its fix, so it is a seed from then on.

import (
	"fmt"
	"runtime"
	"runtime/debug"
	"testing"
	"time"
)

// fuzzMaxInput bounds an input so one execution stays cheap: the decoders'
// own size limits are tested by their unit tests, and a fuzz input past this
// adds time, not coverage.
const fuzzMaxInput = 1 << 16

// fuzzExecLimit bounds one decode. A decoder that runs past it on a small
// input is a denial of service, and fails the target with every goroutine's
// stack, so the loop it is stuck in is named.
const fuzzExecLimit = 10 * time.Second

// fuzzAnswer runs decode and fails the target when it panics or runs past
// fuzzExecLimit. The panic value, its class and the stack are in the
// failure, and Go writes the input to testdata/fuzz/<Target>/ so it
// reproduces.
func fuzzAnswer(t *testing.T, label string, decode func()) {
	t.Helper()
	type outcome struct {
		panicked bool
		value    any
		stack    []byte
	}
	done := make(chan outcome, 1)
	go func() {
		defer func() {
			if r := recover(); r != nil {
				done <- outcome{true, r, debug.Stack()}
				return
			}
			done <- outcome{}
		}()
		decode()
	}()
	select {
	case o := <-done:
		if o.panicked {
			msg := fmt.Sprint(o.value)
			kind, _ := classifyPanic(msg)
			t.Fatalf("%s panicked on untrusted input (class %s): %s\n%s", label, kind, msg, o.stack)
		}
	case <-time.After(fuzzExecLimit):
		buf := make([]byte, 1<<20)
		n := runtime.Stack(buf, true)
		t.Fatalf("%s ran past %s on untrusted input (a hang)\n%s", label, fuzzExecLimit, buf[:n])
	}
}

// fuzzResultTag returns 0 for an Ok, 1 for an Err and -1 for any other value.
// A decoder that returns something else where it promised a Result fails the
// target through its caller.
func fuzzResultTag(v any) int { return ResultTag(v) }

// fuzzMustBeResult fails when v is not a Sky Result.
func fuzzMustBeResult(t *testing.T, label string, v any) int {
	t.Helper()
	tag := fuzzResultTag(v)
	if tag != 0 && tag != 1 {
		t.Fatalf("%s returned %T, not a Result", label, v)
	}
	return tag
}
