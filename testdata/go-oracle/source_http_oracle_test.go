// SPDX-License-Identifier: GPL-3.0-or-later

package source_test

// Writes source_http.json, the recorded-exchange oracle for mimamori-desktop's port of the
// nyaa and SubsPlease sources over HTTP: nyaa.Client.Search, subsplease.Client.Search and
// subsplease.Client.Schedule, built with New (fake clock, fake Store), against an httptest
// server that serves a script of replies. Each case records every request, every wait asked
// of the clock (the limiter's waits and backoff: nothing really sleeps), every call of the
// Store with its arguments, and each call's result or exact error text. The cases are those
// of nyaa_test.go, subsplease_test.go and the sourcetest contract (results, latest feed,
// empty, blocked, unavailable, cancelled; not "concurrent"), plus cache hit/miss/expiry,
// retries, Retry-After, protection pages, status errors, redirects, a body over the 8 MiB
// read limit and Store failures. It lives in package source_test so that one file reaches
// both sources; the pure parts are in source.json, source_nyaa.json, source_subsplease.json.
//
// Run:
// ORACLE_OUT=/path/source_http.json go test ./internal/source -run TestWriteSourceHTTPOracle -count=1
//
// Fixed hosts: the base URL is http://nyaa.test or http://subsplease.test (no port), and the
// HTTP client dials the httptest server for every host, so the URLs and the cache keys (the
// SHA-256 of the URL) do not depend on the server's port. A Rust test does the same with
// reqwest's ClientBuilder::resolve(host, fake_addr).
//
// Shape: a top-level array, one case per line:
// {"case", "source" ("nyaa"|"subsplease"), "start_unix", "options": {"base_url", "resolution"
// (subsplease), "min_interval_ns", "cache_ttl_ns", "max_retries", "backoff_ns", "user_agent"}
// (zero values: New's defaults), "store": null (no Store) or {"cache": [{"key", "value",
// "expires_unix" (null: never)}], "releases": [stored release], "fail": {op: error text}},
// "replies": [{"status", "headers", "body", "body_b64"?, "body_gen"?: {"head", "repeat",
// "count", "tail"} (the body is head + repeat*count + tail)}], "calls": [{"op": "search",
// "args": {"text", "category", "filter", "user"}, "cancelled"} | {"op": "schedule",
// "cancelled"} | {"op": "advance", "ns"} (the clock moves on: cache expiry)], "requests":
// [{"method", "path" (path and query as sent), "headers" (Accept, User-Agent; Authorization
// and Content-Type when sent), "query": "", "variables": null}], "sleeps_ns" (positive waits
// asked of the clock, in order), "results": [{"result": [release] | [schedule entry] | null,
// "error"}] (one per search/schedule call), "store_calls": [...], "unused_replies"}.
//   - release: {"source", "info_hash", "title", "link", "view_url", "category", "size",
//     "seeders", "leechers", "downloads", "trusted", "remake", "pub_date" (RFC 3339 UTC or
//     null), "pub_unix"}; stored release: {"info_hash", "source", "title", "link", "view_url",
//     "size", "seeders", "leechers", "trusted", "remake", "pub_date", "pub_unix"}; schedule
//     entry: {"title", "page", "weekday" (0 Sunday), "time"}.
//   - store_calls: {"op": "cache_get", "key", "now_unix", "hit", "error"}, {"op":
//     "cache_set", "key", "ttl_ns", "now_unix", "value_len", "value_sha256", "error"}, {"op":
//     "get_release", "info_hash", "found", "error"}, {"op": "upsert_release", "release",
//     "now_unix", "error"}.
//   - The fake Store: a cache entry hits while expires_unix is null or > the fake clock's
//     Unix seconds (as the real store's SQL, which uses the wall clock); CacheSet sets
//     expires_unix = Unix(now + ttl) or null for ttl <= 0 and replaces the entry; a miss is
//     store.ErrNotFound. Releases are a map by info hash; UpsertRelease replaces the row;
//     GetRelease of an unknown hash is store.ErrNotFound. "fail" makes every call of that op
//     ("cache_get", "cache_set", "get_release", "upsert_release") return the given error.
//   - The fake clock starts at start_unix and moves only by "advance" and by Sleep with a
//     positive wait; Sleep with a cancelled context returns "context canceled" first.

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/source"
	"github.com/Pnakoryn/mimamori/internal/source/nyaa"
	"github.com/Pnakoryn/mimamori/internal/source/subsplease"
	"github.com/Pnakoryn/mimamori/internal/store"
)

var htT0 = time.Unix(1_800_000_000, 0).UTC()

type htGen struct {
	Head   string `json:"head"`
	Repeat string `json:"repeat"`
	Count  int    `json:"count"`
	Tail   string `json:"tail"`
}

type htReply struct {
	Status  int               `json:"status"`
	Headers map[string]string `json:"headers"`
	Body    string            `json:"body"`
	BodyB64 string            `json:"body_b64,omitempty"`
	BodyGen *htGen            `json:"body_gen,omitempty"`
}

func (r htReply) bytes() []byte {
	switch {
	case r.BodyGen != nil:
		return []byte(r.BodyGen.Head + strings.Repeat(r.BodyGen.Repeat, r.BodyGen.Count) + r.BodyGen.Tail)
	case r.BodyB64 != "":
		b, _ := base64.StdEncoding.DecodeString(r.BodyB64)
		return b
	}
	return []byte(r.Body)
}

type htRequest struct {
	Method    string            `json:"method"`
	Path      string            `json:"path"`
	Headers   map[string]string `json:"headers"`
	Query     string            `json:"query"`
	Variables json.RawMessage   `json:"variables"`
}

type htCall struct {
	Op        string         `json:"op"`
	Args      map[string]any `json:"args,omitempty"`
	Cancelled bool           `json:"cancelled,omitempty"`
	Ns        int64          `json:"ns,omitempty"`
}

type htOpts struct {
	BaseURL     string `json:"base_url"`
	Resolution  string `json:"resolution,omitempty"`
	MinInterval int64  `json:"min_interval_ns"`
	CacheTTL    int64  `json:"cache_ttl_ns"`
	MaxRetries  int    `json:"max_retries"`
	Backoff     int64  `json:"backoff_ns"`
	UserAgent   string `json:"user_agent"`
}

type htCacheEntry struct {
	Key     string `json:"key"`
	Value   string `json:"value"`
	Expires *int64 `json:"expires_unix"`
}

type htStoreSeed struct {
	Cache    []htCacheEntry    `json:"cache"`
	Releases []store.Release   `json:"-"`
	Fail     map[string]string `json:"fail"`
}

type htCase struct {
	name    string
	src     string
	opts    htOpts
	store   *htStoreSeed
	replies []htReply
	calls   []htCall
}

// htClock is the fake clock.
type htClock struct {
	now    time.Time
	sleeps []int64
}

func (c *htClock) Now() time.Time { return c.now }

func (c *htClock) Sleep(ctx context.Context, d time.Duration) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if d > 0 {
		c.sleeps = append(c.sleeps, int64(d))
		c.now = c.now.Add(d)
	}
	return nil
}

// htStore is the fake Store of both sources.
type htStore struct {
	clk   *htClock
	cache map[string]htCacheEntry
	rels  map[string]store.Release
	fail  map[string]string
	calls []map[string]any
}

func (s *htStore) failure(op string) error {
	if m, ok := s.fail[op]; ok {
		return errors.New(m)
	}
	return nil
}

func (s *htStore) CacheGet(_ context.Context, key string) ([]byte, error) {
	now := s.clk.now.Unix()
	call := map[string]any{"op": "cache_get", "key": key, "now_unix": now, "hit": false, "error": ""}
	defer func() { s.calls = append(s.calls, call) }()
	if err := s.failure("cache_get"); err != nil {
		call["error"] = err.Error()
		return nil, err
	}
	e, ok := s.cache[key]
	if !ok || (e.Expires != nil && *e.Expires <= now) {
		call["error"] = store.ErrNotFound.Error()
		return nil, store.ErrNotFound
	}
	call["hit"] = true
	return []byte(e.Value), nil
}

func (s *htStore) CacheSet(_ context.Context, key string, value []byte, ttl time.Duration) error {
	sum := sha256.Sum256(value)
	call := map[string]any{"op": "cache_set", "key": key, "ttl_ns": int64(ttl), "now_unix": s.clk.now.Unix(),
		"value_len": len(value), "value_sha256": hex.EncodeToString(sum[:]), "error": ""}
	s.calls = append(s.calls, call)
	if err := s.failure("cache_set"); err != nil {
		call["error"] = err.Error()
		return err
	}
	e := htCacheEntry{Key: key, Value: string(value)}
	if ttl > 0 {
		exp := s.clk.now.Add(ttl).Unix()
		e.Expires = &exp
	}
	s.cache[key] = e
	return nil
}

func (s *htStore) UpsertRelease(_ context.Context, r store.Release, now time.Time) error {
	call := map[string]any{"op": "upsert_release", "release": htStored(r), "now_unix": now.Unix(), "error": ""}
	s.calls = append(s.calls, call)
	if err := s.failure("upsert_release"); err != nil {
		call["error"] = err.Error()
		return err
	}
	s.rels[r.InfoHash] = r
	return nil
}

func (s *htStore) GetRelease(_ context.Context, h string) (store.Release, error) {
	call := map[string]any{"op": "get_release", "info_hash": h, "found": false, "error": ""}
	s.calls = append(s.calls, call)
	if err := s.failure("get_release"); err != nil {
		call["error"] = err.Error()
		return store.Release{}, err
	}
	r, ok := s.rels[h]
	if !ok {
		call["error"] = store.ErrNotFound.Error()
		return store.Release{}, store.ErrNotFound
	}
	call["found"] = true
	return r, nil
}

func htTime(t *time.Time) (any, any) {
	if t == nil || t.IsZero() {
		return nil, nil
	}
	return t.UTC().Format(time.RFC3339), t.Unix()
}

func htStored(r store.Release) map[string]any {
	pd, pu := htTime(r.PubDate)
	return map[string]any{"info_hash": r.InfoHash, "source": r.Source, "title": r.Title, "link": r.Link, "view_url": r.ViewURL,
		"size": r.Size, "seeders": r.Seeders, "leechers": r.Leechers, "trusted": r.Trusted, "remake": r.Remake,
		"pub_date": pd, "pub_unix": pu}
}

func htRelease(r source.Release) map[string]any {
	pd, pu := htTime(&r.PubDate)
	return map[string]any{"source": r.Source, "info_hash": r.InfoHash, "title": r.Title, "link": r.Link, "view_url": r.ViewURL,
		"category": r.Category, "size": r.Size, "seeders": r.Seeders, "leechers": r.Leechers, "downloads": r.Downloads,
		"trusted": r.Trusted, "remake": r.Remake, "pub_date": pd, "pub_unix": pu}
}

func htRun(t *testing.T, c htCase) map[string]any {
	t.Helper()
	var (
		requests []htRequest
		next     int
	)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.Copy(io.Discard, r.Body)
		h := map[string]string{}
		for _, k := range []string{"Authorization", "Content-Type", "Accept", "User-Agent"} {
			if v := r.Header.Get(k); v != "" {
				h[k] = v
			}
		}
		requests = append(requests, htRequest{Method: r.Method, Path: r.URL.RequestURI(), Headers: h, Variables: json.RawMessage("null")})
		if next >= len(c.replies) {
			t.Errorf("%s: request %d has no scripted reply", c.name, next+1)
			w.WriteHeader(599)
			return
		}
		rep := c.replies[next]
		next++
		for k, v := range rep.Headers {
			w.Header().Set(k, v)
		}
		w.WriteHeader(rep.Status)
		_, _ = w.Write(rep.bytes())
	}))
	defer srv.Close()
	addr := srv.Listener.Addr().String()
	hc := &http.Client{Transport: &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			var d net.Dialer
			return d.DialContext(ctx, "tcp", addr)
		},
		DisableKeepAlives: true,
	}}

	clk := &htClock{now: htT0}
	var st *htStore
	if c.store != nil {
		st = &htStore{clk: clk, cache: map[string]htCacheEntry{}, rels: map[string]store.Release{}, fail: c.store.Fail}
		for _, e := range c.store.Cache {
			st.cache[e.Key] = e
		}
		for _, r := range c.store.Releases {
			st.rels[r.InfoHash] = r
		}
	}
	o := c.opts
	var (
		ny *nyaa.Client
		sp *subsplease.Client
	)
	switch c.src {
	case "nyaa":
		no := nyaa.Options{BaseURL: o.BaseURL, MinInterval: time.Duration(o.MinInterval), CacheTTL: time.Duration(o.CacheTTL),
			MaxRetries: o.MaxRetries, Backoff: time.Duration(o.Backoff), UserAgent: o.UserAgent, HTTP: hc, Clock: clk}
		if st != nil {
			no.Store = st
		}
		cl, err := nyaa.New(no)
		if err != nil {
			t.Fatalf("%s: %v", c.name, err)
		}
		ny = cl
	case "subsplease":
		so := subsplease.Options{BaseURL: o.BaseURL, Resolution: o.Resolution, MinInterval: time.Duration(o.MinInterval),
			CacheTTL: time.Duration(o.CacheTTL), MaxRetries: o.MaxRetries, Backoff: time.Duration(o.Backoff), UserAgent: o.UserAgent,
			HTTP: hc, Clock: clk}
		if st != nil {
			so.Store = st
		}
		cl, err := subsplease.New(so)
		if err != nil {
			t.Fatalf("%s: %v", c.name, err)
		}
		sp = cl
	default:
		t.Fatalf("source %s", c.src)
	}

	results := []any{}
	for _, call := range c.calls {
		ctx := context.Background()
		if call.Cancelled {
			cc, cancel := context.WithCancel(ctx)
			cancel()
			ctx = cc
		}
		var (
			res any
			err error
		)
		switch call.Op {
		case "advance":
			clk.now = clk.now.Add(time.Duration(call.Ns))
			continue
		case "search":
			a := call.Args
			q := source.Query{Text: a["text"].(string), Category: a["category"].(string), Filter: a["filter"].(int), User: a["user"].(string)}
			var rels []source.Release
			if ny != nil {
				rels, err = ny.Search(ctx, q)
			} else {
				rels, err = sp.Search(ctx, q)
			}
			if rels != nil {
				out := []any{}
				for _, r := range rels {
					out = append(out, htRelease(r))
				}
				res = out
			}
		case "schedule":
			es, e := sp.Schedule(ctx)
			err = e
			if es != nil || e == nil {
				out := []any{}
				for _, x := range es {
					out = append(out, map[string]any{"title": x.Title, "page": x.Page, "weekday": int(x.Weekday), "time": x.Time})
				}
				res = out
			}
		default:
			t.Fatalf("%s: op %s", c.name, call.Op)
		}
		e := ""
		if err != nil {
			e = err.Error()
		}
		results = append(results, map[string]any{"result": res, "error": e})
	}
	if requests == nil {
		requests = []htRequest{}
	}
	sleeps := clk.sleeps
	if sleeps == nil {
		sleeps = []int64{}
	}
	var storeJSON any
	storeCalls := []map[string]any{}
	if c.store != nil {
		seed := map[string]any{"cache": c.store.Cache, "releases": []any{}, "fail": c.store.Fail}
		if c.store.Cache == nil {
			seed["cache"] = []any{}
		}
		if c.store.Fail == nil {
			seed["fail"] = map[string]string{}
		}
		for _, r := range c.store.Releases {
			seed["releases"] = append(seed["releases"].([]any), htStored(r))
		}
		storeJSON = seed
		if st.calls != nil {
			storeCalls = st.calls
		}
	}
	replies := c.replies
	if replies == nil {
		replies = []htReply{}
	}
	return map[string]any{"case": c.name, "source": c.src, "start_unix": htT0.Unix(), "options": c.opts, "store": storeJSON,
		"replies": replies, "calls": c.calls, "requests": requests, "sleeps_ns": sleeps, "results": results,
		"store_calls": storeCalls, "unused_replies": len(c.replies) - next}
}

func htR(status int, body string, headers ...string) htReply {
	h := map[string]string{}
	for i := 0; i+1 < len(headers); i += 2 {
		h[headers[i]] = headers[i+1]
	}
	return htReply{Status: status, Headers: h, Body: body}
}

func htSearch(text, category string, filter int, user string) htCall {
	return htCall{Op: "search", Args: map[string]any{"text": text, "category": category, "filter": filter, "user": user}}
}

func htKey(prefix, url string) string {
	sum := sha256.Sum256([]byte(url))
	return prefix + hex.EncodeToString(sum[:])
}

func htFixture(t *testing.T, pkg, name string) string {
	t.Helper()
	b, err := os.ReadFile(filepath.Join(pkg, "testdata", name))
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func TestWriteSourceHTTPOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	time.Local = time.UTC
	search := htFixture(t, "nyaa", "search.xml")
	empty := htFixture(t, "nyaa", "empty.xml")
	errHTML := htFixture(t, "nyaa", "error.html")
	ddos := htFixture(t, "nyaa", "ddos-challenge.html")
	latest := htFixture(t, "subsplease", "latest.xml")
	spEmpty := htFixture(t, "subsplease", "empty.xml")
	spDdos := htFixture(t, "subsplease", "ddos-challenge.html")
	schedule := htFixture(t, "subsplease", "schedule.json")

	const nyBase, spBase = "http://nyaa.test", "http://subsplease.test"
	ok := func(body string, headers ...string) htReply { return htR(200, body, headers...) }
	q0 := htSearch("", "", 0, "")
	qx := htSearch("x", "", 0, "")
	qf := htSearch("frieren", "", 0, "")
	cancelled := func(c htCall) htCall { c.Cancelled = true; return c }
	adv := func(d time.Duration) htCall { return htCall{Op: "advance", Ns: int64(d)} }
	sched := htCall{Op: "schedule"}
	contract := htOpts{BaseURL: nyBase, MinInterval: int64(time.Millisecond), CacheTTL: -1, MaxRetries: -1}
	spContract := contract
	spContract.BaseURL = spBase
	nyOpts := htOpts{BaseURL: nyBase}
	spOpts := htOpts{BaseURL: spBase}
	with := func(o htOpts, f func(*htOpts)) htOpts { f(&o); return o }
	newStore := func() *htStoreSeed { return &htStoreSeed{} }
	nyKey := func(u string) string { return htKey("nyaa:rss:", u) }
	exp := func(v int64) *int64 { return &v }

	var cases []htCase
	ny := func(name string, o htOpts, st *htStoreSeed, replies []htReply, calls ...htCall) {
		cases = append(cases, htCase{name: name, src: "nyaa", opts: o, store: st, replies: replies, calls: calls})
	}
	sp := func(name string, o htOpts, st *htStoreSeed, replies []htReply, calls ...htCall) {
		cases = append(cases, htCase{name: name, src: "subsplease", opts: o, store: st, replies: replies, calls: calls})
	}
	big := func(status int, gen htGen) htReply {
		return htReply{Status: status, Headers: map[string]string{}, BodyGen: &gen}
	}
	const nyItem = `<item><title>[Grp] Big - 01</title><link>https://nyaa.si/download/1.torrent</link><nyaa:infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</nyaa:infoHash><nyaa:size>1 GiB</nyaa:size></item>` + "\n"
	const nyHead = `<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa" version="2.0"><channel>` + "\n"

	// --- nyaa: the contract.
	ny("nyaa contract: results", contract, nil, []htReply{ok(search)}, qf)
	ny("nyaa contract: latest feed", contract, nil, []htReply{ok(search)}, q0)
	ny("nyaa contract: empty", contract, nil, []htReply{ok(empty)}, qf)
	ny("nyaa contract: blocked", contract, nil, []htReply{htR(503, ddos)}, qf)
	ny("nyaa contract: unavailable", contract, nil, []htReply{htR(503, "")}, qf)
	ny("nyaa contract: cancelled", contract, nil, nil, cancelled(qf))
	// --- nyaa_test.go.
	ny("nyaa: builds the request", with(nyOpts, func(o *htOpts) { o.UserAgent = "test-agent/1" }), nil, []htReply{ok(empty, "Content-Type", "application/rss+xml")},
		htSearch("frieren 1080p", "1_2", 2, "subsplease"))
	ny("nyaa: default user agent", nyOpts, nil, []htReply{ok(empty)}, q0)
	ny("nyaa: odd characters in the query", nyOpts, nil, []htReply{ok(empty)}, htSearch("葬送 a&b=c+d %20 #x", "1_2", 1, "Erai raws"))
	ny("nyaa: blocked html with 200", nyOpts, nil, []htReply{ok(errHTML)}, q0)
	ny("nyaa: blocked ddos challenge 403", nyOpts, nil, []htReply{htR(403, ddos)}, q0)
	ny("nyaa: blocked ddos challenge 503", nyOpts, nil, []htReply{htR(503, ddos)}, q0)
	ny("nyaa: blocked ddos challenge with 200", nyOpts, nil, []htReply{ok(ddos)}, q0)
	ny("nyaa: blocked ddos challenge 404", nyOpts, nil, []htReply{htR(404, ddos)}, q0)
	ny("nyaa: not found is a StatusError", nyOpts, nil, []htReply{htR(404, errHTML)}, q0)
	ny("nyaa: backoff then success", with(nyOpts, func(o *htOpts) { o.Backoff = int64(5 * time.Second); o.MinInterval = int64(3 * time.Second) }), nil,
		[]htReply{htR(429, "", "Retry-After", "20"), htR(502, ""), ok(search)}, qx)
	ny("nyaa: gives up after retries", with(nyOpts, func(o *htOpts) { o.MaxRetries = 2 }), nil, []htReply{htR(503, ""), htR(503, ""), htR(503, "")}, q0)
	ny("nyaa: rate limited across calls", with(nyOpts, func(o *htOpts) { o.MinInterval = int64(3 * time.Second) }), nil,
		[]htReply{ok(empty), ok(empty), ok(empty), ok(empty)}, htSearch("a", "", 0, ""), htSearch("b", "", 0, ""), htSearch("c", "", 0, ""), htSearch("d", "", 0, ""))
	// --- nyaa: retries.
	ny("nyaa: default retries double the backoff", nyOpts, nil, []htReply{htR(503, ""), htR(500, ""), htR(502, ""), htR(504, "")}, q0)
	ny("nyaa: backoff capped at two minutes", with(nyOpts, func(o *htOpts) { o.Backoff = int64(100 * time.Second) }), nil,
		[]htReply{htR(500, ""), htR(500, ""), htR(500, ""), ok(empty)}, q0)
	ny("nyaa: Retry-After above the cap", nyOpts, nil, []htReply{htR(429, "", "Retry-After", "600"), ok(empty)}, q0)
	ny("nyaa: Retry-After an HTTP date", nyOpts, nil, []htReply{htR(429, "", "Retry-After", htT0.Add(45*time.Second).Format(http.TimeFormat)), ok(empty)}, q0)
	ny("nyaa: Retry-After a date in the past", nyOpts, nil, []htReply{htR(429, "", "Retry-After", htT0.Add(-time.Hour).Format(http.TimeFormat)), ok(empty)}, q0)
	ny("nyaa: Retry-After that overflows a Duration", nyOpts, nil, []htReply{htR(503, "", "Retry-After", "9300000000"), htR(503, "", "Retry-After", "99999999999"), ok(empty)}, q0)
	ny("nyaa: Retry-After junk", nyOpts, nil, []htReply{htR(429, "", "Retry-After", "soon"), ok(empty)}, q0)
	ny("nyaa: Retry-After on a 200 is ignored", nyOpts, nil, []htReply{ok(empty, "Retry-After", "60"), ok(empty)}, q0, qx)
	ny("nyaa: Retry-After shorter than the backoff", nyOpts, nil, []htReply{htR(429, "", "Retry-After", "1"), ok(empty)}, q0)
	ny("nyaa: backoff shorter than the interval", with(nyOpts, func(o *htOpts) { o.Backoff = int64(time.Second); o.MinInterval = int64(3 * time.Second) }), nil,
		[]htReply{htR(503, ""), htR(503, ""), ok(empty)}, q0)
	ny("nyaa: no retries", with(nyOpts, func(o *htOpts) { o.MaxRetries = -1 }), nil, []htReply{htR(429, "")}, q0)
	ny("nyaa: one retry", with(nyOpts, func(o *htOpts) { o.MaxRetries = 1 }), nil, []htReply{htR(429, ""), htR(429, "")}, q0)
	ny("nyaa: html 500 without a marker is retried", with(nyOpts, func(o *htOpts) { o.MaxRetries = 1 }), nil,
		[]htReply{htR(500, "<html><body>Internal Server Error</body></html>"), htR(500, "<html><body>Internal Server Error</body></html>")}, q0)
	ny("nyaa: html 500 then the protection page", nyOpts, nil, []htReply{htR(500, "<html>oops</html>"), htR(503, ddos)}, q0)
	ny("nyaa: a retry that succeeds, then a cached-free second search", nyOpts, nil, []htReply{htR(502, ""), ok(empty), ok(empty)}, q0, q0)
	// --- nyaa: other statuses and bodies.
	ny("nyaa: redirect is followed", nyOpts, nil, []htReply{htR(301, "", "Location", "/moved?page=rss"), ok(empty)}, q0)
	ny("nyaa: 304 is a StatusError", nyOpts, nil, []htReply{htR(304, "")}, q0)
	ny("nyaa: 204 is a StatusError", nyOpts, nil, []htReply{htR(204, "")}, q0)
	ny("nyaa: 201 with a feed is a StatusError", nyOpts, nil, []htReply{htR(201, empty)}, q0)
	ny("nyaa: 400 is a StatusError", nyOpts, nil, []htReply{htR(400, "bad")}, q0)
	ny("nyaa: 200 garbage", nyOpts, nil, []htReply{ok("not xml <")}, q0)
	ny("nyaa: 200 empty body", nyOpts, nil, []htReply{ok("")}, q0)
	ny("nyaa: 200 json", nyOpts, nil, []htReply{ok(`{"error":"x"}`)}, q0)
	ny("nyaa: body over 8 MiB is cut and fails to parse", nyOpts, newStore(),
		[]htReply{big(200, htGen{Head: nyHead, Repeat: nyItem, Count: 8<<20/len(nyItem) + 10, Tail: "</channel></rss>"})}, q0)
	ny("nyaa: body over 8 MiB cut in trailing space parses", nyOpts, newStore(),
		[]htReply{big(200, htGen{Head: empty, Repeat: " ", Count: 8 << 20, Tail: "<garbage"})}, q0)
	ny("nyaa: html over 8 MiB with 200", nyOpts, nil, []htReply{big(200, htGen{Head: "<!DOCTYPE html><html>", Repeat: "x", Count: 9 << 20})}, q0)
	ny("nyaa: protection marker after 16 KiB with 503 is retried", with(nyOpts, func(o *htOpts) { o.MaxRetries = -1 }), nil,
		[]htReply{big(503, htGen{Head: "<html>", Repeat: "x", Count: 16 << 10, Tail: "ddos-guard"})}, q0)
	ny("nyaa: non-UTF-8 body", nyOpts, nil, []htReply{{Status: 200, Headers: map[string]string{},
		BodyB64: base64.StdEncoding.EncodeToString([]byte(nyHead + "<item><title>caf\xe9</title></item></channel></rss>"))}}, q0)
	// --- nyaa: cache and persistence.
	ny("nyaa: caches and persists", nyOpts, newStore(), []htReply{ok(search), ok(empty)},
		htSearch("frieren", "1_2", 0, ""), htSearch("frieren", "1_2", 0, ""), htSearch("other", "", 0, ""))
	ny("nyaa: cache expires after the TTL", nyOpts, newStore(), []htReply{ok(empty), ok(empty)},
		qx, adv(599*time.Second), qx, adv(time.Second), qx)
	ny("nyaa: custom TTL", with(nyOpts, func(o *htOpts) { o.CacheTTL = int64(90*time.Second + 500*time.Millisecond) }), newStore(),
		[]htReply{ok(empty), ok(empty)}, qx, adv(90*time.Second), qx, adv(time.Second), qx)
	ny("nyaa: seeded cache hit", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: search}}}, nil, qx)
	ny("nyaa: seeded cache entry expired", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: search,
		Expires: exp(htT0.Unix())}}}, []htReply{ok(empty)}, qx)
	ny("nyaa: seeded cache entry one second left", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: empty,
		Expires: exp(htT0.Unix() + 1)}}}, nil, qx)
	ny("nyaa: cached garbage is fetched again", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: "not xml <"}}},
		[]htReply{ok(empty)}, qx)
	ny("nyaa: cached empty value is fetched again", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: ""}}},
		[]htReply{ok(empty)}, qx)
	ny("nyaa: cached html is not checked", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: "<html><channel></channel></html>"}}},
		nil, qx)
	ny("nyaa: cache disabled still persists", with(nyOpts, func(o *htOpts) { o.CacheTTL = -1 }), newStore(), []htReply{ok(search), ok(search)}, qf, qf)
	ny("nyaa: cache get failure is a miss", nyOpts, &htStoreSeed{Fail: map[string]string{"cache_get": "disk I/O error"}}, []htReply{ok(empty), ok(empty)}, qx, qx)
	ny("nyaa: cache set failure is ignored", nyOpts, &htStoreSeed{Fail: map[string]string{"cache_set": "database is locked"}}, []htReply{ok(search)}, qf)
	ny("nyaa: upsert failure is the error", nyOpts, &htStoreSeed{Fail: map[string]string{"upsert_release": "store: upsert release: boom"}}, []htReply{ok(search)}, qf)
	ny("nyaa: upsert failure on a cache hit", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=frieren"), Value: search}},
		Fail: map[string]string{"upsert_release": "boom"}}, nil, qf)
	ny("nyaa: never caches blocked pages", nyOpts, newStore(), []htReply{ok(ddos), ok(ddos)}, qx, qx)
	ny("nyaa: never caches a parse error", nyOpts, newStore(), []htReply{ok("not xml <"), ok(empty)}, qx, qx)
	ny("nyaa: never caches a StatusError", with(nyOpts, func(o *htOpts) { o.MaxRetries = -1 }), newStore(), []htReply{htR(503, ""), ok(empty)}, qx, qx)
	ny("nyaa: cancelled with a store", nyOpts, newStore(), nil, cancelled(qx))
	ny("nyaa: cancelled but cached", nyOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: nyKey(nyBase + "/?c=0_0&f=0&page=rss&q=x"), Value: empty}}}, nil, cancelled(qx))
	ny("nyaa: persists items without date or size", nyOpts, newStore(), []htReply{ok(nyHead +
		`<item><title> t </title><nyaa:infoHash>BC25231F657D115E61E68D0E124D3FF5EC101F69</nyaa:infoHash></item>` +
		`<item><title>u</title><nyaa:infoHash>bc25231f657d115e61e68d0e124d3ff5ec101f69</nyaa:infoHash><pubDate>Fri, 29 May 2026 17:05:37 +0900</pubDate><nyaa:seeders>3</nyaa:seeders><nyaa:trusted>Yes</nyaa:trusted></item></channel></rss>`)}, qx)
	ny("nyaa: base URL with a path", with(nyOpts, func(o *htOpts) { o.BaseURL = nyBase + "/mirror/" }), newStore(), []htReply{ok(empty)}, htSearch("x y", "1_2", 2, "u"))

	// --- SubsPlease: the contract.
	sp("subsplease contract: results (latest feed)", spContract, nil, []htReply{ok(latest)}, q0)
	sp("subsplease contract: a text query is refused", spContract, nil, nil, qf)
	sp("subsplease contract: empty", spContract, nil, []htReply{ok(spEmpty)}, q0)
	sp("subsplease contract: blocked", spContract, nil, []htReply{htR(503, spDdos)}, q0)
	sp("subsplease contract: unavailable", spContract, nil, []htReply{htR(503, "")}, q0)
	sp("subsplease contract: cancelled", spContract, nil, nil, cancelled(q0))
	// --- subsplease_test.go.
	nyRow := store.Release{InfoHash: "8d73c713cef468641ad825c0356b3c4072b47804", Source: "nyaa", Title: "nyaa copy", Seeders: 42, Trusted: true}
	sp("subsplease: caches and keeps nyaa rows", with(spOpts, func(o *htOpts) { o.Resolution = "720"; o.MinInterval = int64(time.Millisecond) }),
		&htStoreSeed{Releases: []store.Release{nyRow}}, []htReply{ok(latest)}, htSearch("", "1_2", 0, "ignored"), htSearch("", "1_2", 0, "ignored"))
	sp("subsplease: text search is refused with a store", spOpts, newStore(), nil, htSearch("frieren", "", 0, ""))
	sp("subsplease: whitespace text is the latest feed", spOpts, nil, []htReply{ok(spEmpty)}, htSearch(" \t\n", "", 0, ""))
	sp("subsplease: other query fields are ignored", spOpts, nil, []htReply{ok(spEmpty)}, htSearch("", "1_2", 2, "someone"))
	sp("subsplease: resolution 480", with(spOpts, func(o *htOpts) { o.Resolution = "480" }), nil, []htReply{ok(spEmpty)}, q0)
	sp("subsplease: default resolution and user agent", spOpts, nil, []htReply{ok(spEmpty)}, q0)
	sp("subsplease: custom user agent", with(spOpts, func(o *htOpts) { o.UserAgent = "test-agent/1" }), nil, []htReply{ok(spEmpty)}, q0)
	pub := time.Date(2026, 10, 1, 0, 0, 0, 0, time.UTC)
	sp("subsplease: own stored row is replaced", spOpts, &htStoreSeed{Releases: []store.Release{{InfoHash: "8d73c713cef468641ad825c0356b3c4072b47804",
		Source: "subsplease", Title: "old", Seeders: 9, PubDate: &pub}}}, []htReply{ok(latest)}, q0)
	sp("subsplease: other source with a pub date", spOpts, &htStoreSeed{Releases: []store.Release{{InfoHash: "8d73c713cef468641ad825c0356b3c4072b47804",
		Source: "animetosho", Title: "at", Link: "https://x/1.torrent", ViewURL: "https://x/1", Size: 5, Leechers: 2, Remake: true, PubDate: &pub}}},
		[]htReply{ok(latest)}, q0)
	sp("subsplease: get release failure is the error", spOpts, &htStoreSeed{Fail: map[string]string{"get_release": "store: get release: boom"}}, []htReply{ok(latest)}, q0)
	sp("subsplease: upsert failure is the error", spOpts, &htStoreSeed{Fail: map[string]string{"upsert_release": "boom"}}, []htReply{ok(latest)}, q0)
	sp("subsplease: cache expires after five minutes", spOpts, newStore(), []htReply{ok(spEmpty), ok(spEmpty)}, q0, adv(299*time.Second), q0, adv(time.Second), q0)
	sp("subsplease: cache disabled", with(spOpts, func(o *htOpts) { o.CacheTTL = -1 }), newStore(), []htReply{ok(latest), ok(latest)}, q0, q0)
	sp("subsplease: seeded cache with garbage", spOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: htKey("subsplease:rss:", spBase+"/rss/?t&r=1080"), Value: "<"}}},
		[]htReply{ok(spEmpty)}, q0)
	sp("subsplease: seeded cache hit", spOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: htKey("subsplease:rss:", spBase+"/rss/?t&r=1080"), Value: latest}}}, nil, q0)
	sp("subsplease: never caches blocked pages", spOpts, newStore(), []htReply{ok(spDdos), htR(403, spDdos)}, q0, q0)
	sp("subsplease: backoff and Retry-After", with(spOpts, func(o *htOpts) { o.MinInterval = int64(time.Second) }), nil,
		[]htReply{htR(429, "", "Retry-After", "30"), htR(503, ""), htR(500, ""), ok(spEmpty)}, q0)
	sp("subsplease: gives up after the default retries", spOpts, nil, []htReply{htR(503, ""), htR(503, ""), htR(503, ""), htR(503, "")}, q0)
	sp("subsplease: 404 is a StatusError", spOpts, nil, []htReply{htR(404, "not found")}, q0)
	sp("subsplease: body over 8 MiB", spOpts, nil, []htReply{big(200, htGen{Head: `<rss><channel>`, Repeat: "<item><title>x</title></item>\n", Count: 300000, Tail: "</channel></rss>"})}, q0)
	sp("subsplease: edge items through Search", spOpts, newStore(), []htReply{ok(htFixture(t, "subsplease", "edge.xml"))}, q0)
	// --- Schedule.
	sp("schedule: fetched then cached", with(spOpts, func(o *htOpts) { o.MinInterval = int64(time.Millisecond) }), newStore(), []htReply{ok(schedule)}, sched, sched)
	sp("schedule: no store", spOpts, nil, []htReply{ok(schedule), ok(schedule)}, sched, sched)
	sp("schedule: protection page", spOpts, nil, []htReply{ok(spDdos)}, sched)
	sp("schedule: protection page with 503", spOpts, newStore(), []htReply{htR(503, spDdos)}, sched)
	sp("schedule: expires after six hours", spOpts, newStore(), []htReply{ok(schedule), ok(schedule)}, sched, adv(6*time.Hour-time.Second), sched, adv(time.Second), sched)
	sp("schedule: cache disabled neither reads nor writes", with(spOpts, func(o *htOpts) { o.CacheTTL = -1 }), newStore(), []htReply{ok(schedule), ok(schedule)}, sched, sched)
	sp("schedule: custom feed TTL keeps the six hours", with(spOpts, func(o *htOpts) { o.CacheTTL = int64(time.Minute) }), newStore(), []htReply{ok(schedule)}, sched)
	sp("schedule: no schedule key is an error and not cached", spOpts, newStore(), []htReply{ok(`{"tz":"UTC"}`), ok(schedule)}, sched, sched)
	sp("schedule: bad json", spOpts, newStore(), []htReply{ok(`not json`)}, sched)
	sp("schedule: empty schedule", spOpts, newStore(), []htReply{ok(`{"schedule":{}}`)}, sched)
	sp("schedule: seeded cache hit", spOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: "subsplease:schedule:raw", Value: `{"schedule":{"Friday":[{"title":"F","page":"f","time":"10:00"}]}}`}}}, nil, sched)
	sp("schedule: seeded cache garbage", spOpts, &htStoreSeed{Cache: []htCacheEntry{{Key: "subsplease:schedule:raw", Value: `{"tz":"UTC"}`}}}, []htReply{ok(schedule)}, sched)
	sp("schedule: retries", spOpts, nil, []htReply{htR(502, ""), htR(429, "", "Retry-After", "7"), ok(schedule)}, sched)
	sp("schedule: StatusError", spOpts, nil, []htReply{htR(410, "")}, sched)
	sp("schedule: cancelled", spOpts, newStore(), nil, cancelled(sched))
	sp("schedule and search share the limiter", spOpts, newStore(), []htReply{ok(spEmpty), ok(schedule)}, q0, sched, q0)
	sp("schedule: base with a path", with(spOpts, func(o *htOpts) { o.BaseURL = spBase + "/sp/" }), nil, []htReply{ok(schedule)}, sched)

	var b bytes.Buffer
	b.WriteString("[\n")
	for i, c := range cases {
		var rb bytes.Buffer
		enc := json.NewEncoder(&rb)
		enc.SetEscapeHTML(false)
		if err := enc.Encode(htRun(t, c)); err != nil {
			t.Fatal(err)
		}
		b.Write(bytes.TrimRight(rb.Bytes(), "\n"))
		if i < len(cases)-1 {
			b.WriteByte(',')
		}
		b.WriteByte('\n')
	}
	b.WriteString("]\n")
	if err := os.WriteFile(out, b.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
}
