package rt

import "sync/atomic"

// sessionStateOn is true when the app declared App.withSessionState (the
// "sessionState" security setting, app_security_config.go). Std.Session
// (session_state.go) reads it.
var sessionStateOn atomic.Bool
