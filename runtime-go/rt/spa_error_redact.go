package rt

// spa_error_redact.go — the two kernels behind `Sky.Core.Error.redactForClient`
// (v0.32.6). The policy itself is Sky source (sky-stdlib/Sky/Core/Error.sky):
// which kinds lose their message, which details are dropped. These kernels
// answer the two questions Sky source cannot:
//
//   - Error_clientDetail: may the client see the full text? Yes in
//     development (System.isProduction is False) and when the app set
//     `App.withRpcErrorDetail` (AppSecurityConfig().RpcErrorDetail). It is code
//     only: no environment variable turns it on, because it weakens a default.
//   - Error_logForRef: write the full text to the server log under a new
//     random reference, and return the reference the client gets in its
//     place ("internal error (ref <id>)"), so an operator can find the line.
//
// A Sky.Spa split backend calls redactForClient for every Error it encodes
// into an RPC answer (the wire codec of an `Error` field) and for the text of a
// guard refusal (spa_split.rs). In the wasm client System.isProduction is
// always False, so the client never redacts (and never logs).

import (
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"sync/atomic"
)

// Error_clientDetail : () -> Bool
func Error_clientDetail(_ any) any { return errorClientDetail() }

func errorClientDetail() bool {
	if prod, _ := System_isProduction(nil).(bool); !prod {
		return true
	}
	return AppSecurityConfig().RpcErrorDetail
}

// Error_logForRef : String -> String
func Error_logForRef(full any) any {
	text, _ := full.(string)
	if text == "" && full != nil {
		text = fmt.Sprint(stackShallow(full))
	}
	ref := newErrorRef()
	logEmit(logLevelError, "error", "sky.spa: error redacted for the client", map[string]any{
		"ref":   ref,
		"error": text,
	})
	return ref
}

// errorRefSeq keeps references distinct when the random source fails.
var errorRefSeq atomic.Uint64

// newErrorRef is 12 hex digits from crypto/rand (48 bits), so two failures
// within one log retention window do not share a reference.
func newErrorRef() string {
	var b [6]byte
	if _, err := rand.Read(b[:]); err != nil {
		return fmt.Sprintf("seq%09d", errorRefSeq.Add(1))
	}
	return hex.EncodeToString(b[:])
}
