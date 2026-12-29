// SPDX-License-Identifier: GPL-3.0-or-later

package franchise

// Writes the Go oracle for mimamori-desktop's port of internal/franchise Resolve (#68, step
// 7): the PREQUEL walk from the catalog's series_relations and cached anilist_media rows,
// fetching unknown AniList ids round by round (at most 20 rounds, 200 ids) and storing them
// in anilist_media.
//
// The fetch is a fake: call.media are the AniList entries it knows (as AniList's JSON, the
// shape anilist.Media decodes), call.errors[i] (when not null) is the error of its i-th call
// (0-based), returned together with what it knows when call.partial is set, else alone.
// call.unasked (when not null) comes back from every successful call on top, an id never asked for.
// want.asked lists the ids of each fetch call; want.result is the fetched count, want.error
// Go's text. Cases: the three tests of franchise_test.go (the resume run chained on its
// seed), the caps, and a generated grid. Store oracle shape (testdata/go-oracle/README.md);
// nothing is masked: Go writes the wall clock into anilist_media.fetched_at (RFC 3339 text),
// and every such value written during the call is pinned to call.now; seeded rows have
// 2026-01-01T00:00:00Z. to_desktop turns the text into Unix seconds.
// Needs storedump_oracle_test.go next to it (package franchise). Run:
// ORACLE_OUT=/path/store_franchise.json go test ./internal/franchise -run TestWriteStoreFranchiseOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/anilist"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

const (
	sfNow    = 1791720000 // 2026-10-11T12:00:00Z
	sfSeeded = "2026-01-01T00:00:00Z"
)

type sfCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want sfWant             `json:"want"`
}

type sfWant struct {
	Result any                `json:"result"`
	Error  string             `json:"error,omitempty"`
	Asked  [][]int64          `json:"asked"`
	Tables map[string][]sdRow `json:"tables"`
}

// ---- the fake fetch ----

type sfFetch struct {
	data    map[int64]anilist.Media
	errors  []*string // per call; nil: no error
	partial bool
	asked   [][]int64
}

func (f *sfFetch) fetch(_ context.Context, ids []int64) ([]anilist.Media, error) {
	n := len(f.asked)
	f.asked = append(f.asked, slices.Clone(ids))
	var err error
	if n < len(f.errors) && f.errors[n] != nil {
		err = errors.New(*f.errors[n])
		if !f.partial {
			return nil, err
		}
	}
	var out []anilist.Media
	for _, id := range ids {
		if m, ok := f.data[id]; ok {
			out = append(out, m)
		}
	}
	// What the fake knows beyond the ids asked for comes back too (an unasked id).
	if extra, ok := f.data[-1]; ok {
		out = append(out, extra)
	}
	return out, err
}

// sfMedia builds an AniList entry: edges are "TYPE:id" (PREQUEL:93).
func sfMedia(id int64, format string, year *int, romaji, english, native string, edges ...string) anilist.Media {
	var m anilist.Media
	m.ID, m.Format, m.SeasonYear = id, format, year
	m.Title.Romaji, m.Title.English, m.Title.Native = romaji, english, native
	for _, e := range edges {
		typ, idText, _ := strings.Cut(e, ":")
		var nid int64
		_, _ = fmt.Sscan(idText, &nid)
		m.Relations.Edges = append(m.Relations.Edges, struct {
			RelationType string `json:"relationType"`
			Node         struct {
				ID int64 `json:"id"`
			} `json:"node"`
		}{RelationType: typ, Node: struct {
			ID int64 `json:"id"`
		}{ID: nid}})
	}
	return m
}

func sfYear(y int) *int { return &y }

// ---- worlds ----

type sfSeries struct {
	id      int64
	anilist []string // external anilist IDs
	other   []string // "ns:id"
	rels    []store.Relation
}

type sfWorld struct {
	series []sfSeries
	cached []store.AniListMedia
}

func (w sfWorld) build(t *testing.T) (*store.Store, string) {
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
		must(st.UpsertSeries(ctx, store.Series{ID: s.id, TitleRomaji: fmt.Sprint("Series ", s.id), Format: "TV", Monitored: true}))
		for _, a := range s.anilist {
			must(st.PutExternalID(ctx, store.ExternalID{Namespace: "anilist", ID: a, SeriesID: s.id, Source: "user"}))
		}
		for _, o := range s.other {
			ns, id, _ := strings.Cut(o, ":")
			must(st.PutExternalID(ctx, store.ExternalID{Namespace: ns, ID: id, SeriesID: s.id, Source: "list:x"}))
		}
		if len(s.rels) > 0 {
			must(st.WithTx(ctx, func(tx *store.Tx) error { return tx.ReplaceRelations(ctx, s.id, s.rels) }))
		}
	}
	at, _ := time.Parse(time.RFC3339, sfSeeded)
	for i := range w.cached {
		w.cached[i].FetchedAt = at
	}
	if len(w.cached) > 0 {
		must(st.UpsertAniListMedia(ctx, w.cached))
	}
	sfExec(t, dir, func(db *sql.DB) {
		sfSQL(t, db, `UPDATE series SET updated_at = 1767225600`)
		sfSQL(t, db, `UPDATE external_ids SET updated_at = 1767225600`)
	})
	return st, dir
}

func sfExec(t *testing.T, dir string, f func(db *sql.DB)) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	f(db)
}

func sfSQL(t *testing.T, db *sql.DB, q string, args ...any) {
	t.Helper()
	if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

// ---- calls ----

func (f *sfFetch) json(now int64) map[string]any {
	media := []anilist.Media{}
	for _, id := range slices.Sorted(sfKeys(f.data)) {
		media = append(media, f.data[id])
	}
	errs := []*string{}
	errs = append(errs, f.errors...)
	var unasked any
	if m, ok := f.data[-1]; ok {
		unasked = m
	}
	return map[string]any{"fn": "resolve", "now": now, "media": media, "errors": errs, "partial": f.partial,
		"unasked": unasked}
}

func sfKeys(m map[int64]anilist.Media) func(func(int64) bool) {
	return func(yield func(int64) bool) {
		for k := range m {
			if k >= 0 && !yield(k) {
				return
			}
		}
	}
}

func run(t *testing.T, st *store.Store, dir string, f *sfFetch, now int64) sfWant {
	t.Helper()
	start := time.Now().UTC().Format(time.RFC3339)
	n, err := Resolve(context.Background(), st, f.fetch)
	end := time.Now().UTC().Add(time.Second).Format(time.RFC3339)
	sfExec(t, dir, func(db *sql.DB) {
		sfSQL(t, db, `UPDATE anilist_media SET fetched_at = ? WHERE fetched_at BETWEEN ? AND ?`,
			time.Unix(now, 0).UTC().Format(time.RFC3339), start, end)
	})
	w := sfWant{Result: n, Asked: f.asked}
	if w.Asked == nil {
		w.Asked = [][]int64{}
	}
	if err != nil {
		w.Error = err.Error()
	}
	return w
}

// ---- inputs ----

func sfPre(id int64) store.Relation {
	return store.Relation{Namespace: "anilist", RelatedID: fmt.Sprint(id), RelationType: "PREQUEL"}
}

// sfTestWorld is franchise_test.go's setup.
func sfTestWorld() sfWorld {
	return sfWorld{series: []sfSeries{{id: 11, rels: []store.Relation{sfPre(93)}}}}
}

func sfChain() map[int64]anilist.Media {
	return map[int64]anilist.Media{
		93: sfMedia(93, "TV", sfYear(2024), "Honzuki no Gekokujou: Shisho ni Naru Tame ni wa Shudan wo Erandeiraremasen 3rd", "", "", "PREQUEL:92"),
		92: sfMedia(92, "OVA", sfYear(2023), "Honzuki OVA", "", "", "PREQUEL:91"),
		91: sfMedia(91, "TV", sfYear(2019), "Honzuki no Gekokujou: Shisho ni Naru Tame ni wa Shudan wo Erandeiraremasen", "", ""),
	}
}

func sfStr(s string) *string { return &s }

func sfPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func sfRandWorld(r *rand.Rand) sfWorld {
	var w sfWorld
	relTypes := []string{"PREQUEL", "PREQUEL", "PREQUEL", "SEQUEL", "SIDE_STORY", "prequel"}
	for i := range 1 + r.IntN(4) {
		s := sfSeries{id: int64(1 + i)}
		if r.IntN(3) == 0 {
			s.anilist = append(s.anilist, sfPick(r, []string{"20", "21", "30", "x", "-4", "1"}))
		}
		if r.IntN(5) == 0 {
			s.other = append(s.other, "mal:"+sfPick(r, []string{"20", "22", "31"}))
		}
		seen := map[string]bool{}
		for range r.IntN(4) {
			rel := store.Relation{Namespace: sfPick(r, []string{"anilist", "anilist", "anilist", "mal"}),
				RelatedID:    sfPick(r, []string{"20", "21", "22", "23", "24", "30", "31", "1", "0", "-5", "x", "25"}),
				RelationType: sfPick(r, relTypes)}
			k := rel.Namespace + rel.RelatedID + rel.RelationType
			if !seen[k] {
				seen[k] = true
				s.rels = append(s.rels, rel)
			}
		}
		w.series = append(w.series, s)
	}
	for _, id := range []int64{20, 22, 26} {
		if r.IntN(4) == 0 {
			m := store.AniListMedia{AniListID: id, Format: "TV", TitleRomaji: fmt.Sprint("Cached ", id)}
			for range r.IntN(3) {
				m.Prequels = append(m.Prequels, sfPick(r, []int64{21, 23, 27, 28, 0, 20}))
			}
			w.cached = append(w.cached, m)
		}
	}
	return w
}

func sfRandFetch(r *rand.Rand) *sfFetch {
	f := &sfFetch{data: map[int64]anilist.Media{}}
	for id := int64(20); id <= 32; id++ {
		if r.IntN(5) == 0 {
			continue // unknown to AniList
		}
		var edges []string
		for range r.IntN(3) {
			edges = append(edges, sfPick(r, []string{"PREQUEL", "PREQUEL", "SEQUEL", "PARENT"})+":"+
				fmt.Sprint(sfPick(r, []int64{20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 0, -1, id})))
		}
		var year *int
		if r.IntN(2) == 0 {
			year = sfYear(2000 + r.IntN(26))
		}
		f.data[id] = sfMedia(id, sfPick(r, []string{"TV", "OVA", "MOVIE", ""}), year, sfPick(r, []string{"", fmt.Sprint("R", id)}),
			sfPick(r, []string{"", fmt.Sprint("E", id)}), sfPick(r, []string{"", fmt.Sprint("N", id)}), edges...)
	}
	if r.IntN(8) == 0 {
		f.data[-1] = sfMedia(99, "TV", nil, "Unasked", "", "", "PREQUEL:98")
	}
	if r.IntN(5) == 0 {
		f.errors = make([]*string, 1+r.IntN(3))
		f.errors[len(f.errors)-1] = sfStr("anilist: status 500")
		f.partial = r.IntN(2) == 0
	}
	return f
}

// ---- the oracle ----

func TestWriteStoreFranchiseOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var cases []sfCase
	add := func(name string, st *store.Store, dir string, f *sfFetch, now int64) {
		t.Helper()
		seed := sdDump(t, dir)
		call := f.json(now)
		want := run(t, st, dir, f, now)
		want.Tables = sdChanged(t, seed, sdDump(t, dir))
		cases = append(cases, sfCase{Name: name, Seed: seed, Call: call, Want: want})
	}

	st, dir := sfTestWorld().build(t)
	add("TestResolveWalksChain/0-resolve", st, dir, &sfFetch{data: sfChain()}, sfNow)
	add("TestResolveWalksChain/1-resolve", st, dir, &sfFetch{data: sfChain()}, sfNow+60)
	st, dir = sfTestWorld().build(t)
	add("TestResolveMissingIDStoredEmpty/0-resolve", st, dir, &sfFetch{data: map[int64]anilist.Media{}}, sfNow)
	add("TestResolveMissingIDStoredEmpty/1-resolve", st, dir, &sfFetch{data: map[int64]anilist.Media{}}, sfNow+60)
	st, dir = sfTestWorld().build(t)
	add("TestResolveErrorKeepsRows/0-resolve", st, dir, &sfFetch{data: sfChain(), errors: []*string{nil, sfStr("boom")}}, sfNow)
	add("TestResolveErrorKeepsRows/1-resolve", st, dir, &sfFetch{data: sfChain()}, sfNow+60)
	st, dir = sfTestWorld().build(t)
	add("partial answer with an error", st, dir, &sfFetch{data: sfChain(), errors: []*string{nil, sfStr("boom")},
		partial: true}, sfNow)
	st, dir = sfTestWorld().build(t)
	add("error on the first call", st, dir, &sfFetch{data: sfChain(), errors: []*string{sfStr("boom")}}, sfNow)
	st, dir = sfWorld{}.build(t)
	add("empty store", st, dir, &sfFetch{data: sfChain()}, sfNow)

	// The caps: a chain of 25 (20 rounds), then the rest on the next run; 250 prequels (200 ids).
	long := map[int64]anilist.Media{}
	for id := int64(1000); id < 1025; id++ {
		long[id] = sfMedia(id, "TV", nil, fmt.Sprint("Chain ", id), "", "", fmt.Sprint("PREQUEL:", id+1))
	}
	st, dir = sfWorld{series: []sfSeries{{id: 1, rels: []store.Relation{sfPre(1000)}}}}.build(t)
	add("caps/chain of 25: 20 rounds", st, dir, &sfFetch{data: long}, sfNow)
	add("caps/chain of 25: the next run goes on", st, dir, &sfFetch{data: long}, sfNow+60)
	wide := map[int64]anilist.Media{}
	var edges []string
	for id := int64(2001); id <= 2250; id++ {
		edges = append(edges, fmt.Sprint("PREQUEL:", id))
		wide[id] = sfMedia(id, "TV", nil, fmt.Sprint("Wide ", id), "", "")
	}
	wide[2000] = sfMedia(2000, "TV", nil, "Root", "", "", edges...)
	st, dir = sfWorld{series: []sfSeries{{id: 1, rels: []store.Relation{sfPre(2000)}}}}.build(t)
	add("caps/250 prequels: 200 ids", st, dir, &sfFetch{data: wide}, sfNow)
	add("caps/250 prequels: the next run fetches the rest", st, dir, &sfFetch{data: wide}, sfNow+60)

	r := rand.New(rand.NewPCG(68, 13))
	for i := range 200 {
		st, dir := sfRandWorld(r).build(t)
		add(fmt.Sprintf("grid/%03d", i), st, dir, sfRandFetch(r), sfNow+int64(i)*60)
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
	errs, none := 0, 0
	for _, c := range cases {
		if c.Want.Error != "" {
			errs++
		}
		if len(c.Want.Asked) == 0 {
			none++
		}
	}
	t.Logf("%d cases, %d errors, %d without a fetch", len(cases), errs, none)
}
