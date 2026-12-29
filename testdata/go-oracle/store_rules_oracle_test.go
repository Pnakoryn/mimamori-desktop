// SPDX-License-Identifier: GPL-3.0-or-later

package rules

// Writes the Go oracle for mimamori-desktop's port of the store-backed part of
// internal/rules (#38, packet p4): Seed and Load over a real v0.1.0 store, the scenarios of
// defaults_test.go and the store tests they lean on (rules_test.go TestGroupPriority), and
// a deterministic generated grid. Run:
// ORACLE_OUT=/path/store_rules.json go test ./internal/rules -run TestWriteStoreRulesOracle -count=1
//
// A seed case: call {"fn":"seed","prefs","now"}, want {"result": seeded bool, "error",
// "tables"}. A load case: call {"fn":"load","prefs"}, want {"result": {"read", "decisions"},
// "error", "error_exact", "tables": {}}; "read" is what Load reads from the store (rules,
// group priority, ranking, group locks, blocked releases), null when Go failed to read it
// or it holds a name Rust cannot hold (a criterion or policy Go decodes but does not know);
// "decisions" is the loaded engine's Evaluate over the fixed candidate set "candidates".

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"maps"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/recognition"
	"github.com/Pnakoryn/mimamori/internal/release"
	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// srNow is the "now" passed to the Rust seed; Go reads the clock (settings.updated_at is
// masked).
const srNow = 1765000000

// srCand is one candidate of the fixed set, in the shape the Rust test rebuilds: the title
// is parsed with release.Parse, the match is exact with the parsed episodes.
type srCand struct {
	Title      string  `json:"title"`
	InfoHash   string  `json:"info_hash"`
	Size       int64   `json:"size"`
	Seeders    int     `json:"seeders"`
	Trusted    bool    `json:"trusted"`
	Remake     bool    `json:"remake"`
	SeriesID   int64   `json:"series_id"`
	Confidence float64 `json:"confidence"`
	Identified bool    `json:"identified"`
}

const srMiB = 1 << 20

var srCands = []srCand{
	{"[SubsPlease] Show - 05 (1080p) [ABCD1234].mkv", "sp1080", 1400 * srMiB, 50, false, false, 1, 0.97, true},
	{"[SubsPlease] Show - 05 (720p) [ABCD1235].mkv", "sp720", 700 * srMiB, 40, false, false, 1, 0.97, true},
	{"[Erai-raws] Show - 05 [1080p][Multiple Subtitle].mkv", "erai1080", 1400 * srMiB, 80, true, false, 1, 0.97, true},
	{"[ASW] Show - 05 [1080p HEVC x265 10Bit][AAC]", "asw", 400 * srMiB, 30, false, false, 1, 0.97, true},
	{"[Judas] Show - 05 (1080p) [Dual Audio]", "judas", 900 * srMiB, 5, false, false, 1, 0.97, true},
	{"[LQ-Subs] Show - 05 [LQ] (480p).avi", "lq", 100 * srMiB, 3, false, false, 1, 0.97, true},
	{"[SubsPlease] Show - 05v2 (1080p).mkv", "remake", 1400 * srMiB, 20, false, true, 1, 0.97, true},
	{"[NoSeed] Show - 05 (1080p).mkv", "noseed", 1400 * srMiB, 0, false, false, 1, 0.97, true},
	{"[Tiny] Show - 05 (1080p).mkv", "tiny", 10 * srMiB, 9, false, false, 1, 0.97, true},
	{"[Unknown] Mystery - 05 (1080p).mkv", "unident", 1400 * srMiB, 60, false, false, 1, 0.4, false},
	{"[SubsPlease] Other - 03 (1080p).mkv", "o-sp", 1300 * srMiB, 70, false, false, 2, 0.97, true},
	{"[Erai-raws] Other - 03 (1080p) [HEVC].mkv", "o-erai", 800 * srMiB, 90, true, false, 2, 0.97, true},
	{"[Judas] Other - 03 (720p) [English Dub]", "o-dub", 600 * srMiB, 15, false, false, 2, 0.97, true},
	{"[subsplease] Other - 03 (1080p) [BD].mkv", "o-bd", 2000 * srMiB, 4, false, false, 2, 0.97, true},
	{"[SubsPlease] Other (01-12) (1080p) [Batch]", "o-batch", 12000 * srMiB, 25, false, false, 2, 0.97, true},
}

func srCandidates() []Candidate {
	out := make([]Candidate, len(srCands))
	for i, c := range srCands {
		info := release.Parse(c.Title)
		out[i] = Candidate{
			Release: source.Release{Source: "nyaa", InfoHash: c.InfoHash, Title: c.Title, Size: c.Size,
				Seeders: c.Seeders, Trusted: c.Trusted, Remake: c.Remake},
			Info: info,
			Match: recognition.Match{SeriesID: c.SeriesID, Episodes: info.Episodes, Confidence: c.Confidence,
				Method: recognition.MethodExact, Identified: c.Identified},
		}
	}
	return out
}

// srLock is a group lock to create; origin "manual" and "unlocked" go through SetGroupLock
// and UnlockGroup, the others through LockGroupIfUnset.
type srLock struct {
	series int64
	group  string
	origin string
	at     int64
}

// srState is the store before the call.
type srState struct {
	series    []int64
	rules     []store.Rule
	rawRules  [][]any // name, enabled, priority, action, match, scope_json, conditions_json
	global    []string
	perSeries map[int64][]string
	ranking   *Ranking // stored with SetSettingJSON
	rawRank   *string  // stored as is (takes precedence over ranking)
	seeded    *string  // rules.seeded, raw JSON text
	extra     map[string]string
	locks     []srLock
	blocked   []store.BlockedRelease
	seedFirst *config.Preferences // run Seed with these before the rest of the state
	deleteAll bool                // delete every rule after seedFirst
}

type srCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want map[string]any     `json:"want"`
}

func srStr(s string) *string { return &s }

func srPrefsJSON(p config.Preferences) map[string]any {
	g, r := p.Groups, p.Resolution
	if g == nil {
		g = []string{}
	}
	if r == nil {
		r = []string{}
	}
	return map[string]any{"groups": g, "resolution": r}
}

func srBuild(t *testing.T, ctx context.Context, s srState) (string, *store.Store, *sql.DB) {
	t.Helper()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, id := range s.series {
		must(st.UpsertSeries(ctx, store.Series{ID: id, TitleRomaji: fmt.Sprintf("Series %d", id), Monitored: true}))
	}
	if s.seedFirst != nil {
		if _, err := Seed(ctx, st, *s.seedFirst); err != nil {
			t.Fatal(err)
		}
		if s.deleteAll {
			rs, err := st.ListRules(ctx)
			must(err)
			for _, r := range rs {
				must(st.DeleteRule(ctx, r.ID))
			}
		}
	}
	for _, r := range s.rules {
		_, err := st.CreateRule(ctx, r)
		must(err)
	}
	for _, r := range s.rawRules {
		_, err := raw.ExecContext(ctx, `INSERT INTO rules (name, enabled, priority, action, match,
			scope_series_json, conditions_json) VALUES (?, ?, ?, ?, ?, ?, ?)`, r...)
		must(err)
	}
	if s.global != nil {
		must(st.ReplaceGroupPriority(ctx, 0, s.global))
	}
	for _, sid := range slices.Sorted(maps.Keys(s.perSeries)) {
		must(st.ReplaceGroupPriority(ctx, sid, s.perSeries[sid]))
	}
	setRaw := func(k, v string) {
		_, err := raw.ExecContext(ctx, `INSERT INTO settings (key, value_json, updated_at) VALUES (?, ?, 0)
			ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json`, k, v)
		must(err)
	}
	switch {
	case s.rawRank != nil:
		setRaw(SettingRanking, *s.rawRank)
	case s.ranking != nil:
		must(st.SetSettingJSON(ctx, SettingRanking, *s.ranking))
	}
	if s.seeded != nil {
		setRaw(settingSeeded, *s.seeded)
	}
	for _, k := range slices.Sorted(maps.Keys(s.extra)) {
		setRaw(k, s.extra[k])
	}
	for _, l := range s.locks {
		at := time.Unix(l.at, 0)
		switch l.origin {
		case store.LockOriginManual:
			must(st.SetGroupLock(ctx, l.series, l.group, at))
		case store.LockOriginUnlocked:
			must(st.UnlockGroup(ctx, l.series, at))
		default:
			_, err := st.LockGroupIfUnset(ctx, l.series, l.group, l.origin, at)
			must(err)
		}
	}
	for _, b := range s.blocked {
		must(st.BlockRelease(ctx, b))
	}
	// The clock columns of the seed: fixed so two runs agree (Load and Seed never read them).
	_, err = raw.ExecContext(ctx, `UPDATE series SET updated_at = 0`)
	must(err)
	_, err = raw.ExecContext(ctx, `UPDATE settings SET updated_at = 0`)
	must(err)
	return dir, st, raw
}

func srRuleJSON(r store.Rule) map[string]any {
	scope := r.Scope
	if scope == nil {
		scope = []int64{}
	}
	conds := r.Conditions
	if conds == nil {
		conds = []store.RuleCondition{}
	}
	return map[string]any{"id": r.ID, "name": r.Name, "enabled": r.Enabled, "priority": r.Priority,
		"action": r.Action, "match": r.Match, "scope": scope, "conditions": conds}
}

// srHoldable reports whether Rust can hold the ranking: every criterion and policy is one
// it knows (Go decodes any string), every bit depth fits a u32.
func srHoldable(rk Ranking) bool {
	for _, c := range rk.Criteria {
		if !slices.Contains(allCriteria, c) {
			return false
		}
	}
	if rk.Media == nil {
		return true
	}
	prefs := []MediaPrefs{rk.Media.Global}
	for _, p := range rk.Media.Series {
		prefs = append(prefs, p)
	}
	for _, p := range prefs {
		for _, pol := range []Policy{p.Sub, p.Dual, p.Dub, p.Hardsub, p.Cinema} {
			if pol != "" && !slices.Contains(policies, pol) {
				return false
			}
		}
		for _, d := range p.BitDepths {
			if d < 0 {
				return false
			}
		}
	}
	return true
}

// srRead is what Load reads, or nil when a read fails or Rust cannot hold it.
func srRead(ctx context.Context, st *store.Store, prefs config.Preferences) any {
	rs, err := st.ListRules(ctx)
	if err != nil {
		return nil
	}
	gs, err := st.ListGroupPriority(ctx)
	if err != nil {
		return nil
	}
	var rk Ranking
	switch err := st.GetSettingJSON(ctx, SettingRanking, &rk); {
	case err == store.ErrNotFound:
		rk = DefaultRanking(prefs.Resolution)
	case err != nil:
		return nil
	}
	if !srHoldable(rk) {
		return nil
	}
	locks, err := st.GroupLocks(ctx)
	if err != nil {
		return nil
	}
	blocked, err := st.BlockedReleases(ctx)
	if err != nil {
		return nil
	}
	rules := []any{}
	for _, r := range rs {
		rules = append(rules, srRuleJSON(r))
	}
	groups := []any{}
	for _, g := range gs {
		groups = append(groups, map[string]any{"group": g.Group, "rank": g.Rank, "series_id": g.SeriesID})
	}
	lj := map[string]any{}
	for sid, l := range locks {
		lj[strconv.FormatInt(sid, 10)] = map[string]any{"group": l.Group, "origin": l.Origin}
	}
	bj := map[string]any{}
	for sid, m := range blocked {
		inner := map[string]any{}
		for h, b := range m {
			inner[h] = map[string]any{"title": b.Title, "blocked_at": b.BlockedAt.Unix(), "blocked_by": b.BlockedBy}
		}
		bj[strconv.FormatInt(sid, 10)] = inner
	}
	rkb, err := json.Marshal(rk)
	if err != nil {
		panic(err)
	}
	return map[string]any{"rules": rules, "groups": groups, "ranking": json.RawMessage(rkb),
		"locks": lj, "blocked": bj}
}

func srRun(t *testing.T, name string, s srState, fn string, prefs config.Preferences) srCase {
	t.Helper()
	ctx := context.Background()
	// Rust's Vec has no nil: an empty list is passed as empty (Seed then writes
	// "resolutions":[], not null), as a config with `resolution = []` gives.
	if prefs.Groups == nil {
		prefs.Groups = []string{}
	}
	if prefs.Resolution == nil {
		prefs.Resolution = []string{}
	}
	dir, st, raw := srBuild(t, ctx, s)
	defer func() { _ = raw.Close() }()
	defer func() { _ = st.Close() }()
	seed := sdDump(t, dir)
	call := map[string]any{"fn": fn, "prefs": srPrefsJSON(prefs), "now": srNow}
	want := map[string]any{}
	switch fn {
	case "seed":
		seeded, err := Seed(ctx, st, prefs)
		want["result"] = seeded
		want["error"] = ""
		if err != nil {
			want["error"] = err.Error()
		}
	case "load":
		read := srRead(ctx, st, prefs)
		e, err := Load(ctx, st, prefs)
		var decisions any
		want["error"] = ""
		want["error_exact"] = false
		if err != nil {
			want["error"] = err.Error()
			// Errors after a successful read come from New: compile and validate texts
			// that Rust's core gives too, except a regexp error (the regex crate's text,
			// docs/decisions/2026-12-16-29-rules-port.md).
			want["error_exact"] = read != nil && !strings.Contains(err.Error(), "error parsing regexp")
		} else {
			if read == nil {
				t.Fatalf("%s: Load succeeded but the read is not holdable", name)
			}
			ds := []any{}
			for _, r := range e.Evaluate(srCandidates()) {
				reasons := r.Reasons
				if reasons == nil {
					reasons = []string{}
				}
				ds = append(ds, map[string]any{"accepted": r.Accepted, "rank": r.Rank, "of": r.Of, "reasons": reasons})
			}
			decisions = ds
		}
		want["result"] = map[string]any{"read": read, "decisions": decisions}
	default:
		t.Fatalf("unknown fn %s", fn)
	}
	after := sdDump(t, dir)
	changed := sdChanged(t, seed, after)
	for _, r := range changed["settings"] {
		r["updated_at"] = int64(0)
	}
	want["tables"] = changed
	if fn == "load" && len(changed) != 0 {
		t.Fatalf("%s: Load wrote %v", name, changed)
	}
	return srCase{Name: name, Seed: seed, Call: call, Want: want}
}

var srTestPrefs = config.Preferences{Groups: []string{"SubsPlease", "Erai-raws", "ASW"}, Resolution: []string{"1080p", "720p"}}

func srRule(name string, prio int, action, match string, scope []int64, conds ...store.RuleCondition) store.Rule {
	return store.Rule{Name: name, Enabled: true, Priority: prio, Action: action, Match: match, Scope: scope, Conditions: conds}
}

func srCond(f, op, v string) store.RuleCondition {
	return store.RuleCondition{Field: f, Op: op, Value: v}
}

// srUserRules are rules a user could write: valid ones of every action and scope, and a few
// that do not compile.
var srUserRules = []store.Rule{
	srRule("prefer judas", 50, "prefer", "all", []int64{1}, srCond("episode.group", "eq", "Judas")),
	srRule("prefer dual", 40, "prefer", "any", nil, srCond("episode.audio", "eq", "dual"), srCond("episode.audio", "eq", "dub")),
	srRule("only 1080p", 30, "select", "all", nil, srCond("episode.resolution", "ge", "1080")),
	srRule("no hevc for 2", 30, "discard", "all", []int64{2}, srCond("episode.codec", "eq", "hevc")),
	srRule("trusted first", 20, "prefer", "", nil, srCond("release.trusted", "eq", "true")),
	srRule("big batches", 10, "discard", "all", nil, srCond("episode.batch", "eq", "true"), srCond("release.size", "gt", "10GiB")),
	{Name: "off", Enabled: false, Priority: 90, Action: "discard", Match: "all",
		Conditions: []store.RuleCondition{srCond("release.title", "contains", "Show")}},
	srRule("require erai for 2", 5, "prefer", "all", []int64{2, 7}, srCond("episode.group", "eq", "erai-raws")),
	srRule("low prio", -3, "discard", "any", nil, srCond("release.seeders", "lt", "10"), srCond("release.title", "regex", `(?i)\bmystery\b`)),
}

var srBadRules = []store.Rule{
	{Name: "bad", Enabled: true, Action: "discard"},
	{Name: "keep it", Enabled: false, Priority: 1, Action: "keep", Match: "all", Conditions: []store.RuleCondition{srCond("release.remake", "eq", "true")}},
	srRule("bad regex", 1, "discard", "all", nil, srCond("release.title", "regex", `(?i)[unclosed`)),
	srRule("bad field", 1, "discard", "all", nil, srCond("release.colour", "eq", "red")),
	srRule("bad size", 1, "discard", "all", nil, srCond("release.size", "gt", "12 parsecs")),
	srRule("  ", 1, "discard", "all", nil, srCond("release.remake", "eq", "true")),
	srRule("bad match", 1, "discard", "some", nil, srCond("release.remake", "eq", "true")),
}

func srBlocked(sid int64, hash, by string, at int64) store.BlockedRelease {
	return store.BlockedRelease{SeriesID: sid, InfoHash: hash, Title: "title of " + hash, BlockedAt: time.Unix(at, 0), BlockedBy: by}
}

func srNamed(t *testing.T) []srCase {
	var out []srCase
	tp := srTestPrefs
	base := func() srState { return srState{series: []int64{1, 2}} }
	add := func(name string, s srState, fn string, p config.Preferences) {
		out = append(out, srRun(t, name, s, fn, p))
	}

	// Seed (TestSeedAndLoad and its once-only rule).
	add("seed fresh store", srState{}, "seed", tp)
	add("seed with series", base(), "seed", tp)
	s := base()
	s.seedFirst = &tp
	add("seed twice does nothing", s, "seed", tp)
	s = base()
	s.seedFirst, s.deleteAll = &tp, true
	add("seed after deleting every rule does nothing", s, "seed", tp)
	s = base()
	s.seedFirst = &tp
	add("seed twice with other prefs does nothing", s, "seed", config.Preferences{Groups: []string{"Judas"}, Resolution: []string{"720p"}})
	for _, v := range []string{"false", "null", "true", `"true"`, "1", "0", `{}`, "[true]", "tru"} {
		s = base()
		s.seeded = srStr(v)
		s.rules = []store.Rule{srUserRules[0]}
		add("seed with rules.seeded "+v, s, "seed", tp)
	}
	s = base()
	s.seedFirst = &tp
	s.seeded = srStr("false")
	add("seed again after rules.seeded reset duplicates the defaults", s, "seed", tp)
	// TestGroupPriority: duplicates keep the first rank; a series list stays.
	s = base()
	s.perSeries = map[int64][]string{42: {"Judas"}, 1: {"ASW", "SubsPlease"}}
	s.global = []string{"Old", "Older"}
	add("seed replaces the global group list only", s, "seed", config.Preferences{Groups: []string{"SubsPlease", "Erai-raws", "SubsPlease"}, Resolution: []string{"1080p"}})
	add("seed with no groups clears the global list", srState{global: []string{"Old"}}, "seed", config.Preferences{Resolution: []string{"1080p", "720p"}})
	add("seed keeps case variants apart", srState{}, "seed", config.Preferences{Groups: []string{"SubsPlease", "subsplease", "SUBSPLEASE", " SubsPlease"}, Resolution: []string{"720p"}})
	add("seed with no resolutions", srState{}, "seed", config.Preferences{Groups: []string{"ASW"}})
	add("seed with unvalidated resolutions", srState{}, "seed", config.Preferences{Resolution: []string{"4K", "big", "", "1080p"}})
	add("seed with unicode groups", srState{}, "seed", config.Preferences{Groups: []string{"字幕组", "Ünï", `Quote"Back\slash`}, Resolution: []string{"1080p"}})
	s = srState{ranking: &Ranking{Criteria: []Criterion{CritGroup}, Resolutions: []string{"480p"}}}
	s.extra = map[string]string{"quality.preset": `"small"`, "wanted.grace": `{"days":3}`}
	add("seed overwrites a stored ranking, other settings stay", s, "seed", tp)
	s = base()
	s.rules = []store.Rule{srUserRules[0], srUserRules[2]}
	add("seed appends after existing rules", s, "seed", tp)

	// Load.
	add("load empty store uses the default ranking", srState{}, "load", tp)
	add("load empty store without resolutions", srState{}, "load", config.Preferences{})
	s = base()
	s.seedFirst = &tp
	add("load after seed", s, "load", tp)
	s = base()
	s.seedFirst = &tp
	add("load after seed with other prefs keeps the stored ranking", s, "load", config.Preferences{Resolution: []string{"720p"}})
	s = base()
	s.seedFirst, s.deleteAll = &tp, true
	add("load with every rule deleted", s, "load", tp)
	s = base()
	s.seedFirst = &tp
	s.rules = []store.Rule{srBadRules[0]}
	add("load with a broken rule fails", s, "load", tp)
	s = base()
	s.blocked = []store.BlockedRelease{srBlocked(1, "SP1080", "user", 1764403200)}
	add("load rejects blocked releases (upper-case hash stored lower)", s, "load", tp)
	s = base()
	s.blocked = []store.BlockedRelease{srBlocked(1, "sp1080", "link", 1764403200), srBlocked(1, "asw", "token:phone", 1764500000),
		srBlocked(2, "o-erai", "user", 1764000000), srBlocked(2, "nothing", "user", 1764000001), srBlocked(1, "o-sp", "user", 1764000002)}
	add("load with blocks on two series", s, "load", tp)
	for i, r := range srBadRules {
		s = base()
		s.rules = []store.Rule{srUserRules[0], r}
		add(fmt.Sprintf("load with bad rule %d %q", i, r.Name), s, "load", tp)
	}
	for i, r := range srUserRules {
		s = base()
		s.seedFirst = &tp
		s.rules = []store.Rule{r}
		add(fmt.Sprintf("load with user rule %d %q", i, r.Name), s, "load", tp)
	}
	s = base()
	s.seedFirst = &tp
	s.rules = srUserRules
	s.perSeries = map[int64][]string{1: {"Judas", "ASW"}, 2: {"erai-raws"}, 99: {"Nobody"}}
	add("load with every user rule and series lists", s, "load", tp)
	// Priority ties: by ID.
	s = base()
	s.rules = []store.Rule{
		srRule("b", 10, "prefer", "all", nil, srCond("episode.group", "eq", "ASW")),
		srRule("a", 10, "prefer", "all", nil, srCond("episode.group", "eq", "Judas")),
		srRule("c", 11, "prefer", "all", nil, srCond("episode.resolution", "eq", "720")),
	}
	add("load orders rules by priority then id", s, "load", tp)
	// Raw rows Go's API never writes.
	s = base()
	s.rawRules = [][]any{{"null scope", 1, 5, "discard", "all", "null", `[{"field":"release.remake","op":"eq","value":"true"}]`}}
	add("load reads a null scope as every series", s, "load", tp)
	s = base()
	s.rawRules = [][]any{{"null conds", 1, 5, "discard", "all", "[]", "null"}}
	add("load with null conditions fails to compile", s, "load", tp)
	s = base()
	s.rawRules = [][]any{{"broken scope", 1, 5, "discard", "all", "[1,", `[]`}}
	add("load with corrupt scope json fails", s, "load", tp)
	s = base()
	s.rawRules = [][]any{{"broken conds", 1, 5, "discard", "all", "[]", `{"field":"x"}`}}
	add("load with conditions not a list fails", s, "load", tp)
	s = base()
	s.rawRules = [][]any{{"default match", 1, 5, "discard", "", "[2]", `[{"field":"episode.group","op":"eq","value":"judas"}]`}}
	add("load reads an empty match as all", s, "load", tp)
	// Rankings.
	rankings := []struct {
		name string
		raw  string
	}{
		{"null", "null"},
		{"empty object", "{}"},
		{"null criteria", `{"criteria":null,"resolutions":["720p"]}`},
		{"resolution only", `{"criteria":["resolution"],"resolutions":["720p","1080p"]}`},
		{"no media", `{"criteria":["group","resolution","seeders"],"resolutions":["1080p"]}`},
		{"null media", `{"criteria":["group"],"resolutions":["1080p"],"media":null}`},
		{"empty media", `{"criteria":["audio","group"],"resolutions":["1080p"],"media":{}}`},
		{"dub preferred", `{"criteria":["audio","group","resolution"],"resolutions":["1080p","720p"],"media":{"global":{"sub":"avoid","dual":"allow","dub":"prefer"}}}`},
		{"empty policies", `{"criteria":["audio","group"],"resolutions":["1080p"],"media":{"global":{"sub":"","dual":"","dub":"reject","hardsub":"","cinema":""}}}`},
		{"codec lists", `{"criteria":["codec","bit_depth","source","group"],"resolutions":["1080p"],"media":{"global":{"codecs":["hevc","avc"],"bit_depths":[10,8],"sources":["bd","web"]}}}`},
		{"series override switches a list off", `{"criteria":["codec","group"],"resolutions":["1080p"],"media":{"global":{"codecs":["hevc"]},"series":{"2":{"codecs":[]},"1":{"dub":"reject"}}}}`},
		{"series override null list follows global", `{"criteria":["codec","group"],"resolutions":["1080p"],"media":{"global":{"codecs":["avc"]},"series":{"2":{"codecs":null,"sub":"prefer"}}}}`},
		{"unknown fields ignored", `{"criteria":["seeders"],"resolutions":[],"extra":1,"media":{"global":{"x":"y"},"other":2}}`},
		{"duplicate criterion", `{"criteria":["group","group"],"resolutions":[]}`},
		{"bad resolution", `{"criteria":["group"],"resolutions":["720p","4K","p"]}`},
		{"cinema avoid", `{"criteria":[],"resolutions":[],"media":{"global":{"cinema":"avoid"}}}`},
		{"bad codec", `{"criteria":[],"resolutions":[],"media":{"global":{"codecs":["divx"]}}}`},
		{"bad bit depth in series", `{"criteria":[],"resolutions":[],"media":{"global":{},"series":{"3":{"bit_depths":[12]}}}}`},
		{"unknown criterion", `{"criteria":["age"],"resolutions":[]}`},
		{"capitalised criterion", `{"criteria":["Group"],"resolutions":[]}`},
		{"empty criterion", `{"criteria":[""],"resolutions":[]}`},
		{"unknown policy", `{"criteria":[],"resolutions":[],"media":{"global":{"dub":"hate"}}}`},
		{"capitalised policy in series", `{"criteria":[],"resolutions":[],"media":{"global":{},"series":{"1":{"sub":"Prefer"}}}}`},
		{"negative bit depth", `{"criteria":[],"resolutions":[],"media":{"global":{"bit_depths":[-8]}}}`},
		{"not json", `{"criteria":`},
		{"criteria not a list", `{"criteria":"group","resolutions":[]}`},
		{"criterion a number", `{"criteria":[1],"resolutions":[]}`},
		{"series key not a number", `{"criteria":[],"resolutions":[],"media":{"global":{},"series":{"abc":{}}}}`},
		{"a string", `"default"`},
		{"a list", `[]`},
	}
	for _, rk := range rankings {
		s = base()
		s.seedFirst = &tp
		s.rawRank = srStr(rk.raw)
		add("load with ranking "+rk.name, s, "load", tp)
	}
	// Locks (the engine's view: unlocked is no lock; case-insensitive).
	lockSets := []struct {
		name  string
		locks []srLock
	}{
		{"download lock", []srLock{{1, "Erai-raws", store.LockOriginDownload, 1764000000}}},
		{"manual lock other case", []srLock{{1, "subsplease", store.LockOriginManual, 1764000000}, {2, "JUDAS", store.LockOriginManual, 1764000000}}},
		{"unlocked", []srLock{{1, "", store.LockOriginUnlocked, 1764000000}, {2, "SubsPlease", store.LockOriginSchedule, 1764000000}}},
		{"inferred lock to an absent group", []srLock{{2, "Nobody", store.LockOriginInferred, 1764000000}}},
	}
	for _, ls := range lockSets {
		s = base()
		s.seedFirst = &tp
		s.locks = ls.locks
		add("load with "+ls.name, s, "load", tp)
	}
	return out
}

func srShuffled(r *rand.Rand, xs []string) []string {
	out := slices.Clone(xs)
	r.Shuffle(len(out), func(i, j int) { out[i], out[j] = out[j], out[i] })
	return out[:r.IntN(len(out)+1)]
}

var srGroupPool = []string{"SubsPlease", "Erai-raws", "ASW", "Judas", "subsplease", "LQ-Subs", "Tiny"}
var srResPool = []string{"2160p", "1080p", "720p", "480p"}
var srPolicyPool = []Policy{"", PolicyPrefer, PolicyAllow, PolicyAvoid, PolicyReject}

func srRandPrefs(r *rand.Rand) MediaPrefs {
	p := MediaPrefs{
		Sub: srPolicyPool[r.IntN(len(srPolicyPool))], Dual: srPolicyPool[r.IntN(len(srPolicyPool))],
		Dub: srPolicyPool[r.IntN(len(srPolicyPool))], Hardsub: srPolicyPool[r.IntN(len(srPolicyPool))],
	}
	if r.IntN(3) == 0 {
		p.Cinema = []Policy{PolicyAllow, PolicyReject}[r.IntN(2)]
	}
	switch r.IntN(3) {
	case 0:
		p.Codecs = []string{}
	case 1:
		p.Codecs = srShuffled(r, []string{"hevc", "avc", "av1"})
	}
	switch r.IntN(3) {
	case 0:
		p.BitDepths = []int{}
	case 1:
		p.BitDepths = []int{10, 8}[:1+r.IntN(2)]
	}
	switch r.IntN(3) {
	case 0:
		p.Sources = []string{}
	case 1:
		p.Sources = srShuffled(r, []string{"bd", "web", "dvd", "tv"})
	}
	return p
}

func srRandRanking(r *rand.Rand) *Ranking {
	crit := slices.Clone(allCriteria)
	r.Shuffle(len(crit), func(i, j int) { crit[i], crit[j] = crit[j], crit[i] })
	rk := Ranking{Criteria: crit[:r.IntN(len(crit)+1)], Resolutions: srShuffled(r, srResPool)}
	if r.IntN(2) == 0 {
		rk.Media = &MediaConfig{Global: srRandPrefs(r)}
		if r.IntN(2) == 0 {
			rk.Media.Series = map[int64]MediaPrefs{int64(1 + r.IntN(2)): srRandPrefs(r)}
		}
	}
	return &rk
}

func srGrid(t *testing.T) []srCase {
	r := rand.New(rand.NewPCG(38, 4))
	var out []srCase
	resChoices := [][]string{{"1080p", "720p"}, {"720p"}, nil, {"2160p", "1080p"}, {"480p", "1080p", "720p"}}
	for i := range 220 {
		s := srState{series: []int64{1, 2}}
		prefs := config.Preferences{Groups: srShuffled(r, srGroupPool), Resolution: resChoices[r.IntN(len(resChoices))]}
		if r.IntN(10) < 7 {
			p := prefs
			s.seedFirst = &p
		}
		for _, ur := range srUserRules {
			if r.IntN(4) == 0 {
				s.rules = append(s.rules, ur)
			}
		}
		if r.IntN(12) == 0 {
			s.rules = append(s.rules, srBadRules[r.IntN(len(srBadRules))])
		}
		if r.IntN(3) == 0 {
			s.global = srShuffled(r, srGroupPool)
		}
		if r.IntN(2) == 0 {
			s.perSeries = map[int64][]string{}
			for _, sid := range []int64{1, 2} {
				if r.IntN(2) == 0 {
					s.perSeries[sid] = srShuffled(r, srGroupPool)
				}
			}
		}
		switch x := r.IntN(10); {
		case x < 2: // as Seed left it, or none
		case x < 4:
			rk := DefaultRanking(resChoices[r.IntN(len(resChoices))])
			s.ranking = &rk
		default:
			s.ranking = srRandRanking(r)
		}
		lockGroups := []string{"SubsPlease", "erai-raws", "ASW", "Judas", "Nobody"}
		for _, sid := range []int64{1, 2} {
			at := int64(1764000000 + r.IntN(100000))
			switch r.IntN(6) {
			case 0:
				s.locks = append(s.locks, srLock{sid, lockGroups[r.IntN(len(lockGroups))], store.LockOriginDownload, at})
			case 1:
				s.locks = append(s.locks, srLock{sid, lockGroups[r.IntN(len(lockGroups))], store.LockOriginManual, at})
			case 2:
				s.locks = append(s.locks, srLock{sid, "", store.LockOriginUnlocked, at})
			case 3:
				s.locks = append(s.locks, srLock{sid, lockGroups[r.IntN(len(lockGroups))], store.LockOriginSchedule, at})
			}
		}
		for _, c := range srCands {
			if r.IntN(8) == 0 {
				sid := c.SeriesID
				if r.IntN(4) == 0 {
					sid = 3 - sid
				}
				s.blocked = append(s.blocked, srBlocked(sid, c.InfoHash, []string{"user", "link", "token:cli"}[r.IntN(3)], int64(1763000000+r.IntN(2000000))))
			}
		}
		out = append(out, srRun(t, fmt.Sprintf("grid load %03d", i), s, "load", prefs))
	}
	seededVals := []*string{nil, srStr("true"), srStr("false"), srStr("null")}
	for i := range 80 {
		s := srState{}
		if r.IntN(2) == 0 {
			s.series = []int64{1, 2}
		}
		prefs := config.Preferences{Groups: srShuffled(r, srGroupPool), Resolution: resChoices[r.IntN(len(resChoices))]}
		s.seeded = seededVals[r.IntN(len(seededVals))]
		for _, ur := range srUserRules {
			if r.IntN(5) == 0 {
				s.rules = append(s.rules, ur)
			}
		}
		if r.IntN(3) == 0 {
			s.global = srShuffled(r, srGroupPool)
		}
		if r.IntN(3) == 0 {
			s.perSeries = map[int64][]string{int64(1 + r.IntN(3)): srShuffled(r, srGroupPool)}
		}
		if r.IntN(3) == 0 {
			s.ranking = srRandRanking(r)
		}
		out = append(out, srRun(t, fmt.Sprintf("grid seed %03d", i), s, "seed", prefs))
	}
	return out
}

func TestWriteStoreRulesOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	cases := append(srNamed(t), srGrid(t)...)
	seen := map[string]bool{}
	for _, c := range cases {
		if seen[c.Name] {
			t.Fatalf("duplicate case name %q", c.Name)
		}
		seen[c.Name] = true
	}
	// One case per line keeps the file small and its diffs readable.
	var buf bytes.Buffer
	head, err := json.Marshal(map[string]any{"masked": []string{"settings.updated_at"}, "candidates": srCands})
	if err != nil {
		t.Fatal(err)
	}
	buf.Write(head[:len(head)-1])
	buf.WriteString(",\n\"cases\": [\n")
	for i, c := range cases {
		b, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		buf.Write(b)
		if i < len(cases)-1 {
			buf.WriteByte(',')
		}
		buf.WriteByte('\n')
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(path, buf.Bytes(), 0o644); err != nil {
		t.Fatal(err)
	}
}
