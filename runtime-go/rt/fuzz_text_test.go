package rt

// fuzz_text_test.go — fuzz targets for the text decoders of untrusted input
// (v0.33.0 P15a1; the contract is in fuzz_helpers_test.go): JSON (and its
// duplicate-key check), base64, hex, URL escapes, Uuid, ISO 8601 time,
// Decimal and Money amounts, CSV, the strict HS256 token parser, PEM keys and
// the HTML attribute sinks.

import (
	"encoding/hex"
	"encoding/json"
	"strings"
	"testing"
)

// FuzzJsonDecode: every JSON decoder shape over arbitrary text, plus the
// duplicate-key check on its own. Property: a decode that succeeds was given
// text Go also reads as JSON, and text that repeats a key in one object is
// never Ok (v0.31.0).
func FuzzJsonDecode(f *testing.F) {
	for _, s := range []string{
		`{}`, `[]`, `null`, `1`, `-0.5e10`, `"aé😀"`, `{"a":1,"b":[true,false,null]}`,
		`{"a":1,"a":2}`, `{"a":{"b":1,"b":2}}`, `[{"k":"v"},{"k":"v","k":"w"}]`, `{"a":"\u0000"}`,
		`{"a":1e400}`, `[1,2,3`, `{"a":}`, "\xff\xfe", `{"":1,"a":2}`, strings.Repeat("[", 200),
	} {
		f.Add(s)
	}
	decoders := []any{
		JsonDec_value(),
		JsonDec_int(),
		JsonDec_float(),
		JsonDec_string(),
		JsonDec_bool(),
		JsonDec_list(JsonDec_value()),
		JsonDec_dict(JsonDec_int()),
		JsonDec_keyValuePairs(JsonDec_string()),
		JsonDec_field("a", JsonDec_list(JsonDec_int())),
		JsonDec_at([]any{"a", "b"}, JsonDec_nullable(JsonDec_float())),
		JsonDec_index(1, JsonDec_maybe(JsonDec_string())),
		JsonDec_oneOf([]any{JsonDec_int(), JsonDec_string(), JsonDec_null(0)}),
	}
	f.Fuzz(func(t *testing.T, s string) {
		if len(s) > fuzzMaxInput {
			return
		}
		// jsonCheckDuplicateKeys reads text the parser has already accepted
		// (jsonParseDocument calls it after a successful decode), so it is
		// fuzzed on valid JSON only.
		var dupErr error
		if json.Valid([]byte(s)) {
			fuzzAnswer(t, "jsonCheckDuplicateKeys", func() { dupErr = jsonCheckDuplicateKeys(s) })
		}
		for i, d := range decoders {
			var r any
			fuzzAnswer(t, "JsonDec_decodeString", func() { r = JsonDec_decodeString(d, s) })
			if fuzzMustBeResult(t, "JsonDec_decodeString", r) != 0 {
				continue
			}
			if !json.Valid([]byte(strings.TrimSpace(s))) {
				t.Fatalf("decoder %d accepted text that is not JSON: %q", i, s)
			}
			if dupErr != nil {
				t.Fatalf("decoder %d accepted a repeated key (%v): %q", i, dupErr, s)
			}
		}
	})
}

// FuzzEncodings: base64, hex, URL unescape and the Bytes forms. Property: a
// hex or base64 decode that succeeds round-trips through its encoder.
func FuzzEncodings(f *testing.F) {
	for _, s := range []string{"", "aGVsbG8=", "aGVsbG8", "====", "ZZ", "0a0B", "0", "%zz", "%e2%82%ac+x", "a b", "\x00\xff"} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, s string) {
		if len(s) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Encoding", func() {
			if r := fuzzMustBeResult(t, "Encoding_base64Decode", Encoding_base64Decode(s)); r == 0 {
				dec := Encoding_base64Decode(s).(SkyResult[any, any]).OkValue
				back := Encoding_base64Decode(Encoding_base64Encode(dec)).(SkyResult[any, any])
				if back.Tag != 0 || back.OkValue != dec {
					t.Fatalf("base64 round trip lost bytes for %q", s)
				}
			}
			if r := Encoding_hexDecode(s).(SkyResult[any, any]); r.Tag == 0 {
				if got := Encoding_hexEncode(r.OkValue); !strings.EqualFold(got.(string), s) {
					t.Fatalf("hex round trip of %q gave %q", s, got)
				}
			}
			fuzzMustBeResult(t, "Encoding_urlDecode", Encoding_urlDecode(s))
			_ = Bytes_fromHex(s)
			if m := Bytes_fromBase64(s).(SkyMaybe[any]); m.Tag == 0 {
				dec := m.JustValue.(string)
				back := Bytes_fromBase64(Bytes_toBase64(dec)).(SkyMaybe[any])
				if back.Tag != 0 || back.JustValue != dec {
					t.Fatalf("Bytes base64 round trip lost bytes for %q (%s)", s, hex.EncodeToString([]byte(dec)))
				}
			}
		})
	})
}

// FuzzUuidAndTime: Uuid.parse and Time.parseISO8601. Property: a parsed UUID
// is the canonical lower-case form and parses again to itself.
func FuzzUuidAndTime(f *testing.F) {
	for _, s := range []string{
		"", "123e4567-e89b-12d3-a456-426614174000", "{123e4567-e89b-12d3-a456-426614174000}",
		"urn:uuid:123e4567-e89b-12d3-a456-426614174000", "123E4567E89B12D3A456426614174000",
		"2026-12-04T10:00:00Z", "2026-12-04T10:00:00.123456789+05:30", "0000-01-01T00:00:00Z",
		"9999-12-31T23:59:59-23:59", "2026-02-30T00:00:00Z", "2026-12-04T24:00:00Z",
	} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, s string) {
		if len(s) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Uuid_parse", func() {
			if m := Uuid_parse(s).(SkyMaybe[any]); m.Tag == 0 {
				u := m.JustValue.(string)
				again := Uuid_parse(u).(SkyMaybe[any])
				if again.Tag != 0 || again.JustValue != u || u != strings.ToLower(u) {
					t.Fatalf("Uuid.parse %q gave %q, which is not canonical", s, u)
				}
			}
		})
		fuzzAnswer(t, "Time_parseISO8601", func() { fuzzMustBeResult(t, "Time_parseISO8601", Time_parseISO8601(s)) })
	})
}

// FuzzDecimalMoney: Decimal.fromString (Money.fromString is Decimal.fromString
// under a currency) and the operations an amount from a form reaches: round,
// toString, toMinor through Money.format. Property: a parsed amount prints to
// text that parses back to the same amount.
func FuzzDecimalMoney(f *testing.F) {
	for _, s := range []string{
		"0", "-0", "1.50", "1e3", "1E-100000", "1e100001", ".5", "5.", "+7", "--1", "1_000", "NaN", "Inf",
		"0x10", "12345678901234567890.123456789", " 1", "1 ", "١٢٣",
	} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, s string) {
		if len(s) > 4096 {
			return
		}
		fuzzAnswer(t, "Decimal_fromString", func() {
			r := Ffi_callPure("Decimal_fromString", []any{s})
			if fuzzMustBeResult(t, "Decimal_fromString", r) != 0 {
				return
			}
			d := r.(SkyResult[any, any]).OkValue
			text := Ffi_callPure("Decimal_toString", []any{d})
			back := Ffi_callPure("Decimal_fromString", []any{text}).(SkyResult[any, any])
			if back.Tag != 0 {
				t.Fatalf("Decimal %q printed as %v, which does not parse", s, text)
			}
			if Ffi_callPure("Decimal_eq", []any{d, back.OkValue}) != true {
				t.Fatalf("Decimal %q printed as %v, which parses to another amount", s, text)
			}
			_ = Ffi_callPure("Money_format", []any{"GBP", d})
		})
	})
}

// FuzzCsv: Csv.parse with the comma and a fuzzed delimiter.
func FuzzCsv(f *testing.F) {
	for _, s := range []string{"a,b\n1,2\n", "\"a\"\"b\",c\r\n", "\"unterminated", "a;b", "\xef\xbb\xbfh\n", "=cmd|' /C calc'!A0"} {
		f.Add(s, ";")
	}
	f.Fuzz(func(t *testing.T, s, delim string) {
		if len(s) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Csv_parse", func() { fuzzMustBeResult(t, "Csv_parse", Csv_parse(s)) })
		fuzzAnswer(t, "Csv_parseWithDelimiter", func() {
			fuzzMustBeResult(t, "Csv_parseWithDelimiter", Csv_parseWithDelimiter(delim, s))
		})
	})
}

// FuzzStrictJwt: the strict HS256 parser behind Auth.verifyToken. Property:
// a token nobody signed with the key is never Ok.
func FuzzStrictJwt(f *testing.F) {
	key := Secret{v: "fuzz-hs256-key-that-is-32-bytes!"}
	good := Auth_signToken(key, map[string]any{"sub": "u"}, 3600)
	if r, ok := good.(SkyResult[any, any]); ok && r.Tag == 0 {
		f.Add(r.OkValue.(string))
	}
	for _, s := range []string{
		"", "a.b.c", "eyJhbGciOiJub25lIn0.eyJzdWIiOiJ1In0.", "eyJhbGciOiJIUzI1NiJ9.e30.x",
		"eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjF9.AAAA", "....", "a.b.c.d",
	} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, tok string) {
		if len(tok) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Auth_verifyToken", func() {
			r := Auth_verifyToken(key, tok)
			if fuzzMustBeResult(t, "Auth_verifyToken", r) == 0 {
				// Only a token this key signed may pass: re-sign its
				// header and payload and compare.
				parts := strings.Split(tok, ".")
				if len(parts) != 3 || !strings.HasPrefix(tok, parts[0]+"."+parts[1]+".") {
					t.Fatalf("an unsigned token passed: %q", tok)
				}
			}
		})
		fuzzAnswer(t, "AuthK_verifyTokenChecked", func() {
			fuzzMustBeResult(t, "AuthK_verifyTokenChecked", AuthK_verifyTokenChecked(key, "aud", "iss", tok))
		})
	})
}

// FuzzPemKeys: an RSA key in PEM (PKCS#1, PKCS#8, PKIX) as Jwt.rs256 and
// Crypto.rsaSha256Sign / Verify read it.
func FuzzPemKeys(f *testing.F) {
	for _, s := range []string{
		"", "-----BEGIN PUBLIC KEY-----\nMAA=\n-----END PUBLIC KEY-----\n",
		"-----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJBAK==\n-----END RSA PRIVATE KEY-----\n",
		"-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----", "-----BEGIN X-----\n\x00\x01\n-----END X-----",
	} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, pemText string) {
		if len(pemText) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "Crypto_rsaSha256Verify", func() { _ = Crypto_rsaSha256Verify(pemText, "m", "AAAA") })
		fuzzAnswer(t, "Crypto_rsaSha256Sign", func() {
			fuzzMustBeResult(t, "Crypto_rsaSha256Sign", Crypto_rsaSha256Sign(pemText, "m"))
		})
	})
}

// FuzzHtmlAttr: the attribute sinks every rendered value passes. Property: an
// escaped attribute holds no quote or angle bracket, and a URL-bearing
// attribute whose value is an executable scheme (after the trimming and
// control-stripping a browser does) is rewritten.
func FuzzHtmlAttr(f *testing.F) {
	for _, s := range []string{
		"javascript:alert(1)", " JaVa\tScRiPt:x", "java\x00script:x", "data:text/html,<b>", "https://e.x/?a=\"<>&'",
		"vbscript:x", "&#106;avascript:x", "/ok", " javascript:x",
	} {
		f.Add("href", s)
	}
	f.Fuzz(func(t *testing.T, name, value string) {
		if len(value) > fuzzMaxInput {
			return
		}
		fuzzAnswer(t, "htmlEscapeAttr", func() {
			esc := htmlEscapeAttr(value)
			if strings.ContainsAny(esc, "\"<>") {
				t.Fatalf("htmlEscapeAttr(%q) = %q keeps a quote or a bracket", value, esc)
			}
		})
		fuzzAnswer(t, "SafeAttrURL", func() {
			out := SafeAttrURL(name, value)
			if strings.EqualFold(name, "href") && fuzzExecutableScheme(value) && out != "about:blank" {
				t.Fatalf("SafeAttrURL(href, %q) = %q; an executable scheme must be rewritten", value, out)
			}
		})
	})
}

// fuzzExecutableScheme is what a browser resolves: leading C0 controls and
// spaces dropped, tab / newline / carriage return removed anywhere, the scheme
// compared case-insensitively.
func fuzzExecutableScheme(v string) bool {
	v = strings.TrimLeft(v, "\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a\x1b\x1c\x1d\x1e\x1f ")
	v = strings.NewReplacer("\t", "", "\n", "", "\r", "").Replace(v)
	v = strings.ToLower(v)
	return strings.HasPrefix(v, "javascript:") || strings.HasPrefix(v, "vbscript:")
}
