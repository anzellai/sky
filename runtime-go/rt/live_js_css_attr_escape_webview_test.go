//go:build cgo && darwin

package rt

// The desktop shell's JS (webview.go, darwin with cgo) joins the sources the
// CSS attribute-selector escape tests check.
func init() {
	base := clientAttrSelectorSources
	clientAttrSelectorSources = func() map[string]string {
		m := base()
		m["webviewSharedJS"] = webviewSharedJS
		return m
	}
}
