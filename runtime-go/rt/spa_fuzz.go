package rt

// Coverage-guided `sky fuzz` (docs/tooling/testing.md, "Property-based
// fuzzing").
//
// A guided fuzz harness is built with in-process counters: the compiler
// renders each coverage marker (one per top-level Sky definition and one per
// `case` arm, rust/crates/lower/src/coverage.rs) as `rt.CovHit(<id>)`. CovHit
// counts the id. Spa_fuzzGreybox runs the fuzz loop in this process: after
// each Msg sequence it reads which ids the sequence reached for the first
// time, keeps the sequence when there is one, and builds later sequences by
// mutating the kept ones, the ones that first reached a rarely reached id
// most often. Every random choice comes from the one seed, so a run is
// reproducible.

import (
	"fmt"
	"math/rand"
	"os"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
)

// covIDs bounds the ids CovHit counts (a program has a few thousand). An id
// past it is ignored.
const covIDs = 1 << 18

var (
	// covHits counts every hit of every id.
	covHits [covIDs]uint32
	// covSeen marks the ids a kept count has reached.
	covSeen [covIDs / 64]uint64
	// covFresh marks the ids reached since the last covTake that are not in
	// covSeen. covFreshIDs lists them in the order they were reached.
	covFresh    [covIDs / 64]uint64
	covFreshMu  sync.Mutex
	covFreshIDs []int
)

// CovHit counts coverage marker `id`. Emitted only into a guided `sky fuzz`
// harness (`codegen::emit_program_instrumented`). An id already seen costs
// one atomic add and one atomic load.
func CovHit(id int) {
	if id < 0 || id >= covIDs {
		return
	}
	atomic.AddUint32(&covHits[id], 1)
	w, b := id>>6, uint64(1)<<(uint(id)&63)
	if atomic.LoadUint64(&covSeen[w])&b != 0 {
		return
	}
	if !casOr(&covFresh[w], b) {
		return
	}
	covFreshMu.Lock()
	covFreshIDs = append(covFreshIDs, id)
	covFreshMu.Unlock()
}

// casOr sets bit b in *p. False when it was already set.
func casOr(p *uint64, b uint64) bool {
	for {
		old := atomic.LoadUint64(p)
		if old&b != 0 {
			return false
		}
		if atomic.CompareAndSwapUint64(p, old, old|b) {
			return true
		}
	}
}

// casAndNot clears bit b in *p.
func casAndNot(p *uint64, b uint64) {
	for {
		old := atomic.LoadUint64(p)
		if atomic.CompareAndSwapUint64(p, old, old&^b) {
			return
		}
	}
}

// covTake clears the fresh ids and returns them. With keep they join covSeen
// (they count as reached); without, they are dropped and can count again.
func covTake(keep bool) []int {
	covFreshMu.Lock()
	ids := covFreshIDs
	covFreshIDs = nil
	covFreshMu.Unlock()
	for _, id := range ids {
		w, b := id>>6, uint64(1)<<(uint(id)&63)
		casAndNot(&covFresh[w], b)
		if keep {
			casOr(&covSeen[w], b)
		}
	}
	return ids
}

// covFreshCount is how many fresh ids are waiting for covTake.
func covFreshCount() int {
	covFreshMu.Lock()
	defer covFreshMu.Unlock()
	return len(covFreshIDs)
}

// covSeenIDs lists every id in covSeen, ascending.
func covSeenIDs() []int {
	var out []int
	for w := range covSeen {
		v := atomic.LoadUint64(&covSeen[w])
		for bit := 0; v != 0; bit++ {
			if v&1 != 0 {
				out = append(out, w*64+bit)
			}
			v >>= 1
		}
	}
	return out
}

// covWriteSeen writes the reached ids, one per line, to the file
// SKY_FUZZ_COV_OUT names (`sky fuzz` reads it for "arms reached"). No-op when
// the variable is unset.
func covWriteSeen() {
	path := os.Getenv("SKY_FUZZ_COV_OUT")
	if path == "" {
		return
	}
	var b strings.Builder
	for _, id := range covSeenIDs() {
		b.WriteString(strconv.Itoa(id))
		b.WriteByte('\n')
	}
	_ = os.WriteFile(path, []byte(b.String()), 0o644)
}

// fuzzPair splits a Sky 2-tuple of any instantiation (`T2[Model, Cmd]`,
// `T2[Msg, Seed]`) into its two fields.
func fuzzPair(pair any) (any, any) {
	rv := reflect.ValueOf(pair)
	if rv.Kind() == reflect.Struct {
		a, b := rv.FieldByName("V0"), rv.FieldByName("V1")
		if a.IsValid() && b.IsValid() {
			return a.Interface(), b.Interface()
		}
	}
	panic(fmt.Sprintf("sky fuzz: expected a pair, got %T", stackShallow(pair)))
}

// The longest fresh sequence, and the longest a mutation may grow one to.
const (
	fuzzFreshMax  = 8
	fuzzMutateMax = 32
)

// fuzzEntry is a kept sequence and the ids it reached first.
type fuzzEntry struct {
	seq []any
	ids []int
	// picked counts the mutations of this entry so far.
	picked int
}

// Spa_fuzzGreybox runs the model no-panic net for `budget` Msgs, from the
// model `model0`, with Msgs from `gen` (`Seed -> ( Msg, Seed )`, threaded from
// `seed`) folded through `update`. Each sequence starts from model0.
//
// Guided (`guided` True, a harness built with CovHit counters): a sequence
// that reaches a marker no earlier sequence reached is kept: for each step
// that reached one, the prefix that ends at that step. Seven of eight later
// sequences mutate a kept one: append one or two fresh Msgs, replace one Msg,
// or splice the start of one kept sequence onto the end of another. A kept
// sequence is picked with a weight of 1 / ((1 + h) * (1 + p)), where h is how
// often the rarest marker it reached first has been hit and p how often it
// was mutated already: the sequence that reached a rare state is extended
// most, and one whose mutations find nothing gives way to the others.
// Unguided: every sequence is fresh. The generator's own counts are dropped
// before each sequence runs, so only `update` and what it calls guide the
// loop.
//
// A sequence that panics is shrunk to the fewest Msgs from model0 that still
// panic (the prefix up to the panic, then single Msgs removed while it still
// panics). Its steps go to stderr, and the panic is raised again, so the
// program's panic net reports and classifies it as before. Returns the
// summary line.
func Spa_fuzzGreybox(budget, seed, model0, gen, update, guided any) any {
	StackGuard()
	steps := AsInt(budget)
	g := AsBool(guided)
	rng := rand.New(rand.NewSource(int64(AsInt(seed)))) // #nosec G404 -- a seeded generator for a reproducible fixture, not a secret
	s := seed
	fresh := func(n int) []any {
		out := make([]any, 0, n)
		for i := 0; i < n; i++ {
			msg, next := fuzzPair(SkyCall(gen, s))
			s = next
			out = append(out, msg)
		}
		return out
	}
	// run folds seq from model0. `at` is the step that panicked (-1: none).
	// `marks[i]` is how many fresh ids had been counted after step i.
	run := func(seq []any) (at int, marks []int, r any) {
		m := model0
		for i, msg := range seq {
			failed := func() (failed bool) {
				defer func() {
					if x := recover(); x != nil {
						r, failed = x, true
					}
				}()
				m, _ = fuzzPair(SkyCall(update, msg, m))
				return false
			}()
			if failed {
				return i, marks, r
			}
			marks = append(marks, covFreshCount())
		}
		return -1, marks, nil
	}
	var pool []fuzzEntry
	pick := func() []any {
		weights := make([]float64, len(pool))
		total := 0.0
		for i, e := range pool {
			least := uint32(1<<32 - 1)
			for _, id := range e.ids {
				if h := atomic.LoadUint32(&covHits[id]); h < least {
					least = h
				}
			}
			weights[i] = 1 / (float64(1+least) * float64(1+e.picked))
			total += weights[i]
		}
		x := rng.Float64() * total
		for i, w := range weights {
			if x < w {
				pool[i].picked++
				return pool[i].seq
			}
			x -= w
		}
		pool[len(pool)-1].picked++
		return pool[len(pool)-1].seq
	}
	mutate := func() []any {
		StackGuard()
		seq := append([]any(nil), pick()...)
		switch op := rng.Intn(6); {
		case op <= 2:
			seq = append(seq, fresh(1)...)
		case op == 3:
			seq = append(seq, fresh(2)...)
		case op == 4:
			seq[rng.Intn(len(seq))] = fresh(1)[0]
		default:
			other := pool[rng.Intn(len(pool))].seq
			seq = append(seq[:1+rng.Intn(len(seq))], other[rng.Intn(len(other)):]...)
		}
		if len(seq) > fuzzMutateMax {
			seq = seq[:fuzzMutateMax]
		}
		return seq
	}
	covTake(false) // init's counts are not a sequence's
	used, seqs := 0, 0
	for used < steps {
		var seq []any
		if g && len(pool) > 0 && rng.Intn(8) != 0 {
			seq = mutate()
		} else {
			seq = fresh(1 + rng.Intn(fuzzFreshMax))
		}
		if len(seq) > steps-used {
			seq = seq[:steps-used]
		}
		covTake(false)
		at, marks, r := run(seq)
		seqs++
		if at >= 0 {
			covTake(true)
			fuzzReportPanic(seq[:at+1], func(c []any) int { StackGuard(); a, _, _ := run(c); return a })
			covTake(true)
			covWriteSeen()
			panic(r)
		}
		used += len(seq)
		// Each step that reached a new marker keeps the prefix that ends at
		// it, so a Msg appended to that prefix runs in the state that reached
		// the marker.
		ids := covTake(true)
		if g {
			from := 0
			for i, upto := range marks {
				if upto > from && upto <= len(ids) {
					pool = append(pool, fuzzEntry{seq: seq[:i+1], ids: ids[from:upto]})
					from = upto
				}
			}
		}
	}
	covWriteSeen()
	mode := "guided"
	if !g {
		mode = "unguided"
	}
	return fmt.Sprintf("%d steps in %d sequences (%s, %d kept), no unclassified panic", used, seqs, mode, len(pool))
}

// fuzzReportPanic shrinks a panicking sequence and prints its steps.
func fuzzReportPanic(seq []any, run func([]any) int) {
	cur := seq
	for i := 0; i < len(cur)-1; {
		cand := append(append([]any(nil), cur[:i]...), cur[i+1:]...)
		if at := run(cand); at >= 0 {
			cur = cand[:at+1]
		} else {
			i++
		}
	}
	names := make([]string, len(cur))
	for i, m := range cur {
		names[i] = Basics_toString(m)
	}
	fmt.Fprintf(os.Stderr, "sky fuzz: panicking sequence (%d Msg(s) from init): %s\n", len(cur), strings.Join(names, ", "))
}

// The effect counter of `sky fuzz --forge` (rust/crates/sky/src/forge.rs,
// docs/tooling/testing.md). The forge driver runs the Sky.Spa backend with
// SKY_SPA_FORGE_EFFECTS naming a file, sends one forged request at a time,
// and reads the lines each request added. A database statement appends
// `db.statement` (spa_forge.go records it in the driver, which sees every
// statement; only some database kernels open a span). A Std.Auth operation
// (`auth.*`), an outbound HTTP call (`http <METHOD>`) and a file operation
// (`file.*`) append their span name, and a Std.Session store read or write
// appends `session.state-read` / `session.state-write` (session_state.go).
// A kernel of a family in forgeKernelFamilies appends `kernel <Symbol>` when
// an arm calls it (spaForgeKernel). Unset, as in every deployment, the cost
// is one atomic load per span or kernel call.
//
// Every server arm whose static effect set (the split's partition, the same
// set the trust gate reads) holds a guarded family also appends
// `arm <Msg> <Families>` when it runs past the guard: the split passes the
// arm's Msg through Spa_forgeArm before `update` (spa_split.rs, v0.33.0). So
// an arm that reaches a family no span or kernel counts (Secret, Crypto,
// System, Image, …) is still an effect the forge sees, and a signed-out caller
// that reaches it, or a forged read-set that reaches it when the honest one
// does not, fails the run.
//
// The families mirror the Sky.Spa trust gate (rust/crates/project/src/
// spa_trust.rs, every server family less UNGUARDED_EFFECTS): each guarded
// family is in forgeSpanFamilies, forgeKernelFamilies or forgeArmFamilies,
// and `forge_counter_covers_every_guarded_family` (rust/crates/project/tests)
// fails when a guarded family is in none.

// forgeSpanFamilies are counted through a span (or the driver's statement
// hook) their kernels already open, by the span name prefix.
var forgeSpanFamilies = map[string]string{
	"Db":         "db.statement",
	"Schema":     "db.statement",
	"Table":      "db.statement",
	"Auth":       "auth.",
	"AuthK":      "auth.",
	"Http":       "http ",
	"HttpStream": "http ",
	"Ai":         "http ",
	"File":       "file.",
}

// forgeKernelFamilies are counted at the kernel: every exported kernel of
// the family calls spaForgeKernel first.
var forgeKernelFamilies = []string{
	"Analytics", "Audit", "Cache", "Egress", "Email", "Jobs", "Passkey", "Process",
	"PubSub", "Subprocess", "Sync", "Totp", "Watch",
}

// forgeArmFamilies are counted only by the arm marker (Spa_forgeArm), each
// with the reason a span or kernel count cannot see them: the backend's own
// plumbing calls them on every request, or they are pure.
var forgeArmFamilies = map[string]string{
	"AiDevice":        "the server side of a device slot answers through the Ai slot's HTTP call",
	"Admission":       "the admission gate the backend runs for every request",
	"Cli":             "a terminal host loop; not reachable from a Sky.Spa backend request",
	"Config":          "configuration read at start-up",
	"Cpace":           "a pure key exchange step over the arm's own values",
	"Crypto":          "a pure computation; the key it uses comes from a counted family or the source",
	"Csv":             "reads a server file through the File kernels' span",
	"Image":           "a pure computation over the request's bytes (fonts load through a file read)",
	"Io":              "standard input and output of the server process",
	"Kdf":             "a pure key derivation over the arm's own values",
	"Kx":              "a pure key agreement over the arm's own values",
	"Live":            "the Sky.Live host loop; not reachable from a Sky.Spa backend request",
	"Middleware":      "the backend's own request plumbing, run for every request",
	"Money":           "a pure computation",
	"Noise":           "a pure handshake step over the arm's own values",
	"Origin":          "an environment read and a pure URL build; the request it builds is counted by the Http span",
	"RateLimit":       "the backend's own request plumbing, run for every request",
	"Secret":          "an environment read the backend's plumbing also makes per request",
	"Server":          "the backend's own request plumbing, run for every request",
	"ServerStream":    "the server side of a response stream the route itself answers",
	"ServerWebSocket": "the server side of a WebSocket the route itself answers",
	"Sign":            "a pure signature over the arm's own values",
	"Std":             "the backend's own security plumbing, run for every request",
	"System":          "an environment read the backend's plumbing also makes per request",
	"Tui":             "a terminal host loop; not reachable from a Sky.Spa backend request",
	"Webview":         "a desktop host loop; not reachable from a Sky.Spa backend request",
}

var (
	forgeOn   atomic.Bool
	forgeMu   sync.Mutex
	forgeFile *os.File
)

func init() {
	path := os.Getenv("SKY_SPA_FORGE_EFFECTS")
	if path == "" {
		return
	}
	f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o600) // #nosec G304 -- a runtime-owned path (project directory or an operator setting)
	if err != nil {
		fmt.Fprintf(os.Stderr, "sky fuzz --forge: cannot open the effect log: %v\n", err)
		return
	}
	forgeFile = f
	forgeOn.Store(true)
}

// forgeEffectFamily reports whether span `name` is a server effect the forge
// driver counts.
func forgeEffectFamily(name string) bool {
	if name == "db.statement" ||
		strings.HasPrefix(name, "auth.") ||
		strings.HasPrefix(name, "http ") ||
		strings.HasPrefix(name, "file.") ||
		strings.HasPrefix(name, "session.state-") ||
		strings.HasPrefix(name, "arm ") {
		return true
	}
	if sym, ok := strings.CutPrefix(name, "kernel "); ok {
		family, _, _ := strings.Cut(sym, "_")
		for _, f := range forgeKernelFamilies {
			if f == family {
				return true
			}
		}
	}
	return false
}

// forgeActive reports whether the forge counter is on. Never in production
// (v0.33.0): the variable is a test seam, refused at start, and ignored here
// too for a production flag the start-up check could not see yet.
func forgeActive() bool {
	return forgeOn.Load() && !productionFromEnv()
}

// spaForgeKernel records a call of the kernel `sym` (`Email_send`) when the
// forge counter is on.
func spaForgeKernel(sym string) {
	if !forgeActive() {
		return
	}
	spaForgeEffect("kernel " + sym)
}

// spaForgeEffect records span `name` when the forge counter is on.
func spaForgeEffect(name string) {
	if !forgeActive() || !forgeEffectFamily(name) {
		return
	}
	forgeMu.Lock()
	_, _ = forgeFile.WriteString(name + "\n")
	forgeMu.Unlock()
}

// Spa_forgeArm is the `Ffi.kernel "Spa_forgeArm"` alias the split's backend
// wraps a server arm's Msg in, before `update`, when the arm's static effect
// set holds a guarded family: `update (spaForgeArm_ "Save" "Crypto,Secret"
// (Save p.x)) m`. It returns the Msg unchanged and, when the forge counter is
// on, records `arm <Msg> <Families>`.
func Spa_forgeArm(name, families, msg any) any {
	if forgeActive() {
		spaForgeEffect("arm " + AsString(name) + " " + AsString(families))
	}
	return msg
}
