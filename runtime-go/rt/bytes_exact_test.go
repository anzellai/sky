//go:build !js

package rt

// Sky.Core.Bytes keeps invalid UTF-8 byte for byte. A Bytes value is a Go
// string whose bytes need not be UTF-8 (a key, a nonce, a signature, a file);
// any step that decoded it as text would replace a bad sequence with U+FFFD
// and silently change a key or a signature.

import (
	"bytes"
	"testing"
)

var invalidUTF8 = string([]byte{0xff, 0xfe, 0x00, 0xc3, 0x28, 0xa0, 0xa1, 0xe2, 0x28, 0xa1, 0xf0, 0x90, 0x28, 0xbc, 0x80})

func TestBytesKeepInvalidUtf8Exact(t *testing.T) {
	// concat (Bytes.append is String.append)
	if got := String_append(invalidUTF8, invalidUTF8).(string); got != invalidUTF8+invalidUTF8 {
		t.Fatalf("append changed the bytes: % x", got)
	}
	if got := String_appendT(invalidUTF8, "\x80"); got != invalidUTF8+"\x80" {
		t.Fatalf("typed append changed the bytes: % x", got)
	}
	// slice
	if got := Bytes_slice(1, 5, invalidUTF8).(string); got != invalidUTF8[1:5] {
		t.Fatalf("slice changed the bytes: % x", got)
	}
	if got := Bytes_slice(-3, -1, invalidUTF8).(string); got != invalidUTF8[len(invalidUTF8)-3:len(invalidUTF8)-1] {
		t.Fatalf("negative slice changed the bytes: % x", got)
	}
	if n := Bytes_length(invalidUTF8).(int); n != len(invalidUTF8) {
		t.Fatalf("length counted %d, want %d bytes", n, len(invalidUTF8))
	}
	// base64 round trip
	b64 := Bytes_toBase64(invalidUTF8).(string)
	m := Bytes_fromBase64(b64).(SkyMaybe[any])
	if m.Tag != 0 || !bytes.Equal([]byte(m.JustValue.(string)), []byte(invalidUTF8)) {
		t.Fatalf("base64 round trip changed the bytes: %+v", m)
	}
	// hex round trip
	hx := Bytes_toHex(invalidUTF8).(string)
	m = Bytes_fromHex(hx).(SkyMaybe[any])
	if m.Tag != 0 || m.JustValue.(string) != invalidUTF8 {
		t.Fatalf("hex round trip changed the bytes: %+v", m)
	}
	// toString refuses invalid UTF-8 instead of repairing it
	if Bytes_toString(invalidUTF8).(SkyMaybe[any]).Tag != 1 {
		t.Fatal("Bytes.toString must answer Nothing for invalid UTF-8, never a repaired string")
	}
}
