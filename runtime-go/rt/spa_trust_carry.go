//go:build !js

// spa_trust_carry.go — signed values across a full page load (v0.33.0,
// docs/skyspa/auto-split.md §30, "On a full load").
//
// A full load starts a new page. The page's tags are for the seed's values,
// and a signed field whose seed value is `init`'s default (a basket only a
// server arm fills) would lose the value the visitor had. Sky.Live keeps it:
// the server holds the model. So the wasm client offers the values it stored
// to the server once, at boot, with the page token of the page that stored
// them (POST /_rpc/__spaCarry):
//
//	{"page": "<old page token>", "values": {<key>: <value>, …}, "carry": ["<field>", …]}
//
// `values` holds every signed field as the saved model writes it
// (`Codec.auto` of the model, snake_case keys); `carry` names the ones whose
// stored value differs from the seed's. The generated backend decodes
// `values` with the fields' own codecs and computes each value's root as it
// computes every root of a signed value (`spaCarryRoots_`, spa_signed.rs), so
// the root does not depend on how the saved model spells a value.
//
// The server carries a value to the new page only when:
//
//   - the old token verifies for the request's own signed session (or for no
//     session), so a token from another visitor or another session is no use;
//   - the old page's version record holds the source, and the value's root is
//     the source's CURRENT root there: a value the server never sent, or one
//     it has since replaced, is refused (logged as `spa.carry.refused` with
//     the source, never the value);
//   - the new page never changed the source.
//
// A carried value is then written to the new page as a server write would
// write it (Spa_trustIssue: a new version in the new page's record and a tag
// at that version), so the next full load can carry it again from this page.
// The seed's own tag of the source becomes stale.
//
// The answer is always 200 with the fields carried (`{"carried":[…]}`): a
// value that is not carried takes the seed's value, as before. The answer
// never asks for a reload, so a page cannot loop on it.

package rt

import (
	"encoding/json"
	"sort"
	"strings"
	"sync/atomic"
	"time"
)

// spaTrustCarryRefusedCount counts carried values the server refused (tests).
var spaTrustCarryRefusedCount atomic.Int64

// spaCarryBody is the body of POST /_rpc/__spaCarry.
type spaCarryBody struct {
	Page   string          `json:"page"`
	Values json.RawMessage `json:"values"`
	Carry  []string        `json:"carry"`
}

// Spa_trustCarry — `Spa_trustCarry : Request -> (String -> List String) ->
// Response`. The answer to the boot request of a page that restored signed
// values from storage. `rootsOf` is the generated `spaCarryRoots_`: the
// `values` object's text to "<sourceId> <root hex>" per signed field ([] when
// it does not decode).
func Spa_trustCarry(req, rootsOf any) any {
	StackGuard()
	keys := currentSpaTrustKeys()
	r, ok := asSkyRequest(req)
	if keys == nil || !ok {
		return spaCarryAnswer(nil)
	}
	roots := func(values string) []spaIssueEntry {
		return parseSpaIssueEntries(sky_call(rootsOf, values))
	}
	return spaTrustCarryAt(keys, r, roots, time.Now())
}

func spaCarryAnswer(carried []string) SkyResponse {
	if carried == nil {
		carried = []string{}
	}
	b, _ := json.Marshal(map[string][]string{"carried": carried})
	resp := SkyResponse{Status: 200, ContentType: "application/json", Body: string(b)}
	return withResponseHeader(resp, "Cache-Control", "no-store")
}

// spaSourceIDs maps each enforced field name to its source id (the source
// table of Spa_trustBoot: "<id> field:<name>").
func spaSourceIDs() map[string]uint16 {
	out := map[string]uint16{}
	if m, ok := spaTrustSources.Load().(map[uint16]string); ok {
		for id, n := range m {
			if name, ok := strings.CutPrefix(n, "field:"); ok {
				out[name] = id
			}
		}
	}
	return out
}

func spaTrustCarryAt(keys *spaTrustKeys, r SkyRequest, roots func(string) []spaIssueEntry, now time.Time) any {
	route := r.Path
	var body spaCarryBody
	if err := json.Unmarshal([]byte(r.Body), &body); err != nil || body.Page == "" || len(body.Carry) == 0 {
		return spaCarryAnswer(nil)
	}
	if len(body.Carry) > spaTagsMax || len(body.Page) > spaPageHeaderMax {
		return spaCapRefusal(400, route, "carry")
	}
	// The new page: its token, its session and its record, read as an RPC
	// reads them. A refusal there carries nothing; the page's next RPC
	// answers it.
	resp, ctx := spaTrustCheckAt(keys, r, nil, now)
	if resp != nil {
		return spaCarryAnswer(nil)
	}
	newPage, ok := spaCtxPage(ctx)
	if !ok {
		return spaCarryAnswer(nil)
	}
	oldTok, err := keys.verifyPageToken(ctx.Sid, body.Page, now)
	if err != nil || oldTok.pageID == newPage {
		return spaCarryAnswer(nil)
	}
	st, err := spaPageVersions(spaTrustWithSession.Load())
	if err != nil {
		return spaCarryAnswer(nil)
	}
	row, found, _, err := st.loadPageVersion(spaPageRecordKey(ctx.Sid, oldTok.pageID), "")
	if err != nil || !found {
		// No record: the old page never changed a signed value (its values
		// were the seed's), or the record is gone. Nothing to vouch for.
		return spaCarryAnswer(nil)
	}
	old, err := decodeSpaPageRecord(row.version, row.body)
	if err != nil {
		return spaCarryAnswer(nil)
	}
	cur := spaCtxRecord(ctx)
	ids := spaSourceIDs()
	rootOf := map[uint16][32]byte{}
	for _, e := range roots(string(body.Values)) {
		rootOf[e.id] = e.root
	}
	names := append([]string(nil), body.Carry...)
	sort.Strings(names)
	var entries []spaIssueEntry
	var carried []string
	for i, name := range names {
		if i > 0 && names[i-1] == name {
			continue
		}
		id, known := ids[name]
		if !known {
			continue
		}
		if _, changed := cur.sources[id]; changed {
			continue // the new page holds its own value
		}
		src, held := old.sources[id]
		root, decoded := rootOf[id]
		if !held || !decoded || !spaRootPrefixEqual(src.root, root) {
			spaTrustCarryRefusedCount.Add(1)
			logStructured("info", "spa.carry.refused", "route", route, "source", spaSourceName(id))
			continue
		}
		entries = append(entries, spaIssueEntry{id: id, root: root})
		carried = append(carried, name)
	}
	if len(entries) == 0 {
		return spaCarryAnswer(nil)
	}
	out := spaTrustIssueAt(keys, ctx, entries, spaCarryAnswer(carried), now)
	if res, ok := out.(SkyResponse); ok && res.Status != 200 {
		return spaCarryAnswer(nil)
	}
	return out
}

// spaRootPrefixEqual compares a record's root prefix with a value's root.
func spaRootPrefixEqual(prefix [16]byte, root [32]byte) bool {
	var p [16]byte
	copy(p[:], root[:16])
	return p == prefix
}

// Spa_trustCarryMerge — `Spa_trustCarryMerge : String -> String -> String`.
// `init`'s model as JSON with the carry request's fields laid over it (both
// `Codec.auto` of the model): the text the generated `spaCarryRoots_` decodes
// with the model's codec. A text that does not parse gives "" (the decode
// then fails and nothing is carried).
func Spa_trustCarryMerge(initJSON, values any) any {
	StackGuard()
	var base, over map[string]json.RawMessage
	if json.Unmarshal([]byte(AsString(initJSON)), &base) != nil || base == nil {
		return ""
	}
	if json.Unmarshal([]byte(AsString(values)), &over) != nil {
		return ""
	}
	for k, v := range over {
		if _, ok := base[k]; ok {
			base[k] = v
		}
	}
	out, err := json.Marshal(base)
	if err != nil {
		return ""
	}
	return string(out)
}
