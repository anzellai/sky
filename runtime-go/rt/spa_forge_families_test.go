package rt

import (
	"os"
	"testing"
)

// The forge counter counts a kernel of every kernel-counted family and the
// arm marker, and each guarded family is in exactly one of the three tables
// (v0.32.6). The Rust
// side checks the tables against the Sky.Spa trust gate
// (rust/crates/project/tests/spa_forge_counter_families.rs).
func TestForgeCounterCountsGuardedKernelFamilies(t *testing.T) {
	for _, f := range forgeKernelFamilies {
		if !forgeEffectFamily("kernel " + f + "_x") {
			t.Fatalf("a %s kernel is not counted", f)
		}
	}
	if !forgeEffectFamily("arm Reveal Secret") {
		t.Fatal("the arm marker is not counted")
	}
	for _, name := range []string{"kernel Email_send", "kernel Cache_put", "kernel PubSub_publish", "kernel Subprocess_spawn", "kernel Sync_set"} {
		if !forgeEffectFamily(name) {
			t.Fatalf("%s is not counted", name)
		}
	}
	for _, name := range []string{"kernel Log_info", "kernel Time_now", "msg Save", "cmd.perform"} {
		if forgeEffectFamily(name) {
			t.Fatalf("%s is counted, but it is not a guarded effect", name)
		}
	}
	seen := map[string]bool{}
	add := func(f string) {
		if seen[f] {
			t.Fatalf("%s is in two forge tables", f)
		}
		seen[f] = true
	}
	for f := range forgeSpanFamilies {
		add(f)
	}
	for _, f := range forgeKernelFamilies {
		add(f)
	}
	for f, why := range forgeArmFamilies {
		if why == "" {
			t.Fatalf("%s is counted by the arm marker only, with no reason", f)
		}
		add(f)
	}
}

// The arm marker the split puts before `update` returns the Msg unchanged and,
// with the forge counter on, records the arm and its families. Off (every
// deployment) it records nothing.
func TestForgeArmMarkerRecordsTheArmAndReturnsTheMsg(t *testing.T) {
	path := t.TempDir() + "/effects.log"
	f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	prevFile, prevOn := forgeFile, forgeOn.Load()
	defer func() {
		forgeMu.Lock()
		forgeFile = prevFile
		forgeMu.Unlock()
		forgeOn.Store(prevOn)
		_ = f.Close()
	}()
	forgeOn.Store(false)
	if got := Spa_forgeArm("Reveal", "Secret", "msg-value"); got != "msg-value" {
		t.Fatalf("the marker changed the Msg: %v", got)
	}
	forgeMu.Lock()
	forgeFile = f
	forgeMu.Unlock()
	forgeOn.Store(true)
	if got := Spa_forgeArm("Reveal", "Crypto,Secret", "msg-value"); got != "msg-value" {
		t.Fatalf("the marker changed the Msg: %v", got)
	}
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(b) != "arm Reveal Crypto,Secret\n" {
		t.Fatalf("effects log: %q", b)
	}
}
