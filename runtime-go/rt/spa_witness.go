package rt

// spa_witness.go — the membership witness of Sky.Spa signed lists (v0.33.0
// P2, docs/skyspa/auto-split.md §30).
//
// A Msg argument the view copies out of an element of a signed list
// (`Delete note.id` for each `note` of `model.notes`) is a carried value. On
// Sky.Live the server keeps the handler it rendered, so only an id the view
// showed can come back. Here the client sends the id, and the server must
// check it is the id of an element of a list it sent, or a client could name
// any id (IDOR).
//
// The client sends a witness: the element (canonical JSON, as the server's
// root hashed it) and its RFC 6962 audit path. The server checks the
// argument is the element's value at the path the build found, folds the
// leaf hash up the audit path to a root, and checks that root's tag as it
// checks any signed value (spa_trust.go). It holds no copy of the list.
//
// The same code runs in the wasm client (it builds the witness) and the
// native backend (it checks one): this file has no build tag.
//
// Wire form, per argument: "<index>:<count>:<element>:<sibling>,<sibling>…"
// with the element and each sibling hash in unpadded base64url. The client
// puts the witnesses of one request into the body's first key,
// `{"spaWit_":"<pos>~<witness>;…", …}`: the generated client names them in
// the RPC URL's fragment (`/_rpc/<Msg>#sky-w=…`, never sent by a browser),
// and spaMoveWitness moves them into the body before the fetch. The request
// decoders ignore an unknown key.

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"strconv"
	"strings"
)

var spaB64 = base64.RawURLEncoding

// The bounds of a witness (v0.33.0 P3, spa_caps.go).
const (
	// spaWitnessMax bounds one witness's text.
	spaWitnessMax = 64 << 10
	// spaWitnessElemMax bounds the element a witness carries.
	spaWitnessElemMax = 32 << 10
	// spaWitnessDepthMax bounds a witness's audit path (2^40 elements).
	spaWitnessDepthMax = 40
	// spaWitnessOverCap is the root Spa_trustWitnessRoot gives a witness
	// over its bounds: the check refuses it with 413.
	spaWitnessOverCap = "!"
)

// spaWitnessFragment marks the witnesses in an RPC URL.
const spaWitnessFragment = "#sky-w="

// spaWitnessKey is the body key the witnesses travel in.
const spaWitnessKey = `{"spaWit_":"`

// spaListElements splits a canonical JSON array into its elements' canonical
// texts. ok is false for any other value.
func spaListElements(canon []byte) ([][]byte, bool) {
	if len(canon) < 2 || canon[0] != '[' {
		return nil, false
	}
	if canon[1] == ']' {
		return nil, true
	}
	p := spaCanon{b: canon, i: 1}
	var out [][]byte
	for {
		start := p.i
		if _, err := p.value(nil, 1); err != nil {
			return nil, false
		}
		out = append(out, canon[start:p.i])
		if p.i >= len(canon) {
			return nil, false
		}
		if canon[p.i] == ']' {
			return out, true
		}
		p.i++
	}
}

// spaAt is the canonical value at a dotted field path inside a canonical
// element ("" is the element itself).
func spaAt(elem []byte, path string) ([]byte, bool) {
	if path == "" {
		return elem, true
	}
	cur := elem
	for _, name := range strings.Split(path, ".") {
		var obj map[string]json.RawMessage
		if err := json.Unmarshal(cur, &obj); err != nil {
			return nil, false
		}
		v, ok := obj[name]
		if !ok {
			return nil, false
		}
		c, err := spaCanonicalJSON(v)
		if err != nil {
			return nil, false
		}
		cur = c
	}
	return cur, true
}

// spaLargestPow2Below is the largest power of two strictly below n (n > 1).
func spaLargestPow2Below(n int) int {
	k := 1
	for k*2 < n {
		k *= 2
	}
	return k
}

// spaAuditPath is RFC 6962 PATH(m, D[n]): the sibling hashes from the leaf
// up, the top-level sibling last.
func spaAuditPath(m int, leaves [][32]byte) [][32]byte {
	StackGuard()
	n := len(leaves)
	if n <= 1 {
		return nil
	}
	k := spaLargestPow2Below(n)
	if m < k {
		return append(spaAuditPath(m, leaves[:k]), spaMerkleRoot(leaves[k:]))
	}
	return append(spaAuditPath(m-k, leaves[k:]), spaMerkleRoot(leaves[:k]))
}

// spaFoldAudit recomputes the root of n leaves from leaf m's hash and its
// audit path; ok is false when the path does not fit (m, n).
func spaFoldAudit(m, n int, leaf [32]byte, path [][32]byte) ([32]byte, bool) {
	StackGuard()
	if n < 1 || m < 0 || m >= n {
		return [32]byte{}, false
	}
	if n == 1 {
		return leaf, len(path) == 0
	}
	if len(path) == 0 {
		return [32]byte{}, false
	}
	top := path[len(path)-1]
	rest := path[:len(path)-1]
	k := spaLargestPow2Below(n)
	if m < k {
		sub, ok := spaFoldAudit(m, k, leaf, rest)
		return spaNodeHash(sub, top), ok
	}
	sub, ok := spaFoldAudit(m-k, n-k, leaf, rest)
	return spaNodeHash(top, sub), ok
}

// spaWitnessFor builds the witness that `arg` (Codec.auto JSON) is the value
// at `path` of an element of `list` (Codec.auto JSON of a List). "" when no
// element holds it: the client sends no witness and the server refuses.
func spaWitnessFor(list, path, arg string) string {
	StackGuard()
	canon, err := spaCanonicalJSON([]byte(list))
	if err != nil {
		return ""
	}
	want, err := spaCanonicalJSON([]byte(arg))
	if err != nil {
		return ""
	}
	elems, ok := spaListElements(canon)
	if !ok || len(elems) == 0 {
		return ""
	}
	at := -1
	for i, e := range elems {
		// A cheap test first: the canonical value is a part of the
		// canonical element that holds it.
		if !bytes.Contains(e, want) {
			continue
		}
		if v, ok := spaAt(e, path); ok && bytes.Equal(v, want) {
			at = i
			break
		}
	}
	if at < 0 {
		return ""
	}
	leaves := make([][32]byte, len(elems))
	for i, e := range elems {
		leaves[i] = spaLeafHash(e)
	}
	sibs := spaAuditPath(at, leaves)
	enc := make([]string, len(sibs))
	for i, s := range sibs {
		enc[i] = spaB64.EncodeToString(s[:])
	}
	return strconv.Itoa(at) + ":" + strconv.Itoa(len(elems)) + ":" +
		spaB64.EncodeToString(elems[at]) + ":" + strings.Join(enc, ",")
}

// spaWitnessRoot checks a witness for `arg` at `path` and returns the root of
// the list it proves membership of. ok is false for a malformed witness or
// an element whose value at the path is not `arg`.
func spaWitnessRoot(w, path, arg string) ([32]byte, bool) {
	StackGuard()
	parts := strings.Split(w, ":")
	if len(parts) != 4 {
		return [32]byte{}, false
	}
	m, err1 := strconv.Atoi(parts[0])
	n, err2 := strconv.Atoi(parts[1])
	if err1 != nil || err2 != nil || n < 1 || n > 1<<40 || m < 0 || m >= n {
		return [32]byte{}, false
	}
	raw, err := spaB64.DecodeString(parts[2])
	if err != nil {
		return [32]byte{}, false
	}
	// The leaf must be canonical: one element has one text.
	elem, err := spaCanonicalJSON(raw)
	if err != nil || !bytes.Equal(elem, raw) {
		return [32]byte{}, false
	}
	want, err := spaCanonicalJSON([]byte(arg))
	if err != nil {
		return [32]byte{}, false
	}
	if v, ok := spaAt(elem, path); !ok || !bytes.Equal(v, want) {
		return [32]byte{}, false
	}
	var sibs [][32]byte
	if parts[3] != "" {
		for _, s := range strings.Split(parts[3], ",") {
			b, err := spaB64.DecodeString(s)
			if err != nil || len(b) != 32 {
				return [32]byte{}, false
			}
			var h [32]byte
			copy(h[:], b)
			sibs = append(sibs, h)
		}
	}
	if len(sibs) > 64 {
		return [32]byte{}, false
	}
	return spaFoldAudit(m, n, spaLeafHash(elem), sibs)
}

// spaWitnessOver is true for a witness over its bounds (spa_caps.go): its
// text, its element or its audit path. Checked before any parse or hash.
func spaWitnessOver(w string) bool {
	if len(w) > spaWitnessMax {
		return true
	}
	parts := strings.SplitN(w, ":", 4)
	if len(parts) == 4 {
		if spaB64.DecodedLen(len(parts[2])) > spaWitnessElemMax {
			return true
		}
		if parts[3] != "" && strings.Count(parts[3], ",")+1 > spaWitnessDepthMax {
			return true
		}
	}
	return false
}

// spaMoveWitness moves the witnesses an RPC URL names in its fragment into
// the body's first key (the client, before the fetch). A URL with none is
// returned as is.
func spaMoveWitness(url, body string) (string, string) {
	i := strings.Index(url, spaWitnessFragment)
	if i < 0 || !strings.HasPrefix(body, "{") {
		return url, body
	}
	rest := url[i+len(spaWitnessFragment):]
	j := strings.Index(rest, "?")
	if j < 0 {
		j = len(rest)
	}
	wits := rest[:j]
	url = url[:i] + rest[j:]
	inner := body[1:]
	if strings.TrimSpace(inner) == "}" {
		return url, spaWitnessKey + wits + `"}`
	}
	return url, spaWitnessKey + wits + `",` + inner
}

// spaBodyWitness is the witness of argument `pos` in a request body, "" when
// there is none. Only the body's first key counts: the client always puts
// it there.
func spaBodyWitness(body string, pos int) string {
	if !strings.HasPrefix(body, spaWitnessKey) {
		return ""
	}
	rest := body[len(spaWitnessKey):]
	end := strings.IndexByte(rest, '"')
	if end < 0 {
		return ""
	}
	want := strconv.Itoa(pos) + "~"
	for _, e := range strings.Split(rest[:end], ";") {
		if strings.HasPrefix(e, want) {
			return e[len(want):]
		}
	}
	return ""
}

// Spa_trustWitness — `Spa_trustWitness : String -> String -> String ->
// String` (the client): the witness that the argument (Codec.auto JSON) is
// the value at the path of an element of the list, "" when it is in none.
func Spa_trustWitness(list, path, arg any) any {
	return spaWitnessFor(AsString(list), AsString(path), AsString(arg))
}

// Spa_trustWitnessRoot — `Spa_trustWitnessRoot : String -> Int -> String ->
// String -> String` (the backend): the root, hex, of the list the request
// body's witness for argument `pos` proves the argument a member of, or "-"
// (no root: the tag check refuses it).
func Spa_trustWitnessRoot(body, pos, path, arg any) any {
	w := spaBodyWitness(AsString(body), AsInt(pos))
	if w == "" {
		return "-"
	}
	if spaWitnessOver(w) {
		return spaWitnessOverCap
	}
	r, ok := spaWitnessRoot(w, AsString(path), AsString(arg))
	if !ok {
		return "-"
	}
	return hexLower(r[:])
}
