// Planted client-IP gate violations: TestClientIPGateFalsifier requires the
// gate to report each one. Never built (testdata).
package planted

import "net/http"

func peer(r *http.Request) string { return r.RemoteAddr }

func forwarded(r *http.Request) string { return r.Header.Get("X-Forwarded-For") }

func realIP(r *http.Request) string { return r.Header.Get("x-real-ip") }

func scheme(r *http.Request) string { return r.Header.Get("X-Forwarded-Proto") }

func ssl(r *http.Request) string { return r.Header.Get("X-Forwarded-Ssl") }

func publicURL(get func(string) string) string { return get("PUBLIC_URL") }
