//go:build !js

package rt

import (
	"context"
	"testing"
	"time"
)

// A device stream served from this process honours the caller's Task.timeout
// as the other Std.Ai stream opens do: once the deadline has passed it
// refuses at once with the deadline's error (Timeout, task/DeadlineExceeded),
// not with the slot lookup's error or a bare "context canceled".
func TestAiDeviceStreamServer_RefusesAfterTheDeadline(t *testing.T) {
	ctx, cancel := withSkyDeadline(context.Background(), time.Nanosecond)
	defer cancel()
	time.Sleep(time.Millisecond)
	SetGoroutineTraceContext(ctx)
	defer ClearGoroutineTraceContext()
	r := anyTaskInvoke(AiDevice_streamServer("no-such-slot", "/v1/chat/completions", "{}"))
	deadlineFailure(t, r)
}
