package rt

// v0.33.0: Sky `==` on a Secret compares the bytes in constant time, at run
// time, whatever shape holds the secret. [E2018] refuses the common shapes at
// compile time, but an unannotated generic wrapper (`same a b = a == b` used
// through `List.map2`) reaches the runtime with a Secret the checker never
// saw. These tests prove every runtime equality entry point takes the
// constant-time branch (the hook counts it) and gives the right answer.

import (
	"testing"
)

type eqSecretRecord struct {
	Name string
	Key  any
}

type eqSecretCreds struct{ V0 any }

func (eqSecretCreds) SkyVariantTag() int     { return 0 }
func (eqSecretCreds) SkyVariantName() string { return "Creds" }

// secretEqSince reports how many constant-time secret comparisons ran since
// the returned mark. The tests here do not run in parallel.
type secretEqMark struct{ start uint64 }

func countSecretEq(t *testing.T) *secretEqMark {
	t.Helper()
	return &secretEqMark{start: secretEqCount.Load()}
}

func (m *secretEqMark) ran() uint64 { return secretEqCount.Load() - m.start }

func (m *secretEqMark) reset() { m.start = secretEqCount.Load() }

func TestSecretEqualityIsConstantTimeAtEveryEntryPoint(t *testing.T) {
	a := Secret_fromString("correct horse battery staple")
	same := Secret_fromString("correct horse battery staple")
	diff := Secret_fromString("correct horse battery stablE")
	short := Secret_fromString("short")

	wrap := map[string]func(any) any{
		"bare":   func(s any) any { return s },
		"record": func(s any) any { return eqSecretRecord{Name: "n", Key: s} },
		"list":   func(s any) any { return []any{1, s} },
		"maybe":  func(s any) any { return Just[any](s) },
		"result": func(s any) any { return Ok[any, any](s) },
		"custom": func(s any) any { return eqSecretCreds{V0: s} },
		"adt":    func(s any) any { return SkyADT{Tag: 0, SkyName: "Creds", Fields: []any{s}} },
		"tuple":  func(s any) any { return SkyTuple2{V0: "k", V1: s} },
		"array":  func(s any) any { return Array_fromList([]any{s}) },
	}
	for name, w := range wrap {
		for _, tc := range []struct {
			label string
			other any
			want  bool
		}{
			{"equal", same, true},
			{"same length, different bytes", diff, false},
			{"different length", short, false},
		} {
			n := countSecretEq(t)
			if got := Eq(w(a), w(tc.other)); got != tc.want {
				t.Errorf("%s/%s: Eq = %v, want %v", name, tc.label, got, tc.want)
			}
			if got := NotEq(w(a), w(tc.other)); got != !tc.want {
				t.Errorf("%s/%s: NotEq = %v, want %v", name, tc.label, got, !tc.want)
			}
			if n.ran() != 2 {
				t.Errorf("%s/%s: constant-time branch ran %d times, want 2", name, tc.label, n.ran())
			}
		}
	}
}

func TestSecretEqualityInListMemberAndCompareAndSwap(t *testing.T) {
	a := Secret_fromString("token-a")
	b := Secret_fromString("token-b")

	n := countSecretEq(t)
	if List_member(a, []any{b, a}) != true {
		t.Error("List.member did not find an equal Secret")
	}
	if List_member(a, []any{b}) != false {
		t.Error("List.member found a different Secret")
	}
	if !List_memberT[any](a, []any{b, a}) {
		t.Error("typed List.member did not find an equal Secret")
	}
	if n.ran() == 0 {
		t.Error("List.member did not take the constant-time branch")
	}

	n.reset()
	ref := syncOk(t, Sync_newRef(a))
	if swapped := syncOk(t, Sync_compareAndSwap(b, b, ref)); swapped != false {
		t.Error("compareAndSwap swapped on a different Secret")
	}
	if swapped := syncOk(t, Sync_compareAndSwap(a, b, ref)); swapped != true {
		t.Error("compareAndSwap did not swap on an equal Secret")
	}
	if n.ran() != 2 {
		t.Errorf("compareAndSwap: constant-time branch ran %d times, want 2", n.ran())
	}
}

func TestSecretKeyEqualityIsConstantTime(t *testing.T) {
	n := countSecretEq(t)
	pairs := []struct {
		name    string
		x, y, z any
	}{
		{"Sign.SecretKey", SignSecretKey{k: "aaaa"}, SignSecretKey{k: "aaaa"}, SignSecretKey{k: "aaab"}},
		{"Kx.SecretKey", KxSecretKey{k: "aaaa"}, KxSecretKey{k: "aaaa"}, KxSecretKey{k: "aaab"}},
		{"Kx hybrid secret key", KxHybridSecretKey{k: "aaaa"}, KxHybridSecretKey{k: "aaaa"}, KxHybridSecretKey{k: "aaab"}},
	}
	for _, p := range pairs {
		if Eq(p.x, p.y) != true {
			t.Errorf("%s: equal keys compared unequal", p.name)
		}
		if Eq(p.x, p.z) != false {
			t.Errorf("%s: different keys compared equal", p.name)
		}
	}
	if n.ran() != uint64(2*len(pairs)) {
		t.Errorf("constant-time branch ran %d times, want %d", n.ran(), 2*len(pairs))
	}
	// A secret never equals a value of another type.
	if Eq(Secret_fromString("x"), "x") != false || Eq("x", Secret_fromString("x")) != false {
		t.Error("a Secret compared equal to a String")
	}
}
