package rt

// array_trie.go — Sky.Core.Array: a persistent vector.
//
// REPRESENTATION. A relaxed radix balanced (RRB) tree of 32-way nodes with a
// separate tail. The last up-to-32 elements sit in `tail`; every other element
// is in the tree under `root`, whose leaves all sit at the same depth
// (`height` inner levels above them; height 0 means the root is a leaf).
// Every inner node carries a size table (`sizes[k]` = the elements under its
// first k+1 children), so a node may hold children that are not full: that
// is what lets `append`, `slice`, `insertAt` and `removeAt` cut and join
// trees in O(log n) and share everything they do not touch. An index is found
// by its radix guess (`i >> 5h`, exact for a tree built by `push`) and a short
// forward scan of the size table.
//
// Elements are stored erased (`any`). A Sky `Array a` is declared
// `type Array a = Array_OPAQUE`, the phantom opaque-handle shape (`Route`,
// `Cookie`), so emitted Go holds it as `any` (goty.rs `opaque`) and passes it
// to the erased kernels below; the value inside is a `SkyArray`, one pointer
// wide. Each kernel's result is narrowed at the call site by one O(1) step
// (doc 14 R5), never an O(n) rebuild.
//
// COSTS (n = length):
//
//	get, set:                       O(log32 n), 4 hops at 1e6
//	push:                           amortised O(1)
//	length, isEmpty:                O(1)
//	append, slice, insertAt,
//	removeAt:                       O(log n), sharing the untouched nodes
//	fromList, toList, toIndexedList,
//	map, indexedMap, foldl, foldr,
//	filter, initialize, repeat:     O(n)
//
// BALANCE. Joining two trees (concat) rebuilds only the nodes on the seam,
// level by level. At each level the seam's nodes are repacked when they use
// more than two slots over the optimum (the RRB concatenation plan of Bagwell
// and Rompf), so a node never has more than two children beyond what its
// elements need, and the height stays O(log n). A slice keeps the nodes on
// its two cut paths as they are (possibly thin) and drops a root with one
// child; a result of at most arrSmall elements is rebuilt flat.
//
// `get` and `set` outside 0 .. length-1 give Nothing / the array unchanged,
// as in Elm; so do `insertAt` outside 0 .. length and `removeAt` outside
// 0 .. length-1 (elm-community/array-extra). Every value is immutable.

import (
	"bytes"
	"encoding/gob"
	"slices"
)

const (
	arrBits  = 5
	arrWidth = 1 << arrBits
	// arrExtra is how many slots over the optimum a seam may keep before a
	// concatenation repacks it (the RRB "e").
	arrExtra = 2
	// arrSmall: a slice of at most this many elements is rebuilt as a flat
	// tree (height <= 1), so a short slice of a tall tree is not tall.
	arrSmall = arrWidth * arrWidth
)

// arrNode is a tree node. A leaf holds elements in kids and has no size
// table; an inner node holds *arrNode children in kids and their cumulative
// sizes in sizes. Nodes are never changed after they are built.
type arrNode struct {
	kids  []any
	sizes []int
}

type arrayTrie struct {
	cnt    int
	height int
	root   *arrNode // nil when every element is in the tail
	tail   []any
}

// SkyArray is the runtime value of a Sky `Array a`. The zero value is the
// empty array.
type SkyArray struct{ t *arrayTrie }

func arrayOf(v any) *arrayTrie {
	switch a := unwrapAny(v).(type) {
	case SkyArray:
		return a.t
	case *SkyArray:
		if a != nil {
			return a.t
		}
	}
	return nil
}

func (t *arrayTrie) length() int {
	if t == nil {
		return 0
	}
	return t.cnt
}

// tailOff is the index of the first element in the tail.
func (t *arrayTrie) tailOff() int { return t.cnt - len(t.tail) }

func nodeSize(n *arrNode) int {
	if n.sizes == nil {
		return len(n.kids)
	}
	return n.sizes[len(n.sizes)-1]
}

// slotFor finds the child of inner node n (height h >= 1) that holds index i,
// and the index within that child.
func slotFor(n *arrNode, h int, i int) (int, int) {
	j := i >> (arrBits * uint(h))
	if j >= len(n.sizes) {
		j = len(n.sizes) - 1
	}
	for j > 0 && n.sizes[j-1] > i {
		j--
	}
	for n.sizes[j] <= i {
		j++
	}
	if j > 0 {
		i -= n.sizes[j-1]
	}
	return j, i
}

func (t *arrayTrie) get(i int) (any, bool) {
	if t == nil || i < 0 || i >= t.cnt {
		return nil, false
	}
	off := t.tailOff()
	if i >= off {
		return t.tail[i-off], true
	}
	n := t.root
	for h := t.height; h > 0; h-- {
		var j int
		j, i = slotFor(n, h, i)
		n = n.kids[j].(*arrNode)
	}
	return n.kids[i], true
}

// innerOf builds an inner node over children (all of one height).
func innerOf(kids []any) *arrNode {
	sizes := make([]int, len(kids))
	total := 0
	for k, c := range kids {
		total += nodeSize(c.(*arrNode))
		sizes[k] = total
	}
	return &arrNode{kids: kids, sizes: sizes}
}

// newPath wraps a node of height 0 in h single-child inner nodes.
func newPath(h int, n *arrNode) *arrNode {
	StackGuard()
	if h == 0 {
		return n
	}
	return innerOf([]any{newPath(h-1, n)})
}

// pushLeaf appends leaf at the right edge of n (height h >= 1), copying the
// right-most path. It returns nil when n has no room left.
func pushLeaf(n *arrNode, h int, leaf *arrNode) *arrNode {
	StackGuard()
	last := len(n.kids) - 1
	if h > 1 {
		if sub := pushLeaf(n.kids[last].(*arrNode), h-1, leaf); sub != nil {
			kids := append(n.kids[:last:last], sub)
			sizes := append(n.sizes[:last:last], n.sizes[last]+len(leaf.kids))
			return &arrNode{kids: kids, sizes: sizes}
		}
	}
	if len(n.kids) >= arrWidth {
		return nil
	}
	kids := append(n.kids[:len(n.kids):len(n.kids)], newPath(h-1, leaf))
	sizes := append(n.sizes[:len(n.sizes):len(n.sizes)], n.sizes[last]+len(leaf.kids))
	return &arrNode{kids: kids, sizes: sizes}
}

// withLeaf returns the tree (root, height) with leaf appended at its end.
func withLeaf(root *arrNode, height int, leaf *arrNode) (*arrNode, int) {
	if root == nil {
		return leaf, 0
	}
	if height > 0 {
		if r := pushLeaf(root, height, leaf); r != nil {
			return r, height
		}
	}
	return innerOf([]any{root, newPath(height, leaf)}), height + 1
}

func (t *arrayTrie) push(x any) *arrayTrie {
	if t == nil || t.cnt == 0 {
		return &arrayTrie{cnt: 1, tail: []any{x}}
	}
	if len(t.tail) < arrWidth {
		tail := make([]any, len(t.tail)+1, arrWidth)
		copy(tail, t.tail)
		tail[len(t.tail)] = x
		return &arrayTrie{cnt: t.cnt + 1, height: t.height, root: t.root, tail: tail}
	}
	root, height := withLeaf(t.root, t.height, &arrNode{kids: t.tail})
	return &arrayTrie{cnt: t.cnt + 1, height: height, root: root, tail: []any{x}}
}

func doAssoc(n *arrNode, h int, i int, x any) *arrNode {
	StackGuard()
	kids := make([]any, len(n.kids))
	copy(kids, n.kids)
	if h == 0 {
		kids[i] = x
		return &arrNode{kids: kids}
	}
	j, sub := slotFor(n, h, i)
	kids[j] = doAssoc(n.kids[j].(*arrNode), h-1, sub, x)
	return &arrNode{kids: kids, sizes: n.sizes}
}

func (t *arrayTrie) set(i int, x any) *arrayTrie {
	if t == nil || i < 0 || i >= t.cnt {
		return t
	}
	off := t.tailOff()
	if i >= off {
		tail := make([]any, len(t.tail), arrWidth)
		copy(tail, t.tail)
		tail[i-off] = x
		return &arrayTrie{cnt: t.cnt, height: t.height, root: t.root, tail: tail}
	}
	return &arrayTrie{cnt: t.cnt, height: t.height, root: doAssoc(t.root, t.height, i, x), tail: t.tail}
}

// each calls f on every element in order; it stops early when f says false.
func (t *arrayTrie) each(f func(i int, x any) bool) {
	StackGuard()
	if t == nil {
		return
	}
	i := 0
	var walk func(n *arrNode, h int) bool
	walk = func(n *arrNode, h int) bool {
		StackGuard()
		if h == 0 {
			for _, x := range n.kids {
				if !f(i, x) {
					return false
				}
				i++
			}
			return true
		}
		for _, k := range n.kids {
			if !walk(k.(*arrNode), h-1) {
				return false
			}
		}
		return true
	}
	if t.root != nil && !walk(t.root, t.height) {
		return
	}
	for _, x := range t.tail {
		if !f(i, x) {
			return
		}
		i++
	}
}

func arrayFromSlice[T any](xs []T) *arrayTrie {
	var t *arrayTrie
	for _, x := range xs {
		t = t.push(x)
	}
	return t
}

func (t *arrayTrie) toSlice() []any {
	StackGuard()
	out := make([]any, 0, t.length())
	t.each(func(_ int, x any) bool { out = append(out, x); return true })
	return out
}

// ── cutting and joining (the RRB part) ──

// tree is an array as one tree, tail included: (root, height, count). A nil
// root is the empty tree.
type arrTree struct {
	root   *arrNode
	height int
	cnt    int
}

// asTree moves the tail of t into its tree. O(log n).
func (t *arrayTrie) asTree() arrTree {
	if t == nil || t.cnt == 0 {
		return arrTree{}
	}
	root, height := t.root, t.height
	if len(t.tail) > 0 {
		root, height = withLeaf(root, height, &arrNode{kids: t.tail})
	}
	return arrTree{root: root, height: height, cnt: t.cnt}
}

// fromTree makes an array of a tree. The right-most leaf becomes the tail
// when it is the whole tree; otherwise the tail starts empty.
func fromTree(tr arrTree) *arrayTrie {
	if tr.root == nil || tr.cnt == 0 {
		return nil
	}
	for tr.height > 0 && len(tr.root.kids) == 1 {
		tr.root = tr.root.kids[0].(*arrNode)
		tr.height--
	}
	if tr.height == 0 {
		return &arrayTrie{cnt: tr.cnt, tail: tr.root.kids}
	}
	return &arrayTrie{cnt: tr.cnt, height: tr.height, root: tr.root}
}

// leafRange copies elements [from, to) of a leaf, sharing the backing array
// (a node is never changed, and the full slice expression stops an append
// from writing past it).
func leafRange(n *arrNode, from, to int) *arrNode {
	return &arrNode{kids: n.kids[from:to:to]}
}

// takeNode keeps the first k elements of n (height h), 0 < k <= size(n).
func takeNode(n *arrNode, h int, k int) *arrNode {
	StackGuard()
	if h == 0 {
		return leafRange(n, 0, k)
	}
	j, sub := slotFor(n, h, k-1)
	child := takeNode(n.kids[j].(*arrNode), h-1, sub+1)
	kids := make([]any, j+1)
	copy(kids, n.kids[:j])
	kids[j] = child
	sizes := make([]int, j+1)
	copy(sizes, n.sizes[:j])
	sizes[j] = k
	return &arrNode{kids: kids, sizes: sizes}
}

// dropNode removes the first k elements of n (height h), 0 <= k < size(n).
func dropNode(n *arrNode, h int, k int) *arrNode {
	StackGuard()
	if k == 0 {
		return n
	}
	if h == 0 {
		return leafRange(n, k, len(n.kids))
	}
	j, sub := slotFor(n, h, k)
	child := dropNode(n.kids[j].(*arrNode), h-1, sub)
	kids := make([]any, len(n.kids)-j)
	kids[0] = child
	copy(kids[1:], n.kids[j+1:])
	sizes := make([]int, len(kids))
	for x := range sizes {
		sizes[x] = n.sizes[j+x] - k
	}
	return &arrNode{kids: kids, sizes: sizes}
}

// sliceTree keeps elements [from, to) of tr, 0 <= from < to <= cnt.
func sliceTree(tr arrTree, from, to int) arrTree {
	root := tr.root
	if to < tr.cnt {
		root = takeNode(root, tr.height, to)
	}
	root = dropNode(root, tr.height, from)
	out := arrTree{root: root, height: tr.height, cnt: to - from}
	for out.height > 0 && len(out.root.kids) == 1 {
		out.root = out.root.kids[0].(*arrNode)
		out.height--
	}
	if out.height > 1 && out.cnt <= arrSmall {
		flat := fromTree(out).asTree()
		xs := (&arrayTrie{cnt: flat.cnt, height: flat.height, root: flat.root}).toSlice()
		out = arrayFromSlice(xs).asTree()
	}
	return out
}

// concatTrees joins two trees: the elements of a, then those of b.
func concatTrees(a, b arrTree) arrTree {
	if a.root == nil {
		return b
	}
	if b.root == nil {
		return a
	}
	nodes, h := concatNodes(a.root, a.height, b.root, b.height)
	out := arrTree{cnt: a.cnt + b.cnt}
	if len(nodes) == 1 {
		out.root, out.height = nodes[0].(*arrNode), h
	} else {
		out.root, out.height = innerOf(nodes), h+1
	}
	for out.height > 0 && len(out.root.kids) == 1 {
		out.root = out.root.kids[0].(*arrNode)
		out.height--
	}
	return out
}

// concatNodes joins l (height hl) and r (height hr) along their seam. It
// returns one or two nodes of height max(hl, hr), in order.
func concatNodes(l *arrNode, hl int, r *arrNode, hr int) ([]any, int) {
	StackGuard()
	switch {
	case hl > hr:
		last := len(l.kids) - 1
		mid, _ := concatNodes(l.kids[last].(*arrNode), hl-1, r, hr)
		return rebalance(l.kids[:last], mid, nil, hl), hl
	case hl < hr:
		mid, _ := concatNodes(l, hl, r.kids[0].(*arrNode), hr-1)
		return rebalance(nil, mid, r.kids[1:], hr), hr
	case hl == 0:
		if len(l.kids)+len(r.kids) <= arrWidth {
			kids := make([]any, 0, len(l.kids)+len(r.kids))
			kids = append(append(kids, l.kids...), r.kids...)
			return []any{&arrNode{kids: kids}}, 0
		}
		return []any{l, r}, 0
	default:
		last := len(l.kids) - 1
		mid, _ := concatNodes(l.kids[last].(*arrNode), hl-1, r.kids[0].(*arrNode), hr-1)
		return rebalance(l.kids[:last], mid, r.kids[1:], hl), hl
	}
}

// rebalance makes one or two nodes of height h from the children left ++ mid
// ++ right (each of height h-1). When those children use more than arrExtra
// slots over the optimum, they are repacked first (concatPlan).
func rebalance(left, mid, right []any, h int) []any {
	all := make([]any, 0, len(left)+len(mid)+len(right))
	all = append(append(append(all, left...), mid...), right...)
	all = repack(all, h-1)
	if len(all) <= arrWidth {
		return []any{innerOf(all)}
	}
	return []any{innerOf(all[:arrWidth:arrWidth]), innerOf(all[arrWidth:])}
}

// repack returns nodes (of height ch) holding the same slots in the same
// order, with no more than arrExtra nodes over the optimum. Nodes that the
// plan leaves alone are shared, not copied.
func repack(nodes []any, ch int) []any {
	slots := make([]int, len(nodes))
	total := 0
	for k, n := range nodes {
		slots[k] = len(n.(*arrNode).kids)
		total += slots[k]
	}
	opt := (total + arrWidth - 1) / arrWidth
	plan := slices.Clone(slots)
	for len(plan) > opt+arrExtra {
		i := 0
		for i < len(plan) && plan[i] >= arrWidth-arrExtra/2 {
			i++
		}
		if i >= len(plan)-1 {
			break
		}
		// Spread node i's slots over the nodes after it, then drop it.
		rem := plan[i]
		for rem > 0 && i+1 < len(plan) {
			take := min(rem+plan[i+1], arrWidth)
			plan[i] = take
			rem = rem + plan[i+1] - take
			i++
		}
		if rem > 0 {
			// No room left after i (cannot happen over the optimum, kept
			// for safety): keep the remainder in place.
			plan[i] = rem
			break
		}
		plan = append(plan[:i], plan[i+1:]...)
	}
	if len(plan) == len(slots) {
		return nodes
	}
	// Execute the plan: stream the slots of the old nodes into new ones of
	// the planned sizes, reusing an old node that lines up exactly.
	out := make([]any, 0, len(plan))
	src, off := 0, 0
	for _, want := range plan {
		n := nodes[src].(*arrNode)
		if off == 0 && len(n.kids) == want {
			out = append(out, n)
			src++
			continue
		}
		kids := make([]any, 0, want)
		for len(kids) < want {
			n = nodes[src].(*arrNode)
			take := min(want-len(kids), len(n.kids)-off)
			kids = append(kids, n.kids[off:off+take]...)
			off += take
			if off == len(n.kids) {
				src, off = src+1, 0
			}
		}
		if ch == 0 {
			out = append(out, &arrNode{kids: kids})
		} else {
			out = append(out, innerOf(kids))
		}
	}
	return out
}

func (t *arrayTrie) appendArr(b *arrayTrie) *arrayTrie {
	if b.length() == 0 {
		return t
	}
	if t.length() == 0 {
		return b
	}
	// A short right side: push its elements (amortised O(1) each).
	if b.cnt <= arrWidth {
		out := t
		b.each(func(_ int, x any) bool { out = out.push(x); return true })
		return out
	}
	return fromTree(concatTrees(t.asTree(), b.asTree()))
}

func (t *arrayTrie) slice(from, to int) *arrayTrie {
	if from >= to || t.length() == 0 {
		return nil
	}
	if from == 0 && to == t.cnt {
		return t
	}
	off := t.tailOff()
	if from >= off {
		// Inside the tail.
		return &arrayTrie{cnt: to - from, tail: t.tail[from-off : to-off : to-off]}
	}
	return fromTree(sliceTree(t.asTree(), from, to))
}

func (t *arrayTrie) insertAt(i int, x any) *arrayTrie {
	n := t.length()
	if i < 0 || i > n {
		return t
	}
	if i == n {
		return t.push(x)
	}
	one := (*arrayTrie)(nil).push(x)
	if i == 0 {
		return one.appendArr(t)
	}
	return t.slice(0, i).push(x).appendArr(t.slice(i, n))
}

func (t *arrayTrie) removeAt(i int) *arrayTrie {
	n := t.length()
	if i < 0 || i >= n {
		return t
	}
	return t.slice(0, i).appendArr(t.slice(i+1, n))
}

// ── erased kernels (`Ffi.kernel "Array_<name>"`) ──

func Array_empty() any { return SkyArray{} }

func Array_initialize(n any, f any) any {
	var t *arrayTrie
	for i := 0; i < AsInt(n); i++ {
		t = t.push(SkyCall(f, i))
	}
	return SkyArray{t: t}
}

func Array_repeat(n any, x any) any {
	var t *arrayTrie
	for i := 0; i < AsInt(n); i++ {
		t = t.push(x)
	}
	return SkyArray{t: t}
}

func Array_fromList(list any) any { return SkyArray{t: arrayFromSlice(AsList(list))} }

func Array_isEmpty(a any) any { return arrayOf(a).length() == 0 }

func Array_length(a any) any { return arrayOf(a).length() }

func Array_get(i any, a any) any {
	x, ok := arrayOf(a).get(AsInt(i))
	if !ok {
		return Nothing[any]()
	}
	return Just[any](x)
}

func Array_set(i any, x any, a any) any { return SkyArray{t: arrayOf(a).set(AsInt(i), x)} }

func Array_push(x any, a any) any { return SkyArray{t: arrayOf(a).push(x)} }

func Array_toList(a any) any { return arrayOf(a).toSlice() }

func Array_toIndexedList(a any) any {
	StackGuard()
	t := arrayOf(a)
	out := make([]any, 0, t.length())
	t.each(func(i int, x any) bool { out = append(out, SkyTuple2{V0: i, V1: x}); return true })
	return out
}

func Array_map(f any, a any) any {
	StackGuard()
	var out *arrayTrie
	arrayOf(a).each(func(_ int, x any) bool { out = out.push(SkyCall(f, x)); return true })
	return SkyArray{t: out}
}

func Array_indexedMap(f any, a any) any {
	StackGuard()
	var out *arrayTrie
	arrayOf(a).each(func(i int, x any) bool { out = out.push(SkyCall(f, i, x)); return true })
	return SkyArray{t: out}
}

func Array_foldl(f any, acc any, a any) any {
	StackGuard()
	arrayOf(a).each(func(_ int, x any) bool { acc = SkyCall(f, x, acc); return true })
	return acc
}

func Array_foldr(f any, acc any, a any) any {
	xs := arrayOf(a).toSlice()
	for i := len(xs) - 1; i >= 0; i-- {
		acc = SkyCall(f, xs[i], acc)
	}
	return acc
}

func Array_filter(f any, a any) any {
	StackGuard()
	var out *arrayTrie
	arrayOf(a).each(func(_ int, x any) bool {
		if AsBool(SkyCall(f, x)) {
			out = out.push(x)
		}
		return true
	})
	return SkyArray{t: out}
}

func Array_append(a any, b any) any {
	StackGuard()
	return SkyArray{t: arrayOf(a).appendArr(arrayOf(b))}
}

// Array_slice is Elm's Array.slice: a negative index counts from the end,
// the range is clamped, and start >= end is empty.
func Array_slice(start any, end any, a any) any {
	t := arrayOf(a)
	n := t.length()
	st, en := AsInt(start), AsInt(end)
	if st < 0 {
		st += n
	}
	if en < 0 {
		en += n
	}
	if st < 0 {
		st = 0
	}
	if en > n {
		en = n
	}
	return SkyArray{t: t.slice(st, en)}
}

// Array_insertAt puts x at index i, moving the elements from i on one place
// up; i outside 0 .. length leaves the array unchanged.
func Array_insertAt(i any, x any, a any) any {
	StackGuard()
	return SkyArray{t: arrayOf(a).insertAt(AsInt(i), x)}
}

// Array_removeAt drops the element at index i; i outside 0 .. length-1
// leaves the array unchanged.
func Array_removeAt(i any, a any) any {
	StackGuard()
	return SkyArray{t: arrayOf(a).removeAt(AsInt(i))}
}

// ── equality, printing and the session wire ──

// arraysEqual compares two arrays element by element with deepEq.
func arraysEqual(a, b *arrayTrie) bool {
	StackGuard()
	if a.length() != b.length() {
		return false
	}
	eq := true
	a.each(func(i int, x any) bool {
		y, _ := b.get(i)
		eq = deepEq(x, y)
		return eq
	})
	return eq
}

// GobEncode / GobDecode keep an Array inside a Sky.Live model or a Tui
// snapshot: the elements as a gob []any.
func (a SkyArray) GobEncode() ([]byte, error) {
	var buf bytes.Buffer
	xs := a.t.toSlice()
	if err := gob.NewEncoder(&buf).Encode(stackShallow(&xs)); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

func (a *SkyArray) GobDecode(b []byte) error {
	var xs []any
	if err := gob.NewDecoder(bytes.NewReader(b)).Decode(&xs); err != nil {
		return err
	}
	a.t = arrayFromSlice(xs)
	return nil
}

// A model held as `any` (a Sky.Live session, a Tui snapshot) carries an
// Array as an interface value, which gob encodes by registered name.
func init() { gob.Register(SkyArray{}) }
