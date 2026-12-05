//go:build !js

// spa_trust.go — the server kernels of Sky.Spa signed values (v0.33.0,
// docs/skyspa/auto-split.md §30). spa_tags.go has the hash and the MAC,
// spa_page.go the keys and the page token, spa_version_record.go the
// per-page versions.
//
// The generated backend calls four kernels:
//
//   - Spa_trustBoot (main, before the server listens): resolves the session
//     secret, derives the keys, fixes the build id from the wire hash and the
//     source table, and says whether the app has a signed session.
//   - Spa_trustSeed (the server render): mints a page token and tags every
//     signed value of the first paint at version 0, as two <meta> tags.
//   - Spa_trustCheck (each RPC, before the model overlay): checks the page
//     token, reads the version record, and checks each signed value the
//     request carries against its tag. It answers the refusal (400 for a
//     value the server did not send, 409 for a stale one or a bad token) or
//     an opaque context for Spa_trustIssue.
//   - Spa_trustIssue (each RPC answer): bumps the version of each signed
//     value the answer changes (one compare-and-swap of the record), and adds
//     the tags and the reissued page token to the answer.
//
// Wire. The page token travels in `X-Sky-Page`, the tags in `X-Sky-Tags` as
// a comma list of `<sourceId>.<version>.<base64url tag>`, both ways. A value
// with no tag passes only when it is the value `init` gives the field and the
// page never changed that source (a page with no server render, before its
// first answer).

package rt

import (
	"crypto/hmac"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/textproto"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

const (
	spaPageHeader = "X-Sky-Page"
	spaTagsHeader = "X-Sky-Tags"
	// spaTagsMax bounds the tags a request may carry.
	spaTagsMax = 512
	// spaCasRetries bounds the compare-and-swap retries of one answer.
	spaCasRetries = 6
)

// spaTrustWithSession: the app signs a session (Spa_trustBoot).
var spaTrustWithSession atomic.Bool

// spaTrustSources is the source table, id to name (for the forge log).
var spaTrustSources atomic.Value // map[uint16]string

// spaTrustForgeCount counts refused forged values (tests and the forge oracle).
var spaTrustForgeCount atomic.Int64

// spaTrustStaleCount counts refused stale values.
var spaTrustStaleCount atomic.Int64

// Spa_trustBoot — `Spa_trustBoot : String -> Bool -> Task Error ()`. The
// source table ("<id> <kind>:<name>" entries, `;`-separated) and whether the
// app has a signed session. Runs after Spa_setWireHash.
func Spa_trustBoot(table, withSession any) any {
	return func() any {
		t := AsString(table)
		ws, _ := withSession.(bool)
		secret := secretReveal(Spa_sessionSecret(nil))
		keys, err := spaDeriveTrustKeys([]byte(secret), spaBuildID(currentSpaWireHash(), t))
		if err != nil {
			return Err[any, any](ErrUnavailable("Sky.Spa signed values: " + err.Error()))
		}
		setSpaTrustKeys(keys)
		spaTrustWithSession.Store(ws)
		names := map[uint16]string{}
		for _, line := range strings.FieldsFunc(t, func(r rune) bool { return r == ';' || r == '\n' }) {
			id, name, ok := strings.Cut(strings.TrimSpace(line), " ")
			if !ok {
				continue
			}
			if n, err := strconv.ParseUint(id, 10, 16); err == nil {
				names[uint16(n)] = name
			}
		}
		spaTrustSources.Store(names)
		return Ok[any, any](struct{}{})
	}
}

func spaSourceName(id uint16) string {
	if m, ok := spaTrustSources.Load().(map[uint16]string); ok {
		if n, ok := m[id]; ok {
			return n
		}
	}
	return "source " + strconv.Itoa(int(id))
}

// Spa_trustRoot — `Spa_trustRoot : String -> String`. The canonical root of a
// value's Codec.auto JSON text, hex; "" when the text is not JSON.
func Spa_trustRoot(jsonText any) any {
	return SpaTagRoot(AsString(jsonText))
}

// spaRequestSid is the request's signed session id, "" when the app has no
// signed session or the cookie does not verify (signature and expiry only:
// the version record load answers the sign-out check).
func spaRequestSid(cookies map[string]string) (string, time.Time) {
	if !spaTrustWithSession.Load() {
		return "", time.Time{}
	}
	secret := Spa_sessionSecret(nil)
	tok, _ := spaEffectiveToken(secret, cookies)
	if tok == "" {
		return "", time.Time{}
	}
	claims, ok := okClaims(Auth_verifyToken(secret, tok))
	if !ok {
		return "", time.Time{}
	}
	return claimString(claims, "sid"), claimExp(claims)
}

// spaHeader reads one request header, case-insensitively.
func spaHeader(r SkyRequest, name string) string {
	canon := textproto.CanonicalMIMEHeaderKey(name)
	for k, v := range r.Headers {
		if textproto.CanonicalMIMEHeaderKey(k) == canon {
			return strings.TrimSpace(AsString(v))
		}
	}
	return ""
}

// spaTagEntry is one tag of a request.
type spaTagEntry struct {
	id      uint16
	version uint64
	mac     [spaTagLen]byte
}

func (e spaTagEntry) String() string {
	return strconv.Itoa(int(e.id)) + "." + strconv.FormatUint(e.version, 10) + "." +
		base64.RawURLEncoding.EncodeToString(e.mac[:])
}

// parseSpaTags reads an X-Sky-Tags value. A malformed entry is dropped (its
// value then has no tag, which the check refuses unless it is init's value).
func parseSpaTags(h string) []spaTagEntry {
	var out []spaTagEntry
	for _, part := range strings.Split(h, ",") {
		if len(out) >= spaTagsMax {
			break
		}
		part = strings.TrimSpace(part)
		a, rest, ok := strings.Cut(part, ".")
		if !ok {
			continue
		}
		b, c, ok := strings.Cut(rest, ".")
		if !ok {
			continue
		}
		id, err1 := strconv.ParseUint(a, 10, 16)
		ver, err2 := strconv.ParseUint(b, 10, 64)
		mac, err3 := base64.RawURLEncoding.DecodeString(c)
		if err1 != nil || err2 != nil || err3 != nil || len(mac) != spaTagLen {
			continue
		}
		var e spaTagEntry
		e.id, e.version = uint16(id), ver
		copy(e.mac[:], mac)
		out = append(out, e)
	}
	return out
}

// spaTrustCtx is what Spa_trustCheck hands Spa_trustIssue (as JSON text).
type spaTrustCtx struct {
	Sid    string `json:"s"`
	Page   string `json:"p"` // hex
	V      uint64 `json:"v"`
	Cas    int64  `json:"c"`
	Body   string `json:"b"` // hex of the record body ("" no record)
	Loaded bool   `json:"l"` // the record was read (authoritative)
	Exp    int64  `json:"e"` // the signed session's expiry (unix s, 0 none)
}

// spaRefusal is an RPC refusal answer.
func spaRefusal(status int, code, reason string, reload bool) any {
	resp := SkyResponse{Status: status, ContentType: "application/json",
		Body: `{"status":"` + code + `","reason":` + strconv.Quote(reason) + `}`}
	resp = withResponseHeader(resp, "Cache-Control", "no-store")
	if reload {
		resp = withResponseHeader(resp, "X-Sky-Status", "reload")
	}
	return resp
}

// spaCheckEntry is one signed value of a request: its source, the root of
// the value the request carries, and the root of init's value.
type spaCheckEntry struct {
	id             uint16
	root, initRoot [32]byte
	rootOK         bool
}

func parseSpaCheckEntries(list any) []spaCheckEntry {
	var out []spaCheckEntry
	for _, x := range AsList(list) {
		// Split on each space, never strings.Fields: an empty root ("", a
		// value whose JSON did not encode) must stay in its place and be
		// refused, not let init's root move up and pass as the value's
		// (v0.33.0 P2).
		f := strings.Split(AsString(x), " ")
		if len(f) < 2 {
			continue
		}
		id, err := strconv.ParseUint(f[0], 10, 16)
		if err != nil {
			continue
		}
		e := spaCheckEntry{id: uint16(id)}
		if b, err := hex.DecodeString(f[1]); err == nil && len(b) == 32 {
			copy(e.root[:], b)
			e.rootOK = true
		}
		if len(f) > 2 {
			if b, err := hex.DecodeString(f[2]); err == nil && len(b) == 32 {
				copy(e.initRoot[:], b)
			}
		}
		out = append(out, e)
	}
	return out
}

// spaOnlyInitValues: every entry carries the value `init` gives its field.
func spaOnlyInitValues(entries []spaCheckEntry) bool {
	for _, e := range entries {
		if !e.rootOK || e.root != e.initRoot {
			return false
		}
	}
	return true
}

// Spa_trustCheck — `Spa_trustCheck : Request -> List String -> Result Response
// String`. Each entry is "<sourceId> <root hex> <init root hex>".
func Spa_trustCheck(req, entries any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	r, ok := asSkyRequest(req)
	if keys == nil || !ok {
		return Err[any, any](spaRefusal(503, "spa_trust", "signed values are not set up", false))
	}
	resp, ctx := spaTrustCheckAt(keys, r, parseSpaCheckEntries(entries), time.Now())
	if resp != nil {
		return Err[any, any](resp)
	}
	b, _ := json.Marshal(ctx)
	return Ok[any, any](string(b))
}

func spaTrustCheckAt(keys *spaTrustKeys, r SkyRequest, entries []spaCheckEntry, now time.Time) (any, spaTrustCtx) {
	sid, sidExp := spaRequestSid(r.Cookies)
	route := r.Path
	tok, err := keys.verifyPageToken(sid, spaHeader(r, spaPageHeader), now)
	if errors.Is(err, errSpaPageMissing) && spaOnlyInitValues(entries) {
		// A request with no page yet that carries no signed value, or only
		// the values `init` gives (the first RPC of a page with no server
		// render: no answer has reached it, so it holds nothing else),
		// starts a page. Any other value with no page token loads the page
		// again.
		tok = spaPageToken{pageID: newSpaPageID(), issuedAt: uint32(now.Unix())}
		err = nil
	}
	if err != nil {
		logStructured("info", "spa.page.reseed", "route", route, "reason", err.Error())
		return spaRefusal(409, "spa_page", "this page must load again: "+err.Error(), true), spaTrustCtx{}
	}
	ctx := spaTrustCtx{Sid: sid, Page: hexLower(tok.pageID[:]), V: tok.v}
	if !sidExp.IsZero() {
		ctx.Exp = sidExp.Unix()
	}
	rec := spaPageRecord{sources: map[uint16]spaSourceVersion{}}
	st, serr := spaPageVersions(spaTrustWithSession.Load())
	if serr == nil {
		ended := ""
		if sid != "" {
			ended = spaRevocationKeyPrefix + sid
		}
		row, found, isEnded, lerr := st.loadPageVersion(spaPageRecordKey(sid, tok.pageID), ended)
		if lerr == nil && sid != "" {
			// The session check of this request takes this answer
			// instead of a second store read (spa_session_revocation.go).
			spaNoteEnded(sid, isEnded, now)
		}
		switch {
		case lerr != nil:
			serr = lerr
		case isEnded:
			// The cookie's session was signed out: the page's tags died
			// with it. The page loads again, signed out.
			logStructured("info", "spa.page.reseed", "route", route, "reason", "the session was signed out")
			return spaRefusal(409, "spa_page", "this page must load again: the session was signed out", true), spaTrustCtx{}
		case found:
			d, derr := decodeSpaPageRecord(row.version, row.body)
			if derr != nil {
				serr = derr
			} else {
				rec = d
				ctx.Cas, ctx.Body = row.version, hex.EncodeToString(row.body)
			}
		}
		_, memory := st.(*memoryStore)
		ctx.Loaded = serr == nil && (found || !memory || spaTrustWithSession.Load())
	}
	if serr != nil {
		logStructured("error", "spa.trust.store-failed",
			"detail", "the signed-value version record could not be read; the request is refused (fail closed)",
			"error", serr.Error())
		return spaRefusal(503, "spa_trust", "the session store is unavailable", false), spaTrustCtx{}
	}
	tags := parseSpaTags(spaHeader(r, spaTagsHeader))
	for _, e := range entries {
		if !e.rootOK {
			// The value has no root (its JSON did not encode): nothing can
			// vouch for it.
			return spaForge(route, e.id), spaTrustCtx{}
		}
		cur, changed := rec.sources[e.id]
		matched := false
		var ver uint64
		for _, t := range tags {
			if t.id != e.id {
				continue
			}
			want := keys.tag(sid, tok.pageID, e.id, t.version, e.root)
			if hmac.Equal(want[:], t.mac[:]) {
				matched, ver = true, t.version
				if !changed || t.version == cur.version {
					break
				}
			}
		}
		if !matched {
			if e.root == e.initRoot && (!changed || cur.version == 0) {
				continue // init's value, never changed on this page
			}
			if e.root == e.initRoot {
				return spaStale(route, e.id), spaTrustCtx{}
			}
			return spaForge(route, e.id), spaTrustCtx{}
		}
		switch {
		case changed && (ver == cur.version || hmac.Equal(e.root[:16], cur.root[:])):
		case changed:
			return spaStale(route, e.id), spaTrustCtx{}
		case ctx.Loaded && ver != 0:
			// The record is authoritative and says this page never changed
			// the source: a tag past version 0 is from a lost record.
			return spaStale(route, e.id), spaTrustCtx{}
		case !ctx.Loaded && ver > tok.v:
			return spaStale(route, e.id), spaTrustCtx{}
		}
	}
	return nil, ctx
}

// spaTrustUnsentCount counts refused unsent Msgs and literals outside the
// view's set (tests and the forge oracle).
var spaTrustUnsentCount atomic.Int64

// Spa_trustUnsent — `Spa_trustUnsent : String -> Response`. The answer to a
// server Msg nothing in the app builds (v0.33.0 P2, auto-split §30): the page
// never sends it, so the backend refuses it with 400 and runs no arm. Logged
// with the route, never the body.
func Spa_trustUnsent(route any) any {
	spaTrustUnsentCount.Add(1)
	logStructured("warn", "spa.unsent", "route", AsString(route))
	return spaRefusal(400, "spa_unsent", "this Msg is not sent by the page", false)
}

// Spa_trustLiteral — `Spa_trustLiteral : String -> Bool -> Bool`. Whether a
// Msg argument is one of the literals the view sends (`member` is the
// generated `List.member` test). A value outside the set is logged with the
// route; the handler then refuses it (400) and runs no arm.
func Spa_trustLiteral(route, member any) any {
	ok, _ := member.(bool)
	if !ok {
		spaTrustUnsentCount.Add(1)
		logStructured("warn", "spa.literal", "route", AsString(route))
	}
	return ok
}

// spaForge refuses a value the server did not send: 400, logged with the
// route and the source, never the value.
func spaForge(route string, id uint16) any {
	spaTrustForgeCount.Add(1)
	logStructured("warn", "spa.forge", "route", route, "source", spaSourceName(id))
	return spaRefusal(400, "spa_forge", "a signed value does not match its tag", false)
}

// spaStale refuses a value the server has since replaced: 409, no values.
func spaStale(route string, id uint16) any {
	spaTrustStaleCount.Add(1)
	logStructured("info", "spa.stale", "route", route, "source", spaSourceName(id))
	return spaRefusal(409, "spa_stale", "a signed value is out of date; reload the page", true)
}

// spaIssueEntry is one signed value of an answer.
type spaIssueEntry struct {
	id   uint16
	root [32]byte
}

func parseSpaIssueEntries(list any) []spaIssueEntry {
	// The last value of a source wins: the client applies the write set,
	// then the follow-ups, in order.
	idx := map[uint16]int{}
	var out []spaIssueEntry
	for _, x := range AsList(list) {
		// Split on each space, never strings.Fields: an empty root ("", a
		// value whose JSON did not encode) must stay in its place and be
		// refused, not let init's root move up and pass as the value's
		// (v0.33.0 P2).
		f := strings.Split(AsString(x), " ")
		if len(f) < 2 {
			continue
		}
		id, err := strconv.ParseUint(f[0], 10, 16)
		b, herr := hex.DecodeString(f[1])
		if err != nil || herr != nil || len(b) != 32 {
			continue
		}
		e := spaIssueEntry{id: uint16(id)}
		copy(e.root[:], b)
		if i, ok := idx[e.id]; ok {
			out[i] = e
			continue
		}
		idx[e.id] = len(out)
		out = append(out, e)
	}
	return out
}

// spaResponseSid is the session id an answer leaves the client with: the new
// `sky_spa` cookie's, "" when it clears the cookie, else the request's.
func spaResponseSid(resp SkyResponse, reqSid string) string {
	if !spaTrustWithSession.Load() {
		return ""
	}
	lines := resp.Cookies
	if len(lines) == 0 {
		if h, ok := canonicalHeaders(resp.Headers)["Set-Cookie"]; ok && h != "" {
			lines = strings.Split(h, setCookieSep)
		}
	}
	sid, set := reqSid, false
	for _, l := range lines {
		name, rest, ok := strings.Cut(strings.TrimSpace(l), "=")
		if !ok || name != "sky_spa" {
			continue
		}
		val, _, _ := strings.Cut(rest, ";")
		set = true
		if val == "" {
			sid = ""
			continue
		}
		claims, ok := okClaims(Auth_verifyToken(Spa_sessionSecret(nil), val))
		if !ok {
			sid = ""
			continue
		}
		sid = claimString(claims, "sid")
	}
	_ = set
	return sid
}

// Spa_trustIssue — `Spa_trustIssue : String -> List String -> Response ->
// Response`. The context from Spa_trustCheck and, per signed value the
// answer gives the client, "<sourceId> <root hex>".
func Spa_trustIssue(ctxText, entries, resp any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	out, ok := asSkyResponse(resp)
	if keys == nil || !ok {
		return resp
	}
	var ctx spaTrustCtx
	if err := json.Unmarshal([]byte(AsString(ctxText)), &ctx); err != nil {
		return spaRefusal(409, "spa_page", "this page must load again", true)
	}
	return spaTrustIssueAt(keys, ctx, parseSpaIssueEntries(entries), out, time.Now())
}

func spaTrustIssueAt(keys *spaTrustKeys, ctx spaTrustCtx, entries []spaIssueEntry, out SkyResponse, now time.Time) any {
	var pageID [16]byte
	if b, err := hex.DecodeString(ctx.Page); err != nil || len(b) != 16 {
		return spaRefusal(409, "spa_page", "this page must load again", true)
	} else {
		copy(pageID[:], b)
	}
	sid := spaResponseSid(out, ctx.Sid)
	if sid != ctx.Sid {
		// The answer signed the visitor in, out, or into another account:
		// every tag of the page is bound to the old session. The page loads
		// again under the new one (its write set is applied first).
		return withResponseHeader(out, "X-Sky-Status", "reseed")
	}
	rec := spaPageRecord{cas: ctx.Cas, sources: map[uint16]spaSourceVersion{}}
	if ctx.Body != "" {
		if b, err := hex.DecodeString(ctx.Body); err == nil {
			if d, err := decodeSpaPageRecord(ctx.Cas, b); err == nil {
				rec = d
			}
		}
	}
	if rec.v < ctx.V {
		rec.v = ctx.V
	}
	versions := map[uint16]uint64{}
	if len(entries) > 0 {
		st, err := spaPageVersions(spaTrustWithSession.Load())
		key := spaPageRecordKey(sid, pageID)
		for attempt := 0; err == nil; attempt++ {
			next, changed := spaBump(rec, entries)
			if !changed {
				for _, e := range entries {
					versions[e.id] = next.sources[e.id].version
				}
				break
			}
			exp := now.Add(spaPageRecordTTL)
			if ctx.Exp > 0 && time.Unix(ctx.Exp, 0).Before(exp) {
				exp = time.Unix(ctx.Exp, 0)
			}
			var won bool
			won, err = st.casPageVersion(key, rec.cas, next.encode(), exp)
			if err != nil {
				break
			}
			if won {
				rec = next
				rec.cas++
				for _, e := range entries {
					versions[e.id] = next.sources[e.id].version
				}
				break
			}
			if attempt >= spaCasRetries {
				err = errors.New("the version record kept changing")
				break
			}
			row, found, _, lerr := st.loadPageVersion(key, "")
			if lerr != nil {
				err = lerr
				break
			}
			rec = spaPageRecord{sources: map[uint16]spaSourceVersion{}}
			if found {
				if d, derr := decodeSpaPageRecord(row.version, row.body); derr == nil {
					rec = d
				}
			}
		}
		if err != nil {
			logStructured("error", "spa.trust.store-failed",
				"detail", "the signed-value version record could not be written; the page loads again",
				"error", err.Error())
			return spaRefusal(409, "spa_page", "this page must load again", true)
		}
	}
	tags := make([]string, 0, len(entries))
	for _, e := range entries {
		mac := keys.tag(sid, pageID, e.id, versions[e.id], e.root)
		tags = append(tags, spaTagEntry{id: e.id, version: versions[e.id], mac: mac}.String())
	}
	tok := keys.mintPageToken(sid, spaPageToken{pageID: pageID, v: rec.v, issuedAt: uint32(now.Unix())})
	res := withResponseHeader(out, spaPageHeader, tok)
	if len(tags) > 0 {
		res = withResponseHeader(res, spaTagsHeader, strings.Join(tags, ","))
	}
	return res
}

// spaBump gives each entry whose value changed a new version: V+1 for the
// first, V+2 for the next, and so on. An entry whose root is the source's
// current root keeps its version.
func spaBump(rec spaPageRecord, entries []spaIssueEntry) (spaPageRecord, bool) {
	next := spaPageRecord{cas: rec.cas, v: rec.v, sources: make(map[uint16]spaSourceVersion, len(rec.sources)+len(entries))}
	for k, v := range rec.sources {
		next.sources[k] = v
	}
	changed := false
	for _, e := range entries {
		cur, ok := next.sources[e.id]
		if ok && hmac.Equal(cur.root[:], e.root[:16]) {
			continue
		}
		next.v++
		var s spaSourceVersion
		s.version = next.v
		copy(s.root[:], e.root[:16])
		next.sources[e.id] = s
		changed = true
	}
	return next, changed
}

// Spa_trustSeed — `Spa_trustSeed : Request -> List String -> String`. The
// server render's page token and version-0 tags, as two <meta> tags for the
// document head. Each entry is "<sourceId> <root hex>". A GET writes nothing.
func Spa_trustSeed(req, entries any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	r, ok := asSkyRequest(req)
	if keys == nil || !ok {
		return ""
	}
	sid, _ := spaRequestSid(r.Cookies)
	if sid != "" {
		if ended, err := spaSessionEnded(sid); err != nil || ended {
			sid = ""
		}
	}
	now := time.Now()
	pageID := newSpaPageID()
	tok := keys.mintPageToken(sid, spaPageToken{pageID: pageID, issuedAt: uint32(now.Unix())})
	var tags []string
	for _, e := range parseSpaIssueEntries(entries) {
		mac := keys.tag(sid, pageID, e.id, 0, e.root)
		tags = append(tags, spaTagEntry{id: e.id, mac: mac}.String())
	}
	return `<meta name="sky-page" content="` + tok + `"><meta name="sky-tags" content="` +
		strings.Join(tags, ",") + `">`
}
