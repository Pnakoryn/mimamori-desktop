// SPDX-License-Identifier: GPL-3.0-or-later

package idmap

// Writes the Go oracle for mimamori-desktop's port of the store side of internal/idmap (#68,
// step 7): NewMapper and the Mapper's Resolve, ResolveLooked, Find and Expand over
// external_ids, id_conflicts, external_id_rejections and series, with the offline database
// given as TSV (ParseTSV) and anime-relations as text (relations.Parse, RelationsDB).
//
// Cases are the steps of mapper_test.go's scenarios (each step's seed is the store the
// steps before it left) and a generated grid. Every call runs in its own WithTx, as the Go
// tests do; a failing call rolls back. Store oracle shape (testdata/go-oracle/README.md).
// Nothing is masked: Go writes the wall clock into series.updated_at,
// external_ids.updated_at, external_id_rejections.created_at and id_conflicts.created_at and
// updated_at; every such value written during the call is pinned to the case's call.now
// (and seeds to siSeedAt), so a port that takes now must write exactly call.now.
// Needs storedump_oracle_test.go next to it (package idmap). Run:
// ORACLE_OUT=/path/store_idmap.json go test ./internal/idmap -run TestWriteStoreIdmapOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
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

func init() {
	// The two Go tables the desktop schema adds in the step-7 idmap packet.
	sdTables = append(sdTables, "id_conflicts", "external_id_rejections")
}

// siSeedAt is the clock value of seeded rows; siNow the first call's now (2026-10-11T12:00Z).
const (
	siSeedAt = 1767225600
	siNow    = 1791720000
)

// siClocked are the wall-clock columns pinned after every write.
var siClocked = [][2]string{{"series", "updated_at"}, {"external_ids", "updated_at"},
	{"external_id_rejections", "created_at"}, {"id_conflicts", "created_at"}, {"id_conflicts", "updated_at"}}

type siCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want siWant             `json:"want"`
}

type siWant struct {
	Result any `json:"result"`
	// Error is Go's text; ErrorKind is "exact": the port's text must equal it.
	Error     string             `json:"error,omitempty"`
	ErrorKind string             `json:"error_kind,omitempty"`
	Tables    map[string][]sdRow `json:"tables"`
}

// siCall is one Mapper call.
type siCall struct {
	fn        string // resolve, resolve_looked, find, expand
	primary   string
	own       []string
	source    string
	media     string
	ids       []string
	looked    string
	offline   *string // TSV for ParseTSV; nil: no offline database
	relations *string // anime-relations text; nil: none
}

func siIDs(ss []string) provider.IDs {
	var out provider.IDs
	for _, s := range ss {
		out = append(out, ioExt(s))
	}
	return out
}

func siStrs(ss []string) []string {
	if ss == nil {
		return []string{}
	}
	return ss
}

func (c siCall) json(now int64) map[string]any {
	m := map[string]any{"fn": c.fn, "primary": c.primary, "own": siStrs(c.own), "source": c.source,
		"offline": c.offline, "relations": c.relations, "now": now}
	if c.fn == "resolve_looked" {
		m["media"], m["ids"], m["looked_source"] = c.media, siStrs(c.ids), c.looked
	}
	return m
}

func siConflict(c store.IDConflict) map[string]any {
	return map[string]any{"id": c.ID, "kind": string(c.Kind), "namespace": c.Namespace, "external_id": c.ExternalID,
		"series_id": c.SeriesID, "other_series_id": c.OtherSeriesID, "other_id": c.OtherID, "source": c.Source,
		"hold": c.Hold, "detail": c.Detail, "status": string(c.Status), "resolution": c.Resolution,
		"created_at": c.CreatedAt.Unix(), "updated_at": c.UpdatedAt.Unix()}
}

// run makes the call in its own transaction and pins the clock columns it wrote to now.
func (c siCall) run(t *testing.T, st *store.Store, dir string, now int64) siWant {
	t.Helper()
	ctx := context.Background()
	var offline, rel *DB
	if c.offline != nil {
		db, err := ParseTSV(strings.NewReader(*c.offline))
		if err != nil {
			t.Fatalf("offline: %v", err)
		}
		offline = db
	}
	if c.relations != nil {
		tab, err := relations.Parse(strings.NewReader(*c.relations))
		if err != nil {
			t.Fatalf("relations: %v", err)
		}
		rel = RelationsDB(tab)
	}
	var w siWant
	start := time.Now().Unix()
	err := st.WithTx(ctx, func(tx *store.Tx) error {
		m, err := NewMapper(ctx, tx, offline, rel)
		if err != nil {
			return err
		}
		switch c.fn {
		case "resolve", "resolve_looked":
			var out Outcome
			if c.fn == "resolve" {
				out, err = m.Resolve(ctx, ioExt(c.primary), siIDs(c.own), c.source)
			} else {
				out, err = m.ResolveLooked(ctx, ioExt(c.primary), siIDs(c.own), c.source, ioExt(c.media),
					siIDs(c.ids), c.looked)
			}
			if err != nil {
				return err
			}
			cs := []map[string]any{}
			for _, x := range out.Conflicts {
				cs = append(cs, siConflict(x))
			}
			w.Result = map[string]any{"series_id": out.SeriesID, "created": out.Created, "conflicts": cs}
		case "find":
			sid, err := m.Find(ctx, ioExt(c.primary), siIDs(c.own), c.source)
			if err != nil {
				return err
			}
			w.Result = sid
		case "expand":
			w.Result = ioIDs(m.Expand(ioExt(c.primary), siIDs(c.own)))
		default:
			t.Fatalf("unknown fn %s", c.fn)
		}
		return nil
	})
	end := time.Now().Unix()
	if err != nil {
		w.Result = nil
		w.Error = err.Error()
		w.ErrorKind = "exact"
	}
	siPin(t, dir, start, end, now)
	// A conflict in the result carries the wall clock too.
	if r, ok := w.Result.(map[string]any); ok {
		for _, x := range r["conflicts"].([]map[string]any) {
			for _, k := range []string{"created_at", "updated_at"} {
				if v := x[k].(int64); v >= start && v <= end {
					x[k] = now
				}
			}
		}
	}
	return w
}

// siPin sets the clock columns holding a value in [start, end] to now.
func siPin(t *testing.T, dir string, start, end, now int64) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	for _, tc := range siClocked {
		q := fmt.Sprintf("UPDATE %s SET %s = ? WHERE %s BETWEEN ? AND ?", tc[0], tc[1], tc[1])
		if _, err := db.ExecContext(context.Background(), q, now, start, end); err != nil {
			t.Fatal(err)
		}
	}
}

// ---- worlds ----

type siExt struct {
	id     string
	series int64
	source string
	entry  bool
}

type siConf struct {
	kind          store.ConflictKind
	id            string
	series, other int64
	otherID       string
	source        string
	hold          bool
	status        store.ConflictStatus
}

type siWorld struct {
	series     []int64
	ids        []siExt
	rejections []siExt
	conflicts  []siConf
}

func (w siWorld) build(t *testing.T) (*store.Store, string) {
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
	start := time.Now().Unix()
	for _, id := range w.series {
		must(st.UpsertSeries(ctx, store.Series{ID: id, TitleRomaji: "Series " + strconv.FormatInt(id, 10), Monitored: true}))
	}
	for _, e := range w.ids {
		x := ioExt(e.id)
		must(st.PutExternalID(ctx, store.ExternalID{Namespace: string(x.Namespace), ID: x.ID, SeriesID: e.series,
			Source: e.source, Entry: e.entry}))
	}
	for _, e := range w.rejections {
		x := ioExt(e.id)
		must(st.RejectExternalID(ctx, string(x.Namespace), x.ID, e.series))
	}
	for _, c := range w.conflicts {
		x := ioExt(c.id)
		rec, err := st.RecordIDConflict(ctx, store.IDConflict{Kind: c.kind, Namespace: string(x.Namespace),
			ExternalID: x.ID, SeriesID: c.series, OtherSeriesID: c.other, OtherID: c.otherID, Source: c.source,
			Hold: c.hold, Detail: "seeded"})
		must(err)
		if c.status != store.ConflictOpen {
			must(st.SetIDConflictStatus(ctx, rec.ID, c.status, "seeded "+string(c.status)))
		}
	}
	siPin(t, dir, start, time.Now().Unix(), siSeedAt)
	return st, dir
}

// ---- scenarios: the steps of mapper_test.go ----

// siStep is a call (recorded as a case) or, with fn "", a store change between calls.
type siStep struct {
	call   siCall
	change func(ctx context.Context, st *store.Store) error
}

func siStrp(s string) *string { return &s }

// siTestOffline is mapper_test.go's newWorld offline database as TSV.
var siTestOffline = siStrp("# updated: test\n154587\t52991\t46474\t17617\n182255\t59978\t49240\t\n21\t21\t12\t\n500\t600\t\t\n")

func siR(list, primary string, own ...string) siStep {
	return siStep{call: siCall{fn: "resolve", primary: primary, own: own, source: ListSource(list), offline: siTestOffline}}
}

// noOff drops the offline database (w.offline = nil in the Go test).
func noOff(s siStep) siStep { s.call.offline = nil; return s }

func withRel(s siStep, rel string) siStep { s.call.relations = &rel; return s }

type siScenario struct {
	name  string
	steps []siStep
}

func siScenarios() []siScenario {
	rel := "::rules\n- 10|20|30:1-12 -> 11|21|31:1-12\n"
	looked := func(primary, media string, mids ...string) siStep {
		return siStep{call: siCall{fn: "resolve_looked", primary: primary, own: []string{primary},
			source: ListSource("mal"), media: media, ids: mids, looked: MetadataSource("anilist")}}
	}
	find := func(primary, source string, offline *string) siStep {
		return siStep{call: siCall{fn: "find", primary: primary, source: source, offline: offline}}
	}
	expand := func(primary string, own ...string) siStep {
		return siStep{call: siCall{fn: "expand", primary: primary, own: own, offline: siTestOffline}}
	}
	change := func(f func(ctx context.Context, st *store.Store) error) siStep { return siStep{change: f} }
	return []siScenario{
		{"TestSameShowFromTwoListsIsOneSeries", []siStep{
			siR("anilist", "anilist:154587", "mal:52991"), siR("mal", "mal:52991"), siR("kitsu", "kitsu:46474"),
			siR("mal", "mal:59978"), siR("anilist", "anilist:182255", "mal:59978")}},
		{"TestMappingWithoutTheOfflineDatabase", []siStep{
			noOff(siR("mal", "mal:52991")), noOff(siR("anilist", "anilist:154587", "mal:52991"))}},
		{"TestAnimeRelationsCrossReferences", []siStep{
			withRel(noOff(siR("anilist", "anilist:31")), rel), withRel(noOff(siR("mal", "mal:11")), rel)}},
		{"TestTwoAniListEntriesSharingAMALIDAreReportedNotHeld", []siStep{
			noOff(siR("anilist", "anilist:100", "mal:777")), noOff(siR("anilist", "anilist:101", "mal:777")),
			noOff(siR("anilist", "anilist:101", "mal:777"))}},
		{"TestAListEntryClaimingAnotherListsEntryHoldsBoth", []siStep{
			noOff(siR("kitsu", "kitsu:1", "anilist:154587")), noOff(siR("kitsu", "kitsu:2", "anilist:154587")),
			noOff(siR("anilist", "anilist:154587")), noOff(siR("kitsu", "kitsu:3", "anilist:154587"))}},
		{"TestOwnCrossReferenceOfAnotherSeriesEntryHolds", []siStep{
			noOff(siR("anilist", "anilist:154587")), noOff(siR("mal", "mal:52991")),
			noOff(siR("mal", "mal:52991", "anilist:154587")),
			change(func(ctx context.Context, st *store.Store) error {
				return st.WithTx(ctx, func(tx *store.Tx) error { return tx.MergeSeries(ctx, 154587, store.FirstAllocatedID) })
			}),
			noOff(siR("mal", "mal:52991", "anilist:154587"))}},
		{"TestProviderOverrulesOfflineDatabase", []siStep{
			siR("anilist", "anilist:500"), siR("anilist", "anilist:500", "mal:601"), siR("anilist", "anilist:500", "mal:601")}},
		{"TestDetachedIDGetsItsOwnSeries", []siStep{
			noOff(siR("anilist", "anilist:154587", "mal:52991")),
			change(func(ctx context.Context, st *store.Store) error {
				if err := st.DeleteExternalID(ctx, "mal", "52991"); err != nil {
					return err
				}
				return st.RejectExternalID(ctx, "mal", "52991", 154587)
			}),
			noOff(siR("mal", "mal:52991", "anilist:154587")), noOff(siR("anilist", "anilist:154587", "mal:52991"))}},
		{"TestFindAndExpand", []siStep{
			siR("anilist", "anilist:154587"), find("kitsu:46474", ListSource("kitsu"), siTestOffline),
			find("kitsu:1", "", siTestOffline), expand("mal:21")}},
		{"TestLookedUpMedia", []siStep{
			noOff(siR("anilist", "anilist:154587", "mal:52991")), noOff(siR("mal", "mal:52991")),
			looked("mal:1", "anilist:154587", "anilist:154587", "anidb:5"),
			looked("mal:2", "anilist:7", "anilist:7", "anidb:5")}},
		{"conflict status: resolved reopens, dismissed stays", []siStep{
			noOff(siR("anilist", "anilist:100", "mal:777")), noOff(siR("anilist", "anilist:101", "mal:777")),
			change(func(ctx context.Context, st *store.Store) error {
				return st.SetIDConflictStatus(ctx, 1, store.ConflictResolved, "kept apart")
			}),
			noOff(siR("anilist", "anilist:101", "mal:777")),
			change(func(ctx context.Context, st *store.Store) error {
				return st.SetIDConflictStatus(ctx, 1, store.ConflictDismissed, "not a duplicate")
			}),
			noOff(siR("anilist", "anilist:101", "mal:777"))}},
		{"errors", []siStep{
			{call: siCall{fn: "resolve", primary: ":5", source: ListSource("x")}},
			{call: siCall{fn: "resolve", primary: "anilist:", source: ListSource("x")}},
			siR("anilist", "anilist:1", "mal:2"),
			{call: siCall{fn: "resolve", primary: "anilist:1", own: []string{":9"}, source: ListSource("x")}},
			{call: siCall{fn: "find", primary: ":5", source: ListSource("x")}},
			{call: siCall{fn: "expand", primary: ":5", own: []string{"mal:", "mal:3"}}},
			{call: siCall{fn: "resolve", primary: "anilist:abc", source: ListSource("x")}},
			{call: siCall{fn: "resolve", primary: "anilist:1000000005", source: ListSource("x")}},
			{call: siCall{fn: "resolve", primary: "mal:9", own: []string{"anilist:1000000001"}, source: ListSource("x")}},
		}},
	}
}

// ---- grid ----

var siPool = []string{"anilist:1", "anilist:2", "anilist:3", "anilist:100", "anilist:154587", "mal:1", "mal:2", "mal:3",
	"mal:52991", "kitsu:1", "kitsu:2", "kitsu:46474", "anidb:1", "anidb:2"}

var siSources = []string{"list:anilist", "list:mal", "list:kitsu", "metadata:anilist", "anime-relations", "offline-db", "user"}

func siPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func siRandWorld(r *rand.Rand) siWorld {
	var w siWorld
	for _, id := range []int64{1, 2, 3, 100, 154587, store.FirstAllocatedID} {
		if r.IntN(2) == 0 {
			w.series = append(w.series, id)
		}
	}
	if len(w.series) == 0 {
		return w
	}
	used := map[string]bool{}
	for range r.IntN(13) {
		id := siPick(r, siPool)
		if used[id] {
			continue
		}
		used[id] = true
		src := siPick(r, siSources)
		w.ids = append(w.ids, siExt{id: id, series: siPick(r, w.series), source: src,
			entry: strings.HasPrefix(src, "list:") && r.IntN(3) > 0})
	}
	for range r.IntN(3) {
		w.rejections = append(w.rejections, siExt{id: siPick(r, siPool), series: siPick(r, w.series)})
	}
	for range r.IntN(3) {
		c := siConf{kind: siPick(r, []store.ConflictKind{store.ConflictTaken, store.ConflictDiffers}), id: siPick(r, siPool),
			series: siPick(r, w.series), source: siPick(r, siSources), hold: r.IntN(2) == 0,
			status: siPick(r, []store.ConflictStatus{store.ConflictOpen, store.ConflictResolved, store.ConflictDismissed})}
		if c.kind == store.ConflictTaken {
			c.other = siPick(r, w.series)
		} else {
			c.otherID = strconv.Itoa(r.IntN(5))
		}
		w.conflicts = append(w.conflicts, c)
	}
	return w
}

func siRandOffline(r *rand.Rand) *string {
	if r.IntN(3) == 0 {
		return nil
	}
	var b strings.Builder
	b.WriteString("# updated: grid\n")
	for range r.IntN(5) {
		cols := make([]string, 4)
		for i, ns := range []string{"anilist", "mal", "kitsu", "anidb"} {
			if r.IntN(2) == 0 {
				var ids []string
				for _, p := range siPool {
					if strings.HasPrefix(p, ns+":") {
						ids = append(ids, strings.TrimPrefix(p, ns+":"))
					}
				}
				cols[i] = siPick(r, ids)
			}
		}
		b.WriteString(strings.Join(cols, "\t") + "\n")
	}
	out := b.String()
	return &out
}

func siRandRelations(r *rand.Rand) *string {
	if r.IntN(4) > 0 {
		return nil
	}
	side := func() string {
		return siPick(r, []string{"1", "2", "?", "52991"}) + "|" + siPick(r, []string{"1", "2", "46474", "?"}) + "|" +
			siPick(r, []string{"1", "2", "3", "154587", "?"})
	}
	s := "::rules\n- " + side() + ":1-12 -> " + side() + ":1-12\n"
	return &s
}

func siRandCall(r *rand.Rand) siCall {
	c := siCall{primary: siPick(r, siPool), source: siPick(r, []string{"list:anilist", "list:mal", "list:kitsu",
		"metadata:anilist", "user", "anime-relations", "offline-db", ""}), offline: siRandOffline(r),
		relations: siRandRelations(r)}
	for range r.IntN(4) {
		c.own = append(c.own, siPick(r, siPool))
	}
	switch k := r.IntN(20); {
	case k < 12:
		c.fn = "resolve"
	case k < 15:
		c.fn = "resolve_looked"
		c.media = siPick(r, siPool)
		c.ids = []string{c.media}
		for range r.IntN(3) {
			c.ids = append(c.ids, siPick(r, siPool))
		}
		c.looked = siPick(r, []string{"metadata:anilist", "metadata:kitsu"})
	case k < 18:
		c.fn = "find"
	default:
		c.fn = "expand"
	}
	return c
}

// ---- the oracle ----

func TestWriteStoreIdmapOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var cases []siCase
	ctx := context.Background()
	add := func(name string, st *store.Store, dir string, c siCall, now int64) {
		t.Helper()
		seed := sdDump(t, dir)
		want := c.run(t, st, dir, now)
		want.Tables = sdChanged(t, seed, sdDump(t, dir))
		if want.Error != "" && len(want.Tables) > 0 {
			t.Fatalf("%s: a failed call changed %v", name, want.Tables)
		}
		cases = append(cases, siCase{Name: name, Seed: seed, Call: c.json(now), Want: want})
	}
	for _, sc := range siScenarios() {
		st, dir := siWorld{}.build(t)
		for i, step := range sc.steps {
			now := int64(siNow + 60*i)
			if step.change != nil {
				start := time.Now().Unix()
				if err := step.change(ctx, st); err != nil {
					t.Fatalf("%s step %d: %v", sc.name, i, err)
				}
				siPin(t, dir, start, time.Now().Unix(), now)
				continue
			}
			add(fmt.Sprintf("%s/%d-%s", sc.name, i, step.call.fn), st, dir, step.call, now)
		}
	}
	r := rand.New(rand.NewPCG(68, 7))
	for i := range 400 {
		st, dir := siRandWorld(r).build(t)
		c := siRandCall(r)
		add(fmt.Sprintf("grid/%03d-%s", i, c.fn), st, dir, c, siNow+int64(i))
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
	counts := map[string]int{}
	for _, c := range cases {
		k := c.Call["fn"].(string)
		if c.Want.Error != "" {
			k += " error"
		}
		counts[k]++
	}
	t.Logf("%d cases: %v", len(cases), counts)
}
