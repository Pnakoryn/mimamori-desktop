// SPDX-License-Identifier: GPL-3.0-or-later

package recognition

// Writes the Go oracle for mimamori-desktop's folder-hint port (hint.go, settle.go):
// IdentifyIn for every corpus case placed in its labelled series and in that franchise's
// root, Root for every catalog series, and Settle for every corpus case with its
// franchise as the tied set, with and without season folders. Run:
// ORACLE_OUT=/path/hint.json go test ./internal/recognition -run TestWriteHintOracle

import (
	"encoding/json"
	"os"
	"sort"
	"testing"

	"github.com/Pnakoryn/mimamori/internal/release"
)

type hintIn struct {
	Name   string  `json:"name"`
	Placed int64   `json:"placed"`
	Base   float64 `json:"base"`
	Result hintRow `json:"result"`
}

type hintSettle struct {
	Name          string  `json:"name"`
	Tied          []int64 `json:"tied"`
	SeasonFolders bool    `json:"season_folders"`
	Result        hintRow `json:"result"`
}

// hintRow is an oracleRow without the name and fold, which the enclosing row carries.
type hintRow struct {
	Identified bool        `json:"identified"`
	SeriesID   int64       `json:"series_id"`
	Method     string      `json:"method"`
	Episodes   *[2]float64 `json:"episodes"`
	Confidence float64     `json:"confidence"`
	Redirected bool        `json:"redirected"`
	Ignored    bool        `json:"ignored"`
	Tied       []int64     `json:"tied"`
}

func toHint(m Match) hintRow {
	r := toRow("", 0, m)
	return hintRow{r.Identified, r.SeriesID, r.Method, r.Episodes, r.Confidence, r.Redirected, r.Ignored, r.Tied}
}

type hintOracle struct {
	In     []hintIn         `json:"identify_in"`
	Root   map[string]int64 `json:"root"`
	Settle []hintSettle     `json:"settle"`
}

func TestWriteHintOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	catalog, _ := loadFixtureCatalog(t)
	cases := loadIDCorpus(t)
	e := newCorpusEngine(t, catalog)
	o := hintOracle{Root: map[string]int64{}}
	ids := make([]int64, 0, len(catalog))
	for _, s := range catalog {
		ids = append(ids, s.ID)
	}
	sort.Slice(ids, func(i, k int) bool { return ids[i] < ids[k] })
	for _, id := range ids {
		o.Root[jsonID(id)] = e.Root(id)
	}
	const base = 0.9
	for _, c := range cases {
		want := *c.AniListID
		if e.series[want] == nil {
			continue
		}
		info := release.Parse(c.Name)
		placed := []int64{want}
		if r := e.Root(want); r != want && r != 0 {
			placed = append(placed, r)
		}
		for _, p := range placed {
			o.In = append(o.In, hintIn{Name: c.Name, Placed: p, Base: base, Result: toHint(e.IdentifyIn(info, p, base))})
		}
		tied := e.franchise(want)
		if len(tied) < 2 {
			continue
		}
		for _, sf := range []bool{false, true} {
			fc := FolderContents{Name: info.Title, Files: []release.Info{info}, SeasonFolders: sf}
			o.Settle = append(o.Settle, hintSettle{Name: c.Name, Tied: tied, SeasonFolders: sf, Result: toHint(e.Settle(tied, fc))})
		}
	}
	// One row per line, so diffs stay readable.
	var b []byte
	b = append(b, "{\"identify_in\": [\n"...)
	for i, r := range o.In {
		b = appendRow(b, r, i < len(o.In)-1)
	}
	root, _ := json.Marshal(o.Root)
	b = append(b, "],\n\"root\": "...)
	b = append(b, root...)
	b = append(b, ",\n\"settle\": [\n"...)
	for i, r := range o.Settle {
		b = appendRow(b, r, i < len(o.Settle)-1)
	}
	b = append(b, "]}\n"...)
	if err := os.WriteFile(out, b, 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("%d identify_in, %d root, %d settle", len(o.In), len(o.Root), len(o.Settle))
}

func jsonID(id int64) string { b, _ := json.Marshal(id); return string(b) }

func appendRow(b []byte, r any, comma bool) []byte {
	j, _ := json.Marshal(r)
	b = append(b, j...)
	if comma {
		b = append(b, ',')
	}
	return append(b, '\n')
}
