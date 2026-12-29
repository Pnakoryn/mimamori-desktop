// SPDX-License-Identifier: GPL-3.0-or-later

package diskguard

// Writes diskguard.json, the Go oracle for mimamori-desktop's port of internal/diskguard
// (step 9): the free-space guard's state machine (Observe, Status, Measure, the Status
// queries Measured/Unreadable/Reason), the notifications it emits and the settings row it
// keeps (key "disk_space.low", value_json "true"/"false"), with the free space injected per
// step, over a real v0.1.0 store (store.Open; the guard's State is the store itself). Plus
// diskspace.Human, which formats the sizes in the messages.
//
// Every output comes from the package's own functions. The store's settings.updated_at is
// Go's wall clock and is not recorded: a step records only value_json of the key (null when
// the row is absent). The desktop's default threshold is 5 GB; every case sets min
// explicitly (0: the guard is off). A nil *Guard behaves as min 0 and is not a case.
//
// Cases: every test of diskguard_test.go (the in-memory settings replaced by the store; the
// "garbage" values a store can hold are extra cases), hand-written edges, and a generated
// grid (PCG(90, 20)).
//
// Run:
// ORACLE_OUT=/path/diskguard.json go test ./internal/diskguard -run TestWriteDiskguardOracle -count=1
//
// Shape: one object, each key a section, each section an array with one row per line; every
// row has "case".
//   - cases: {"case", "min" (bytes), "dirs": [path] (the watched folders, in order),
//     "stored" (value_json of disk_space.low before the first step, written raw; null: no
//     row), "steps": [{"op" ("observe", "status" or "measure"), "free": {path: bytes or null}
//     (null or a path left out: Free fails with "not mounted"), "want": {"low", "held",
//     "measured", "unreadable", "reason", "dirs": [{"path", "free", "error"}] (as Status
//     holds them; free 0 and the error text when unreadable), "error" (Observe's error text,
//     "" for none), "events": [{"kind", "title", "message"}] (emitted by this step),
//     "stored" (value_json after the step, null: no row)}}]}
//   - human: {"case", "in", "out"}

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"testing"

	_ "modernc.org/sqlite"

	"github.com/Pnakoryn/mimamori/internal/diskspace"
	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

// dgStep is one step of a case: the free space of each folder (nil: unreadable) and the call.
type dgStep struct {
	op   string
	free map[string]*uint64
}

func dgFree(n uint64) *uint64 { return &n }

type dgCase struct {
	name   string
	min    uint64
	dirs   []string
	stored *string
	steps  []dgStep
}

func dgSQL(t *testing.T, dir, q string, args ...any) *sql.DB {
	t.Helper()
	db, err := sql.Open("sqlite", filepath.Join(dir, "mimamori.db"))
	if err != nil {
		t.Fatal(err)
	}
	if q != "" {
		if _, err := db.ExecContext(context.Background(), q, args...); err != nil {
			t.Fatal(err)
		}
	}
	return db
}

func dgStored(t *testing.T, dir string) any {
	t.Helper()
	db := dgSQL(t, dir, "")
	defer func() { _ = db.Close() }()
	var v string
	err := db.QueryRowContext(context.Background(), `SELECT value_json FROM settings WHERE key = ?`, stateKey).Scan(&v)
	if errors.Is(err, sql.ErrNoRows) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	return v
}

func dgRun(t *testing.T, c dgCase) map[string]any {
	t.Helper()
	ctx := context.Background()
	dir := storetest.Dir(t)
	st, err := store.Open(ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = st.Close() }()
	var stored any
	if c.stored != nil {
		db := dgSQL(t, dir, `INSERT INTO settings (key, value_json, updated_at) VALUES (?, ?, 0)`, stateKey, *c.stored)
		_ = db.Close()
		stored = *c.stored
	}
	rec := &recorder{}
	var free map[string]*uint64
	g := &Guard{Min: c.min, Dirs: c.dirs, State: st, Notify: rec, Free: func(d string) (uint64, error) {
		if v, ok := free[d]; ok && v != nil {
			return *v, nil
		}
		return 0, errors.New("not mounted")
	}}
	steps := []any{}
	for _, s := range c.steps {
		free = s.free
		before := len(rec.events)
		var status Status
		errText := ""
		switch s.op {
		case "observe":
			status, err = g.Observe(ctx)
			if err != nil {
				errText = err.Error()
			}
		case "status":
			status = g.Status()
		case "measure":
			status = g.Measure()
		default:
			t.Fatalf("op %q", s.op)
		}
		dirs := []any{}
		for _, d := range status.Dirs {
			e := ""
			if d.Err != nil {
				e = d.Err.Error()
			}
			dirs = append(dirs, map[string]any{"path": d.Path, "free": d.Free, "error": e})
		}
		events := []any{}
		for _, ev := range rec.events[before:] {
			events = append(events, map[string]any{"kind": string(ev.Kind), "title": ev.Title, "message": ev.Message})
		}
		fj := map[string]any{}
		for k, v := range s.free {
			if v == nil {
				fj[k] = nil
			} else {
				fj[k] = *v
			}
		}
		steps = append(steps, map[string]any{"op": s.op, "free": fj, "want": map[string]any{
			"low": status.Low, "held": status.Held, "measured": status.Measured(), "unreadable": status.Unreadable(),
			"reason": status.Reason(), "dirs": dirs, "error": errText, "events": events, "stored": dgStored(t, dir)}})
	}
	dirs := c.dirs
	if dirs == nil {
		dirs = []string{}
	}
	return map[string]any{"case": c.name, "min": c.min, "dirs": dirs, "stored": stored, "steps": steps}
}

// recorder collects the notifications the guard emits (as in diskguard_test.go, which this
// file is compiled with).
var _ Emitter = (*recorder)(nil)

func TestWriteDiskguardOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	const (
		lib = "/library"
		dl  = "/downloads"
	)
	two := []string{lib, dl}
	f := func(kv ...any) map[string]*uint64 {
		m := map[string]*uint64{}
		for i := 0; i < len(kv); i += 2 {
			switch v := kv[i+1].(type) {
			case nil:
				m[kv[i].(string)] = nil
			case int:
				m[kv[i].(string)] = dgFree(uint64(v))
			case uint64:
				m[kv[i].(string)] = dgFree(v)
			}
		}
		return m
	}
	obs := func(free map[string]*uint64) dgStep { return dgStep{"observe", free} }
	str := func(s string) *string { return &s }
	var cases []dgCase

	// diskguard_test.go (threshold 20 GiB, /library and /downloads).
	cases = append(cases,
		dgCase{name: "TestCrossingDownRecoveryNotifiesOncePerCrossing", min: threshold, dirs: two, steps: []dgStep{
			obs(f(lib, 100*gib, dl, 100*gib)),
			obs(f(lib, 100*gib, dl, 5*gib)),
			obs(f(lib, 100*gib, dl, 5*gib)), obs(f(lib, 100*gib, dl, 5*gib)), obs(f(lib, 100*gib, dl, 5*gib)),
			obs(f(lib, 100*gib, dl, 80*gib)),
			obs(f(lib, 100*gib, dl, 80*gib)),
		}},
		dgCase{name: "TestStateSurvivesRestart/before", min: threshold, dirs: two, steps: []dgStep{
			obs(f(lib, 5*gib, dl, 100*gib)),
		}},
		dgCase{name: "TestStateSurvivesRestart/after", min: threshold, dirs: two, stored: str("true"), steps: []dgStep{
			obs(f(lib, 5*gib, dl, 100*gib)),
		}},
		dgCase{name: "TestUnmeasuredFolderIsNotLow", min: threshold, dirs: two, steps: []dgStep{obs(f())}},
		dgCase{name: "TestOneUnmeasuredFolderStillCounts", min: threshold, dirs: two, steps: []dgStep{obs(f(lib, 5*gib))}},
		dgCase{name: "TestLowStaysLowWhileTheLowFolderIsUnreadable", min: threshold, dirs: two, steps: []dgStep{
			obs(f(lib, 5*gib, dl, 100*gib)),
			obs(f(dl, 100*gib)),
			{"status", f(dl, 100*gib)},
			obs(f(lib, 80*gib, dl, 100*gib)),
		}},
		dgCase{name: "TestDisabledGuardDoesNothing", min: 0, dirs: two, steps: []dgStep{obs(f(lib, 0, dl, 0)), {"status", f(lib, 0, dl, 0)}}},
		dgCase{name: "TestMeasureReportsEvenWhenOff", min: 0, dirs: two, steps: []dgStep{{"measure", f(lib, 3*gib)}}},
	)

	// Edges.
	const fiveGB = 5_000_000_000
	cases = append(cases,
		dgCase{name: "edge/desktop default 5 GB, one folder, exactly at the threshold is not low", min: fiveGB, dirs: []string{lib},
			steps: []dgStep{obs(f(lib, fiveGB)), obs(f(lib, fiveGB-1)), obs(f(lib, fiveGB)), obs(f(lib, 0))}},
		dgCase{name: "edge/no folders", min: fiveGB, steps: []dgStep{obs(f()), {"status", f()}, {"measure", f()}}},
		dgCase{name: "edge/stored false, nothing changed", min: fiveGB, dirs: []string{lib}, stored: str("false"),
			steps: []dgStep{obs(f(lib, 2*fiveGB))}},
		dgCase{name: "edge/stored true, recovered at once", min: fiveGB, dirs: []string{lib}, stored: str("true"),
			steps: []dgStep{obs(f(lib, 2*fiveGB))}},
		dgCase{name: "edge/stored null reads as false", min: fiveGB, dirs: []string{lib}, stored: str("null"),
			steps: []dgStep{obs(f(lib, 2*fiveGB)), obs(f(lib, 1))}},
		dgCase{name: "edge/stored garbage: observe fails, status is not held", min: fiveGB, dirs: two, stored: str(`"yes"`),
			steps: []dgStep{obs(f(lib, 1, dl, 2*fiveGB)), {"status", f(dl, 2*fiveGB)}, obs(f(dl, 2*fiveGB))}},
		dgCase{name: "edge/stored number", min: fiveGB, dirs: []string{lib}, stored: str("1"),
			steps: []dgStep{obs(f(lib, 1)), obs(f(lib, 2*fiveGB))}},
		dgCase{name: "edge/held, then the readable folder goes low too", min: threshold, dirs: two, stored: str("true"),
			steps: []dgStep{{"status", f(dl, 100*gib)}, obs(f(dl, 100*gib)), obs(f(dl, 1*gib)), obs(f(lib, 100*gib, dl, 100*gib))}},
		dgCase{name: "edge/unreadable while not low stays not low", min: threshold, dirs: two, stored: str("false"),
			steps: []dgStep{{"status", f(dl, 100*gib)}, obs(f(dl, 100*gib)), obs(f())}},
		dgCase{name: "edge/both low: reason names the first", min: threshold, dirs: two,
			steps: []dgStep{obs(f(lib, 1023, dl, 1)), {"status", f(lib, 1500*gib, dl, 1)}}},
		dgCase{name: "edge/held: reason names the first unreadable folder", min: threshold, dirs: []string{"/a", "/b", "/c"},
			stored: str("true"), steps: []dgStep{{"status", f("/b", 100*gib)}, {"status", f("/a", 100*gib)}}},
		dgCase{name: "edge/measure with the guard on", min: threshold, dirs: two, stored: str("true"),
			steps: []dgStep{{"measure", f(lib, 1, dl, nil)}}},
		dgCase{name: "edge/min 1 byte", min: 1, dirs: []string{lib}, steps: []dgStep{obs(f(lib, 0)), obs(f(lib, 1))}},
		dgCase{name: "edge/huge values", min: math.MaxUint64, dirs: []string{lib},
			steps: []dgStep{obs(f(lib, uint64(math.MaxUint64-1))), obs(f(lib, uint64(math.MaxUint64)))}},
	)

	// Grid.
	r := rand.New(rand.NewPCG(90, 20))
	mins := []uint64{0, 1, 1024, fiveGB, 5 * gib, threshold}
	storedChoices := []*string{nil, nil, str("true"), str("false"), str("null"), str(`"yes"`)}
	ops := []string{"observe", "observe", "observe", "observe", "status", "measure"}
	for i := range 250 {
		min := mins[r.IntN(len(mins))]
		dirs := [][]string{{lib}, two, two, {"/a", "/b", "/c"}}[r.IntN(4)]
		c := dgCase{name: fmt.Sprintf("grid/%d", i), min: min, dirs: dirs, stored: storedChoices[r.IntN(len(storedChoices))]}
		for range 1 + r.IntN(6) {
			free := map[string]*uint64{}
			for _, d := range dirs {
				m := min
				if m == 0 {
					m = fiveGB
				}
				switch r.IntN(6) {
				case 0: // unreadable
				case 1:
					free[d] = dgFree(m - 1)
				case 2:
					free[d] = dgFree(m)
				case 3:
					free[d] = dgFree(0)
				default:
					free[d] = dgFree(m + uint64(r.Int64N(int64(200*gib))))
				}
			}
			c.steps = append(c.steps, dgStep{ops[r.IntN(len(ops))], free})
		}
		cases = append(cases, c)
	}

	var rows []any
	for _, c := range cases {
		rows = append(rows, dgRun(t, c))
	}

	// diskspace.Human, through Reason and the messages; every unit boundary.
	var human []any
	seen := map[uint64]bool{}
	addH := func(n uint64) {
		if !seen[n] {
			seen[n] = true
			human = append(human, map[string]any{"case": fmt.Sprintf("%d", n), "in": n, "out": diskspace.Human(n)})
		}
	}
	for e := uint(0); e <= 63; e++ {
		v := uint64(1) << e
		addH(v - 1)
		addH(v)
		addH(v + 1)
	}
	for _, n := range []uint64{0, fiveGB, fiveGB - 1, 5 * gib, threshold, 1500 * gib, math.MaxUint64, 1023 * 1024, 1024*1024 - 1} {
		addH(n)
	}
	hr := rand.New(rand.NewPCG(90, 21))
	for range 100 {
		addH(hr.Uint64() >> hr.UintN(64))
	}

	var buf bytes.Buffer
	buf.WriteString("{\n")
	for i, sec := range []struct {
		name string
		rows []any
	}{{"cases", rows}, {"human", human}} {
		fmt.Fprintf(&buf, "%q: [\n", sec.name)
		for j, row := range sec.rows {
			var rb bytes.Buffer
			enc := json.NewEncoder(&rb)
			enc.SetEscapeHTML(false)
			if err := enc.Encode(row); err != nil {
				t.Fatal(err)
			}
			buf.Write(bytes.TrimRight(rb.Bytes(), "\n"))
			if j < len(sec.rows)-1 {
				buf.WriteByte(',')
			}
			buf.WriteByte('\n')
		}
		buf.WriteString("]")
		if i == 0 {
			buf.WriteByte(',')
		}
		buf.WriteByte('\n')
	}
	buf.WriteString("}\n")
	if err := os.WriteFile(path, buf.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
	steps := 0
	for _, c := range rows {
		steps += len(c.(map[string]any)["steps"].([]any))
	}
	t.Logf("%d cases (%d steps), %d human", len(rows), steps, len(human))
}
