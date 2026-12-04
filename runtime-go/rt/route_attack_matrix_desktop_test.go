//go:build cgo && darwin

package rt

import (
	"fmt"
	"testing"
)

// The desktop window's loopback server (webview.go, cgo on macOS) for the
// route attack matrix (route_attack_matrix_test.go).
func init() {
	startMatrixDesktop = func(t *testing.T, dir string) string {
		t.Helper()
		st := &webviewState{}
		st.currentBody.Store("<p>matrix</p>")
		srv, port, err := startWebviewLoopback(dir, st)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = srv.Close() })
		return fmt.Sprintf("http://127.0.0.1:%d", port)
	}
}
