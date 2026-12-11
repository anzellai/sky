//go:build sky_passkey && !js

package rt

// passkey_client.go — the browser half of Std.Auth.Passkey (#411).
//
// /_sky/passkey.js registers the widget island "sky-passkey". The app
// renders `Passkey.island id` (a `Ui.island` of that name) and loads the
// script with `<script src="/_sky/passkey.js" defer>`; both work on Sky.Live
// and Sky.Spa under `script-src 'self'` (no inline script, no eval).
//
// Commands (Cmd.toIsland id "create" | "get" { challenge, options }): the
// script decodes the options the server made (base64url to bytes), calls
// navigator.credentials.create / get, and sends the island event
// "passkey" with { challenge, ok: true, response } (the credential as the
// JSON the server reads) or { challenge, ok: false, error } (the DOMException
// name: NotAllowedError when the user cancelled, NotSupportedError, …).

import "net/http"

// passkeyClientPath is where the runtime serves the script.
const passkeyClientPath = "/_sky/passkey.js"

const passkeyClientJS = `(function () {
  "use strict";
  function toBytes(s) {
    s = String(s).replace(/-/g, "+").replace(/_/g, "/");
    while (s.length % 4) { s += "="; }
    var bin = atob(s), out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) { out[i] = bin.charCodeAt(i); }
    return out.buffer;
  }
  function toB64u(buf) {
    var bytes = new Uint8Array(buf), bin = "";
    for (var i = 0; i < bytes.length; i++) { bin += String.fromCharCode(bytes[i]); }
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }
  function creationOptions(o) {
    var p = o.publicKey;
    p.challenge = toBytes(p.challenge);
    p.user.id = toBytes(p.user.id);
    (p.excludeCredentials || []).forEach(function (c) { c.id = toBytes(c.id); });
    return { publicKey: p };
  }
  function requestOptions(o) {
    var p = o.publicKey;
    p.challenge = toBytes(p.challenge);
    (p.allowCredentials || []).forEach(function (c) { c.id = toBytes(c.id); });
    return { publicKey: p };
  }
  function credentialJSON(c) {
    var r = c.response, out = {
      id: c.id, rawId: toB64u(c.rawId), type: c.type,
      authenticatorAttachment: c.authenticatorAttachment || undefined,
      clientExtensionResults: c.getClientExtensionResults ? c.getClientExtensionResults() : {},
      response: { clientDataJSON: toB64u(r.clientDataJSON) }
    };
    if (r.attestationObject) {
      out.response.attestationObject = toB64u(r.attestationObject);
      if (r.getTransports) { out.response.transports = r.getTransports(); }
    } else {
      out.response.authenticatorData = toB64u(r.authenticatorData);
      out.response.signature = toB64u(r.signature);
      if (r.userHandle) { out.response.userHandle = toB64u(r.userHandle); }
    }
    return JSON.stringify(out);
  }
  function register() {
    window.Sky.island("sky-passkey", {
      mount: function (el, props, send) { this.send = send; },
      update: function () {},
      command: function (name, payload) {
        var send = this.send, challenge = payload && payload.challenge;
        var fail = function (e) {
          send("passkey", { challenge: challenge, ok: false, error: (e && e.name) || "Error" });
        };
        if (!window.PublicKeyCredential || !navigator.credentials) { fail({ name: "NotSupportedError" }); return; }
        var options;
        try { options = JSON.parse(payload.options); } catch (e) { fail({ name: "SyntaxError" }); return; }
        var call = name === "create"
          ? navigator.credentials.create(creationOptions(options))
          : navigator.credentials.get(requestOptions(options));
        call.then(function (c) {
          send("passkey", { challenge: challenge, ok: true, response: credentialJSON(c) });
        }, fail);
      },
      destroy: function () {}
    });
  }
  if (window.Sky && window.Sky.island) { register(); }
  else { document.addEventListener("DOMContentLoaded", register); }
})();
`

// mountPasskeyClient serves /_sky/passkey.js on every Sky server.
func mountPasskeyClient(mux *http.ServeMux) {
	safeMount(mux, passkeyClientPath, servePasskeyClient)
}

func servePasskeyClient(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet && r.Method != http.MethodHead {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	h := w.Header()
	h.Set("Content-Type", "text/javascript; charset=utf-8")
	h.Set("Cache-Control", "no-cache")
	h.Set("X-Content-Type-Options", "nosniff")
	h.Set("ETag", passkeyClientETag)
	if r.Header.Get("If-None-Match") == passkeyClientETag {
		w.WriteHeader(http.StatusNotModified)
		return
	}
	if r.Method == http.MethodHead {
		return
	}
	_, _ = w.Write([]byte(passkeyClientJS))
}

var passkeyClientETag = func() string {
	return `"` + authKeyHash("passkey.js", passkeyClientJS)[:32] + `"`
}()
