// SPDX-License-Identifier: GPL-3.0-or-later

package season

// Writes the Go oracle for mimamori-desktop's port of internal/season Get (#68, step 7): the
// season from kv_cache when cached within 24 h, else from the lister (then cached), split
// into sequels of watched shows and the rest, over series and external_ids.
//
// Cases: TestGetCachesAndClassifies as two chained calls, fixed edge cases and a generated
// grid. The lister is a fake that returns the case's entries or error and counts its calls
// (want.lister_calls). Store oracle shape (testdata/go-oracle/README.md); nothing is masked:
// CacheSet writes the wall clock plus 24 h into kv_cache.expires_at, and every such value
// written during the call is shown as call.now + 86400 (in want.tables and in the seed of a
// later chained case). Seeded cache rows expire at null,
// 1000 (long past) or 4102444800 (2100), so Go's wall-clock expiry check and a port's check
// against call.now agree.
// Needs storedump_oracle_test.go next to it (package season). Run:
// ORACLE_OUT=/path/store_season.json go test ./internal/season -run TestWriteStoreSeasonOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/metadata"
	"github.com/Pnakoryn/mimamori/internal/provider"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

const ssNow = 1791720000 // 2026-10-11T12:00:00Z

type ssCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want ssWant             `json:"want"`
}

type ssWant struct {
	Result      any                `json:"result"`
	Error       string             `json:"error,omitempty"`
	ListerCalls int                `json:"lister_calls"`
	Tables      map[string][]sdRow `json:"tables"`
}

// ---- encodings: the Media as metadata.json writes it ----

type ssExtID struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

type ssTitle struct {
	Text string `json:"text"`
	Kind string `json:"kind"`
}

type ssAiring struct {
	Episode int     `json:"episode"`
	At      *string `json:"at"`
	AtUnix  *int64  `json:"at_unix"`
}

type ssRelation struct {
	Type   string  `json:"type"`
	Target ssExtID `json:"target"`
}

type ssMedia struct {
	ID         ssExtID      `json:"id"`
	IDs        []ssExtID    `json:"ids"`
	Titles     []ssTitle    `json:"titles"`
	Format     string       `json:"format"`
	Status     string       `json:"status"`
	Episodes   int          `json:"episodes"`
	NextAiring *ssAiring    `json:"next_airing"`
	Year       int          `json:"year"`
	Relations  []ssRelation `json:"relations"`
	Cover      string       `json:"cover"`
}

func ssID(e provider.ExternalID) ssExtID { return ssExtID{string(e.Namespace), e.ID} }

// ssTime is RFC 3339 (UTC) and Unix seconds, both null for Go's zero time.
func ssTime(t time.Time) (*string, *int64) {
	if t.IsZero() {
		return nil, nil
	}
	s, u := t.UTC().Format(time.RFC3339Nano), t.Unix()
	return &s, &u
}

func ssOut(m metadata.Media) ssMedia {
	o := ssMedia{ID: ssID(m.ID), IDs: []ssExtID{}, Titles: []ssTitle{}, Format: string(m.Format),
		Status: string(m.Status), Episodes: m.Episodes, Year: m.Year, Relations: []ssRelation{}, Cover: m.Cover}
	for _, e := range m.IDs {
		o.IDs = append(o.IDs, ssID(e))
	}
	for _, t := range m.Titles {
		o.Titles = append(o.Titles, ssTitle{t.Text, string(t.Kind)})
	}
	if m.NextAiring != nil {
		at, u := ssTime(m.NextAiring.At)
		o.NextAiring = &ssAiring{Episode: m.NextAiring.Episode, At: at, AtUnix: u}
	}
	for _, r := range m.Relations {
		o.Relations = append(o.Relations, ssRelation{string(r.Type), ssID(r.Target)})
	}
	return o
}

func ssSeasonEntry(se metadata.SeasonEntry) map[string]any {
	s, u := ssTime(se.Start)
	return map[string]any{"media": ssOut(se.Media), "start": s, "start_unix": u}
}

func ssEntry(e Entry) map[string]any {
	m := ssSeasonEntry(e.SeasonEntry)
	m["series_id"], m["on_list"], m["sequel_of"] = e.SeriesID, e.OnList, e.SequelOf
	return m
}

func ssResult(r Result) map[string]any {
	seq, oth := []map[string]any{}, []map[string]any{}
	for _, e := range r.Sequels {
		seq = append(seq, ssEntry(e))
	}
	for _, e := range r.Others {
		oth = append(oth, ssEntry(e))
	}
	at := r.FetchedAt.UTC().Format(time.RFC3339Nano)
	return map[string]any{"season": map[string]any{"name": r.Season.Name, "year": r.Season.Year},
		"sequels": seq, "others": oth, "fetched_at": at, "fetched_at_unix": r.FetchedAt.Unix()}
}

// ---- the fake lister ----

type ssLister struct {
	entries []metadata.SeasonEntry
	err     error
	calls   int
}

func (f *ssLister) Season(context.Context, string, int) ([]metadata.SeasonEntry, error) {
	f.calls++
	return f.entries, f.err
}

// ---- worlds ----

type ssSeries struct {
	id                      int64
	romaji, english, native string
	status                  string
	anilist                 []string // AniList IDs mapped to it
	other                   []string // "ns:id" of other namespaces mapped to it
}

type ssCache struct {
	key     string
	value   string
	expires any // nil, int64
}

type ssWorld struct {
	series []ssSeries
	cache  []ssCache
}

func (w ssWorld) build(t *testing.T) (*store.Store, string) {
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
	for _, s := range w.series {
		must(st.UpsertSeries(ctx, store.Series{ID: s.id, TitleRomaji: s.romaji, TitleEnglish: s.english,
			TitleNative: s.native, ListStatus: s.status, Monitored: true}))
		for _, a := range s.anilist {
			must(st.PutExternalID(ctx, store.ExternalID{Namespace: "anilist", ID: a, SeriesID: s.id, Source: "user"}))
		}
		for _, o := range s.other {
			ns, id, _ := strings.Cut(o, ":")
			must(st.PutExternalID(ctx, store.ExternalID{Namespace: ns, ID: id, SeriesID: s.id, Source: "list:x"}))
		}
	}
	ssExec(t, dir, func(db *sql.DB) {
		for _, c := range w.cache {
			ssSQL(t, db, `INSERT INTO kv_cache (key, value, expires_at) VALUES (?, ?, ?)`, c.key, []byte(c.value), c.expires)
		}
		ssSQL(t, db, `UPDATE series SET updated_at = 1767225600`)
		ssSQL(t, db, `UPDATE external_ids SET updated_at = 1767225600`)
	})
	return st, dir
}

func ssExec(t *testing.T, dir string, f func(db *sql.DB)) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	f(db)
}

func ssSQL(t *testing.T, db *sql.DB, q string, args ...any) {
	t.Helper()
	if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

// ---- calls ----

// ssPinned maps a store and cache key to the wall-clock expiry Go wrote there and the
// pinned one, call.now + 24 h. The store keeps Go's value, so Go's own wall-clock expiry
// check still sees a fresh entry in a later call; ssDump shows the pinned one.
var ssPinned = map[string][2]int64{}

func ssDump(t *testing.T, dir string) map[string][]sdRow {
	t.Helper()
	d := sdDump(t, dir)
	for _, row := range d["kv_cache"] {
		p, ok := ssPinned[dir+"|"+row["key"].(string)]
		if v, isInt := row["expires_at"].(int64); ok && isInt && v == p[0] {
			row["expires_at"] = p[1]
		}
	}
	return d
}

type ssCall struct {
	season Season
	now    int64
	lister *ssLister
}

func (c ssCall) json() map[string]any {
	entries := []map[string]any{}
	for _, se := range c.lister.entries {
		entries = append(entries, ssSeasonEntry(se))
	}
	var lerr any
	if c.lister.err != nil {
		lerr = c.lister.err.Error()
	}
	return map[string]any{"fn": "get", "season": map[string]any{"name": c.season.Name, "year": c.season.Year},
		"now": c.now, "lister": map[string]any{"entries": entries, "error": lerr}}
}

func (c ssCall) run(t *testing.T, st *store.Store, dir string) ssWant {
	t.Helper()
	res, err := Get(context.Background(), st, c.lister, c.season, time.Unix(c.now, 0))
	if err == nil && c.lister.calls > 0 { // Get wrote the season's cache entry
		key := fmt.Sprintf("season:%d-%s", c.season.Year, strings.ToLower(c.season.Name))
		ssExec(t, dir, func(db *sql.DB) {
			var v int64
			if err := db.QueryRowContext(context.Background(), `SELECT expires_at FROM kv_cache WHERE key = ?`,
				key).Scan(&v); err != nil {
				t.Fatal(err)
			}
			ssPinned[dir+"|"+key] = [2]int64{v, c.now + int64(CacheTTL/time.Second)}
		})
	}
	w := ssWant{ListerCalls: c.lister.calls}
	if err != nil {
		w.Error = err.Error()
	} else {
		w.Result = ssResult(res)
	}
	return w
}

// ---- inputs ----

func ssMediaOf(ns provider.Namespace, id string, prequels ...string) metadata.SeasonEntry {
	m := metadata.Media{ID: provider.ExternalID{Namespace: ns, ID: id},
		IDs:    provider.IDs{{Namespace: ns, ID: id}},
		Titles: []metadata.Title{{Text: "T" + id, Kind: metadata.TitleRomaji}}}
	for _, p := range prequels {
		pns, pid, ok := strings.Cut(p, ":")
		if !ok {
			pns, pid = "anilist", p
		}
		m.Relations = append(m.Relations, metadata.Relation{Type: metadata.RelationPrequel,
			Target: provider.ExternalID{Namespace: provider.Namespace(pns), ID: pid}})
	}
	return metadata.SeasonEntry{Media: m}
}

// ssTestWorld is TestGetCachesAndClassifies' store and lister.
func ssTestWorld() (ssWorld, []metadata.SeasonEntry) {
	var w ssWorld
	var entries []metadata.SeasonEntry
	for i, status := range []string{"COMPLETED", "CURRENT", "REPEATING", "PAUSED", "DROPPED", "PLANNING"} {
		aid := string(rune('a' + i))
		w.series = append(w.series, ssSeries{id: int64(100 + i), romaji: "Prev " + status, status: status, anilist: []string{aid}})
		entries = append(entries, ssMediaOf(provider.NSAniList, "s"+aid, aid))
	}
	entries = append(entries, ssMediaOf(provider.NSAniList, "plain"))
	w.series = append(w.series, ssSeries{id: 200, romaji: "Plain", status: "PLANNING", anilist: []string{"plain"}})
	return w, entries
}

var ssStatuses = []string{"COMPLETED", "CURRENT", "REPEATING", "PAUSED", "DROPPED", "PLANNING", "", "completed"}

var ssAniPool = []string{"1", "2", "3", "4", "5", "6", "10", "154587"}

func ssPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func ssRandWorld(r *rand.Rand, key string) ssWorld {
	var w ssWorld
	for i := range r.IntN(7) {
		s := ssSeries{id: int64(100 + i), status: ssPick(r, ssStatuses)}
		switch r.IntN(5) {
		case 0:
		case 1:
			s.english = "English " + fmt.Sprint(s.id)
		case 2:
			s.native = "Native " + fmt.Sprint(s.id)
		default:
			s.romaji = "Romaji " + fmt.Sprint(s.id)
			if r.IntN(2) == 0 {
				s.english = "English " + fmt.Sprint(s.id)
			}
		}
		w.series = append(w.series, s)
	}
	used := map[string]bool{}
	for i := range w.series {
		for range r.IntN(3) {
			a := ssPick(r, ssAniPool)
			if !used["anilist:"+a] {
				used["anilist:"+a] = true
				w.series[i].anilist = append(w.series[i].anilist, a)
			}
		}
		if r.IntN(4) == 0 {
			o := "mal:" + ssPick(r, ssAniPool)
			if !used[o] {
				used[o] = true
				w.series[i].other = append(w.series[i].other, o)
			}
		}
	}
	switch r.IntN(6) {
	case 0:
		w.cache = append(w.cache, ssCache{key, ssPick(r, []string{"", "null", "{}", "[]", "garbage",
			`{"FetchedAt":"bad"}`, `{"Entries":5}`}), ssPick(r, []any{nil, int64(4102444800)})})
	case 1:
		w.cache = append(w.cache, ssCache{key, `{"FetchedAt":"2026-01-01T00:00:00Z","Entries":[]}`, int64(1000)})
	case 2:
		w.cache = append(w.cache, ssCache{"season:2026-spring", `{"FetchedAt":"2026-01-01T00:00:00Z","Entries":[]}`, nil})
	}
	return w
}

func ssRandEntries(r *rand.Rand) []metadata.SeasonEntry {
	var out []metadata.SeasonEntry
	for range r.IntN(7) {
		ns := provider.NSAniList
		if r.IntN(6) == 0 {
			ns = provider.NSMAL
		}
		var pre []string
		for range r.IntN(3) {
			p := ssPick(r, ssAniPool)
			if r.IntN(6) == 0 {
				p = "mal:" + p
			}
			pre = append(pre, p)
		}
		e := ssMediaOf(ns, ssPick(r, ssAniPool), pre...)
		if r.IntN(4) == 0 {
			e.Media.Relations = append(e.Media.Relations, metadata.Relation{Type: metadata.RelationSequel,
				Target: provider.ExternalID{Namespace: provider.NSAniList, ID: ssPick(r, ssAniPool)}})
		}
		if r.IntN(2) == 0 {
			e.Start = time.Date(2026, time.Month(1+r.IntN(12)), 1+r.IntN(28), 0, 0, 0, 0, time.UTC)
		}
		if r.IntN(3) == 0 {
			e.Media.Format, e.Media.Status, e.Media.Episodes, e.Media.Year = metadata.FormatTV, metadata.StatusReleasing, 12, 2026
			e.Media.Cover = "https://s4.anilist.co/file/x" + e.Media.ID.ID + ".jpg"
			e.Media.NextAiring = &metadata.Airing{Episode: 3, At: time.Unix(1_800_000_000, 0).UTC()}
		}
		out = append(out, e)
	}
	return out
}

// ---- the oracle ----

func TestWriteStoreSeasonOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var cases []ssCase
	add := func(name string, st *store.Store, dir string, c ssCall) {
		t.Helper()
		seed := ssDump(t, dir)
		want := c.run(t, st, dir)
		want.Tables = sdChanged(t, seed, ssDump(t, dir))
		cases = append(cases, ssCase{Name: name, Seed: seed, Call: c.json(), Want: want})
	}
	winter := Season{"WINTER", 2027}

	// TestGetCachesAndClassifies: the second call an hour later reads the cache.
	w, entries := ssTestWorld()
	st, dir := w.build(t)
	add("TestGetCachesAndClassifies/0-get", st, dir, ssCall{winter, ssNow, &ssLister{entries: entries}})
	add("TestGetCachesAndClassifies/1-get", st, dir, ssCall{winter, ssNow + 3600, &ssLister{entries: entries}})
	add("TestGetCachesAndClassifies/2-other season", st, dir, ssCall{Season{"FALL", 2026}, ssNow + 7200,
		&ssLister{entries: entries[:2]}})

	// Edges.
	boom := errors.New("anilist: season: status 500")
	edges := []struct {
		name string
		w    ssWorld
		c    ssCall
	}{
		{"unknown season name", ssWorld{}, ssCall{Season{"winter", 2027}, ssNow, &ssLister{}}},
		{"empty season name", ssWorld{}, ssCall{Season{"", 2027}, ssNow, &ssLister{}}},
		{"lister error", ssWorld{}, ssCall{winter, ssNow, &ssLister{err: boom}}},
		{"lister error, cached", ssWorld{cache: []ssCache{{"season:2027-winter",
			`{"FetchedAt":"2026-01-01T00:00:00Z","Entries":[]}`, nil}}}, ssCall{winter, ssNow, &ssLister{err: boom}}},
		{"no entries", ssWorld{}, ssCall{winter, ssNow, &ssLister{}}},
		{"year 0 and negative", ssWorld{}, ssCall{Season{"SPRING", -1}, ssNow, &ssLister{entries: entries[:1]}}},
		{"fetched_at keeps the offset as UTC", ssWorld{}, ssCall{Season{"SUMMER", 2026}, ssNow, &ssLister{}}},
		{"a MAL media ID matches an AniList mapping", ssWorld{series: []ssSeries{{id: 5, romaji: "Five",
			status: "CURRENT", anilist: []string{"5"}}}}, ssCall{winter, ssNow, &ssLister{entries: []metadata.SeasonEntry{
			ssMediaOf(provider.NSMAL, "5"), ssMediaOf(provider.NSAniList, "6", "mal:5", "5")}}}},
		{"first watched prequel wins", ssWorld{series: []ssSeries{
			{id: 1, romaji: "One", status: "PAUSED", anilist: []string{"1"}},
			{id: 2, english: "Two", status: "COMPLETED", anilist: []string{"2"}},
			{id: 3, native: "Three", status: "CURRENT", anilist: []string{"3"}},
			{id: 4, status: "REPEATING", anilist: []string{"4"}}}},
			ssCall{winter, ssNow, &ssLister{entries: []metadata.SeasonEntry{
				ssMediaOf(provider.NSAniList, "10", "1", "2", "3"), ssMediaOf(provider.NSAniList, "11", "3", "2"),
				ssMediaOf(provider.NSAniList, "12", "4"), ssMediaOf(provider.NSAniList, "1", "1")}}}},
	}
	for _, e := range edges {
		st, dir := e.w.build(t)
		add("edge/"+e.name, st, dir, e.c)
	}

	r := rand.New(rand.NewPCG(68, 11))
	names := []string{"WINTER", "SPRING", "SUMMER", "FALL"}
	for i := range 200 {
		s := Season{ssPick(r, names), 2025 + r.IntN(3)}
		key := fmt.Sprintf("season:%d-%s", s.Year, strings.ToLower(s.Name))
		w := ssRandWorld(r, key)
		l := &ssLister{entries: ssRandEntries(r)}
		if r.IntN(15) == 0 {
			l.err = boom
		}
		st, dir := w.build(t)
		name := fmt.Sprintf("grid/%03d", i)
		add(name, st, dir, ssCall{s, ssNow + int64(i)*60, l})
		if r.IntN(4) == 0 { // again: from the cache it just wrote
			add(name+"-again", st, dir, ssCall{s, ssNow + int64(i)*60 + 3600, &ssLister{entries: ssRandEntries(r)}})
		}
	}

	var buf strings.Builder
	buf.WriteString(`{"masked": [],` + "\n" + `"cases": [` + "\n")
	for i, c := range cases {
		b, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		buf.Write(b)
		if i < len(cases)-1 {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	errs, hits := 0, 0
	for _, c := range cases {
		if c.Want.Error != "" {
			errs++
		}
		if c.Want.ListerCalls == 0 {
			hits++
		}
	}
	t.Logf("%d cases, %d errors, %d without a lister call", len(cases), errs, hits)
}
