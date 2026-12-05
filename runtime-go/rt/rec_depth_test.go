package rt

import (
	"fmt"
	"math"
	"strings"
	"testing"
)

// guardPanic runs RecGuard(depth) and returns the panic message, "" for none.
func guardPanic(depth int) (msg string) {
	defer func() {
		if r := recover(); r != nil {
			msg = fmt.Sprintf("%v", r)
		}
	}()
	RecGuard(depth)
	return ""
}

func resetRecursionLimit(t *testing.T) {
	t.Helper()
	prev := AppSecurityConfig()
	recursionCheckAt.Store(0)
	t.Cleanup(func() {
		setAppSecurity(prev)
		recursionCheckAt.Store(0)
	})
}

func TestRecursionLimitIsAClassifiedLoudPanic(t *testing.T) {
	resetRecursionLimit(t)
	msg := guardPanic(DefaultRecursionLimit())
	if !strings.HasPrefix(msg, "rt.RecursionLimit: ") {
		t.Fatalf("RecGuard at the limit: got %q", msg)
	}
	if kind, _ := classifyPanic(msg); kind != "RecursionLimit" {
		t.Fatalf("classifyPanic: got %q", kind)
	}
	if !isLoudByDesignPanic(msg) {
		t.Fatal("RecursionLimit must reach the panic net, never become an Err at an Ffi boundary")
	}
	if m := guardPanic(DefaultRecursionLimit() - 1); m != "" {
		t.Fatalf("one below the limit must pass, got %q", m)
	}
}

func TestDefaultRecursionLimitKeepsAMillionDeepSum(t *testing.T) {
	// Measured: the depth ceiling and the largest budget both keep a
	// 1,000,000-deep non-tail sum (64 bytes per level).
	if MeasuredRecursionLimit < 1_000_000 {
		t.Fatalf("MeasuredRecursionLimit %d refuses a 1,000,000-deep non-tail sum", MeasuredRecursionLimit)
	}
	if stackBudgetFor(math.MaxInt64, 0) < 1_000_000*64 {
		t.Fatal("the byte budget refuses a 1,000,000-deep non-tail sum")
	}
	// Fallback: the measured largest frame under the safety factor stays
	// inside the stack the limit is derived from, which is inside the cap.
	if int64(FallbackRecursionLimit)*recursionFrameBytes*recursionSafetyNum/recursionSafetyDen > int64(fallbackStackBytes) {
		t.Fatal("the fallback limit times the measured frame exceeds its stack")
	}
	if fallbackStackBytes > stackCapBytes {
		t.Fatal("the fallback stack is above the Go stack cap the runtime sets")
	}
}

func TestRecursionEnvMayOnlyLower(t *testing.T) {
	cases := []struct {
		v    string
		want int
	}{
		{"", 1000},
		{"500", 500},
		{" 999 ", 999},
		{"1000", 1000},
		{"5000", 1000}, // a raise is ignored
		{"0", 1000},
		{"-3", 1000},
		{"off", 1000},
	}
	for _, c := range cases {
		if got := recursionEnvLimit(1000, c.v, "SKY_RECURSION_LIMIT"); got != c.want {
			t.Errorf("recursionEnvLimit(1000, %q) = %d, want %d", c.v, got, c.want)
		}
	}
}

func TestRecursionBuilderMayOnlyRaise(t *testing.T) {
	resetRecursionLimit(t)
	t.Setenv("SKY_RECURSION_LIMIT", "")
	setAppSecurity(AppSecurity{RecursionLimit: 64, RecursionLimitSet: true})
	if got := effectiveRecursionLimit(); got != DefaultRecursionLimit() {
		t.Fatalf("a builder below the default must not lower it: got %d", got)
	}
	raised := DefaultRecursionLimit() * 2
	setAppSecurity(AppSecurity{RecursionLimit: raised, RecursionLimitSet: true})
	if got := effectiveRecursionLimit(); got != raised {
		t.Fatalf("App.withRecursionLimit must raise: got %d, want %d", got, raised)
	}
	// The raise is seen at the limit even when the limit was resolved before
	// the builder was installed.
	recursionCheckAt.Store(int64(DefaultRecursionLimit()))
	if m := guardPanic(DefaultRecursionLimit()); m != "" {
		t.Fatalf("a raised limit must accept the old limit's depth, got %q", m)
	}
	if m := guardPanic(raised); !strings.HasPrefix(m, "rt.RecursionLimit: ") {
		t.Fatalf("the raised limit must still hold, got %q", m)
	}
	t.Setenv("SKY_RECURSION_LIMIT", "100")
	if got := effectiveRecursionLimit(); got != 100 {
		t.Fatalf("the env lowers a raised limit too: got %d", got)
	}
}
