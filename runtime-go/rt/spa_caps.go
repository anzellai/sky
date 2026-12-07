//go:build !js

// spa_caps.go — the bounds of a Sky.Spa signed-value request (v0.33.0 P3,
// docs/skyspa/auto-split.md §30).
//
// Every part of a request the trust check reads has a bound, so a request
// cannot make the server hash, parse or keep more than a fixed amount:
//
//   - tags per request (spaTagsMax) and the tags header's bytes
//     (spaTagsHeaderMax), the page token header's bytes (spaPageHeaderMax);
//   - a membership witness: the element's bytes (spaWitnessElemMax), the
//     audit path's depth (spaWitnessDepthMax) and the witness text
//     (spaWitnessMax);
//   - the version record's bytes (spaPageRecordMax) and its saved answers
//     (spa_version_record.go).
//
// A request over a bound is refused with 400 or 413 and no values. The
// refusal is logged once per bound, then at most once a minute with the
// count since the last line, so a flood cannot fill the log.

package rt

import (
	"sync"
	"sync/atomic"
	"time"
)

// spaCapCount counts refusals by a cap (tests).
var spaCapCount atomic.Int64

var (
	spaCapLogMu sync.Mutex
	spaCapLog   = map[string]*spaCapLogState{}
)

type spaCapLogState struct {
	last    time.Time
	skipped int
}

// spaCapRefusal refuses a request over a bound and logs it (rate-limited per
// bound; the set of bounds is fixed, so the map is too).
func spaCapRefusal(status int, route, cap string) any {
	spaCapCount.Add(1)
	spaCapNote(route, cap, time.Now())
	return spaRefusal(status, "spa_cap", "the request is over a bound ("+cap+")", false)
}

func spaCapNote(route, cap string, now time.Time) {
	spaCapLogMu.Lock()
	st, ok := spaCapLog[cap]
	if !ok {
		st = &spaCapLogState{}
		spaCapLog[cap] = st
	}
	if ok && now.Sub(st.last) < time.Minute {
		st.skipped++
		spaCapLogMu.Unlock()
		return
	}
	skipped := st.skipped
	st.last, st.skipped = now, 0
	spaCapLogMu.Unlock()
	logStructured("warn", "spa.cap", "route", route, "cap", cap, "since_last", skipped)
}
