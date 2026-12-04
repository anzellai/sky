package rt

import (
	"strings"
	"testing"
	"time"
)

// The Sky.Spa session cookie `sky_spa` lives as long as the signed token it
// carries. Without a Max-Age it was a browser-session cookie: a browser that
// clears session cookies on quit (or a mobile browser the system reclaims)
// dropped a sign-in whose token had weeks to run. The lifetime is 30 days by
// default, `App.withSessionLifetime` sets it in code (applied as a server
// setting), and SKY_SPA_SESSION_LIFETIME may only shorten it (v0.32.6).

func TestSpaSessionCookieCarriesTheTokenLifetime(t *testing.T) {
	resetEnvFor(t, "SPA_SESSION_LIFETIME")
	if got := spaSessionLifetime(); got != 30*24*time.Hour {
		t.Fatalf("default lifetime: %v", got)
	}
	attrs := AsString(Spa_sessionCookieAttrs(struct{}{}))
	if !strings.Contains(attrs, "Max-Age=2592000") || !strings.HasPrefix(attrs, "Path=/; HttpOnly; SameSite=Lax") {
		t.Fatalf("sky_spa attributes: %q", attrs)
	}
}

func TestSpaSessionLifetimeBuilderAndEnv(t *testing.T) {
	resetEnvFor(t, "SPA_SESSION_LIFETIME")
	// The builder layer: App.withSessionLifetime reaches the runtime as a
	// server setting (Spa_applyServerSettings).
	_ = Spa_applyServerSettings([]any{SkyTuple2{V0: "SPA_SESSION_LIFETIME", V1: "604800"}}).(func() any)()
	if got := spaSessionLifetime(); got != 7*24*time.Hour {
		t.Fatalf("builder lifetime: %v", got)
	}
	if attrs := AsString(Spa_sessionCookieAttrs(struct{}{})); !strings.Contains(attrs, "Max-Age=604800") {
		t.Fatalf("builder Max-Age: %q", attrs)
	}
	// The operator's environment may shorten the builder's lifetime.
	t.Setenv(skyEnvName("SPA_SESSION_LIFETIME"), "24h")
	if got := spaSessionLifetime(); got != 24*time.Hour {
		t.Fatalf("env lifetime: %v", got)
	}
}

func TestSpaSignedTokenExpiresWithTheLifetime(t *testing.T) {
	withMemoryRevocations(t)
	resetEnvFor(t, "SPA_SESSION_LIFETIME")
	t.Setenv(skyEnvName("SPA_SESSION_LIFETIME"), "3600")
	tok := spaSign(t, "", spaSignedIn())
	claims, ok := okClaims(Spa_verifySession(spaTestSecret, tok))
	if !ok {
		t.Fatalf("the token does not verify")
	}
	left := int64(time.Until(claimExp(claims)).Seconds())
	if left < 3590 || left > 3600 {
		t.Fatalf("token exp is %ds from now, want about 3600", left)
	}
}

func TestSpaLegacyMoveSetsMaxAgeOnSkySpa(t *testing.T) {
	withMemoryRevocations(t)
	resetSpaLegacyCache(t)
	resetEnvFor(t, "SPA_SESSION_LIFETIME")
	current := spaSign(t, "", spaSignedIn())
	old := spaRequestWith(map[string]string{"sky_sid": current})
	out := Spa_sessionCookies(spaTestSecret, old, SkyResponse{Status: 200}).(SkyResponse)
	var spa string
	for _, c := range out.Cookies {
		if strings.HasPrefix(c, "sky_spa=") {
			spa = c
		}
	}
	if !strings.Contains(spa, "Max-Age=2592000") {
		t.Fatalf("the moved sky_spa cookie has no lifetime: %q", spa)
	}
}

// v0.32.6: SKY_SPA_SESSION_LIFETIME may only LOWER the lifetime. Before, it
// won outright (configLayers), so an operator variable could lengthen a
// session the code had kept short, a weaker setting than the code chose.
func TestSpaSessionLifetimeEnvMayOnlyLower(t *testing.T) {
	name := skyEnvName("SPA_SESSION_LIFETIME")

	t.Run("env_above_the_builder_is_ignored", func(t *testing.T) {
		resetEnvFor(t, "SPA_SESSION_LIFETIME")
		_ = Spa_applyServerSettings([]any{SkyTuple2{V0: "SPA_SESSION_LIFETIME", V1: "3600"}}).(func() any)()
		t.Setenv(name, "720h")
		if got := spaSessionLifetime(); got != time.Hour {
			t.Fatalf("env 720h over builder 1h: got %v, want 1h", got)
		}
	})

	t.Run("env_set_before_the_builder_is_still_capped", func(t *testing.T) {
		// The operator's variable is set first (the usual order: the process
		// starts with it, the boot task applies the builder after). The
		// builder's value is kept for the comparison although
		// applyConfigValue defers to the variable.
		resetEnvFor(t, "SPA_SESSION_LIFETIME")
		t.Setenv(name, "2592000")
		_ = Spa_applyServerSettings([]any{SkyTuple2{V0: "SPA_SESSION_LIFETIME", V1: "86400"}}).(func() any)()
		if got := spaSessionLifetime(); got != 24*time.Hour {
			t.Fatalf("env 30d set before builder 1d: got %v, want 24h", got)
		}
		if attrs := AsString(Spa_sessionCookieAttrs(struct{}{})); !strings.Contains(attrs, "Max-Age=86400") {
			t.Fatalf("cookie Max-Age: %q", attrs)
		}
	})

	t.Run("env_below_the_builder_wins", func(t *testing.T) {
		resetEnvFor(t, "SPA_SESSION_LIFETIME")
		_ = Spa_applyServerSettings([]any{SkyTuple2{V0: "SPA_SESSION_LIFETIME", V1: "604800"}}).(func() any)()
		t.Setenv(name, "1h")
		if got := spaSessionLifetime(); got != time.Hour {
			t.Fatalf("env 1h under builder 7d: got %v, want 1h", got)
		}
	})

	t.Run("no_builder_env_may_not_exceed_the_default", func(t *testing.T) {
		resetEnvFor(t, "SPA_SESSION_LIFETIME")
		t.Setenv(name, "2160h")
		if got := spaSessionLifetime(); got != spaDefaultSessionLifetime {
			t.Fatalf("env 90d with no builder: got %v, want the 30-day default", got)
		}
	})

	t.Run("no_builder_env_may_lower_the_default", func(t *testing.T) {
		resetEnvFor(t, "SPA_SESSION_LIFETIME")
		t.Setenv(name, "48h")
		if got := spaSessionLifetime(); got != 48*time.Hour {
			t.Fatalf("env 48h with no builder: got %v", got)
		}
	})

	t.Run("a_value_that_does_not_parse_is_ignored", func(t *testing.T) {
		resetEnvFor(t, "SPA_SESSION_LIFETIME")
		_ = Spa_applyServerSettings([]any{SkyTuple2{V0: "SPA_SESSION_LIFETIME", V1: "7200"}}).(func() any)()
		for _, bad := range []string{"0", "-5", "forever", "-1h"} {
			t.Setenv(name, bad)
			if got := spaSessionLifetime(); got != 2*time.Hour {
				t.Fatalf("env %q: got %v, want the builder's 2h", bad, got)
			}
		}
	})
}
