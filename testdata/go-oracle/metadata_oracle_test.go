// SPDX-License-Identifier: GPL-3.0-or-later

package metadata

// Writes the Go oracle for mimamori-desktop's port of internal/metadata: Media.Check (the
// package's one pure function) and the vocabulary lists, over every media of
// testdata/catalog/anilist.json, the media of metadatatest.Sample and the mutations of
// TestMediaCheck, one mutation per check applied to fixed media, and a generated grid of
// mutation combinations (fixed seed). The catalog entries are mapped onto Media here the
// way anilist.toMedia does (that converter is pinned by anilist_pure.json); each row holds
// the Media in full, so the port feeds it to Check as is. Run:
// ORACLE_OUT=/path/metadata.json go test ./internal/metadata -run TestWriteMetadataOracle -count=1

import (
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/provider"
)

func mTS(t time.Time) string { return t.UTC().Format(time.RFC3339Nano) }

func mErr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

type mSection struct {
	name string
	rows []any
}

func mWrite(t *testing.T, sections []mSection) []byte {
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

// The Media as a row writes it. ids, titles and relations are [] when nil (nil and empty
// behave the same in Check); next_airing.at is null for Go's zero time.
type mExtID struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

type mTitle struct {
	Text string `json:"text"`
	Kind string `json:"kind"`
}

type mAiring struct {
	Episode int     `json:"episode"`
	At      *string `json:"at"`
	AtUnix  *int64  `json:"at_unix"`
}

type mRelation struct {
	Type   string `json:"type"`
	Target mExtID `json:"target"`
}

type mMedia struct {
	ID         mExtID      `json:"id"`
	IDs        []mExtID    `json:"ids"`
	Titles     []mTitle    `json:"titles"`
	Format     string      `json:"format"`
	Status     string      `json:"status"`
	Episodes   int         `json:"episodes"`
	NextAiring *mAiring    `json:"next_airing"`
	Year       int         `json:"year"`
	Relations  []mRelation `json:"relations"`
	Cover      string      `json:"cover"`
}

func mID(e provider.ExternalID) mExtID { return mExtID{string(e.Namespace), e.ID} }

func mOut(m Media) mMedia {
	o := mMedia{ID: mID(m.ID), IDs: []mExtID{}, Titles: []mTitle{}, Relations: []mRelation{},
		Format: string(m.Format), Status: string(m.Status), Episodes: m.Episodes, Year: m.Year, Cover: m.Cover}
	for _, e := range m.IDs {
		o.IDs = append(o.IDs, mID(e))
	}
	for _, t := range m.Titles {
		o.Titles = append(o.Titles, mTitle{t.Text, string(t.Kind)})
	}
	if a := m.NextAiring; a != nil {
		o.NextAiring = &mAiring{Episode: a.Episode}
		if !a.At.IsZero() {
			s, u := mTS(a.At), a.At.Unix()
			o.NextAiring.At, o.NextAiring.AtUnix = &s, &u
		}
	}
	for _, r := range m.Relations {
		o.Relations = append(o.Relations, mRelation{string(r.Type), mID(r.Target)})
	}
	return o
}

// mClone copies the slices so a mutation never reaches the original.
func mClone(m Media) Media {
	m.IDs = append(provider.IDs(nil), m.IDs...)
	m.Titles = append([]Title(nil), m.Titles...)
	m.Relations = append([]Relation(nil), m.Relations...)
	if m.NextAiring != nil {
		a := *m.NextAiring
		m.NextAiring = &a
	}
	return m
}

// mCatalogEntry is one entry of testdata/catalog/anilist.json (AniList's Media shape).
type mCatalogEntry struct {
	ID    int64  `json:"id"`
	IDMal *int64 `json:"idMal"`
	Title struct {
		Romaji, English, Native string
	} `json:"title"`
	Synonyms          []string            `json:"synonyms"`
	Format            string              `json:"format"`
	Status            string              `json:"status"`
	Episodes          *int                `json:"episodes"`
	SeasonYear        *int                `json:"seasonYear"`
	StartDate         struct{ Year *int } `json:"startDate"`
	NextAiringEpisode *struct {
		Episode  int   `json:"episode"`
		AiringAt int64 `json:"airingAt"`
	} `json:"nextAiringEpisode"`
	Relations struct {
		Edges []struct {
			RelationType string `json:"relationType"`
			Node         struct {
				ID int64 `json:"id"`
			} `json:"node"`
		} `json:"edges"`
	} `json:"relations"`
}

func mDeref(p *int) int {
	if p == nil {
		return 0
	}
	return *p
}

func mFromCatalog(e mCatalogEntry) Media {
	id := strconv.FormatInt(e.ID, 10)
	m := Media{
		ID:     provider.ExternalID{Namespace: provider.NSAniList, ID: id},
		IDs:    provider.IDs{{Namespace: provider.NSAniList, ID: id}},
		Format: Format(e.Format), Status: AiringStatus(e.Status),
		Episodes: mDeref(e.Episodes), Year: mDeref(e.SeasonYear),
	}
	if e.IDMal != nil && *e.IDMal > 0 {
		m.IDs = m.IDs.With(provider.NSMAL, strconv.FormatInt(*e.IDMal, 10))
	}
	if m.Year == 0 {
		m.Year = mDeref(e.StartDate.Year)
	}
	add := func(text string, kind TitleKind) {
		if text = strings.TrimSpace(text); text != "" {
			m.Titles = append(m.Titles, Title{Text: text, Kind: kind})
		}
	}
	add(e.Title.Romaji, TitleRomaji)
	add(e.Title.English, TitleEnglish)
	add(e.Title.Native, TitleNative)
	for _, s := range e.Synonyms {
		add(s, TitleSynonym)
	}
	if n := e.NextAiringEpisode; n != nil {
		m.NextAiring = &Airing{Episode: n.Episode, At: time.Unix(n.AiringAt, 0).UTC()}
	}
	for _, r := range e.Relations.Edges {
		if r.Node.ID == 0 {
			continue
		}
		m.Relations = append(m.Relations, Relation{Type: RelationType(r.RelationType),
			Target: provider.ExternalID{Namespace: provider.NSAniList, ID: strconv.FormatInt(r.Node.ID, 10)}})
	}
	return m
}

// mSample is metadatatest.Sample (not importable from here: it imports this package).
func mSample() []Media {
	return []Media{
		{
			ID:  provider.ExternalID{Namespace: provider.NSAniList, ID: "154587"},
			IDs: provider.IDs{{Namespace: provider.NSAniList, ID: "154587"}, {Namespace: provider.NSMAL, ID: "52991"}},
			Titles: []Title{{Text: "Sousou no Frieren", Kind: TitleRomaji},
				{Text: "Frieren: Beyond Journey's End", Kind: TitleEnglish},
				{Text: "葬送のフリーレン", Kind: TitleNative},
				{Text: "Frieren at the Funeral", Kind: TitleSynonym}},
			Format: FormatTV, Status: StatusFinished, Episodes: 28, Year: 2023,
			Relations: []Relation{{Type: RelationSequel,
				Target: provider.ExternalID{Namespace: provider.NSAniList, ID: "182255"}}},
		},
		{
			ID:     provider.ExternalID{Namespace: provider.NSAniList, ID: "182255"},
			IDs:    provider.IDs{{Namespace: provider.NSAniList, ID: "182255"}},
			Titles: []Title{{Text: "Sousou no Frieren 2nd Season", Kind: TitleRomaji}},
			Format: FormatTV, Status: StatusReleasing, Year: 2026,
			NextAiring: &Airing{Episode: 3, At: time.Unix(1_800_000_000, 0)},
			Relations: []Relation{{Type: RelationPrequel,
				Target: provider.ExternalID{Namespace: provider.NSAniList, ID: "154587"}}},
		},
	}
}

type mMutation struct {
	name   string
	mutate func(m *Media)
}

// mMutations trips each check of Media.Check (and passes a few edge values).
var mMutations = []mMutation{
	// The test's own mutations.
	{"no ID", func(m *Media) { m.ID = provider.ExternalID{} }},
	{"ID not in IDs", func(m *Media) { m.IDs = m.IDs[1:] }},
	{"no title", func(m *Media) { m.Titles = nil }},
	{"unknown format", func(m *Media) { m.Format = "SERIES" }},
	{"unknown status", func(m *Media) { m.Status = "AIRING" }},
	{"negative count", func(m *Media) { m.Episodes = -1 }},
	{"half a relation", func(m *Media) { m.Relations = []Relation{{Type: RelationSequel}} }},
	{"next airing at 0", func(m *Media) { m.NextAiring = &Airing{Episode: 1} }},
	// The ID.
	{"ID without namespace", func(m *Media) { m.ID.Namespace = "" }},
	{"ID without id", func(m *Media) { m.ID.ID = "" }},
	{"ID of another value", func(m *Media) { m.ID.ID += "0" }},
	{"ID of another namespace", func(m *Media) { m.ID.Namespace = provider.NSKitsu }},
	// IDs.
	{"IDs nil", func(m *Media) { m.IDs = nil }},
	{"IDs empty", func(m *Media) { m.IDs = provider.IDs{} }},
	{"IDs own value differs", func(m *Media) { m.IDs[0].ID = "x" + m.IDs[0].ID }},
	{"IDs upper-case namespace", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{Namespace: "AniDB", ID: "5"}) }},
	{"IDs namespace starts with a digit", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{Namespace: "1db", ID: "5"}) }},
	{"IDs namespace of 32 characters", func(m *Media) {
		m.IDs = append(m.IDs, provider.ExternalID{Namespace: provider.Namespace("a" + strings.Repeat("b", 31)), ID: "5"})
	}},
	{"IDs namespace of 33 characters", func(m *Media) {
		m.IDs = append(m.IDs, provider.ExternalID{Namespace: provider.Namespace("a" + strings.Repeat("b", 32)), ID: "5"})
	}},
	{"IDs namespace with a dash", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{Namespace: "ani-db", ID: "5"}) }},
	{"IDs namespace with an underscore", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{Namespace: "ani_db9", ID: "5"}) }},
	{"IDs empty namespace", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{ID: "5"}) }},
	{"IDs empty id", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{Namespace: provider.NSAniDB}) }},
	{"IDs empty id first", func(m *Media) { m.IDs = append(provider.IDs{{Namespace: provider.NSTVDB}}, m.IDs...) }},
	{"IDs duplicate own namespace", func(m *Media) { m.IDs = append(m.IDs, m.IDs[0]) }},
	{"IDs duplicate other namespace", func(m *Media) {
		m.IDs = append(m.IDs, provider.ExternalID{Namespace: provider.NSIMDb, ID: "tt1"}, provider.ExternalID{Namespace: provider.NSIMDb, ID: "tt2"})
	}},
	{"IDs own namespace twice, second matches", func(m *Media) {
		m.IDs = append(provider.IDs{{Namespace: m.ID.Namespace, ID: "other"}}, m.IDs...)
	}},
	{"IDs with a quote in the id", func(m *Media) { m.IDs = append(m.IDs, provider.ExternalID{Namespace: "Bad", ID: `a"b`}) }},
	// Titles.
	{"no title, empty list", func(m *Media) { m.Titles = []Title{} }},
	{"blank title", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "   ", Kind: TitleSynonym}) }},
	{"empty romaji", func(m *Media) { m.Titles[0].Text = "" }},
	{"whitespace-only title (tab, newline)", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "\t\n\r\v\f", Kind: TitleEnglish}) }},
	{"NBSP-only title", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "\u00a0 ", Kind: TitleNative}) }},
	{"ideographic-space title", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "\u3000\u2003", Kind: TitleSynonym}) }},
	{"line-separator title", func(m *Media) { m.Titles = append(m.Titles, Title{Text: " \u0085", Kind: TitleSynonym}) }},
	{"zero-width-space title (not space)", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "\u200b", Kind: TitleSynonym}) }},
	{"title with empty kind", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "Extra", Kind: ""}) }},
	{"title kind official", func(m *Media) { m.Titles = append(m.Titles, Title{Text: "Extra", Kind: "official"}) }},
	{"title kind upper case", func(m *Media) { m.Titles[0].Kind = "Romaji" }},
	{"blank title of bad kind", func(m *Media) { m.Titles = append(m.Titles, Title{Text: " ", Kind: "alias"}) }},
	{"bad kind, quotes in text", func(m *Media) { m.Titles = append(m.Titles, Title{Text: `say "hi"\now`, Kind: "x"}) }},
	{"bad kind, non-printable", func(m *Media) {
		m.Titles = append(m.Titles, Title{Text: "a\u200bb\x01\u00e9\u846c", Kind: "k\u00ad\t"})
	}},
	{"title with surrounding spaces", func(m *Media) { m.Titles[0].Text = "  " + m.Titles[0].Text + "  " }},
	// Format and status.
	{"empty format", func(m *Media) { m.Format = "" }},
	{"lower-case format", func(m *Media) { m.Format = "tv" }},
	{"format with a quote", func(m *Media) { m.Format = `T"V` }},
	{"every format MUSIC", func(m *Media) { m.Format = FormatMusic }},
	{"empty status", func(m *Media) { m.Status = "" }},
	{"lower-case status", func(m *Media) { m.Status = "finished" }},
	{"status HIATUS", func(m *Media) { m.Status = StatusHiatus }},
	{"status CANCELLED", func(m *Media) { m.Status = StatusCancelled }},
	// Counts.
	{"zero counts", func(m *Media) { m.Episodes, m.Year = 0, 0 }},
	{"negative year", func(m *Media) { m.Year = -1 }},
	{"negative count and year", func(m *Media) { m.Episodes, m.Year = -5, -2026 }},
	{"huge count", func(m *Media) { m.Episodes = 1 << 40 }},
	// Next airing.
	{"next airing episode 0", func(m *Media) { m.NextAiring = &Airing{Episode: 0, At: time.Unix(1_800_000_000, 0).UTC()} }},
	{"next airing episode -1", func(m *Media) { m.NextAiring = &Airing{Episode: -1, At: time.Unix(1_800_000_000, 0).UTC()} }},
	{"next airing at unix 0", func(m *Media) { m.NextAiring = &Airing{Episode: 2, At: time.Unix(0, 0).UTC()} }},
	{"next airing before 1970", func(m *Media) { m.NextAiring = &Airing{Episode: 2, At: time.Unix(-86400, 0).UTC()} }},
	{"next airing empty", func(m *Media) { m.NextAiring = &Airing{} }},
	{"next airing complete", func(m *Media) { m.NextAiring = &Airing{Episode: 7, At: time.Unix(1_790_000_000, 0).UTC()} }},
	{"no next airing", func(m *Media) { m.NextAiring = nil }},
	// Relations.
	{"relation without type", func(m *Media) {
		m.Relations = append(m.Relations, Relation{Target: provider.ExternalID{Namespace: provider.NSAniList, ID: "1"}})
	}},
	{"relation without target namespace", func(m *Media) {
		m.Relations = append(m.Relations, Relation{Type: RelationPrequel, Target: provider.ExternalID{ID: "1"}})
	}},
	{"relation without target id", func(m *Media) {
		m.Relations = append(m.Relations, Relation{Type: RelationParent, Target: provider.ExternalID{Namespace: provider.NSAniList}})
	}},
	{"empty relation", func(m *Media) { m.Relations = append(m.Relations, Relation{}) }},
	{"two incomplete relations", func(m *Media) {
		m.Relations = append(m.Relations, Relation{Type: "SIDE_STORY"}, Relation{Target: provider.ExternalID{Namespace: "mal", ID: "9"}})
	}},
	{"relation of an unknown type", func(m *Media) {
		m.Relations = append(m.Relations, Relation{Type: "whatever", Target: provider.ExternalID{Namespace: "x", ID: "y"}})
	}},
	// Several at once.
	{"everything wrong", func(m *Media) {
		*m = Media{IDs: provider.IDs{{Namespace: "", ID: ""}}, Titles: []Title{{Text: "", Kind: ""}}, Format: "F", Status: "S",
			Episodes: -1, NextAiring: &Airing{}, Relations: []Relation{{}}}
	}},
	{"zero media", func(m *Media) { *m = Media{} }},
}

func TestWriteMetadataOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	r := rand.New(rand.NewPCG(20261217, 1))

	b, err := os.ReadFile(filepath.Join("..", "..", "testdata", "catalog", "anilist.json"))
	if err != nil {
		t.Fatal(err)
	}
	var entries []mCatalogEntry
	if err := json.Unmarshal(b, &entries); err != nil {
		t.Fatal(err)
	}
	var catalog []Media
	for _, e := range entries {
		catalog = append(catalog, mFromCatalog(e))
	}

	var check []any
	add := func(c string, m Media) {
		check = append(check, map[string]any{"case": c, "media": mOut(m), "error": mErr(m.Check())})
	}
	for i, m := range catalog {
		add(fmt.Sprintf("catalog %s (#%d)", m.ID.ID, i), m)
	}
	sample := mSample()
	for i, m := range sample {
		add(fmt.Sprintf("sample %d", i), m)
	}
	// Each mutation on both samples and on five catalog media picked by the seed.
	for _, mu := range mMutations {
		bases := []struct {
			name string
			m    Media
		}{{"sample 0", sample[0]}, {"sample 1", sample[1]}}
		for range 5 {
			m := catalog[r.IntN(len(catalog))]
			bases = append(bases, struct {
				name string
				m    Media
			}{"catalog " + m.ID.ID, m})
		}
		for _, base := range bases {
			m := mClone(base.m)
			if len(m.IDs) == 0 || len(m.Titles) == 0 {
				continue
			}
			mu.mutate(&m)
			add(base.name+": "+mu.name, m)
		}
	}
	// Grid: two to four mutations on a catalog media.
	for i := range 300 {
		base := catalog[r.IntN(len(catalog))]
		m := mClone(base)
		var names []string
		for range 2 + r.IntN(3) {
			mu := mMutations[r.IntN(len(mMutations)-2)] // not the two that replace the whole media
			if len(m.IDs) == 0 || len(m.Titles) == 0 {
				continue
			}
			mu.mutate(&m)
			names = append(names, mu.name)
		}
		add(fmt.Sprintf("grid %d: catalog %s: %s", i, base.ID.ID, strings.Join(names, ", ")), m)
	}

	consts := []any{map[string]any{"case": "vocabulary", "api_version": APIVersion,
		"formats": Formats, "airing_statuses": AiringStatuses,
		"title_kinds":    []TitleKind{TitleRomaji, TitleEnglish, TitleNative, TitleSynonym},
		"relation_types": []RelationType{RelationSequel, RelationPrequel, RelationParent}}}

	if err := os.WriteFile(out, mWrite(t, []mSection{{"vocabulary", consts}, {"check", check}}), 0o600); err != nil {
		t.Fatal(err)
	}
}
