// SPDX-License-Identifier: GPL-3.0-or-later

package ledger

// Writes the Go oracles for mimamori-desktop's port of internal/ledger's store-backed part
// (#38, port step 5), against a real v0.1.0 store:
//   - store_ledger.json: Allowed over every (from, to, actor), ListEpisodeStates/Load,
//     store.ApplyEpisodeTransitions, Set, Request, Unskip, Skip and Block.
//   - store_ledger_reconcile.json: Reconcile.
//
// Cases are the scenarios of ledger_test.go, upgrade_test.go and store/ledger_test.go (each
// call one case) plus deterministic generated grids. Needs storedump_oracle_test.go (package
// ledger) next to it. Run, each twice, and cmp the outputs:
// ORACLE_OUT=/path/store_ledger.json go test ./internal/ledger -run 'TestWriteStoreLedgerOracle$' -count=1
// ORACLE_OUT=/path/store_ledger_reconcile.json go test ./internal/ledger -run TestWriteStoreLedgerReconcileOracle -count=1

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// olBase is the grids' "now"; the scenarios start at the fixture's time like their tests.
var olBase = time.Date(2026, 10, 20, 12, 0, 0, 0, time.UTC)

// olClock is written to series.updated_at before every dump: UpsertSeries and
// SetSeriesListState stamp it with the wall clock, and no ledger function reads it.
const olClock = 1767225600

type olWant struct {
	Result any                `json:"result"`
	Error  string             `json:"error"`
	Tables map[string][]sdRow `json:"tables"`
}

type olCase struct {
	Name string             `json:"name"`
	Seed map[string][]sdRow `json:"seed"`
	Call map[string]any     `json:"call"`
	Want olWant             `json:"want"`
}

type olAllowed struct {
	From  string `json:"from"`
	To    string `json:"to"`
	Actor string `json:"actor"`
	Want  bool   `json:"want"`
}

// olT is a transition as the oracle writes it; from "" is an episode without a row.
type olT struct {
	SeriesID    int64  `json:"series_id"`
	Episode     int    `json:"episode"`
	From        string `json:"from"`
	To          string `json:"to"`
	Actor       string `json:"actor"`
	Reason      string `json:"reason"`
	DownloadID  *int64 `json:"download_id"`
	LocalFileID *int64 `json:"local_file_id"`
	LocalPath   string `json:"local_path"`
	At          int64  `json:"at"`
}

type olRec struct {
	SeriesID    int64  `json:"series_id"`
	Episode     int    `json:"episode"`
	State       string `json:"state"`
	DownloadID  *int64 `json:"download_id"`
	LocalFileID *int64 `json:"local_file_id"`
	LocalPath   string `json:"local_path"`
	Actor       string `json:"actor"`
	Reason      string `json:"reason"`
	UpdatedAt   int64  `json:"updated_at"`
}

func olTrans(ts []store.EpisodeTransition) []olT {
	out := []olT{}
	for _, t := range ts {
		out = append(out, olT{t.SeriesID, t.Episode, string(t.From), string(t.To), t.Actor, t.Reason,
			t.DownloadID, t.LocalFileID, t.LocalPath, t.At.Unix()})
	}
	return out
}

func olFromT(ts []olT) []store.EpisodeTransition {
	var out []store.EpisodeTransition
	for _, t := range ts {
		out = append(out, store.EpisodeTransition{SeriesID: t.SeriesID, Episode: t.Episode, From: State(t.From),
			To: State(t.To), Actor: t.Actor, Reason: t.Reason, DownloadID: t.DownloadID, LocalFileID: t.LocalFileID,
			LocalPath: t.LocalPath, At: time.Unix(t.At, 0).UTC()})
	}
	return out
}

func olAny[T any](xs []T) []any {
	out := make([]any, len(xs))
	for i, x := range xs {
		out[i] = x
	}
	return out
}

func olInts(x []int) []int {
	if x == nil {
		return []int{}
	}
	return x
}

func olI64s(x []int64) []int64 {
	if x == nil {
		return []int64{}
	}
	return x
}

// olOut collects the cases of both files.
type olOut struct {
	root      string
	n         int
	ledger    []olCase
	reconcile []olCase
}

// olFix is the ledger tests' fixture plus what the oracle needs: the store's directory, a
// raw connection for the clock fix-up, and where its cases go.
type olFix struct {
	*fixture
	dir  string
	raw  *sql.DB
	name string
	step int
	out  *olOut
}

func (o *olOut) fix(t *testing.T, name string) *olFix {
	t.Helper()
	o.n++
	dir := filepath.Join(o.root, fmt.Sprintf("s%04d", o.n))
	storetest.Seed(t, dir)
	ctx := context.Background()
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	f := &fixture{t: t, ctx: ctx, st: st, now: olBase}
	if err := st.UpsertSeries(ctx, store.Series{ID: 1, Monitored: true, AiringStatus: "FINISHED", Episodes: ptr(12)}); err != nil {
		t.Fatal(err)
	}
	return &olFix{fixture: f, dir: dir, raw: raw, name: name, out: o}
}

func (o *olFix) close() {
	_ = o.raw.Close()
	_ = o.st.Close()
	if err := os.RemoveAll(o.dir); err != nil {
		o.t.Fatal(err)
	}
}

// capture records one call: the rows before it, its result or error, and the tables it changed.
func (o *olFix) capture(into *[]olCase, label string, call map[string]any, fn func() (any, error)) {
	o.t.Helper()
	if _, err := o.raw.Exec(`UPDATE series SET updated_at = ?`, olClock); err != nil {
		o.t.Fatal(err)
	}
	seed := sdDump(o.t, o.dir)
	res, err := fn()
	after := sdDump(o.t, o.dir)
	o.step++
	c := olCase{Name: fmt.Sprintf("%s/%02d %s", o.name, o.step, label), Seed: seed, Call: call,
		Want: olWant{Result: res, Tables: sdChanged(o.t, seed, after)}}
	if err != nil {
		c.Want.Result, c.Want.Error = nil, err.Error()
	}
	*into = append(*into, c)
}

// rec runs Reconcile a minute later, like fixture.reconcile, as one reconcile case.
func (o *olFix) rec(label string) {
	o.t.Helper()
	o.now = o.now.Add(time.Minute)
	now := o.now
	o.capture(&o.out.reconcile, label, map[string]any{"fn": "reconcile", "now": now.Unix()}, func() (any, error) {
		ts, err := Reconcile(o.ctx, o.st, now)
		return olTrans(ts), err
	})
}

// set runs Set ("set") or one of its wrappers as one ledger case.
func (o *olFix) set(label, fn string, seriesID int64, eps []int, to State, actor, reason string) {
	o.t.Helper()
	now := o.now
	call := map[string]any{"fn": fn, "series_id": seriesID, "episodes": olInts(eps), "reason": reason, "now": now.Unix()}
	if fn == "set" {
		call["to"], call["actor"] = string(to), actor
	}
	o.capture(&o.out.ledger, label, call, func() (any, error) {
		var ts []store.EpisodeTransition
		var err error
		switch fn {
		case "set":
			ts, err = Set(o.ctx, o.st, seriesID, eps, to, actor, reason, now)
		case "request":
			ts, err = Request(o.ctx, o.st, seriesID, eps, reason, now)
		case "unskip":
			ts, err = Unskip(o.ctx, o.st, seriesID, eps, reason, now)
		case "skip":
			ts, err = Skip(o.ctx, o.st, seriesID, eps, reason, now)
		case "block":
			ts, err = Block(o.ctx, o.st, seriesID, eps, reason, now)
		default:
			o.t.Fatalf("unknown fn %s", fn)
		}
		return olTrans(ts), err
	})
}

// apply runs store.ApplyEpisodeTransitions as one ledger case.
func (o *olFix) apply(label string, ts []olT) {
	o.t.Helper()
	if ts == nil {
		ts = []olT{}
	}
	o.capture(&o.out.ledger, label, map[string]any{"fn": "apply", "transitions": ts}, func() (any, error) {
		return nil, o.st.ApplyEpisodeTransitions(o.ctx, olFromT(ts))
	})
}

// load runs Load as one ledger case; the result is its records by series, then episode.
func (o *olFix) load(label string, ids []int64) {
	o.t.Helper()
	o.capture(&o.out.ledger, label, map[string]any{"fn": "load", "series_ids": olI64s(ids)}, func() (any, error) {
		m, err := Load(o.ctx, o.st, ids...)
		if err != nil {
			return nil, err
		}
		recs, err := o.st.ListEpisodeStates(o.ctx, ids...) // the same rows, in Load's key order
		if err != nil {
			return nil, err
		}
		n := 0
		for _, eps := range m {
			n += len(eps)
		}
		if n != len(recs) {
			o.t.Fatalf("load has %d rows, the list %d", n, len(recs))
		}
		out := []olRec{}
		for _, r := range recs {
			out = append(out, olRec{r.SeriesID, r.Episode, string(r.State), r.DownloadID, r.LocalFileID, r.LocalPath,
				r.Actor, r.Reason, r.UpdatedAt.Unix()})
		}
		return out, nil
	})
}

func (o *olFix) dlID(hash string) int64 {
	o.t.Helper()
	id, err := o.st.DownloadID(o.ctx, hash)
	if err != nil {
		o.t.Fatal(err)
	}
	return id
}

func (o *olFix) fileID(path string) int64 {
	o.t.Helper()
	files, err := o.st.ListLocalFiles(o.ctx)
	if err != nil {
		o.t.Fatal(err)
	}
	for _, f := range files {
		if f.Path == path {
			return f.ID
		}
	}
	o.t.Fatalf("no file %s", path)
	return 0
}

func (o *olFix) fileAt(path string, ep float64, mtime time.Time) {
	o.t.Helper()
	if err := o.st.UpsertLocalFile(o.ctx, store.LocalFile{Path: path, SeriesID: ptr(int64(1)), EpFrom: ptr(ep), EpTo: ptr(ep),
		Status: store.FilePresent, MTime: mtime}); err != nil {
		o.t.Fatal(err)
	}
}

func (o *olFix) vanish(hash string, ep int, p float64) {
	o.t.Helper()
	if err := o.st.UpsertDownload(o.ctx, store.Download{InfoHash: hash, SeriesID: ptr(int64(1)), EpFrom: ptr(ep), EpTo: ptr(ep),
		State: store.DownloadRemoved, AddedAt: o.now, Error: store.VanishedError, Progress: p}); err != nil {
		o.t.Fatal(err)
	}
}

func (o *olFix) release(hash, title string) {
	o.t.Helper()
	if err := o.st.UpsertRelease(o.ctx, store.Release{InfoHash: hash, Source: "nyaa", Title: title}, olBase); err != nil {
		o.t.Fatal(err)
	}
}

func TestWriteStoreLedgerOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to the output file")
	}
	out := olBuild(t)
	var allowed []olAllowed
	froms := append([]State{""}, States...)
	actors := []string{ActorLibrary, ActorDispatch, ActorList, ActorUndo, ActorUser, "approval", "migration", ""}
	for _, from := range froms {
		for _, to := range States {
			for _, a := range actors {
				allowed = append(allowed, olAllowed{string(from), string(to), a, Allowed(from, to, a)})
			}
		}
	}
	olWrite(t, path, allowed, out.ledger)
	t.Logf("%d cases, %d allowed", len(out.ledger), len(allowed))
}

func TestWriteStoreLedgerReconcileOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to the output file")
	}
	out := olBuild(t)
	olWrite(t, path, nil, out.reconcile)
	t.Logf("%d cases", len(out.reconcile))
}

// olBuild runs every scenario and grid; the calls land in out.ledger or out.reconcile.
func olBuild(t *testing.T) *olOut {
	out := &olOut{root: t.TempDir()}
	olScenarios(t, out)
	olSetGrid(t, out)
	olApplyGrid(t, out)
	olReconcileGrid(t, out)
	return out
}

// olWrite writes one case (and one allowed row) per line, like the step-4 oracles.
func olWrite(t *testing.T, path string, allowed []olAllowed, cases []olCase) {
	lines := func(xs []any) string {
		var b strings.Builder
		for i, x := range xs {
			j, err := json.Marshal(x)
			if err != nil {
				t.Fatal(err)
			}
			if i > 0 {
				b.WriteString(",\n")
			}
			b.Write(j)
		}
		return b.String()
	}
	var b strings.Builder
	b.WriteString("{\"masked\": [],\n")
	if allowed != nil {
		b.WriteString("\"allowed\": [\n" + lines(olAny(allowed)) + "\n],\n")
	}
	b.WriteString("\"cases\": [\n" + lines(olAny(cases)) + "\n]}\n")
	if err := os.WriteFile(path, []byte(b.String()), 0o600); err != nil {
		t.Fatal(err)
	}
}

// olScenarios replays the package's tests, each call one case.
func olScenarios(t *testing.T, out *olOut) {
	// store/ledger_test.go TestApplyEpisodeTransitions.
	{
		o := out.fix(t, "ApplyEpisodeTransitions")
		o.file("S/01.mkv", 1, 1, store.FilePresent)
		fid := o.fileID("S/01.mkv")
		t0 := olBase.Unix()
		o.apply("two new rows", []olT{
			{SeriesID: 1, Episode: 1, To: "on_disk", Actor: "library", Reason: "appeared", LocalFileID: &fid, LocalPath: "S/01.mkv", At: t0},
			{SeriesID: 1, Episode: 2, To: "skipped", Actor: "user", At: t0},
		})
		o.apply("stale rolls back", []olT{
			{SeriesID: 1, Episode: 2, From: "skipped", To: "wanted", Actor: "user", At: t0},
			{SeriesID: 1, Episode: 1, From: "wanted", To: "skipped", Actor: "user", At: t0},
		})
		o.apply("relink", []olT{{SeriesID: 1, Episode: 1, From: "on_disk", To: "on_disk", LocalFileID: &fid, LocalPath: "S/renamed.mkv", At: t0 + 60}})
		o.apply("re-mark with actor", []olT{{SeriesID: 1, Episode: 1, From: "on_disk", To: "on_disk", Actor: "user", Reason: "again", At: t0 + 120}})
		o.apply("empty batch", nil)
		o.apply("chain in one batch", []olT{
			{SeriesID: 1, Episode: 3, To: "downloading", Actor: "dispatch", At: t0},
			{SeriesID: 1, Episode: 3, From: "downloading", To: "acquired_removed", Actor: "dispatch", At: t0 + 1},
			{SeriesID: 1, Episode: 3, From: "acquired_removed", To: "watched", Actor: "list", At: t0 + 2},
		})
		o.apply("relink of a missing row is stale", []olT{{SeriesID: 1, Episode: 9, From: "on_disk", To: "on_disk", At: t0}})
		o.apply("unknown download", []olT{{SeriesID: 1, Episode: 4, To: "downloading", Actor: "dispatch", DownloadID: ptr(int64(999)), At: t0}})
		o.apply("unknown series", []olT{{SeriesID: 77, Episode: 1, To: "wanted", Actor: "user", At: t0}})
		o.load("all", nil)
		o.load("series 1", []int64{1})
		o.load("unknown series", []int64{77})
		o.close()
	}
	// TestDeleteAfterDownload.
	{
		o := out.fix(t, "DeleteAfterDownload")
		o.download("aa", 3, 3, store.DownloadQueued, "")
		o.rec("added")
		o.rec("again")
		o.download("aa", 3, 3, store.DownloadCompleted, "")
		o.file("S/03.mkv", 3, 3, store.FilePresent)
		o.rec("completed")
		o.rm("S/03.mkv")
		o.rec("deleted")
		o.rec("stays removed")
		if err := o.st.UpsertSeries(o.ctx, store.Series{ID: 1, Progress: 3}); err != nil {
			t.Fatal(err)
		}
		o.rec("watched")
		o.set("request", "request", 1, []int{3}, "", "", "")
		o.rec("requested stays wanted")
		o.set("request again is no change", "request", 1, []int{3}, "", "", "")
		o.load("loaded", []int64{1})
		o.close()
	}
	// TestStallThenFallback, with release titles.
	{
		o := out.fix(t, "StallThenFallback")
		o.release("aa", "[Grp] Show - 05 [1080p]")
		o.download("aa", 5, 5, store.DownloadStalled, "")
		o.rec("added")
		o.download("aa", 5, 5, store.DownloadRemoved, "stalled: no seeds for 6h0m0s")
		o.rec("stalled")
		o.download("bb", 5, 5, store.DownloadQueued, "")
		o.rec("fallback")
		o.download("bb", 5, 5, store.DownloadFailed, "the client reports an error")
		o.rec("failed")
		o.download("cc", 5, 5, store.DownloadQueued, "")
		o.rec("second fallback")
		o.download("cc", 5, 5, store.DownloadFailed, "")
		o.rec("failed without error")
		o.close()
	}
	// TestCompletedButNotInLibrary.
	{
		o := out.fix(t, "CompletedButNotInLibrary")
		o.download("aa", 1, 2, store.DownloadQueued, "")
		o.file("S/01.mkv", 1, 1, store.FilePresent)
		o.rec("added")
		o.download("aa", 1, 2, store.DownloadCompleted, "")
		o.rec("completed")
		o.download("bb", 7, 7, store.DownloadCompleted, "")
		o.rec("unseen")
		o.file("S/07.mkv", 7, 7, store.FilePresent)
		o.rec("late file")
		o.close()
	}
	// TestRenameAndReidentify.
	{
		o := out.fix(t, "RenameAndReidentify")
		o.file("S/01.mkv", 1, 1, store.FilePresent)
		o.file("S/02.mkv", 2, 2, store.FilePresent)
		o.rec("scan")
		o.rm("S/01.mkv")
		o.file("S/Show - 01.mkv", 1, 1, store.FilePresent)
		o.rec("renamed")
		o.file("S/02.mkv", 2, 2, store.FileUnknown)
		o.rec("re-identified")
		if err := o.st.UpsertLocalFile(o.ctx, store.LocalFile{Path: "S/Show - 01.mkv", SeriesID: ptr(int64(1)),
			EpFrom: ptr(1.0), EpTo: ptr(1.0), Status: store.FileIgnored, Reason: "sample"}); err != nil {
			t.Fatal(err)
		}
		o.rec("ignored with a reason")
		o.close()
	}
	// TestUserStatesAreKept.
	{
		o := out.fix(t, "UserStatesAreKept")
		o.set("skip", "skip", 1, []int{4}, "", "", "")
		o.set("block", "block", 1, []int{5}, "", "", "batch only")
		o.download("aa", 4, 5, store.DownloadQueued, "")
		o.file("S/05.mkv", 5, 5, store.FilePresent)
		o.rec("facts")
		o.set("unskip", "unskip", 1, []int{4}, "", "", "")
		o.rec("unskipped is downloading")
		o.set("request a skipped-then-wanted", "request", 1, []int{4}, "", "", "")
		o.close()
	}
	// TestSetRejectsForbiddenTransitions (the unknown target state cannot be written in Rust).
	{
		o := out.fix(t, "SetRejectsForbiddenTransitions")
		o.set("library -> watched", "set", 1, []int{1, 2}, Watched, ActorLibrary, "")
		o.set("approval skip", "set", 1, []int{1, 1, 2}, Skipped, "approval", "rejected in the approval queue")
		o.set("skipping again", "skip", 1, []int{1}, "", "", "")
		o.set("unskip a never-skipped", "unskip", 1, []int{1, 3}, "", "", "")
		o.set("no episodes", "block", 1, nil, "", "", "")
		o.set("unknown series", "skip", 42, []int{1}, "", "", "")
		o.close()
	}
	// The plain-missing re-mark: a wanted row the dispatcher set becomes a request.
	{
		o := out.fix(t, "RequestRemarksPlainMissing")
		o.download("aa", 2, 3, store.DownloadQueued, "")
		o.rec("added")
		o.download("aa", 2, 3, store.DownloadFailed, "boom")
		o.rec("failed")
		o.set("request keeps the link", "request", 1, []int{2}, "", "", "")
		o.set("user set wanted again", "set", 1, []int{2, 3}, Wanted, ActorUser, "x")
		o.set("undo on a wanted row", "unskip", 1, []int{3}, "", "", "")
		o.set("list actor wants", "set", 1, []int{3}, Wanted, ActorList, "")
		o.close()
	}
	// TestFileOfActiveDownload.
	olActiveDownload(t, out)
	// upgrade_test.go.
	{
		o := out.fix(t, "UpgradeReplaced")
		o.file("S/03 720p.mkv", 3, 3, store.FilePresent)
		o.rec("on disk")
		o.download("up", 3, 3, store.DownloadDownloading, "")
		uid := o.upgrade("up", 3, store.UpgradeDownloading)
		o.rec("upgrading")
		o.download("up", 3, 3, store.DownloadCompleted, "")
		o.file("S/03 1080p.mkv", 3, 3, store.FilePresent)
		o.rec("completed, not replaced yet")
		o.rm("S/03 720p.mkv")
		o.rec("old file gone, not finished")
		o.finishUpgrade(uid, store.UpgradeReplaced, "replaced")
		o.rec("replaced")
		o.rec("stable")
		o.close()
	}
	{
		o := out.fix(t, "UpgradeFailed")
		o.file("S/03 720p.mkv", 3, 3, store.FilePresent)
		o.rec("on disk")
		o.download("up", 3, 3, store.DownloadQueued, "")
		uid := o.upgrade("up", 3, store.UpgradeDownloading)
		o.rec("upgrading")
		o.download("up", 3, 3, store.DownloadRemoved, "stalled: no seeds for 6h0m0s")
		o.rec("stalled")
		o.finishUpgrade(uid, store.UpgradeFailed, "download removed")
		o.rec("stable")
		o.close()
	}
	{
		o := out.fix(t, "UpgradeNotDoneUnknown")
		o.file("S/03 720p.mkv", 3, 3, store.FilePresent)
		o.rec("on disk")
		o.download("up", 3, 3, store.DownloadQueued, "")
		if _, err := o.st.InsertUpgrade(o.ctx, store.Upgrade{SeriesID: 1, InfoHash: "up", DownloadID: ptr(o.dlID("up")),
			UpgradeSpec: store.UpgradeSpec{Episode: 3}, State: store.UpgradeDownloading, CreatedAt: o.now}); err != nil {
			t.Fatal(err)
		}
		o.rec("upgrading, untitled")
		o.download("up", 3, 3, store.DownloadFailed, "")
		o.rec("failed, no title or note")
		o.close()
	}
	{
		o := out.fix(t, "UpgradingFileDeleted")
		o.file("S/03 720p.mkv", 3, 3, store.FilePresent)
		o.rec("on disk")
		o.download("up", 3, 3, store.DownloadDownloading, "")
		o.upgrade("up", 3, store.UpgradeDownloading)
		o.rec("upgrading")
		o.rm("S/03 720p.mkv")
		o.rec("deleted")
		o.download("up", 3, 3, store.DownloadCompleted, "")
		o.file("S/03 1080p.mkv", 3, 3, store.FilePresent)
		o.rec("finished brings it back")
		o.close()
	}
	{
		o := out.fix(t, "UpgradingRenamedFile")
		o.file("S/03 720p.mkv", 3, 3, store.FilePresent)
		o.rec("on disk")
		o.download("up", 3, 3, store.DownloadDownloading, "")
		o.upgrade("up", 3, store.UpgradeDownloading)
		o.rec("upgrading")
		o.rm("S/03 720p.mkv")
		o.file("S/Show 03 720p.mkv", 3, 3, store.FilePresent)
		o.rec("renamed while upgrading")
		o.close()
	}
	// Archived series and list progress over several episodes.
	{
		o := out.fix(t, "Archived")
		o.file("S/01.mkv", 1, 2, store.FilePresent)
		o.file("S/03.mkv", 3, 3, store.FilePresent)
		o.rec("scan")
		if err := o.st.SetSeriesArchived(o.ctx, 1, "/archive/S", o.now); err != nil {
			t.Fatal(err)
		}
		o.rm("S/01.mkv")
		o.rm("S/03.mkv")
		o.rec("archived")
		if err := o.st.SetSeriesListState(o.ctx, 1, "COMPLETED", 2); err != nil {
			t.Fatal(err)
		}
		o.rec("watched up to 2")
		o.close()
	}
	{
		o := out.fix(t, "RemovedAndWatchedInOnePass")
		o.file("S/00.mkv", 0, 0, store.FilePresent)
		o.file("S/01.mkv", 1, 1, store.FilePresent)
		o.file("S/02.5.mkv", 2.5, 2.5, store.FilePresent)
		o.release("bb", "[Grp] Show - 04")
		o.download("bb", 4, 4, store.DownloadCompleted, "")
		o.rec("scan")
		if err := o.st.SetSeriesListState(o.ctx, 1, "CURRENT", 5); err != nil {
			t.Fatal(err)
		}
		o.rm("S/00.mkv")
		o.rm("S/01.mkv")
		o.rec("gone and watched")
		o.close()
	}
}

// olActiveDownload replays TestFileOfActiveDownload.
func olActiveDownload(t *testing.T, out *olOut) {
	dispatched := func(o *olFix) {
		o.download("aa", 3, 3, store.DownloadQueued, "")
		o.rec("dispatched")
		o.fileAt("S/03.mkv", 3, o.now)
		o.download("aa", 3, 3, store.DownloadDownloading, "")
	}
	uncounted := func(o *olFix, state store.DownloadState) {
		dispatched(o)
		o.rec("active")
		o.download("aa", 3, 3, state, "gone")
		o.rec("ended")
	}
	for _, c := range []struct {
		name string
		run  func(o *olFix)
	}{
		{"active download, file on disk", func(o *olFix) {
			dispatched(o)
			o.rec("active")
			o.download("aa", 3, 3, store.DownloadStalled, "")
			o.rec("stalled")
		}},
		{"completed", func(o *olFix) {
			dispatched(o)
			o.rec("active")
			o.download("aa", 3, 3, store.DownloadCompleted, "")
			o.rec("completed")
		}},
		{"removed", func(o *olFix) { uncounted(o, store.DownloadRemoved) }},
		{"failed", func(o *olFix) { uncounted(o, store.DownloadFailed) }},
		{"vanished complete", func(o *olFix) {
			dispatched(o)
			o.rec("active")
			o.vanish("aa", 3, 1)
			o.rec("vanished")
		}},
		{"vanished at 40%", func(o *olFix) {
			dispatched(o)
			o.rec("active")
			o.vanish("aa", 3, 0.4)
			o.rec("vanished")
		}},
		{"vanished at 57%", func(o *olFix) {
			dispatched(o)
			o.vanish("aa", 3, 0.57)
			o.rec("vanished")
		}},
		{"on_disk, old download vanished at 0%", func(o *olFix) {
			dispatched(o)
			o.rec("active")
			o.vanish("aa", 3, 1)
			o.rec("counted")
			o.vanish("aa", 3, 0)
			o.rec("migrated")
		}},
		{"same unchanged file", func(o *olFix) {
			uncounted(o, store.DownloadRemoved)
			o.rec("again")
			o.fileAt("S/03.mkv", 3, o.now.Add(-time.Minute))
			o.rec("rescanned")
		}},
		{"new download over the uncounted file", func(o *olFix) {
			uncounted(o, store.DownloadRemoved)
			o.download("bb", 3, 3, store.DownloadQueued, "")
			o.rec("fallback")
			o.rec("active")
		}},
		{"file modified after", func(o *olFix) {
			uncounted(o, store.DownloadRemoved)
			o.fileAt("S/03.mkv", 3, o.now.Add(time.Second))
			o.rec("modified")
		}},
		{"another file", func(o *olFix) {
			uncounted(o, store.DownloadRemoved)
			o.file("S/03 v2.mkv", 3, 3, store.FilePresent)
			o.rec("other file")
		}},
		{"no download, file appears", func(o *olFix) {
			o.fileAt("S/03.mkv", 3, o.now)
			o.rec("appeared")
		}},
		{"on_disk + upgrade download", func(o *olFix) {
			o.file("S/03 720p.mkv", 3, 3, store.FilePresent)
			o.rec("on disk")
			o.download("up", 3, 3, store.DownloadDownloading, "")
			o.upgrade("up", 3, store.UpgradeDownloading)
			o.rec("upgrading")
		}},
	} {
		o := out.fix(t, "FileOfActiveDownload: "+c.name)
		c.run(o)
		o.close()
	}
}

var olStates = []State{Wanted, Downloading, OnDisk, Upgrading, AcquiredRemoved, Watched, Skipped, Blocked, Unavailable}

// olWorldStates favours the states Reconcile acts on.
var olWorldStates = []State{Wanted, Wanted, Downloading, Downloading, Downloading, OnDisk, OnDisk, OnDisk, Upgrading,
	Upgrading, AcquiredRemoved, AcquiredRemoved, Watched, Skipped, Blocked, Unavailable}

var olActors = []string{ActorLibrary, ActorDispatch, ActorList, ActorUndo, ActorUser, "approval"}

func olPick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

// olLedgerRows writes random ledger rows (From "", through the store directly).
func olLedgerRows(o *olFix, r *rand.Rand, series []int64, eps int, p float64, states []State, actors []string,
	dls, files []int64) {
	o.t.Helper()
	var ts []store.EpisodeTransition
	for _, s := range series {
		for ep := range eps {
			if r.Float64() >= p {
				continue
			}
			t := store.EpisodeTransition{SeriesID: s, Episode: ep, To: olPick(r, states), Actor: olPick(r, actors),
				Reason: olPick(r, []string{"", "seeded"}), At: olBase.Add(-time.Duration(r.IntN(10)) * time.Minute)}
			if len(dls) > 0 && r.IntN(2) == 0 {
				t.DownloadID = ptr(olPick(r, dls))
			}
			if len(files) > 0 && r.IntN(2) == 0 {
				t.LocalFileID = ptr(olPick(r, files))
			}
			if r.IntN(2) == 0 {
				t.LocalPath = fmt.Sprintf("S/old %02d.mkv", ep)
			}
			ts = append(ts, t)
		}
	}
	if err := o.st.ApplyEpisodeTransitions(o.ctx, ts); err != nil {
		o.t.Fatal(err)
	}
}

// olSetGrid: Set and its wrappers over random ledgers, plus Load.
func olSetGrid(t *testing.T, out *olOut) {
	r := rand.New(rand.NewPCG(38, 2))
	for i := range 220 {
		o := out.fix(t, fmt.Sprintf("set grid %03d", i))
		if err := o.st.UpsertSeries(o.ctx, store.Series{ID: 2, Monitored: true}); err != nil {
			t.Fatal(err)
		}
		o.file("S/01.mkv", 1, 1, store.FilePresent)
		o.file("S/02.mkv", 2, 2, store.FilePresent)
		o.download("aa", 1, 2, store.DownloadCompleted, "")
		o.download("bb", 3, 3, store.DownloadQueued, "")
		dls := []int64{o.dlID("aa"), o.dlID("bb")}
		files := []int64{o.fileID("S/01.mkv"), o.fileID("S/02.mkv")}
		olLedgerRows(o, r, []int64{1, 2}, 7, 0.6, olStates, olActors, dls, files)
		o.now = olBase.Add(time.Duration(i) * time.Minute)
		var eps []int
		for range r.IntN(5) {
			eps = append(eps, r.IntN(8))
		}
		reason := olPick(r, []string{"", "grid reason"})
		sid := int64(1)
		if r.IntN(5) == 0 {
			sid = 2
		}
		switch fn := olPick(r, []string{"set", "set", "set", "request", "unskip", "skip", "block"}); fn {
		case "set":
			actor := olPick(r, []string{ActorUser, ActorUser, ActorUser, "approval", ActorLibrary, ActorDispatch, ActorList, ActorUndo})
			o.set("call", fn, sid, eps, olPick(r, olStates), actor, reason)
		default:
			o.set("call", fn, sid, eps, "", "", reason)
		}
		if i%5 == 0 {
			o.load("load", olPick(r, [][]int64{nil, {1}, {2}, {2, 1}, {3}, {1, 3}}))
		}
		o.close()
	}
}

// olApplyGrid: ApplyEpisodeTransitions batches, mostly from the current state, some stale.
func olApplyGrid(t *testing.T, out *olOut) {
	r := rand.New(rand.NewPCG(38, 4))
	for i := range 100 {
		o := out.fix(t, fmt.Sprintf("apply grid %03d", i))
		o.file("S/01.mkv", 1, 1, store.FilePresent)
		o.download("aa", 1, 2, store.DownloadCompleted, "")
		dls, files := []int64{o.dlID("aa")}, []int64{o.fileID("S/01.mkv")}
		olLedgerRows(o, r, []int64{1}, 4, 0.6, olStates, olActors, dls, files)
		recs, err := o.st.ListEpisodeStates(o.ctx, 1)
		if err != nil {
			t.Fatal(err)
		}
		cur := map[int]string{}
		for _, rec := range recs {
			cur[rec.Episode] = string(rec.State)
		}
		var ts []olT
		for range 1 + r.IntN(3) {
			ep := r.IntN(5)
			tr := olT{SeriesID: 1, Episode: ep, From: cur[ep], To: string(olPick(r, olStates)),
				Actor: olPick(r, append([]string{""}, olActors...)), Reason: olPick(r, []string{"", "why"}),
				LocalPath: olPick(r, []string{"", "S/x.mkv"}), At: olBase.Unix() + int64(r.IntN(100))}
			switch k := r.IntN(10); {
			case k < 2: // stale
				tr.From = string(olPick(r, olStates))
			case k < 4 && cur[ep] != "": // a relink or a re-mark
				tr.To = cur[ep]
			}
			if r.IntN(2) == 0 {
				tr.DownloadID = ptr(dls[0])
			}
			if r.IntN(2) == 0 {
				tr.LocalFileID = ptr(files[0])
			}
			if r.IntN(25) == 0 {
				tr.DownloadID = ptr(int64(999))
			}
			if tr.From == cur[ep] {
				cur[ep] = tr.To
			}
			ts = append(ts, tr)
		}
		o.apply("batch", ts)
		o.close()
	}
}

// olReconcileGrid: random worlds of series, files, downloads, releases, upgrades and ledger
// rows; each reconciled twice (the second shows it settled).
func olReconcileGrid(t *testing.T, out *olOut) {
	r := rand.New(rand.NewPCG(38, 3))
	epRange := func() (*float64, *float64) {
		if r.IntN(20) == 0 {
			return nil, nil
		}
		from := float64(r.IntN(7))
		if r.IntN(10) == 0 {
			from += 0.5
		}
		to := from
		switch k := r.IntN(10); {
		case k < 2:
			to = from + float64(1+r.IntN(2))
		case k == 2 && from >= 1:
			to = from - 1 // a reversed range holds nothing
		}
		if r.IntN(40) == 0 {
			to = from + 6000
		}
		return &from, &to
	}
	for i := range 150 {
		o := out.fix(t, fmt.Sprintf("reconcile grid %03d", i))
		series := []int64{1}
		if r.IntN(2) == 0 {
			if err := o.st.UpsertSeries(o.ctx, store.Series{ID: 2, Monitored: true}); err != nil {
				t.Fatal(err)
			}
			series = append(series, 2)
		}
		for _, s := range series {
			if err := o.st.SetSeriesListState(o.ctx, s, "CURRENT", r.IntN(7)); err != nil {
				t.Fatal(err)
			}
			if r.IntN(5) == 0 {
				if err := o.st.SetSeriesArchived(o.ctx, s, "/archive/x", olBase); err != nil {
					t.Fatal(err)
				}
			}
		}
		pickSeries := func() *int64 {
			if r.IntN(10) == 0 {
				return nil
			}
			return ptr(olPick(r, series))
		}
		var files []int64
		for k := range r.IntN(6) {
			from, to := epRange()
			path := fmt.Sprintf("S/%d.mkv", k)
			if err := o.st.UpsertLocalFile(o.ctx, store.LocalFile{Path: path, SeriesID: pickSeries(), EpFrom: from, EpTo: to,
				Status: olPick(r, []store.FileStatus{store.FilePresent, store.FilePresent, store.FilePresent, store.FileUnknown, store.FileIgnored}),
				Reason: olPick(r, []string{"", "", "low confidence"}),
				MTime:  olBase.Add(time.Duration(r.IntN(21)-10) * time.Minute)}); err != nil {
				t.Fatal(err)
			}
			files = append(files, o.fileID(path))
		}
		var dls []int64
		var hashes []string
		for k := range r.IntN(5) {
			hash := fmt.Sprintf("h%d", k)
			from, to := epRange()
			var ef, et *int
			if from != nil {
				ef, et = ptr(int(*from)), ptr(int(*to))
			}
			if err := o.st.UpsertDownload(o.ctx, store.Download{InfoHash: hash, SeriesID: pickSeries(), EpFrom: ef, EpTo: et,
				State: olPick(r, []store.DownloadState{store.DownloadQueued, store.DownloadDownloading, store.DownloadStalled,
					store.DownloadCompleted, store.DownloadCompleted, store.DownloadFailed, store.DownloadRemoved}),
				AddedAt: olBase, Error: olPick(r, []string{"", "", store.VanishedError, "boom"}),
				Progress: olPick(r, []float64{0, 0.4, 1})}); err != nil {
				t.Fatal(err)
			}
			if r.IntN(2) == 0 {
				o.release(hash, fmt.Sprintf("[Grp] Show - %d", k))
			}
			dls, hashes = append(dls, o.dlID(hash)), append(hashes, hash)
		}
		if len(hashes) > 0 {
			for range r.IntN(3) {
				k := r.IntN(len(hashes))
				u := store.Upgrade{SeriesID: olPick(r, series), InfoHash: hashes[k], Title: olPick(r, []string{"", "better"}),
					UpgradeSpec: store.UpgradeSpec{Episode: r.IntN(7), OldPath: olPick(r, []string{"", "S/old.mkv"})},
					State: olPick(r, []store.UpgradeState{store.UpgradeDownloading, store.UpgradeDownloading, store.UpgradeReplaced,
						store.UpgradeFailed, store.UpgradeRejected, store.UpgradeCancelled}),
					Note: olPick(r, []string{"", "note"}), CreatedAt: olBase}
				if r.IntN(10) > 0 {
					u.DownloadID = ptr(dls[k])
				}
				if _, err := o.st.InsertUpgrade(o.ctx, u); err != nil {
					t.Fatal(err)
				}
			}
		}
		olLedgerRows(o, r, series, 7, 0.5, olWorldStates, olActors[:5], dls, files)
		o.now = olBase
		o.rec("first")
		o.rec("again")
		o.close()
	}
}
