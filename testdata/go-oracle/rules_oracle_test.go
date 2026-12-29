// SPDX-License-Identifier: GPL-3.0-or-later

package rules

// Writes the Go oracle for mimamori-desktop's rules port: fields and operators, condition
// compilation and evaluation, rule matching, media classification, the engine's Evaluate
// (filter, buckets, ranks, every reason) on candidate sets built from the release corpus
// and on every case of the package's own tests, the engine's group, resolution and lock
// queries, CompareQuality, presets, languages and media preferences. Uses the package's
// test helpers (cand, tanyaCands, cinemaCand, genRules, genCandidate, genRule). Run:
// ORACLE_OUT=/path/rules.json go test ./internal/rules -run TestWriteRulesOracle -count=1

import (
	"crypto/sha1"
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/recognition"
	"github.com/Pnakoryn/mimamori/internal/release"
	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/store"
)

// ---- JSON mirrors ----

type oInfo struct {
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

func eps(e *release.Episodes) *[2]float64 {
	if e == nil {
		return nil
	}
	return &[2]float64{e.First, e.Last}
}

func nonNil[T any](s []T) []T {
	if s == nil {
		return []T{}
	}
	return s
}

func toInfo(in release.Info) oInfo {
	return oInfo{in.Title, nonNil(in.AltTitles), in.Group, in.Season, in.S00, in.Part, eps(in.Episodes),
		in.EpisodeTitle, in.EpisodeAlt, in.Version, in.Resolution, nonNil(in.VideoTerms), in.Audio.String(),
		in.DubLanguage, in.Subs.String(), in.Codec.String(), in.BitDepth, in.Source.String(), in.Recording,
		in.Type.String(), in.Year, in.Checksum, in.Extension, in.IsBatch}
}

type oRelease struct {
	Source    string `json:"source"`
	InfoHash  string `json:"info_hash"`
	Title     string `json:"title"`
	Category  string `json:"category"`
	Size      int64  `json:"size"`
	Seeders   int    `json:"seeders"`
	Leechers  int    `json:"leechers"`
	Downloads int    `json:"downloads"`
	Trusted   bool   `json:"trusted"`
	Remake    bool   `json:"remake"`
}

type oMatch struct {
	SeriesID   int64       `json:"series_id"`
	Episodes   *[2]float64 `json:"episodes"`
	Confidence float64     `json:"confidence"`
	Method     string      `json:"method"`
	Identified bool        `json:"identified"`
}

type oSeries struct {
	ID           int64  `json:"id"`
	TitleRomaji  string `json:"title_romaji"`
	Format       string `json:"format"`
	AiringStatus string `json:"airing_status"`
	ListStatus   string `json:"list_status"`
	Episodes     *int   `json:"episodes"`
	Progress     int    `json:"progress"`
}

type oLocal struct {
	Group      string `json:"group"`
	Resolution int    `json:"resolution"`
	Version    int    `json:"version"`
}

type oCand struct {
	Release        oRelease `json:"release"`
	Info           oInfo    `json:"info"`
	Match          oMatch   `json:"match"`
	Series         *oSeries `json:"series"`
	Local          *oLocal  `json:"local"`
	SeedersUnknown bool     `json:"seeders_unknown"`
}

func toCand(c Candidate) oCand {
	r := c.Release
	o := oCand{
		Release: oRelease{r.Source, r.InfoHash, r.Title, r.Category, r.Size, r.Seeders, r.Leechers, r.Downloads, r.Trusted, r.Remake},
		Info:    toInfo(c.Info),
		Match: oMatch{SeriesID: c.Match.SeriesID, Episodes: eps(c.Match.Episodes), Confidence: c.Match.Confidence,
			Method: string(c.Match.Method), Identified: c.Match.Identified},
		SeedersUnknown: c.SeedersUnknown,
	}
	if s := c.Series; s != nil {
		o.Series = &oSeries{s.ID, s.TitleRomaji, s.Format, s.AiringStatus, s.ListStatus, s.Episodes, s.Progress}
	}
	if l := c.Local; l != nil {
		o.Local = &oLocal{l.Group, l.Resolution, l.Version}
	}
	return o
}

func toCands(cs []Candidate) []oCand {
	out := make([]oCand, len(cs))
	for i, c := range cs {
		out[i] = toCand(c)
	}
	return out
}

type oCond struct {
	Field string `json:"field"`
	Op    string `json:"op"`
	Value string `json:"value"`
}

type oRule struct {
	ID         int64   `json:"id"`
	Name       string  `json:"name"`
	Enabled    bool    `json:"enabled"`
	Priority   int     `json:"priority"`
	Action     string  `json:"action"`
	Match      string  `json:"match"`
	Scope      []int64 `json:"scope"`
	Conditions []oCond `json:"conditions"`
}

func toRule(r store.Rule) oRule {
	o := oRule{r.ID, r.Name, r.Enabled, r.Priority, r.Action, r.Match, nonNil(r.Scope), []oCond{}}
	for _, c := range r.Conditions {
		o.Conditions = append(o.Conditions, oCond(c))
	}
	return o
}

func toRules(rs []store.Rule) []oRule {
	out := []oRule{}
	for _, r := range rs {
		out = append(out, toRule(r))
	}
	return out
}

type oGroup struct {
	Group    string `json:"group"`
	Rank     int    `json:"rank"`
	SeriesID int64  `json:"series_id"`
}

func toGroups(gs []store.GroupPriority) []oGroup {
	out := []oGroup{}
	for _, g := range gs {
		out = append(out, oGroup(g))
	}
	return out
}

// oPrefs keeps nil lists as null: a nil list follows the global preference, an empty one
// switches the list off (Merge).
type oPrefs struct {
	Sub       string   `json:"sub"`
	Dual      string   `json:"dual"`
	Dub       string   `json:"dub"`
	Hardsub   string   `json:"hardsub"`
	Cinema    string   `json:"cinema"`
	Codecs    []string `json:"codecs"`
	BitDepths []int    `json:"bit_depths"`
	Sources   []string `json:"sources"`
}

func toPrefs(p MediaPrefs) oPrefs {
	return oPrefs{string(p.Sub), string(p.Dual), string(p.Dub), string(p.Hardsub), string(p.Cinema), p.Codecs, p.BitDepths, p.Sources}
}

type oSeriesPrefs struct {
	SeriesID int64  `json:"series_id"`
	Prefs    oPrefs `json:"prefs"`
}

// oMedia lists the per-series overrides sorted by series ID; series is null for a nil map.
type oMedia struct {
	Global oPrefs         `json:"global"`
	Series []oSeriesPrefs `json:"series"`
}

func toMedia(m *MediaConfig) *oMedia {
	if m == nil {
		return nil
	}
	o := &oMedia{Global: toPrefs(m.Global)}
	if m.Series != nil {
		o.Series = []oSeriesPrefs{}
		ids := make([]int64, 0, len(m.Series))
		for id := range m.Series {
			ids = append(ids, id)
		}
		slices.Sort(ids)
		for _, id := range ids {
			o.Series = append(o.Series, oSeriesPrefs{id, toPrefs(m.Series[id])})
		}
	}
	return o
}

type oRanking struct {
	Criteria    []string `json:"criteria"`
	Resolutions []string `json:"resolutions"`
	Media       *oMedia  `json:"media"`
}

func toRanking(rk Ranking) oRanking {
	o := oRanking{Criteria: []string{}, Resolutions: nonNil(rk.Resolutions), Media: toMedia(rk.Media)}
	for _, c := range rk.Criteria {
		o.Criteria = append(o.Criteria, string(c))
	}
	return o
}

type oLock struct {
	SeriesID int64  `json:"series_id"`
	Group    string `json:"group"`
	Origin   string `json:"origin"`
}

type oBlocked struct {
	SeriesID  int64  `json:"series_id"`
	InfoHash  string `json:"info_hash"` // the map key: lower-case
	Title     string `json:"title"`
	BlockedAt string `json:"blocked_at"` // RFC 3339, UTC
	BlockedBy string `json:"blocked_by"`
}

type oEngine struct {
	Name    string     `json:"name"`
	Rules   []oRule    `json:"rules"`
	Groups  []oGroup   `json:"groups"`
	Ranking oRanking   `json:"ranking"`
	Locks   []oLock    `json:"locks"`
	Blocked []oBlocked `json:"blocked"`
}

type oBucket struct {
	SeriesID    int64   `json:"series_id"`
	HasEpisodes bool    `json:"has_episodes"`
	First       float64 `json:"first"`
	Last        float64 `json:"last"`
	Batch       bool    `json:"batch"`
}

type oResult struct {
	Bucket   oBucket  `json:"bucket"`
	Accepted bool     `json:"accepted"`
	Rank     int      `json:"rank"`
	Of       int      `json:"of"`
	Verdict  string   `json:"verdict"`
	Reasons  []string `json:"reasons"`
}

func toResults(rs []Result) []oResult {
	out := make([]oResult, len(rs))
	for i, r := range rs {
		out[i] = oResult{oBucket(r.Bucket), r.Accepted, r.Rank, r.Of, r.Verdict(), nonNil(r.Reasons)}
	}
	return out
}

func errStr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

// ---- engines ----

type engSpec struct {
	name    string
	rules   []store.Rule
	groups  []store.GroupPriority
	rk      Ranking
	locks   map[int64]store.GroupLock
	blocked map[int64]map[string]store.BlockedRelease
}

func (s engSpec) build(t *testing.T) *Engine {
	t.Helper()
	e, err := New(s.rules, s.groups, s.rk)
	if err != nil {
		t.Fatalf("engine %s: %v", s.name, err)
	}
	if s.locks != nil {
		e = e.WithGroupLocks(s.locks)
	}
	if s.blocked != nil {
		e = e.WithBlocked(s.blocked)
	}
	return e
}

func (s engSpec) json() oEngine {
	o := oEngine{Name: s.name, Rules: toRules(s.rules), Groups: toGroups(s.groups), Ranking: toRanking(s.rk),
		Locks: []oLock{}, Blocked: []oBlocked{}}
	ids := make([]int64, 0, len(s.locks))
	for id := range s.locks {
		ids = append(ids, id)
	}
	slices.Sort(ids)
	for _, id := range ids {
		l := s.locks[id]
		o.Locks = append(o.Locks, oLock{id, l.Group, l.Origin})
	}
	ids = ids[:0]
	for id := range s.blocked {
		ids = append(ids, id)
	}
	slices.Sort(ids)
	for _, id := range ids {
		hs := make([]string, 0, len(s.blocked[id]))
		for h := range s.blocked[id] {
			hs = append(hs, h)
		}
		sort.Strings(hs)
		for _, h := range hs {
			b := s.blocked[id][h]
			o.Blocked = append(o.Blocked, oBlocked{id, h, b.Title, b.BlockedAt.UTC().Format(time.RFC3339), b.BlockedBy})
		}
	}
	return o
}

// ---- corpus candidate sets ----

type oracleCase struct {
	Name      string    `json:"name"`
	AniListID *int64    `json:"anilist_id"`
	AniEps    []float64 `json:"anilist_episodes"`
	file      string
}

func loadOracleCorpus(t *testing.T) []oracleCase {
	t.Helper()
	files, err := filepath.Glob(filepath.Join("..", "..", "testdata", "releases", "*.json"))
	if err != nil || len(files) == 0 {
		t.Fatalf("no corpus files: %v", err)
	}
	sort.Strings(files)
	var all []oracleCase
	for _, f := range files {
		b, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		var cs []oracleCase
		if err := json.Unmarshal(b, &cs); err != nil {
			t.Fatal(err)
		}
		for i := range cs {
			cs[i].file = strings.TrimSuffix(filepath.Base(f), ".json")
		}
		all = append(all, cs...)
	}
	return all
}

type candSet struct {
	name  string
	cands []Candidate
}

var (
	oracleGroups = []string{"SubsPlease", "Erai-raws", "ASW", "Judas", "EMBER", "Yameii", "ToonsHub", "AnoZu"}
	oracleTags   = []string{"[v2]", "[English Dub]", "[Dual Audio]", "[Multi Audio]", "[HardSub]", "[HEVC 10bit]",
		"[x264 8bit]", "[AV1]", "[BD]", "[WEB-DL]", "[CAM]", "[HDTS]", "[Multi-Subs]", "[Batch]"}
	resRe   = regexp.MustCompile(`\b(2160|1080|720|480)p\b`)
	groupRe = regexp.MustCompile(`^\[[^\]]*\]`)
	extRe   = regexp.MustCompile(`\.(mkv|mp4|avi)$`)
)

func variantName(r *rand.Rand, name string) string {
	for n := 1 + r.IntN(2); n > 0; n-- {
		switch r.IntN(3) {
		case 0:
			if groupRe.MatchString(name) {
				name = groupRe.ReplaceAllString(name, "["+pick(r, oracleGroups)+"]")
				continue
			}
			fallthrough
		case 1:
			if resRe.MatchString(name) {
				name = resRe.ReplaceAllString(name, pick(r, []string{"2160", "1080", "720", "480"})+"p")
				continue
			}
			fallthrough
		default:
			tag := pick(r, oracleTags)
			if loc := extRe.FindStringIndex(name); loc != nil {
				name = name[:loc[0]] + " " + tag + name[loc[0]:]
			} else {
				name += " " + tag
			}
		}
	}
	return name
}

func hashOf(i int, name string) string {
	return fmt.Sprintf("%x", sha1.Sum([]byte(fmt.Sprintf("%d|%s", i, name))))
}

func corpusCandidate(r *rand.Rand, i int, name string, c oracleCase, series *store.Series, local *Local) Candidate {
	in := release.Parse(name)
	resBase := map[int]int64{480: 200 * mib, 720: 700 * mib, 1080: 1400 * mib, 2160: 4096 * mib}
	base, ok := resBase[in.Resolution]
	if !ok {
		base = 1000 * mib
	}
	n := int64(1)
	if in.Episodes != nil {
		n = max(int64(in.Episodes.Last)-int64(in.Episodes.First)+1, 1)
	} else if in.IsBatch {
		n = 12
	}
	size := int64(float64(base*n) * (0.6 + 0.8*r.Float64()))
	switch r.IntN(20) {
	case 0:
		size = 0
	case 1:
		size = 10 * mib
	case 2:
		size = (20 << 30) * n
	}
	cand := Candidate{
		Release: source.Release{
			Source: "nyaa", InfoHash: hashOf(i, name), Title: name, Category: "1_2", Size: size,
			Seeders: pick(r, []int{0, 1, 2, 7, 25, 130, 900}), Leechers: r.IntN(40), Downloads: r.IntN(5000),
			Trusted: r.IntN(3) == 0, Remake: r.IntN(15) == 0,
		},
		Info:   in,
		Series: series,
		Local:  local,
	}
	if r.IntN(6) == 0 {
		cand.Release.Source = "animetosho"
	}
	if r.IntN(10) == 0 {
		cand.Release.Category = "1_3"
	}
	if r.IntN(15) == 0 {
		cand.Release.InfoHash = strings.ToUpper(cand.Release.InfoHash)
	}
	if r.IntN(10) == 0 {
		cand.SeedersUnknown, cand.Release.Seeders = true, 0
	}
	cand.Match = recognition.Match{SeriesID: *c.AniListID, Confidence: float64(900+r.IntN(101)) / 1000,
		Identified: true, Method: pick(r, []recognition.Method{recognition.MethodExact, recognition.MethodExact,
			recognition.MethodFuzzy, recognition.MethodSeason})}
	if len(c.AniEps) > 0 {
		cand.Match.Episodes = &release.Episodes{First: c.AniEps[0], Last: c.AniEps[len(c.AniEps)-1]}
	} else if in.Episodes != nil {
		e := *in.Episodes
		cand.Match.Episodes = &e
	}
	if r.IntN(12) == 0 {
		cand.Match.Identified, cand.Match.Confidence = false, 0.5
	}
	return cand
}

func corpusSets(t *testing.T, r *rand.Rand) []candSet {
	cases := loadOracleCorpus(t)
	var sets []candSet
	k := 0
	for ci := 0; ci < len(cases); ci += 5 {
		c := cases[ci]
		var series *store.Series
		if r.IntN(2) == 0 {
			in := release.Parse(c.Name)
			series = &store.Series{ID: *c.AniListID, TitleRomaji: in.Title,
				Format: pick(r, []string{"TV", "TV", "MOVIE", "OVA"}), AiringStatus: pick(r, []string{"RELEASING", "FINISHED"}),
				ListStatus: pick(r, []string{"CURRENT", "PLANNING", "COMPLETED"}), Progress: r.IntN(13)}
			switch r.IntN(3) {
			case 0:
				series.Episodes = ptr(12)
			case 1:
				series.Episodes = ptr(24)
			}
		}
		var local *Local
		if r.IntN(4) == 0 {
			local = &Local{Group: pick(r, oracleGroups), Resolution: pick(r, []int{720, 1080}), Version: 1}
		}
		names := []string{c.Name}
		for n := 2 + r.IntN(5); n > 0; n-- {
			names = append(names, variantName(r, c.Name))
		}
		set := candSet{name: fmt.Sprintf("corpus-%03d-%s", ci, c.file)}
		for _, name := range names {
			set.cands = append(set.cands, corpusCandidate(r, k, name, c, series, local))
			k++
		}
		sets = append(sets, set)
	}
	return sets
}

// ---- test-case sets and engines (the package's own tests) ----

func editCand(c Candidate, f func(c *Candidate)) Candidate {
	if f != nil {
		f(&c)
	}
	return c
}

func withSeries(cs []Candidate, id int64) []Candidate {
	out := slices.Clone(cs)
	for i := range out {
		out[i].Match.SeriesID = id
	}
	return out
}

type evalCase struct {
	engine string
	set    candSet
}

func testCases(t *testing.T) ([]engSpec, []evalCase) {
	gp := globalGroups(testPrefs.Groups...)
	media := func(name string, mc *MediaConfig, groups ...string) engSpec {
		rk := DefaultRanking(testPrefs.Resolution)
		rk.Media = mc
		return engSpec{name: name, rules: DefaultRules(), groups: globalGroups(groups...), rk: rk}
	}
	selectRules := append(DefaultRules(), store.Rule{
		Name: "only SubsPlease", Enabled: true, Action: "select", Match: "all", Scope: []int64{1},
		Conditions: []store.RuleCondition{cond("episode.group", OpEq, "subsplease")},
	})
	strong := store.Rule{Name: "Judas for series 1", Enabled: true, Action: "prefer", Scope: []int64{1},
		Conditions: []store.RuleCondition{cond("episode.group", OpEq, "Judas")}}
	soft := store.Rule{Name: "HEVC", Enabled: true, Action: "prefer", Priority: 1,
		Conditions: []store.RuleCondition{cond("episode.video", OpContains, "hevc")}}
	disabled := DefaultRules()
	disabled[0].Enabled = false
	blockedAt := time.Date(2026, 11, 29, 8, 0, 0, 0, time.UTC)
	specs := []engSpec{
		{name: "test-default", rules: DefaultRules(), groups: gp, rk: DefaultRanking(testPrefs.Resolution)},
		{name: "test-series-override", rules: DefaultRules(),
			groups: append(globalGroups("SubsPlease", "Erai-raws"), store.GroupPriority{Group: "erai-RAWS", Rank: 1, SeriesID: 1}),
			rk:     DefaultRanking(testPrefs.Resolution)},
		{name: "test-select", rules: selectRules, rk: DefaultRanking(testPrefs.Resolution)},
		{name: "test-prefer", rules: []store.Rule{strong, soft}, groups: globalGroups("SubsPlease", "Erai-raws"), rk: DefaultRanking(testPrefs.Resolution)},
		{name: "test-disabled", rules: disabled, rk: DefaultRanking(testPrefs.Resolution)},
		{name: "test-custom-ranking", groups: globalGroups("SubsPlease"),
			rk: Ranking{Criteria: []Criterion{CritSeeders, CritGroup}, Resolutions: []string{"1080p"}}},
		{name: "test-lock", rules: DefaultRules(), groups: gp, rk: DefaultRanking(testPrefs.Resolution),
			locks: map[int64]store.GroupLock{1: {SeriesID: 1, Group: "Erai-raws", Origin: store.LockOriginManual}}},
		{name: "test-unlocked", rules: DefaultRules(), groups: gp, rk: DefaultRanking(testPrefs.Resolution),
			locks: map[int64]store.GroupLock{1: {SeriesID: 1, Origin: store.LockOriginUnlocked}}},
		// Load on a store with no rules, groups or ranking stored: DefaultRanking(testPrefs.Resolution).
		{name: "test-blocked", rk: DefaultRanking(testPrefs.Resolution),
			blocked: map[int64]map[string]store.BlockedRelease{1: {"abc": {SeriesID: 1, InfoHash: "abc", Title: "x", BlockedAt: blockedAt, BlockedBy: "user"}}}},
		media("test-media-tanya", &MediaConfig{}, "Yameii", "AnoZu", "SubsPlease"),
		media("test-media-default", &MediaConfig{}),
		media("test-media-dub-reject", &MediaConfig{Global: MediaPrefs{Dub: PolicyReject}}),
		media("test-media-dub-prefer", &MediaConfig{Global: MediaPrefs{Sub: PolicyAllow, Dual: PolicyAllow, Dub: PolicyPrefer}}),
		media("test-media-series-dub", &MediaConfig{Series: map[int64]MediaPrefs{1: {Dub: PolicyPrefer}}}),
		media("test-media-codec", &MediaConfig{Global: MediaPrefs{Codecs: []string{"hevc", "avc"}, BitDepths: []int{10}}}),
		media("test-media-cinema-global", &MediaConfig{Global: MediaPrefs{Cinema: PolicyAllow}}),
		media("test-media-cinema-series", &MediaConfig{Series: map[int64]MediaPrefs{1: {Cinema: PolicyAllow}}}),
	}
	var cs []evalCase
	add := func(engine, name string, cands ...Candidate) {
		cs = append(cs, evalCase{engine, candSet{name, cands}})
	}
	// engine_test.go
	erai := editCand(cand("erai", "Erai-raws", 1080), func(c *Candidate) {
		c.Release.Seeders, c.Release.Trusted, c.Info.Version = 500, true, 2
	})
	add("test-default", "TestSubsPleaseBeatsEraiRaws", erai, cand("sp", "SubsPlease", 1080))
	add("test-default", "TestV2BeatsV1", editCand(cand("v1", "SubsPlease", 1080), func(c *Candidate) { c.Release.Seeders = 300 }),
		editCand(cand("v2", "SubsPlease", 1080), func(c *Candidate) { c.Info.Version = 2 }))
	ov := []Candidate{cand("sp", "SubsPlease", 1080), cand("erai", "Erai-raws", 1080)}
	add("test-series-override", "TestSeriesGroupOverride/1", ov...)
	add("test-series-override", "TestSeriesGroupOverride/2", withSeries(ov, 2)...)
	mk := func(hash, group string, res int, f func(c *Candidate)) Candidate {
		return editCand(cand(hash, group, res), f)
	}
	order := []Candidate{
		mk("a", "SubsPlease", 1080, func(c *Candidate) { c.Info.Version = 2 }),
		mk("b", "SubsPlease", 1080, func(c *Candidate) { c.Release.Trusted = true }),
		mk("c", "SubsPlease", 1080, func(c *Candidate) { c.Release.Seeders = 50 }),
		mk("d", "SubsPlease", 1080, nil),
		mk("e", "SubsPlease", 1080, func(c *Candidate) { c.Release.Size = 4000 * mib }),
		mk("f", "SubsPlease", 720, nil),
		mk("g", "SubsPlease", 480, nil),
		mk("h", "Erai-raws", 1080, func(c *Candidate) { c.Info.Version = 3 }),
		mk("i", "Unknown", 1080, nil),
		mk("j", "", 1080, nil),
	}
	slices.Reverse(order)
	add("test-default", "TestRankingOrder", order...)
	add("test-default", "TestBuckets", cand("sp", "SubsPlease", 1080),
		mk("ep6", "Erai-raws", 1080, func(c *Candidate) { c.Match.Episodes = &release.Episodes{First: 6, Last: 6} }),
		mk("other", "Erai-raws", 1080, func(c *Candidate) { c.Match.SeriesID = 2 }),
		mk("batch", "Erai-raws", 1080, func(c *Candidate) { c.Info.IsBatch = true }))
	for _, tc := range []struct {
		name string
		edit func(c *Candidate)
	}{
		{"plain", func(*Candidate) {}},
		{"remake", func(c *Candidate) { c.Release.Remake = true }},
		{"xvid", func(c *Candidate) { c.Release.Title = "[Old] Show - 05 [XviD].avi" }},
		{"lq", func(c *Candidate) { c.Release.Title = "[Old] Show - 05 [480p LQ]" }},
		{"sd in brackets", func(c *Candidate) { c.Release.Title = "[Old] Show - 05 (SD)" }},
		{"sd in title", func(c *Candidate) { c.Release.Title = "[SubsPlease] SD Gundam World Heroes - 05 (1080p)" }},
		{"unidentified", func(c *Candidate) { c.Match.Identified, c.Match.Confidence = false, 0.75 }},
		{"no seeders", func(c *Candidate) { c.Release.Seeders = 0 }},
		{"tiny", func(c *Candidate) { c.Release.Size = 10 * mib }},
		{"huge", func(c *Candidate) { c.Release.Size = 20 << 30 }},
		{"big batch", func(c *Candidate) {
			c.Release.Size, c.Info.IsBatch = 30<<30, true
			c.Match.Episodes = &release.Episodes{First: 1, Last: 12}
		}},
		{"pack of unknown length", func(c *Candidate) {
			c.Release.Size, c.Info.IsBatch, c.Match.Episodes, c.Info.Episodes = 30<<30, true, nil, nil
		}},
		{"pack of known length", func(c *Candidate) {
			c.Release.Size, c.Info.IsBatch, c.Match.Episodes, c.Info.Episodes = 30<<30, true, nil, nil
			c.Series = &store.Series{ID: 1, Episodes: ptr(1)}
		}},
		{"two discards", func(c *Candidate) { c.Release.Remake, c.Release.Seeders = true, 0 }},
	} {
		add("test-default", "TestDefaultRules/"+tc.name, mk("x", "SubsPlease", 1080, tc.edit))
	}
	sel := []Candidate{cand("sp", "SubsPlease", 1080), cand("erai", "Erai-raws", 1080)}
	add("test-select", "TestSelectAllowList", sel...)
	add("test-select", "TestSelectAllowList/remake", mk("sp", "SubsPlease", 1080, func(c *Candidate) { c.Release.Remake = true }), sel[1])
	add("test-select", "TestSelectAllowList/series2", withSeries([]Candidate{mk("sp", "SubsPlease", 1080, func(c *Candidate) { c.Release.Remake = true }), sel[1]}, 2)...)
	add("test-prefer", "TestPrefer/strong", sel...)
	add("test-prefer", "TestPrefer/soft", withSeries([]Candidate{sel[0], mk("erai", "Erai-raws", 1080, func(c *Candidate) {
		c.Info.VideoTerms = []string{"HEVC", "10bit"}
	})}, 2)...)
	add("test-disabled", "TestDisabledRuleIgnored", mk("x", "SubsPlease", 1080, func(c *Candidate) { c.Release.Remake = true }))
	add("test-custom-ranking", "TestCustomRanking", cand("sp", "SubsPlease", 1080), mk("erai", "Erai-raws", 1080, func(c *Candidate) { c.Release.Seeders = 99 }))
	add("test-lock", "TestGroupLockRejectsOtherGroups", cand("sp", "SubsPlease", 1080), cand("erai", " erai-raws ", 1080))
	add("test-unlocked", "TestGroupLockRejectsOtherGroups/unlocked", cand("sp", "SubsPlease", 1080))
	add("test-blocked", "TestLoadRejectsBlockedReleases", cand("abc", "SubsPlease", 1080), cand("def", "SubsPlease", 1080))
	add("test-blocked", "TestLoadRejectsBlockedReleases/upper", cand("ABC", "SubsPlease", 1080), mk("abc", "SubsPlease", 1080, func(c *Candidate) { c.Match.SeriesID = 2 }))
	// media_test.go
	add("test-media-tanya", "TestDefaultsPreferSubOverDualOverDub", tanyaCands()...)
	add("test-media-default", "TestDubOnlyStillPicked", tanyaCands()[:1]...)
	add("test-media-dub-reject", "TestPolicyRejectAndPreferDub/reject", tanyaCands()...)
	add("test-media-dub-prefer", "TestPolicyRejectAndPreferDub/prefer", tanyaCands()...)
	add("test-media-series-dub", "TestPerSeriesOverride/1", tanyaCands()...)
	add("test-media-series-dub", "TestPerSeriesOverride/2", withSeries(tanyaCands(), 2)...)
	a, b := cand("avc", "G", 1080), cand("hevc", "G", 1080)
	a.Info.Codec, b.Info.Codec = release.CodecAVC, release.CodecHEVC
	a.Release.Seeders, b.Release.Seeders = 50, 5
	add("test-media-default", "TestCodecPreferenceOffByDefault", a, b)
	add("test-media-codec", "TestCodecPreferenceOffByDefault/on", a, b)
	hard := mk("hard", "G", 1080, func(c *Candidate) { c.Info.Subs, c.Release.Seeders = release.SubsHard, 99 })
	add("test-media-default", "TestHardsubRanksBelowSoft", hard, cand("soft", "G", 1080))
	web := mk("web", "G", 720, func(c *Candidate) { c.Info.Source = release.SourceWeb })
	add("test-media-default", "TestCinemaRecordingRejectedByDefault", cinemaCand("cam", 99), web)
	add("test-media-default", "TestCinemaRecordingRejectedByDefault/only", cinemaCand("a", 5), cinemaCand("b", 9))
	add("test-media-cinema-global", "TestCinemaRecordingAllowed/global", cinemaCand("cam", 99))
	add("test-media-cinema-series", "TestCinemaRecordingAllowed/series", cinemaCand("cam", 99))
	return specs, cs
}

// ---- corpus engines ----

func corpusEngines(t *testing.T, sets []candSet) []engSpec {
	// Series IDs of the corpus sets, for per-series lists, overrides and locks.
	var ids []int64
	seen := map[int64]bool{}
	for _, s := range sets {
		id := s.cands[0].Match.SeriesID
		if !seen[id] {
			seen[id] = true
			ids = append(ids, id)
		}
	}
	gp := globalGroups(testPrefs.Groups...)
	def := DefaultRanking(testPrefs.Resolution)
	seededRules := DefaultRules()
	for i := range seededRules {
		seededRules[i].ID = int64(i + 1)
	}
	specs := []engSpec{
		{name: "default", rules: DefaultRules(), groups: gp, rk: def},
		{name: "default-nogroups", rules: DefaultRules(), rk: DefaultRanking(nil)},
	}
	for _, p := range Presets() {
		rs, rk, _ := ApplyPreset(p, PresetBest, seededRules, DefaultRanking(testPrefs.Resolution), testPrefs)
		specs = append(specs, engSpec{name: "preset-" + string(p), rules: rs, groups: gp, rk: rk})
	}
	for _, l := range Languages() {
		specs = append(specs, engSpec{name: "lang-" + string(l), rules: DefaultRules(), groups: gp,
			rk: ApplyLanguage(DefaultRanking(testPrefs.Resolution), l)})
	}
	formats := DefaultRanking(testPrefs.Resolution)
	formats.Media = &MediaConfig{Global: MediaPrefs{Hardsub: PolicyAvoid, Cinema: PolicyAllow,
		Codecs: []string{"hevc", "avc"}, BitDepths: []int{10, 8}, Sources: []string{"bd", "web"}}}
	specs = append(specs, engSpec{name: "media-formats", rules: DefaultRules(), groups: gp, rk: formats})
	strict := DefaultRanking(testPrefs.Resolution)
	strict.Media = &MediaConfig{
		Global: MediaPrefs{Sub: PolicyPrefer, Dual: PolicyAvoid, Dub: PolicyReject, Hardsub: PolicyReject, Codecs: []string{"x265"}},
		Series: map[int64]MediaPrefs{
			ids[0]: {Dub: PolicyPrefer},
			ids[1]: {Codecs: []string{}},
			ids[2]: {Cinema: PolicyAllow, Sources: []string{"web"}, Hardsub: PolicyAllow},
			ids[3]: {Dual: PolicyPrefer, BitDepths: []int{8}},
		},
	}
	specs = append(specs, engSpec{name: "media-strict", rules: DefaultRules(), groups: gp, rk: strict})
	custom := append(DefaultRules(),
		store.Rule{ID: 11, Name: "no batches or long ones", Enabled: true, Priority: 50, Action: "discard", Match: "any",
			Conditions: []store.RuleCondition{cond("release.title", OpContains, "batch"), cond("episode.count", OpGt, "12")}},
		store.Rule{ID: 12, Name: "big groups only", Enabled: true, Priority: 40, Action: "select", Match: "any",
			Scope:      []int64{ids[4], ids[5], ids[6]},
			Conditions: []store.RuleCondition{cond("episode.group", OpEq, "subsplease"), cond("episode.group", OpBegins, "erai")}},
		store.Rule{ID: 13, Name: "full hd", Enabled: true, Priority: 30, Action: "prefer", Scope: []int64{ids[7], ids[8]},
			Conditions: []store.RuleCondition{cond("episode.resolution", OpGe, "1080")}},
		store.Rule{ID: 14, Name: "hevc", Enabled: true, Priority: 5, Action: "prefer", Match: "all",
			Conditions: []store.RuleCondition{cond("episode.codec", OpEq, "hevc")}},
		store.Rule{ID: 15, Name: "trusted", Enabled: true, Priority: 2, Action: "prefer",
			Conditions: []store.RuleCondition{cond("release.trusted", OpEq, "true")}},
		store.Rule{ID: 16, Name: "off", Enabled: false, Priority: 99, Action: "discard",
			Conditions: []store.RuleCondition{cond("release.seeders", OpGe, "0")}},
		store.Rule{ID: 17, Name: "too big", Enabled: true, Priority: 60, Action: "discard",
			Conditions: []store.RuleCondition{cond("release.size_per_episode", OpGt, "3 GiB")}},
		store.Rule{ID: 18, Name: "bracket dub", Enabled: true, Priority: 5, Action: "prefer",
			Conditions: []store.RuleCondition{cond("release.title", OpRegex, `(?i)\[[^\]]*dub`), cond("episode.audio", OpNe, "")}},
		store.Rule{ID: 19, Name: "web source", Enabled: true, Priority: 5, Action: "prefer", Match: "any",
			Conditions: []store.RuleCondition{cond("episode.source", OpEq, "web"), cond("release.source", OpEq, "animetosho")}},
	)
	specs = append(specs, engSpec{name: "custom-rules", rules: custom, groups: gp, rk: def})
	perSeries := append(globalGroups("SubsPlease", "Erai-raws", "ASW", "Judas"),
		store.GroupPriority{Group: "Judas", Rank: 1, SeriesID: ids[0]},
		store.GroupPriority{Group: "EMBER", Rank: 2, SeriesID: ids[0]},
		store.GroupPriority{Group: "subsplease", Rank: 5, SeriesID: ids[1]},
		store.GroupPriority{Group: " ToonsHub ", Rank: 3, SeriesID: ids[1]},
		store.GroupPriority{Group: "erai-raws", Rank: 1, SeriesID: ids[1]},
		store.GroupPriority{Group: "ERAI-RAWS", Rank: 2, SeriesID: ids[1]},
		store.GroupPriority{Group: "  ", Rank: 4, SeriesID: ids[1]},
		store.GroupPriority{Group: "Yameii", Rank: 1, SeriesID: ids[2]},
		store.GroupPriority{Group: "AnoZu", Rank: 0},
	)
	specs = append(specs, engSpec{name: "groups-per-series", rules: DefaultRules(), groups: perSeries, rk: def})
	blocked := map[int64]map[string]store.BlockedRelease{}
	for i, s := range sets[:12] {
		if i%3 != 0 {
			continue
		}
		c := s.cands[len(s.cands)-1].Release
		id := s.cands[0].Match.SeriesID
		if blocked[id] == nil {
			blocked[id] = map[string]store.BlockedRelease{}
		}
		blocked[id][strings.ToLower(c.InfoHash)] = store.BlockedRelease{SeriesID: id, InfoHash: strings.ToLower(c.InfoHash),
			Title: c.Title, BlockedAt: time.Date(2026, 12, 1+i, 23, 30, 0, 0, time.UTC), BlockedBy: "user"}
	}
	for _, s := range sets {
		for _, c := range s.cands {
			if c.Release.InfoHash != strings.ToLower(c.Release.InfoHash) {
				id := c.Match.SeriesID
				if blocked[id] == nil {
					blocked[id] = map[string]store.BlockedRelease{}
				}
				blocked[id][strings.ToLower(c.Release.InfoHash)] = store.BlockedRelease{SeriesID: id,
					InfoHash: strings.ToLower(c.Release.InfoHash), Title: c.Release.Title,
					BlockedAt: time.Date(2026, 11, 2, 0, 0, 0, 0, time.UTC), BlockedBy: "user"}
			}
		}
	}
	locks := map[int64]store.GroupLock{
		ids[0]: {SeriesID: ids[0], Group: sets[0].cands[0].Info.Group, Origin: store.LockOriginManual},
		ids[1]: {SeriesID: ids[1], Group: "Erai-raws", Origin: store.LockOriginSchedule},
		ids[2]: {SeriesID: ids[2], Group: "SubsPlease", Origin: store.LockOriginUnlocked},
		ids[3]: {SeriesID: ids[3], Group: "", Origin: store.LockOriginManual},
		ids[4]: {SeriesID: ids[4], Group: " subsplease ", Origin: store.LockOriginInferred},
		ids[5]: {SeriesID: ids[5], Group: "ASW", Origin: store.LockOriginDownload},
	}
	specs = append(specs, engSpec{name: "locks-blocked", rules: DefaultRules(), groups: gp, rk: def, locks: locks, blocked: blocked})
	specs = append(specs,
		engSpec{name: "ranking-custom", rules: DefaultRules(), groups: gp,
			rk: Ranking{Criteria: []Criterion{CritSeeders, CritSize, CritResolution, CritTrusted}, Resolutions: []string{"720p", "4K", "480i", "1080"}}},
		engSpec{name: "ranking-empty", rk: Ranking{Criteria: []Criterion{}, Resolutions: []string{"1080p"}}},
	)
	rev := DefaultRanking([]string{"720p", "1080p", "480p"})
	slices.Reverse(rev.Criteria)
	specs = append(specs, engSpec{name: "ranking-reversed", rules: DefaultRules(), groups: gp, rk: rev})
	return specs
}

// ---- property-test engines and sets ----

func propertyCases(t *testing.T) ([]engSpec, []evalCase) {
	var specs []engSpec
	var cs []evalCase
	gen := func(name string, r *rand.Rand, rs []store.Rule) engSpec {
		gs := []store.GroupPriority{{Group: "SubsPlease", Rank: 1}, {Group: "Erai-raws", Rank: 2}, {Group: "Judas", Rank: 1, SeriesID: 2}}
		rk := DefaultRanking([]string{"1080p", "720p"})
		r.Shuffle(len(rk.Criteria), func(i, j int) { rk.Criteria[i], rk.Criteria[j] = rk.Criteria[j], rk.Criteria[i] })
		rk.Criteria = rk.Criteria[:r.IntN(len(rk.Criteria)+1)]
		return engSpec{name: name, rules: rs, groups: gs, rk: rk}
	}
	for seed := range uint64(40) {
		r := rand.New(rand.NewPCG(seed, 18))
		s := gen(fmt.Sprintf("prop-total-%d", seed), r, genRules(r))
		n := 2 + r.IntN(12)
		cands := make([]Candidate, n)
		for i := range cands {
			cands[i] = genCandidate(r, i, true)
			if r.IntN(10) == 0 && i > 0 {
				cands[i].Release.InfoHash = cands[i-1].Release.InfoHash
			}
		}
		specs = append(specs, s)
		cs = append(cs, evalCase{s.name, candSet{fmt.Sprintf("TestRankingIsTotalOrder/%d", seed), cands}})
	}
	for seed := range uint64(40) {
		r := rand.New(rand.NewPCG(seed, 81))
		rs := genRules(r)
		cands := make([]Candidate, 1+r.IntN(15))
		for i := range cands {
			cands[i] = genCandidate(r, i, false)
		}
		before := gen(fmt.Sprintf("prop-monotonic-%d-before", seed), rankRand(seed), rs)
		extra := genRule(r, ActionDiscard)
		extra.Enabled = true
		after := gen(fmt.Sprintf("prop-monotonic-%d-after", seed), rankRand(seed), append(append([]store.Rule(nil), rs...), extra))
		set := candSet{fmt.Sprintf("TestDiscardIsMonotonic/%d", seed), cands}
		specs = append(specs, before, after)
		cs = append(cs, evalCase{before.name, set}, evalCase{after.name, set})
	}
	return specs, cs
}

// ---- probes: candidates for condition, rule and media rows ----

func probes(sets []candSet) []Candidate {
	op := cand("x", "Erai-raws", 1080)
	op.Info.VideoTerms = []string{"HEVC"}
	op.Local = &Local{Group: "SubsPlease", Resolution: 720, Version: 1}
	op.Series = &store.Series{ID: 1, Format: "TV", ListStatus: "CURRENT", Progress: 4}
	tanya := tanyaCands()[0]
	tanya.Info.Codec, tanya.Info.BitDepth, tanya.Info.Subs = release.CodecHEVC, 10, release.SubsMulti
	pack := cand("pack", "SubsPlease", 1080)
	pack.Release.Size, pack.Info.IsBatch, pack.Match.Episodes, pack.Info.Episodes = 30<<30, true, nil, nil
	pack.Series = &store.Series{ID: 1, TitleRomaji: "Show", Format: "TV", AiringStatus: "FINISHED", ListStatus: "PLANNING", Episodes: ptr(12)}
	packUnknown := pack
	packUnknown.Series = nil
	rng := cand("range", "Judas", 720)
	rng.Info.IsBatch, rng.Info.Episodes = true, &release.Episodes{First: 1, Last: 12}
	rng.Match.Episodes = &release.Episodes{First: 13, Last: 24}
	rng.Release.Size, rng.Release.Category, rng.Release.Leechers, rng.Release.Downloads = 9<<30, "1_2", 7, 1234
	frac := cand("frac", "", 0)
	frac.Info.Version, frac.Release.Size, frac.Release.Trusted, frac.Release.Remake = 2, 1, true, true
	frac.Info.Episodes = &release.Episodes{First: 12.5, Last: 12.5}
	frac.Match = recognition.Match{SeriesID: 3, Confidence: 0.42, Method: recognition.MethodFuzzy}
	frac.Info.Source, frac.Info.Type, frac.Info.Extension = release.SourceBD, release.TypeOVA, ""
	frac.Release.Title = "Ünïcödé Shōw – 12.5 [ĞROUP] \"quoted\"\t"
	frac.Info.Title = "Ünïcödé Shōw"
	out := []Candidate{op, {SeedersUnknown: true}, {}, tanya, cand("sp", "SubsPlease", 1080), cinemaCand("cam", 3),
		pack, packUnknown, rng, frac}
	n := 0
	for _, s := range sets {
		if strings.Contains(s.name, "nonascii") && n < 2 {
			out = append(out, s.cands[0], s.cands[len(s.cands)-1])
			n++
		}
	}
	for i := 0; i < len(sets); i += 17 {
		out = append(out, sets[i].cands[len(sets[i].cands)-1])
	}
	return out
}

// ---- rows ----

type condResult struct {
	Matches  bool   `json:"matches"`
	Describe string `json:"describe"`
}

type condRow struct {
	Condition oCond        `json:"condition"`
	Error     string       `json:"error"`
	Results   []condResult `json:"results"` // one per probe; null when the condition does not compile
}

type ruleResult struct {
	InScope bool     `json:"in_scope"`
	Matches bool     `json:"matches"`
	Why     []string `json:"why"`
}

type ruleMatchRow struct {
	Rule    oRule        `json:"rule"`
	Results []ruleResult `json:"results"`
}

type compiled struct {
	Match string  `json:"match"`
	Scope []int64 `json:"scope"`
}

type compileRow struct {
	Rule     oRule     `json:"rule"`
	Error    string    `json:"error"`
	Compiled *compiled `json:"compiled"`
}

type newRow struct {
	Rules   []oRule  `json:"rules"`
	Groups  []oGroup `json:"groups"`
	Ranking oRanking `json:"ranking"`
	Error   string   `json:"error"`
}

type rankingRow struct {
	Ranking oRanking `json:"ranking"`
	Error   string   `json:"error"`
}

type evalRow struct {
	Engine  string    `json:"engine"`
	Set     string    `json:"set"`
	Results []oResult `json:"results"`
}

type setRow struct {
	Name       string  `json:"name"`
	Candidates []oCand `json:"candidates"`
}

type fieldRow struct {
	Field string   `json:"field"`
	Kind  string   `json:"kind"`
	Size  bool     `json:"size"`
	Ops   []string `json:"ops"`
}

type strIntRow struct {
	Input  string `json:"input"`
	Result int    `json:"result"`
	Error  string `json:"error"`
}

type parseSizeRow struct {
	Input  string  `json:"input"`
	Result float64 `json:"result"`
	Error  string  `json:"error"`
}

type formatSizeRow struct {
	Input  float64 `json:"input"`
	Result string  `json:"result"`
}

type intStrRow struct {
	Input  int    `json:"input"`
	Result string `json:"result"`
}

type oClass struct {
	Audio     int    `json:"audio"`
	Subs      int    `json:"subs"`
	Codec     int    `json:"codec"`
	Depth     int    `json:"depth"`
	Source    int    `json:"source"`
	AudioWhy  string `json:"audio_why"`
	SubsWhy   string `json:"subs_why"`
	CodecWhy  string `json:"codec_why"`
	DepthWhy  string `json:"depth_why"`
	SourceWhy string `json:"source_why"`
	Reject    string `json:"reject"`
}

type classifyRow struct {
	Prefs  oPrefs `json:"prefs"`
	Probe  int    `json:"probe"`
	Result oClass `json:"result"`
}

type groupsRow struct {
	Engine   string   `json:"engine"`
	SeriesID int64    `json:"series_id"`
	Result   []string `json:"result"`
}

type groupRankRow struct {
	Engine   string `json:"engine"`
	SeriesID int64  `json:"series_id"`
	Group    string `json:"group"`
	Rank     int    `json:"rank"`
	Listed   bool   `json:"listed"`
}

type resRankRow struct {
	Engine      string `json:"engine"`
	Height      int    `json:"height"`
	Rank        int    `json:"rank"`
	Resolutions int    `json:"resolutions"`
}

type lockRow struct {
	Engine      string `json:"engine"`
	SeriesID    int64  `json:"series_id"`
	Group       string `json:"group"`
	LockedGroup string `json:"locked_group"`
	LockedOK    bool   `json:"locked_ok"`
	OffLocked   string `json:"off_locked"`
	Off         bool   `json:"off"`
}

type infoRow struct {
	Name string `json:"name"`
	Info oInfo  `json:"info"`
}

type cqRow struct {
	Engine   string `json:"engine"`
	SeriesID int64  `json:"series_id"`
	AName    string `json:"a"` // a name of the infos section
	BName    string `json:"b"`
	D        int    `json:"d"`
	Why      string `json:"why"`
}

type oPrefsCfg struct {
	Groups     []string `json:"groups"`
	Resolution []string `json:"resolution"`
}

func toCfg(p config.Preferences) oPrefsCfg {
	return oPrefsCfg{nonNil(p.Groups), nonNil(p.Resolution)}
}

type presetRow struct {
	Preset         string    `json:"preset"`
	Prefs          oPrefsCfg `json:"prefs"`
	Valid          bool      `json:"valid"`
	Title          string    `json:"title"`
	Summary        string    `json:"summary"`
	Resolutions    []string  `json:"resolutions"`
	MaxEpisodeSize string    `json:"max_episode_size"`
}

type setupDef struct {
	Name    string    `json:"name"`
	Rules   []oRule   `json:"rules"`
	Ranking oRanking  `json:"ranking"`
	Prefs   oPrefsCfg `json:"prefs"`
}

// setupRow and applyRow name a row of the setups section: its rules, ranking and prefs
// are the inputs.
type setupRow struct {
	Preset string `json:"preset"`
	Setup  string `json:"setup"`
	Result any    `json:"result"`
}

type applyRow struct {
	Preset   string   `json:"preset"`
	Current  string   `json:"current"`
	Setup    string   `json:"setup"`
	OutRules []oRule  `json:"out_rules"`
	OutRk    oRanking `json:"out_ranking"`
	Rebuilt  bool     `json:"rebuilt"`
}

type langRow struct {
	Language string   `json:"language"`
	Title    string   `json:"title"`
	Summary  string   `json:"summary"`
	Prefs    []string `json:"prefs"` // sub, dual, dub
}

type detectLangRow struct {
	Media  *oMedia `json:"media"`
	Result string  `json:"result"`
}

type applyLangRow struct {
	Ranking  oRanking `json:"ranking"`
	Language string   `json:"language"`
	Result   oRanking `json:"result"`
}

type mergeRow struct {
	A      oPrefs `json:"a"`
	B      oPrefs `json:"b"`
	Result oPrefs `json:"result"`
	IsZero bool   `json:"b_is_zero"`
}

type prefsValidateRow struct {
	Prefs oPrefs `json:"prefs"`
	Error string `json:"error"`
}

type mediaValidateRow struct {
	Media oMedia `json:"media"`
	Error string `json:"error"`
}

type mediaForRow struct {
	Media    oMedia `json:"media"`
	SeriesID int64  `json:"series_id"`
	Result   oPrefs `json:"result"`
}

type defaultsObj struct {
	DefaultRules      []oRule   `json:"default_rules"`
	DefaultRanking    oRanking  `json:"default_ranking"` // DefaultRanking(["1080p","720p"])
	DefaultRankingNil oRanking  `json:"default_ranking_nil"`
	WithMediaEmpty    oRanking  `json:"with_media_empty"` // WithMedia(Ranking{})
	DefaultMediaPrefs oPrefs    `json:"default_media_prefs"`
	Policies          []string  `json:"policies"`
	Presets           []string  `json:"presets"`
	Languages         []string  `json:"languages"`
	Fields            []string  `json:"fields"`
	SettingRanking    string    `json:"setting_ranking"`
	SettingPreset     string    `json:"setting_preset"`
	MinSeeders        int       `json:"config_min_seeders"`
	DefaultPrefsRes   []string  `json:"config_default_resolution"`
	TestPrefs         oPrefsCfg `json:"test_prefs"`
}

// ---- writer ----

func writeSections(t *testing.T, out string, names []string, vals []any) {
	var b []byte
	b = append(b, '{')
	for i, name := range names {
		if i > 0 {
			b = append(b, ",\n"...)
		}
		b = append(b, fmt.Sprintf("%q: ", name)...)
		v := reflect.ValueOf(vals[i])
		if v.Kind() == reflect.Slice {
			b = append(b, "[\n"...)
			for k := 0; k < v.Len(); k++ {
				j, err := json.Marshal(v.Index(k).Interface())
				if err != nil {
					t.Fatalf("%s row %d: %v", name, k, err)
				}
				b = append(b, j...)
				if k < v.Len()-1 {
					b = append(b, ',')
				}
				b = append(b, '\n')
			}
			b = append(b, ']')
		} else {
			j, err := json.Marshal(vals[i])
			if err != nil {
				t.Fatalf("%s: %v", name, err)
			}
			b = append(b, j...)
		}
		t.Logf("%s: %d", name, func() int {
			if v.Kind() == reflect.Slice {
				return v.Len()
			}
			return 1
		}())
	}
	b = append(b, "}\n"...)
	if err := os.WriteFile(out, b, 0o644); err != nil {
		t.Fatal(err)
	}
}

func TestWriteRulesOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	r := rand.New(rand.NewPCG(2026, 1216))
	sets := corpusSets(t, r)
	var names []string
	var vals []any
	section := func(n string, v any) { names = append(names, n); vals = append(vals, v) }

	// defaults
	section("defaults", defaultsObj{
		DefaultRules: toRules(DefaultRules()), DefaultRanking: toRanking(DefaultRanking(testPrefs.Resolution)),
		DefaultRankingNil: toRanking(DefaultRanking(nil)), WithMediaEmpty: toRanking(WithMedia(Ranking{})),
		DefaultMediaPrefs: toPrefs(DefaultMediaPrefs()),
		Policies: func() (s []string) {
			for _, p := range Policies() {
				s = append(s, string(p))
			}
			return
		}(),
		Presets: func() (s []string) {
			for _, p := range Presets() {
				s = append(s, string(p))
			}
			return
		}(),
		Languages: func() (s []string) {
			for _, l := range Languages() {
				s = append(s, string(l))
			}
			return
		}(),
		Fields: Fields(), SettingRanking: SettingRanking, SettingPreset: SettingPreset, MinSeeders: config.MinSeeders,
		DefaultPrefsRes: config.Defaults().Preferences.Resolution, TestPrefs: toCfg(testPrefs),
	})

	// fields
	var frows []fieldRow
	fops := FieldOps()
	for _, f := range Fields() {
		frows = append(frows, fieldRow{f, fields[f].kind.String(), fields[f].size, fops[f]})
	}
	section("fields", frows)

	// helpers
	var prRows []strIntRow
	for _, in := range []string{"1080p", "720", "4K", "4k", "UHD", "uhd", "480i", "p", "", " 720p ", "720P", "1080I", "0p", "-720p",
		"+720", "720pp", "720ip", "1080px", "big", "2160p", "0x2D0", "1_080", "07", "99999999999999999999", "４K"} {
		n, err := ParseResolution(in)
		prRows = append(prRows, strIntRow{in, n, errStr(err)})
	}
	section("parse_resolution", prRows)
	var frRows []intStrRow
	for _, h := range []int{0, 1, 480, 720, 1080, 2160, -1} {
		frRows = append(frRows, intStrRow{h, formatResolution(h)})
	}
	section("format_resolution", frRows)
	var psRows []parseSizeRow
	for _, in := range []string{"734003200", "700MiB", "1.5 GB", "1.5", "1.5GB", "1.5 gb", "2 KiB", "1e3MB", "-1MiB", "MiB", "1.5 G",
		"10 b", "10B", "1 TiB", "1 tb", "1 Kib", " 3 GiB ", "", "0", "16GiB", "50MiB", "4GiB", "1GiB", "1 parsec", "1.5 GiB",
		"1.4GB", "100MiB", "3 GiB", "inf", "NaN", "0x10", "1_000", ".5 MiB", "5. MiB", "1 MiB ", "1 M iB", "Inf GiB", "12 µB", "1 ＭiB"} {
		n, err := parseSize(in)
		psRows = append(psRows, parseSizeRow{in, n, errStr(err)})
	}
	section("parse_size", psRows)
	var fsRows []formatSizeRow
	for _, n := range []float64{0, 0.4, 0.5, 1, 1.5, 999, 1023, 1023.5, 1024, 1025, 1536, 1048575, 1048576, 10 * mib, 50 * mib,
		52428799, 1.4 * 1024 * mib, 1400 * mib, 4000 * mib, 1 << 30, 1.5 * (1 << 30), 16 << 30, 1 << 40, 5 << 40, 1 << 50,
		1024 * 1023.95, 1024 * 1024 * 1023.96, 0.05 * 1024 * 1024, 0.25 * 1024, 0.75 * 1024 * 1024, 2.25 * 1024 * 1024, 2.35 * 1024 * 1024, -5} {
		fsRows = append(fsRows, formatSizeRow{n, formatSize(n)})
	}
	section("format_size", fsRows)
	var ordRows []intStrRow
	for n := 0; n <= 125; n++ {
		ordRows = append(ordRows, intStrRow{n, ordinal(n)})
	}
	for _, n := range []int{211, 212, 213, 1000, 1001, 1011, 1012, 1013, 1021, 1111} {
		ordRows = append(ordRows, intStrRow{n, ordinal(n)})
	}
	section("ordinal", ordRows)

	// probes and conditions
	ps := probes(sets)
	section("probes", toCands(ps))
	values := map[string][]string{
		"release.title": {"show - 05", "[SubsPlease]"}, "release.source": {"nyaa", ""}, "release.category": {"1_2", "1_"},
		"episode.title": {"Show", "frieren"}, "episode.group": {"erai-raws", "SUBSPLEASE"}, "episode.video": {"hevc", "10bit"},
		"episode.audio": {"dub", ""}, "episode.subs": {"multi", "hard"}, "episode.codec": {"hevc", "avc"},
		"episode.source": {"web", "cinema"}, "episode.type": {"tv", "OVA"}, "episode.extension": {"MKV", "mp4"},
		"match.method": {"exact", "fuzzy"}, "series.title": {"show", ""}, "series.format": {"tv", "movie"},
		"series.airing_status": {"releasing", "FINISHED"}, "series.list_status": {"current", "planning"},
		"local.group":  {"subsplease", ""},
		"release.size": {"1.5 GiB", "700MiB"}, "release.size_per_episode": {"0", "50MiB", "16GiB"},
		"release.seeders": {"0", "1"}, "release.leechers": {"0", "5"}, "release.downloads": {"0", "100"},
		"episode.resolution": {"1080", "720"}, "episode.version": {"1", "2"}, "episode.number": {"5", "12.5"},
		"episode.last": {"5", "12"}, "episode.count": {"1", "12"}, "episode.bit_depth": {"10", "0"},
		"match.confidence": {"0.8", "0.97"}, "series.id": {"1", "0"}, "series.episodes": {"12", "0"},
		"series.progress": {"4", "0"}, "local.resolution": {"1080", "0"}, "local.version": {"1", "0"},
	}
	regexes := map[string][]string{
		"release.title": {`^\[Erai`, `(?i)\b(1080p|720p)\b`}, "release.source": {"^ny", "^$"},
		"episode.title": {"(?i)^show$", `[^\x00-\x7F]`}, "episode.group": {`^\[?Erai`, "(?i)please$"},
		"episode.video": {"(?i)x26[45]", "HEVC"},
	}
	var condRows []condRow
	evalCond := func(c store.RuleCondition) {
		row := condRow{Condition: oCond(c)}
		cc, err := compileCondition(c)
		if err != nil {
			row.Error = err.Error()
		} else {
			for i := range ps {
				row.Results = append(row.Results, condResult{cc.eval(&ps[i]), cc.describe(&ps[i])})
			}
		}
		condRows = append(condRows, row)
	}
	for _, f := range Fields() {
		for _, op := range fops[f] {
			vs := values[f]
			switch fields[f].kind {
			case kindBool:
				vs = []string{"true", "false"}
			case kindString:
				if op == string(OpRegex) {
					vs = regexes[f]
					if vs == nil {
						vs = []string{"(?i)a", "^$"}
					}
				}
			}
			for _, v := range vs {
				evalCond(store.RuleCondition{Field: f, Op: op, Value: v})
			}
		}
		// An operator of another kind and an unknown operator.
		evalCond(store.RuleCondition{Field: f, Op: "contains", Value: "1"})
		evalCond(store.RuleCondition{Field: f, Op: "gt", Value: "1"})
		evalCond(store.RuleCondition{Field: f, Op: "EQ", Value: "1"})
	}
	edges := []store.RuleCondition{
		cond("release.colour", OpEq, "x"), cond("", OpEq, "x"), cond("Release.Title", OpEq, "x"),
	}
	for _, v := range []string{"inf", "-inf", "+Inf", "Infinity", "NaN", "1e400", "1e-400", "0x10", "0x1p4", "1_0", " 5 ", "+5", ".5", "5.",
		"", "five", "1e3", "-0", "5 ", "\t5", "٥"} {
		edges = append(edges, cond("release.seeders", OpLt, v), cond("release.seeders", OpNe, v))
	}
	for _, v := range []string{"1.5", "1.5GB", "1.5 gb", "2 KiB", "1e3MB", "-1MiB", "MiB", "1.5 G", "10 b", "1 TiB", "1 tb", "1 Kib",
		" 3 GiB ", "", "0", "Inf GiB", "NaN", "1_000"} {
		edges = append(edges, cond("release.size", OpLt, v), cond("release.size_per_episode", OpGe, v))
	}
	for _, v := range []string{"1", "t", "T", "TRUE", "True", "tRuE", "yes", "0", "f", "F", "FALSE", "False", " true ", "", "maybe"} {
		edges = append(edges, cond("release.remake", OpEq, v), cond("local.available", OpNe, v))
	}
	for _, v := range []string{"(", "a{2,1}", `\p{Foo}`, "(?P<n>a)", "(?<n>a)", `\Z`, "a++", "[z-a]", `(?i)ŞHŌW`, `\bshow\b`, `(?s).`, "", "x{1001}", `\d+`, `\w+`} {
		edges = append(edges, cond("release.title", OpRegex, v))
	}
	for _, v := range []string{"ÜNÏCÖDÉ", "ünïcödé shōw", "İ", "\"quoted\"", "\t", "–"} {
		edges = append(edges, cond("release.title", OpContains, v), cond("episode.title", OpEq, v), cond("release.title", OpBegins, v))
	}
	// TestOperators, TestNumericOperatorsUnknown, TestMediaConditions
	edges = append(edges,
		cond("episode.group", OpEq, "ERAI-RAWS"), cond("episode.group", OpNe, "erai-raws"), cond("episode.group", OpBegins, "erai"),
		cond("episode.group", OpEnds, "RAWS"), cond("release.title", OpContains, "show - 05"), cond("release.title", OpNotContains, "batch"),
		cond("release.title", OpRegex, `^\[Erai`), cond("release.title", OpRegex, `^\[erai`), cond("episode.resolution", OpGe, "1080"),
		cond("episode.resolution", OpGt, "1080"), cond("episode.resolution", OpLe, "720"), cond("release.size", OpLt, "1.5 GiB"),
		cond("release.size", OpGt, "1.4GB"), cond("release.trusted", OpNe, "true"), cond("local.available", OpEq, "true"),
		cond("local.resolution", OpLt, "1080"), cond("local.group", OpEq, "subsplease"), cond("series.list_status", OpEq, "current"),
		cond("series.progress", OpEq, "4"), cond("series.id", OpEq, "1"), cond("episode.number", OpEq, "5"),
		cond("episode.count", OpEq, "1"), cond("match.confidence", OpGe, "0.8"), cond("match.method", OpEq, "exact"),
		cond("episode.extension", OpEq, "MKV"), cond("episode.type", OpEq, "tv"),
		cond("release.seeders", OpNe, "0"), cond("release.seeders", OpEq, "0"), cond("release.seeders", OpGt, "0"),
		cond("release.seeders", OpLt, "5"), cond("release.seeders", OpGe, "0"), cond("release.seeders", OpLe, "0"),
		cond("episode.audio", OpEq, "dub"), cond("episode.codec", OpEq, "hevc"), cond("episode.subs", OpEq, "multi"),
		cond("episode.bit_depth", OpEq, "10"),
	)
	for _, c := range edges {
		evalCond(c)
	}
	section("conditions", condRows)

	// rule matching
	var rmRows []ruleMatchRow
	ruleProbe := func(sr store.Rule) {
		rl, err := Compile(sr)
		if err != nil {
			t.Fatalf("rule %q: %v", sr.Name, err)
		}
		row := ruleMatchRow{Rule: toRule(sr)}
		for i := range ps {
			ok, why := rl.matches(&ps[i])
			row.Results = append(row.Results, ruleResult{rl.inScope(&ps[i]), ok, nonNil(why)})
		}
		rmRows = append(rmRows, row)
	}
	for _, dr := range DefaultRules() {
		ruleProbe(dr)
	}
	anyRule := store.Rule{Name: "any", Action: "discard", Match: "any", Conditions: []store.RuleCondition{
		cond("release.remake", OpEq, "true"), cond("episode.group", OpEq, "Erai-raws")}}
	ruleProbe(anyRule)
	anyRule.Match = "all"
	ruleProbe(anyRule)
	anyRule.Match = ""
	ruleProbe(anyRule)
	ruleProbe(store.Rule{Name: "scoped", Action: "prefer", Scope: []int64{3, 1}, Match: "any", Conditions: []store.RuleCondition{
		cond("episode.resolution", OpGe, "1080"), cond("release.trusted", OpEq, "true"), cond("episode.video", OpContains, "hevc")}})
	ruleProbe(store.Rule{Name: "scoped other", Action: "select", Scope: []int64{2}, Conditions: []store.RuleCondition{
		cond("episode.group", OpNe, "")}})
	ruleProbe(store.Rule{Name: "three all", Action: "discard", Conditions: []store.RuleCondition{
		cond("release.seeders", OpGe, "0"), cond("release.size", OpGt, "0"), cond("episode.version", OpGe, "1")}})
	ruleProbe(store.Rule{Name: "none of any", Action: "discard", Match: "any", Conditions: []store.RuleCondition{
		cond("release.title", OpEq, "nothing"), cond("release.seeders", OpGt, "100000")}})
	for i, sr := range genRules(rand.New(rand.NewPCG(5, 5))) {
		sr.Name = fmt.Sprintf("gen-%d", i)
		ruleProbe(sr)
	}
	section("rule_match", rmRows)

	// compile
	var cRows []compileRow
	compileOne := func(sr store.Rule) {
		row := compileRow{Rule: toRule(sr)}
		rl, err := Compile(sr)
		if err != nil {
			row.Error = err.Error()
			if verr := Validate(sr); verr == nil || verr.Error() != err.Error() {
				t.Fatalf("Validate differs from Compile for %+v", sr)
			}
		} else {
			row.Compiled = &compiled{string(rl.Match), nonNil(rl.Scope)}
		}
		cRows = append(cRows, row)
	}
	good := []store.RuleCondition{cond("release.remake", OpEq, "true")}
	invalid := []store.Rule{
		{Action: "discard", Conditions: good},
		{Name: "x", Action: "keep", Conditions: good},
		{Name: "x", Action: "discard", Match: "some", Conditions: good},
		{Name: "x", Action: "discard"},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.colour", OpEq, "x")}},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.seeders", OpContains, "1")}},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.remake", OpGt, "1")}},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.title", OpRegex, "(")}},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.seeders", OpLt, "few")}},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.size", OpLt, "1 parsec")}},
		{Name: "x", Action: "discard", Conditions: []store.RuleCondition{cond("release.remake", OpEq, "maybe")}},
	}
	for _, sr := range invalid {
		compileOne(sr)
	}
	for _, sr := range []store.Rule{
		{ID: 4, Name: "  ", Action: "discard", Conditions: good},
		{ID: 5, Name: "\t", Action: "discard"},
		{Name: "Upper", Action: "Discard", Conditions: good},
		{Name: "Upper match", Action: "select", Match: "ANY", Conditions: good},
		{Name: "", Action: "keep", Match: "some"},
		{Name: "no action", Conditions: good},
		{Name: "default match", Action: "prefer", Conditions: good, Scope: []int64{9, 3, 3, 1}},
		{Name: "third bad", Action: "discard", Match: "any", Conditions: []store.RuleCondition{good[0], cond("episode.group", OpEq, "x"),
			cond("episode.resolution", OpRegex, "1080"), cond("release.colour", OpEq, "x")}},
		{Name: "empty cond", Action: "discard", Conditions: []store.RuleCondition{{}}},
		{Name: "empty conds", Action: "discard", Conditions: []store.RuleCondition{}},
		{Name: "quote \"me\"", Action: "nope", Conditions: good},
		{Name: "ünï", Action: "discard", Conditions: []store.RuleCondition{cond("release.seeders", OpLt, "zwei")}},
	} {
		compileOne(sr)
	}
	for _, f := range Fields() {
		for _, op := range fops[f] {
			v := "1"
			switch fields[f].kind {
			case kindBool:
				v = "true"
			case kindString:
				v = "x"
			}
			compileOne(store.Rule{ID: 1, Name: f + " " + op, Enabled: true, Priority: 3, Action: "discard", Match: "all",
				Conditions: []store.RuleCondition{{Field: f, Op: op, Value: v}}})
		}
	}
	section("compile", cRows)

	// New errors
	var nRows []newRow
	for _, sr := range invalid {
		rs := append(DefaultRules(), sr)
		_, err := New(rs, nil, DefaultRanking(nil))
		nRows = append(nRows, newRow{toRules(rs), []oGroup{}, toRanking(DefaultRanking(nil)), errStr(err)})
	}
	badRk := []Ranking{
		{Criteria: []Criterion{"age"}},
		{Criteria: []Criterion{CritGroup, CritGroup}},
		{Resolutions: []string{"big"}},
		{Criteria: []Criterion{CritGroup, "age", CritGroup}, Resolutions: []string{"big"}},
		{Criteria: []Criterion{CritGroup}, Resolutions: []string{"720p", "4K", "p"}},
		{Media: &MediaConfig{Global: MediaPrefs{Dub: "hate"}}},
		{Media: &MediaConfig{Series: map[int64]MediaPrefs{3: {BitDepths: []int{12}}}}},
		{Criteria: []Criterion{"Group"}},
		{Criteria: []Criterion{""}},
	}
	for _, rk := range badRk {
		_, err := New(nil, nil, rk)
		nRows = append(nRows, newRow{[]oRule{}, []oGroup{}, toRanking(rk), errStr(err)})
	}
	// A bad rule and a bad ranking: the ranking is checked first.
	_, err := New(invalid[:1], nil, badRk[0])
	nRows = append(nRows, newRow{toRules(invalid[:1]), []oGroup{}, toRanking(badRk[0]), errStr(err)})
	section("new", nRows)

	// Ranking.Validate
	var rvRows []rankingRow
	for _, rk := range append(badRk,
		Ranking{}, DefaultRanking(testPrefs.Resolution), DefaultRanking([]string{"4k", "uhd", "1080i", " 720p ", "720P", "480"}),
		Ranking{Resolutions: []string{"0p"}}, Ranking{Resolutions: []string{"-720p"}}, Ranking{Resolutions: []string{""}},
		Ranking{Media: &MediaConfig{Global: MediaPrefs{Cinema: PolicyAvoid}}},
		Ranking{Media: &MediaConfig{Global: MediaPrefs{Cinema: PolicyPrefer}}},
		Ranking{Media: &MediaConfig{Global: MediaPrefs{Codecs: []string{"divx"}}}},
		Ranking{Media: &MediaConfig{Global: MediaPrefs{Sources: []string{"vhs"}}}},
		Ranking{Media: &MediaConfig{Global: MediaPrefs{Sources: []string{"BD", "Web"}, Codecs: []string{"x264", "H.265", " AV1 "}}}},
		Ranking{Media: &MediaConfig{Global: MediaPrefs{BitDepths: []int{8, 10, 0}}}},
		Ranking{Criteria: []Criterion{CritGroup}, Media: &MediaConfig{Series: map[int64]MediaPrefs{0: {Hardsub: "never"}}}},
	) {
		rvRows = append(rvRows, rankingRow{toRanking(rk), errStr(rk.Validate())})
	}
	section("ranking_validate", rvRows)

	// media
	prefsList := []MediaPrefs{
		{}, DefaultMediaPrefs(),
		{Sub: PolicyAllow, Dual: PolicyPrefer, Dub: PolicyAvoid},
		{Sub: PolicyAvoid, Dual: PolicyAllow, Dub: PolicyPrefer},
		{Dub: PolicyReject, Hardsub: PolicyReject},
		{Sub: PolicyReject, Dual: PolicyReject},
		{Hardsub: PolicyPrefer, Cinema: PolicyAllow},
		{Codecs: []string{"hevc", "avc"}, BitDepths: []int{10, 8}, Sources: []string{"bd", "web"}},
		{Codecs: []string{"x265"}, BitDepths: []int{8}, Sources: []string{"WEB"}},
		{Codecs: []string{}, BitDepths: []int{}, Sources: []string{}},
		{Cinema: PolicyReject, Hardsub: PolicyAvoid, Codecs: []string{"av1"}},
	}
	var clRows []classifyRow
	for _, p := range prefsList {
		eff := DefaultMediaPrefs().Merge(p)
		for i := range ps {
			mc := eff.classify(&ps[i].Info)
			clRows = append(clRows, classifyRow{toPrefs(eff), i, oClass{mc.audio, mc.subs, mc.codec, mc.depth, mc.source,
				mc.audioWhy, mc.subsWhy, mc.codecWhy, mc.depthWhy, mc.sourceWhy, mc.reject}})
		}
	}
	section("classify", clRows)
	var mRows []mergeRow
	for _, a := range prefsList {
		for _, b := range prefsList {
			mRows = append(mRows, mergeRow{toPrefs(a), toPrefs(b), toPrefs(a.Merge(b)), b.IsZero()})
		}
	}
	section("media_merge", mRows)
	var pvRows []prefsValidateRow
	for _, p := range append(prefsList,
		MediaPrefs{Dub: "hate"}, MediaPrefs{Sub: "Prefer"}, MediaPrefs{Hardsub: "x"}, MediaPrefs{Dual: " allow"},
		MediaPrefs{Cinema: PolicyAvoid}, MediaPrefs{Cinema: PolicyPrefer}, MediaPrefs{Cinema: "x"},
		MediaPrefs{Codecs: []string{"divx"}}, MediaPrefs{Codecs: []string{"hevc", ""}}, MediaPrefs{BitDepths: []int{12}},
		MediaPrefs{BitDepths: []int{10, 0}}, MediaPrefs{Sources: []string{"vhs"}}, MediaPrefs{Sources: []string{"cinema"}},
		MediaPrefs{Sources: []string{" bd"}}, MediaPrefs{Cinema: PolicyAvoid, Codecs: []string{"divx"}},
		MediaPrefs{Codecs: []string{"divx"}, BitDepths: []int{12}, Sources: []string{"vhs"}},
	) {
		pvRows = append(pvRows, prefsValidateRow{toPrefs(p), errStr(p.Validate())})
	}
	section("media_prefs_validate", pvRows)
	configs := []MediaConfig{
		{}, {Global: DefaultMediaPrefs()},
		{Global: MediaPrefs{Dub: "hate"}},
		{Global: MediaPrefs{Codecs: []string{"divx"}}},
		{Series: map[int64]MediaPrefs{3: {BitDepths: []int{12}}}},
		{Global: MediaPrefs{Sources: []string{"vhs"}}},
		{Global: MediaPrefs{Dub: PolicyReject}, Series: map[int64]MediaPrefs{1: {Dub: PolicyPrefer}, 2: {Codecs: []string{}}, 0: {Sub: PolicyAvoid}}},
		{Global: MediaPrefs{Codecs: []string{"hevc"}, Hardsub: PolicyAvoid}, Series: map[int64]MediaPrefs{7: {Codecs: []string{"avc"}, Cinema: PolicyAllow}}},
		{Global: MediaPrefs{Cinema: PolicyAvoid}, Series: map[int64]MediaPrefs{1: {}}},
	}
	var mvRows []mediaValidateRow
	var forRows []mediaForRow
	for _, m := range configs {
		mvRows = append(mvRows, mediaValidateRow{*toMedia(&m), errStr(m.Validate())})
		for _, id := range []int64{0, 1, 2, 3, 7, 99} {
			forRows = append(forRows, mediaForRow{*toMedia(&m), id, toPrefs(m.For(id))})
		}
	}
	section("media_config_validate", mvRows)
	section("media_for", forRows)

	// presets and languages
	otherPrefs := config.Preferences{Groups: testPrefs.Groups, Resolution: []string{"720p", "480p", "1080p"}}
	var pRows []presetRow
	for _, p := range []Preset{PresetBest, Preset1080, PresetSmall, PresetCustom, "", "bogus", "Best"} {
		for _, pf := range []config.Preferences{testPrefs, otherPrefs, {}} {
			pRows = append(pRows, presetRow{string(p), toCfg(pf), p.Valid(), p.Title(), p.Summary(), nonNil(p.Resolutions(pf)), p.MaxEpisodeSize()})
		}
	}
	section("presets", pRows)
	type setup struct {
		name  string
		rs    []store.Rule
		rk    Ranking
		prefs config.Preferences
	}
	seededIDs := func() []store.Rule {
		rs := DefaultRules()
		for i := range rs {
			rs[i].ID = int64(i + 1)
		}
		return rs
	}
	var setups []setup
	add := func(name string, prefs config.Preferences, f func(rs []store.Rule, rk *Ranking) []store.Rule) {
		rs, rk := seededIDs(), DefaultRanking(prefs.Resolution)
		if f != nil {
			rs = f(rs, &rk)
		}
		setups = append(setups, setup{name, rs, rk, prefs})
	}
	add("seeded", testPrefs, nil)
	add("seeded other prefs", otherPrefs, nil)
	add("seeded no media", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule { rk.Media = nil; return rs })
	for _, p := range Presets() {
		add("applied "+string(p), testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule {
			out, nrk, _ := ApplyPreset(p, PresetBest, rs, *rk, testPrefs)
			*rk = nrk
			return out
		})
	}
	add("extra rule", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule {
		return append(rs, store.Rule{Name: "no cam", Enabled: true, Action: "discard", Match: "all",
			Conditions: []store.RuleCondition{{Field: "release.title", Op: "contains", Value: "cam"}}})
	})
	add("rule disabled", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule { rs[0].Enabled = false; return rs })
	add("rule removed", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule { return rs[1:] })
	add("rule edited", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule {
		rs[1].Conditions = []store.RuleCondition{{Field: "release.title", Op: "contains", Value: "x"}}
		return rs
	})
	add("criteria reordered", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule {
		rk.Criteria = slices.Clone(rk.Criteria)
		slices.Reverse(rk.Criteria)
		return rs
	})
	add("other resolutions", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule { rk.Resolutions = []string{"2160p"}; return rs })
	add("codec preference", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule { rk.Media.Global.Codecs = []string{"hevc"}; return rs })
	add("empty codec list", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule { rk.Media.Global.Codecs = []string{}; return rs })
	add("series override", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule {
		rk.Media.Series = map[int64]MediaPrefs{7: {Dub: PolicyPrefer}}
		return rs
	})
	add("scoped rule", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule { rs[0].Scope = []int64{3}; return rs })
	add("seeder floor and language", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule {
		for i := range rs {
			if rs[i].Name == ruleMinSeeders {
				rs[i].Conditions = []store.RuleCondition{{Field: "release.seeders", Op: "lt", Value: "5"}}
			}
		}
		rk.Media.Global.Dub = PolicyPrefer
		return rs
	})
	add("seeder floor op changed", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule {
		for i := range rs {
			if rs[i].Name == ruleMinSeeders {
				rs[i].Conditions = []store.RuleCondition{{Field: "release.seeders", Op: "le", Value: "1"}}
			}
		}
		return rs
	})
	add("rules reordered", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule { slices.Reverse(rs); return rs })
	add("duplicate rule", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule { rs[1] = rs[0]; return rs })
	add("limit 4GiB with best resolutions", testPrefs, func(rs []store.Rule, _ *Ranking) []store.Rule {
		for i := range rs {
			if rs[i].Name == ruleTooLarge {
				rs[i].Conditions = []store.RuleCondition{{Field: "release.size_per_episode", Op: "gt", Value: "4GiB"}}
			}
		}
		return rs
	})
	add("custom rebuilt source", testPrefs, func(rs []store.Rule, rk *Ranking) []store.Rule {
		rs = append(rs, store.Rule{ID: 99, Name: "mine", Enabled: true, Action: "discard", Match: "all",
			Conditions: []store.RuleCondition{{Field: "release.title", Op: "contains", Value: "x"}}})
		rk.Criteria = slices.Clone(rk.Criteria)
		slices.Reverse(rk.Criteria)
		rk.Media.Global = MediaPrefs{Dub: PolicyPrefer, Hardsub: PolicyReject, Codecs: []string{"hevc"}}
		rk.Media.Series = map[int64]MediaPrefs{7: {Dub: PolicyReject}}
		return rs
	})
	// TestChosenPresetBreaksTies: best with the small preset's resolutions.
	add("best looks like small", otherPrefs, nil)
	allPresets := []Preset{PresetBest, Preset1080, PresetSmall, PresetCustom, ""}
	var matchRows, detectRows []setupRow
	var applyRows []applyRow
	var defRows []setupDef
	for _, s := range setups {
		defRows = append(defRows, setupDef{s.name, toRules(s.rs), toRanking(s.rk), toCfg(s.prefs)})
		for _, p := range allPresets {
			matchRows = append(matchRows, setupRow{string(p), s.name, p.Matches(s.rs, s.rk, s.prefs)})
			detectRows = append(detectRows, setupRow{string(p), s.name, string(DetectPreset(p, s.rs, s.rk, s.prefs))})
		}
		detected := DetectPreset("", s.rs, s.rk, s.prefs)
		currents := []Preset{detected}
		if detected != PresetCustom {
			currents = append(currents, PresetCustom)
		}
		for _, cur := range currents {
			for _, p := range Presets() {
				// Inputs are cloned: ApplyPreset must not change them (and the row records them as given).
				rs := slices.Clone(s.rs)
				o, nrk, rebuilt := ApplyPreset(p, cur, rs, s.rk, s.prefs)
				applyRows = append(applyRows, applyRow{string(p), string(cur), s.name, toRules(o), toRanking(nrk), rebuilt})
			}
		}
	}
	section("setups", defRows)
	section("preset_matches", matchRows)
	section("detect_preset", detectRows)
	section("apply_preset", applyRows)
	var lRows []langRow
	for _, l := range []Language{LangSubs, LangDual, LangDub, LangCustom, "", "Dub"} {
		s, d, u := l.Prefs()
		lRows = append(lRows, langRow{string(l), l.Title(), l.Summary(), []string{string(s), string(d), string(u)}})
	}
	section("languages", lRows)
	var dlRows []detectLangRow
	for _, m := range configs {
		dlRows = append(dlRows, detectLangRow{toMedia(&m), string(DetectLanguage(&m))})
	}
	for _, p := range prefsList {
		m := &MediaConfig{Global: p}
		dlRows = append(dlRows, detectLangRow{toMedia(m), string(DetectLanguage(m))})
	}
	dlRows = append(dlRows, detectLangRow{nil, string(DetectLanguage(nil))})
	section("detect_language", dlRows)
	var alRows []applyLangRow
	for _, rk := range []Ranking{DefaultRanking(testPrefs.Resolution), {}, {Media: &MediaConfig{Global: MediaPrefs{Sub: PolicyReject, Hardsub: PolicyAvoid,
		Codecs: []string{"hevc"}}, Series: map[int64]MediaPrefs{4: {Dub: PolicyPrefer}}}}} {
		for _, l := range []Language{LangSubs, LangDual, LangDub, LangCustom, ""} {
			alRows = append(alRows, applyLangRow{toRanking(rk), string(l), toRanking(ApplyLanguage(rk, l))})
		}
	}
	section("apply_language", alRows)

	// engines and Evaluate
	tSpecs, tCases := testCases(t)
	cSpecs := corpusEngines(t, sets)
	pSpecs, pCases := propertyCases(t)
	// TestGroupsAndGroupRank
	gSpec := engSpec{name: "test-groups", groups: []store.GroupPriority{
		{Group: "SubsPlease", Rank: 1}, {Group: "Erai-raws", Rank: 2},
		{Group: "Judas", Rank: 1, SeriesID: 5}, {Group: "erai-raws", Rank: 2, SeriesID: 5}}, rk: DefaultRanking(nil)}
	specs := append(append(append(tSpecs, gSpec), cSpecs...), pSpecs...)
	engines := map[string]*Engine{}
	var eRows []oEngine
	for _, s := range specs {
		if engines[s.name] != nil {
			t.Fatalf("duplicate engine %s", s.name)
		}
		engines[s.name] = s.build(t)
		eRows = append(eRows, s.json())
	}
	section("engines", eRows)
	var sRows []setRow
	var evRows []evalRow
	evaluate := func(engine string, set candSet) {
		res := engines[engine].Evaluate(set.cands)
		evRows = append(evRows, evalRow{engine, set.name, toResults(res)})
	}
	seenSet := map[string]bool{}
	addSet := func(s candSet) {
		if !seenSet[s.name] {
			seenSet[s.name] = true
			sRows = append(sRows, setRow{s.name, toCands(s.cands)})
		}
	}
	for _, c := range tCases {
		addSet(c.set)
		evaluate(c.engine, c.set)
	}
	for _, s := range sets {
		addSet(s)
	}
	for _, spec := range cSpecs {
		for _, s := range sets {
			evaluate(spec.name, s)
		}
	}
	for _, c := range pCases {
		addSet(c.set)
		evaluate(c.engine, c.set)
	}
	section("sets", sRows)
	section("evaluate", evRows)

	// engine queries
	queryEngines := []string{"test-groups", "test-default", "test-series-override", "test-lock", "test-unlocked", "test-custom-ranking"}
	for _, s := range cSpecs {
		queryEngines = append(queryEngines, s.name)
	}
	rankEngines := []string{"test-groups", "test-default", "test-series-override", "default", "default-nogroups", "groups-per-series"}
	var cIDs []int64
	for _, s := range sets[:12] {
		cIDs = append(cIDs, s.cands[0].Match.SeriesID)
	}
	qIDs := append([]int64{0, 1, 2, 5, 6, -1}, cIDs[:9]...)
	qGroups := []string{"SubsPlease", "subsplease", " SubsPlease ", "Erai-raws", "ERAI-RAWS", "Judas", "judas", "EMBER", "ToonsHub",
		"AnoZu", "ASW", "Other", "", "  "}
	var gRows []groupsRow
	var grRows []groupRankRow
	var rrRows []resRankRow
	var lkRows []lockRow
	for _, name := range queryEngines {
		e := engines[name]
		for _, id := range qIDs {
			gRows = append(gRows, groupsRow{name, id, nonNil(e.Groups(id))})
			if !slices.Contains(rankEngines, name) {
				continue
			}
			for _, g := range qGroups {
				rk, listed := e.GroupRank(id, g)
				grRows = append(grRows, groupRankRow{name, id, g, rk, listed})
			}
		}
		for _, h := range []int{0, 480, 720, 1080, 2160, 1440} {
			rrRows = append(rrRows, resRankRow{name, h, e.ResolutionRank(h), e.Resolutions()})
		}
		if name == "locks-blocked" || name == "test-lock" || name == "test-unlocked" {
			for _, id := range qIDs {
				for _, g := range qGroups {
					lg, ok := e.LockedGroup(id)
					ol, off := e.OffLock(id, g)
					lkRows = append(lkRows, lockRow{name, id, g, lg, ok, ol, off})
				}
			}
		}
	}
	section("groups", gRows)
	section("group_rank", grRows)
	section("resolution_rank", rrRows)
	section("locks", lkRows)

	// CompareQuality
	cqNames := []string{
		"[SubsPlease] Show - 03 (720p) [AAAAAAAA].mkv", "[SubsPlease] Show - 03 (1080p) [BBBBBBBB].mkv",
		"[SubsPlease] Show - 03v2 (1080p) [CCCCCCCC].mkv", "[Erai-raws] Show - 03 [720p].mkv", "[Erai-raws] Show - 03 [1080p].mkv",
		"[Erai-raws] Show - 03v2 [1080p].mkv", "[SubsPlease] Show - 03 (1080p) [English Dub].mkv", "[Erai-raws] Show - 03 [480p].mkv",
		"03.mkv", "[Judas] Show - 03 (1080p) [HEVC x265 10bit][Dual Audio].mkv", "[EMBER] Show - 03 [1080p] [BD] [AV1] [HardSub].mkv",
		"[Other] Show - 03 [2160p] [WEB-DL] [x264 8bit] [Multi Audio].mkv",
	}
	cqEngines := []string{"default", "media-formats", "media-strict", "groups-per-series", "ranking-reversed", "lang-dub", "ranking-custom", "ranking-empty"}
	var cqRows []cqRow
	for _, en := range cqEngines {
		e := engines[en]
		sids := []int64{7}
		if en == "groups-per-series" || en == "media-strict" {
			sids = append(sids, cIDs[0], cIDs[1])
		}
		for _, sid := range sids {
			for _, an := range cqNames {
				for _, bn := range cqNames {
					if an == bn {
						continue
					}
					a, b := release.Parse(an), release.Parse(bn)
					d, why := e.CompareQuality(sid, &a, &b)
					cqRows = append(cqRows, cqRow{en, sid, an, bn, d, why})
				}
			}
		}
	}
	var inRows []infoRow
	for _, n := range cqNames {
		inRows = append(inRows, infoRow{n, toInfo(release.Parse(n))})
	}
	section("infos", inRows)
	section("compare_quality", cqRows)

	writeSections(t, out, names, vals)
}
