package rt

import "time"

// hashAny is the tests' structural hash. It gives the walk a budget far
// above any test value, and panics (which fails the test) when the walk is
// still cut short, because a digest cut short by the budget is a prefix:
// two such digests of equal values can differ. With the 1 ms production
// budget, a slow CI runner made two equal values hash differently.
func hashAny(v any) uint64 {
	value, complete := hashAnyResult(v, time.Now().Add(30*time.Second))
	if !complete {
		panic("hashAny: the walk did not complete (depth limit or 30 s budget), so its digest proves nothing")
	}
	return value
}
