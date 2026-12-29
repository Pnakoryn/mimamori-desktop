// SPDX-License-Identifier: GPL-3.0-or-later

package listsync

// Writes the Go oracle for mimamori-desktop's port of internal/listsync with one AniList
// account (#68, step 7): Apply, Sync, Follow, Unfollow, AddToCatalog, WriteTarget,
// ScoreFormat and MergeStates with at most one state. Every case seeds a fresh store through
// the package's own functions (a first Apply of the account's earlier list, AddToCatalog,
// the store API; wall-clock columns pinned afterwards), runs one call with the account behind
// animelisttest.Fake (wrapped to record what it receives, renamed "anilist") and records the
// result, the exact error, the calls the list and the metadata provider received, the list
// afterwards and every table the call changed.
//
// Left out, as the desktop does not port them: several accounts (the follow target, an
// `account` argument, MergeStates over two states), entries without media (lookupMedia for
// lists), Completed and MergeTitles (no metadata providers in Sync, so it does nothing).
//
// Needs storedump_oracle_test.go next to it (package listsync). Run:
// ORACLE_OUT=/path/store_listsync.json go test ./internal/listsync -run TestWriteStoreListsyncOracle -count=1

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
	"github.com/Pnakoryn/mimamori/internal/metadata"
	"github.com/Pnakoryn/mimamori/internal/metadata/metadatatest"
	"github.com/Pnakoryn/mimamori/internal/provider"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// The list-sync tables the desktop schema v1 lacks; the dump covers them too.
func init() {
	for _, t := range []string{"series_list_entries", "id_conflicts", "external_id_rejections"} {
		if !slices.Contains(sdTables, t) {
			sdTables = append(sdTables, t)
		}
	}
}

// lsNow is the "now" of every case (ScoreFormat's clock); lsPinned is the value the
// wall-clock columns of the seed get.
var lsNow = time.Date(2026, 10, 11, 12, 0, 0, 0, time.UTC)

const lsPinned = 1767225600

// lsAccount is the instance name of the one list account (and of the metadata provider: on
// the desktop both are AniList).
const lsAccount = "anilist"

var lsMasked = []string{
	"series.updated_at", "series_list_entries.updated_at", "external_ids.updated_at",
	"id_conflicts.created_at", "id_conflicts.updated_at", "external_id_rejections.created_at",
	"settings.updated_at",
}

// ---- encodings ----

type lsExtID struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

func lsID(e provider.ExternalID) lsExtID { return lsExtID{string(e.Namespace), e.ID} }

func lsIDs(ids provider.IDs) []lsExtID {
	out := []lsExtID{}
	for _, e := range ids {
		out = append(out, lsID(e))
	}
	return out
}

// lsMedia is metadata.Media in the shape of metadata.json (at_unix only).
func lsMedia(m *metadata.Media) any {
	if m == nil {
		return nil
	}
	titles := []map[string]any{}
	for _, t := range m.Titles {
		titles = append(titles, map[string]any{"text": t.Text, "kind": string(t.Kind)})
	}
	rels := []map[string]any{}
	for _, r := range m.Relations {
		rels = append(rels, map[string]any{"type": string(r.Type), "target": lsID(r.Target)})
	}
	var next any
	if a := m.NextAiring; a != nil {
		var at any
		if !a.At.IsZero() {
			at = a.At.Unix()
		}
		next = map[string]any{"episode": a.Episode, "at_unix": at}
	}
	return map[string]any{"id": lsID(m.ID), "ids": lsIDs(m.IDs), "titles": titles,
		"format": string(m.Format), "status": string(m.Status), "episodes": m.Episodes,
		"next_airing": next, "year": m.Year, "relations": rels, "cover": m.Cover}
}

func lsEntry(e animelist.Entry) map[string]any {
	return map[string]any{"id": lsID(e.ID), "ids": lsIDs(e.IDs), "status": string(e.Status),
		"progress": e.Progress, "media": lsMedia(e.Media)}
}

func lsEntries(es []animelist.Entry) []map[string]any {
	out := []map[string]any{}
	for _, e := range es {
		out = append(out, lsEntry(e))
	}
	return out
}

func lsStatuses(ss []animelist.Status) []string {
	out := []string{}
	for _, s := range ss {
		out = append(out, string(s))
	}
	return out
}

func lsResult(r Result) map[string]any {
	return map[string]any{"added": r.Added, "updated": r.Updated, "unmonitored": r.Unmonitored,
		"merged": r.Merged, "unresolved": r.Unresolved, "conflicts": r.Conflicts,
		"mapping_warning": r.MappingWarning, "string": r.String()}
}

// ---- fakes ----

// lsList is the account: animelisttest.Fake under the instance name lsAccount, recording
// every call it receives; listErr, saveErr and deleteErr make that call fail (after it is
// recorded); noWrite drops the WriteList capability.
type lsList struct {
	*animelisttest.Fake
	noWrite   bool
	listErr   error
	saveErr   error
	deleteErr error
	calls     []map[string]any
}

func (l *lsList) Name() string { return lsAccount }

func (l *lsList) Capabilities() animelist.Capabilities {
	c := l.Fake.Capabilities()
	if l.noWrite {
		c.WriteList = false
	}
	return c
}

func (l *lsList) Viewer(ctx context.Context) (animelist.Account, error) {
	l.calls = append(l.calls, map[string]any{"op": "viewer"})
	return l.Fake.Viewer(ctx)
}

func (l *lsList) List(ctx context.Context, statuses []animelist.Status) ([]animelist.Entry, error) {
	l.calls = append(l.calls, map[string]any{"op": "list", "statuses": lsStatuses(statuses)})
	if l.listErr != nil {
		return nil, l.listErr
	}
	return l.Fake.List(ctx, statuses)
}

func (l *lsList) SaveEntry(ctx context.Context, id provider.ExternalID, u animelist.EntryUpdate) (animelist.Entry, error) {
	l.calls = append(l.calls, map[string]any{"op": "save_entry", "id": lsID(id), "status": string(u.Status),
		"progress": u.Progress})
	if l.saveErr != nil {
		return animelist.Entry{}, l.saveErr
	}
	return l.Fake.SaveEntry(ctx, id, u)
}

func (l *lsList) DeleteEntry(ctx context.Context, id provider.ExternalID) error {
	l.calls = append(l.calls, map[string]any{"op": "delete_entry", "id": lsID(id)})
	if l.deleteErr != nil {
		return l.deleteErr
	}
	return l.Fake.DeleteEntry(ctx, id)
}

// after is the list's entries once the call is done: ID, status and progress.
func (l *lsList) after(t *testing.T) []map[string]any {
	t.Helper()
	es, err := l.Fake.List(context.Background(), nil)
	if err != nil {
		t.Fatal(err)
	}
	out := []map[string]any{}
	for _, e := range es {
		out = append(out, map[string]any{"id": lsID(e.ID), "status": string(e.Status), "progress": e.Progress})
	}
	return out
}

// lsMeta is metadatatest.Fake named lsAccount, recording the IDs of every Lookup.
type lsMeta struct {
	*metadatatest.Fake
	calls [][]lsExtID
}

func (m *lsMeta) Name() string { return lsAccount }

func (m *lsMeta) Lookup(ctx context.Context, ids []provider.ExternalID) ([]metadata.Media, error) {
	m.calls = append(m.calls, lsIDs(ids))
	return m.Fake.Lookup(ctx, ids)
}

// lsListSpec is the account of a call.
type lsListSpec struct {
	entries   []animelist.Entry // on the list before the call
	known     []metadata.Media  // anime SaveEntry can add (AddMedia)
	statuses  []animelist.Status
	format    string // the account's score format
	noWrite   bool
	listErr   string
	saveErr   string
	deleteErr string
}

func lsErr(s string) error {
	if s == "" {
		return nil
	}
	return errors.New(s)
}

func (s lsListSpec) build() *lsList {
	f := animelisttest.NewFake(animelist.Account{ID: "1", Name: "tester", ScoreFormat: s.format}, s.entries...)
	f.AddMedia(s.known...)
	return &lsList{Fake: f, noWrite: s.noWrite, listErr: lsErr(s.listErr), saveErr: lsErr(s.saveErr),
		deleteErr: lsErr(s.deleteErr)}
}

func (s lsListSpec) json() map[string]any {
	known := []any{}
	for i := range s.known {
		known = append(known, lsMedia(&s.known[i]))
	}
	return map[string]any{"name": lsAccount, "entries": lsEntries(s.entries), "known": known,
		"statuses": lsStatuses(s.statuses), "score_format": s.format, "writable": !s.noWrite,
		"list_error": s.listErr, "save_error": s.saveErr, "delete_error": s.deleteErr}
}

// ---- world: what a case seeds ----

type lsWorld struct {
	embedded bool              // the offline mapping database (the embedded snapshot)
	prior    []animelist.Entry // the account's list at the last sync: applied first
	priorMon []animelist.Status
	library  []metadata.Media // stored with AddToCatalog (library-only series)
	bare     []store.Series   // stored with UpsertSeries: no external IDs
	unmon    []int64          // unmonitored by the user after the sync
	covers   map[int64]string // cover file fetched for the stored cover URL
	rejected []store.Rejection
	settings map[string]string // raw JSON
}

func (w lsWorld) mapping(st *store.Store) Mapping {
	if w.embedded {
		return Mapping{Offline: offlineEmbedded(st)}
	}
	return Mapping{}
}

func lsMapping(embedded bool) string {
	if embedded {
		return "embedded"
	}
	return "none"
}

func (w lsWorld) build(t *testing.T) (*store.Store, string) {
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
		_, err := Apply(ctx, st, w.mapping(st), "", Batch{Instance: lsAccount, Entries: w.prior, Monitored: w.priorMon})
		must(err)
	}
	if len(w.library) > 0 {
		s := &Syncer{Mapping: w.mapping(st), Metadata: []metadata.Provider{&lsMeta{Fake: metadatatest.NewFake(w.library...)}}}
		for _, m := range w.library {
			_, err := s.AddToCatalog(ctx, st, m.ID)
			must(err)
		}
	}
	for _, id := range w.unmon {
		must(st.SetSeriesMonitored(ctx, id, false))
	}
	for _, id := range slices.Sorted(maps.Keys(w.covers)) {
		sr, err := st.GetSeries(ctx, id)
		must(err)
		must(st.SetSeriesCoverFile(ctx, id, sr.CoverURL, w.covers[id]))
	}
	for _, r := range w.rejected {
		must(st.RejectExternalID(ctx, r.Namespace, r.ID, r.SeriesID))
	}
	for _, k := range slices.Sorted(maps.Keys(w.settings)) {
		must(st.SetSettingJSON(ctx, k, json.RawMessage(w.settings[k])))
	}
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	must(err)
	defer func() { _ = db.Close() }()
	for _, q := range []string{
		`UPDATE series SET updated_at = ?`, `UPDATE series_list_entries SET updated_at = ?`,
		`UPDATE external_ids SET updated_at = ?`, `UPDATE id_conflicts SET created_at = ?, updated_at = ?`,
		`UPDATE external_id_rejections SET created_at = ?`, `UPDATE settings SET updated_at = ?`,
	} {
		args := []any{lsPinned}
		if strings.Count(q, "?") == 2 {
			args = append(args, lsPinned)
		}
		_, err := db.ExecContext(ctx, q, args...)
		must(err)
	}
	return st, dir
}

// ---- calls ----

type lsCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want lsWant             `json:"want"`
}

// lsWant: error is Go's exact text; refused, list_site, not_found and empty_list say which
// sentinel it matches (errors.Is ErrRefused, ErrListSite, provider.ErrNotFound,
// ErrEmptyList). calls are what the list received, in order; list_after its entries after
// the call; metadata_calls the IDs of each metadata Lookup.
type lsWant struct {
	Result        any                `json:"result"`
	Error         string             `json:"error,omitempty"`
	Refused       bool               `json:"refused,omitempty"`
	ListSite      bool               `json:"list_site,omitempty"`
	NotFound      bool               `json:"not_found,omitempty"`
	EmptyList     bool               `json:"empty_list,omitempty"`
	Calls         []map[string]any   `json:"calls"`
	ListAfter     []map[string]any   `json:"list_after"`
	MetadataCalls [][]lsExtID        `json:"metadata_calls,omitempty"`
	Tables        map[string][]sdRow `json:"tables"`
}

func (w *lsWant) setError(err error) {
	if err == nil {
		return
	}
	w.Error = err.Error()
	w.Refused = errors.Is(err, ErrRefused)
	w.ListSite = errors.Is(err, ErrListSite)
	w.NotFound = errors.Is(err, provider.ErrNotFound)
	w.EmptyList = errors.Is(err, ErrEmptyList)
}

type lsCall struct {
	fn       string
	rule     ProgressRule
	list     *lsListSpec // nil: no list (Sync and WriteTarget only)
	batches  []Batch     // apply
	meta     []metadata.Media
	metaDown bool
	id       provider.ExternalID // follow, add_to_catalog
	series   int64               // follow, unfollow
	status   animelist.Status    // follow
	how      UnfollowHow
	confirm  bool
	steps    []lsStep // score_format
	states   []State  // merge_states
}

// lsStep is one ScoreFormat call: the clock, the account's format and whether Viewer fails.
type lsStep struct {
	after        time.Duration
	format       string
	unauthorized bool
}

func (c lsCall) run(t *testing.T, w lsWorld, st *store.Store) (map[string]any, lsWant) {
	t.Helper()
	ctx := context.Background()
	call := map[string]any{"fn": c.fn}
	var want lsWant
	var rec *lsList
	s := &Syncer{Progress: c.rule, Mapping: w.mapping(st)}
	if c.list != nil {
		rec = c.list.build()
		s.Lists = []List{{Provider: rec, Statuses: c.list.statuses}}
		call["list"] = c.list.json()
	}
	var meta *lsMeta
	if c.meta != nil || c.metaDown {
		meta = &lsMeta{Fake: metadatatest.NewFake(c.meta...)}
		meta.SetUnavailable(c.metaDown)
		s.Metadata = []metadata.Provider{meta}
		media := []any{}
		for i := range c.meta {
			media = append(media, lsMedia(&c.meta[i]))
		}
		call["metadata"] = map[string]any{"name": lsAccount, "media": media, "unavailable": c.metaDown}
	}
	switch c.fn {
	case "apply", "sync", "follow", "unfollow", "add_to_catalog":
		call["mapping"] = lsMapping(w.embedded)
	}
	switch c.fn {
	case "apply":
		call["rule"] = string(c.rule)
		bs := []map[string]any{}
		for _, b := range c.batches {
			bs = append(bs, map[string]any{"instance": b.Instance, "monitored": lsStatuses(b.Monitored),
				"entries": lsEntries(b.Entries)})
		}
		call["batches"] = bs
		res, err := Apply(ctx, st, s.Mapping, c.rule, c.batches...)
		want.setError(err)
		if err == nil {
			want.Result = lsResult(res)
		}
	case "sync":
		call["rule"] = string(c.rule)
		res, err := s.Sync(ctx, st)
		want.setError(err)
		if err == nil {
			want.Result = lsResult(res)
		}
	case "follow":
		req := FollowRequest{ID: c.id, SeriesID: c.series, Status: c.status}
		call["request"] = map[string]any{"id": lsID(c.id), "series_id": c.series, "status": string(c.status)}
		res, err := s.Follow(ctx, st, req)
		want.setError(err)
		if err == nil {
			want.Result = map[string]any{"account": res.Account, "entry": lsEntry(res.Entry),
				"series_id": res.SeriesID, "added": res.Added}
		}
	case "unfollow":
		req := UnfollowRequest{SeriesID: c.series, How: c.how, Confirm: c.confirm}
		call["request"] = map[string]any{"series_id": c.series, "how": string(c.how), "confirm": c.confirm}
		res, err := s.Unfollow(ctx, st, req)
		want.setError(err)
		if err == nil {
			wantedBy := res.WantedBy
			if wantedBy == nil {
				wantedBy = []string{}
			}
			want.Result = map[string]any{"account": res.Account, "status": string(res.Status),
				"wanted_by": wantedBy, "monitored": res.Monitored}
		}
	case "add_to_catalog":
		call["id"] = lsID(c.id)
		res, err := s.AddToCatalog(ctx, st, c.id)
		want.setError(err)
		if err == nil {
			want.Result = map[string]any{"series_id": res.SeriesID, "added": res.Added}
		}
	case "write_target":
		l, wr, err := s.WriteTarget(ctx, st, "")
		want.setError(err)
		if err == nil {
			want.Result = map[string]any{"name": l.Provider.Name(), "writer": wr != nil}
		}
	case "score_format":
		clock := lsNow
		s.now = func() time.Time { return clock }
		steps, out := []map[string]any{}, []map[string]any{}
		for _, stp := range c.steps {
			clock = lsNow.Add(stp.after)
			spec := lsListSpec{format: stp.format}
			l := spec.build()
			l.SetUnauthorized(stp.unauthorized)
			f, err := s.ScoreFormat(ctx, List{Provider: l})
			o := map[string]any{"format": f, "viewer_calls": len(l.calls)}
			if err != nil {
				o["error"] = err.Error()
			}
			out = append(out, o)
			steps = append(steps, map[string]any{"now": clock.Unix(), "score_format": stp.format,
				"unauthorized": stp.unauthorized})
		}
		call["steps"] = steps
		want.Result = out
	case "merge_states":
		states := []map[string]any{}
		for _, x := range c.states {
			states = append(states, map[string]any{"instance": x.Instance, "status": string(x.Status), "progress": x.Progress})
		}
		call["states"], call["rule"] = states, string(c.rule)
		status, progress := MergeStates(c.states, c.rule)
		want.Result = map[string]any{"status": string(status), "progress": progress}
	default:
		t.Fatalf("unknown fn %s", c.fn)
	}
	want.Calls = []map[string]any{}
	want.ListAfter = []map[string]any{}
	if rec != nil {
		want.Calls = append(want.Calls, rec.calls...)
		want.ListAfter = rec.after(t)
	}
	if meta != nil {
		want.MetadataCalls = meta.calls
		if want.MetadataCalls == nil {
			want.MetadataCalls = [][]lsExtID{}
		}
	}
	return call, want
}

// ---- the oracle ----

func TestWriteStoreListsyncOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var cases []lsCase
	add := func(name string, w lsWorld, c lsCall) {
		t.Helper()
		st, dir := w.build(t)
		seed := sdDump(t, dir)
		call, want := c.run(t, w, st)
		want.Tables = sdChanged(t, seed, sdDump(t, dir))
		for tbl, rows := range want.Tables {
			for _, m := range lsMasked {
				if mt, col, _ := strings.Cut(m, "."); mt == tbl {
					for _, r := range rows {
						if _, ok := r[col]; ok {
							r[col] = nil // masked: Go writes the wall clock
						}
					}
				}
			}
		}
		call["now"] = lsNow.Unix()
		cases = append(cases, lsCase{Name: name, Seed: seed, Call: call, Want: want})
	}
	for _, sc := range lsScenarios() {
		add(sc.name, sc.world, sc.call)
	}
	r := rand.New(rand.NewPCG(68, 32))
	for i := range 120 {
		w, c := lsRandApply(r)
		add(fmt.Sprintf("grid-apply/%03d", i), w, c)
	}
	for i := range 40 {
		w, c := lsRandSync(r)
		add(fmt.Sprintf("grid-sync/%03d", i), w, c)
	}
	for i := range 100 {
		w, c := lsRandFollow(r)
		add(fmt.Sprintf("grid-follow/%03d", i), w, c)
	}
	for i := range 100 {
		w, c := lsRandUnfollow(r)
		add(fmt.Sprintf("grid-unfollow/%03d", i), w, c)
	}
	for i := range 50 {
		w, c := lsRandCatalog(r)
		add(fmt.Sprintf("grid-add_to_catalog/%03d", i), w, c)
	}
	for _, st := range append(slices.Clone(animelist.Statuses), "WEIRD", "") {
		for _, rule := range []ProgressRule{"", ProgressMin, ProgressMax, "bogus"} {
			for _, p := range []int{0, 7} {
				add(fmt.Sprintf("merge_states/%s-%s-%d", st, rule, p), lsWorld{},
					lsCall{fn: "merge_states", rule: rule, states: []State{{Instance: lsAccount, Status: st, Progress: p}}})
			}
		}
	}
	for _, rule := range []ProgressRule{"", ProgressMax} {
		add("merge_states/none-"+string(rule), lsWorld{}, lsCall{fn: "merge_states", rule: rule})
	}

	var buf strings.Builder
	m, err := json.Marshal(lsMasked)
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

// ---- the media every case draws from ----

const (
	lsFrieren = int64(154587)
	lsSequel  = int64(182255)
)

func lsAL(id int64) provider.ExternalID {
	return provider.ExternalID{Namespace: provider.NSAniList, ID: fmt.Sprint(id)}
}

func lsMAL(id int64) provider.ExternalID {
	return provider.ExternalID{Namespace: provider.NSMAL, ID: fmt.Sprint(id)}
}

// lsPool is metadatatest.Sample and six made-up shows 3000-3005 (MyAnimeList IDs 9000-9005
// on the even ones) with every field the store keeps: duplicate, blank and padded titles, a
// relation without a target, airing, cover.
func lsPool() []metadata.Media {
	out := metadatatest.Sample()
	formats := []metadata.Format{metadata.FormatTV, metadata.FormatOVA, metadata.FormatMovie, "", metadata.FormatONA, metadata.FormatTVShort}
	statuses := []metadata.AiringStatus{metadata.StatusFinished, metadata.StatusReleasing, metadata.StatusNotYetReleased,
		"", metadata.StatusHiatus, metadata.StatusCancelled}
	for k := range int64(6) {
		id := 3000 + k
		m := metadata.Media{ID: lsAL(id), IDs: provider.IDs{lsAL(id)}, Format: formats[k], Status: statuses[k]}
		if k%2 == 0 {
			m.IDs = append(m.IDs, lsMAL(9000+k))
		}
		name := fmt.Sprintf("Show %d", k)
		m.Titles = []metadata.Title{{Text: name, Kind: metadata.TitleRomaji}}
		switch k {
		case 1:
			m.Titles = append(m.Titles, metadata.Title{Text: "Show One EN", Kind: metadata.TitleEnglish},
				metadata.Title{Text: "ショー1", Kind: metadata.TitleNative},
				metadata.Title{Text: name, Kind: metadata.TitleSynonym},
				metadata.Title{Text: "  Show the First  ", Kind: metadata.TitleSynonym},
				metadata.Title{Text: "Show the First", Kind: metadata.TitleSynonym},
				metadata.Title{Text: "   ", Kind: metadata.TitleSynonym})
		case 2:
			m.Titles = []metadata.Title{{Text: "", Kind: metadata.TitleRomaji}, {Text: "English Two", Kind: metadata.TitleEnglish},
				{Text: "English Two Alt", Kind: metadata.TitleEnglish}}
		case 3:
			m.Titles = []metadata.Title{{Text: "ショー3", Kind: metadata.TitleNative}}
		}
		if k%3 != 2 {
			m.Episodes = int(12 * (k + 1))
		}
		if k != 3 {
			m.Year = int(2020 + k)
		}
		if k == 1 || k == 4 {
			m.NextAiring = &metadata.Airing{Episode: 5, At: time.Unix(1_790_000_000+k*3600, 0)}
		}
		if k%2 == 1 {
			m.Cover = fmt.Sprintf("https://s4.anilist.co/%d.jpg", id)
		}
		if k < 5 {
			m.Relations = append(m.Relations, metadata.Relation{Type: metadata.RelationSequel, Target: lsAL(id + 1)})
		}
		if k > 0 {
			m.Relations = append(m.Relations, metadata.Relation{Type: metadata.RelationPrequel, Target: lsAL(id - 1)})
		}
		if k == 2 {
			m.Relations = append(m.Relations, metadata.Relation{Type: metadata.RelationParent, Target: provider.ExternalID{}},
				metadata.Relation{Type: metadata.RelationParent, Target: lsMAL(77)})
		}
		out = append(out, m)
	}
	return out
}

// lsTwin is a seventh show, 3100, that shares the MyAnimeList ID of 3000: an ID conflict.
func lsTwin() metadata.Media {
	return metadata.Media{ID: lsAL(3100), IDs: provider.IDs{lsAL(3100), lsMAL(9000)}, Format: metadata.FormatTV,
		Titles: []metadata.Title{{Text: "Twin", Kind: metadata.TitleRomaji}}}
}

func lsOn(m metadata.Media, status animelist.Status, progress int) animelist.Entry {
	return animelist.Entry{ID: m.ID, IDs: m.IDs, Status: status, Progress: progress, Media: &m}
}

func lsMediaOf(id int64) metadata.Media {
	for _, m := range append(lsPool(), lsTwin()) {
		if m.ID == lsAL(id) {
			return m
		}
	}
	panic(fmt.Sprintf("no media %d", id))
}

var lsDesktopStatuses = []animelist.Status{animelist.StatusCurrent, animelist.StatusRepeating, animelist.StatusPlanning}

// ---- named scenarios: the package's tests, one account ----

type lsScenario struct {
	name  string
	world lsWorld
	call  lsCall
}

func lsScenarios() []lsScenario {
	cur, plan, done, drop, pause := animelist.StatusCurrent, animelist.StatusPlanning, animelist.StatusCompleted,
		animelist.StatusDropped, animelist.StatusPaused
	fr, sq := lsMediaOf(lsFrieren), lsMediaOf(lsSequel)
	pool := lsPool()
	frieren28 := lsWorld{prior: []animelist.Entry{lsOn(fr, cur, 28)}, priorMon: []animelist.Status{cur, plan}}
	both := lsWorld{prior: []animelist.Entry{lsOn(fr, cur, 3), lsOn(sq, cur, 2)}, priorMon: []animelist.Status{cur}}
	list := func(statuses []animelist.Status, es ...animelist.Entry) *lsListSpec {
		return &lsListSpec{entries: es, known: pool, statuses: statuses}
	}
	coverA, coverB := fr, fr
	coverA.Cover, coverB.Cover = "https://s4.anilist.co/a.jpg", "https://s4.anilist.co/b.jpg"
	later := fr
	later.Status, later.Episodes = metadata.StatusReleasing, 12
	later.NextAiring = &metadata.Airing{Episode: 5, At: time.Unix(1_800_000_000, 0)}
	aired := later
	aired.NextAiring = &metadata.Airing{Episode: 6, At: time.Unix(1_800_604_800, 0)}
	noID := animelist.Entry{ID: provider.ExternalID{Namespace: provider.NSAniList}, Status: cur, Media: &fr}
	bare := lsWorld{bare: []store.Series{{ID: 4242, TitleRomaji: "Bare", Monitored: true}}}

	return []lsScenario{
		// Apply
		{"apply/empty answer refused", both, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Monitored: []animelist.Status{cur}}}}},
		{"apply/empty answer, no batch", both, lsCall{fn: "apply"}},
		{"apply/empty answer on an empty store", lsWorld{}, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount}}}},
		{"apply/empty answer, only library series", lsWorld{library: []metadata.Media{sq}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Monitored: []animelist.Status{cur}}}}},
		{"apply/entry without an ID", lsWorld{}, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(fr, cur, 1), noID}, Monitored: []animelist.Status{cur}}}}},
		{"apply/stores every status", lsWorld{}, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(fr, done, 28), lsOn(sq, drop, 2)}, Monitored: lsDesktopStatuses}}}},
		{"apply/current to completed", lsWorld{prior: []animelist.Entry{lsOn(fr, cur, 20)}, priorMon: lsDesktopStatuses},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(fr, done, 28)}, Monitored: lsDesktopStatuses}}}},
		{"apply/entry deleted", both, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(sq, cur, 2)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/explicit statuses", lsWorld{}, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(fr, cur, 3), lsOn(sq, plan, 0)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/conflicts are counted", lsWorld{}, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(pool[2], cur, 0), lsOn(lsTwin(), cur, 0)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/conflict with a stored series", lsWorld{prior: []animelist.Entry{lsOn(pool[2], cur, 1)}, priorMon: []animelist.Status{cur}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(pool[2], cur, 1), lsOn(lsTwin(), plan, 0)},
				Monitored: []animelist.Status{cur}}}}},
		{"apply/same cover keeps the file", lsWorld{prior: []animelist.Entry{lsOn(coverA, cur, 3)}, priorMon: []animelist.Status{cur},
			covers: map[int64]string{lsFrieren: "154587.jpg"}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(coverA, cur, 3)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/new cover clears the file", lsWorld{prior: []animelist.Entry{lsOn(coverA, cur, 3)}, priorMon: []animelist.Status{cur},
			covers: map[int64]string{lsFrieren: "154587.jpg"}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(coverB, cur, 3)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/next episode aired", lsWorld{prior: []animelist.Entry{lsOn(later, cur, 3)}, priorMon: []animelist.Status{cur}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(aired, cur, 4)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/user-unmonitored stays unmonitored", lsWorld{prior: []animelist.Entry{lsOn(fr, cur, 3)}, priorMon: []animelist.Status{cur},
			unmon: []int64{lsFrieren}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(fr, cur, 4)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/library series joins the list", lsWorld{library: []metadata.Media{sq}, prior: []animelist.Entry{lsOn(fr, cur, 3)},
			priorMon: []animelist.Status{cur}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(fr, cur, 3), lsOn(sq, plan, 0)},
				Monitored: lsDesktopStatuses}}}},
		{"apply/rejected ID is not put back", lsWorld{prior: []animelist.Entry{lsOn(fr, cur, 3)}, priorMon: []animelist.Status{cur},
			rejected: []store.Rejection{{Namespace: "mal", ID: "52991", SeriesID: lsFrieren}}},
			lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount, Entries: []animelist.Entry{lsOn(fr, cur, 3)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/embedded mapping", lsWorld{embedded: true}, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(fr, cur, 3), lsOn(sq, cur, 1)}, Monitored: []animelist.Status{cur}}}}},
		{"apply/bare series not on the list", bare, lsCall{fn: "apply", batches: []Batch{{Instance: lsAccount,
			Entries: []animelist.Entry{lsOn(fr, cur, 3)}, Monitored: []animelist.Status{cur}}}}},
		// Sync
		{"sync/no list", lsWorld{}, lsCall{fn: "sync"}},
		{"sync/no monitored statuses", lsWorld{}, lsCall{fn: "sync", list: list(nil, lsOn(fr, cur, 3))}},
		{"sync/list fails", both, lsCall{fn: "sync", list: &lsListSpec{entries: []animelist.Entry{lsOn(fr, cur, 3)},
			statuses: []animelist.Status{cur}, listErr: "anilist: 500 Internal Server Error"}}},
		{"sync/first sync", lsWorld{}, lsCall{fn: "sync", list: list(lsDesktopStatuses, lsOn(fr, cur, 28), lsOn(sq, plan, 0))}},
		{"sync/again changes nothing", frieren28, lsCall{fn: "sync", list: list([]animelist.Status{cur, plan}, lsOn(fr, cur, 28))}},
		{"sync/empty answer refused", both, lsCall{fn: "sync", list: list([]animelist.Status{cur})}},
		{"sync/embedded mapping", lsWorld{embedded: true}, lsCall{fn: "sync", list: list(lsDesktopStatuses, lsOn(fr, cur, 3))}},
		// Follow
		{"follow/new show", frieren28, lsCall{fn: "follow", list: list([]animelist.Status{cur, plan}, lsOn(fr, cur, 28)), id: sq.ID}},
		{"follow/unmonitored series as planning", lsWorld{prior: frieren28.prior, priorMon: frieren28.priorMon, unmon: []int64{lsFrieren}},
			lsCall{fn: "follow", list: list([]animelist.Status{cur, plan}, lsOn(fr, cur, 28)), series: lsFrieren, status: plan}},
		{"follow/status not monitored", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}), id: sq.ID, status: plan}},
		{"follow/completed", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}), id: sq.ID, status: done}},
		{"follow/namespace", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}), id: lsMAL(1)}},
		{"follow/no anime", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur})}},
		{"follow/both", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}), id: sq.ID, series: 1}},
		{"follow/unknown series", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}), series: 1}},
		{"follow/unknown anime", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}),
			id: provider.ExternalID{Namespace: provider.NSAniList, ID: animelisttest.UnknownID}}},
		{"follow/not a number", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}),
			id: provider.ExternalID{Namespace: provider.NSAniList, ID: "12a"}}},
		{"follow/leading zero", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}),
			id: provider.ExternalID{Namespace: provider.NSAniList, ID: "0182255"}}},
		{"follow/zero", lsWorld{}, lsCall{fn: "follow", list: list([]animelist.Status{cur}),
			id: provider.ExternalID{Namespace: provider.NSAniList, ID: "0"}}},
		{"follow/series without an anilist id", bare, lsCall{fn: "follow", list: list([]animelist.Status{cur}), series: 4242}},
		{"follow/list fails", frieren28, lsCall{fn: "follow", list: &lsListSpec{entries: frieren28.prior, known: pool,
			statuses: []animelist.Status{cur}, saveErr: "anilist: 429 Too Many Requests"}, id: sq.ID}},
		{"follow/not writable", lsWorld{}, lsCall{fn: "follow", list: &lsListSpec{known: pool, statuses: []animelist.Status{cur}, noWrite: true}, id: sq.ID}},
		{"follow/no list", lsWorld{}, lsCall{fn: "follow", id: sq.ID}},
		{"follow/library series", lsWorld{library: []metadata.Media{sq}}, lsCall{fn: "follow", list: list(lsDesktopStatuses), series: lsSequel}},
		{"follow/embedded mapping", lsWorld{embedded: true}, lsCall{fn: "follow", list: list(lsDesktopStatuses), id: fr.ID}},
		// Unfollow
		{"unfollow/pause", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}, lsOn(fr, cur, 28)), series: lsFrieren}},
		{"unfollow/pause kept monitored", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur, pause}, lsOn(fr, cur, 28)), series: lsFrieren}},
		{"unfollow/drop", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}, lsOn(fr, cur, 28)), series: lsFrieren, how: UnfollowDrop}},
		{"unfollow/remove without confirm", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}, lsOn(fr, cur, 28)),
			series: lsFrieren, how: UnfollowRemove}},
		{"unfollow/remove", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}, lsOn(fr, cur, 28)), series: lsFrieren,
			how: UnfollowRemove, confirm: true}},
		{"unfollow/remove a series not on the list", lsWorld{library: []metadata.Media{sq}}, lsCall{fn: "unfollow",
			list: list([]animelist.Status{cur}), series: lsSequel, how: UnfollowRemove, confirm: true}},
		{"unfollow/an unknown way", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}, lsOn(fr, cur, 28)), series: lsFrieren, how: "forget"}},
		{"unfollow/not on the list", lsWorld{library: []metadata.Media{sq}}, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}), series: lsSequel}},
		{"unfollow/no series", lsWorld{}, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}), series: 77}},
		{"unfollow/no series id", lsWorld{}, lsCall{fn: "unfollow", list: list([]animelist.Status{cur})}},
		{"unfollow/gone from the list since the sync", frieren28, lsCall{fn: "unfollow", list: list([]animelist.Status{cur}), series: lsFrieren}},
		{"unfollow/list fails", frieren28, lsCall{fn: "unfollow", list: &lsListSpec{entries: frieren28.prior, known: pool,
			statuses: []animelist.Status{cur}, saveErr: "anilist: timeout"}, series: lsFrieren}},
		{"unfollow/delete fails", frieren28, lsCall{fn: "unfollow", list: &lsListSpec{entries: frieren28.prior, known: pool,
			statuses: []animelist.Status{cur}, deleteErr: "anilist: timeout"}, series: lsFrieren, how: UnfollowRemove, confirm: true}},
		// AddToCatalog
		{"add_to_catalog/new", frieren28, lsCall{fn: "add_to_catalog", list: list([]animelist.Status{cur, plan}, lsOn(fr, cur, 28)),
			meta: metadatatest.Sample(), id: sq.ID}},
		{"add_to_catalog/already stored", frieren28, lsCall{fn: "add_to_catalog", list: list([]animelist.Status{cur, plan}, lsOn(fr, cur, 28)),
			meta: metadatatest.Sample(), id: fr.ID}},
		{"add_to_catalog/unknown", lsWorld{}, lsCall{fn: "add_to_catalog", meta: metadatatest.Sample(),
			id: provider.ExternalID{Namespace: provider.NSAniList, ID: animelisttest.UnknownID}}},
		{"add_to_catalog/by a mal id", lsWorld{}, lsCall{fn: "add_to_catalog", meta: metadatatest.Sample(), id: lsMAL(52991)}},
		{"add_to_catalog/metadata down", lsWorld{}, lsCall{fn: "add_to_catalog", meta: metadatatest.Sample(), metaDown: true, id: sq.ID}},
		{"add_to_catalog/no metadata provider", lsWorld{}, lsCall{fn: "add_to_catalog", id: sq.ID}},
		{"add_to_catalog/embedded mapping", lsWorld{embedded: true}, lsCall{fn: "add_to_catalog", meta: metadatatest.Sample(), id: fr.ID}},
		// WriteTarget
		{"write_target/the account", lsWorld{}, lsCall{fn: "write_target", list: list([]animelist.Status{cur})}},
		{"write_target/not writable", lsWorld{}, lsCall{fn: "write_target", list: &lsListSpec{statuses: []animelist.Status{cur}, noWrite: true}}},
		{"write_target/no list", lsWorld{}, lsCall{fn: "write_target"}},
		// ScoreFormat
		{"score_format/error not cached, success cached an hour", lsWorld{}, lsCall{fn: "score_format", steps: []lsStep{
			{0, "POINT_10", true}, {0, "POINT_10", false}, {time.Minute, "POINT_100", false},
			{61 * time.Minute, "POINT_100", false}}}},
		{"score_format/expiry is exclusive", lsWorld{}, lsCall{fn: "score_format", steps: []lsStep{
			{0, "POINT_5", false}, {time.Hour - time.Second, "POINT_3", false}, {time.Hour, "POINT_3", false},
			{2*time.Hour - time.Second, "POINT_10_DECIMAL", false}}}},
		{"score_format/an error after expiry", lsWorld{}, lsCall{fn: "score_format", steps: []lsStep{
			{0, "POINT_100", false}, {2 * time.Hour, "POINT_100", true}, {2 * time.Hour, "", false}}}},
	}
}

// ---- generated grid ----

func lsPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func lsSubset[T any](r *rand.Rand, xs []T, p float64) []T {
	var out []T
	for _, x := range xs {
		if r.Float64() < p {
			out = append(out, x)
		}
	}
	return out
}

func lsRandStatus(r *rand.Rand) animelist.Status {
	return lsPick(r, []animelist.Status{animelist.StatusCurrent, animelist.StatusCurrent, animelist.StatusPlanning,
		animelist.StatusRepeating, animelist.StatusCompleted, animelist.StatusPaused, animelist.StatusDropped})
}

func lsRandMonitored(r *rand.Rand) []animelist.Status {
	switch r.IntN(4) {
	case 0:
		return lsDesktopStatuses
	case 1:
		return []animelist.Status{animelist.StatusCurrent}
	}
	return lsSubset(r, animelist.Statuses, 0.4)
}

// lsMutate changes what AniList says about a show between two syncs.
func lsMutate(r *rand.Rand, m metadata.Media) metadata.Media {
	m.Titles = slices.Clone(m.Titles)
	m.Relations = slices.Clone(m.Relations)
	switch r.IntN(6) {
	case 0:
		m.Cover = fmt.Sprintf("https://s4.anilist.co/new-%s.jpg", m.ID.ID)
	case 1:
		if len(m.Titles) > 0 {
			m.Titles[0].Text += " (new)"
		}
		m.Titles = append(m.Titles, metadata.Title{Text: "Extra synonym", Kind: metadata.TitleSynonym})
	case 2:
		ep := 2 + r.IntN(4)
		m.NextAiring = &metadata.Airing{Episode: ep, At: time.Unix(1_790_500_000+int64(ep)*604800, 0)}
		m.Status = metadata.StatusReleasing
	case 3:
		m.NextAiring, m.Status, m.Episodes = nil, metadata.StatusFinished, 24
	case 4:
		m.Relations = nil
	}
	return m
}

func lsRandEntries(r *rand.Rand, pool []metadata.Media, p float64, mutate bool) []animelist.Entry {
	var out []animelist.Entry
	for _, m := range lsSubset(r, pool, p) {
		if mutate && r.IntN(3) == 0 {
			m = lsMutate(r, m)
		}
		out = append(out, lsOn(m, lsRandStatus(r), r.IntN(30)))
	}
	r.Shuffle(len(out), func(i, j int) { out[i], out[j] = out[j], out[i] })
	return out
}

func lsIDOf(m metadata.Media) int64 {
	var n int64
	_, _ = fmt.Sscan(m.ID.ID, &n)
	return n
}

// lsRandWorld is an earlier sync of part of the pool, maybe library series, user changes.
func lsRandWorld(r *rand.Rand) lsWorld {
	pool := lsPool()
	w := lsWorld{embedded: r.IntN(5) == 0, priorMon: lsRandMonitored(r)}
	if r.IntN(6) > 0 {
		w.prior = lsRandEntries(r, pool, 0.45, false)
	}
	for _, m := range pool {
		if r.IntN(8) == 0 && !slices.ContainsFunc(w.prior, func(e animelist.Entry) bool { return e.ID == m.ID }) {
			w.library = append(w.library, m)
		}
	}
	for _, e := range w.prior {
		if r.IntN(6) == 0 {
			w.unmon = append(w.unmon, lsIDOf(*e.Media))
		}
	}
	if r.IntN(8) == 0 {
		w.bare = append(w.bare, store.Series{ID: 4242, TitleEnglish: "Bare", Monitored: r.IntN(2) == 0})
	}
	return w
}

func lsRandApply(r *rand.Rand) (lsWorld, lsCall) {
	w := lsRandWorld(r)
	pool := lsPool()
	if r.IntN(6) == 0 {
		pool = append(pool, lsTwin())
	}
	var entries []animelist.Entry
	if r.IntN(10) > 0 {
		entries = lsRandEntries(r, pool, 0.5, true)
	}
	c := lsCall{fn: "apply", rule: lsPick(r, []ProgressRule{"", ProgressMin, ProgressMax})}
	if r.IntN(12) > 0 {
		c.batches = []Batch{{Instance: lsAccount, Entries: entries, Monitored: lsRandMonitored(r)}}
	}
	return w, c
}

func lsRandList(r *rand.Rand, w lsWorld) *lsListSpec {
	l := &lsListSpec{entries: slices.Clone(w.prior), known: lsPool(), statuses: lsRandMonitored(r)}
	if len(l.statuses) == 0 && r.IntN(2) == 0 {
		l.statuses = lsDesktopStatuses
	}
	if len(l.entries) > 0 && r.IntN(8) == 0 { // removed on AniList since the last sync
		l.entries = l.entries[1:]
	}
	return l
}

func lsRandSync(r *rand.Rand) (lsWorld, lsCall) {
	w := lsRandWorld(r)
	l := &lsListSpec{known: lsPool(), statuses: lsRandMonitored(r)}
	if r.IntN(8) > 0 {
		l.entries = lsRandEntries(r, lsPool(), 0.5, true)
	}
	if r.IntN(10) == 0 {
		l.listErr = "anilist: rate limited"
	}
	return w, lsCall{fn: "sync", rule: lsPick(r, []ProgressRule{"", ProgressMax}), list: l}
}

func lsRandSeries(r *rand.Rand, w lsWorld) int64 {
	var ids []int64
	for _, e := range w.prior {
		ids = append(ids, lsIDOf(*e.Media))
	}
	for _, m := range w.library {
		ids = append(ids, lsIDOf(m))
	}
	for _, s := range w.bare {
		ids = append(ids, s.ID)
	}
	if len(ids) == 0 || r.IntN(8) == 0 {
		return lsPick(r, []int64{0, 77, 3003})
	}
	return lsPick(r, ids)
}

func lsRandFollow(r *rand.Rand) (lsWorld, lsCall) {
	w := lsRandWorld(r)
	c := lsCall{fn: "follow", list: lsRandList(r, w)}
	c.status = lsPick(r, []animelist.Status{"", "", animelist.StatusCurrent, animelist.StatusPlanning,
		animelist.StatusRepeating, animelist.StatusCompleted, animelist.StatusPaused})
	switch k := r.IntN(10); {
	case k < 5:
		c.id = lsPick(r, lsPool()).ID
	case k < 8:
		c.series = lsRandSeries(r, w)
	case k == 8:
		c.id = lsPick(r, []provider.ExternalID{lsMAL(9000), {Namespace: provider.NSAniList, ID: animelisttest.UnknownID},
			{Namespace: provider.NSAniList, ID: "-3"}, {Namespace: provider.NSAniList, ID: "+3000"}, {}})
	default:
		c.id, c.series = lsAL(3001), 3001
	}
	if r.IntN(10) == 0 {
		c.list.saveErr = "anilist: 503 Service Unavailable"
	}
	if r.IntN(15) == 0 {
		c.list.noWrite = true
	}
	return w, c
}

func lsRandUnfollow(r *rand.Rand) (lsWorld, lsCall) {
	w := lsRandWorld(r)
	c := lsCall{fn: "unfollow", list: lsRandList(r, w), series: lsRandSeries(r, w)}
	c.how = lsPick(r, []UnfollowHow{"", "", UnfollowPause, UnfollowDrop, UnfollowRemove, UnfollowRemove, "forget"})
	c.confirm = r.IntN(3) > 0
	switch r.IntN(12) {
	case 0:
		c.list.saveErr = "anilist: 502 Bad Gateway"
	case 1:
		c.list.deleteErr = "anilist: 502 Bad Gateway"
	case 2:
		c.list.noWrite = true
	}
	return w, c
}

func lsRandCatalog(r *rand.Rand) (lsWorld, lsCall) {
	w := lsRandWorld(r)
	c := lsCall{fn: "add_to_catalog", meta: lsSubset(r, lsPool(), 0.8)}
	switch k := r.IntN(10); {
	case k < 6:
		c.id = lsPick(r, lsPool()).ID
	case k < 8:
		c.id = lsPick(r, []provider.ExternalID{lsMAL(9000), lsMAL(9002), lsMAL(52991)})
	default:
		c.id = provider.ExternalID{Namespace: provider.NSAniList, ID: animelisttest.UnknownID}
	}
	if r.IntN(10) == 0 {
		c.metaDown = true
	}
	return w, c
}
