// SPDX-License-Identifier: GPL-3.0-or-later

package dispatch

// Writes the Go oracle for mimamori-desktop's port of internal/dispatch (step 9, #109):
// Dispatch, Track, Approve and Grab over a seeded v0.1.0 store with a fake download client
// that records every call, plus the dispatcher's pure parts.
//
// Options: Root is a temp folder written as "/library" everywhere (rows, paths, errors);
// FolderTemplate "{title}"; Category "anime" in the cases of the Go tests, "" in the grid;
// StallTimeout and ApprovalExpiry as call.options says (seconds); Queue (mode "approve") per
// case. Left out (not in the desktop): DryRun, DownloadDir (move.go), Organiser (organise off),
// Layout (Jellyfin), Torznab link resolving (every pick's source is "" or "nyaa", which
// resolves nothing), upgrades, canary, cancel, links. A rescanner is always set: a fake that
// records the series it was asked to rescan (want.rescanned) and fails with call.rescan_error
// when that is not empty. The plan holds picks only, so Dispatch saves no planner decisions:
// the decisions rows are the "not dispatched" ones of a failed or paused pick (run_id set).
//
// Disk guard: call.space is null (no guard) or {"min", "dirs": [{"path", "free", "error"}]}:
// a diskguard.Guard over those folders with Free injected (error text set: unmeasurable) and
// the store as its State, so a stored settings row "disk_space.low" = true holds a low state
// while a folder cannot be measured.
//
// Fake client (call.client, the torrents before the call, and want.client_after, after it):
//
//	{"torrents": [torrent], "list_error", "add_error", "add_errors": {hash: text},
//	 "refused": [hash], "remove_error"}
//	torrent = {hash, name, state, progress, save_path, seeds, eta (seconds), tags, category,
//	  stopped, downloaded, client_state, error, content_path}
//
// List returns the torrents carrying the tag ("" all), sorted by hash; it fails with
// list_error. Add fails with add_error, or add_errors[hash]; otherwise it lists a new torrent
// keyed by the lower-cased hash of the request (the magnet's btih, else the base name of the
// .torrent link without ".torrent": every link is https://nyaa.si/download/<hash>.torrent),
// named by that hash, state "queued", with the request's save path, tags, category and
// stopped = paused. A hash in "refused" is listed instead as the built-in client's refusal:
// state "failed", client_state "refused", error "<save_path>/<hash> already exists; the
// torrent would write over it". Remove fails with remove_error, else drops the torrent.
// want.client_calls lists every call made, failed ones too, in order:
//
//	{"op": "add", "hash", "link", "save_path", "tags", "category", "stopped"}  (link: the URL or the magnet)
//	{"op": "list", "tag"}
//	{"op": "remove", "hash", "delete_files"}
//
// Clock: call.now is Options.Now. Go writes one wall-clock value: library.EnsureFolder stamps
// the library_folders row of a folder it creates with time.Now(); the generator pins it to
// call.now after the call, so nothing is masked. Seeded series.updated_at is 1767225600.
// Durations in texts ("stalled: no progress for 6h0m0s") do not depend on TZ.
//
// Cases: every test of dispatch_test.go, grab_test.go and diskguard_test.go but the dry-run
// ones (TestDryRunMakesNoClientCalls, TestGrabInDryRunOnlyReports, TestDryRunIgnoresTheGuard,
// the dry-run half of TestDryRunAndNoGroupDoNotLock), TestOptionsFromConfig (config mapping)
// and TestLostDecisionsAreLogged (a log line after the store closed); each step of a test is
// one case (seed = the store before it, call.client = the torrents before it). Plus queue
// cases (enqueue dedupe) and Approve cases, and a generated grid (PCG(90, 1)): worlds of 1 to
// 3 series (folders set or taken, group locks of every origin, earlier downloads in every
// state, pending approvals, a stored low-space state) and chains of 4 to 9 calls with the
// client and clock changed between them (progress, seeds, stopped, completion, failure,
// refusals, vanished torrents, foreign and orphaned tagged torrents, list/add/remove
// failures, failing rescans, low and unmeasurable free space).
//
// Shape (one case or row per line):
//
//	{"masked": [],
//	 "cases": [{"name", "seed": {table: [row]},
//	   "call": {"fn": "dispatch"|"track"|"grab"|"approve", "now", "run_id",
//	     "options": {"queue", "category", "folder_template", "stall_timeout", "approval_expiry"},
//	     "space", "rescan_error", "client",
//	     "picks": [pick] (dispatch), "pick": pick (grab), "approval": approval (approve)},
//	   "want": {"result", "error", "tables", "client_calls", "client_after", "rescanned"}}],
//	 "magnet": [{"hash", "title", "want"}],
//	 "overlaps": [{"a", "b", "want"}],
//	 "state_of": [{"in", "want"}],
//	 "series_from_tags": [{"tags", "want": {"id", "ok"}}],
//	 "episode_range": [{"pick", "want": [from, to] | null}]}
//
// pick = {series_id, series_title, episodes, batch, group (Info.Group), match_episodes
// ([first, last] | null), reasons, release: {infohash, title, link, view_url, source, size,
// seeders}}. approval = the store.Approval fields (id, series_id, infohash, title, link,
// source, batch, episodes, ep_from, ep_to, reasons). result of dispatch = {paused, entries,
// ledger}; of track = {adopted, completed, stalled, failed, vanished, errors, ledger}; of
// grab and approve = the entry; entry = {action, hash, save_path, error, approval_id};
// ledger = [{series_id, episode, from, to, actor, reason, download_id, local_file_id,
// local_path, at}]. The dispatcher's error is want.error; result is null then, except for
// grab and approve, which return their entry with the error.
//
// Needs storedump_oracle_test.go next to it (package dispatch). Run:
//
//	ORACLE_OUT=/path/store_dispatch.json go test ./internal/dispatch -run TestWriteStoreDispatchOracle -count=1

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"testing"
	"time"

	"database/sql"

	"github.com/Pnakoryn/mimamori/internal/client"
	"github.com/Pnakoryn/mimamori/internal/diskguard"
	"github.com/Pnakoryn/mimamori/internal/library"
	"github.com/Pnakoryn/mimamori/internal/planner"
	"github.com/Pnakoryn/mimamori/internal/release"
	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// odNow is the first call's clock of every chain (the Go tests' e.now); odClock the seeded
// series.updated_at.
var odNow = time.Date(2026, 10, 19, 12, 0, 0, 0, time.UTC)

const odClock = 1767225600

const odRoot = "/library"

// ---- fake client ----

type odClient struct {
	torrents  map[string]client.Torrent
	calls     []any
	listErr   string
	addErr    string
	addErrs   map[string]string
	refused   map[string]bool
	removeErr string
}

func odNewClient() *odClient {
	return &odClient{torrents: map[string]client.Torrent{}, addErrs: map[string]string{}, refused: map[string]bool{}}
}

func odStrs(v []string) []string {
	if v == nil {
		return []string{}
	}
	return v
}

func odInts(v []int) []int {
	if v == nil {
		return []int{}
	}
	return v
}

func (f *odClient) Add(_ context.Context, req client.AddRequest) error {
	link := req.URL
	h := ""
	if req.Magnet != "" {
		link = req.Magnet
		h = strings.TrimPrefix(req.Magnet, "magnet:?xt=urn:btih:")
		if i := strings.Index(h, "&"); i >= 0 {
			h = h[:i]
		}
	} else if req.URL != "" {
		h = strings.TrimSuffix(filepath.Base(req.URL), ".torrent")
	}
	h = strings.ToLower(h)
	f.calls = append(f.calls, map[string]any{"op": "add", "hash": h, "link": link, "save_path": req.SavePath,
		"tags": odStrs(req.Tags), "category": req.Category, "stopped": req.Paused})
	if f.addErr != "" {
		return errors.New(f.addErr)
	}
	if e := f.addErrs[h]; e != "" {
		return errors.New(e)
	}
	t := client.Torrent{Hash: h, Name: h, State: client.StateQueued, SavePath: req.SavePath,
		Tags: append([]string(nil), req.Tags...), Category: req.Category, Stopped: req.Paused}
	if f.refused[h] {
		t.State, t.ClientState = client.StateFailed, client.ClientStateRefused
		t.Error = (&client.InTheWayError{Path: filepath.Join(req.SavePath, h)}).Error()
	}
	f.torrents[h] = t
	return nil
}

func (f *odClient) List(_ context.Context, tag string) ([]client.Torrent, error) {
	f.calls = append(f.calls, map[string]any{"op": "list", "tag": tag})
	if f.listErr != "" {
		return nil, errors.New(f.listErr)
	}
	var out []client.Torrent
	for _, t := range f.torrents {
		for _, g := range t.Tags {
			if tag == "" || g == tag {
				out = append(out, t)
				break
			}
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Hash < out[j].Hash })
	return out, nil
}

func (f *odClient) Remove(_ context.Context, hash string, deleteFiles bool) error {
	f.calls = append(f.calls, map[string]any{"op": "remove", "hash": hash, "delete_files": deleteFiles})
	if f.removeErr != "" {
		return errors.New(f.removeErr)
	}
	delete(f.torrents, strings.ToLower(hash))
	return nil
}

func odTorrentJSON(t client.Torrent) map[string]any {
	return map[string]any{"hash": t.Hash, "name": t.Name, "state": string(t.State), "progress": t.Progress,
		"save_path": t.SavePath, "seeds": t.Seeds, "eta": int64(t.ETA / time.Second), "tags": odStrs(t.Tags),
		"category": t.Category, "stopped": t.Stopped, "downloaded": t.Downloaded, "client_state": t.ClientState,
		"error": t.Error, "content_path": t.ContentPath}
}

func (f *odClient) torrentsJSON() []any {
	var hs []string
	for h := range f.torrents {
		hs = append(hs, h)
	}
	sort.Strings(hs)
	out := []any{}
	for _, h := range hs {
		out = append(out, odTorrentJSON(f.torrents[h]))
	}
	return out
}

func (f *odClient) json() map[string]any {
	errs := map[string]any{}
	for h, e := range f.addErrs {
		errs[h] = e
	}
	var ref []string
	for h := range f.refused {
		ref = append(ref, h)
	}
	sort.Strings(ref)
	return map[string]any{"torrents": f.torrentsJSON(), "list_error": f.listErr, "add_error": f.addErr,
		"add_errors": errs, "refused": odStrs(ref), "remove_error": f.removeErr}
}

// ---- fake rescanner ----

type odScanner struct {
	err     string
	scanned []int64
}

func (s *odScanner) ScanSeries(_ context.Context, id int64, _ bool) (*library.Report, error) {
	if s.err != "" {
		return nil, errors.New(s.err)
	}
	s.scanned = append(s.scanned, id)
	return &library.Report{}, nil
}

// ---- disk guard ----

type odDir struct {
	path string
	free uint64
	err  string
}

type odSpace struct {
	min  uint64
	dirs []odDir
}

func (s *odSpace) json() any {
	if s == nil {
		return nil
	}
	ds := []any{}
	for _, d := range s.dirs {
		ds = append(ds, map[string]any{"path": d.path, "free": d.free, "error": d.err})
	}
	return map[string]any{"min": s.min, "dirs": ds}
}

func (s *odSpace) guard(st *store.Store) *diskguard.Guard {
	if s == nil {
		return nil
	}
	g := &diskguard.Guard{Min: s.min, State: st}
	m := map[string]odDir{}
	for _, d := range s.dirs {
		g.Dirs = append(g.Dirs, d.path)
		m[d.path] = d
	}
	g.Free = func(dir string) (uint64, error) {
		d := m[dir]
		if d.err != "" {
			return 0, errors.New(d.err)
		}
		return d.free, nil
	}
	return g
}

// ---- encodings ----

func odPickJSON(p planner.Pick) map[string]any {
	var me any
	if p.Match.Episodes != nil {
		me = [2]float64{p.Match.Episodes.First, p.Match.Episodes.Last}
	}
	return map[string]any{"series_id": p.SeriesID, "series_title": p.SeriesTitle, "episodes": odInts(p.Episodes),
		"batch": p.Batch, "group": p.Info.Group, "match_episodes": me, "reasons": odStrs(p.Reasons),
		"release": map[string]any{"infohash": p.Release.InfoHash, "title": p.Release.Title, "link": p.Release.Link,
			"view_url": p.Release.ViewURL, "source": p.Release.Source, "size": p.Release.Size, "seeders": p.Release.Seeders}}
}

func odIntPtr(p *int) any {
	if p == nil {
		return nil
	}
	return *p
}

func odApprovalJSON(a store.Approval) map[string]any {
	return map[string]any{"id": a.ID, "series_id": a.SeriesID, "infohash": a.InfoHash, "title": a.Title,
		"link": a.Link, "source": a.Source, "batch": a.Batch, "episodes": odInts(a.Episodes),
		"ep_from": odIntPtr(a.EpFrom), "ep_to": odIntPtr(a.EpTo), "reasons": odStrs(a.Reasons)}
}

func odErr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

func odEntryJSON(e Entry) map[string]any {
	return map[string]any{"action": string(e.Action), "hash": strings.ToLower(e.Pick.Release.InfoHash),
		"save_path": e.SavePath, "error": odErr(e.Err), "approval_id": e.ApprovalID}
}

func odLedgerJSON(ts []store.EpisodeTransition) []any {
	out := []any{}
	for _, t := range ts {
		var dl, lf any
		if t.DownloadID != nil {
			dl = *t.DownloadID
		}
		if t.LocalFileID != nil {
			lf = *t.LocalFileID
		}
		out = append(out, map[string]any{"series_id": t.SeriesID, "episode": t.Episode, "from": string(t.From),
			"to": string(t.To), "actor": t.Actor, "reason": t.Reason, "download_id": dl, "local_file_id": lf,
			"local_path": t.LocalPath, "at": t.At.Unix()})
	}
	return out
}

func odErrs(es []error) []string {
	out := []string{}
	for _, e := range es {
		out = append(out, e.Error())
	}
	return out
}

// ---- environment: one store, one client, one chain of calls ----

type odGen struct {
	t     *testing.T
	cases []string
}

type odEnv struct {
	g     *odGen
	t     *testing.T
	name  string
	st    *store.Store
	dir   string
	root  string
	now   time.Time
	fc    *odClient
	sc    *odScanner
	space *odSpace
	queue bool
	cat   string
	stall time.Duration
	exp   time.Duration
	steps int
	// titles are the release titles of the hashes picked so far (torrent names in the grid).
	titles map[string]string
}

type odSeries struct {
	id     int64
	title  string
	eps    int // 0: null
	folder string
}

func (g *odGen) env(name string, shows ...odSeries) *odEnv {
	t := g.t
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	e := &odEnv{g: g, t: t, name: name, st: st, dir: dir, root: t.TempDir(), now: odNow, fc: odNewClient(),
		sc: &odScanner{}, cat: "anime", stall: 6 * time.Hour, exp: DefaultApprovalExpiry, titles: map[string]string{}}
	if shows == nil {
		shows = []odSeries{{id: 1, title: "Show One"}, {id: 2, title: "Show Two"}}
	}
	for _, s := range shows {
		ser := store.Series{ID: s.id, TitleRomaji: s.title, Monitored: true}
		if s.eps > 0 {
			n := s.eps
			ser.Episodes = &n
		}
		e.must(st.UpsertSeries(ctx, ser))
		if s.folder != "" {
			f := s.folder
			id := s.id
			e.must(st.WithTx(ctx, func(tx *store.Tx) error {
				if err := tx.SetSeriesFolder(ctx, s.id, &f, false); err != nil {
					return err
				}
				return tx.UpsertLibraryFolder(ctx, store.LibraryFolder{Path: f, SeriesID: &id, Confidence: 1,
					Method: store.FolderCreated, ScannedAt: time.Unix(odClock, 0)})
			}))
		}
	}
	e.sql(`UPDATE series SET updated_at = ?`, odClock)
	return e
}

func (e *odEnv) must(err error) {
	e.t.Helper()
	if err != nil {
		e.t.Fatal(err)
	}
}

func (e *odEnv) sql(q string, args ...any) {
	e.t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(e.dir, "mimamori.db"))
	e.must(err)
	defer func() { _ = db.Close() }()
	_, err = db.ExecContext(context.Background(), q, args...)
	e.must(err)
}

func (e *odEnv) dispatcher() *Dispatcher {
	opts := Options{Queue: e.queue, ApprovalExpiry: e.exp, Root: e.root, FolderTemplate: "{title}", Category: e.cat,
		StallTimeout: e.stall, Space: e.space.guard(e.st), Now: func() time.Time { return e.now }}
	return New(e.st, e.fc, e.sc, opts)
}

// seedReleases stores the picks' releases (the planner did before it picked them).
func (e *odEnv) seedReleases(ps ...planner.Pick) {
	for _, p := range ps {
		if p.Release.InfoHash == "" {
			continue
		}
		r := p.Release
		e.must(e.st.UpsertRelease(context.Background(), store.Release{InfoHash: strings.ToLower(r.InfoHash),
			Source: r.Source, Title: r.Title, Link: r.Link, ViewURL: r.ViewURL, Size: r.Size, Seeders: r.Seeders},
			time.Unix(odClock, 0)))
		e.titles[strings.ToLower(r.InfoHash)] = r.Title
	}
}

// call runs one dispatcher call as a case.
func (e *odEnv) call(fn string, runID int64, extra map[string]any, do func(d *Dispatcher) (any, error)) (any, error) {
	t := e.t
	t.Helper()
	seed := sdDump(t, e.dir)
	sdAddSeq(t, e.dir, seed)
	c := map[string]any{"fn": fn, "now": e.now.Unix(), "run_id": runID,
		"options": map[string]any{"queue": e.queue, "category": e.cat, "folder_template": "{title}",
			"stall_timeout": int64(e.stall / time.Second), "approval_expiry": int64(e.exp / time.Second)},
		"space": e.space.json(), "rescan_error": e.sc.err, "client": e.fc.json()}
	for k, v := range extra {
		c[k] = v
	}
	e.fc.calls, e.sc.scanned = nil, nil
	wall := time.Now().Unix() - 5
	res, err := do(e.dispatcher())
	// Pin the stamps EnsureFolder wrote now: rows new or changed since the seed with a
	// wall-clock time (a row the call left alone keeps its value, even one pinned to a later
	// call.now than today).
	before := map[string]bool{}
	for _, row := range seed["library_folders"] {
		before[fmt.Sprint(row["path"], "|", row["scanned_at"])] = true
	}
	for _, row := range sdDump(t, e.dir, "library_folders")["library_folders"] {
		if at, _ := row["scanned_at"].(int64); !before[fmt.Sprint(row["path"], "|", row["scanned_at"])] && at >= wall {
			e.sql(`UPDATE library_folders SET scanned_at = ? WHERE path = ?`, e.now.Unix(), row["path"])
		}
	}
	calls := e.fc.calls
	if calls == nil {
		calls = []any{}
	}
	scanned := e.sc.scanned
	if scanned == nil {
		scanned = []int64{}
	}
	want := map[string]any{"result": res, "error": odErr(err), "tables": sdChanged(t, seed, sdDump(t, e.dir)),
		"client_calls": calls, "client_after": e.fc.torrentsJSON(), "rescanned": scanned}
	e.steps++
	name := fmt.Sprintf("%s/%d-%s", e.name, e.steps, fn)
	b, jerr := json.Marshal(map[string]any{"name": name, "seed": seed, "call": c, "want": want})
	if jerr != nil {
		t.Fatal(jerr)
	}
	s := strings.ReplaceAll(string(b), e.root, odRoot)
	e.g.cases = append(e.g.cases, s)
	return res, err
}

func (e *odEnv) dispatch(runID int64, ps ...planner.Pick) (*Report, error) {
	e.seedReleases(ps...)
	pj := []any{}
	for _, p := range ps {
		pj = append(pj, odPickJSON(p))
	}
	var rep *Report
	_, err := e.call("dispatch", runID, map[string]any{"picks": pj}, func(d *Dispatcher) (any, error) {
		r, err := d.Dispatch(context.Background(), runID, &planner.Plan{Picks: ps})
		rep = r
		if err != nil {
			return nil, err
		}
		return map[string]any{"paused": r.Paused, "entries": odEntries(r.Entries), "ledger": odLedgerJSON(r.Ledger)}, nil
	})
	return rep, err
}

func odEntries(es []Entry) []any {
	out := []any{}
	for _, x := range es {
		out = append(out, odEntryJSON(x))
	}
	return out
}

func (e *odEnv) track() (*TrackReport, error) {
	var rep *TrackReport
	_, err := e.call("track", 0, nil, func(d *Dispatcher) (any, error) {
		r, err := d.Track(context.Background())
		rep = r
		if err != nil {
			return nil, err
		}
		return map[string]any{"adopted": odStrs(r.Adopted), "completed": odStrs(r.Completed),
			"stalled": odStrs(r.Stalled), "failed": odStrs(r.Failed), "vanished": odStrs(r.Vanished),
			"errors": odErrs(r.Errors), "ledger": odLedgerJSON(r.Ledger)}, nil
	})
	return rep, err
}

func (e *odEnv) grab(runID int64, p planner.Pick) (Entry, error) {
	e.seedReleases(p)
	var ent Entry
	_, err := e.call("grab", runID, map[string]any{"pick": odPickJSON(p)}, func(d *Dispatcher) (any, error) {
		x, err := d.Grab(context.Background(), runID, p)
		ent = x
		return odEntryJSON(x), err
	})
	return ent, err
}

func (e *odEnv) approve(a store.Approval) (Entry, error) {
	var ent Entry
	_, err := e.call("approve", 0, map[string]any{"approval": odApprovalJSON(a)}, func(d *Dispatcher) (any, error) {
		x, err := d.Approve(context.Background(), a)
		ent = x
		return odEntryJSON(x), err
	})
	return ent, err
}

func (e *odEnv) set(hash string, f func(*client.Torrent)) {
	t := e.fc.torrents[hash]
	f(&t)
	e.fc.torrents[hash] = t
}

func (e *odEnv) startRun() int64 {
	id, err := e.st.StartRun(context.Background(), "run", false, e.now)
	e.must(err)
	return id
}

func odPick(series int64, hash string, eps ...int) planner.Pick {
	return planner.Pick{SeriesID: series, SeriesTitle: "Show", Episodes: eps,
		Release: source.Release{InfoHash: hash, Title: "[Grp] Show - " + hash, Link: "https://nyaa.si/download/" + hash + ".torrent"}}
}

func odCheck(t *testing.T, name string, ok bool) {
	t.Helper()
	if !ok {
		t.Errorf("%s: Go no longer behaves as its test says", name)
	}
}

// ---- the Go tests, step by step ----

func (g *odGen) tests() {
	t := g.t
	ctx := context.Background()

	{
		e := g.env("TestAddCreatesFolderAndRecords")
		rep, _ := e.dispatch(0, odPick(1, "aaa", 3, 4))
		odCheck(t, e.name, rep.Count(ActionAdded) == 1)
	}
	{
		e := g.env("TestMagnetEscapesTitle")
		p := odPick(1, "bbb", 1)
		p.Release.Link = ""
		p.Release.Title = "[Grp] Show\nhttp://10.0.0.99/evil.torrent"
		e.dispatch(0, p)
	}
	{
		e := g.env("TestBatchRowCoversWholeRange")
		p := odPick(1, "bbb", 5, 6)
		p.Batch = true
		p.Match.Episodes = &release.Episodes{First: 1, Last: 12}
		e.dispatch(0, p)
	}
	{
		e := g.env("TestDispatchIsIdempotent")
		e.dispatch(0, odPick(1, "aaa", 1))
		e.dispatch(0, odPick(1, "aaa", 1))
		e.fc.torrents = map[string]client.Torrent{}
		e.dispatch(0, odPick(1, "aaa", 1))
	}
	{
		e := g.env("TestAdoptTorrentAlreadyInClient")
		e.fc.torrents["ccc"] = client.Torrent{Hash: "ccc", State: client.StateDownloading, SavePath: "/dl/Show One",
			Tags: []string{"mimamori", "mimamori-1"}}
		rep, _ := e.dispatch(0, odPick(1, "CCC", 2))
		odCheck(t, e.name, rep.Count(ActionAdopted) == 1)
	}
	{
		e := g.env("TestAdoptFinishedTorrentIsQueuedThenPostProcessed")
		e.fc.torrents["ccc"] = client.Torrent{Hash: "ccc", State: client.StateCompleted, SavePath: "/dl/Show One",
			Tags: []string{"mimamori", "mimamori-1"}}
		e.dispatch(0, odPick(1, "ccc", 2))
		e.track()
	}
	{
		e := g.env("TestCrashAfterAddRecoversViaTags")
		e.fc.torrents["ddd"] = client.Torrent{Hash: "ddd", Name: "[Grp] Show Two - 07 [1080p].mkv", State: client.StateDownloading,
			SavePath: "/dl/Show Two", Tags: []string{"mimamori", "mimamori-2"}, Seeds: 3}
		e.fc.torrents["eee"] = client.Torrent{Hash: "eee", State: client.StateDownloading, Tags: []string{"mimamori"}}
		e.fc.torrents["fff"] = client.Torrent{Hash: "fff", State: client.StateDownloading, Tags: []string{"mimamori-999"}}
		rep, _ := e.track()
		odCheck(t, e.name, len(rep.Adopted) == 1)
		e.dispatch(0, odPick(2, "ddd", 7))
	}
	{
		e := g.env("TestTrackStoresProgress")
		e.dispatch(0, odPick(1, "aaa", 1))
		e.set("aaa", func(t *client.Torrent) { t.State, t.Progress = client.StateDownloading, 0.37; t.Seeds = 5 })
		e.track()
		e.set("aaa", func(t *client.Torrent) { t.State = client.StateCompleted })
		e.track()
	}
	{
		e := g.env("TestCompletionRescansSeries")
		e.dispatch(0, odPick(1, "aaa", 1))
		e.set("aaa", func(t *client.Torrent) { t.State, t.Progress = client.StateDownloading, 0.4; t.Seeds = 5 })
		e.track()
		e.set("aaa", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.sc.err = "disk busy"
		e.track()
		e.sc.err = ""
		e.track()
		e.track()
	}
	{
		e := g.env("TestStalledDownloadIsRemoved")
		e.dispatch(0, odPick(1, "aaa", 1))
		e.set("aaa", func(t *client.Torrent) { t.State, t.Seeds = client.StateDownloading, 0 })
		e.track()
		e.now = e.now.Add(5 * time.Hour)
		e.track()
		e.set("aaa", func(t *client.Torrent) { t.Seeds = 2 })
		e.track()
		e.set("aaa", func(t *client.Torrent) { t.Progress = 0.1 })
		e.track()
		e.set("aaa", func(t *client.Torrent) { t.State, t.Seeds = client.StateStalled, 0 })
		e.track()
		e.now = e.now.Add(5*time.Hour + 59*time.Minute)
		e.track()
		e.now = e.now.Add(time.Minute)
		rep, _ := e.track()
		odCheck(t, e.name, len(rep.Stalled) == 1)
		e.dispatch(0, odPick(1, "aaa", 1))
	}
	for i, c := range []struct {
		paused bool
		seeds  int
	}{{false, 3}, {true, 3}, {true, 0}} {
		e := g.env(fmt.Sprintf("TestSeededDownloadWithoutProgressIsRemoved/%d", i))
		e.dispatch(0, odPick(1, "aaa", 1))
		e.set("aaa", func(t *client.Torrent) {
			t.State, t.Seeds, t.Progress, t.Stopped = client.StateDownloading, c.seeds, 0.2, c.paused
		})
		e.track()
		e.track()
		e.now = e.now.Add(DefaultStallTimeout)
		e.track()
	}
	{
		e := g.env("TestQueuedWithoutSeedsIsNotStalled")
		e.dispatch(0, odPick(1, "aaa", 1))
		e.track()
		e.now = e.now.Add(24 * time.Hour)
		e.track()
	}
	{
		e := g.env("TestFailedAndVanished")
		e.dispatch(0, odPick(1, "aaa", 1), odPick(1, "bbb", 2))
		e.set("aaa", func(t *client.Torrent) { t.State, t.Error = client.StateFailed, "ep.mkv already exists" })
		delete(e.fc.torrents, "bbb")
		e.track()
		e.now = e.now.Add(time.Hour)
		e.track()
	}
	{
		e := g.env("TestAddFailureIsReportedAndRetried")
		run := e.startRun()
		e.fc.addErr = "qbittorrent down"
		e.dispatch(run, odPick(1, "aaa", 1), odPick(2, "bbb", 1))
		e.fc.addErr = ""
		e.dispatch(0, odPick(1, "aaa", 1))
	}
	{
		e := g.env("TestListFailureChangesNothing")
		e.dispatch(0, odPick(1, "aaa", 1))
		e.fc.listErr = "boom"
		e.track()
		e.dispatch(0, odPick(1, "zzz", 1))
	}
	addTitled := func(e *odEnv, series int64, hash, grp string, ep int) {
		p := odPick(series, hash, ep)
		p.Release.Title = "[" + grp + "] Show - " + hash + ".mkv"
		e.dispatch(0, p)
		e.set(hash, func(t *client.Torrent) { t.Name = p.Release.Title })
	}
	{
		e := g.env("TestAddDoesNotLockGroupCompletionDoes")
		addTitled(e, 1, "a1", "GroupA", 1)
		for i := 2; i <= 9; i++ {
			addTitled(e, 1, fmt.Sprintf("b%d", i), "GroupB", i)
		}
		e.set("a1", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.set("b2", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.track()
		addTitled(e, 1, "c10", "GroupC", 10)
		e.set("c10", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.track()
		l, _ := e.st.GroupLock(ctx, 1)
		odCheck(t, e.name, l.Group == "GroupB")
	}
	{
		e := g.env("TestCompletionLockTieTakesFirstCompleted")
		addTitled(e, 1, "a1", "GroupA", 1)
		addTitled(e, 1, "b2", "GroupB", 2)
		e.set("b2", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.track()
	}
	{
		e := g.env("TestFailedOrRemovedFirstDownloadLeavesNoLock")
		addTitled(e, 1, "a1", "GroupA", 1)
		addTitled(e, 1, "a2", "GroupA", 2)
		e.set("a1", func(t *client.Torrent) { t.State, t.Error = client.StateFailed, "boom" })
		delete(e.fc.torrents, "a2")
		e.now = e.now.Add(time.Hour)
		e.track()
	}
	{
		e := g.env("TestFailedDownloadKeepsManualAndInferredLock")
		e.must(e.st.SetGroupLock(ctx, 1, "Manual", e.now))
		_, err := e.st.LockGroupIfUnset(ctx, 2, "Inferred", store.LockOriginInferred, e.now)
		e.must(err)
		addTitled(e, 1, "a1", "GroupA", 1)
		addTitled(e, 2, "a2", "GroupA", 1)
		e.set("a1", func(t *client.Torrent) { t.State, t.Error = client.StateFailed, "boom" })
		e.set("a2", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.track()
	}
	{
		e := g.env("TestCompletionKeepsUnlockedSeriesUnlocked")
		e.must(e.st.UnlockGroup(ctx, 2, e.now))
		addTitled(e, 2, "c1", "SubsPlease", 1)
		e.set("c1", func(t *client.Torrent) { t.State, t.Progress = client.StateCompleted, 1 })
		e.track()
	}
	{
		// TestDryRunAndNoGroupDoNotLock: the half without dry run (a title without a group).
		e := g.env("TestDryRunAndNoGroupDoNotLock/no-group")
		p := odPick(1, "aaa", 1)
		p.Release.Title = "Show One - 01 (1080p).mkv"
		e.dispatch(0, p)
		e.set("aaa", func(t *client.Torrent) { t.Name, t.State, t.Progress = p.Release.Title, client.StateCompleted, 1 })
		e.track()
	}

	// grab_test.go
	{
		e := g.env("TestGrabAddsLikeADispatchedPick")
		e.queue = true
		ent, _ := e.grab(0, odPick(1, "aaa", 3, 4))
		odCheck(t, e.name, ent.Action == ActionAdded)
		e.grab(0, odPick(1, "aaa", 3, 4))
		e.fc.torrents["ccc"] = client.Torrent{Hash: "ccc", State: client.StateDownloading, SavePath: "/dl/x",
			Tags: []string{client.Tag, "mimamori-1"}}
		e.grab(0, odPick(1, "ccc", 5))
		seven := 7
		e.must(e.st.UpsertDownload(ctx, store.Download{InfoHash: "ddd", SeriesID: new(int64(1)), EpFrom: &seven, EpTo: &seven,
			State: store.DownloadCompleted, AddedAt: e.now}))
		e.grab(0, odPick(1, "ddd", 7))
		e.set("ddd", func(t *client.Torrent) {
			t.State, t.ClientState, t.Error = client.StateFailed, client.ClientStateRefused, "ep.mkv already exists"
		})
		e.track()
		ent, _ = e.grab(0, odPick(1, "ddd", 7))
		odCheck(t, e.name, ent.Action == ActionAdded)
		e.fc.torrents["eee"] = client.Torrent{Hash: "eee", State: client.StateFailed, ClientState: client.ClientStateRefused,
			SavePath: "/dl/x", Tags: []string{client.Tag, "mimamori-1"}}
		e.grab(0, odPick(1, "eee", 8))
	}
	{
		e := g.env("TestDispatchDoesNotRetryARefusedDownload")
		e.dispatch(0, odPick(1, "aaa", 1))
		reason := (&client.InTheWayError{Path: "/library/Show One/Show - 01.mkv"}).Error()
		e.set("aaa", func(t *client.Torrent) {
			t.State, t.ClientState, t.Error = client.StateFailed, client.ClientStateRefused, reason
		})
		e.track()
		rep, _ := e.dispatch(0, odPick(1, "aaa", 1))
		odCheck(t, e.name, rep.Count(ActionSkipped) == 1)
	}
	{
		e := g.env("TestGrabOfAFailedDownloadAdoptsTheRecoveredTorrent")
		e.dispatch(0, odPick(1, "aaa", 1), odPick(1, "bbb", 2), odPick(1, "ccc", 3))
		for _, h := range []string{"aaa", "bbb", "ccc"} {
			e.set(h, func(t *client.Torrent) { t.State, t.ClientState = client.StateFailed, "error" })
		}
		e.track()
		e.set("aaa", func(t *client.Torrent) {
			t.State, t.ClientState, t.Progress, t.SavePath = client.StateDownloading, "downloading", 0.9, "/mnt/owner/Show"
		})
		delete(e.fc.torrents, "ccc")
		ent, _ := e.grab(0, odPick(1, "aaa", 1))
		odCheck(t, e.name, ent.Action == ActionAdopted)
		e.grab(0, odPick(1, "bbb", 2))
		e.grab(0, odPick(1, "ccc", 3))
	}
	{
		e := g.env("TestFailedTorrentWithoutRowIsNotRemoved")
		failed := client.Torrent{State: client.StateFailed, ClientState: "error", Progress: 0.5, SavePath: "/mnt/owner/Show",
			Tags: []string{client.Tag, "mimamori-1"}}
		failed.Hash = "aaa"
		e.fc.torrents["aaa"] = failed
		failed.Hash = "bbb"
		e.fc.torrents["bbb"] = failed
		e.dispatch(0, odPick(1, "aaa", 1))
		e.grab(0, odPick(1, "bbb", 2))
	}
	{
		e := g.env("TestGrabFailureChangesNothing")
		e.fc.addErr = os.ErrPermission.Error()
		e.grab(0, odPick(1, "aaa", 3))
		e.fc.addErr = ""
		e.grab(0, odPick(1, "", 3))
	}

	// diskguard_test.go
	low := func(free uint64) *odSpace {
		return &odSpace{min: 20 << 30, dirs: []odDir{{path: odRoot, free: free}}}
	}
	{
		e := g.env("TestPausedDispatchAddsNothingAndRecovers")
		e.space = low(5 << 30)
		run := e.startRun()
		e.dispatch(run, odPick(1, "aaa", 1), odPick(2, "bbb", 1))
		e.space = low(100 << 30)
		e.dispatch(0, odPick(1, "aaa", 1), odPick(2, "bbb", 1))
	}
	{
		e := g.env("TestPausedApprovalQueuesNothing")
		e.queue, e.space = true, low(5<<30)
		e.dispatch(0, odPick(1, "aaa", 1))
	}
	{
		e := g.env("TestApproveWaitsWhileSpaceIsLow")
		e.space = low(5 << 30)
		e.approve(store.Approval{InfoHash: "aaa", Title: "Show - 01"})
	}
	{
		e := g.env("TestGrabRefusedWhileSpaceIsLow")
		e.space = low(5 << 30)
		e.grab(0, odPick(1, "aaa", 3))
		e.space = low(100 << 30)
		e.grab(0, odPick(1, "aaa", 3))
	}

	// Queue (mode "approve") and Approve: what the approval tests reach through dispatch.
	{
		e := g.env("queue/dedupe")
		e.queue = true
		run := e.startRun()
		e.dispatch(run, odPick(1, "aaa", 1, 2), odPick(1, "bbb", 2, 3), odPick(1, "ccc", 4), odPick(2, "ddd", 1))
		e.dispatch(run, odPick(1, "aaa", 1, 2), odPick(1, "eee", 5))
		e.now = e.now.Add(DefaultApprovalExpiry)
		e.dispatch(0, odPick(1, "bbb", 2, 3), odPick(1, "", 9))
	}
	{
		e := g.env("queue/batch-and-tracked")
		e.queue, e.exp = true, time.Hour
		p := odPick(1, "bat", 3, 4)
		p.Batch, p.Info.Group = true, "SubsPlease"
		p.Match.Episodes = &release.Episodes{First: 1, Last: 12}
		p.Reasons = []string{"wanted 3-4", "preferred group"}
		p.Release.ViewURL, p.Release.Source, p.Release.Size, p.Release.Seeders = "https://nyaa.si/view/1", "nyaa", 1<<30, 42
		e.must(e.st.UpsertDownload(ctx, store.Download{InfoHash: "old", SeriesID: new(int64(2)), State: store.DownloadDownloading, AddedAt: e.now}))
		e.dispatch(0, p, odPick(2, "old", 1))
		e.now = e.now.Add(2 * time.Hour)
		e.dispatch(0, odPick(1, "bat2", 4))
	}
	{
		e := g.env("approve/paths")
		one, two := 1, 2
		mk := func(id int64, hash string, series int64, eps ...int) store.Approval {
			a := store.Approval{ID: id, SeriesID: series, InfoHash: hash, Title: "[Grp] Show - " + hash,
				Link: "https://nyaa.si/download/" + hash + ".torrent", Episodes: eps, Reasons: []string{"picked"}}
			if len(eps) > 0 {
				lo, hi := eps[0], eps[len(eps)-1]
				a.EpFrom, a.EpTo = &lo, &hi
			}
			return a
		}
		e.approve(mk(1, "AAA", 1, 1, 2))
		e.approve(mk(2, "aaa", 1, 1, 2))
		e.fc.torrents["bbb"] = client.Torrent{Hash: "bbb", State: client.StateCompleted, SavePath: "/dl/x", Progress: 1,
			Tags: []string{client.Tag, "mimamori-2"}}
		e.approve(mk(3, "bbb", 2, 1))
		e.must(e.st.UpsertDownload(ctx, store.Download{InfoHash: "ccc", SeriesID: new(int64(1)), EpFrom: &one, EpTo: &two,
			State: store.DownloadCompleted, Progress: 1, AddedAt: e.now}))
		e.fc.torrents["ccc"] = client.Torrent{Hash: "ccc", State: client.StateCompleted, SavePath: "/dl/y", Progress: 1,
			Tags: []string{client.Tag, "mimamori-1"}}
		a := mk(4, "ccc", 1, 1, 2)
		a.Link = ""
		e.approve(a)
		e.fc.listErr = "boom"
		e.approve(mk(5, "ddd", 1, 3))
		e.fc.listErr, e.fc.addErr = "", "down"
		e.approve(mk(6, "ddd", 1, 3))
		e.fc.addErr, e.fc.removeErr = "", "busy"
		e.must(e.st.UpsertDownload(ctx, store.Download{InfoHash: "eee", SeriesID: new(int64(2)), State: store.DownloadCompleted, AddedAt: e.now}))
		e.fc.torrents["eee"] = client.Torrent{Hash: "eee", State: client.StateCompleted, Tags: []string{client.Tag, "mimamori-2"}}
		e.approve(mk(7, "eee", 2, 4))
		e.approve(mk(8, "", 2, 4))
	}
	{
		// The low state a stored "disk_space.low" holds while the folder cannot be measured.
		e := g.env("space/held")
		e.must(e.st.SetSettingJSON(ctx, "disk_space.low", true))
		e.sql(`UPDATE settings SET updated_at = ?`, odClock)
		e.space = &odSpace{min: 5 << 30, dirs: []odDir{{path: odRoot, err: "no such device"}}}
		e.dispatch(e.startRun(), odPick(1, "aaa", 1))
		e.grab(0, odPick(1, "aaa", 1))
		e.space.dirs = []odDir{{path: odRoot, free: 6 << 30}}
		e.dispatch(0, odPick(1, "aaa", 1))
		e.space.dirs = []odDir{{path: odRoot, free: 1 << 30}, {path: "/downloads", err: "gone"}}
		e.dispatch(0, odPick(1, "bbb", 2))
	}
	{
		e := g.env("folder/taken-and-set",
			odSeries{id: 1, title: "Show One"}, odSeries{id: 2, title: "Show Two", folder: "Elsewhere/Two"},
			odSeries{id: 3, title: "Show Three"})
		id := int64(1)
		e.must(e.st.UpsertLibraryFolder(ctx, store.LibraryFolder{Path: "Show Three", SeriesID: &id, Confidence: 1,
			Method: store.FolderCreated, ScannedAt: time.Unix(odClock, 0)}))
		e.dispatch(0, odPick(2, "aaa", 1), odPick(3, "bbb", 1), odPick(4, "ccc", 1))
	}
}

// ---- the generated grid ----

var odGroups = []string{"SubsPlease", "Erai-raws", "GroupA", "GroupB", ""}

var odTitles = []string{"Show One", "Show Two", "Kusuriya no Hitorigoto", "Frieren", "Re:Zero", "Oshi no Ko", "Dandadan"}

func odPickOf[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func (e *odEnv) relTitle(r *rand.Rand, series int64, ep int, batch bool) string {
	grp := odPickOf(r, odGroups)
	title := odTitles[(series-1)%int64(len(odTitles))]
	s := ""
	if grp != "" {
		s = "[" + grp + "] "
	}
	if batch {
		return s + fmt.Sprintf("%s (01-12) [Batch] [1080p]", title)
	}
	return s + fmt.Sprintf("%s - %02d [%s].mkv", title, ep, odPickOf(r, []string{"1080p", "720p"}))
}

type odWorld struct {
	e      *odEnv
	r      *rand.Rand
	series []odSeries
	pool   []string
}

func (w *odWorld) pick() planner.Pick {
	r := w.r
	s := odPickOf(r, w.series)
	hash := odPickOf(r, w.pool)
	if r.IntN(10) == 0 {
		hash = strings.ToUpper(hash)
	}
	if r.IntN(30) == 0 {
		hash = ""
	}
	sid := s.id
	if r.IntN(25) == 0 {
		sid = 99 // a series the store does not know
	}
	ep := 1 + r.IntN(12)
	eps := []int{ep}
	if r.IntN(3) == 0 {
		eps = append(eps, ep+1)
	}
	p := planner.Pick{SeriesID: sid, SeriesTitle: s.title, Episodes: eps,
		Release: source.Release{InfoHash: hash, Link: "https://nyaa.si/download/" + strings.ToLower(hash) + ".torrent",
			Source: odPickOf(r, []string{"", "nyaa"}), Size: int64(r.IntN(2000)) << 20, Seeders: r.IntN(80)}}
	if r.IntN(4) == 0 {
		p.Release.Link = ""
	}
	if r.IntN(5) == 0 {
		p.Batch = true
		p.Match.Episodes = &release.Episodes{First: 1, Last: 12}
		if r.IntN(3) == 0 {
			p.Episodes = nil
		}
	} else if r.IntN(4) == 0 {
		p.Match.Episodes = &release.Episodes{First: float64(ep), Last: float64(ep)}
		if r.IntN(2) == 0 {
			p.Episodes = nil
		}
	}
	p.Release.Title = w.e.relTitle(r, s.id, ep, p.Batch)
	if t, ok := w.e.titles[strings.ToLower(hash)]; ok && hash != "" {
		p.Release.Title = t // the same release keeps its title
	}
	p.Info.Group = strings.TrimSpace(release.Parse(p.Release.Title).Group)
	p.Reasons = []string{fmt.Sprintf("wanted %v", eps)}
	return p
}

func (w *odWorld) mutate() {
	r, e := w.r, w.e
	var hs []string
	for h := range e.fc.torrents {
		hs = append(hs, h)
	}
	sort.Strings(hs)
	for _, h := range hs {
		if r.IntN(3) != 0 {
			continue
		}
		e.set(h, func(t *client.Torrent) {
			if name, ok := e.titles[h]; ok && t.Name == h && r.IntN(2) == 0 {
				t.Name = name
			}
			switch r.IntN(10) {
			case 0, 1, 2:
				t.State = client.StateDownloading
				if r.IntN(2) == 0 {
					t.Progress = min(1, t.Progress+float64(1+r.IntN(5))/10)
				}
				t.Seeds = r.IntN(6)
			case 3:
				t.State = client.StateStalled
				t.Seeds = 0
			case 4, 5:
				t.State, t.Progress = client.StateCompleted, 1
			case 6:
				t.State, t.ClientState, t.Error = client.StateFailed, "error", odPickOf(r, []string{"", "tracker error", "disk full"})
			case 7:
				t.State, t.ClientState = client.StateFailed, client.ClientStateRefused
				t.Error = (&client.InTheWayError{Path: filepath.Join(t.SavePath, t.Name)}).Error()
			case 8:
				t.State = client.StateQueued
			case 9:
				t.Stopped = !t.Stopped
			}
		})
		if r.IntN(12) == 0 {
			delete(e.fc.torrents, h)
		}
	}
	switch r.IntN(14) {
	case 0:
		// An orphan of ours (crash after add), sometimes of an unknown series or a foreign tool.
		s := odPickOf(r, w.series)
		h := odPickOf(r, w.pool)
		if _, ok := e.fc.torrents[h]; !ok {
			tags := []string{client.Tag, client.SeriesTag(s.id)}
			switch r.IntN(4) {
			case 0:
				tags = []string{client.Tag, "mimamori-999"}
			case 1:
				tags = []string{"other"}
			case 2:
				tags = []string{client.Tag, "mimamori-x"}
			}
			e.fc.torrents[h] = client.Torrent{Hash: h, Name: e.relTitle(r, s.id, 1+r.IntN(12), false),
				State:    odPickOf(r, []client.State{client.StateDownloading, client.StateCompleted, client.StateQueued}),
				SavePath: "/dl/" + s.title, Tags: tags, Progress: 0.5}
		}
	case 1:
		e.fc.listErr = "connection refused"
	case 2:
		e.fc.addErr = "add failed"
	case 3:
		e.fc.addErrs[odPickOf(r, w.pool)] = "torrent rejected"
	case 4:
		e.fc.refused[odPickOf(r, w.pool)] = true
	case 5:
		e.fc.removeErr = "remove failed"
	case 6:
		e.sc.err = "scan failed"
	default:
		e.fc.listErr, e.fc.addErr, e.fc.removeErr, e.sc.err = "", "", "", ""
		e.fc.addErrs, e.fc.refused = map[string]string{}, map[string]bool{}
	}
	if e.space != nil && r.IntN(3) == 0 {
		w.space()
	}
	e.now = e.now.Add(odPickOf(r, []time.Duration{0, time.Minute, 3 * time.Minute, time.Hour, 5*time.Hour + 59*time.Minute,
		6 * time.Hour, 7 * time.Hour, 48 * time.Hour, 8 * 24 * time.Hour}))
}

func (w *odWorld) space() {
	r := w.r
	min := uint64(5 << 30)
	d := odDir{path: odRoot, free: odPickOf(r, []uint64{1 << 30, 5<<30 - 1, 5 << 30, 50 << 30})}
	if r.IntN(5) == 0 {
		d = odDir{path: odRoot, err: "input/output error"}
	}
	w.e.space = &odSpace{min: min, dirs: []odDir{d}}
}

func (g *odGen) grid(r *rand.Rand, i int) {
	t := g.t
	ctx := context.Background()
	n := 1 + r.IntN(3)
	var shows []odSeries
	for k := range n {
		s := odSeries{id: int64(k + 1), title: odTitles[k]}
		if r.IntN(3) == 0 {
			s.eps = 12
		}
		if r.IntN(4) == 0 {
			s.folder = s.title + " (TV)"
		}
		shows = append(shows, s)
	}
	e := g.env(fmt.Sprintf("grid/%03d", i), shows...)
	w := &odWorld{e: e, r: r, series: shows}
	for k := range 4 + r.IntN(5) {
		w.pool = append(w.pool, fmt.Sprintf("%02x%c%d", i%256, 'a'+rune(k), k))
	}
	e.cat = ""
	e.queue = r.IntN(4) == 0
	if r.IntN(3) == 0 {
		e.stall = time.Duration(1+r.IntN(8)) * time.Hour
	}
	if r.IntN(3) == 0 {
		w.space()
	}
	if r.IntN(5) == 0 && n > 1 {
		// Another series holds the folder name the first one would get.
		id := int64(2)
		e.must(e.st.UpsertLibraryFolder(ctx, store.LibraryFolder{Path: shows[0].title, SeriesID: &id, Confidence: 1,
			Method: store.FolderCreated, ScannedAt: time.Unix(odClock, 0)}))
	}
	for _, s := range shows {
		switch r.IntN(5) {
		case 0:
			e.must(e.st.SetGroupLock(ctx, s.id, odPickOf(r, odGroups[:4]), e.now.Add(-time.Hour)))
		case 1:
			_, err := e.st.LockGroupIfUnset(ctx, s.id, odPickOf(r, odGroups[:4]), store.LockOriginInferred, e.now.Add(-time.Hour))
			e.must(err)
		case 2:
			e.must(e.st.UnlockGroup(ctx, s.id, e.now.Add(-time.Hour)))
		}
	}
	// Earlier downloads in every state, some still in the client.
	for k := range r.IntN(4) {
		h := w.pool[k]
		s := odPickOf(r, shows)
		sid := s.id
		ep := 1 + r.IntN(12)
		state := odPickOf(r, []store.DownloadState{store.DownloadQueued, store.DownloadDownloading, store.DownloadCompleted,
			store.DownloadFailed, store.DownloadStalled, store.DownloadRemoved})
		d := store.Download{InfoHash: h, SeriesID: &sid, EpFrom: &ep, EpTo: &ep, ClientID: h,
			SavePath: filepath.Join(e.root, s.title), State: state, AddedAt: e.now.Add(-time.Duration(r.IntN(48)) * time.Hour)}
		if state == store.DownloadCompleted || state == store.DownloadFailed {
			at := d.AddedAt.Add(time.Hour)
			d.FinishedAt = &at
			if state == store.DownloadCompleted {
				d.Progress = 1
			} else {
				d.Error = "boom"
			}
		}
		if state == store.DownloadStalled || state == store.DownloadDownloading && r.IntN(2) == 0 {
			at := e.now.Add(-time.Duration(r.IntN(8)) * time.Hour)
			d.StalledSince = &at
			d.Progress = 0.3
		}
		e.must(e.st.UpsertDownload(ctx, d))
		e.titles[h] = e.relTitle(r, s.id, ep, false)
		if r.IntN(2) == 0 {
			ts := client.Torrent{Hash: h, Name: e.titles[h], State: client.StateDownloading, SavePath: d.SavePath,
				Progress: d.Progress, Tags: []string{client.Tag, client.SeriesTag(sid)}}
			switch state {
			case store.DownloadCompleted:
				ts.State = client.StateCompleted
			case store.DownloadFailed:
				ts.State, ts.ClientState, ts.Error = client.StateFailed, odPickOf(r, []string{"error", client.ClientStateRefused}), "boom"
			case store.DownloadStalled:
				ts.State = client.StateStalled
			default:
				// Downloading.
			}
			e.fc.torrents[h] = ts
		}
	}
	// Pending approvals (the dedupe of the queue), some expired.
	for k := range r.IntN(3) {
		s := odPickOf(r, shows)
		ep := 1 + r.IntN(12)
		h := w.pool[len(w.pool)-1-k]
		_, err := e.st.InsertApproval(ctx, store.Approval{SeriesID: s.id, InfoHash: h, Title: e.relTitle(r, s.id, ep, false),
			Episodes: []int{ep}, EpFrom: &ep, EpTo: &ep, Reasons: []string{"queued"}, RunID: 0, CreatedAt: e.now.Add(-time.Hour),
			ExpiresAt: e.now.Add(odPickOf(r, []time.Duration{-time.Minute, time.Hour, 7 * 24 * time.Hour})), CreatedBy: "run"})
		e.must(err)
	}
	if r.IntN(6) == 0 {
		e.must(e.st.SetSettingJSON(ctx, "disk_space.low", true))
		e.sql(`UPDATE settings SET updated_at = ?`, odClock)
	}
	steps := 4 + r.IntN(6)
	for s := range steps {
		if s > 0 {
			w.mutate()
		}
		switch op := r.IntN(10); {
		case op < 4:
			var ps []planner.Pick
			for range 1 + r.IntN(3) {
				ps = append(ps, w.pick())
			}
			var run int64
			if r.IntN(2) == 0 {
				run = e.startRun()
			}
			_, _ = e.dispatch(run, ps...)
		case op < 7:
			_, _ = e.track()
		case op < 9:
			var run int64
			if r.IntN(3) == 0 {
				run = e.startRun()
			}
			_, _ = e.grab(run, w.pick())
		default:
			p := w.pick()
			from, to := episodeRange(p)
			a := store.Approval{ID: int64(1 + r.IntN(9)), SeriesID: p.SeriesID, InfoHash: p.Release.InfoHash, Title: p.Release.Title,
				Link: p.Release.Link, Source: p.Release.Source, Batch: p.Batch, Episodes: p.Episodes, EpFrom: from, EpTo: to,
				Reasons: p.Reasons}
			e.seedReleases(p)
			_, _ = e.approve(a)
		}
	}
	_ = t
}

// ---- pure sections ----

func odPure(r *rand.Rand) (magnet, ovl, states, tags, ranges []any) {
	d := &Dispatcher{}
	titles := []string{"[Grp] Show\nhttp://10.0.0.99/evil.torrent", "[SubsPlease] Sousou no Frieren - 01 (1080p) [ABCD1234].mkv",
		"a&b=c?d#e", "100% Ore no Kanojo", "日本語 タイトル", "space  and\ttab", "plus+sign", "", "slash/back\\slash",
		"quote\"apos'", "~tilde*star", "émigré", "[Grp] Show - 01 & 02 [1080p] (v2)", "%00%41"}
	soup := []rune(`[]()&=?#%+/\ "'~*.-_aZ9日é` + "\n\t")
	for range 60 {
		var b strings.Builder
		for range r.IntN(16) {
			b.WriteRune(soup[r.IntN(len(soup))])
		}
		titles = append(titles, b.String())
	}
	for i, ti := range titles {
		hash := fmt.Sprintf("%040x", i*7919)
		if i%5 == 0 {
			hash = "ABCDEF0123456789ABCDEF0123456789ABCDEF01"
		}
		req := d.addRequest(addTarget{Title: ti}, hash, "/library/Show", "")
		magnet = append(magnet, map[string]any{"hash": hash, "title": ti, "want": req.Magnet})
	}
	for range 150 {
		gen := func() []int {
			if r.IntN(6) == 0 {
				return nil
			}
			var v []int
			for range r.IntN(5) {
				v = append(v, r.IntN(10))
			}
			return v
		}
		a, b := gen(), gen()
		ovl = append(ovl, map[string]any{"a": odInts(a), "b": odInts(b), "want": overlaps(a, b)})
	}
	for _, s := range []client.State{client.StateQueued, client.StateDownloading, client.StateCompleted, client.StateStalled,
		client.StateFailed, "", "paused"} {
		states = append(states, map[string]any{"in": string(s), "want": string(stateOf(s))})
	}
	for _, ts := range [][]string{nil, {"mimamori"}, {"mimamori", "mimamori-1"}, {"mimamori-154587"}, {"mimamori-0"},
		{"mimamori--3"}, {"mimamori-x", "mimamori-7"}, {"mimamori-12", "mimamori-13"}, {"other-5"}, {"Mimamori-5"},
		{"mimamori-9223372036854775807"}, {"mimamori-9223372036854775808"}, {"mimamori- 5"}, {"mimamori-+5"}, {"mimamori-05"}} {
		id, ok := seriesFromTags(ts)
		tags = append(tags, map[string]any{"tags": odStrs(ts), "want": map[string]any{"id": id, "ok": ok}})
	}
	for range 120 {
		p := planner.Pick{Batch: r.IntN(3) == 0}
		for range r.IntN(4) {
			p.Episodes = append(p.Episodes, 1+r.IntN(24))
		}
		if r.IntN(2) == 0 {
			a := float64(1 + r.IntN(12))
			b := a + float64(r.IntN(12))
			if r.IntN(6) == 0 {
				a += 0.5
			}
			p.Match.Episodes = &release.Episodes{First: a, Last: b}
		}
		from, to := episodeRange(p)
		var want any
		if from != nil {
			want = [2]int{*from, *to}
		}
		ranges = append(ranges, map[string]any{"pick": odPickJSON(p), "want": want})
	}
	return
}

func TestWriteStoreDispatchOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	time.Local = time.UTC
	g := &odGen{t: t}
	g.tests()
	tests := len(g.cases)
	r := rand.New(rand.NewPCG(90, 1))
	for i := range 300 {
		g.grid(r, i)
	}
	magnet, ovl, states, tags, ranges := odPure(rand.New(rand.NewPCG(90, 2)))

	var buf strings.Builder
	section := func(key string, rows []string, last bool) {
		buf.WriteString(`"` + key + `": [` + "\n")
		for i, c := range rows {
			buf.WriteString(c)
			if i < len(rows)-1 {
				buf.WriteString(",")
			}
			buf.WriteString("\n")
		}
		buf.WriteString("]")
		if !last {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
	}
	enc := func(rows []any) []string {
		var out []string
		for _, x := range rows {
			b, err := json.Marshal(x)
			if err != nil {
				t.Fatal(err)
			}
			out = append(out, string(b))
		}
		return out
	}
	buf.WriteString(`{"masked": [],` + "\n")
	section("cases", g.cases, false)
	section("magnet", enc(magnet), false)
	section("overlaps", enc(ovl), false)
	section("state_of", enc(states), false)
	section("series_from_tags", enc(tags), false)
	section("episode_range", enc(ranges), true)
	buf.WriteString("}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	fns := map[string]int{}
	errs := 0
	for _, c := range g.cases {
		var x struct {
			Call struct{ Fn string }
			Want struct{ Error string }
		}
		if err := json.Unmarshal([]byte(c), &x); err != nil {
			t.Fatal(err)
		}
		fns[x.Call.Fn]++
		if x.Want.Error != "" {
			errs++
		}
	}
	t.Logf("%d cases (%d from the Go tests; %v; %d errors), %d magnet, %d overlaps, %d state_of, %d series_from_tags, %d episode_range",
		len(g.cases), tests, fns, errs, len(magnet), len(ovl), len(states), len(tags), len(ranges))
}
