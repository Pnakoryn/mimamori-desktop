// SPDX-License-Identifier: GPL-3.0-or-later

package PKG

// Shared by the store oracles of mimamori-desktop (#38): copy this file into the package
// next to its store_<pkg>_oracle_test.go and set the package name. It dumps the rows of the
// tables schema v1 keeps, so a Rust test can load a seed and compare what a call wrote.

import (
	"context"
	"database/sql"
	"encoding/json"
	"path/filepath"
	"slices"
	"sort"
	"testing"

	_ "modernc.org/sqlite"
)

// sdTables are the tables of mimamori-desktop's schema v1 that mimamori has too, in no
// particular order (library_roots is the desktop's own).
var sdTables = []string{
	"anilist_media", "approvals", "blocked_releases", "decisions", "downloads", "episode_history",
	"episode_keep", "episode_replacements", "episode_state", "external_ids", "file_overrides",
	"group_priority", "ignore_patterns", "kv_cache", "library_folders", "local_files", "pins",
	"releases", "rules", "runs", "series", "series_gates", "series_group_lock",
	"series_queries", "series_relations", "series_titles", "settings", "upgrades",
}

// sdRow is one row: column name to value (int64, float64, string or nil).
type sdRow map[string]any

// sdDump reads the given tables (every schema-v1 table when none is given) of the store
// in dir through a second connection. Empty tables are left out. Rows are sorted by their
// JSON text, the order the Rust side sorts in too.
func sdDump(t *testing.T, dir string, tables ...string) map[string][]sdRow {
	t.Helper()
	if len(tables) == 0 {
		tables = sdTables
	}
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	ctx := context.Background()
	out := map[string][]sdRow{}
	for _, tbl := range tables {
		rows, err := db.QueryContext(ctx, "SELECT * FROM "+tbl)
		if err != nil {
			t.Fatalf("dump %s: %v", tbl, err)
		}
		cols, err := rows.Columns()
		if err != nil {
			t.Fatal(err)
		}
		var list []sdRow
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
			list = append(list, r)
		}
		if err := rows.Err(); err != nil {
			t.Fatal(err)
		}
		_ = rows.Close()
		if len(list) == 0 {
			continue
		}
		sort.Slice(list, func(i, j int) bool { return sdKey(t, list[i]) < sdKey(t, list[j]) })
		out[tbl] = list
	}
	return out
}

// sdSeqKey is the seed key that holds sqlite_sequence's rows ({name, seq}).
const sdSeqKey = "sqlite_sequence"

// sdAddSeq adds to seed the AUTOINCREMENT counters of the store in dir (sqlite_sequence's
// rows of the sdTables tables, sorted by name) under sdSeqKey, when there are any. Rows hold
// only a table's rows: an upsert or a deleted row can leave the counter above the largest id,
// and the next insert takes the counter's next value, so a seed that restores only the rows
// would give a new row a smaller id than Go (#120).
func sdAddSeq(t *testing.T, dir string, seed map[string][]sdRow) {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	rows, err := db.QueryContext(context.Background(), `SELECT name, seq FROM sqlite_sequence ORDER BY name`)
	if err != nil {
		t.Fatalf("dump sqlite_sequence: %v", err)
	}
	defer func() { _ = rows.Close() }()
	var list []sdRow
	for rows.Next() {
		var name string
		var seq int64
		if err := rows.Scan(&name, &seq); err != nil {
			t.Fatal(err)
		}
		if slices.Contains(sdTables, name) {
			list = append(list, sdRow{"name": name, "seq": seq})
		}
	}
	if err := rows.Err(); err != nil {
		t.Fatal(err)
	}
	if len(list) > 0 {
		seed[sdSeqKey] = list
	}
}

func sdKey(t *testing.T, r sdRow) string {
	b, err := json.Marshal(r)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

// sdChanged returns the tables of after whose rows differ from before (a table emptied by
// the call is returned with no rows), so a case records only what the call wrote.
func sdChanged(t *testing.T, before, after map[string][]sdRow) map[string][]sdRow {
	t.Helper()
	out := map[string][]sdRow{}
	for _, tbl := range sdTables {
		b, _ := json.Marshal(before[tbl])
		a, _ := json.Marshal(after[tbl])
		if string(a) != string(b) {
			rows := after[tbl]
			if rows == nil {
				rows = []sdRow{}
			}
			out[tbl] = rows
		}
	}
	return out
}
