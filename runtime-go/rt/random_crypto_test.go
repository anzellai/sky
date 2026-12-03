//go:build !js

package rt

// Sky.Core.Random draws from crypto/rand through the randomSource seam.
// Each test swaps the seam for a reader the test controls: a value that does
// not follow from the injected bytes means a kernel is drawing from somewhere
// else (math/rand), and a failing reader must surface as an Err, never a
// silent fallback.

import (
	"bytes"
	"errors"
	"testing"
)

type p3FailingReader struct{}

func (p3FailingReader) Read([]byte) (int, error) { return 0, errors.New("entropy unavailable") }

func withRandomSource(t *testing.T, r interface{ Read([]byte) (int, error) }) {
	t.Helper()
	old := randomSource
	randomSource = r
	t.Cleanup(func() { randomSource = old })
}

func runRandomTask(t *testing.T, task any) SkyResult[any, any] {
	t.Helper()
	thunk, ok := task.(func() any)
	if !ok {
		t.Fatalf("want a task thunk, got %T", task)
	}
	return thunk().(SkyResult[any, any])
}

// le64 is the little-endian encoding randomUint64 reads.
func le64(v uint64) []byte {
	b := make([]byte, 8)
	for i := range b {
		b[i] = byte(v >> (8 * i))
	}
	return b
}

func TestRandomKernelsDrawFromTheInjectedSource(t *testing.T) {
	// 7 mod 10 = 7 → Random.int 0 9 must answer 7.
	withRandomSource(t, bytes.NewReader(le64(7)))
	if r := runRandomTask(t, Random_int(0, 9)); r.Tag != 0 || r.OkValue != 7 {
		t.Fatalf("Random.int did not draw from the injected source: %+v", r)
	}
	withRandomSource(t, bytes.NewReader(le64(2)))
	if r := runRandomTask(t, Random_choice([]any{"a", "b", "c"})); r.Tag != 0 || r.OkValue != "c" {
		t.Fatalf("Random.choice did not draw from the injected source: %+v", r)
	}
	// 0 → Float 0.0 → lo.
	withRandomSource(t, bytes.NewReader(le64(0)))
	if r := runRandomTask(t, Random_float(5.0, 6.0)); r.Tag != 0 || r.OkValue != 5.0 {
		t.Fatalf("Random.float did not draw from the injected source: %+v", r)
	}
	withRandomSource(t, bytes.NewReader(le64(1)))
	if r := Random_intT(10, 11).RunAny(); r.Tag != 0 || r.OkValue != 11 {
		t.Fatalf("typed Random.int did not draw from the injected source: %+v", r)
	}
}

func TestRandomFailsLoudlyWhenTheSourceFails(t *testing.T) {
	withRandomSource(t, p3FailingReader{})
	for name, task := range map[string]any{
		"int":         Random_int(0, 9),
		"float":       Random_float(0, 1),
		"choice":      Random_choice([]any{1, 2}),
		"shuffle":     Random_shuffle([]any{1, 2, 3}),
		"choiceMaybe": Random_choiceMaybe([]any{1, 2}),
		"weighted":    Random_weighted([]any{SkyTuple2{V0: 1.0, V1: "x"}}),
	} {
		if r := runRandomTask(t, task); r.Tag != 1 {
			t.Fatalf("Random.%s ignored a failing source: %+v", name, r)
		}
	}
}

func TestRandomIntnHasNoModuloBias(t *testing.T) {
	// The first draw is in the rejected tail (≥ the largest multiple of 3),
	// so randomIntn must draw again and use the second value.
	limit := ^uint64(0) - (^uint64(0) % 3)
	src := append(le64(limit), le64(4)...)
	withRandomSource(t, bytes.NewReader(src))
	if n, err := randomIntn(3); err != nil || n != 1 {
		t.Fatalf("randomIntn(3) = %d, %v; want 1 from the second draw", n, err)
	}
}
