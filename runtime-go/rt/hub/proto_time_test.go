package hub

import (
	"math"
	"testing"
	"time"
)

// gosec G115 (v0.33.0): an OTLP timestamp is a uint64 of nanoseconds. A value
// past math.MaxInt64 (a buggy or hostile exporter) used to wrap to a negative
// int64 and land the item in 1677. It is clamped to the latest representable
// instant instead.
func TestOtlpNanosNeverWraps(t *testing.T) {
	if got := otlpTime(math.MaxUint64); got.Before(time.Unix(0, 0)) {
		t.Fatalf("a huge OTLP timestamp wrapped to %v", got)
	}
	if got := otlpTime(uint64(math.MaxInt64) + 1); !got.Equal(time.Unix(0, math.MaxInt64).UTC()) {
		t.Fatalf("2^63 ns = %v, want the clamp", got)
	}
	if got := otlpTime(1_700_000_000_000_000_000); !got.Equal(time.Unix(0, 1_700_000_000_000_000_000).UTC()) {
		t.Fatalf("an ordinary timestamp changed: %v", got)
	}
}
