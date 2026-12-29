// SPDX-License-Identifier: GPL-3.0-or-later

package recognition

// Prints the Go tables of mimamori-desktop's crates/core/tests/recognition_normalize.rs
// (NORM: Normalize at every level; SIM: the similarity functions). Copy into mimamori's
// internal/recognition and run: go test ./internal/recognition -run TestOracle -v

import (
	"encoding/json"
	"fmt"
	"testing"
)

func TestOracle(t *testing.T) {
	inputs := []string{
		"進撃ii", "進撃 II", "Shingeki no Kyojin: The Final Season Part 2", "Straße", "ǅemal", "ﬁnal ﬂight",
		"Ⅻ Kingdom", "Kingdom Ⅱ", "Ｓｅａｓｏｎ ２", "ÆON FLUX", "Pokémon XY&Z", "Ōoku: The Inner Chambers",
		"The Idolm@ster Shiny Colors 2nd Season", "Love Live! Superstar!! 3rd Season", "Spy×Family Season 2",
		"Mushoku Tensei II: Isekai Ittara Honki Dasu Part 2", "Kaguya-sama wa Kokurasetai? Tensai-tachi no Renai Zunousen",
		"Bocchi the Rock! (TV)", "Gintama'", "Gintama°", "Steins;Gate 0", "86 -Eighty Six- Part 2",
		"Dr. Stone: New World", "Monogatari Series: Second Season", "Re:Zero kara Hajimeru Isekai Seikatsu 3rd Season",
		"çaşka İstanbul", "Ἀθῆναι", "ПРИВЕТ мир II", "ガールズ＆パンツァー 劇場版", "ｶﾞｰﾙｽﾞ", "は゛", "The Animation",
		"Title (2019) [Uncensored]!", "Title 【完結編】", "Title (", "!!!", "(2019)", "Season", "S01E02", "xii-xiii", "Episode 0",
		"Special 2 Specials", "Ookami to Koushinryoku: Merchant Meets the Wise Wolf", "café olé", "Ïchigo", "ŭ ū Ū",
	}
	type row struct {
		In       string `json:"in"`
		Minimal  string `json:"minimal"`
		Trigrams string `json:"trigrams"`
		Lookup   string `json:"lookup"`
		Full     string `json:"full"`
	}
	var rows []row
	for _, in := range inputs {
		rows = append(rows, row{in, Normalize(in, LevelMinimal), Normalize(in, LevelTrigrams), Normalize(in, LevelLookup), Normalize(in, LevelFull)})
	}
	b, _ := json.Marshal(rows)
	fmt.Println("NORM", string(b))
	pairs := [][2]string{
		{"Sousou no Frieren", "Sousou no Furiiren"}, {"Spy x Family", "Spy x Family Season 2"}, {"Kaguya-sama", "Kakushigoto"},
		{"Oshi no Ko", "Oshi no Ko 2nd Season"}, {"進撃の巨人", "進撃の巨人 Season 3"}, {"One Piece", "One Punch Man"},
		{"Dungeon Meshi", "Dungeon ni Deai wo Motomeru"}, {"a", "b"},
	}
	type srow struct {
		A, B                       string
		JW, Lev, Overlap, Tri, Sim float64
	}
	var sr []srow
	for _, p := range pairs {
		a, b := normalizeForms(p[0]), normalizeForms(p[1])
		sr = append(sr, srow{p[0], p[1], JaroWinkler(a.lookup, b.lookup), LevenshteinSimilarity(a.lookup, b.lookup),
			OverlapScore(a.lookup, b.lookup), TrigramSimilarity(a.trigrams, b.trigrams), Similarity(a.lookup, b.lookup, a.trigrams, b.trigrams)})
	}
	b, _ = json.Marshal(sr)
	fmt.Println("SIM", string(b))
}
