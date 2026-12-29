// SPDX-License-Identifier: GPL-3.0-or-later

package recognition

// Writes the Go oracle for mimamori-desktop's identify port: what mimamori's IdentifyName
// returns for every corpus case against the fixture catalog, and for the held-out
// franchises of TestCorpusHoldout. Run: ORACLE_OUT=/path/identify.json go test
// ./internal/recognition -run TestWriteIdentifyOracle

import (
	"encoding/json"
	"math"
	"os"
	"testing"
)

type oracleRow struct {
	Name       string     `json:"name"`
	Fold       int        `json:"fold"` // -1: full catalog; 0-4: holdout fold
	Identified bool       `json:"identified"`
	SeriesID   int64      `json:"series_id"`
	Method     string     `json:"method"`
	Episodes   *[2]float64 `json:"episodes"`
	Confidence float64    `json:"confidence"`
	Redirected bool       `json:"redirected"`
	Ignored    bool       `json:"ignored"`
	Tied       []int64    `json:"tied"`
}

func toRow(name string, fold int, m Match) oracleRow {
	r := oracleRow{Name: name, Fold: fold, Identified: m.Identified, SeriesID: m.SeriesID,
		Method: string(m.Method), Confidence: math.Round(m.Confidence*1e9) / 1e9,
		Redirected: m.Redirected, Ignored: m.Ignored, Tied: m.Tied}
	if m.Episodes != nil {
		r.Episodes = &[2]float64{m.Episodes.First, m.Episodes.Last}
	}
	if r.Tied == nil {
		r.Tied = []int64{}
	}
	return r
}

func TestWriteIdentifyOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	catalog, corpus := loadFixtureCatalog(t)
	cases := loadIDCorpus(t)
	var rows []oracleRow
	e := newCorpusEngine(t, catalog)
	for _, c := range cases {
		rows = append(rows, toRow(c.Name, -1, e.IdentifyName(c.Name)))
	}
	// The folds of TestCorpusHoldout, computed the same way.
	byID := map[int64]bool{}
	for _, s := range catalog {
		byID[s.ID] = true
	}
	franchise := map[int64]int64{}
	var find func(int64) int64
	find = func(id int64) int64 {
		if p, ok := franchise[id]; ok && p != id {
			r := find(p)
			franchise[id] = r
			return r
		}
		franchise[id] = id
		return id
	}
	for _, s := range catalog {
		for _, r := range append(append([]int64(nil), s.Sequels...), s.Prequels...) {
			if byID[r] {
				a, b := find(s.ID), find(r)
				if a != b {
					franchise[max(a, b)] = min(a, b)
				}
			}
		}
	}
	for fold := range 5 {
		var kept []Series
		dropped := map[int64]bool{}
		for _, s := range catalog {
			if corpus[s.ID] && find(s.ID)%5 == int64(fold) {
				dropped[s.ID] = true
				continue
			}
			kept = append(kept, s)
		}
		e := newCorpusEngine(t, kept)
		for _, c := range cases {
			if dropped[*c.AniListID] {
				rows = append(rows, toRow(c.Name, fold, e.IdentifyName(c.Name)))
			}
		}
	}
	b, err := json.MarshalIndent(rows, "", " ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(out, append(b, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("%d rows", len(rows))
}
