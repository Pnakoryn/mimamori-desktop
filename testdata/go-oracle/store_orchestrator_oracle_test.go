// SPDX-License-Identifier: GPL-3.0-or-later

package orchestrator

// Writes the Go oracle for mimamori-desktop's port of internal/orchestrator (step 9, #109):
// the parts of the orchestrator that are rules rather than plumbing. The whole Run pipeline
// is not covered (the e2e scenarios do that).
//
// Sections (one case or row per line):
//
//	{"masked": [], "extra_tables": [],
//	 "infer_group_locks": [case], "schedule_bind": [case], "followed": [case],
//	 "scheduler": [case], "notify": [case], "options_for": [row]}
//
// A store case has the store oracle shape of the README: {"name", "seed": {table: [row]},
// "call": {"fn", "now", ...}, "want": {"result", "error", "tables": {table: [row]}, ...}};
// seed is every non-empty table before the call, want.tables each table the call changed
// with all its rows after it. Nothing is masked: every clock is pinned (below).
//
//   - infer_group_locks: runner.inferGroupLocks over series, local_files and
//     series_group_lock (call {fn, now}); the lock rows it inserts are stamped call.now.
//     Cases: TestInferGroupLocks (run twice: the second call changes nothing) and a
//     generated grid (PCG(90, 5)).
//   - schedule_bind: runner.bindSchedule with a fake SubsPlease schedule source
//     (call.schedule = [{title, page, weekday, time}] or null for "no schedule source";
//     call.schedule_error makes Schedule fail), the recognition engine built from the
//     store (recognition.NewEngine with call.relations "embedded" or null, then
//     Editor.Reload) and the followed rule (call.base, below). want.result is the summary
//     text; want.schedule_calls counts the Schedule calls. Go writes the bound marker with
//     a wall-clock expiry: it is pinned to call.now + 21600 (subsplease.ScheduleTTL); seeded
//     markers expire at 1000 (expired) or 4102444800 (live), so Go's wall-clock check
//     agrees with one against call.now. Cases: the four schedule_test.go tests on the
//     recorded fixture (mimamori internal/source/subsplease/testdata/schedule.json, read
//     Monday to Sunday in file order), edge cases and a grid (PCG(90, 6)).
//   - followed: runner.followedFunc over every series of the store; call.base is the
//     gates patch (JSON text, null: none) applied to gates.Default() as the config file's
//     gates, the stored patch is the settings row wanted.gates. want.result is
//     [{series_id, followed}] by series id. Grid PCG(90, 7) plus edge cases.
//   - scheduler: Scheduler.Run inside a testing/synctest bubble, so its clock is fake and
//     starts at call.start_unix (2000-01-01T00:00:00Z, the bubble's epoch); all durations
//     and offsets are milliseconds from that start. call.schedule {sync, feeds, backfill,
//     track}; call.runner.took {kind: ms} (missing: 0) is how long the fake runner takes,
//     call.runner.results [result of the n-th run: "ok", "busy" (ErrBusy) or "error: <text>"]
//     (missing: ok); call.tune [{at, schedule}] makes Tune return the latest entry whose
//     at <= now (null: no Tune), call.tune_every the waiting cap (default 30000);
//     call.ready_at makes Ready answer false before that offset (null: no Ready);
//     call.stop {kind, count} or {jobs} cancels the scheduler in AfterRun once reached (so
//     the prune after a sync that hits the stop does not run, as in Go). want.jobs are
//     [{kind, start, end, result, next: {kind: due}}] (next is Next() after the job; empty
//     while not ready), want.tables the runs/decisions after the run (InterruptRuns,
//     PruneRuns, PruneDecisions). The audit log is not dumped (not in the desktop schema).
//     Cases: TestSchedulerOrderAndIntervals, TestSchedulerPrunesDecisions,
//     TestSchedulerResumesFromHistory, TestSchedulerFollowsChangedIntervals,
//     TestSchedulerIgnoresSeriesRuns, edge cases and a grid (PCG(90, 8)).
//   - notify: runner.notify (and notifyGroupWait through it) with a recording channel on a
//     notify.Manager whose Enabled kinds are call.enabled; the run is never a dry run and
//     has no AniList token expiry. call.queue is mode "approve"; call.result holds what
//     the run produced: steps [{name, status, error}], dispatch null or {entries: [{action,
//     series_id, series_title, release_title, error, approval_id}]}, track null or
//     {completed, stalled, failed: [hash]}, plan null or {attention: [{series_id,
//     series_title, episodes, reasons}], gave_up: [{series_id, series_title, episodes}]};
//     call.problems [{kind, series_id, message}] and call.unknown [path] are the scan's
//     library problems and unidentified files. want.events are the events in emit order,
//     [{kind, title, message, key, repeat}] (repeat in seconds; the Time, Actions and Click
//     of an event are left out: no signed links, base_url is empty). The repeat
//     suppression and the step problem state live in kv_cache ("notify:<kind>:<key>",
//     "problem.step.<name>"); the Manager's cache reads and writes them against call.now
//     instead of the wall clock (expires_at = call.now + repeat). Cases: the notify_test.go
//     tests that do not need dry run or token expiry (chained where a test notifies more
//     than once on one store), edge cases and a grid (PCG(90, 9)).
//   - options_for: OptionsFor of every kind, an unknown one and "" (mode: planner.Mode as
//     an int, 0 all, 1 feeds, 2 backfill).
//
// Clocks: call.now is 2026-10-19T12:00:00Z (the Go tests' testNow) unless a case moves it;
// wall-clock columns written while seeding (series.updated_at, settings.updated_at) are
// set to 1767225600. time.Local is set to UTC; the output is the same in any TZ.
//
// Needs storedump_oracle_test.go next to it (package orchestrator). Run:
//
//	ORACLE_OUT=/path/store_orchestrator.json go test ./internal/orchestrator -run TestWriteStoreOrchestratorOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"testing/synctest"
	"time"

	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/dispatch"
	"github.com/Pnakoryn/mimamori/internal/gates"
	"github.com/Pnakoryn/mimamori/internal/library"
	"github.com/Pnakoryn/mimamori/internal/notify"
	"github.com/Pnakoryn/mimamori/internal/planner"
	"github.com/Pnakoryn/mimamori/internal/recognition"
	"github.com/Pnakoryn/mimamori/internal/relations"
	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/source/subsplease"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
	"github.com/Pnakoryn/mimamori/internal/wanted"
)

const ooClock = 1767225600

var ooNow = time.Date(2026, 10, 19, 12, 0, 0, 0, time.UTC).Unix()

// ooBubbleStart is the start of a synctest bubble's fake clock.
var ooBubbleStart = time.Date(2000, 1, 1, 0, 0, 0, 0, time.UTC).Unix()

type ooGen struct {
	t                                       *testing.T
	infer, bind, followed, sched, notifyCas []any
}

func ooSQL(t testing.TB, dir string, q string, args ...any) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

func ooRaw(t testing.TB, v any) json.RawMessage {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func ooPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func ooStrs(v []string) []string {
	if v == nil {
		return []string{}
	}
	return v
}

func ooInts(v []int) []int {
	if v == nil {
		return []int{}
	}
	return v
}

// ---- store env ----

type ooEnv struct {
	t   *testing.T
	st  *store.Store
	dir string
	now int64
}

func ooOpen(t *testing.T) *ooEnv {
	t.Helper()
	dir := storetest.Dir(t)
	st, err := store.Open(context.Background(), dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	return &ooEnv{t: t, st: st, dir: dir, now: ooNow}
}

func (e *ooEnv) must(err error) {
	e.t.Helper()
	if err != nil {
		e.t.Fatal(err)
	}
}

// series upserts s with its romaji and English titles as main titles, as a sync does.
func (e *ooEnv) series(s store.Series) {
	ctx := context.Background()
	e.must(e.st.UpsertSeries(ctx, s))
	for _, ti := range []string{s.TitleRomaji, s.TitleEnglish} {
		if ti != "" {
			e.must(e.st.UpsertTitle(ctx, store.SeriesTitle{SeriesID: s.ID, Title: ti, Kind: store.TitleMain,
				Normalized: recognition.Normalize(ti, recognition.LevelFull)}))
		}
	}
	ooSQL(e.t, e.dir, `UPDATE series SET updated_at = ?`, ooClock)
}

func (e *ooEnv) lastAired(id int64, ep int, at int64) {
	ooSQL(e.t, e.dir, `UPDATE series SET last_aired_ep = ?, last_aired_at = ? WHERE id = ?`, ep, at, id)
}

func (e *ooEnv) lock(id int64, group, origin string) {
	ctx, at := context.Background(), time.Unix(ooClock, 0)
	switch origin {
	case store.LockOriginUnlocked:
		e.must(e.st.UnlockGroup(ctx, id, at))
	case store.LockOriginManual:
		e.must(e.st.SetGroupLock(ctx, id, group, at))
	default:
		_, err := e.st.LockGroupIfUnset(ctx, id, group, origin, at)
		e.must(err)
	}
}

func (e *ooEnv) gatesSetting(patch string) {
	ooSQL(e.t, e.dir, `INSERT INTO settings (key, value_json, updated_at) VALUES (?, ?, ?)`,
		wanted.SettingGates, patch, ooClock)
}

func (e *ooEnv) kv(key, value string, expires any) {
	ooSQL(e.t, e.dir, `INSERT INTO kv_cache (key, value, expires_at) VALUES (?, ?, ?)`, key, []byte(value), expires)
}

func (e *ooEnv) file(path string, series int64, group string, status store.FileStatus, scanned int64) {
	f := store.LocalFile{Path: path, Group: group, Status: status, ScannedAt: time.Unix(scanned, 0)}
	if series != 0 {
		id := series
		f.SeriesID = &id
		ep := 1.0
		f.EpFrom, f.EpTo = &ep, &ep
	}
	e.must(e.st.UpsertLocalFile(context.Background(), f))
}

func (e *ooEnv) dump() map[string][]sdRow { return sdDump(e.t, e.dir) }

// seed is dump with the AUTOINCREMENT counters (sdAddSeq), a case's seed.
func (e *ooEnv) seed() map[string][]sdRow {
	d := e.dump()
	sdAddSeq(e.t, e.dir, d)
	return d
}

// cfg is the config the runner reads: defaults with base (a gates patch) applied.
func (e *ooEnv) cfg(base *string) *config.Config {
	cfg := config.Defaults()
	if base != nil {
		p, err := gates.ParsePatch([]byte(*base))
		e.must(err)
		g, err := gates.Default().Apply(p)
		e.must(err)
		cfg.Gates = g
	}
	return &cfg
}

func ooBaseJSON(base *string) any {
	if base == nil {
		return nil
	}
	return *base
}

func (e *ooEnv) orc(cfg *config.Config, d Deps) *Orchestrator {
	d.Store = e.st
	now := time.Unix(e.now, 0).UTC()
	d.Now = func() time.Time { return now }
	d.Log = slog.New(slog.NewTextHandler(io.Discard, nil))
	return New(cfg, d)
}

// ---- infer_group_locks ----

func (g *ooGen) inferStep(e *ooEnv, name string) {
	seed := e.seed()
	(&runner{o: e.orc(e.cfg(nil), Deps{}), cfg: e.cfg(nil)}).inferGroupLocks(context.Background())
	g.infer = append(g.infer, map[string]any{"name": name, "seed": seed,
		"call": map[string]any{"fn": "infer_group_locks", "now": e.now},
		"want": map[string]any{"result": nil, "error": "", "tables": sdChanged(e.t, seed, e.dump())}})
}

func (g *ooGen) inferTests(t *testing.T) {
	e := ooOpen(t)
	type file struct {
		group  string
		status store.FileStatus
		age    time.Duration
	}
	n := 0
	add := func(id int64, fs ...file) {
		e.series(store.Series{ID: id, TitleRomaji: fmt.Sprintf("S%d", id), Monitored: true})
		for _, f := range fs {
			n++
			e.file(fmt.Sprintf("f%d.mkv", n), id, f.group, f.status, ooNow-int64(f.age/time.Second))
		}
	}
	p := store.FilePresent
	var six []file
	for range 6 {
		six = append(six, file{"SubsPlease", p, time.Hour})
	}
	add(9001, append(six, file{"Erai-raws", p, 0})...)
	add(9002, file{"A", p, 3 * time.Hour}, file{"A", p, 3 * time.Hour}, file{"B", p, time.Hour}, file{"b", p, time.Hour})
	add(9003, file{"", p, 0}, file{"X", store.FileUnknown, 0})
	add(9004, file{"Mine", p, 0})
	add(9005, file{"Other", p, 0})
	e.lock(9004, "", store.LockOriginUnlocked)
	e.lock(9005, "Manual", store.LockOriginManual)
	g.inferStep(e, "TestInferGroupLocks")
	g.inferStep(e, "TestInferGroupLocks/again")

	// Edge cases.
	e = ooOpen(t)
	g.inferStep(e, "edge/empty store")
	e = ooOpen(t)
	e.series(store.Series{ID: 1, TitleRomaji: "Tie", Monitored: true})
	e.file("a.mkv", 1, "Zeta", p, 100)
	e.file("b.mkv", 1, "Alpha", p, 100)
	g.inferStep(e, "edge/full tie takes the smaller name")
	e = ooOpen(t)
	e.series(store.Series{ID: 1, TitleRomaji: "Spell", Monitored: true})
	e.file("a.mkv", 1, " subsplease ", p, 100)
	e.file("b.mkv", 1, "SubsPlease", p, 100)
	e.file("c.mkv", 1, "SUBSPLEASE", p, 50)
	g.inferStep(e, "edge/same time: the later path's spelling, trimmed")
	e = ooOpen(t)
	e.series(store.Series{ID: 1, TitleRomaji: "Ignored", Monitored: true})
	e.file("a.mkv", 1, "Grp", store.FileIgnored, 100)
	e.file("b.mkv", 0, "Grp", p, 100)
	g.inferStep(e, "edge/ignored and unplaced files count for nothing")
	e = ooOpen(t)
	for k, origin := range []string{store.LockOriginSchedule, store.LockOriginDownload, store.LockOriginInferred} {
		id := int64(k + 1)
		e.series(store.Series{ID: id, TitleRomaji: fmt.Sprintf("Locked %d", id), Monitored: true})
		e.lock(id, "Old", origin)
		e.file(fmt.Sprintf("%d.mkv", id), id, "New", p, 100)
	}
	e.series(store.Series{ID: 4, TitleRomaji: "Unmonitored", Monitored: false})
	e.file("4.mkv", 4, "New", p, 100)
	g.inferStep(e, "edge/existing rows of every origin stay, unmonitored series lock too")
}

func (g *ooGen) inferGrid(t *testing.T, r *rand.Rand, i int) {
	e := ooOpen(t)
	groups := []string{"SubsPlease", "subsplease", "Erai-raws", "ERAI-RAWS", "Judas", "ASW", "", " ", "Ember", " Judas"}
	statuses := []store.FileStatus{store.FilePresent, store.FilePresent, store.FilePresent, store.FileUnknown, store.FileIgnored}
	ns := 1 + r.IntN(5)
	fileN := 0
	for s := range ns {
		id := int64(100 + s)
		e.series(store.Series{ID: id, TitleRomaji: fmt.Sprintf("Grid %d-%d", i, s), Monitored: r.IntN(5) > 0})
		switch r.IntN(6) {
		case 0:
			e.lock(id, "", store.LockOriginUnlocked)
		case 1:
			e.lock(id, ooPick(r, []string{"Manual", "SubsPlease"}), store.LockOriginManual)
		case 2:
			e.lock(id, "SubsPlease", ooPick(r, []string{store.LockOriginSchedule, store.LockOriginDownload, store.LockOriginInferred}))
		}
		for range r.IntN(9) {
			fileN++
			sid := id
			if r.IntN(10) == 0 {
				sid = 0
			}
			e.file(fmt.Sprintf("%02d/%c%d.mkv", s, 'a'+rune(r.IntN(4)), fileN), sid, ooPick(r, groups),
				ooPick(r, statuses), ooNow-int64(r.IntN(4))*3600)
		}
	}
	g.inferStep(e, fmt.Sprintf("grid/%03d", i))
	if r.IntN(4) == 0 {
		g.inferStep(e, fmt.Sprintf("grid/%03d/again", i))
	}
}

// ---- schedule_bind ----

type ooSched struct {
	entries []subsplease.ScheduleEntry
	err     string
	calls   int
}

func (f *ooSched) Name() string { return "subsplease" }
func (f *ooSched) Search(context.Context, source.Query) ([]source.Release, error) {
	return nil, errors.New("not used")
}
func (f *ooSched) Schedule(context.Context) ([]subsplease.ScheduleEntry, error) {
	f.calls++
	if f.err != "" {
		return nil, errors.New(f.err)
	}
	return f.entries, nil
}

var ooWeekdays = map[string]time.Weekday{"Sunday": time.Sunday, "Monday": time.Monday, "Tuesday": time.Tuesday,
	"Wednesday": time.Wednesday, "Thursday": time.Thursday, "Friday": time.Friday, "Saturday": time.Saturday}

// ooFixture reads the recorded schedule, Monday to Sunday, in file order.
func ooFixture(t *testing.T) []subsplease.ScheduleEntry {
	b, err := os.ReadFile(filepath.Join("..", "source", "subsplease", "testdata", "schedule.json"))
	if err != nil {
		t.Fatal(err)
	}
	var doc struct {
		Schedule map[string][]struct {
			Title string `json:"title"`
			Page  string `json:"page"`
			Time  string `json:"time"`
		} `json:"schedule"`
	}
	if err := json.Unmarshal(b, &doc); err != nil {
		t.Fatal(err)
	}
	var out []subsplease.ScheduleEntry
	for _, day := range []string{"Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"} {
		for _, x := range doc.Schedule[day] {
			out = append(out, subsplease.ScheduleEntry{Title: x.Title, Page: x.Page, Weekday: ooWeekdays[day], Time: x.Time})
		}
	}
	return out
}

type ooBind struct {
	schedule  []subsplease.ScheduleEntry
	noSource  bool
	err       string
	relations bool
	base      *string
}

func (g *ooGen) bindStep(e *ooEnv, name string, b ooBind) {
	t := e.t
	ctx := context.Background()
	seed := e.seed()
	src := &ooSched{entries: b.schedule, err: b.err}
	d := Deps{}
	if !b.noSource {
		d.Airing = []source.Source{src}
	}
	cfg := e.cfg(b.base)
	o := e.orc(cfg, d)
	var opts recognition.Options
	if b.relations {
		rel, err := relations.Embedded()
		e.must(err)
		opts.Relations = rel
	}
	eng := recognition.NewEngine(opts)
	e.must((&recognition.Editor{Store: e.st, Engine: eng}).Reload(ctx))
	o.eng = eng
	msg, err := (&runner{o: o, cfg: cfg}).bindSchedule(ctx)
	// Go stamped a fresh marker with the wall clock; seeded ones (1000, 4102444800) stay.
	ooSQL(t, e.dir, `UPDATE kv_cache SET expires_at = ? WHERE key = ? AND expires_at NOT IN (1000, 4102444800)`,
		e.now+int64(subsplease.ScheduleTTL/time.Second), scheduleBoundKey)
	want := map[string]any{"result": msg, "error": "", "schedule_calls": src.calls}
	if err != nil {
		want["result"], want["error"] = nil, err.Error()
	}
	want["tables"] = sdChanged(t, seed, e.dump())
	var sched any
	if !b.noSource {
		rows := []any{}
		for _, x := range b.schedule {
			rows = append(rows, map[string]any{"title": x.Title, "page": x.Page, "weekday": x.Weekday.String(), "time": x.Time})
		}
		sched = rows
	}
	var rel any
	if b.relations {
		rel = "embedded"
	}
	g.bind = append(g.bind, map[string]any{"name": name, "seed": seed,
		"call": map[string]any{"fn": "schedule_bind", "now": e.now, "schedule": sched, "schedule_error": b.err,
			"relations": rel, "base": ooBaseJSON(b.base)},
		"want": want})
}

var (
	ooNia = store.Series{ID: 190001, TitleRomaji: "Kyouran Reijou Nia Liston", Format: "TV",
		AiringStatus: "RELEASING", Episodes: ptr(12), SeasonYear: ptr(2026), ListStatus: "CURRENT", Monitored: true}
	ooPsyren = store.Series{ID: 190002, TitleRomaji: "PSYREN", Format: "TV", AiringStatus: "FINISHED",
		Episodes: ptr(12), SeasonYear: ptr(2026), ListStatus: "CURRENT", Monitored: true}
	ooRilakkuma = store.Series{ID: 190003, TitleRomaji: "Rilakkuma", Format: "TV", AiringStatus: "RELEASING",
		Episodes: ptr(12), SeasonYear: ptr(2026), ListStatus: "CURRENT", Monitored: true}
)

func ooStrp(s string) *string { return &s }

func (g *ooGen) bindTests(t *testing.T) {
	fx := ooFixture(t)
	// TestScheduleBindsFixture: bind, then again (the bound marker is live).
	e := ooOpen(t)
	e.series(ooNia)
	e.series(ooPsyren)
	g.bindStep(e, "TestScheduleBindsFixture", ooBind{schedule: fx})
	g.bindStep(e, "TestScheduleBindsFixture/again", ooBind{schedule: fx})
	// TestScheduleKeepsExistingLocks.
	e = ooOpen(t)
	e.series(ooNia)
	e.series(ooRilakkuma)
	e.lock(ooNia.ID, "Erai-raws", store.LockOriginManual)
	e.lock(ooRilakkuma.ID, "", store.LockOriginUnlocked)
	g.bindStep(e, "TestScheduleKeepsExistingLocks", ooBind{schedule: fx})
	// TestScheduleSkipsUnfollowedSeries.
	e = ooOpen(t)
	done := ooNia
	done.ListStatus = "COMPLETED"
	unmon := ooRilakkuma
	unmon.Monitored = false
	e.series(done)
	e.series(unmon)
	g.bindStep(e, "TestScheduleSkipsUnfollowedSeries", ooBind{schedule: fx,
		base: ooStrp(`{"list_status":{"enabled":true,"statuses":["CURRENT"]}}`)})
	// TestScheduleFollowedFollowsListStatusGate.
	for _, tc := range []struct {
		name string
		on   bool
	}{{"gate off", false}, {"gate on", true}} {
		e = ooOpen(t)
		paused := ooNia
		paused.ListStatus = "PAUSED"
		e.series(paused)
		g.bindStep(e, "TestScheduleFollowedFollowsListStatusGate/"+tc.name, ooBind{schedule: fx,
			base: ooStrp(fmt.Sprintf(`{"list_status":{"enabled":%v,"statuses":["CURRENT"]}}`, tc.on))})
	}

	// Edge cases.
	e = ooOpen(t)
	e.series(ooNia)
	g.bindStep(e, "edge/no schedule source", ooBind{noSource: true})
	g.bindStep(e, "edge/schedule fails", ooBind{err: "subsplease: 503 Service Unavailable"})
	g.bindStep(e, "edge/empty schedule", ooBind{schedule: []subsplease.ScheduleEntry{}})
	e = ooOpen(t)
	e.series(ooNia)
	e.kv(scheduleBoundKey, "1", 1000)
	e.kv(scheduleUnmatchedKey, `["Old"]`, nil)
	e.kv(scheduleTimesKey, `{"5":{"weekday":"Friday","time":"01:00"}}`, nil)
	g.bindStep(e, "edge/expired marker binds again and replaces the lists", ooBind{schedule: fx})
	e = ooOpen(t)
	e.series(ooNia)
	e.kv(scheduleBoundKey, "1", 4102444800)
	g.bindStep(e, "edge/live marker", ooBind{schedule: fx})
	e = ooOpen(t)
	e.series(ooNia)
	e.kv(scheduleBoundKey, "1", nil)
	g.bindStep(e, "edge/marker without expiry", ooBind{schedule: fx})
	e = ooOpen(t)
	e.series(ooNia)
	e.gatesSetting(`{"list_status":{"enabled":true,"statuses":["PLANNING"]}}`)
	g.bindStep(e, "edge/stored gate patch unfollows", ooBind{schedule: fx})
	e = ooOpen(t)
	e.series(ooNia)
	e.gatesSetting(`{"list_status":{"enabled":"yes"}}`)
	g.bindStep(e, "edge/stored gate patch does not fit", ooBind{schedule: fx})
	e = ooOpen(t)
	e.series(ooNia)
	twice := []subsplease.ScheduleEntry{fx[0], {Title: "Kyouran Reijou Nia Liston", Weekday: time.Tuesday, Time: "12:55"},
		{Title: "Kyouran Reijou Nia Liston", Weekday: time.Friday, Time: "03:00"}}
	g.bindStep(e, "edge/one series twice: the last time wins", ooBind{schedule: twice})
}

// ooTitles are series names for the grid; the schedule uses them and variants.
var ooTitles = []string{"Kyouran Reijou Nia Liston", "Sousou no Frieren", "Bocchi the Rock!", "Kusuriya no Hitorigoto",
	"Dandadan", "Ore dake Level Up na Ken", "Yubisaki to Renren", "Mahou Shoujo ni Akogarete", "Oshi no Ko",
	"Shikanoko Nokonoko Koshitantan", "Tensei Goblin dakedo Shitsumon Aru", "Ranma 1/2"}

func (g *ooGen) bindGrid(t *testing.T, r *rand.Rand, i int, fx []subsplease.ScheduleEntry) {
	e := ooOpen(t)
	n := 1 + r.IntN(6)
	perm := r.Perm(len(ooTitles))[:n]
	statuses := []string{"CURRENT", "PLANNING", "PAUSED", "COMPLETED", "DROPPED", "REPEATING", ""}
	for k, ix := range perm {
		s := store.Series{ID: int64(1000 + k), TitleRomaji: ooTitles[ix], Format: "TV", AiringStatus: "RELEASING",
			ListStatus: ooPick(r, statuses), Monitored: r.IntN(5) > 0}
		e.series(s)
		switch r.IntN(6) {
		case 0:
			e.lock(s.ID, "", store.LockOriginUnlocked)
		case 1:
			e.lock(s.ID, "Erai-raws", store.LockOriginManual)
		case 2:
			e.lock(s.ID, "Judas", store.LockOriginInferred)
		}
	}
	var entries []subsplease.ScheduleEntry
	for range r.IntN(8) {
		var title string
		switch r.IntN(5) {
		case 0:
			title = ooPick(r, fx).Title
		case 1:
			title = ooTitles[r.IntN(len(ooTitles))] + ooPick(r, []string{" S2", " (TV)", " 2nd Season", ""})
		default:
			title = ooTitles[ooPick(r, perm)]
		}
		entries = append(entries, subsplease.ScheduleEntry{Title: title, Page: strings.ToLower(strings.ReplaceAll(title, " ", "-")),
			Weekday: time.Weekday(r.IntN(7)), Time: fmt.Sprintf("%02d:%02d", r.IntN(24), 5*r.IntN(12))})
	}
	switch r.IntN(8) {
	case 0:
		e.kv(scheduleBoundKey, "1", 1000)
	case 1:
		e.kv(scheduleBoundKey, "1", 4102444800)
	}
	b := ooBind{schedule: entries, relations: r.IntN(2) == 0}
	switch r.IntN(4) {
	case 0:
		b.base = ooStrp(`{"list_status":{"enabled":true,"statuses":["CURRENT","REPEATING"]}}`)
	case 1:
		e.gatesSetting(`{"list_status":{"enabled":true,"statuses":["CURRENT","PLANNING"]}}`)
	}
	if r.IntN(25) == 0 {
		b.err = "subsplease: timeout"
	}
	g.bindStep(e, fmt.Sprintf("grid/%03d", i), b)
}

// ---- followed ----

func (g *ooGen) followedStep(e *ooEnv, name string, base *string) {
	ctx := context.Background()
	seed := e.seed()
	cfg := e.cfg(base)
	want := map[string]any{"result": nil, "error": ""}
	f, err := (&runner{o: e.orc(cfg, Deps{}), cfg: cfg}).followedFunc(ctx)
	if err != nil {
		want["error"] = err.Error()
	} else {
		all, err := e.st.ListSeries(ctx)
		e.must(err)
		rows := []any{}
		for _, s := range all {
			rows = append(rows, map[string]any{"series_id": s.ID, "followed": f(s)})
		}
		want["result"] = rows
	}
	want["tables"] = sdChanged(e.t, seed, e.dump())
	g.followed = append(g.followed, map[string]any{"name": name, "seed": seed,
		"call": map[string]any{"fn": "followed", "now": e.now, "base": ooBaseJSON(base)}, "want": want})
}

func (g *ooGen) followedCases(t *testing.T) {
	statuses := []string{"CURRENT", "PLANNING", "PAUSED", "COMPLETED", "DROPPED", "REPEATING", ""}
	all := func(e *ooEnv) {
		id := int64(1)
		for _, st := range statuses {
			for _, mon := range []bool{true, false} {
				e.series(store.Series{ID: id, TitleRomaji: fmt.Sprintf("F%d", id), ListStatus: st, Monitored: mon})
				id++
			}
		}
	}
	for _, c := range []struct {
		name    string
		base    *string
		setting string
	}{
		{"default gates", nil, ""},
		{"gate on, CURRENT", ooStrp(`{"list_status":{"enabled":true,"statuses":["CURRENT"]}}`), ""},
		{"gate on, no statuses", ooStrp(`{"list_status":{"enabled":true,"statuses":[]}}`), ""},
		{"gate off with statuses", ooStrp(`{"list_status":{"enabled":false,"statuses":["CURRENT"]}}`), ""},
		{"stored patch turns the gate on", nil, `{"list_status":{"enabled":true}}`},
		{"stored patch over base", ooStrp(`{"list_status":{"enabled":true,"statuses":["CURRENT"]}}`),
			`{"list_status":{"statuses":["PAUSED","DROPPED"]}}`},
		{"stored patch turns it off", ooStrp(`{"list_status":{"enabled":true,"statuses":["CURRENT"]}}`),
			`{"list_status":{"enabled":false}}`},
		{"stored patch does not fit", nil, `{"list_status":{"statuses":"CURRENT"}}`},
		{"stored patch of another gate", nil, `{"format":{"movies":false}}`},
		{"stored patch with a lowercase status", nil, `{"list_status":{"enabled":true,"statuses":["current"]}}`},
	} {
		e := ooOpen(t)
		all(e)
		if c.setting != "" {
			e.gatesSetting(c.setting)
		}
		g.followedStep(e, "edge/"+c.name, c.base)
	}
	e := ooOpen(t)
	g.followedStep(e, "edge/empty store", nil)
	r := rand.New(rand.NewPCG(90, 7))
	for i := range 60 {
		e := ooOpen(t)
		for k := range 1 + r.IntN(8) {
			e.series(store.Series{ID: int64(10 + k), TitleRomaji: fmt.Sprintf("G%d", k), ListStatus: ooPick(r, statuses),
				Monitored: r.IntN(3) > 0})
		}
		var base *string
		if r.IntN(2) == 0 {
			var sts []string
			for _, s := range statuses[:6] {
				if r.IntN(3) == 0 {
					sts = append(sts, s)
				}
			}
			b, _ := json.Marshal(map[string]any{"list_status": map[string]any{"enabled": r.IntN(3) > 0, "statuses": ooStrs(sts)}})
			base = ooStrp(string(b))
		}
		if r.IntN(3) == 0 {
			e.gatesSetting(ooPick(r, []string{`{"list_status":{"enabled":true}}`, `{"list_status":{"statuses":["CURRENT"]}}`,
				`{"list_status":{"enabled":false}}`, `{}`}))
		}
		g.followedStep(e, fmt.Sprintf("grid/%03d", i), base)
	}
}

// ---- scheduler ----

type ooSchedCase struct {
	name      string
	schedule  Schedule
	took      map[Kind]time.Duration
	results   []string
	tune      []ooTune
	tuneEvery time.Duration
	readyAt   *time.Duration
	stopKind  Kind
	stopCount int
	stopJobs  int
	// seed runs the store before the bubble starts; times are offsets from the bubble start.
	seed func(e *ooEnv, start time.Time)
}

type ooTune struct {
	at time.Duration
	s  Schedule
}

func ooMs(d time.Duration) int64 { return d.Milliseconds() }

func ooSchedJSON(s Schedule) map[string]any {
	return map[string]any{"sync": ooMs(s.Sync), "feeds": ooMs(s.Feeds), "backfill": ooMs(s.Backfill), "track": ooMs(s.Track)}
}

// ooRunner is the fake runner: it takes took[kind] and answers results[n].
type ooRunner struct {
	took    map[Kind]time.Duration
	results []string
	n       int
}

func (f *ooRunner) Run(ctx context.Context, opts Options) (*Result, error) {
	res := "ok"
	if f.n < len(f.results) {
		res = f.results[f.n]
	}
	f.n++
	if d := f.took[opts.Kind]; d > 0 {
		select {
		case <-time.After(d):
		case <-ctx.Done():
		}
	}
	switch {
	case res == "busy":
		return nil, ErrBusy
	case strings.HasPrefix(res, "error: "):
		return &Result{Kind: opts.Kind}, errors.New(strings.TrimPrefix(res, "error: "))
	}
	return &Result{Kind: opts.Kind}, ctx.Err()
}

func (g *ooGen) schedStep(t *testing.T, c ooSchedCase) {
	var out map[string]any
	synctest.Test(t, func(t *testing.T) {
		start := time.Now()
		if start.Unix() != ooBubbleStart {
			t.Fatalf("bubble starts at %v", start)
		}
		dir := storetest.Dir(t)
		st, err := store.Open(context.Background(), dir)
		if err != nil {
			t.Fatal(err)
		}
		e := &ooEnv{t: t, st: st, dir: dir, now: start.Unix()}
		if c.seed != nil {
			c.seed(e, start)
		}
		seed := e.seed()
		fr := &ooRunner{took: c.took, results: c.results}
		s := NewScheduler(fr, st, c.schedule, nil)
		if c.tuneEvery > 0 {
			s.tuneEvery = c.tuneEvery
		}
		if c.tune != nil {
			s.Tune = func(context.Context) Schedule {
				sc := c.schedule
				for _, x := range c.tune {
					if !time.Now().Before(start.Add(x.at)) {
						sc = x.s
					}
				}
				return sc
			}
		}
		if c.readyAt != nil {
			at := start.Add(*c.readyAt)
			s.Ready = func(context.Context) bool { return !time.Now().Before(at) }
		}
		ctx, cancel := context.WithCancel(context.Background())
		defer cancel()
		jobs := []any{}
		count := map[Kind]int{}
		n := 0
		s.AfterRun = func(k Kind, _ *Result, err error) {
			now := time.Now()
			count[k]++
			n++
			res := "ok"
			switch {
			case errors.Is(err, ErrBusy):
				res = "busy"
			case err != nil:
				res = "error: " + err.Error()
			}
			next := map[string]any{}
			for kk, due := range s.Next() {
				next[string(kk)] = ooMs(due.Sub(start))
			}
			took := c.took[k]
			jobs = append(jobs, map[string]any{"kind": string(k), "start": ooMs(now.Add(-took).Sub(start)),
				"end": ooMs(now.Sub(start)), "result": res, "next": next})
			if (c.stopKind != "" && count[c.stopKind] >= c.stopCount) || (c.stopJobs > 0 && n >= c.stopJobs) || n >= 500 {
				cancel()
			}
		}
		if err := s.Run(ctx); err != nil {
			t.Fatal(err)
		}
		tables := sdChanged(t, seed, e.dump())
		if err := st.Close(); err != nil {
			t.Fatal(err)
		}
		call := map[string]any{"fn": "scheduler", "start_unix": start.Unix(), "schedule": ooSchedJSON(c.schedule)}
		took := map[string]any{}
		for k, d := range c.took {
			took[string(k)] = ooMs(d)
		}
		call["runner"] = map[string]any{"took": took, "results": ooStrs(c.results)}
		var tune any
		if c.tune != nil {
			rows := []any{}
			for _, x := range c.tune {
				rows = append(rows, map[string]any{"at": ooMs(x.at), "schedule": ooSchedJSON(x.s)})
			}
			tune = rows
		}
		call["tune"] = tune
		te := TuneEvery
		if c.tuneEvery > 0 {
			te = c.tuneEvery
		}
		call["tune_every"] = ooMs(te)
		var ready any
		if c.readyAt != nil {
			ready = ooMs(*c.readyAt)
		}
		call["ready_at"] = ready
		stop := map[string]any{}
		if c.stopKind != "" {
			stop["kind"], stop["count"] = string(c.stopKind), c.stopCount
		}
		if c.stopJobs > 0 {
			stop["jobs"] = c.stopJobs
		}
		call["stop"] = stop
		out = map[string]any{"name": c.name, "seed": seed, "call": call,
			"want": map[string]any{"result": nil, "error": "", "jobs": jobs, "tables": tables}}
	})
	g.sched = append(g.sched, out)
}

// run records a finished (or, with finish < 0, unfinished) run at offsets from start.
func ooRun(e *ooEnv, start time.Time, kind Kind, started, finished time.Duration, unfinished bool) int64 {
	ctx := context.Background()
	id, err := e.st.StartRun(ctx, string(kind), false, start.Add(started))
	e.must(err)
	if !unfinished {
		e.must(e.st.FinishRun(ctx, id, start.Add(finished), nil, ""))
	}
	return id
}

func (g *ooGen) schedTests(t *testing.T) {
	ms := time.Millisecond
	g.schedStep(t, ooSchedCase{name: "TestSchedulerOrderAndIntervals",
		schedule: Schedule{Sync: 400 * ms, Feeds: 60 * ms, Backfill: 300 * ms, Track: 20 * ms},
		took:     map[Kind]time.Duration{KindSync: 2 * ms, KindFeeds: 2 * ms, KindBackfill: 2 * ms, KindTrack: 2 * ms},
		stopKind: KindFeeds, stopCount: 4})
	g.schedStep(t, ooSchedCase{name: "TestSchedulerPrunesDecisions",
		schedule: Schedule{Sync: time.Hour, Feeds: time.Hour, Backfill: time.Hour, Track: time.Hour}, stopJobs: 2,
		seed: func(e *ooEnv, start time.Time) {
			old := ooRun(e, start, KindFeeds, -DecisionRetention-time.Hour, -DecisionRetention, false)
			e.must(e.st.SaveDecisions(context.Background(), []store.Decision{{RunID: old, InfoHash: "aa", Verdict: store.VerdictRejected}}))
		}})
	g.schedStep(t, ooSchedCase{name: "TestSchedulerResumesFromHistory",
		schedule: Schedule{Sync: time.Hour, Feeds: time.Hour, Backfill: time.Hour, Track: 10 * ms}, stopJobs: 3,
		seed: func(e *ooEnv, start time.Time) {
			ooRun(e, start, KindRun, 0, 0, false)
			ooRun(e, start, KindFeeds, -time.Hour, 0, true)
		}})
	g.schedStep(t, ooSchedCase{name: "TestSchedulerFollowsChangedIntervals",
		schedule:  Schedule{Sync: time.Hour, Feeds: time.Hour, Backfill: time.Hour, Track: time.Hour},
		tune:      []ooTune{{100 * ms, Schedule{Sync: time.Hour, Feeds: time.Hour, Backfill: time.Hour, Track: 10 * ms}}},
		tuneEvery: 5 * ms, stopKind: KindTrack, stopCount: 4})
	g.schedStep(t, ooSchedCase{name: "TestSchedulerIgnoresSeriesRuns",
		schedule: Schedule{Sync: time.Hour, Feeds: time.Hour, Backfill: time.Hour, Track: time.Hour}, stopJobs: 3,
		seed: func(e *ooEnv, start time.Time) { ooRun(e, start, KindSeries, 0, 0, false) }})

	// Edge cases on the desktop's intervals (sync 1 h, feeds 15 min, backfill 6 h, track 1 min).
	desk := Schedule{Sync: time.Hour, Feeds: 15 * time.Minute, Backfill: 6 * time.Hour, Track: time.Minute}
	sec := time.Second
	g.schedStep(t, ooSchedCase{name: "edge/desktop intervals over 7 hours", schedule: desk,
		took:     map[Kind]time.Duration{KindSync: 5 * sec, KindFeeds: 40 * sec, KindBackfill: 3 * time.Minute, KindTrack: sec},
		stopKind: KindSync, stopCount: 8})
	g.schedStep(t, ooSchedCase{name: "edge/busy job retries after a minute", schedule: desk,
		results: []string{"busy", "ok", "busy", "busy", "ok"}, took: map[Kind]time.Duration{KindSync: 10 * sec},
		stopJobs: 12})
	g.schedStep(t, ooSchedCase{name: "edge/busy track retries at its interval below a minute",
		schedule: Schedule{Sync: time.Hour, Feeds: time.Hour, Backfill: time.Hour, Track: 20 * sec},
		results:  []string{"ok", "ok", "ok", "busy", "busy", "ok"}, stopJobs: 9})
	g.schedStep(t, ooSchedCase{name: "edge/failed jobs keep their interval", schedule: desk,
		results: []string{"error: anilist: 500", "ok", "error: nyaa: timeout", "error: client: refused"}, stopJobs: 10})
	g.schedStep(t, ooSchedCase{name: "edge/long feeds run pushes tracking back", schedule: desk,
		took: map[Kind]time.Duration{KindFeeds: 3 * time.Minute, KindBackfill: 10 * time.Minute}, stopJobs: 25})
	g.schedStep(t, ooSchedCase{name: "edge/runs history: recent sync, old backfill, unfinished feeds", schedule: desk,
		stopJobs: 8,
		seed: func(e *ooEnv, start time.Time) {
			ooRun(e, start, KindSync, -10*time.Minute, -9*time.Minute, false)
			ooRun(e, start, KindBackfill, -7*time.Hour, -7*time.Hour+time.Minute, false)
			ooRun(e, start, KindFeeds, -5*time.Minute, 0, true)
			ooRun(e, start, KindFeeds, -20*time.Minute, -19*time.Minute, false)
			ooRun(e, start, KindTrack, -10*sec, -9*sec, false)
		}})
	g.schedStep(t, ooSchedCase{name: "edge/runs history from the future", schedule: desk, stopJobs: 6,
		seed: func(e *ooEnv, start time.Time) {
			ooRun(e, start, KindSync, 2*time.Hour, 2*time.Hour, false)
			ooRun(e, start, KindRun, 30*time.Minute, 31*time.Minute, false)
		}})
	g.schedStep(t, ooSchedCase{name: "edge/prune runs, decisions keep each series' latest", schedule: desk,
		stopJobs: 3,
		seed: func(e *ooEnv, start time.Time) {
			ctx := context.Background()
			e.series(store.Series{ID: 1, TitleRomaji: "One", Monitored: true})
			e.series(store.Series{ID: 2, TitleRomaji: "Two", Monitored: true})
			one, two := int64(1), int64(2)
			ancient := ooRun(e, start, KindFeeds, -31*24*time.Hour, -31*24*time.Hour+time.Minute, false)
			unfinishedOld := ooRun(e, start, KindBackfill, -40*24*time.Hour, 0, true)
			old := ooRun(e, start, KindFeeds, -3*24*time.Hour, -3*24*time.Hour+time.Minute, false)
			older := ooRun(e, start, KindFeeds, -4*24*time.Hour, -4*24*time.Hour+time.Minute, false)
			recent := ooRun(e, start, KindFeeds, -time.Hour, -time.Hour+time.Minute, false)
			e.must(e.st.SaveDecisions(ctx, []store.Decision{
				{RunID: ancient, InfoHash: "a1", SeriesID: &one, Verdict: store.VerdictPicked},
				{RunID: unfinishedOld, InfoHash: "u1", SeriesID: &two, Verdict: store.VerdictSkipped},
				{RunID: older, InfoHash: "o1", SeriesID: &one, Verdict: store.VerdictRejected, Reasons: []string{"x"}},
				{RunID: older, InfoHash: "o2", SeriesID: &two, Verdict: store.VerdictRejected},
				{RunID: old, InfoHash: "d1", SeriesID: &one, Verdict: store.VerdictPicked},
				{RunID: old, InfoHash: "d2", Verdict: store.VerdictRejected},
				{RunID: recent, InfoHash: "r1", SeriesID: &one, Verdict: store.VerdictPicked},
			}))
		}})
	ready := 25 * time.Second
	g.schedStep(t, ooSchedCase{name: "edge/not ready for 25 s", schedule: desk, readyAt: &ready, stopJobs: 5})
	g.schedStep(t, ooSchedCase{name: "edge/tune shortens feeds and lengthens track", schedule: desk,
		tune: []ooTune{{20 * time.Minute, Schedule{Sync: time.Hour, Feeds: 5 * time.Minute, Backfill: 6 * time.Hour, Track: 10 * time.Minute}},
			{50 * time.Minute, Schedule{Sync: 0, Feeds: 0, Backfill: 0, Track: 0}}},
		stopJobs: 25})
	g.schedStep(t, ooSchedCase{name: "edge/zero intervals", schedule: Schedule{Sync: 0, Feeds: time.Hour, Backfill: time.Hour, Track: time.Minute},
		took: map[Kind]time.Duration{KindSync: sec}, stopJobs: 8})
}

func (g *ooGen) schedGrid(t *testing.T, r *rand.Rand, i int) {
	durs := []time.Duration{0, 10 * time.Millisecond, time.Second, 20 * time.Second, time.Minute, 5 * time.Minute,
		15 * time.Minute, 30 * time.Minute, time.Hour, 3 * time.Hour, 6 * time.Hour, 24 * time.Hour}
	ivl := func() time.Duration { return ooPick(r, durs[1:]) }
	c := ooSchedCase{name: fmt.Sprintf("grid/%03d", i),
		schedule: Schedule{Sync: ivl(), Feeds: ivl(), Backfill: ivl(), Track: ooPick(r, durs[1:6])}}
	if r.IntN(2) == 0 {
		c.took = map[Kind]time.Duration{}
		for _, k := range []Kind{KindSync, KindFeeds, KindBackfill, KindTrack} {
			if r.IntN(2) == 0 {
				c.took[k] = ooPick(r, durs[:6])
			}
		}
	}
	for range r.IntN(6) {
		c.results = append(c.results, ooPick(r, []string{"ok", "ok", "busy", "error: boom"}))
	}
	if r.IntN(5) == 0 {
		c.tune = []ooTune{{ooPick(r, durs[2:9]), Schedule{Sync: ivl(), Feeds: ivl(), Backfill: ivl(), Track: ooPick(r, durs[1:6])}}}
		if r.IntN(2) == 0 {
			c.tuneEvery = ooPick(r, []time.Duration{time.Second, 10 * time.Second, time.Minute})
		}
	}
	if r.IntN(8) == 0 {
		d := ooPick(r, durs[1:7])
		c.readyAt = &d
	}
	if r.IntN(2) == 0 {
		c.stopJobs = 3 + r.IntN(25)
	} else {
		c.stopKind = ooPick(r, []Kind{KindSync, KindFeeds, KindBackfill, KindTrack})
		c.stopCount = 1 + r.IntN(4)
		c.stopJobs = 120 // the kind may never come round often enough
	}
	type hist struct {
		kind       Kind
		started    time.Duration
		took       time.Duration
		unfinished bool
		decisions  int
	}
	var hs []hist
	for range r.IntN(7) {
		hs = append(hs, hist{kind: ooPick(r, []Kind{KindRun, KindSync, KindFeeds, KindBackfill, KindTrack, KindScan, KindSeries, KindPlan}),
			started: -ooPick(r, []time.Duration{0, time.Minute, 30 * time.Minute, time.Hour, 5 * time.Hour, 47 * time.Hour,
				49 * time.Hour, 10 * 24 * time.Hour, 29 * 24 * time.Hour, 31 * 24 * time.Hour}),
			took: ooPick(r, []time.Duration{0, time.Second, time.Minute}), unfinished: r.IntN(6) == 0, decisions: r.IntN(4)})
	}
	if len(hs) > 0 {
		c.seed = func(e *ooEnv, start time.Time) {
			ctx := context.Background()
			for k := int64(1); k <= 3; k++ {
				e.series(store.Series{ID: k, TitleRomaji: fmt.Sprintf("Series %d", k), Monitored: true})
			}
			for j, h := range hs {
				id := ooRun(e, start, h.kind, h.started, h.started+h.took, h.unfinished)
				var ds []store.Decision
				for d := range h.decisions {
					var sid *int64
					if d > 0 {
						v := int64(1 + (j+d)%3)
						sid = &v
					}
					ds = append(ds, store.Decision{RunID: id, InfoHash: fmt.Sprintf("h%d-%d", j, d), SeriesID: sid,
						Verdict: store.VerdictRejected})
				}
				if len(ds) > 0 {
					e.must(e.st.SaveDecisions(ctx, ds))
				}
			}
		}
	}
	g.schedStep(t, c)
}

// ---- notify ----

// ooCache is the Manager's cache, read and written against call.now instead of the wall
// clock (the same SQL as store.CacheGet/CacheSet).
type ooCache struct {
	st  *store.Store
	dir string
	now int64
	t   testing.TB
}

func (c *ooCache) CacheGet(ctx context.Context, key string) ([]byte, error) {
	db, err := sql.Open("sqlite", filepath.Join(c.dir, "mimamori.db"))
	if err != nil {
		return nil, err
	}
	defer func() { _ = db.Close() }()
	var v []byte
	err = db.QueryRowContext(ctx, `SELECT value FROM kv_cache WHERE key = ? AND (expires_at IS NULL OR expires_at > ?)`,
		key, c.now).Scan(&v)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, store.ErrNotFound
	}
	return v, err
}

func (c *ooCache) CacheSet(ctx context.Context, key string, value []byte, ttl time.Duration) error {
	var exp any
	if ttl > 0 {
		exp = c.now + int64(ttl/time.Second)
	}
	if value == nil {
		value = []byte{}
	}
	ooSQL(c.t, c.dir, `INSERT INTO kv_cache (key, value, expires_at) VALUES (?, ?, ?)
		ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at`, key, value, exp)
	return nil
}

type ooRecorder struct {
	mu     sync.Mutex
	events []notify.Event
}

func (r *ooRecorder) Name() string { return "rec" }
func (r *ooRecorder) Notify(_ context.Context, e notify.Event) error {
	r.mu.Lock()
	r.events = append(r.events, e)
	r.mu.Unlock()
	return nil
}

var ooAllKinds = []notify.Kind{notify.Added, notify.Completed, notify.Stalled, notify.Failed, notify.Attention,
	notify.Unidentified, notify.Approval, notify.DiskSpace, notify.GroupWait, notify.Problem}

type ooEntry struct {
	action      dispatch.Action
	seriesID    int64
	seriesTitle string
	relTitle    string
	err         string
	approvalID  int64
}

type ooNotify struct {
	queue    bool
	enabled  []notify.Kind
	steps    []Step
	dispatch []ooEntry
	hasDisp  bool
	track    *dispatch.TrackReport
	plan     *planner.Plan
	problems []library.Problem
	unknown  []string
}

func (g *ooGen) notifyStep(e *ooEnv, name string, n ooNotify) {
	ctx := context.Background()
	t := e.t
	seed := e.seed()
	rec := &ooRecorder{}
	en := map[notify.Kind]bool{}
	for _, k := range n.enabled {
		en[k] = true
	}
	mgr := notify.NewManager(notify.Options{Enabled: en, Cache: &ooCache{st: e.st, dir: e.dir, now: e.now, t: t}}, rec)
	cfg := e.cfg(nil)
	o := e.orc(cfg, Deps{Notify: mgr})
	res := &Result{Kind: KindRun, Queue: n.queue, Stats: Stats{Steps: n.steps}, Track: n.track, Plan: n.plan}
	if n.hasDisp {
		res.Dispatch = &dispatch.Report{}
		for _, x := range n.dispatch {
			en := dispatch.Entry{Action: x.action, ApprovalID: x.approvalID,
				Pick: planner.Pick{SeriesID: x.seriesID, SeriesTitle: x.seriesTitle, Release: source.Release{Title: x.relTitle}}}
			if x.err != "" {
				en.Err = errors.New(x.err)
			}
			res.Dispatch.Entries = append(res.Dispatch.Entries, en)
		}
	}
	var unknown []store.LocalFile
	for _, p := range n.unknown {
		unknown = append(unknown, store.LocalFile{Path: p, Status: store.FileUnknown})
	}
	r := &runner{o: o, cfg: cfg, queue: n.queue, res: res, opts: OptionsFor(KindRun), problems: n.problems, unknown: unknown}
	r.notify(ctx)
	mgr.Close(10 * time.Second)
	events := []any{}
	for _, ev := range rec.events {
		events = append(events, map[string]any{"kind": string(ev.Kind), "title": ev.Title, "message": ev.Message,
			"key": ev.Key, "repeat": int64(ev.Repeat / time.Second)})
	}
	// call
	enabled := []string{}
	for _, k := range n.enabled {
		enabled = append(enabled, string(k))
	}
	steps := []any{}
	for _, s := range n.steps {
		steps = append(steps, map[string]any{"name": s.Name, "status": s.Status, "error": s.Error})
	}
	result := map[string]any{"steps": steps, "dispatch": nil, "track": nil, "plan": nil}
	if n.hasDisp {
		rows := []any{}
		for _, x := range n.dispatch {
			rows = append(rows, map[string]any{"action": string(x.action), "series_id": x.seriesID,
				"series_title": x.seriesTitle, "release_title": x.relTitle, "error": x.err, "approval_id": x.approvalID})
		}
		result["dispatch"] = map[string]any{"entries": rows}
	}
	if n.track != nil {
		result["track"] = map[string]any{"completed": ooStrs(n.track.Completed), "stalled": ooStrs(n.track.Stalled),
			"failed": ooStrs(n.track.Failed)}
	}
	if n.plan != nil {
		att, gave := []any{}, []any{}
		for _, a := range n.plan.Attention {
			att = append(att, map[string]any{"series_id": a.SeriesID, "series_title": a.SeriesTitle,
				"episodes": ooInts(a.Episodes), "reasons": ooStrs(a.Reasons)})
		}
		for _, x := range n.plan.GaveUp {
			gave = append(gave, map[string]any{"series_id": x.SeriesID, "series_title": x.SeriesTitle, "episodes": ooInts(x.Episodes)})
		}
		result["plan"] = map[string]any{"attention": att, "gave_up": gave}
	}
	probs := []any{}
	for _, p := range n.problems {
		probs = append(probs, map[string]any{"kind": string(p.Kind), "series_id": p.SeriesID, "message": p.Message})
	}
	call := map[string]any{"fn": "notify", "now": e.now, "queue": n.queue, "enabled": enabled, "result": result,
		"problems": probs, "unknown": ooStrs(n.unknown)}
	g.notifyCas = append(g.notifyCas, map[string]any{"name": name, "seed": seed, "call": call,
		"want": map[string]any{"result": nil, "error": "", "events": events, "tables": sdChanged(t, seed, e.dump())}})
}

func (e *ooEnv) download(hash string, series int64, from, to int) {
	d := store.Download{InfoHash: hash, State: store.DownloadCompleted, AddedAt: time.Unix(ooClock, 0)}
	if series != 0 {
		id := series
		d.SeriesID = &id
	}
	if from > 0 {
		f, l := from, to
		d.EpFrom, d.EpTo = &f, &l
	}
	e.must(e.st.UpsertDownload(context.Background(), d))
}

func (e *ooEnv) approval(series int64, hash, title string, eps ...int) int64 {
	id, err := e.st.InsertApproval(context.Background(), store.Approval{SeriesID: series, InfoHash: hash, Title: title,
		Episodes: eps, CreatedAt: time.Unix(ooClock, 0), ExpiresAt: time.Unix(ooClock+7*86400, 0)})
	e.must(err)
	return id
}

// groupWaitWorld is TestGroupWaitNotification's store: series 9001 locked to "Locked", its
// episode 5 aired late ago, releases of others groups for it.
func (e *ooEnv) groupWaitWorld(late time.Duration, others []string, monitored bool) {
	ctx := context.Background()
	e.series(store.Series{ID: 9001, TitleRomaji: "Late Show", Monitored: monitored, NextAiringEp: ptr(6)})
	e.lastAired(9001, 5, e.now-int64(late/time.Second))
	e.lock(9001, "Locked", store.LockOriginManual)
	for i, gr := range others {
		hash := fmt.Sprintf("hash%d", i)
		e.must(e.st.UpsertRelease(ctx, store.Release{InfoHash: hash, Source: "x", Title: "t"}, time.Unix(ooClock, 0)))
		id, from := int64(9001), 5
		e.must(e.st.SetReleaseMatch(ctx, hash, store.ReleaseMatch{SeriesID: &id, EpFrom: &from, EpTo: &from,
			Parsed: map[string]string{"Group": gr}}))
	}
}

func ooEnabled(extra ...notify.Kind) []notify.Kind {
	// enableAll() of notify_test.go.
	return append([]notify.Kind{notify.Added, notify.Completed, notify.Failed, notify.Stalled, notify.Attention,
		notify.Unidentified}, extra...)
}

func (g *ooGen) notifyTests(t *testing.T) {
	// TestRunNotifiesAddedDownloads: the run's 11 adds (and a skipped and a failed entry).
	e := ooOpen(t)
	var entries []ooEntry
	for ep := 1; ep <= 11; ep++ {
		entries = append(entries, ooEntry{action: dispatch.ActionAdded, seriesID: 154587, seriesTitle: "Sousou no Frieren",
			relTitle: fmt.Sprintf("[SubsPlease] Sousou no Frieren - %02d (1080p) [ABCD]", ep)})
	}
	entries = append(entries, ooEntry{action: dispatch.ActionSkipped, seriesID: 154587, seriesTitle: "Sousou no Frieren", relTitle: "skip"},
		ooEntry{action: dispatch.ActionFailed, seriesID: 130003, seriesTitle: "Bocchi the Rock!", relTitle: "[Grp] Bocchi - 06",
			err: "qbittorrent: add: 415 Unsupported Media Type"})
	g.notifyStep(e, "TestRunNotifiesAddedDownloads", ooNotify{enabled: ooEnabled(), hasDisp: true, dispatch: entries,
		steps: []Step{{Name: "sync", Status: StatusOK}, {Name: "plan", Status: StatusOK}, {Name: "dispatch", Status: StatusOK}}})

	// TestNotificationNamesSeriesWithoutRomaji.
	e = ooOpen(t)
	e.series(store.Series{ID: 9100, TitleEnglish: "English Only", Monitored: true})
	e.download("eng1", 9100, 0, 0)
	g.notifyStep(e, "TestNotificationNamesSeriesWithoutRomaji", ooNotify{enabled: ooEnabled(),
		track: &dispatch.TrackReport{Completed: []string{"eng1"}}})

	// TestApprovalNotificationNamesSeriesWithoutRomaji.
	e = ooOpen(t)
	e.series(store.Series{ID: 9100, TitleEnglish: "English Only", Monitored: true})
	id := e.approval(9100, "eng1", "[Grp] English Only - 01", 1)
	g.notifyStep(e, "TestApprovalNotificationNamesSeriesWithoutRomaji", ooNotify{queue: true,
		enabled: ooEnabled(notify.Approval), hasDisp: true,
		dispatch: []ooEntry{{action: dispatch.ActionQueued, seriesID: 9100, approvalID: id}}})

	// TestGaveUpNotifiedOncePerRange (with the cache): 5, 5 again, then 5-6.
	e = ooOpen(t)
	for k, eps := range [][]int{{5}, {5}, {5, 6}} {
		g.notifyStep(e, fmt.Sprintf("TestGaveUpNotifiedOncePerRange/%d", k), ooNotify{enabled: ooEnabled(),
			plan: &planner.Plan{GaveUp: []planner.GaveUp{{SeriesID: 9100, SeriesTitle: "Some Show", Episodes: eps}}}})
	}

	// TestMissingMountIsNotified: the root problem, twice (the second within a day).
	e = ooOpen(t)
	root := library.Problem{Kind: library.ProblemRoot, Message: "library_root /media/anime is empty but 5 files were known; nothing is marked missing"}
	g.notifyStep(e, "TestMissingMountIsNotified", ooNotify{enabled: ooEnabled(), problems: []library.Problem{root}})
	g.notifyStep(e, "TestMissingMountIsNotified/again", ooNotify{enabled: ooEnabled(), problems: []library.Problem{root}})
	e.now += int64(25 * time.Hour / time.Second)
	g.notifyStep(e, "TestMissingMountIsNotified/a day later", ooNotify{enabled: ooEnabled(), problems: []library.Problem{root}})

	// TestGroupWaitNotification: each subtest notifies twice.
	for _, tc := range []struct {
		name   string
		late   time.Duration
		others []string
		off    bool
		unmon  bool
	}{
		{"late", 25 * time.Hour, []string{"Beta", "Alpha"}, false, false},
		{"not late enough", 23 * time.Hour, []string{"Alpha"}, false, false},
		{"no other group", 25 * time.Hour, nil, false, false},
		{"switch off", 25 * time.Hour, []string{"Alpha"}, true, false},
		{"unmonitored", 25 * time.Hour, []string{"Alpha"}, false, true},
	} {
		e = ooOpen(t)
		e.groupWaitWorld(tc.late, tc.others, !tc.unmon)
		en := ooEnabled()
		if !tc.off {
			en = append(en, notify.GroupWait)
		}
		g.notifyStep(e, "TestGroupWaitNotification/"+tc.name, ooNotify{enabled: en})
		g.notifyStep(e, "TestGroupWaitNotification/"+tc.name+"/again", ooNotify{enabled: en})
	}

	// TestProblemNotificationOncePerOutage: the track step degraded twice, then ok.
	e = ooOpen(t)
	en := ooEnabled(notify.Problem)
	degraded := []Step{{Name: "sync", Status: StatusOK}, {Name: "track", Status: StatusDegraded, Error: "list torrents: connection refused"},
		{Name: "plan", Status: StatusOK}}
	ok := []Step{{Name: "sync", Status: StatusOK}, {Name: "track", Status: StatusOK}, {Name: "plan", Status: StatusOK}}
	g.notifyStep(e, "TestProblemNotificationOncePerOutage/1", ooNotify{enabled: en, steps: degraded})
	g.notifyStep(e, "TestProblemNotificationOncePerOutage/2", ooNotify{enabled: en, steps: degraded})
	g.notifyStep(e, "TestProblemNotificationOncePerOutage/3", ooNotify{enabled: en, steps: ok})

	// Edge cases.
	e = ooOpen(t)
	g.notifyStep(e, "edge/nothing happened", ooNotify{enabled: ooAllKinds})
	e = ooOpen(t)
	g.notifyStep(e, "edge/problem kind off stores nothing", ooNotify{enabled: ooEnabled(), steps: degraded})
	e = ooOpen(t)
	e.kv("problem.step.track", "1", nil)
	g.notifyStep(e, "edge/recovery while the kind is off clears the state", ooNotify{enabled: ooEnabled(), steps: ok})
	e = ooOpen(t)
	g.notifyStep(e, "edge/failed and skipped steps", ooNotify{enabled: ooAllKinds, steps: []Step{
		{Name: "sync", Status: StatusFailed, Error: "anilist: 401"}, {Name: "scan", Status: StatusSkipped, Error: "x"},
		{Name: "schedule", Status: StatusDegraded, Error: "no schedule source"}}})
	e = ooOpen(t)
	e.series(store.Series{ID: 1, TitleRomaji: "Romaji", TitleEnglish: "English", Monitored: true})
	e.series(store.Series{ID: 2, TitleNative: "ネイティブ", Monitored: true})
	e.download("c1", 1, 3, 3)
	e.download("c2", 1, 1, 12)
	e.download("C3", 2, 4, 0)
	e.download("s1", 0, 0, 0)
	g.notifyStep(e, "edge/track report names and episodes", ooNotify{enabled: ooAllKinds, track: &dispatch.TrackReport{
		Completed: []string{"c1", "c2", "c3", "unknownhash"}, Stalled: []string{"s1", "C1"}, Failed: []string{"c2"}}})
	g.notifyStep(e, "edge/track report with completed off", ooNotify{enabled: []notify.Kind{notify.Stalled},
		track: &dispatch.TrackReport{Completed: []string{"c1"}, Stalled: []string{"c2"}, Failed: []string{"c2"}}})
	e = ooOpen(t)
	e.series(store.Series{ID: 1, TitleRomaji: "Queue One", Monitored: true})
	var ids []int64
	for k := range 10 {
		ids = append(ids, e.approval(1, fmt.Sprintf("q%d", k), fmt.Sprintf("[Grp] Queue One - %02d", k+1), k+1))
	}
	ids = append(ids, e.approval(1, "qb", "[Grp] Queue One (01-12)", 12, 1, 5))
	ids = append(ids, e.approval(1, "qn", "[Grp] Queue One - extras"))
	var qe []ooEntry
	for _, id := range ids {
		qe = append(qe, ooEntry{action: dispatch.ActionQueued, seriesID: 1, approvalID: id})
	}
	g.notifyStep(e, "edge/twelve queued: eight listed", ooNotify{queue: true, enabled: ooAllKinds, hasDisp: true, dispatch: qe})
	g.notifyStep(e, "edge/queued but approval kind off", ooNotify{queue: true, enabled: ooEnabled(), hasDisp: true, dispatch: qe[:2]})
	g.notifyStep(e, "edge/queued entries without queue mode", ooNotify{queue: false, enabled: ooAllKinds, hasDisp: true, dispatch: qe[:2]})
	g.notifyStep(e, "edge/queued entry of a missing approval", ooNotify{queue: true, enabled: ooAllKinds, hasDisp: true,
		dispatch: []ooEntry{qe[0], {action: dispatch.ActionQueued, seriesID: 1, approvalID: 9999}}})
	e = ooOpen(t)
	ooSQL(t, e.dir, `INSERT INTO series (id, updated_at) VALUES (77, ?)`, ooClock)
	e.approval(77, "orphan", "[Grp] Orphan - 01", 1)
	g.notifyStep(e, "edge/approval of a series without titles", ooNotify{queue: true, enabled: ooAllKinds, hasDisp: true,
		dispatch: []ooEntry{{action: dispatch.ActionQueued, approvalID: 1}}})
	e = ooOpen(t)
	g.notifyStep(e, "edge/attention, reasons and none", ooNotify{enabled: ooAllKinds, plan: &planner.Plan{
		Attention: []planner.Attention{{SeriesID: 7, SeriesTitle: "Held", Episodes: []int{1, 2}, Reasons: []string{"a.mkv: unknown", "b.mkv: unknown"}},
			{SeriesID: 8, SeriesTitle: "Empty Reasons"}},
		GaveUp: []planner.GaveUp{{SeriesID: 7, SeriesTitle: "Held", Episodes: []int{1, 2, 3, 5, 7, 8}}}}})
	g.notifyStep(e, "edge/attention again within a week", ooNotify{enabled: ooAllKinds, plan: &planner.Plan{
		Attention: []planner.Attention{{SeriesID: 7, SeriesTitle: "Held (renamed)", Reasons: []string{"other"}}}}})
	e.now += 7*86400 + 1
	g.notifyStep(e, "edge/attention again after a week", ooNotify{enabled: ooAllKinds, plan: &planner.Plan{
		Attention: []planner.Attention{{SeriesID: 7, SeriesTitle: "Held", Reasons: []string{"x"}}}}})
	e = ooOpen(t)
	var many []string
	for k := range 11 {
		many = append(many, fmt.Sprintf("Unsorted/%c file %d.mkv", 'k'-rune(k), k))
	}
	g.notifyStep(e, "edge/eleven unidentified files", ooNotify{enabled: ooAllKinds, unknown: many})
	g.notifyStep(e, "edge/same files again", ooNotify{enabled: ooAllKinds, unknown: ooReversed(many)})
	g.notifyStep(e, "edge/one file fewer", ooNotify{enabled: ooAllKinds, unknown: many[1:]})
	e = ooOpen(t)
	g.notifyStep(e, "edge/library problems", ooNotify{enabled: ooAllKinds, problems: []library.Problem{
		{Kind: library.ProblemFolder, SeriesID: 4, Message: "folder X is empty"},
		{Kind: library.ProblemMass, Message: "40 files gone"},
		{Kind: library.ProblemUnreadable, SeriesID: 4, Message: "cannot read Y"}}})
	e = ooOpen(t)
	e.groupWaitWorld(25*time.Hour, []string{"beta", "Alpha", "", "LOCKED", "Gamma"}, true)
	g.notifyStep(e, "edge/group wait: the locked group has it (other case)", ooNotify{enabled: ooAllKinds})
	e = ooOpen(t)
	e.groupWaitWorld(25*time.Hour, []string{"beta", "Alpha", "", "Gamma"}, true)
	g.notifyStep(e, "edge/group wait: empty group names skipped, sorted", ooNotify{enabled: ooAllKinds})
	e = ooOpen(t)
	e.groupWaitWorld(24*time.Hour, []string{"Alpha"}, true)
	g.notifyStep(e, "edge/group wait: exactly 24 h is not late", ooNotify{enabled: ooAllKinds})
	for _, c := range []struct {
		name, origin string
	}{{"inferred lock", store.LockOriginInferred}, {"unlocked row", store.LockOriginUnlocked}} {
		e = ooOpen(t)
		e.series(store.Series{ID: 9001, TitleRomaji: "Late Show", Monitored: true})
		e.lastAired(9001, 5, e.now-90000)
		if c.origin == store.LockOriginUnlocked {
			e.lock(9001, "", c.origin)
		} else {
			e.lock(9001, "Locked", c.origin)
		}
		ctx := context.Background()
		e.must(e.st.UpsertRelease(ctx, store.Release{InfoHash: "h", Source: "x", Title: "t"}, time.Unix(ooClock, 0)))
		sid, from, to := int64(9001), 4, 6
		e.must(e.st.SetReleaseMatch(ctx, "h", store.ReleaseMatch{SeriesID: &sid, EpFrom: &from, EpTo: &to,
			Parsed: map[string]string{"Group": "Batchers"}}))
		g.notifyStep(e, "edge/group wait: "+c.name+" and a batch release", ooNotify{enabled: ooAllKinds})
	}
	e = ooOpen(t)
	e.groupWaitWorld(25*time.Hour, []string{"Alpha"}, true)
	ooSQL(t, e.dir, `UPDATE series SET list_status = 'COMPLETED' WHERE id = 9001`)
	e.gatesSetting(`{"list_status":{"enabled":true,"statuses":["CURRENT"]}}`)
	g.notifyStep(e, "edge/group wait: not followed by the list-status gate", ooNotify{enabled: ooAllKinds})
}

func (g *ooGen) notifyGrid(t *testing.T, r *rand.Rand, i int) {
	e := ooOpen(t)
	ns := 1 + r.IntN(4)
	titles := []string{"Alpha Show", "", "Beta Show", "Gamma"}
	for k := range ns {
		s := store.Series{ID: int64(1 + k), TitleRomaji: ooPick(r, titles), TitleEnglish: ooPick(r, titles), Monitored: r.IntN(5) > 0,
			ListStatus: ooPick(r, []string{"CURRENT", "COMPLETED", "PLANNING"})}
		if s.TitleRomaji == "" && s.TitleEnglish == "" && r.IntN(2) == 0 {
			s.TitleNative = "ネイティブ"
		}
		e.series(s)
		if r.IntN(2) == 0 {
			e.lastAired(s.ID, 1+r.IntN(12), e.now-int64(ooPick(r, []int{3600, 86400, 86401, 90000, 30 * 86400})))
		}
		switch r.IntN(4) {
		case 0:
			e.lock(s.ID, "Locked", store.LockOriginManual)
		case 1:
			e.lock(s.ID, "SubsPlease", store.LockOriginSchedule)
		}
	}
	ctx := context.Background()
	groups := []string{"SubsPlease", "Erai-raws", "Locked", "Judas", ""}
	for k := range r.IntN(6) {
		hash := fmt.Sprintf("rel%d", k)
		e.must(e.st.UpsertRelease(ctx, store.Release{InfoHash: hash, Source: "x", Title: "t"}, time.Unix(ooClock, 0)))
		sid := int64(1 + r.IntN(ns))
		from := 1 + r.IntN(12)
		to := from + r.IntN(2)
		e.must(e.st.SetReleaseMatch(ctx, hash, store.ReleaseMatch{SeriesID: &sid, EpFrom: &from, EpTo: &to,
			Parsed: map[string]string{"Group": groups[k%len(groups)]}}))
	}
	var hashes []string
	for k := range r.IntN(5) {
		h := fmt.Sprintf("dl%d", k)
		hashes = append(hashes, h)
		from := 1 + r.IntN(10)
		e.download(h, int64(r.IntN(ns+1)), ooPick(r, []int{0, from}), from+r.IntN(3))
	}
	hashes = append(hashes, "missing")
	n := ooNotify{queue: r.IntN(3) == 0}
	for _, k := range ooAllKinds {
		if r.IntN(5) > 0 {
			n.enabled = append(n.enabled, k)
		}
	}
	stepNames := []string{"sync", "catalog", "scan", "track", "wanted", "schedule", "plan", "dispatch"}
	for _, s := range stepNames {
		if r.IntN(2) == 0 {
			st := ooPick(r, []string{StatusOK, StatusOK, StatusDegraded, StatusFailed, StatusSkipped})
			step := Step{Name: s, Status: st}
			if st != StatusOK {
				step.Error = s + " failed"
			}
			n.steps = append(n.steps, step)
		}
	}
	if r.IntN(3) == 0 {
		e.kv("problem.step."+ooPick(r, stepNames), ooPick(r, []string{"1", ""}), ooPick(r, []any{nil, int64(1000), int64(4102444800)}))
	}
	if r.IntN(2) == 0 {
		n.hasDisp = true
		for range r.IntN(5) {
			sid := int64(1 + r.IntN(ns))
			x := ooEntry{action: ooPick(r, []dispatch.Action{dispatch.ActionAdded, dispatch.ActionFailed, dispatch.ActionSkipped,
				dispatch.ActionQueued, dispatch.ActionAdopted, dispatch.ActionPaused}), seriesID: sid,
				seriesTitle: fmt.Sprintf("Series %d", sid), relTitle: fmt.Sprintf("[G] Series %d - %02d", sid, 1+r.IntN(12))}
			if x.action == dispatch.ActionFailed {
				x.err = "client: refused"
			}
			if x.action == dispatch.ActionQueued {
				var eps []int
				for range r.IntN(3) {
					eps = append(eps, 1+r.IntN(12))
				}
				x.approvalID = e.approval(sid, fmt.Sprintf("ap%d", len(n.dispatch)), x.relTitle, eps...)
			}
			n.dispatch = append(n.dispatch, x)
		}
	}
	if r.IntN(2) == 0 {
		tr := &dispatch.TrackReport{}
		for _, h := range hashes {
			switch r.IntN(4) {
			case 0:
				tr.Completed = append(tr.Completed, h)
			case 1:
				tr.Stalled = append(tr.Stalled, h)
			case 2:
				tr.Failed = append(tr.Failed, h)
			}
		}
		n.track = tr
	}
	if r.IntN(2) == 0 {
		p := &planner.Plan{}
		for range r.IntN(3) {
			sid := int64(1 + r.IntN(ns))
			var reasons []string
			for k := range r.IntN(3) {
				reasons = append(reasons, fmt.Sprintf("file %d unplaced", k))
			}
			p.Attention = append(p.Attention, planner.Attention{SeriesID: sid, SeriesTitle: fmt.Sprintf("Series %d", sid), Reasons: reasons})
		}
		for range r.IntN(3) {
			sid := int64(1 + r.IntN(ns))
			var eps []int
			for range 1 + r.IntN(4) {
				eps = append(eps, 1+r.IntN(12))
			}
			slices.Sort(eps)
			eps = slices.Compact(eps)
			p.GaveUp = append(p.GaveUp, planner.GaveUp{SeriesID: sid, SeriesTitle: fmt.Sprintf("Series %d", sid), Episodes: eps})
		}
		n.plan = p
	}
	for range r.IntN(3) {
		n.problems = append(n.problems, library.Problem{Kind: ooPick(r, []library.ProblemKind{library.ProblemRoot,
			library.ProblemFolder, library.ProblemMass, library.ProblemUnreadable}), SeriesID: int64(r.IntN(ns + 1)), Message: "problem"})
	}
	for k := range r.IntN(10) {
		n.unknown = append(n.unknown, fmt.Sprintf("x/%c%d.mkv", 'a'+rune(r.IntN(26)), k))
	}
	// Seeded sent-event markers, live or expired.
	if r.IntN(3) == 0 {
		e.kv("notify:attention:gaveup:1:1", "1", ooPick(r, []any{int64(1000), int64(4102444800)}))
		e.kv("notify:group_wait:1:1", "1", ooPick(r, []any{int64(1000), int64(4102444800)}))
	}
	steps := 1 + r.IntN(2)
	for k := range steps {
		name := fmt.Sprintf("grid/%03d", i)
		if k > 0 {
			name += "/again"
			e.now += int64(ooPick(r, []int{60, 86400, 8 * 86400}))
		}
		g.notifyStep(e, name, n)
	}
}

func ooReversed(v []string) []string {
	out := slices.Clone(v)
	slices.Reverse(out)
	return out
}

// ---- options_for ----

func ooOptionsRow(k Kind) map[string]any {
	o := OptionsFor(k)
	return map[string]any{"kind": string(k), "want": map[string]any{"kind": string(o.Kind), "dry_run": o.DryRun,
		"sync": o.Sync, "scan": o.Scan, "full_scan": o.FullScan, "track": o.Track, "search": o.Search,
		"mode": int(o.Mode), "force_feeds": o.ForceFeeds, "ignore_backoff": o.IgnoreBackoff, "save_state": o.SaveState}}
}

func TestWriteStoreOrchestratorOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	time.Local = time.UTC
	g := &ooGen{t: t}

	g.inferTests(t)
	r := rand.New(rand.NewPCG(90, 5))
	for i := range 150 {
		g.inferGrid(t, r, i)
	}
	g.bindTests(t)
	fx := ooFixture(t)
	r = rand.New(rand.NewPCG(90, 6))
	for i := range 150 {
		g.bindGrid(t, r, i, fx)
	}
	g.followedCases(t)
	g.schedTests(t)
	r = rand.New(rand.NewPCG(90, 8))
	for i := range 150 {
		g.schedGrid(t, r, i)
	}
	g.notifyTests(t)
	r = rand.New(rand.NewPCG(90, 9))
	for i := range 200 {
		g.notifyGrid(t, r, i)
	}
	opts := []any{}
	for _, k := range []Kind{KindRun, KindPlan, KindSync, KindFeeds, KindBackfill, KindTrack, KindScan, KindSeries, "nope", ""} {
		opts = append(opts, ooOptionsRow(k))
	}

	var buf strings.Builder
	section := func(key string, rows []any, last bool) {
		buf.WriteString(`"` + key + `": [` + "\n")
		for i, c := range rows {
			buf.Write(ooRaw(t, c))
			if i < len(rows)-1 {
				buf.WriteString(",")
			}
			buf.WriteString("\n")
		}
		buf.WriteString("]")
		if !last {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
	}
	buf.WriteString(`{"masked": [], "extra_tables": [],` + "\n")
	section("infer_group_locks", g.infer, false)
	section("schedule_bind", g.bind, false)
	section("followed", g.followed, false)
	section("scheduler", g.sched, false)
	section("notify", g.notifyCas, false)
	section("options_for", opts, true)
	buf.WriteString("}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	events, jobs := 0, 0
	for _, c := range g.notifyCas {
		events += len(c.(map[string]any)["want"].(map[string]any)["events"].([]any))
	}
	for _, c := range g.sched {
		jobs += len(c.(map[string]any)["want"].(map[string]any)["jobs"].([]any))
	}
	t.Logf("%d infer_group_locks, %d schedule_bind, %d followed, %d scheduler (%d jobs), %d notify (%d events), %d options_for",
		len(g.infer), len(g.bind), len(g.followed), len(g.sched), jobs, len(g.notifyCas), events, len(opts))
}
