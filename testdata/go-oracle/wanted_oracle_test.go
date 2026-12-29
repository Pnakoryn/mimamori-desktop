// SPDX-License-Identifier: GPL-3.0-or-later

package wanted

// Writes the Go oracle for mimamori-desktop's port of internal/wanted: the pure core
// (Compute with Result.WantedRanges/ExcludedBy/Gated, Policy.Preset/Valid, PresetOf,
// SeriesGates) over every case of wanted_test.go and a deterministic generated grid. Run:
// ORACLE_OUT=/path/wanted.json go test ./internal/wanted -run TestWriteWantedOracle -count=1

import (
	"encoding/json"
	"math/rand/v2"
	"os"
	"slices"
	"sort"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/gates"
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

func oStrs(x []string) []string {
	if x == nil {
		return []string{}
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

func oS(s string) *string { return &s }

// oCfg is the config as written: a nil status list is written as [].
func oCfg(c gates.Config) gates.Config {
	c.ListStatus.Statuses = slices.Clone(c.ListStatus.Statuses)
	if c.ListStatus.Statuses == nil {
		c.ListStatus.Statuses = []string{}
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
	Episodes     *int    `json:"episodes"`
	NextAiringEp *int    `json:"next_airing_ep"`
	NextAiringAt *string `json:"next_airing_at"`
	ListStatus   string  `json:"list_status"`
	Progress     int     `json:"progress"`
	Monitored    bool    `json:"monitored"`
}

type oArchived struct {
	Episode int    `json:"episode"`
	At      string `json:"at"`
}

type oInput struct {
	Series    oSeries        `json:"series"`
	Gates     gates.Config   `json:"gates"`
	Local     []int          `json:"local"`
	InFlight  []int          `json:"in_flight"`
	Archived  []oArchived    `json:"archived"`
	MaxSeen   int            `json:"max_seen"`
	Now       string         `json:"now"`
	Grace     int64          `json:"grace"` // seconds
	Attention []string       `json:"attention"`
	Ledger    []oLedgerEntry `json:"ledger"`
	Requested []int          `json:"requested"`
	Replace   []int          `json:"replace"`
	FirstSeen []oSeen        `json:"first_seen"`
}

type oExclusion struct {
	Episode int     `json:"episode"`
	Reason  string  `json:"reason"`
	Gate    string  `json:"gate"`
	Detail  string  `json:"detail"`
	At      *string `json:"at"` // null for the zero time (every reason but archived)
}

type oResult struct {
	SeriesID            int64        `json:"series_id"`
	Policy              string       `json:"policy"`
	Gates               gates.Config `json:"gates"`
	Expected            []int        `json:"expected"`
	Wanted              []int        `json:"wanted"`
	Excluded            []oExclusion `json:"excluded"`
	UncertainUpperBound bool         `json:"uncertain_upper_bound"`
	UpperBound          string       `json:"upper_bound"`
	Notes               []string     `json:"notes"`
	Attention           []string     `json:"attention"`
	Requested           []int        `json:"requested"`
	Replace             []int        `json:"replace"`
	// Derived: Result.WantedRanges, Result.ExcludedBy for every reason with an episode
	// (an absent reason gives []), Result.Gated.
	WantedRanges string           `json:"wanted_ranges"`
	ExcludedBy   map[string][]int `json:"excluded_by"`
	Gated        []oExclusion     `json:"gated"`
}

type oComputeRow struct {
	Case   string  `json:"case"`
	Input  oInput  `json:"input"`
	Result oResult `json:"result"`
}

func oExcl(xs []Exclusion) []oExclusion {
	out := []oExclusion{}
	for _, e := range xs {
		x := oExclusion{e.Episode, string(e.Reason), string(e.Gate), e.Detail, nil}
		if !e.At.IsZero() {
			x.At = oS(oTS(e.At))
		}
		out = append(out, x)
	}
	return out
}

var oReasons = []Reason{ReasonLocal, ReasonInFlight, ReasonArchived, ReasonUnmonitored, ReasonAttention,
	ReasonAcquiredRemoved, ReasonWatched, ReasonSkipped, ReasonBlocked, ReasonUnavailable, ReasonListStatus,
	ReasonFormat, ReasonListProgress, ReasonAirDate, ReasonLookAhead}

func oCompute(name string, in Input) oComputeRow {
	s := in.Series
	oin := oInput{
		Series: oSeries{s.ID, s.Format, s.AiringStatus, s.Episodes, s.NextAiringEp, oTSP(s.NextAiringAt), s.ListStatus,
			s.Progress, s.Monitored},
		Gates: oCfg(in.Gates), Local: oInts(in.Local), InFlight: oInts(in.InFlight), Archived: []oArchived{},
		MaxSeen: in.MaxSeen, Now: oTS(in.Now), Grace: int64(in.Grace / time.Second), Attention: oStrs(in.Attention),
		Ledger: oLedger(in.Ledger), Requested: oInts(in.Requested), Replace: oInts(in.Replace), FirstSeen: oFirstSeen(in.FirstSeen),
	}
	if in.Grace%time.Second != 0 {
		panic("grace must be whole seconds")
	}
	for _, a := range in.Archived {
		oin.Archived = append(oin.Archived, oArchived{a.Episode, oTS(a.At)})
	}
	r := Compute(in)
	res := oResult{r.SeriesID, string(r.Policy), oCfg(r.Gates), oInts(r.Expected), oInts(r.Wanted), oExcl(r.Excluded),
		r.UncertainUpperBound, r.UpperBound, oStrs(r.Notes), oStrs(r.Attention), oInts(r.Requested), oInts(r.Replace),
		r.WantedRanges(), map[string][]int{}, oExcl(r.Gated())}
	for _, reason := range oReasons {
		if eps := r.ExcludedBy(reason); len(eps) > 0 {
			res.ExcludedBy[string(reason)] = eps
		}
	}
	for _, e := range r.Excluded {
		if !slices.Contains(oReasons, e.Reason) {
			res.ExcludedBy[string(e.Reason)] = r.ExcludedBy(e.Reason)
		}
	}
	return oComputeRow{name, oin, res}
}

type oRangesRow struct {
	Wanted []int  `json:"wanted"`
	Result string `json:"result"`
}

type oSeriesGatesRow struct {
	Case   string       `json:"case"`
	Global gates.Config `json:"global"`
	Raw    *string      `json:"raw"` // null: nil (no override stored)
	Result gates.Config `json:"result"`
	Error  string       `json:"error"`
}

type oPolicyRow struct {
	Policy string       `json:"policy"`
	Valid  bool         `json:"valid"`
	Base   gates.Config `json:"base"`
	Result gates.Config `json:"result"` // Policy.Preset(base)
}

type oPresetOfRow struct {
	Config gates.Config `json:"config"`
	Result string       `json:"result"`
}

func oPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

var oListStatuses = []string{"CURRENT", "PLANNING", "COMPLETED", "DROPPED", "PAUSED", "REPEATING"}

func oRandConfig(r *rand.Rand) gates.Config {
	c := gates.Default()
	switch r.IntN(8) {
	case 0:
		return gates.Config{}
	case 1:
		c, _ = gates.ApplyDownloadPreset(c, oPick(r, gates.DownloadPresets))
		return c
	case 2:
		p, _ := gates.SeriesChoicePatch(gates.SeriesNothing)
		c, _ = c.Apply(p)
		return c
	}
	sets := [][]string{nil, {"CURRENT"}, {"CURRENT", "REPEATING", "PLANNING"}, {"PLANNING"}, {"PAUSED", "DROPPED"}, oListStatuses}
	c.ListStatus = gates.ListStatusGate{Enabled: r.IntN(3) == 0, Statuses: slices.Clone(oPick(r, sets)), PlanningOnlyAiring: r.IntN(2) == 0}
	c.Format = gates.FormatGate{Enabled: r.IntN(3) == 0, Specials: r.IntN(2) == 0, OVA: r.IntN(2) == 0, Movies: r.IntN(2) == 0}
	c.ListProgress = gates.ListProgressGate{Enabled: r.IntN(3) == 0, Offset: oPick(r, []int{0, 0, 1, 2})}
	c.AirDate = gates.AirDateGate{Enabled: r.IntN(3) == 0, Days: oPick(r, []int{14, 7, 1, 30})}
	c.LookAhead = gates.LookAheadGate{Enabled: r.IntN(3) == 0, Max: oPick(r, []int{3, 1, 2, 5})}
	c.RunCaps = gates.RunCapsGate{Enabled: r.IntN(4) == 0, PerRun: oPick(r, []int{0, 2}), PerDay: oPick(r, []int{0, 5})}
	return c
}

func oRandSubset(r *rand.Rand, from, to, per100 int) []int {
	var out []int
	for e := from; e <= to; e++ {
		if r.IntN(100) < per100 {
			out = append(out, e)
		}
	}
	return out
}

var oStates = []store.EpisodeState{store.EpisodeWanted, store.EpisodeDownloading, store.EpisodeOnDisk,
	store.EpisodeUpgrading, store.EpisodeAcquiredRemoved, store.EpisodeWatched, store.EpisodeSkipped,
	store.EpisodeBlocked, store.EpisodeUnavailable, ""}

func oRandInput(r *rand.Rand) Input {
	s := Series{ID: 4242, Format: oPick(r, []string{"TV", "MOVIE", "SPECIAL", "OVA", "ONA", ""}),
		AiringStatus: oPick(r, []string{StatusFinished, StatusFinished, StatusReleasing, StatusReleasing, StatusHiatus,
			StatusCancelled, StatusNotYet, "", "bogus"}),
		ListStatus: oPick(r, append([]string{""}, oListStatuses...)),
		Progress:   oPick(r, []int{0, 0, 2, 5, 12}), Monitored: r.IntN(6) != 0}
	if r.IntN(5) != 0 {
		s.Episodes = oIP(oPick(r, []int{0, 1, 4, 12, 12}))
	}
	if r.IntN(5) >= 2 {
		s.NextAiringEp = oIP(oPick(r, []int{0, 1, 3, 6, 9, 13}))
	}
	if r.IntN(4) != 0 {
		s.NextAiringAt = oTP(oNow.Add(oPick(r, []time.Duration{-2 * time.Hour, oDay, 6 * oDay, 3 * oDay})))
	}
	in := Input{Series: s, Gates: oRandConfig(r), Now: oNow,
		Local: oRandSubset(r, 1, 14, 25), InFlight: oRandSubset(r, 1, 14, 12), MaxSeen: oPick(r, []int{0, 3, 8, 15}),
		Grace: oPick(r, []time.Duration{0, time.Hour, DefaultGrace, DefaultGrace})}
	for range r.IntN(4) {
		at := oPick(r, []time.Time{oNow.Add(-time.Hour), oNow.Add(-47 * time.Hour), oNow.Add(-48 * time.Hour),
			oNow.Add(-49 * time.Hour), oNow.Add(time.Hour), {}})
		in.Archived = append(in.Archived, Archived{Episode: 1 + r.IntN(14), At: at})
	}
	if r.IntN(10) == 0 {
		in.Attention = []string{"3 unplaced files"}
	}
	if r.IntN(3) != 0 {
		in.Ledger = map[int]store.EpisodeRecord{}
		for e := 1; e <= 14; e++ {
			if r.IntN(4) != 0 {
				continue
			}
			rec := store.EpisodeRecord{SeriesID: s.ID, Episode: e, State: oPick(r, oStates),
				Actor: oPick(r, []string{"", "user", "library", "dispatch"}), Reason: oPick(r, []string{"", "recap"})}
			if r.IntN(2) == 0 {
				rec.UpdatedAt = oNow.Add(-oDay)
				id := int64(500 + e)
				rec.DownloadID, rec.LocalFileID, rec.LocalPath = &id, &id, "/lib/show/ep.mkv"
			}
			in.Ledger[e] = rec
		}
	}
	in.Requested = oRandSubset(r, 1, 14, 8)
	in.Replace = oRandSubset(r, 1, 14, 8)
	if r.IntN(2) == 0 {
		in.FirstSeen = map[int]time.Time{}
		for e := 1; e <= 14; e++ {
			if r.IntN(10) < 4 {
				in.FirstSeen[e] = oNow.Add(-oPick(r, []time.Duration{time.Hour, 3 * oDay, 10 * oDay, 14 * oDay, 20 * oDay, 300 * oDay}))
			}
		}
	}
	return in
}

func TestWriteWantedOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	r := rand.New(rand.NewPCG(20261011, 5))
	wnow := time.Date(2026, 10, 19, 12, 0, 0, 0, time.UTC)
	mon := func(status string, eps, next *int, progress int) Series {
		return Series{AiringStatus: status, Episodes: eps, NextAiringEp: next, Progress: progress, Monitored: true}
	}
	pre := func(p Policy) gates.Config { return p.Preset(gates.Default()) }

	var rows []oComputeRow
	// TestCompute.
	for _, tc := range []struct {
		name string
		in   Input
	}{
		{"finished, nothing local", Input{Series: mon("FINISHED", oIP(4), nil, 0)}},
		{"finished, partly local", Input{Series: mon("FINISHED", oIP(4), nil, 0), Local: []int{1, 2, 4}}},
		{"releasing uses next airing minus one", Input{Series: mon("RELEASING", oIP(12), oIP(5), 0), Local: []int{1, 2}}},
		{"releasing, total episodes unknown", Input{Series: mon("RELEASING", nil, oIP(3), 0)}},
		{"releasing, first episode not aired yet", Input{Series: mon("RELEASING", nil, oIP(1), 0)}},
		{"releasing, next airing above known total is capped", Input{Series: mon("RELEASING", oIP(3), oIP(9), 0)}},
		{"releasing, next airing unknown falls back to releases", Input{Series: mon("RELEASING", nil, nil, 0), MaxSeen: 2}},
		{"hiatus behaves like releasing", Input{Series: mon("HIATUS", oIP(24), oIP(4), 0)}},
		{"not yet released", Input{Series: mon("NOT_YET_RELEASED", oIP(12), nil, 0), MaxSeen: 3}},
		{"finished, unknown count uses releases and flags it", Input{Series: mon("FINISHED", nil, nil, 0), MaxSeen: 3}},
		{"finished, unknown count and no releases", Input{Series: mon("FINISHED", nil, nil, 0)}},
		{"zero episode count counts as unknown", Input{Series: mon("FINISHED", oIP(0), nil, 0), MaxSeen: 1}},
		{"cancelled uses releases, capped by known total", Input{Series: mon("CANCELLED", oIP(12), nil, 0), MaxSeen: 6}},
		{"cancelled, releases above total are capped", Input{Series: mon("CANCELLED", oIP(2), nil, 0), MaxSeen: 6}},
		{"unknown status yields nothing", Input{Series: mon("", oIP(12), nil, 0)}},
		{"in-flight overlap", Input{Series: mon("FINISHED", oIP(6), nil, 0), Local: []int{1, 2}, InFlight: []int{2, 3, 4}}},
		{"in-flight outside the expected range is ignored", Input{Series: mon("RELEASING", nil, oIP(3), 0), InFlight: []int{2, 9}}},
		{"archived inside the grace period", Input{Series: mon("FINISHED", oIP(3), nil, 0),
			Archived: []Archived{{1, wnow.Add(-time.Hour)}, {2, wnow.Add(-47 * time.Hour)}}, Grace: 48 * time.Hour}},
		{"archived past the grace period is wanted again", Input{Series: mon("FINISHED", oIP(3), nil, 0),
			Archived: []Archived{{1, wnow.Add(-49 * time.Hour)}, {2, wnow.Add(-time.Hour)}}, Grace: 48 * time.Hour}},
		{"zero grace disables the archive", Input{Series: mon("FINISHED", oIP(2), nil, 0), Archived: []Archived{{1, wnow}}}},
		{"local wins over in-flight and archived", Input{Series: mon("FINISHED", oIP(1), nil, 0), Local: []int{1}, InFlight: []int{1},
			Archived: []Archived{{1, wnow}}, Grace: time.Hour}},
		{"all_missing ignores progress", Input{Series: mon("FINISHED", oIP(4), nil, 3), Gates: pre(AllMissing)}},
		{"after_progress skips watched episodes", Input{Series: mon("FINISHED", oIP(5), nil, 3), Gates: pre(AfterProgress), Local: []int{4}}},
		{"after_progress with zero progress wants everything", Input{Series: mon("RELEASING", nil, oIP(3), 0), Gates: pre(AfterProgress)}},
		{"after_progress with progress beyond aired", Input{Series: mon("RELEASING", nil, oIP(3), 5), Gates: pre(AfterProgress)}},
		{"no gates configured wants everything", Input{Series: mon("FINISHED", oIP(2), nil, 2)}},
		{"needing attention wants nothing that is not on disk", Input{Series: mon("FINISHED", oIP(3), nil, 0), Local: []int{1},
			InFlight: []int{2}, Attention: []string{"12 unplaced files"}}},
		{"unmonitored wants nothing", Input{Series: Series{AiringStatus: "FINISHED", Episodes: oIP(2)}}},
		{"unmonitored reports local, in flight and archived first", Input{Series: Series{AiringStatus: "FINISHED", Episodes: oIP(4)},
			Local: []int{1}, InFlight: []int{2}, Archived: []Archived{{Episode: 3, At: wnow.Add(-time.Hour)}}, Grace: DefaultGrace}},
	} {
		tc.in.Now = wnow
		rows = append(rows, oCompute("TestCompute: "+tc.name, tc.in))
	}
	// TestComputeUpperBound.
	for _, s := range []Series{mon("RELEASING", oIP(12), nil, 0), mon("HIATUS", nil, nil, 0), mon("FINISHED", nil, nil, 0),
		mon("CANCELLED", oIP(12), nil, 0), mon("FINISHED", oIP(12), nil, 0), mon("RELEASING", oIP(12), oIP(4), 0)} {
		rows = append(rows, oCompute("TestComputeUpperBound", Input{Series: s, MaxSeen: 5, Now: wnow}))
	}
	// TestComputeLedger.
	ledgerIn := Input{
		Series: mon("FINISHED", oIP(8), nil, 6), Gates: pre(AfterProgress), Now: wnow, Grace: DefaultGrace, Local: []int{1},
		Ledger: map[int]store.EpisodeRecord{
			1: {State: store.EpisodeOnDisk}, 2: {State: store.EpisodeAcquiredRemoved}, 3: {State: store.EpisodeWatched},
			4: {State: store.EpisodeSkipped}, 5: {State: store.EpisodeWanted}, 7: {State: store.EpisodeBlocked},
			8: {State: store.EpisodeUnavailable},
		},
		Requested: []int{5}, Archived: []Archived{{Episode: 5, At: wnow.Add(-time.Hour)}},
	}
	rows = append(rows, oCompute("TestComputeLedger", ledgerIn))
	ledgerIn.InFlight = []int{5}
	rows = append(rows, oCompute("TestComputeLedger", ledgerIn))
	// TestComputeReplace.
	repl := Input{Series: mon("FINISHED", oIP(4), nil, 4), Gates: pre(AfterProgress), Now: wnow, Grace: DefaultGrace,
		Local: []int{1, 2, 3, 4}, Replace: []int{3}}
	rows = append(rows, oCompute("TestComputeReplace", repl))
	noRepl := repl
	noRepl.Replace = nil
	rows = append(rows, oCompute("TestComputeReplace", noRepl))
	for _, mod := range []func(*Input){
		func(in *Input) { in.InFlight = []int{3} },
		func(in *Input) { in.Ledger = map[int]store.EpisodeRecord{3: {Episode: 3, State: store.EpisodeUpgrading}} },
		func(in *Input) { in.Series.Monitored = false },
		func(in *Input) { in.Attention = []string{"unplaced files"} },
		func(in *Input) { in.Ledger = map[int]store.EpisodeRecord{3: {Episode: 3, State: store.EpisodeSkipped}} },
		func(in *Input) { in.Ledger = map[int]store.EpisodeRecord{3: {Episode: 3, State: store.EpisodeBlocked}} },
	} {
		c := repl
		mod(&c)
		rows = append(rows, oCompute("TestComputeReplace", c))
	}
	// TestComputeRequestAndChoice.
	{
		next := wnow.Add(oDay)
		s := mon("RELEASING", oIP(12), oIP(9), 2)
		s.NextAiringAt, s.ListStatus = &next, "CURRENT"
		nothing, _ := gates.SeriesChoicePatch(gates.SeriesNothing)
		for _, tc := range []struct {
			preset string
			patch  gates.Patch
		}{{gates.DownloadNewOnly, nil}, {gates.DownloadKeepPace, nil}, {gates.DownloadAllMissing, nothing}} {
			cfg, err := gates.ApplyDownloadPreset(gates.Default(), tc.preset)
			if err == nil && tc.patch != nil {
				cfg, err = cfg.Apply(tc.patch)
			}
			if err != nil {
				t.Fatal(err)
			}
			rows = append(rows, oCompute("TestComputeRequestAndChoice", Input{Series: s, Gates: cfg, Now: wnow, Grace: DefaultGrace,
				Local: []int{1, 2}, Ledger: map[int]store.EpisodeRecord{3: {State: store.EpisodeWanted, Actor: "user"}}, Requested: []int{3}}))
		}
	}
	// Generated grid.
	for range 1300 {
		rows = append(rows, oCompute("grid", oRandInput(r)))
	}

	// wanted_ranges (library.FormatRanges through Result.WantedRanges).
	var ranges []oRangesRow
	for _, w := range [][]int{{1, 2, 3, 5, 7, 8}, nil, {1}, {1, 2}, {1, 3}, {1, 1, 2}, {3, 2, 1}, {0, 1}, {-2, -1, 0, 5},
		{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12}, {2, 4, 6}, {5, 6, 6, 7}} {
		ranges = append(ranges, oRangesRow{oInts(w), Result{Wanted: w}.WantedRanges()})
	}

	// series_gates.
	var sg []oSeriesGatesRow
	keep, _ := gates.ApplyDownloadPreset(gates.Default(), gates.DownloadKeepPace)
	bad := gates.Config{ListProgress: gates.ListProgressGate{Offset: -1}}
	raws := []*string{nil, oS(""), oS("null"), oS(" null "), oS("{}"), oS("[1]"), oS("{"), oS(`"x"`),
		oS(`{"list_progress":{"enabled":true}}`), oS(`{"air_date":{"enabled":true,"days":0}}`), oS(`{"bogus":{}}`),
		oS(`{"look_ahead":{"max":"three"}}`), oS(`{"run_caps":{"enabled":true}}`), oS(`{"air_date":null}`),
		oS(`{"list_status":{"enabled":true,"statuses":[]}}`), oS(`{"look_ahead":{"enabled":true,"max":2}}`),
		oS(`{"list_progress":{"enabled":false},"air_date":{"enabled":true},"look_ahead":{"enabled":false}}`),
		oS(`{"format":{"movies":false},"air_date":{"days":7.0}}`), oS(`{"list_progress":{"offset":0}}`)}
	for gi, global := range []gates.Config{gates.Default(), {}, keep, bad} {
		for _, raw := range raws {
			var b []byte
			if raw != nil {
				b = []byte(*raw)
			}
			c, err := SeriesGates(global, b)
			sg = append(sg, oSeriesGatesRow{[]string{"default", "zero", "keep_pace", "invalid"}[gi], oCfg(global), raw, oCfg(c), oErr(err)})
		}
	}

	// policy_preset and preset_of.
	var policies []oPolicyRow
	var presetOf []oPresetOfRow
	bases := []gates.Config{gates.Default(), {}, keep, bad,
		{ListProgress: gates.ListProgressGate{Enabled: true, Offset: 3}}, {AirDate: gates.AirDateGate{Enabled: true}}}
	for range 20 {
		bases = append(bases, oRandConfig(r))
	}
	for _, base := range bases {
		for _, p := range []Policy{AllMissing, AfterProgress, "custom", "", "new_only"} {
			policies = append(policies, oPolicyRow{string(p), p.Valid(), oCfg(base), oCfg(p.Preset(base))})
		}
		presetOf = append(presetOf, oPresetOfRow{oCfg(base), string(PresetOf(base))})
	}

	sections := []oSection{{"compute", oRows(rows)}, {"wanted_ranges", oRows(ranges)}, {"series_gates", oRows(sg)},
		{"policy_preset", oRows(policies)}, {"preset_of", oRows(presetOf)}}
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
