// SPDX-License-Identifier: GPL-3.0-or-later

package nyaa

// Writes source_nyaa.json, the Go oracle for mimamori-desktop's port of internal/source/nyaa's
// pure parts (the source.json part that needs this package's unexported functions): New's
// option defaults and errors, searchURL with its cache key, parseFeed (the RSS item parsing)
// on raw bodies, parseDate, atoi and isProtectionPage. The cases are every case of
// nyaa_test.go's parsing and URL tests, the fixtures in testdata/ (inlined), hand-written
// edges and a grid of random RSS items from math/rand/v2 PCG with fixed seeds. Search over
// HTTP is in source_http.json.
//
// Run (time.Local is pinned to UTC inside the test: time.Parse reads a zone abbreviation
// such as "EST" in a pubDate against the local zone):
// ORACLE_OUT=/path/source_nyaa.json go test ./internal/source/nyaa -run TestWriteNyaaOracle -count=1
//
// Shape: one object, each key a section, one row per line, every row has "case".
//   - new: {"case", "options": {"base_url", "min_interval_ns", "cache_ttl_ns", "max_retries",
//     "backoff_ns", "user_agent"}, "error", "resolved": null or the same keys after the
//     defaults, base_url as the parsed base's String()}. A test clock is always given.
//   - search_url: {"case", "base_url", "query": {"text", "category", "filter", "user",
//     "season", "episode"}, "url", "cache_key"}
//   - parse_feed: {"case", "body" or "body_b64" (not UTF-8), "error", "releases": [release]}
//     with release {"source", "info_hash", "title", "link", "view_url", "category", "size",
//     "seeders", "leechers", "downloads", "trusted", "remake", "pub_date" (RFC 3339 UTC or
//     null), "pub_unix" (or null)}; releases is [] on an error.
//   - parse_date: {"case", "in", "pub_date", "pub_unix"}
//   - atoi: {"case", "in", "out"}
//   - protection_page: {"case", "body", "out"}

import (
	"bytes"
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
)

func noWrite(t *testing.T, path string, names []string, sections map[string][]any) {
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

func noBody(row map[string]any, key string, b []byte) map[string]any {
	if utf8.Valid(b) {
		row[key] = string(b)
	} else {
		row[key+"_b64"] = base64.StdEncoding.EncodeToString(b)
	}
	return row
}

func noTime(t time.Time) (any, any) {
	if t.IsZero() {
		return nil, nil
	}
	return t.UTC().Format(time.RFC3339), t.Unix()
}

func noRelease(r source.Release) map[string]any {
	pd, pu := noTime(r.PubDate)
	return map[string]any{"source": r.Source, "info_hash": r.InfoHash, "title": r.Title, "link": r.Link, "view_url": r.ViewURL,
		"category": r.Category, "size": r.Size, "seeders": r.Seeders, "leechers": r.Leechers, "downloads": r.Downloads,
		"trusted": r.Trusted, "remake": r.Remake, "pub_date": pd, "pub_unix": pu}
}

func noReleases(rels []source.Release) []any {
	out := []any{}
	for _, r := range rels {
		out = append(out, noRelease(r))
	}
	return out
}

const noNS = `<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa" version="2.0"><channel>`

func TestWriteNyaaOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	time.Local = time.UTC
	sec := map[string][]any{}
	add := func(s string, row map[string]any) { sec[s] = append(sec[s], row) }

	// --- New.
	newCase := func(name string, o Options) {
		o.Clock = newFakeClock()
		opts := map[string]any{"base_url": o.BaseURL, "min_interval_ns": int64(o.MinInterval), "cache_ttl_ns": int64(o.CacheTTL),
			"max_retries": o.MaxRetries, "backoff_ns": int64(o.Backoff), "user_agent": o.UserAgent}
		c, err := New(o)
		row := map[string]any{"case": name, "options": opts, "error": "", "resolved": nil}
		if err != nil {
			row["error"] = err.Error()
		} else {
			row["resolved"] = map[string]any{"base_url": c.base.String(), "min_interval_ns": int64(c.opts.MinInterval),
				"cache_ttl_ns": int64(c.opts.CacheTTL), "max_retries": c.opts.MaxRetries, "backoff_ns": int64(c.opts.Backoff),
				"user_agent": c.opts.UserAgent}
		}
		add("new", row)
	}
	newCase("all defaults", Options{})
	newCase("everything set", Options{BaseURL: "http://127.0.0.1:8080", MinInterval: time.Second, CacheTTL: time.Minute,
		MaxRetries: 5, Backoff: 2 * time.Second, UserAgent: "test-agent/1"})
	newCase("negative values", Options{MinInterval: -1, CacheTTL: -1, MaxRetries: -1, Backoff: -1})
	newCase("one nanosecond each", Options{MinInterval: 1, CacheTTL: 1, MaxRetries: 1, Backoff: 1})
	for _, b := range []string{"not a url", "ftp://x", "https://", "//host", "http://[::1", "%zz", "https://nyaa.si///",
		"HTTPS://NYAA.SI", "http://host:99999", "mailto:x@y", "https://nyaa.si/sub/", "https://nyaa.si/?q=1", "https://nyaa.si/#f",
		"https://u:p@nyaa.si", "nyaa.si", "http://nyaa.si:8080/", " https://nyaa.si", "https://nyaa.si/a%20b", "http://[::1]:9/",
		"https://xn--nyaa.si", "https://nyää.si", "/", "http:/nyaa.si"} {
		newCase("base "+b, Options{BaseURL: b})
	}

	// --- searchURL and the cache key.
	type q = source.Query
	queries := []struct {
		name string
		q    q
	}{
		{"empty", q{}},
		{"nyaa_test: everything", q{Text: "frieren 1080p", Category: "1_2", Filter: 2, User: "subsplease"}},
		{"nyaa_test: text only", q{Text: "x"}},
		{"category", q{Category: "1_2"}},
		{"category 0_0", q{Category: "0_0"}},
		{"category odd", q{Category: "a&b=c"}},
		{"filter 1", q{Filter: 1}},
		{"filter negative", q{Filter: -1}},
		{"filter large", q{Filter: 99}},
		{"user only", q{User: "subsplease"}},
		{"user with a space", q{User: "Erai raws"}},
		{"season and episode are ignored", q{Text: "x", Season: 2, Episode: 5}},
		{"spaces", q{Text: "  sousou no  frieren  "}},
		{"reserved", q{Text: "a&b=c?d#e/f+g%h;i,j:k@l$m!n'o(p)q*r~s"}},
		{"quotes", q{Text: `"exact" 'single'`}},
		{"unicode", q{Text: "葬送のフリーレン Café ü"}},
		{"emoji", q{Text: "🎌 test"}},
		{"control", q{Text: "tab\there\nnewline\x00nul"}},
		{"brackets", q{Text: "[SubsPlease] (1080p) {x} <y> |z| ^ `"}},
		{"percent", q{Text: "100% %20 %zz"}},
		{"plus", q{Text: "a+b c"}},
		{"user unicode", q{Text: "x", User: "ユーザー"}},
		{"invalid utf-8", q{Text: "a\xffb"}},
	}
	bases := []string{"https://nyaa.si", "https://nyaa.si/", "http://127.0.0.1:8080", "https://example.test/nyaa/",
		"https://example.test/nyaa///", "https://example.test/?x=1", "https://example.test/#frag", "https://u:p@example.test",
		"https://EXAMPLE.test", "https://example.test/a%20b", "https://example.test/ü", "ftp://x"}
	for _, b := range bases {
		c, err := New(Options{BaseURL: b, Clock: newFakeClock()})
		if err != nil {
			t.Fatal(err)
		}
		list := queries
		if b != "https://nyaa.si" {
			list = queries[:3]
		}
		for _, x := range list {
			u := c.searchURL(x.q)
			add("search_url", map[string]any{"case": b + " " + x.name, "base_url": b,
				"query": map[string]any{"text": x.q.Text, "category": x.q.Category, "filter": x.q.Filter, "user": x.q.User,
					"season": x.q.Season, "episode": x.q.Episode},
				"url": u, "cache_key": cacheKey(u)})
		}
	}

	// --- parseFeed.
	feed := func(name string, body []byte) {
		rels, err := parseFeed(body)
		row := map[string]any{"case": name, "error": "", "releases": noReleases(rels)}
		if err != nil {
			row["error"] = err.Error()
		}
		add("parse_feed", noBody(row, "body", body))
	}
	for _, f := range []string{"search.xml", "empty.xml", "error.html", "ddos-challenge.html"} {
		feed("fixture "+f, fixture(t, f))
	}
	feed("nyaa_test: flags", []byte(noNS+`
<item><title>a</title><nyaa:infoHash>ABCDEF</nyaa:infoHash><nyaa:trusted>No</nyaa:trusted><nyaa:remake>Yes</nyaa:remake><nyaa:size>512 MiB</nyaa:size></item>
<item><title>no hash</title></item></channel></rss>`))
	item := func(inner string) []byte { return []byte(noNS + "<item>" + inner + "</item></channel></rss>") }
	const h = "<nyaa:infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</nyaa:infoHash>"
	edges := []struct{ name, body string }{
		{"garbage", "not xml <"},
		{"empty body", ""},
		{"whitespace", " \n\t "},
		{"json", `{"items":[]}`},
		{"self-closed rss", "<rss/>"},
		{"no channel", `<rss><item><title>x</title></item></rss>`},
		{"another root", `<feed><channel><item><infoHash>ab</infoHash></item></channel></feed>`},
		{"unclosed", noNS + "<item><title>x</title>" + h},
		{"trailing garbage after the root", string(item("<title>t</title>"+h)) + "<<<garbage"},
		{"two documents", string(item("<title>one</title>"+h)) + string(item("<title>two</title>"+h))},
		{"byte order mark", "\ufeff" + string(item("<title>bom</title>"+h))},
		{"xml declaration utf-8", `<?xml version="1.0" encoding="UTF-8"?>` + string(item("<title>decl</title>"+h))},
		{"xml declaration iso-8859-1", `<?xml version="1.0" encoding="ISO-8859-1"?>` + string(item("<title>latin</title>"+h))},
		{"doctype and comment", `<!DOCTYPE rss><!-- c -->` + string(item("<title>dt</title><!-- c -->"+h))},
		{"hash whitespace and case", string(item(`<title>t</title><nyaa:infoHash>  BC25231F657D115E61E68D0E124D3FF5EC101F69 </nyaa:infoHash>`))},
		{"hash not hex is kept", string(item(`<title>t</title><nyaa:infoHash>Not A Hash</nyaa:infoHash>`))},
		{"hash empty element", string(item(`<title>t</title><nyaa:infoHash></nyaa:infoHash>`))},
		{"hash only whitespace", string(item(`<title>t</title><nyaa:infoHash> </nyaa:infoHash>`))},
		{"hash without namespace", `<rss><channel><item><title>t</title><infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</infoHash></item></channel></rss>`},
		{"hash in another namespace", `<rss xmlns:x="https://example.test/ns"><channel><item><title>t</title><x:infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</x:infoHash></item></channel></rss>`},
		{"default namespace", `<rss xmlns="https://nyaa.si/xmlns/nyaa"><channel><item><title>t</title><infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</infoHash><seeders>3</seeders></item></channel></rss>`},
		{"namespace with another prefix", `<rss xmlns:n="https://nyaa.si/xmlns/nyaa"><channel><item><title>t</title><n:infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</n:infoHash><n:seeders>4</n:seeders></item></channel></rss>`},
		{"undeclared prefix", `<rss><channel><item><title>t</title><nyaa:infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</nyaa:infoHash></item></channel></rss>`},
		{"title in another namespace overrides", string(item(`<title>plain</title><media:title xmlns:media="http://search.yahoo.com/mrss/">media</media:title>` + h))},
		{"title twice", string(item(`<title>first</title><title>second</title>` + h))},
		{"seeders twice", string(item(`<title>t</title><nyaa:seeders>1</nyaa:seeders><nyaa:seeders>2</nyaa:seeders>` + h))},
		{"title cdata and entities", string(item(`<title><![CDATA[A & B <c>]]> &amp; &lt;d&gt; &#34;e&#34; &#x41;</title>` + h))},
		{"title with nested element", string(item(`<title>a<b>bold</b>c</title>` + h))},
		{"unknown entity", string(item(`<title>a&nbsp;b</title>` + h))},
		{"bare ampersand", string(item(`<title>a & b</title>` + h))},
		{"title whitespace", string(item("<title>\n\t  spaced  title \r\n</title>" + h))},
		{"empty title kept", string(item(`<title></title>` + h))},
		{"no title kept", string(item(h))},
		{"link and guid trimmed", string(item(`<title>t</title><link> https://nyaa.si/download/1.torrent </link><guid isPermaLink="true"> https://nyaa.si/view/1 </guid>` + h))},
		{"numbers odd", string(item(`<title>t</title><nyaa:seeders>-5</nyaa:seeders><nyaa:leechers>+7</nyaa:leechers><nyaa:downloads> 12 </nyaa:downloads>` + h))},
		{"numbers bad", string(item(`<title>t</title><nyaa:seeders>1,000</nyaa:seeders><nyaa:leechers>1e3</nyaa:leechers><nyaa:downloads>12.0</nyaa:downloads>` + h))},
		{"numbers overflow", string(item(`<title>t</title><nyaa:seeders>99999999999999999999</nyaa:seeders><nyaa:leechers>-99999999999999999999</nyaa:leechers><nyaa:downloads>9223372036854775807</nyaa:downloads>` + h))},
		{"flags", string(item(`<title>t</title><nyaa:trusted> YES </nyaa:trusted><nyaa:remake>yes</nyaa:remake>` + h))},
		{"flags not yes", string(item(`<title>t</title><nyaa:trusted>true</nyaa:trusted><nyaa:remake>1</nyaa:remake>` + h))},
		{"category trimmed", string(item(`<title>t</title><nyaa:categoryId> 1_2 </nyaa:categoryId>` + h))},
		{"size variants", string(item(`<title>t</title><nyaa:size> 1.5 GiB </nyaa:size>` + h))},
		{"item outside channel", `<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa"><item><title>t</title>` + h + `</item><channel></channel></rss>`},
		{"two channels", noNS + `<item><title>a</title>` + h + `</item></channel><channel><item><title>b</title>` + h + `</item></channel></rss>`},
		{"duplicate hashes are kept", noNS + `<item><title>a</title>` + h + `</item><item><title>b</title>` + h + `</item></channel></rss>`},
		{"element with attributes", string(item(`<title lang="en">t</title><nyaa:size unit="x">1 MiB</nyaa:size>` + h))},
		{"mismatched tag", noNS + "<item><title>t</titel></item></channel></rss>"},
		{"html error page", "<!DOCTYPE html><html><body><p>Error</p></body></html>"},
		{"html with item path", "<html><channel><item><title>t</title>" + h + "</item></channel></html>"},
	}
	for _, e := range edges {
		feed(e.name, []byte(e.body))
	}
	feed("invalid utf-8 in a title", item("<title>a\xffb</title>"+h))
	feed("latin-1 bytes without a declaration", item("<title>caf\xe9</title>"+h))
	dates := []string{
		"Fri, 29 May 2026 17:05:37 -0000", "Fri, 29 May 2026 17:05:37 +0000", "Fri, 29 May 2026 17:05:37 +0900",
		"Fri, 29 May 2026 17:05:37 -0530", "Fri, 29 May 2026 17:05:37 GMT", "Fri, 29 May 2026 17:05:37 UTC",
		"Fri, 29 May 2026 17:05:37 EST", "Fri, 29 May 2026 17:05:37 JST", "Fri, 29 May 2026 17:05:37 Z",
		"Fri, 9 May 2026 17:05:37 +0000", "Fri, 09 May 2026 7:05:37 +0000", "Mon, 29 May 2026 17:05:37 +0000",
		"Xyz, 29 May 2026 17:05:37 +0000", "29 May 2026 17:05:37 +0000", "Fri, 29 May 2026 17:05:37",
		"Fri, 29 may 2026 17:05:37 +0000", "fri, 29 MAY 2026 17:05:37 +0000", "Fri, 29 May 26 17:05:37 +0000",
		"Fri, 30 Feb 2026 17:05:37 +0000", "Fri, 29 May 2026 24:00:00 +0000", "Fri, 29 May 2026 23:59:60 +0000",
		"Mon, 01 Jan 0001 00:00:00 +0000", "Mon, 01 Jan 0001 00:00:00 +0100", "Mon, 01 Jan 0001 00:30:00 -0100",
		"Fri, 31 Dec 9999 23:59:59 -2359", "Fri, 29 May 2026 17:05:37 +2400", "Fri, 29 May 2026 17:05:37 +0960",
		"  Fri, 29 May 2026 17:05:37 +0000  ", "Fri,  29 May 2026 17:05:37 +0000", "Fri, 29 May 2026 17:05:37.123 +0000",
		"2026-05-29T17:05:37Z", "", "garbage", "Fri, 29 May 2026 17:05:37 +00:00", "Friday, 29 May 2026 17:05:37 +0000",
		"Fri, 29 Sept 2026 17:05:37 +0000", "Thu, 01 Jan 1970 00:00:00 +0000", "Wed, 31 Dec 1969 23:59:59 +0000",
	}
	for _, d := range dates {
		pd, pu := noTime(parseDate(d))
		add("parse_date", map[string]any{"case": "edge " + d, "in": d, "pub_date": pd, "pub_unix": pu})
	}
	for _, s := range []string{"", "0", "7", " 7 ", "\t7\n", "+7", "-7", "07", "1,000", "1e3", "12.0", "0x10", "1_000",
		"9223372036854775807", "9223372036854775808", "99999999999999999999", "-99999999999999999999", "٣", "7a"} {
		add("atoi", map[string]any{"case": "edge " + s, "in": s, "out": atoi(s)})
	}

	// Grid: random items with missing or odd fields.
	rg := rand.New(rand.NewPCG(11, 12))
	pick := func(xs ...string) string { return xs[rg.IntN(len(xs))] }
	el := func(tag, v string) string {
		if rg.IntN(5) == 0 {
			return ""
		}
		return "<" + tag + ">" + v + "</" + tag + ">"
	}
	base := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	for i := range 60 {
		var b strings.Builder
		b.WriteString(noNS)
		for j := range 1 + rg.IntN(5) {
			raw := make([]byte, 20)
			for k := range raw {
				raw[k] = byte(rg.IntN(256))
			}
			hash := hex.EncodeToString(raw)
			hash = pick(hash, hash, strings.ToUpper(hash), " "+hash+" ", "", hash[:10])
			at := base.Add(time.Duration(rg.IntN(400*24*3600)) * time.Second)
			date := pick(at.Format(time.RFC1123Z), at.Format(time.RFC1123Z), at.In(time.FixedZone("", 9*3600)).Format(time.RFC1123Z),
				at.Format(time.RFC1123), at.Format("Mon, 2 Jan 2006 15:04:05 -0700"), at.Format(time.RFC3339), "", "not a date")
			size := pick(fmt.Sprintf("%.1f GiB", rg.Float64()*20), fmt.Sprintf("%d MiB", rg.IntN(4000)), fmt.Sprintf("%.2f KiB", rg.Float64()*900),
				fmt.Sprintf("%d Bytes", rg.IntN(1<<20)), "", "big", fmt.Sprintf("%.1f TiB", rg.Float64()*3))
			b.WriteString("<item>")
			b.WriteString(el("title", pick(fmt.Sprintf("[Grp] Show %d - %02d (1080p)", i, j), fmt.Sprintf(" Show &amp; %d ", j), "", "<![CDATA[x <y>]]>")))
			b.WriteString(el("link", fmt.Sprintf("https://nyaa.si/download/%d.torrent", 1000+i*10+j)))
			b.WriteString(el("guid", fmt.Sprintf("https://nyaa.si/view/%d", 1000+i*10+j)))
			b.WriteString(el("pubDate", date))
			b.WriteString(el("nyaa:seeders", pick(fmt.Sprint(rg.IntN(5000)), "-1", "", " 3 ", "x")))
			b.WriteString(el("nyaa:leechers", pick(fmt.Sprint(rg.IntN(500)), "0", "")))
			b.WriteString(el("nyaa:downloads", fmt.Sprint(rg.IntN(100000))))
			b.WriteString(el("nyaa:infoHash", hash))
			b.WriteString(el("nyaa:categoryId", pick("1_2", "1_3", "1_4", " 1_2 ", "")))
			b.WriteString(el("nyaa:size", size))
			b.WriteString(el("nyaa:trusted", pick("Yes", "No", "yes", "")))
			b.WriteString(el("nyaa:remake", pick("Yes", "No", "NO", "")))
			b.WriteString("</item>\n")
		}
		b.WriteString("</channel></rss>")
		feed(fmt.Sprintf("grid %d", i), []byte(b.String()))
	}

	// --- isProtectionPage.
	ddos := string(fixture(t, "ddos-challenge.html"))
	pp := []struct{ name, body string }{
		{"fixture ddos-challenge.html", ddos},
		{"fixture error.html", string(fixture(t, "error.html"))},
		{"fixture search.xml", string(fixture(t, "search.xml"))},
		{"marker ddos-guard", "<html>DDOS-GUARD</html>"},
		{"marker ddos guard", "<html>DDoS Guard</html>"},
		{"marker just a moment", "<!DOCTYPE html><title>Just a moment...</title>"},
		{"marker checking your browser", "<html>Checking Your Browser</html>"},
		{"marker cf-browser-verification", "<html><div class=cf-browser-verification>"},
		{"marker ddos_guard is not one", "<html>ddos_guard</html>"},
		{"html without a marker", "<html><body>Bad gateway</body></html>"},
		{"marker but not html", "just a moment, ddos-guard"},
		{"marker in xml", "<rss>ddos-guard</rss>"},
		{"marker at the end of 16 KiB", "<html>" + strings.Repeat("x", 16<<10-6-10) + "ddos-guard"},
		{"marker across 16 KiB", "<html>" + strings.Repeat("x", 16<<10-6-5) + "ddos-guard"},
		{"marker after 16 KiB", "<html>" + strings.Repeat("x", 16<<10) + "ddos-guard"},
		{"empty", ""},
	}
	for _, p := range pp {
		add("protection_page", map[string]any{"case": p.name, "body": p.body, "out": isProtectionPage([]byte(p.body))})
	}

	noWrite(t, out, []string{"new", "search_url", "parse_feed", "parse_date", "atoi", "protection_page"}, sec)
}
