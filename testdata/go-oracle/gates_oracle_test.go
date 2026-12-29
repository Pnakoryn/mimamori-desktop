// SPDX-License-Identifier: GPL-3.0-or-later

package gates

// Writes the Go oracle for mimamori-desktop's port of internal/gates: the pure functions
// (Config, Default, Validate, Enabled, Evaluate, AiredAt, RunCapsGate.Allowance, Summary,
// Title, Describe, ParsePatch/Apply/CheckSeries/Merge/Diff, PresetPatch/PresetOf, the
// download presets and the series choices) over every case of the package's own tests and a
// deterministic generated grid. Run:
// ORACLE_OUT=/path/gates.json go test ./internal/gates -run TestWriteGatesOracle -count=1

import (
	"encoding/json"
	"math/rand/v2"
	"os"
	"slices"
	"sort"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/store"
)

// oNow is the grid's fixed "now"; the test cases keep the "now" of their test.
var oNow = time.Date(2026, 10, 11, 12, 0, 0, 0, time.UTC)

const oDay = 24 * time.Hour

func oTS(t time.Time) string { return t.UTC().Format(time.RFC3339Nano) }

func oTSP(t *time.Time) *string {
	if t == nil {
		return nil
	}
	s := oTS(*t)
	return &s
}

func oInts(x []int) []int {
	if x == nil {
		return []int{}
	}
	return x
}

func oErr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

func oIP(n int) *int { return &n }

func oTP(t time.Time) *time.Time { return &t }

func oEps(from, to int) []int {
	var out []int
	for e := from; e <= to; e++ {
		out = append(out, e)
	}
	return out
}

// oCfg is the config as written: a nil status list is written as [] (nil and empty behave
// the same everywhere).
func oCfg(c Config) Config {
	c = c.clone()
	if c.ListStatus.Statuses == nil {
		c.ListStatus.Statuses = []string{}
	}
	return c
}

// oPatch is a patch's JSON text as Go encodes it; nil (no patch) is null.
func oPatch(p Patch) *string {
	if p == nil {
		return nil
	}
	s := string(p.JSON())
	return &s
}

// oParse reads a patch literal of the generator; it must parse.
func oParse(t *testing.T, s *string) Patch {
	t.Helper()
	if s == nil {
		return nil
	}
	p, err := ParsePatch([]byte(*s))
	if err != nil {
		t.Fatalf("%s: %v", *s, err)
	}
	return p
}

func oS(s string) *string { return &s }

func oOn(t *testing.T, s string) Config {
	t.Helper()
	c, err := Default().Apply(oParse(t, oS(s)))
	if err != nil {
		t.Fatal(err)
	}
	return c
}

type oRecord struct {
	SeriesID    int64  `json:"series_id"`
	Episode     int    `json:"episode"`
	State       string `json:"state"`
	DownloadID  *int64 `json:"download_id"`
	LocalFileID *int64 `json:"local_file_id"`
	LocalPath   string `json:"local_path"`
	Actor       string `json:"actor"`
	Reason      string `json:"reason"`
	UpdatedAt   string `json:"updated_at"`
}

type oLedgerEntry struct {
	Key    int     `json:"key"`
	Record oRecord `json:"record"`
}

func oLedger(m map[int]store.EpisodeRecord) []oLedgerEntry {
	out := []oLedgerEntry{}
	for k, r := range m {
		out = append(out, oLedgerEntry{k, oRecord{r.SeriesID, r.Episode, string(r.State), r.DownloadID, r.LocalFileID,
			r.LocalPath, r.Actor, r.Reason, oTS(r.UpdatedAt)}})
	}
	sort.Slice(out, func(i, k int) bool { return out[i].Key < out[k].Key })
	return out
}

type oSeen struct {
	Episode int    `json:"episode"`
	At      string `json:"at"`
}

func oFirstSeen(m map[int]time.Time) []oSeen {
	out := []oSeen{}
	for k, t := range m {
		out = append(out, oSeen{k, oTS(t)})
	}
	sort.Slice(out, func(i, k int) bool { return out[i].Episode < out[k].Episode })
	return out
}

type oSeries struct {
	ID           int64   `json:"id"`
	Format       string  `json:"format"`
	AiringStatus string  `json:"airing_status"`
	ListStatus   string  `json:"list_status"`
	Progress     int     `json:"progress"`
	NextAiringEp *int    `json:"next_airing_ep"`
	NextAiringAt *string `json:"next_airing_at"`
}

func oSer(s Series) oSeries {
	return oSeries{s.ID, s.Format, s.AiringStatus, s.ListStatus, s.Progress, s.NextAiringEp, oTSP(s.NextAiringAt)}
}

type oFacts struct {
	Series    oSeries        `json:"series"`
	Now       string         `json:"now"`
	Ledger    []oLedgerEntry `json:"ledger"`
	OnDisk    []int          `json:"on_disk"`
	InFlight  []int          `json:"in_flight"`
	Requested []int          `json:"requested"`
	FirstSeen []oSeen        `json:"first_seen"`
}

type oVeto struct {
	Episode int    `json:"episode"`
	Gate    string `json:"gate"`
	Code    string `json:"code"`
	Detail  string `json:"detail"`
}

type oOutcome struct {
	Allowed []int   `json:"allowed"`
	Vetoes  []oVeto `json:"vetoes"`
}

type oEvalRow struct {
	Case   string   `json:"case"`
	Config Config   `json:"config"`
	Facts  oFacts   `json:"facts"`
	Eps    []int    `json:"eps"`
	Result oOutcome `json:"result"`
}

func oEval(name string, c Config, f Facts, eps []int) oEvalRow {
	o := c.Evaluate(f, slices.Clone(eps))
	res := oOutcome{Allowed: oInts(o.Allowed), Vetoes: []oVeto{}}
	for _, v := range o.Vetoes {
		res.Vetoes = append(res.Vetoes, oVeto{v.Episode, string(v.Gate), v.Code, v.Detail})
	}
	return oEvalRow{name, oCfg(c), oFacts{oSer(f.Series), oTS(f.Now), oLedger(f.Ledger), oInts(f.OnDisk),
		oInts(f.InFlight), oInts(f.Requested), oFirstSeen(f.FirstSeen)}, oInts(eps), res}
}

type oAiredRow struct {
	Case      string  `json:"case"`
	Series    oSeries `json:"series"`
	Ep        int     `json:"ep"`
	FirstSeen []oSeen `json:"first_seen"`
	At        *string `json:"at"` // null when ok is false
	OK        bool    `json:"ok"`
}

type oAllowRow struct {
	Case         string      `json:"case"`
	RunCaps      RunCapsGate `json:"run_caps"`
	AddedLastDay int         `json:"added_last_day"`
	N            int         `json:"n"`
	Reason       string      `json:"reason"`
}

type oConfigRow struct {
	Case                 string          `json:"case"`
	Config               Config          `json:"config"`
	ValidateError        string          `json:"validate_error"`
	Enabled              map[string]bool `json:"enabled"`
	Chain                []string        `json:"chain"`
	DownloadsNothing     bool            `json:"downloads_nothing"`
	Summary              string          `json:"summary"`
	PresetOf             string          `json:"preset_of"`
	DownloadPresetOf     string          `json:"download_preset_of"`
	OtherGatesCustomised bool            `json:"other_gates_customised"`
}

var oAllNames = []Name{Ledger, ListStatus, Format, ListProgress, AirDate, LookAhead, RunCaps, "bogus", ""}

func oConfig(name string, c Config) oConfigRow {
	en := map[string]bool{}
	for _, n := range oAllNames {
		en[string(n)] = c.Enabled(n)
	}
	var chain []string
	for _, n := range c.Chain() {
		chain = append(chain, string(n))
	}
	return oConfigRow{name, oCfg(c), oErr(c.Validate()), en, chain, c.DownloadsNothing(), c.Summary(), PresetOf(c),
		DownloadPresetOf(c), OtherGatesCustomised(c)}
}

type oNameRow struct {
	Name     string `json:"name"`
	Valid    bool   `json:"valid"`
	Title    string `json:"title"`
	Describe string `json:"describe"`
}

type oParseRow struct {
	Case  string  `json:"case"`
	Input string  `json:"input"`
	Patch *string `json:"patch"` // null: no patch (nil)
	JSON  string  `json:"json"`  // Patch.JSON(): "{}" for none
	Error string  `json:"error"`
}

type oApplyRow struct {
	Case             string  `json:"case"`
	Base             Config  `json:"base"`
	Patch            *string `json:"patch"`
	Result           Config  `json:"result"`
	Error            string  `json:"error"`
	CheckSeriesError string  `json:"check_series_error"`
}

type oMergeRow struct {
	Case   string  `json:"case"`
	A      *string `json:"a"`
	B      *string `json:"b"`
	Result *string `json:"result"`
}

type oDiffRow struct {
	Case   string  `json:"case"`
	Base   Config  `json:"base"`
	Config Config  `json:"config"`
	Result *string `json:"result"`
}

type oNamedPatchRow struct {
	Name  string  `json:"name"`
	Patch *string `json:"patch"`
	Error string  `json:"error"`
}

type oDownloadRow struct {
	Case   string `json:"case"`
	Config Config `json:"config"`
	Name   string `json:"name"`
	Result Config `json:"result"`
	Error  string `json:"error"`
}

type oChoiceOfRow struct {
	Case   string  `json:"case"`
	Patch  *string `json:"patch"`
	Result string  `json:"result"`
}

func oPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

var oStatusSets = [][]string{nil, {}, {"CURRENT"}, {"CURRENT", "REPEATING", "PLANNING"}, {"PLANNING"},
	{"PAUSED", "DROPPED"}, {"COMPLETED"}, slices.Clone(listStatuses), {"current"}}

func oRandConfig(r *rand.Rand) Config {
	c := Default()
	if r.IntN(4) == 0 {
		c = Config{}
	}
	c.ListStatus = ListStatusGate{r.IntN(3) == 0, slices.Clone(oPick(r, oStatusSets)), r.IntN(2) == 0}
	c.Format = FormatGate{r.IntN(3) == 0, r.IntN(2) == 0, r.IntN(2) == 0, r.IntN(2) == 0}
	c.ListProgress = ListProgressGate{r.IntN(3) == 0, oPick(r, []int{0, 0, 0, 1, 2, -1})}
	c.AirDate = AirDateGate{r.IntN(3) == 0, oPick(r, []int{14, 14, 1, 7, 30, 0, -1})}
	c.LookAhead = LookAheadGate{r.IntN(3) == 0, oPick(r, []int{3, 3, 1, 2, 5, 0, -1})}
	c.RunCaps = RunCapsGate{r.IntN(3) == 0, oPick(r, []int{0, 1, 3, -1}), oPick(r, []int{0, 5, 10})}
	return c
}

var oStates = []store.EpisodeState{store.EpisodeWanted, store.EpisodeDownloading, store.EpisodeOnDisk,
	store.EpisodeUpgrading, store.EpisodeAcquiredRemoved, store.EpisodeWatched, store.EpisodeSkipped,
	store.EpisodeBlocked, store.EpisodeUnavailable, "", "bogus"}

func oRandSubset(r *rand.Rand, from, to, per100 int) []int {
	var out []int
	for e := from; e <= to; e++ {
		if r.IntN(100) < per100 {
			out = append(out, e)
		}
	}
	return out
}

func oRandLedger(r *rand.Rand) map[int]store.EpisodeRecord {
	if r.IntN(3) == 0 {
		return nil
	}
	m := map[int]store.EpisodeRecord{}
	for e := 1; e <= 12; e++ {
		if r.IntN(4) != 0 {
			continue
		}
		rec := store.EpisodeRecord{SeriesID: 7, Episode: e, State: oPick(r, oStates),
			Actor: oPick(r, []string{"", "user", "library", "list", "dispatch"}), Reason: oPick(r, []string{"", "recap", "not canon"})}
		if r.IntN(2) == 0 {
			rec.UpdatedAt = oNow.Add(-time.Hour)
			id := int64(100 + e)
			rec.DownloadID, rec.LocalFileID, rec.LocalPath = &id, &id, "/lib/show/ep.mkv"
		}
		m[e] = rec
	}
	return m
}

var oSeenAgo = []time.Duration{time.Hour, 5 * oDay, 14*oDay - time.Second, 14 * oDay, 14*oDay + time.Second,
	20 * oDay, 400 * oDay, -time.Hour}

func oRandFirstSeen(r *rand.Rand) map[int]time.Time {
	if r.IntN(3) == 0 {
		return nil
	}
	m := map[int]time.Time{}
	for e := 1; e <= 12; e++ {
		if r.IntN(10) < 4 {
			m[e] = oNow.Add(-oPick(r, oSeenAgo))
		}
	}
	return m
}

func oRandSeries(r *rand.Rand) Series {
	s := Series{ID: 7, Format: oPick(r, []string{"TV", "TV_SHORT", "MOVIE", "SPECIAL", "OVA", "ONA", "MUSIC", ""}),
		AiringStatus: oPick(r, []string{"RELEASING", "FINISHED", "NOT_YET_RELEASED", "HIATUS", "CANCELLED"}),
		ListStatus:   oPick(r, append([]string{""}, listStatuses...)),
		Progress:     oPick(r, []int{0, 1, 3, 5, 8, 12})}
	if r.IntN(5) >= 2 {
		s.NextAiringEp = oIP(oPick(r, []int{1, 4, 7, 10, 13}))
	}
	if r.IntN(5) != 0 {
		s.NextAiringAt = oTP(oNow.Add(oPick(r, []time.Duration{-3 * oDay, -time.Hour, time.Hour, 2 * oDay, 6 * oDay})))
	}
	return s
}

func oRandEps(r *rand.Rand) []int {
	eps := oRandSubset(r, 1, 12, 60)
	if r.IntN(5) == 0 {
		r.Shuffle(len(eps), func(i, k int) { eps[i], eps[k] = eps[k], eps[i] })
	}
	if r.IntN(10) == 0 && len(eps) > 0 {
		eps = append(eps, eps[0])
	}
	return eps
}

// oPatches are the patch literals the apply, merge and series-choice grids cross.
var oPatches = []string{
	`{}`,
	`{"list_progress":{"enabled":true}}`,
	`{"list_progress":{"enabled":true,"offset":1}}`,
	`{"list_progress":{"enabled":false,"offset":0}}`,
	`{"list_progress":{"offset":-1}}`,
	`{"air_date":{"enabled":true}}`,
	`{"air_date":{"enabled":true,"days":0}}`,
	`{"air_date":{"days":7}}`,
	`{"air_date":{"days":3.0}}`,
	`{"air_date":{"days":2.5}}`,
	`{"air_date":null}`,
	`{"air_date":{"days":null}}`,
	`{"air_date":{}}`,
	`{"look_ahead":{"enabled":true,"max":0}}`,
	`{"look_ahead":{"enabled":true}}`,
	`{"look_ahead":{"max":5}}`,
	`{"look_ahead":{"enabled":null,"max":4}}`,
	`{"look_ahead":{"maximum":3}}`,
	`{"look_ahead":{"max":"three"}}`,
	`{"LOOK_AHEAD":{"Max":2}}`,
	`{"look_ahead":true}`,
	`{"list_status":{"enabled":true}}`,
	`{"list_status":{"enabled":true,"statuses":[]}}`,
	`{"list_status":{"statuses":["COMPLETED"]}}`,
	`{"list_status":{"statuses":["current"]}}`,
	`{"list_status":{"statuses":null}}`,
	`{"list_status":{"enabled":true,"planning_only_airing":false}}`,
	`{"list_status":{"statuses":["CURRENT",null]}}`,
	`{"format":{"enabled":true,"ova":false,"movies":false}}`,
	`{"format":{"movies":false}}`,
	`{"run_caps":{"per_day":-2}}`,
	`{"run_caps":{"enabled":true,"per_run":1}}`,
	`{"bogus":{"enabled":true}}`,
	`{"ledger":{"enabled":false}}`,
	`{"order":["look_ahead","ledger"]}`,
	`{"list_progress":{"enabled":null},"air_date":{"enabled":null},"look_ahead":{"enabled":null},"list_status":{"enabled":true,"statuses":[]}}`,
	`{"list_progress":{"enabled":false},"air_date":{"enabled":true},"look_ahead":{"enabled":false},"list_status":{"enabled":null,"statuses":null}}`,
	`{"list_progress":{"enabled":false},"air_date":{"enabled":false},"look_ahead":{"enabled":false},"list_status":{"enabled":null,"statuses":null}}`,
	`{"format":{"movies":false},"air_date":{"days":7}}`,
	`{"look_ahead":{"enabled":true},"air_date":{"days":7}}`,
}

func TestWriteGatesOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	r := rand.New(rand.NewPCG(20261011, 4))

	// --- config: the per-config pure functions.
	var configs []oConfigRow
	named := []struct {
		name string
		c    Config
	}{
		{"default", Default()},
		{"zero", Config{}},
		{"list_status on", oOn(t, `{"list_status":{"enabled":true}}`)},
		{"list_status nothing", oOn(t, `{"list_status":{"enabled":true,"statuses":[]}}`)},
		{"list_status off empty", Config{ListStatus: ListStatusGate{Statuses: []string{}}}},
		{"format on", oOn(t, `{"format":{"enabled":true}}`)},
		{"after_progress", oOn(t, `{"list_progress":{"enabled":true}}`)},
		{"offset 1", oOn(t, `{"list_progress":{"enabled":true,"offset":1}}`)},
		{"offset 1 off", oOn(t, `{"list_progress":{"offset":1}}`)},
		{"new_only", oOn(t, `{"air_date":{"enabled":true}}`)},
		{"keep_pace", oOn(t, `{"list_progress":{"enabled":true},"look_ahead":{"enabled":true}}`)},
		{"keep_pace offset", oOn(t, `{"list_progress":{"enabled":true,"offset":2},"look_ahead":{"enabled":true}}`)},
		{"air and look", oOn(t, `{"air_date":{"enabled":true},"look_ahead":{"enabled":true}}`)},
		{"progress and air", oOn(t, `{"list_progress":{"enabled":true},"air_date":{"enabled":true}}`)},
		{"all three", oOn(t, `{"list_progress":{"enabled":true},"air_date":{"enabled":true},"look_ahead":{"enabled":true}}`)},
		{"run caps", oOn(t, `{"run_caps":{"enabled":true,"per_run":3,"per_day":5}}`)},
		{"everything", oOn(t, `{"list_status":{"enabled":true},"format":{"enabled":true},"list_progress":{"enabled":true},"air_date":{"enabled":true},"look_ahead":{"enabled":true},"run_caps":{"enabled":true}}`)},
		{"invalid statuses", Config{ListStatus: ListStatusGate{Statuses: []string{"current", "CURRENT", `a"b`, "日本", "<&>"}}}},
		{"invalid offset", Config{ListProgress: ListProgressGate{Offset: -1}}},
		{"invalid days on 0", Config{AirDate: AirDateGate{Enabled: true}}},
		{"invalid days off -1", Config{AirDate: AirDateGate{Days: -1}}},
		{"invalid max on 0", Config{LookAhead: LookAheadGate{Enabled: true}}},
		{"invalid max off -1", Config{LookAhead: LookAheadGate{Max: -1}}},
		{"invalid caps", Config{RunCaps: RunCapsGate{PerRun: -1}}},
		{"invalid caps day", Config{RunCaps: RunCapsGate{PerDay: -1, PerRun: -1}}},
		{"invalid all", Config{ListStatus: ListStatusGate{Statuses: []string{"x", "y"}}, ListProgress: ListProgressGate{Offset: -3},
			AirDate: AirDateGate{Enabled: true}, LookAhead: LookAheadGate{Max: -2}, RunCaps: RunCapsGate{PerDay: -9}}},
		{"other customised format", func() Config { c := Default(); c.Format.Movies = false; return c }()},
		{"other customised status order", func() Config {
			c := Default()
			c.ListStatus.Statuses = []string{"PLANNING", "CURRENT", "REPEATING"}
			return c
		}()},
		{"other not customised", func() Config {
			c := Default()
			c.ListProgress, c.AirDate, c.LookAhead, c.RunCaps = ListProgressGate{true, 4}, AirDateGate{true, 2}, LookAheadGate{true, 9}, RunCapsGate{true, 1, 1}
			return c
		}()},
	}
	var pool []Config
	for _, n := range named {
		configs = append(configs, oConfig(n.name, n.c))
		pool = append(pool, n.c)
	}
	for range 300 {
		c := oRandConfig(r)
		configs = append(configs, oConfig("grid", c))
		pool = append(pool, c)
	}

	// --- names.
	var names []oNameRow
	for _, n := range oAllNames {
		names = append(names, oNameRow{string(n), n.Valid(), Title(n), Describe(n)})
	}

	// --- evaluate: the package's tests first.
	var evals []oEvalRow
	{
		gnow := time.Date(2026, 10, 22, 12, 0, 0, 0, time.UTC)
		evals = append(evals, oEval("TestDefaultIsAllMissing", Default(), Facts{Series: Series{Progress: 5}, Now: gnow}, oEps(1, 4)))
		evals = append(evals, oEval("TestLedgerGate", Default(), Facts{Ledger: map[int]store.EpisodeRecord{
			1: {State: store.EpisodeAcquiredRemoved}, 2: {State: store.EpisodeWatched}, 3: {State: store.EpisodeSkipped},
			4: {State: store.EpisodeBlocked}, 5: {State: store.EpisodeUnavailable}, 6: {State: store.EpisodeWanted},
			7: {State: store.EpisodeOnDisk},
		}}, oEps(1, 8)))
		ls := oOn(t, `{"list_status":{"enabled":true}}`)
		for _, tc := range [][2]string{{"CURRENT", "FINISHED"}, {"PAUSED", "RELEASING"}, {"PLANNING", "RELEASING"},
			{"PLANNING", "FINISHED"}, {"", "RELEASING"}} {
			evals = append(evals, oEval("TestListStatusGate", ls, Facts{Series: Series{ListStatus: tc[0], AiringStatus: tc[1]}}, []int{1, 2}))
		}
		evals = append(evals, oEval("TestListStatusGate", oOn(t, `{"list_status":{"enabled":true,"planning_only_airing":false}}`),
			Facts{Series: Series{ListStatus: "PLANNING", AiringStatus: "FINISHED"}}, []int{1}))
		fm := oOn(t, `{"format":{"enabled":true,"ova":false,"movies":false}}`)
		for _, f := range []string{"MOVIE", "ONA", "OVA", "SPECIAL", "TV"} {
			evals = append(evals, oEval("TestFormatGate", fm, Facts{Series: Series{Format: f}}, []int{1}))
		}
		lp := oOn(t, `{"list_progress":{"enabled":true}}`)
		evals = append(evals, oEval("TestListProgressGate", lp, Facts{Series: Series{Progress: 3}}, oEps(1, 5)))
		lp1 := oOn(t, `{"list_progress":{"enabled":true,"offset":1}}`)
		evals = append(evals, oEval("TestListProgressGate", lp1, Facts{Series: Series{Progress: 3}}, oEps(1, 5)))
		evals = append(evals, oEval("TestListProgressGate", lp1, Facts{Series: Series{Progress: 1}}, oEps(1, 2)))
		ad := oOn(t, `{"air_date":{"enabled":true,"days":14}}`)
		next := gnow.Add(2 * oDay)
		evals = append(evals, oEval("TestAirDateGate", ad, Facts{Series: Series{AiringStatus: "RELEASING", NextAiringEp: oIP(6),
			NextAiringAt: &next}, Now: gnow}, oEps(1, 5)))
		evals = append(evals, oEval("TestAirDateGate", ad, Facts{Series: Series{AiringStatus: "FINISHED"}, Now: gnow,
			FirstSeen: map[int]time.Time{1: gnow.Add(-400 * oDay), 2: gnow.Add(-time.Hour)}}, oEps(1, 3)))
		la := oOn(t, `{"look_ahead":{"enabled":true,"max":3}}`)
		evals = append(evals, oEval("TestLookAheadGate", la, Facts{Series: Series{Progress: 2}, OnDisk: []int{1, 3}, InFlight: []int{4}}, []int{2, 5, 6, 7}))
		evals = append(evals, oEval("TestLookAheadGate", la, Facts{Series: Series{Progress: 2}, OnDisk: []int{1, 3}, InFlight: []int{4},
			Requested: []int{5}}, []int{6}))
		evals = append(evals, oEval("TestChainComposes", oOn(t, `{"look_ahead":{"enabled":true,"max":2}}`),
			Facts{Ledger: map[int]store.EpisodeRecord{1: {State: store.EpisodeSkipped}}}, oEps(1, 4)))
		evals = append(evals, oEval("TestLedgerSkipBlockReasons", Default(), Facts{Ledger: map[int]store.EpisodeRecord{
			1: {State: store.EpisodeSkipped, Actor: "user", Reason: "not interested"},
			2: {State: store.EpisodeBlocked, Actor: "user", Reason: "recap"},
			3: {State: store.EpisodeBlocked, Actor: "user"},
			4: {State: store.EpisodeAcquiredRemoved, Actor: "library", Reason: "removed_by_user"},
		}}, oEps(1, 5)))
	}
	// Focused grids, one gate at a time.
	for _, st := range oStates {
		for _, actor := range []string{"", "user", "library"} {
			for _, reason := range []string{"", "recap"} {
				f := Facts{Now: oNow, Ledger: map[int]store.EpisodeRecord{2: {SeriesID: 7, Episode: 2, State: st, Actor: actor, Reason: reason}}}
				evals = append(evals, oEval("grid:ledger", Default(), f, oEps(1, 3)))
			}
		}
	}
	for _, set := range oStatusSets[:8] {
		for _, poa := range []bool{true, false} {
			c := Default()
			c.ListStatus = ListStatusGate{true, slices.Clone(set), poa}
			for _, ls := range append([]string{"", "bogus"}, listStatuses...) {
				for _, air := range []string{"RELEASING", "FINISHED", "NOT_YET_RELEASED"} {
					evals = append(evals, oEval("grid:list_status", c, Facts{Now: oNow, Series: Series{ListStatus: ls, AiringStatus: air}}, []int{1, 2}))
				}
			}
		}
	}
	for i := range 8 {
		c := Default()
		c.Format = FormatGate{true, i&1 != 0, i&2 != 0, i&4 != 0}
		for _, f := range []string{"TV", "TV_SHORT", "MOVIE", "SPECIAL", "OVA", "ONA", "MUSIC", ""} {
			evals = append(evals, oEval("grid:format", c, Facts{Now: oNow, Series: Series{Format: f}}, []int{1}))
		}
	}
	for _, off := range []int{0, 1, 2, 5, -1} {
		c := Default()
		c.ListProgress = ListProgressGate{true, off}
		for _, p := range []int{0, 1, 3, 5, 10} {
			evals = append(evals, oEval("grid:list_progress", c, Facts{Now: oNow, Series: Series{Progress: p}}, oEps(1, 8)))
		}
	}
	for _, days := range []int{1, 7, 14, 0, -1} {
		c := Default()
		c.AirDate = AirDateGate{true, days}
		for _, sched := range []struct {
			ep *int
			at *time.Time
		}{{nil, nil}, {oIP(6), oTP(oNow.Add(2 * oDay))}, {oIP(6), nil}, {nil, oTP(oNow.Add(2 * oDay))},
			{oIP(3), oTP(oNow.Add(-time.Hour))}, {oIP(9), oTP(oNow.Add(10 * oDay))}, {oIP(1), oTP(oNow)}} {
			for _, seen := range []map[int]time.Time{nil, {1: oNow.Add(-400 * oDay), 2: oNow.Add(-14 * oDay),
				3: oNow.Add(-14*oDay - time.Second), 4: oNow.Add(-oDay), 5: oNow, 6: oNow.Add(-7*oDay - time.Second),
				7: oNow.Add(-7 * oDay), 8: oNow.Add(time.Hour)}} {
				evals = append(evals, oEval("grid:air_date", c, Facts{Now: oNow, FirstSeen: seen,
					Series: Series{AiringStatus: "RELEASING", NextAiringEp: sched.ep, NextAiringAt: sched.at}}, oEps(1, 10)))
			}
		}
	}
	for _, max := range []int{1, 2, 3, 5, 0, -1} {
		c := Default()
		c.LookAhead = LookAheadGate{true, max}
		for _, p := range []int{0, 2} {
			for _, held := range [][3][]int{{nil, nil, nil}, {{1, 3}, {4}, nil}, {{1, 2}, nil, nil}, {nil, nil, {5}},
				{{3}, {3, 9}, {4, 12}}} {
				for _, eps := range [][]int{oEps(1, 8), {2, 5, 6, 7}, {6, 6, 7}} {
					evals = append(evals, oEval("grid:look_ahead", c, Facts{Now: oNow, Series: Series{Progress: p},
						OnDisk: held[0], InFlight: held[1], Requested: held[2]}, eps))
				}
			}
		}
	}
	// Random whole chains.
	for range 900 {
		c := oRandConfig(r)
		f := Facts{Series: oRandSeries(r), Now: oNow, Ledger: oRandLedger(r), OnDisk: oRandSubset(r, 1, 14, 15),
			InFlight: oRandSubset(r, 1, 14, 10), Requested: oRandSubset(r, 1, 14, 8), FirstSeen: oRandFirstSeen(r)}
		evals = append(evals, oEval("grid:chain", c, f, oRandEps(r)))
	}

	// --- aired_at.
	var aired []oAiredRow
	addAired := func(name string, s Series, ep int, seen map[int]time.Time) {
		at, ok := AiredAt(s, ep, seen)
		row := oAiredRow{name, oSer(s), ep, oFirstSeen(seen), nil, ok}
		if ok {
			row.At = oS(oTS(at))
		}
		aired = append(aired, row)
	}
	{
		gnow := time.Date(2026, 10, 22, 12, 0, 0, 0, time.UTC)
		next := gnow.Add(2 * oDay)
		addAired("TestAirDateGate", Series{AiringStatus: "RELEASING", NextAiringEp: oIP(6), NextAiringAt: &next}, 7, nil)
	}
	for _, sched := range []struct {
		ep *int
		at *time.Time
	}{{nil, nil}, {oIP(6), oTP(oNow.Add(2 * oDay))}, {oIP(6), nil}, {nil, oTP(oNow.Add(2 * oDay))}, {oIP(1), oTP(oNow)},
		{oIP(3), oTP(oNow.Add(-time.Hour))}, {oIP(0), oTP(oNow)}, {oIP(-2), oTP(oNow)}} {
		for ep := -1; ep <= 8; ep++ {
			for _, seen := range []map[int]time.Time{nil, {2: oNow.Add(-time.Hour), 7: oNow.Add(-30 * oDay), -1: oNow}} {
				addAired("grid", Series{AiringStatus: "RELEASING", NextAiringEp: sched.ep, NextAiringAt: sched.at}, ep, seen)
			}
		}
	}

	// --- allowance.
	var allow []oAllowRow
	addAllow := func(name string, rc RunCapsGate, added int) {
		n, why := rc.Allowance(added)
		allow = append(allow, oAllowRow{name, rc, added, n, why})
	}
	for _, tc := range []struct {
		caps  RunCapsGate
		added int
	}{
		{RunCapsGate{}, 10}, {RunCapsGate{Enabled: true}, 10}, {RunCapsGate{Enabled: true, PerRun: 3}, 10},
		{RunCapsGate{Enabled: true, PerDay: 5}, 3}, {RunCapsGate{Enabled: true, PerRun: 3, PerDay: 5}, 0},
		{RunCapsGate{Enabled: true, PerRun: 3, PerDay: 5}, 4}, {RunCapsGate{Enabled: true, PerDay: 5}, 9},
	} {
		addAllow("TestRunCapsAllowance", tc.caps, tc.added)
	}
	for _, en := range []bool{true, false} {
		for _, pr := range []int{0, 1, 2, 3, 5, -1} {
			for _, pd := range []int{0, 1, 5, 10, -1} {
				for _, added := range []int{0, 1, 3, 4, 5, 9, 12, -2} {
					addAllow("grid", RunCapsGate{en, pr, pd}, added)
				}
			}
		}
	}

	// --- parse_patch.
	var parses []oParseRow
	parseInputs := []string{"", " null ", "{}", "[1]", `{"air_date":{"enabled":true}}`, "null", "  ", "\n{}\n", "1", `"x"`,
		"{", `{"a":1}{"b":2}`, `{"b":1,"a":{"z":null,"y":[1,"<&>"]}}`, `{"look_ahead":{"max":1e21}}`,
		`{"look_ahead":{"max":0.000001}}`, `{"look_ahead":{"max":1.0e-7}}`, `{"x":-0}`, `{"x":12345678901234567890}`,
		`{"a":1,"a":2}`, `{"é":"日本"}`, `{"list_status":{"statuses":[]}}`, `{"x":{}}`, `{"x":null}`}
	parseInputs = append(parseInputs, oPatches...)
	for _, in := range parseInputs {
		name := "grid"
		if slices.Contains([]string{"", " null ", "{}", "[1]", `{"air_date":{"enabled":true}}`}, in) {
			name = "TestParsePatch"
		}
		p, err := ParsePatch([]byte(in))
		parses = append(parses, oParseRow{name, in, oPatch(p), string(p.JSON()), oErr(err)})
	}

	// --- apply (with CheckSeries of the patch).
	var applies []oApplyRow
	addApply := func(name string, base Config, ps *string) Config {
		p := oParse(t, ps)
		c, err := base.Apply(p)
		applies = append(applies, oApplyRow{name, oCfg(base), oPatch(p), oCfg(c), oErr(err), oErr(CheckSeries(p))})
		return c
	}
	for _, p := range []string{`{"list_status":{"statuses":["current"]}}`, `{"list_progress":{"offset":-1}}`,
		`{"air_date":{"enabled":true,"days":0}}`, `{"look_ahead":{"enabled":true,"max":0}}`, `{"run_caps":{"per_day":-2}}`,
		`{"bogus":{"enabled":true}}`, `{"look_ahead":{"maximum":3}}`, `{"look_ahead":{"max":"three"}}`,
		`{"ledger":{"enabled":false}}`, `{"order":["look_ahead","ledger"]}`, `{"run_caps":{"per_run":1}}`} {
		addApply("TestValidate", Default(), oS(p))
	}
	file := addApply("TestPatchLayers", Default(), oS(`{"look_ahead":{"max":5}}`))
	layered := addApply("TestPatchLayers", file, oS(`{"air_date":{"days":7},"look_ahead":{"enabled":true}}`))
	layered = addApply("TestPatchLayers", layered, oS(`{"list_progress":{"enabled":true},"look_ahead":{"max":2}}`))
	addApply("TestPatchLayers", file, oS(`{"list_status":{"statuses":["COMPLETED"]}}`))
	addApply("TestPatchLayers", Default(), nil)
	invalid := Config{ListProgress: ListProgressGate{Offset: -1}}
	for _, base := range []Config{Default(), {}, file, invalid} {
		addApply("grid", base, nil)
		for _, p := range oPatches {
			addApply("grid", base, oS(p))
		}
	}

	// --- merge.
	var merges []oMergeRow
	addMerge := func(name string, a, b *string) {
		merges = append(merges, oMergeRow{name, a, b, oPatch(Merge(oParse(t, a), oParse(t, b)))})
	}
	global := `{"air_date":{"days":7},"look_ahead":{"enabled":true}}`
	addMerge("TestPatchLayers", oS(global), oS(`{"air_date":null,"look_ahead":{"enabled":null,"max":4}}`))
	addMerge("TestPatchLayers", oS(`{"air_date":{"days":3}}`), oS(`{"air_date":{"days":null}}`))
	mergeIn := []*string{nil, oS(`{"x":{"y":null,"z":{}}}`), oS(`{"a":[1,{"b":null}],"c":"<&>"}`), oS(`{"air_date":5}`),
		oS(`{"air_date":{"days":{"deep":null}}}`)}
	for _, p := range oPatches {
		mergeIn = append(mergeIn, oS(p))
	}
	for _, a := range mergeIn {
		for i, b := range mergeIn {
			if i%3 == 0 || i < 5 {
				addMerge("grid", a, b)
			}
		}
	}

	// --- diff.
	var diffs []oDiffRow
	addDiff := func(name string, base, c Config) {
		diffs = append(diffs, oDiffRow{name, oCfg(base), oCfg(c), oPatch(Diff(base, c))})
	}
	addDiff("TestPatchLayers", file, layered)
	addDiff("TestPatchLayers", file, file)
	emptyStatuses := file.clone()
	emptyStatuses.ListStatus.Statuses = []string{}
	nilStatuses := file.clone()
	nilStatuses.ListStatus.Statuses = nil
	addDiff("TestPatchLayers", nilStatuses, emptyStatuses)
	diffPool := pool[:len(named)]
	diffPool = append(diffPool, pool[len(named):len(named)+6]...)
	for _, a := range diffPool {
		for _, b := range diffPool {
			addDiff("grid", a, b)
		}
	}

	// --- preset_patch.
	var presets []oNamedPatchRow
	for _, n := range []string{PresetAllMissing, PresetAfterProgress, PresetCustom, "sometimes", "", "new_only", "keep_pace"} {
		p, err := PresetPatch(n)
		presets = append(presets, oNamedPatchRow{n, oPatch(p), oErr(err)})
	}

	// --- download_preset (ApplyDownloadPreset).
	var downloads []oDownloadRow
	addDownload := func(name string, c Config, preset string) Config {
		got, err := ApplyDownloadPreset(c, preset)
		downloads = append(downloads, oDownloadRow{name, oCfg(c), preset, oCfg(got), oErr(err)})
		return got
	}
	for _, p := range DownloadPresets {
		got := addDownload("TestDownloadPresetsMapToGates", Default(), p)
		addDownload("TestDownloadPresetsMapToGates", got, p)
		for _, other := range DownloadPresets {
			mid := addDownload("TestDownloadPresetsMapToGates", got, other)
			addDownload("TestDownloadPresetsMapToGates", mid, p)
		}
	}
	addDownload("TestDownloadPresetsMapToGates", Default(), "after_progress")
	d30 := Default()
	d30.AirDate.Days = 30
	addDownload("TestDownloadPresetKeepsValuesAndCustom", d30, DownloadNewOnly)
	d0 := Default()
	d0.AirDate.Days = 0
	addDownload("TestDownloadPresetKeepsValuesAndCustom", d0, DownloadNewOnly)
	for _, c := range pool[:len(named)+40] {
		for _, p := range []string{DownloadAllMissing, DownloadNewOnly, DownloadKeepPace, DownloadCustom, "after_progress", ""} {
			addDownload("grid", c, p)
		}
	}

	// --- series_choice_patch and series_choice_of.
	var choices []oNamedPatchRow
	for _, ch := range []string{SeriesFollow, SeriesAllMissing, SeriesNothing, SeriesNewOnly, SeriesCustom, "bogus", "", "keep_pace"} {
		p, err := SeriesChoicePatch(ch)
		choices = append(choices, oNamedPatchRow{ch, oPatch(p), oErr(err)})
	}
	var choiceOf []oChoiceOfRow
	addChoiceOf := func(name string, p Patch) {
		choiceOf = append(choiceOf, oChoiceOfRow{name, oPatch(p), SeriesChoiceOf(p)})
	}
	for _, ch := range SeriesChoices {
		p, _ := SeriesChoicePatch(ch)
		addChoiceOf("TestSeriesChoices", Merge(nil, p))
	}
	own := oParse(t, oS(`{"air_date":{"days":7},"format":{"movies":false}}`))
	for _, ch := range []string{SeriesNewOnly, SeriesNothing, SeriesAllMissing, SeriesFollow} {
		p, _ := SeriesChoicePatch(ch)
		own = Merge(own, p)
		addChoiceOf("TestSeriesChoices", own)
	}
	for _, s := range []string{`{"look_ahead":{"enabled":true}}`, `{"air_date":{"enabled":true}}`,
		`{"list_status":{"enabled":true,"statuses":["CURRENT"]}}`} {
		addChoiceOf("TestSeriesChoices", oParse(t, oS(s)))
	}
	addChoiceOf("grid", nil)
	for _, s := range append(oPatches, `{"list_status":{"statuses":[]}}`, `{"list_status":{"enabled":true,"statuses":[]},"air_date":{"enabled":false}}`,
		`{"list_progress":{"enabled":false},"air_date":{"enabled":false},"look_ahead":{"enabled":false}}`,
		`{"list_progress":{"enabled":false},"air_date":{"enabled":true},"look_ahead":{"enabled":false},"format":{"enabled":true}}`,
		`{"list_progress":{"enabled":0},"air_date":{"enabled":false},"look_ahead":{"enabled":false}}`) {
		addChoiceOf("grid", oParse(t, oS(s)))
	}
	for _, a := range oPatches {
		for _, ch := range SeriesChoices {
			p, _ := SeriesChoicePatch(ch)
			addChoiceOf("grid:merged", Merge(oParse(t, oS(a)), p))
		}
	}

	sections := []oSection{
		{"config", oRows(configs)}, {"names", oRows(names)}, {"evaluate", oRows(evals)}, {"aired_at", oRows(aired)},
		{"allowance", oRows(allow)}, {"parse_patch", oRows(parses)}, {"apply", oRows(applies)}, {"merge", oRows(merges)},
		{"diff", oRows(diffs)}, {"preset_patch", oRows(presets)}, {"download_preset", oRows(downloads)},
		{"series_choice_patch", oRows(choices)}, {"series_choice_of", oRows(choiceOf)},
	}
	if err := os.WriteFile(out, oWrite(t, sections), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, s := range sections {
		t.Logf("%s: %d", s.name, len(s.rows))
	}
}

type oSection struct {
	name string
	rows []any
}

func oRows[T any](xs []T) []any {
	out := make([]any, len(xs))
	for i, x := range xs {
		out[i] = x
	}
	return out
}

// oWrite writes the sections as one object, one row per line, so diffs stay readable.
func oWrite(t *testing.T, sections []oSection) []byte {
	b := []byte("{")
	for i, s := range sections {
		if i > 0 {
			b = append(b, ",\n"...)
		}
		b = append(b, "\""+s.name+"\": [\n"...)
		for k, r := range s.rows {
			j, err := json.Marshal(r)
			if err != nil {
				t.Fatal(err)
			}
			b = append(b, j...)
			if k < len(s.rows)-1 {
				b = append(b, ',')
			}
			b = append(b, '\n')
		}
		b = append(b, ']')
	}
	return append(b, "}\n"...)
}
