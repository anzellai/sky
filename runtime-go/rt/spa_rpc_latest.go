package rt

// spa_rpc_latest.go — App.withLatestRpc (v0.35.8, #561): latest-wins server
// RPCs for the listed Msgs.
//
// A search box that sends one server RPC per keystroke stacks up calls when
// each one is slow, and every call runs to the end on the server although the
// client uses only the newest answer. For a Msg named in App.withLatestRpc:
//
//   - Server (spa_rpc_latest_server.go): a newer `POST /_rpc/<Msg>` from the
//     same page (the session cookies and the page's RPC key) cancels the older
//     call's context. Its outbound HTTP stops (httpOutboundContext,
//     skyCallContext), a call not yet sent is refused, and its database
//     statements stop (SkyDb.rawExecutor runs them with the context). Its
//     answer is replaced by 409 with `X-Sky-Rpc-Superseded: 1`.
//   - Client (spa_rpcqueue.go): when a newer RPC of the same Msg is issued,
//     the older one's answer (or its error) is dropped. Its hold, tick and
//     in-flight bookkeeping is released as for any answer.
//
// The default is off: a Msg not in the list runs as before, to the end. Only
// a Msg whose server arm may stop part way (a read, a search) belongs in it:
// a cancelled arm stops at its next outbound call or statement, so a write
// already made stays made.
//
// This file holds the portable part (the list); the server part is
// spa_rpc_latest_server.go.

import "sync/atomic"

// spaSpawnDetach removes a latest-wins call's context from a Task.spawn
// goroutine (spa_rpc_latest_server.go sets it); a no-op in the wasm client.
var spaSpawnDetach = func() func() { return func() {} }

// spaLatestRpcNames is the installed App.withLatestRpc list, as a set.
var spaLatestRpcNames atomic.Pointer[map[string]bool]

// spaLatestRpcSet installs the list (setAppSecurity).
func spaLatestRpcSet(names []string) {
	StackGuard()
	m := make(map[string]bool, len(names))
	for _, n := range names {
		m[n] = true
	}
	spaLatestRpcNames.Store(&m)
}

// spaLatestRpcOn reports whether msg is latest-wins.
func spaLatestRpcOn(msg string) bool {
	if msg == "" {
		return false
	}
	m := spaLatestRpcNames.Load()
	return m != nil && (*m)[msg]
}
