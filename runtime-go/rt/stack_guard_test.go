package rt

import (
	"fmt"
	"math"
	"os"
	"os/exec"
	"strings"
	"testing"

	"sky-app/rt/stackhi"
)

// The self-test must pass on every target stackhi implements. A failure there
// is loud at start (stderr) and this test makes CI red on that target.
func TestStackSelfTestPassesWhereImplemented(t *testing.T) {
	if !stackhi.Supported {
		if StackGuardMode() != "depth" {
			t.Fatal("a target with no stackhi implementation must use depth counters")
		}
		t.Skip("no stackhi implementation on this target")
	}
	if !stackMeasured || stackSelfTestFailure != "" || StackGuardMode() != "bytes" {
		t.Fatalf("the stack measurement self-test failed: %q", stackSelfTestFailure)
	}
	if ok, why := stackSelfTest(); !ok {
		t.Fatalf("self-test on a test goroutine: %s", why)
	}
}

func TestStackBudgetFor(t *testing.T) {
	const mib = 1 << 20
	per := int64(recursionFrameBytes) * recursionSafetyNum / recursionSafetyDen
	cases := []struct {
		name     string
		memLimit int64
		builder  int
		want     int64
	}{
		{"no memory limit: 7/8 of the cap", math.MaxInt64, 0, stackHardBudgetBytes},
		{"a large host: 7/8 of the cap", 16 << 30, 0, stackHardBudgetBytes},
		{"a 1 GiB limit: a quarter of it", 1 << 30, 0, 256 * mib},
		{"a 256 MiB limit: a quarter of it", 256 * mib, 0, 64 * mib},
		{"a tiny limit: never under 1 MiB", 2 * mib, 0, 1 * mib},
		{"a builder raises past the memory share", 256 * mib, 200_000, 200_000 * per},
		{"a builder never passes the cap", 256 * mib, 100_000_000, stackHardBudgetBytes},
		{"a builder below the share changes nothing", 1 << 30, 10, 256 * mib},
	}
	for _, c := range cases {
		if got := stackBudgetFor(c.memLimit, c.builder); got != c.want {
			t.Errorf("%s: stackBudgetFor(%d, %d) = %d, want %d", c.name, c.memLimit, c.builder, got, c.want)
		}
	}
}

//go:noinline
func guardedDeep(n int) int {
	StackGuard()
	var pad [512]byte
	pad[n%512] = byte(n)
	if n == 0 {
		return 0
	}
	return guardedDeep(n-1) + int(pad[(n+1)%512])
}

// withStackBudget runs f under a fixed small budget and returns the panic it
// raised, "" for none.
func withStackBudget(t *testing.T, budget uintptr, f func()) (msg string) {
	t.Helper()
	if !stackMeasured {
		t.Skip("the stack is not measured on this target")
	}
	stackBudgetFixed.Store(budget)
	refreshStackBudget()
	t.Cleanup(func() {
		stackBudgetFixed.Store(0)
		refreshStackBudget()
	})
	done := make(chan string)
	go func() {
		defer func() {
			if r := recover(); r != nil {
				done <- fmt.Sprint(r)
				return
			}
			done <- ""
		}()
		f()
	}()
	return <-done
}

func TestStackGuardRaisesTheClassifiedRecursionLimit(t *testing.T) {
	msg := withStackBudget(t, 4<<20, func() { guardedDeep(100_000) })
	if !strings.HasPrefix(msg, "rt.RecursionLimit: ") {
		t.Fatalf("a recursion past the byte budget: got %q", msg)
	}
	if kind, _ := classifyPanic(msg); kind != "RecursionLimit" {
		t.Fatalf("classifyPanic: got %q", kind)
	}
	// Under the budget nothing is raised.
	if m := withStackBudget(t, 4<<20, func() { guardedDeep(1000) }); m != "" {
		t.Fatalf("a recursion under the budget: got %q", m)
	}
}

// RecGuard measures bytes every 64 levels, so a heavy frame is refused by
// its bytes long before its depth reaches the depth limit.
//
//go:noinline
func recGuardedHeavy(n, depth int) int {
	RecGuard(depth)
	var pad [2048]byte
	pad[n%2048] = byte(n)
	if n == 0 {
		return 0
	}
	return recGuardedHeavy(n-1, depth+1) + int(pad[(n+1)%2048])
}

func TestRecGuardMeasuresBytesEvery64Levels(t *testing.T) {
	resetRecursionLimit(t)
	msg := withStackBudget(t, 4<<20, func() { recGuardedHeavy(100_000, 0) })
	if msg != stackhi.LimitPanic {
		t.Fatalf("a heavy-frame recursion past the byte budget: got %q", msg)
	}
}

func BenchmarkStackGuard(b *testing.B) {
	for i := 0; i < b.N; i++ {
		StackGuard()
	}
}

func BenchmarkRecGuard(b *testing.B) {
	for i := 0; i < b.N; i++ {
		RecGuard(i & 1023)
	}
}

// The cross-target check (CI job recursion-cross-target): a child process
// with the DEFAULT budget resolution (GOMEMLIMIT 256 MiB, so a 64 MiB budget)
// recurses past it through a guarded function and a guarded runtime walk.
// It must end in the classified RecursionLimit, never in Go's
// `fatal error: stack overflow`.
func TestDeepRecursionInAChildProcessIsClassified(t *testing.T) {
	if os.Getenv("SKY_STACK_CHILD") != "" {
		runStackChild(os.Getenv("SKY_STACK_CHILD"))
		return
	}
	if !stackMeasured {
		t.Skip("the stack is not measured on this target")
	}
	for _, mode := range []string{"guarded", "recguard", "walk"} {
		cmd := exec.Command(os.Args[0], "-test.run=^TestDeepRecursionInAChildProcessIsClassified$", "-test.v")
		cmd.Env = append(os.Environ(), "SKY_STACK_CHILD="+mode, "GOMEMLIMIT=256MiB")
		out, _ := cmd.CombinedOutput()
		text := string(out)
		if strings.Contains(text, "fatal error: stack overflow") || strings.Contains(text, "goroutine stack exceeds") {
			t.Fatalf("%s: the Go stack overflowed:\n%s", mode, stackChildTail(text))
		}
		if !strings.Contains(text, "CHILD CLASSIFIED RecursionLimit") {
			t.Fatalf("%s: no classified RecursionLimit:\n%s", mode, stackChildTail(text))
		}
	}
}

func stackChildTail(s string) string {
	if len(s) > 3000 {
		return s[len(s)-3000:]
	}
	return s
}

func runStackChild(mode string) {
	defer func() {
		r := recover()
		kind, _ := classifyPanic(fmt.Sprint(r))
		fmt.Printf("CHILD CLASSIFIED %s (budget %d bytes)\n", kind, stackhi.Budget.Load())
	}()
	switch mode {
	case "guarded":
		guardedDeep(50_000_000)
	case "recguard":
		recGuardedHeavy(50_000_000, 0)
	case "walk":
		Eq(deepList(5_000_000), deepList(5_000_000))
	}
}

// The panic net's handler runs while the panic unwinds, on top of the frames
// that passed the budget: its own guarded calls (log, a 500 answer, killing
// child processes) must not raise again, or the RecursionLimit turns into an
// unclassified crash ("[recovered, repanicked]").
func TestAHandlerRecoveringAtTheBudgetCanFinish(t *testing.T) {
	if !stackMeasured {
		t.Skip("the stack is not measured on this target")
	}
	stackBudgetFixed.Store(4 << 20)
	refreshStackBudget()
	t.Cleanup(func() {
		stackBudgetFixed.Store(0)
		refreshStackBudget()
	})
	done := make(chan string)
	go func() {
		defer func() {
			r := recover()
			guardedDeep(2000) // guarded work in the handler, past the budget
			done <- fmt.Sprint(r)
		}()
		guardedDeep(1_000_000)
	}()
	if got := <-done; got != stackhi.LimitPanic {
		t.Fatalf("the handler did not finish with the classified panic: %q", got)
	}
}
