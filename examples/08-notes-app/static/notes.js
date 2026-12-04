// SkyNotes: renders Markdown with marked (loaded from cdn.jsdelivr.net, which
// the app's Content-Security-Policy allows: Main.sky `Csp.allowScripts`).
// A same-origin file, not an inline <script>: Sky sends a strict policy
// (`script-src 'self'`) by default, which refuses inline script.
(function () {
  function start() {
    var raw = document.getElementById('raw-md');
    var out = document.getElementById('rendered');
    if (raw && out) {
      out.innerHTML = marked.parse(raw.value);
    }
    var editor = document.getElementById('editor');
    var preview = document.getElementById('preview');
    if (editor && preview) {
      var update = function () { preview.innerHTML = marked.parse(editor.value); };
      editor.addEventListener('input', update);
      update();
    }
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start);
  } else {
    start();
  }
})();
