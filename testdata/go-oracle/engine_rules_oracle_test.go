// SPDX-License-Identifier: GPL-3.0-or-later

package embedded

// Writes engine_rules.json, the Go oracle for mimamori-desktop's port of the app-side rules
// of the Go embedded engine (internal/client/embedded/rules.go, step 9): the stall
// re-announce decision (stallDue), the max_active queue (queueLocked, and mayDownloadLocked,
// which decides at add or restore time) and the seeding limit (seedingDoneLocked).
//
// Every output comes from the package's own functions. queueLocked, mayDownloadLocked and
// seedingDoneLocked work on *entry values that hold an anacrolix *torrent.Torrent; the
// generator opens a real engine (loopback, no DHT/PEX/UPnP, a ticker of one hour so the
// rules loop never runs on its own) with eight .torrent files made from PCG(90, 10) data, so
// the info hashes are fixed. Per case it sets the plain fields the rule reads (row.AddedAt,
// row.Stopped, row.CompletedAt, the storage's refusal, queued, Options.MaxActive/Ratio/
// SeedTime, row.Uploaded) on those entries, puts only the case's entries into the engine's
// table and calls the function under the engine's lock. The only anacrolix input is the
// torrent's Length (seeding_done.length).
//
// Not covered: the parts of tick that read the torrent library (verified, checking, peers,
// rates, the 30-tick "ask the dispatcher" spacing), finishSeeding (it calls back into the
// dispatcher and removes the torrent), the stall action itself (AddPeers/ModifyTrackers,
// which librqbit has no counterpart for; the desktop pauses/resumes instead).
//
// Run:
// ORACLE_OUT=/path/engine_rules.json go test ./internal/client/embedded -run TestWriteEngineRulesOracle -count=1
//
// Shape: one object, each key a section, each section an array with one row per line; every
// row has "case".
//   - stall_due: {"case", "peers", "quiet_ns", "since_action_ns", "stall_after_ns", "act",
//     "close_conns"}. since_action_ns 9223372036854775807 is "never acted".
//     connected_stall_factor (5) is in the top-level "constants" section.
//   - queue: {"case", "max_active" (0: no limit), "torrents": [{"hash", "added_at" (unix
//     seconds), "stopped", "completed" (CompletedAt set), "refused", "queued_before"}] (the
//     map has no order; the list is in hash order), "want": {"queued": {hash: bool} for every
//     torrent after queueLocked, "running": [hashes that wait for data and are not held, in
//     queue order], "held": [hashes held back, in queue order]}}. A torrent that is stopped,
//     completed or refused is never queued (its queued flag is cleared). The rest sort by
//     added_at, then hash, and all after the first max_active are held.
//   - admit: {"case", "max_active", "torrents" (as in queue, with "queued" for the current
//     flag), "want": {"may_download"}}: mayDownloadLocked for a new torrent (not in the
//     table): true when max_active is 0 or fewer than max_active other torrents take a
//     download slot (not stopped, not queued, not completed, not refused). startLocked holds a
//     new or restored torrent (queued) when it is not stopped, not completed and this is false.
//   - seeding_done: {"case", "length" (bytes), "uploaded", "completed_at", "now" (unix
//     seconds), "ratio" (0: no ratio limit), "seed_time_s" (0: no time limit), "want"}: done
//     when ratio > 0 and uploaded/length >= ratio (float64 division), or seed_time_s > 0 and
//     now - completed_at >= seed_time_s. Both 0: never (seed for ever).
//   - constants: {"case", "connected_stall_factor", "default_max_active", "default_ratio",
//     "default_seed_time_s", "default_seed_action", "save_every_s", "finished_every_ticks"}.

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/client"
)

// erBase is the clock the generator starts from: 2026-10-19T12:00:00Z.
var erBase = time.Date(2026, 10, 19, 12, 0, 0, 0, time.UTC)

type erGen struct {
	t       *testing.T
	e       *Engine
	entries []*entry // by index, hashes in ascending order
	lengths map[string]int64
	big     int // the index of the 1,500,000,123-byte torrent
}

// erTorrent is one torrent of a case.
type erTorrent struct {
	idx                                 int
	added                               int64
	stopped, completed, refused, queued bool
}

func (g *erGen) open(t *testing.T) {
	ctx := context.Background()
	o := testOptions(t)
	o.Tick, o.StallAfter = time.Hour, time.Hour
	o.Now = func() time.Time { return erBase }
	g.e = open(t, o)
	src := t.TempDir()
	r := rand.New(rand.NewPCG(90, 10))
	sizes := []int{1, 1000, pieceLength, pieceLength + 1, 1 << 20, 3_000_000, 4<<20 + 17, 0}
	g.lengths = map[string]int64{}
	for i, size := range sizes {
		name := fmt.Sprintf("episode-%02d.mkv", i+1)
		p := filepath.Join(src, name)
		if size == 0 {
			// A typical episode: 1,500,000,123 bytes, sparse (zeros) so it is hashed quickly.
			size = 1_500_000_123
			f, err := os.Create(p)
			if err != nil {
				t.Fatal(err)
			}
			if err := f.Truncate(int64(size)); err != nil {
				t.Fatal(err)
			}
			_ = f.Close()
		} else {
			payload := make([]byte, size)
			for k := range payload {
				payload[k] = byte(r.Uint32())
			}
			if err := os.WriteFile(p, payload, 0o600); err != nil {
				t.Fatal(err)
			}
		}
		file, hash := torrentOf(t, p)
		if err := g.e.Add(ctx, client.AddRequest{TorrentFile: file, InfoHash: hash, SavePath: t.TempDir()}); err != nil {
			t.Fatal(err)
		}
		g.lengths[hash] = int64(size)
	}
	g.e.mu.Lock()
	for _, en := range g.e.torrents {
		g.entries = append(g.entries, en)
		if l := en.t.Length(); l != g.lengths[en.row.InfoHash] {
			t.Fatalf("length %d, want %d", l, g.lengths[en.row.InfoHash])
		}
	}
	g.e.mu.Unlock()
	slices.SortFunc(g.entries, func(a, b *entry) int {
		if a.row.InfoHash < b.row.InfoHash {
			return -1
		}
		return 1
	})
	for i, en := range g.entries {
		if g.lengths[en.row.InfoHash] == 1_500_000_123 {
			g.big = i
		}
	}
}

var erRefused = errors.New("embedded client: a file is in the way")

// set puts the case's torrents into the engine's table with their fields. Called locked.
func (g *erGen) set(ts []erTorrent) map[string]*entry {
	m := map[string]*entry{}
	for _, x := range ts {
		en := g.entries[x.idx]
		en.row.AddedAt = time.Unix(x.added, 0).UTC()
		en.row.Stopped = x.stopped
		en.row.CompletedAt = nil
		if x.completed {
			at := erBase
			en.row.CompletedAt = &at
		}
		if x.refused {
			err := erRefused
			en.storage.refused.Store(&err)
		} else {
			en.storage.refused.Store(nil)
		}
		en.queued = x.queued
		m[en.row.InfoHash] = en
	}
	return m
}

func (g *erGen) tsJSON(ts []erTorrent, queuedKey string) []any {
	sorted := slices.Clone(ts)
	slices.SortFunc(sorted, func(a, b erTorrent) int { return a.idx - b.idx })
	out := []any{}
	for _, x := range sorted {
		out = append(out, map[string]any{"hash": g.entries[x.idx].row.InfoHash, "added_at": x.added,
			"stopped": x.stopped, "completed": x.completed, "refused": x.refused, queuedKey: x.queued})
	}
	return out
}

func (g *erGen) queue(name string, maxActive int, ts []erTorrent) map[string]any {
	e := g.e
	e.mu.Lock()
	saved, savedMax := e.torrents, e.opts.MaxActive
	e.torrents = g.set(ts)
	e.opts.MaxActive = maxActive
	e.queueLocked()
	queued := map[string]any{}
	type w struct {
		hash  string
		added time.Time
		held  bool
	}
	var waiting []w
	for h, en := range e.torrents {
		queued[h] = en.queued
		if !en.row.Stopped && en.row.CompletedAt == nil && en.refusal() == nil {
			waiting = append(waiting, w{h, en.row.AddedAt, en.queued})
		}
	}
	e.torrents, e.opts.MaxActive = saved, savedMax
	e.mu.Unlock()
	slices.SortFunc(waiting, func(a, b w) int {
		if c := a.added.Compare(b.added); c != 0 {
			return c
		}
		if a.hash < b.hash {
			return -1
		}
		return 1
	})
	running, held := []string{}, []string{}
	for _, x := range waiting {
		if x.held {
			held = append(held, x.hash)
		} else {
			running = append(running, x.hash)
		}
	}
	return map[string]any{"case": name, "max_active": maxActive, "torrents": g.tsJSON(ts, "queued_before"),
		"want": map[string]any{"queued": queued, "running": running, "held": held}}
}

func (g *erGen) admit(name string, maxActive int, ts []erTorrent) map[string]any {
	e := g.e
	e.mu.Lock()
	saved, savedMax := e.torrents, e.opts.MaxActive
	e.torrents = g.set(ts)
	e.opts.MaxActive = maxActive
	newcomer := &entry{}
	may := e.mayDownloadLocked(newcomer)
	e.torrents, e.opts.MaxActive = saved, savedMax
	e.mu.Unlock()
	return map[string]any{"case": name, "max_active": maxActive, "torrents": g.tsJSON(ts, "queued"),
		"want": map[string]any{"may_download": may}}
}

func (g *erGen) seeding(name string, idx int, uploaded, completedAt, now int64, ratio float64, seedTime int64) map[string]any {
	e := g.e
	en := g.entries[idx]
	e.mu.Lock()
	savedRatio, savedTime, savedUp, savedAt := e.opts.Ratio, e.opts.SeedTime, en.row.Uploaded, en.row.CompletedAt
	e.opts.Ratio, e.opts.SeedTime = ratio, time.Duration(seedTime)*time.Second
	at := time.Unix(completedAt, 0).UTC()
	en.row.Uploaded, en.row.CompletedAt = uploaded, &at
	done := e.seedingDoneLocked(en, time.Unix(now, 0).UTC())
	length := en.t.Length()
	e.opts.Ratio, e.opts.SeedTime, en.row.Uploaded, en.row.CompletedAt = savedRatio, savedTime, savedUp, savedAt
	e.mu.Unlock()
	return map[string]any{"case": name, "length": length, "uploaded": uploaded, "completed_at": completedAt,
		"now": now, "ratio": ratio, "seed_time_s": seedTime, "want": done}
}

func erStall(name string, peers int, quiet, since, after time.Duration) map[string]any {
	act, closeConns := stallDue(peers, quiet, since, after)
	return map[string]any{"case": name, "peers": peers, "quiet_ns": int64(quiet), "since_action_ns": int64(since),
		"stall_after_ns": int64(after), "act": act, "close_conns": closeConns}
}

func TestWriteEngineRulesOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	time.Local = time.UTC
	g := &erGen{t: t}
	g.open(t)
	never := time.Duration(math.MaxInt64)

	// ---- stall_due: TestStallDue, then a grid ----
	var stall []any
	const sa = 10 * time.Second
	for _, c := range []struct {
		name         string
		peers        int
		quiet, since time.Duration
	}{
		{"no peers, before StallAfter", 0, sa - 1, never},
		{"no peers, at StallAfter", 0, sa, never},
		{"peers, at StallAfter", 2, sa, never},
		{"peers, before the factor", 2, connectedStallFactor*sa - 1, never},
		{"peers, at the factor", 2, connectedStallFactor * sa, never},
		{"data arrived (quiet reset)", 2, 0, never},
		{"no peers, announced a moment ago", 0, 3 * sa, sa - 1},
		{"no peers, announced StallAfter ago", 0, 3 * sa, sa},
		{"peers, announced a moment ago", 2, 9 * sa, connectedStallFactor*sa - 1},
		{"peers, announced the factor ago", 2, 9 * sa, connectedStallFactor * sa},
	} {
		stall = append(stall, erStall("TestStallDue/"+c.name, c.peers, c.quiet, c.since, sa))
	}
	afters := []time.Duration{time.Minute, sa, 2 * time.Second, time.Nanosecond, time.Hour}
	for _, after := range afters {
		for _, peers := range []int{0, 1, 2, 50} {
			limit := after
			if peers > 0 {
				limit *= connectedStallFactor
			}
			points := []time.Duration{0, 1, limit - 1, limit, limit + 1, 2 * limit, never}
			for _, q := range points {
				for _, s := range points {
					if q < 0 || s < 0 {
						continue
					}
					stall = append(stall, erStall(fmt.Sprintf("edge/after=%s/peers=%d/quiet=%d/since=%d", after, peers, q, s),
						peers, q, s, after))
				}
			}
		}
	}
	sr := rand.New(rand.NewPCG(90, 11))
	for i := range 200 {
		after := afters[sr.IntN(len(afters))]
		peers := []int{0, 0, 1, 3, 20}[sr.IntN(5)]
		span := int64(after) * 8
		q := time.Duration(sr.Int64N(span))
		s := time.Duration(sr.Int64N(span))
		if sr.IntN(4) == 0 {
			s = never
		}
		stall = append(stall, erStall(fmt.Sprintf("grid/%d", i), peers, q, s, after))
	}

	// ---- queue and admit ----
	var queue, admit []any
	b := erBase.Unix()
	// TestMaxActiveQueues: two torrents added 10 ms apart (whole seconds here), max_active 1;
	// then the first is removed and the second starts.
	mq := []erTorrent{{idx: 0, added: b}, {idx: 1, added: b + 1}}
	admit = append(admit, g.admit("TestMaxActiveQueues/first add", 1, nil))
	admit = append(admit, g.admit("TestMaxActiveQueues/second add", 1, mq[:1]))
	queue = append(queue, g.queue("TestMaxActiveQueues/both", 1, []erTorrent{{idx: 0, added: b}, {idx: 1, added: b + 1, queued: true}}))
	queue = append(queue, g.queue("TestMaxActiveQueues/first removed", 1, []erTorrent{{idx: 1, added: b + 1, queued: true}}))
	// Hand-written edges.
	queue = append(queue, g.queue("edge/empty", 5, nil))
	all := func(f func(i int) erTorrent) []erTorrent {
		var ts []erTorrent
		for i := range g.entries {
			ts = append(ts, f(i))
		}
		return ts
	}
	for _, limit := range []int{0, 1, 2, 5, 7, 8, 9} {
		queue = append(queue, g.queue(fmt.Sprintf("edge/eight fresh, limit %d", limit), limit,
			all(func(i int) erTorrent { return erTorrent{idx: i, added: b + int64(7-i)} })))
		queue = append(queue, g.queue(fmt.Sprintf("edge/eight same added_at (hash order), limit %d", limit), limit,
			all(func(i int) erTorrent { return erTorrent{idx: i, added: b, queued: i%2 == 0} })))
	}
	queue = append(queue, g.queue("edge/stopped, completed and refused free their slot and clear queued", 2,
		all(func(i int) erTorrent {
			return erTorrent{idx: i, added: b + int64(i), stopped: i == 0, completed: i == 1, refused: i == 2, queued: true}
		})))
	queue = append(queue, g.queue("edge/the limit shrinks: the newest running are held", 2,
		all(func(i int) erTorrent { return erTorrent{idx: i, added: b + int64(i)} })))
	queue = append(queue, g.queue("edge/the limit grows: held ones start", 6,
		all(func(i int) erTorrent { return erTorrent{idx: i, added: b + int64(i), queued: i >= 2} })))
	queue = append(queue, g.queue("edge/added before 1970", 1,
		[]erTorrent{{idx: 3, added: -5}, {idx: 4, added: 0}, {idx: 5, added: b}}))
	admit = append(admit, g.admit("edge/no limit", 0, all(func(i int) erTorrent { return erTorrent{idx: i, added: b} })))
	admit = append(admit, g.admit("edge/queued ones take no slot", 2,
		all(func(i int) erTorrent { return erTorrent{idx: i, added: b, queued: i >= 1} })))
	admit = append(admit, g.admit("edge/stopped, completed, refused take no slot", 1,
		all(func(i int) erTorrent {
			return erTorrent{idx: i, added: b, stopped: i < 3, completed: i >= 3 && i < 6, refused: i >= 6}
		})))
	admit = append(admit, g.admit("edge/one slot left", 3,
		[]erTorrent{{idx: 0, added: b}, {idx: 1, added: b}, {idx: 2, added: b, queued: true}}))
	admit = append(admit, g.admit("edge/full", 3,
		[]erTorrent{{idx: 0, added: b}, {idx: 1, added: b}, {idx: 2, added: b}}))

	qr := rand.New(rand.NewPCG(90, 12))
	gen := func() []erTorrent {
		n := qr.IntN(len(g.entries) + 1)
		perm := qr.Perm(len(g.entries))[:n]
		var ts []erTorrent
		for _, idx := range perm {
			x := erTorrent{idx: idx, added: b + int64(qr.IntN(4))*60, queued: qr.IntN(3) == 0}
			switch qr.IntN(8) {
			case 0:
				x.stopped = true
			case 1:
				x.completed = true
			case 2:
				x.refused = true
			case 3:
				x.stopped, x.completed = true, true
			}
			ts = append(ts, x)
		}
		return ts
	}
	limits := []int{0, 1, 2, 3, 5, 8}
	for i := range 300 {
		queue = append(queue, g.queue(fmt.Sprintf("grid/%d", i), limits[qr.IntN(len(limits))], gen()))
	}
	for i := range 200 {
		admit = append(admit, g.admit(fmt.Sprintf("grid/%d", i), limits[qr.IntN(len(limits))], gen()))
	}

	// ---- seeding_done ----
	var seed []any
	const day = 24 * 3600
	defaults := DefaultSeedTime / time.Second
	for idx := range g.entries {
		l := g.lengths[g.entries[idx].row.InfoHash]
		for _, ratio := range []float64{0, DefaultRatio, 0.5, 2, 1.5, 0.1, 3.7} {
			ups := []int64{0, l - 1, l, l + 1}
			if ratio > 0 {
				x := ratio * float64(l)
				ups = append(ups, int64(math.Floor(x)), int64(math.Ceil(x)), int64(math.Floor(x))-1, int64(math.Ceil(x))+1)
			}
			for _, up := range ups {
				if up < 0 {
					continue
				}
				seed = append(seed, g.seeding(fmt.Sprintf("ratio/len=%d/ratio=%v/up=%d", l, ratio, up),
					idx, up, b, b, ratio, 0))
			}
		}
	}
	for _, st := range []int64{0, int64(defaults), 3600, 1, 5400} {
		for _, dt := range []int64{0, 1, st - 1, st, st + 1, 30 * day, -1, -st} {
			for _, ratio := range []float64{0, DefaultRatio} {
				seed = append(seed, g.seeding(fmt.Sprintf("time/seed=%ds/elapsed=%ds/ratio=%v", st, dt, ratio),
					g.big, 0, b, b+dt, ratio, st))
			}
		}
	}
	seed = append(seed, g.seeding("both 0: seeds for ever", g.big, 1<<40, b, b+365*day, 0, 0))
	seed = append(seed, g.seeding("defaults: ratio reached first", g.big, 1_500_000_123, b, b+3600, DefaultRatio, int64(defaults)))
	seed = append(seed, g.seeding("defaults: time reached first", g.big, 10, b, b+7*day, DefaultRatio, int64(defaults)))
	seed = append(seed, g.seeding("defaults: neither", g.big, 1_500_000_122, b, b+7*day-1, DefaultRatio, int64(defaults)))
	dr := rand.New(rand.NewPCG(90, 13))
	for i := range 300 {
		idx := dr.IntN(len(g.entries))
		l := g.lengths[g.entries[idx].row.InfoHash]
		ratio := []float64{0, 0, DefaultRatio, 0.25, 2, 1.0000001}[dr.IntN(6)]
		st := []int64{0, 0, int64(defaults), 3600, 60}[dr.IntN(5)]
		up := dr.Int64N(3*l + 2)
		completed := b - dr.Int64N(10*day)
		now := b + dr.Int64N(2*day) - day/2
		seed = append(seed, g.seeding(fmt.Sprintf("grid/%d", i), idx, up, completed, now, ratio, st))
	}

	constants := []any{map[string]any{"case": "constants", "connected_stall_factor": connectedStallFactor,
		"default_max_active": DefaultMaxActive, "default_ratio": DefaultRatio,
		"default_seed_time_s": int64(defaults), "default_seed_action": SeedRemove,
		"save_every_s": int64(saveEvery / time.Second), "finished_every_ticks": finishedEvery}}

	names := []string{"stall_due", "queue", "admit", "seeding_done", "constants"}
	sections := map[string][]any{"stall_due": stall, "queue": queue, "admit": admit, "seeding_done": seed,
		"constants": constants}
	var buf bytes.Buffer
	buf.WriteString("{\n")
	for i, name := range names {
		fmt.Fprintf(&buf, "%q: [\n", name)
		// Edge points coincide for small values: keep the first row of each case name.
		seen := map[string]bool{}
		var rows []any
		for _, r := range sections[name] {
			c := r.(map[string]any)["case"].(string)
			if !seen[c] {
				seen[c] = true
				rows = append(rows, r)
			}
		}
		sections[name] = rows
		for j, r := range rows {
			var rb bytes.Buffer
			enc := json.NewEncoder(&rb)
			enc.SetEscapeHTML(false)
			if err := enc.Encode(r); err != nil {
				t.Fatal(err)
			}
			buf.Write(bytes.TrimRight(rb.Bytes(), "\n"))
			if j < len(rows)-1 {
				buf.WriteByte(',')
			}
			buf.WriteByte('\n')
		}
		buf.WriteString("]")
		if i < len(names)-1 {
			buf.WriteByte(',')
		}
		buf.WriteByte('\n')
	}
	buf.WriteString("}\n")
	if err := os.WriteFile(path, buf.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
	t.Logf("%d stall_due, %d queue, %d admit, %d seeding_done", len(sections["stall_due"]), len(sections["queue"]), len(sections["admit"]), len(sections["seeding_done"]))
}
