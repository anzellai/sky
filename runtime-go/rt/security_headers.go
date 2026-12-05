//go:build !js

package rt

// security_headers.go — the headers every response carries (v0.32.6).
//
// securityHeaders fills in, on every route kind (a Sky.Live page and event,
// a Sky.Http.Server route, `Server.api` / `Server.rpc`, a static mount, a
// runtime asset, a refusal the runtime writes itself):
//
//   - X-Content-Type-Options: nosniff
//   - the Content-Security-Policy (csp.go), whose frame-ancestors directive
//     says who may frame the page ('self' unless App.withFrameAncestors);
//   - X-Frame-Options: SAMEORIGIN, for a browser that does not read
//     frame-ancestors, when the framing rule is 'self' (or the policy is off);
//   - Referrer-Policy: strict-origin-when-cross-origin.
//
// A header the app (or a handler, or a proxied child) set is never
// overwritten: the middleware fills the headers in when the response writes
// its header block, after the handler set its own. An app that sets its own
// X-Frame-Options gets a policy without frame-ancestors, so a DENY it chose
// is not loosened by our 'self'.
//
// Who may frame the app is code only: App.withFrameAncestors (or
// Server.withFrameAncestors / Live.withFrameAncestors). SKY_LIVE_FRAME_ANCESTORS
// used to set it from the env, and it also switched the session and CSRF
// cookies to SameSite=None; it is logged once and ignored now
// (frameAncestorsEnvIgnored).

import (
	"bufio"
	"errors"
	"net"
	"net/http"
	"strings"
	"sync"
)

var frameAncestorsEnvOnce sync.Once

// frameAncestorsEnvIgnored logs, once, a SKY_LIVE_FRAME_ANCESTORS value: the
// env may not widen who frames the app (code only, App.withFrameAncestors).
func frameAncestorsEnvIgnored() {
	StackGuard()
	v := strings.TrimSpace(skyGetenv("LIVE_FRAME_ANCESTORS"))
	if v == "" {
		return
	}
	frameAncestorsEnvOnce.Do(func() {
		logEmit(logLevelWarn, "warn",
			skyEnvName("LIVE_FRAME_ANCESTORS")+" is ignored: who may frame the app is set in code "+
				"with App.withFrameAncestors (or Server.withFrameAncestors / Live.withFrameAncestors)",
			nil)
	})
}

// frameAncestorsValue is the frame-ancestors source list: the builder's
// sources, 'none' for an empty list, 'self' when the builder is not used.
func frameAncestorsValue(s AppSecurity) string {
	frameAncestorsEnvIgnored()
	if !s.FrameAncestorsSet {
		return "'self'"
	}
	if len(s.FrameAncestors) == 0 {
		return "'none'"
	}
	return strings.Join(s.FrameAncestors, " ")
}

// frameAncestorsCrossOrigin reports whether the app lets another origin frame
// it (App.withFrameAncestors names a source other than 'self' / 'none'). The
// session and CSRF cookies are then SameSite=None, or the framed app could not
// keep its session (crossOriginIframeMode).
func frameAncestorsCrossOrigin() bool {
	s := AppSecurityConfig()
	if !s.FrameAncestorsSet {
		frameAncestorsEnvIgnored()
		return false
	}
	for _, src := range s.FrameAncestors {
		if src != "'self'" && src != "'none'" {
			return true
		}
	}
	return false
}

// securityHeaders fills in the security headers h lacks (see the file
// comment). It never overwrites one that is set.
func securityHeaders(h http.Header) {
	securityHeadersFor(h, "")
}

// securityHeadersFor is securityHeaders for a request path: the Sky Console
// (`/_sky/console…`) may also be framed by the one origin
// App.withConsoleEmbedOrigin names, unless App.withFrameAncestors says who
// may frame the app.
func securityHeadersFor(h http.Header, reqPath string) {
	if h.Get("X-Content-Type-Options") == "" {
		h.Set("X-Content-Type-Options", "nosniff")
	}
	appCSP := h.Get("Content-Security-Policy")
	appXFO := h.Get("X-Frame-Options")
	s := AppSecurityConfig()
	fa := frameAncestorsValue(s)
	if !s.FrameAncestorsSet && strings.HasPrefix(reqPath, "/_sky/console") {
		if o := consoleEmbedOrigin(); o != "" {
			fa = "'self' " + o
		}
	}
	switch {
	case appCSP != "":
		// The app's own policy wins. Add the framing default for a browser
		// that reads only X-Frame-Options, unless the app's policy says who
		// may frame it.
		if appXFO == "" && !strings.Contains(strings.ToLower(appCSP), "frame-ancestors") && fa == "'self'" {
			h.Set("X-Frame-Options", "SAMEORIGIN")
		}
	default:
		policy, on := cspPolicy()
		if appXFO != "" {
			// The app chose its framing rule with X-Frame-Options: send the
			// policy without our frame-ancestors, which would override it.
			if on {
				policy = strings.TrimSuffix(policy, "; frame-ancestors "+frameAncestorsValue(s))
				h.Set("Content-Security-Policy", policy)
			}
			break
		}
		if on {
			policy = strings.TrimSuffix(policy, "; frame-ancestors "+frameAncestorsValue(s)) + "; frame-ancestors " + fa
			h.Set("Content-Security-Policy", policy)
		} else if fa != "'self'" {
			// Csp.off with a framing rule: the rule still goes out.
			h.Set("Content-Security-Policy", "frame-ancestors "+fa)
		}
		if fa == "'self'" {
			h.Set("X-Frame-Options", "SAMEORIGIN")
		} else if fa == "'none'" {
			h.Set("X-Frame-Options", "DENY")
		}
	}
	if h.Get("Referrer-Policy") == "" {
		h.Set("Referrer-Policy", "strict-origin-when-cross-origin")
	}
}

// securityHeadersMiddleware fills in the security headers of every response
// next writes, when it writes its header block.
func securityHeadersMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, wrapped := w.(*securityHeaderWriter); wrapped {
			next.ServeHTTP(w, r)
			return
		}
		sw := &securityHeaderWriter{ResponseWriter: w, path: r.URL.Path}
		next.ServeHTTP(sw, r)
		// A handler that wrote nothing: net/http sends the header block
		// after it returns.
		sw.fill()
	})
}

// securityHeaderWriter fills in the security headers once, before the first
// header block goes out.
type securityHeaderWriter struct {
	http.ResponseWriter
	path string
	done bool
}

func (w *securityHeaderWriter) fill() {
	if w.done {
		return
	}
	w.done = true
	securityHeadersFor(w.ResponseWriter.Header(), w.path)
}

func (w *securityHeaderWriter) WriteHeader(code int) {
	StackGuard()
	if code >= 200 || code == http.StatusSwitchingProtocols {
		w.fill()
	}
	w.ResponseWriter.WriteHeader(code)
}

func (w *securityHeaderWriter) Write(b []byte) (int, error) {
	StackGuard()
	w.fill()
	return w.ResponseWriter.Write(b)
}

func (w *securityHeaderWriter) Flush() {
	StackGuard()
	w.fill()
	if f, ok := w.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

func (w *securityHeaderWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

func (w *securityHeaderWriter) Hijack() (net.Conn, *bufio.ReadWriter, error) {
	StackGuard()
	w.done = true
	if h, ok := w.ResponseWriter.(http.Hijacker); ok {
		return h.Hijack()
	}
	return nil, nil, errors.New("rt: the response writer does not support Hijack")
}
