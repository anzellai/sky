//go:build !js

package rt

// Two Sky.Spa backend replicas on one shared store (v0.33.0 P3,
// docs/skyspa/auto-split.md §30). Each replica is a separate process (this
// test binary, started again as a helper) that serves the signed-value
// kernels over HTTP the way the generated backend calls them, behind the
// process replay cache (spa_rpc_dedupe.go). The test drives both:
//
//   - a tag one replica issues passes on the other;
//   - a retry on the other replica of a request that already ran gets the
//     saved answer and never runs the effect again (the effect appends a
//     line to a file both replicas share);
//   - a value the first replica has since replaced is stale on the other
//     (409);
//   - a session signed out on one replica is refused on the other.
//
// The store is a real PostgreSQL cluster (it fails without one unless
// SKY_LIVE_TESTS=skip), redis (miniredis, in this process, over TCP) and a
// SQLite file both processes open.

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/alicebob/miniredis/v2"
)

const spaReplicaRoleEnv = "SKY_SPA_REPLICA_ROLE"

// TestSpaReplicaHelper is the replica process. It does nothing in a normal
// run.
func TestSpaReplicaHelper(t *testing.T) {
	if os.Getenv(spaReplicaRoleEnv) != "serve" {
		return
	}
	effects := os.Getenv("SKY_SPA_REPLICA_EFFECTS")
	if res := Spa_trustBoot("1 field:plan", true).(func() any)().(SkyResult[any, any]); res.Tag != 0 {
		fmt.Println("BOOT_ERR", res.ErrValue)
		os.Exit(3)
	}
	basic := SpaTagRoot(`"Basic"`)
	mux := http.NewServeMux()
	mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		meta := AsString(Spa_trustSeed(replicaRequest(r, ""), []any{"1 " + basic}))
		writeReplica(w, SkyResponse{Status: 200, ContentType: "text/html", Body: meta})
	})
	mux.HandleFunc("/_rpc/", func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		req := replicaRequest(r, string(body))
		var in struct{ Plan string }
		_ = json.Unmarshal(body, &in)
		entries := []any{"1 " + SpaTagRoot(jsonQuote(in.Plan)) + " " + basic}
		res := Spa_trustCheck(req, entries).(SkyResult[any, any])
		if res.Tag != 0 {
			writeReplica(w, res.ErrValue.(SkyResponse))
			return
		}
		switch r.URL.Path {
		case "/_rpc/Export":
			writeReplica(w, Spa_trustIssue(res.OkValue, []any{}, SkyResponse{Status: 200, Body: `{"note":"exported"}`}).(SkyResponse))
		case "/_rpc/Upgrade", "/_rpc/Downgrade":
			claim := Spa_trustClaim(res.OkValue).(SkyResult[any, any])
			if claim.Tag != 0 {
				writeReplica(w, claim.ErrValue.(SkyResponse))
				return
			}
			// The effect: one line per run, in a file both replicas share.
			f, err := os.OpenFile(effects, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600)
			if err == nil {
				_, _ = f.WriteString(r.URL.Path + "\n")
				_ = f.Close()
			}
			plan := `"Pro"`
			if r.URL.Path == "/_rpc/Downgrade" {
				plan = `"Basic"`
			}
			out := Spa_trustIssue(claim.OkValue, []any{"1 " + SpaTagRoot(plan)},
				SkyResponse{Status: 200, ContentType: "application/json", Body: `{"plan":` + plan + `}`}).(SkyResponse)
			writeReplica(w, out)
		default:
			http.NotFound(w, r)
		}
	})
	mux.HandleFunc("/signout", func(w http.ResponseWriter, r *http.Request) {
		sid, exp := spaRequestSid(replicaRequest(r, "").Cookies)
		if err := spaEndSid(sid, exp); err != nil {
			http.Error(w, err.Error(), 503)
			return
		}
		w.WriteHeader(200)
	})
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		fmt.Println("LISTEN_ERR", err)
		os.Exit(3)
	}
	fmt.Printf("REPLICA_PORT=%d\n", ln.Addr().(*net.TCPAddr).Port)
	_ = http.Serve(ln, spaRpcDedupeMiddleware(mux))
}

func replicaRequest(r *http.Request, body string) SkyRequest {
	h := map[string]any{}
	for k := range r.Header {
		h[k] = r.Header.Get(k)
	}
	q := map[string]any{}
	for k := range r.URL.Query() {
		q[k] = r.URL.Query().Get(k)
	}
	c := map[string]string{}
	for _, ck := range r.Cookies() {
		c[ck.Name] = ck.Value
	}
	return SkyRequest{Method: r.Method, Path: r.URL.Path, Body: body, Headers: h, Query: q, Cookies: c}
}

func writeReplica(w http.ResponseWriter, resp SkyResponse) {
	for k, v := range resp.Headers {
		w.Header().Set(k, v)
	}
	if resp.ContentType != "" {
		w.Header().Set("Content-Type", resp.ContentType)
	}
	if resp.Status == 0 {
		resp.Status = 200
	}
	w.WriteHeader(resp.Status)
	_, _ = io.WriteString(w, resp.Body)
}

type spaReplica struct {
	port int
	cmd  *exec.Cmd
}

func startSpaReplica(t *testing.T, env []string) *spaReplica {
	t.Helper()
	cmd := exec.Command(os.Args[0], "-test.run=^TestSpaReplicaHelper$", "-test.timeout=300s")
	cmd.Env = append(os.Environ(), append(env, spaReplicaRoleEnv+"=serve")...)
	out, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	cmd.Stderr = io.Discard
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	rep := &spaReplica{cmd: cmd}
	t.Cleanup(func() {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
	})
	got := make(chan int, 1)
	go func() {
		sc := bufio.NewScanner(out)
		for sc.Scan() {
			var p int
			if _, err := fmt.Sscanf(sc.Text(), "REPLICA_PORT=%d", &p); err == nil {
				got <- p
			}
		}
		close(got)
	}()
	select {
	case p, ok := <-got:
		if !ok {
			t.Fatal("the replica exited before it listened")
		}
		rep.port = p
	case <-time.After(60 * time.Second):
		t.Fatal("the replica never listened")
	}
	return rep
}

// replicaTab is one page, as the wasm client keeps it.
type replicaTab struct {
	cookie string
	client *spaClientTrust
}

func (rep *spaReplica) open(t *testing.T, cookie string) *replicaTab {
	t.Helper()
	req, _ := http.NewRequest("GET", fmt.Sprintf("http://127.0.0.1:%d/", rep.port), nil)
	if cookie != "" {
		req.Header.Set("Cookie", cookie)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	b, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	tab := &replicaTab{cookie: cookie, client: &spaClientTrust{tags: map[string][]string{}}}
	tab.client.seed(metaContent(string(b), "sky-page"), metaContent(string(b), "sky-tags"))
	return tab
}

// rpc sends msg with the tab's token and tags; a 200 answer updates them
// unless keep is set (a lost answer).
func (rep *spaReplica) rpc(t *testing.T, tab *replicaTab, msg, rid, plan string, lost bool) (int, http.Header, string) {
	t.Helper()
	url := fmt.Sprintf("http://127.0.0.1:%d/_rpc/%s", rep.port, msg)
	if rid != "" {
		url += "?rid=" + rid
	}
	req, _ := http.NewRequest("POST", url, strings.NewReader(`{"plan":`+jsonQuote(plan)+`}`))
	tok, tags := tab.client.headers()
	req.Header.Set("X-Sky-Page", tok)
	req.Header.Set("X-Sky-Tags", tags)
	if tab.cookie != "" {
		req.Header.Set("Cookie", tab.cookie)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	b, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode == 200 && !lost {
		tab.client.answer(resp.Header.Get("X-Sky-Page"), resp.Header.Get("X-Sky-Tags"))
	}
	return resp.StatusCode, resp.Header, string(b)
}

func (rep *spaReplica) signOut(t *testing.T, cookie string) {
	t.Helper()
	req, _ := http.NewRequest("POST", fmt.Sprintf("http://127.0.0.1:%d/signout", rep.port), nil)
	req.Header.Set("Cookie", cookie)
	resp, err := http.DefaultClient.Do(req)
	if err != nil || resp.StatusCode != 200 {
		t.Fatalf("sign-out: %v %v", err, resp)
	}
	_ = resp.Body.Close()
}

func countEffects(t *testing.T, path string) int {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		return 0
	}
	return strings.Count(string(b), "\n")
}

func exerciseSpaReplicas(t *testing.T, kind, path string) {
	dir := t.TempDir()
	secret := strings.Repeat("r", 40)
	effects := filepath.Join(dir, "effects.log")
	env := []string{
		"ENV=development",
		"SKY_DATA_DIR=" + dir,
		"SKY_SPA_SESSION_SECRET=" + secret,
		"SKY_LIVE_STORE=" + kind,
		"SKY_LIVE_STORE_PATH=" + path,
		"SKY_SPA_REPLICA_EFFECTS=" + effects,
	}
	a := startSpaReplica(t, env)
	b := startSpaReplica(t, env)
	// The parent mints the session cookie with the replicas' secret (not
	// this process's own key, which Spa_sessionSecret resolves once).
	res := Spa_signSession(Secret{v: secret}, "", map[string]any{"p0": "alice"}).(SkyResult[any, any])
	if res.Tag != 0 {
		t.Fatalf("sign: %#v", res)
	}
	cookie := "sky_spa=" + res.OkValue.(string)
	if _, ok := okClaims(Auth_verifyToken(Secret{v: secret}, res.OkValue.(string))); !ok {
		t.Fatal("the cookie must verify under the replicas' secret")
	}

	tab := a.open(t, cookie)
	if st, _, body := b.rpc(t, tab, "Export", "", "Basic", false); st != 200 {
		t.Fatalf("a seed tag from replica A must pass on B: %d %s", st, body)
	}
	// Upgrade on A; the answer is lost on the way back.
	stale := &replicaTab{cookie: cookie, client: &spaClientTrust{tags: map[string][]string{}}}
	stale.client.seed(tab.client.headers())
	st, _, first := a.rpc(t, tab, "Upgrade", "x1-1", "Basic", true)
	if st != 200 || countEffects(t, effects) != 1 {
		t.Fatalf("the first run on A: %d effects=%d", st, countEffects(t, effects))
	}
	// The client retries the same id on replica B: the saved answer, no
	// second effect.
	st, h, again := b.rpc(t, tab, "Upgrade", "x1-1", "Basic", false)
	if st != 200 || again != first || h.Get("X-Sky-Rpc-Replayed") != "1" {
		t.Fatalf("a retry on B must get A's answer: %d %q %q", st, again, first)
	}
	if n := countEffects(t, effects); n != 1 {
		t.Fatalf("the effect ran %d times across the replicas", n)
	}
	// A tag A issued passes on B.
	if st, _, body := b.rpc(t, tab, "Export", "", "Pro", false); st != 200 {
		t.Fatalf("a tag from A's answer must pass on B: %d %s", st, body)
	}
	// The old value (before the upgrade) is stale on B.
	if st, _, body := b.rpc(t, stale, "Export", "", "Basic", false); st != http.StatusConflict {
		t.Fatalf("a value A replaced must be stale on B: %d %s", st, body)
	}
	// Sign-out on B; A refuses the old cookie's page.
	b.signOut(t, cookie)
	if st, h, _ := a.rpc(t, tab, "Export", "", "Pro", false); st != http.StatusConflict || h.Get("X-Sky-Status") != "reload" {
		t.Fatalf("a session signed out on B must be refused on A: %d", st)
	}
}

func TestSpaReplicas_Postgres(t *testing.T) {
	dsn := liveAnalyticsCluster(t, "spa-replicas")
	exerciseSpaReplicas(t, "postgres", dsn)
}

func TestSpaReplicas_Redis(t *testing.T) {
	mr, err := miniredis.Run()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(mr.Close)
	exerciseSpaReplicas(t, "redis", mr.Addr())
}

func TestSpaReplicas_SQLite(t *testing.T) {
	exerciseSpaReplicas(t, "sqlite", filepath.Join(t.TempDir(), "shared.db"))
}
