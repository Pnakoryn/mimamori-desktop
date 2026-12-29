// SPDX-License-Identifier: GPL-3.0-or-later

package planner

// Writes the Go oracle for mimamori-desktop's port of internal/planner (step 8): Planner.Plan
// followed by Planner.Save over a seeded v0.1.0 store, with the desktop's options, plus the
// planner's pure parts.
//
// Options: OptionsFrom(config.Defaults()) (Upgrades off), no Fallback, no Indexers, no
// replacements seeded; Airing is empty or one SubsPlease-like source "rss" (capabilities
// latest_feed + info_hash); the primary is a nyaa-like source "fake". A case may override
// query_budget, queries_per_series, result_cap, batch_max_group_rank and run_caps (the Go
// tests do); call.options holds every effective option after defaults().
//
// Engines: built from the store before each call, as the desktop does (crates/service/src
// rules.rs load, recognition.rs load_catalog + load_overrides): rules.Load(store,
// call.prefs) after rules.Seed(call.prefs) wrote the rules/group_priority/settings rows that
// are in the seed, and recognition.NewEngine(Options{Relations}) + Editor.Reload, with
// call.relations "embedded" (mimamori's relations.Embedded()) or null (none).
//
// Fake sources: answer a query by describeQuery(q) ("u=User Text", "u=User", "Text",
// "latest feed" for an empty query, "c=Category") from call.sources.<src>.answers, or fail
// with the error text in .errors (same key). Before answering, a source upserts every
// returned release that has an info hash into releases (UpsertRelease, source = its own
// name, first/last_seen = call.now). want.calls are the queries each source received, in
// order.
//
// Clock: call.now is Options.Now (pinned); Go writes no wall-clock value during Plan/Save
// (the feed stamp kv_cache row is "planner:feeds_polled_at" = call.now as decimal text,
// expires_at null). Seeded kv_cache rows expire at null, 1000 or 4102444800, so Go's
// wall-clock expiry check agrees with one against call.now. time.Local is set to UTC, so
// the output is the same in any TZ. Nothing is masked.
//
// Cases: every Plan scenario of planner_test.go, airing_test.go, blocked_test.go,
// gaveup_test.go and grouplock_test.go (fallback, indexer, upgrade and manual-search tests
// are skipped), chained where the test runs several plans on one store, and a generated
// grid of worlds (PCG(68, 81)): series with titles, aliases, extra queries and per-series
// group lists, wanted/requested/attention/gate-vetoed episodes, downloads (dead ones for
// give-up, recent ones for run caps), ledger "download again" requests, search_state
// backoffs, stored releases of various ages, feed stamps due and not due, uploader,
// category, airing and backfill answers with SubsPlease/Erai-raws/other groups at several
// resolutions, batches, season packs, wrong series, unparseable names, empty hashes, source
// errors, answers of 75+ items (refinement queries; most filler items have no info hash),
// run caps, group locks, blocked releases.
//
// Pure sections: search_text (searchText), search_titles (searchTitles with the store's
// answers given), episodes_of (episodesOf, nameEpisodes, unmatchedNumbers; every distinct
// candidate of the Plan cases plus TestEpisodesOf and fractional ranges), choose (choose
// over generated candidate sets, PCG(68, 82)), gave_up (Dead, MayGiveUp, GaveUpEpisodes,
// PCG(68, 83)).
//
// Go map order: choose names the batch a skipped batch overlaps from a map; when it
// overlaps several picked batches the name is random. Such a reason is rewritten to name
// the overlapping picked batch with the lowest candidate index, and the case lists the
// alternatives in want.ambiguous ([{decision, reason, titles}]): any of them is right.
//
// Shape (one case or row per line):
//
//	{"masked": [], "extra_tables": ["search_state"],
//	 "cases": [{"name", "seed": {table: [row]},
//	   "call": {"fn": "plan", "now", "prefs": {"groups", "resolution"}, "relations",
//	     "options": {...}, "request": {"mode" (0/3 all, 1 feeds, 2 backfill), "force_feeds",
//	       "ignore_backoff", "wanted": [wanted.Result]},
//	     "sources": {"primary": src, "airing": [src]}},  src = {name, capabilities|null, answers, errors}
//	   "want": {"result": plan|null, "error", "calls": {"primary": [q], "airing": [[q]]},
//	     "tables": {table: [row]}, "ambiguous"}}],
//	 "search_text": [{"in", "out"}],
//	 "search_titles": [{"name", "series", "queries", "titles", "want"}],
//	 "episodes_of": [{"name", "title", "info_episodes", "info_is_batch", "match_episodes",
//	   "series_episodes", "want": {"eps", "explicit", "name_episodes", "unmatched_numbers"}}],
//	 "choose": [{"name", "target", "groups", "options", "candidates", "results", "downloads",
//	   "want": {"picks", "covered", "picked", "why"}, "ambiguous"}],
//	 "gave_up": [{"name", "downloads", "history", "eps", "want": {"dead", "may_give_up",
//	   "gave_up_episodes"}}]}
//
// plan = {at, picks, decisions (Plan.Decisions(1)), unresolved, attention, held, gave_up,
// queries, budget, feeds_polled, states, errors}. want.tables holds search_state (not in the
// desktop's schema v1 yet), the feed stamp in kv_cache and the releases rows the fake
// sources and SetReleaseMatch wrote.
//
// Needs storedump_oracle_test.go next to it (package planner). Run:
//
//	ORACLE_OUT=/path/store_planner.json go test ./internal/planner -run TestWriteStorePlannerOracle -count=1

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"testing"
	"time"

	"database/sql"
	"path/filepath"

	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/gates"
	"github.com/Pnakoryn/mimamori/internal/ledger"
	"github.com/Pnakoryn/mimamori/internal/recognition"
	"github.com/Pnakoryn/mimamori/internal/relations"
	"github.com/Pnakoryn/mimamori/internal/release"
	"github.com/Pnakoryn/mimamori/internal/rules"
	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
	"github.com/Pnakoryn/mimamori/internal/wanted"
)

// poNow is the clock of the first call of every scenario: 2026-10-19T12:00:00Z, the Go
// tests' e.now. poClock is the time every seeded wall-clock column is set to.
var poNow = time.Date(2026, 10, 19, 12, 0, 0, 0, time.UTC).Unix()

const poClock = 1767225600

// poExtraTables are dumped besides sdTables.
var poExtraTables = []string{"search_state"}

func poDump(t *testing.T, dir string) map[string][]sdRow {
	t.Helper()
	d := sdDump(t, dir)
	for k, v := range sdDump(t, dir, poExtraTables...) {
		d[k] = v
	}
	return d
}

func poChanged(t *testing.T, before, after map[string][]sdRow) map[string][]sdRow {
	t.Helper()
	out := sdChanged(t, before, after)
	for _, tbl := range poExtraTables {
		b, _ := json.Marshal(before[tbl])
		a, _ := json.Marshal(after[tbl])
		if string(a) != string(b) {
			rows := after[tbl]
			if rows == nil {
				rows = []sdRow{}
			}
			out[tbl] = rows
		}
	}
	return out
}

func poSQL(t *testing.T, dir string, q string, args ...any) {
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

// ---- encodings ----

func poInts(v []int) []int {
	if v == nil {
		return []int{}
	}
	return v
}

func poStrs(v []string) []string {
	if v == nil {
		return []string{}
	}
	return v
}

func poUnix(t time.Time) any {
	if t.IsZero() {
		return nil
	}
	return t.Unix()
}

func poRange(e *release.Episodes) any {
	if e == nil {
		return nil
	}
	return [2]float64{e.First, e.Last}
}

func poRelJSON(r source.Release) map[string]any {
	return map[string]any{"source": r.Source, "infohash": r.InfoHash, "title": r.Title, "link": r.Link,
		"view_url": r.ViewURL, "category": r.Category, "size": r.Size, "seeders": r.Seeders,
		"leechers": r.Leechers, "downloads": r.Downloads, "trusted": r.Trusted, "remake": r.Remake,
		"pub_date": poUnix(r.PubDate)}
}

func poRels(rs []source.Release) []any {
	out := []any{}
	for _, r := range rs {
		out = append(out, poRelJSON(r))
	}
	return out
}

func poMatchJSON(m recognition.Match) map[string]any {
	tied := m.Tied
	if tied == nil {
		tied = []int64{}
	}
	return map[string]any{"identified": m.Identified, "series_id": m.SeriesID, "method": string(m.Method),
		"episodes": poRange(m.Episodes), "confidence": math.Round(m.Confidence*1e9) / 1e9, "title": m.Title,
		"redirected": m.Redirected, "ignored": m.Ignored, "tied": tied}
}

func poRaw(t *testing.T, v any) json.RawMessage {
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func poQueryJSON(q source.Query) map[string]any {
	return map[string]any{"key": describeQuery(q), "text": q.Text, "user": q.User, "category": q.Category,
		"filter": q.Filter, "season": q.Season, "episode": q.Episode}
}

func poWantedJSON(w wanted.Result) map[string]any {
	ex := []any{}
	for _, e := range w.Excluded {
		ex = append(ex, map[string]any{"episode": e.Episode, "reason": string(e.Reason), "gate": string(e.Gate),
			"detail": e.Detail})
	}
	return map[string]any{"series_id": w.SeriesID, "wanted": poInts(w.Wanted), "requested": poInts(w.Requested),
		"replace": poInts(w.Replace), "attention": poStrs(w.Attention), "excluded": ex}
}

func poOptionsJSON(o Options) map[string]any {
	return map[string]any{"feed_interval": int64(o.FeedInterval / time.Second), "category": o.Category,
		"filter": o.Filter, "query_budget": o.QueryBudget, "queries_per_series": o.QueriesPerSeries,
		"batch_min_coverage": o.BatchMinCoverage, "batch_max_group_rank": o.BatchMaxGroupRank,
		"backoff_base": int64(o.BackoffBase / time.Second), "backoff_max": int64(o.BackoffMax / time.Second),
		"result_cap": o.ResultCap, "known_age": int64(o.KnownAge / time.Second),
		"run_caps":  map[string]any{"enabled": o.RunCaps.Enabled, "per_run": o.RunCaps.PerRun, "per_day": o.RunCaps.PerDay},
		"upgrades":  o.Upgrades.Enabled, "fallback": nil, "indexers": []any{}}
}

// poOverlapRe finds the batch a skipped batch overlaps (choose quotes it with %q).
var poOverlapRe = regexp.MustCompile(`overlaps the picked batch "(?:[^"\\]|\\.)*"`)

// poFixOverlap rewrites an "overlaps the picked batch" reason that could name several
// batches (Go takes one in map order) to name the first of titles; it reports whether it did.
func poFixOverlap(why string, titles []string) (string, bool) {
	m := poOverlapRe.FindStringIndex(why)
	if m == nil || len(titles) < 2 {
		return why, false
	}
	return why[:m[0]] + "overlaps the picked batch " + strconv.Quote(titles[0]) + why[m[1]:], true
}

func poPickedBatch(reasons []string) bool {
	return slices.ContainsFunc(reasons, func(s string) bool { return strings.HasPrefix(s, "picked: batch") })
}

func poOverlaps(a, b []int) bool {
	return len(a) > 0 && len(b) > 0 && a[0] <= b[len(b)-1] && b[0] <= a[len(a)-1]
}

// poPlanJSON encodes a plan; the decisions' ambiguous overlap reasons are rewritten.
func poPlanJSON(t *testing.T, p *Plan) (map[string]any, []any) {
	picks := []any{}
	for _, pk := range p.Picks {
		picks = append(picks, map[string]any{"series_id": pk.SeriesID, "series_title": pk.SeriesTitle,
			"episodes": poInts(pk.Episodes), "batch": pk.Batch, "release": poRelJSON(pk.Release),
			"info": poRaw(t, pk.Info), "match": poMatchJSON(pk.Match), "reasons": poStrs(pk.Reasons),
			"upgrade": poRaw(t, pk.Upgrade)})
	}
	decs := p.Decisions(1)
	ambiguous := []any{}
	for i := range decs {
		for k, why := range decs[i].Reasons {
			if !poOverlapRe.MatchString(why) {
				continue
			}
			s := p.cands[i].Series
			eps, _ := episodesOf(&p.cands[i], s)
			var titles []string
			for j := range p.cands {
				if j == i || p.cands[j].Series.ID != s.ID || !poPickedBatch(decs[j].Reasons) {
					continue
				}
				if ej, _ := episodesOf(&p.cands[j], s); poOverlaps(eps, ej) {
					titles = append(titles, p.cands[j].Release.Title)
				}
			}
			if fixed, ok := poFixOverlap(why, titles); ok {
				decs[i].Reasons[k] = fixed
				ambiguous = append(ambiguous, map[string]any{"decision": i, "reason": k, "titles": titles})
			}
		}
	}
	dj := []any{}
	for _, d := range decs {
		dj = append(dj, map[string]any{"run_id": d.RunID, "infohash": d.InfoHash, "series_id": d.SeriesID,
			"verdict": d.Verdict, "reasons": poStrs(d.Reasons)})
	}
	unres := []any{}
	for _, u := range p.Unresolved {
		unres = append(unres, map[string]any{"series_id": u.SeriesID, "series_title": u.SeriesTitle,
			"episodes": poInts(u.Episodes), "reason": u.Reason})
	}
	att := []any{}
	for _, a := range p.Attention {
		att = append(att, map[string]any{"series_id": a.SeriesID, "series_title": a.SeriesTitle,
			"episodes": poInts(a.Episodes), "reasons": poStrs(a.Reasons)})
	}
	held := []any{}
	for _, h := range p.Held {
		held = append(held, map[string]any{"series_id": h.SeriesID, "series_title": h.SeriesTitle,
			"episodes": poInts(h.Episodes), "gate": string(h.Gate), "reason": h.Reason, "release": h.Release})
	}
	gave := []any{}
	for _, g := range p.GaveUp {
		gave = append(gave, map[string]any{"series_id": g.SeriesID, "series_title": g.SeriesTitle,
			"episodes": poInts(g.Episodes)})
	}
	qs := []any{}
	for _, q := range p.Queries {
		qs = append(qs, map[string]any{"purpose": string(q.Purpose), "series_id": q.SeriesID,
			"query": poQueryJSON(q.Query), "source": q.Source, "fallback": q.Fallback, "results": q.Results,
			"truncated": q.Truncated, "err": q.Err})
	}
	states := []any{}
	for _, s := range p.States {
		states = append(states, map[string]any{"series_id": s.SeriesID, "attempts": s.Attempts,
			"last_search_at": s.LastSearchAt.Unix(), "next_search_at": s.NextSearchAt.Unix(),
			"wanted": poInts(s.Wanted), "note": s.Note})
	}
	return map[string]any{"at": p.At.Unix(), "picks": picks, "decisions": dj, "unresolved": unres,
		"attention": att, "held": held, "gave_up": gave, "queries": qs, "budget": p.Budget,
		"feeds_polled": p.FeedsPolled, "states": states, "errors": poStrs(p.Errors)}, ambiguous
}

// ---- the fake sources ----

type poSource struct {
	name    string
	caps    *source.Capabilities // nil: declares none
	st      *store.Store
	now     time.Time
	answers map[string][]source.Release
	errs    map[string]string
	calls   []source.Query
}

func (f *poSource) Name() string { return f.name }

func (f *poSource) Search(ctx context.Context, q source.Query) ([]source.Release, error) {
	f.calls = append(f.calls, q)
	key := describeQuery(q)
	if msg, ok := f.errs[key]; ok {
		return nil, errors.New(msg)
	}
	rels := slices.Clone(f.answers[key])
	for _, r := range rels {
		if r.InfoHash == "" {
			continue
		}
		if err := f.st.UpsertRelease(ctx, poStoreRel(r, f.name), f.now); err != nil {
			return nil, err
		}
	}
	return rels, nil
}

type poCapable struct{ *poSource }

func (c poCapable) Capabilities() source.Capabilities { return *c.caps }

func (f *poSource) source() source.Source {
	if f.caps != nil {
		return poCapable{f}
	}
	return f
}

func (f *poSource) json() map[string]any {
	answers := map[string]any{}
	for k, v := range f.answers {
		answers[k] = poRels(v)
	}
	errs := map[string]string{}
	for k, v := range f.errs {
		errs[k] = v
	}
	var caps any
	if f.caps != nil {
		caps = *f.caps
	}
	return map[string]any{"name": f.name, "capabilities": caps, "answers": answers, "errors": errs}
}

func poStoreRel(r source.Release, src string) store.Release {
	sr := store.Release{InfoHash: r.InfoHash, Source: src, Title: r.Title, Link: r.Link, ViewURL: r.ViewURL,
		Size: r.Size, Seeders: r.Seeders, Leechers: r.Leechers, Trusted: r.Trusted, Remake: r.Remake}
	if !r.PubDate.IsZero() {
		p := r.PubDate
		sr.PubDate = &p
	}
	return sr
}

var (
	poNyaaCaps = source.Capabilities{TextSearch: true, LatestFeed: true, Uploader: true, Category: true,
		Filter: true, InfoHash: true, Seeders: true}
	poFeedCaps = source.Capabilities{LatestFeed: true, InfoHash: true}
)

// ---- worlds ----

type poShow struct {
	id                         int64
	romaji, english, native    string
	status, format             string
	episodes, nextEp, year     int // 0: null
	synonyms, aliases, queries []string
	unmonitored                bool
	groups                     []string // the series' own group list; nil: none
}

func poFrom(s show) poShow {
	p := poShow{id: s.id, romaji: s.romaji, english: s.english, status: s.status, format: "TV",
		episodes: s.episodes, year: 2023, synonyms: s.synonyms}
	if s.status == wanted.StatusReleasing {
		p.nextEp = s.episodes
	}
	return p
}

type poGen struct {
	t        *testing.T
	cases    []any
	text     []string
	textSeen map[string]bool
	titles   []any
	titleKey map[string]bool
	eps      []any
	epsKey   map[string]bool
}

func (g *poGen) addText(s string) {
	if !g.textSeen[s] {
		g.textSeen[s] = true
		g.text = append(g.text, s)
	}
}

type poOver struct {
	budget, perSeries, resultCap, batchMaxRank int
	runCaps                                    gates.RunCapsGate
}

type poEnv struct {
	g         *poGen
	t         *testing.T
	st        *store.Store
	dir       string
	prefs     config.Preferences
	relations bool
	now       int64
	primary   *poSource
	airing    []*poSource
	over      poOver
	shows     []poShow
}

var poTestPrefs = config.Preferences{Groups: []string{"SubsPlease", "Erai-raws"}, Resolution: []string{"1080p", "720p"}}

// env opens a store with the shows, seeds the rules from prefs and pins the seeded clocks.
func (g *poGen) env(t *testing.T, prefs config.Preferences, rel bool, shows ...poShow) *poEnv {
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	e := &poEnv{g: g, t: t, st: st, dir: dir, prefs: prefs, relations: rel, now: poNow, shows: shows}
	for _, s := range shows {
		ser := store.Series{ID: s.id, TitleRomaji: s.romaji, TitleEnglish: s.english, TitleNative: s.native,
			Format: s.format, AiringStatus: s.status, Monitored: !s.unmonitored}
		if s.episodes > 0 {
			n := s.episodes
			ser.Episodes = &n
		}
		if s.nextEp > 0 {
			n := s.nextEp
			ser.NextAiringEp = &n
		}
		if s.year > 0 {
			y := s.year
			ser.SeasonYear = &y
		}
		e.must(st.UpsertSeries(ctx, ser))
		for _, ti := range []string{s.romaji, s.english} {
			if ti != "" {
				e.must(st.UpsertTitle(ctx, store.SeriesTitle{SeriesID: s.id, Title: ti, Kind: store.TitleMain}))
			}
		}
		for _, ti := range s.synonyms {
			e.must(st.UpsertTitle(ctx, store.SeriesTitle{SeriesID: s.id, Title: ti, Kind: store.TitleSynonym}))
		}
		for _, ti := range s.aliases {
			e.must(st.UpsertTitle(ctx, store.SeriesTitle{SeriesID: s.id, Title: ti, Kind: store.TitleUser}))
		}
		for _, q := range s.queries {
			e.must(st.AddSeriesQuery(ctx, s.id, q))
		}
		if s.groups != nil {
			e.must(st.ReplaceGroupPriority(ctx, s.id, s.groups))
		}
	}
	if _, err := rules.Seed(ctx, st, prefs); err != nil {
		t.Fatal(err)
	}
	e.pin()
	e.primary = &poSource{name: "fake", caps: &poNyaaCaps, st: st, answers: map[string][]source.Release{},
		errs: map[string]string{}}
	// search_titles and search_text rows for every series.
	for _, s := range shows {
		e.searchTitlesRow(s.id)
		for _, ti := range append([]string{s.romaji, s.english, s.native}, append(append(s.synonyms, s.aliases...), s.queries...)...) {
			g.addText(ti)
		}
	}
	return e
}

func (e *poEnv) must(err error) {
	e.t.Helper()
	if err != nil {
		e.t.Fatal(err)
	}
}

// pin sets the wall-clock columns the seeding wrote to poClock.
func (e *poEnv) pin() {
	poSQL(e.t, e.dir, `UPDATE series SET updated_at = ?`, poClock)
	poSQL(e.t, e.dir, `UPDATE settings SET updated_at = ?`, poClock)
}

func (e *poEnv) withAiring() *poSource {
	rss := &poSource{name: "rss", caps: &poFeedCaps, st: e.st, answers: map[string][]source.Release{},
		errs: map[string]string{}}
	e.airing = append(e.airing, rss)
	return rss
}

func (e *poEnv) answer(key string, rels ...source.Release) {
	e.primary.answers[key] = append(e.primary.answers[key], rels...)
}

func (e *poEnv) engines() (*recognition.Engine, *rules.Engine) {
	e.t.Helper()
	ctx := context.Background()
	var opts recognition.Options
	if e.relations {
		rel, err := relations.Embedded()
		if err != nil {
			e.t.Fatal(err)
		}
		opts.Relations = rel
	}
	eng := recognition.NewEngine(opts)
	e.must((&recognition.Editor{Store: e.st, Engine: eng}).Reload(ctx))
	rl, err := rules.Load(ctx, e.st, e.prefs)
	if err != nil {
		e.t.Fatal(err)
	}
	return eng, rl
}

func (e *poEnv) addDownload(d store.Download) {
	e.must(e.st.UpsertDownload(context.Background(), d))
}

func (e *poEnv) block(seriesID int64, hash string, at time.Time) {
	e.must(e.st.BlockRelease(context.Background(), store.BlockedRelease{SeriesID: seriesID,
		InfoHash: strings.ToLower(hash), BlockedAt: at}))
}

func (e *poEnv) lock(seriesID int64, group, origin string) {
	ctx, at := context.Background(), time.Unix(poClock, 0)
	if origin == store.LockOriginUnlocked {
		e.must(e.st.UnlockGroup(ctx, seriesID, at))
		return
	}
	_, err := e.st.LockGroupIfUnset(ctx, seriesID, group, origin, at)
	e.must(err)
}

// seedRelease stores a release seen at lastSeen, with the match recognition gives it now
// (match) or none.
func (e *poEnv) seedRelease(r source.Release, lastSeen int64, match bool) {
	ctx := context.Background()
	e.must(e.st.UpsertRelease(ctx, poStoreRel(r, r.Source), time.Unix(lastSeen, 0)))
	if match {
		eng, _ := e.engines()
		m := eng.IdentifyRelease(r.Title, r.InfoHash)
		e.must(e.st.SetReleaseMatch(ctx, r.InfoHash, releaseMatch(release.Parse(r.Title), m)))
	}
}

func (e *poEnv) searchTitlesRow(id int64) []string {
	e.t.Helper()
	ctx := context.Background()
	s, err := e.st.GetSeries(ctx, id)
	e.must(err)
	qs, err := e.st.ListSeriesQueries(ctx, id)
	e.must(err)
	ts, err := e.st.ListTitles(ctx, id)
	e.must(err)
	r := &run{pl: &Planner{st: e.st}}
	got, err := r.searchTitles(ctx, &s)
	e.must(err)
	tj := []any{}
	for _, ti := range ts {
		tj = append(tj, map[string]any{"title": ti.Title, "kind": string(ti.Kind)})
	}
	row := map[string]any{"series": map[string]any{"id": s.ID, "title_romaji": s.TitleRomaji,
		"title_english": s.TitleEnglish, "title_native": s.TitleNative}, "queries": poStrs(qs), "titles": tj,
		"want": poStrs(got)}
	key := string(poRaw(e.t, row))
	if !e.g.titleKey[key] {
		e.g.titleKey[key] = true
		row["name"] = fmt.Sprintf("%03d", len(e.g.titles))
		e.g.titles = append(e.g.titles, row)
	}
	return got
}

// step runs Plan and Save at e.now and records the case.
func (e *poEnv) step(name string, req Request, expect ...string) *Plan {
	t := e.t
	t.Helper()
	ctx := context.Background()
	seed := poDump(t, e.dir)
	now := time.Unix(e.now, 0).UTC()
	srcs := map[string]any{"primary": e.primary.json()}
	airingJSON := []any{}
	var airing []source.Source
	for _, a := range e.airing {
		airingJSON = append(airingJSON, a.json())
		airing = append(airing, a.source())
	}
	srcs["airing"] = airingJSON
	for _, s := range append([]*poSource{e.primary}, e.airing...) {
		s.calls, s.now = nil, now
	}
	cfg := config.Defaults()
	opts := OptionsFrom(&cfg)
	opts.Now = func() time.Time { return now }
	opts.Airing = airing
	opts.QueryBudget, opts.QueriesPerSeries, opts.ResultCap = e.over.budget, e.over.perSeries, e.over.resultCap
	opts.BatchMaxGroupRank, opts.RunCaps = e.over.batchMaxRank, e.over.runCaps
	eng, rl := e.engines()
	pl := New(e.st, e.primary.source(), eng, rl, opts)
	var rel any
	if e.relations {
		rel = "embedded"
	}
	call := map[string]any{"fn": "plan", "now": e.now, "relations": rel,
		"prefs":   map[string]any{"groups": poStrs(e.prefs.Groups), "resolution": poStrs(e.prefs.Resolution)},
		"options": poOptionsJSON(pl.opts), "sources": srcs}
	wj := []any{}
	for _, w := range req.Wanted {
		wj = append(wj, poWantedJSON(w))
	}
	call["request"] = map[string]any{"mode": int(req.Mode), "force_feeds": req.ForceFeeds,
		"ignore_backoff": req.IgnoreBackoff, "wanted": wj}

	p, err := pl.Plan(ctx, req)
	if err == nil {
		err = pl.Save(ctx, p)
	}
	want := map[string]any{"result": nil, "error": "", "ambiguous": []any{}}
	if err != nil {
		want["error"] = err.Error()
	} else {
		res, amb := poPlanJSON(t, p)
		want["result"], want["ambiguous"] = res, amb
		if expect != nil {
			var got []string
			for _, pk := range p.Picks {
				got = append(got, pk.Release.Title)
			}
			if !slices.Equal(got, expect) && !(len(got) == 0 && len(expect) == 1 && expect[0] == "") {
				t.Errorf("%s: picks %q, want %q", name, got, expect)
			}
		}
		e.collectEpisodes(name, p)
	}
	calls := map[string]any{}
	pc := []any{}
	for _, q := range e.primary.calls {
		pc = append(pc, poQueryJSON(q))
	}
	calls["primary"] = pc
	ac := []any{}
	for _, a := range e.airing {
		l := []any{}
		for _, q := range a.calls {
			l = append(l, poQueryJSON(q))
		}
		ac = append(ac, l)
	}
	calls["airing"] = ac
	want["calls"] = calls
	want["tables"] = poChanged(t, seed, poDump(t, e.dir))
	e.g.cases = append(e.g.cases, map[string]any{"name": name, "seed": seed, "call": call, "want": want})
	return p
}

// poNone is the expectation of no picks.
var poNone = []string{""}

// collectEpisodes adds the distinct episodesOf inputs of a plan's candidates.
func (e *poEnv) collectEpisodes(name string, p *Plan) {
	for i := range p.cands {
		c := &p.cands[i]
		e.g.addEpisodes(name, c, c.Series)
	}
}

func (g *poGen) addEpisodes(name string, c *rules.Candidate, s *store.Series) {
	var n any
	if s != nil && s.Episodes != nil {
		n = *s.Episodes
	}
	in := map[string]any{"title": c.Release.Title, "info_episodes": poRange(c.Info.Episodes),
		"info_is_batch": c.Info.IsBatch, "match_episodes": poRange(c.Match.Episodes), "series_episodes": n}
	key := string(poRaw(g.t, in))
	if g.epsKey[key] {
		return
	}
	g.epsKey[key] = true
	eps, explicit := episodesOf(c, s)
	in["name"] = fmt.Sprintf("%s/%d", name, len(g.eps))
	in["want"] = map[string]any{"eps": poInts(eps), "explicit": explicit, "name_episodes": poInts(nameEpisodes(c)),
		"unmatched_numbers": unmatchedNumbers(c)}
	g.eps = append(g.eps, in)
}

// ---- the Go tests' scenarios ----

func poWant(id int64, eps ...int) wanted.Result { return want(id, eps...) }

func (g *poGen) tests(t *testing.T) {
	fr, bo, sp, ob := poFrom(frieren), poFrom(bocchi), poFrom(spy), poFrom(obscure)
	tp := poTestPrefs
	at := func(sec int64) int64 { return poNow + sec }

	{ // TestWeeklyEpisodeFromFeed
		e := g.env(t, tp, false, fr, bo)
		ep7 := single("SubsPlease", frieren.romaji, 7, 1080)
		e.answer("u=SubsPlease", single("SubsPlease", frieren.romaji, 6, 1080), ep7,
			single("SubsPlease", frieren.romaji, 7, 720), single("SubsPlease", "Some Other Show", 3, 1080))
		e.answer("u=Erai-raws", single("Erai-raws", frieren.romaji, 7, 1080))
		e.step("TestWeeklyEpisodeFromFeed/0", Request{Wanted: []wanted.Result{poWant(fr.id, 7), poWant(bo.id)}}, ep7.Title)
		e.now = at(300)
		e.step("TestWeeklyEpisodeFromFeed/1-within interval", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}}, ep7.Title)
	}
	{ // TestFinishedShowBackfillByBatch
		e := g.env(t, tp, false, bo)
		b := batch("SubsPlease", bocchi.romaji, 1, 12, 1080)
		rels := []source.Release{b}
		for ep := 1; ep <= 12; ep++ {
			rels = append(rels, single("Erai-raws", bocchi.romaji, ep, 1080))
		}
		e.answer("Bocchi the Rock!", rels...)
		e.step("TestFinishedShowBackfillByBatch", Request{Wanted: []wanted.Result{poWant(bo.id, span(1, 12)...)}}, b.Title)
	}
	{ // TestPartialLibrarySinglesBeatBatch
		e := g.env(t, tp, false, sp)
		rels := []source.Release{batch("SubsPlease", spy.romaji, 1, 12, 1080)}
		var want7 []string
		for ep := 1; ep <= 12; ep++ {
			s := single("SubsPlease", spy.romaji, ep, 1080)
			rels = append(rels, s)
			if ep >= 6 {
				want7 = append(want7, s.Title)
			}
		}
		e.answer("Spy x Family", rels...)
		e.step("TestPartialLibrarySinglesBeatBatch", Request{Wanted: []wanted.Result{poWant(sp.id, span(6, 12)...)}}, want7...)
	}
	{ // TestBatchFillsGapsSinglesCannot
		e := g.env(t, tp, false, sp)
		b := batch("Erai-raws", spy.romaji, 1, 12, 1080)
		e.answer("Spy x Family", b, single("SubsPlease", spy.romaji, 12, 1080))
		e.step("TestBatchFillsGapsSinglesCannot", Request{Wanted: []wanted.Result{poWant(sp.id, span(6, 12)...)}}, b.Title)
	}
	{ // TestNoResults
		e := g.env(t, tp, false, ob)
		e.step("TestNoResults", Request{Wanted: []wanted.Result{poWant(ob.id, 1, 2, 3)}}, poNone...)
	}
	{ // TestBackoffProgression
		e := g.env(t, tp, false, ob)
		e.over.perSeries = 1
		req := Request{Wanted: []wanted.Result{poWant(ob.id, 5)}, Mode: ModeBackfill}
		for i := range 6 {
			p := e.step(fmt.Sprintf("TestBackoffProgression/%d-search", i), req, poNone...)
			next := p.States[0].NextSearchAt.Unix()
			e.now = next - 60
			e.step(fmt.Sprintf("TestBackoffProgression/%d-backed off", i), req, poNone...)
			e.now = next
		}
		e.now += 3600
		e.step("TestBackoffProgression/new wanted episode", Request{Wanted: []wanted.Result{poWant(ob.id, 5, 6)}, Mode: ModeBackfill}, poNone...)
		e.now += 6 * 3600
		found := single("SubsPlease", obscure.romaji, 5, 1080)
		e.answer(obscure.romaji, found)
		e.step("TestBackoffProgression/found", Request{Wanted: []wanted.Result{poWant(ob.id, 5, 6)}, Mode: ModeBackfill}, found.Title)
		e.now += 60
		e.step("TestBackoffProgression/backed off", Request{Wanted: []wanted.Result{poWant(ob.id, 6)}, Mode: ModeBackfill}, poNone...)
		e.step("TestBackoffProgression/ignore backoff", Request{Wanted: []wanted.Result{poWant(ob.id, 6)}, Mode: ModeBackfill, IgnoreBackoff: true}, poNone...)
	}
	{ // TestQueryBudget
		var shows []poShow
		var ws []wanted.Result
		for i := int64(1); i <= 30; i++ {
			s := poFrom(show{id: 100 + i, romaji: fmt.Sprintf("Mystery Series Number %d", i), status: wanted.StatusFinished, episodes: 12})
			shows = append(shows, s)
			ws = append(ws, poWant(s.id, 1, 2))
		}
		for _, budget := range []int{1, 2, 3, 7, 20} {
			e := g.env(t, tp, false, shows...)
			e.over.budget = budget
			e.step(fmt.Sprintf("TestQueryBudget/%d", budget), Request{Wanted: ws}, poNone...)
		}
		e := g.env(t, tp, false, shows...)
		e.over.budget = 13
		e.step("TestQueryBudget/second run/0", Request{Wanted: ws}, poNone...)
		e.now = at(60)
		e.step("TestQueryBudget/second run/1", Request{Wanted: ws, Mode: ModeBackfill}, poNone...)
	}
	{ // TestSourceFailureStopsSearching
		e := g.env(t, tp, false, bo, sp, ob)
		e.primary.errs["Bocchi the Rock!"] = source.ErrBlocked.Error()
		e.step("TestSourceFailureStopsSearching", Request{Wanted: []wanted.Result{poWant(bo.id, 1), poWant(sp.id, 1),
			poWant(ob.id, 1)}, Mode: ModeBackfill}, poNone...)
	}
	{ // TestDownloadedBeforeFallsBack
		e := g.env(t, tp, false, fr)
		best := single("SubsPlease", frieren.romaji, 7, 1080)
		next := single("Erai-raws", frieren.romaji, 7, 1080)
		e.answer("u=SubsPlease", best)
		e.answer("u=Erai-raws", next)
		sid := fr.id
		e.addDownload(store.Download{InfoHash: best.InfoHash, SeriesID: &sid, State: store.DownloadStalled,
			AddedAt: time.Unix(poNow-2*86400, 0)})
		e.step("TestDownloadedBeforeFallsBack", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}}, next.Title)
	}
	{ // TestBatchGroupAndStatus
		e := g.env(t, tp, false, bo)
		rels := []source.Release{batch("RandomGroup", bocchi.romaji, 1, 12, 1080)}
		var singles []string
		for ep := 1; ep <= 12; ep++ {
			s := single("Erai-raws", bocchi.romaji, ep, 1080)
			rels = append(rels, s)
			singles = append(singles, s.Title)
		}
		e.answer("Bocchi the Rock!", rels...)
		e.step("TestBatchGroupAndStatus/unlisted group", Request{Wanted: []wanted.Result{poWant(bo.id, span(1, 12)...)}}, singles...)

		e = g.env(t, tp, false, bo)
		e.over.batchMaxRank = 1
		sb := batch("SubsPlease", bocchi.romaji, 1, 6, 1080)
		sb2 := batch("SubsPlease", bocchi.romaji, 7, 12, 1080)
		rels = []source.Release{batch("Erai-raws", bocchi.romaji, 1, 12, 1080), sb, sb2}
		for ep := 1; ep <= 12; ep++ {
			rels = append(rels, single("Erai-raws", bocchi.romaji, ep, 1080))
		}
		e.answer("Bocchi the Rock!", rels...)
		e.step("TestBatchGroupAndStatus/max group rank 1", Request{Wanted: []wanted.Result{poWant(bo.id, span(1, 12)...)}}, sb.Title, sb2.Title)
	}
	{ // TestMatchWithoutEpisodes
		merged := poFrom(show{5, "Sample Show 2", "", wanted.StatusFinished, 12, nil})
		e := g.env(t, tp, false, merged)
		e.answer("u=SubsPlease", single("SubsPlease", "Sample Show", 2, 1080))
		e.step("TestMatchWithoutEpisodes", Request{Wanted: []wanted.Result{poWant(merged.id, 2)}, Mode: ModeFeeds}, poNone...)
	}
	{ // TestCutOffAnswerIsRefined
		e := g.env(t, tp, false, bo)
		e.over.resultCap = 3
		e.answer("Bocchi the Rock!", single("A", bocchi.romaji, 12, 1080), single("B", bocchi.romaji, 12, 1080),
			single("C", bocchi.romaji, 12, 720))
		b := batch("SubsPlease", bocchi.romaji, 1, 12, 1080)
		e.answer("Bocchi the Rock! batch", b)
		e.step("TestCutOffAnswerIsRefined/batch", Request{Wanted: []wanted.Result{poWant(bo.id, span(1, 12)...)}, Mode: ModeBackfill}, b.Title)

		e = g.env(t, tp, false, bo)
		e.over.resultCap, e.over.perSeries = 1, 3
		e.answer("Bocchi the Rock!", single("A", bocchi.romaji, 12, 1080))
		e.step("TestCutOffAnswerIsRefined/groups", Request{Wanted: []wanted.Result{poWant(bo.id, span(1, 12)...)}, Mode: ModeBackfill})
	}
	{ // TestAttentionIsReportedNotPlanned
		e := g.env(t, tp, false, ob)
		att := wanted.Result{SeriesID: ob.id, Attention: []string{"12 unplaced files in \"X\""},
			Excluded: []wanted.Exclusion{{Episode: 1, Reason: wanted.ReasonLocal}, {Episode: 2, Reason: wanted.ReasonAttention}}}
		e.step("TestAttentionIsReportedNotPlanned", Request{Wanted: []wanted.Result{att}, Mode: ModeBackfill}, poNone...)
	}
	{ // TestRunCapsAndHeld
		e := g.env(t, tp, false, fr, bo)
		e.answer("u=SubsPlease", single("SubsPlease", frieren.romaji, 6, 1080), single("SubsPlease", frieren.romaji, 7, 1080),
			single("SubsPlease", bocchi.romaji, 12, 1080))
		e.over.runCaps = gates.RunCapsGate{Enabled: true, PerRun: 2}
		bw := poWant(bo.id, 12)
		bw.Requested = []int{12}
		fw := poWant(fr.id, 6, 7)
		fw.Excluded = []wanted.Exclusion{{Episode: 5, Reason: wanted.ReasonLookAhead, Gate: gates.LookAhead, Detail: "look-ahead: full"},
			{Episode: 1, Reason: wanted.ReasonLocal}}
		e.step("TestRunCapsAndHeld/per run", Request{Wanted: []wanted.Result{fw, bw}, Mode: ModeFeeds},
			single("SubsPlease", frieren.romaji, 6, 1080).Title, single("SubsPlease", bocchi.romaji, 12, 1080).Title)
		e.addDownload(store.Download{InfoHash: "x", State: store.DownloadCompleted, AddedAt: time.Unix(poNow-3600, 0)})
		e.over.runCaps = gates.RunCapsGate{Enabled: true, PerDay: 2}
		e.step("TestRunCapsAndHeld/per day", Request{Wanted: []wanted.Result{fw, bw}, Mode: ModeFeeds},
			single("SubsPlease", bocchi.romaji, 12, 1080).Title)
	}
	{ // TestContinuousNumberingIntoListedSeason
		rz := poShow{id: 189046, romaji: "Re:Zero kara Hajimeru Isekai Seikatsu 4th Season",
			english: "Re:ZERO -Starting Life in Another World- Season 4", status: wanted.StatusFinished, format: "TV",
			episodes: 19, year: 2026}
		e := g.env(t, tp, true, rz)
		const subsTitle = "Re Zero kara Hajimeru Isekai Seikatsu"
		ep80 := single("SubsPlease", subsTitle, 80, 1080)
		ep81 := single("SubsPlease", subsTitle, 81, 1080)
		e.answer("u=SubsPlease", ep80, ep81, single("SubsPlease", subsTitle, 14, 1080))
		e.answer("u=Erai-raws", single("Erai-raws", "Re Zero kara Hajimeru Isekai Seikatsu 4th Season", 14, 1080))
		e.step("TestContinuousNumberingIntoListedSeason", Request{Wanted: []wanted.Result{poWant(rz.id, 14, 15, 16)}, Mode: ModeFeeds},
			ep80.Title, ep81.Title)
	}
	{ // TestFeedsPolledWithoutTargets
		e := g.env(t, tp, false, fr)
		e.answer("u=SubsPlease", single("SubsPlease", frieren.romaji, 8, 1080))
		e.step("TestFeedsPolledWithoutTargets/0-due", Request{}, poNone...)
		e.now = at(300)
		e.step("TestFeedsPolledWithoutTargets/1-not due", Request{}, poNone...)
		e.now = at(300 + 86400)
		e.step("TestFeedsPolledWithoutTargets/2-backfill only", Request{Mode: ModeBackfill}, poNone...)
	}
	{ // TestBudgetCutNoBackoff
		e := g.env(t, tp, false, ob)
		e.over.budget = 1
		req := Request{Wanted: []wanted.Result{poWant(ob.id, 1, 2)}, Mode: ModeBackfill}
		e.step("TestBudgetCutNoBackoff/0", req, poNone...)
		e.now, e.over.budget = at(60), 10
		e.step("TestBudgetCutNoBackoff/1", req, poNone...)
	}
	{ // TestSameHashTwoSeries
		e := g.env(t, tp, false, bo, sp)
		a := single("SubsPlease", bocchi.romaji, 1, 1080)
		b := single("SubsPlease", spy.romaji, 2, 1080)
		b.InfoHash = a.InfoHash
		e.answer("u=SubsPlease", a, b)
		e.step("TestSameHashTwoSeries", Request{Wanted: []wanted.Result{poWant(bo.id, 1), poWant(sp.id, 2)}, Mode: ModeFeeds}, a.Title, b.Title)
	}

	// airing_test.go
	{
		e := g.env(t, tp, false, fr)
		rss := e.withAiring()
		ep := single("SubsPlease", frieren.romaji, 7, 1080)
		rss.answers[latest] = []source.Release{rssRel(ep)}
		e.answer("c=1_2", ep)
		e.step("TestAiringSourceIsPreferredAndDeduplicated", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}, Mode: ModeFeeds}, ep.Title)
	}
	{
		e := g.env(t, tp, false, fr)
		rss := e.withAiring()
		ep := single("SubsPlease", frieren.romaji, 7, 1080)
		rss.answers[latest] = []source.Release{rssRel(ep)}
		e.step("TestAiringReleaseWithoutSeedersIsNotDiscarded", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}, Mode: ModeFeeds}, ep.Title)
	}
	{
		e := g.env(t, tp, false, fr)
		ep := single("SubsPlease", frieren.romaji, 7, 1080)
		ep.Seeders = 0
		e.answer("u=SubsPlease", ep)
		e.step("TestMinSeedersStillAppliesToSourcesWithSeeders", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}, Mode: ModeFeeds}, poNone...)
	}
	{
		e := g.env(t, tp, false, fr)
		rss := e.withAiring()
		rss.errs[latest] = source.ErrBlocked.Error()
		ep := single("SubsPlease", frieren.romaji, 7, 1080)
		e.answer("u=SubsPlease", ep)
		e.step("TestAiringSourceFailureFallsBackToNyaaFeeds", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}, Mode: ModeFeeds}, ep.Title)
	}
	{
		e := g.env(t, tp, false, fr)
		rss := e.withAiring()
		rss.caps = nil // no capabilities declared: not an airing source
		e.step("TestAiringIgnoresSourcesThatSearch", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}, Mode: ModeFeeds}, poNone...)
	}

	// blocked_test.go
	blockedAt := time.Date(2026, 11, 29, 10, 0, 0, 0, time.UTC)
	{
		e := g.env(t, tp, false, bo)
		a := single("SubsPlease", bocchi.romaji, 3, 1080)
		b := single("Erai-raws", bocchi.romaji, 3, 720)
		e.answer("Bocchi the Rock!", a, b)
		req := Request{Wanted: []wanted.Result{poWant(bo.id, 3)}, Mode: ModeBackfill}
		p := e.step("TestBlockedReleaseFallsToTheNextRanked/0", req)
		if len(p.Picks) != 1 {
			t.Fatalf("blocked/0: picks %d", len(p.Picks))
		}
		best, other := a, b
		if p.Picks[0].Release.Title != a.Title {
			best, other = b, a
		}
		e.block(bo.id, best.InfoHash, blockedAt)
		e.now = at(60)
		e.step("TestBlockedReleaseFallsToTheNextRanked/1-blocked", req, other.Title)
	}
	{
		e := g.env(t, tp, false, bo)
		e.lock(bo.id, "SubsPlease", store.LockOriginDownload)
		locked := single("SubsPlease", bocchi.romaji, 3, 1080)
		e.answer("Bocchi the Rock!", locked, single("Erai-raws", bocchi.romaji, 3, 1080))
		e.block(bo.id, locked.InfoHash, blockedAt)
		e.step("TestBlockedReleaseKeepsTheGroupLock", Request{Wanted: []wanted.Result{poWant(bo.id, 3)}, Mode: ModeBackfill}, poNone...)
	}

	// gaveup_test.go
	{
		e := g.env(t, tp, false, fr)
		sid, ep := fr.id, 5
		added := time.Unix(poNow-3*3600, 0)
		add := func(hash string, st store.DownloadState, progress float64, errText string) {
			e.addDownload(store.Download{InfoHash: hash, SeriesID: &sid, EpFrom: &ep, EpTo: &ep, State: st,
				Progress: progress, Error: errText, AddedAt: added})
			added = added.Add(time.Minute)
		}
		add("dead1", store.DownloadFailed, 0, "tracker error")
		add("dead2", store.DownloadRemoved, 0.3, "stalled: no progress for 6h0m0s")
		add("done1", store.DownloadCompleted, 1, "")
		add("done2", store.DownloadRemoved, 1, "replaced by an upgrade")
		fourth := single("SubsPlease", frieren.romaji, ep, 1080)
		e.answer("u=SubsPlease", fourth)
		e.step("TestGiveUpAfterThreeDeadReleases/0-two dead", Request{Wanted: []wanted.Result{poWant(sid, ep)}}, fourth.Title)
		add("dead3", store.DownloadRemoved, 0, "no longer in the client")
		e.now = at(60)
		e.step("TestGiveUpAfterThreeDeadReleases/1-three dead", Request{Wanted: []wanted.Result{poWant(sid, ep)}}, poNone...)
		if _, err := ledger.Request(context.Background(), e.st, sid, []int{ep}, "download again, requested in the web UI", added); err != nil {
			t.Fatal(err)
		}
		w := poWant(sid, ep)
		w.Requested = []int{ep}
		e.now = at(120)
		e.step("TestGiveUpAfterThreeDeadReleases/2-download again", Request{Wanted: []wanted.Result{w}, ForceFeeds: true}, fourth.Title)
	}

	// grouplock_test.go
	{
		e := g.env(t, tp, false, bo)
		e.lock(bo.id, "Erai-raws", store.LockOriginDownload)
		e.answer("Bocchi the Rock!", single("SubsPlease", bocchi.romaji, 3, 1080))
		e.step("TestGroupLockRejectsOtherGroups", Request{Wanted: []wanted.Result{poWant(bo.id, 3)}, Mode: ModeBackfill}, poNone...)
	}
	{
		e := g.env(t, tp, false, fr)
		e.lock(fr.id, "SubsPlease", store.LockOriginDownload)
		failed := single("SubsPlease", frieren.romaji, 7, 1080)
		e.answer("u=SubsPlease", failed)
		e.answer("u=Erai-raws", single("Erai-raws", frieren.romaji, 7, 1080))
		sid := fr.id
		e.addDownload(store.Download{InfoHash: failed.InfoHash, SeriesID: &sid, State: store.DownloadFailed,
			AddedAt: time.Unix(poNow-2*86400, 0)})
		e.step("TestLockedFailedReleaseIsNotReplacedByOtherGroup", Request{Wanted: []wanted.Result{poWant(fr.id, 7)}}, poNone...)
	}
	{
		e := g.env(t, tp, false, bo)
		e.lock(bo.id, "erai-raws", store.LockOriginSchedule)
		erai := single("Erai-raws", bocchi.romaji, 3, 1080)
		e.answer("Bocchi the Rock!", erai)
		e.step("TestGroupLockAllowsLockedGroupFromAnySource", Request{Wanted: []wanted.Result{poWant(bo.id, 3)}, Mode: ModeBackfill}, erai.Title)
	}
	{
		e := g.env(t, tp, false, bo)
		e.lock(bo.id, "", store.LockOriginUnlocked)
		sp3 := single("SubsPlease", bocchi.romaji, 3, 1080)
		e.answer("Bocchi the Rock!", sp3)
		e.step("TestUnlockedRowDoesNotRestrict", Request{Wanted: []wanted.Result{poWant(bo.id, 3)}, Mode: ModeBackfill}, sp3.Title)
	}

	// TestEpisodesOf, for episodes_of.
	{
		e := g.env(t, tp, false, bo)
		eng, _ := e.engines()
		twelve, one := 12, 1
		for _, tt := range []struct {
			title string
			eps   *int
		}{
			{"[A] Bocchi the Rock! - 03 (1080p).mkv", &twelve},
			{"[A] Bocchi the Rock! (01-12) (1080p)", &twelve},
			{"[A] Bocchi the Rock! [BD 1080p] [Batch]", &twelve},
			{"[A] Bocchi the Rock! [BD 1080p] [Batch]", nil},
			{"[A] Unknown Show [BD 1080p] [Batch]", &twelve},
			{"[A] Unknown Show [BD 1080p] [Batch]", nil},
			{"[A] Bocchi the Rock! (1080p).mkv", &one},
		} {
			c := rules.Candidate{Release: source.Release{Title: tt.title}, Match: eng.IdentifyName(tt.title),
				Info: release.Parse(tt.title)}
			g.addEpisodes("TestEpisodesOf", &c, &store.Series{Episodes: tt.eps})
		}
	}
}

// ---- the generated grid ----

type poPoolShow struct {
	romaji, english string
	synonyms        []string
}

var poPool = []poPoolShow{
	{"Sousou no Frieren", "Frieren: Beyond Journey's End", nil},
	{"Bocchi the Rock!", "", []string{"BTR"}},
	{"Spy x Family", "", nil},
	{"Kono Anime wa Dare mo Shiranai", "Nobody Knows This Anime", []string{"Dare Shira", "KonoDare", "誰も知らない"}},
	{"Dungeon Meshi", "Delicious in Dungeon", nil},
	{"Kusuriya no Hitorigoto", "The Apothecary Diaries", []string{"Kusuriya"}},
	{"Ore dake Level Up na Ken", "Solo Leveling", nil},
	{"Oshi no Ko", "[Oshi no Ko]", []string{"\"Oshi no Ko\""}},
	{"Kaguya-sama wa Kokurasetai", "Kaguya-sama: Love is War", nil},
	{"Re:Zero kara Hajimeru Isekai Seikatsu", "Re:ZERO -Starting Life in Another World-", nil},
	{"Shikanoko Nokonoko Koshitantan", "My Deer Friend Nokotan", []string{"Shikanoko"}},
	{"Mushoku no Eiyuu", "", []string{"ME"}},
}

var poPrefsPool = []config.Preferences{
	poTestPrefs, poTestPrefs, poTestPrefs, poTestPrefs, poTestPrefs,
	{Groups: nil, Resolution: []string{"1080p", "720p"}},
	{Groups: []string{"Erai-raws", "SubsPlease"}, Resolution: []string{"1080p", "720p"}},
	{Groups: []string{"SubsPlease", "Erai-raws", "ASW"}, Resolution: []string{"720p", "1080p"}},
	{Groups: []string{"subsplease"}, Resolution: []string{"1080p"}},
}

var poGroups = []string{"SubsPlease", "SubsPlease", "SubsPlease", "Erai-raws", "Erai-raws", "ASW", "Judas", "RandomGroup"}

func poPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

// poVariant is a title as an uploader might write it.
func poVariant(r *rand.Rand, s poShow) string {
	switch n := r.IntN(20); {
	case n < 13 || (s.english == "" && len(s.synonyms) == 0):
		return s.romaji
	case n < 16 && s.english != "":
		return s.english
	case n < 18 && len(s.synonyms) > 0:
		return poPick(r, s.synonyms)
	default:
		return strings.ReplaceAll(strings.ToLower(s.romaji), " ", ".")
	}
}

// poRel makes one release of a show: a single, a v2, an Erai-raws-style name, a batch range
// or a season pack.
func poRel(r *rand.Rand, s poShow, hi int) source.Release {
	g := poPick(r, poGroups)
	res := poPick(r, []int{1080, 1080, 720, 480})
	title := poVariant(r, s)
	ep := 1 + r.IntN(max(hi, 1))
	var rel source.Release
	switch k := r.IntN(20); {
	case k < 11:
		rel = single(g, title, ep, res)
	case k < 12:
		rel = rel0(fmt.Sprintf("[%s] %s - %02dv2 (%dp).mkv", g, title, ep, res), 1, 40)
	case k < 14:
		rel = rel0(fmt.Sprintf("[Erai-raws] %s - %02d [%dp][Multiple Subtitle][%08X].mkv", title, ep, res, ep*res+7), 1, 60)
	case k < 17:
		from := 1 + r.IntN(max(hi, 1))
		to := min(hi, from+r.IntN(12))
		if to < from {
			to = from
		}
		rel = batch(g, title, from, to, res)
	case k < 18:
		n := max(s.episodes, 1)
		rel = rel0(fmt.Sprintf("[%s] %s [BD %dp] [Batch]", g, title, res), n, 25)
	case k < 19:
		rel = rel0(fmt.Sprintf("[%s] %s S2 - %02d (%dp)", g, title, ep, res), 1, 20)
	default:
		rel = rel0(fmt.Sprintf("[%s] %s (%dp).mkv", g, title, res), 1, 15)
	}
	poTweak(r, &rel)
	return rel
}

func rel0(title string, episodes, seeders int) source.Release { return rel(title, episodes, seeders) }

func poTweak(r *rand.Rand, rel *source.Release) {
	switch r.IntN(12) {
	case 0:
		rel.Seeders = 0
	case 1:
		rel.Size = 20 << 20
	case 2:
		rel.Size = 40 * gib
	default:
		rel.Seeders = 1 + r.IntN(200)
	}
	rel.Trusted = r.IntN(3) == 0
	rel.Remake = r.IntN(15) == 0
	rel.Leechers = r.IntN(30)
	if r.IntN(3) == 0 {
		rel.PubDate = time.Unix(poNow-int64(r.IntN(200))*3600, 0).UTC()
	}
}

// poNoise is a release of no series in the world, or a name without anything usable.
func poNoise(r *rand.Rand, n int) source.Release {
	var rel source.Release
	switch r.IntN(6) {
	case 0:
		rel = single(poPick(r, poGroups), "Some Other Show", 1+r.IntN(12), 1080)
	case 1:
		rel = rel0(fmt.Sprintf("random.garbage.file.%d", n), 1, 5)
	case 2:
		rel = rel0(fmt.Sprintf("Totally Unrelated Documentary %d", n), 1, 5)
	case 3:
		rel = single("SubsPlease", poPick(r, poPool).romaji, 1+r.IntN(12), 1080)
	case 4:
		rel = single("Erai-raws", "Mystery Series Number 3", 1+r.IntN(12), 720)
	default:
		rel = single("SubsPlease", fmt.Sprintf("Filler %d", n), 1, 1080)
		rel.InfoHash = "" // no info hash
	}
	return rel
}

func poFiller(n int) source.Release {
	return single("Filler", fmt.Sprintf("Unknown Show %d", n/12), n%12+1, 1080)
}

// poWanted picks the wanted episodes of a show.
func poWanted(r *rand.Rand, hi int) []int {
	switch r.IntN(7) {
	case 0:
		return span(1, hi)
	case 1:
		return span(1+r.IntN(hi), hi)
	case 2:
		var out []int
		for e := 1; e <= hi; e++ {
			if r.IntN(3) == 0 {
				out = append(out, e)
			}
		}
		return out
	case 3:
		return []int{hi}
	case 4:
		return nil
	default:
		return span(1, min(hi, 1+r.IntN(3)))
	}
}

func (g *poGen) grid(t *testing.T, r *rand.Rand, i int) {
	prefs := poPick(r, poPrefsPool)
	var shows []poShow
	for j, pi := range r.Perm(len(poPool))[:1+r.IntN(4)] {
		p := poPool[pi]
		s := poShow{id: int64(1000 + pi*10 + j), romaji: p.romaji, english: p.english, synonyms: p.synonyms,
			format: poPick(r, []string{"TV", "TV", "TV", "ONA", "MOVIE"}), year: 2022 + r.IntN(5)}
		if r.IntN(10) == 0 {
			s.romaji, s.english, s.synonyms = p.romaji+" 2nd Season", "", nil
		}
		switch k := r.IntN(20); {
		case k < 9:
			s.status = wanted.StatusFinished
		case k < 18:
			s.status = wanted.StatusReleasing
		case k < 19:
			s.status = "NOT_YET_RELEASED"
		}
		s.episodes = poPick(r, []int{12, 12, 13, 24, 1, 0})
		if s.status == wanted.StatusReleasing {
			s.nextEp = 2 + r.IntN(max(s.episodes, 12)-1)
		}
		if r.IntN(10) == 0 {
			s.aliases = []string{strings.ToUpper(s.romaji[:1]) + " alias " + fmt.Sprint(s.id)}
		}
		if r.IntN(10) == 0 {
			s.queries = []string{poPick(r, []string{s.romaji + " 1080p", "\"" + s.romaji + "\"", "Shortname " + fmt.Sprint(s.id)})}
		}
		if r.IntN(10) == 0 {
			s.groups = poPick(r, [][]string{{"Erai-raws"}, {"ASW", "SubsPlease"}, {"Judas"}})
		}
		s.unmonitored = r.IntN(20) == 0
		shows = append(shows, s)
	}
	e := g.env(t, prefs, r.IntN(10) == 0, shows...)
	name := fmt.Sprintf("grid/%03d", i)
	_, rl := e.engines()
	if r.IntN(5) < 2 {
		rss := e.withAiring()
		if r.IntN(10) == 0 {
			rss.errs[latest] = poPick(r, []string{source.ErrBlocked.Error(), "subsplease: status 503"})
		}
	}
	feedKeys := []string{"c=" + DefaultCategory}
	for _, gname := range prefs.Groups {
		feedKeys = append(feedKeys, "u="+gname)
	}

	var ws []wanted.Result
	var all []source.Release
	var padKeys []string
	for _, s := range shows {
		hi := s.episodes
		if hi == 0 {
			hi = 12
		}
		if s.nextEp > 0 {
			hi = max(s.nextEp-1, 1)
		}
		w := wanted.Result{SeriesID: s.id, Wanted: poWanted(r, hi)}
		if len(w.Wanted) > 0 && r.IntN(5) == 0 {
			w.Requested = []int{poPick(r, w.Wanted)}
		}
		if len(w.Wanted) > 0 && r.IntN(25) == 0 {
			w.Replace = []int{w.Wanted[0]}
			w.Requested = append(w.Requested, w.Wanted[0])
		}
		if r.IntN(15) == 0 {
			w.Attention = []string{"3 unplaced files in \"" + s.romaji + "\""}
			w.Excluded = append(w.Excluded, wanted.Exclusion{Episode: hi + 1, Reason: wanted.ReasonAttention})
			if r.IntN(2) == 0 {
				w.Wanted = nil
			}
		}
		if r.IntN(6) == 0 {
			gate := poPick(r, []gates.Name{gates.LookAhead, gates.AirDate, gates.ListProgress})
			w.Excluded = append(w.Excluded, wanted.Exclusion{Episode: hi + 1, Reason: wanted.Reason(gate), Gate: gate,
				Detail: string(gate) + ": held"}, wanted.Exclusion{Episode: hi + 2, Reason: wanted.Reason(gate), Gate: gate,
				Detail: string(gate) + ": held"})
		}
		ws = append(ws, w)

		titles := e.searchTitlesRow(s.id)
		keys := slices.Clone(feedKeys)
		if len(titles) > 0 {
			padKeys = append(padKeys, titles[0])
			keys = append(keys, titles[0], titles[0])
			if len(titles) > 1 {
				keys = append(keys, titles[1])
			}
			keys = append(keys, titles[0]+" batch")
			for _, gname := range rl.Groups(s.id)[:min(len(rl.Groups(s.id)), 2)] {
				keys = append(keys, titles[0]+" "+searchText(gname))
			}
		}
		for range r.IntN(14) {
			rel := poRel(r, s, hi)
			all = append(all, rel)
			for range 1 + r.IntN(2) {
				e.answer(poPick(r, keys), rel)
			}
			if len(e.airing) > 0 && strings.HasPrefix(rel.Title, "[SubsPlease]") && r.IntN(2) == 0 {
				e.airing[0].answers[latest] = append(e.airing[0].answers[latest], rssRel(rel))
			}
		}
		if len(titles) > 0 && r.IntN(12) == 0 {
			e.primary.errs[poPick(r, titles)] = poPick(r, []string{source.ErrBlocked.Error(), "nyaa: status 503"})
		}
		if r.IntN(25) == 0 {
			e.primary.errs[poPick(r, feedKeys)] = "nyaa: status 429"
		}

		// Downloads of the answers, dead ones, a "download again".
		if r.IntN(4) == 0 && len(all) > 0 {
			for range 1 + r.IntN(3) {
				rel := poPick(r, all)
				st := poPick(r, []store.DownloadState{store.DownloadQueued, store.DownloadDownloading, store.DownloadCompleted,
					store.DownloadFailed, store.DownloadStalled, store.DownloadRemoved})
				sid := s.id
				d := store.Download{InfoHash: rel.InfoHash, SeriesID: &sid, State: st,
					AddedAt: time.Unix(poNow-int64(r.IntN(72))*3600, 0)}
				if st == store.DownloadCompleted {
					d.Progress = 1
				}
				if rel.InfoHash != "" {
					e.addDownload(d)
				}
			}
		}
		if r.IntN(8) == 0 && len(w.Wanted) > 0 {
			ep := poPick(r, w.Wanted)
			sid := s.id
			n := 3 + r.IntN(2)
			for k := range n {
				d := store.Download{InfoHash: fmt.Sprintf("dead-%d-%d", s.id, k), SeriesID: &sid,
					State: poPick(r, []store.DownloadState{store.DownloadFailed, store.DownloadRemoved}),
					Progress: poPick(r, []float64{0, 0.5, 1}), AddedAt: time.Unix(poNow-int64(10-k)*3600, 0)}
				switch r.IntN(3) {
				case 0:
					d.EpFrom, d.EpTo = &ep, &ep
				case 1:
					from, to := max(ep-1, 1), ep+1
					d.EpFrom, d.EpTo = &from, &to
				}
				e.addDownload(d)
			}
			if r.IntN(3) == 0 {
				if _, err := ledger.Request(context.Background(), e.st, s.id, []int{ep}, "download again, requested in the web UI",
					time.Unix(poNow-int64(r.IntN(12))*3600, 0)); err != nil {
					t.Fatal(err)
				}
			}
		}
		// A search state.
		if r.IntN(20) < 7 {
			att := 1 + r.IntN(5)
			last := poNow - int64(1+r.IntN(100))*3600
			st := store.SearchState{SeriesID: s.id, Attempts: att, LastSearchAt: time.Unix(last, 0),
				Wanted: slices.Clone(w.Wanted), Note: "nothing usable found"}
			st.NextSearchAt = time.Unix(last, 0).Add((&Planner{opts: Options{BackoffBase: DefaultBackoffBase, BackoffMax: DefaultBackoffMax}}).backoff(att))
			if r.IntN(4) == 0 && len(st.Wanted) > 0 {
				st.Wanted = st.Wanted[:len(st.Wanted)-1]
			}
			e.must(e.st.SaveSearchState(context.Background(), st))
		}
		// A release only the store knows.
		if r.IntN(6) == 0 {
			rel := poRel(r, s, hi)
			e.seedRelease(rel, poNow-int64(r.IntN(100))*3600, true)
		}
		if r.IntN(12) == 0 {
			origin := poPick(r, []string{store.LockOriginDownload, store.LockOriginSchedule, store.LockOriginManual,
				store.LockOriginUnlocked})
			e.lock(s.id, poPick(r, []string{"SubsPlease", "Erai-raws", "erai-raws"}), origin)
		}
	}
	if r.IntN(20) == 0 {
		ws = append(ws, poWant(99999, 1, 2))
	}
	for n := range r.IntN(5) {
		e.answer(poPick(r, feedKeys), poNoise(r, i*10+n))
	}
	// An answer as long as nyaa's RSS (75 items): refinement queries follow. The filler items
	// mostly have no info hash (the planner and the fake source skip them; they only count).
	if r.IntN(3) == 0 {
		k := "c=" + DefaultCategory
		if len(padKeys) > 0 && r.IntN(4) > 0 {
			k = poPick(r, padKeys)
		}
		hashes := r.IntN(4) == 0
		for n := len(e.primary.answers[k]); n < 75+r.IntN(6); n++ {
			f := poFiller(i*100 + n)
			if !hashes {
				f.InfoHash = ""
			}
			e.answer(k, f)
		}
	}
	// Stored releases among the answers, and blocked ones.
	for _, rel := range all {
		if rel.InfoHash != "" && r.IntN(4) == 0 {
			e.seedRelease(rel, poNow-poPick(r, []int64{3600, 30 * 3600, 80 * 3600, 200 * 3600}), r.IntN(7) > 0)
		}
		if rel.InfoHash != "" && r.IntN(30) == 0 {
			e.block(shows[0].id, rel.InfoHash, time.Unix(poNow-86400, 0))
		}
	}
	if r.IntN(7) == 0 {
		for k := range 1 + r.IntN(3) {
			e.addDownload(store.Download{InfoHash: fmt.Sprintf("recent-%d-%d", i, k), State: store.DownloadCompleted,
				Progress: 1, AddedAt: time.Unix(poNow-int64(r.IntN(30))*3600, 0)})
		}
	}
	switch k := r.IntN(20); {
	case k < 5:
		e.kv(feedStampKey, fmt.Sprint(poNow-300), nil)
	case k < 9:
		e.kv(feedStampKey, fmt.Sprint(poNow-1800), nil)
	case k < 10:
		e.kv(feedStampKey, "garbage", nil)
	case k < 11:
		e.kv(feedStampKey, fmt.Sprint(poNow-300), int64(1000))
	case k < 12:
		e.kv(feedStampKey, fmt.Sprint(poNow-300), int64(4102444800))
	}
	e.pin()

	req := Request{Wanted: ws}
	switch k := r.IntN(10); {
	case k < 3:
		req.Mode = ModeAll
	case k < 6:
	case k < 8:
		req.Mode = ModeFeeds
	default:
		req.Mode = ModeBackfill
	}
	req.ForceFeeds = r.IntN(7) == 0
	req.IgnoreBackoff = r.IntN(7) == 0
	if r.IntN(5) == 0 {
		e.over.budget = 1 + r.IntN(8)
	}
	if r.IntN(10) < 3 {
		e.over.runCaps = gates.RunCapsGate{Enabled: true, PerRun: r.IntN(4), PerDay: r.IntN(6)}
	}
	e.step(name, req)
	if r.IntN(4) == 0 {
		e.now += poPick(r, []int64{300, 1200, 7 * 3600, 25 * 3600})
		if r.IntN(2) == 0 {
			req.Mode = ModeBackfill
		}
		e.step(name+"-again", req)
	}
}

func (e *poEnv) kv(key, value string, expires any) {
	poSQL(e.t, e.dir, `INSERT INTO kv_cache (key, value, expires_at) VALUES (?, ?, ?)`, key, []byte(value), expires)
}

// ---- choose over generated candidate sets ----

func (g *poGen) chooseCase(t *testing.T, r *rand.Rand, i int) map[string]any {
	sid := int64(1)
	status := poPick(r, []string{wanted.StatusFinished, wanted.StatusFinished, wanted.StatusReleasing})
	n := poPick(r, []int{12, 12, 24, 1, 0, 6})
	series := &store.Series{ID: sid, AiringStatus: status}
	if n > 0 {
		series.Episodes = &n
	}
	hi := max(n, 12)
	tg := &target{series: series, want: map[int]bool{}, requested: map[int]bool{}, replace: map[int]store.Replacement{},
		gaveUp: map[int]bool{}}
	tg.wanted = poWanted(r, hi)
	if len(tg.wanted) == 0 {
		tg.wanted = []int{1 + r.IntN(hi)}
	}
	for _, e := range tg.wanted {
		tg.want[e] = true
	}
	if r.IntN(4) == 0 {
		tg.requested[poPick(r, tg.wanted)] = true
	}
	if r.IntN(8) == 0 {
		e := poPick(r, tg.wanted)
		tg.replace[e] = store.Replacement{SeriesID: sid, Episode: e}
	}
	if r.IntN(6) == 0 {
		tg.gaveUp[hi+1] = true
	}
	var gp []store.GroupPriority
	switch r.IntN(5) {
	case 0:
	case 1:
		gp = []store.GroupPriority{{Group: "Erai-raws", Rank: 1}, {Group: "SubsPlease", Rank: 2}}
	case 2:
		gp = []store.GroupPriority{{Group: "SubsPlease", Rank: 1}, {Group: "Erai-raws", Rank: 2}, {Group: "ASW", Rank: 1, SeriesID: sid}}
	default:
		gp = []store.GroupPriority{{Group: "SubsPlease", Rank: 1}, {Group: "Erai-raws", Rank: 2}}
	}
	rl, err := rules.New(nil, gp, rules.DefaultRanking([]string{"1080p"}))
	if err != nil {
		t.Fatal(err)
	}
	pl := &Planner{rules: rl, opts: Options{BatchMinCoverage: poPick(r, []float64{0.7, 0.7, 0.5, 1}),
		BatchMaxGroupRank: poPick(r, []int{0, 0, 1, 2})}}
	pl.opts.defaults()

	var cands []rules.Candidate
	var res []rules.Result
	dl := map[string]store.DownloadState{}
	for k := range 1 + r.IntN(12) {
		c := rules.Candidate{Series: series}
		c.Info.Group = poPick(r, []string{"SubsPlease", "Erai-raws", "ASW", "", "subsplease"})
		ep := 1 + r.IntN(hi)
		var info *release.Episodes
		switch r.IntN(10) {
		case 0, 1, 2, 3:
			info = &release.Episodes{First: float64(ep), Last: float64(ep)}
		case 4, 5:
			to := min(hi+r.IntN(2), ep+r.IntN(12))
			info = &release.Episodes{First: float64(ep), Last: float64(to)}
			c.Info.IsBatch = true
		case 6:
			c.Info.IsBatch = true
		case 7:
			info = &release.Episodes{First: float64(ep) + 0.5, Last: float64(ep) + 0.5}
		case 8:
			info = &release.Episodes{First: float64(ep), Last: float64(ep + 1)}
		}
		c.Info.Episodes = info
		c.Match = recognition.Match{SeriesID: sid, Identified: r.IntN(8) > 0, Confidence: poPick(r, []float64{0.95, 0.8, 0.4})}
		if !c.Match.Identified {
			c.Match.Confidence = 0.4
		}
		switch r.IntN(6) {
		case 0:
		case 1:
			if info != nil {
				c.Match.Episodes = &release.Episodes{First: info.First + 12, Last: info.Last + 12}
			}
		default:
			if info != nil {
				cp := *info
				c.Match.Episodes = &cp
			}
		}
		c.Release = source.Release{Source: "fake", InfoHash: fmt.Sprintf("%040x", uint64(k)*0x9e3779b9+uint64(r.IntN(3))),
			Title: fmt.Sprintf("[%s] Show %d cand %d", c.Info.Group, i, k), Seeders: poPick(r, []int{0, 10, 10, 50})}
		cands = append(cands, c)
		res = append(res, rules.Result{Bucket: rules.BucketOf(&c), Accepted: r.IntN(7) > 0, Rank: 1 + r.IntN(3)})
		if r.IntN(8) == 0 {
			dl[c.Release.InfoHash] = poPick(r, []store.DownloadState{store.DownloadCompleted, store.DownloadFailed, store.DownloadQueued})
		}
	}
	for k := range res {
		if !res[k].Accepted {
			res[k].Rank = 0
		}
	}
	sel := pl.choose(tg, cands, res, dl)

	ambiguous := []any{}
	why := []any{}
	for _, idx := range slices.Sorted(func(yield func(int) bool) {
		for k := range sel.why {
			if !yield(k) {
				return
			}
		}
	}) {
		w := sel.why[idx]
		if poOverlapRe.MatchString(w) {
			eps, _ := episodesOf(&cands[idx], series)
			var titles []string
			for _, j := range slices.Sorted(func(yield func(int) bool) {
				for k := range sel.picked {
					if !yield(k) {
						return
					}
				}
			}) {
				for _, c := range sel.picks {
					if c.opt.idx == j && c.opt.batch && j != idx && poOverlaps(eps, c.opt.eps) {
						titles = append(titles, cands[j].Release.Title)
					}
				}
			}
			if fixed, ok := poFixOverlap(w, titles); ok {
				w = fixed
				ambiguous = append(ambiguous, map[string]any{"idx": idx, "titles": titles})
			}
		}
		why = append(why, map[string]any{"idx": idx, "why": w})
	}
	picks := []any{}
	for _, c := range sel.picks {
		picks = append(picks, map[string]any{"idx": c.opt.idx, "eps": poInts(c.opt.eps), "wanted": poInts(c.opt.wanted),
			"batch": c.opt.batch, "explicit": c.opt.explicit, "rank": c.opt.rank, "group": c.opt.group,
			"listed": c.opt.listed, "again": c.opt.again, "reason": c.reason})
	}
	sortedKeys := func(m map[int]bool) []int {
		out := []int{}
		for k, v := range m {
			if v {
				out = append(out, k)
			}
		}
		sort.Ints(out)
		return out
	}
	cj, rj := []any{}, []any{}
	for k, c := range cands {
		cj = append(cj, map[string]any{"infohash": c.Release.InfoHash, "title": c.Release.Title, "seeders": c.Release.Seeders,
			"info": map[string]any{"group": c.Info.Group, "episodes": poRange(c.Info.Episodes), "is_batch": c.Info.IsBatch},
			"match": map[string]any{"identified": c.Match.Identified, "confidence": c.Match.Confidence,
				"series_id": c.Match.SeriesID, "episodes": poRange(c.Match.Episodes)}})
		b := res[k].Bucket
		rj = append(rj, map[string]any{"accepted": res[k].Accepted, "rank": res[k].Rank, "bucket": map[string]any{
			"series_id": b.SeriesID, "has_episodes": b.HasEpisodes, "first": b.First, "last": b.Last, "batch": b.Batch}})
	}
	gj := []any{}
	for _, x := range gp {
		gj = append(gj, map[string]any{"group": x.Group, "rank": x.Rank, "series_id": x.SeriesID})
	}
	var eps any
	if n > 0 {
		eps = n
	}
	replace := []int{}
	for e := range tg.replace {
		replace = append(replace, e)
	}
	sort.Ints(replace)
	return map[string]any{"name": fmt.Sprintf("choose/%03d", i),
		"target": map[string]any{"series_id": sid, "airing_status": status, "episodes": eps, "wanted": tg.wanted,
			"requested": sortedKeys(tg.requested), "replace": replace, "gave_up": sortedKeys(tg.gaveUp)},
		"groups":     gj,
		"options":    map[string]any{"batch_min_coverage": pl.opts.BatchMinCoverage, "batch_max_group_rank": pl.opts.BatchMaxGroupRank},
		"candidates": cj, "results": rj, "downloads": dl,
		"want": map[string]any{"picks": picks, "covered": sortedKeys(sel.covered), "picked": sortedKeys(sel.picked), "why": why},
		"ambiguous": ambiguous}
}

// ---- GaveUp over generated downloads ----

func gaveUpCase(r *rand.Rand, i int) map[string]any {
	base := poNow
	var dls []store.Download
	dj := []any{}
	for k := range r.IntN(8) {
		d := store.Download{InfoHash: fmt.Sprintf("h%d", k),
			State: poPick(r, []store.DownloadState{store.DownloadFailed, store.DownloadRemoved, store.DownloadRemoved,
				store.DownloadCompleted, store.DownloadStalled, store.DownloadQueued}),
			Progress: poPick(r, []float64{0, 0, 0.3, 0.999, 1}), AddedAt: time.Unix(base+int64(r.IntN(10)-5)*3600, 0).UTC()}
		switch r.IntN(4) {
		case 0:
			d.Episodes = []int{1 + r.IntN(4), 3 + r.IntN(4)}
		case 1:
			from := 1 + r.IntN(4)
			to := from + r.IntN(3)
			d.EpFrom, d.EpTo = &from, &to
		case 2:
			ep := 1 + r.IntN(6)
			d.EpFrom, d.EpTo = &ep, &ep
		}
		dls = append(dls, d)
		dj = append(dj, map[string]any{"infohash": d.InfoHash, "state": string(d.State), "progress": d.Progress,
			"ep_from": d.EpFrom, "ep_to": d.EpTo, "episodes": d.Episodes, "added_at": d.AddedAt.Unix()})
	}
	var hist []store.EpisodeEvent
	hj := []any{}
	for range r.IntN(4) {
		ev := store.EpisodeEvent{Episode: 1 + r.IntN(6),
			To:    poPick(r, []store.EpisodeState{store.EpisodeWanted, store.EpisodeWanted, store.EpisodeDownloading, store.EpisodeSkipped}),
			Actor: poPick(r, []string{ledger.ActorUser, ledger.ActorUser, ledger.ActorDispatch, ledger.ActorList}),
			At:    time.Unix(base+int64(r.IntN(10)-5)*3600, 0).UTC()}
		hist = append(hist, ev)
		hj = append(hj, map[string]any{"episode": ev.Episode, "to": string(ev.To), "actor": ev.Actor, "at": ev.At.Unix()})
	}
	var eps []int
	for e := 1; e <= 6; e++ {
		if r.IntN(2) == 0 {
			eps = append(eps, e)
		}
	}
	dead := []bool{}
	for _, d := range dls {
		dead = append(dead, Dead(d))
	}
	return map[string]any{"name": fmt.Sprintf("gave_up/%03d", i), "downloads": dj, "history": hj, "eps": poInts(eps),
		"want": map[string]any{"dead": dead, "may_give_up": MayGiveUp(dls), "gave_up_episodes": poInts(GaveUpEpisodes(dls, hist, eps))}}
}

// ---- the oracle ----

func TestWriteStorePlannerOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	time.Local = time.UTC
	g := &poGen{t: t, textSeen: map[string]bool{}, titleKey: map[string]bool{}, epsKey: map[string]bool{}}
	g.tests(t)
	r := rand.New(rand.NewPCG(68, 81))
	for i := range 320 {
		g.grid(t, r, i)
	}

	// search_text: the Go test's inputs, every title of the worlds, and character soup.
	for _, s := range []string{"Re:Zero -Starting Life in Another World-", `"Oshi no Ko"`, "Fate/Zero (TV) | Remastered",
		"Kaguya-sama wa Kokurasetai", "  -  ", "", "+++", "-a -b +c", "[Oshi no Ko]", "a*b{c}d", "日本 (語)", "—dash"} {
		g.addText(s)
	}
	sr := rand.New(rand.NewPCG(68, 84))
	soup := []rune(`"|()[]{}*-+ :.,'!?aZ9日\t` + " 　é")
	for range 150 {
		var b strings.Builder
		for range sr.IntN(14) {
			b.WriteRune(soup[sr.IntN(len(soup))])
		}
		g.addText(b.String())
	}
	textRows := []any{}
	for _, s := range g.text {
		textRows = append(textRows, map[string]any{"in": s, "out": searchText(s)})
	}

	// episodes_of: fractional and inverted ranges.
	for k, x := range []struct {
		info, match *release.Episodes
		batch       bool
		n           *int
	}{
		{&release.Episodes{First: 6.5, Last: 6.5}, &release.Episodes{First: 6.5, Last: 6.5}, false, nil},
		{&release.Episodes{First: 1.5, Last: 3.5}, &release.Episodes{First: 1.5, Last: 3.5}, true, nil},
		{&release.Episodes{First: 5, Last: 3}, &release.Episodes{First: 5, Last: 3}, true, nil},
		{&release.Episodes{First: 1, Last: 6000}, &release.Episodes{First: 1, Last: 6000}, true, nil},
		{&release.Episodes{First: 0, Last: 0}, &release.Episodes{First: 0, Last: 0}, false, nil},
		{nil, nil, true, new(6000)},
		{nil, nil, true, new(5000)},
		{nil, nil, false, new(1)},
		{&release.Episodes{First: 2, Last: 2}, nil, false, new(1)},
	} {
		c := rules.Candidate{Release: source.Release{Title: fmt.Sprintf("edge %d", k)},
			Info: release.Info{Episodes: x.info, IsBatch: x.batch}, Match: recognition.Match{Episodes: x.match}}
		g.addEpisodes("edge", &c, &store.Series{Episodes: x.n})
	}

	cr := rand.New(rand.NewPCG(68, 82))
	chooseRows := []any{}
	for i := range 300 {
		chooseRows = append(chooseRows, g.chooseCase(t, cr, i))
	}
	gr := rand.New(rand.NewPCG(68, 83))
	gaveRows := []any{}
	for i := range 200 {
		gaveRows = append(gaveRows, gaveUpCase(gr, i))
	}

	var buf strings.Builder
	section := func(key string, rows []any, last bool) {
		buf.WriteString(`"` + key + `": [` + "\n")
		for i, c := range rows {
			buf.Write(poRaw(t, c))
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
	buf.WriteString(`{"masked": [], "extra_tables": ["search_state"],` + "\n")
	section("cases", g.cases, false)
	section("search_text", textRows, false)
	section("search_titles", g.titles, false)
	section("episodes_of", g.eps, false)
	section("choose", chooseRows, false)
	section("gave_up", gaveRows, true)
	buf.WriteString("}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	picks, errs, amb := 0, 0, 0
	for _, c := range g.cases {
		w := c.(map[string]any)["want"].(map[string]any)
		if w["error"] != "" {
			errs++
		}
		if res, ok := w["result"].(map[string]any); ok && len(res["picks"].([]any)) > 0 {
			picks++
		}
		amb += len(w["ambiguous"].([]any))
	}
	t.Logf("%d plan cases (%d with picks, %d errors, %d ambiguous reasons), %d search_text, %d search_titles, %d episodes_of, %d choose, %d gave_up",
		len(g.cases), picks, errs, amb, len(textRows), len(g.titles), len(g.eps), len(chooseRows), len(gaveRows))
}
