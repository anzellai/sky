package rt

import (
	"math/rand"
	"slices"
	"testing"
)

// #445: Array.insertAt / removeAt / append / slice in O(log n) with
// structural sharing (a relaxed radix balanced tree).

// arrCheck verifies the tree invariants of a: every leaf at the same depth,
// every size table equal to the sizes below it, no empty node, and a height
// within the bound the costs promise.
func arrCheck(t *testing.T, a any, where string) {
	t.Helper()
	tr := arrayOf(a)
	if tr == nil {
		return
	}
	if len(tr.tail) > arrWidth {
		t.Fatalf("%s: tail of %d elements", where, len(tr.tail))
	}
	var walk func(n *arrNode, h int) int
	walk = func(n *arrNode, h int) int {
		if n == nil {
			t.Fatalf("%s: nil node", where)
		}
		if len(n.kids) == 0 || len(n.kids) > arrWidth {
			t.Fatalf("%s: node with %d slots", where, len(n.kids))
		}
		if h == 0 {
			if n.sizes != nil {
				t.Fatalf("%s: leaf with a size table", where)
			}
			return len(n.kids)
		}
		if len(n.sizes) != len(n.kids) {
			t.Fatalf("%s: size table of %d for %d children", where, len(n.sizes), len(n.kids))
		}
		total := 0
		for i, k := range n.kids {
			total += walk(k.(*arrNode), h-1)
			if n.sizes[i] != total {
				t.Fatalf("%s: size table %v disagrees at %d (%d)", where, n.sizes, i, total)
			}
		}
		return total
	}
	inTree := 0
	if tr.root != nil {
		inTree = walk(tr.root, tr.height)
	}
	if inTree+len(tr.tail) != tr.cnt {
		t.Fatalf("%s: tree %d + tail %d != count %d", where, inTree, len(tr.tail), tr.cnt)
	}
	// A height bound: 32-way nodes kept within two slots of optimal by every
	// concatenation give at least 16 elements per slot on the way down, so the
	// height never exceeds log16 of the count plus the two edge levels.
	limit := 2
	for c := 1; c < tr.cnt; c *= 16 {
		limit++
	}
	if tr.height > limit {
		t.Fatalf("%s: height %d for %d elements (limit %d)", where, tr.height, tr.cnt, limit)
	}
}

// A model-based property test over every editing operation: random push /
// set / insertAt / removeAt / append / slice on an Array against a Go slice,
// with old versions kept and checked again at the end (persistence).
func TestArrayEditsAgainstAListModel(t *testing.T) {
	r := rand.New(rand.NewSource(445))
	arr := Array_empty()
	var model []int
	type snap struct {
		a any
		m []int
	}
	var snaps []snap
	fresh := func(n int) (any, []int) {
		a := Array_empty()
		m := make([]int, n)
		for i := range m {
			m[i] = r.Intn(1000)
			a = Array_push(m[i], a)
		}
		return a, m
	}
	for step := 0; step < 30000; step++ {
		switch op := r.Intn(14); {
		case op < 3:
			v := r.Intn(1000)
			arr = Array_push(v, arr)
			model = append(slices.Clone(model), v)
		case op < 6:
			i, v := r.Intn(len(model)+5)-2, r.Intn(1000)
			arr = Array_insertAt(i, v, arr)
			if i >= 0 && i <= len(model) {
				model = slices.Insert(slices.Clone(model), i, v)
			}
		case op < 8:
			i := r.Intn(len(model)+5) - 2
			arr = Array_removeAt(i, arr)
			if i >= 0 && i < len(model) {
				model = slices.Delete(slices.Clone(model), i, i+1)
			}
		case op < 9 && len(model) > 0:
			i, v := r.Intn(len(model)), r.Intn(1000)
			arr = Array_set(i, v, arr)
			model = slices.Clone(model)
			model[i] = v
		case op < 11:
			sizes := []int{0, 1, 5, 31, 32, 33, 100, 1025}
			b, bm := fresh(sizes[r.Intn(len(sizes))])
			if r.Intn(2) == 0 {
				arr = Array_append(arr, b)
				model = append(slices.Clone(model), bm...)
			} else {
				arr = Array_append(b, arr)
				model = append(bm, model...)
			}
		case op < 12 && len(model) > 2000:
			st := r.Intn(len(model)+4) - 2
			en := st + r.Intn(len(model))
			arr = Array_slice(st, en, arr)
			model = sliceModel(model, st, en)
		default:
			i := r.Intn(len(model)+4) - 2
			got := Array_get(i, arr).(SkyMaybe[any])
			if i >= 0 && i < len(model) {
				if got.Tag != 0 || got.JustValue.(int) != model[i] {
					t.Fatalf("step %d: get %d = %+v, want %d", step, i, got, model[i])
				}
			} else if got.Tag == 0 {
				t.Fatalf("step %d: get %d out of range must be Nothing", step, i)
			}
		}
		if len(model) > 20000 {
			arr = Array_slice(0, 5000, arr)
			model = model[:5000]
		}
		if step%499 == 0 {
			arrCheck(t, arr, "step")
			if !slices.Equal(arrInts(arr), model) {
				t.Fatalf("step %d: array differs from the model", step)
			}
			snaps = append(snaps, snap{arr, slices.Clone(model)})
		}
	}
	for i, s := range snaps {
		if !slices.Equal(arrInts(s.a), s.m) {
			t.Fatalf("snapshot %d changed after later updates", i)
		}
	}
}

func sliceModel(m []int, st, en int) []int {
	n := len(m)
	if st < 0 {
		st += n
	}
	if en < 0 {
		en += n
	}
	st = max(st, 0)
	en = min(en, n)
	if st >= en {
		return nil
	}
	return slices.Clone(m[st:en])
}

func TestArrayInsertRemoveEdges(t *testing.T) {
	a := Array_fromList([]any{1, 2, 3})
	if got := arrInts(Array_insertAt(0, 0, a)); !slices.Equal(got, []int{0, 1, 2, 3}) {
		t.Fatalf("insertAt 0: %v", got)
	}
	if got := arrInts(Array_insertAt(3, 4, a)); !slices.Equal(got, []int{1, 2, 3, 4}) {
		t.Fatalf("insertAt length: %v", got)
	}
	if got := arrInts(Array_insertAt(1, 9, a)); !slices.Equal(got, []int{1, 9, 2, 3}) {
		t.Fatalf("insertAt 1: %v", got)
	}
	for _, i := range []int{-1, 4, 100} {
		if got := arrInts(Array_insertAt(i, 9, a)); !slices.Equal(got, []int{1, 2, 3}) {
			t.Fatalf("insertAt %d out of range must leave the array: %v", i, got)
		}
	}
	if got := arrInts(Array_removeAt(0, a)); !slices.Equal(got, []int{2, 3}) {
		t.Fatalf("removeAt 0: %v", got)
	}
	if got := arrInts(Array_removeAt(2, a)); !slices.Equal(got, []int{1, 2}) {
		t.Fatalf("removeAt last: %v", got)
	}
	for _, i := range []int{-1, 3} {
		if got := arrInts(Array_removeAt(i, a)); !slices.Equal(got, []int{1, 2, 3}) {
			t.Fatalf("removeAt %d out of range must leave the array: %v", i, got)
		}
	}
	if got := arrInts(Array_insertAt(0, 7, Array_empty())); !slices.Equal(got, []int{7}) {
		t.Fatalf("insertAt into empty: %v", got)
	}
	if !Array_isEmpty(Array_removeAt(0, Array_fromList([]any{1}))).(bool) {
		t.Fatal("removeAt the only element must give the empty array")
	}
	if got := arrInts(a); !slices.Equal(got, []int{1, 2, 3}) {
		t.Fatalf("the original changed: %v", got)
	}
}

// A text buffer of 200,000 lines: an edit in the middle shares the tree with
// the old version (it allocates a bounded number of nodes, not a copy), and
// keeps the height of the tree within its bound after many edits.
func TestArrayMiddleEditsShareStructure(t *testing.T) {
	if !runAloneForAllocs(t) {
		return
	}
	const n = 200000
	a := Array_initialize(n, func(i any) any { return i })
	old := a
	r := rand.New(rand.NewSource(7))
	model := make([]int, n)
	for i := range model {
		model[i] = i
	}
	for k := 0; k < 2000; k++ {
		i := r.Intn(len(model) + 1)
		a = Array_insertAt(i, -k, a)
		model = slices.Insert(model, i, -k)
		if k%3 == 0 {
			j := r.Intn(len(model))
			a = Array_removeAt(j, a)
			model = slices.Delete(model, j, j+1)
		}
	}
	arrCheck(t, a, "after edits")
	if !slices.Equal(arrInts(a), model) {
		t.Fatal("edited buffer differs from the model")
	}
	if got := arrInts(old); len(got) != n || got[n/2] != n/2 {
		t.Fatal("the version before the edits changed")
	}
	// One more edit allocates nodes along a few paths only.
	allocs := testing.AllocsPerRun(20, func() { _ = Array_insertAt(n/2, 1, a) })
	if allocs > 400 {
		t.Fatalf("insertAt in the middle of %d elements made %.0f allocations; want a bounded number (a copy makes thousands)", n, allocs)
	}
	allocs = testing.AllocsPerRun(20, func() { _ = Array_slice(1000, n-1000, a) })
	if allocs > 400 {
		t.Fatalf("slice made %.0f allocations", allocs)
	}
	allocs = testing.AllocsPerRun(20, func() { _ = Array_append(a, a) })
	if allocs > 400 {
		t.Fatalf("append made %.0f allocations", allocs)
	}
}

// Repeated concatenation of small arrays (the worst case for a relaxed tree)
// keeps the height within its bound.
func TestArrayManySmallAppendsStayBalanced(t *testing.T) {
	a := Array_empty()
	var model []int
	for i := 0; i < 20000; i++ {
		piece := Array_fromList([]any{i, -i, i})
		if i%2 == 0 {
			a = Array_append(a, piece)
			model = append(model, i, -i, i)
		} else {
			a = Array_append(piece, a)
			model = append([]int{i, -i, i}, model...)
		}
	}
	arrCheck(t, a, "small appends")
	if !slices.Equal(arrInts(a), model) {
		t.Fatal("array differs from the model")
	}
}

func BenchmarkArrayInsertMiddle200k(b *testing.B) {
	a := Array_initialize(200000, func(i any) any { return i })
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		_ = Array_insertAt(100000, -1, a)
	}
}
