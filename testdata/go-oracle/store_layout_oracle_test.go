// SPDX-License-Identifier: GPL-3.0-or-later

package layout

// The store oracle of internal/layout for mimamori-desktop (#51, port step 6): Derive (the
// show mapping) and Franchise over seeded stores, and SanitizeName over a list of strings.
// Copy this file and storedump_oracle_test.go (package PKG set to layout) into
// internal/layout of a mimamori v0.1.0 checkout and run
//
//	ORACLE_OUT=<desktop>/testdata/go-oracle/store_layout.json \
//	  go test ./internal/layout -run TestWriteStoreLayoutOracle -count=1
//
// Cases: every store scenario of mapping_test.go, mapping_seasons_test.go,
// mapping_formats_test.go, mapping_root_test.go and the mapping part of cour_test.go; 320
// generated catalogs (fixed seed); and the fixture catalog (testdata/catalog/anilist.json)
// with its relations. Every case derives twice (want.again, expected 0) and then runs
// Franchise on every series (on ten of the fixture's) and on the missing ID 99999.

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// lyClock pins every wall-clock column the seeding writes (series.updated_at,
// external_ids.updated_at, anilist_media.fetched_at, local_files times): Derive and Franchise
// write none, so nothing is masked.
const lyClock = 1767225600 // 2026-01-01T00:00:00Z

type lyCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want lyWant             `json:"want"`
}

// lyWant is what Go did: Derive's changed count (result), a second Derive's count (again;
// the tables are those after both, which Go leaves equal to those after the first), and
// Franchise of each call.franchise ID on the derived store.
type lyWant struct {
	Result    any                `json:"result"`
	Error     *string            `json:"error"`
	Again     int                `json:"again"`
	Franchise []lyFranchise      `json:"franchise"`
	Tables    map[string][]sdRow `json:"tables"`
}

// lyFranchise is Franchise(series_id): the member IDs in Go's order, or the error.
type lyFranchise struct {
	SeriesID  int64   `json:"series_id"`
	IDs       []int64 `json:"ids"`
	Error     *string `json:"error"`
	ErrorKind string  `json:"error_kind,omitempty"`
}

type lyGen struct {
	t     *testing.T
	cases []lyCase
	names map[string]bool
}

// lyEnv is one live store being built and called.
type lyEnv struct {
	g   *lyGen
	st  *store.Store
	dir string
}

func (g *lyGen) env() *lyEnv {
	g.t.Helper()
	dir := storetest.Dir(g.t)
	st, err := store.Open(context.Background(), dir)
	if err != nil {
		g.t.Fatal(err)
	}
	g.t.Cleanup(func() { _ = st.Close() })
	return &lyEnv{g: g, st: st, dir: dir}
}

func lyIP(n int) *int { return &n }

func (e *lyEnv) fatal(err error) {
	e.g.t.Helper()
	if err != nil {
		e.g.t.Fatal(err)
	}
}

// exec runs statements through a second connection.
func (e *lyEnv) exec(stmts ...string) {
	e.g.t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(e.dir, "mimamori.db")+"?_pragma=foreign_keys(1)&_pragma=busy_timeout(5000)")
	e.fatal(err)
	defer func() { _ = db.Close() }()
	for _, s := range stmts {
		if _, err := db.Exec(s); err != nil {
			e.g.t.Fatalf("%s: %v", s, err)
		}
	}
}

// pin sets the clock columns the store API filled from time.Now.
func (e *lyEnv) pin() {
	e.exec(fmt.Sprintf(`UPDATE series SET updated_at = %d`, lyClock),
		fmt.Sprintf(`UPDATE external_ids SET updated_at = %d`, lyClock))
}

type lySeries struct {
	ID                      int64
	Romaji, English, Native string
	Format, Status          string
	Year, Episodes          *int
}

func (e *lyEnv) series(s lySeries) {
	e.g.t.Helper()
	e.fatal(e.st.UpsertSeries(context.Background(), store.Series{ID: s.ID, TitleRomaji: s.Romaji,
		TitleEnglish: s.English, TitleNative: s.Native, Format: s.Format, AiringStatus: s.Status,
		SeasonYear: s.Year, Episodes: s.Episodes, ListStatus: "CURRENT", Monitored: true}))
}

// add is the tests' add: a series with a romaji title, a format and a year.
func (e *lyEnv) add(id int64, title, format string, year int) {
	e.series(lySeries{ID: id, Romaji: title, Format: format, Year: lyIP(year)})
}

// rels replaces the relations of from (the tests' sequel, which replaces too).
func (e *lyEnv) rels(from int64, rels ...store.Relation) {
	e.g.t.Helper()
	ctx := context.Background()
	e.fatal(e.st.WithTx(ctx, func(tx *store.Tx) error { return tx.ReplaceRelations(ctx, from, rels) }))
}

func lyRel(ns string, to int64, typ string) store.Relation {
	return store.Relation{Namespace: ns, RelatedID: strconv.FormatInt(to, 10), RelationType: typ}
}

func (e *lyEnv) sequel(from, to int64, typ string) { e.rels(from, lyRel("anilist", to, typ)) }

// seasonFiles is the tests' seasonFiles: n present files whose parser read season.
func (e *lyEnv) seasonFiles(id int64, season, n int) {
	e.files(id, season, n, store.FilePresent, true)
}

func (e *lyEnv) files(id int64, season, n int, status store.FileStatus, withSeries bool) {
	e.g.t.Helper()
	for i := 1; i <= n; i++ {
		from := float64(i)
		f := store.LocalFile{Path: fmt.Sprintf("s%d/f%d-%d-%s.mkv", id, season, i, status), Status: status,
			EpFrom: &from, EpTo: &from, ParsedJSON: fmt.Sprintf(`{"season":%d}`, season),
			MTime: time.Unix(lyClock, 0), ScannedAt: time.Unix(lyClock, 0), Size: 100}
		if withSeries {
			sid := id
			f.SeriesID = &sid
		}
		if season == 0 {
			f.ParsedJSON = "{}"
		}
		e.fatal(e.st.UpsertLocalFile(context.Background(), f))
	}
}

func (e *lyEnv) episodes(id int64, n int) {
	e.g.t.Helper()
	s, err := e.st.GetSeries(context.Background(), id)
	e.fatal(err)
	s.Episodes = &n
	e.fatal(e.st.UpsertSeries(context.Background(), s))
}

func (e *lyEnv) cache(id int64, format string, year *int, romaji, english string, prequels ...int64) {
	e.g.t.Helper()
	e.fatal(e.st.UpsertAniListMedia(context.Background(), []store.AniListMedia{{AniListID: id, Format: format,
		SeasonYear: year, TitleRomaji: romaji, TitleEnglish: english, Prequels: prequels,
		FetchedAt: time.Unix(lyClock, 0)}}))
}

func (e *lyEnv) extID(ns, id string, series int64) {
	e.g.t.Helper()
	e.fatal(e.st.PutExternalID(context.Background(), store.ExternalID{Namespace: ns, ID: id, SeriesID: series,
		Source: "list:" + ns, Entry: true}))
}

// mapping writes a show mapping as it is, any source (SetShowMapping).
func (e *lyEnv) mapping(id int64, title string, season *int, off int, source string) {
	e.g.t.Helper()
	e.fatal(e.st.SetShowMapping(context.Background(), id, store.ShowMapping{Title: title, Season: season,
		EpOffset: off, Source: source}))
}

// derive records one case: it dumps the store as the seed, runs Derive twice, then
// Franchise for every series in the store (or the given IDs) plus a missing ID, and records
// what changed. The store keeps the result for the next case.
func (e *lyEnv) derive(name string, ids ...int64) {
	t := e.g.t
	t.Helper()
	if e.g.names[name] {
		t.Fatalf("duplicate case %q", name)
	}
	e.g.names[name] = true
	e.pin()
	ctx := context.Background()
	seed := sdDump(t, e.dir)
	if len(ids) == 0 {
		all, err := e.st.ListSeries(ctx)
		e.fatal(err)
		for _, s := range all {
			ids = append(ids, s.ID)
		}
	}
	ids = append(ids, 99999)
	c := lyCase{Name: name, Seed: seed, Call: map[string]any{"fn": "derive", "franchise": ids}}
	n, err := Derive(ctx, e.st)
	if err != nil {
		t.Fatalf("%s: %v", name, err)
	}
	c.Want.Result = n
	first := sdDump(t, e.dir)
	if c.Want.Again, err = Derive(ctx, e.st); err != nil {
		t.Fatalf("%s: again: %v", name, err)
	}
	if len(sdChanged(t, first, sdDump(t, e.dir))) != 0 {
		t.Fatalf("%s: the second Derive changed the store", name)
	}
	c.Want.Franchise = []lyFranchise{}
	for _, id := range ids {
		f := lyFranchise{SeriesID: id, IDs: []int64{}}
		ss, err := Franchise(ctx, e.st, id)
		if err != nil {
			if !errors.Is(err, store.ErrNotFound) {
				t.Fatalf("%s: franchise %d: %v", name, id, err)
			}
			msg := err.Error()
			f.Error, f.ErrorKind = &msg, "not_found"
		}
		for _, s := range ss {
			f.IDs = append(f.IDs, s.ID)
		}
		c.Want.Franchise = append(c.Want.Franchise, f)
	}
	c.Want.Tables = sdChanged(t, seed, sdDump(t, e.dir))
	e.g.cases = append(e.g.cases, c)
}

// testCases re-creates the store scenarios of the package's mapping tests.
func (g *lyGen) testCases() {
	// TestDeriveFranchise
	e := g.env()
	e.add(11, "Show: One", "TV", 2020)
	e.add(12, "Show Two", "TV", 2022)
	e.add(13, "Show OVA", "OVA", 2021)
	e.add(14, "Show Movie", "MOVIE", 2023)
	e.add(15, "Lonely", "TV", 2019)
	e.sequel(11, 12, "SEQUEL")
	e.sequel(12, 13, "SEQUEL")
	e.sequel(13, 14, "SEQUEL")
	e.derive("test/derive_franchise")

	// TestDeriveKeepsManual
	e = g.env()
	e.add(11, "Show", "TV", 2020)
	e.mapping(11, "Mine", lyIP(3), 12, "manual")
	e.derive("test/keeps_manual")
	e.add(11, "Show", "TV", 2020)
	e.derive("test/keeps_manual/after_upsert")

	// TestDeriveAniListFallbackSkipsSeriesWithIDs
	e = g.env()
	e.add(11, "Alpha", "TV", 2020)
	e.add(12, "Other", "TV", 2021)
	e.extID("mal", "5", 12)
	e.sequel(11, 12, "SEQUEL")
	e.derive("test/anilist_fallback_skips_series_with_ids")

	// TestDeriveSkipsMusicAndUnknownFormat
	e = g.env()
	e.add(11, "Show", "TV", 2020)
	e.add(12, "Show Song", "MUSIC", 2020)
	e.add(13, "Show Unknown", "", 2021)
	e.add(14, "Show Two", "TV", 2022)
	e.sequel(11, 12, "SEQUEL")
	e.sequel(12, 13, "SEQUEL")
	e.sequel(13, 14, "SEQUEL")
	e.derive("test/skips_music_and_unknown_format")

	// TestDeriveClearsStaleAutoMapping
	e = g.env()
	e.add(11, "Show", "TV", 2020)
	e.add(12, "Show Song", "MUSIC", 2020)
	e.add(13, "Show Unknown", "", 2021)
	e.add(14, "Show Two", "TV", 2022)
	for id, season := range map[int64]int{11: 1, 12: 2, 13: 3, 14: 4} {
		_, err := e.st.SetShowMappingAuto(context.Background(), id, store.ShowMapping{Title: "Show", Season: lyIP(season)})
		e.fatal(err)
	}
	e.sequel(11, 12, "SEQUEL")
	e.sequel(12, 13, "SEQUEL")
	e.sequel(13, 14, "SEQUEL")
	e.derive("test/clears_stale_auto_mapping")

	// TestDeriveSequelSeasons
	e = g.env()
	e.add(11, "Youjo Senki II", "TV", 2026)
	e.sequel(11, 97, "PREQUEL")
	e.seasonFiles(11, 2, 6)
	e.add(21, "Honzuki no Gekokujou: Ryoushu no Youjo", "TV", 2026)
	e.sequel(21, 96, "PREQUEL")
	e.seasonFiles(21, 4, 3)
	e.add(31, "Tensei Shitara Slime Datta Ken 4th Season Part 1 & 2", "TV", 2026)
	e.sequel(31, 95, "PREQUEL")
	e.add(32, "Tensei Shitara Slime Datta Ken 4th Season Part 3", "TV", 2027)
	e.sequel(32, 31, "PREQUEL")
	e.add(41, "Kusuriya no Hitorigoto 3rd Season", "TV", 2026)
	e.sequel(41, 94, "PREQUEL")
	e.seasonFiles(41, 0, 2)
	e.seasonFiles(41, 3, 6)
	e.add(42, "Kusuriya no Hitorigoto 3rd Season Part 2", "TV", 2027)
	e.sequel(42, 41, "PREQUEL")
	e.add(51, "Re:Zero kara Hajimeru Isekai Seikatsu 3rd Season", "TV", 2024)
	e.sequel(51, 93, "PREQUEL")
	e.add(52, "Re:Zero kara Hajimeru Isekai Seikatsu 4th Season", "TV", 2026)
	e.sequel(52, 51, "PREQUEL")
	e.add(61, "Mushoku Tensei II: Isekai Ittara Honki Dasu", "TV", 2023)
	e.sequel(61, 92, "PREQUEL")
	e.add(62, "Mushoku Tensei II: Isekai Ittara Honki Dasu Part 2", "TV", 2024)
	e.sequel(62, 61, "PREQUEL")
	e.add(63, "Mushoku Tensei III: Isekai Ittara Honki Dasu", "TV", 2026)
	e.sequel(63, 62, "PREQUEL")
	e.add(64, "Mushoku Tensei III: Isekai Ittara Honki Dasu Part 2", "TV", 2027)
	e.sequel(64, 63, "PREQUEL")
	e.add(71, "Dorohedoro", "TV", 2020)
	e.add(72, "Dorohedoro Season 2", "ONA", 2026)
	e.sequel(72, 71, "PREQUEL")
	e.add(81, "Yasei no Last Boss ga Arawareta! 2nd Season", "ONA", 2026)
	e.sequel(81, 91, "PREQUEL")
	e.seasonFiles(81, 0, 4)
	e.seasonFiles(81, 2, 5)
	e.add(82, "Mob Psycho 100", "TV", 2016)
	e.add(83, "Kono Subarashii Sekai ni Shukufuku wo! 3", "TV", 2024)
	e.sequel(83, 90, "PREQUEL")
	e.add(84, "Some Show Season 2", "TV", 2025)
	e.sequel(84, 89, "PREQUEL")
	e.seasonFiles(84, 3, 4)
	e.add(85, "Natsume Yuujinchou Shichi", "TV", 2024)
	e.sequel(85, 99, "PREQUEL")
	e.episodes(31, 24)
	e.episodes(41, 12)
	e.episodes(61, 12)
	e.episodes(63, 13)
	e.derive("test/sequel_seasons")

	// TestDeriveFormats
	e = g.env()
	e.add(11, "Dorohedoro", "TV", 2020)
	e.add(12, "Dorohedoro Season 2", "ONA", 2026)
	e.sequel(12, 11, "PREQUEL")
	e.add(21, "Tongari Boushi no Atelier", "ONA", 2026)
	e.add(31, "Kaii", "TV_SHORT", 2024)
	e.add(41, "Show", "TV", 2020)
	e.add(42, "Show OVA", "OVA", 2021)
	e.sequel(42, 41, "PREQUEL")
	e.add(51, "Lone OVA", "OVA", 2019)
	e.add(61, "Side OVA", "OVA", 2022)
	e.sequel(61, 98, "PREQUEL")
	e.add(71, "Lone Special", "SPECIAL", 2023)
	e.add(81, "Song", "MUSIC", 2023)
	e.derive("test/formats")

	// TestFranchiseRootFromCache
	e = g.env()
	e.add(11, "Honzuki no Gekokujou: Ryoushu no Youjo", "TV", 2026)
	e.sequel(11, 93, "PREQUEL")
	e.seasonFiles(11, 4, 3)
	e.cache(93, "TV", lyIP(2024), "Honzuki no Gekokujou: Shisho ni Naru Tame ni wa Shudan wo Erandeiraremasen 3rd Season", "", 92)
	e.cache(92, "OVA", lyIP(2023), "Honzuki OVA", "", 91)
	e.cache(91, "TV", lyIP(2019), "Honzuki no Gekokujou: Shisho ni Naru Tame ni wa Shudan wo Erandeiraremasen", "")
	e.derive("test/franchise_root_from_cache")

	// TestManualMappingTakesRootYear (Derive keeps the manual mapping)
	e = g.env()
	e.add(11, "Youjo Senki II", "TV", 2026)
	e.sequel(11, 97, "PREQUEL")
	e.cache(97, "TV", lyIP(2017), "Youjo Senki", "")
	e.mapping(11, "Youjo Senki", lyIP(2), 0, "manual")
	e.derive("test/manual_mapping_takes_root_year")

	// TestNoCachedRootKeepsStrippedTitle
	e = g.env()
	e.add(11, "Youjo Senki II", "TV", 2026)
	e.sequel(11, 97, "PREQUEL")
	e.seasonFiles(11, 2, 3)
	e.derive("test/no_cached_root_keeps_stripped_title")

	// TestRootFromCatalogSeriesOfOtherComponent
	e = g.env()
	e.add(11, "Shingeki", "TV", 2019)
	e.add(13, "Attack 3rd Season", "TV", 2022)
	e.sequel(13, 12, "PREQUEL")
	e.seasonFiles(13, 3, 3)
	e.cache(12, "TV", lyIP(2020), "Attack 2nd Season", "", 11)
	e.derive("test/root_from_catalog_series_of_other_component")

	// TestDeriveEmptySanitizedTitleClearsAuto
	e = g.env()
	e.add(11, "Show", "TV", 2020)
	e.derive("test/empty_sanitized_title_clears_auto/1")
	e.add(11, "...", "TV", 2020)
	e.derive("test/empty_sanitized_title_clears_auto/2")
	e.add(12, "...", "TV", 2021)
	e.derive("test/empty_sanitized_title_clears_auto/3")

	// cour_test.go courEnv: the mapping part, both ID orders, known and unknown first cour.
	for _, swap := range []bool{false, true} {
		for _, partOneEps := range []int{12, 0} {
			for _, status := range []string{"FINISHED", ""} {
				e = g.env()
				one, two := int64(301), int64(302)
				if swap {
					one, two = two, one
				}
				var n1 *int
				if partOneEps > 0 {
					n1 = lyIP(partOneEps)
				}
				e.series(lySeries{ID: one, Romaji: "Spy Show", Format: "TV", Episodes: n1, Year: lyIP(2025), Status: status})
				e.series(lySeries{ID: two, Romaji: "Spy Show Part 2", Format: "TV", Episodes: lyIP(13), Year: lyIP(2026), Status: "FINISHED"})
				e.rels(one, lyRel("anilist", two, "SEQUEL"))
				e.rels(two, lyRel("anilist", one, "PREQUEL"))
				name := fmt.Sprintf("test/cour/swap=%v/eps=%d/status=%s", swap, partOneEps, status)
				e.derive(name)
			}
		}
	}
}

// Grid pools.
var (
	lyBases = []string{"Show", "Kusuriya no Hitorigoto", "Re:Zero kara Hajimeru Isekai Seikatsu",
		"Mob Psycho 100", "Shingeki no Kyojin", "Youjo Senki", "86", "Spy Show", "Dr. Stone",
		"Kaguya-sama: Love is War", "Overlord", "Natsume Yuujinchou", "...", "Fate/Zero",
		"Kono Subarashii Sekai ni Shukufuku wo!", "Hello?World*", "  Spaced   Out  ", "Mushoku Tensei: Isekai Ittara Honki Dasu"}
	lyEnglish = []string{"", "", "", "Attack on Titan", "The Apothecary Diaries", "KonoSuba", "Saga of Tanya the Evil",
		"Re:ZERO -Starting Life in Another World-", "Love is War Season 2", "Spy Show Part 2"}
	lyFormats  = []string{"TV", "TV", "TV", "TV", "TV_SHORT", "ONA", "OVA", "OVA", "SPECIAL", "MOVIE", "MUSIC", ""}
	lyOtherRel = []string{"SIDE_STORY", "PARENT", "ALTERNATIVE", "CHARACTER", "SPIN_OFF", "SUMMARY"}
)

// lyMarker is the title suffix of the k-th member (k from 0).
func lyMarker(r *rand.Rand, k int) string {
	n := k + 1
	ord := func(n int) string {
		switch n % 10 {
		case 1:
			if n%100 != 11 {
				return fmt.Sprintf("%dst", n)
			}
		case 2:
			if n%100 != 12 {
				return fmt.Sprintf("%dnd", n)
			}
		case 3:
			if n%100 != 13 {
				return fmt.Sprintf("%drd", n)
			}
		}
		return fmt.Sprintf("%dth", n)
	}
	romans := []string{"", "", "II", "III", "IV", "V", "VI"}
	opts := []string{
		"",
		fmt.Sprintf(" Season %d", n),
		fmt.Sprintf(" %s Season", ord(n)),
		" Part 2",
		" Part 1 & 2",
		fmt.Sprintf(" %s Season Part 2", ord(n)),
		" 2nd Cour",
		fmt.Sprintf(" %d", n),
		": The Final Season",
		" Final Season Part 2",
		" OVA",
		" Movie",
		" Cour 2",
	}
	if n < len(romans) && romans[n] != "" {
		opts = append(opts, " "+romans[n], " "+romans[n]+": Subtitle")
	}
	return opts[r.IntN(len(opts))]
}

// gridCases builds 320 generated catalogs.
func (g *lyGen) gridCases() {
	for i := range 320 {
		r := rand.New(rand.NewPCG(20261217, uint64(i)))
		e := g.env()
		type member struct {
			id      int64
			ext     string // anilist external id ("" none)
			malOnly bool
		}
		var all []member
		var outsideNext int64 = 900
		mode := r.IntN(3) // 0 plain, 1 every member has an anilist external id, 2 mixed
		nf := 1 + r.IntN(3)
		for f := range nf {
			base := lyBases[r.IntN(len(lyBases))]
			n := 1 + r.IntN(5)
			var ms []member
			for k := range n {
				id := int64(100*(f+1) + k + 1)
				if r.IntN(6) == 0 { // ids out of airing order
					id = int64(100*(f+1) + 50 - k)
				}
				s := lySeries{ID: id, Format: lyFormats[r.IntN(len(lyFormats))]}
				title := base + lyMarker(r, k)
				switch r.IntN(10) {
				case 0: // no romaji: the English title shows
					s.English = title
				case 1:
					s.Native = "ネイティブ" + strconv.Itoa(k)
				default:
					s.Romaji = title
				}
				if en := lyEnglish[r.IntN(len(lyEnglish))]; en != "" && s.English == "" {
					s.English = en + lyMarker(r, k)
				}
				if r.IntN(7) != 0 {
					s.Year = lyIP(2010 + 2*k + r.IntN(3))
				}
				switch r.IntN(8) {
				case 0, 1:
				case 2:
					s.Episodes = lyIP(0)
				default:
					s.Episodes = lyIP([]int{12, 13, 24, 25, 1}[r.IntN(5)])
				}
				e.series(s)
				m := member{id: id}
				switch {
				case mode == 1 || (mode == 2 && r.IntN(2) == 0):
					m.ext = strconv.FormatInt(id+5000, 10)
					e.extID("anilist", m.ext, id)
				case mode == 2 && r.IntN(3) == 0:
					m.malOnly = true
					e.extID("mal", strconv.FormatInt(id+7000, 10), id)
				}
				ms = append(ms, m)
			}
			// Relations between consecutive members, plus extras.
			rels := map[int64][]store.Relation{}
			ref := func(m member) store.Relation {
				if m.ext != "" {
					return store.Relation{Namespace: "anilist", RelatedID: m.ext}
				}
				if mode == 1 && r.IntN(4) == 0 { // a stale AniList-ID reference
					return store.Relation{Namespace: "anilist", RelatedID: strconv.FormatInt(m.id, 10)}
				}
				if r.IntN(12) == 0 {
					return store.Relation{Namespace: "mal", RelatedID: strconv.FormatInt(m.id+7000, 10)}
				}
				return store.Relation{Namespace: "anilist", RelatedID: strconv.FormatInt(m.id, 10)}
			}
			for k := 1; k < len(ms); k++ {
				prev, cur := ms[k-1], ms[k]
				switch r.IntN(5) {
				case 0, 1: // both directions
					x := ref(cur)
					x.RelationType = "SEQUEL"
					rels[prev.id] = append(rels[prev.id], x)
					y := ref(prev)
					y.RelationType = "PREQUEL"
					rels[cur.id] = append(rels[cur.id], y)
				case 2:
					x := ref(cur)
					x.RelationType = "SEQUEL"
					rels[prev.id] = append(rels[prev.id], x)
				case 3:
					y := ref(prev)
					y.RelationType = "PREQUEL"
					rels[cur.id] = append(rels[cur.id], y)
				default: // broken chain
					if r.IntN(2) == 0 {
						x := ref(cur)
						x.RelationType = lyOtherRel[r.IntN(len(lyOtherRel))]
						rels[prev.id] = append(rels[prev.id], x)
					}
				}
			}
			for _, m := range ms {
				if r.IntN(5) == 0 {
					o := ms[r.IntN(len(ms))]
					x := ref(o)
					x.RelationType = lyOtherRel[r.IntN(len(lyOtherRel))]
					rels[m.id] = append(rels[m.id], x)
				}
			}
			// The first member's prequel outside the catalog, maybe cached.
			if r.IntN(2) == 0 {
				out := outsideNext
				outsideNext += 10
				first := ms[0]
				rels[first.id] = append(rels[first.id], lyRel("anilist", out, "PREQUEL"))
				if r.IntN(3) != 0 {
					var pre []int64
					switch r.IntN(4) {
					case 0: // a further cached prequel
						pre = []int64{out + 1}
						var y *int
						if r.IntN(4) != 0 {
							y = lyIP(2000 + r.IntN(8))
						}
						e.cache(out+1, []string{"TV", "OVA", "ONA", "MOVIE"}[r.IntN(4)], y,
							[]string{"Root Show", "Root: Show II", "Root Show 2nd Season", ""}[r.IntN(4)],
							[]string{"", "Root English"}[r.IntN(2)])
					case 1: // back into another franchise of the catalog
						if len(all) > 0 {
							pre = []int64{all[r.IntN(len(all))].id}
						}
					case 2: // an uncached one
						pre = []int64{out + 2}
					}
					var y *int
					if r.IntN(5) != 0 {
						y = lyIP(2005 + r.IntN(6))
					}
					e.cache(out, []string{"TV", "TV", "TV_SHORT", "OVA", "SPECIAL", ""}[r.IntN(6)], y,
						base+[]string{"", " Season 1", " (Original)", " II"}[r.IntN(4)], "", pre...)
				}
			}
			// A sequel outside the catalog.
			if r.IntN(5) == 0 {
				last := ms[len(ms)-1]
				rels[last.id] = append(rels[last.id], lyRel("anilist", outsideNext+5, "SEQUEL"))
				outsideNext += 10
			}
			for _, m := range ms {
				if len(rels[m.id]) > 0 {
					e.rels(m.id, rels[m.id]...)
				}
			}
			all = append(all, ms...)
		}
		// A relation linking two franchises.
		if nf > 1 && r.IntN(4) == 0 {
			a, b := all[r.IntN(len(all))], all[r.IntN(len(all))]
			if a.id != b.id {
				rs, err := e.st.ListRelations(context.Background(), a.id)
				e.fatal(err)
				rs = append(rs, lyRel("anilist", b.id, []string{"SEQUEL", "PREQUEL"}[r.IntN(2)]))
				e.rels(a.id, rs...)
			}
		}
		// Files, mappings.
		for _, m := range all {
			switch r.IntN(6) {
			case 0:
				e.seasonFiles(m.id, []int{0, 1, 2, 3, 4}[r.IntN(5)], 1+r.IntN(4))
				if r.IntN(2) == 0 {
					e.seasonFiles(m.id, []int{2, 3}[r.IntN(2)], 1+r.IntN(3))
				}
			case 1:
				e.files(m.id, []int{2, 3}[r.IntN(2)], 2, []store.FileStatus{store.FileUnknown, store.FileIgnored}[r.IntN(2)], r.IntN(2) == 0)
			}
			switch r.IntN(10) {
			case 0:
				var season *int
				if r.IntN(4) != 0 {
					season = lyIP(r.IntN(4))
				}
				e.mapping(m.id, []string{"Mine", "", "Show"}[r.IntN(3)], season, []int{0, 12}[r.IntN(2)], "manual")
			case 1, 2:
				e.mapping(m.id, []string{"Stale", "Show", ""}[r.IntN(3)], lyIP(r.IntN(5)), []int{0, 13}[r.IntN(2)], "auto")
			case 3:
				e.mapping(m.id, "Leftover", lyIP(2), 0, "")
			}
		}
		name := fmt.Sprintf("grid/%03d", i)
		e.derive(name)
	}
}

// fixtureMedia is the shape of testdata/catalog/anilist.json the case below reads.
type lyFixtureMedia struct {
	ID    int64 `json:"id"`
	Title struct {
		Romaji  string `json:"romaji"`
		English string `json:"english"`
		Native  string `json:"native"`
	} `json:"title"`
	Format     string              `json:"format"`
	Status     string              `json:"status"`
	Episodes   *int                `json:"episodes"`
	SeasonYear *int                `json:"seasonYear"`
	StartDate  struct{ Year *int } `json:"startDate"`
	Relations  struct {
		Edges []struct {
			RelationType string `json:"relationType"`
			Node         struct {
				ID int64 `json:"id"`
			} `json:"node"`
		} `json:"edges"`
	} `json:"relations"`
}

// fixtureCase seeds the fixture catalog's series and relations the way the AniList sync
// writes them (internal/library/helpers_test.go seedStore, without titles).
func (g *lyGen) fixtureCase() {
	b, err := os.ReadFile(filepath.Join("..", "..", "testdata", "catalog", "anilist.json"))
	if err != nil {
		g.t.Fatal(err)
	}
	var cat []lyFixtureMedia
	if err := json.Unmarshal(b, &cat); err != nil {
		g.t.Fatal(err)
	}
	e := g.env()
	ctx := context.Background()
	err = e.st.WithTx(ctx, func(tx *store.Tx) error {
		for _, m := range cat {
			s := store.Series{ID: m.ID, TitleRomaji: m.Title.Romaji, TitleEnglish: m.Title.English,
				TitleNative: m.Title.Native, Format: m.Format, AiringStatus: m.Status, Episodes: m.Episodes,
				SeasonYear: m.SeasonYear, ListStatus: "CURRENT", Monitored: true}
			if s.SeasonYear == nil {
				s.SeasonYear = m.StartDate.Year
			}
			if err := tx.UpsertSeries(ctx, s); err != nil {
				return err
			}
			var rels []store.Relation
			for _, ed := range m.Relations.Edges {
				rels = append(rels, lyRel("anilist", ed.Node.ID, ed.RelationType))
			}
			if err := tx.ReplaceRelations(ctx, m.ID, rels); err != nil {
				return err
			}
		}
		return nil
	})
	e.fatal(err)
	// Franchise on a few series of known franchises (Frieren, Mob Psycho 100, Re:Zero,
	// Shingeki no Kyojin, Kaguya-sama, Bocchi), not on all 1,000.
	e.derive("fixture", 154587, 182255, 21507, 101338, 21355, 108632, 16498, 101921, 112641, 130003)
}

// sanitizeInputs are SanitizeName's inputs: every title of the fixture catalog plus edge cases.
func (g *lyGen) sanitizeInputs() []string {
	b, err := os.ReadFile(filepath.Join("..", "..", "testdata", "catalog", "anilist.json"))
	if err != nil {
		g.t.Fatal(err)
	}
	var cat []lyFixtureMedia
	if err := json.Unmarshal(b, &cat); err != nil {
		g.t.Fatal(err)
	}
	seen := map[string]bool{}
	var out []string
	add := func(s string) {
		if !seen[s] {
			seen[s] = true
			out = append(out, s)
		}
	}
	for _, m := range cat {
		add(m.Title.Romaji)
		add(m.Title.English)
		add(m.Title.Native)
	}
	for _, s := range []string{
		"", " ", "...", ". . .", "a.", "a. ", "a .", ".hidden", "..x..", "Re:Zero  kara?", `<>:"/\|?*`,
		`a<b>c:d"e/f\g|h?i*j`, "Fate/Zero", "C:\\path\\name", "tab\there", "new\nline", "cr\rlf",
		"bell\x07x", "del\x7fx", "esc\x1bx", "nul\x00x", "nbsp\u00a0x", "ideo\u3000space", "nel\u0085x",
		"zwsp\u200bx", "lrm\u200ex", "em\u2003space", "  lead and trail  ", "trail dots...", "trail . . ",
		"Mob Psycho 100 III", "Kaguya-sama: Love is War?", "Is the Order a Rabbit??", "Steins;Gate",
		"Ore no Imouto ga Konna ni Kawaii Wake ga Nai.", "Danshi Koukousei no Nichijou", "ア　イ",
		strings.Repeat("Long Title ", 40), strings.Repeat("x", 300) + "...", "émoji 🎉 title", "\u00a0\u00a0",
		"x\u2028y", "x\u2029y", "x\u0080y", "x\u009fy", "\ufeffbom",
	} {
		add(s)
	}
	return out
}

func TestWriteStoreLayoutOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	g := &lyGen{t: t, names: map[string]bool{}}
	g.testCases()
	g.gridCases()
	g.fixtureCase()

	var b strings.Builder
	b.WriteString(`{"masked": [], "sanitize": [` + "\n")
	ins := g.sanitizeInputs()
	for i, s := range ins {
		j, err := json.Marshal(map[string]string{"in": s, "out": SanitizeName(s)})
		if err != nil {
			t.Fatal(err)
		}
		b.Write(j)
		if i < len(ins)-1 {
			b.WriteString(",")
		}
		b.WriteString("\n")
	}
	b.WriteString(`], "cases": [` + "\n")
	for i, c := range g.cases {
		j, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		b.Write(j)
		if i < len(g.cases)-1 {
			b.WriteString(",")
		}
		b.WriteString("\n")
	}
	b.WriteString("]}\n")
	if err := os.WriteFile(out, []byte(b.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("%d cases, %d sanitize rows", len(g.cases), len(ins))
}
