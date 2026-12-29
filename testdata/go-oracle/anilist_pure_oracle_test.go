// SPDX-License-Identifier: GPL-3.0-or-later

package anilist

// Writes the Go oracle for mimamori-desktop's port of the pure parts of internal/anilist:
// CheckScore, TokenExpiry, mediaID and the converter toMedia (AniList's GraphQL Media to
// metadata.Media, then Media.Check), over every case of the package's own tests, every media
// of testdata/catalog/anilist.json, and a deterministic generated grid. Every value comes from
// the package's own functions. Nothing here talks HTTP (anilist_http_oracle_test.go does). Run:
// ORACLE_OUT=/path/anilist_pure.json go test ./internal/anilist -run TestWriteAnilistPureOracle -count=1

import (
	"encoding/base64"
	"encoding/json"
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/metadata"
	"github.com/Pnakoryn/mimamori/internal/provider"
)

func pErr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

type pSection struct {
	name string
	rows []any
}

func pWrite(t *testing.T, sections []pSection) []byte {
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

// pTime is a UTC time as a row writes it; null for Go's zero time.
type pTime struct {
	UTC  string `json:"utc"`
	Unix int64  `json:"unix"`
}

func pT(t time.Time) *pTime {
	if t.IsZero() {
		return nil
	}
	return &pTime{UTC: t.UTC().Format(time.RFC3339Nano), Unix: t.Unix()}
}

// The metadata.Media as a row writes it (the same shape as metadata.json).
type pExtID struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

type pTitle struct {
	Text string `json:"text"`
	Kind string `json:"kind"`
}

type pAiring struct {
	Episode int     `json:"episode"`
	At      *string `json:"at"`
	AtUnix  *int64  `json:"at_unix"`
}

type pRelation struct {
	Type   string `json:"type"`
	Target pExtID `json:"target"`
}

type pMedia struct {
	ID         pExtID      `json:"id"`
	IDs        []pExtID    `json:"ids"`
	Titles     []pTitle    `json:"titles"`
	Format     string      `json:"format"`
	Status     string      `json:"status"`
	Episodes   int         `json:"episodes"`
	NextAiring *pAiring    `json:"next_airing"`
	Year       int         `json:"year"`
	Relations  []pRelation `json:"relations"`
	Cover      string      `json:"cover"`
}

func pID(e provider.ExternalID) pExtID { return pExtID{string(e.Namespace), e.ID} }

func pIDs(ids provider.IDs) []pExtID {
	out := []pExtID{}
	for _, e := range ids {
		out = append(out, pID(e))
	}
	return out
}

func pOut(m metadata.Media) pMedia {
	o := pMedia{ID: pID(m.ID), IDs: pIDs(m.IDs), Titles: []pTitle{}, Relations: []pRelation{},
		Format: string(m.Format), Status: string(m.Status), Episodes: m.Episodes, Year: m.Year, Cover: m.Cover}
	for _, t := range m.Titles {
		o.Titles = append(o.Titles, pTitle{t.Text, string(t.Kind)})
	}
	if a := m.NextAiring; a != nil {
		o.NextAiring = &pAiring{Episode: a.Episode}
		if !a.At.IsZero() {
			s, u := a.At.UTC().Format(time.RFC3339Nano), a.At.Unix()
			o.NextAiring.At, o.NextAiring.AtUnix = &s, &u
		}
	}
	for _, r := range m.Relations {
		o.Relations = append(o.Relations, pRelation{string(r.Type), pID(r.Target)})
	}
	return o
}

func pJWT(header, claims string) string {
	enc := base64.RawURLEncoding.EncodeToString
	return enc([]byte(header)) + "." + enc([]byte(claims)) + ".sig"
}

func TestWriteAnilistPureOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	r := rand.New(rand.NewPCG(20261217, 5))

	// --- check_score: CheckScore. score is null when not finite; bits is its IEEE 754 bits.
	var score []any
	addScore := func(c, format string, s float64) {
		var num any
		if !math.IsNaN(s) && !math.IsInf(s, 0) {
			num = s
		}
		score = append(score, map[string]any{"case": c, "format": format, "score": num, "bits": math.Float64bits(s), "error": pErr(CheckScore(format, s))})
	}
	for _, tc := range []struct {
		format string
		score  float64
	}{
		{"POINT_100", 0}, {"POINT_100", 85}, {"POINT_100", 100},
		{"POINT_100", 101}, {"POINT_100", 85.5}, {"POINT_100", -1},
		{"POINT_10_DECIMAL", 7.5}, {"POINT_10_DECIMAL", 10},
		{"POINT_10_DECIMAL", 7.55}, {"POINT_10_DECIMAL", 10.1},
		{"POINT_10", 8}, {"POINT_10", 8.5}, {"POINT_10", 11},
		{"POINT_5", 5}, {"POINT_5", 6}, {"POINT_5", 2.5},
		{"POINT_3", 3}, {"POINT_3", 4},
		{"", 5}, {"STARS", 5},
	} {
		addScore(fmt.Sprintf("test %s %v", tc.format, tc.score), tc.format, tc.score)
	}
	formats := []string{"POINT_100", "POINT_10_DECIMAL", "POINT_10", "POINT_5", "POINT_3", "", "point_100", "POINT_10_DECIMAL ", "STARS"}
	edges := []float64{0, math.Copysign(0, -1), 1, 2, 3, 3.0000000001, 2.9999999999, 4, 5, 5.000000000001, 9.95, 10, 10.05, 10.0000000001,
		99.99, 100, 100.0000000001, 100.00000000001, 101, -0.1, -1e-12, 0.1, 0.2, 0.30000000000000004, 0.15, 0.05, 1.23, 7.25,
		1e-5, 0.0001, 1e6, 123456789, 1e21, 1e300, -1e300, 5e-324, math.MaxFloat64, math.SmallestNonzeroFloat64,
		math.NaN(), math.Inf(1), math.Inf(-1), 1.0 / 3, 2.0 / 3, 6.999999999, 7.0000000005, 7.000000002}
	for _, f := range formats {
		for _, s := range edges {
			addScore(fmt.Sprintf("edge %q %v", f, s), f, s)
		}
	}
	for i := range 200 {
		f := formats[r.IntN(5)]
		var s float64
		switch r.IntN(4) {
		case 0:
			s = float64(r.IntN(1100)-50) / 10
		case 1:
			s = float64(r.IntN(11000)-500) / 100
		case 2:
			s = float64(r.IntN(120) - 10)
		default:
			s = r.Float64() * 110
		}
		addScore(fmt.Sprintf("grid %d", i), f, s)
	}

	// --- token_expiry: TokenExpiry.
	var expiry []any
	addExpiry := func(c, tok string) {
		at, ok := TokenExpiry(tok)
		expiry = append(expiry, map[string]any{"case": c, "token": tok, "ok": ok, "expiry": pT(at)})
	}
	want := time.Date(2027, 3, 1, 12, 0, 0, 0, time.UTC)
	addExpiry("test valid, padded with spaces", " "+pJWT(`{"alg":"RS256"}`, fmt.Sprintf(`{"exp":%d,"sub":"1"}`, want.Unix()))+"\n")
	for _, bad := range []string{"", "abc", "a.b.c", pJWT(`{"alg":"RS256"}`, `{}`), pJWT(`{"alg":"RS256"}`, `{"exp":0}`), pJWT(`{"alg":"RS256"}`, `not json`)} {
		addExpiry(fmt.Sprintf("test bad %q", bad), bad)
	}
	h := `{"alg":"RS256","typ":"JWT"}`
	for _, claims := range []string{
		`{"exp":1790000000}`, `{"exp":1790000000.9}`, `{"exp":1.79e9}`, `{"exp":0.5}`, `{"exp":1}`, `{"exp":-1}`, `{"exp":-1790000000}`,
		`{"exp":"1790000000"}`, `{"exp":null}`, `{"exp":true}`, `{"exp":[1]}`, `{"EXP":1790000000}`, `{"Exp":1790000000}`,
		`{"exp":1,"exp":1790000000}`, `{"exp":1790000000,"exp":0}`, `{"sub":"1"}`, `null`, `[]`, `"x"`, `1790000000`, `{}`,
		`{"exp":1790000000} `, `{"exp":1790000000}x`, ` {"exp":1790000000}`, `{"exp":99999999999}`, `{"exp":253402300799}`,
		`{"exp":1e10}`, `{"exp":4102444800}`, `{"exp":1790000000,"iat":1}`, `{"nested":{"exp":1}}`, `{"exp":1790000000E0}`,
	} {
		addExpiry("claims "+claims, pJWT(h, claims))
	}
	payload := base64.RawURLEncoding.EncodeToString([]byte(`{"exp":1790000000}`))
	std := base64.StdEncoding.EncodeToString([]byte(`{"exp":1790000000,"s":"??>>"}`))
	stdURL := base64.RawURLEncoding.EncodeToString([]byte(`{"exp":1790000000,"s":"??>>"}`))
	// 19 bytes: 26 characters with 4 unused bits in the last one; set the lowest of them.
	const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
	p19 := base64.RawURLEncoding.EncodeToString([]byte(`{"exp":1790000000} `))
	dirty := p19[:len(p19)-1] + string(alphabet[strings.IndexByte(alphabet, p19[len(p19)-1])|1])
	for _, c := range []struct{ name, tok string }{
		{"payload padded", "h." + base64.URLEncoding.EncodeToString([]byte(`{"exp":1790000000}`)) + ".s"},
		{"payload with extra padding", "h." + payload + "===.s"},
		{"standard base64 with + and /", "h." + std + ".s"},
		{"url-safe base64 with - and _", "h." + stdURL + ".s"},
		{"empty header and signature", "." + payload + "."},
		{"two parts", "h." + payload},
		{"four parts", "h." + payload + ".s.x"},
		{"newline inside the payload", "h." + payload[:6] + "\n" + payload[6:] + ".s"},
		{"carriage return inside the payload", "h." + payload[:6] + "\r\n" + payload[6:] + ".s"},
		{"space inside the payload", "h." + payload[:6] + " " + payload[6:] + ".s"},
		{"tab around the token", "\t" + "h." + payload + ".s\t"},
		{"clean trailing bits", "h." + p19 + ".s"},
		{"non-zero trailing bits", "h." + dirty + ".s"},
		{"last character changed", "h." + payload[:len(payload)-1] + "R" + ".s"},
		{"payload of one character too many", "h." + payload + "A.s"},
		{"payload with a dot only", "h...s"},
		{"empty", "  "},
		{"bearer prefix", "Bearer h." + payload + ".s"},
	} {
		addExpiry(c.name, c.tok)
	}
	for i := range 40 {
		exp := r.Int64N(4102444800)
		addExpiry(fmt.Sprintf("grid %d", i), pJWT(h, fmt.Sprintf(`{"sub":"%d","exp":%d}`, r.IntN(1e6), exp)))
	}

	// --- media_id: mediaID (the AniList ID of an external ID, for writes).
	var mediaIDs []any
	for _, id := range []provider.ExternalID{
		{Namespace: "anilist", ID: "1"}, {Namespace: "anilist", ID: "154587"}, {Namespace: "anilist", ID: "0"},
		{Namespace: "anilist", ID: "-1"}, {Namespace: "anilist", ID: "+1"}, {Namespace: "anilist", ID: "01"},
		{Namespace: "anilist", ID: " 1"}, {Namespace: "anilist", ID: "1 "}, {Namespace: "anilist", ID: ""},
		{Namespace: "anilist", ID: "abc"}, {Namespace: "anilist", ID: "9223372036854775807"},
		{Namespace: "anilist", ID: "9223372036854775808"}, {Namespace: "anilist", ID: "-9223372036854775809"},
		{Namespace: "anilist", ID: "1_000"}, {Namespace: "anilist", ID: "0x10"}, {Namespace: "anilist", ID: "-0"},
		{Namespace: "mal", ID: "1"}, {Namespace: "mal", ID: "x"}, {Namespace: "", ID: ""}, {Namespace: "AniList", ID: "1"},
	} {
		n, err := mediaID(id)
		mediaIDs = append(mediaIDs, map[string]any{"case": id.String(), "id": pID(id), "media_id": n, "error": pErr(err)})
	}

	// --- media: toMedia on AniList's Media JSON (catalog entries, then edge cases), and Check.
	var media []any
	addMedia := func(c string, raw json.RawMessage) {
		var am Media
		if err := json.Unmarshal(raw, &am); err != nil {
			t.Fatalf("%s: %v", c, err)
		}
		m := toMedia(am)
		media = append(media, map[string]any{"case": c, "input": raw, "media": pOut(m), "check": pErr(m.Check())})
	}
	b, err := os.ReadFile(filepath.Join("..", "..", "testdata", "catalog", "anilist.json"))
	if err != nil {
		t.Fatal(err)
	}
	var catalog []json.RawMessage
	if err := json.Unmarshal(b, &catalog); err != nil {
		t.Fatal(err)
	}
	for i, raw := range catalog {
		var id struct {
			ID int64 `json:"id"`
		}
		_ = json.Unmarshal(raw, &id)
		addMedia(fmt.Sprintf("catalog %d (#%d)", id.ID, i), raw)
	}
	for _, c := range []struct{ name, raw string }{
		{"minimal", `{"id":5,"title":{"romaji":"A"}}`},
		{"empty object", `{}`},
		{"id only", `{"id":7}`},
		{"idMal set", `{"id":5,"idMal":42,"title":{"romaji":"A"}}`},
		{"idMal zero", `{"id":5,"idMal":0,"title":{"romaji":"A"}}`},
		{"idMal negative", `{"id":5,"idMal":-3,"title":{"romaji":"A"}}`},
		{"idMal null", `{"id":5,"idMal":null,"title":{"romaji":"A"}}`},
		{"titles with spaces", `{"id":5,"title":{"romaji":"  A  ","english":" \t","native":"　ネ　"},"synonyms":[""," ","  B ","A"]}`},
		{"english null", `{"id":5,"title":{"romaji":"A","english":null,"native":null}}`},
		{"no title at all", `{"id":5,"title":{},"synonyms":[]}`},
		{"synonyms only", `{"id":5,"synonyms":["S1","S2"]}`},
		{"synonyms null", `{"id":5,"title":{"romaji":"A"},"synonyms":null}`},
		{"duplicate titles kept", `{"id":5,"title":{"romaji":"A","english":"A","native":"A"},"synonyms":["A","A"]}`},
		{"season year wins", `{"id":5,"title":{"romaji":"A"},"seasonYear":2020,"startDate":{"year":2019}}`},
		{"start year fallback", `{"id":5,"title":{"romaji":"A"},"seasonYear":null,"startDate":{"year":2019,"month":4,"day":1}}`},
		{"season year zero falls back", `{"id":5,"title":{"romaji":"A"},"seasonYear":0,"startDate":{"year":2019}}`},
		{"no year", `{"id":5,"title":{"romaji":"A"},"startDate":{"year":null}}`},
		{"negative season year", `{"id":5,"title":{"romaji":"A"},"seasonYear":-1,"startDate":{"year":2019}}`},
		{"episodes zero", `{"id":5,"title":{"romaji":"A"},"episodes":0}`},
		{"episodes negative", `{"id":5,"title":{"romaji":"A"},"episodes":-2}`},
		{"next airing complete", `{"id":5,"title":{"romaji":"A"},"nextAiringEpisode":{"episode":3,"airingAt":1790000000}}`},
		{"next airing without airingAt", `{"id":5,"title":{"romaji":"A"},"nextAiringEpisode":{"episode":3}}`},
		{"next airing episode 0", `{"id":5,"title":{"romaji":"A"},"nextAiringEpisode":{"episode":0,"airingAt":1790000000}}`},
		{"next airing negative time", `{"id":5,"title":{"romaji":"A"},"nextAiringEpisode":{"episode":2,"airingAt":-62135596800}}`},
		{"next airing empty", `{"id":5,"title":{"romaji":"A"},"nextAiringEpisode":{}}`},
		{"next airing null", `{"id":5,"title":{"romaji":"A"},"nextAiringEpisode":null}`},
		{"relations", `{"id":5,"title":{"romaji":"A"},"relations":{"edges":[{"relationType":"SEQUEL","node":{"id":6}},{"relationType":"PREQUEL","node":{"id":0}},{"relationType":"ADAPTATION","node":{"id":7}},{"relationType":"","node":{"id":8}},{"node":{"id":9}},{"relationType":"SIDE_STORY"}]}}`},
		{"relations null", `{"id":5,"title":{"romaji":"A"},"relations":null}`},
		{"unknown format", `{"id":5,"title":{"romaji":"A"},"format":"SERIES","status":"AIRING"}`},
		{"music", `{"id":5,"title":{"romaji":"A"},"format":"MUSIC","status":"HIATUS"}`},
		{"cover", `{"id":5,"title":{"romaji":"A"},"coverImage":{"large":"https://s4.anilist.co/file/x.jpg"}}`},
		{"negative id", `{"id":-5,"title":{"romaji":"A"}}`},
		{"big ids", `{"id":9223372036854775807,"idMal":9223372036854775807,"title":{"romaji":"A"}}`},
		{"upper-case keys", `{"ID":5,"Title":{"Romaji":"A"},"FORMAT":"TV"}`},
		{"unknown fields", `{"id":5,"title":{"romaji":"A","userPreferred":"B"},"genres":["x"]}`},
	} {
		addMedia(c.name, json.RawMessage(c.raw))
	}

	sections := []pSection{{"check_score", score}, {"token_expiry", expiry},
		{"media_id", mediaIDs}, {"media", media}}
	if err := os.WriteFile(out, pWrite(t, sections), 0o600); err != nil {
		t.Fatal(err)
	}
}
