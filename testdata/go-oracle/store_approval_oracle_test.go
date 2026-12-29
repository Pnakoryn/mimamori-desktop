// SPDX-License-Identifier: GPL-3.0-or-later

package approval

// Writes the Go oracle for mimamori-desktop's port of internal/approval (step 9, #109): the
// decisions on the ask list over a seeded v0.1.0 store and a fake download client, through
// approval.Service and the dispatcher it hands an approved pick to (dispatch.Approve, addNow,
// add, the series folder, ledger.Reconcile).
//
// Coverage, by call.fn:
//   - "approve": Service.Approve(call.id, call.by): the compare-and-set on the queue row,
//     ErrNotPending (decided, expired, overdue but not yet marked), a missing id, the
//     disk-space guard, the client's list/add/remove failures (the pick is reopened with the
//     error as its note), a release tracked already ("already tracked"), a completed or
//     failed download asked for again (re-add, adoption, the refused entry removed), magnet
//     text or .torrent link, the series folder created under the library root.
//   - "reject": Service.Reject(call.id, call.by, call.mode): block (also mode "") and skip,
//     an unknown mode, a skip the ledger refuses (the whole decision rolls back).
//   - "approve_all", "reject_all", "decide_all": ApproveAll / RejectAll / DecideAll with
//     call.ids (empty: every pending pick, oldest first); result {done, failed}.
//   - "expire": Service.Expire (pending past expires_at -> expired; decided ones older than
//     90 days deleted); result {expired}.
//
// Not covered (dropped in the desktop): dry run (ErrMode, TestApprovingInDryRunAddsNothing),
// no client configured (ErrNoClient), client.Provider, API tokens (checkSelf,
// ErrSelfApproval, created_by: every seeded row is "run"), signed links (links.go,
// TestQueuedPicksAreAnnouncedWithSignedLinks), upgrades (approvals.upgrade is always '';
// TestRejectedUpgradeKeepsTheEpisode, whose plain-pick half TestRejectModes covers), Torznab
// link resolving (no resolver is registered: source "nyaa" never resolves).
//
// Config (call.config): config.Defaults() with mode ("approve" or "auto"), min_free_space
// (bytes; 0 = guard off), category "anime" (Defaults' qBittorrent category, set on every
// add), folder_template "{title_romaji}", library_root "/library". library_readable false
// gives a library root that does not exist at the call (so the guard cannot measure it):
// with settings "disk_space.low" = true seeded the guard holds low and nothing is added
// ("paused until space recovers: /library cannot be measured; ..."). With
// library_readable true and min_free_space 1 the guard measures and is not low. A low
// measurement is not covered (its text holds the machine's free space).
//
// Fake client: call.client is its state before the call: {"torrents": [torrent],
// "list_error", "add_error", "add_errors": {hash: text}, "remove_error"}; torrent = {hash,
// name, state, progress, save_path, seeds, eta (ns), tags, category, stopped, downloaded,
// client_state, error, content_path}. List(tag) returns the torrents carrying the tag (all
// for ""), or fails with list_error. Add fails with add_errors[hash] or add_error, else
// lists a new torrent {hash, name: hash, state "queued", save_path, tags, category, stopped:
// Paused}; the hash is the magnet's btih, or the link's file name without ".torrent".
// Remove fails with remove_error, else drops the torrent (removing one it does not hold is
// not an error). want.client_calls are the calls in order: {"op": "list", "tag"}, {"op":
// "add", "hash", "link" (the magnet, or the .torrent URL), "save_path", "tags",
// "category", "stopped"}, {"op": "remove", "hash", "delete_files"}; want.client_after the
// torrents after the call, sorted by hash (the next chained case's call.client).
//
// Paths: the temporary library root is written as "/library" everywhere (save paths,
// client calls, error texts). Folders the dispatcher creates are relative in the store
// (series.folder_path, library_folders.path).
//
// Clock: call.now is Service.Now and the dispatcher's Now (UTC). library.EnsureFolder writes
// the wall clock into library_folders.scanned_at; a value written during the call is shown
// as call.now (in want.tables and in the seed of a later chained case). Nothing is masked.
// Every seeded clock column is a fixed value; the output is the same in any TZ.
//
// Cases: TestRejectModes (internal/approval), the approval halves of
// TestApproveModeMakesNoClientCallsUntilApproved, TestRejectedPicksAreSkippedInTheLedger,
// TestPendingPicksExpire and TestApprovalStaysPendingWhenTheClientFails
// (internal/orchestrator/approve_test.go) over a seeded queue in place of the runs that
// filled it, fixed edge cases, and a generated grid (math/rand/v2 PCG(90, 3), 300 worlds of
// one to four chained calls). Calls on one store are chained: each is a case whose seed is
// the store the calls before left.
//
// JSON shape (testdata/go-oracle/README.md, store oracle shape), one case per line:
// {"masked": [], "cases": [{"name", "seed": {table: [row]}, "call": {"fn", "now", "config",
// "client", "id", "ids", "by", "mode", "approve"}, "want": {"result", "error",
// "client_calls", "client_after", "tables": {table: [row]}}}]}
// result: approve/reject -> {"approval": approval, "entry": {action, save_path, error,
// approval_id}} (entry null for a reject); *_all -> {"done": [outcome], "failed": [{id,
// error}]}; expire -> {"expired": n}. approval = the store.Approval fields (times as Unix
// seconds) without created_by and upgrade.
//
// Needs storedump_oracle_test.go next to it (package approval). Run:
// ORACLE_OUT=/path/store_approval.json go test ./internal/approval -run TestWriteStoreApprovalOracle -count=1

import (
	"context"
	"crypto/sha1"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/client"
	"github.com/Pnakoryn/mimamori/internal/config"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// apBase is the clock every seeded wall-clock column is set to (2026-11-01T00:00:00Z);
// apNow the first call's clock (2026-11-29T12:00:00Z, TestRejectModes' now).
const (
	apBase = 1761955200
	apNow  = 1764417600
	apDay  = 86400
)

func apHash(s string) string {
	h := sha1.Sum([]byte(s))
	return hex.EncodeToString(h[:])
}

func apInt(v int) *int { return &v }

func apIntsNonNil(v []int) []int {
	if v == nil {
		return []int{}
	}
	return v
}

func apStrsNonNil(v []string) []string {
	if v == nil {
		return []string{}
	}
	return v
}

// ---- fake client ----

type apClient struct {
	torrents  map[string]client.Torrent
	listErr   string
	addErr    string
	addErrs   map[string]string
	removeErr string
	calls     []map[string]any
}

func newAPClient() *apClient {
	return &apClient{torrents: map[string]client.Torrent{}, addErrs: map[string]string{}}
}

func (f *apClient) Add(_ context.Context, req client.AddRequest) error {
	h := strings.TrimPrefix(req.Magnet, "magnet:?xt=urn:btih:")
	if i := strings.Index(h, "&"); i >= 0 {
		h = h[:i]
	}
	link := req.Magnet
	if req.URL != "" {
		h = strings.TrimSuffix(filepath.Base(req.URL), ".torrent")
		link = req.URL
	}
	f.calls = append(f.calls, map[string]any{"op": "add", "hash": h, "link": link, "save_path": req.SavePath,
		"tags": apStrsNonNil(req.Tags), "category": req.Category, "stopped": req.Paused})
	if e, ok := f.addErrs[h]; ok {
		return errors.New(e)
	}
	if f.addErr != "" {
		return errors.New(f.addErr)
	}
	f.torrents[h] = client.Torrent{Hash: h, Name: h, State: client.StateQueued, SavePath: req.SavePath,
		Tags: slices.Clone(req.Tags), Category: req.Category, Stopped: req.Paused}
	return nil
}

func (f *apClient) List(_ context.Context, tag string) ([]client.Torrent, error) {
	f.calls = append(f.calls, map[string]any{"op": "list", "tag": tag})
	if f.listErr != "" {
		return nil, errors.New(f.listErr)
	}
	var out []client.Torrent
	for _, h := range f.hashes() {
		t := f.torrents[h]
		if tag == "" || slices.Contains(t.Tags, tag) {
			out = append(out, t)
		}
	}
	return out, nil
}

func (f *apClient) Remove(_ context.Context, hash string, deleteFiles bool) error {
	f.calls = append(f.calls, map[string]any{"op": "remove", "hash": hash, "delete_files": deleteFiles})
	if f.removeErr != "" {
		return errors.New(f.removeErr)
	}
	delete(f.torrents, hash)
	return nil
}

func (f *apClient) hashes() []string {
	hs := make([]string, 0, len(f.torrents))
	for h := range f.torrents {
		hs = append(hs, h)
	}
	sort.Strings(hs)
	return hs
}

func apTorrentJSON(t client.Torrent) map[string]any {
	return map[string]any{"hash": t.Hash, "name": t.Name, "state": string(t.State), "progress": t.Progress,
		"save_path": t.SavePath, "seeds": t.Seeds, "eta": int64(t.ETA), "tags": apStrsNonNil(t.Tags),
		"category": t.Category, "stopped": t.Stopped, "downloaded": t.Downloaded, "client_state": t.ClientState,
		"error": t.Error, "content_path": t.ContentPath}
}

func (f *apClient) torrentsJSON() []any {
	out := []any{}
	for _, h := range f.hashes() {
		out = append(out, apTorrentJSON(f.torrents[h]))
	}
	return out
}

func (f *apClient) json() map[string]any {
	errs := map[string]string{}
	for k, v := range f.addErrs {
		errs[k] = v
	}
	return map[string]any{"torrents": f.torrentsJSON(), "list_error": f.listErr, "add_error": f.addErr,
		"add_errors": errs, "remove_error": f.removeErr}
}

// ---- worlds ----

type apShow struct {
	id       int64
	romaji   string
	english  string
	episodes int
	folder   *string // series.folder_path (relative), with its library_folders row
}

type apApproval struct {
	id                         int64
	series                     int64
	hash, title, link, viewURL string
	source, grp                string
	size                       int64
	seeders                    int
	batch                      bool
	eps                        []int
	from, to                   *int
	reasons                    []string
	runID                      *int64
	status                     string
	created, expires           int64
	decided                    *int64
	decidedBy, note            string
}

type apDL struct {
	hash     string
	series   int64
	state    string
	from, to *int
	eps      *string
	saveRel  string // under the root; "" for none
	errText  string
	finished *int64
	progress float64
}

type apEp struct {
	series        int64
	ep            int
	state, reason string
}

type apBlock struct {
	series      int64
	hash, title string
}

type apFolder struct {
	path   string
	series *int64
}

type apWorld struct {
	shows     []apShow
	approvals []apApproval
	dls       []apDL
	eps       []apEp
	blocked   []apBlock
	folders   []apFolder
	lowSet    *bool // settings disk_space.low
	torrents  []client.Torrent
	saveRels  map[string]string // torrent hash -> save path under the root
}

type apState struct {
	st    *store.Store
	dir   string
	root  string
	roots []string // every root path a call used: written as "/library"
	cl    *apClient
	pins  map[string][2]int64 // library_folders path -> {wall, pinned}
}

func apExec(t *testing.T, dir string, f func(db *sql.DB)) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	f(db)
}

func apSQL(t *testing.T, db *sql.DB, q string, args ...any) {
	t.Helper()
	if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

func (w apWorld) build(t *testing.T) *apState {
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	root := filepath.Join(t.TempDir(), "lib")
	if err := os.MkdirAll(root, 0o755); err != nil {
		t.Fatal(err)
	}
	s := &apState{st: st, dir: dir, root: root, roots: []string{root}, cl: newAPClient(), pins: map[string][2]int64{}}
	apExec(t, dir, func(db *sql.DB) {
		for _, sh := range w.shows {
			var eps any
			if sh.episodes > 0 {
				eps = sh.episodes
			}
			apSQL(t, db, `INSERT INTO series (id, title_romaji, title_english, format, airing_status, episodes,
				list_status, folder_path, monitored, updated_at, tracked) VALUES (?, ?, ?, 'TV', 'RELEASING', ?, 'CURRENT', ?, 1, ?, 1)`,
				sh.id, sh.romaji, sh.english, eps, sh.folder, apBase)
			if sh.folder != nil {
				apSQL(t, db, `INSERT INTO library_folders (path, series_id, confidence, method, scanned_at) VALUES (?, ?, 1, 'created', ?)`,
					*sh.folder, sh.id, apBase)
			}
		}
		for _, f := range w.folders {
			apSQL(t, db, `INSERT INTO library_folders (path, series_id, confidence, method, scanned_at) VALUES (?, ?, 0.9, 'auto', ?)`,
				f.path, f.series, apBase)
		}
		for _, a := range w.approvals {
			eps, _ := json.Marshal(apIntsNonNil(a.eps))
			reasons, _ := json.Marshal(apStrsNonNil(a.reasons))
			apSQL(t, db, `INSERT INTO approvals (id, series_id, infohash, title, link, view_url, source, grp, size, seeders,
				batch, episodes, ep_from, ep_to, reasons, run_id, status, created_at, expires_at, decided_at, decided_by, note,
				upgrade, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '', 'run')`,
				a.id, a.series, a.hash, a.title, a.link, a.viewURL, a.source, a.grp, a.size, a.seeders, a.batch,
				string(eps), a.from, a.to, string(reasons), a.runID, a.status, a.created, a.expires, a.decided, a.decidedBy, a.note)
		}
		for i, d := range w.dls {
			save := ""
			if d.saveRel != "" {
				save = filepath.Join(root, d.saveRel)
			}
			apSQL(t, db, `INSERT INTO downloads (infohash, series_id, ep_from, ep_to, episodes, client_id, save_path, state,
				added_at, finished_at, error, progress) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
				d.hash, d.series, d.from, d.to, d.eps, d.hash, save, d.state, apBase+int64(i)*60, d.finished, d.errText, d.progress)
		}
		for _, e := range w.eps {
			apSQL(t, db, `INSERT INTO episode_state (series_id, episode, state, actor, reason, updated_at) VALUES (?, ?, ?, 'user', ?, ?)`,
				e.series, e.ep, e.state, e.reason, apBase)
		}
		for _, b := range w.blocked {
			apSQL(t, db, `INSERT INTO blocked_releases (series_id, infohash, title, blocked_at, blocked_by) VALUES (?, ?, ?, ?, 'user')`,
				b.series, b.hash, b.title, apBase)
		}
		if w.lowSet != nil {
			v := "false"
			if *w.lowSet {
				v = "true"
			}
			apSQL(t, db, `INSERT INTO settings (key, value_json, updated_at) VALUES ('disk_space.low', ?, ?)`, v, apBase)
		}
	})
	for _, tr := range w.torrents {
		if rel, ok := w.saveRels[tr.Hash]; ok {
			tr.SavePath = filepath.Join(root, rel)
			if tr.ContentPath != "" {
				tr.ContentPath = filepath.Join(tr.SavePath, tr.ContentPath)
			}
		}
		s.cl.torrents[tr.Hash] = tr
	}
	return s
}

// dump is sdDump with the wall-clock values a call wrote replaced by the pinned ones.
func (s *apState) dump(t *testing.T) map[string][]sdRow {
	t.Helper()
	d := sdDump(t, s.dir)
	for _, row := range d["library_folders"] {
		p, ok := s.pins[row["path"].(string)]
		if v, isInt := row["scanned_at"].(int64); ok && isInt && v == p[0] {
			row["scanned_at"] = p[1]
		}
	}
	sort.Slice(d["library_folders"], func(i, j int) bool {
		return sdKey(t, d["library_folders"][i]) < sdKey(t, d["library_folders"][j])
	})
	return d
}

// pinWall records the library_folders rows whose scanned_at a call wrote from the wall
// clock (between w0 and w1, and not the seeded apBase).
func (s *apState) pinWall(t *testing.T, w0, w1, now int64) {
	t.Helper()
	apExec(t, s.dir, func(db *sql.DB) {
		rows, err := db.QueryContext(context.Background(),
			`SELECT path, scanned_at FROM library_folders WHERE scanned_at BETWEEN ? AND ?`, w0, w1)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = rows.Close() }()
		for rows.Next() {
			var p string
			var v int64
			if err := rows.Scan(&p, &v); err != nil {
				t.Fatal(err)
			}
			if old, ok := s.pins[p]; ok && old[0] == v {
				continue
			}
			s.pins[p] = [2]int64{v, now}
		}
	})
}

// ---- calls ----

type apCfg struct {
	mode     string
	min      int64
	readable bool
}

var apDef = apCfg{mode: config.ModeApprove, readable: true}

func (c apCfg) json() map[string]any {
	return map[string]any{"mode": c.mode, "min_free_space": c.min, "category": "anime",
		"folder_template": "{title_romaji}", "library_root": "/library", "library_readable": c.readable}
}

type apCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want map[string]any     `json:"want"`
	// roots are written as "/library".
	roots []string
}

type apGen struct {
	t     *testing.T
	cases []apCase
}

func apApprovalJSON(a store.Approval) map[string]any {
	var decided any
	if a.DecidedAt != nil {
		decided = a.DecidedAt.Unix()
	}
	var from, to any
	if a.EpFrom != nil {
		from = *a.EpFrom
	}
	if a.EpTo != nil {
		to = *a.EpTo
	}
	return map[string]any{"id": a.ID, "series_id": a.SeriesID, "infohash": a.InfoHash, "title": a.Title,
		"link": a.Link, "view_url": a.ViewURL, "source": a.Source, "group": a.Group, "size": a.Size,
		"seeders": a.Seeders, "batch": a.Batch, "episodes": apIntsNonNil(a.Episodes), "ep_from": from, "ep_to": to,
		"reasons": apStrsNonNil(a.Reasons), "run_id": a.RunID, "status": string(a.Status),
		"created_at": a.CreatedAt.Unix(), "expires_at": a.ExpiresAt.Unix(), "decided_at": decided,
		"decided_by": a.DecidedBy, "note": a.Note}
}

func apOutcomeJSON(o *Outcome, reject bool) map[string]any {
	out := map[string]any{"approval": apApprovalJSON(o.Approval), "entry": nil}
	if !reject {
		e := o.Entry
		errText := ""
		if e.Err != nil {
			errText = e.Err.Error()
		}
		out["entry"] = map[string]any{"action": string(e.Action), "save_path": e.SavePath, "error": errText,
			"approval_id": e.ApprovalID}
	}
	return out
}

func apBatchJSON(b *Batch, reject bool) map[string]any {
	done := []any{}
	for _, o := range b.Done {
		done = append(done, apOutcomeJSON(o, reject))
	}
	failed := []any{}
	for _, f := range b.Failed {
		failed = append(failed, map[string]any{"id": f.ID, "error": f.Err.Error()})
	}
	return map[string]any{"done": done, "failed": failed}
}

// call runs one call on s and records it. args holds the fn's own fields (id, ids, by, mode,
// approve).
func (g *apGen) call(name string, s *apState, now int64, c apCfg, fn string, args map[string]any) {
	t := g.t
	t.Helper()
	ctx := context.Background()
	seed := s.dump(t)
	sdAddSeq(t, s.dir, seed)
	root := s.root
	if !c.readable {
		root = filepath.Join(t.TempDir(), "lib") // does not exist
		s.roots = append(s.roots, root)
	}
	cfg := config.Defaults()
	cfg.Mode = c.mode
	cfg.MinFreeSpace = config.ByteSize(c.min)
	cfg.LibraryRoot = root
	clock := time.Unix(now, 0).UTC()
	svc := &Service{Store: s.st, Client: s.cl, Config: func(context.Context) *config.Config { return &cfg },
		Now: func() time.Time { return clock }}
	call := map[string]any{"fn": fn, "now": now, "config": c.json(), "client": s.cl.json()}
	for k, v := range args {
		call[k] = v
	}
	s.cl.calls = nil
	by, _ := args["by"].(string)
	mode, _ := args["mode"].(string)
	var ids []int64
	if v, ok := args["ids"].([]int64); ok {
		ids = v
	}
	var id int64
	if v, ok := args["id"].(int64); ok {
		id = v
	}
	w0 := time.Now().Unix()
	var res any
	var err error
	switch fn {
	case "approve":
		var o *Outcome
		if o, err = svc.Approve(ctx, id, by); err == nil {
			res = apOutcomeJSON(o, false)
		}
	case "reject":
		var o *Outcome
		if o, err = svc.Reject(ctx, id, by, RejectMode(mode)); err == nil {
			res = apOutcomeJSON(o, true)
		}
	case "approve_all":
		var b *Batch
		if b, err = svc.ApproveAll(ctx, by, ids...); err == nil {
			res = apBatchJSON(b, false)
		}
	case "reject_all":
		var b *Batch
		if b, err = svc.RejectAll(ctx, by, RejectMode(mode), ids...); err == nil {
			res = apBatchJSON(b, true)
		}
	case "decide_all":
		approve := args["approve"].(bool)
		var b *Batch
		if b, err = svc.DecideAll(ctx, approve, by, RejectMode(mode), ids...); err == nil {
			res = apBatchJSON(b, !approve)
		}
	case "expire":
		var n int
		if n, err = svc.Expire(ctx); err == nil {
			res = map[string]any{"expired": n}
		}
	default:
		t.Fatalf("unknown fn %q", fn)
	}
	w1 := time.Now().Unix()
	s.pinWall(t, w0, w1, now)
	want := map[string]any{"result": res, "error": ""}
	if err != nil {
		want["error"], want["result"] = err.Error(), nil
	}
	calls := []any{}
	for _, c := range s.cl.calls {
		calls = append(calls, c)
	}
	want["client_calls"] = calls
	want["client_after"] = s.cl.torrentsJSON()
	want["tables"] = sdChanged(t, seed, s.dump(t))
	g.cases = append(g.cases, apCase{Name: name, Seed: seed, Call: call, Want: want, roots: slices.Clone(s.roots)})
}

func (g *apGen) approve(name string, s *apState, now int64, c apCfg, id int64) {
	g.call(name, s, now, c, "approve", map[string]any{"id": id, "by": ByUser})
}

func (g *apGen) reject(name string, s *apState, now int64, c apCfg, id int64, mode string) {
	g.call(name, s, now, c, "reject", map[string]any{"id": id, "by": ByUser, "mode": mode})
}

func (g *apGen) all(name string, s *apState, now int64, c apCfg, fn string, mode string, approve bool, ids ...int64) {
	if ids == nil {
		ids = []int64{}
	}
	args := map[string]any{"by": ByUser, "ids": ids}
	switch fn {
	case "reject_all":
		args["mode"] = mode
	case "decide_all":
		args["mode"], args["approve"] = mode, approve
	}
	g.call(name, s, now, c, fn, args)
}

// ---- fixed cases ----

// apPick is a pending pick of series for eps, created at apNow - 1 h, expiring 7 days later.
func apPick(id, series int64, hash, title string, eps ...int) apApproval {
	lo, hi := slices.Min(eps), slices.Max(eps)
	return apApproval{id: id, series: series, hash: hash, title: title,
		link: "", viewURL: "https://nyaa.test/view/" + fmt.Sprint(id), source: "nyaa", grp: "SubsPlease",
		size: 1 << 30, seeders: 50, eps: eps, from: &lo, to: &hi, reasons: []string{"wanted", "group SubsPlease"},
		status: "pending", created: apNow - 3600, expires: apNow - 3600 + 7*apDay}
}

func (g *apGen) fixedCases() {
	t := g.t
	// TestRejectModes: block (mode ""), skip, an unknown mode changes nothing.
	{
		w := apWorld{shows: []apShow{{id: 1, romaji: "Series One", episodes: 12}}}
		for i, x := range []struct {
			hash string
			ep   int
		}{{"AAAA", 3}, {"bbbb", 4}, {"cccc", 5}} {
			a := apApproval{id: int64(i + 1), series: 1, hash: x.hash, title: "title " + x.hash, eps: []int{x.ep},
				status: "pending", created: apNow, expires: apNow + 3600}
			w.approvals = append(w.approvals, a)
		}
		s := w.build(t)
		g.reject("TestRejectModes/bogus mode", s, apNow, apDef, 3, "bogus")
		g.reject("TestRejectModes/default blocks", s, apNow, apDef, 1, "")
		g.reject("TestRejectModes/skip", s, apNow, apDef, 2, string(RejectSkip))
		g.reject("TestRejectModes/decided again", s, apNow, apDef, 1, string(RejectBlock))
		g.reject("TestRejectModes/explicit block", s, apNow, apDef, 3, string(RejectBlock))
	}

	// The orchestrator's approve tests, over a queue of 11 picks (two series) in place of the
	// run that filled it.
	queue := func() apWorld {
		w := apWorld{shows: []apShow{{id: 154587, romaji: "Sousou no Frieren", english: "Frieren", episodes: 28},
			{id: 130003, romaji: "Bocchi the Rock!", english: "Bocchi the Rock!", episodes: 12}}}
		id := int64(1)
		for ep := 1; ep <= 6; ep++ {
			title := fmt.Sprintf("[SubsPlease] Sousou no Frieren - %02d (1080p) [%s]", ep, strings.ToUpper(apHash(fmt.Sprint("f", ep))[:8]))
			p := apPick(id, 154587, apHash(fmt.Sprint("frieren", ep)), title, ep)
			if ep%2 == 0 {
				p.link = "https://nyaa.test/download/" + p.hash + ".torrent"
			}
			w.approvals = append(w.approvals, p)
			id++
		}
		for ep := 1; ep <= 5; ep++ {
			title := fmt.Sprintf("[SubsPlease] Bocchi the Rock! - %02d (1080p) & \"extras\"?", ep)
			w.approvals = append(w.approvals, apPick(id, 130003, apHash(fmt.Sprint("bocchi", ep)), title, ep))
			id++
		}
		return w
	}
	{
		s := queue().build(t)
		g.approve("TestApproveModeMakesNoClientCallsUntilApproved/approve first", s, apNow, apDef, 1)
		g.approve("TestApproveModeMakesNoClientCallsUntilApproved/approve again", s, apNow+60, apDef, 1)
		g.all("TestApproveModeMakesNoClientCallsUntilApproved/approve all", s, apNow+120, apDef, "approve_all", "", true)
	}
	{
		s := queue().build(t)
		g.reject("TestRejectedPicksAreSkippedInTheLedger/reject skip", s, apNow, apDef, 1, string(RejectSkip))
		g.reject("TestRejectedPicksAreSkippedInTheLedger/reject again", s, apNow, apDef, 1, string(RejectSkip))
	}
	{
		s := queue().build(t)
		later := int64(apNow + 7*apDay + 60)
		g.approve("TestPendingPicksExpire/overdue pick", s, later, apDef, 1)
		g.call("TestPendingPicksExpire/expire", s, later, apDef, "expire", map[string]any{})
		g.approve("TestPendingPicksExpire/expired pick", s, later, apDef, 2)
	}
	{
		s := queue().build(t)
		s.cl.addErr = "connection refused"
		g.approve("TestApprovalStaysPendingWhenTheClientFails/add fails", s, apNow, apDef, 1)
		s.cl.addErr = ""
		g.approve("TestApprovalStaysPendingWhenTheClientFails/retry", s, apNow+60, apDef, 1)
	}

	// Edge cases.
	edge := func(name string, w apWorld, c apCfg, prep func(*apState), fn string, args map[string]any) {
		s := w.build(t)
		if prep != nil {
			prep(s)
		}
		g.call("edge/"+name, s, apNow, c, fn, args)
	}
	one := func(mod func(*apApproval)) apWorld {
		w := apWorld{shows: []apShow{{id: 7, romaji: "Seven/Show: Part?", episodes: 12}}}
		p := apPick(1, 7, apHash("seven"), "[Grp] Seven - 03 [1080p]", 3)
		if mod != nil {
			mod(&p)
		}
		w.approvals = []apApproval{p}
		return w
	}
	h7 := apHash("seven")
	app1 := map[string]any{"id": int64(1), "by": ByUser}
	edge("missing id", one(nil), apDef, nil, "approve", map[string]any{"id": int64(99), "by": ByUser})
	edge("reject missing id", one(nil), apDef, nil, "reject", map[string]any{"id": int64(99), "by": ByUser, "mode": ""})
	edge("magnet title escaped", one(func(p *apApproval) { p.title = "[Grp] A&B = 100% ? #1 / ü 日本 + x" }), apDef, nil, "approve", app1)
	edge("link", one(func(p *apApproval) { p.link = "https://nyaa.test/download/" + h7 + ".torrent" }), apDef, nil, "approve", app1)
	edge("uppercase hash", one(func(p *apApproval) { p.hash = strings.ToUpper(h7) }), apDef, nil, "approve", app1)
	edge("empty hash", one(func(p *apApproval) { p.hash = "" }), apDef, nil, "approve", app1)
	edge("mode auto", one(nil), apCfg{mode: config.ModeAuto, readable: true}, nil, "approve", app1)
	edge("batch range with fewer episodes", one(func(p *apApproval) {
		p.batch, p.eps, p.from, p.to = true, []int{2, 5}, apInt(1), apInt(12)
	}), apDef, nil, "approve", app1)
	edge("batch full range", one(func(p *apApproval) {
		p.batch, p.eps, p.from, p.to = true, []int{1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12}, apInt(1), apInt(12)
	}), apDef, nil, "approve", app1)
	edge("no range", one(func(p *apApproval) { p.eps, p.from, p.to = nil, nil, nil }), apDef, nil, "approve", app1)
	edge("list fails", one(nil), apDef, func(s *apState) { s.cl.listErr = "connection refused" }, "approve", app1)
	edge("add fails for the hash", one(nil), apDef, func(s *apState) { s.cl.addErrs[h7] = "torrent rejected" }, "approve", app1)
	{
		w := one(nil)
		w.dls = []apDL{{hash: h7, series: 7, state: "downloading", from: apInt(3), to: apInt(3), saveRel: "Seven", progress: 0.4}}
		edge("tracked already", w, apDef, nil, "approve", app1)
	}
	{
		w := one(nil)
		w.dls = []apDL{{hash: h7, series: 7, state: "completed", from: apInt(3), to: apInt(3), saveRel: "Seven", progress: 1,
			finished: new(int64(apBase + 3600))}}
		edge("completed asked again, not in client", w, apDef, nil, "approve", app1)
		w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: client.StateCompleted, Progress: 1,
			Tags: []string{client.Tag, client.SeriesTag(7)}, Category: "anime"}}
		w.saveRels = map[string]string{h7: "Seven"}
		edge("completed asked again, in client", w, apDef, nil, "approve", app1)
		edge("completed asked again, remove fails", w, apDef, func(s *apState) { s.cl.removeErr = "busy" }, "approve", app1)
	}
	{
		w := one(nil)
		w.dls = []apDL{{hash: h7, series: 7, state: "failed", from: apInt(3), to: apInt(3), saveRel: "Seven", errText: "tracker error"}}
		edge("failed retried, not in client", w, apDef, nil, "approve", app1)
		w.saveRels = map[string]string{h7: "Seven"}
		tags := []string{client.Tag, client.SeriesTag(7)}
		w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: client.StateFailed, Tags: tags, Error: "tracker error", ClientState: "error"}}
		edge("failed retried, still failed in client", w, apDef, nil, "approve", app1)
		w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: client.StateFailed, Tags: tags,
			Error: "/x/Seven 03.mkv already exists; the torrent would write over it", ClientState: client.ClientStateRefused}}
		edge("failed retried, refused in client", w, apDef, nil, "approve", app1)
		w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: client.StateDownloading, Progress: 0.5, Seeds: 4, Tags: tags}}
		edge("failed retried, recovered in client", w, apDef, nil, "approve", app1)
	}
	{
		w := one(nil)
		w.saveRels = map[string]string{h7: "Elsewhere"}
		for _, st := range []client.State{client.StateQueued, client.StateDownloading, client.StateCompleted, client.StateStalled, client.StateFailed} {
			w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: st, Progress: 0.25, Tags: []string{client.Tag, client.SeriesTag(7)}}}
			edge("adopt "+string(st), w, apDef, nil, "approve", app1)
		}
		w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: client.StateFailed, Tags: []string{client.Tag},
			ClientState: client.ClientStateRefused, Error: "in the way"}}
		edge("refused without row", w, apDef, nil, "approve", app1)
		w.torrents = []client.Torrent{{Hash: h7, Name: "Seven 03", State: client.StateDownloading, Tags: []string{"other"}}}
		edge("untagged torrent is not listed", w, apDef, nil, "approve", app1)
	}
	{
		w := one(nil)
		w.shows[0].folder = new("Seven Folder")
		edge("series folder set", w, apDef, nil, "approve", app1)
		w.shows[0].folder = new("/elsewhere/Seven")
		edge("series folder outside root", w, apDef, nil, "approve", app1)
	}
	{
		w := one(nil)
		w.folders = []apFolder{{path: "Seven-Show- Part", series: new(int64(8))}}
		w.shows = append(w.shows, apShow{id: 8, romaji: "Other"})
		edge("folder name taken", w, apDef, nil, "approve", app1)
		w.folders = []apFolder{{path: "seven-show- part", series: nil}}
		edge("folder name unmapped", w, apDef, nil, "approve", app1)
	}
	edge("empty title", apWorld{shows: []apShow{{id: 9}}, approvals: []apApproval{apPick(1, 9, apHash("nine"), "", 1)}}, apDef, nil, "approve", app1)
	edge("disk guard on, space fine", one(nil), apCfg{mode: config.ModeApprove, min: 1, readable: true}, nil, "approve", app1)
	{
		w := one(nil)
		w.lowSet = new(true)
		edge("disk held low", w, apCfg{mode: config.ModeApprove, min: 5 << 30, readable: false}, nil, "approve", app1)
		edge("disk low stored, guard off", w, apCfg{mode: config.ModeApprove, readable: false}, nil, "approve", app1)
		edge("disk low stored, readable", w, apCfg{mode: config.ModeApprove, min: 1, readable: true}, nil, "approve", app1)
		edge("disk held low, approve all", w, apCfg{mode: config.ModeApprove, min: 5 << 30, readable: false}, nil, "approve_all",
			map[string]any{"by": ByUser, "ids": []int64{}})
		edge("disk held low, reject", w, apCfg{mode: config.ModeApprove, min: 5 << 30, readable: false}, nil, "reject",
			map[string]any{"id": int64(1), "by": ByUser, "mode": ""})
		w.lowSet = new(false)
		edge("unmeasurable, not low before", w, apCfg{mode: config.ModeApprove, min: 5 << 30, readable: false}, nil, "approve", app1)
	}
	{
		w := one(nil)
		w.eps = []apEp{{series: 7, ep: 3, state: "on_disk"}}
		edge("skip refused by the ledger", w, apDef, nil, "reject", map[string]any{"id": int64(1), "by": ByUser, "mode": "skip"})
		w.eps = []apEp{{series: 7, ep: 3, state: "skipped", reason: "earlier"}}
		edge("skip of a skipped episode", w, apDef, nil, "reject", map[string]any{"id": int64(1), "by": ByUser, "mode": "skip"})
		w.eps = []apEp{{series: 7, ep: 3, state: "wanted"}}
		edge("skip of a wanted episode", w, apDef, nil, "reject", map[string]any{"id": int64(1), "by": ByUser, "mode": "skip"})
		w.eps = nil
		w.blocked = []apBlock{{series: 7, hash: h7, title: "old"}}
		edge("block twice", w, apDef, nil, "reject", map[string]any{"id": int64(1), "by": ByUser, "mode": "block"})
	}
	edge("skip without episodes", one(func(p *apApproval) { p.eps = nil }), apDef, nil, "reject",
		map[string]any{"id": int64(1), "by": ByUser, "mode": "skip"})
	edge("reject by link", one(nil), apDef, nil, "reject", map[string]any{"id": int64(1), "by": ByLink, "mode": ""})
	edge("approve by link", one(nil), apDef, nil, "approve", map[string]any{"id": int64(1), "by": ByLink})

	// Batches.
	{
		s := queue().build(t)
		s.cl.addErrs[apHash("frieren2")] = "torrent rejected"
		g.all("batch/approve all with one failure", s, apNow, apDef, "approve_all", "", true)
	}
	{
		s := queue().build(t)
		s.cl.listErr = "connection refused"
		g.all("batch/approve all, client down", s, apNow, apDef, "approve_all", "", true, 3, 1, 99, 2)
	}
	{
		s := queue().build(t)
		g.all("batch/reject all bogus mode", s, apNow, apDef, "reject_all", "bogus", false)
		g.all("batch/reject some skip", s, apNow, apDef, "reject_all", "skip", false, 4, 2, 2, 99)
		g.all("batch/reject rest", s, apNow, apDef, "reject_all", "", false)
		g.all("batch/approve all, none pending", s, apNow, apDef, "approve_all", "", true)
	}
	{
		w := queue()
		w.approvals[0].expires = apNow - 1
		w.approvals[1].expires = apNow
		w.approvals[2].status, w.approvals[2].decided, w.approvals[2].decidedBy = "approved", new(int64(apNow-91*apDay)), "user"
		w.approvals[3].status, w.approvals[3].decided, w.approvals[3].decidedBy = "rejected", new(int64(apNow-89*apDay)), "user"
		w.approvals[4].status, w.approvals[4].decided, w.approvals[4].decidedBy = "expired", new(int64(apNow-90*apDay-1)), "expiry"
		s := w.build(t)
		g.all("batch/decide all approve expires first", s, apNow, apDef, "decide_all", "", true)
		s2 := w.build(t)
		g.all("batch/decide all reject skip", s2, apNow, apDef, "decide_all", "skip", false, 1, 6, 7)
		s3 := w.build(t)
		g.all("batch/decide all reject bogus", s3, apNow, apDef, "decide_all", "bogus", false)
		s4 := w.build(t)
		g.call("batch/expire and purge", s4, apNow, apDef, "expire", map[string]any{})
		g.call("batch/expire again", s4, apNow+apDay, apDef, "expire", map[string]any{})
	}
}

// ---- grid ----

func apPickOne[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

var apTitles = []string{"Sousou no Frieren", "Bocchi the Rock!", "Kusuriya no Hitorigoto", "Oshi no Ko", "Re:Zero",
	"Dandadan", "Fate/Zero", "Mushoku Tensei: Part 2", "Spy x Family", "Kaguya-sama"}

var apGroups = []string{"SubsPlease", "Erai-raws", "EMBER", "ASW", ""}

func (g *apGen) gridWorld(r *rand.Rand, i int) apWorld {
	var w apWorld
	n := 1 + r.IntN(3)
	for k := range n {
		sh := apShow{id: int64(1000 + k), romaji: apPickOne(r, apTitles), episodes: []int{0, 12, 24}[r.IntN(3)]}
		if r.IntN(4) == 0 {
			sh.english = sh.romaji + " (EN)"
		}
		if r.IntN(4) == 0 {
			sh.folder = new(fmt.Sprintf("%s [%d]", sh.romaji, k))
		}
		w.shows = append(w.shows, sh)
	}
	if r.IntN(5) == 0 {
		w.folders = append(w.folders, apFolder{path: strings.ReplaceAll(w.shows[0].romaji, "/", "-")})
	}
	if r.IntN(10) == 0 {
		w.lowSet = new(r.IntN(2) == 0)
	}
	w.saveRels = map[string]string{}
	na := 1 + r.IntN(6)
	for k := range na {
		sh := apPickOne(r, w.shows)
		hash := apHash(fmt.Sprint("grid", i, k))
		if r.IntN(8) == 0 {
			hash = strings.ToUpper(hash)
		}
		if r.IntN(10) == 0 && k > 0 {
			hash = w.approvals[0].hash // the same release queued twice
		}
		grp := apPickOne(r, apGroups)
		ep := 1 + r.IntN(12)
		var eps []int
		batch := r.IntN(5) == 0
		if batch {
			for e := ep; e < ep+1+r.IntN(4); e++ {
				if r.IntN(4) > 0 {
					eps = append(eps, e)
				}
			}
		} else {
			eps = []int{ep}
		}
		title := fmt.Sprintf("[%s] %s - %02d (1080p)", grp, sh.romaji, ep)
		if r.IntN(6) == 0 {
			title += " & more #" + fmt.Sprint(k)
		}
		a := apApproval{id: int64(k + 1), series: sh.id, hash: hash, title: title, source: "nyaa", grp: grp,
			size: int64(r.IntN(2000)) << 20, seeders: r.IntN(200), batch: batch, eps: eps,
			reasons: []string{"wanted"}, status: "pending", created: apNow - int64(r.IntN(3))*apDay - int64(r.IntN(3600)),
			viewURL: "https://nyaa.test/view/" + fmt.Sprint(k)}
		if len(eps) > 0 {
			lo, hi := slices.Min(eps), slices.Max(eps)
			if batch {
				lo, hi = ep, ep+3
			}
			a.from, a.to = &lo, &hi
		}
		if r.IntN(8) == 0 {
			a.created = apNow - 8*apDay // overdue, not yet marked expired
		}
		a.expires = a.created + 7*apDay
		if r.IntN(3) == 0 {
			a.link = "https://nyaa.test/download/" + strings.ToLower(hash) + ".torrent"
		}
		if r.IntN(4) == 0 {
			rid := int64(1 + r.IntN(5))
			a.runID = &rid
		}
		switch r.IntN(15) {
		case 0:
			a.status, a.decided, a.decidedBy = "approved", new(a.created+apDay), "user"
			a.note = "added"
		case 1:
			a.status, a.decided, a.decidedBy = "rejected", new(a.created+apDay), "user"
		case 2:
			a.status, a.decided, a.decidedBy = "expired", new(a.expires), "expiry"
		}
		if r.IntN(6) == 0 {
			a.note = "add \"x\": add to client: connection refused"
		}
		w.approvals = append(w.approvals, a)

		lh := strings.ToLower(hash)
		tags := []string{client.Tag, client.SeriesTag(sh.id)}
		if r.IntN(3) == 0 && !slices.ContainsFunc(w.dls, func(d apDL) bool { return d.hash == lh }) {
			d := apDL{hash: lh, series: sh.id, state: apPickOne(r, []string{"queued", "downloading", "completed",
				"failed", "stalled", "removed"}), from: a.from, to: a.to, saveRel: sh.romaji}
			if d.state == "completed" {
				d.progress, d.finished = 1, new(int64(apBase+apDay))
			}
			if d.state == "failed" {
				d.errText = "tracker error"
			}
			w.dls = append(w.dls, d)
		}
		if r.IntN(3) == 0 && !slices.ContainsFunc(w.torrents, func(tr client.Torrent) bool { return tr.Hash == lh }) {
			st := apPickOne(r, []client.State{client.StateQueued, client.StateDownloading, client.StateCompleted,
				client.StateStalled, client.StateFailed})
			tr := client.Torrent{Hash: lh, Name: title, State: st, Progress: float64(r.IntN(5)) / 4,
				Seeds: r.IntN(10), Tags: tags, Category: "anime"}
			if st == client.StateFailed {
				tr.Error = "tracker error"
				if r.IntN(2) == 0 {
					tr.ClientState, tr.Error = client.ClientStateRefused, "/x/a.mkv already exists; the torrent would write over it"
				}
			}
			if r.IntN(6) == 0 {
				tr.Tags = []string{"other"}
			}
			w.saveRels[lh] = sh.romaji
			w.torrents = append(w.torrents, tr)
		}
		for _, e := range eps {
			if r.IntN(4) == 0 && !slices.ContainsFunc(w.eps, func(x apEp) bool { return x.series == sh.id && x.ep == e }) {
				w.eps = append(w.eps, apEp{series: sh.id, ep: e, state: apPickOne(r, []string{"wanted", "skipped",
					"on_disk", "downloading", "blocked", "watched"})})
			}
		}
		if r.IntN(8) == 0 && !slices.ContainsFunc(w.blocked, func(b apBlock) bool { return b.series == sh.id && b.hash == lh }) {
			w.blocked = append(w.blocked, apBlock{series: sh.id, hash: lh, title: "earlier"})
		}
	}
	// Torrents unrelated to the queue.
	if r.IntN(4) == 0 {
		w.torrents = append(w.torrents, client.Torrent{Hash: apHash(fmt.Sprint("stray", i)), Name: "stray",
			State: client.StateDownloading, Tags: []string{client.Tag}})
	}
	return w
}

func (g *apGen) gridCases() {
	t := g.t
	r := rand.New(rand.NewPCG(90, 3))
	for i := range 300 {
		w := g.gridWorld(r, i)
		s := w.build(t)
		ncalls := 1 + r.IntN(4)
		now := int64(apNow)
		for k := range ncalls {
			c := apCfg{mode: apPickOne(r, []string{config.ModeApprove, config.ModeAuto}), readable: true}
			switch r.IntN(10) {
			case 0:
				c.min = 1
			case 1:
				c.min, c.readable = 5<<30, false
			}
			s.cl.listErr, s.cl.addErr, s.cl.removeErr = "", "", ""
			s.cl.addErrs = map[string]string{}
			switch r.IntN(12) {
			case 0:
				s.cl.listErr = "connection refused"
			case 1:
				s.cl.addErr = "add failed: 503"
			case 2:
				s.cl.removeErr = "remove failed"
			case 3:
				s.cl.addErrs[strings.ToLower(apPickOne(r, w.approvals).hash)] = "torrent rejected"
			}
			switch r.IntN(20) {
			case 0, 1:
				now += 7*apDay + int64(r.IntN(3))*apDay
			case 2:
				now += 95 * apDay
			default:
				now += int64(r.IntN(3600))
			}
			all, err := s.st.ListApprovals(context.Background(), 0, store.ApprovalPending)
			if err != nil {
				t.Fatal(err)
			}
			var pend []store.Approval
			for _, a := range all {
				if a.ExpiresAt.Unix() > now {
					pend = append(pend, a)
				}
			}
			if k > 0 && len(pend) == 0 && r.IntN(3) > 0 {
				break // nothing left to decide: end most chains here
			}
			pickID := func() int64 {
				if len(pend) > 0 && r.IntN(5) > 0 {
					return pend[r.IntN(len(pend))].ID // mostly a pending pick that is not overdue
				}
				if r.IntN(6) == 0 {
					return int64(len(w.approvals) + 1) // no such pick
				}
				return int64(1 + r.IntN(len(w.approvals)))
			}
			id := pickID()
			var ids []int64
			for range r.IntN(4) {
				ids = append(ids, pickID())
			}
			mode := apPickOne(r, []string{"", "block", "skip", "skip", "block", "bogus"})
			by := ByUser
			if r.IntN(10) == 0 {
				by = ByLink
			}
			name := fmt.Sprintf("grid %d/%d", i, k)
			switch r.IntN(10) {
			case 0, 1, 2, 3:
				g.call(name, s, now, c, "approve", map[string]any{"id": id, "by": by})
			case 4, 5:
				g.call(name, s, now, c, "reject", map[string]any{"id": id, "by": by, "mode": mode})
			case 6:
				g.call(name, s, now, c, "approve_all", map[string]any{"by": by, "ids": apIDs(ids)})
			case 7:
				g.call(name, s, now, c, "reject_all", map[string]any{"by": by, "mode": mode, "ids": apIDs(ids)})
			case 8:
				g.call(name, s, now, c, "decide_all", map[string]any{"by": by, "mode": mode, "approve": r.IntN(2) == 0,
					"ids": apIDs(ids)})
			default:
				g.call(name, s, now, c, "expire", map[string]any{})
			}
		}
	}
}

func apIDs(ids []int64) []int64 {
	if ids == nil {
		return []int64{}
	}
	return ids
}

func TestWriteStoreApprovalOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	g := &apGen{t: t}
	g.fixedCases()
	g.gridCases()

	tmp := os.TempDir()
	var buf strings.Builder
	buf.WriteString(`{"masked": [],` + "\n" + `"cases": [` + "\n")
	counts := map[string]int{}
	errs := map[string]int{}
	for i, c := range g.cases {
		b, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		text := string(b)
		roots := slices.Clone(c.roots)
		sort.Slice(roots, func(i, j int) bool { return len(roots[i]) > len(roots[j]) })
		for _, root := range roots {
			text = strings.ReplaceAll(text, root, "/library")
		}
		if strings.Contains(text, tmp) {
			t.Fatalf("case %s holds a temporary path: %s", c.Name, text)
		}
		buf.WriteString(text)
		if i < len(g.cases)-1 {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
		fn := c.Call["fn"].(string)
		counts[fn]++
		if c.Want["error"] != "" {
			errs[fn]++
		}
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	fns := make([]string, 0, len(counts))
	for fn := range counts {
		fns = append(fns, fn)
	}
	sort.Strings(fns)
	for _, fn := range fns {
		t.Logf("%s: %d cases, %d errors", fn, counts[fn], errs[fn])
	}
	t.Logf("%d cases", len(g.cases))
}
