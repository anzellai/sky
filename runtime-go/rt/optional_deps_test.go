//go:build !js

package rt

import (
	"context"
	"os/exec"
	"strings"
	"testing"
	"time"
)

// A program that does not use passkeys links no WebAuthn code. The runtime's
// non-test packages, built without the `sky_passkey` tag (the build sets it
// only for a program that calls a Passkey kernel, project/src/i18n.rs
// FEATURE_TAGS), reach none of go-webauthn's modules, so no plain app binary
// can contain them. With the tag they are reached (the falsifier: the
// packages are listed at all).
func TestAPlainProgramLinksNoWebAuthn(t *testing.T) {
	heavy := []string{
		"github.com/go-webauthn/",
		"github.com/fxamacker/cbor",
		"github.com/google/go-tpm",
		"github.com/tinylib/msgp",
	}
	deps := func(tags string) string {
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
		defer cancel()
		args := []string{"list", "-deps", "-f", "{{.ImportPath}}"}
		if tags != "" {
			args = append(args, "-tags", tags)
		}
		args = append(args, "sky-app/rt/...")
		out, err := exec.CommandContext(ctx, "go", args...).CombinedOutput()
		if err != nil {
			t.Fatalf("go list %s: %v\n%s", tags, err, out)
		}
		return string(out)
	}
	plain := deps("")
	for _, h := range heavy {
		if strings.Contains(plain, h) {
			t.Errorf("a program built with no tag reaches %s: keep it behind sky_passkey", h)
		}
	}
	if with := deps("sky_passkey"); !strings.Contains(with, "github.com/go-webauthn/webauthn") {
		t.Fatal("with sky_passkey the runtime must reach go-webauthn (the check above would prove nothing)")
	}
}
