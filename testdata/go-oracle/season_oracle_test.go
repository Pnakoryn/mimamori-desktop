// SPDX-License-Identifier: GPL-3.0-or-later

package season

// Writes the Go oracle for mimamori-desktop's port of internal/season: the pure functions
// (Of, Parse, Season.Next, Prev, String, Slug, watched) over every case of the package's own
// tests and a deterministic generated grid. Get (store and lister) is not covered. Run:
// ORACLE_OUT=/path/season.json go test ./internal/season -run TestWriteSeasonOracle -count=1

import (
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
	"testing"
	"time"
)

func sTS(t time.Time) string { return t.UTC().Format(time.RFC3339Nano) }

func sErr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

type sSection struct {
	name string
	rows []any
}

func sWrite(t *testing.T, sections []sSection) []byte {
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

func sSeason(s Season) map[string]any { return map[string]any{"name": s.Name, "year": s.Year} }

func TestWriteSeasonOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	r := rand.New(rand.NewPCG(20261217, 7))

	// --- of: the season a UTC time falls in.
	var of []any
	addOf := func(c string, tm time.Time) {
		s := Of(tm)
		of = append(of, map[string]any{"case": c, "at": sTS(tm), "unix": tm.Unix(), "season": sSeason(s)})
	}
	for _, c := range []struct{ m, d int }{{1, 1}, {3, 31}, {4, 1}, {6, 30}, {7, 1}, {9, 30}, {10, 1}, {12, 31}} {
		addOf(fmt.Sprintf("test %d/%d", c.m, c.d), time.Date(2026, time.Month(c.m), c.d, 0, 0, 0, 0, time.UTC))
	}
	for m := 1; m <= 12; m++ {
		first := time.Date(2027, time.Month(m), 1, 0, 0, 0, 0, time.UTC)
		addOf(fmt.Sprintf("first of month %d", m), first)
		addOf(fmt.Sprintf("last second before month %d", m), first.Add(-time.Second))
		addOf(fmt.Sprintf("last nanosecond before month %d", m), first.Add(-time.Nanosecond))
	}
	for _, y := range []int{1, 1970, 1999, 2000, 2024, 2100, 9999} {
		addOf(fmt.Sprintf("year %d start", y), time.Date(y, 1, 1, 0, 0, 0, 0, time.UTC))
		addOf(fmt.Sprintf("year %d end", y), time.Date(y, 12, 31, 23, 59, 59, 0, time.UTC))
	}
	addOf("leap day", time.Date(2028, 2, 29, 12, 0, 0, 0, time.UTC))
	addOf("unix zero", time.Unix(0, 0).UTC())
	for i := range 120 {
		tm := time.Unix(r.Int64N(4102444800), 0).UTC() // 1970 to 2100
		addOf(fmt.Sprintf("grid %d", i), tm)
	}

	// --- season: Next, Prev, String and Slug of one season.
	var seasons []any
	addSeason := func(c string, s Season) {
		seasons = append(seasons, map[string]any{"case": c, "season": sSeason(s),
			"next": sSeason(s.Next()), "prev": sSeason(s.Prev()), "string": s.String(), "slug": s.Slug()})
	}
	addSeason("test FALL 2026", Season{"FALL", 2026})
	addSeason("test WINTER 2027", Season{"WINTER", 2027})
	addSeason("test SPRING 2027", Season{"SPRING", 2027})
	for _, n := range []string{"WINTER", "SPRING", "SUMMER", "FALL"} {
		for _, y := range []int{0, 1, 2026, 9999, -1, 10000} {
			addSeason(fmt.Sprintf("%s %d", n, y), Season{n, y})
		}
	}
	// Names that are not one of the four: index -1.
	for _, n := range []string{"", "winter", "Fall", "AUTUMN", "W", "x", "SUMMER ", " SPRING"} {
		addSeason(fmt.Sprintf("odd name %q", n), Season{n, 2027})
	}
	for i := range 40 {
		s := Season{names[r.IntN(4)], r.IntN(200) + 1900}
		addSeason(fmt.Sprintf("grid %d", i), s)
	}

	// --- parse: the URL form.
	var parse []any
	addParse := func(c, in string) {
		s, err := Parse(in)
		parse = append(parse, map[string]any{"case": c, "input": in, "season": sSeason(s), "error": sErr(err)})
	}
	addParse("test 2027-Winter", "2027-Winter")
	for _, in := range []string{"2027-autumn", "winter", "", "x-winter"} {
		addParse("test bad "+in, in)
	}
	for _, in := range []string{
		"2027-winter", "2027-WINTER", "2027-spring", "2027-summer", "2027-fall", "2027-FaLl",
		"1-winter", "0-winter", "-1-winter", "-2027-winter", "+2027-winter", "02027-winter", "0002027-fall",
		"2027 -winter", " 2027-winter", "2027-winter ", "2027--winter", "2027-winter-", "2027-winter-x",
		"2027-", "-winter", "-", "2027", "2027winter", "2027_winter", "2027–winter",
		"9223372036854775807-winter", "9223372036854775808-winter", "99999999999999999999-fall",
		"1e3-winter", "0x7e3-winter", "2_027-winter", "２０２７-winter",
		"2027-ſpring", "2027-wınter", "2027-ﬀall", "2027-SUMMER\x00", "2027-sümmer",
		"2026-fall", "10000-summer",
	} {
		addParse(in, in)
	}
	for i := range 60 {
		s := Season{names[r.IntN(4)], r.IntN(3000) + 1}
		addParse(fmt.Sprintf("grid slug %d", i), s.Slug())
	}

	// --- watched: the list statuses that make a season's entry a sequel of a watched show.
	var watchedRows []any
	for _, st := range []string{"COMPLETED", "CURRENT", "REPEATING", "PLANNING", "PAUSED", "DROPPED", "", "completed", "Current"} {
		watchedRows = append(watchedRows, map[string]any{"case": fmt.Sprintf("%q", st), "status": st, "watched": watched(st)})
	}

	b := sWrite(t, []sSection{{"of", of}, {"season", seasons}, {"parse", parse}, {"watched", watchedRows}})
	if err := os.WriteFile(out, b, 0o600); err != nil {
		t.Fatal(err)
	}
}
