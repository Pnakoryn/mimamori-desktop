// SPDX-License-Identifier: GPL-3.0-or-later

package library

// Generator of mimamori-desktop's testdata/go-oracle/store_library.json (#51): the library
// scanner of mimamori v0.1.0 over file trees, step by step, with what each step returned and
// what it changed in the store. Copy it with storedump_oracle_test.go (package set to
// library) into internal/library/ of a v0.1.0 checkout and run
//
//	ORACLE_OUT=<desktop>/testdata/go-oracle/store_library.json \
//	  go test ./internal/library -run TestWriteStoreLibraryOracle -count=1 -timeout 0
//
// The file is {"masked", "base", "cases"}:
//   - base: every non-empty table of the store after seedStore (the fixture catalog).
//   - A case: {"name", "seed", "tree", "untracked", "options", "steps", "want"}.
//     seed and every want[i].tables are deltas, {table: {"added": [rows], "removed": [rows]}}
//     by whole-row identity (JSON text): the series table has 1,000 rows, so full tables
//     per step would not fit. seed is relative to base, want[i].tables to the state before
//     step i.
//   - tree: the files before the first step, relative to the root: {"path","size","mtime"}
//     (size bytes of "x", mtime Unix seconds), {"path","link_of"} (a hard link) and
//     {"dir","mode"} (a directory whose mode is set after the tree is built).
//   - untracked: series left out of the scanner's engine (newFixture's argument).
//   - options: scanner thresholds that differ from the defaults (min_mass_library, ...).
//   - steps: see olStep. A path "@outside/..." is a scratch folder outside the root.
//
// The root is a temporary directory; every string in results, errors and dumped rows has it
// replaced by "/library". local_files.id is null and every local_file_id is the file's path
// (see olFileIDs): Go's ids follow map order. Where Go picked an episode's file at random,
// the columns read "@tie" (see findTies).

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"io/fs"
	"math/rand/v2"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/layout"
	"github.com/Pnakoryn/mimamori/internal/recognition"
	"github.com/Pnakoryn/mimamori/internal/store"
)

const olRootText = "/library"

// olMasked are the columns Go fills from the wall clock.
var olMasked = []string{"series.updated_at", "kv_cache.expires_at"}

type olEntry struct {
	Path   string `json:"path,omitempty"`
	Size   *int64 `json:"size,omitempty"`
	MTime  *int64 `json:"mtime,omitempty"`
	LinkOf string `json:"link_of,omitempty"`
	Dir    string `json:"dir,omitempty"`
	Mode   *int   `json:"mode,omitempty"`
}

type olDelta struct {
	Added   []sdRow `json:"added"`
	Removed []sdRow `json:"removed"`
}

type olWant struct {
	Result any                `json:"result"`
	Error  *string            `json:"error"`
	Tables map[string]olDelta `json:"tables"`
}

type olCase struct {
	Name      string             `json:"name"`
	Seed      map[string]olDelta `json:"seed"`
	Tree      []olEntry          `json:"tree"`
	Untracked []int64            `json:"untracked"`
	Options   map[string]int     `json:"options"`
	Steps     []map[string]any   `json:"steps"`
	Want      []olWant           `json:"want"`
}

// olSpec is a case before it runs: setup writes rows beyond the base (as Go's tests do),
// check (optional) asserts Go's own expectations on the results.
type olSpec struct {
	name      string
	tree      []olEntry
	untracked []int64
	options   map[string]int
	setup     func(t *testing.T, st *store.Store, dbDir string)
	steps     []map[string]any
	check     func(t *testing.T, results []any)
}

func olFile(p string, size, mtime int64) olEntry { return olEntry{Path: p, Size: &size, MTime: &mtime} }

// olMTime is the modification time of the n-th file of a generated tree.
func olMTime(n int) int64 { return 1_600_000_000 + int64(n)*60 }

// olNow is the clock of step n: far from the wall clock, so rows Go stamps with time.Now()
// (EnsureFolder's folder row) can be told apart and set to the step's clock.
func olNow(n int) int64 { return 1_700_000_000 + int64(n)*3600 }

func olTree(paths ...string) []olEntry {
	out := make([]olEntry, 0, len(paths))
	for i, p := range paths {
		out = append(out, olFile(p, 0, olMTime(i)))
	}
	return out
}

func op(name string, kv ...any) map[string]any {
	m := map[string]any{"op": name}
	for i := 0; i+1 < len(kv); i += 2 {
		m[kv[i].(string)] = kv[i+1]
	}
	return m
}

// olScans returns n incremental scans at clocks from..from+n-1.
func scanOp(full bool, n int) map[string]any { return op("scan", "full", full, "now", olNow(n)) }

// ---- running ----

type olRun struct {
	t       *testing.T
	ctx     context.Context
	root    string
	outside string
	dbDir   string
	st      *store.Store
	sc      *Scanner
	spec    olSpec
	clock   int64
	chmods  []string // directories a step made unreadable, restored at the end
	fileIDs map[int64]string // local_files.id -> path, for olFileIDs
	ties    map[[2]int64]bool // (series, episode) pairs whose file Go picked at random, see findTies
	batch   map[int64]int     // local_files.id -> the step that inserted it (-1: before the steps)
	step    int
}

func (r *olRun) newScanner(untracked []int64) {
	r.sc = newScanner(r.t, r.st, r.root, untracked...)
	r.sc.now = func() time.Time { return time.Unix(r.clock, 0).UTC() }
	if v, ok := r.spec.options["max_removed_percent"]; ok {
		r.sc.maxPct = v
	}
	if v, ok := r.spec.options["min_mass_files"]; ok {
		r.sc.minSeries = v
	}
	if v, ok := r.spec.options["min_mass_library"]; ok {
		r.sc.minLibrary = v
	}
}

func (r *olRun) abs(p string) string {
	if rest, ok := strings.CutPrefix(p, "@outside/"); ok {
		return filepath.Join(r.outside, filepath.FromSlash(rest))
	}
	if p == "" {
		return r.root
	}
	return filepath.Join(r.root, filepath.FromSlash(p))
}

func (r *olRun) write(p string, size, mtime int64) {
	a := r.abs(p)
	if err := os.MkdirAll(filepath.Dir(a), 0o755); err != nil {
		r.t.Fatal(err)
	}
	if err := os.WriteFile(a, []byte(strings.Repeat("x", int(size))), 0o644); err != nil {
		r.t.Fatal(err)
	}
	mt := time.Unix(mtime, 0)
	if err := os.Chtimes(a, mt, mt); err != nil {
		r.t.Fatal(err)
	}
}

func (r *olRun) build(tree []olEntry) {
	var modes []olEntry
	for _, e := range tree {
		switch {
		case e.Dir != "":
			if err := os.MkdirAll(r.abs(e.Dir), 0o755); err != nil {
				r.t.Fatal(err)
			}
			if e.Mode != nil {
				modes = append(modes, e)
			}
		case e.LinkOf != "":
			if err := os.MkdirAll(filepath.Dir(r.abs(e.Path)), 0o755); err != nil {
				r.t.Fatal(err)
			}
			if err := os.Link(r.abs(e.LinkOf), r.abs(e.Path)); err != nil {
				r.t.Fatal(err)
			}
		default:
			r.write(e.Path, *e.Size, *e.MTime)
		}
	}
	for _, e := range modes {
		r.chmods = append(r.chmods, r.abs(e.Dir))
		if err := os.Chmod(r.abs(e.Dir), fs.FileMode(*e.Mode)); err != nil {
			r.t.Fatal(err)
		}
	}
}

// restoreModes makes the directories made unreadable readable again, so the test's cleanup
// can delete them.
func (r *olRun) restoreModes() {
	for _, p := range r.chmods {
		_ = os.Chmod(p, 0o755)
	}
}

func olInt(v any) int64 {
	switch x := v.(type) {
	case int:
		return int64(x)
	case int64:
		return x
	case float64:
		return int64(x)
	}
	panic(fmt.Sprintf("not a number: %v", v))
}

func olFloat(v any) float64 {
	switch x := v.(type) {
	case int:
		return float64(x)
	case int64:
		return float64(x)
	case float64:
		return x
	}
	panic(fmt.Sprintf("not a number: %v", v))
}

func olStr(v any) string {
	if v == nil {
		return ""
	}
	return v.(string)
}

type olProblem struct {
	Kind     string   `json:"kind"`
	SeriesID int64    `json:"series_id"`
	Message  string   `json:"message"`
	Files    []string `json:"files"`
	At       int64    `json:"at"`
}

func olProblems(ps []Problem) []olProblem {
	out := []olProblem{}
	for _, p := range ps {
		files := p.Files
		if files == nil {
			files = []string{}
		}
		out = append(out, olProblem{string(p.Kind), p.SeriesID, p.Message, files, p.At.Unix()})
	}
	return out
}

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

func olTrans(ts []store.EpisodeTransition) []olT {
	out := []olT{}
	for _, t := range ts {
		out = append(out, olT{t.SeriesID, t.Episode, string(t.From), string(t.To), t.Actor, t.Reason,
			t.DownloadID, t.LocalFileID, t.LocalPath, t.At.Unix()})
	}
	return out
}

func olAttention(a Attention) map[string][]string {
	out := map[string][]string{}
	for id, msgs := range a {
		out[strconv.FormatInt(id, 10)] = msgs
	}
	return out
}

func olReport(rep *Report) any {
	if rep == nil {
		return nil
	}
	return map[string]any{
		"rescanned": rep.Rescanned, "removed": rep.Removed, "held": rep.Held,
		"problems": olProblems(rep.Problems), "ledger": olTrans(rep.Ledger),
		"attention": olAttention(rep.Attention),
	}
}

// exec runs one step and returns its result.
func (r *olRun) exec(s map[string]any) (any, error) {
	if v, ok := s["now"]; ok {
		r.clock = olInt(v)
	}
	switch s["op"] {
	case "scan":
		rep, err := r.sc.Scan(r.ctx, s["full"].(bool))
		return olReport(rep), err
	case "scan_series":
		rep, err := r.sc.ScanSeries(r.ctx, olInt(s["series_id"]), s["full"].(bool))
		return olReport(rep), err
	case "remove":
		return nil, os.RemoveAll(r.abs(s["path"].(string)))
	case "rename":
		to := r.abs(s["to"].(string))
		if err := os.MkdirAll(filepath.Dir(to), 0o755); err != nil {
			return nil, err
		}
		return nil, os.Rename(r.abs(s["from"].(string)), to)
	case "write":
		r.write(s["path"].(string), olInt(s["size"]), olInt(s["mtime"]))
		return nil, nil
	case "mkdir":
		return nil, os.MkdirAll(r.abs(s["path"].(string)), 0o755)
	case "link":
		return nil, os.Link(r.abs(s["link_of"].(string)), r.abs(s["path"].(string)))
	case "chmod":
		r.chmods = append(r.chmods, r.abs(s["path"].(string)))
		return nil, os.Chmod(r.abs(s["path"].(string)), fs.FileMode(olInt(s["mode"])))
	case "map_folder":
		return nil, MapFolder(r.ctx, r.st, r.root, olInt(s["series_id"]), s["dir"].(string))
	case "ensure_folder":
		before := time.Now().Unix()
		abs, err := EnsureFolder(r.ctx, r.st, r.root, s["template"].(string), olInt(s["series_id"]))
		after := time.Now().Unix()
		// EnsureFolder stamps the folder row with the wall clock; the port takes `now`.
		db := olOpenDB(r.t, r.dbDir)
		if _, e := db.ExecContext(r.ctx, `UPDATE library_folders SET scanned_at = ? WHERE scanned_at BETWEEN ? AND ?`,
			r.clock, before, after); e != nil {
			r.t.Fatal(e)
		}
		_ = db.Close()
		if err != nil {
			return nil, err
		}
		rel, rerr := filepath.Rel(r.root, abs)
		if rerr != nil {
			r.t.Fatal(rerr)
		}
		return filepath.ToSlash(rel), nil
	case "confirm_removal":
		return nil, ConfirmRemoval(r.ctx, r.st, olInt(s["series_id"]))
	case "set_override":
		o := store.FileOverride{Path: s["path"].(string), Kind: store.FileOverrideKind(s["kind"].(string)),
			CreatedAt: time.Unix(r.clock, 0)}
		if v, ok := s["series_id"]; ok {
			o.SeriesID = olInt(v)
		}
		if v, ok := s["ep_from"]; ok {
			o.EpFrom = olFloat(v)
		}
		if v, ok := s["ep_to"]; ok {
			o.EpTo = olFloat(v)
		}
		return nil, r.st.SetFileOverride(r.ctx, o)
	case "delete_override":
		return nil, r.st.DeleteFileOverride(r.ctx, s["path"].(string))
	case "set_show_mapping":
		m := store.ShowMapping{Title: s["title"].(string), EpOffset: int(olInt(s["ep_offset"])),
			Source: s["source"].(string)}
		if v := s["season"]; v != nil {
			n := int(olInt(v))
			m.Season = &n
		}
		return nil, r.st.SetShowMapping(r.ctx, olInt(s["series_id"]), m)
	case "derive":
		n, err := layout.Derive(r.ctx, r.st)
		return n, err
	case "new_scanner":
		var un []int64
		if v, ok := s["untracked"]; ok {
			for _, x := range v.([]int64) {
				un = append(un, x)
			}
		}
		r.newScanner(un)
		return nil, nil
	case "scan_stale":
		state, stale, err := ScanStale(r.ctx, r.st)
		var at any
		if !state.At.IsZero() {
			at = state.At.Unix()
		}
		return map[string]any{"stale": stale, "at": at, "catalog": state.Catalog}, err
	case "load_problems":
		ps, err := LoadProblems(r.ctx, r.st)
		return olProblems(ps), err
	case "load_attention":
		a, err := LoadAttention(r.ctx, r.st)
		return olAttention(a), err
	case "load_inventory":
		inv, err := LoadInventory(r.ctx, r.st)
		out := map[string]string{}
		for id, eps := range inv {
			out[strconv.FormatInt(id, 10)] = FormatRanges(eps)
		}
		return out, err
	}
	r.t.Fatalf("unknown op %v", s["op"])
	return nil, nil
}

// olOpenDB opens a second connection to the store in dir.
func olOpenDB(t *testing.T, dir string) *sql.DB {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, dbFile))
	if err != nil {
		t.Fatal(err)
	}
	return db
}

// ---- deltas and text ----

func olRowKey(t *testing.T, r sdRow) string { return sdKey(t, r) }

func olDiff(t *testing.T, before, after map[string][]sdRow) map[string]olDelta {
	out := map[string]olDelta{}
	for _, tbl := range sdTables {
		count := map[string]int{}
		rows := map[string]sdRow{}
		for _, r := range before[tbl] {
			k := olRowKey(t, r)
			count[k]--
			rows[k] = r
		}
		for _, r := range after[tbl] {
			k := olRowKey(t, r)
			count[k]++
			rows[k] = r
		}
		var d olDelta
		keys := make([]string, 0, len(count))
		for k := range count {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			for n := count[k]; n > 0; n-- {
				d.Added = append(d.Added, rows[k])
			}
			for n := count[k]; n < 0; n++ {
				d.Removed = append(d.Removed, rows[k])
			}
		}
		if len(d.Added)+len(d.Removed) == 0 {
			continue
		}
		if d.Added == nil {
			d.Added = []sdRow{}
		}
		if d.Removed == nil {
			d.Removed = []sdRow{}
		}
		out[tbl] = d
	}
	return out
}

// olMask nulls the wall-clock columns, so deltas do not record them changing.
func olMask(dump map[string][]sdRow) map[string][]sdRow {
	for _, m := range olMasked {
		tbl, col, _ := strings.Cut(m, ".")
		for _, r := range dump[tbl] {
			if _, ok := r[col]; ok {
				r[col] = nil
			}
		}
	}
	return dump
}

// olText replaces the temporary root in every string of v.
func olText(v any, root string) any {
	switch x := v.(type) {
	case string:
		return strings.ReplaceAll(x, root, olRootText)
	case []any:
		for i := range x {
			x[i] = olText(x[i], root)
		}
		return x
	case map[string]any:
		for k := range x {
			x[k] = olText(x[k], root)
		}
		return x
	}
	return v
}

// olJSON round-trips v through JSON, so the root replacement sees plain values.
func olJSON(t *testing.T, v any) any {
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	var out any
	if err := json.Unmarshal(b, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func olDumpText(dump map[string][]sdRow, root string) map[string][]sdRow {
	for _, rows := range dump {
		for _, r := range rows {
			for k, v := range r {
				if s, ok := v.(string); ok {
					r[k] = strings.ReplaceAll(s, root, olRootText)
				}
			}
		}
	}
	return dump
}

// ---- generator ----

type olGen struct {
	t     *testing.T
	base  map[string][]sdRow
	cases []olCase
}

func (g *olGen) dump(r *olRun) map[string][]sdRow {
	return olDumpText(olFileIDs(olMask(olDump(g.t, r.dbDir)), r.fileIDs, r.ties), r.root)
}

// olTie replaces what Go picked at random (see findTies).
const olTie = "@tie"

// findTies records the episodes whose file Go chose at random. The episode ledger gives an
// episode the covering file with the lowest id; a scan inserts its new files in map order,
// so when the lowest-id file covering an episode was inserted in the same step as another
// file covering it, the winner differs from run to run (also later, after a rescan moves
// files between series). From then on, for these (series, episode) pairs, local_file_id,
// local_path and reason in episode_state, episode_history and a scan's ledger read "@tie".
func (r *olRun) findTies() {
	files, err := r.st.ListLocalFiles(r.ctx)
	if err != nil {
		r.t.Fatal(err)
	}
	low := map[[2]int64]int64{}
	byBatch := map[[2]int64]map[int]int{}
	for _, lf := range files {
		if _, ok := r.batch[lf.ID]; !ok {
			r.batch[lf.ID] = r.step
		}
		if lf.SeriesID == nil {
			continue
		}
		for _, ep := range lf.WholeEpisodes() {
			k := [2]int64{*lf.SeriesID, int64(ep)}
			if byBatch[k] == nil {
				byBatch[k] = map[int]int{}
			}
			byBatch[k][r.batch[lf.ID]]++
			if id, ok := low[k]; !ok || lf.ID < id {
				low[k] = lf.ID
			}
		}
	}
	for k, id := range low {
		if byBatch[k][r.batch[id]] > 1 {
			r.ties[k] = true
		}
	}
}

// olFileIDs replaces local file ids by paths: Go inserts a scan's new files in map order, so
// their AUTOINCREMENT ids differ from run to run. local_files.id becomes null, and every
// local_file_id (episode_state, episode_history, a scan's ledger) the path of that file.
// ids records every id seen in the case, so a reference to a deleted file still resolves.
func olFileIDs(dump map[string][]sdRow, ids map[int64]string, ties map[[2]int64]bool) map[string][]sdRow {
	for _, r := range dump["local_files"] {
		ids[r["id"].(int64)] = r["path"].(string)
		r["id"] = nil
	}
	for _, tbl := range []string{"episode_state", "episode_history"} {
		for _, r := range dump[tbl] {
			if id, ok := r["local_file_id"].(int64); ok {
				r["local_file_id"] = olFileRef(ids, id)
			}
			if ties[[2]int64{olInt(r["series_id"]), olInt(r["episode"])}] {
				olMaskTie(r)
			}
		}
	}
	return dump
}

func olMaskTie(r map[string]any) {
	for _, c := range []string{"local_file_id", "local_path", "reason"} {
		if _, ok := r[c]; ok {
			r[c] = olTie
		}
	}
}

func olFileRef(ids map[int64]string, id int64) string {
	if p, ok := ids[id]; ok {
		return p
	}
	return "@unknown " + strconv.FormatInt(id, 10)
}

// olLedgerIDs does olFileIDs' replacement in a step result's ledger (JSON numbers).
func olLedgerIDs(res any, ids map[int64]string, ties map[[2]int64]bool) any {
	if m, ok := res.(map[string]any); ok {
		if l, ok := m["ledger"].([]any); ok {
			for _, e := range l {
				if t, ok := e.(map[string]any); ok {
					if id, ok := t["local_file_id"].(float64); ok {
						t["local_file_id"] = olFileRef(ids, int64(id))
					}
					if ties[[2]int64{olInt(t["series_id"]), olInt(t["episode"])}] {
						olMaskTie(t)
					}
				}
			}
		}
	}
	return res
}

// olDump is sdDump with each row's sort key computed once (sdDump marshals inside the sort's
// comparator, too slow for the 1,000-row series table on every step).
func olDump(t *testing.T, dir string) map[string][]sdRow {
	t.Helper()
	db := olOpenDB(t, dir)
	defer func() { _ = db.Close() }()
	out := map[string][]sdRow{}
	for _, tbl := range sdTables {
		rows, err := db.Query("SELECT * FROM " + tbl)
		if err != nil {
			t.Fatalf("dump %s: %v", tbl, err)
		}
		cols, err := rows.Columns()
		if err != nil {
			t.Fatal(err)
		}
		type keyed struct {
			key string
			row sdRow
		}
		var list []keyed
		for rows.Next() {
			vals := make([]any, len(cols))
			ptrs := make([]any, len(cols))
			for i := range vals {
				ptrs[i] = &vals[i]
			}
			if err := rows.Scan(ptrs...); err != nil {
				t.Fatal(err)
			}
			r := sdRow{}
			for i, c := range cols {
				switch v := vals[i].(type) {
				case []byte:
					r[c] = string(v)
				case bool:
					if v {
						r[c] = int64(1)
					} else {
						r[c] = int64(0)
					}
				default:
					r[c] = v
				}
			}
			list = append(list, keyed{sdKey(t, r), r})
		}
		if err := rows.Err(); err != nil {
			t.Fatal(err)
		}
		_ = rows.Close()
		if len(list) == 0 {
			continue
		}
		sort.Slice(list, func(i, j int) bool { return list[i].key < list[j].key })
		rs := make([]sdRow, len(list))
		for i, k := range list {
			rs[i] = k.row
		}
		out[tbl] = rs
	}
	return out
}

func (g *olGen) run(spec olSpec) {
	t := g.t
	t.Run(spec.name, func(t *testing.T) {
		ctx := context.Background()
		r := &olRun{t: t, ctx: ctx, root: t.TempDir(), outside: t.TempDir(), spec: spec, clock: olNow(0),
			fileIDs: map[int64]string{}, ties: map[[2]int64]bool{}, batch: map[int64]int{}, step: -1}
		r.root, _ = filepath.EvalSymlinks(r.root)
		r.st, r.dbDir = olStore(t)
		defer r.restoreModes()
		if spec.setup != nil {
			spec.setup(t, r.st, r.dbDir)
		}
		r.build(spec.tree)
		r.newScanner(spec.untracked)
		r.findTies()
		before := g.dump(r)
		c := olCase{Name: spec.name, Seed: olDiff(t, g.base, before), Tree: spec.tree, Untracked: spec.untracked,
			Options: spec.options, Steps: spec.steps}
		if c.Tree == nil {
			c.Tree = []olEntry{}
		}
		if c.Untracked == nil {
			c.Untracked = []int64{}
		}
		if c.Options == nil {
			c.Options = map[string]int{}
		}
		var results []any
		for i, s := range spec.steps {
			r.step = i
			res, err := r.exec(s)
			r.findTies()
			after := g.dump(r)
			w := olWant{Result: olText(olLedgerIDs(olJSON(t, res), r.fileIDs, r.ties), r.root), Tables: olDiff(t, before, after)}
			if err != nil {
				msg := strings.ReplaceAll(err.Error(), r.outside, "@outside")
				msg = olText(msg, r.root).(string)
				w.Error = &msg
			}
			c.Want = append(c.Want, w)
			results = append(results, res)
			before = after
		}
		if spec.check != nil {
			spec.check(t, results)
		}
		g.cases = append(g.cases, c)
	})
}

// olStore opens a store seeded with the fixture catalog in a directory the generator can dump.
func olStore(t *testing.T) (*store.Store, string) {
	t.Helper()
	if seededDB == nil {
		newFixture(t, t.TempDir()) // fills seededDB once
	}
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, dbFile), seededDB, 0o600); err != nil {
		t.Fatal(err)
	}
	st, err := store.Open(context.Background(), dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	return st, dir
}

// ---- cases from Go's tests ----

func layoutTree(t *testing.T, name string) []olEntry {
	src := filepath.Join("testdata", "layouts", name, "library")
	var paths []string
	err := filepath.WalkDir(src, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.IsDir() {
			return nil
		}
		rel, _ := filepath.Rel(src, p)
		paths = append(paths, filepath.ToSlash(rel))
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	sort.Strings(paths)
	return olTree(paths...)
}

func (g *olGen) layoutCases() {
	t := g.t
	dirs, err := os.ReadDir(filepath.Join("testdata", "layouts"))
	if err != nil {
		t.Fatal(err)
	}
	for _, d := range dirs {
		if !d.IsDir() {
			continue
		}
		b, err := os.ReadFile(filepath.Join("testdata", "layouts", d.Name(), "expected.json"))
		if err != nil {
			t.Fatal(err)
		}
		var want expectation
		if err := json.Unmarshal(b, &want); err != nil {
			t.Fatal(err)
		}
		name := d.Name()
		g.run(olSpec{name: "layout/" + name, tree: layoutTree(t, name), untracked: want.Untracked,
			steps: []map[string]any{scanOp(false, 1), op("load_inventory"), scanOp(false, 2), scanOp(true, 3)},
			check: func(t *testing.T, res []any) {
				inv := res[1].(map[string]string)
				for id, eps := range want.Present {
					if inv[id] != eps {
						t.Errorf("layout %s: %s = %q, want %q", name, id, inv[id], eps)
					}
				}
				if len(inv) != len(want.Present) {
					t.Errorf("layout %s: inventory %v, want %v", name, inv, want.Present)
				}
			}})
	}
}

func bocchiFiles(n int) []string {
	var out []string
	for i := 1; i <= n; i++ {
		out = append(out, bocchiFile(i))
	}
	return out
}

func (g *olGen) testCases() {
	flat := layoutTree(g.t, "flat")
	batch := layoutTree(g.t, "batch")
	seasons := layoutTree(g.t, "seasons")

	// library_test.go
	g.run(olSpec{name: "TestIncrementalRescan", tree: flat, steps: []map[string]any{
		scanOp(false, 1), scanOp(false, 2),
		op("write", "path", "Laid-Back Camp/03.mkv", "size", 2, "mtime", olMTime(900)),
		op("write", "path", "Bocchi the Rock!/[SubsPlease] Bocchi the Rock! - 05v2 (1080p).mkv", "size", 0, "mtime", olMTime(901)),
		op("remove", "path", "Laid-Back Camp/12.mkv"),
		scanOp(false, 3), op("load_inventory"), scanOp(true, 4),
	}})
	g.run(olSpec{name: "TestUnknownFilesAreRetried", tree: batch, steps: []map[string]any{
		scanOp(false, 1),
		op("map_folder", "series_id", 101921, "dir", "Kaguya-sama wa Kokurasetai"),
		op("new_scanner"), scanOp(false, 2), op("load_inventory"),
	}})
	g.run(olSpec{name: "TestManualMappingBeatsFileNames", tree: olTree(
		"My Bocchi/[SubsPlease] Sousou no Frieren - 03 (1080p).mkv",
		"Auto Bocchi/Bocchi the Rock!/[SubsPlease] Sousou no Frieren - 03 (1080p).mkv"),
		steps: []map[string]any{
			op("map_folder", "series_id", 130003, "dir", "My Bocchi"),
			op("new_scanner"), scanOp(false, 1),
			op("map_folder", "series_id", 130003, "dir", "../elsewhere"),
		}})
	g.run(olSpec{name: "TestFolderClaims", tree: seasons, steps: []map[string]any{
		scanOp(false, 1), op("map_folder", "series_id", 21507, "dir", "Elsewhere"), op("new_scanner"), scanOp(false, 2),
	}})
	g.run(olSpec{name: "TestScanSequelTitleWithSeason", tree: olTree("Mob Psycho 100 II/Mob Psycho 100 II - S02E05.mkv"),
		steps: []map[string]any{scanOp(false, 1)}})
	g.run(olSpec{name: "TestScanSuggestsUntrackedNextSeason", tree: olTree("Mob Psycho 100 II/Mob Psycho 100 II - S03E01.mkv"),
		untracked: []int64{140439}, steps: []map[string]any{scanOp(false, 1)}})
	g.run(olSpec{name: "TestScanSeries", tree: flat, steps: []map[string]any{
		scanOp(false, 1),
		op("write", "path", "Bocchi the Rock!/[SubsPlease] Bocchi the Rock! - 12v2 (1080p).mkv", "size", 0, "mtime", olMTime(900)),
		op("write", "path", "Laid-Back Camp/13.mkv", "size", 0, "mtime", olMTime(901)),
		op("remove", "path", "Laid-Back Camp/01.mkv"),
		op("scan_series", "series_id", 130003, "full", false, "now", olNow(2)),
		op("load_inventory"),
		op("scan_series", "series_id", 999999999, "full", false, "now", olNow(3)),
	}})
	g.run(olSpec{name: "TestScanNeverCreatesFolders", steps: []map[string]any{
		op("map_folder", "series_id", 130003, "dir", "Bocchi"), scanOp(false, 1),
		op("scan_series", "series_id", 130003, "full", false, "now", olNow(2)),
	}})
	g.run(olSpec{name: "TestEnsureFolder",
		setup: func(t *testing.T, st *store.Store, _ string) {
			// The test adds this row after the first EnsureFolder; no step before it reads it.
			if err := st.UpsertLibraryFolder(context.Background(), store.LibraryFolder{Path: "Mob Psycho 100",
				SeriesID: ptr(int64(1)), Method: store.FolderAuto, ScannedAt: time.Unix(olNow(0), 0)}); err != nil {
				t.Fatal(err)
			}
		},
		steps: []map[string]any{
			op("ensure_folder", "series_id", 130003, "template", "{title_romaji}", "now", olNow(1)),
			op("ensure_folder", "series_id", 130003, "template", "{title_romaji}", "now", olNow(2)),
			op("ensure_folder", "series_id", 21507, "template", "{title_romaji}", "now", olNow(3)),
			op("ensure_folder", "series_id", 16498, "template", "anime {id}", "now", olNow(4)),
			op("write", "path", "anime 16498/01.mkv", "size", 0, "mtime", olMTime(1)),
			op("new_scanner"), scanOp(false, 5),
			op("ensure_folder", "series_id", 999999999, "template", "{title_romaji}", "now", olNow(6)),
		}})
	g.run(olSpec{name: "TestFileOverridesApplyOnNextScan", tree: batch, steps: []map[string]any{
		scanOp(false, 1),
		op("set_override", "path", "Kaguya-sama wa Kokurasetai/[Judas] Kaguya-sama wa Kokurasetai S1 (01-12) [1080p][Batch]/[Judas] Kaguya-sama wa Kokurasetai - S01E01.mkv",
			"kind", "episode", "series_id", 101921, "ep_from", 3, "ep_to", 3, "now", olNow(2)),
		op("set_override", "path", "Kaguya-sama wa Kokurasetai/[Judas] Kaguya-sama wa Kokurasetai S1 (01-12) [1080p][Batch]/[Judas] Kaguya-sama wa Kokurasetai - S01E02.mkv",
			"kind", "extra", "now", olNow(2)),
		op("set_override", "path", "Kaguya-sama wa Kokurasetai/[Judas] Kaguya-sama wa Kokurasetai S1 (01-12) [1080p][Batch]/[Judas] Kaguya-sama wa Kokurasetai - S01E03.mkv",
			"kind", "ignore", "now", olNow(2)),
		op("set_override", "path", "x.mkv", "kind", "episode", "series_id", 4242, "ep_from", 1, "ep_to", 1, "now", olNow(2)),
		op("set_override", "path", "x.mkv", "kind", "episode", "series_id", 101921, "ep_from", 2, "ep_to", 1, "now", olNow(2)),
		op("set_override", "path", "x.mkv", "kind", "bogus", "now", olNow(2)),
		op("new_scanner"), scanOp(false, 3),
		op("delete_override", "path", "Kaguya-sama wa Kokurasetai/[Judas] Kaguya-sama wa Kokurasetai S1 (01-12) [1080p][Batch]/[Judas] Kaguya-sama wa Kokurasetai - S01E01.mkv"),
		op("delete_override", "path", "Kaguya-sama wa Kokurasetai/[Judas] Kaguya-sama wa Kokurasetai S1 (01-12) [1080p][Batch]/[Judas] Kaguya-sama wa Kokurasetai - S01E02.mkv"),
		op("delete_override", "path", "Kaguya-sama wa Kokurasetai/[Judas] Kaguya-sama wa Kokurasetai S1 (01-12) [1080p][Batch]/[Judas] Kaguya-sama wa Kokurasetai - S01E03.mkv"),
		op("new_scanner"), scanOp(false, 4),
	}})
	g.run(olSpec{name: "TestFileOverrideOnPlacedFile", tree: flat, steps: []map[string]any{
		scanOp(false, 1),
		op("set_override", "path", "Laid-Back Camp/03.mkv", "kind", "ignore", "now", olNow(2)),
		op("set_override", "path", "Laid-Back Camp/12.mkv", "kind", "episode", "series_id", 98444, "ep_from", 20, "ep_to", 20, "now", olNow(2)),
		op("new_scanner"), scanOp(false, 3), op("new_scanner"), scanOp(false, 4),
		op("set_override", "path", "Laid-Back Camp/12.mkv", "kind", "episode", "series_id", 98444, "ep_from", 21, "ep_to", 21, "now", olNow(5)),
		op("new_scanner"), scanOp(false, 6),
		op("set_override", "path", "Laid-Back Camp/11.mkv", "kind", "episode", "series_id", 98444, "ep_from", 11.5, "ep_to", 11.5, "now", olNow(7)),
		scanOp(false, 8), op("load_inventory"),
	}})
	g.run(olSpec{name: "TestFileOverrideOfMissingSeriesIsIgnored", tree: flat,
		setup: func(t *testing.T, _ *store.Store, dbDir string) {
			// SetFileOverride refuses a series that does not exist; the row comes from a series
			// deleted after the override was set.
			db := olOpenDB(t, dbDir)
			defer func() { _ = db.Close() }()
			if _, err := db.Exec(`INSERT INTO file_overrides (path, kind, series_id, ep_from, ep_to, created_at)
				VALUES ('Laid-Back Camp/03.mkv', 'episode', 4242, 3, 3, '2023-11-14T22:13:20Z')`); err != nil {
				t.Fatal(err)
			}
		},
		steps: []map[string]any{scanOp(false, 1)}})

	// links_test.go
	linkTree := append(append([]olEntry{}, flat...),
		olFile("Bocchi the Rock!/dl/[SubsPlease] Bocchi the Rock! - 05 (1080p).mkv", 12, olMTime(700)),
		olEntry{Path: "Bocchi the Rock!/Bocchi the Rock! - S01E05 [SubsPlease][1080p].mkv",
			LinkOf: "Bocchi the Rock!/dl/[SubsPlease] Bocchi the Rock! - 05 (1080p).mkv"})
	g.run(olSpec{name: "TestHardlinkedNamesCountOnce", tree: flat, steps: []map[string]any{
		scanOp(false, 1),
		op("write", "path", "Bocchi the Rock!/dl/[SubsPlease] Bocchi the Rock! - 05 (1080p).mkv", "size", 12, "mtime", olMTime(700)),
		op("link", "path", "Bocchi the Rock!/Bocchi the Rock! - S01E05 [SubsPlease][1080p].mkv",
			"link_of", "Bocchi the Rock!/dl/[SubsPlease] Bocchi the Rock! - 05 (1080p).mkv"),
		scanOp(false, 2), op("load_inventory"), scanOp(false, 3),
		op("remove", "path", "Bocchi the Rock!/Bocchi the Rock! - S01E05 [SubsPlease][1080p].mkv"),
		scanOp(false, 4),
	}})
	g.run(olSpec{name: "hardlinks in the tree", tree: linkTree, steps: []map[string]any{
		scanOp(false, 1), scanOp(true, 2), op("load_inventory"),
	}})

	// scanstate_test.go (over the fixture catalog)
	g.run(olSpec{name: "TestScanStaleFollowsCatalog", tree: olTree(bocchiFile(1)), steps: []map[string]any{
		op("scan_stale"), scanOp(false, 1), op("scan_stale"), scanOp(true, 2), op("scan_stale"),
	}})

	// removals_test.go
	b6 := olTree(bocchiFiles(6)...)
	g.run(olSpec{name: "TestDeletedFileIsRemovedByUser", tree: b6, steps: []map[string]any{
		scanOp(false, 1), op("remove", "path", bocchiFile(3)), scanOp(false, 2), op("load_problems"),
	}})
	g.run(olSpec{name: "TestUnmountedRootMarksNothing", tree: b6, steps: []map[string]any{
		scanOp(false, 1), op("rename", "from", "Bocchi the Rock!", "to", "@outside/b"),
		scanOp(false, 2), op("scan_series", "series_id", bocchi, "full", false, "now", olNow(3)),
		op("load_problems"), op("rename", "from", "@outside/b", "to", "Bocchi the Rock!"),
		scanOp(false, 4), op("load_problems"),
	}})
	g.run(olSpec{name: "TestUnreadableRootMarksNothing", tree: b6, steps: []map[string]any{
		scanOp(false, 1), op("remove", "path", ""), scanOp(false, 2),
		op("scan_series", "series_id", bocchi, "full", false, "now", olNow(3)),
	}})
	b8 := olTree(bocchiFiles(8)...)
	g.run(olSpec{name: "TestMassDisappearanceIsHeld/4 of 8", tree: b8, steps: []map[string]any{
		scanOp(false, 1),
		op("remove", "path", bocchiFile(1)), op("remove", "path", bocchiFile(2)),
		op("remove", "path", bocchiFile(3)), op("remove", "path", bocchiFile(4)),
		scanOp(false, 2),
	}})
	restore := []map[string]any{}
	for i := 1; i <= 5; i++ {
		restore = append(restore, op("write", "path", bocchiFile(i), "size", 0, "mtime", olMTime(i-1)))
	}
	steps := []map[string]any{scanOp(false, 1)}
	for i := 1; i <= 5; i++ {
		steps = append(steps, op("remove", "path", bocchiFile(i)))
	}
	steps = append(steps, scanOp(false, 2), op("load_problems"),
		op("scan_series", "series_id", bocchi, "full", false, "now", olNow(3)))
	steps = append(steps, restore...)
	steps = append(steps, scanOp(false, 4), op("load_problems"))
	g.run(olSpec{name: "TestMassDisappearanceIsHeld/5 of 8", tree: b8, steps: steps})
	steps = []map[string]any{scanOp(false, 1)}
	for i := 1; i <= 6; i++ {
		steps = append(steps, op("remove", "path", bocchiFile(i)))
	}
	steps = append(steps, op("mkdir", "path", "Bocchi the Rock!"),
		op("write", "path", "Other/keep.txt", "size", 0, "mtime", olMTime(50)),
		scanOp(false, 2), op("confirm_removal", "series_id", bocchi), scanOp(false, 3), op("load_problems"))
	g.run(olSpec{name: "TestConfirmedMassRemoval", tree: b6, steps: steps})
	var lib []string
	for i := 1; i <= 6; i++ {
		lib = append(lib, bocchiFile(i), fmt.Sprintf("Laid-Back Camp/%02d.mkv", i))
	}
	steps = []map[string]any{scanOp(false, 1), op("remove", "path", bocchiFile(1)), op("remove", "path", bocchiFile(2))}
	for i := 1; i <= 5; i++ {
		steps = append(steps, op("remove", "path", fmt.Sprintf("Laid-Back Camp/%02d.mkv", i)))
	}
	steps = append(steps, scanOp(false, 2), op("load_problems"))
	g.run(olSpec{name: "TestLibraryWideDisappearanceIsHeld", tree: olTree(lib...),
		options: map[string]int{"min_mass_library": 10}, steps: steps})
	g.run(olSpec{name: "TestRenamedFileIsNotRemoved", tree: b6, steps: []map[string]any{
		scanOp(false, 1),
		op("rename", "from", bocchiFile(2), "to", "Bocchi the Rock!/Bocchi the Rock! - S01E02.mkv"),
		op("mkdir", "path", "Bocchi the Rock!/Season 1"),
		op("rename", "from", bocchiFile(4), "to", "Bocchi the Rock!/Season 1/Bocchi 04.mkv"),
		scanOp(false, 2),
	}})
	g.run(olSpec{name: "TestOnlyFileOfSeriesDeleted", tree: olTree(bocchiFile(1)), steps: []map[string]any{
		scanOp(false, 1), op("write", "path", "Laid-Back Camp/01.mkv", "size", 0, "mtime", olMTime(5)), scanOp(false, 2),
		op("remove", "path", bocchiFile(1)), scanOp(false, 3),
	}})
	if os.Getuid() != 0 {
		frieren := "Sousou no Frieren/[SubsPlease] Sousou no Frieren - 01 (1080p).mkv"
		g.run(olSpec{name: "TestUnreadableFolderKeepsRows", tree: olTree(bocchiFile(1), bocchiFile(2)), steps: []map[string]any{
			scanOp(false, 1),
			op("write", "path", frieren, "size", 0, "mtime", olMTime(10)), scanOp(false, 2),
			op("chmod", "path", "Sousou no Frieren", "mode", 0),
			op("write", "path", bocchiFile(3), "size", 0, "mtime", olMTime(11)), scanOp(false, 3),
			op("load_problems"), op("chmod", "path", "Sousou no Frieren", "mode", 0o755), scanOp(false, 4),
			op("load_problems"),
		}})
	}

	// settle_test.go
	kag := func(dir, pattern string, n int) []string {
		var out []string
		for i := 1; i <= n; i++ {
			out = append(out, dir+"/"+fmt.Sprintf(pattern, i))
		}
		return out
	}
	g.run(olSpec{name: "TestTiedFolderSettled/stated season", tree: olTree(kag(kaguyaF, "[Group] Kaguya-sama Love is War S2 - %02d.mkv", 12)...),
		steps: []map[string]any{scanOp(false, 1), op("load_inventory")}})
	g.run(olSpec{name: "TestTiedFolderSettled/the other folder",
		tree:  olTree(append(kag(kaguyaF, "%02d.mkv", 12), kag(kaguyaF+" Season 2", "%02d.mkv", 12)...)...),
		steps: []map[string]any{scanOp(false, 1), op("load_inventory")}})
	for name, pattern := range map[string]string{"bare numbers": "%02d.mkv",
		"franchise name": "[Judas] Kaguya-sama wa Kokurasetai - %02d.mkv"} {
		g.run(olSpec{name: "TestTiedFolderNeedsAttention/" + name, tree: olTree(kag(kaguyaF, pattern, 12)...),
			steps: []map[string]any{scanOp(false, 1), scanOp(false, 2), scanOp(true, 3), op("load_attention"),
				op("map_folder", "series_id", kaguya2, "dir", kaguyaF), scanOp(false, 4), op("load_inventory"),
				op("load_attention")}})
	}

	// specials_test.go
	g.run(olSpec{name: "TestSpecialOfAnotherFranchiseStaysUnknown", tree: olTree(
		"Go-toubun no Hanayome (2019)/Season 01/[G] Go-toubun no Hanayome - 05.mkv",
		"Go-toubun no Hanayome (2019)/Season 01/[Sokudo] Kaijuu 8-gou - S00E99 [1080p AV1].mkv"),
		untracked: []int64{goToubunSpecial}, steps: []map[string]any{scanOp(false, 1)}})
	sp := append(append([]string{}, specialPaths...),
		"Go-toubun no Hanayome (2019)/Season 01/[G] Go-toubun no Hanayome - 05.mkv",
		"Kaijuu 8-gou (2024)/Season 01/[G] Kaijuu 8-gou - 05.mkv")
	g.run(olSpec{name: "TestSpecialsOfTheFolderSeriesAreExtras", tree: olTree(sp...),
		untracked: []int64{goToubunSpecial, 177191, kaijuuSpecial1, kaijuuSpecial2, kaijuuSpecial3, kaijuuMovie},
		steps: []map[string]any{scanOp(false, 1),
			op("new_scanner", "untracked", []int64{goToubunSpecial, 177191, kaijuuSpecial2, kaijuuSpecial3, kaijuuMovie}),
			scanOp(false, 2)}})
	g.run(olSpec{name: "TestSpecialOVAOfAnAddedSeries", tree: olTree(
		"Dorohedoro (2020)/Season 01/[Group] Dorohedoro - 05 [1080p].mkv",
		"Dorohedoro (2020)/Season 00/[Group] Dorohedoro - OVA 01 [1080p].mkv"),
		setup: func(t *testing.T, st *store.Store, _ string) {
			const id = 114745
			eps, year := 12, 2020
			err := st.WithTx(t.Context(), func(tx *store.Tx) error {
				if err := tx.UpsertSeries(t.Context(), store.Series{ID: id, TitleRomaji: "Dorohedoro", Format: "TV", Episodes: &eps,
					SeasonYear: &year, ListStatus: "CURRENT", Monitored: true}); err != nil {
					return err
				}
				return tx.ReplaceTitles(t.Context(), id, store.TitleMain,
					[]store.SeriesTitle{{Title: "Dorohedoro", Normalized: recognition.Normalize("Dorohedoro", recognition.LevelFull)}})
			})
			if err != nil {
				t.Fatal(err)
			}
		},
		steps: []map[string]any{scanOp(false, 1)}})

	// shows_test.go
	showTree := func(n int, extra ...string) []olEntry {
		var ps []string
		for i := 1; i <= n; i++ {
			ps = append(ps, showFile(1, i), showFile(2, i))
		}
		for _, d := range extra {
			ps = append(ps, showDir+"/"+d+"/01.mkv")
		}
		return olTree(ps...)
	}
	showSetup := []map[string]any{
		op("map_folder", "series_id", mob1, "dir", showDir+"/Season 01"),
		op("set_show_mapping", "series_id", mob2, "title", "Mobu Show", "season", 2, "ep_offset", 0, "source", "auto"),
	}
	g.run(olSpec{name: "TestShowFolderSeasons", tree: showTree(3, "Season 03"),
		steps: append(append([]map[string]any{}, showSetup...), scanOp(false, 1), op("load_inventory"))})
	g.run(olSpec{name: "TestShowFolderSeasonIdentifiedByName", tree: olTree(
		"Bocchi the Rock! (2022)/Season 01/Bocchi the Rock! - S01E01 [Group][1080p].mkv",
		"Bocchi the Rock! (2022)/Season 03/Bocchi the Rock! - S03E01 [Group][1080p].mkv"),
		steps: []map[string]any{scanOp(false, 1)}})
	steps = append(append([]map[string]any{}, showSetup...), scanOp(false, 1))
	for i := 1; i <= 6; i++ {
		steps = append(steps, op("remove", "path", showFile(2, i)))
	}
	steps = append(steps, scanOp(false, 2))
	g.run(olSpec{name: "TestShowFolderSeasonMassRemoval", tree: showTree(6), steps: steps})
	g.run(olSpec{name: "TestShowFolderTopFilesAreSeasonOne", tree: olTree(showDir+"/01.mkv", showFile(2, 1)),
		steps: []map[string]any{
			op("set_show_mapping", "series_id", mob1, "title", "Mobu Show", "season", 1, "ep_offset", 0, "source", "manual"),
			scanOp(false, 1)}})
	g.run(olSpec{name: "TestShowMappingKeepsFlatClaims", tree: seasons, steps: []map[string]any{
		op("derive"), scanOp(false, 1)}})
	off := func(n int) map[string]any {
		return op("set_show_mapping", "series_id", mob2, "title", "Mobu Show", "season", 2, "ep_offset", n, "source", "manual")
	}
	g.run(olSpec{name: "TestShowSeasonOffsetSubtracted", tree: olTree(showFile(2, 13)),
		steps: []map[string]any{off(12), scanOp(true, 1), scanOp(true, 2)}})
	g.run(olSpec{name: "TestShowSeasonOffsetKeepsOwnNumbering", tree: olTree(
		showDir+"/Season 02/[SubsPlease] Mob Psycho 100 S2 - 01 (1080p).mkv", showFile(2, 3)),
		steps: []map[string]any{off(12), scanOp(true, 1)}})
	g.run(olSpec{name: "TestShowSeasonOffsetRoundTrip/scans", tree: olTree(showFile(2, 1), showFile(2, 2), showFile(2, 3)),
		steps: []map[string]any{off(12), scanOp(true, 1),
			op("map_folder", "series_id", mob2, "dir", showDir+"/Season 02"), scanOp(true, 2)}})
	g.run(olSpec{name: "TestShowSeasonZeroOffset", tree: olTree(
		"Kobato Show (2009)/Season 00/[Group] Kobato. - 05 [1080p].mkv",
		"Kobato Show (2009)/Season 00/Kobato Show - S00E05 [Group][1080p].mkv"),
		steps: []map[string]any{
			op("set_show_mapping", "series_id", 10098, "title", "Kobato Show", "season", 0, "ep_offset", 2, "source", "manual"),
			scanOp(true, 1), scanOp(true, 2)}})
	g.run(olSpec{name: "TestShowOffsetEditRescans", tree: olTree(showFile(2, 13)),
		steps: []map[string]any{off(12), scanOp(false, 1), off(10), scanOp(false, 2)}})
}

// ---- generated libraries ----

type olRelease struct {
	Name      string `json:"name"`
	AniListID int64  `json:"anilist_id"`
	Extension string `json:"extension"`
}

func olCorpus(t *testing.T) map[int64][]string {
	files, err := filepath.Glob(filepath.Join("..", "..", "testdata", "releases", "*.json"))
	if err != nil {
		t.Fatal(err)
	}
	sort.Strings(files)
	out := map[int64][]string{}
	for _, f := range files {
		b, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		var rs []olRelease
		if err := json.Unmarshal(b, &rs); err != nil {
			t.Fatal(err)
		}
		for _, r := range rs {
			if r.AniListID == 0 || strings.ContainsAny(r.Name, "/\\\x00") {
				continue
			}
			name := r.Name
			ext := strings.ToLower(filepath.Ext(name))
			if ext != ".mkv" && ext != ".mp4" {
				name += ".mkv"
			}
			out[r.AniListID] = append(out[r.AniListID], name)
		}
	}
	return out
}

func pick[T any](r *rand.Rand, xs []T) T { return xs[r.IntN(len(xs))] }

func (g *olGen) gridCases() {
	t := g.t
	corpus := olCorpus(t)
	byID := map[int64]fixtureMedia{}
	for _, m := range fixtureCatalog(t) {
		byID[m.ID] = m
	}
	var ids []int64
	for id := range corpus {
		if _, ok := byID[id]; ok {
			ids = append(ids, id)
		}
	}
	sort.Slice(ids, func(i, k int) bool { return ids[i] < ids[k] })
	rnd := rand.New(rand.NewPCG(51, 6))
	sanitizeName := func(s string) string {
		s = strings.Map(func(c rune) rune {
			if strings.ContainsRune(`/\:*?"<>|`, c) || c < 32 {
				return ' '
			}
			return c
		}, s)
		s = strings.Join(strings.Fields(s), " ")
		s = strings.TrimRight(s, ". ")
		if s == "" {
			s = "x"
		}
		return s
	}
	extrasNames := []string{"NCOP1.mkv", "NCED.mkv", "Menu.mkv", "[Group] Show - NCOP.mkv", "Preview 01.mkv"}
	junk := []string{"random video.mkv", "notes.txt", "cover.jpg", ".hidden.mkv", "Thumbs.db", "x.mkv.!qB", "x.mkv.part"}
	for n := range 220 {
		k := 1 + rnd.IntN(4)
		var tree []string
		var series []int64
		seenTop := map[string]bool{}
		for range k {
			id := pick(rnd, ids)
			m := byID[id]
			series = append(series, id)
			title := m.Title.Romaji
			if m.Title.English != "" && rnd.IntN(3) == 0 {
				title = m.Title.English
			}
			top := sanitizeName(title)
			switch rnd.IntN(6) {
			case 0:
				if m.SeasonYear != nil {
					top = fmt.Sprintf("%s (%d)", top, *m.SeasonYear)
				}
			case 1:
				top = sanitizeName(fmt.Sprintf("[Group] %s (01-12) [1080p] [Batch]", title))
			}
			if seenTop[top] {
				continue
			}
			seenTop[top] = true
			dir := top
			switch rnd.IntN(7) {
			case 0:
				dir = top + "/Season " + strconv.Itoa(1+rnd.IntN(3))
			case 1:
				dir = top + fmt.Sprintf("/S%02d", 1+rnd.IntN(3))
			case 2:
				dir = top + "/" + sanitizeName(fmt.Sprintf("[Grp] %s S2 (01-12) [Batch]", title))
			}
			names := corpus[id]
			for range 1 + rnd.IntN(6) {
				switch rnd.IntN(8) {
				case 0:
					tree = append(tree, fmt.Sprintf("%s/%02d.mkv", dir, 1+rnd.IntN(13)))
				case 1:
					tree = append(tree, fmt.Sprintf("%s/Episode %d.mp4", dir, 1+rnd.IntN(13)))
				default:
					tree = append(tree, dir+"/"+pick(rnd, names))
				}
			}
			if rnd.IntN(5) == 0 {
				tree = append(tree, top+"/Extras/"+pick(rnd, extrasNames))
			}
			if rnd.IntN(5) == 0 {
				tree = append(tree, top+"/"+pick(rnd, extrasNames))
			}
			if rnd.IntN(6) == 0 {
				tree = append(tree, top+"/Specials/SP0"+strconv.Itoa(1+rnd.IntN(3))+".mkv")
			}
			if rnd.IntN(6) == 0 {
				tree = append(tree, top+"/OVA/"+sanitizeName(title)+" - OVA 01.mkv")
			}
			if rnd.IntN(5) == 0 {
				tree = append(tree, top+"/"+pick(rnd, junk))
			}
		}
		if rnd.IntN(4) == 0 {
			tree = append(tree, pick(rnd, junk))
		}
		if rnd.IntN(5) == 0 {
			tree = append(tree, "Unknown Show Nobody Has/Unknown Show Nobody Has - 0"+strconv.Itoa(1+rnd.IntN(9))+".mkv")
		}
		if rnd.IntN(6) == 0 && len(series) > 0 {
			tree = append(tree, fmt.Sprintf("[SubsPlease] %s - %02d (1080p).mkv", sanitizeName(byID[series[0]].Title.Romaji), 1+rnd.IntN(12)))
		}
		sort.Strings(tree)
		tree = slicesCompact(tree)
		entries := make([]olEntry, 0, len(tree))
		var videos []string
		for i, p := range tree {
			entries = append(entries, olFile(p, int64(rnd.IntN(3)), olMTime(i)))
			if strings.HasSuffix(p, ".mkv") || strings.HasSuffix(p, ".mp4") {
				videos = append(videos, p)
			}
		}
		if len(videos) > 0 && rnd.IntN(6) == 0 {
			src := pick(rnd, videos)
			dst := path_dir(src) + "/link - " + path_base(src)
			if path_dir(src) == "." {
				dst = "link - " + src
			}
			entries = append(entries, olEntry{Path: dst, LinkOf: src})
		}
		steps := []map[string]any{scanOp(false, 1)}
		clock := 2
		now := func() int { clock++; return clock }
		hist := rnd.IntN(10)
		switch {
		case len(videos) == 0:
		case hist == 0: // unchanged rescan, then a full one
			steps = append(steps, scanOp(false, now()), scanOp(true, now()))
		case hist == 1: // a modified and a deleted file
			steps = append(steps, op("write", "path", pick(rnd, videos), "size", 7, "mtime", olMTime(800)),
				op("remove", "path", pick(rnd, videos)), scanOp(false, now()))
		case hist == 2: // everything of one top folder vanishes
			top, _, _ := strings.Cut(pick(rnd, videos), "/")
			steps = append(steps, op("remove", "path", top), scanOp(false, now()), op("load_problems"))
			if len(series) > 0 {
				steps = append(steps, op("confirm_removal", "series_id", series[0]), scanOp(false, now()))
			}
		case hist == 3: // the root is emptied
			steps = append(steps, op("remove", "path", ""), op("mkdir", "path", ""), scanOp(false, now()), op("load_problems"))
		case hist == 4 && os.Getuid() != 0: // an unreadable folder
			if top, _, ok := strings.Cut(pick(rnd, videos), "/"); ok {
				steps = append(steps, op("chmod", "path", top, "mode", 0), scanOp(false, now()), op("load_problems"),
					op("chmod", "path", top, "mode", 0o755), scanOp(false, now()))
			}
		case hist == 5 && len(series) > 0: // lock and unlock a folder
			top, _, _ := strings.Cut(pick(rnd, videos), "/")
			id := pick(rnd, series)
			steps = append(steps, op("map_folder", "series_id", id, "dir", top), op("new_scanner"), scanOp(false, now()),
				op("map_folder", "series_id", id, "dir", ""), op("new_scanner"), scanOp(false, now()))
		case hist == 6 && len(series) > 0: // a download folder, maybe taken
			id := pick(rnd, series)
			other := pick(rnd, ids)
			steps = append(steps, op("ensure_folder", "series_id", other, "template", "{title_romaji}", "now", olNow(now())),
				op("ensure_folder", "series_id", id, "template", pick(rnd, []string{"{title_romaji}", "{title} ({year})", "{title_english}"}), "now", olNow(now())),
				op("write", "path", "new file - 01.mkv", "size", 0, "mtime", olMTime(990)),
				op("scan_series", "series_id", id, "full", false, "now", olNow(now())))
		case hist == 7 && len(series) > 0: // overrides
			p := pick(rnd, videos)
			steps = append(steps,
				op("set_override", "path", p, "kind", "episode", "series_id", pick(rnd, series), "ep_from", 1+rnd.IntN(5), "ep_to", 6, "now", olNow(now())),
				op("set_override", "path", pick(rnd, videos), "kind", pick(rnd, []string{"extra", "ignore"}), "now", olNow(now())),
				op("new_scanner"), scanOp(false, now()), op("delete_override", "path", p), op("new_scanner"), scanOp(false, now()))
		case hist == 8 && len(series) > 0: // a series rescan after a new episode
			v := pick(rnd, videos)
			steps = append(steps, op("write", "path", path_dir(v)+"/added - 99.mkv", "size", 1, "mtime", olMTime(991)),
				op("scan_series", "series_id", pick(rnd, series), "full", false, "now", olNow(now())))
		case len(series) > 0: // a show mapping set, then a full rescan (Derive itself is store_layout.json's)
			id := pick(rnd, series)
			var season any = 1 + rnd.IntN(3)
			if rnd.IntN(5) == 0 {
				season = nil
			}
			steps = append(steps, op("set_show_mapping", "series_id", id, "title", sanitizeName(byID[id].Title.Romaji),
				"season", season, "ep_offset", pick(rnd, []int{0, 0, 12}), "source", pick(rnd, []string{"auto", "manual"})),
				scanOp(true, now()))
		}
		steps = append(steps, op("load_inventory"), op("load_attention"), op("scan_stale"))
		g.run(olSpec{name: fmt.Sprintf("grid/%03d", n), tree: entries, steps: steps})
	}
}

func slicesCompact(s []string) []string {
	out := s[:0]
	for i, x := range s {
		if i == 0 || x != s[i-1] {
			out = append(out, x)
		}
	}
	return out
}

func path_dir(p string) string {
	if i := strings.LastIndex(p, "/"); i >= 0 {
		return p[:i]
	}
	return "."
}

func path_base(p string) string {
	if i := strings.LastIndex(p, "/"); i >= 0 {
		return p[i+1:]
	}
	return p
}

// ---- entry ----

func TestWriteStoreLibraryOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	_, dir := olStore(t)
	g := &olGen{t: t, base: olMask(olDump(t, dir))}
	g.layoutCases()
	g.testCases()
	g.gridCases()

	var b strings.Builder
	head, err := json.Marshal(map[string]any{"masked": olMasked, "base": g.base})
	if err != nil {
		t.Fatal(err)
	}
	// {"base":...,"masked":[...]} -> open object, then the cases one per line.
	b.Write(head[:len(head)-1])
	b.WriteString(",\n\"cases\": [\n")
	for i, c := range g.cases {
		cb, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		b.Write(cb)
		if i < len(g.cases)-1 {
			b.WriteString(",")
		}
		b.WriteString("\n")
	}
	b.WriteString("]}\n")
	if err := os.WriteFile(out, []byte(b.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("%d cases", len(g.cases))
}
