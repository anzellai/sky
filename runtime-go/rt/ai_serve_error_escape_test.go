package rt

import (
	"net/http/httptest"
	"strings"
	"testing"
)

// A model name from the request comes back in a JSON error. It stays JSON:
// the type is application/json with nosniff, and < > & are escaped.
func TestAiServeErrorEchoesTheModelAsEscapedJSON(t *testing.T) {
	rec := httptest.NewRecorder()
	aiServeError(rec, 503, "unavailable", "`"+`<script>alert(1)</script>&`+"` was unloaded; retry")
	if ct := rec.Header().Get("Content-Type"); ct != "application/json" {
		t.Errorf("Content-Type = %q", ct)
	}
	if rec.Header().Get("X-Content-Type-Options") != "nosniff" {
		t.Error("no nosniff")
	}
	body := rec.Body.String()
	if strings.Contains(body, "<script>") || !strings.Contains(body, `\u003cscript\u003e`) || !strings.Contains(body, `\u0026`) {
		t.Errorf("the model name is not escaped: %s", body)
	}
}
