//go:build js

package rt

// session_state_js.go — the Std.Session kernels in the Sky.Spa wasm client.
// Session state lives on the server only: the build keeps every Session call
// out of the client, and a call that reaches the client anyway is NoSession.

func sessionStateNoSession() any {
	return Err[any, any](ErrDomain(errKindInvalidInput,
		"Session: no web session is in scope (Session.get and Session.update run in a server request of an app with App.withSessionState)",
		DomainFailure{Domain: "session", Code: "NoSession", RetryAfterMs: -1}))
}

// Session_get : (String -> Result Error s) -> s -> Task Error s
func Session_get(_, _ any) any { return func() any { return sessionStateNoSession() } }

// Session_update : (String -> Result Error s) -> (s -> String) -> s -> Int -> (s -> s) -> Task Error s
func Session_update(_, _, _, _, _ any) any { return func() any { return sessionStateNoSession() } }
