package rt

// A variadic kernel taken as a value (v0.33.0). `Http.request` is the kernel
// `Http_request(firstArg any, rest ...any) any`: its Sky arity is its one
// fixed parameter. Used first-class (`Task.andThen Http.request`), SkyCall
// curried it for a second argument and handed the Task interpreter a
// func(any) any, which forceLeaf refused ("expected a Task, got a function
// ... that is not a zero-argument thunk"), ending the program.

import "testing"

func variadicKernelForTest(first any, rest ...any) any {
	return Ok[any, any]([]any{first, len(rest)})
}

func twoFixedVariadicForTest(a, b any, rest ...any) any {
	return []any{a, b, len(rest)}
}

func TestSkyCallAppliesAVariadicKernelAtItsFixedArity(t *testing.T) {
	got := SkyCall(variadicKernelForTest, "req")
	r, ok := got.(SkyResult[any, any])
	if !ok {
		t.Fatalf("SkyCall(variadic, 1 arg) = %T, want the kernel's Result (it was curried)", got)
	}
	if xs := r.OkValue.([]any); xs[0] != "req" || xs[1] != 0 {
		t.Fatalf("SkyCall(variadic, 1 arg) = %v", xs)
	}
	if _, ok := skyCallOne(variadicKernelForTest, "req").(SkyResult[any, any]); !ok {
		t.Fatalf("skyCallOne(variadic, 1 arg) did not call the kernel")
	}
	// Two fixed parameters: one argument curries, the second calls.
	part := SkyCall(twoFixedVariadicForTest, "a")
	if xs, ok := SkyCall(part, "b").([]any); !ok || xs[0] != "a" || xs[1] != "b" || xs[2] != 0 {
		t.Fatalf("two fixed parameters: %v", SkyCall(part, "b"))
	}
	if xs, ok := SkyCall(twoFixedVariadicForTest, "a", "b").([]any); !ok || xs[1] != "b" {
		t.Fatalf("two fixed parameters at once: %v", xs)
	}
}

// The shape the failing program had: a bind whose continuation is the
// variadic kernel itself.
func TestTaskAndThenAVariadicKernelValueRuns(t *testing.T) {
	task := AnyTaskAndThen(any(variadicKernelForTestTask), AnyTaskSucceed("req"))
	res := AnyTaskRun(task).(SkyResult[any, any])
	if res.Tag != 0 || res.OkValue != "ran req" {
		t.Fatalf("Task.andThen <variadic kernel> = %#v", res)
	}
}

func variadicKernelForTestTask(first any, rest ...any) any {
	return AnyTaskSucceed("ran " + first.(string))
}
