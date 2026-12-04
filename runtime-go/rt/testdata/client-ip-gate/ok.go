// A clean fixture: the client-IP gate must report nothing here.
package planted

import "net/http"

// A comment may name X-Forwarded-For and r.RemoteAddr freely.
func client(r *http.Request, clientIPOf func(*http.Request) string) string { return clientIPOf(r) }

type req struct{ RemoteAddr string }

// A composite-literal key is a field name, not a read.
func build() req { return req{RemoteAddr: "x"} }
