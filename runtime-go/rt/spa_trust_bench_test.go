//go:build !js

package rt

// The added cost of Sky.Spa trust on one RPC that changes a signed value
// (v0.33.0 P3, docs/skyspa/auto-split.md §30): 5 signed values in, 5 out,
// and one Msg argument checked by a membership witness into a 1,000-row
// signed list. One iteration is what the generated backend runs: the roots
// (each value, its init value, the witness fold), the check (page token, one
// record read, the MACs), the claim of the request id (one compare and
// swap), and the answer (one compare and swap with the saved answer, the
// MACs, the token). On the memory store and on SQLite.

import (
	"fmt"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func BenchmarkSpaTrustRPC_P3(b *testing.B) {
	b.Setenv("SKY_DATA_DIR", b.TempDir())
	b.Setenv("ENV", "development")
	keys, _ := spaDeriveTrustKeys([]byte(secretReveal(Spa_sessionSecret(nil))), spaBuildID("w", "t"))
	defer setSpaTrustKeys(keys)()
	vals := make([]string, 5)
	for i := range vals {
		vals[i] = `{"id":` + jsonInt(i) + `,"title":"a title","owner":"someone","tags":["x","y"],"plan":"Pro"}`
	}
	var rows []string
	for i := 0; i < 1000; i++ {
		rows = append(rows, fmt.Sprintf(`{"id":%d,"title":"note %d","owner":"u%d"}`, i, i, i%7))
	}
	list := "[" + strings.Join(rows, ",") + "]"
	const listID = 6
	wit := spaWitnessFor(list, "id", "777")
	body := spaWitnessKey + "0~" + wit + `"}`
	initVal := `{"id":0,"title":"","owner":"","tags":[],"plan":"Basic"}`
	for _, store := range []string{"memory", "sqlite"} {
		b.Run(store, func(b *testing.B) {
			var st spaPageVersionStore
			switch store {
			case "memory":
				m := newMemoryStore(time.Hour)
				defer func() { _ = m.Close() }()
				st = m
			case "sqlite":
				s, err := newSQLiteStore(filepath.Join(b.TempDir(), "s.db"), time.Hour, 0)
				if err != nil {
					b.Fatal(err)
				}
				defer func() { _ = s.Close() }()
				st = s
			}
			defer setSpaPageStoreForTest(st)()
			var seed []any
			for i, v := range vals {
				seed = append(seed, jsonInt(i+1)+" "+SpaTagRoot(v))
			}
			seed = append(seed, jsonInt(listID)+" "+SpaTagRoot(list))
			meta := AsString(Spa_trustSeed(SkyRequest{Path: "/"}, seed))
			client := &spaClientTrust{tags: map[string][]string{}}
			client.seed(metaContent(meta, "sky-page"), metaContent(meta, "sky-tags"))
			answerBody := `{"a":1,"b":2,"c":3,"d":4,"e":5}`
			var respBytes, reqBytes, tagBytes int
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				tok, tags := client.headers()
				req := SkyRequest{Path: "/_rpc/Save", Body: body,
					Query:   map[string]any{"rid": "bench-" + jsonInt(i)},
					Headers: map[string]any{"X-Sky-Page": tok, "X-Sky-Tags": tags}}
				initRoot := SpaTagRoot(initVal)
				var check, issue []any
				for j, v := range vals {
					r := SpaTagRoot(v)
					check = append(check, jsonInt(j+1)+" "+r+" "+initRoot)
					issue = append(issue, jsonInt(j+1)+" "+r)
				}
				check = append(check, jsonInt(listID)+" "+AsString(Spa_trustWitnessRoot(body, 0, "id", "777"))+" "+SpaTagRoot("[]"))
				res := Spa_trustCheck(req, check).(SkyResult[any, any])
				if res.Tag != 0 {
					b.Fatalf("refused: %v", res.ErrValue.(SkyResponse).Body)
				}
				claim := Spa_trustClaim(res.OkValue).(SkyResult[any, any])
				if claim.Tag != 0 {
					b.Fatalf("claim refused: %v", claim.ErrValue.(SkyResponse).Body)
				}
				out := Spa_trustIssue(claim.OkValue, issue,
					SkyResponse{Status: 200, ContentType: "application/json", Body: answerBody}).(SkyResponse)
				if out.Status != 200 {
					b.Fatalf("answer: %d %s", out.Status, out.Body)
				}
				h := canonicalHeaders(out.Headers)
				client.answer(h["X-Sky-Page"], h["X-Sky-Tags"])
				tagBytes = len(h["X-Sky-Tags"])
				respBytes = len("X-Sky-Page: \r\n") + len(h["X-Sky-Page"]) + len("X-Sky-Tags: \r\n") + len(h["X-Sky-Tags"])
				reqBytes = len("X-Sky-Page: \r\nX-Sky-Tags: \r\n") + len(tok) + len(tags) + len(body) - len(`{"spaWit_":""}`)
			}
			b.ReportMetric(float64(respBytes), "answer-header-bytes")
			b.ReportMetric(float64(tagBytes), "answer-tag-bytes")
			b.ReportMetric(float64(reqBytes), "request-trust-bytes")
		})
	}
}
