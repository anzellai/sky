//go:build cgo && darwin

package rt

import "testing"

// The web inspector is on only when SKY_WEBVIEW_DEBUG is exactly "1" and the
// process is not in production (v0.33.0). Before, it was on unless "0".
func TestWebviewInspectorOffByDefault(t *testing.T) {
	cases := []struct {
		v    string
		prod bool
		want bool
	}{
		{"", false, false},
		{"true", false, false},
		{"yes", false, false},
		{"0", false, false},
		{"1", false, true},
		{"1", true, false},
	}
	for _, c := range cases {
		if got := webviewInspectorOnFor(c.v, c.prod); got != c.want {
			t.Errorf("SKY_WEBVIEW_DEBUG=%q production=%v: inspector %v, want %v", c.v, c.prod, got, c.want)
		}
	}
}
