// SPDX-License-Identifier: GPL-3.0-or-later

package subsplease

// Writes source_subsplease.json, the Go oracle for mimamori-desktop's port of
// internal/source/subsplease's pure parts (the source.json part that needs this package's
// unexported functions): New's option defaults and errors (resolution included), feedURL per
// resolution with its cache key, scheduleURL, parseFeed (the RSS item parsing) and
// parseSchedule on raw bodies, fromStore and isProtectionPage. The cases are every case of
// subsplease_test.go's parsing and URL tests, the fixtures in testdata/ (inlined),
// hand-written edges and a grid of random RSS items from math/rand/v2 PCG with fixed seeds.
// Search and Schedule over HTTP are in source_http.json.
//
// Run:
// ORACLE_OUT=/path/source_subsplease.json go test ./internal/source/subsplease -run TestWriteSubsPleaseOracle -count=1
//
// Shape: one object, each key a section, one row per line, every row has "case".
//   - new: {"case", "options": {"base_url", "resolution", "min_interval_ns", "cache_ttl_ns",
//     "max_retries", "backoff_ns", "user_agent"}, "error", "resolved": null or the same keys
//     after the defaults, base_url as the parsed base's String()}. A test clock is given.
//   - feed_url: {"case", "base_url", "resolution", "url", "cache_key", "schedule_url"}
//   - parse_feed: {"case", "body" or "body_b64" (not UTF-8), "error", "releases": [release]}
//     with release {"source", "info_hash", "title", "link", "view_url", "category", "size",
//     "seeders", "leechers", "downloads", "trusted", "remake", "pub_date" (RFC 3339 UTC or
//     null), "pub_unix" (or null)}; releases is [] on an error.
//   - parse_schedule: {"case", "body", "error", "entries": [{"title", "page", "weekday"
//     (0 Sunday .. 6 Saturday), "time"}]}; entries is [] on an error or when there are none.
//   - from_store: {"case", "stored": store release {"info_hash", "source", "title", "link",
//     "view_url", "size", "seeders", "leechers", "trusted", "remake", "pub_date", "pub_unix"},
//     "release": release}
//   - protection_page: {"case", "body", "out"}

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

	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/store"
)

type spClock struct{ now time.Time }

func (c *spClock) Now() time.Time { return c.now }
func (c *spClock) Sleep(ctx context.Context, d time.Duration) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if d > 0 {
		c.now = c.now.Add(d)
	}
	return nil
}

func spWrite(t *testing.T, path string, names []string, sections map[string][]any) {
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

func spBody(row map[string]any, key string, b []byte) map[string]any {
	if utf8.Valid(b) {
		row[key] = string(b)
	} else {
		row[key+"_b64"] = base64.StdEncoding.EncodeToString(b)
	}
	return row
}

func spTime(t time.Time) (any, any) {
	if t.IsZero() {
		return nil, nil
	}
	return t.UTC().Format(time.RFC3339), t.Unix()
}

func spRelease(r source.Release) map[string]any {
	pd, pu := spTime(r.PubDate)
	return map[string]any{"source": r.Source, "info_hash": r.InfoHash, "title": r.Title, "link": r.Link, "view_url": r.ViewURL,
		"category": r.Category, "size": r.Size, "seeders": r.Seeders, "leechers": r.Leechers, "downloads": r.Downloads,
		"trusted": r.Trusted, "remake": r.Remake, "pub_date": pd, "pub_unix": pu}
}

func spStored(r store.Release) map[string]any {
	var pd, pu any
	if r.PubDate != nil {
		pd, pu = r.PubDate.UTC().Format(time.RFC3339), r.PubDate.Unix()
	}
	return map[string]any{"info_hash": r.InfoHash, "source": r.Source, "title": r.Title, "link": r.Link, "view_url": r.ViewURL,
		"size": r.Size, "seeders": r.Seeders, "leechers": r.Leechers, "trusted": r.Trusted, "remake": r.Remake,
		"pub_date": pd, "pub_unix": pu}
}

const spNS = `<rss version="2.0" xmlns:subsplease="https://subsplease.org/rss"><channel><title>SubsPlease RSS</title>`

func TestWriteSubsPleaseOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	time.Local = time.UTC
	sec := map[string][]any{}
	add := func(s string, row map[string]any) { sec[s] = append(sec[s], row) }
	clk := &spClock{now: time.Unix(1_700_000_000, 0)}

	// --- New.
	newCase := func(name string, o Options) {
		o.Clock = clk
		opts := map[string]any{"base_url": o.BaseURL, "resolution": o.Resolution, "min_interval_ns": int64(o.MinInterval),
			"cache_ttl_ns": int64(o.CacheTTL), "max_retries": o.MaxRetries, "backoff_ns": int64(o.Backoff), "user_agent": o.UserAgent}
		c, err := New(o)
		row := map[string]any{"case": name, "options": opts, "error": "", "resolved": nil}
		if err != nil {
			row["error"] = err.Error()
		} else {
			row["resolved"] = map[string]any{"base_url": c.base.String(), "resolution": c.opts.Resolution,
				"min_interval_ns": int64(c.opts.MinInterval), "cache_ttl_ns": int64(c.opts.CacheTTL), "max_retries": c.opts.MaxRetries,
				"backoff_ns": int64(c.opts.Backoff), "user_agent": c.opts.UserAgent}
		}
		add("new", row)
	}
	newCase("all defaults", Options{})
	newCase("everything set", Options{BaseURL: "http://127.0.0.1:8080", Resolution: "720", MinInterval: time.Second,
		CacheTTL: time.Minute, MaxRetries: 5, Backoff: 2 * time.Second, UserAgent: "test-agent/1"})
	newCase("negative values", Options{MinInterval: -1, CacheTTL: -1, MaxRetries: -1, Backoff: -1})
	for _, r := range []string{"480", "720", "1080", "4k", "1080p", " 720", "360", "0"} {
		newCase("resolution "+r, Options{Resolution: r})
	}
	newCase("bad resolution and bad base: the base is checked first", Options{BaseURL: "ftp://x", Resolution: "4k"})
	for _, b := range []string{"not a url", "ftp://x", "https://", "//host", "http://[::1", "%zz", "HTTPS://SUBSPLEASE.ORG",
		"http://example.test/", "https://subsplease.org///", "https://subsplease.org/sub/", "https://subsplease.org/?q=1",
		"https://u:p@subsplease.org", "subsplease.org", "Http://x", "ws://x", "https://subsplease.org/a%20b"} {
		newCase("base "+b, Options{BaseURL: b})
	}

	// --- feedURL, cache key and scheduleURL.
	for _, b := range []string{"http://example.test/", "https://subsplease.org", "http://127.0.0.1:8080", "https://example.test/sp/",
		"https://example.test/?x=1", "https://example.test/#frag", "https://example.test/a%20b"} {
		for _, r := range []string{"", "480", "720", "1080"} {
			c, err := New(Options{BaseURL: b, Resolution: r, Clock: clk})
			if err != nil {
				t.Fatal(err)
			}
			u := c.feedURL()
			add("feed_url", map[string]any{"case": fmt.Sprintf("%s resolution %q", b, r), "base_url": b, "resolution": r,
				"url": u, "cache_key": cacheKey(u), "schedule_url": c.scheduleURL()})
		}
	}

	// --- parseFeed.
	feed := func(name string, body []byte) {
		rels, err := parseFeed(body)
		row := map[string]any{"case": name, "error": "", "releases": []any{}}
		for _, r := range rels {
			row["releases"] = append(row["releases"].([]any), spRelease(r))
		}
		if err != nil {
			row["error"] = err.Error()
		}
		add("parse_feed", spBody(row, "body", body))
	}
	for _, f := range []string{"latest.xml", "edge.xml", "empty.xml", "ddos-challenge.html"} {
		feed("fixture "+f, fixture(t, f))
	}
	const g = "RVZ4OE6O6RUGIGWYEXADK2Z4IBZLI6AE"
	const hx = "8d73c713cef468641ad825c0356b3c4072b47804"
	item := func(inner string) string { return "<item>" + inner + "</item>" }
	doc := func(items ...string) []byte { return []byte(spNS + strings.Join(items, "\n") + "</channel></rss>") }
	full := func(title, link, guid, date, size string) string {
		return item("<title>" + title + "</title><link>" + link + "</link><guid isPermaLink=\"false\">" + guid + "</guid><pubDate>" +
			date + "</pubDate><subsplease:size>" + size + "</subsplease:size>")
	}
	const tl, lk, dt = "[SubsPlease] Show - 01 (1080p) [AAAAAAAA].mkv", "https://nyaa.si/view/1/torrent", "Sat, 24 Oct 2026 09:02:06 +0000"
	edges := []struct {
		name string
		body []byte
	}{
		{"subsplease_test: garbage", []byte("not xml <")},
		{"empty body", []byte("")},
		{"self-closed rss", []byte("<rss/>")},
		{"trailing garbage after the root", append(doc(full(tl, lk, g, dt, "1 GiB")), "<<<"...)},
		{"base32 guid lower case", doc(full(tl, lk, strings.ToLower(g), dt, "1 GiB"))},
		{"hex guid upper case", doc(full(tl, lk, strings.ToUpper(hx), dt, "1 GiB"))},
		{"guid padded", doc(full(tl, lk, "  "+g+"\n", dt, "1 GiB"))},
		{"bad guid, magnet link with the hash", doc(full(tl, "magnet:?xt=urn:btih:"+hx+"&amp;dn=x", "nope", dt, "1 GiB"))},
		{"bad guid, http link", doc(full(tl, lk, "nope", dt, "1 GiB"))},
		{"guid wins over the magnet's hash", doc(full(tl, "magnet:?xt=urn:btih:"+strings.Repeat("1", 40), g, dt, "1 GiB"))},
		{"magnet with a semicolon", doc(full(tl, "magnet:?xt=urn:btih:"+hx+";dn=x", "", dt, "1 GiB"))},
		{"duplicate hash keeps the first", doc(full("first", lk, g, dt, "1 GiB"), full("second", lk, strings.ToLower(g), dt, "2 GiB"))},
		{"duplicate hash after a skipped item", doc(full("", lk, g, dt, "1 GiB"), full("kept", lk, g, dt, "2 GiB"))},
		{"hex and base32 of the same hash", doc(full("hex", lk, hx, dt, "1 GiB"), full("b32", lk, g, dt, "2 GiB"))},
		{"empty title skipped", doc(full("   ", lk, g, dt, "1 GiB"))},
		{"title trimmed", doc(full("\n  [SubsPlease] T  \t", lk, g, dt, "1 GiB"))},
		{"no link skipped", doc(item("<title>t</title><guid>" + g + "</guid>"))},
		{"relative link skipped", doc(full(tl, "/view/1/torrent", g, dt, "1 GiB"))},
		{"ftp link skipped", doc(full(tl, "ftp://nyaa.si/1", g, dt, "1 GiB"))},
		{"HTTPS upper case skipped", doc(full(tl, "HTTPS://nyaa.si/view/1/torrent", g, dt, "1 GiB"))},
		{"Magnet upper case: link skipped after the hash", doc(full(tl, "Magnet:?xt=urn:btih:"+hx, "", dt, "1 GiB"))},
		{"http link", doc(full(tl, "http://nyaa.si/view/1/torrent", g, dt, "1 GiB"))},
		{"link padded", doc(full(tl, "  "+lk+"  ", g, dt, "1 GiB"))},
		{"link without /torrent", doc(full(tl, "https://nyaa.si/download/1.torrent", g, dt, "1 GiB"))},
		{"link ending /torrent/", doc(full(tl, "https://nyaa.si/view/1/torrent/", g, dt, "1 GiB"))},
		{"link that is only /torrent", doc(full(tl, "https:///torrent", g, dt, "1 GiB"))},
		{"link with entities", doc(full(tl, "https://nyaa.si/view/1/torrent?a=1&amp;b=2", g, dt, "1 GiB"))},
		{"size odd", doc(full(tl, lk, g, dt, "700.5 MiB"), full("t2", lk, hx, dt, " 1.35 GiB "), full("t3", lk, strings.Repeat("2", 40), dt, "big"))},
		{"date RFC1123 with GMT is not read", doc(full(tl, lk, g, "Sat, 24 Oct 2026 09:02:06 GMT", "1 GiB"))},
		{"date padded", doc(full(tl, lk, g, "  "+dt+" ", "1 GiB"))},
		{"date +0900", doc(full(tl, lk, g, "Sat, 24 Oct 2026 18:02:06 +0900", "1 GiB"))},
		{"date single-digit day", doc(full(tl, lk, g, "Sat, 4 Oct 2026 09:02:06 +0000", "1 GiB"))},
		{"date wrong weekday", doc(full(tl, lk, g, "Mon, 24 Oct 2026 09:02:06 +0000", "1 GiB"))},
		{"date fractional seconds", doc(full(tl, lk, g, "Sat, 24 Oct 2026 09:02:06.5 +0000", "1 GiB"))},
		{"date zero time", doc(full(tl, lk, g, "Mon, 01 Jan 0001 00:00:00 +0000", "1 GiB"))},
		{"size without namespace", []byte(`<rss><channel><item><title>t</title><link>` + lk + `</link><guid>` + g + `</guid><size>1 GiB</size></item></channel></rss>`)},
		{"size in nyaa namespace", []byte(`<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa"><channel><item><title>t</title><link>` + lk + `</link><guid>` + g + `</guid><nyaa:size>1 GiB</nyaa:size></item></channel></rss>`)},
		{"unknown entity", doc(full("a&nbsp;b", lk, g, dt, "1 GiB"))},
		{"iso-8859-1 declared", append([]byte(`<?xml version="1.0" encoding="ISO-8859-1"?>`), doc(full(tl, lk, g, dt, "1 GiB"))...)},
		{"invalid utf-8", doc(full("caf\xe9", lk, g, dt, "1 GiB"))},
	}
	for _, e := range edges {
		feed(e.name, e.body)
	}
	rg := rand.New(rand.NewPCG(21, 22))
	pick := func(xs ...string) string { return xs[rg.IntN(len(xs))] }
	base := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	for i := range 60 {
		var items []string
		var prev string
		for j := range 1 + rg.IntN(6) {
			raw := make([]byte, 20)
			for k := range raw {
				raw[k] = byte(rg.IntN(256))
			}
			h, b := hex.EncodeToString(raw), base32.StdEncoding.EncodeToString(raw)
			guid := pick(b, b, strings.ToLower(b), h, strings.ToUpper(h), "", "bad", b[:31], prev)
			prev = guid
			id := 2000000 + i*10 + j
			link := pick(fmt.Sprintf("https://nyaa.si/view/%d/torrent", id), fmt.Sprintf("https://nyaa.si/view/%d/torrent", id),
				"magnet:?xt=urn:btih:"+pick(h, b, "x")+"&amp;dn=x", fmt.Sprintf("http://nyaa.si/download/%d.torrent", id), "", "/rel")
			at := base.Add(time.Duration(rg.IntN(400*24*3600)) * time.Second)
			date := pick(at.Format(time.RFC1123Z), at.Format(time.RFC1123Z), at.Format(time.RFC1123), at.Format(time.RFC3339), "")
			size := pick(fmt.Sprintf("%.2f GiB", rg.Float64()*3), fmt.Sprintf("%d MiB", rg.IntN(2000)), "", "1.0 parsec")
			title := pick(fmt.Sprintf("[SubsPlease] Show %d - %02d (1080p) [%08X].mkv", i, j, rg.Uint32()), " ", "", "A &amp; B")
			var parts []string
			for _, p := range [][2]string{{"title", title}, {"link", link}, {"guid", guid}, {"pubDate", date}, {"subsplease:size", size}} {
				if rg.IntN(6) != 0 {
					parts = append(parts, "<"+p[0]+">"+p[1]+"</"+p[0]+">")
				}
			}
			items = append(items, item(strings.Join(parts, "")))
		}
		feed(fmt.Sprintf("grid %d", i), doc(items...))
	}

	// --- parseSchedule.
	sched := func(name, body string) {
		es, err := parseSchedule([]byte(body))
		row := map[string]any{"case": name, "body": body, "error": "", "entries": []any{}}
		if err != nil {
			row["error"] = err.Error()
		}
		for _, e := range es {
			row["entries"] = append(row["entries"].([]any), map[string]any{"title": e.Title, "page": e.Page, "weekday": int(e.Weekday), "time": e.Time})
		}
		add("parse_schedule", row)
	}
	sched("fixture schedule.json", string(fixture(t, "schedule.json")))
	for _, s := range []struct{ name, body string }{
		{"subsplease_test: no schedule", `{"tz":"UTC"}`},
		{"schedule null", `{"schedule":null}`},
		{"schedule empty", `{"schedule":{}}`},
		{"schedule an array", `{"schedule":[]}`},
		{"schedule a string", `{"schedule":"x"}`},
		{"not json", `not json`},
		{"empty body", ``},
		{"html", `<!DOCTYPE html><html></html>`},
		{"json null", `null`},
		{"trailing data", `{"schedule":{}} x`},
		{"all days in order", `{"schedule":{"Saturday":[{"title":"Sa","page":"sa","time":"23:59"}],"Sunday":[{"title":"Su","page":"su","time":"00:00"}],"Wednesday":[{"title":"We","page":"we","time":"12:00"},{"title":"We2","page":"we2","time":"11:00"}]}}`},
		{"unknown day ignored", `{"schedule":{"Funday":[{"title":"F","page":"f","time":"1"}],"monday":[{"title":"m","page":"m","time":"1"}],"Monday":[{"title":"M","page":"m","time":"01:00"}]}}`},
		{"missing and extra fields", `{"schedule":{"Tuesday":[{"title":"T"},{"page":"p","time":"x","image_url":"/i.jpg","aired":true}]}}`},
		{"wrong field type", `{"schedule":{"Tuesday":[{"title":5,"page":"p","time":"x"}]}}`},
		{"day not a list", `{"schedule":{"Tuesday":{"title":"T"}}}`},
		{"day null", `{"schedule":{"Tuesday":null,"Friday":[{"title":"F","page":"f","time":"10:00"}]}}`},
		{"case-insensitive keys", `{"schedule":{"Monday":[{"Title":"M","PAGE":"m","Time":"02:00"}]}}`},
		{"duplicate day keeps the last", `{"schedule":{"Monday":[{"title":"A"}],"Monday":[{"title":"B"}]}}`},
		{"unicode and escapes", `{"schedule":{"Thursday":[{"title":"Sōsō の \"x\"","page":"s\/o","time":"9:5"}]}}`},
		{"invalid utf-8 escape", `{"schedule":{"Thursday":[{"title":"\ud800","page":"p","time":"t"}]}}`},
	} {
		sched(s.name, s.body)
	}

	// --- fromStore.
	pub := time.Date(2026, 10, 24, 9, 2, 6, 0, time.UTC)
	for _, s := range []struct {
		name string
		r    store.Release
	}{
		{"nyaa row with everything", store.Release{InfoHash: hx, Source: "nyaa", Title: "nyaa copy", Link: "https://nyaa.si/download/1.torrent",
			ViewURL: "https://nyaa.si/view/1", Size: 1 << 30, Seeders: 42, Leechers: 3, Trusted: true, Remake: true, PubDate: &pub,
			FirstSeen: pub, LastSeen: pub}},
		{"no pub date", store.Release{InfoHash: hx, Source: "animetosho", Title: "t"}},
		{"zero row", store.Release{}},
	} {
		add("from_store", map[string]any{"case": s.name, "stored": spStored(s.r), "release": spRelease(fromStore(s.r))})
	}

	// --- isProtectionPage.
	for _, p := range []struct{ name, body string }{
		{"fixture ddos-challenge.html", string(fixture(t, "ddos-challenge.html"))},
		{"fixture latest.xml", string(fixture(t, "latest.xml"))},
		{"html without a marker", "<html><body>502</body></html>"},
		{"marker just a moment", "<!doctype html>Just a moment"},
	} {
		add("protection_page", map[string]any{"case": p.name, "body": p.body, "out": isProtectionPage([]byte(p.body))})
	}

	spWrite(t, out, []string{"new", "feed_url", "parse_feed", "parse_schedule", "from_store", "protection_page"}, sec)
}
