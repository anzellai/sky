//go:build !js

package rt

// The desktop shell of a client bundled inside the app (App.withBundledClient).
//
// `sky build --target desktop` copies the built Sky.Spa client (index.html,
// the hashed wasm, the loader, wasm_exec.js, the static assets) beside the
// shell binary as `sky-client/` (and into a macOS .app's
// Contents/Resources/sky-client). Webview.bundled serves that folder from a
// listener on 127.0.0.1 inside the shell process and opens the window on it,
// so the app needs no backend and opens offline.
//
// The listener's port is chosen from the app's id, so the origin
// (http://127.0.0.1:<port>) and with it the saved model in localStorage stay
// the same from one launch to the next. When that port is taken the next ones
// are tried; a launch on another port starts with a fresh saved model, and
// says so on stderr.
//
// This file has no build tag: the handler and the port choice are tested on
// every platform; only the window (webview.go) needs cgo.

import (
	"fmt"
	"hash/fnv"
	"mime"
	"net"
	"net/http"
	"os"
	"path"
	"path/filepath"
	"strings"
)

// webviewBundlePortBase and webviewBundlePortSpan bound the ports a bundled
// client's listener may use: above the registered ports, below the
// ephemeral range most systems hand out.
const (
	webviewBundlePortBase  = 20000
	webviewBundlePortSpan  = 28000
	webviewBundlePortTries = 16
)

// webviewBundlePort is the first port the listener of the app `appID` tries.
func webviewBundlePort(appID string) int {
	h := fnv.New32a()
	_, _ = h.Write([]byte(appID))
	return webviewBundlePortBase + int(h.Sum32()%webviewBundlePortSpan)
}

// webviewBundleListen opens the loopback listener of `appID`: its own port,
// else one of the next ports. It never binds another interface.
func webviewBundleListen(appID string) (net.Listener, error) {
	first := webviewBundlePort(appID)
	var lastErr error
	for i := 0; i < webviewBundlePortTries; i++ {
		port := webviewBundlePortBase + (first-webviewBundlePortBase+i)%webviewBundlePortSpan
		ln, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", port))
		if err == nil {
			if i > 0 {
				fmt.Fprintf(os.Stderr,
					"[sky.webview] port %d is in use, so the bundled client is served on %d; "+
						"its saved state starts fresh on this port\n", first, port)
			}
			return ln, nil
		}
		lastErr = err
	}
	return nil, fmt.Errorf("Webview.bundled: no free loopback port from %d (%d tried): %v",
		first, webviewBundlePortTries, lastErr)
}

// webviewBundleDir finds the bundled client folder `dir`: an absolute path as
// it is, else beside the executable, else in a macOS .app's Resources.
func webviewBundleDir(dir string) (string, error) {
	if filepath.IsAbs(dir) {
		return dir, webviewBundleHasIndex(dir)
	}
	exe, err := os.Executable()
	if err != nil {
		return "", fmt.Errorf("Webview.bundled: locate the executable: %v", err)
	}
	if r, err := filepath.EvalSymlinks(exe); err == nil {
		exe = r
	}
	base := filepath.Dir(exe)
	tried := []string{
		filepath.Join(base, dir),
		filepath.Join(base, "..", "Resources", dir),
	}
	for _, c := range tried {
		if webviewBundleHasIndex(c) == nil {
			return c, nil
		}
	}
	return "", fmt.Errorf("Webview.bundled: the bundled client is missing: no %s/index.html in %s",
		dir, strings.Join(tried, " or "))
}

func webviewBundleHasIndex(dir string) error {
	st, err := os.Stat(filepath.Join(dir, "index.html"))
	if err != nil || st.IsDir() {
		return fmt.Errorf("Webview.bundled: no index.html in %s", dir)
	}
	return nil
}

// webviewBundleMIME is the Content-Type of a bundled file. The wasm must be
// application/wasm, or WebAssembly.instantiateStreaming refuses it.
func webviewBundleMIME(name string) string {
	ext := strings.ToLower(path.Ext(name))
	switch ext {
	case ".wasm":
		return "application/wasm"
	case ".html", ".htm":
		return "text/html; charset=utf-8"
	case ".js", ".mjs":
		return "text/javascript; charset=utf-8"
	case ".css":
		return "text/css; charset=utf-8"
	case ".json", ".map":
		return "application/json"
	case ".svg":
		return "image/svg+xml"
	}
	if t := mime.TypeByExtension(ext); t != "" {
		return t
	}
	return "application/octet-stream"
}

// webviewBundleHandler serves the bundled client in `root`. A path with no
// file and no extension is a client route and gets index.html; a missing
// asset is 404; a path that leaves `root` is refused; only GET and HEAD are
// answered (there is no server). Every answer carries the strict
// Content-Security-Policy and nosniff (securityHeaders).
func webviewBundleHandler(root string) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		securityHeaders(w.Header())
		w.Header().Set("Cache-Control", "no-cache")
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			http.Error(w, "the bundled client has no server", http.StatusMethodNotAllowed)
			return
		}
		var parts []string
		for _, p := range strings.Split(r.URL.Path, "/") {
			switch {
			case p == "":
				continue
			case p == "." || p == ".." || strings.ContainsAny(p, "\\\x00"):
				http.Error(w, "forbidden", http.StatusForbidden)
				return
			}
			parts = append(parts, p)
		}
		rel := "index.html"
		if len(parts) > 0 {
			rel = strings.Join(parts, "/")
		}
		if !filepath.IsLocal(rel) {
			http.Error(w, "forbidden", http.StatusForbidden)
			return
		}
		// Every open goes through the os.Root of the folder, so no path (and
		// no symlink inside it) reaches a file outside the bundle.
		dir, err := os.OpenRoot(root)
		if err != nil {
			http.Error(w, "the bundled client is missing", http.StatusNotFound)
			return
		}
		defer dir.Close()
		st, err := dir.Stat(rel)
		if err == nil && st.IsDir() {
			rel += "/index.html"
			st, err = dir.Stat(rel)
		}
		if err != nil {
			if len(parts) > 0 && strings.Contains(parts[len(parts)-1], ".") {
				fmt.Fprintf(os.Stderr, "[sky.webview] bundled client: 404 %s\n", r.URL.Path)
				http.Error(w, "not found", http.StatusNotFound)
				return
			}
			rel = "index.html"
		}
		f, err := dir.Open(rel)
		if err != nil {
			http.Error(w, "not found", http.StatusNotFound)
			return
		}
		defer f.Close()
		st, err = f.Stat()
		if err != nil || st.IsDir() {
			http.Error(w, "not found", http.StatusNotFound)
			return
		}
		w.Header().Set("Content-Type", webviewBundleMIME(rel))
		http.ServeContent(w, r, "", st.ModTime(), f)
	})
}

// webviewBundleExternalJS keeps the window on the bundled client: a click on
// a link to another origin, or a window.open of one, opens it in the system
// browser through __skyOpenExternal, never in the window, so no other page
// reaches the native bridge.
const webviewBundleExternalJS = `(function () {
  var own = location.origin;
  function external(href) {
    try {
      var u = new URL(href, location.href);
      if (u.origin === own) return false;
      if (u.protocol === "http:" || u.protocol === "https:" || u.protocol === "mailto:") {
        if (window.__skyOpenExternal) window.__skyOpenExternal(u.href);
      }
      return true;
    } catch (e) { return false; }
  }
  document.addEventListener("click", function (e) {
    var a = e.target && e.target.closest ? e.target.closest("a[href]") : null;
    if (a && external(a.href)) { e.preventDefault(); e.stopImmediatePropagation(); }
  }, true);
  var open = window.open;
  window.open = function (href) {
    if (href && external(String(href))) return null;
    return open.apply(window, arguments);
  };
})();`

// webviewBundleExternalOK reports whether the shell may hand `href` to the
// system: an absolute http, https or mailto address and nothing else.
func webviewBundleExternalOK(href string) bool {
	l := strings.ToLower(strings.TrimSpace(href))
	if strings.ContainsAny(l, "\x00\r\n") {
		return false
	}
	return strings.HasPrefix(l, "https://") || strings.HasPrefix(l, "http://") ||
		strings.HasPrefix(l, "mailto:")
}
