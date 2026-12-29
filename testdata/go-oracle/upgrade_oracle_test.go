// SPDX-License-Identifier: GPL-3.0-or-later

package upgrade

// Writes the Go oracle for mimamori-desktop's upgrade port: Quality, parseResolution,
// CutoffMet, Eligible and Decide, with a rules.Engine as the Ranker, on the cases of the
// package's own tests and on every pair of a fixed list of release names under several
// settings and engines. Run:
// ORACLE_OUT=/path/upgrade.json go test ./internal/upgrade -run TestWriteUpgradeOracle -count=1

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/release"
	"github.com/Pnakoryn/mimamori/internal/rules"
	"github.com/Pnakoryn/mimamori/internal/store"
)

type uInfo struct {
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

func uNonNil[T any](s []T) []T {
	if s == nil {
		return []T{}
	}
	return s
}

func toUInfo(in release.Info) uInfo {
	var e *[2]float64
	if in.Episodes != nil {
		e = &[2]float64{in.Episodes.First, in.Episodes.Last}
	}
	return uInfo{in.Title, uNonNil(in.AltTitles), in.Group, in.Season, in.S00, in.Part, e,
		in.EpisodeTitle, in.EpisodeAlt, in.Version, in.Resolution, uNonNil(in.VideoTerms), in.Audio.String(),
		in.DubLanguage, in.Subs.String(), in.Codec.String(), in.BitDepth, in.Source.String(), in.Recording,
		in.Type.String(), in.Year, in.Checksum, in.Extension, in.IsBatch}
}

type uSettings struct {
	Name             string `json:"name"`
	Enabled          bool   `json:"enabled"`
	CutoffResolution string `json:"cutoff_resolution"`
	CutoffGroupRank  int    `json:"cutoff_group_rank"`
	SkipWatched      bool   `json:"skip_watched"`
}

type uFile struct {
	Name      string `json:"name"` // the file name: its Info is the infos row of that name
	SeriesID  int64  `json:"series_id"`
	Episode   int    `json:"episode"`
	ID        int64  `json:"id"`
	Path      string `json:"path"`
	Info      *uInfo `json:"info"` // only when it differs from release.Parse(name)
	Episodes  int    `json:"episodes"`
	Keep      bool   `json:"keep"`
	FromBatch bool   `json:"from_batch"`
	Replaced  int    `json:"replaced"`
	Watched   bool   `json:"watched"`
}

func toUFile(name string, f File) uFile {
	var in *uInfo
	if !reflect.DeepEqual(f.Info, release.Parse(name)) {
		i := toUInfo(f.Info)
		in = &i
	}
	return uFile{name, f.SeriesID, f.Episode, f.ID, f.Path, in, f.Episodes, f.Keep, f.FromBatch, f.Replaced, f.Watched}
}

type uGroup struct {
	Group    string `json:"group"`
	Rank     int    `json:"rank"`
	SeriesID int64  `json:"series_id"`
}

type uPrefs struct {
	Sub       string   `json:"sub"`
	Dual      string   `json:"dual"`
	Dub       string   `json:"dub"`
	Hardsub   string   `json:"hardsub"`
	Cinema    string   `json:"cinema"`
	Codecs    []string `json:"codecs"`
	BitDepths []int    `json:"bit_depths"`
	Sources   []string `json:"sources"`
}

func toUPrefs(p rules.MediaPrefs) uPrefs {
	return uPrefs{string(p.Sub), string(p.Dual), string(p.Dub), string(p.Hardsub), string(p.Cinema), p.Codecs, p.BitDepths, p.Sources}
}

type uSeriesPrefs struct {
	SeriesID int64  `json:"series_id"`
	Prefs    uPrefs `json:"prefs"`
}

type uMedia struct {
	Global uPrefs         `json:"global"`
	Series []uSeriesPrefs `json:"series"`
}

type uRanking struct {
	Criteria    []string `json:"criteria"`
	Resolutions []string `json:"resolutions"`
	Media       *uMedia  `json:"media"`
}

// uEngine is what rules.New gets; the engines have no rules (Decide does not use them).
type uEngine struct {
	Name    string   `json:"name"`
	Groups  []uGroup `json:"groups"`
	Ranking uRanking `json:"ranking"`
}

type uSpec struct {
	name   string
	groups []store.GroupPriority
	rk     rules.Ranking
}

func (s uSpec) json() uEngine {
	o := uEngine{Name: s.name, Groups: []uGroup{}, Ranking: uRanking{Criteria: []string{}, Resolutions: uNonNil(s.rk.Resolutions)}}
	for _, g := range s.groups {
		o.Groups = append(o.Groups, uGroup(g))
	}
	for _, c := range s.rk.Criteria {
		o.Ranking.Criteria = append(o.Ranking.Criteria, string(c))
	}
	if m := s.rk.Media; m != nil {
		o.Ranking.Media = &uMedia{Global: toUPrefs(m.Global)}
		if m.Series != nil {
			o.Ranking.Media.Series = []uSeriesPrefs{}
			ids := make([]int64, 0, len(m.Series))
			for id := range m.Series {
				ids = append(ids, id)
			}
			slices.Sort(ids)
			for _, id := range ids {
				o.Ranking.Media.Series = append(o.Ranking.Media.Series, uSeriesPrefs{id, toUPrefs(m.Series[id])})
			}
		}
	}
	return o
}

// qualityRow is also an infos row: result is Quality(info).
type qualityRow struct {
	Name   string `json:"name"`
	Info   uInfo  `json:"info"`
	Result string `json:"quality"`
}

type parseResRow struct {
	Input  string `json:"input"`
	Result int    `json:"result"`
	OK     bool   `json:"ok"`
}

type cutoffRow struct {
	Settings string `json:"settings"` // a name of the settings section
	Engine   string `json:"engine"`
	File     uFile  `json:"file"`
	Met      bool   `json:"met"`
	What     string `json:"what"`
}

type eligibleRow struct {
	Settings string `json:"settings"` // a name of the settings section
	Engine   string `json:"engine"`
	File     uFile  `json:"file"`
	OK       bool   `json:"ok"`
	Cutoff   bool   `json:"cutoff"`
	Why      string `json:"why"`
}

type decideRow struct {
	Case     string `json:"case"`
	Settings string `json:"settings"` // a name of the settings section
	Engine   string `json:"engine"`
	File     uFile  `json:"file"`
	CandName string `json:"cand"` // a name of the infos section
	Title    string `json:"title"`
	Upgrade  bool   `json:"upgrade"`
	Reason   string `json:"reason"`
}

type constsObj struct {
	UpgradeMaxPerEpisode       int       `json:"upgrade_max_per_episode"`
	UpgradeVersionsAfterCutoff bool      `json:"upgrade_versions_after_cutoff"`
	DefaultUpgrades            uSettings `json:"config_default_upgrades"`
}

func writeUSections(t *testing.T, out string, names []string, vals []any) {
	var b []byte
	b = append(b, '{')
	for i, name := range names {
		if i > 0 {
			b = append(b, ",\n"...)
		}
		b = append(b, fmt.Sprintf("%q: ", name)...)
		v := reflect.ValueOf(vals[i])
		n := 1
		if v.Kind() == reflect.Slice {
			n = v.Len()
			b = append(b, "[\n"...)
			for k := 0; k < v.Len(); k++ {
				j, err := json.Marshal(v.Index(k).Interface())
				if err != nil {
					t.Fatal(err)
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
				t.Fatal(err)
			}
			b = append(b, j...)
		}
		t.Logf("%s: %d", name, n)
	}
	b = append(b, "}\n"...)
	if err := os.WriteFile(out, b, 0o644); err != nil {
		t.Fatal(err)
	}
}

func TestWriteUpgradeOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	var names []string
	var vals []any
	section := func(n string, v any) { names = append(names, n); vals = append(vals, v) }

	settings := func(name string, s config.Upgrades) uSettings {
		return uSettings{name, s.Enabled, s.CutoffResolution, s.CutoffGroupRank, s.SkipWatched}
	}
	type namedS struct {
		name string
		s    config.Upgrades
	}
	mod := func(f func(s *config.Upgrades)) config.Upgrades { s := on(); f(&s); return s }
	allSettings := []namedS{
		{"zero", config.Upgrades{}},
		{"config-default", config.Defaults().Upgrades},
		{"on", on()},
		{"off", mod(func(s *config.Upgrades) { s.Enabled = false })},
		{"all-watched", mod(func(s *config.Upgrades) { s.SkipWatched = false })},
		{"cut720", mod(func(s *config.Upgrades) { s.CutoffResolution, s.CutoffGroupRank = "720p", 0 })},
		{"cut4k", mod(func(s *config.Upgrades) { s.CutoffResolution, s.CutoffGroupRank = "4K", 0 })},
		{"cut2160", mod(func(s *config.Upgrades) { s.CutoffResolution, s.CutoffGroupRank = "2160p", 0 })},
		{"cut720-rank2", mod(func(s *config.Upgrades) { s.CutoffResolution, s.CutoffGroupRank = "720p", 2 })},
		{"rank3", mod(func(s *config.Upgrades) { s.CutoffGroupRank = 3 })},
		{"cut1080-rank1-allwatched", mod(func(s *config.Upgrades) { s.CutoffResolution, s.SkipWatched = " 1080 ", false })},
		{"cut-abc", mod(func(s *config.Upgrades) { s.CutoffResolution = "abc" })},
		{"cut480", mod(func(s *config.Upgrades) { s.CutoffResolution = "480p" })},
		{"rank-negative", mod(func(s *config.Upgrades) { s.CutoffGroupRank = -1 })},
	}
	byName := map[string]config.Upgrades{}
	for _, s := range allSettings {
		byName[s.name] = s.s
	}

	media := rules.DefaultRanking([]string{"1080p", "720p"})
	media.Media = &rules.MediaConfig{Global: rules.MediaPrefs{Dub: rules.PolicyReject, Hardsub: rules.PolicyAvoid,
		Codecs: []string{"hevc", "avc"}, BitDepths: []int{10}, Sources: []string{"bd", "web"}},
		Series: map[int64]rules.MediaPrefs{sid: {Dub: rules.PolicyPrefer, Codecs: []string{}}}}
	rev := rules.DefaultRanking([]string{"720p", "1080p", "480p"})
	slices.Reverse(rev.Criteria)
	gp := func(groups ...string) []store.GroupPriority {
		var out []store.GroupPriority
		for i, g := range groups {
			out = append(out, store.GroupPriority{Group: g, Rank: i + 1})
		}
		return out
	}
	specs := []uSpec{
		{"sp-erai", gp("SubsPlease", "Erai-raws"), rules.DefaultRanking([]string{"1080p", "720p"})},
		{"none", nil, rules.DefaultRanking([]string{"1080p", "720p"})},
		{"no-res", gp("SubsPlease", "Erai-raws"), rules.DefaultRanking(nil)},
		{"per-series", append(gp("SubsPlease", "Erai-raws"), store.GroupPriority{Group: "Judas", Rank: 1, SeriesID: sid},
			store.GroupPriority{Group: "erai-raws", Rank: 2, SeriesID: sid}), rules.DefaultRanking([]string{"1080p", "720p"})},
		{"other-series-list", []store.GroupPriority{{Group: "Judas", Rank: 1, SeriesID: 99}}, rules.DefaultRanking([]string{"1080p", "720p"})},
		{"media", gp("SubsPlease", "Erai-raws", "Judas"), media},
		{"reversed", gp("SubsPlease", "Erai-raws"), rev},
		{"version-only", gp("SubsPlease"), rules.Ranking{Criteria: []rules.Criterion{rules.CritVersion, rules.CritSeeders}, Resolutions: []string{"1080p"}}},
	}
	engines := map[string]*rules.Engine{}
	var eRows []uEngine
	for _, s := range specs {
		e, err := rules.New(nil, s.groups, s.rk)
		if err != nil {
			t.Fatalf("%s: %v", s.name, err)
		}
		engines[s.name] = e
		eRows = append(eRows, s.json())
	}
	section("constants", constsObj{config.UpgradeMaxPerEpisode, config.UpgradeVersionsAfterCutoff, settings("config-default", config.Defaults().Upgrades)})
	var sRows []uSettings
	for _, s := range allSettings {
		sRows = append(sRows, settings(s.name, s.s))
	}
	section("settings", sRows)
	section("engines", eRows)

	fileNames := []string{
		"[SubsPlease] Show - 03 (720p) [AAAAAAAA].mkv", "[SubsPlease] Show - 03 (1080p) [BBBBBBBB].mkv",
		"[SubsPlease] Show - 03v2 (1080p) [CCCCCCCC].mkv", "[Erai-raws] Show - 03 [720p].mkv", "[Erai-raws] Show - 03 [1080p].mkv",
		"[Erai-raws] Show - 03v2 [1080p].mkv", "[SubsPlease] Show - 03 (1080p) [English Dub].mkv", "[Erai-raws] Show - 03 [480p].mkv",
		"03.mkv", "[SubsPlease] Show - 03 (2160p).mkv", "[SubsPlease] Show - 03 (1080p) [Dual Audio].mkv",
		"[Judas] Show - 03 (1080p) [HEVC x265 10bit].mkv", "[Other] Show - 03 [1080p].mkv", "[erai-raws] Show - 03v3 [1080p].mkv",
		"[EMBER] Show - 03 [720p] [BD] [AV1] [HardSub].mkv", "Show - 03 [1080p].mkv",
	}

	var qRows []qualityRow
	for _, n := range append(slices.Clone(fileNames), "[SubsPlease] Show - 03v2 (1080p).mkv", "[A] Show - 03.mkv", "Show - 03v2.mkv") {
		in := release.Parse(n)
		qRows = append(qRows, qualityRow{n, toUInfo(in), Quality(&in)})
	}
	qRows = append(qRows, qualityRow{"(zero Info)", toUInfo(release.Info{}), Quality(&release.Info{})})
	section("quality", qRows)

	var prRows []parseResRow
	for _, in := range []string{"1080p", "720", "4K", "4k", "UHD", "480i", "p", "", " 720p ", "720P", "0p", "-720p", "+720", "1080x",
		"1080px", "abc", "2160p", "0x2D0", "1_080", "07", " 1080 ", "1080 p", "99999999999999999999"} {
		n, ok := parseResolution(in)
		prRows = append(prRows, parseResRow{in, n, ok})
	}
	section("parse_resolution", prRows)

	// CutoffMet: every file under every settings and engine.
	var cRows []cutoffRow
	for _, s := range allSettings {
		for _, sp := range specs {
			for _, n := range fileNames {
				f := file(n)
				met, what := CutoffMet(s.s, engines[sp.name], f)
				cRows = append(cRows, cutoffRow{s.name, sp.name, toUFile(n, f), met, what})
			}
		}
	}
	section("cutoff_met", cRows)

	// Eligible: the file flags under every settings, on two engines.
	flags := []struct {
		name string
		f    func(File) File
	}{
		{"plain", nil},
		{"keep", func(f File) File { f.Keep = true; return f }},
		{"two episodes", func(f File) File { f.Episodes = 2; return f }},
		{"zero episodes", func(f File) File { f.Episodes = 0; return f }},
		{"from batch", func(f File) File { f.FromBatch = true; return f }},
		{"replaced 1", func(f File) File { f.Replaced = 1; return f }},
		{"replaced 2", func(f File) File { f.Replaced = 2; return f }},
		{"replaced 3", func(f File) File { f.Replaced = 3; return f }},
		{"watched", func(f File) File { f.Watched = true; return f }},
		{"keep and batch", func(f File) File { f.Keep, f.FromBatch = true, true; return f }},
		{"blank group", func(f File) File { f.Info.Group = "  "; return f }},
	}
	var elRows []eligibleRow
	for _, s := range allSettings {
		for _, en := range []string{"sp-erai", "per-series"} {
			for _, n := range []string{fileNames[3], fileNames[1], fileNames[8]} {
				for _, fl := range flags {
					f := file(n)
					if fl.f != nil {
						f = fl.f(f)
					}
					ok, cutoff, why := Eligible(s.s, engines[en], f)
					elRows = append(elRows, eligibleRow{s.name, en, toUFile(n, f), ok, cutoff, why})
				}
			}
		}
	}
	section("eligible", elRows)

	var dRows []decideRow
	infoSeen := map[string]bool{}
	var inRows []qualityRow
	seenInfo := func(n string) {
		if !infoSeen[n] {
			infoSeen[n] = true
			in := release.Parse(n)
			inRows = append(inRows, qualityRow{n, toUInfo(in), Quality(&in)})
		}
	}
	for _, n := range fileNames {
		seenInfo(n)
	}
	decide := func(caseName, sName, en string, f File, fname, cand, title string) {
		in := release.Parse(cand)
		v := Decide(byName[sName], engines[en], f, &in, title)
		dRows = append(dRows, decideRow{caseName, sName, en, toUFile(fname, f), cand, title, v.Upgrade, v.Reason})
		seenInfo(fname)
		seenInfo(cand)
	}
	// TestDecideTable
	const (
		sp720   = "[SubsPlease] Show - 03 (720p) [AAAAAAAA].mkv"
		sp1080  = "[SubsPlease] Show - 03 (1080p) [BBBBBBBB].mkv"
		sp1080b = "[SubsPlease] Show - 03v2 (1080p) [CCCCCCCC].mkv"
		er720   = "[Erai-raws] Show - 03 [720p].mkv"
		er1080  = "[Erai-raws] Show - 03 [1080p].mkv"
		er1080b = "[Erai-raws] Show - 03v2 [1080p].mkv"
		dub1080 = "[SubsPlease] Show - 03 (1080p) [English Dub].mkv"
		x480    = "[Erai-raws] Show - 03 [480p].mkv"
		noname  = "03.mkv"
	)
	table := []struct {
		name, s string
		f       func(File) File
		file    string
		cand    string
	}{
		{"off by default", "zero", nil, er720, sp1080},
		{"disabled", "off", nil, er720, sp1080},
		{"kept file", "on", func(f File) File { f.Keep = true; return f }, er720, sp1080},
		{"file of two episodes", "on", func(f File) File { f.Episodes = 2; return f }, er720, sp1080},
		{"file from a batch", "on", func(f File) File { f.FromBatch = true; return f }, er720, sp1080},
		{"renamed file of unknown quality", "on", nil, noname, sp1080},
		{"per-episode cap", "on", func(f File) File { f.Replaced = 2; return f }, er720, sp1080},
		{"watched", "on", func(f File) File { f.Watched = true; return f }, er720, sp1080},
		{"watched, skip_watched off", "all-watched", func(f File) File { f.Watched = true; return f }, er720, sp1080},
		{"release has the file's name", "on", nil, er720, strings.TrimSuffix(er720, ".mkv")},
		{"same quality, other release", "on", nil, er1080, "[Erai-raws] Show - 03 [1080p][x].mkv"},
		{"worse resolution", "on", nil, er720, x480},
		{"worse audio (dub)", "on", nil, er720, dub1080},
		{"better resolution", "on", nil, er720, er1080},
		{"better group", "on", nil, er1080, sp1080},
		{"higher group beats higher resolution (ranking order)", "on", nil, sp720, er1080},
		{"v2 of the same release below the cutoff", "on", nil, er1080, er1080b},
		{"unlisted resolution is worse", "on", nil, sp1080, "[SubsPlease] Show - 03 (2160p).mkv"},
		{"cutoff met: a better audio is not taken", "on", nil, "[SubsPlease] Show - 03 (1080p) [Dual Audio].mkv", sp1080},
		{"cutoff met, v2 of the same release", "on", nil, sp1080, sp1080b},
		{"cutoff 720p any group: 720p file stays", "cut720", nil, er720, sp1080},
		{"cutoff 720p any group: 480p file upgrades", "cut720", nil, x480, er720},
	}
	for _, c := range table {
		f := file(c.file)
		if c.f != nil {
			f = c.f(f)
		}
		title := strings.TrimSuffix(c.cand, ".mkv") + " x"
		if c.name == "release has the file's name" {
			title = c.cand
		}
		decide("TestDecideTable/"+c.name, c.s, "sp-erai", f, c.file, c.cand, title)
	}
	// TestNoLoopBetweenEqualReleases
	la, lb := "[Erai-raws] Show - 03 [1080p][AAAA].mkv", "[Erai-raws] Show - 03 [1080p][BBBB].mkv"
	decide("TestNoLoopBetweenEqualReleases/a-b", "on", "sp-erai", file(la), la, lb, "b")
	decide("TestNoLoopBetweenEqualReleases/b-a", "on", "sp-erai", file(lb), lb, la, "a")
	loop := []string{
		"[Erai-raws] Show - 03 [480p].mkv", "[Erai-raws] Show - 03 [720p].mkv", "[Erai-raws] Show - 03 [1080p].mkv",
		"[Erai-raws] Show - 03v2 [1080p].mkv", "[SubsPlease] Show - 03 (720p).mkv", "[SubsPlease] Show - 03 (1080p).mkv",
		"[Other] Show - 03 [1080p].mkv", "[SubsPlease] Show - 03 (1080p) [English Dub].mkv",
	}
	for _, x := range loop {
		for _, y := range loop {
			if x != y {
				decide("TestNoLoopBetweenEqualReleases/chain", "cut4k", "sp-erai", file(y), y, x, "t")
			}
		}
	}
	// TestCutoffOutsidePreferences
	decide("TestCutoffOutsidePreferences", "cut2160", "none", file("[Any] Show - 03 [720p].mkv"), "[Any] Show - 03 [720p].mkv",
		"[Any] Show - 03 [1080p].mkv", "x")
	// Same-name titles.
	for _, title := range []string{er720, strings.TrimSuffix(er720, ".mkv"), strings.ToUpper(er720), "  " + er720 + "  ",
		"Show/" + er720, er720 + ".mkv", "[Erai-raws] Show - 03 [720p]", "[Erai-raws] Show - 03"} {
		decide("same name", "on", "sp-erai", file(er720), er720, er1080, title)
	}
	// Every ordered pair of names under several settings and engines.
	combos := [][2]string{{"on", "sp-erai"}, {"cut4k", "sp-erai"}, {"cut720", "none"}, {"on", "per-series"}, {"cut720-rank2", "media"},
		{"on", "reversed"}, {"all-watched", "no-res"}, {"rank3", "other-series-list"}, {"cut-abc", "version-only"}}
	for _, c := range combos {
		for _, fn := range fileNames {
			for _, cn := range fileNames {
				if fn == cn {
					continue
				}
				decide("pairs", c[0], c[1], file(fn), fn, cn, strings.TrimSuffix(cn, ".mkv")+" x")
			}
		}
	}
	section("infos", inRows)
	section("decide", dRows)
	writeUSections(t, out, names, vals)
}
