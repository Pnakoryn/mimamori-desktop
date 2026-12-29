// SPDX-License-Identifier: GPL-3.0-or-later

package wanted

// Writes the Go oracle for mimamori-desktop's port of the store-backed part of internal/wanted
// (#38, packets p5a and p5b): the store reads the calculator uses (local files, library
// folders, downloads, series gates, replacements, first-seen, max release episode, plus
// library.BuildInventory and library.FindAttention over them) and Grace, GlobalPatch,
// GlobalGates and the Calculator (All, Of, Series, Wanted). Every case seeds a fresh store
// through the store API (wall-clock columns pinned afterwards), runs one call and records the
// result and every table it changed. The store has no ID conflicts, so no series is held.
// Needs storedump_oracle_test.go next to it. Run:
// ORACLE_OUT=/path/store_wanted.json go test ./internal/wanted -run TestWriteStoreWantedOracle -count=1

import (
	"context"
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

	"database/sql"

	"github.com/Pnakoryn/mimamori/internal/client"
	"github.com/Pnakoryn/mimamori/internal/gates"
	"github.com/Pnakoryn/mimamori/internal/ledger"
	"github.com/Pnakoryn/mimamori/internal/library"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// swNow is the "now" of every case; swPinned is the value wall-clock columns of the seed get.
var swNow = time.Date(2026, 10, 11, 12, 0, 0, 0, time.UTC)

const swPinned = 1767225600

const swHour = int64(3600)

type swCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want swWant             `json:"want"`
}

// swWant: error_kind says how Rust's error must match: "not_found" (store::Error::NotFound),
// "exact" (the text), "prefix" (starts with error_prefix: a decode error whose rest is
// encoding/json's), "any" (just an error).
type swWant struct {
	Result      any                `json:"result"`
	Error       string             `json:"error,omitempty"`
	ErrorKind   string             `json:"error_kind,omitempty"`
	ErrorPrefix string             `json:"error_prefix,omitempty"`
	ClientTags  []string           `json:"client_tags,omitempty"`
	Tables      map[string][]sdRow `json:"tables"`
}

// swClient is the fake download client: it records the tags it was asked for.
type swClient struct {
	torrents []client.Torrent
	err      error
	tags     []string
}

func (f *swClient) Add(context.Context, client.AddRequest) error { return nil }
func (f *swClient) Remove(context.Context, string, bool) error   { return nil }
func (f *swClient) List(_ context.Context, tag string) ([]client.Torrent, error) {
	f.tags = append(f.tags, tag)
	return f.torrents, f.err
}

// ---- world: what a case seeds ----

type swRel struct {
	hash         string
	series       *int64
	from, to     *int
	batch        bool
	remake       bool
	pub          *int64
	firstSeenAgo int64
}

type swWorld struct {
	series       []store.Series
	files        []store.LocalFile
	folders      []store.LibraryFolder
	downloads    []store.Download
	badEpisodes  map[string]string // download hash -> raw episodes text written with SQL
	releases     []swRel
	ledger       []store.EpisodeTransition
	replacements []store.Replacement
	// replaceFile: replacement index -> path of the file whose id it takes (else OldFileID).
	replaceFile  map[int]string
	seriesGates  map[int64]string
	settings     map[string]string // raw JSON
	rawSettings  map[string]string // written with SQL (not JSON)
	badFolders   map[string]string // folder path -> raw candidates written with SQL
	ledgerUndo   []int             // the TestCalculatorUndoneRejectFollowsChoice season, series 1
	ledgerUndoAt time.Time
}

func swI(n int) *int       { return &n }
func swI64(n int64) *int64 { return &n }
func swF(n float64) *float64 {
	return &n
}
func swT(t time.Time) *time.Time { return &t }

func swAgo(h int64) time.Time { return swNow.Add(-time.Duration(h) * time.Hour) }

func swSeries(id int64, status string, eps, next *int, progress int) store.Series {
	return store.Series{ID: id, TitleRomaji: fmt.Sprintf("Show %d", id), Format: "TV", AiringStatus: status,
		Episodes: eps, NextAiringEp: next, Progress: progress, Monitored: true}
}

func swFile(series int64, path string, ep float64) store.LocalFile {
	id := series
	return store.LocalFile{Path: path, SeriesID: &id, EpFrom: swF(ep), EpTo: swF(ep), Status: store.FilePresent,
		Version: 1, ScannedAt: time.Unix(swPinned, 0), MTime: time.Unix(swPinned-100, 0)}
}

func swDL(series int64, hash string, from, to int, state store.DownloadState, finished *time.Time) store.Download {
	s := series
	return store.Download{InfoHash: hash, SeriesID: &s, EpFrom: swI(from), EpTo: swI(to), State: state,
		AddedAt: swAgo(72), FinishedAt: finished}
}

// build seeds a fresh store with w and pins the wall-clock columns.
func (w swWorld) build(t *testing.T) (*store.Store, string) {
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	s, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = s.Close() })
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, x := range w.series {
		must(s.UpsertSeries(ctx, x))
		if !x.Monitored {
			must(s.SetSeriesMonitored(ctx, x.ID, false))
		}
	}
	for _, f := range w.files {
		must(s.UpsertLocalFile(ctx, f))
	}
	for _, f := range w.folders {
		must(s.UpsertLibraryFolder(ctx, f))
	}
	for _, d := range w.downloads {
		must(s.UpsertDownload(ctx, d))
	}
	for _, r := range w.releases {
		var pub *time.Time
		if r.pub != nil {
			pub = swT(time.Unix(*r.pub, 0))
		}
		must(s.UpsertRelease(ctx, store.Release{InfoHash: r.hash, Source: "nyaa", Title: "[Group] " + r.hash,
			PubDate: pub, Remake: r.remake}, swAgo(r.firstSeenAgo)))
		must(s.SetReleaseMatch(ctx, r.hash, store.ReleaseMatch{SeriesID: r.series, EpFrom: r.from, EpTo: r.to,
			IsBatch: r.batch, Confidence: 0.9}))
	}
	if len(w.ledger) > 0 {
		must(s.ApplyEpisodeTransitions(ctx, w.ledger))
	}
	if len(w.ledgerUndo) > 0 {
		_, err := ledger.Set(ctx, s, 1, w.ledgerUndo, ledger.Skipped, "approval", "rejected in the approval queue", w.ledgerUndoAt)
		must(err)
		_, err = ledger.Unskip(ctx, s, 1, w.ledgerUndo, "", w.ledgerUndoAt)
		must(err)
	}
	var files []store.LocalFile
	if len(w.replaceFile) > 0 {
		files, err = s.ListLocalFiles(ctx)
		must(err)
	}
	for i, x := range w.replacements {
		if p, ok := w.replaceFile[i]; ok {
			k := slices.IndexFunc(files, func(f store.LocalFile) bool { return f.Path == p })
			if k < 0 {
				t.Fatalf("replacement file %q missing", p)
			}
			x.OldFileID = files[k].ID
			x.OldPath = p
		}
		must(s.RequestReplacement(ctx, x))
	}
	for _, id := range slices.Sorted(maps.Keys(w.seriesGates)) {
		must(s.SetSeriesGates(ctx, id, []byte(w.seriesGates[id])))
	}
	for _, k := range slices.Sorted(maps.Keys(w.settings)) {
		must(s.SetSettingJSON(ctx, k, json.RawMessage(w.settings[k])))
	}
	swExec(t, dir, func(db *sql.DB) {
		for _, k := range slices.Sorted(maps.Keys(w.rawSettings)) {
			swSQL(t, db, `INSERT INTO settings (key, value_json, updated_at) VALUES (?, ?, 0)
				ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json`, k, w.rawSettings[k])
		}
		for _, h := range slices.Sorted(maps.Keys(w.badEpisodes)) {
			swSQL(t, db, `UPDATE downloads SET episodes = ? WHERE infohash = ?`, w.badEpisodes[h], h)
		}
		for _, p := range slices.Sorted(maps.Keys(w.badFolders)) {
			swSQL(t, db, `UPDATE library_folders SET candidates = ? WHERE path = ?`, w.badFolders[p], p)
		}
		swSQL(t, db, `UPDATE series SET updated_at = ?`, swPinned)
		swSQL(t, db, `UPDATE settings SET updated_at = ?`, swPinned)
		swSQL(t, db, `UPDATE series_gates SET updated_at = ?`, swPinned)
	})
	return s, dir
}

func mapsKeys[K int64 | string, V any](m map[K]V) []K {
	out := make([]K, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	return out
}

func swExec(t *testing.T, dir string, f func(db *sql.DB)) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	f(db)
}

func swSQL(t *testing.T, db *sql.DB, q string, args ...any) {
	t.Helper()
	if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

// ---- encodings ----

func swOptTime(t *time.Time) any {
	if t == nil {
		return nil
	}
	return t.Unix()
}

func swInts(xs []int) []int {
	if xs == nil {
		return []int{}
	}
	return xs
}

func swStrs(xs []string) []string {
	if xs == nil {
		return []string{}
	}
	return xs
}

func swReport(r Result) map[string]any {
	ex := []map[string]any{}
	for _, e := range r.Excluded {
		var at any
		if !e.At.IsZero() {
			at = e.At.Unix()
		}
		ex = append(ex, map[string]any{"episode": e.Episode, "reason": string(e.Reason), "gate": string(e.Gate),
			"detail": e.Detail, "at": at})
	}
	return map[string]any{
		"series_id": r.SeriesID, "policy": string(r.Policy), "gates": r.Gates, "expected": swInts(r.Expected),
		"wanted": swInts(r.Wanted), "excluded": ex, "uncertain_upper_bound": r.UncertainUpperBound,
		"upper_bound": r.UpperBound, "notes": swStrs(r.Notes), "attention": swStrs(r.Attention),
		"requested": swInts(r.Requested), "replace": swInts(r.Replace),
	}
}

func swReports(rs []Result) []map[string]any {
	out := []map[string]any{}
	for _, r := range rs {
		out = append(out, swReport(r))
	}
	return out
}

func swLocalFile(f store.LocalFile) map[string]any {
	var from, to any
	if f.EpFrom != nil {
		from = *f.EpFrom
	}
	if f.EpTo != nil {
		to = *f.EpTo
	}
	return map[string]any{"id": f.ID, "path": f.Path, "series_id": f.SeriesID, "size": f.Size,
		"mtime": f.MTime.Unix(), "ep_from": from, "ep_to": to, "group": f.Group, "resolution": f.Resolution,
		"version": f.Version, "parsed_json": f.ParsedJSON, "status": string(f.Status), "confidence": f.Confidence,
		"method": f.Method, "reason": f.Reason, "folder_series_id": f.FolderSeriesID, "suggestion": f.Suggestion,
		"scanned_at": f.ScannedAt.Unix(), "context": f.Context}
}

func swFolder(f store.LibraryFolder) map[string]any {
	c := f.Candidates
	if c == nil {
		c = []int64{}
	}
	return map[string]any{"path": f.Path, "series_id": f.SeriesID, "confidence": f.Confidence,
		"method": string(f.Method), "suggestion": f.Suggestion, "candidates": c, "notes": f.Notes,
		"scanned_at": f.ScannedAt.Unix()}
}

func swDownload(d store.Download) map[string]any {
	var eps any
	if d.Episodes != nil {
		eps = d.Episodes
	}
	return map[string]any{"id": d.ID, "info_hash": d.InfoHash, "series_id": d.SeriesID, "ep_from": d.EpFrom,
		"ep_to": d.EpTo, "episodes": eps, "client_id": d.ClientID, "save_path": d.SavePath,
		"state": string(d.State), "added_at": d.AddedAt.Unix(), "finished_at": swOptTime(d.FinishedAt),
		"stalled_since": swOptTime(d.StalledSince), "error": d.Error, "progress": d.Progress}
}

func swSeriesJSON(s store.Series) map[string]any {
	return map[string]any{"id": s.ID, "format": s.Format, "airing_status": s.AiringStatus,
		"episodes": s.Episodes, "next_airing_ep": s.NextAiringEp, "next_airing_at": swOptTime(s.NextAiringAt),
		"list_status": s.ListStatus, "progress": s.Progress, "monitored": s.Monitored}
}

func swSetError(w *swWant, err error) {
	if err == nil {
		return
	}
	w.Error = err.Error()
	msg := err.Error()
	switch {
	case errors.Is(err, store.ErrNotFound):
		w.ErrorKind = "not_found"
	case strings.Contains(msg, "store: decode setting"), strings.Contains(msg, "store: download "),
		strings.Contains(msg, "store: set series gates"):
		w.ErrorKind = "any"
	case strings.Contains(msg, "json") || strings.Contains(msg, "JSON"):
		w.ErrorKind = "prefix"
		for _, p := range []string{"gates: not a JSON object: ", "gates: "} {
			if i := strings.Index(msg, p); i >= 0 {
				w.ErrorPrefix = msg[:i+len(p)]
				break
			}
		}
		if w.ErrorPrefix == "" {
			panic("no prefix in " + msg)
		}
	default:
		w.ErrorKind = "exact"
	}
}

// ---- calls ----

type swCall struct {
	fn        string
	base      *gates.Patch // nil: gates.Default()
	client    *swClient    // nil: no client
	id        int64
	ids       []int64
	of        []int64 // series ids for Of, in this order (read from the store)
	patch     string
	setNow    time.Time
	hasSetNow bool
}

func (c swCall) run(t *testing.T, s *store.Store) (map[string]any, swWant) {
	t.Helper()
	ctx := context.Background()
	call := map[string]any{"fn": c.fn}
	var w swWant
	base := gates.Default()
	if c.base != nil {
		var err error
		if base, err = base.Apply(*c.base); err != nil {
			t.Fatalf("base %v: %v", *c.base, err)
		}
	}
	calc := func() *Calculator {
		call["now"] = swNow.Unix()
		call["base"] = base
		var cl client.DownloadClient
		if c.client != nil {
			ts := []map[string]any{}
			for _, x := range c.client.torrents {
				ts = append(ts, map[string]any{"hash": x.Hash, "state": string(x.State)})
			}
			var e any
			if c.client.err != nil {
				e = c.client.err.Error()
			}
			call["client"] = map[string]any{"torrents": ts, "error": e}
			cl = c.client
		} else {
			call["client"] = nil
		}
		k := New(s, cl)
		k.SetNow(func() time.Time { return swNow })
		k.SetGates(base)
		return k
	}
	var err error
	switch c.fn {
	case "list_local_files":
		var fs []store.LocalFile
		fs, err = s.ListLocalFiles(ctx)
		out := []map[string]any{}
		for _, f := range fs {
			out = append(out, swLocalFile(f))
		}
		w.Result = out
	case "list_library_folders":
		var fs []store.LibraryFolder
		fs, err = s.ListLibraryFolders(ctx)
		out := []map[string]any{}
		for _, f := range fs {
			out = append(out, swFolder(f))
		}
		w.Result = out
	case "list_downloads":
		var ds []store.Download
		ds, err = s.ListDownloads(ctx)
		out := []map[string]any{}
		for _, d := range ds {
			out = append(out, swDownload(d))
		}
		w.Result = out
	case "list_series_gates":
		var m map[int64][]byte
		m, err = s.ListSeriesGates(ctx)
		out := map[string]string{}
		for k, v := range m {
			out[fmt.Sprint(k)] = string(v)
		}
		w.Result = out
	case "set_series_gates":
		call["series_id"], call["patch"], call["now"] = c.id, c.patch, swNow.Unix()
		err = s.SetSeriesGates(ctx, c.id, []byte(c.patch))
	case "clear_series_gates":
		call["series_id"] = c.id
		err = s.ClearSeriesGates(ctx, c.id)
	case "list_replacements":
		call["series_ids"] = c.ids
		if c.ids == nil {
			call["series_ids"] = []int64{}
		}
		var xs []store.Replacement
		xs, err = s.ListReplacements(ctx, c.ids...)
		out := []map[string]any{}
		for _, x := range xs {
			out = append(out, map[string]any{"series_id": x.SeriesID, "episode": x.Episode,
				"old_file_id": x.OldFileID, "old_path": x.OldPath, "info_hash": x.InfoHash,
				"requested_at": x.RequestedAt.Unix(), "requested_by": x.RequestedBy})
		}
		w.Result = out
	case "episode_first_seen":
		call["series_id"] = c.id
		var m map[int]time.Time
		m, err = s.EpisodeFirstSeen(ctx, c.id)
		out := map[string]int64{}
		for k, v := range m {
			out[fmt.Sprint(k)] = v.Unix()
		}
		w.Result = out
	case "max_release_episode":
		call["series_id"] = c.id
		w.Result, err = s.MaxReleaseEpisode(ctx, c.id)
	case "inventory":
		var fs []store.LocalFile
		fs, err = s.ListLocalFiles(ctx)
		out := map[string][]int{}
		for k, v := range library.BuildInventory(fs) {
			out[fmt.Sprint(k)] = v
		}
		w.Result = out
	case "attention":
		var fs []store.LocalFile
		var ds []store.LibraryFolder
		if fs, err = s.ListLocalFiles(ctx); err == nil {
			ds, err = s.ListLibraryFolders(ctx)
		}
		out := map[string][]string{}
		if err == nil {
			for k, v := range library.FindAttention(ds, fs) {
				out[fmt.Sprint(k)] = v
			}
		}
		w.Result = out
	case "grace":
		var d time.Duration
		d, err = Grace(ctx, s)
		w.Result = map[string]any{"nanos": int64(d)}
	case "global_patch":
		var p gates.Patch
		p, err = GlobalPatch(ctx, s)
		if p == nil {
			w.Result = nil
		} else {
			w.Result = p
		}
	case "global_gates":
		call["base"] = base
		var g gates.Config
		g, err = GlobalGates(ctx, s, base)
		if err == nil {
			w.Result = g
		}
	case "all":
		k := calc()
		var rs []Result
		rs, err = k.All(ctx)
		w.Result = swReports(rs)
	case "wanted":
		k := calc()
		var rs []Result
		rs, err = k.Wanted(ctx)
		w.Result = swReports(rs)
	case "series":
		k := calc()
		call["id"] = c.id
		var r Result
		r, err = k.Series(ctx, c.id)
		if err == nil {
			w.Result = swReport(r)
		}
	case "of":
		k := calc()
		var list []store.Series
		js := []map[string]any{}
		for _, id := range c.of {
			x, gerr := s.GetSeries(ctx, id)
			if gerr != nil {
				t.Fatal(gerr)
			}
			list = append(list, x)
			js = append(js, swSeriesJSON(x))
		}
		call["series"] = js
		var rs []Result
		rs, err = k.Of(ctx, list)
		w.Result = swReports(rs)
	default:
		t.Fatalf("unknown fn %s", c.fn)
	}
	if err != nil {
		w.Result = nil
	}
	swSetError(&w, err)
	if c.client != nil {
		w.ClientTags = c.client.tags
	}
	return call, w
}

// ---- the oracle ----

type swOut struct {
	Masked []string `json:"masked"`
	Cases  []swCase `json:"cases"`
}

func TestWriteStoreWantedOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	out := swOut{Masked: []string{"series_gates.updated_at"}}
	add := func(name string, w swWorld, c swCall) {
		t.Helper()
		s, dir := w.build(t)
		seed := sdDump(t, dir)
		call, want := c.run(t, s)
		want.Tables = sdChanged(t, seed, sdDump(t, dir))
		for _, row := range want.Tables["series_gates"] {
			row["updated_at"] = nil // masked: Go writes the wall clock
		}
		out.Cases = append(out.Cases, swCase{Name: name, Seed: seed, Call: call, Want: want})
	}
	for _, sc := range swScenarios() {
		for i, c := range sc.calls {
			add(fmt.Sprintf("%s/%d-%s", sc.name, i, c.fn), sc.world, c)
		}
	}
	r := rand.New(rand.NewPCG(38, 5))
	readFns := []string{"list_local_files", "list_library_folders", "list_downloads", "list_series_gates",
		"set_series_gates", "clear_series_gates", "list_replacements", "episode_first_seen",
		"max_release_episode", "inventory", "attention"}
	for i := range 88 {
		w := swRandWorld(r, true)
		fn := readFns[i%len(readFns)]
		add(fmt.Sprintf("grid-read/%03d-%s", i, fn), w, swRandReadCall(r, w, fn))
	}
	for i := range 40 {
		w := swWorld{settings: map[string]string{}}
		if r.IntN(3) > 0 {
			w.settings[SettingGrace] = swPick(r, swGracePool)
		}
		if r.IntN(3) > 0 {
			w.settings[SettingGates] = swPick(r, swGlobalPool)
		}
		fn := []string{"grace", "global_patch", "global_gates"}[i%3]
		add(fmt.Sprintf("grid-settings/%03d-%s", i, fn), w, swCall{fn: fn, base: swRandBase(r)})
	}
	for i := range 140 {
		w := swRandWorld(r, false)
		c := swRandCalcCall(r, w)
		add(fmt.Sprintf("grid-calc/%03d-%s", i, c.fn), w, c)
	}
	// One case per line: diffs stay readable and the file small.
	var buf strings.Builder
	m, err := json.Marshal(out.Masked)
	if err != nil {
		t.Fatal(err)
	}
	buf.WriteString(`{"masked": ` + string(m) + `,` + "\n" + `"cases": [` + "\n")
	for i, c := range out.Cases {
		b, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		buf.Write(b)
		if i < len(out.Cases)-1 {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("%d cases", len(out.Cases))
}

// ---- named scenarios: the Go tests of the functions ----

type swScenario struct {
	name  string
	world swWorld
	calls []swCall
}

func swPatch(s string) *gates.Patch {
	p, err := gates.ParsePatch([]byte(s))
	if err != nil {
		panic(err)
	}
	return &p
}

func swChoice(choice string) string {
	p, err := gates.SeriesChoicePatch(choice)
	if err != nil {
		panic(err)
	}
	return string(p.JSON())
}

func swScenarios() []swScenario {
	var out []swScenario
	// TestCalculatorEndToEnd.
	e2e := swWorld{
		series: []store.Series{
			swSeries(1, "RELEASING", swI(12), swI(9), 0),
			swSeries(2, "FINISHED", swI(3), nil, 2),
			swSeries(3, "NOT_YET_RELEASED", nil, nil, 0),
		},
		files: []store.LocalFile{swFile(1, "a/01.mkv", 1), swFile(1, "a/02.mkv", 2)},
		downloads: []store.Download{
			swDL(1, "aaa", 3, 4, store.DownloadDownloading, nil),
			swDL(1, "bbb", 5, 5, store.DownloadQueued, nil),
			swDL(1, "ccc", 6, 6, store.DownloadCompleted, swT(swAgo(1))),
			swDL(1, "ddd", 7, 7, store.DownloadCompleted, swT(swAgo(100))),
			swDL(1, "eee", 8, 8, store.DownloadFailed, nil),
		},
	}
	fc := func() *swClient {
		return &swClient{torrents: []client.Torrent{
			{Hash: "AAA", State: client.StateDownloading}, {Hash: "bbb", State: client.StateCompleted}}}
	}
	out = append(out, swScenario{"end-to-end", e2e, []swCall{
		{fn: "series", id: 1, client: fc()}, {fn: "all", client: fc()}, {fn: "wanted", client: fc()},
		{fn: "series", id: 1}, {fn: "of", of: []int64{3, 1}, client: fc()}, {fn: "series", id: 99, client: fc()},
		{fn: "list_downloads"}, {fn: "inventory"},
	}})
	ov := e2e
	ov.seriesGates = map[int64]string{2: `{"list_progress":{"enabled":true}}`}
	out = append(out, swScenario{"end-to-end-override", ov, []swCall{
		{fn: "all", client: fc()}, {fn: "series", id: 2}, {fn: "list_series_gates"},
		{fn: "clear_series_gates", id: 2}, {fn: "clear_series_gates", id: 1},
		{fn: "set_series_gates", id: 2, patch: `{"list_progress":{"enabled":false}}`},
		{fn: "set_series_gates", id: 3, patch: `{"look_ahead":{"enabled":true,"max":2}}`},
		{fn: "set_series_gates", id: 2, patch: `not json`}, {fn: "set_series_gates", id: 2, patch: `[1]`},
		{fn: "set_series_gates", id: 77, patch: `{}`},
	}})
	gl := e2e
	gl.settings = map[string]string{SettingGates: `{"list_progress":{"enabled":true}}`}
	out = append(out, swScenario{"end-to-end-global", gl, []swCall{
		{fn: "series", id: 2}, {fn: "all"}, {fn: "global_patch"}, {fn: "global_gates"},
	}})
	gl2 := gl
	gl2.seriesGates = map[int64]string{2: `{"list_progress":{"enabled":false}}`}
	out = append(out, swScenario{"end-to-end-global-override", gl2, []swCall{
		{fn: "series", id: 2}, {fn: "wanted", client: fc()},
	}})
	// TestCalculatorClientErrorAborts.
	out = append(out, swScenario{"client-error", swWorld{series: []store.Series{swSeries(1, "FINISHED", swI(1), nil, 0)}},
		[]swCall{{fn: "all", client: &swClient{err: errors.New("boom")}},
			{fn: "series", id: 1, client: &swClient{err: errors.New("connection refused")}},
			{fn: "wanted", client: &swClient{}}}})
	// TestGlobalSettings.
	for _, g := range []string{`"6h"`, `"24h0m0s"`, `"0s"`, `"-1h"`, `"abc"`, `""`, `null`, `5`, `"1h30m"`,
		`"1.5h"`, `"1500ms"`, `"2562047h"`, `"2562048h"`, `"+3h"`, `"1h1m1s1ms1us1ns"`, `"0"`, `"3µs"`, `"7h "`} {
		out = append(out, swScenario{"grace " + g, swWorld{settings: map[string]string{SettingGrace: g}},
			[]swCall{{fn: "grace"}}})
	}
	out = append(out, swScenario{"grace-unset", swWorld{}, []swCall{{fn: "grace"}, {fn: "global_patch"},
		{fn: "global_gates"}, {fn: "global_gates", base: swPatch(`{"look_ahead":{"enabled":true}}`)}}})
	out = append(out, swScenario{"grace-not-json", swWorld{rawSettings: map[string]string{SettingGrace: `6h`}},
		[]swCall{{fn: "grace"}}})
	for _, g := range []string{`{"look_ahead":{"enabled":true,"max":2}}`, `{"look_ahead":{"bogus":1}}`, `{}`,
		`null`, `[1]`, `"x"`, `{"look_ahead":{"max":-1}}`, `{"nope":true}`, swChoice(gates.SeriesNewOnly),
		`{"list_status":{"enabled":true,"statuses":["CURRENT"]},"air_date":{"enabled":true,"days":3}}`,
		`{"run_caps":{"enabled":true,"per_run":2}}`} {
		out = append(out, swScenario{"global gates " + g, swWorld{
			series:   []store.Series{swSeries(1, "FINISHED", swI(3), nil, 1)},
			settings: map[string]string{SettingGates: g}},
			[]swCall{{fn: "global_patch"}, {fn: "global_gates"}, {fn: "all"}}})
	}
	out = append(out, swScenario{"global-gates-not-json", swWorld{
		series: []store.Series{swSeries(1, "FINISHED", swI(3), nil, 1)}, rawSettings: map[string]string{SettingGates: `{`}},
		[]swCall{{fn: "global_patch"}, {fn: "global_gates"}, {fn: "all"}}})
	// A bad per-series override aborts the calculation.
	out = append(out, swScenario{"bad-series-override", swWorld{
		series:      []store.Series{swSeries(1, "FINISHED", swI(3), nil, 1), swSeries(2, "FINISHED", swI(2), nil, 0)},
		seriesGates: map[int64]string{2: `{"look_ahead":{"bogus":1}}`}},
		[]swCall{{fn: "all"}, {fn: "series", id: 1}, {fn: "series", id: 2}, {fn: "of", of: []int64{1}}}})
	out = append(out, swScenario{"invalid-series-override", swWorld{
		series:      []store.Series{swSeries(1, "FINISHED", swI(3), nil, 1)},
		seriesGates: map[int64]string{1: `{"look_ahead":{"enabled":true,"max":-2}}`}},
		[]swCall{{fn: "all"}}})
	// TestCalculatorReadsLedger.
	at := swAgo(0)
	out = append(out, swScenario{"reads-ledger", swWorld{
		series: []store.Series{swSeries(1, "FINISHED", swI(4), nil, 0)},
		ledger: []store.EpisodeTransition{
			{SeriesID: 1, Episode: 1, To: store.EpisodeAcquiredRemoved, Actor: "library", At: at},
			{SeriesID: 1, Episode: 2, To: store.EpisodeWanted, Actor: "dispatch", Reason: "stalled", At: at},
			{SeriesID: 1, Episode: 3, To: store.EpisodeWanted, Actor: "user", Reason: "requested again", At: at},
		}}, []swCall{{fn: "series", id: 1}, {fn: "all"}}})
	// TestCalculatorUndoneRejectFollowsChoice.
	next := swNow.Add(24 * time.Hour)
	undo := swWorld{
		series: []store.Series{{ID: 1, TitleRomaji: "Show", AiringStatus: "RELEASING", Episodes: swI(12),
			NextAiringEp: swI(9), NextAiringAt: &next, ListStatus: "CURRENT", Monitored: true}},
		ledgerUndo: []int{1, 2, 3, 4, 5, 6, 7, 8}, ledgerUndoAt: swNow,
	}
	for _, ch := range []string{gates.SeriesAllMissing, gates.SeriesNothing, gates.SeriesNewOnly} {
		w := undo
		w.seriesGates = map[int64]string{1: swChoice(ch)}
		out = append(out, swScenario{"undone-reject " + ch, w, []swCall{{fn: "series", id: 1}}})
	}
	// TestSeriesGatesAndDownloads, TestEpisodeFirstSeen, TestMaxReleaseEpisode,
	// TestLibraryFolderCandidates.
	rel := func(hash string, from, to int, batch, remake bool, pub int64) swRel {
		return swRel{hash: hash, series: swI64(1), from: swI(from), to: swI(to), batch: batch, remake: remake,
			pub: swI64(pub), firstSeenAgo: 1}
	}
	fs := swWorld{series: []store.Series{{ID: 1, Monitored: true}}, releases: []swRel{
		rel("a", 1, 1, false, false, 500), rel("b", 1, 1, false, false, 300), rel("c", 2, 2, false, true, 100),
		rel("d", 1, 12, true, false, 50), rel("e", 3, 3, false, false, 700),
		{hash: "f", series: swI64(1), from: swI(4), to: swI(4), firstSeenAgo: 2}, // no pub date
		{hash: "g", series: swI64(1), firstSeenAgo: 2},                           // no episodes
	}}
	out = append(out, swScenario{"first-seen", fs, []swCall{{fn: "episode_first_seen", id: 1},
		{fn: "episode_first_seen", id: 2}, {fn: "max_release_episode", id: 1}, {fn: "max_release_episode", id: 2}}})
	mx := swWorld{series: []store.Series{{ID: 1, Monitored: true}}, releases: []swRel{
		{hash: "a", series: swI64(1), from: swI(1), to: swI(3), firstSeenAgo: 1},
		{hash: "b", series: swI64(1), from: swI(1), to: swI(12), firstSeenAgo: 1},
		{hash: "c", series: swI64(1), from: swI(1), to: swI(30), remake: true, firstSeenAgo: 1},
	}}
	out = append(out, swScenario{"max-release", mx, []swCall{{fn: "max_release_episode", id: 1}}})
	fins := swT(time.Unix(2000, 0))
	dl := swWorld{series: []store.Series{{ID: 1, Monitored: true}}, downloads: []store.Download{
		{InfoHash: "abc", SeriesID: swI64(1), EpFrom: swI(1), EpTo: swI(3), State: store.DownloadCompleted,
			AddedAt: time.Unix(1000, 0), FinishedAt: fins, Progress: 1},
		{InfoHash: "DEF", EpFrom: swI(4), EpTo: swI(5), Episodes: []int{5}, ClientID: "c1", SavePath: "/dl",
			State: store.DownloadStalled, AddedAt: time.Unix(1100, 0), StalledSince: swT(time.Unix(1200, 0)),
			Error: "slow", Progress: 0.25},
		{InfoHash: "ghi", State: store.DownloadRemoved, AddedAt: time.Unix(1300, 0), Episodes: []int{}},
	}}
	out = append(out, swScenario{"downloads", dl, []swCall{{fn: "list_downloads"}}})
	bad := dl
	bad.badEpisodes = map[string]string{"ghi": "not json"}
	out = append(out, swScenario{"downloads-bad-episodes", bad, []swCall{{fn: "list_downloads"},
		{fn: "all"}}})
	fo := swWorld{folders: []store.LibraryFolder{
		{Path: "Tied", Method: store.FolderNone, Candidates: []int64{101921, 112641}, ScannedAt: time.Unix(1, 0)},
		{Path: "Plain", Method: store.FolderNone, ScannedAt: time.Unix(1, 0)},
	}}
	out = append(out, swScenario{"folders", fo, []swCall{{fn: "list_library_folders"}}})
	bf := fo
	bf.badFolders = map[string]string{"Tied": "1,x"}
	out = append(out, swScenario{"folders-bad-candidates", bf, []swCall{{fn: "list_library_folders"},
		{fn: "attention"}}})
	// Attention: a tied folder, an unmapped folder's guess, a file's own guess, mapped folders.
	sa := swSeries(10, "FINISHED", swI(12), nil, 0)
	sb := swSeries(11, "FINISHED", swI(12), nil, 0)
	unk := func(path string, sugg *int64, conf float64, folder *int64) store.LocalFile {
		return store.LocalFile{Path: path, Status: store.FileUnknown, Suggestion: sugg, Confidence: conf,
			FolderSeriesID: folder, ScannedAt: time.Unix(swPinned, 0)}
	}
	att := swWorld{
		series: []store.Series{sa, sb},
		folders: []store.LibraryFolder{
			{Path: "Kaguya", Method: store.FolderNone, Candidates: []int64{10, 11}, ScannedAt: time.Unix(1, 0)},
			{Path: "Guess", Method: store.FolderNone, Suggestion: swI64(11), Confidence: 0.7, ScannedAt: time.Unix(1, 0)},
			{Path: "Weak", Method: store.FolderNone, Suggestion: swI64(11), Confidence: 0.69, ScannedAt: time.Unix(1, 0)},
			{Path: "Mapped", SeriesID: swI64(10), Method: store.FolderManual, Confidence: 1, ScannedAt: time.Unix(1, 0)},
			{Path: "Mapped/Sub", Method: store.FolderNone, Suggestion: swI64(11), Confidence: 0.9, ScannedAt: time.Unix(1, 0)},
			{Path: `Odd "name" \ 日本`, Method: store.FolderNone, Suggestion: swI64(10), Confidence: 0.8, ScannedAt: time.Unix(1, 0)},
		},
		files: []store.LocalFile{
			unk("Kaguya/01.mkv", nil, 0, nil), unk("Kaguya/02.mkv", swI64(10), 0.9, nil),
			unk("Guess/x.mkv", nil, 0, nil), unk("Weak/x.mkv", nil, 0, nil), unk("Weak/y.mkv", swI64(10), 0.7, nil),
			unk("Mapped/z.mkv", swI64(11), 0.9, nil), unk("Mapped/Sub/z.mkv", swI64(11), 0.9, nil),
			unk("loose.mkv", swI64(11), 0.95, nil), unk("loose2.mkv", swI64(11), 0.5, nil),
			unk("Deep/er/one.mkv", swI64(10), 0.7, nil), unk("Kaguya/hinted.mkv", swI64(10), 0.9, swI64(10)),
			unk(`Odd "name" \ 日本/a.mkv`, nil, 0, nil),
			swFile(10, "Mapped/03.mkv", 3), swFile(11, "Guess/05.mkv", 5),
		},
	}
	out = append(out, swScenario{"attention", att, []swCall{{fn: "attention"}, {fn: "all"}, {fn: "inventory"},
		{fn: "list_local_files"}, {fn: "list_library_folders"}}})
	// Inventory: fractions, ranges, negatives, statuses, a huge range.
	inv := swWorld{
		series: []store.Series{sa},
		files: []store.LocalFile{
			swFile(10, "S/01.mkv", 1), swFile(10, "S/01v2.mkv", 1), swFile(10, "S/02.5.mkv", 2.5),
			{Path: "S/03-05.mkv", SeriesID: swI64(10), EpFrom: swF(3), EpTo: swF(5), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/5.5-7.mkv", SeriesID: swI64(10), EpFrom: swF(5.5), EpTo: swF(7), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/neg.mkv", SeriesID: swI64(10), EpFrom: swF(-1.5), EpTo: swF(0), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/huge.mkv", SeriesID: swI64(10), EpFrom: swF(1), EpTo: swF(6000), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/edge.mkv", SeriesID: swI64(10), EpFrom: swF(100), EpTo: swF(5100), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/ign.mkv", SeriesID: swI64(10), EpFrom: swF(9), EpTo: swF(9), Status: store.FileIgnored, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/unk.mkv", SeriesID: swI64(10), EpFrom: swF(10), EpTo: swF(10), Status: store.FileUnknown, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/noep.mkv", SeriesID: swI64(10), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
			{Path: "S/nos.mkv", EpFrom: swF(11), EpTo: swF(11), Status: store.FilePresent, ScannedAt: time.Unix(swPinned, 0)},
		},
	}
	out = append(out, swScenario{"inventory", inv, []swCall{{fn: "inventory"}, {fn: "list_local_files"}}})
	// Replacements: still present and holding the episode, renamed away, re-identified.
	rep := swWorld{
		series: []store.Series{sa, sb},
		files:  []store.LocalFile{swFile(10, "A/01.mkv", 1), swFile(10, "A/02.mkv", 2), swFile(11, "B/01.mkv", 1)},
		replacements: []store.Replacement{
			{SeriesID: 10, Episode: 1, InfoHash: "ABC", RequestedAt: time.Unix(5000, 0), RequestedBy: "user"},
			{SeriesID: 10, Episode: 3, InfoHash: "", RequestedAt: time.Unix(5001, 0), RequestedBy: "user"},
			{SeriesID: 10, Episode: 4, OldFileID: 999, OldPath: "gone.mkv", RequestedAt: time.Unix(5002, 0), RequestedBy: "api"},
			{SeriesID: 11, Episode: 1, RequestedAt: time.Unix(5003, 0), RequestedBy: "user"},
			{SeriesID: 10, Episode: 2, RequestedAt: time.Unix(5004, 0), RequestedBy: "user"},
		},
		replaceFile: map[int]string{0: "A/01.mkv", 1: "A/02.mkv", 3: "A/01.mkv", 4: "A/02.mkv"},
		downloads:   []store.Download{swDL(10, "rep2", 2, 2, store.DownloadDownloading, nil)},
	}
	out = append(out, swScenario{"replacements", rep, []swCall{{fn: "all"}, {fn: "list_replacements"},
		{fn: "list_replacements", ids: []int64{11}}, {fn: "list_replacements", ids: []int64{11, 10, 42}}}})
	// The fallbacks for the episode count and the first-seen dates (air-date gate on).
	fb := swWorld{
		series: []store.Series{
			swSeries(20, "RELEASING", swI(12), nil, 0), swSeries(21, "CANCELLED", swI(12), nil, 0),
			swSeries(22, "FINISHED", nil, nil, 0), swSeries(23, "FINISHED", swI(0), nil, 0),
			swSeries(24, "HIATUS", nil, swI(4), 0),
			{ID: 25, AiringStatus: "RELEASING", Episodes: swI(12), NextAiringEp: swI(6), Monitored: false},
		},
		releases: []swRel{
			{hash: "r1", series: swI64(20), from: swI(1), to: swI(7), batch: true, pub: swI64(swNow.Unix() - 20*86400), firstSeenAgo: 1},
			{hash: "r2", series: swI64(20), from: swI(8), to: swI(8), pub: swI64(swNow.Unix() - 2*86400), firstSeenAgo: 1},
			{hash: "r3", series: swI64(21), from: swI(1), to: swI(5), batch: true, firstSeenAgo: 1},
			{hash: "r4", series: swI64(22), from: swI(3), to: swI(3), pub: swI64(swNow.Unix() - 3*86400), firstSeenAgo: 1},
			{hash: "r5", series: swI64(23), from: swI(2), to: swI(2), pub: swI64(swNow.Unix() - 30*86400), firstSeenAgo: 1},
			{hash: "r6", series: swI64(24), from: swI(9), to: swI(9), remake: true, firstSeenAgo: 1},
			{hash: "r7", series: swI64(25), from: swI(5), to: swI(5), pub: swI64(swNow.Unix() - 86400), firstSeenAgo: 1},
		},
	}
	out = append(out, swScenario{"fallbacks", fb, []swCall{{fn: "all"},
		{fn: "all", base: swPatch(`{"air_date":{"enabled":true,"days":7}}`)},
		{fn: "of", of: []int64{25, 20}, base: swPatch(`{"air_date":{"enabled":true,"days":7}}`)}}})
	// The client overrides the recorded state; hashes compare without case; unknown hashes.
	cl := swWorld{
		series: []store.Series{swSeries(30, "FINISHED", swI(10), nil, 0)},
		downloads: []store.Download{
			swDL(30, "q1", 1, 1, store.DownloadCompleted, swT(swAgo(2))),
			swDL(30, "Q2", 2, 2, store.DownloadFailed, nil),
			swDL(30, "q3", 3, 3, store.DownloadRemoved, nil),
			swDL(30, "q4", 4, 4, store.DownloadQueued, nil),
			swDL(30, "q5", 5, 6, store.DownloadStalled, nil),
			swDL(30, "q6", 7, 7, store.DownloadCompleted, nil),
			swDL(30, "q7", 9, 8, store.DownloadQueued, nil),
			{InfoHash: "q8", SeriesID: swI64(30), EpTo: swI(10), State: store.DownloadQueued, AddedAt: swAgo(1)},
		},
	}
	out = append(out, swScenario{"client-states", cl, []swCall{{fn: "all"},
		{fn: "all", client: &swClient{torrents: []client.Torrent{
			{Hash: "Q1", State: client.StateDownloading}, {Hash: "q2", State: client.StateQueued},
			{Hash: "q3", State: client.StateStalled}, {Hash: "q4", State: client.StateFailed},
			{Hash: "q5", State: client.StateCompleted}, {Hash: "zz", State: client.StateDownloading},
			{Hash: "q6", State: client.StateCompleted}, {Hash: "Q6", State: client.StateQueued},
		}}}}})
	return out
}

// ---- generated grid ----

func swPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

var (
	swStatuses  = []string{"FINISHED", "RELEASING", "NOT_YET_RELEASED", "CANCELLED", "HIATUS", "RELEASING", "FINISHED"}
	swFormats   = []string{"TV", "TV", "TV_SHORT", "MOVIE", "OVA", "ONA", "SPECIAL", ""}
	swListStats = []string{"CURRENT", "PLANNING", "COMPLETED", "DROPPED", "PAUSED", "REPEATING", ""}
	swEpStates  = []store.EpisodeState{store.EpisodeWanted, store.EpisodeDownloading, store.EpisodeOnDisk, store.EpisodeUpgrading, store.EpisodeAcquiredRemoved, store.EpisodeWatched, store.EpisodeSkipped, store.EpisodeBlocked, store.EpisodeUnavailable}
	swActors    = []string{"library", "dispatch", "list", "user", "undo", "approval"}
	swDLStates  = []store.DownloadState{store.DownloadQueued, store.DownloadDownloading, store.DownloadCompleted, store.DownloadCompleted, store.DownloadFailed, store.DownloadStalled, store.DownloadRemoved}
	swCLStates  = []client.State{client.StateQueued, client.StateDownloading, client.StateCompleted, client.StateStalled, client.StateFailed}
	swGracePool = []string{`"24h0m0s"`, `"48h"`, `"6h"`, `"0s"`, `"-1h"`, `"abc"`, `"1h30m"`, `"72h"`, `"1.5h"`, `null`}
	swPatchPool = []string{
		`{"list_progress":{"enabled":true}}`, `{"list_progress":{"enabled":true,"offset":1}}`,
		`{"look_ahead":{"enabled":true,"max":2}}`, `{"look_ahead":{"enabled":true}}`,
		`{"air_date":{"enabled":true,"days":7}}`, `{"air_date":{"enabled":true}}`,
		`{"list_status":{"enabled":true}}`, `{"list_status":{"enabled":true,"statuses":["CURRENT"],"planning_only_airing":false}}`,
		`{"format":{"enabled":true,"movies":false,"ova":false}}`, `{"format":{"enabled":true,"specials":false}}`,
		`{"list_progress":{"enabled":false},"air_date":{"enabled":true,"days":30}}`, `{}`,
	}
	swSeriesPatchPool = append(slices.Clone(swPatchPool), swChoice(gates.SeriesAllMissing),
		swChoice(gates.SeriesNewOnly), swChoice(gates.SeriesNothing), swChoice(gates.SeriesFollow))
	swGlobalPool = append(slices.Clone(swPatchPool), `{"run_caps":{"enabled":true,"per_run":1}}`, `null`)
)

func swRandBase(r *rand.Rand) *gates.Patch {
	if r.IntN(10) < 7 {
		return nil
	}
	return swPatch(swPick(r, swPatchPool))
}

func swHash(r *rand.Rand) string {
	const hex = "0123456789abcdefABCDEF"
	b := make([]byte, 10)
	for i := range b {
		b[i] = hex[r.IntN(len(hex))]
	}
	return string(b)
}

// swRandWorld builds a random store. reads: also odd rows the store reads must handle.
func swRandWorld(r *rand.Rand, reads bool) swWorld {
	w := swWorld{seriesGates: map[int64]string{}, settings: map[string]string{}, replaceFile: map[int]string{}}
	ids := slices.Clone([]int64{1, 2, 3, 21, 130003})
	r.Shuffle(len(ids), func(i, k int) { ids[i], ids[k] = ids[k], ids[i] })
	ids = ids[:1+r.IntN(4)]
	slices.Sort(ids)
	hashes := map[string]bool{}
	fileN := 0
	for _, id := range ids {
		s := store.Series{ID: id, TitleRomaji: fmt.Sprintf("Show %d", id), Format: swPick(r, swFormats),
			AiringStatus: swPick(r, swStatuses), ListStatus: swPick(r, swListStats), Monitored: r.IntN(8) > 0}
		switch k := r.IntN(20); {
		case k < 4:
		case k == 4:
			s.Episodes = swI(0)
		default:
			s.Episodes = swI(1 + r.IntN(26))
		}
		top := 12
		if s.Episodes != nil && *s.Episodes > 0 {
			top = *s.Episodes
		}
		if s.AiringStatus == "RELEASING" && r.IntN(4) > 0 || r.IntN(10) == 0 {
			s.NextAiringEp = swI(1 + r.IntN(top+1))
			if r.IntN(5) > 0 {
				at := swNow.Add(time.Duration(r.IntN(9*24)-48) * time.Hour)
				s.NextAiringAt = &at
			}
		}
		s.Progress = r.IntN(top + 1)
		w.series = append(w.series, s)
		folder := fmt.Sprintf("Show %d", id)
		// Files.
		for range r.IntN(top/2 + 2) {
			fileN++
			ep := float64(1 + r.IntN(top+1))
			f := store.LocalFile{Path: fmt.Sprintf("%s/%02d-%d.mkv", folder, int(ep), fileN), SeriesID: swI64(id),
				EpFrom: swF(ep), EpTo: swF(ep), Status: store.FilePresent, Version: 1 + r.IntN(2),
				ScannedAt: time.Unix(swPinned-int64(r.IntN(1000)), 0), Size: int64(r.IntN(1 << 30)),
				Group: swPick(r, []string{"", "SubsPlease", "Erai-raws"}), Resolution: swPick(r, []string{"", "1080p", "720p"}),
				Confidence: swPick(r, []float64{0, 0.8, 1})}
			switch k := r.IntN(20); {
			case k == 0:
				f.EpFrom, f.EpTo = swF(ep+0.5), swF(ep+0.5)
			case k == 1:
				f.EpTo = swF(ep + float64(r.IntN(4)))
			case k == 2:
				f.EpFrom, f.EpTo = nil, nil
			case k == 3:
				f.Status = store.FileIgnored
			case k == 4 || k == 5:
				f.Status = store.FileUnknown
				f.SeriesID = nil
				if r.IntN(2) == 0 {
					f.Suggestion = swI64(swPick(r, ids))
					f.Confidence = swPick(r, []float64{0.5, 0.7, 0.9})
				}
				if r.IntN(4) == 0 {
					f.FolderSeriesID = swI64(id)
				}
			case k == 6:
				f.Path = fmt.Sprintf("loose-%d.mkv", fileN)
				f.Status = store.FileUnknown
				f.SeriesID = nil
				f.Suggestion = swI64(swPick(r, ids))
				f.Confidence = swPick(r, []float64{0.6, 0.7, 1})
			case k == 7:
				f.Path = fmt.Sprintf("Tied/%d.mkv", fileN)
				f.Status = store.FileUnknown
				f.SeriesID = nil
			}
			w.files = append(w.files, f)
		}
		// The series folder.
		fo := store.LibraryFolder{Path: folder, Method: store.FolderNone, ScannedAt: time.Unix(swPinned, 0)}
		switch r.IntN(4) {
		case 0, 1:
			fo.SeriesID, fo.Method, fo.Confidence = swI64(id), swPick(r, []store.FolderMethod{store.FolderAuto, store.FolderManual, store.FolderCreated}), 1
		case 2:
			fo.Suggestion, fo.Confidence = swI64(swPick(r, ids)), swPick(r, []float64{0.5, 0.7, 0.85})
		}
		if r.IntN(5) > 0 {
			w.folders = append(w.folders, fo)
		}
		// Downloads.
		for range r.IntN(5) {
			h := swHash(r)
			if hashes[strings.ToLower(h)] {
				continue
			}
			hashes[strings.ToLower(h)] = true
			from := 1 + r.IntN(top)
			d := store.Download{InfoHash: h, SeriesID: swI64(id), EpFrom: swI(from), EpTo: swI(from + r.IntN(3)),
				State: swPick(r, swDLStates), AddedAt: swAgo(int64(r.IntN(200))), Progress: swPick(r, []float64{0, 0.5, 1})}
			if d.State == store.DownloadCompleted && r.IntN(5) > 0 {
				d.FinishedAt = swT(swAgo(int64(r.IntN(100))))
			} else if r.IntN(10) == 0 {
				d.FinishedAt = swT(swAgo(int64(r.IntN(100))))
			}
			if d.State == store.DownloadStalled {
				d.StalledSince = swT(swAgo(int64(r.IntN(10))))
			}
			switch r.IntN(12) {
			case 0:
				d.EpFrom, d.EpTo = nil, nil
			case 1:
				d.SeriesID = nil
			case 2:
				d.Episodes = []int{from}
			case 3:
				d.EpTo = swI(from - 1) // an empty range
			}
			w.downloads = append(w.downloads, d)
		}
		// Releases.
		for range r.IntN(5) {
			h := swHash(r)
			if hashes[strings.ToLower(h)] {
				continue
			}
			hashes[strings.ToLower(h)] = true
			from := 1 + r.IntN(top+3)
			rl := swRel{hash: h, series: swI64(id), from: swI(from), to: swI(from), remake: r.IntN(7) == 0,
				firstSeenAgo: int64(r.IntN(50))}
			if r.IntN(4) == 0 {
				rl.to, rl.batch = swI(from+r.IntN(12)), true
			} else if r.IntN(10) == 0 {
				rl.batch = true
			}
			if r.IntN(10) > 0 {
				rl.pub = swI64(swNow.Unix() - int64(r.IntN(60*24))*swHour)
			}
			if r.IntN(12) == 0 {
				rl.from, rl.to = nil, nil
			}
			w.releases = append(w.releases, rl)
		}
		// Ledger.
		seen := map[int]bool{}
		for range r.IntN(5) {
			ep := 1 + r.IntN(top+1)
			if seen[ep] {
				continue
			}
			seen[ep] = true
			w.ledger = append(w.ledger, store.EpisodeTransition{SeriesID: id, Episode: ep, To: swPick(r, swEpStates),
				Actor: swPick(r, swActors), Reason: swPick(r, []string{"", "stalled", "requested again"}),
				At: swAgo(int64(r.IntN(100)))})
		}
		// Gates.
		if r.IntN(10) < 3 {
			w.seriesGates[id] = swPick(r, swSeriesPatchPool)
		}
	}
	// Replacements, over the present files with a series.
	var present []store.LocalFile
	for _, f := range w.files {
		if f.Status == store.FilePresent && f.SeriesID != nil && f.EpFrom != nil {
			present = append(present, f)
		}
	}
	taken := map[[2]int64]bool{}
	for range r.IntN(3) {
		if len(present) == 0 {
			break
		}
		f := swPick(r, present)
		x := store.Replacement{SeriesID: *f.SeriesID, Episode: int(*f.EpFrom), InfoHash: swHash(r),
			RequestedAt: swAgo(int64(r.IntN(50))), RequestedBy: "user"}
		switch r.IntN(5) {
		case 0:
			x.Episode++
		case 1:
			x.OldFileID, x.OldPath = 9999, "gone.mkv"
		case 2:
			x.SeriesID = swPick(r, ids)
		}
		if taken[[2]int64{x.SeriesID, int64(x.Episode)}] {
			continue
		}
		taken[[2]int64{x.SeriesID, int64(x.Episode)}] = true
		if x.OldFileID == 0 {
			w.replaceFile[len(w.replacements)] = f.Path
		}
		w.replacements = append(w.replacements, x)
	}
	// A tied folder.
	if r.IntN(4) == 0 && len(ids) > 1 {
		w.folders = append(w.folders, store.LibraryFolder{Path: "Tied", Method: store.FolderNone,
			Candidates: []int64{ids[1], ids[0]}, ScannedAt: time.Unix(swPinned, 0)})
	}
	// Settings.
	if r.IntN(2) == 0 {
		w.settings[SettingGrace] = swPick(r, swGracePool)
	}
	if r.IntN(10) < 4 {
		w.settings[SettingGates] = swPick(r, swGlobalPool)
	}
	if reads && r.IntN(15) == 0 && len(w.downloads) > 0 {
		w.badEpisodes = map[string]string{w.downloads[0].InfoHash: "[1,"}
	}
	return w
}

func swRandReadCall(r *rand.Rand, w swWorld, fn string) swCall {
	c := swCall{fn: fn}
	ids := []int64{999}
	for _, s := range w.series {
		ids = append(ids, s.ID)
	}
	c.id = swPick(r, ids)
	switch fn {
	case "set_series_gates":
		c.patch = swPick(r, append(slices.Clone(swSeriesPatchPool), `not json`, `[1]`, `"x"`, `{"a":{"b":[1,2]}}`))
	case "list_replacements":
		switch r.IntN(3) {
		case 1:
			c.ids = []int64{c.id}
		case 2:
			c.ids = []int64{swPick(r, ids), swPick(r, ids)}
		}
	}
	return c
}

func swRandCalcCall(r *rand.Rand, w swWorld) swCall {
	c := swCall{base: swRandBase(r)}
	switch k := r.IntN(20); {
	case k < 8:
		c.fn = "all"
	case k < 12:
		c.fn = "wanted"
	case k < 17:
		c.fn = "series"
		c.id = swPick(r, w.series).ID
		if r.IntN(15) == 0 {
			c.id = 999
		}
	default:
		c.fn = "of"
		for _, s := range w.series {
			if r.IntN(3) > 0 {
				c.of = append(c.of, s.ID)
			}
		}
		r.Shuffle(len(c.of), func(i, k int) { c.of[i], c.of[k] = c.of[k], c.of[i] })
	}
	if r.IntN(10) < 7 {
		cl := &swClient{}
		for _, d := range w.downloads {
			if r.IntN(2) == 0 {
				h := d.InfoHash
				if r.IntN(2) == 0 {
					h = strings.ToUpper(h)
				}
				cl.torrents = append(cl.torrents, client.Torrent{Hash: h, State: swPick(r, swCLStates)})
			}
		}
		if r.IntN(5) == 0 {
			cl.torrents = append(cl.torrents, client.Torrent{Hash: swHash(r), State: swPick(r, swCLStates)})
		}
		if r.IntN(30) == 0 {
			cl.err = errors.New("dial tcp 127.0.0.1:8080: connection refused")
		}
		c.client = cl
	}
	return c
}
