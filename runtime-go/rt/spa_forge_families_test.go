package rt

import "testing"

// The forge counter counts a kernel of every kernel-counted family, and each
// guarded family is in exactly one of the three tables (v0.32.6). The Rust
// side checks the tables against the Sky.Spa trust gate
// (rust/crates/project/tests/spa_forge_counter_families.rs).
func TestForgeCounterCountsGuardedKernelFamilies(t *testing.T) {
	for _, f := range forgeKernelFamilies {
		if !forgeEffectFamily("kernel " + f + "_x") {
			t.Fatalf("a %s kernel is not counted", f)
		}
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
	for f, why := range forgeUncountedFamilies {
		if why == "" {
			t.Fatalf("%s is uncounted with no reason", f)
		}
		add(f)
	}
}
