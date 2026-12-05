// validate.go — input-validation kernels (URL/email/regex etc.).
//
// Audit P3-4: `%v` sites here are display-only — they format the
// offending value back into a validation error message for the
// user to read ("bad email: <v>"). No secret material flows here.
package rt

import (
	"fmt"
	"html"
	"net/mail"
	"net/url"
	"sky-app/rt/procenv"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"

	"github.com/google/uuid"
	"github.com/rivo/uniseg"
)

// Indirection wrappers for env + atoi so nothing other than rt imports them.
func osLookupEnv(k string) (string, bool) { return procenv.Lookup(k) }
func atoi(s string) (int, error)          { return strconv.Atoi(s) }

// ═══════════════════════════════════════════════════════════
// Sky.Core.String — validation helpers
// ═══════════════════════════════════════════════════════════

// String.isEmail : String -> Bool
// RFC 5322 syntactic check via net/mail. Does not verify the mailbox exists.
func String_isEmail(s any) any {
	addr, err := mail.ParseAddress(fmt.Sprintf("%v", stackShallow(s)))
	if err != nil {
		return false
	}
	// Reject inputs that parsed but included a name component or extras.
	// e.g. "foo <bar@baz.com>" parses to address bar@baz.com — we only want
	// plain "user@host" forms.
	return addr.Address == fmt.Sprintf("%v", stackShallow(s)) && strings.Contains(addr.Address, "@")
}

// String.isUrl : String -> Bool
// Requires a parseable absolute URL with scheme http/https/ws/wss.
// Reject relative paths and javascript: / data: URLs to prevent common XSS
// footguns when displaying user-submitted links.
func String_isUrl(s any) any {
	u, err := url.Parse(fmt.Sprintf("%v", stackShallow(s)))
	if err != nil {
		return false
	}
	if !u.IsAbs() || u.Host == "" {
		return false
	}
	switch strings.ToLower(u.Scheme) {
	case "http", "https", "ws", "wss":
		return true
	default:
		return false
	}
}

// String.slugify : String -> String
// Converts arbitrary text to a URL-safe slug:
//   - lowercase
//   - Unicode letters/digits pass through
//   - whitespace → single '-'
//   - punctuation + control chars dropped
//   - trimmed, deduplicated dashes
//
// Use for blog-post slugs, file names, etc. Unicode-aware: "Café con leche" →
// "café-con-leche"  (retains "é" — SEO-friendly and URL-legal per RFC 3987).
func String_slugify(s any) any {
	in := fmt.Sprintf("%v", stackShallow(s))
	var b strings.Builder
	b.Grow(len(in))
	lastDash := true // so leading punctuation doesn't emit a dash
	for _, r := range in {
		switch {
		case unicode.IsLetter(r) || unicode.IsDigit(r):
			b.WriteRune(unicode.ToLower(r))
			lastDash = false
		case unicode.IsSpace(r) || r == '-' || r == '_':
			if !lastDash {
				b.WriteByte('-')
				lastDash = true
			}
		}
	}
	return strings.TrimRight(b.String(), "-")
}

// String.htmlEscape : String -> String
// Escapes &, <, >, ", ' so the string is safe to insert into HTML content
// or a double-quoted HTML attribute. Use before concatenating untrusted text
// into raw HTML strings. Sky.Live's VNode renderer already escapes — this
// helper is for code that builds HTML manually (Sky.Http.Server handlers
// returning Server.html, templating into an email body, etc.).
func String_htmlEscape(s any) any {
	return html.EscapeString(fmt.Sprintf("%v", stackShallow(s)))
}

// String.truncate : Int -> String -> String
// Cuts s to at most n Unicode grapheme clusters — never breaks in the middle
// of a multi-byte character or emoji ZWJ sequence. Preserves visual width for
// UI display purposes. If s is already ≤ n graphemes, returns it unchanged.
func String_truncate(n any, s any) any {
	str := fmt.Sprintf("%v", stackShallow(s))
	limit := AsInt(n)
	if limit <= 0 {
		return ""
	}
	// Walk graphemes to find cut-off byte offset.
	var b strings.Builder
	gr := uniseg.NewGraphemes(str)
	count := 0
	for gr.Next() {
		if count >= limit {
			break
		}
		b.WriteString(gr.Str())
		count++
	}
	return b.String()
}

// String.ellipsize : Int -> String -> String
// Like truncate but appends "…" when truncation occurs. For UI text.
func String_ellipsize(n any, s any) any {
	str := fmt.Sprintf("%v", stackShallow(s))
	limit := AsInt(n)
	if limit <= 0 {
		return ""
	}
	if uniseg.GraphemeClusterCount(str) <= limit {
		return str
	}
	truncated := String_truncate(limit, str).(string)
	return truncated + "…"
}

// ═══════════════════════════════════════════════════════════
// Sky.Core.Uuid
// ═══════════════════════════════════════════════════════════

// Uuid.v4 : Task String String
// Random UUIDv4 (RFC 4122). Returns 36-char canonical hyphenated form.
// Uses crypto/rand via github.com/google/uuid.
func Uuid_v4() any {
	return func() any {
		if testSeedActive() {
			return Ok[any, any](testUuidV4())
		}
		u, err := uuid.NewRandom()
		if err != nil {
			return Err[any, any](ErrFfi("uuid.v4: " + err.Error()))
		}
		return Ok[any, any](u.String())
	}
}

// Uuid.v7 : Task String String
// UUIDv7 (time-ordered, draft but widely deployed). Sortable by creation
// time — better for database primary keys than v4.
func Uuid_v7() any {
	return func() any {
		if testSeedActive() {
			return Ok[any, any](testUuidV7())
		}
		u, err := uuid.NewV7()
		if err != nil {
			return Err[any, any](ErrFfi("uuid.v7: " + err.Error()))
		}
		return Ok[any, any](u.String())
	}
}

// Uuid.parse : String -> Maybe String
// Parses and canonicalises a UUID string, returning Just its 36-char form, or
// Nothing if malformed. MUST return a SkyMaybe to match the Sky signature — it
// previously returned Ok/Err (a SkyResult), so a Maybe read tagged EVERY outcome
// as Nothing and parse could never surface a parsed UUID (non-functional).
func Uuid_parse(s any) any {
	u, err := uuid.Parse(fmt.Sprintf("%v", stackShallow(s)))
	if err != nil {
		return Nothing[any]()
	}
	return Just[any](u.String())
}

// ═══════════════════════════════════════════════════════════
// Std.Env — type-safe environment variable access
// ═══════════════════════════════════════════════════════════

// Env.get : String -> Maybe String
// Returns Just the value if set, Nothing otherwise.
// Unlike os.Getenv (which collapses missing and empty), this distinguishes
// them: SOMETHING= (empty) → Just "", unset → Nothing.
func Env_get(key any) any {
	k := fmt.Sprintf("%v", stackShallow(key))
	if v, ok := envLookup(k); ok {
		return Just[any](v)
	}
	return Nothing[any]()
}

// Env.getOrDefault : String -> String -> String
// Returns the env var if set, otherwise the default.
func Env_getOrDefault(key any, def any) any {
	k := fmt.Sprintf("%v", stackShallow(key))
	if v, ok := envLookup(k); ok {
		return v
	}
	return fmt.Sprintf("%v", stackShallow(def))
}

// Env.require : String -> Task String String
// Returns the env var in Ok; returns Err and exits on unset.
// Use at startup for required configuration — fail fast rather than
// silently falling back to defaults that could be insecure.
func Env_require(key any) any {
	return func() any {
		k := fmt.Sprintf("%v", stackShallow(key))
		v, ok := envLookup(k)
		if !ok {
			return Err[any, any](ErrNotFound())
		}
		return Ok[any, any](v)
	}
}

// Env.getInt : String -> Int -> Int
// (key, default) — returns parsed int if env var is set and parseable,
// otherwise default.
func Env_getInt(key any, def any) any {
	k := fmt.Sprintf("%v", stackShallow(key))
	if v, ok := envLookup(k); ok {
		if n, err := parseIntStrict(v); err == nil {
			return n
		}
	}
	return AsInt(def)
}

// Env.getBool : String -> Bool -> Bool
// Accepts: true/false, yes/no, 1/0, on/off (case-insensitive).
func Env_getBool(key any, def any) any {
	k := fmt.Sprintf("%v", stackShallow(key))
	d, _ := def.(bool)
	if v, ok := envLookup(k); ok {
		switch strings.ToLower(strings.TrimSpace(v)) {
		case "true", "yes", "1", "on":
			return true
		case "false", "no", "0", "off":
			return false
		}
	}
	return d
}

// envLookup wraps os.LookupEnv so we can unit-test.
func envLookup(key string) (string, bool) {
	StackGuard()
	return lookupEnvFunc(key)
}

var lookupEnvFunc = osLookupEnv

// parseIntStrict rejects leading whitespace, +/- prefixes already handled by
// strconv.Atoi but we also reject overflow (Atoi returns error on that).
func parseIntStrict(s string) (int, error) {
	s = strings.TrimSpace(s)
	if s == "" {
		return 0, fmt.Errorf("empty int")
	}
	// strconv.Atoi accepts leading "+" and "-" and returns error on overflow.
	return atoi(s)
}

// ═══════════════════════════════════════════════════════════
// Sky.Http.Server — rate limiting
// ═══════════════════════════════════════════════════════════

// A simple token-bucket rate limiter keyed by arbitrary string (e.g. IP).
// Not a general-purpose implementation — good enough for defending a Sky
// server's public endpoints. For heavier workloads use an external service.

type tokenBucket struct {
	tokens     float64
	lastRefill time.Time
	// capacity + refill rate are captured in the keying struct
}

// rateLimiter is one named limiter. Its buckets are a bounded LRU
// (rate_keys.go): at most rateLimitMaxKeys keys, and a key idle long enough
// to have refilled is swept (a fresh bucket is full, so dropping it changes
// no answer). Before v0.33.0 the map kept every key it ever saw.
type rateLimiter struct {
	buckets    *boundedKeys[tokenBucket]
	capacity   float64
	refillRate float64 // tokens per second
}

var rateLimiterRegistry = struct {
	sync.Mutex
	items map[string]*rateLimiter
}{items: map[string]*rateLimiter{}}

// rateLimiterIdle is how long a bucket takes to refill from empty, at least
// one second: past it an idle bucket is the same as a new one.
func rateLimiterIdle(capacity, rate float64) time.Duration {
	d := time.Duration(capacity / rate * float64(time.Second))
	if d < time.Second {
		d = time.Second
	}
	return d
}

// RateLimit.allow : String -> String -> Int -> Int -> Bool
// (name, key, capacity, refillPerSec) → True if the request is allowed.
// Registers a named limiter the first time it's called; subsequent calls with
// the same name reuse the same configuration and bucket store.
func RateLimit_allow(name any, key any, capacity any, refillPerSec any) any {
	StackGuard()
	n := fmt.Sprintf("%v", stackShallow(name))
	k := fmt.Sprintf("%v", stackShallow(key))
	cap := float64(AsInt(capacity))
	rate := float64(AsInt(refillPerSec))
	if cap <= 0 || rate <= 0 {
		return false
	}

	rateLimiterRegistry.Lock()
	rl, ok := rateLimiterRegistry.items[n]
	if !ok {
		rl = &rateLimiter{
			buckets:    newBoundedKeys[tokenBucket](rateLimitMaxKeys, rateLimiterIdle(cap, rate)),
			capacity:   cap,
			refillRate: rate,
		}
		rateLimiterRegistry.items[n] = rl
	}
	rateLimiterRegistry.Unlock()

	now := time.Now()
	return rl.buckets.with(k, now, func(b *tokenBucket, fresh bool) bool {
		if fresh {
			b.tokens, b.lastRefill = rl.capacity, now
		}
		// Refill based on elapsed time.
		elapsed := now.Sub(b.lastRefill).Seconds()
		b.tokens += elapsed * rl.refillRate
		if b.tokens > rl.capacity {
			b.tokens = rl.capacity
		}
		b.lastRefill = now
		if b.tokens < 1.0 {
			return false
		}
		b.tokens--
		return true
	})
}
