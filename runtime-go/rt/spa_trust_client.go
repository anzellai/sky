package rt

// spa_trust_client.go — the client half of Sky.Spa signed values (v0.33.0,
// docs/skyspa/auto-split.md §30): the page token and the tags the server
// sent, kept in memory only (never in storage), sent back on every RPC.
//
// The client does not read a tag. It keeps the last few tags of each source
// (an answer can arrive while a request built from the older value is still
// waiting to be sent) and sends them all; the server picks the one that
// matches the value. No build tag: the wasm client uses it (http_wasm.go),
// and the native tests check it.

import (
	"strconv"
	"strings"
	"sync"
)

// spaCarryRoute is the boot request that carries stored signed values to a
// new page (spa_trust_carry.go).
const spaCarryRoute = "__spaCarry"

// spaClientTagsPerSource is how many tags the client keeps per source.
const spaClientTagsPerSource = 3

// spaClientTrust is the page's token and tags.
type spaClientTrust struct {
	mu    sync.Mutex
	token string
	// tags per source id, newest last.
	tags  map[string][]string
	order []string
	// routes is the per-route tag table (`<meta name="sky-tag-routes">`):
	// per Msg constructor, the source ids its handler checks. nil when the
	// page has none; a route not in it gets every tag.
	routes map[string]map[string]bool
}

var spaTrustClient = &spaClientTrust{tags: map[string][]string{}}

// seed sets the token and tags from the server-rendered document.
func (c *spaClientTrust) seed(token, tags string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if token != "" {
		c.token = token
	}
	c.addLocked(tags)
}

// answer takes an RPC answer's X-Sky-Page and X-Sky-Tags.
func (c *spaClientTrust) answer(token, tags string) {
	c.seed(token, tags)
}

func (c *spaClientTrust) addLocked(tags string) {
	for _, t := range strings.Split(tags, ",") {
		t = strings.TrimSpace(t)
		id, _, ok := strings.Cut(t, ".")
		if !ok {
			continue
		}
		if _, err := strconv.ParseUint(id, 10, 16); err != nil {
			continue
		}
		cur, seen := c.tags[id]
		if !seen {
			c.order = append(c.order, id)
		}
		dup := false
		for _, x := range cur {
			if x == t {
				dup = true
			}
		}
		if dup {
			continue
		}
		cur = append(cur, t)
		if len(cur) > spaClientTagsPerSource {
			cur = cur[len(cur)-spaClientTagsPerSource:]
		}
		c.tags[id] = cur
	}
}

// setRoutes reads the per-route tag table: `<Ctor>=<id>.<id>;…`.
func (c *spaClientTrust) setRoutes(table string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if strings.TrimSpace(table) == "" {
		return
	}
	routes := map[string]map[string]bool{}
	for _, entry := range strings.Split(table, ";") {
		name, ids, ok := strings.Cut(strings.TrimSpace(entry), "=")
		if !ok || name == "" {
			continue
		}
		set := map[string]bool{}
		for _, id := range strings.Split(ids, ".") {
			if _, err := strconv.ParseUint(id, 10, 16); err == nil {
				set[id] = true
			}
		}
		routes[name] = set
	}
	c.routes = routes
}

// headers is the token and the tags to send ("" when there are none).
func (c *spaClientTrust) headers() (token, tags string) {
	return c.headersFor("")
}

// headersFor is the token and the tags to send to the RPC route `route` (a
// Msg constructor): only the tags of the sources that route checks, when the
// page's tag table names it, else every tag.
func (c *spaClientTrust) headersFor(route string) (token, tags string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	want, known := c.routes[route]
	var all []string
	for _, id := range c.order {
		if known && !want[id] {
			continue
		}
		all = append(all, c.tags[id]...)
	}
	return c.token, strings.Join(all, ",")
}

// spaRpcRoute is the Msg constructor of an RPC URL (`/_rpc/Save?rid=…` is
// `Save`), "" for any other URL.
func spaRpcRoute(url string) string {
	rest, ok := strings.CutPrefix(url, "/_rpc/")
	if !ok {
		return ""
	}
	if i := strings.IndexAny(rest, "?#"); i >= 0 {
		rest = rest[:i]
	}
	return rest
}
