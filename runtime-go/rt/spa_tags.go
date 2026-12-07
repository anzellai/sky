package rt

// spa_tags.go — the value hash and the tag MAC of Sky.Spa signed values
// (v0.33.0, docs/skyspa/auto-split.md §30).
//
// A model field that only server code writes (or that a client arm fills
// with a server value as is) is a SIGNED field. The server answers each such
// value with a tag: a MAC over the value's canonical hash, the build, the
// signed session id, the page and the version of the value in that page.
// The client keeps the tag in memory and sends it back with the value. The
// server checks the tag before it overlays the value on the model, so a
// value the server did not send is refused (400), and a value the server has
// since replaced is refused as stale (409).
//
// This file has no build tag: the same canonical hash runs in the native
// backend and in the wasm client (the client needs it from P2 on, for the
// Merkle witnesses of carried values; noisewasm/tags_js_test.go proves the
// two builds agree).
//
// The canonical value hash (root):
//
//   - the value is first encoded with Codec.auto (the generated code does
//     that, after a decode on the server, so two encodings of one value give
//     one text), then re-encoded here: object keys sorted (a Dict and a
//     record), numbers as written, strings with no HTML escaping, no spaces;
//   - a JSON array (a List, an Array, a Set) is a Merkle tree over its
//     elements, RFC 6962 style: leaf H(0x00 || element), node
//     H(0x01 || left || right), the split at the largest power of two below
//     the count, and the empty list H(0x02);
//   - any other value (a scalar, a record, a union value) is H(0x03 || bytes).
//
// H is SHA-256. The tag is HMAC-SHA256 truncated to 16 bytes over
// ("sky-spa-tag/1", buildId (16 bytes), the session id (u16 length, then the
// bytes; empty with no session), pageId (16 bytes), sourceId (u16), version
// (u64), root (32 bytes)), all integers big-endian.

import (
	"bytes"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/binary"
	"encoding/json"
	"errors"
	"hash"
	"sort"
	"strings"
	"unicode/utf8"
)

// spaTagLen is the length of a tag in bytes (a truncated HMAC-SHA256).
const spaTagLen = 16

// spaTagDomain separates a tag MAC from every other MAC under the same key.
const spaTagDomain = "sky-spa-tag/1"

// errSpaRootInvalid: the value's JSON did not parse, so it has no root.
var errSpaRootInvalid = errors.New("spa tag: the value is not valid JSON")

// spaCanonicalJSON re-encodes JSON text in the canonical form: object keys
// sorted, no whitespace, numbers as written, no HTML escaping. A duplicate
// object key is refused: the decoders refuse one too, and one canonical form
// must not stand for two different values. A hand-written scanner (the
// reference with encoding/json is spa_tags_test.go's spaCanonicalJSONRef, and
// a fuzz test holds the two equal): the root runs on every signed value of
// every RPC.
func spaCanonicalJSON(raw []byte) ([]byte, error) {
	StackGuard()
	p := spaCanon{b: raw}
	p.ws()
	out, err := p.value(nil, 0)
	if err != nil {
		return nil, err
	}
	p.ws()
	if p.i != len(p.b) {
		return nil, errSpaRootInvalid // trailing data
	}
	return out, nil
}

// spaCanonMaxDepth bounds the nesting the scanner follows.
const spaCanonMaxDepth = 512

type spaCanon struct {
	b []byte
	i int
}

func (p *spaCanon) ws() {
	for p.i < len(p.b) {
		switch p.b[p.i] {
		case ' ', '\t', '\n', '\r':
			p.i++
		default:
			return
		}
	}
}

type spaMember struct {
	key string
	kc  []byte
	vc  []byte
}

// value appends the canonical form of the value at p.i to out.
func (p *spaCanon) value(out []byte, depth int) ([]byte, error) {
	StackGuard()
	if depth > spaCanonMaxDepth || p.i >= len(p.b) {
		return nil, errSpaRootInvalid
	}
	switch c := p.b[p.i]; {
	case c == '{':
		p.i++
		var ms []spaMember
		p.ws()
		if p.i < len(p.b) && p.b[p.i] == '}' {
			p.i++
			return append(out, '{', '}'), nil
		}
		for {
			p.ws()
			if p.i >= len(p.b) || p.b[p.i] != '"' {
				return nil, errSpaRootInvalid
			}
			key, kc, err := p.str()
			if err != nil {
				return nil, err
			}
			p.ws()
			if p.i >= len(p.b) || p.b[p.i] != ':' {
				return nil, errSpaRootInvalid
			}
			p.i++
			p.ws()
			vc, err := p.value(nil, depth+1)
			if err != nil {
				return nil, err
			}
			ms = append(ms, spaMember{key: key, kc: kc, vc: vc})
			p.ws()
			if p.i >= len(p.b) {
				return nil, errSpaRootInvalid
			}
			if p.b[p.i] == ',' {
				p.i++
				continue
			}
			if p.b[p.i] != '}' {
				return nil, errSpaRootInvalid
			}
			p.i++
			break
		}
		sort.Slice(ms, func(a, b int) bool { return ms[a].key < ms[b].key })
		out = append(out, '{')
		for j, m := range ms {
			if j > 0 {
				if ms[j-1].key == m.key {
					return nil, errors.New("spa tag: the value repeats the key " + m.key)
				}
				out = append(out, ',')
			}
			out = append(out, m.kc...)
			out = append(out, ':')
			out = append(out, m.vc...)
		}
		return append(out, '}'), nil
	case c == '[':
		p.i++
		out = append(out, '[')
		p.ws()
		if p.i < len(p.b) && p.b[p.i] == ']' {
			p.i++
			return append(out, ']'), nil
		}
		for first := true; ; first = false {
			p.ws()
			if !first {
				out = append(out, ',')
			}
			var err error
			if out, err = p.value(out, depth+1); err != nil {
				return nil, err
			}
			p.ws()
			if p.i >= len(p.b) {
				return nil, errSpaRootInvalid
			}
			if p.b[p.i] == ',' {
				p.i++
				continue
			}
			if p.b[p.i] != ']' {
				return nil, errSpaRootInvalid
			}
			p.i++
			return append(out, ']'), nil
		}
	case c == '"':
		_, sc, err := p.str()
		if err != nil {
			return nil, err
		}
		return append(out, sc...), nil
	case c == 't':
		return p.lit(out, "true")
	case c == 'f':
		return p.lit(out, "false")
	case c == 'n':
		return p.lit(out, "null")
	case c == '-' || (c >= '0' && c <= '9'):
		start := p.i
		if err := p.number(); err != nil {
			return nil, err
		}
		return append(out, p.b[start:p.i]...), nil
	}
	return nil, errSpaRootInvalid
}

func (p *spaCanon) lit(out []byte, word string) ([]byte, error) {
	if !bytes.HasPrefix(p.b[p.i:], []byte(word)) {
		return nil, errSpaRootInvalid
	}
	p.i += len(word)
	return append(out, word...), nil
}

// number checks the JSON number grammar at p.i and moves past it.
func (p *spaCanon) number() error {
	StackGuard()
	b, i := p.b, p.i
	digits := func() int {
		n := 0
		for i < len(b) && b[i] >= '0' && b[i] <= '9' {
			i++
			n++
		}
		return n
	}
	if i < len(b) && b[i] == '-' {
		i++
	}
	if i < len(b) && b[i] == '0' {
		i++
	} else if digits() == 0 {
		return errSpaRootInvalid
	}
	if i < len(b) && b[i] == '.' {
		i++
		if digits() == 0 {
			return errSpaRootInvalid
		}
	}
	if i < len(b) && (b[i] == 'e' || b[i] == 'E') {
		i++
		if i < len(b) && (b[i] == '+' || b[i] == '-') {
			i++
		}
		if digits() == 0 {
			return errSpaRootInvalid
		}
	}
	p.i = i
	return nil
}

// str reads the string at p.i: its decoded value and its canonical form.
func (p *spaCanon) str() (string, []byte, error) {
	start := p.i
	j := start + 1
	plain := true
	for ; j < len(p.b); j++ {
		c := p.b[j]
		if c == '"' {
			break
		}
		if c == '\\' {
			plain = false
			j++
			continue
		}
		if c < 0x20 {
			return "", nil, errSpaRootInvalid
		}
		// U+2028 / U+2029: the encoder escapes them.
		if c == 0xE2 && j+2 < len(p.b) && p.b[j+1] == 0x80 && (p.b[j+2] == 0xA8 || p.b[j+2] == 0xA9) {
			plain = false
		}
	}
	if j >= len(p.b) {
		return "", nil, errSpaRootInvalid
	}
	p.i = j + 1
	raw := p.b[start:p.i]
	inner := raw[1 : len(raw)-1]
	if plain && utf8.Valid(inner) {
		return string(inner), raw, nil
	}
	var s string
	if err := json.Unmarshal(raw, &s); err != nil {
		return "", nil, errSpaRootInvalid
	}
	var buf bytes.Buffer
	spaWriteJSONString(&buf, s)
	return s, buf.Bytes(), nil
}

// spaWriteJSONString writes s as a JSON string with no HTML escaping.
func spaWriteJSONString(buf *bytes.Buffer, s string) {
	var b bytes.Buffer
	enc := json.NewEncoder(&b)
	enc.SetEscapeHTML(false)
	_ = enc.Encode(s)
	buf.Write(bytes.TrimRight(b.Bytes(), "\n"))
}

// spaLeafHash is H(0x00 || element).
func spaLeafHash(elem []byte) [32]byte {
	h := sha256.New()
	h.Write([]byte{0x00})
	h.Write(elem)
	var out [32]byte
	h.Sum(out[:0])
	return out
}

// spaNodeHash is H(0x01 || left || right).
func spaNodeHash(l, r [32]byte) [32]byte {
	h := sha256.New()
	h.Write([]byte{0x01})
	h.Write(l[:])
	h.Write(r[:])
	var out [32]byte
	h.Sum(out[:0])
	return out
}

// spaEmptyRoot is H(0x02), the root of an empty collection.
func spaEmptyRoot() [32]byte { return sha256.Sum256([]byte{0x02}) }

// spaMerkleRoot is the RFC 6962 tree hash over the leaf hashes.
func spaMerkleRoot(leaves [][32]byte) [32]byte {
	StackGuard()
	switch len(leaves) {
	case 0:
		return spaEmptyRoot()
	case 1:
		return leaves[0]
	}
	k := 1
	for k*2 < len(leaves) {
		k *= 2
	}
	return spaNodeHash(spaMerkleRoot(leaves[:k]), spaMerkleRoot(leaves[k:]))
}

// spaValueRoot is the canonical hash of a value given as its Codec.auto JSON
// text (see the file comment).
func spaValueRoot(jsonText string) ([32]byte, error) {
	StackGuard()
	canon, err := spaCanonicalJSON([]byte(jsonText))
	if err != nil {
		return [32]byte{}, err
	}
	return spaRootOfCanonical(canon)
}

// spaRootOfCanonical hashes a canonical JSON text: a Merkle tree for an
// array, H(0x03 || bytes) for anything else.
func spaRootOfCanonical(canon []byte) ([32]byte, error) {
	if len(canon) == 0 || canon[0] != '[' {
		h := sha256.New()
		h.Write([]byte{0x03})
		h.Write(canon)
		var out [32]byte
		h.Sum(out[:0])
		return out, nil
	}
	p := spaCanon{b: canon, i: 1}
	var leaves [][32]byte
	if len(canon) > 1 && canon[1] == ']' {
		return spaMerkleRoot(nil), nil
	}
	for {
		start := p.i
		if _, err := p.value(nil, 1); err != nil {
			return [32]byte{}, err
		}
		leaves = append(leaves, spaLeafHash(canon[start:p.i]))
		if p.i >= len(canon) {
			return [32]byte{}, errSpaRootInvalid
		}
		if canon[p.i] == ']' {
			break
		}
		p.i++ // ','
	}
	return spaMerkleRoot(leaves), nil
}

// SpaTagRoot is the canonical root of a value's Codec.auto JSON text, as
// lowercase hex, or "" when the text is not valid JSON. Exported for the wasm
// interop test (noisewasm/tags_js_test.go), which proves the client build
// computes the same root.
func SpaTagRoot(jsonText string) string {
	r, err := spaValueRoot(jsonText)
	if err != nil {
		return ""
	}
	return hexLower(r[:])
}

func hexLower(b []byte) string {
	const digits = "0123456789abcdef"
	var sb strings.Builder
	sb.Grow(len(b) * 2)
	for _, c := range b {
		sb.WriteByte(digits[c>>4])
		sb.WriteByte(digits[c&0x0f])
	}
	return sb.String()
}

// spaTagInput is everything a tag binds.
type spaTagInput struct {
	buildID  [16]byte
	sid      string
	pageID   [16]byte
	sourceID uint16
	version  uint64
	root     [32]byte
}

// spaTagMAC is HMAC-SHA256(key, message) truncated to spaTagLen bytes (see
// the file comment for the message layout).
func spaTagMAC(key []byte, in spaTagInput) [spaTagLen]byte {
	StackGuard()
	return spaTagMACWith(hmac.New(sha256.New, key), in)
}

// spaTagMACWith is spaTagMAC on a keyed HMAC the caller reuses (reset
// first): spaTrustKeys keeps a pool of them, so a tag costs no key setup and
// no allocation (v0.33.0 P3).
func spaTagMACWith(m hash.Hash, in spaTagInput) [spaTagLen]byte {
	m.Reset()
	m.Write([]byte(spaTagDomain))
	m.Write(in.buildID[:])
	var n [8]byte
	binary.BigEndian.PutUint16(n[:2], uint16(len(in.sid)))
	m.Write(n[:2])
	m.Write([]byte(in.sid))
	m.Write(in.pageID[:])
	binary.BigEndian.PutUint16(n[:2], in.sourceID)
	m.Write(n[:2])
	binary.BigEndian.PutUint64(n[:], in.version)
	m.Write(n[:])
	m.Write(in.root[:])
	var sum [sha256.Size]byte
	var out [spaTagLen]byte
	copy(out[:], m.Sum(sum[:0]))
	return out
}
