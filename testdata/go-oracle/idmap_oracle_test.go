// SPDX-License-Identifier: GPL-3.0-or-later

package idmap

// Writes the Go oracle for mimamori-desktop's port of the pure part of internal/idmap (#68,
// step 7): ParseTSV, ParseManami, SourceIDs, DB.Lookup, DB.Len, DB.Updated, DB.WriteTSV,
// Rank, ListSource, MetadataSource, RelationsDB and the embedded snapshot (EmbeddedOffline).
// Every value comes from the package's own functions; the inputs are the cases of
// offline_test.go and mapper_test.go plus a generated grid (fixed seeds).
// Copy into internal/idmap and run:
// ORACLE_OUT=/path/idmap.json RELATIONS=/path/testdata/shared/relations/anime-relations.txt \
//   go test ./internal/idmap -run TestWriteIdmapOracle -count=1

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
	"slices"
	"strconv"
	"strings"
	"testing"

	"github.com/Pnakoryn/mimamori/internal/provider"
	"github.com/Pnakoryn/mimamori/internal/relations"
)

type ioSection struct {
	name string
	rows []any
}

func ioWrite(t *testing.T, sections []ioSection) []byte {
	b := []byte("{")
	for i, s := range sections {
		if i > 0 {
			b = append(b, ",\n"...)
		}
		b = append(b, "\""+s.name+"\": [\n"...)
		for k, r := range s.rows {
			j, err := json.Marshal(r)
			if err != nil {
				t.Fatal(err)
			}
			b = append(b, j...)
			if k < len(s.rows)-1 {
				b = append(b, ',')
			}
			b = append(b, '\n')
		}
		b = append(b, ']')
	}
	return append(b, "}\n"...)
}

func ioErr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

// ioIDs writes IDs as "namespace:id" strings, [] for none.
func ioIDs(ids provider.IDs) []string {
	out := []string{}
	for _, e := range ids {
		out = append(out, e.String())
	}
	return out
}

func ioExt(s string) provider.ExternalID {
	ns, id, _ := strings.Cut(s, ":")
	return provider.ExternalID{Namespace: provider.Namespace(ns), ID: id}
}

// ioLookup is one DB.Lookup: ids is null when ok is false.
type ioLookup struct {
	ID  string   `json:"id"`
	OK  bool     `json:"ok"`
	IDs []string `json:"ids"`
}

func ioLookups(db *DB, probes []string) []ioLookup {
	out := []ioLookup{}
	for _, p := range probes {
		ids, ok := db.Lookup(ioExt(p))
		l := ioLookup{ID: p, OK: ok}
		if ok {
			l.IDs = ioIDs(ids)
		}
		out = append(out, l)
	}
	return out
}

// ioProbes are the IDs a parsed input names (every "ns:id" in its entries, in order, once)
// plus fixed misses.
func ioProbes(db *DB) []string {
	var out []string
	if db != nil {
		for _, ids := range db.entries {
			for _, e := range ids {
				if !slices.Contains(out, e.String()) {
					out = append(out, e.String())
				}
			}
		}
	}
	return append(out, "anilist:999999", "mal:0", "kitsu:", "anidb:1", "tvdb:1", ":1", "anilist:01")
}

// ioDB is a parse result: the DB's Updated, Len, WriteTSV text and lookups, or the error.
type ioDB struct {
	Case  string `json:"case"`
	Input string `json:"input"`
	// InputGen, when set, is the input instead: prefix, repeat n times, suffix.
	InputGen *ioGen `json:"input_gen,omitempty"`
	Error    string `json:"error"`
	// ErrorPrefix is set for a JSON decode error of ParseManami: the port's error starts
	// with it (the rest is encoding/json's text); other errors match exactly.
	ErrorPrefix string     `json:"error_prefix,omitempty"`
	Updated     string     `json:"updated"`
	Len         int        `json:"len"`
	TSV         string     `json:"tsv"`
	Lookups     []ioLookup `json:"lookups"`
}

// ioGen is a long input: prefix + repeat×n + suffix.
type ioGen struct {
	Prefix string `json:"prefix"`
	Repeat string `json:"repeat"`
	N      int    `json:"n"`
	Suffix string `json:"suffix"`
}

func (g ioGen) text() string { return g.Prefix + strings.Repeat(g.Repeat, g.N) + g.Suffix }

func ioParsed(t *testing.T, name, input string, db *DB, err error, extra ...string) ioDB {
	r := ioDB{Case: name, Input: input, Error: ioErr(err), Lookups: []ioLookup{}}
	if err != nil {
		if db != nil {
			t.Fatalf("%s: a DB with an error", name)
		}
		msg := err.Error()
		if rest, ok := strings.CutPrefix(msg, "idmap: offline database line "); ok &&
			!strings.Contains(rest, ": bad ID ") && !strings.Contains(rest, ": want ") {
			i := strings.Index(rest, ": ")
			r.ErrorPrefix = msg[:len(msg)-len(rest)+i+2]
		}
		return r
	}
	r.Updated, r.Len = db.Updated, db.Len()
	var buf bytes.Buffer
	if werr := db.WriteTSV(&buf); werr != nil {
		t.Fatal(werr)
	}
	r.TSV = buf.String()
	r.Lookups = ioLookups(db, append(ioProbes(db), extra...))
	return r
}

const ioManamiHeader = `{"$schema":"x","license":{"name":"Open Data Commons Open Database License (ODbL) v1.0 + Database Contents License (DbCL) v1.0","url":"x"},"repository":"x","lastUpdate":"2026-07-04"}`

func ioManamiLine(sources ...string) string {
	q := make([]string, len(sources))
	for i, s := range sources {
		q[i] = strconv.Quote(s)
	}
	return `{"sources":[` + strings.Join(q, ",") + `],"title":"x","type":"TV","episodes":12}`
}

var ioHosts = []string{"https://anilist.co/anime/", "https://myanimelist.net/anime/", "https://kitsu.app/anime/",
	"https://kitsu.io/anime/", "https://anidb.net/anime/", "https://anime-planet.com/anime/", "http://anilist.co/anime/",
	"https://anilist.co/manga/"}

var ioIDTexts = []string{"1", "2", "3", "7", "10", "21", "154587", "0", "-3", "+5", "007", "x", "", "12/", "1e3", " 4",
	"99999999999999999999"}

func ioRandSources(r *rand.Rand) []string {
	n := r.IntN(6)
	out := []string{}
	for range n {
		out = append(out, ioHosts[r.IntN(len(ioHosts))]+ioIDTexts[r.IntN(len(ioIDTexts))])
	}
	return out
}

var ioTSVCells = []string{"", "", "1", "2", "3", "21", "154587", "52991", "0", "-1", "+4", "007", "x", " 5", "6\r"}

func ioRandTSV(r *rand.Rand) string {
	var lines []string
	if r.IntN(2) == 0 {
		lines = append(lines, []string{"# updated: 2026-07-04", "#updated:2025-01-01", "# updated:", "#  updated:  x y ",
			"# columns: anilist mal kitsu anidb", "#"}[r.IntN(6)])
	}
	for range 1 + r.IntN(6) {
		switch r.IntN(12) {
		case 0:
			lines = append(lines, "")
		case 1:
			lines = append(lines, "# a comment")
		case 2:
			k := []int{1, 3, 5}[r.IntN(3)]
			cells := make([]string, k)
			for i := range cells {
				cells[i] = ioTSVCells[2+r.IntN(5)]
			}
			lines = append(lines, strings.Join(cells, "\t"))
		default:
			cells := make([]string, 4)
			for i := range cells {
				if r.IntN(7) == 0 {
					cells[i] = ioTSVCells[r.IntN(len(ioTSVCells))]
				} else {
					cells[i] = ioTSVCells[2+r.IntN(5)]
				}
			}
			lines = append(lines, strings.Join(cells, "\t"))
		}
	}
	return strings.Join(lines, "\n")
}

func ioRandManami(r *rand.Rand) string {
	var lines []string
	switch r.IntN(20) {
	case 0:
		lines = append(lines, `{"license":{"name":"MIT"},"lastUpdate":"2026-01-01"}`)
	case 1:
		lines = append(lines, `{"lastUpdate":"2026-01-01"}`)
	case 2:
		lines = append(lines, `{"license":{"name":"ODbL"}}`)
	case 3:
		lines = append(lines, "", ioManamiHeader)
	default:
		lines = append(lines, ioManamiHeader)
	}
	for range r.IntN(6) {
		switch r.IntN(24) {
		case 0:
			lines = append(lines, "   ")
		case 1:
			lines = append(lines, `{"sources":null}`)
		case 2:
			lines = append(lines, `{"sources":"x"}`)
		case 3:
			lines = append(lines, `not json`)
		default:
			lines = append(lines, ioManamiLine(ioRandSources(r)...))
		}
	}
	return strings.Join(lines, "\n")
}

func TestWriteIdmapOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var sections []ioSection

	// Rank, ListSource, MetadataSource.
	var ranks []any
	for _, s := range []string{SourceUser, SourceRelations, SourceOffline, "list:anilist", "list:", "list:mal",
		"metadata:anilist", "metadata:", "", "user ", "USER", "lists:x", "meta:x", "anime-relations:x", "offline-db",
		ListSource("kitsu"), MetadataSource("anidb"), "x"} {
		ranks = append(ranks, map[string]any{"case": "rank " + strconv.Quote(s), "source": s, "rank": Rank(s)})
	}
	for _, inst := range []string{"anilist", "", "my list"} {
		ranks = append(ranks, map[string]any{"case": "sources of " + strconv.Quote(inst), "instance": inst,
			"list_source": ListSource(inst), "metadata_source": MetadataSource(inst)})
	}
	sections = append(sections, ioSection{"rank", ranks})

	// SourceIDs: the offline test's entries and a grid.
	var sids []any
	srcCases := [][]string{
		{"https://anidb.net/anime/17617", "https://anilist.co/anime/154587", "https://anime-planet.com/anime/x",
			"https://kitsu.app/anime/46474", "https://myanimelist.net/anime/52991"},
		{"https://anilist.co/anime/1", "https://myanimelist.net/anime/2", "https://myanimelist.net/anime/3"},
		{"https://kitsu.io/anime/7", "https://anilist.co/anime/8"},
		{"https://anilist.co/anime/9"},
		{"https://kitsu.io/anime/7", "https://kitsu.app/anime/7"},
		{"https://anilist.co/anime/5", "https://anilist.co/anime/5"},
		{"https://anilist.co/anime/+5", "https://anilist.co/anime/007", "https://anilist.co/anime/0"},
		{},
		nil,
	}
	r := rand.New(rand.NewPCG(68, 31))
	for range 120 {
		srcCases = append(srcCases, ioRandSources(r))
	}
	for i, src := range srcCases {
		in := src
		if in == nil {
			in = []string{}
		}
		sids = append(sids, map[string]any{"case": fmt.Sprintf("source_ids %03d", i), "sources": in,
			"ids": ioIDs(SourceIDs(src))})
	}
	sections = append(sections, ioSection{"source_ids", sids})

	// ParseManami.
	var manami []any
	addManami := func(name, in string, extra ...string) {
		db, err := ParseManami(strings.NewReader(in))
		manami = append(manami, ioParsed(t, name, in, db, err, extra...))
	}
	addManami("offline_test TestParseManami", strings.Join([]string{
		ioManamiHeader,
		ioManamiLine("https://anidb.net/anime/17617", "https://anilist.co/anime/154587", "https://anime-planet.com/anime/x",
			"https://kitsu.app/anime/46474", "https://myanimelist.net/anime/52991"),
		ioManamiLine("https://anilist.co/anime/1", "https://myanimelist.net/anime/2", "https://myanimelist.net/anime/3"),
		ioManamiLine("https://kitsu.io/anime/7", "https://anilist.co/anime/8"),
		ioManamiLine("https://anilist.co/anime/9"),
		ioManamiLine("https://anilist.co/anime/10", "https://myanimelist.net/anime/11"),
		ioManamiLine("https://anilist.co/anime/10", "https://myanimelist.net/anime/12"),
	}, "\n"), "mal:2", "mal:3", "anilist:9", "anilist:10")
	addManami("no licence header", ioManamiLine("https://anilist.co/anime/1"))
	addManami("empty", "")
	addManami("header only", ioManamiHeader)
	addManami("header and blank lines", "\n"+ioManamiHeader+"\n\n")
	addManamiGen := func(name string, g ioGen) {
		db, err := ParseManami(strings.NewReader(g.text()))
		row := ioParsed(t, name, "", db, err)
		row.InputGen = &g
		manami = append(manami, row)
	}
	addManamiGen("token too long", ioGen{ioManamiHeader + "\n" + `{"sources":["`, "y", 17 << 20, `"]}`})
	addManamiGen("long line under the limit", ioGen{ioManamiHeader + "\n" +
		`{"sources":["https://anilist.co/anime/3","https://myanimelist.net/anime/4","`, "y", 300 << 10, `"]}`})
	for i := range 80 {
		addManami(fmt.Sprintf("manami grid %03d", i), ioRandManami(r))
	}
	sections = append(sections, ioSection{"parse_manami", manami})

	// ParseTSV.
	var tsv []any
	addTSV := func(name, in string) {
		db, err := ParseTSV(strings.NewReader(in))
		tsv = append(tsv, ioParsed(t, name, in, db, err))
	}
	addTSV("short line", "1\t2\n")
	addTSV("bad ID", "x\t\t\t\n")
	addTSV("empty", "")
	addTSV("comments only", "# updated: 2026-07-04\n# columns\n")
	addTSV("one site maps nothing", "5\t\t\t\n6\t7\t\t\n")
	addTSV("ambiguous", "10\t11\t\t\n10\t12\t\t\n")
	addTSV("CRLF", "1\t2\t3\t4\r\n")
	addTSV("updated twice", "# updated: a\n# updated: b\n1\t2\t\t\n")
	addTSV("no trailing newline", "1\t2\t\t")
	{
		g := ioGen{"1\t2\t\t", "9", 70 << 10, "\n"}
		db, err := ParseTSV(strings.NewReader(g.text()))
		row := ioParsed(t, "token too long", "", db, err)
		row.InputGen = &g
		tsv = append(tsv, row)
	}
	for i := range 120 {
		addTSV(fmt.Sprintf("tsv grid %03d", i), ioRandTSV(r))
	}
	sections = append(sections, ioSection{"parse_tsv", tsv})

	// RelationsDB over small tables and over the shared anime-relations file.
	var rdb []any
	addRel := func(name, text string) {
		tab, perr := relations.Parse(strings.NewReader(text))
		db := RelationsDB(tab)
		row := ioParsed(t, name, text, db, nil)
		rdb = append(rdb, map[string]any{"case": name, "input": text, "parse_error": ioErr(perr),
			"updated": row.Updated, "len": row.Len, "tsv": row.TSV, "lookups": row.Lookups})
	}
	addRel("mapper_test TestAnimeRelationsCrossReferences", "::rules\n- 10|20|30:1-12 -> 11|21|31:1-12\n")
	addRel("unknown parts", "::rules\n- 10|?|?:1-12 -> ?|?|31:13-24\n- ?|5|6:1 -> 7|?|?:2\n")
	addRel("shared ref", "::rules\n- 1|2|3:1-12 -> 4|5|6:1-12\n- 1|2|3:13 -> 1|2|3:13!\n- 1|9|3:14 -> 4|5|6:14\n")
	if p := os.Getenv("RELATIONS"); p != "" {
		raw, err := os.ReadFile(p)
		if err != nil {
			t.Fatal(err)
		}
		tab, perr := relations.Parse(bytes.NewReader(raw))
		db := RelationsDB(tab)
		probes := ioProbes(db)
		var buf bytes.Buffer
		if err := db.WriteTSV(&buf); err != nil {
			t.Fatal(err)
		}
		sum := sha256.Sum256(buf.Bytes())
		rdb = append(rdb, map[string]any{"case": "testdata/shared/relations/anime-relations.txt", "input": nil,
			"parse_error": ioErr(perr), "updated": db.Updated, "len": db.Len(), "tsv": buf.String(),
			"tsv_sha256": hex.EncodeToString(sum[:]),
			"lookups":    ioLookups(db, probes)})
	} else {
		t.Fatal("set RELATIONS to testdata/shared/relations/anime-relations.txt")
	}
	sections = append(sections, ioSection{"relations_db", rdb})

	// The embedded snapshot: its digest, Updated, Len, WriteTSV digest and 300 lookups.
	emb, err := EmbeddedOffline()
	if err != nil {
		t.Fatal(err)
	}
	var buf bytes.Buffer
	if err := emb.WriteTSV(&buf); err != nil {
		t.Fatal(err)
	}
	snap := sha256.Sum256(offlineSnapshot)
	out := sha256.Sum256(buf.Bytes())
	var probes []string
	er := rand.New(rand.NewPCG(68, 300))
	nss := []provider.Namespace{provider.NSAniList, provider.NSMAL, provider.NSKitsu, provider.NSAniDB}
	maxID := []int{200000, 62000, 50000, 19500}
	for len(probes) < 300 {
		if len(probes)%2 == 0 { // a hit candidate: an ID of a random entry
			ids := emb.entries[er.IntN(len(emb.entries))]
			p := ids[er.IntN(len(ids))].String()
			if !slices.Contains(probes, p) {
				probes = append(probes, p)
			}
			continue
		}
		k := er.IntN(len(nss))
		p := string(nss[k]) + ":" + strconv.Itoa(1+er.IntN(maxID[k]))
		if !slices.Contains(probes, p) {
			probes = append(probes, p)
		}
	}
	probes = append(probes, "anilist:154587", "mal:52991", "anilist:0", "tvdb:1")
	lk := ioLookups(emb, probes)
	hits := 0
	for _, l := range lk {
		if l.OK {
			hits++
		}
	}
	sections = append(sections, ioSection{"embedded", []any{map[string]any{"case": "EmbeddedOffline",
		"snapshot_sha256": hex.EncodeToString(snap[:]), "updated": emb.Updated, "len": emb.Len(),
		"tsv_sha256": hex.EncodeToString(out[:]), "tsv_is_snapshot": bytes.Equal(buf.Bytes(), offlineSnapshot),
		"hits": hits, "lookups": lk}}})

	if err := os.WriteFile(path, ioWrite(t, sections), 0o644); err != nil {
		t.Fatal(err)
	}
	for _, s := range sections {
		t.Logf("%s: %d rows", s.name, len(s.rows))
	}
	t.Logf("embedded: %d of %d lookups hit", hits, len(lk))
}
