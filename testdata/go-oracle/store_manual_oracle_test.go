// SPDX-License-Identifier: GPL-3.0-or-later

package manual

// Writes the Go oracle for mimamori-desktop's port of the manual search (step 8): a search
// the user types against the source, the results judged and ranked, and the selection of the
// best non-overlapping picks. The grab (GrabWith, grab, Retry, dispatch, approvals, the
// client, diskguard) and the preview ID/owner/TTL machinery are not covered.
//
// Coverage, by call.fn:
//   - "search": planner.Planner.Search (query texts, the ManualQueries cap, dedup by info
//     hash, source errors, the fallback source); want.source_calls records every query each
//     fake source received.
//   - "judge": planner.Planner.Judge (identification, SetReleaseMatch into releases, Have/Held
//     from episode_state, Tracked from downloads, the rules verdicts, the hitLess order) and
//     planner.ManualPick of every hit (want.picks, in the order of the hits).
//   - "select_hits": Judge, then planner.Planner.SelectHits over the hits named by call.hits
//     (info hashes, in that order) with call.wanted; result: the picked info hashes, sorted.
//   - "stored_json": json.Marshal of a planner.StoredSearch (the kv_cache value) and whether
//     Unmarshal + Marshal gives the same text.
//   - "service_search" / "service_last": manual.Service.Search and Last with the kv_cache
//     entry "manual:search:<series id>" (1 h TTL) and the engines planner() rebuilds from the
//     store (rules.Seed with call.config.preferences, then rules.Load; a recognition engine
//     with the embedded anime-relations, Editor.Reload from the store; the fallback only
//     when call.config.anime_tosho is true).
//   - "plan_filter": the hit filter of Grabber.Plan up to the preview: Last (Search when
//     there is none), the hits with verdict "picked", grabbable and wantsAny(asked) (or the
//     one of call.info_hash), Grabber.selected when more than one, plannedOf, the uncovered
//     episodes and the no-picks conflict text.
//
// Cases: every test of internal/planner/manual_test.go (chained calls on one store), the
// test of internal/manual/preview_select_test.go, fixed edge cases, and a generated grid
// (math/rand/v2 PCG(80, 8), 200 worlds). internal/manual/mode_test.go only covers GrabWith
// and is left out.
//
// Engines: every engine comes from the seed alone. Planner-level calls (search, judge,
// select_hits) build the recognition engine like the service (NewEngine with no options,
// Editor.Reload) and the rules engine with rules.Load(store, call.preferences) and no Seed;
// service calls and plan_filter go through Service.planner() with config.Defaults() and
// call.config. Planner options: call.options (manual_queries, category, filter,
// result_cap; zero takes the default); call.sources[0] is the primary, call.sources[1] the
// fallback.
//
// Fake sources: Name is source.name; Search records the query, fails with source.errors[text]
// (the text of source.ErrBlocked fails with ErrBlocked itself), else returns
// source.answers[text] or, for a text not there, source.any; before returning it upserts
// every release as the nyaa source does (store.Release from the fields, PubDate when not
// zero) with now = call.now, info hash as given.
//
// Clock: call.now is the planner's and service's Now (UTC). Nothing is masked: CacheSet
// writes the wall clock plus 1 h into kv_cache.expires_at and rules.Seed writes the wall
// clock into settings.updated_at; each such value written during a call is shown as
// call.now + 3600 and call.now (in want.tables and in the seed of a later chained case).
// Seeded cache rows expire at null, 1000 (past) or 4102444800 (2100), so Go's wall-clock
// check and a port's check against call.now agree. Rules blocked "on <date>" use UTC.
//
// JSON shape (testdata/go-oracle/README.md, store oracle shape):
// {"masked": [], "cases": [{"name", "seed": {table: [row]}, "call": {"fn", ...},
// "want": {"result", "error", "source_calls": {name: [query]}, "picks": [pick],
// "tables": {table: [row]}}}]}, one case per line.
//
// Needs storedump_oracle_test.go next to it (package manual). Run:
// ORACLE_OUT=/path/store_manual.json go test ./internal/manual -run TestWriteStoreManualOracle -count=1

import (
	"context"
	"crypto/sha1"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/library"
	"github.com/Pnakoryn/mimamori/internal/planner"
	"github.com/Pnakoryn/mimamori/internal/recognition"
	"github.com/Pnakoryn/mimamori/internal/release"
	"github.com/Pnakoryn/mimamori/internal/rules"
	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

const (
	mmNow  int64 = 1792411200 // 2026-10-19T12:00:00Z
	mmBase int64 = 1767225600 // 2026-01-01T00:00:00Z: every seeded timestamp
	mmGiB        = int64(1) << 30
)

func mmTime(u int64) time.Time { return time.Unix(u, 0).UTC() }

// ---- encodings ----

type mmRel struct {
	Source    string `json:"source"`
	InfoHash  string `json:"info_hash"`
	Title     string `json:"title"`
	Link      string `json:"link"`
	ViewURL   string `json:"view_url"`
	Category  string `json:"category"`
	Size      int64  `json:"size"`
	Seeders   int    `json:"seeders"`
	Leechers  int    `json:"leechers"`
	Downloads int    `json:"downloads"`
	Trusted   bool   `json:"trusted"`
	Remake    bool   `json:"remake"`
	PubDate   *int64 `json:"pub_date"` // unix seconds, null for Go's zero time
}

func mmRelOut(r source.Release) mmRel {
	o := mmRel{r.Source, r.InfoHash, r.Title, r.Link, r.ViewURL, r.Category, r.Size, r.Seeders, r.Leechers,
		r.Downloads, r.Trusted, r.Remake, nil}
	if !r.PubDate.IsZero() {
		u := r.PubDate.Unix()
		o.PubDate = &u
	}
	return o
}

func mmRels(rs []source.Release) []mmRel {
	out := []mmRel{}
	for _, r := range rs {
		out = append(out, mmRelOut(r))
	}
	return out
}

type mmInfo struct {
	Title        string      `json:"title"`
	AltTitles    []string    `json:"alt_titles"`
	Group        string      `json:"group"`
	Season       int         `json:"season"`
	S00          bool        `json:"s00"`
	Part         int         `json:"part"`
	Episodes     *[2]float64 `json:"episodes"`
	EpisodeTitle string      `json:"episode_title"`
	EpisodeAlt   float64     `json:"episode_alt"`
	Version      int         `json:"version"`
	Resolution   int         `json:"resolution"`
	VideoTerms   []string    `json:"video_terms"`
	Audio        string      `json:"audio"`
	DubLanguage  string      `json:"dub_language"`
	Subs         string      `json:"subs"`
	Codec        string      `json:"codec"`
	BitDepth     int         `json:"bit_depth"`
	Source       string      `json:"source"`
	Recording    string      `json:"recording"`
	Type         string      `json:"type"`
	Year         int         `json:"year"`
	Checksum     string      `json:"checksum"`
	Extension    string      `json:"extension"`
	IsBatch      bool        `json:"is_batch"`
}

func mmEps(e *release.Episodes) *[2]float64 {
	if e == nil {
		return nil
	}
	return &[2]float64{e.First, e.Last}
}

func mmNonNil[T any](s []T) []T {
	if s == nil {
		return []T{}
	}
	return s
}

func mmInfoOut(in release.Info) mmInfo {
	return mmInfo{in.Title, mmNonNil(in.AltTitles), in.Group, in.Season, in.S00, in.Part, mmEps(in.Episodes),
		in.EpisodeTitle, in.EpisodeAlt, in.Version, in.Resolution, mmNonNil(in.VideoTerms), in.Audio.String(),
		in.DubLanguage, in.Subs.String(), in.Codec.String(), in.BitDepth, in.Source.String(), in.Recording,
		in.Type.String(), in.Year, in.Checksum, in.Extension, in.IsBatch}
}

type mmAlt struct {
	SeriesID   int64   `json:"series_id"`
	Confidence float64 `json:"confidence"`
	Method     string  `json:"method"`
	Title      string  `json:"title"`
}

type mmMatch struct {
	SeriesID     int64       `json:"series_id"`
	Episodes     *[2]float64 `json:"episodes"`
	Confidence   float64     `json:"confidence"` // rounded to 9 decimals
	Method       string      `json:"method"`
	Title        string      `json:"title"`
	Redirected   bool        `json:"redirected"`
	Ignored      bool        `json:"ignored"`
	Identified   bool        `json:"identified"`
	Notes        []string    `json:"notes"`
	Alternatives []mmAlt     `json:"alternatives"`
	Tied         []int64     `json:"tied"`
}

func mmRound(f float64) float64 { return math.Round(f*1e9) / 1e9 }

func mmMatchOut(m recognition.Match) mmMatch {
	o := mmMatch{SeriesID: m.SeriesID, Episodes: mmEps(m.Episodes), Confidence: mmRound(m.Confidence),
		Method: string(m.Method), Title: m.Title, Redirected: m.Redirected, Ignored: m.Ignored,
		Identified: m.Identified, Notes: mmNonNil(m.Notes), Alternatives: []mmAlt{}, Tied: mmNonNil(m.Tied)}
	for _, a := range m.Alternatives {
		o.Alternatives = append(o.Alternatives, mmAlt{a.SeriesID, mmRound(a.Confidence), string(a.Method), a.Title})
	}
	return o
}

type mmQuery struct {
	Text     string `json:"text"`
	Category string `json:"category"`
	Filter   int    `json:"filter"`
	User     string `json:"user"`
	Season   int    `json:"season"`
	Episode  int    `json:"episode"`
}

func mmQueryOut(q source.Query) mmQuery {
	return mmQuery{q.Text, q.Category, q.Filter, q.User, q.Season, q.Episode}
}

type mmQueryLog struct {
	Purpose   string  `json:"purpose"`
	SeriesID  int64   `json:"series_id"`
	Query     mmQuery `json:"query"`
	Source    string  `json:"source"`
	Fallback  bool    `json:"fallback"`
	Results   int     `json:"results"`
	Truncated bool    `json:"truncated"`
	Err       string  `json:"err"`
}

func mmLogs(qs []planner.QueryLog) []mmQueryLog {
	out := []mmQueryLog{}
	for _, q := range qs {
		out = append(out, mmQueryLog{string(q.Purpose), q.SeriesID, mmQueryOut(q.Query), q.Source, q.Fallback,
			q.Results, q.Truncated, q.Err})
	}
	return out
}

func mmLogsIn(qs []mmQueryLog) []planner.QueryLog {
	var out []planner.QueryLog
	for _, q := range qs {
		out = append(out, planner.QueryLog{Purpose: planner.Purpose(q.Purpose), SeriesID: q.SeriesID,
			Query: source.Query{Text: q.Query.Text, Category: q.Query.Category, Filter: q.Query.Filter,
				User: q.Query.User, Season: q.Query.Season, Episode: q.Query.Episode},
			Source: q.Source, Fallback: q.Fallback, Results: q.Results, Truncated: q.Truncated, Err: q.Err})
	}
	return out
}

// mmStored is a planner.StoredSearch. Null lists and a null sources map stand for Go's nil.
type mmStored struct {
	SeriesID int64               `json:"series_id"`
	At       string              `json:"at"` // RFC 3339, UTC
	AtUnix   int64               `json:"at_unix"`
	Text     string              `json:"text"`
	Queries  []mmQueryLog        `json:"queries"`
	Errors   []string            `json:"errors"`
	Releases []mmRel             `json:"releases"`
	Sources  map[string][]string `json:"sources"`
}

func mmStoredOut(ss *planner.StoredSearch) mmStored {
	o := mmStored{SeriesID: ss.SeriesID, At: ss.At.UTC().Format(time.RFC3339Nano), AtUnix: ss.At.Unix(),
		Text: ss.Text, Errors: ss.Errors, Sources: ss.Sources}
	if ss.Queries != nil {
		o.Queries = mmLogs(ss.Queries)
	}
	if ss.Releases != nil {
		o.Releases = mmRels(ss.Releases)
	}
	return o
}

type mmHeld struct {
	Episode int    `json:"episode"`
	State   string `json:"state"`
	Reason  string `json:"reason"`
}

type mmHit struct {
	Release        mmRel    `json:"release"`
	Info           mmInfo   `json:"info"`
	Match          mmMatch  `json:"match"`
	Sources        []string `json:"sources"`
	Relation       string   `json:"relation"`
	OtherID        int64    `json:"other_id"`
	OtherTitle     string   `json:"other_title"`
	Accepted       bool     `json:"accepted"`
	Rank           int      `json:"rank"`
	Of             int      `json:"of"`
	Verdict        string   `json:"verdict"`
	Reasons        []string `json:"reasons"`
	Episodes       []int    `json:"episodes"`
	NameEpisodes   []int    `json:"name_episodes"`
	Batch          bool     `json:"batch"`
	Have           []int    `json:"have"`
	Held           []mmHeld `json:"held"`
	Tracked        string   `json:"tracked"`
	NotLockedGroup bool     `json:"not_locked_group"`
	Grabbable      bool     `json:"grabbable"`
}

func mmHitOut(h *planner.Hit) mmHit {
	o := mmHit{Release: mmRelOut(h.Release), Info: mmInfoOut(h.Info), Match: mmMatchOut(h.Match),
		Sources: mmNonNil(h.Sources), Relation: string(h.Relation), OtherID: h.OtherID, OtherTitle: h.OtherTitle,
		Accepted: h.Accepted, Rank: h.Rank, Of: h.Of, Verdict: h.Verdict, Reasons: mmNonNil(h.Reasons),
		Episodes: mmNonNil(h.Episodes), NameEpisodes: mmNonNil(h.NameEpisodes), Batch: h.Batch,
		Have: mmNonNil(h.Have), Held: []mmHeld{}, Tracked: string(h.Tracked), NotLockedGroup: h.NotLockedGroup,
		Grabbable: h.Grabbable()}
	for _, he := range h.Held {
		o.Held = append(o.Held, mmHeld{he.Episode, string(he.State), he.Reason})
	}
	return o
}

type mmResult struct {
	SeriesID    int64        `json:"series_id"`
	SeriesTitle string       `json:"series_title"`
	At          string       `json:"at"`
	AtUnix      int64        `json:"at_unix"`
	Text        string       `json:"text"`
	Queries     []mmQueryLog `json:"queries"`
	Errors      []string     `json:"errors"`
	Hits        []mmHit      `json:"hits"`
}

func mmResultOut(r *planner.ManualResult) mmResult {
	o := mmResult{SeriesID: r.SeriesID, SeriesTitle: r.SeriesTitle, At: r.At.UTC().Format(time.RFC3339Nano),
		AtUnix: r.At.Unix(), Text: r.Text, Queries: mmLogs(r.Queries), Errors: mmNonNil(r.Errors), Hits: []mmHit{}}
	for i := range r.Hits {
		o.Hits = append(o.Hits, mmHitOut(&r.Hits[i]))
	}
	return o
}

type mmPick struct {
	SeriesID    int64    `json:"series_id"`
	SeriesTitle string   `json:"series_title"`
	Episodes    []int    `json:"episodes"`
	Batch       bool     `json:"batch"`
	Release     mmRel    `json:"release"`
	Info        mmInfo   `json:"info"`
	Match       mmMatch  `json:"match"`
	Reasons     []string `json:"reasons"`
}

func mmPicks(r *planner.ManualResult) []mmPick {
	out := []mmPick{}
	for i := range r.Hits {
		p := planner.ManualPick(r.SeriesTitle, r.SeriesID, &r.Hits[i])
		out = append(out, mmPick{p.SeriesID, p.SeriesTitle, mmNonNil(p.Episodes), p.Batch, mmRelOut(p.Release),
			mmInfoOut(p.Info), mmMatchOut(p.Match), mmNonNil(p.Reasons)})
	}
	return out
}

func mmPrefsOut(p config.Preferences) map[string]any {
	return map[string]any{"groups": mmNonNil(p.Groups), "resolution": mmNonNil(p.Resolution)}
}

// ---- the fake source ----

type mmSource struct {
	name    string
	answers map[string][]source.Release
	any     []source.Release
	errs    map[string]string
	st      *store.Store
	now     int64
	calls   []mmQuery
}

func (f *mmSource) Name() string { return f.name }

func (f *mmSource) Search(ctx context.Context, q source.Query) ([]source.Release, error) {
	f.calls = append(f.calls, mmQueryOut(q))
	if msg, ok := f.errs[q.Text]; ok {
		if msg == source.ErrBlocked.Error() {
			return nil, source.ErrBlocked
		}
		return nil, errors.New(msg)
	}
	rels, ok := f.answers[q.Text]
	if !ok {
		rels = f.any
	}
	for _, r := range rels { // as nyaa's persist does
		sr := store.Release{InfoHash: r.InfoHash, Source: r.Source, Title: r.Title, Link: r.Link, ViewURL: r.ViewURL,
			Size: r.Size, Seeders: r.Seeders, Leechers: r.Leechers, Trusted: r.Trusted, Remake: r.Remake}
		if !r.PubDate.IsZero() {
			t := r.PubDate
			sr.PubDate = &t
		}
		if err := f.st.UpsertRelease(ctx, sr, mmTime(f.now)); err != nil {
			return nil, err
		}
	}
	return slices.Clone(rels), nil
}

func (f *mmSource) json() map[string]any {
	ans := map[string][]mmRel{}
	for k, v := range f.answers {
		ans[k] = mmRels(v)
	}
	var anyRels []mmRel
	if f.any != nil {
		anyRels = mmRels(f.any)
	}
	errs := map[string]string{}
	for k, v := range f.errs {
		errs[k] = v
	}
	return map[string]any{"name": f.name, "answers": ans, "any": anyRels, "errors": errs}
}

// ---- releases ----

func mmHash(s string) string {
	h := sha1.Sum([]byte(s))
	return hex.EncodeToString(h[:])
}

func mmRelease(src, title string, eps int, seeders int) source.Release {
	return source.Release{Source: src, InfoHash: mmHash(title), Title: title, Size: int64(eps) * mmGiB / 2,
		Seeders: seeders, Category: "1_2", Link: "https://nyaa.si/download/" + mmHash(title)[:8] + ".torrent",
		ViewURL: "https://nyaa.si/view/" + mmHash(title)[:8]}
}

func mmSingle(src, group, title string, ep, res int) source.Release {
	return mmRelease(src, fmt.Sprintf("[%s] %s - %02d (%dp) [%08X].mkv", group, title, ep, res, ep*res), 1, 50)
}

func mmBatch(src, group, title string, from, to, res int) source.Release {
	return mmRelease(src, fmt.Sprintf("[%s] %s (%02d-%02d) (%dp) [Batch]", group, title, from, to, res), to-from+1, 30)
}

// ---- worlds ----

type mmShow struct {
	id                      int64
	romaji, english, native string
	status                  string
	episodes                int // 0: unknown
	year                    int
	nextAiring              int
	synonyms, aliases       []string
	queries                 []string
}

type mmEpState struct {
	series int64
	ep     int
	state  string
	reason string
}

type mmDl struct {
	hash   string
	series int64
	state  string
}

type mmLock struct {
	series        int64
	group, origin string
}

type mmBlock struct {
	series      int64
	hash, title string
}

type mmCache struct {
	key, value string
	expires    any // nil or int64
}

type mmWorld struct {
	shows    []mmShow
	eps      []mmEpState
	dls      []mmDl
	unseeded bool
	prefs    config.Preferences
	scoped   []store.GroupPriority // group_priority rows with a series scope
	locks    []mmLock
	blocked  []mmBlock
	rules    []store.Rule // added after the seeded ones
	pins     []store.Pin
	ignores  []store.IgnorePattern
	cache    []mmCache
	releases []source.Release // releases rows stored before
}

var (
	mmFrieren = mmShow{id: 1, romaji: "Sousou no Frieren", english: "Frieren: Beyond Journey's End", status: "RELEASING",
		episodes: 28, year: 2023, nextAiring: 28}
	mmBocchi  = mmShow{id: 2, romaji: "Bocchi the Rock!", status: "FINISHED", episodes: 12, year: 2022, synonyms: []string{"BTR"}}
	mmSpy     = mmShow{id: 3, romaji: "Spy x Family", status: "FINISHED", episodes: 12, year: 2022}
	mmObscure = mmShow{id: 4, romaji: "Kono Anime wa Dare mo Shiranai", english: "Nobody Knows This Anime",
		status: "FINISHED", episodes: 12, year: 2023, synonyms: []string{"Dare Shira", "KonoDare", "誰も知らない"}}
	mmPrefs = config.Preferences{Groups: []string{"SubsPlease", "Erai-raws"}, Resolution: []string{"1080p", "720p"}}
)

type mmState struct {
	st   *store.Store
	dir  string
	pins map[string][2]int64 // "kv_cache|key" or "settings|key": Go's wall-clock value, pinned value
}

func (w mmWorld) build(t *testing.T) *mmState {
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	title := func(id int64, text string, kind store.TitleKind) {
		must(st.UpsertTitle(ctx, store.SeriesTitle{SeriesID: id, Title: text, Kind: kind,
			Normalized: recognition.Normalize(text, recognition.LevelFull)}))
	}
	for _, s := range w.shows {
		sr := store.Series{ID: s.id, TitleRomaji: s.romaji, TitleEnglish: s.english, TitleNative: s.native,
			Format: "TV", AiringStatus: s.status, Monitored: true, ListStatus: "CURRENT"}
		if s.episodes > 0 {
			n := s.episodes
			sr.Episodes = &n
		}
		if s.year > 0 {
			y := s.year
			sr.SeasonYear = &y
		}
		if s.nextAiring > 0 {
			n := s.nextAiring
			sr.NextAiringEp = &n
		}
		must(st.UpsertSeries(ctx, sr))
		for _, m := range []string{s.romaji, s.english, s.native} {
			if m != "" {
				title(s.id, m, store.TitleMain)
			}
		}
		for _, syn := range s.synonyms {
			title(s.id, syn, store.TitleSynonym)
		}
		for _, a := range s.aliases {
			title(s.id, a, store.TitleUser)
		}
		for _, q := range s.queries {
			must(st.AddSeriesQuery(ctx, s.id, q))
		}
	}
	if !w.unseeded {
		if _, err := rules.Seed(ctx, st, w.prefs); err != nil {
			t.Fatal(err)
		}
	}
	for _, r := range w.rules {
		if _, err := st.CreateRule(ctx, r); err != nil {
			t.Fatal(err)
		}
	}
	for _, r := range w.releases {
		sr := store.Release{InfoHash: r.InfoHash, Source: r.Source, Title: r.Title, Link: r.Link, ViewURL: r.ViewURL,
			Size: r.Size, Seeders: r.Seeders, Leechers: r.Leechers, Trusted: r.Trusted, Remake: r.Remake}
		must(st.UpsertRelease(ctx, sr, mmTime(mmBase)))
	}
	mmExec(t, dir, func(db *sql.DB) {
		for _, g := range w.scoped {
			mmSQL(t, db, `INSERT INTO group_priority (group_name, rank, scope_series_id) VALUES (?, ?, ?)`,
				g.Group, g.Rank, g.SeriesID)
		}
		for _, l := range w.locks {
			mmSQL(t, db, `INSERT INTO series_group_lock (series_id, group_name, origin, updated_at) VALUES (?, ?, ?, ?)`,
				l.series, l.group, l.origin, mmBase)
		}
		for _, b := range w.blocked {
			mmSQL(t, db, `INSERT INTO blocked_releases (series_id, infohash, title, blocked_at, blocked_by) VALUES (?, ?, ?, ?, 'user')`,
				b.series, b.hash, b.title, mmBase+43200)
		}
		for _, p := range w.pins {
			mmSQL(t, db, `INSERT INTO pins (kind, key, series_id, created_at) VALUES (?, ?, ?, ?)`,
				p.Kind, p.Key, p.SeriesID, mmBase)
		}
		for _, ig := range w.ignores {
			mmSQL(t, db, `INSERT INTO ignore_patterns (series_id, pattern) VALUES (?, ?)`, ig.SeriesID, ig.Pattern)
		}
		for i, d := range w.dls {
			mmSQL(t, db, `INSERT INTO downloads (infohash, series_id, state, added_at) VALUES (?, ?, ?, ?)`,
				d.hash, d.series, d.state, mmBase+int64(i))
		}
		for _, e := range w.eps {
			mmSQL(t, db, `INSERT INTO episode_state (series_id, episode, state, actor, reason, updated_at) VALUES (?, ?, ?, 'user', ?, ?)`,
				e.series, e.ep, e.state, e.reason, mmBase)
		}
		for _, c := range w.cache {
			mmSQL(t, db, `INSERT INTO kv_cache (key, value, expires_at) VALUES (?, ?, ?)`, c.key, []byte(c.value), c.expires)
		}
		mmSQL(t, db, `UPDATE series SET updated_at = ?`, mmBase)
		mmSQL(t, db, `UPDATE settings SET updated_at = ?`, mmBase)
	})
	return &mmState{st: st, dir: dir, pins: map[string][2]int64{}}
}

func mmExec(t *testing.T, dir string, f func(db *sql.DB)) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	f(db)
}

func mmSQL(t *testing.T, db *sql.DB, q string, args ...any) {
	t.Helper()
	if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

// dump is sdDump with the wall-clock values a call wrote replaced by the pinned ones.
func (s *mmState) dump(t *testing.T) map[string][]sdRow {
	t.Helper()
	d := sdDump(t, s.dir)
	pin := func(tbl, col string) {
		for _, row := range d[tbl] {
			p, ok := s.pins[tbl+"|"+row["key"].(string)]
			if v, isInt := row[col].(int64); ok && isInt && v == p[0] {
				row[col] = p[1]
			}
		}
		sort.Slice(d[tbl], func(i, j int) bool { return sdKey(t, d[tbl][i]) < sdKey(t, d[tbl][j]) })
	}
	pin("kv_cache", "expires_at")
	pin("settings", "updated_at")
	return d
}

// pinWall records the values a call wrote from the wall clock between w0 and w1: the
// cache entry when the call wrote one (a Service.Search that succeeded; a value in range
// may be one an earlier call wrote in the same second), the settings rules.Seed wrote
// (once per store).
func (s *mmState) pinWall(t *testing.T, w0, w1, now int64, wroteCache bool) {
	t.Helper()
	mmExec(t, s.dir, func(db *sql.DB) {
		scan := func(q string, lo, hi, pinned int64, prefix string) {
			if prefix == "kv_cache|" && !wroteCache {
				return
			}
			rows, err := db.QueryContext(context.Background(), q, lo, hi)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = rows.Close() }()
			for rows.Next() {
				var k string
				var v int64
				if err := rows.Scan(&k, &v); err != nil {
					t.Fatal(err)
				}
				if p, ok := s.pins[prefix+k]; ok && prefix == "settings|" && p[0] == v {
					continue // seeded by an earlier call
				}
				s.pins[prefix+k] = [2]int64{v, pinned}
			}
		}
		ttl := int64(storedTTL / time.Second)
		scan(`SELECT key, expires_at FROM kv_cache WHERE expires_at BETWEEN ? AND ?`, w0+ttl, w1+ttl, now+ttl, "kv_cache|")
		scan(`SELECT key, updated_at FROM settings WHERE updated_at BETWEEN ? AND ?`, w0, w1, now, "settings|")
	})
}

// ---- calls ----

type mmWant struct {
	Result      any                  `json:"result"`
	Error       string               `json:"error,omitempty"`
	SourceCalls map[string][]mmQuery `json:"source_calls,omitempty"`
	Picks       []mmPick             `json:"picks,omitempty"`
	Tables      map[string][]sdRow   `json:"tables"`
}

type mmCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want mmWant             `json:"want"`
}

type mmOpts struct {
	manualQueries, filter, resultCap int
	category                         string
}

func (o mmOpts) json() map[string]any {
	return map[string]any{"manual_queries": o.manualQueries, "category": o.category, "filter": o.filter,
		"result_cap": o.resultCap}
}

type mmGen struct {
	t     *testing.T
	cases []mmCase
	wrote bool // the running call's Service.Search wrote the cache entry
}

// run records one call on s: the seed before, what run returns, the tables after.
func (g *mmGen) run(name string, s *mmState, now int64, call map[string]any, srcs []*mmSource,
	run func(ctx context.Context) (any, []mmPick, error)) {
	t := g.t
	t.Helper()
	for _, src := range srcs {
		src.st, src.now, src.calls = s.st, now, nil
	}
	seed := s.dump(t)
	call["now"] = now
	if len(srcs) > 0 || call["sources"] != nil {
		js := []map[string]any{}
		for _, src := range srcs {
			js = append(js, src.json())
		}
		call["sources"] = js
	}
	w0 := time.Now().Unix()
	g.wrote = false
	res, picks, err := run(context.Background())
	w1 := time.Now().Unix()
	s.pinWall(t, w0, w1, now, g.wrote)
	want := mmWant{Result: res, Picks: picks}
	if err != nil {
		want.Error, want.Result, want.Picks = err.Error(), nil, nil
	}
	if len(srcs) > 0 {
		want.SourceCalls = map[string][]mmQuery{}
		for _, src := range srcs {
			want.SourceCalls[src.name] = mmNonNil(append(want.SourceCalls[src.name], src.calls...))
		}
	}
	want.Tables = sdChanged(t, seed, s.dump(t))
	g.cases = append(g.cases, mmCase{Name: name, Seed: seed, Call: call, Want: want})
}

// engines builds a planner as the planner-level calls do: recognition from the store,
// rules.Load with prefs (no Seed).
func mmPlanner(ctx context.Context, st *store.Store, prefs config.Preferences, o mmOpts, now int64,
	srcs []*mmSource) (*planner.Planner, error) {
	eng := recognition.NewEngine(recognition.Options{})
	if err := (&recognition.Editor{Store: st, Engine: eng}).Reload(ctx); err != nil {
		return nil, err
	}
	re, err := rules.Load(ctx, st, prefs)
	if err != nil {
		return nil, err
	}
	opts := planner.Options{ManualQueries: o.manualQueries, Category: o.category, Filter: o.filter,
		ResultCap: o.resultCap, Now: func() time.Time { return mmTime(now) }}
	if len(srcs) > 1 {
		opts.Fallback = srcs[1]
	}
	var primary source.Source
	if len(srcs) > 0 {
		primary = srcs[0]
	}
	return planner.New(st, primary, eng, re, opts), nil
}

func (g *mmGen) search(name string, s *mmState, now int64, prefs config.Preferences, o mmOpts, id int64,
	text string, srcs ...*mmSource) *planner.StoredSearch {
	var out *planner.StoredSearch
	call := map[string]any{"fn": "search", "series_id": id, "text": text, "preferences": mmPrefsOut(prefs),
		"options": o.json()}
	g.run(name, s, now, call, srcs, func(ctx context.Context) (any, []mmPick, error) {
		pl, err := mmPlanner(ctx, s.st, prefs, o, now, srcs)
		if err != nil {
			return nil, nil, err
		}
		ss, err := pl.Search(ctx, id, text)
		if err != nil {
			return nil, nil, err
		}
		out = ss
		return mmStoredOut(ss), nil, nil
	})
	return out
}

func (g *mmGen) judge(name string, s *mmState, now int64, prefs config.Preferences, ss *planner.StoredSearch) {
	call := map[string]any{"fn": "judge", "stored": mmStoredOut(ss), "preferences": mmPrefsOut(prefs)}
	g.run(name, s, now, call, nil, func(ctx context.Context) (any, []mmPick, error) {
		pl, err := mmPlanner(ctx, s.st, prefs, mmOpts{}, now, nil)
		if err != nil {
			return nil, nil, err
		}
		res, err := pl.Judge(ctx, ss)
		if err != nil {
			return nil, nil, err
		}
		return mmResultOut(res), mmPicks(res), nil
	})
}

// selectHits judges ss, then selects among the hits that pick chooses (their info hashes go
// into call.hits).
func (g *mmGen) selectHits(name string, s *mmState, now int64, prefs config.Preferences, ss *planner.StoredSearch,
	wanted []int, pick func(hits []planner.Hit) []string) {
	ctx := context.Background()
	pl, err := mmPlanner(ctx, s.st, prefs, mmOpts{}, now, nil)
	if err != nil {
		g.t.Fatal(err)
	}
	var hashes []string
	if pre, err := pl.Judge(ctx, ss); err == nil { // only to choose call.hits; the recorded call judges again
		hashes = pick(pre.Hits)
	}
	hashes = mmNonNil(hashes)
	call := map[string]any{"fn": "select_hits", "series_id": ss.SeriesID, "stored": mmStoredOut(ss),
		"preferences": mmPrefsOut(prefs), "hits": hashes, "wanted": mmNonNil(wanted)}
	g.run(name, s, now, call, nil, func(ctx context.Context) (any, []mmPick, error) {
		pl, err := mmPlanner(ctx, s.st, prefs, mmOpts{}, now, nil)
		if err != nil {
			return nil, nil, err
		}
		res, err := pl.Judge(ctx, ss)
		if err != nil {
			return nil, nil, err
		}
		var hits []*planner.Hit
		for _, h := range hashes {
			for i := range res.Hits {
				if res.Hits[i].Release.InfoHash == h {
					hits = append(hits, &res.Hits[i])
					break
				}
			}
		}
		keep, err := pl.SelectHits(ctx, ss.SeriesID, hits, wanted)
		if err != nil {
			return nil, nil, err
		}
		out := []string{}
		for h := range keep {
			out = append(out, h)
		}
		slices.Sort(out)
		return out, nil, nil
	})
}

func (g *mmGen) storedJSON(name string, ss *planner.StoredSearch) {
	b, err := json.Marshal(ss)
	if err != nil {
		g.t.Fatal(err)
	}
	var back planner.StoredSearch
	if err := json.Unmarshal(b, &back); err != nil {
		g.t.Fatal(err)
	}
	b2, err := json.Marshal(&back)
	if err != nil {
		g.t.Fatal(err)
	}
	g.cases = append(g.cases, mmCase{Name: name, Seed: map[string][]sdRow{},
		Call: map[string]any{"fn": "stored_json", "stored": mmStoredOut(ss)},
		Want: mmWant{Result: map[string]any{"json": string(b), "round_trip": string(b) == string(b2)},
			Tables: map[string][]sdRow{}}})
}

type mmCfg struct {
	prefs      config.Preferences
	animeTosho bool
	noSource   bool
}

func (c mmCfg) json() map[string]any {
	return map[string]any{"preferences": mmPrefsOut(c.prefs), "anime_tosho": c.animeTosho, "no_source": c.noSource}
}

func (c mmCfg) service(st *store.Store, now int64, srcs []*mmSource) *Service {
	cfg := config.Defaults()
	cfg.Preferences = c.prefs
	cfg.AnimeTosho.Enabled = c.animeTosho
	svc := &Service{Store: st, Config: func(context.Context) *config.Config { return &cfg },
		Now: func() time.Time { return mmTime(now) }}
	if len(srcs) > 0 && !c.noSource {
		svc.Source = srcs[0]
	}
	if len(srcs) > 1 {
		svc.Fallback = srcs[1]
	}
	return svc
}

func (g *mmGen) serviceSearch(name string, s *mmState, now int64, c mmCfg, id int64, text string, srcs ...*mmSource) {
	call := map[string]any{"fn": "service_search", "series_id": id, "text": text, "config": c.json()}
	g.run(name, s, now, call, srcs, func(ctx context.Context) (any, []mmPick, error) {
		res, err := c.service(s.st, now, srcs).Search(ctx, id, text)
		if err != nil {
			return nil, nil, err
		}
		g.wrote = true
		return mmResultOut(res), nil, nil
	})
}

func (g *mmGen) serviceLast(name string, s *mmState, now int64, c mmCfg, id int64, srcs ...*mmSource) {
	call := map[string]any{"fn": "service_last", "series_id": id, "config": c.json()}
	g.run(name, s, now, call, srcs, func(ctx context.Context) (any, []mmPick, error) {
		res, err := c.service(s.st, now, srcs).Last(ctx, id)
		if err != nil {
			return nil, nil, err
		}
		return mmResultOut(res), nil, nil
	})
}

// stored reads the stored search of a series as Service.stored does (nil when none).
func mmStoredOf(t *testing.T, st *store.Store, id int64) *planner.StoredSearch {
	t.Helper()
	ss, err := (&Service{Store: st}).stored(context.Background(), id)
	if errors.Is(err, ErrNoSearch) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	return ss
}

type mmFilterHit struct {
	InfoHash string `json:"info_hash"`
	WantsAny bool   `json:"wants_any"`
	Planned  []int  `json:"planned"`
}

type mmKept struct {
	InfoHash string `json:"info_hash"`
	Episodes []int  `json:"episodes"`
	Ranges   string `json:"ranges"`
	Release  string `json:"release"`
	Held     []int  `json:"held"`
}

// planFilter is Grabber.Plan up to the preview it stores.
func (g *mmGen) planFilter(name string, s *mmState, now int64, c mmCfg, id int64, asked []int, hash string,
	srcs ...*mmSource) {
	call := map[string]any{"fn": "plan_filter", "series_id": id, "asked": mmNonNil(asked), "info_hash": hash,
		"config": c.json()}
	g.run(name, s, now, call, srcs, func(ctx context.Context) (any, []mmPick, error) {
		svc := c.service(s.st, now, srcs)
		gr := &Grabber{Service: svc, Previews: &Previews{}, Config: svc.Config, Now: svc.now}
		if _, err := svc.Store.GetSeries(ctx, id); err != nil {
			return nil, nil, err
		}
		res, err := svc.Last(ctx, id)
		searched := false
		if errors.Is(err, ErrNoSearch) {
			res, err = svc.Search(ctx, id, "")
			searched, g.wrote = true, err == nil
		}
		if err != nil {
			return nil, nil, err
		}
		h := strings.ToLower(strings.TrimSpace(hash))
		all := []mmFilterHit{}
		var hits []*planner.Hit
		for i := range res.Hits {
			x := &res.Hits[i]
			all = append(all, mmFilterHit{x.Release.InfoHash, wantsAny(x, asked), mmNonNil(plannedOf(x.Episodes, asked))})
			switch {
			case h != "":
				if x.Release.InfoHash == h {
					hits = append(hits, x)
				}
			case x.Verdict == store.VerdictPicked && x.Grabbable() && wantsAny(x, asked):
				hits = append(hits, x)
			}
		}
		if h == "" && len(hits) > 1 {
			if hits, err = gr.selected(ctx, id, hits, asked); err != nil {
				return nil, nil, err
			}
		}
		if h != "" && len(hits) == 0 {
			return nil, nil, ErrNoSearch
		}
		if h != "" && !hits[0].Grabbable() {
			return nil, nil, ErrNotGrabbable
		}
		kept := []mmKept{}
		covered := map[int]bool{}
		needsConfirm := false
		for _, x := range hits {
			eps := append([]int{}, x.Episodes...)
			rel := ""
			if planned := plannedOf(x.Episodes, asked); len(planned) > 0 && len(planned) < len(x.Episodes) {
				eps, rel = planned, library.FormatRanges(x.Episodes)
			}
			k := mmKept{InfoHash: x.Release.InfoHash, Episodes: eps, Ranges: library.FormatRanges(eps), Release: rel, Held: []int{}}
			for _, he := range x.Held {
				k.Held = append(k.Held, he.Episode)
			}
			for _, e := range x.Episodes {
				covered[e] = true
			}
			needsConfirm = needsConfirm || len(x.Held) > 0
			kept = append(kept, k)
		}
		uncovered := []int{}
		for _, e := range asked {
			if !covered[e] {
				uncovered = append(uncovered, e)
			}
		}
		if len(kept) == 0 {
			return nil, nil, conflictf("no release of the last search covers %s; nothing to plan", episodesPhrase(asked))
		}
		return map[string]any{"searched": searched, "hits": all, "kept": kept, "uncovered": uncovered,
			"needs_confirm": needsConfirm}, nil, nil
	})
}

// ---- fixed cases ----

func mmSrc(name string) *mmSource {
	return &mmSource{name: name, answers: map[string][]source.Release{}, errs: map[string]string{}}
}

func (g *mmGen) fixedCases() {
	t := g.t
	defOpts := mmOpts{}
	defCfg := mmCfg{prefs: mmPrefs}
	single := func(group, title string, ep, res int) source.Release { return mmSingle("fake", group, title, ep, res) }

	// TestManualSearchQueriesBothSourcesWithinItsOwnCap.
	{
		b := mmBocchi
		b.queries = []string{"bocchi bd"}
		s := mmWorld{shows: []mmShow{b}, prefs: mmPrefs}.build(t)
		src := mmSrc("fake")
		src.answers["Bocchi the Rock!"] = []source.Release{single("SubsPlease", "Bocchi the Rock!", 3, 1080)}
		fb := mmSrc("fallback")
		fb.answers["Bocchi the Rock!"] = []source.Release{mmSingle("fallback", "SubsPlease", "Bocchi the Rock!", 3, 1080),
			mmSingle("fallback", "Erai-raws", "Bocchi the Rock!", 4, 1080)}
		ss := g.search("TestManualSearchQueriesBothSourcesWithinItsOwnCap/0-both sources", s, mmNow, mmPrefs, defOpts,
			2, "", src, fb)
		g.search("TestManualSearchQueriesBothSourcesWithinItsOwnCap/1-capped at one text", s, mmNow+60, mmPrefs,
			mmOpts{manualQueries: 1}, 2, "my text", src, fb)
		g.storedJSON("TestManualSearchQueriesBothSourcesWithinItsOwnCap/stored json", ss)
		g.judge("TestManualSearchQueriesBothSourcesWithinItsOwnCap/2-judge", s, mmNow+120, mmPrefs, ss)
	}
	// TestManualSearchSurvivesASourceFailure.
	{
		s := mmWorld{shows: []mmShow{mmBocchi}, prefs: mmPrefs}.build(t)
		src := mmSrc("fake")
		src.errs["Bocchi the Rock!"] = source.ErrBlocked.Error()
		fb := mmSrc("fallback")
		fb.answers["Bocchi the Rock!"] = []source.Release{mmSingle("fallback", "SubsPlease", "Bocchi the Rock!", 4, 1080)}
		fb.answers["BTR"] = nil
		g.search("TestManualSearchSurvivesASourceFailure/0-primary blocked", s, mmNow, mmPrefs, defOpts, 2, "", src, fb)
		g.search("TestManualSearchSurvivesASourceFailure/1-unknown series", s, mmNow+60, mmPrefs, defOpts, 999, "", src, fb)
	}
	// TestManualJudgeRanksAndExplains.
	{
		s := mmWorld{shows: []mmShow{mmBocchi, mmFrieren}, prefs: mmPrefs}.build(t)
		ss := &planner.StoredSearch{SeriesID: 2, At: mmTime(mmNow), Sources: map[string][]string{}, Releases: []source.Release{
			single("Erai-raws", "Bocchi the Rock!", 4, 1080),
			single("SubsPlease", "Bocchi the Rock!", 4, 1080),
			single("SubsPlease", "Bocchi the Rock!", 5, 1080),
			single("SubsPlease", "Sousou no Frieren", 4, 1080),
			mmRelease("fake", "[Foo] Something Entirely Else - 01 (1080p)", 1, 50),
			mmRelease("fake", "[SubsPlease] Bocchi the Rock! - 06 (1080p) [CCCC0006].mkv", 1, 0),
		}}
		g.judge("TestManualJudgeRanksAndExplains", s, mmNow, mmPrefs, ss)
		g.check("TestManualJudgeRanksAndExplains", []string{"series/picked", "series/picked", "series/skipped",
			"series/rejected", "none/rejected", "other/picked"})
		g.judge("edge/judge/unknown series", s, mmNow, mmPrefs, &planner.StoredSearch{SeriesID: 999})
		rev := *ss
		rev.Releases = slices.Clone(ss.Releases)
		slices.Reverse(rev.Releases)
		g.judge("edge/judge/reversed input", s, mmNow, mmPrefs, &rev)
		g.selectHits("edge/select_hits/judge test, wanted 4-6", s, mmNow, mmPrefs, ss, []int{4, 5, 6}, mmAllHits)
		g.selectHits("edge/select_hits/unknown series", s, mmNow, mmPrefs, &planner.StoredSearch{SeriesID: 999}, []int{1}, mmAllHits)
	}
	// TestPreviewNoOverlappingPicks (preview_select_test.go).
	{
		b := mmShow{id: 2, romaji: "Bocchi the Rock!", status: "FINISHED", episodes: 12}
		s := mmWorld{shows: []mmShow{b}, prefs: config.Defaults().Preferences}.build(t)
		src := mmSrc("fake")
		src.any = []source.Release{mmRelease("fake", "[SubsPlease] Bocchi the Rock! (01-12) (1080p) [Batch]", 1, 30)}
		src.any[0].Size = 1 << 30
		for e := 1; e <= 12; e++ {
			r := mmRelease("fake", fmt.Sprintf("[SubsPlease] Bocchi the Rock! - %02d (1080p) [%08X].mkv", e, e), 1, 50)
			r.Size = 1 << 30
			src.any = append(src.any, r)
		}
		cfg := mmCfg{prefs: config.Defaults().Preferences}
		g.planFilter("TestPreviewNoOverlappingPicks", s, mmNow, cfg, 2, nil, "", src)
		g.planFilter("TestPreviewNoOverlappingPicks/again from the cache, asked 3-5", s, mmNow+60, cfg, 2, []int{3, 4, 5}, "", src)
		g.planFilter("TestPreviewNoOverlappingPicks/one release by hash", s, mmNow+120, cfg, 2, nil,
			strings.ToUpper(src.any[3].InfoHash)+" ", src)
		g.planFilter("edge/plan_filter/unknown hash", s, mmNow+180, cfg, 2, nil, mmHash("nope"), src)
		g.planFilter("edge/plan_filter/asked beyond the series", s, mmNow+240, cfg, 2, []int{13, 14}, "", src)
		g.planFilter("edge/plan_filter/unknown series", s, mmNow+300, cfg, 999, nil, "", src)
	}

	// Search edges.
	{
		b := mmBocchi
		b.english = "Bocchi the Rock"
		b.native = "ぼっち・ざ・ろっく！"
		b.synonyms = []string{"BTR", "Bocchi", "-Bocchi Za Rokku", "ぼっち"}
		b.aliases = []string{"[Bocchi] the \"Rock\"", "Kessoku Band"}
		b.queries = []string{"bocchi bd", "bocchi 1080p", "BOCCHI BD", "  spaced query  ", "bocchi web"}
		s := mmWorld{shows: []mmShow{b, mmSpy}, prefs: mmPrefs}.build(t)
		src := mmSrc("nyaa")
		up := mmSingle("nyaa", "ASW", "Bocchi the Rock!", 7, 1080)
		up.InfoHash = strings.ToUpper(up.InfoHash)
		noHash := mmSingle("nyaa", "ASW", "Bocchi the Rock!", 8, 1080)
		noHash.InfoHash = ""
		dup := mmSingle("nyaa", "SubsPlease", "Bocchi the Rock!", 1, 1080)
		dup2 := dup
		dup2.Seeders = 999
		src.answers["bocchi bd"] = []source.Release{dup, up, noHash}
		src.answers["bocchi 1080p"] = []source.Release{dup2, mmBatch("nyaa", "Judas", "Bocchi the Rock!", 1, 12, 1080)}
		src.answers["spaced query"] = []source.Release{single("SubsPlease", "Spy x Family", 2, 1080)}
		src.errs["bocchi web"] = "nyaa: status 503"
		fb := mmSrc("nyaa") // same name as the primary: not asked
		fb.any = []source.Release{mmSingle("nyaa", "X", "Bocchi the Rock!", 9, 720)}
		g.search("edge/search/more than six texts, the same-name fallback is skipped", s, mmNow, mmPrefs, defOpts, 2, "", src, fb)
		g.search("edge/search/typed text equal to a query moves first", s, mmNow+60, mmPrefs, defOpts, 2, "  Bocchi BD ", src)
		g.search("edge/search/typed text with quotes", s, mmNow+120, mmPrefs, mmOpts{manualQueries: 3, resultCap: 2,
			category: "1_0", filter: 2}, 2, `say "hi" ぼっち`, src)
		fb2 := mmSrc("animetosho")
		fb2.errs["say"] = "animetosho: timeout"
		fb2.any = []source.Release{mmSingle("animetosho", "SubsPlease", "Bocchi the Rock!", 1, 1080)}
		src.errs["say"] = source.ErrBlocked.Error()
		g.search("edge/search/both sources down after one text", s, mmNow+180, mmPrefs, mmOpts{manualQueries: 2}, 2, "say", src, fb2)
		ss := g.search("edge/search/fallback shares hashes", s, mmNow+240, mmPrefs, mmOpts{manualQueries: 2}, 2, "bocchi 1080p",
			mmSrc("nyaa"), fb2)
		g.storedJSON("edge/stored_json/fallback shares hashes", ss)
		g.search("edge/search/no source answers", s, mmNow+300, mmPrefs, defOpts, 3, "", mmSrc("nyaa"))
	}

	// Judge edges: have, held, tracked, lock, blocked, pins, ignores, an untracked other series.
	{
		f := mmFrieren
		f.aliases = []string{"Frieren"}
		sp := mmSpy
		w := mmWorld{shows: []mmShow{f, sp}, prefs: config.Preferences{Groups: []string{"Erai-raws"}, Resolution: []string{"720p", "1080p"}}}
		w.eps = []mmEpState{{1, 1, "on_disk", ""}, {1, 2, "downloading", ""}, {1, 3, "upgrading", ""},
			{1, 4, "skipped", "not interested"}, {1, 5, "blocked", "bad release"}, {1, 6, "watched", ""},
			{1, 7, "wanted", ""}, {1, 8, "acquired_removed", ""}, {1, 9, "unavailable", ""}, {3, 4, "on_disk", ""}}
		rels := []source.Release{
			single("SubsPlease", "Sousou no Frieren", 1, 1080),
			single("Erai-raws", "Sousou no Frieren", 1, 720),
			single("SubsPlease", "Frieren", 4, 1080),
			mmBatch("fake", "SubsPlease", "Sousou no Frieren", 1, 9, 1080),
			mmBatch("fake", "Judas", "Sousou no Frieren", 1, 28, 1080),
			single("ASW", "Sousou no Frieren", 10, 1080),
			single("SubsPlease", "Spy x Family", 4, 1080),
			mmRelease("fake", "random garbage", 1, 10),
			mmRelease("fake", "", 1, 10),
			mmRelease("fake", "[Pinned] Mystery Show - 11 (1080p)", 1, 10),
			mmRelease("fake", "[SubsPlease] Sousou no Frieren - 12 (1080p) [RAW]", 1, 10),
			mmRelease("fake", "[SubsPlease] Sousou no Frieren - 13 (480p) [XviD].avi", 1, 10),
			mmRelease("fake", "[Tiny] Sousou no Frieren - 14 (1080p)", 1, 10),
			mmRelease("fake", "[SubsPlease] Sousou no Frieren - 15 (1080p).mkv", 1, 0),
			mmRelease("fake", "[SubsPlease] Sousou no Frieren S2 - 01 (1080p).mkv", 1, 40),
		}
		rels[12].Size = 1 << 20
		rels[5].Remake = true
		w.releases = rels
		w.dls = []mmDl{{rels[0].InfoHash, 1, "completed"}, {rels[3].InfoHash, 1, "failed"}, {mmHash("other"), 1, "downloading"}}
		w.locks = []mmLock{{1, "SubsPlease", "manual"}}
		w.blocked = []mmBlock{{1, rels[2].InfoHash, rels[2].Title}}
		w.pins = []store.Pin{{Kind: store.PinInfoHash, Key: rels[9].InfoHash, SeriesID: 1}}
		w.ignores = []store.IgnorePattern{{SeriesID: 1, Pattern: `\[RAW\]`}, {SeriesID: 0, Pattern: "garbage"}}
		w.scoped = []store.GroupPriority{{Group: "ASW", Rank: 1, SeriesID: 1}}
		w.rules = []store.Rule{{Name: "no 480p", Enabled: true, Priority: 50, Action: "discard", Match: "all",
			Conditions: []store.RuleCondition{{Field: "episode.resolution", Op: "eq", Value: "480"}}}}
		s := w.build(t)
		ss := &planner.StoredSearch{SeriesID: 1, At: mmTime(mmNow), Text: "frieren", Releases: rels,
			Sources: map[string][]string{rels[0].InfoHash: {"fake", "animetosho"}}, Errors: []string{"x"}}
		g.judge("edge/judge/have, held, tracked, lock, blocked, pins, ignores", s, mmNow, w.prefs, ss)
		g.selectHits("edge/select_hits/all hits, wanted 1-15", s, mmNow, w.prefs, ss, mmSpan(1, 15), mmAllHits)
		g.selectHits("edge/select_hits/no wanted", s, mmNow, w.prefs, ss, nil, mmAllHits)
		g.selectHits("edge/select_hits/no hits", s, mmNow, w.prefs, ss, []int{1, 2}, func([]planner.Hit) []string { return nil })
		g.storedJSON("edge/stored_json/judge world", ss)
	}

	// Service edges.
	{
		w := mmWorld{shows: []mmShow{mmBocchi, mmSpy}, unseeded: true, prefs: mmPrefs}
		w.cache = []mmCache{{"manual:search:3", "garbage", nil}, {"manual:search:99", `{"SeriesID":99}`, nil}}
		s := w.build(t)
		src := mmSrc("nyaa")
		src.answers["Bocchi the Rock!"] = []source.Release{mmSingle("nyaa", "SubsPlease", "Bocchi the Rock!", 2, 1080),
			mmBatch("nyaa", "Judas", "Bocchi the Rock!", 1, 12, 1080)}
		fb := mmSrc("animetosho")
		fb.any = []source.Release{mmSingle("animetosho", "Erai-raws", "Bocchi the Rock!", 3, 1080)}
		g.serviceLast("edge/service_last/no search yet, rules seeded by planner()", s, mmNow, mmCfg{prefs: config.Preferences{
			Groups: []string{"Judas"}, Resolution: []string{"720p"}}}, 2, src, fb)
		g.serviceLast("edge/service_last/garbled entry", s, mmNow, defCfg, 3, src)
		g.serviceSearch("edge/service_search/no source", s, mmNow, mmCfg{prefs: mmPrefs, noSource: true}, 2, "", src)
		g.serviceSearch("edge/service_search/anime_tosho off: no fallback", s, mmNow, defCfg, 2, "", src, fb)
		g.serviceLast("edge/service_last/half an hour later", s, mmNow+1800, defCfg, 2, src, fb)
		g.serviceSearch("edge/service_search/anime_tosho on", s, mmNow+1860, mmCfg{prefs: mmPrefs, animeTosho: true}, 2, "", src, fb)
		g.serviceSearch("edge/service_search/unknown series", s, mmNow+1920, defCfg, 77, "", src)
		g.serviceLast("edge/service_last/unknown series", s, mmNow+1980, defCfg, 77, src)
		g.serviceLast("edge/service_last/entry of a missing series", s, mmNow+1980, defCfg, 99, src)

		ss := mmStoredOf(t, s.st, 2)
		w2 := mmWorld{shows: []mmShow{mmBocchi}, prefs: mmPrefs}
		b, _ := json.Marshal(ss)
		for i, exp := range []any{nil, int64(1000), int64(4102444800)} {
			w2.cache = []mmCache{{"manual:search:2", string(b), exp}}
			s2 := w2.build(t)
			g.serviceLast(fmt.Sprintf("edge/service_last/seeded entry %d", i), s2, mmNow+7200, defCfg, 2, src)
		}
	}

	// stored_json edges.
	g.storedJSON("edge/stored_json/zero", &planner.StoredSearch{})
	pub := mmSingle("nyaa", "SubsPlease", "Bocchi the Rock!", 1, 1080)
	pub.PubDate, pub.Leechers, pub.Downloads, pub.Trusted, pub.Remake = mmTime(mmNow-86400), 3, 7, true, true
	g.storedJSON("edge/stored_json/full release", &planner.StoredSearch{SeriesID: 2, At: mmTime(mmNow), Text: `ü "x"`,
		Queries: []planner.QueryLog{{Purpose: planner.PurposeManual, SeriesID: 2, Query: source.Query{Text: "a<b>&c",
			Category: "1_2", Filter: 1}, Source: "nyaa", Results: 75, Truncated: true}, {Purpose: planner.PurposeManual,
			SeriesID: 2, Source: "animetosho", Fallback: true, Err: "boom"}},
		Errors: []string{`animetosho query "a": boom`}, Releases: []source.Release{pub},
		Sources: map[string][]string{pub.InfoHash: {"nyaa", "animetosho"}, "b": {}}})
}

// check fails the generator when the last case's relation/verdict list is not want (the
// Go test's own assertion, so the store-built engines judge as the test's engines do).
func (g *mmGen) check(name string, want []string) {
	c := g.cases[len(g.cases)-1]
	r, ok := c.Want.Result.(mmResult)
	if !ok {
		g.t.Fatalf("%s: %s", name, c.Want.Error)
	}
	var got []string
	for _, h := range r.Hits {
		got = append(got, h.Relation+"/"+h.Verdict)
	}
	if !slices.Equal(got, want) {
		g.t.Fatalf("%s: hits %v, want %v", name, got, want)
	}
}

func mmAllHits(hits []planner.Hit) []string {
	var out []string
	for _, h := range hits {
		out = append(out, h.Release.InfoHash)
	}
	return out
}

func mmSpan(from, to int) []int {
	var out []int
	for i := from; i <= to; i++ {
		out = append(out, i)
	}
	return out
}

// ---- the grid ----

func mmPick1[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

var (
	mmGroups   = []string{"SubsPlease", "Erai-raws", "ASW", "Judas", "EMBER", ""}
	mmRes      = []int{1080, 720, 480, 2160}
	mmStates   = []string{"wanted", "downloading", "on_disk", "upgrading", "acquired_removed", "watched", "skipped", "blocked", "unavailable"}
	mmDlStates = []string{"queued", "downloading", "completed", "failed", "stalled", "removed"}
	mmJunk     = []string{"random garbage", "!!!", "[]", "", "Something Entirely Else - 01 (1080p)", "[Foo] 12345"}
	mmShows    = []mmShow{mmFrieren, mmBocchi, mmSpy, mmObscure}
)

func mmRandShow(r *rand.Rand, base mmShow) mmShow {
	s := base
	s.status = mmPick1(r, []string{"FINISHED", "FINISHED", "FINISHED", "RELEASING", "RELEASING", "NOT_YET_RELEASED"})
	s.episodes = mmPick1(r, []int{0, 1, 12, 12, 13, 24})
	s.nextAiring = 0
	if s.status == "RELEASING" && s.episodes > 1 {
		s.nextAiring = 1 + r.IntN(s.episodes)
	}
	s.year = mmPick1(r, []int{0, 2022, 2023})
	s.synonyms = slices.Clone(base.synonyms)
	if r.IntN(3) == 0 {
		s.synonyms = append(s.synonyms, mmPick1(r, []string{"Syn One", "SO", "Short", "Ab"}))
	}
	if r.IntN(3) == 0 {
		s.aliases = []string{mmPick1(r, []string{"My Alias", strings.ToLower(base.romaji), "Alias Two"})}
	}
	for range r.IntN(7) {
		q := mmPick1(r, []string{base.romaji + " bd", strings.ToLower(base.romaji), base.romaji + " 1080p",
			"batch " + fmt.Sprint(base.id), "q" + fmt.Sprint(r.IntN(9)), " " + base.romaji + " web "})
		if !slices.Contains(s.queries, q) {
			s.queries = append(s.queries, q)
		}
	}
	return s
}

// mmTexts are the texts a search of s may send (and some it never sends).
func mmTexts(s mmShow, text string) []string {
	out := []string{s.romaji, s.english, text, strings.TrimSpace(text)}
	out = append(out, s.synonyms...)
	out = append(out, s.aliases...)
	for _, q := range s.queries {
		out = append(out, strings.TrimSpace(q))
	}
	var keep []string
	for _, x := range out {
		if x != "" && !slices.Contains(keep, x) {
			keep = append(keep, x)
		}
	}
	return keep
}

func mmRandRelease(r *rand.Rand, src string, target mmShow, others []mmShow, i int) source.Release {
	name := target.romaji
	if target.english != "" && r.IntN(4) == 0 {
		name = target.english
	}
	n := max(target.episodes, 12)
	var rel source.Release
	switch k := r.IntN(12) - 2; {
	case k < 4:
		rel = mmSingle(src, mmPick1(r, mmGroups), name, 1+r.IntN(n+2), mmPick1(r, mmRes))
	case k < 6:
		from := 1 + r.IntN(n)
		to := min(n+1, from+r.IntN(n))
		rel = mmBatch(src, mmPick1(r, mmGroups), name, from, to, mmPick1(r, mmRes))
	case k == 6:
		rel = mmRelease(src, fmt.Sprintf("[%s] %s (BD %dp) [Batch]", mmPick1(r, mmGroups), name, mmPick1(r, mmRes)), n, 20)
	case k == 7 && len(others) > 0:
		o := mmPick1(r, others)
		rel = mmSingle(src, mmPick1(r, mmGroups), o.romaji, 1+r.IntN(12), mmPick1(r, mmRes))
	case k == 8:
		rel = mmRelease(src, mmPick1(r, mmJunk), 1, 10)
		rel.InfoHash = mmHash(fmt.Sprintf("junk %d %s", i, rel.Title))
	default:
		rel = mmRelease(src, fmt.Sprintf("[%s] %s - %02d v2 (%dp) [HEVC]", mmPick1(r, mmGroups), name, 1+r.IntN(n),
			mmPick1(r, mmRes)), 1, 5)
	}
	rel.Seeders = mmPick1(r, []int{0, 1, 5, 50, 50, 50, 200})
	switch r.IntN(12) {
	case 0:
		rel.Size = 1 << 20 // too small per episode
	case 1:
		rel.Remake = true
	case 2:
		rel.Trusted = true
		rel.PubDate = mmTime(mmNow - int64(r.IntN(100000)))
	case 3:
		rel.InfoHash = strings.ToUpper(rel.InfoHash)
	}
	return rel
}

func (g *mmGen) gridCases() {
	t := g.t
	r := rand.New(rand.NewPCG(80, 8))
	for i := range 200 {
		name := fmt.Sprintf("grid/%03d", i)
		var w mmWorld
		perm := r.Perm(len(mmShows))
		for _, k := range perm[:1+r.IntN(3)] {
			w.shows = append(w.shows, mmRandShow(r, mmShows[k]))
		}
		target := w.shows[0]
		others := w.shows[1:]
		w.prefs = config.Preferences{Resolution: mmPick1(r, [][]string{{"1080p", "720p"}, {"720p", "1080p"}, {"1080p"}, nil})}
		for _, gname := range r.Perm(4)[:r.IntN(4)] {
			w.prefs.Groups = append(w.prefs.Groups, mmGroups[gname])
		}
		w.unseeded = r.IntN(8) == 0
		if r.IntN(4) == 0 {
			w.scoped = []store.GroupPriority{{Group: mmPick1(r, mmGroups[:5]), Rank: 1, SeriesID: target.id}}
		}
		if r.IntN(4) == 0 {
			if r.IntN(4) == 0 {
				w.locks = []mmLock{{target.id, "", "unlocked"}}
			} else {
				w.locks = []mmLock{{target.id, mmPick1(r, mmGroups[:5]), mmPick1(r, []string{"manual", "download", "inferred", "schedule"})}}
			}
		}
		if r.IntN(5) == 0 {
			w.rules = append(w.rules, store.Rule{Name: "low res", Enabled: true, Priority: 40, Action: "discard", Match: "all",
				Conditions: []store.RuleCondition{{Field: "episode.resolution", Op: "lt", Value: "720"}}})
		}
		if r.IntN(5) == 0 {
			w.rules = append(w.rules, store.Rule{Name: "prefer group", Enabled: true, Priority: 30, Action: "prefer", Match: "all",
				Conditions: []store.RuleCondition{{Field: "episode.group", Op: "eq", Value: mmPick1(r, mmGroups[:5])}}})
		}
		n := max(target.episodes, 12)
		for e := 1; e <= n; e++ {
			if r.IntN(3) == 0 {
				st := mmPick1(r, mmStates)
				reason := ""
				if st == "skipped" || st == "blocked" {
					reason = mmPick1(r, []string{"", "not interested", "bad subs"})
				}
				w.eps = append(w.eps, mmEpState{target.id, e, st, reason})
			}
		}

		// The search answers.
		text := mmPick1(r, []string{"", "", "", strings.ToUpper(target.romaji), "custom words", ` say "hi" `})
		src := mmSrc("nyaa")
		var pool []source.Release
		for k := range 3 + r.IntN(10) {
			pool = append(pool, mmRandRelease(r, "nyaa", target, others, k))
		}
		for _, x := range mmTexts(target, text) {
			if r.IntN(5) == 0 {
				continue
			}
			var ans []source.Release
			for range 1 + r.IntN(6) {
				rel := mmPick1(r, pool)
				if r.IntN(6) == 0 {
					rel.Seeders += 7 // the same hash with other data in another answer
				}
				ans = append(ans, rel)
			}
			src.answers[x] = ans
		}
		if r.IntN(6) == 0 {
			txts := mmTexts(target, text)
			src.errs[mmPick1(r, txts)] = mmPick1(r, []string{source.ErrBlocked.Error(), "nyaa: status 503"})
		}
		srcs := []*mmSource{src}
		if r.IntN(3) == 0 {
			fb := mmSrc("animetosho")
			for k := range r.IntN(4) {
				rel := mmPick1(r, pool)
				if r.IntN(2) == 0 {
					rel = mmRandRelease(r, "animetosho", target, others, 100+k)
				}
				rel.Source = "animetosho"
				fb.any = append(fb.any, rel)
			}
			if r.IntN(4) == 0 {
				fb.errs[target.romaji] = "animetosho: timeout"
			}
			srcs = append(srcs, fb)
		}
		// Downloads, blocks and pins over the pool.
		for _, rel := range pool {
			switch r.IntN(10) {
			case 0:
				w.dls = append(w.dls, mmDl{strings.ToLower(rel.InfoHash), target.id, mmPick1(r, mmDlStates)})
			case 1:
				w.blocked = append(w.blocked, mmBlock{target.id, strings.ToLower(rel.InfoHash), rel.Title})
			case 2:
				w.pins = append(w.pins, store.Pin{Kind: store.PinInfoHash, Key: strings.ToLower(rel.InfoHash), SeriesID: target.id})
			}
		}
		if r.IntN(8) == 0 {
			w.ignores = []store.IgnorePattern{{SeriesID: mmPick1(r, []int64{0, target.id}), Pattern: mmPick1(r, []string{"HEVC", "v2", `\(480p\)`})}}
		}
		w.blocked = slices.CompactFunc(w.blocked, func(a, b mmBlock) bool { return a.hash == b.hash })
		w.dls = slices.CompactFunc(w.dls, func(a, b mmDl) bool { return a.hash == b.hash })
		w.pins = slices.CompactFunc(w.pins, func(a, b store.Pin) bool { return a.Key == b.Key })
		s := w.build(t)
		now := mmNow + int64(i)*600
		cfg := mmCfg{prefs: w.prefs, animeTosho: r.IntN(2) == 0}

		if i%4 == 3 { // the planner-level search first
			o := mmOpts{manualQueries: r.IntN(9), resultCap: mmPick1(r, []int{0, 2, 3})}
			g.search(name+"/search", s, now, w.prefs, o, target.id, text, srcs...)
		}
		g.serviceSearch(name+"/service_search", s, now, cfg, target.id, text, srcs...)
		ss := mmStoredOf(t, s.st, target.id)
		if ss == nil {
			continue
		}
		if r.IntN(3) == 0 {
			g.serviceLast(name+"/service_last", s, now+300, cfg, target.id, srcs...)
		}
		if i%3 == 0 {
			rev := *ss
			rev.Releases = slices.Clone(ss.Releases)
			slices.Reverse(rev.Releases)
			g.judge(name+"/judge reversed", s, now+400, w.prefs, &rev)
		}
		var wanted []int
		for e := 1; e <= n+1; e++ {
			if r.IntN(2) == 0 {
				wanted = append(wanted, e)
			}
		}
		g.selectHits(name+"/select_hits", s, now+500, w.prefs, ss, wanted, func(hits []planner.Hit) []string {
			var out []string
			for _, h := range hits {
				if r.IntN(5) > 0 {
					out = append(out, h.Release.InfoHash)
				}
			}
			r.Shuffle(len(out), func(a, b int) { out[a], out[b] = out[b], out[a] })
			return out
		})
		if i%2 == 0 {
			var asked []int
			if r.IntN(3) == 0 {
				for e := 1; e <= n; e++ {
					if r.IntN(2) == 0 {
						asked = append(asked, e)
					}
				}
			}
			g.planFilter(name+"/plan_filter", s, now+550, cfg, target.id, asked, "", srcs...)
		}
		if i%5 == 0 {
			g.storedJSON(name+"/stored_json", ss)
		}
	}
}

// ---- the oracle ----

func TestWriteStoreManualOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	g := &mmGen{t: t}
	g.fixedCases()
	g.gridCases()

	var buf strings.Builder
	buf.WriteString(`{"masked": [],` + "\n" + `"cases": [` + "\n")
	for i, c := range g.cases {
		b, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		buf.Write(b)
		if i < len(g.cases)-1 {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	counts := map[string]int{}
	errs := map[string]int{}
	for _, c := range g.cases {
		fn := c.Call["fn"].(string)
		counts[fn]++
		if c.Want.Error != "" {
			errs[fn]++
		}
	}
	for _, fn := range slices.Sorted(maps.Keys(counts)) {
		t.Logf("%s: %d cases, %d errors", fn, counts[fn], errs[fn])
	}
	t.Logf("%d cases", len(g.cases))
}
