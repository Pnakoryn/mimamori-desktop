// SPDX-License-Identifier: GPL-3.0-or-later

package recognition

// Writes the Go oracle for mimamori-desktop's recognition store glue (#38, packet 6):
// LoadCatalog, LoadOverrides and the Editor (aliases, pins, ignore patterns, extra queries,
// Reload) against a seeded v0.1.0 store. Each case records the seed rows, the call, the
// result or error, the tables the call changed and, when the Editor has an engine, how the
// engine identifies a fixed set of probe names afterwards (the proof that the engine was
// brought up to date). Needs storedump_oracle_test.go in this package. Run:
//
//	ORACLE_OUT=/path/store_recognition.json go test ./internal/recognition -run TestWriteStoreRecognitionOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/provider"
	"github.com/Pnakoryn/mimamori/internal/relations"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// srClock is the fixed time the seed's clock columns are set to.
const srClock = 1_700_000_000

type srWSeries struct {
	ID                      int64
	Romaji, English, Native string
	Format, Status          string
	Episodes, Next, Year    *int
	Titles                  []store.SeriesTitle
	IDs                     []store.ExternalID
	Rels                    []store.Relation
}

type srQuery struct {
	SeriesID int64
	Query    string
}

type srWorld struct {
	Series  []srWSeries
	Pins    []store.Pin
	Ignores []store.IgnorePattern
	Queries []srQuery
}

func (w srWorld) clone() srWorld {
	c := srWorld{Pins: append([]store.Pin(nil), w.Pins...),
		Ignores: append([]store.IgnorePattern(nil), w.Ignores...),
		Queries: append([]srQuery(nil), w.Queries...)}
	for _, s := range w.Series {
		s.Titles = append([]store.SeriesTitle(nil), s.Titles...)
		s.IDs = append([]store.ExternalID(nil), s.IDs...)
		s.Rels = append([]store.Relation(nil), s.Rels...)
		c.Series = append(c.Series, s)
	}
	return c
}

func (w *srWorld) series(id int64) *srWSeries {
	for i := range w.Series {
		if w.Series[i].ID == id {
			return &w.Series[i]
		}
	}
	return nil
}

func (w *srWorld) addTitle(id int64, text string, kind store.TitleKind) {
	s := w.series(id)
	prov := ""
	if kind == store.TitleMain || kind == store.TitleSynonym {
		prov = "anilist"
	}
	s.Titles = append(s.Titles, store.SeriesTitle{SeriesID: id, Title: text, Kind: kind,
		Normalized: Normalize(text, LevelFull), Provider: prov})
}

type srProbe struct {
	Name string `json:"name"`
	Hash string `json:"hash"`
}

type srProbeResult struct {
	SeriesID   int64       `json:"series_id"`
	Identified bool        `json:"identified"`
	Method     string      `json:"method"`
	Confidence float64     `json:"confidence"`
	Ignored    bool        `json:"ignored"`
	Redirected bool        `json:"redirected"`
	Episodes   *[2]float64 `json:"episodes"`
	Tied       []int64     `json:"tied"`
}

type srWant struct {
	Result      any                `json:"result"`
	Error       *string            `json:"error"`
	ErrorKind   string             `json:"error_kind,omitempty"`
	ErrorPrefix string             `json:"error_prefix,omitempty"`
	Probes      []srProbeResult    `json:"probes,omitempty"`
	Tables      map[string][]sdRow `json:"tables"`
}

type srCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want srWant             `json:"want"`
}

type srTitleJSON struct {
	Text string `json:"text"`
	Kind string `json:"kind"`
}

type srSeriesJSON struct {
	ID           int64         `json:"id"`
	AniListID    *int64        `json:"anilist_id"`
	Format       string        `json:"format"`
	Status       string        `json:"status"`
	Episodes     int           `json:"episodes"`
	NextAiringEp int           `json:"next_airing_ep"`
	Year         int           `json:"year"`
	Titles       []srTitleJSON `json:"titles"`
	Sequels      []int64       `json:"sequels"`
	Prequels     []int64       `json:"prequels"`
	Parents      []int64       `json:"parents"`
}

func srNonNil(v []int64) []int64 {
	if v == nil {
		return []int64{}
	}
	return v
}

// srCatalogJSON is a catalog in the shape of mimamori-core's recognition::Series: the
// external IDs reduce to anilist_id (null: no external IDs, so the ID is the AniList ID;
// 0: none in the anilist namespace or not a number), as the engine's relID reads them.
func srCatalogJSON(t *testing.T, cat []Series) []srSeriesJSON {
	out := []srSeriesJSON{}
	for _, s := range cat {
		j := srSeriesJSON{ID: s.ID, Format: s.Format, Status: s.Status, Episodes: s.Episodes,
			NextAiringEp: s.NextAiringEp, Year: s.Year, Titles: []srTitleJSON{},
			Sequels: srNonNil(s.Sequels), Prequels: srNonNil(s.Prequels), Parents: srNonNil(s.Parents)}
		if len(s.IDs) > 0 {
			var a int64
			if v, ok := s.IDs.Get(provider.NSAniList); ok {
				if n, err := strconv.Atoi(v); err == nil {
					if n < 0 || n > math.MaxUint32 {
						t.Fatalf("series %d: AniList ID %q outside u32", s.ID, v)
					}
					a = int64(n)
				}
			}
			j.AniListID = &a
		}
		for _, ti := range s.Titles {
			j.Titles = append(j.Titles, srTitleJSON{Text: ti.Text, Kind: string(ti.Kind)})
		}
		out = append(out, j)
	}
	return out
}

func srDSN(dir string) string {
	return filepath.Join(dir, "mimamori.db") + "?_pragma=foreign_keys(1)&_pragma=busy_timeout(5000)"
}

// srExec runs statements through a second connection, as another writer would.
func srExec(t *testing.T, dir string, stmts ...string) {
	t.Helper()
	if len(stmts) == 0 {
		return
	}
	db, err := sql.Open("sqlite", srDSN(dir))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	for _, s := range stmts {
		if _, err := db.Exec(s); err != nil {
			t.Fatalf("%s: %v", s, err)
		}
	}
}

// srCheckSeq fails when an AUTOINCREMENT table's sequence is above its largest id: the Rust
// side seeds rows with explicit ids, which leaves the sequence at the largest id.
func srCheckSeq(t *testing.T, dir string) {
	t.Helper()
	db, err := sql.Open("sqlite", srDSN(dir))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	for _, tbl := range []string{"pins", "ignore_patterns"} {
		var seq, maxID sql.NullInt64
		_ = db.QueryRow(`SELECT seq FROM sqlite_sequence WHERE name = ?`, tbl).Scan(&seq)
		if err := db.QueryRow(`SELECT MAX(id) FROM ` + tbl).Scan(&maxID); err != nil {
			t.Fatal(err)
		}
		if seq.Int64 != maxID.Int64 {
			t.Fatalf("%s: sequence %d, max id %d", tbl, seq.Int64, maxID.Int64)
		}
	}
}

// srBuild writes w into a fresh store through the store API, the way the list sync and the
// Editor do, then pins the clock columns.
func srBuild(t *testing.T, w srWorld) (string, *store.Store) {
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	now := time.Unix(srClock, 0)
	err = st.WithTx(ctx, func(tx *store.Tx) error {
		for _, s := range w.Series {
			row := store.Series{ID: s.ID, TitleRomaji: s.Romaji, TitleEnglish: s.English,
				TitleNative: s.Native, Format: s.Format, AiringStatus: s.Status, Episodes: s.Episodes,
				NextAiringEp: s.Next, SeasonYear: s.Year, ListStatus: "CURRENT", Monitored: true}
			if err := tx.UpsertSeries(ctx, row); err != nil {
				return err
			}
		}
		for _, s := range w.Series {
			for _, ti := range s.Titles {
				if err := tx.UpsertTitle(ctx, ti); err != nil {
					return err
				}
			}
			for _, x := range s.IDs {
				if err := tx.PutExternalID(ctx, x); err != nil {
					return err
				}
			}
			if err := tx.ReplaceRelations(ctx, s.ID, s.Rels); err != nil {
				return err
			}
		}
		for _, p := range w.Pins {
			if err := tx.AddPin(ctx, p, now); err != nil {
				return err
			}
		}
		for _, ig := range w.Ignores {
			if err := tx.AddIgnorePattern(ctx, ig.SeriesID, ig.Pattern); err != nil {
				return err
			}
		}
		for _, q := range w.Queries {
			if err := tx.AddSeriesQuery(ctx, q.SeriesID, q.Query); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	srExec(t, dir, fmt.Sprintf(`UPDATE series SET updated_at = %d`, srClock),
		fmt.Sprintf(`UPDATE external_ids SET updated_at = %d`, srClock))
	srCheckSeq(t, dir)
	return dir, st
}

func srProbeOf(m Match) srProbeResult {
	r := srProbeResult{SeriesID: m.SeriesID, Identified: m.Identified, Method: string(m.Method),
		Confidence: math.Round(m.Confidence*1e9) / 1e9, Ignored: m.Ignored, Redirected: m.Redirected,
		Tied: srNonNil(m.Tied)}
	if m.Episodes != nil {
		r.Episodes = &[2]float64{m.Episodes.First, m.Episodes.Last}
	}
	return r
}

type srGen struct {
	t     *testing.T
	rel   *relations.Table
	cases []srCase
	names map[string]bool
}

// run seeds w, builds the Editor (with an engine loaded by Reload when engine is set), runs
// before through a second connection, makes the call and records the case.
func (g *srGen) run(name string, w srWorld, call map[string]any, before []string, probes []srProbe) {
	t := g.t
	t.Helper()
	if g.names[name] {
		t.Fatalf("duplicate case %q", name)
	}
	g.names[name] = true
	ctx := context.Background()
	dir, st := srBuild(t, w)
	defer func() { _ = st.Close() }()
	seed := sdDump(t, dir)
	engine, _ := call["engine"].(bool)
	ed := &Editor{Store: st}
	if engine {
		ed.Engine = NewEngine(Options{Relations: g.rel})
		if err := ed.Reload(ctx); err != nil {
			t.Fatal(err)
		}
	}
	if len(before) > 0 {
		call["before"] = before
	}
	srExec(t, dir, before...)
	str := func(k string) string { s, _ := call[k].(string); return s }
	sid := func() int64 { v, _ := call["series_id"].(int64); return v }
	kind := func() store.PinKind { return store.PinKind(str("kind")) }

	var result any
	var err error
	switch fn := call["fn"]; fn {
	case "load_catalog":
		var cat []Series
		cat, err = LoadCatalog(ctx, st)
		result = srCatalogJSON(t, cat)
	case "load_overrides":
		var o Overrides
		o, err = LoadOverrides(ctx, st)
		pins, igs := []map[string]any{}, []map[string]any{}
		for _, p := range o.Pins {
			pins = append(pins, map[string]any{"kind": string(p.Kind), "key": p.Key, "series_id": p.SeriesID})
		}
		for _, i := range o.Ignores {
			igs = append(igs, map[string]any{"series_id": i.SeriesID, "pattern": i.Pattern})
		}
		result = map[string]any{"pins": pins, "ignores": igs}
	case "list_aliases":
		var as []string
		as, err = ed.ListAliases(ctx, sid())
		if as == nil {
			as = []string{}
		}
		result = as
	case "reload":
		err = ed.Reload(ctx)
	case "add_alias":
		err = ed.AddAlias(ctx, sid(), str("text"))
	case "remove_alias":
		err = ed.RemoveAlias(ctx, sid(), str("text"))
	case "add_pin", "remove_pin":
		// What the key normalises to, for the Rust test to check mimamori-core against.
		if k, kerr := normalizePinKey(kind(), str("key")); kerr != nil {
			call["key_check"] = map[string]any{"err": kerr.Error()}
		} else {
			call["key_check"] = map[string]any{"ok": k}
		}
		if fn == "add_pin" {
			err = ed.AddPin(ctx, kind(), str("key"), sid())
		} else {
			err = ed.RemovePin(ctx, kind(), str("key"))
		}
	case "add_ignore":
		call["pattern_valid"] = ValidatePattern(str("pattern")) == nil
		err = ed.AddIgnore(ctx, sid(), str("pattern"))
	case "remove_ignore":
		err = ed.RemoveIgnore(ctx, sid(), str("pattern"))
	case "add_query":
		err = ed.AddQuery(ctx, sid(), str("query"))
	case "remove_query":
		err = ed.RemoveQuery(ctx, sid(), str("query"))
	default:
		t.Fatalf("unknown fn %v", fn)
	}
	c := srCase{Name: name, Seed: seed, Call: call}
	if err != nil {
		msg := err.Error()
		c.Want.Error = &msg
		switch {
		case errors.Is(err, store.ErrNotFound):
			c.Want.ErrorKind = "not_found"
		case strings.HasPrefix(msg, "invalid ignore pattern "):
			c.Want.ErrorKind = "invalid_pattern"
			c.Want.ErrorPrefix = fmt.Sprintf("invalid ignore pattern %q: ", str("pattern"))
			if !strings.HasPrefix(msg, c.Want.ErrorPrefix) {
				t.Fatalf("%s: %q lacks prefix %q", name, msg, c.Want.ErrorPrefix)
			}
		case strings.HasPrefix(msg, "store:") || strings.HasPrefix(msg, "recognition:"):
			t.Fatalf("%s: unexpected store error %v", name, err)
		default:
			c.Want.ErrorKind = "invalid"
		}
	} else {
		c.Want.Result = result
	}
	// Pins the Editor added carry the wall clock (masked on the Rust side); zero them so two
	// runs write the same bytes.
	srExec(t, dir, fmt.Sprintf(`UPDATE pins SET created_at = 0 WHERE created_at > %d`, srClock))
	c.Want.Tables = sdChanged(t, seed, sdDump(t, dir))
	if engine {
		c.Call["probes"] = probes
		c.Want.Probes = []srProbeResult{}
		for _, p := range probes {
			c.Want.Probes = append(c.Want.Probes, srProbeOf(ed.Engine.IdentifyRelease(p.Name, p.Hash)))
		}
	}
	g.cases = append(g.cases, c)
}

// srFixtureWorld is the main world: franchises of the fixture catalog (Steins;Gate,
// DanMachi, Koi to Uso, Frieren) stored the way the AniList sync stores them. 10863 has no
// external IDs (an AniList-keyed row, as hand-built catalogs are).
func srFixtureWorld(t *testing.T) srWorld {
	b, err := os.ReadFile(filepath.Join("..", "..", "testdata", "catalog", "anilist.json"))
	if err != nil {
		t.Fatal(err)
	}
	var ms []fixtureMedia
	if err := json.Unmarshal(b, &ms); err != nil {
		t.Fatal(err)
	}
	byID := map[int64]fixtureMedia{}
	for _, m := range ms {
		byID[m.ID] = m
	}
	var w srWorld
	for _, id := range []int64{9253, 10863, 21127, 20920, 21660, 101167, 101501, 154587, 182255, 170068} {
		m, ok := byID[id]
		if !ok {
			t.Fatalf("fixture lacks %d", id)
		}
		s := srWSeries{ID: id, Romaji: m.Title.Romaji, English: m.Title.English, Native: m.Title.Native,
			Format: m.Format, Status: m.Status, Episodes: m.Episodes, Year: m.SeasonYear}
		if s.Year == nil {
			s.Year = m.StartDate.Year
		}
		if m.NextAiringEpisode != nil {
			n := m.NextAiringEpisode.Episode
			s.Next = &n
		}
		w.Series = append(w.Series, s)
		seen := map[string]bool{}
		for _, ti := range []string{m.Title.Romaji, m.Title.English, m.Title.Native} {
			if ti = strings.TrimSpace(ti); ti != "" && !seen[ti] {
				seen[ti] = true
				w.addTitle(id, ti, store.TitleMain)
			}
		}
		for i, ti := range m.Synonyms {
			if i >= 3 {
				break // keeps the file small; three show the kind as well as all
			}
			if ti = strings.TrimSpace(ti); ti != "" && !seen[ti] {
				seen[ti] = true
				w.addTitle(id, ti, store.TitleSynonym)
			}
		}
		ws := w.series(id)
		if id != 10863 {
			ws.IDs = append(ws.IDs, store.ExternalID{Namespace: "anilist", ID: strconv.FormatInt(id, 10),
				SeriesID: id, Source: "list:anilist", Entry: true})
		}
		for _, e := range m.Relations.Edges {
			ws.Rels = append(ws.Rels, store.Relation{SeriesID: id, Namespace: "anilist",
				RelatedID: strconv.FormatInt(e.Node.ID, 10), RelationType: e.RelationType})
		}
	}
	return w
}

const (
	srAliasMiss = "[Techmod] Koi to Uso Isshou no Koi Ova (DVD 480p) [CC7DD6F5]"
	srAlias     = "Koi to Uso Isshou no Koi"
	srDanName   = "[Kametsu] DanMachi - OVA 01 (BD 1080p) [ABCD1234]"
	srHash      = "0123456789abcdef0123456789abcdef01234567"
	srDub       = "[Group] Steins;Gate (Dub) - 01 [1080p]"
	srSub       = "[Group] Steins;Gate - 01 [1080p]"
)

var srFixtureProbes = []srProbe{
	{Name: srAliasMiss},
	{Name: srDanName, Hash: srHash},
	{Name: srDanName, Hash: "ffffffffffffffffffffffffffffffffffffffff"},
	{Name: "[Group] DanMachiXYZ - 01"},
	{Name: "[Group] DanMachi: Sword Oratoria - 03"},
	{Name: srDub},
	{Name: srSub},
	{Name: "[SubsPlease] Sousou no Frieren - 30 (1080p).mkv"},
	{Name: "[SubsPlease] Sousou no Frieren S2 - 03 (1080p).mkv"},
	{Name: "[Erai-raws] Dungeon ni Deai wo Motomeru no wa Machigatteiru Darou ka II - 05 [1080p]"},
	{Name: "[Group] Okabe Lab Files - 02 [720p]"},
}

func srCall(fn string, engine bool, kv ...any) map[string]any {
	c := map[string]any{"fn": fn, "engine": engine}
	for i := 0; i+1 < len(kv); i += 2 {
		c[kv[i].(string)] = kv[i+1]
	}
	return c
}

func (g *srGen) fixtureCases() {
	base := srFixtureWorld(g.t)
	p := srFixtureProbes
	run := func(name string, w srWorld, call map[string]any, before ...string) {
		g.run("fixture/"+name, w, call, before, p)
	}
	// Variants of the world.
	withAlias := base.clone()
	withAlias.addTitle(101501, srAlias, store.TitleUser)
	withAlias.addTitle(101501, "Love and Lies OVA alias", store.TitleUser)
	withAlias.addTitle(9253, "Okabe Lab Files", store.TitleUser)
	withAlias.addTitle(9253, "Steins Gate Folder", store.TitleFolder)
	withOv := withAlias.clone()
	withOv.Pins = []store.Pin{
		{Kind: store.PinInfoHash, Key: srHash, SeriesID: 21660},
		{Kind: store.PinPrefix, Key: "danmachi", SeriesID: 21660},
		{Kind: store.PinPrefix, Key: "steins gate 0", SeriesID: 21127},
	}
	withOv.Ignores = []store.IgnorePattern{
		{SeriesID: 9253, Pattern: `\bdub\b`},
		{SeriesID: 0, Pattern: `\bRaw\b`},
		{SeriesID: 0, Pattern: `(`}, // a hand-edited row: skipped by the engine
	}
	withOv.Queries = []srQuery{{9253, "steins gate 1080p"}, {9253, "steins;gate bd"}, {154587, "frieren"}}

	// Loading.
	run("load_catalog/base", base, srCall("load_catalog", false))
	run("load_catalog/aliases", withAlias, srCall("load_catalog", false))
	run("load_overrides/empty", base, srCall("load_overrides", false))
	run("load_overrides/full", withOv, srCall("load_overrides", false))
	run("reload/base", base, srCall("reload", true))
	run("reload/overrides", withOv, srCall("reload", true))
	run("reload/no_engine", withOv, srCall("reload", false))

	// TestAliasMakesMissConfident.
	run("add_alias/miss_confident", base, srCall("add_alias", true, "series_id", int64(101501), "text", srAlias))
	run("add_alias/trimmed", base, srCall("add_alias", true, "series_id", int64(101501), "text", "  "+srAlias+"\t"))
	run("add_alias/no_engine", base, srCall("add_alias", false, "series_id", int64(101501), "text", srAlias))
	run("add_alias/again", withAlias, srCall("add_alias", true, "series_id", int64(101501), "text", srAlias))
	run("add_alias/second", withAlias, srCall("add_alias", true, "series_id", int64(9253), "text", "Hououin Kyouma Chronicles"))
	run("add_alias/unicode", base, srCall("add_alias", true, "series_id", int64(154587), "text", "フリーレン 旅"))
	run("remove_alias/miss_again", withAlias, srCall("remove_alias", true, "series_id", int64(101501), "text", srAlias))
	run("remove_alias/trimmed", withAlias, srCall("remove_alias", true, "series_id", int64(9253), "text", " Okabe Lab Files "))
	run("remove_alias/no_engine", withAlias, srCall("remove_alias", false, "series_id", int64(101501), "text", srAlias))
	// TestAliasRejectsExistingTitle.
	run("add_alias/main_title", base, srCall("add_alias", true, "series_id", int64(101501), "text", "Koi to Uso: Isshou no Koi/Koi no Kimochi"))
	run("add_alias/synonym", base, srCall("add_alias", true, "series_id", int64(20920), "text", "DanMachi"))
	run("add_alias/folder", withAlias, srCall("add_alias", true, "series_id", int64(9253), "text", "Steins Gate Folder"))
	run("add_alias/other_series_title", base, srCall("add_alias", true, "series_id", int64(21127), "text", "Steins;Gate"))
	run("add_alias/no_letters", base, srCall("add_alias", true, "series_id", int64(1), "text", "!!!"))
	run("add_alias/empty", base, srCall("add_alias", true, "series_id", int64(9253), "text", "   "))
	run("add_alias/unknown_series", base, srCall("add_alias", true, "series_id", int64(-5), "text", "Whatever"))
	run("remove_alias/main_title", base, srCall("remove_alias", true, "series_id", int64(101501), "text", "Koi to Uso: Isshou no Koi/Koi no Kimochi"))
	run("remove_alias/folder", withAlias, srCall("remove_alias", true, "series_id", int64(9253), "text", "Steins Gate Folder"))
	run("remove_alias/missing", withAlias, srCall("remove_alias", true, "series_id", int64(101501), "text", "Never Added"))
	run("remove_alias/unknown_series", base, srCall("remove_alias", true, "series_id", int64(4242), "text", srAlias))
	run("list_aliases/two", withAlias, srCall("list_aliases", false, "series_id", int64(101501)))
	run("list_aliases/folder_not_alias", withAlias, srCall("list_aliases", false, "series_id", int64(9253)))
	run("list_aliases/none", base, srCall("list_aliases", false, "series_id", int64(20920)))
	run("list_aliases/unknown_series", base, srCall("list_aliases", false, "series_id", int64(4242)))

	// TestPinOverridesFuzzyResult.
	run("add_pin/hash_upper", base, srCall("add_pin", true, "kind", "infohash", "key", strings.ToUpper(srHash), "series_id", int64(21660)))
	run("add_pin/hash_spaces", base, srCall("add_pin", true, "kind", "infohash", "key", " "+srHash+" ", "series_id", int64(21660)))
	run("add_pin/hash_64", base, srCall("add_pin", true, "kind", "infohash", "key", strings.Repeat("ab", 32), "series_id", int64(9253)))
	run("add_pin/hash_bad", base, srCall("add_pin", true, "kind", "infohash", "key", "xyz", "series_id", int64(21660)))
	run("add_pin/hash_not_hex", base, srCall("add_pin", true, "kind", "infohash", "key", strings.Repeat("g", 40), "series_id", int64(21660)))
	run("add_pin/hash_no_engine", base, srCall("add_pin", false, "kind", "infohash", "key", srHash, "series_id", int64(21660)))
	run("add_pin/hash_moves", withOv, srCall("add_pin", true, "kind", "infohash", "key", srHash, "series_id", int64(20920)))
	run("add_pin/prefix", base, srCall("add_pin", true, "kind", "prefix", "key", "DanMachi", "series_id", int64(21660)))
	run("add_pin/prefix_punct", base, srCall("add_pin", true, "kind", "prefix", "key", "  Steins;Gate ", "series_id", int64(10863)))
	run("add_pin/prefix_no_letters", base, srCall("add_pin", true, "kind", "prefix", "key", "!!!", "series_id", int64(21660)))
	run("add_pin/prefix_same_key", withOv, srCall("add_pin", true, "kind", "prefix", "key", "DANMACHI", "series_id", int64(21660)))
	run("add_pin/unknown_series", base, srCall("add_pin", true, "kind", "prefix", "key", "DanMachi", "series_id", int64(4242)))
	run("remove_pin/hash", withOv, srCall("remove_pin", true, "kind", "infohash", "key", strings.ToUpper(srHash)))
	run("remove_pin/prefix", withOv, srCall("remove_pin", true, "kind", "prefix", "key", "DanMachi"))
	run("remove_pin/no_engine", withOv, srCall("remove_pin", false, "kind", "prefix", "key", "Steins Gate 0"))
	run("remove_pin/missing", withOv, srCall("remove_pin", true, "kind", "infohash", "key", strings.Repeat("f", 40)))
	run("remove_pin/wrong_kind", withOv, srCall("remove_pin", true, "kind", "prefix", "key", srHash))
	run("remove_pin/bad_key", withOv, srCall("remove_pin", true, "kind", "infohash", "key", "nothex"))

	// TestIgnorePatterns.
	run("add_ignore/per_series", base, srCall("add_ignore", true, "series_id", int64(9253), "pattern", `\bdub\b`))
	run("add_ignore/global", withOv, srCall("add_ignore", true, "series_id", int64(0), "pattern", `\[Group\]`))
	run("add_ignore/invalid", base, srCall("add_ignore", true, "series_id", int64(0), "pattern", `(`))
	run("add_ignore/invalid_class", base, srCall("add_ignore", true, "series_id", int64(9253), "pattern", `[a-`))
	run("add_ignore/duplicate", withOv, srCall("add_ignore", true, "series_id", int64(9253), "pattern", `\bdub\b`))
	run("add_ignore/unknown_series", base, srCall("add_ignore", true, "series_id", int64(4242), "pattern", `dub`))
	run("add_ignore/no_engine", base, srCall("add_ignore", false, "series_id", int64(0), "pattern", `\[Group\]`))
	run("remove_ignore/global", withOv, srCall("remove_ignore", true, "series_id", int64(0), "pattern", `\bRaw\b`))
	run("remove_ignore/per_series", withOv, srCall("remove_ignore", true, "series_id", int64(9253), "pattern", `\bdub\b`))
	run("remove_ignore/invalid_row", withOv, srCall("remove_ignore", true, "series_id", int64(0), "pattern", `(`))
	run("remove_ignore/wrong_series", withOv, srCall("remove_ignore", true, "series_id", int64(0), "pattern", `\bdub\b`))
	run("remove_ignore/missing", base, srCall("remove_ignore", true, "series_id", int64(0), "pattern", `x`))

	// Queries.
	run("add_query/new", base, srCall("add_query", false, "series_id", int64(9253), "query", "  steins gate 1080p "))
	run("add_query/with_engine", withOv, srCall("add_query", true, "series_id", int64(20920), "query", "danmachi"))
	run("add_query/duplicate", withOv, srCall("add_query", false, "series_id", int64(9253), "query", "steins gate 1080p"))
	run("add_query/empty", base, srCall("add_query", false, "series_id", int64(9253), "query", " \t "))
	run("add_query/unknown_series", base, srCall("add_query", false, "series_id", int64(4242), "query", "x"))
	run("remove_query/trimmed", withOv, srCall("remove_query", false, "series_id", int64(9253), "query", " steins;gate bd "))
	run("remove_query/missing", withOv, srCall("remove_query", false, "series_id", int64(9253), "query", "nope"))
	run("remove_query/other_series", withOv, srCall("remove_query", false, "series_id", int64(20920), "query", "frieren"))

	// Reload after another writer changed the store (TestAliasMakesMissConfident's fresh
	// engine; a series merged away leaves the index).
	run("reload/alias_added", base, srCall("reload", true),
		`INSERT INTO series_titles (series_id, title, kind, normalized) VALUES (101501, 'Koi to Uso Isshou no Koi', 'user', 'koitousoisshounokoi')`)
	run("reload/series_deleted", withOv, srCall("reload", true), `DELETE FROM series WHERE id = 9253`)
	run("reload/pins_changed", withOv, srCall("reload", true),
		`DELETE FROM pins WHERE kind = 'infohash'`,
		`INSERT INTO pins (kind, key, series_id, created_at) VALUES ('prefix', 'sousou no frieren', 182255, 5)`)
	run("reload/ignores_changed", withOv, srCall("reload", true),
		`DELETE FROM ignore_patterns WHERE series_id = 9253`,
		`INSERT INTO ignore_patterns (series_id, pattern) VALUES (0, 'DanMachi')`)
	run("reload/format_changed", base, srCall("reload", true),
		`UPDATE series SET format = 'MOVIE', episodes = 1 WHERE id = 182255`)
	run("reload/relation_and_id", base, srCall("reload", true),
		`DELETE FROM external_ids WHERE series_id = 154587`,
		`INSERT INTO external_ids (namespace, external_id, series_id, source, entry, updated_at) VALUES ('mal', '52991', 154587, 'list:mal', 1, 7)`,
		`INSERT INTO series_relations (series_id, namespace, related_id, relation_type) VALUES (182255, 'mal', '52991', 'PREQUEL')`)
	// The Editor refreshes one series (aliases) or the overrides (pins, ignores): what
	// another writer changed elsewhere stays out of the engine until a Reload.
	run("add_alias/stale_other_series", base, srCall("add_alias", true, "series_id", int64(101501), "text", srAlias),
		`INSERT INTO series_titles (series_id, title, kind, normalized) VALUES (9253, 'Okabe Lab Files', 'user', 'okabelabfiles')`)
	run("add_alias/stale_pin", base, srCall("add_alias", true, "series_id", int64(101501), "text", srAlias),
		`INSERT INTO pins (kind, key, series_id, created_at) VALUES ('prefix', 'danmachi', 21660, 5)`)
	run("add_pin/stale_title", base, srCall("add_pin", true, "kind", "infohash", "key", srHash, "series_id", int64(21660)),
		`INSERT INTO series_titles (series_id, title, kind, normalized) VALUES (9253, 'Okabe Lab Files', 'user', 'okabelabfiles')`,
		`INSERT INTO ignore_patterns (series_id, pattern) VALUES (0, '\bRaw\b')`)
	run("add_ignore/stale_series_deleted", withOv, srCall("add_ignore", true, "series_id", int64(0), "pattern", `\[Group\]`),
		`DELETE FROM series WHERE id = 21660`)
	run("add_alias/series_deleted", base, srCall("add_alias", true, "series_id", int64(9253), "text", "Okabe Lab Files"),
		`DELETE FROM series WHERE id = 9253`)
}

// The grid: small generated worlds with the odd ID mappings LoadCatalog has to resolve, and
// random Editor calls on them.

type srEntry struct {
	anilist                 int64
	romaji, english, native string
	synonyms                []string
	format, status          string
	eps, next, year         int
}

var srEntries = []srEntry{
	{161645, "Kusuriya no Hitorigoto", "The Apothecary Diaries", "薬屋のひとりごと", []string{"Kusuriya"}, "TV", "FINISHED", 24, 0, 2023},
	{176301, "Kusuriya no Hitorigoto 2nd Season", "The Apothecary Diaries Season 2", "", nil, "TV", "RELEASING", 24, 7, 2025},
	{130003, "Bocchi the Rock!", "BOCCHI THE ROCK!", "ぼっち・ざ・ろっく！", []string{"Bocchi"}, "TV", "FINISHED", 12, 0, 2022},
	{150672, "Oshi no Ko", "[Oshi No Ko]", "【推しの子】", []string{"My Star"}, "TV", "FINISHED", 11, 0, 2023},
	{166531, "Oshi no Ko 2nd Season", "[Oshi No Ko] Season 2", "", nil, "TV", "FINISHED", 13, 0, 2024},
	{171018, "Dandadan", "DAN DA DAN", "ダンダダン", nil, "TV", "FINISHED", 12, 0, 2024},
	{163132, "Kaijuu 8-gou", "Kaiju No. 8", "怪獣８号", []string{"Monster #8"}, "TV", "FINISHED", 12, 0, 2024},
	{108465, "Mushoku Tensei: Isekai Ittara Honki Dasu", "Mushoku Tensei: Jobless Reincarnation", "", nil, "TV", "FINISHED", 11, 0, 2021},
	{140, "Spy x Family", "SPY x FAMILY", "", []string{"SxF"}, "TV", "FINISHED", 12, 0, 2022},
	{999001, "Spy x Family Movie", "", "", nil, "MOVIE", "NOT_YET_RELEASED", 0, 0, 0},
	{21355, "Re:Zero kara Hajimeru Isekai Seikatsu", "Re:ZERO -Starting Life in Another World-", "", []string{"Re:Zero"}, "TV", "FINISHED", 25, 0, 2016},
	{12, "Short Title", "", "", nil, "OVA", "", 0, 0, 0},
}

var srAliasPool = []string{"Apothecary", "  Maomao Diaries ", "Oshi no Ko Alias", "推しの子 別名", "!!!", "", "Bocchi Rock Alias", "Kaiju Eight"}
var srHashPool = []string{srHash, strings.ToUpper(srHash), strings.Repeat("ab", 32), "xyz", " " + strings.Repeat("9", 40) + " ", strings.Repeat("g", 40)}
var srPrefixPool = []string{"Kusuriya", "Oshi no Ko", "!!!", "Spy x", "Re:Zero", "bocchi the rock"}
var srPatternPool = []string{`\bdub\b`, `\[Grp\]`, `(?:480p|720p)`, `(`, `[a-`, `Kusuriya`, `x{2,1}`, `\bS2\b`}
var srQueryPool = []string{"kusuriya 1080p", "  spaced  ", "", "oshi no ko"}

func srPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

// world builds a random world of 2-4 entries.
func (g *srGen) gridWorld(r *rand.Rand) srWorld {
	n := 2 + r.IntN(3)
	perm := r.Perm(len(srEntries))[:n]
	var w srWorld
	ptr := func(v int) *int {
		if v == 0 {
			return nil
		}
		return &v
	}
	for i, ei := range perm {
		e := srEntries[ei]
		id := e.anilist
		if r.IntN(3) == 0 {
			id = store.FirstAllocatedID + int64(i)
		}
		s := srWSeries{ID: id, Romaji: e.romaji, English: e.english, Native: e.native, Format: e.format,
			Status: e.status, Episodes: ptr(e.eps), Next: ptr(e.next), Year: ptr(e.year)}
		w.Series = append(w.Series, s)
		seen := map[string]bool{}
		for _, ti := range []string{e.romaji, e.english, e.native} {
			if ti != "" && !seen[ti] {
				seen[ti] = true
				w.addTitle(id, ti, store.TitleMain)
			}
		}
		for _, ti := range e.synonyms {
			w.addTitle(id, ti, store.TitleSynonym)
		}
		if r.IntN(4) == 0 {
			w.addTitle(id, srPick(r, []string{"Apothecary", "Oshi no Ko Alias", "Kaiju Eight"}), store.TitleUser)
		}
		if r.IntN(5) == 0 {
			w.addTitle(id, e.romaji+" [BD]", store.TitleFolder)
		}
		ws := w.series(id)
		al := strconv.FormatInt(e.anilist, 10)
		x := func(ns, v string, entry bool) {
			ws.IDs = append(ws.IDs, store.ExternalID{Namespace: ns, ID: v, SeriesID: id, Source: "list:" + ns, Entry: entry})
		}
		switch r.IntN(7) {
		case 0: // none: keyed by AniList ID
		case 1, 2:
			x("anilist", al, true)
		case 3:
			x("anilist", al, true)
			x("mal", "m"+al, false)
		case 4:
			x("mal", "m"+al, true) // MAL only
		case 5:
			x("anilist", "x"+al, true) // not a number
		case 6:
			x("anilist", al, true)
			x("anilist", strconv.FormatInt(e.anilist+50000, 10), false) // merged: two AniList IDs
		}
	}
	// Relations, now that every series and ID is known.
	for i := range w.Series {
		s := &w.Series[i]
		seen := map[string]bool{}
		for range r.IntN(4) {
			o := w.Series[r.IntN(len(w.Series))]
			oe := srEntryOf(o)
			var ns, rid string
			switch r.IntN(10) {
			case 0, 1:
				ns, rid = "anilist", strconv.FormatInt(oe.anilist, 10) // another series' AniList ID
			case 2:
				ns, rid = "anilist", strconv.FormatInt(o.ID, 10) // its internal ID
			case 3:
				ns, rid = "mal", "m"+strconv.FormatInt(oe.anilist, 10)
			case 4:
				ns, rid = "anilist", strconv.Itoa(700+r.IntN(3)) // untracked
			case 5:
				ns, rid = "mal", "u"+strconv.Itoa(r.IntN(3)) // untracked outside AniList
			case 6:
				ns, rid = "kitsu", strconv.Itoa(r.IntN(2))
			case 7:
				ns, rid = "anilist", srPick(r, []string{"0" + strconv.FormatInt(oe.anilist, 10), "+12", "-3", "abc", "0", "5000000000"})
			case 8:
				ns, rid = "anilist", "x"+strconv.FormatInt(oe.anilist, 10)
			case 9:
				ns, rid = "anilist", strconv.FormatInt(oe.anilist+50000, 10)
			}
			typ := srPick(r, []string{"SEQUEL", "SEQUEL", "PREQUEL", "PARENT", "SIDE_STORY", "ALTERNATIVE"})
			k := ns + "\x00" + rid + "\x00" + typ
			if seen[k] {
				continue
			}
			seen[k] = true
			s.Rels = append(s.Rels, store.Relation{SeriesID: s.ID, Namespace: ns, RelatedID: rid, RelationType: typ})
		}
	}
	// Overrides.
	for range r.IntN(3) {
		o := w.Series[r.IntN(len(w.Series))]
		var p store.Pin
		if r.IntN(2) == 0 {
			p = store.Pin{Kind: store.PinInfoHash, Key: srPick(r, []string{srHash, strings.Repeat("ab", 32)}), SeriesID: o.ID}
		} else {
			k, _ := NormalizePrefix(srPick(r, []string{"Kusuriya", "Oshi no Ko", "Spy x", "Bocchi"}))
			p = store.Pin{Kind: store.PinPrefix, Key: k, SeriesID: o.ID}
		}
		dup := false
		for _, q := range w.Pins {
			dup = dup || (q.Kind == p.Kind && q.Key == p.Key)
		}
		if !dup {
			w.Pins = append(w.Pins, p)
		}
	}
	for range r.IntN(3) {
		ig := store.IgnorePattern{Pattern: srPick(r, []string{`\bdub\b`, `\[Grp\]`, `Kusuriya`, `(`})}
		if r.IntN(2) == 0 {
			ig.SeriesID = w.Series[r.IntN(len(w.Series))].ID
		}
		dup := false
		for _, q := range w.Ignores {
			dup = dup || (q.SeriesID == ig.SeriesID && q.Pattern == ig.Pattern)
		}
		if !dup {
			w.Ignores = append(w.Ignores, ig)
		}
	}
	if r.IntN(2) == 0 {
		w.Queries = append(w.Queries, srQuery{w.Series[0].ID, "oshi no ko"})
	}
	return w
}

func srEntryOf(s srWSeries) srEntry {
	for _, e := range srEntries {
		if e.romaji == s.Romaji {
			return e
		}
	}
	panic("no entry for " + s.Romaji)
}

func (g *srGen) gridCases() {
	r := rand.New(rand.NewPCG(38, 6))
	fns := []string{"load_catalog", "load_catalog", "load_catalog", "load_overrides", "list_aliases", "reload",
		"add_alias", "add_alias", "remove_alias", "add_pin", "add_pin", "remove_pin", "add_ignore",
		"remove_ignore", "add_query", "remove_query"}
	for i := range 230 {
		w := g.gridWorld(r)
		fn := srPick(r, fns)
		engine := r.IntN(5) != 0
		if fn == "load_catalog" || fn == "load_overrides" || fn == "list_aliases" || fn == "add_query" || fn == "remove_query" {
			engine = false
		}
		sid := w.Series[r.IntN(len(w.Series))].ID
		if r.IntN(8) == 0 {
			sid = 424242
		}
		s := w.series(sid)
		titleOf := func() string {
			if s != nil && len(s.Titles) > 0 && r.IntN(3) == 0 {
				return s.Titles[r.IntN(len(s.Titles))].Title
			}
			return srPick(r, srAliasPool)
		}
		var call map[string]any
		var before []string
		switch fn {
		case "load_catalog", "load_overrides":
			call = srCall(fn, false)
		case "list_aliases":
			call = srCall(fn, false, "series_id", sid)
		case "reload":
			call = srCall(fn, engine)
			if r.IntN(2) == 0 {
				before = []string{srPick(r, []string{
					fmt.Sprintf(`DELETE FROM series WHERE id = %d`, sid),
					fmt.Sprintf(`INSERT OR IGNORE INTO series_titles (series_id, title, kind, normalized) VALUES (%d, 'Apothecary', 'user', 'apothecary')`, w.Series[0].ID),
					`DELETE FROM pins`,
					fmt.Sprintf(`UPDATE series SET format = 'MOVIE' WHERE id = %d`, w.Series[0].ID),
				})}
			}
		case "add_alias", "remove_alias":
			call = srCall(fn, engine, "series_id", sid, "text", titleOf())
		case "add_pin", "remove_pin":
			kind, key := "infohash", srPick(r, srHashPool)
			if r.IntN(2) == 0 {
				kind, key = "prefix", srPick(r, srPrefixPool)
			}
			if fn == "remove_pin" && len(w.Pins) > 0 && r.IntN(2) == 0 {
				p := srPick(r, w.Pins) // an existing pin, as stored
				kind, key = string(p.Kind), p.Key
			}
			call = srCall(fn, engine, "kind", kind, "key", key)
			if fn == "add_pin" {
				call["series_id"] = sid
			}
		case "add_ignore", "remove_ignore":
			if r.IntN(3) == 0 {
				sid = 0
			}
			pat := srPick(r, srPatternPool)
			if fn == "remove_ignore" && len(w.Ignores) > 0 && r.IntN(2) == 0 {
				ig := srPick(r, w.Ignores)
				sid, pat = ig.SeriesID, ig.Pattern
			}
			call = srCall(fn, engine, "series_id", sid, "pattern", pat)
		case "add_query", "remove_query":
			q := srPick(r, srQueryPool)
			if fn == "remove_query" && len(w.Queries) > 0 && r.IntN(2) == 0 {
				sid, q = w.Queries[0].SeriesID, srPick(r, []string{w.Queries[0].Query, " " + w.Queries[0].Query + " "})
			}
			call = srCall(fn, false, "series_id", sid, "query", q)
		}
		var probes []srProbe
		if engine {
			for _, ws := range w.Series {
				probes = append(probes, srProbe{Name: "[Grp] " + ws.Titles[0].Title + " - 03 [1080p]"})
			}
			probes = append(probes,
				srProbe{Name: "[Grp] Apothecary - 05 [720p]"},
				srProbe{Name: "[Grp] Oshi no Ko Alias - 02 (Dub)"},
				srProbe{Name: "[Other] Kusuriya no Hitorigoto S2 - 04", Hash: strings.Repeat("ab", 32)},
				srProbe{Name: "[Other] Unknown Show - 01", Hash: srHash})
		}
		g.run(fmt.Sprintf("grid/%03d_%s", i, fn), w, call, before, probes)
	}
}

func TestWriteStoreRecognitionOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	rel, err := relations.Embedded()
	if err != nil {
		t.Fatal(err)
	}
	g := &srGen{t: t, rel: rel, names: map[string]bool{}}
	g.fixtureCases()
	g.gridCases()
	// One case per line.
	var b strings.Builder
	b.WriteString(`{"masked": ["pins.created_at"], "cases": [` + "\n")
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
	t.Logf("%d cases", len(g.cases))
}
