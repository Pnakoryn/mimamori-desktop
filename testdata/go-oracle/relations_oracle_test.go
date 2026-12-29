// SPDX-License-Identifier: GPL-3.0-or-later

package relations

// Prints the expected refs, rules, embedded counts and errors of mimamori-desktop's
// crates/core/tests/relations.rs. Copy into mimamori's internal/relations and run:
// go test ./internal/relations -run TestOracle -v

import (
	"fmt"
	"strings"
	"testing"
)

func TestOracle(t *testing.T) {
	tab, err := Parse(strings.NewReader("::meta\n- version: 1.0.0\n- last_modified: 2020-01-01\n::rules\n" + `
# Show -> ~ 2nd Season
- 1|2|100:14-26 -> 1|2|200:1-13!
- 5|?|300:13-24 -> ~|~|400:1-12!
- ?|?|500:13 -> 7|8|600:1
- 1|2|700:25-28 -> 1|2|~:1-4
`))
	fmt.Printf("ERR %v\nREFS %+v\nRULES %+v\n", err, tab.Refs(), tab.Rules())
	emb, _ := Embedded()
	fmt.Printf("EMB %d %d %+v\n", emb.Len(), len(emb.Refs()), emb.Meta)
	_, err = Parse(strings.NewReader("::rules\n- 1|2|3:1 -> 1|2|4:1\nstray\n- 1|2|3:x -> 1|2|4:1\n"))
	fmt.Printf("ERR2 %v\n", err)
}
