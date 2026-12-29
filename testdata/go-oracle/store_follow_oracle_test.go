// SPDX-License-Identifier: GPL-3.0-or-later

package follow

// Writes the Go oracle for mimamori-desktop's port of internal/follow (#68, step 7):
// Service.Follow, AddLibrary and Unfollow with one AniList account. CheckNow and Next are not
// ported: they stay nil. The service gets what the web server gives it (internal/web
// settingsWriter): a settings.Writer over the store and config.Defaults(), whose Effective is
// settings.Effective with a broken stored row ignored. Lists is a listsync.Syncer of the
// account (animelisttest.Fake renamed "anilist", recording what it receives) and, for
// AddLibrary, metadatatest.Fake as the metadata provider (renamed "anilist" too).
//
// Follow computes the wanted episodes with time.Now (follow.go:113): every successful case
// is checked against the same calculation at fwNow, and the generator fails when the two
// differ, so the recorded wanted_count and wanted are those of call.now.
//
// Needs storedump_oracle_test.go next to it (package follow). Run:
// ORACLE_OUT=/path/store_follow.json go test ./internal/follow -run TestWriteStoreFollowOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/animelist"
	"github.com/Pnakoryn/mimamori/internal/animelist/animelisttest"
	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/listsync"
	"github.com/Pnakoryn/mimamori/internal/metadata"
	"github.com/Pnakoryn/mimamori/internal/metadata/metadatatest"
	"github.com/Pnakoryn/mimamori/internal/provider"
	"github.com/Pnakoryn/mimamori/internal/settings"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
	"github.com/Pnakoryn/mimamori/internal/wanted"
)

func init() {
	for _, t := range []string{"series_list_entries", "id_conflicts", "external_id_rejections"} {
		if !slices.Contains(sdTables, t) {
			sdTables = append(sdTables, t)
		}
	}
}

var fwNow = time.Date(2026, 10, 11, 12, 0, 0, 0, time.UTC)

const fwPinned = 1767225600

const fwAccount = "anilist"

var fwMasked = []string{
	"series.updated_at", "series_list_entries.updated_at", "external_ids.updated_at",
	"id_conflicts.created_at", "id_conflicts.updated_at", "external_id_rejections.created_at",
	"settings.updated_at", "series_gates.updated_at",
}

// ---- encodings (the shapes of store_listsync.json) ----

type fwExtID struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

func fwID(e provider.ExternalID) fwExtID { return fwExtID{string(e.Namespace), e.ID} }

func fwIDs(ids provider.IDs) []fwExtID {
	out := []fwExtID{}
	for _, e := range ids {
		out = append(out, fwID(e))
	}
	return out
}

func fwMedia(m *metadata.Media) any {
	if m == nil {
		return nil
	}
	titles := []map[string]any{}
	for _, t := range m.Titles {
		titles = append(titles, map[string]any{"text": t.Text, "kind": string(t.Kind)})
	}
	rels := []map[string]any{}
	for _, r := range m.Relations {
		rels = append(rels, map[string]any{"type": string(r.Type), "target": fwID(r.Target)})
	}
	var next any
	if a := m.NextAiring; a != nil {
		var at any
		if !a.At.IsZero() {
			at = a.At.Unix()
		}
		next = map[string]any{"episode": a.Episode, "at_unix": at}
	}
	return map[string]any{"id": fwID(m.ID), "ids": fwIDs(m.IDs), "titles": titles,
		"format": string(m.Format), "status": string(m.Status), "episodes": m.Episodes,
		"next_airing": next, "year": m.Year, "relations": rels, "cover": m.Cover}
}

func fwEntries(es []animelist.Entry) []map[string]any {
	out := []map[string]any{}
	for _, e := range es {
		out = append(out, map[string]any{"id": fwID(e.ID), "ids": fwIDs(e.IDs), "status": string(e.Status),
			"progress": e.Progress, "media": fwMedia(e.Media)})
	}
	return out
}

func fwStatuses(ss []animelist.Status) []string {
	out := []string{}
	for _, s := range ss {
		out = append(out, string(s))
	}
	return out
}

// ---- fakes ----

type fwList struct {
	*animelisttest.Fake
	saveErr   error
	deleteErr error
	calls     []map[string]any
}

func (l *fwList) Name() string { return fwAccount }

func (l *fwList) List(ctx context.Context, statuses []animelist.Status) ([]animelist.Entry, error) {
	l.calls = append(l.calls, map[string]any{"op": "list", "statuses": fwStatuses(statuses)})
	return l.Fake.List(ctx, statuses)
}

func (l *fwList) Viewer(ctx context.Context) (animelist.Account, error) {
	l.calls = append(l.calls, map[string]any{"op": "viewer"})
	return l.Fake.Viewer(ctx)
}

func (l *fwList) SaveEntry(ctx context.Context, id provider.ExternalID, u animelist.EntryUpdate) (animelist.Entry, error) {
	l.calls = append(l.calls, map[string]any{"op": "save_entry", "id": fwID(id), "status": string(u.Status),
		"progress": u.Progress})
	if l.saveErr != nil {
		return animelist.Entry{}, l.saveErr
	}
	return l.Fake.SaveEntry(ctx, id, u)
}

func (l *fwList) DeleteEntry(ctx context.Context, id provider.ExternalID) error {
	l.calls = append(l.calls, map[string]any{"op": "delete_entry", "id": fwID(id)})
	if l.deleteErr != nil {
		return l.deleteErr
	}
	return l.Fake.DeleteEntry(ctx, id)
}

func (l *fwList) after(t *testing.T) []map[string]any {
	t.Helper()
	es, err := l.Fake.List(context.Background(), nil)
	if err != nil {
		t.Fatal(err)
	}
	out := []map[string]any{}
	for _, e := range es {
		out = append(out, map[string]any{"id": fwID(e.ID), "status": string(e.Status), "progress": e.Progress})
	}
	return out
}

type fwMeta struct {
	*metadatatest.Fake
	calls [][]fwExtID
}

func (m *fwMeta) Name() string { return fwAccount }

func (m *fwMeta) Lookup(ctx context.Context, ids []provider.ExternalID) ([]metadata.Media, error) {
	m.calls = append(m.calls, fwIDs(ids))
	return m.Fake.Lookup(ctx, ids)
}

// ---- world ----

type fwWorld struct {
	prior       []animelist.Entry
	priorMon    []animelist.Status
	library     []metadata.Media
	bare        []store.Series
	unmon       []int64
	seriesGates map[int64]string
	settings    map[string]string // raw JSON
}

func (w fwWorld) build(t *testing.T) (*store.Store, string) {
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
	for _, s := range w.bare {
		must(st.UpsertSeries(ctx, s))
	}
	if len(w.prior) > 0 {
		_, err := listsync.Apply(ctx, st, listsync.Mapping{}, "", listsync.Batch{Instance: fwAccount,
			Entries: w.prior, Monitored: w.priorMon})
		must(err)
	}
	if len(w.library) > 0 {
		s := &listsync.Syncer{Metadata: []metadata.Provider{&fwMeta{Fake: metadatatest.NewFake(w.library...)}}}
		for _, m := range w.library {
			_, err := s.AddToCatalog(ctx, st, m.ID)
			must(err)
		}
	}
	for _, id := range w.unmon {
		must(st.SetSeriesMonitored(ctx, id, false))
	}
	for _, id := range slices.Sorted(maps.Keys(w.seriesGates)) {
		must(st.SetSeriesGates(ctx, id, []byte(w.seriesGates[id])))
	}
	for _, k := range slices.Sorted(maps.Keys(w.settings)) {
		must(st.SetSettingJSON(ctx, k, json.RawMessage(w.settings[k])))
	}
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	must(err)
	defer func() { _ = db.Close() }()
	for _, q := range []string{
		`UPDATE series SET updated_at = ?1`, `UPDATE series_list_entries SET updated_at = ?1`,
		`UPDATE external_ids SET updated_at = ?1`, `UPDATE id_conflicts SET created_at = ?1, updated_at = ?1`,
		`UPDATE settings SET updated_at = ?1`, `UPDATE series_gates SET updated_at = ?1`,
	} {
		_, err := db.ExecContext(ctx, q, fwPinned)
		must(err)
	}
	return st, dir
}

// ---- calls ----

type fwCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want fwWant             `json:"want"`
}

// fwWant: error is Go's exact text; invalid, no_lists, refused, list_site and not_found say
// which it matches (*InvalidError, ErrNoLists, listsync.ErrRefused, listsync.ErrListSite,
// provider.ErrNotFound).
type fwWant struct {
	Result        any                `json:"result"`
	Error         string             `json:"error,omitempty"`
	Invalid       bool               `json:"invalid,omitempty"`
	NoLists       bool               `json:"no_lists,omitempty"`
	Refused       bool               `json:"refused,omitempty"`
	ListSite      bool               `json:"list_site,omitempty"`
	NotFound      bool               `json:"not_found,omitempty"`
	Calls         []map[string]any   `json:"calls"`
	ListAfter     []map[string]any   `json:"list_after"`
	MetadataCalls [][]fwExtID        `json:"metadata_calls,omitempty"`
	Tables        map[string][]sdRow `json:"tables"`
}

func (w *fwWant) setError(err error) {
	if err == nil {
		return
	}
	w.Error = err.Error()
	var inv *InvalidError
	w.Invalid = errors.As(err, &inv)
	w.NoLists = errors.Is(err, ErrNoLists)
	w.Refused = errors.Is(err, listsync.ErrRefused)
	w.ListSite = errors.Is(err, listsync.ErrListSite)
	w.NotFound = errors.Is(err, provider.ErrNotFound)
}

type fwCall struct {
	fn        string
	noLists   bool
	entries   []animelist.Entry // the account's list before the call
	statuses  []animelist.Status
	saveErr   string
	deleteErr string
	meta      []metadata.Media // add_library: the metadata provider's media
	metaDown  bool
	follow    Request
	anilistID int64 // add_library
	series    int64 // unfollow
	unfollow  UnfollowRequest
}

func fwErr(s string) error {
	if s == "" {
		return nil
	}
	return errors.New(s)
}

func (c fwCall) run(t *testing.T, st *store.Store) (map[string]any, fwWant) {
	t.Helper()
	ctx := context.Background()
	call := map[string]any{"fn": c.fn, "now": fwNow.Unix()}
	var want fwWant
	base := config.Defaults()
	effective := func(ctx context.Context) *config.Config {
		cfg, _ := settings.Effective(ctx, st, &base) // a broken stored row is ignored, as the web server does
		return cfg
	}
	gb, err := json.Marshal(effective(ctx).Gates)
	if err != nil {
		t.Fatal(err)
	}
	call["base"] = json.RawMessage(gb)
	svc := &Service{Store: st, Settings: &settings.Writer{Store: st, Base: &base, Effective: effective}}
	var rec *fwList
	var meta *fwMeta
	if !c.noLists {
		f := animelisttest.NewFake(animelist.Account{ID: "1", Name: "tester"}, c.entries...)
		f.AddMedia(fwPool()...)
		rec = &fwList{Fake: f, saveErr: fwErr(c.saveErr), deleteErr: fwErr(c.deleteErr)}
		svc.Lists = &listsync.Syncer{Lists: []listsync.List{{Provider: rec, Statuses: c.statuses}}}
		known := []any{}
		for _, m := range fwPool() {
			known = append(known, fwMedia(&m))
		}
		call["list"] = map[string]any{"name": fwAccount, "entries": fwEntries(c.entries), "known": known,
			"statuses": fwStatuses(c.statuses), "save_error": c.saveErr, "delete_error": c.deleteErr}
		if c.fn == "add_library" {
			meta = &fwMeta{Fake: metadatatest.NewFake(c.meta...)}
			meta.SetUnavailable(c.metaDown)
			svc.Lists.Metadata = []metadata.Provider{meta}
			media := []any{}
			for i := range c.meta {
				media = append(media, fwMedia(&c.meta[i]))
			}
			call["metadata"] = map[string]any{"name": fwAccount, "media": media, "unavailable": c.metaDown}
		}
	}
	switch c.fn {
	case "follow":
		in := c.follow
		call["request"] = map[string]any{"anilist_id": in.AnilistID, "external_id": fwID(in.ExternalID),
			"series_id": in.SeriesID, "status": in.Status, "download": in.Download}
		res, err := svc.Follow(ctx, in)
		want.setError(err)
		if err == nil {
			want.Result = map[string]any{"series_id": res.SeriesID, "series_title": res.SeriesTitle,
				"account": res.Account, "status": string(res.Status), "added": res.Added, "monitored": res.Monitored,
				"wanted_count": res.WantedCount, "wanted": res.Wanted}
			calc := wanted.New(st, nil)
			calc.SetNow(func() time.Time { return fwNow })
			calc.SetGates(effective(ctx).Gates)
			wr, err := calc.Series(ctx, res.SeriesID)
			if err != nil { // Follow leaves both empty when the calculation fails
				wr = wanted.Result{}
			}
			if len(wr.Wanted) != res.WantedCount || wr.WantedRanges() != res.Wanted {
				t.Fatalf("Follow's wanted (%d, %q) is not the one at %s (%d, %q, %v): the wall clock changed it",
					res.WantedCount, res.Wanted, fwNow, len(wr.Wanted), wr.WantedRanges(), err)
			}
		}
	case "add_library":
		call["anilist_id"] = c.anilistID
		res, err := svc.AddLibrary(ctx, c.anilistID)
		want.setError(err)
		if err == nil {
			want.Result = map[string]any{"series_id": res.SeriesID, "series_title": res.SeriesTitle, "added": res.Added}
		}
	case "unfollow":
		in := c.unfollow
		call["series_id"] = c.series
		call["request"] = map[string]any{"how": in.How, "confirm": in.Confirm}
		res, err := svc.Unfollow(ctx, c.series, in)
		want.setError(err)
		if err == nil {
			wantedBy := res.WantedBy
			if wantedBy == nil {
				wantedBy = []string{}
			}
			want.Result = map[string]any{"series_id": res.SeriesID, "series_title": res.SeriesTitle,
				"account": res.Account, "status": string(res.Status), "wanted_by": wantedBy, "monitored": res.Monitored}
		}
	default:
		t.Fatalf("unknown fn %s", c.fn)
	}
	want.Calls, want.ListAfter = []map[string]any{}, []map[string]any{}
	if rec != nil {
		want.Calls = append(want.Calls, rec.calls...)
		want.ListAfter = rec.after(t)
	}
	if meta != nil {
		want.MetadataCalls = meta.calls
		if want.MetadataCalls == nil {
			want.MetadataCalls = [][]fwExtID{}
		}
	}
	return call, want
}

func TestWriteStoreFollowOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var cases []fwCase
	add := func(name string, w fwWorld, c fwCall) {
		t.Helper()
		st, dir := w.build(t)
		seed := sdDump(t, dir)
		call, want := c.run(t, st)
		want.Tables = sdChanged(t, seed, sdDump(t, dir))
		for tbl, rows := range want.Tables {
			for _, m := range fwMasked {
				if mt, col, _ := strings.Cut(m, "."); mt == tbl {
					for _, r := range rows {
						if _, ok := r[col]; ok {
							r[col] = nil
						}
					}
				}
			}
		}
		cases = append(cases, fwCase{Name: name, Seed: seed, Call: call, Want: want})
	}
	for _, sc := range fwScenarios() {
		add(sc.name, sc.world, sc.call)
	}
	r := rand.New(rand.NewPCG(68, 33))
	for i := range 70 {
		w, c := fwRandFollow(r)
		add(fmt.Sprintf("grid-follow/%03d", i), w, c)
	}
	for i := range 50 {
		w, c := fwRandUnfollow(r)
		add(fmt.Sprintf("grid-unfollow/%03d", i), w, c)
	}
	for i := range 30 {
		w, c := fwRandLibrary(r)
		add(fmt.Sprintf("grid-add_library/%03d", i), w, c)
	}

	var buf strings.Builder
	m, err := json.Marshal(fwMasked)
	if err != nil {
		t.Fatal(err)
	}
	buf.WriteString(`{"masked": ` + string(m) + `,` + "\n" + `"cases": [` + "\n")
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
	t.Logf("%d cases", len(cases))
}

// ---- media ----

func fwAL(id int64) provider.ExternalID {
	return provider.ExternalID{Namespace: provider.NSAniList, ID: fmt.Sprint(id)}
}

// fwPool is metadatatest.Sample and two made-up shows: 3000 without titles but a native one
// (the series title falls back), 3001 airing with an English title only.
func fwPool() []metadata.Media {
	return append(metadatatest.Sample(),
		metadata.Media{ID: fwAL(3000), IDs: provider.IDs{fwAL(3000)}, Format: metadata.FormatOVA,
			Status: metadata.StatusFinished, Episodes: 2, Year: 2020,
			Titles: []metadata.Title{{Text: "ショー", Kind: metadata.TitleNative}}},
		metadata.Media{ID: fwAL(3001), IDs: provider.IDs{fwAL(3001), {Namespace: provider.NSMAL, ID: "9001"}},
			Format: metadata.FormatTV, Status: metadata.StatusReleasing, Episodes: 12, Year: 2026,
			NextAiring: &metadata.Airing{Episode: 4, At: time.Unix(1_760_500_000, 0)},
			Titles:     []metadata.Title{{Text: "English Only", Kind: metadata.TitleEnglish}}})
}

func fwMediaOf(id int64) metadata.Media {
	for _, m := range fwPool() {
		if m.ID == fwAL(id) {
			return m
		}
	}
	panic(fmt.Sprintf("no media %d", id))
}

func fwOn(m metadata.Media, status animelist.Status, progress int) animelist.Entry {
	return animelist.Entry{ID: m.ID, IDs: m.IDs, Status: status, Progress: progress, Media: &m}
}

var fwDesktop = []animelist.Status{animelist.StatusCurrent, animelist.StatusRepeating, animelist.StatusPlanning}

// ---- named scenarios ----

type fwScenario struct {
	name  string
	world fwWorld
	call  fwCall
}

func fwScenarios() []fwScenario {
	cur, plan := animelist.StatusCurrent, animelist.StatusPlanning
	fr := fwMediaOf(154587)
	prior := []animelist.Entry{fwOn(fr, cur, 3)}
	synced := fwWorld{prior: prior, priorMon: fwDesktop}
	onList := func(c fwCall) fwCall {
		c.entries, c.statuses = prior, fwDesktop
		return c
	}
	sc := []fwScenario{
		{"follow/no lists", fwWorld{}, fwCall{fn: "follow", noLists: true, follow: Request{AnilistID: 182255}}},
		{"follow/no id", synced, onList(fwCall{fn: "follow"})},
		{"follow/no id with a status", synced, onList(fwCall{fn: "follow", follow: Request{Status: "PLANNING", Download: "bogus"}})},
		{"follow/anilist id", synced, onList(fwCall{fn: "follow", follow: Request{AnilistID: 182255}})},
		{"follow/anilist id as planning", synced, onList(fwCall{fn: "follow", follow: Request{AnilistID: 182255, Status: "PLANNING"}})},
		{"follow/anilist id wins over series id", synced, onList(fwCall{fn: "follow", follow: Request{AnilistID: 182255, SeriesID: 154587}})},
		{"follow/external anilist id", synced, onList(fwCall{fn: "follow", follow: Request{ExternalID: fwAL(3001)}})},
		{"follow/external mal id", synced, onList(fwCall{fn: "follow",
			follow: Request{ExternalID: provider.ExternalID{Namespace: provider.NSMAL, ID: "9001"}}})},
		{"follow/external id without namespace", synced, onList(fwCall{fn: "follow",
			follow: Request{ExternalID: provider.ExternalID{ID: "3001"}}})},
		{"follow/negative anilist id", synced, onList(fwCall{fn: "follow", follow: Request{AnilistID: -5}})},
		{"follow/series id", fwWorld{prior: prior, priorMon: fwDesktop, unmon: []int64{154587}},
			onList(fwCall{fn: "follow", follow: Request{SeriesID: 154587, Status: "PLANNING"}})},
		{"follow/unknown series", synced, onList(fwCall{fn: "follow", follow: Request{SeriesID: 5}})},
		{"follow/library series", fwWorld{library: []metadata.Media{fwMediaOf(3000)}},
			fwCall{fn: "follow", statuses: fwDesktop, follow: Request{SeriesID: 3000}}},
		{"follow/unknown anime", synced, onList(fwCall{fn: "follow", follow: Request{AnilistID: 999999999}})},
		{"follow/status not monitored", synced, fwCall{fn: "follow", entries: prior, statuses: []animelist.Status{cur},
			follow: Request{AnilistID: 182255, Status: string(plan)}}},
		{"follow/lowercase status", synced, onList(fwCall{fn: "follow", follow: Request{AnilistID: 182255, Status: "current"}})},
		{"follow/list fails", synced, onList(fwCall{fn: "follow", saveErr: "anilist: 500 Internal Server Error",
			follow: Request{AnilistID: 182255, Download: "all_missing"}})},
		{"follow/global gates stored", fwWorld{prior: prior, priorMon: fwDesktop,
			settings: map[string]string{wanted.SettingGates: `{"look_ahead":{"enabled":true,"max":1}}`}},
			onList(fwCall{fn: "follow", follow: Request{AnilistID: 3001}})},
		{"follow/broken stored setting", fwWorld{prior: prior, priorMon: fwDesktop,
			settings: map[string]string{wanted.SettingGates: `"not an object"`}},
			onList(fwCall{fn: "follow", follow: Request{AnilistID: 3001}})},
		{"follow/broken stored setting with a choice", fwWorld{prior: prior, priorMon: fwDesktop,
			settings: map[string]string{wanted.SettingGates: `"not an object"`}},
			onList(fwCall{fn: "follow", follow: Request{AnilistID: 3001, Download: "new_only"}})},
		{"follow/choice keeps other overrides", fwWorld{prior: prior, priorMon: fwDesktop,
			seriesGates: map[int64]string{154587: `{"format":{"enabled":true,"movies":false}}`}},
			onList(fwCall{fn: "follow", follow: Request{SeriesID: 154587, Download: "nothing"}})},
		{"follow/broken series gates with a choice", fwWorld{prior: prior, priorMon: fwDesktop,
			seriesGates: map[int64]string{154587: `{"air_date":{"days":"x"}}`}},
			onList(fwCall{fn: "follow", follow: Request{SeriesID: 154587, Download: "follow"}})},
		{"add_library/no lists", fwWorld{}, fwCall{fn: "add_library", noLists: true, anilistID: 182255}},
		{"add_library/zero", fwWorld{}, fwCall{fn: "add_library", statuses: fwDesktop, meta: fwPool(), anilistID: 0}},
		{"add_library/negative", fwWorld{}, fwCall{fn: "add_library", statuses: fwDesktop, meta: fwPool(), anilistID: -1}},
		{"add_library/new", synced, onList(fwCall{fn: "add_library", meta: fwPool(), anilistID: 182255})},
		{"add_library/again", fwWorld{library: []metadata.Media{fwMediaOf(182255)}},
			fwCall{fn: "add_library", statuses: fwDesktop, meta: fwPool(), anilistID: 182255}},
		{"add_library/followed series", synced, onList(fwCall{fn: "add_library", meta: fwPool(), anilistID: 154587})},
		{"add_library/unknown", fwWorld{}, fwCall{fn: "add_library", statuses: fwDesktop, meta: fwPool(), anilistID: 999999999}},
		{"add_library/metadata down", fwWorld{}, fwCall{fn: "add_library", statuses: fwDesktop, meta: fwPool(), metaDown: true, anilistID: 3000}},
		{"add_library/native title only", fwWorld{}, fwCall{fn: "add_library", statuses: fwDesktop, meta: fwPool(), anilistID: 3000}},
		{"unfollow/no lists", synced, fwCall{fn: "unfollow", noLists: true, series: 154587}},
		{"unfollow/pause", synced, onList(fwCall{fn: "unfollow", series: 154587})},
		{"unfollow/drop", synced, onList(fwCall{fn: "unfollow", series: 154587, unfollow: UnfollowRequest{How: "drop"}})},
		{"unfollow/remove unconfirmed", synced, onList(fwCall{fn: "unfollow", series: 154587, unfollow: UnfollowRequest{How: "remove"}})},
		{"unfollow/remove", synced, onList(fwCall{fn: "unfollow", series: 154587, unfollow: UnfollowRequest{How: "remove", Confirm: true}})},
		{"unfollow/unknown way", synced, onList(fwCall{fn: "unfollow", series: 154587, unfollow: UnfollowRequest{How: "PAUSE"}})},
		{"unfollow/unknown series", synced, onList(fwCall{fn: "unfollow", series: 5})},
		{"unfollow/series zero", synced, onList(fwCall{fn: "unfollow"})},
		{"unfollow/library series", fwWorld{library: []metadata.Media{fwMediaOf(3001)}},
			fwCall{fn: "unfollow", statuses: fwDesktop, series: 3001}},
		{"unfollow/list fails", synced, onList(fwCall{fn: "unfollow", series: 154587, saveErr: "anilist: timeout"})},
		{"unfollow/paused is monitored", synced, fwCall{fn: "unfollow", entries: prior,
			statuses: []animelist.Status{cur, animelist.StatusPaused}, series: 154587}},
	}
	for _, choice := range []string{"follow", "all_missing", "new_only", "nothing", "custom", "bogus"} {
		sc = append(sc, fwScenario{"follow/download " + choice, synced,
			onList(fwCall{fn: "follow", follow: Request{AnilistID: 3001, Download: choice}})})
	}
	return sc
}

// ---- generated grid ----

func fwPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func fwRandWorld(r *rand.Rand) fwWorld {
	w := fwWorld{priorMon: fwDesktop}
	if r.IntN(4) == 0 {
		w.priorMon = []animelist.Status{animelist.StatusCurrent}
	}
	for _, m := range fwPool() {
		switch r.IntN(5) {
		case 0, 1:
			w.prior = append(w.prior, fwOn(m, fwPick(r, []animelist.Status{animelist.StatusCurrent, animelist.StatusPlanning,
				animelist.StatusCompleted, animelist.StatusPaused, animelist.StatusDropped, animelist.StatusRepeating}), r.IntN(13)))
		case 2:
			w.library = append(w.library, m)
		}
	}
	for _, e := range w.prior {
		if r.IntN(5) == 0 {
			var id int64
			_, _ = fmt.Sscan(e.ID.ID, &id)
			w.unmon = append(w.unmon, id)
		}
	}
	if r.IntN(4) == 0 {
		w.settings = map[string]string{wanted.SettingGates: fwPick(r, []string{`{"look_ahead":{"enabled":true,"max":1}}`,
			`{"air_date":{"enabled":true,"days":7}}`, `{"list_progress":{"enabled":false}}`})}
	}
	return w
}

func fwRandCall(r *rand.Rand, w fwWorld, fn string) fwCall {
	c := fwCall{fn: fn, entries: w.prior, statuses: fwDesktop}
	if r.IntN(5) == 0 {
		c.statuses = []animelist.Status{animelist.StatusCurrent, animelist.StatusPaused}
	}
	if len(c.entries) > 0 && r.IntN(8) == 0 {
		c.entries = c.entries[1:]
	}
	return c
}

func fwRandSeries(r *rand.Rand) int64 {
	return fwPick(r, []int64{154587, 182255, 3000, 3001, 154587, 3001, 5})
}

func fwRandFollow(r *rand.Rand) (fwWorld, fwCall) {
	w := fwRandWorld(r)
	c := fwRandCall(r, w, "follow")
	in := Request{Status: fwPick(r, []string{"", "", "CURRENT", "PLANNING", "PAUSED"}),
		Download: fwPick(r, []string{"", "", "", "follow", "all_missing", "new_only", "nothing", "bogus"})}
	switch r.IntN(3) {
	case 0:
		in.AnilistID = fwRandSeries(r)
	case 1:
		in.SeriesID = fwRandSeries(r)
	default:
		in.ExternalID = fwAL(fwRandSeries(r))
	}
	c.follow = in
	if r.IntN(10) == 0 {
		c.saveErr = "anilist: 503 Service Unavailable"
	}
	stored := slices.ContainsFunc(w.prior, func(e animelist.Entry) bool { return e.ID == fwAL(in.SeriesID+in.AnilistID) }) ||
		slices.ContainsFunc(w.library, func(m metadata.Media) bool { return m.ID == fwAL(in.SeriesID+in.AnilistID) })
	if stored && r.IntN(4) == 0 {
		w.seriesGates = map[int64]string{in.SeriesID + in.AnilistID: `{"look_ahead":{"enabled":true,"max":2}}`}
	}
	return w, c
}

func fwRandUnfollow(r *rand.Rand) (fwWorld, fwCall) {
	w := fwRandWorld(r)
	c := fwRandCall(r, w, "unfollow")
	c.series = fwRandSeries(r)
	c.unfollow = UnfollowRequest{How: fwPick(r, []string{"", "", "pause", "drop", "remove", "remove", "Pause"}),
		Confirm: r.IntN(3) > 0}
	switch r.IntN(10) {
	case 0:
		c.saveErr = "anilist: 502 Bad Gateway"
	case 1:
		c.deleteErr = "anilist: 502 Bad Gateway"
	}
	return w, c
}

func fwRandLibrary(r *rand.Rand) (fwWorld, fwCall) {
	w := fwRandWorld(r)
	c := fwRandCall(r, w, "add_library")
	for _, m := range fwPool() {
		if r.IntN(5) > 0 {
			c.meta = append(c.meta, m)
		}
	}
	c.anilistID = fwPick(r, []int64{154587, 182255, 3000, 3001, 3001, 999999999, 0})
	c.metaDown = r.IntN(10) == 0
	return w, c
}
