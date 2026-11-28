package rt

import (
	"errors"
	"strings"
	"testing"
)

// #348: an empty on-device answer is a typed EngineFailed failure, never an
// Ok the Provider passes on as a ChatResponse with no text.
func TestAiDeviceCheckAnswerRefusesAnEmptyAnswer(t *testing.T) {
	refused := []struct{ name, path, out, want string }{
		{"empty body", "/chat/completions", "", "answered with an empty body"},
		{"blank body", "/@root/tokenize", "  \n", "answered with an empty body"},
		{"no choice", "/chat/completions", `{"choices":[],"usage":{"completion_tokens":0}}`, "answered with no choice"},
		{"empty content", "/chat/completions",
			`{"choices":[{"message":{"role":"assistant","content":""},"finish_reason":"stop"}],"usage":{"completion_tokens":0}}`,
			"returned an empty answer (finish reason stop, 0 completion tokens)"},
		{"blank content", "/chat/completions",
			`{"choices":[{"message":{"role":"assistant","content":"  "},"finish_reason":"length"}],"usage":{"completion_tokens":32}}`,
			"returned an empty answer (finish reason length, 32 completion tokens)"},
		{"null content", "/chat/completions",
			`{"choices":[{"message":{"role":"assistant","content":null}}]}`,
			"returned an empty answer (finish reason none, 0 completion tokens)"},
	}
	for _, c := range refused {
		err := aiDeviceCheckAnswer("native", c.path, c.out)
		var f *aiFailure
		if !errors.As(err, &f) {
			t.Fatalf("%s: want a typed failure, got %v", c.name, err)
		}
		if f.code != aiEngineFailed {
			t.Errorf("%s: code %s, want EngineFailed", c.name, f.code)
		}
		if !strings.Contains(f.msg, c.want) || !strings.Contains(f.msg, "(native)") {
			t.Errorf("%s: message %q does not name %q and the engine", c.name, f.msg, c.want)
		}
		if len(f.attrs) != 1 || f.attrs[0][0] != "reason" || f.attrs[0][1] != f.msg {
			t.Errorf("%s: attrs %v, want the reason", c.name, f.attrs)
		}
	}

	accepted := []struct{ name, path, out string }{
		{"text", "/chat/completions", `{"choices":[{"message":{"content":"Paris."},"finish_reason":"stop"}]}`},
		{"tool call", "/chat/completions", `{"choices":[{"message":{"content":"","tool_calls":[{"id":"1"}]}}]}`},
		{"other path", "/@root/tokenize", `{"tokens":[]}`},
		// Not JSON: the Provider's decoder fails it as a typed decode error.
		{"not json", "/chat/completions", `<html>`},
	}
	for _, c := range accepted {
		if err := aiDeviceCheckAnswer("native", c.path, c.out); err != nil {
			t.Errorf("%s: refused: %v", c.name, err)
		}
	}
}

func TestAiDeviceCheckStreamEventRefusesAnEmptyFinish(t *testing.T) {
	for _, ev := range []string{
		"",
		`{"done":true,"body":""}`,
		`{"done":true,"body":"{\"choices\":[{\"message\":{\"content\":\"\"}}]}"}`,
	} {
		var f *aiFailure
		if err := aiDeviceCheckStreamEvent("worker", ev); !errors.As(err, &f) || f.code != aiEngineFailed {
			t.Errorf("%q: want EngineFailed, got %v", ev, err)
		}
	}
	for _, ev := range []string{
		`{"delta":""}`,
		`{"delta":"Par"}`,
		`{"done":true,"body":"{\"choices\":[{\"message\":{\"content\":\"Paris.\"}}]}"}`,
	} {
		if err := aiDeviceCheckStreamEvent("worker", ev); err != nil {
			t.Errorf("%q: refused: %v", ev, err)
		}
	}
}
