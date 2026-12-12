package rt

import (
	"reflect"
	"testing"
)

// The typed Task twins the lowerer routes `Task.map` / `Task.sequence` to
// (#230, doc 14 R5, lever §5.3) run exactly what the erased kernels run: the
// same result, the same effects in the same order, the same short circuit on
// the first error, and the same result when the Task is run again.

// effect returns a lazy Task that records `tag` in *log each time it runs and
// then succeeds with v, or fails with v when fail is set.
func effect(log *[]string, tag string, v any, fail bool) SkyTask[any, int] {
	inner := Task_lazy(func() any {
		*log = append(*log, tag)
		return v
	})
	if fail {
		inner = AnyTaskAndThen(func(x any) any { return AnyTaskFail(x) }, inner)
	}
	return TaskCoerceT[any, int](inner)
}

func runBoth(t *testing.T, what string, typed, erased func() any) {
	t.Helper()
	for run := 0; run < 2; run++ {
		got, want := AnyTaskRun(typed()), AnyTaskRun(erased())
		g, w := ResultCoerce[any, any](got), ResultCoerce[any, any](want)
		if g.Tag != w.Tag || !reflect.DeepEqual(g.ErrValue, w.ErrValue) {
			t.Fatalf("%s run %d: tag/err %v/%v vs %v/%v", what, run, g.Tag, g.ErrValue, w.Tag, w.ErrValue)
		}
		if g.Tag == 0 && !reflect.DeepEqual(listOrValue(g.OkValue), listOrValue(w.OkValue)) {
			t.Fatalf("%s run %d: ok %#v vs %#v", what, run, g.OkValue, w.OkValue)
		}
	}
}

// listOrValue reads a typed or erased list as []any, else the value.
func listOrValue(v any) any {
	if rv := reflect.ValueOf(v); rv.IsValid() && rv.Kind() == reflect.Slice {
		return AsList(v)
	}
	return v
}

func TestTaskMapTwinMatchesErased(t *testing.T) {
	for _, fail := range []bool{false, true} {
		var lt, le []string
		typed := func() any {
			return Task_mapT[any, int, string](func(n int) string {
				lt = append(lt, "f")
				return String_fromIntT(n * 2)
			}, effect(&lt, "src", 21, fail))
		}
		erased := func() any {
			return Task_map(func(n any) any {
				le = append(le, "f")
				return String_fromIntT(AsInt(n) * 2)
			}, effect(&le, "src", 21, fail))
		}
		runBoth(t, "map", typed, erased)
		if !reflect.DeepEqual(lt, le) {
			t.Fatalf("map fail=%v effects %v vs %v", fail, lt, le)
		}
	}
}

func TestTaskSequenceTwinMatchesErased(t *testing.T) {
	for _, failAt := range []int{-1, 0, 1, 2} {
		for _, n := range []int{0, 1, 3} {
			if failAt >= n {
				continue
			}
			var lt, le []string
			build := func(log *[]string) []SkyTask[any, int] {
				ts := make([]SkyTask[any, int], n)
				for i := range ts {
					ts[i] = effect(log, String_fromIntT(i), i*10, i == failAt)
				}
				return ts
			}
			typed := func() any { return Task_sequenceT[any, int](build(&lt)) }
			erased := func() any { return Task_sequence(build(&le)) }
			runBoth(t, "sequence", typed, erased)
			if !reflect.DeepEqual(lt, le) {
				t.Fatalf("sequence n=%d failAt=%d effects %v vs %v", n, failAt, lt, le)
			}
		}
	}
}

// A long chain of typed maps runs at a constant Go stack, as the erased one
// does: each map is a node the interpreter folds.
func TestTaskMapTwinChainIsStackSafe(t *testing.T) {
	var task SkyTask[any, int] = TaskCoerceT[any, int](AnyTaskSucceed(0))
	for i := 0; i < 200000; i++ {
		task = Task_mapT[any, int, int](func(n int) int { return n + 1 }, task)
	}
	r := ResultCoerce[any, any](AnyTaskRun(task))
	if r.Tag != 0 || AsInt(r.OkValue) != 200000 {
		t.Fatalf("chain: %v %v", r.Tag, r.OkValue)
	}
}
