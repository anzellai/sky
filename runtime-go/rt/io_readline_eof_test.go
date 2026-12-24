package rt

import (
	"bufio"
	"strings"
	"testing"
)

// #450: Io.readLineMaybe tells end of input apart from an empty line:
// Just line for each line (a last line with no newline included), Nothing at
// end of input and on every later call. Io.readLine keeps its old answer
// (Ok "" at end of input).
func TestIoReadLineMaybeReportsEndOfInput(t *testing.T) {
	saved := stdinReader
	defer func() { stdinReader = saved }()
	stdinReader = bufio.NewReader(strings.NewReader("a\n\r\n\nlast"))
	want := []SkyMaybe[any]{Just[any]("a"), Just[any](""), Just[any](""), Just[any]("last"), Nothing[any](), Nothing[any]()}
	for i, w := range want {
		r := Io_readLineMaybe(struct{}{}).(func() any)().(SkyResult[any, any])
		if r.Tag != 0 {
			t.Fatalf("call %d: Err %+v", i, r)
		}
		got := r.OkValue.(SkyMaybe[any])
		if got.Tag != w.Tag || (got.Tag == 0 && got.JustValue != w.JustValue) {
			t.Fatalf("call %d: %+v, want %+v", i, got, w)
		}
	}
	// readLine is unchanged: Ok "" at end of input.
	stdinReader = bufio.NewReader(strings.NewReader(""))
	r := Io_readLine(struct{}{}).(func() any)().(SkyResult[any, any])
	if r.Tag != 0 || r.OkValue != "" {
		t.Fatalf("readLine at end of input: %+v", r)
	}
}
