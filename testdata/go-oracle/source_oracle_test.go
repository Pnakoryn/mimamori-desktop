// SPDX-License-Identifier: GPL-3.0-or-later

package source

// Writes source.json, the Go oracle for mimamori-desktop's port of internal/source's pure
// helpers: ParseSize, NormalizeHash, MagnetHash (feed.go), ParseRetryAfter, LooksLikeHTML
// and the Limiter (limiter.go) under a fake clock, plus SharedLimiter's identity rule. The
// cases are every case of feed_test.go and limiter_test.go, hand-written edges and a grid
// from math/rand/v2 PCG with fixed seeds. No Go logic is copied: every output comes from the
// package's own functions. The nyaa and subsplease parts are in source_nyaa.json and
// source_subsplease.json (their unexported functions are only reachable from their own
// packages) and the HTTP parts in source_http.json.
//
// Run (time.Local is pinned to UTC inside the test: http.ParseTime reads a zone
// abbreviation such as "EST" against the local zone):
// ORACLE_OUT=/path/source.json go test ./internal/source -run TestWriteSourceOracle -count=1
//
// Shape: one object, each key a section, each section an array with one row per line; every
// row has "case".
//   - parse_size:      {"case", "in", "out"} (bytes; int64 as Go converts it on amd64)
//   - normalize_hash:  {"case", "in", "out"}
//   - magnet_hash:     {"case", "in", "out"}
//   - retry_after:     {"case", "in", "now_unix", "out_ns"}
//   - looks_like_html: {"case", "in" or "in_b64" (not UTF-8), "out"}
//   - limiter: {"case", "start_unix", "interval_ns", "steps": [{"op", "ns", "sleep_ns",
//     "error", "elapsed_ns"}]}. op "wait" (Limiter.Wait; sleep_ns is the wait it asked of the
//     clock, zero included), "wait_cancelled" (Wait with a cancelled context), "delay"
//     (Limiter.Delay(ns)), "idle" (the clock moves ns without the limiter). The fake clock
//     only moves when Sleep is asked for a positive wait and the context is live; a cancelled
//     context makes Sleep return "context canceled" first. elapsed_ns is the clock after the
//     step minus start_unix.
//   - shared_limiter: {"case", "calls": [{"key", "interval_ns"}], "same_as": [index of the
//     first call that returned the same *Limiter], "interval_ns": [the returned Limiter's]}

import (
	"bytes"
	"context"
	"encoding/base32"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/rand/v2"
	"os"
	"strings"
	"testing"
	"time"
	"unicode/utf8"
)

type soClock struct{ now time.Time }

func (c *soClock) Now() time.Time { return c.now }

func (c *soClock) Sleep(ctx context.Context, d time.Duration) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if d > 0 {
		c.now = c.now.Add(d)
	}
	return nil
}

// soWrite writes sections in order, one row per line.
func soWrite(t *testing.T, path string, names []string, sections map[string][]any) {
	t.Helper()
	var b bytes.Buffer
	b.WriteString("{\n")
	for i, name := range names {
		fmt.Fprintf(&b, "%q: [\n", name)
		rows := sections[name]
		for j, r := range rows {
			var rb bytes.Buffer
			enc := json.NewEncoder(&rb)
			enc.SetEscapeHTML(false)
			if err := enc.Encode(r); err != nil {
				t.Fatal(err)
			}
			b.Write(bytes.TrimRight(rb.Bytes(), "\n"))
			if j < len(rows)-1 {
				b.WriteByte(',')
			}
			b.WriteByte('\n')
		}
		b.WriteString("]")
		if i < len(names)-1 {
			b.WriteByte(',')
		}
		b.WriteByte('\n')
	}
	b.WriteString("}\n")
	if err := os.WriteFile(path, b.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
}

func soBody(row map[string]any, key string, b []byte) map[string]any {
	if utf8.Valid(b) {
		row[key] = string(b)
	} else {
		row[key+"_b64"] = base64.StdEncoding.EncodeToString(b)
	}
	return row
}

type soStep struct {
	Op string `json:"op"`
	Ns int64  `json:"ns"`
}

func TestWriteSourceOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	time.Local = time.UTC
	sec := map[string][]any{}
	add := func(s string, row map[string]any) { sec[s] = append(sec[s], row) }

	// --- ParseSize.
	sizes := []string{
		// feed_test.go
		"1.4 GiB", "512 MiB", "10 KiB", "1 TiB", "3 Bytes", "", "garbage", "1.0 XB", "-1 MiB",
		"1.35 GiB", "700 MiB", "2 TiB", "12 B", "big", "1.0 parsec", "-3 MiB", "x MiB",
		"1.5 GiB", "1.5 gib", "700 MB", "700 mb", "2 kB", "2 KB", "3 GB", "1 TB", "1 tb", "5 b",
		"1 KiB", "1 kib", "1 MiB", "1 tib",
		// edges
		"13.7 GiB", "700.5 MiB", " 1 GiB ", "1\tGiB", "1  GiB", "1\nMiB", "1\u00a0GiB", "1\u3000MiB", "1GiB",
		"1 GiB extra", "GiB 1", "+1 MiB", "-0 MiB", "0 B", "0.5 B", "1.5 B", "2.5 B", "0.49999999999999994 B",
		"1e3 B", "1E3 B", "1e-3 KiB", "0x10 B", "0x1p4 B", "1_000 B", "1,5 GiB", ".5 KiB", "5. KiB",
		"inf B", "Inf MiB", "+Inf B", "NaN B", "nan KiB", "1e400 B", "9.2e18 B", "9.3e18 B", "8 EiB",
		"8388608 TiB", "8388607.99 TiB", "9223372036854775807 B", "1 BYTES", "1 Bytes", "1 byte", "1 bit",
		"1 Kib", "1 kIB", "1 K\u0130B", "1 K", "1 M", "1 G", "1.0005 KB", "0.1 KB", "1.1 MB", "4.7 GB", "1.0000000001 GiB",
		"\uff11 GiB", "1 GiB\u200b", "\u200b1 GiB",
	}
	for _, s := range sizes {
		add("parse_size", map[string]any{"case": "edge " + s, "in": s, "out": ParseSize(s)})
	}
	rs := rand.New(rand.NewPCG(1, 2))
	units := []string{"B", "Bytes", "KiB", "MiB", "GiB", "TiB", "KB", "MB", "GB", "TB", "kib", "Gib", "gB", "XB", "iB"}
	for i := range 120 {
		var num string
		switch rs.IntN(6) {
		case 0:
			num = fmt.Sprint(rs.IntN(5000))
		case 1:
			num = fmt.Sprintf("%.1f", rs.Float64()*1000)
		case 2:
			num = fmt.Sprintf("%.2f", rs.Float64()*100)
		case 3:
			num = fmt.Sprintf("%.3f", rs.Float64()*10)
		case 4:
			num = fmt.Sprintf("-%.1f", rs.Float64()*10)
		default:
			num = fmt.Sprintf("%g", rs.Float64()*1e6)
		}
		sep := []string{" ", " ", " ", "  ", "\t", ""}[rs.IntN(6)]
		s := num + sep + units[rs.IntN(len(units))]
		add("parse_size", map[string]any{"case": fmt.Sprintf("grid %d", i), "in": s, "out": ParseSize(s)})
	}

	// --- NormalizeHash.
	hashes := []string{
		"RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AE", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "8D73C713CEF468641AD825C0356B3C4072B47804",
		"short", "zz73c713cef468641ad825c0356b3c4072b47804",
		"8d73c713cef468641ad825c0356b3c4072b47804", "rvz4oe6o6rugigwyexadk2z4ibzli6ae", "RvZ4oE6O6RUGIGWYEXADK2Z4IBZLI6AE",
		" 8d73c713cef468641ad825c0356b3c4072b47804 ", "\t8d73c713cef468641ad825c0356b3c4072b47804\n",
		"\u00a0RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AE\u00a0", "", "   ",
		"8d73c713cef468641ad825c0356b3c4072b4780", "8d73c713cef468641ad825c0356b3c4072b478041",
		"8d73c713 ef468641ad825c0356b3c4072b47804", "0x73c713cef468641ad825c0356b3c4072b47804",
		"RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6A", "RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AEA", "RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6A=",
		"RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6A1", "RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6A0", "RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6A8",
		"77777777777777777777777777777777", "d41d8cd98f00b204e9800998ecf8427e", "ABCDEFABCDEFABCDEFABCDEFABCDEFAB",
		"ÀBCDEFABCDEFABCDEFABCDEFABCDEFA", "8d73c713cef468641ad825c0356b3c4072b4780é",
		"I24UQRPGK4U2N5DOYSEVUIKQ52IPJOYA", "not-a-hash", "8D6BC4F3CEE8D4350E2C3B1B5A3C2D1E0F9A8B7C",
	}
	for _, h := range hashes {
		add("normalize_hash", map[string]any{"case": "edge " + h, "in": h, "out": NormalizeHash(h)})
	}
	rh := rand.New(rand.NewPCG(3, 4))
	mutate := func(s string) string {
		b := []byte(s)
		switch rh.IntN(4) {
		case 0:
			b[rh.IntN(len(b))] = "!gzZ019=-"[rh.IntN(9)]
		case 1:
			b = b[:len(b)-1]
		case 2:
			b = append(b, "a0A"[rh.IntN(3)])
		default:
			return " " + s + "\t"
		}
		return string(b)
	}
	var gridHashes []string
	for i := range 60 {
		raw := make([]byte, 20)
		for j := range raw {
			raw[j] = byte(rh.IntN(256))
		}
		var s string
		switch i % 5 {
		case 0:
			s = hex.EncodeToString(raw)
		case 1:
			s = strings.ToUpper(hex.EncodeToString(raw))
		case 2:
			s = base32.StdEncoding.EncodeToString(raw)
		case 3:
			s = strings.ToLower(base32.StdEncoding.EncodeToString(raw))
		default:
			s = mutate([]string{hex.EncodeToString(raw), base32.StdEncoding.EncodeToString(raw)}[rh.IntN(2)])
		}
		gridHashes = append(gridHashes, s)
		add("normalize_hash", map[string]any{"case": fmt.Sprintf("grid %d", i), "in": s, "out": NormalizeHash(s)})
	}

	// --- MagnetHash.
	const want = "8d73c713cef468641ad825c0356b3c4072b47804"
	const b32 = "RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AE"
	magnets := []string{
		"magnet:?xt=urn:btih:8d73c713cef468641ad825c0356b3c4072b47804&dn=x",
		"magnet:?xt=urn:btih:8D73C713CEF468641AD825C0356B3C4072B47804",
		"magnet:?xt=urn:btih:RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AE&tr=http%3A%2F%2Ft",
		"MAGNET:?xt=URN:BTIH:RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AE",
		"magnet:?dn=x&xt=urn:btmh:1220&xt=urn:btih:rvz4oe6o6rugigwyexadk2z4ibzli6ae",
		"", "http://x/?xt=urn:btih:" + want, "magnet:?dn=x", "magnet:?xt=urn:btih:abc", "magnet:?xt=urn:btih:%zz",
		// edges
		"Magnet:?xt=urn:btih:" + want, "magnet:xt=urn:btih:" + want, "magnet:?", "magnet:?xt=urn:btih:",
		"magnet:?xt=urn:btih:" + want + ";dn=x", "magnet:?dn=a;b&xt=urn:btih:" + want,
		"magnet:?xt=urn%3Abtih%3A" + want, "magnet:?xt=urn:btih:+" + want, "magnet:?xt=urn:btih:" + want + "+",
		"magnet:?xt=urn:btih:%20" + b32, "magnet:?XT=urn:btih:" + want, "magnet:?xt.1=urn:btih:" + want,
		"magnet:?xt=urn:btih:abc&xt=urn:btih:" + b32, "magnet:?xt=urn:btih:" + want + "&xt=urn:btih:" + strings.Repeat("0", 40),
		"magnet:?xt=urn:btih:" + want + "&dn=%zz", "magnet:?dn=%zz&xt=urn:btih:" + want,
		"magnet:?xt=urn:sha1:" + want, "magnet:?xt=urn:btih:" + want[:39], "magnet:?xt=URN:btih:" + b32 + "&xl=1447405604",
		" magnet:?xt=urn:btih:" + want, "magnet:?xt=urn:btih:" + want + "#frag", "magnet:?&&xt=urn:btih:" + want + "&&",
		"magnet:?xt=urn:btih:" + strings.ToUpper(b32[:16]) + strings.ToLower(b32[16:]),
	}
	for _, m := range magnets {
		add("magnet_hash", map[string]any{"case": "edge " + m, "in": m, "out": MagnetHash(m)})
	}
	for i, h := range gridHashes {
		m := "magnet:?xt=urn:btih:" + h
		if i%3 == 1 {
			m = "magnet:?dn=Show+" + fmt.Sprint(i) + "&tr=udp%3A%2F%2Ft%3A1&xt=urn:btih:" + h
		}
		add("magnet_hash", map[string]any{"case": fmt.Sprintf("grid %d", i), "in": m, "out": MagnetHash(m)})
	}

	// --- ParseRetryAfter.
	now := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	retry := []string{
		"", "30", "-5", "junk", "Thu, 01 Jan 2026 00:01:00 GMT", "Wed, 31 Dec 2025 00:00:00 GMT",
		"0", "+5", " 5", "5 ", "5.5", "1e3", "0x10", "007", "120", "121", "3600",
		"9223372036", "9223372037", "99999999999", "9223372036854775807", "9223372036854775808", "-9223372036854775808",
		"Thu, 01 Jan 2026 00:00:00 GMT", "Thu, 01 Jan 2026 00:00:00 UTC", "Thu, 01 Jan 2026 00:00:30 gmt",
		"Mon, 01 Jan 2026 00:01:00 GMT", "Thu, 1 Jan 2026 00:01:00 GMT", "Thursday, 01-Jan-26 00:02:00 GMT",
		"Thursday, 01-Jan-26 00:02:00 EST", "Thursday, 01-Jan-26 00:02:00 UTC", "Thu Jan  1 00:03:00 2026",
		"Thu Jan 1 00:03:00 2026", "Thu, 01 Jan 2026 00:01:00 +0000", "Thu, 01 Jan 2026 00:01:00 -0100",
		"Fri, 01 Jan 2027 00:00:00 GMT", "Thu, 01 Jan 2026 00:00:00.5 GMT", "Sat, 01 Jan 2000 00:00:00 GMT",
		"Thu, 01 Jan 2026 00:01:00 GMT ", " Thu, 01 Jan 2026 00:01:00 GMT",
	}
	for _, n := range []time.Time{now, time.Unix(1_800_000_000, 0).UTC()} {
		for _, v := range retry {
			add("retry_after", map[string]any{"case": fmt.Sprintf("edge %q at %d", v, n.Unix()), "in": v, "now_unix": n.Unix(),
				"out_ns": int64(ParseRetryAfter(v, n))})
		}
	}
	rr := rand.New(rand.NewPCG(5, 6))
	for i := range 40 {
		at := now.Add(time.Duration(rr.IntN(7200)-1800) * time.Second)
		var v string
		switch i % 4 {
		case 0:
			v = at.Format(time.RFC1123)
			v = strings.Replace(v, "UTC", "GMT", 1)
		case 1:
			v = at.Format(time.RFC850)
			v = strings.Replace(v, "UTC", "GMT", 1)
		case 2:
			v = at.Format(time.ANSIC)
		default:
			v = fmt.Sprint(rr.IntN(400) - 50)
		}
		add("retry_after", map[string]any{"case": fmt.Sprintf("grid %d", i), "in": v, "now_unix": now.Unix(),
			"out_ns": int64(ParseRetryAfter(v, now))})
	}

	// --- LooksLikeHTML.
	htmls := []string{
		"<!DOCTYPE html><html>", "  <html lang=en>", "<?xml?><rss/>", "{}", "",
		"<!doctype html>", "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\">", "<!DOCTYPEhtml>", "<!DOCTYPE  html>",
		"<HTML>", "<html", "<htm", "<HtMl>", "\n\t\r <html>", "\v\f<html>", "\u00a0<html>", "\u0085<html>", " <html>",
		"\ufeff<html>", "<?xml version=\"1.0\"?><!DOCTYPE html>", "<head><title>x</title></head>", "<body>", "text <html>",
		"<html>" + strings.Repeat(" ", 600), strings.Repeat(" ", 500) + "<html>", strings.Repeat(" ", 506) + "<html>",
		strings.Repeat(" ", 507) + "<html>", strings.Repeat(" ", 508) + "<html>", strings.Repeat(" ", 512) + "<html>",
		strings.Repeat("\n", 400) + "<!DOCTYPE html>", strings.Repeat(" ", 498) + "<!DOCTYPE html>",
		strings.Repeat(" ", 499) + "<!DOCTYPE html>", "<rss><html></rss>",
	}
	for i, h := range htmls {
		add("looks_like_html", map[string]any{"case": fmt.Sprintf("edge %d", i), "in": h, "out": LooksLikeHTML([]byte(h))})
	}
	for i, b := range [][]byte{{0xff, 0xfe, '<', 'h', 't', 'm', 'l', '>'}, append([]byte("<html>"), 0xff, 0xc3),
		append(bytes.Repeat([]byte(" "), 511), 0xc2, 0xa0, '<', 'h', 't', 'm', 'l')} {
		add("looks_like_html", soBody(map[string]any{"case": fmt.Sprintf("bytes %d", i), "out": LooksLikeHTML(b)}, "in", b))
	}

	// --- Limiter.
	start := time.Unix(1_700_000_000, 0).UTC()
	limiter := func(name string, interval time.Duration, steps ...soStep) {
		clk := &soClock{now: start}
		l := NewLimiter(clk, interval)
		var rows []map[string]any
		for _, s := range steps {
			row := map[string]any{"op": s.Op, "ns": s.Ns, "sleep_ns": nil, "error": ""}
			switch s.Op {
			case "wait", "wait_cancelled":
				ctx := context.Background()
				if s.Op == "wait_cancelled" {
					c, cancel := context.WithCancel(ctx)
					cancel()
					ctx = c
				}
				var asked time.Duration
				spy := &soSpy{clk: clk, asked: &asked}
				l.clock = spy
				err := l.Wait(ctx)
				l.clock = clk
				row["sleep_ns"] = int64(asked)
				if err != nil {
					row["error"] = err.Error()
				}
			case "delay":
				l.Delay(time.Duration(s.Ns))
			case "idle":
				clk.now = clk.now.Add(time.Duration(s.Ns))
			default:
				t.Fatalf("op %s", s.Op)
			}
			row["elapsed_ns"] = int64(clk.now.Sub(start))
			rows = append(rows, row)
		}
		add("limiter", map[string]any{"case": name, "start_unix": start.Unix(), "interval_ns": int64(interval), "steps": rows})
	}
	w := soStep{Op: "wait"}
	wc := soStep{Op: "wait_cancelled"}
	d := func(x time.Duration) soStep { return soStep{Op: "delay", Ns: int64(x)} }
	idle := func(x time.Duration) soStep { return soStep{Op: "idle", Ns: int64(x)} }
	rep := func(n int, s soStep) []soStep {
		var out []soStep
		for range n {
			out = append(out, s)
		}
		return out
	}
	limiter("never exceeds rate: 20 waits", 3*time.Second, rep(20, w)...)
	limiter("sequential spacing", 3*time.Second, rep(5, w)...)
	limiter("idle does not bank", 3*time.Second, w, idle(time.Minute), w, w)
	limiter("delay before the first wait", 3*time.Second, d(30*time.Second), w)
	limiter("cancelled wait still reserves its slot", 3*time.Second, w, wc, w)
	limiter("cancelled first wait", time.Hour, wc, w)
	limiter("delay shorter than the next slot", 3*time.Second, w, d(time.Second), w)
	limiter("delay longer than the next slot", 3*time.Second, w, d(20*time.Second), w, w)
	limiter("negative delay", 3*time.Second, w, d(-10*time.Second), w)
	limiter("delay after idling", 3*time.Second, w, idle(10*time.Second), d(2*time.Second), w)
	limiter("two delays keep the later", 3*time.Second, d(10*time.Second), d(5*time.Second), w, w)
	limiter("idle part of the interval", 3*time.Second, w, idle(time.Second), w, idle(5*time.Second), w)
	limiter("zero interval", 0, w, w, d(time.Second), w, w)
	limiter("negative interval", -time.Second, w, w, w)
	limiter("sub-second interval", 1500*time.Millisecond+7, w, w, idle(1), w)
	limiter("millisecond interval", time.Millisecond, w, w, w)
	rl := rand.New(rand.NewPCG(7, 8))
	for i := range 30 {
		interval := time.Duration(rl.IntN(10_000)) * time.Millisecond
		var steps []soStep
		for range 4 + rl.IntN(12) {
			switch k := rl.IntN(10); {
			case k < 6:
				steps = append(steps, w)
			case k < 7:
				steps = append(steps, wc)
			case k < 9:
				steps = append(steps, d(time.Duration(rl.IntN(40_000)-5_000)*time.Millisecond))
			default:
				steps = append(steps, idle(time.Duration(rl.IntN(20_000))*time.Millisecond))
			}
		}
		limiter(fmt.Sprintf("grid %d", i), interval, steps...)
	}

	// --- SharedLimiter (process-wide, real time: identity and the first interval only).
	type sc struct {
		key string
		iv  time.Duration
	}
	shared := func(name string, calls ...sc) {
		var got []*Limiter
		var cs, same, ivs []any
		for _, c := range calls {
			l := SharedLimiter(c.key, c.iv)
			idx := len(got)
			for j, g := range got {
				if g == l {
					idx = j
					break
				}
			}
			got = append(got, l)
			cs = append(cs, map[string]any{"key": c.key, "interval_ns": int64(c.iv)})
			same = append(same, idx)
			ivs = append(ivs, int64(l.interval))
		}
		add("shared_limiter", map[string]any{"case": name, "calls": cs, "same_as": same, "interval_ns": ivs})
	}
	shared("same key, first interval wins; another key is another limiter",
		sc{"oracle a", time.Second}, sc{"oracle a", time.Minute}, sc{"oracle b", time.Second}, sc{"oracle A", 2 * time.Second})
	shared("the nyaa key is per host", sc{"nyaa nyaa.si", 3 * time.Second}, sc{"nyaa nyaa.si", 5 * time.Second},
		sc{"nyaa other.example", 3 * time.Second})

	names := []string{"parse_size", "normalize_hash", "magnet_hash", "retry_after", "looks_like_html", "limiter", "shared_limiter"}
	soWrite(t, out, names, sec)
}

// soSpy records the wait Limiter.Wait asks of the clock and passes it on.
type soSpy struct {
	clk   *soClock
	asked *time.Duration
}

func (s *soSpy) Now() time.Time { return s.clk.Now() }

func (s *soSpy) Sleep(ctx context.Context, d time.Duration) error {
	*s.asked = d
	return s.clk.Sleep(ctx, d)
}
