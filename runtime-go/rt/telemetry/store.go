// Package telemetry implements Sky's Hot-tier observability storage:
// in-memory ring buffers for logs + traces and lock-free counters /
// gauges / histograms for metrics. Backs the /_sky/metrics Prometheus
// endpoint, the /_sky/console dashboard (Phase 1.1b), and the
// structured-log access trail.
//
// Design (full reasoning in docs/v1-rfc/1-observability.md):
//
//   - DEFAULT-ON, zero configuration. AI-generated Sky apps get
//     observability for free.
//
//   - In-memory only. ~7 MB RAM steady-state. Never writes to the
//     user's SQLite database. The Warm tier (separate
//     `_sky/telemetry.db`) and Cold tier (OTLP export) are opt-in
//     on top of this.
//
//   - Lock-free reads via atomic snapshots. The /_sky/console
//     dashboard polls every second; the hot path (Sky.Live dispatch,
//     HTTP middleware) must not block on read traffic.
//
//   - High-cardinality safe: each metric's label combinations are
//     capped at 10,000 entries (Prometheus convention) — per metric
//     NAME, so one noisy family cannot freeze its neighbours — with
//     a 50,000-series global backstop across all families (wire
//     input can mint unlimited names). Beyond a cap we drop new
//     combinations with a one-shot warning, instead of unbounded
//     growth; the warning dedupe map is itself capped (a guard must
//     not accumulate what it guards against).
//
//   - Tick noise: counters and histograms always bump; log lines
//     emit only when the dispatcher decides (state-change-based —
//     see dispatcher integration in Step 5).
package telemetry

import (
	"sky-app/rt/stackhi"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// Store is the per-process telemetry buffer. One singleton per Sky
// binary; the `Default` global is initialised in `init()` and is what
// the HTTP middleware / Live dispatcher write into.
//
// Field grouping mirrors the three Hot-tier sub-buffers:
//
//   - counters / gauges / histograms — Prometheus-shaped metrics
//   - logs — structured log ring buffer
//   - traces — span ring buffer (OTel-shaped)
//
// All operations are safe for concurrent use. Writes take the
// per-buffer mutex; reads use a copy-on-read snapshot.
type Store struct {
	// metric map mutex. Only protects MAP SHAPE — values inside are
	// atomics so updates don't contend on this lock.
	metricsMu sync.RWMutex
	counters  map[seriesKey]*counterSeries
	gauges    map[seriesKey]*gaugeSeries
	hists     map[seriesKey]*histogramSeries

	// Label-combination cap per metric name. Beyond this we drop new
	// label sets to prevent unbounded growth from
	// high-cardinality bugs.
	cardinalityCap int
	// cardinalityWarned dedupes the one-per-name overflow warning.
	// Guarded by metricsMu (checkCardinality only runs under the
	// write lock). BOUNDED at cardinalityWarnCap: it is written
	// exclusively AFTER the series cap trips, on names that arrive
	// straight off the ingest wire — it used to be the unbounded
	// accumulator that survived the very guard it reported on. Once
	// the cap fills, ONE summary line is emitted
	// (cardinalityWarnsSummarised) and further names are dropped
	// unremembered — a duplicate warning line is a far smaller cost
	// than an unbounded map.
	cardinalityWarned          map[string]bool
	cardinalityWarnsSummarised bool
	// globalSeriesCap backstops the per-name cap: per-name bounds
	// each family, but wire input can mint unlimited FAMILIES.
	// Total series across counters+gauges+histograms stay bounded.
	// Guarded by metricsMu, like the counts below.
	globalSeriesCap int
	totalSeries     int
	seriesPerName   map[string]int
	globalCapWarned bool

	// Ring buffers.
	logs   *logRing
	traces *traceRing

	// Start time, for `process_start_time_seconds`.
	startedAt time.Time

	// Optional write-through persistence to SQLite (console.db).
	// Enabled when SKY_CONSOLE_DB_PATH is set — a private deploy platform injects it
	// on Pro+ tenants.  Nil = in-RAM only.  See persist.go.
	persistMu           sync.RWMutex
	enableMu            sync.Mutex // serialises EnablePersistence; see persist.go
	persist             *persistence
	persistOverflowOnce sync.Map
}

// seriesKey identifies a metric series by name + sorted label string.
// Sorted-label is canonical so {a=1,b=2} and {b=2,a=1} collapse to
// one key.
type seriesKey struct {
	name   string
	labels string // canonical "k1=v1,k2=v2" sorted by key
}

// NewStore allocates a fresh Hot-tier store. Sizes are tuned per the
// RFC volume math (10k log lines, 1k trace spans, ~50 KB metrics —
// total ~7 MB steady-state).
func NewStore() *Store {
	return &Store{
		counters:          make(map[seriesKey]*counterSeries),
		gauges:            make(map[seriesKey]*gaugeSeries),
		hists:             make(map[seriesKey]*histogramSeries),
		cardinalityCap:    10000,
		globalSeriesCap:   50000,
		seriesPerName:     make(map[string]int),
		cardinalityWarned: make(map[string]bool),
		logs:              newLogRing(10000),
		traces:            newTraceRing(1000),
		startedAt:         time.Now(),
	}
}

// Default is the process-wide telemetry store. Sky.Live's HTTP
// middleware + dispatcher write here; /_sky/metrics + the dashboard
// read here.
//
// Lazy-init so test packages can swap in a custom store before the
// runtime touches the default. The pointer is atomic and the slow path
// holds defaultStoreMu, so ResetDefault can run while a writer (a
// Sub.every tick, a request) is still calling Default (#485).
var (
	defaultStore   atomic.Pointer[Store]
	defaultStoreMu sync.Mutex
)

// Default returns the process-wide telemetry store. Constructs on
// first call. Tests that want isolation use `NewStore()` directly
// and inject it via the relevant middleware constructor.
func Default() *Store {
	stackhi.Guard()
	if s := defaultStore.Load(); s != nil {
		return s
	}
	defaultStoreMu.Lock()
	defer defaultStoreMu.Unlock()
	if s := defaultStore.Load(); s != nil {
		return s
	}
	s := NewStore()
	defaultStore.Store(s)
	return s
}

// ResetDefault is a test-only helper to drop the global store and
// force a fresh one on next Default(). Calling from production code
// is a bug — it loses every counter / log / trace. It is safe against
// a writer that is still running: the writer keeps the store it
// loaded, and its next Default() builds the fresh one.
func ResetDefault() {
	defaultStoreMu.Lock()
	old := defaultStore.Swap(nil)
	defaultStoreMu.Unlock()
	if old != nil {
		old.ClosePersistence()
	}
}

// canonicaliseLabels turns a map[string]string into a sorted
// "k1=v1,k2=v2" string. This is the canonical form used as part of
// the seriesKey, so {a=1,b=2} and {b=2,a=1} hash to the same
// series.
//
// Keys and values ARE escaped (labelEscaper) so canonicalisation is
// injective. This comment used to say escaping "isn't load-bearing
// today" because Sky's own labels are enum-shaped — but label
// values are user-controlled the moment a path reaches a label (the
// route fallback) or a sub-app pushes over the ingest wire, and
// without escaping {"a": "1,b=2"} and {"a": "1", "b": "2"} were
// literally the SAME series: silent metric mixing from a URL.
func canonicaliseLabels(labels map[string]string) string {
	if len(labels) == 0 {
		return ""
	}
	keys := make([]string, 0, len(labels))
	for k := range labels {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	var b strings.Builder
	for i, k := range keys {
		if i > 0 {
			b.WriteByte(',')
		}
		b.WriteString(escapeLabelComponent(k))
		b.WriteByte('=')
		b.WriteString(escapeLabelComponent(labels[k]))
	}
	return b.String()
}

// labelEscaper escapes the three structural characters of the
// canonical form (plus backslash, so the escape itself round-trips).
// An injective encoding — two distinct label maps can never produce
// one canonical string.
var labelEscaper = strings.NewReplacer(
	`\`, `\\`,
	`=`, `\=`,
	`,`, `\,`,
	"\n", `\n`,
)

func escapeLabelComponent(s string) string {
	if !strings.ContainsAny(s, "=,\\\n") {
		return s // common case: no allocation
	}
	return labelEscaper.Replace(s)
}

// ──────────────────────────────────────────────────────────────────
// COUNTERS
// ──────────────────────────────────────────────────────────────────

// counterSeries is a monotonically-increasing float (Prometheus
// counter). Stored as an atomic uint64 holding the bit pattern of the
// float — same trick Prometheus client_golang uses.
type counterSeries struct {
	bits   atomic.Uint64 // float64 bit pattern
	labels map[string]string
}

// Inc adds 1 to the counter for the given metric name + labels.
// Creates the series on first use (within cardinality cap).
func (s *Store) Inc(name string, labels map[string]string) {
	s.Add(name, labels, 1)
}

// Add increments a counter by `delta`. Negative deltas are a usage
// error (counters are monotonic) — silently ignored to avoid
// poisoning the series.
func (s *Store) Add(name string, labels map[string]string, delta float64) {
	if delta < 0 {
		return
	}
	// Byte-bound name + labels BEFORE the series key is built: a
	// series key lives for the process lifetime, so an oversized
	// label value would be pinned forever (limits.go).
	name = boundMetricName(name)
	labels = BoundLabels(labels)
	ser := s.counterSeries(name, labels)
	if ser == nil {
		return // cardinality cap hit
	}
	for {
		old := ser.bits.Load()
		nv := float64FromBits(old) + delta
		if ser.bits.CompareAndSwap(old, bitsFromFloat64(nv)) {
			s.enqueuePersist(persistEntry{
				kind: "metric",
				metric: persistMetric{
					name:       name,
					labels:     labels,
					value:      nv,
					mtype:      "counter",
					observedAt: time.Now(),
				},
			})
			return
		}
	}
}

func (s *Store) counterSeries(name string, labels map[string]string) *counterSeries {
	key := seriesKey{name: name, labels: canonicaliseLabels(labels)}
	s.metricsMu.RLock()
	ser, ok := s.counters[key]
	s.metricsMu.RUnlock()
	if ok {
		return ser
	}
	s.metricsMu.Lock()
	defer s.metricsMu.Unlock()
	// Re-check under write lock.
	if ser, ok := s.counters[key]; ok {
		return ser
	}
	if !s.checkCardinality(name) {
		return nil
	}
	ser = &counterSeries{labels: copyLabels(labels)}
	s.counters[key] = ser
	s.noteSeriesCreated(name)
	return ser
}

// ──────────────────────────────────────────────────────────────────
// GAUGES
// ──────────────────────────────────────────────────────────────────

// gaugeSeries is a Prometheus gauge — can go up or down. Atomic
// float bit-pattern like counters.
type gaugeSeries struct {
	bits   atomic.Uint64
	labels map[string]string
}

// SetGauge overwrites a gauge value.
func (s *Store) SetGauge(name string, labels map[string]string, v float64) {
	name = boundMetricName(name)
	labels = BoundLabels(labels)
	ser := s.gaugeSeries(name, labels)
	if ser == nil {
		return
	}
	ser.bits.Store(bitsFromFloat64(v))
	s.enqueuePersist(persistEntry{
		kind: "metric",
		metric: persistMetric{
			name:       name,
			labels:     labels,
			value:      v,
			mtype:      "gauge",
			observedAt: time.Now(),
		},
	})
}

// AddGauge increments / decrements a gauge.
func (s *Store) AddGauge(name string, labels map[string]string, delta float64) {
	ser := s.gaugeSeries(name, labels)
	if ser == nil {
		return
	}
	for {
		old := ser.bits.Load()
		nv := float64FromBits(old) + delta
		if ser.bits.CompareAndSwap(old, bitsFromFloat64(nv)) {
			s.enqueuePersist(persistEntry{
				kind: "metric",
				metric: persistMetric{
					name:       name,
					labels:     labels,
					value:      nv,
					mtype:      "gauge",
					observedAt: time.Now(),
				},
			})
			return
		}
	}
}

func (s *Store) gaugeSeries(name string, labels map[string]string) *gaugeSeries {
	key := seriesKey{name: name, labels: canonicaliseLabels(labels)}
	s.metricsMu.RLock()
	ser, ok := s.gauges[key]
	s.metricsMu.RUnlock()
	if ok {
		return ser
	}
	s.metricsMu.Lock()
	defer s.metricsMu.Unlock()
	if ser, ok := s.gauges[key]; ok {
		return ser
	}
	if !s.checkCardinality(name) {
		return nil
	}
	ser = &gaugeSeries{labels: copyLabels(labels)}
	s.gauges[key] = ser
	s.noteSeriesCreated(name)
	return ser
}

// ──────────────────────────────────────────────────────────────────
// HISTOGRAMS
// ──────────────────────────────────────────────────────────────────

// histogramSeries is a fixed-bucket histogram (Prometheus
// "histogram", not "summary"). Each bucket is an atomic counter; sum
// + count tracked separately for the `_sum` and `_count` exposition
// lines.
//
// The `boundaries` slice is the BucketProfile this series was
// constructed against (from `bucketsFor(name)`). Captured per-series
// so the snapshot + exposition can reflect the right `le` labels
// regardless of which profile a given metric uses.
type histogramSeries struct {
	boundaries BucketProfile
	buckets    []atomic.Uint64 // len(boundaries) + 1 (last is +Inf)
	sumBits    atomic.Uint64   // float64 bits of cumulative sum
	count      atomic.Uint64
	labels     map[string]string
}

// Observe records a single measurement into the histogram. Bumps
// every bucket whose `le` boundary is >= v (Prometheus cumulative
// convention).
func (s *Store) Observe(name string, labels map[string]string, v float64) {
	name = boundMetricName(name)
	labels = BoundLabels(labels)
	ser := s.histogramSeries(name, labels)
	if ser == nil {
		return
	}
	for i, b := range ser.boundaries {
		if v <= b {
			ser.buckets[i].Add(1)
		}
	}
	ser.buckets[len(ser.boundaries)].Add(1) // +Inf bucket always bumped
	ser.count.Add(1)
	for {
		old := ser.sumBits.Load()
		ns := float64FromBits(old) + v
		if ser.sumBits.CompareAndSwap(old, bitsFromFloat64(ns)) {
			// Enqueue the raw observation. By DEFAULT the flusher persists
			// it verbatim (full precision) — the out-of-repo deploy platform
			// console rebuilds histograms from per-observation rows. Only
			// when SKY_TELEMETRY_HISTOGRAM_AGGREGATION_WINDOW is set does the
			// flusher instead coalesce this series into cumulative bucket
			// rows once per window (a lossy, bucket-resolution change gated
			// separately for exactly that reader) — for which it needs the
			// live series, carried here in `hist`.
			s.enqueuePersist(persistEntry{
				kind: "metric",
				metric: persistMetric{
					name:       name,
					labels:     labels,
					value:      v,
					mtype:      "histogram",
					hist:       ser,
					observedAt: time.Now(),
				},
			})
			return
		}
	}
}

func (s *Store) histogramSeries(name string, labels map[string]string) *histogramSeries {
	key := seriesKey{name: name, labels: canonicaliseLabels(labels)}
	s.metricsMu.RLock()
	ser, ok := s.hists[key]
	s.metricsMu.RUnlock()
	if ok {
		return ser
	}
	s.metricsMu.Lock()
	defer s.metricsMu.Unlock()
	if ser, ok := s.hists[key]; ok {
		return ser
	}
	if !s.checkCardinality(name) {
		return nil
	}
	bounds := bucketsFor(name)
	ser = &histogramSeries{
		boundaries: bounds,
		buckets:    make([]atomic.Uint64, len(bounds)+1),
		labels:     copyLabels(labels),
	}
	s.hists[key] = ser
	s.noteSeriesCreated(name)
	return ser
}

// ──────────────────────────────────────────────────────────────────
// CARDINALITY GUARD
// ──────────────────────────────────────────────────────────────────

// checkCardinality returns false when the metric family has exceeded
// its label-combination cap. Logs ONE warning per offending metric
// name (subsequent overflows are silent).
//
// Bug pattern this guards against: a label that's accidentally
// derived from a user-controlled value (e.g. URL with a user ID
// embedded as a path segment when the route should have used a
// placeholder). Without the cap, each unique URL spawns a fresh
// series and the metrics map balloons until OOM. Prometheus's
// own client libs ship with the same default.
// cardinalityWarnCap bounds the warn dedupe map. 128 distinct
// overflowing metric NAMES is already a pathology worth one summary
// line, not 129 remembered names — the map's only job is warning
// hygiene, so it must never itself grow with attacker input.
const cardinalityWarnCap = 128

// checkCardinality runs under metricsMu's WRITE lock (its callers
// are the series getters' locked slow path) — the plain maps it
// touches need no further synchronisation.
//
// The cap is PER METRIC NAME, which is what the package comment and
// this guard's own doc always promised. It used to receive the
// GLOBAL series count of the kind (len(s.counters)), so one bombed
// metric — e.g. a label accidentally derived from a URL — froze
// series creation for EVERY other metric of that kind, for the
// process lifetime. The global backstop below still bounds total
// memory (wire input can mint unlimited metric NAMES), but tripping
// it is a separate, louder event than one noisy family.
func (s *Store) checkCardinality(name string) bool {
	if s.totalSeries >= s.globalSeriesCap {
		if !s.globalCapWarned {
			s.globalCapWarned = true
			s.logs.append(LogEntry{
				TS:      time.Now(),
				Level:   "warn",
				Message: "telemetry global series cap exceeded; dropping ALL new series",
				Fields: map[string]string{
					"global_cap": strconv.Itoa(s.globalSeriesCap),
				},
			})
		}
		return false
	}
	if s.seriesPerName[name] < s.cardinalityCap {
		return true
	}
	if s.cardinalityWarned[name] {
		return false
	}
	if len(s.cardinalityWarned) >= cardinalityWarnCap {
		if !s.cardinalityWarnsSummarised {
			s.cardinalityWarnsSummarised = true
			s.logs.append(LogEntry{
				TS:      time.Now(),
				Level:   "warn",
				Message: "further telemetry cardinality warnings suppressed; the warn dedupe cap is full",
				Fields: map[string]string{
					"warned_names": strconv.Itoa(cardinalityWarnCap),
				},
			})
		}
		return false
	}
	s.cardinalityWarned[name] = true
	// First overflow on this metric — emit a single warning
	// log line (avoid recursive log → telemetry by writing
	// directly to the ring buffer, not to a logger).
	s.logs.append(LogEntry{
		TS:      time.Now(),
		Level:   "warn",
		Message: "telemetry cardinality cap exceeded; dropping new label combinations",
		Fields: map[string]string{
			"metric": name,
			// Derived, not a literal — a hand-copied cap would
			// misreport the first time the field moved.
			"cap": strconv.Itoa(s.cardinalityCap),
		},
	})
	return false
}

// noteSeriesCreated bumps the per-name + global series counts.
// Callers hold metricsMu's write lock (the series getters' slow
// path, immediately after inserting the new series).
func (s *Store) noteSeriesCreated(name string) {
	s.seriesPerName[name]++
	s.totalSeries++
}

// ──────────────────────────────────────────────────────────────────
// SNAPSHOT (for dashboard / exposition)
// ──────────────────────────────────────────────────────────────────

// MetricSample is a single point read out of a counter / gauge /
// histogram for the Prometheus exposition or the dashboard. Mirror
// of OpenMetrics shape.
type MetricSample struct {
	Name    string
	Labels  map[string]string
	Type    string // "counter" | "gauge" | "histogram"
	Value   float64
	Buckets map[float64]uint64 // populated when Type == "histogram"
	Sum     float64            // populated when Type == "histogram"
	Count   uint64             // populated when Type == "histogram"
}

// Snapshot returns a point-in-time view of every metric series.
// O(N) in total series count; called only by /_sky/metrics scrapes
// and the dashboard tick (1Hz default), so the cost is bounded.
//
// Returns sorted by (name, labels) for deterministic exposition —
// makes Prometheus diffing on the scraper side stable.
func (s *Store) Snapshot() []MetricSample {
	stackhi.Guard()
	s.metricsMu.RLock()
	defer s.metricsMu.RUnlock()
	out := make([]MetricSample, 0, len(s.counters)+len(s.gauges)+len(s.hists))
	for k, ser := range s.counters {
		out = append(out, MetricSample{
			Name:   k.name,
			Labels: copyLabels(ser.labels),
			Type:   "counter",
			Value:  float64FromBits(ser.bits.Load()),
		})
	}
	for k, ser := range s.gauges {
		out = append(out, MetricSample{
			Name:   k.name,
			Labels: copyLabels(ser.labels),
			Type:   "gauge",
			Value:  float64FromBits(ser.bits.Load()),
		})
	}
	for k, ser := range s.hists {
		bs := make(map[float64]uint64, len(ser.boundaries)+1)
		for i, b := range ser.boundaries {
			bs[b] = ser.buckets[i].Load()
		}
		// +Inf bucket
		out = append(out, MetricSample{
			Name:    k.name,
			Labels:  copyLabels(ser.labels),
			Type:    "histogram",
			Buckets: bs,
			Sum:     float64FromBits(ser.sumBits.Load()),
			Count:   ser.count.Load(),
		})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Name != out[j].Name {
			return out[i].Name < out[j].Name
		}
		return canonicaliseLabels(out[i].Labels) <
			canonicaliseLabels(out[j].Labels)
	})
	return out
}

// snapshotHistogram builds a MetricSample for ONE histogram series — the
// per-series equivalent of the histogram arm of Snapshot, so the flusher can
// coalesce a dirty series at a window boundary in O(1) instead of walking every
// counter+gauge+histogram via Snapshot(). Reads under the same RLock and the
// same per-field atomic loads Snapshot uses (the cross-field skew that implies
// is handled by emitHistogramSeries's monotonic clamp). `name` is passed in
// because histogramSeries does not store its own name (it lives in the map key).
func (s *Store) snapshotHistogram(name string, ser *histogramSeries) MetricSample {
	s.metricsMu.RLock()
	defer s.metricsMu.RUnlock()
	bs := make(map[float64]uint64, len(ser.boundaries)+1)
	for i, b := range ser.boundaries {
		bs[b] = ser.buckets[i].Load()
	}
	return MetricSample{
		Name:    name,
		Labels:  copyLabels(ser.labels),
		Type:    "histogram",
		Buckets: bs,
		Sum:     float64FromBits(ser.sumBits.Load()),
		Count:   ser.count.Load(),
	}
}

// StartedAt returns the time the store was created (== process
// start time, approximately). Used for the `process_start_time_seconds`
// Prometheus convention metric.
func (s *Store) StartedAt() time.Time {
	return s.startedAt
}

// ──────────────────────────────────────────────────────────────────
// LOG / TRACE accessors (full impl in log.go / trace.go)
// ──────────────────────────────────────────────────────────────────

// AppendLog stores a single structured log entry in the ring buffer.
// O(1). Safe for concurrent writers. Oldest entry is overwritten
// when the buffer fills. Entries are byte-bounded on the way in
// (limits.go) — the ring caps COUNT; this caps what each slot pins.
func (s *Store) AppendLog(e LogEntry) {
	e = BoundLogEntry(e)
	s.logs.append(e)
	s.enqueuePersist(persistEntry{kind: "log", log: e})
}

// RecentLogs returns up to `limit` most-recent log entries, newest
// first. Caller-owned copy — safe to mutate.
func (s *Store) RecentLogs(limit int) []LogEntry {
	return s.logs.recent(limit)
}

// AppendTrace stores a span in the trace ring buffer. Byte-bounded
// on the way in (limits.go), like AppendLog.
func (s *Store) AppendTrace(e TraceEntry) {
	e = BoundTraceEntry(e)
	s.traces.append(e)
	s.enqueuePersist(persistEntry{kind: "span", span: e})
}

// RecentTraces returns up to `limit` most-recent traces, newest
// first.
func (s *Store) RecentTraces(limit int) []TraceEntry {
	return s.traces.recent(limit)
}

// ──────────────────────────────────────────────────────────────────
// HELPERS
// ──────────────────────────────────────────────────────────────────

func copyLabels(in map[string]string) map[string]string {
	if len(in) == 0 {
		return nil
	}
	out := make(map[string]string, len(in))
	for k, v := range in {
		out[k] = v
	}
	return out
}

// withLabel returns a copy of `in` with key=value added — used to fold the `le`
// boundary into a histogram bucket row's label set without mutating the shared
// series labels. Never mutates the input.
func withLabel(in map[string]string, key, value string) map[string]string {
	out := make(map[string]string, len(in)+1)
	for k, v := range in {
		out[k] = v
	}
	out[key] = value
	return out
}
