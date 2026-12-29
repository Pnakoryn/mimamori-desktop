// SPDX-License-Identifier: GPL-3.0-or-later

package anilist

// Writes the recorded-exchange oracle for mimamori-desktop's port of internal/anilist's HTTP
// code: Client.Do, Client.Viewer, Client.MediaByIDs, and through the adapters (Adapter,
// MetadataAdapter) List, Viewer (the account), Lookup, Search, Season, SaveEntry, DeleteEntry
// and SetProgress. Each case runs the real functions against an httptest server that serves
// a script of replies, and records every request (method, path, Authorization, Content-Type,
// Accept, the GraphQL query text and variables), every wait the client asked for (through
// the package's Now and Sleep hooks: a fake clock that the sleeps advance; nothing really
// sleeps) and each call's result or exact error text. No Go logic is copied here. Run
// (TZ=UTC: SaveEntry sends dates in local time):
// TZ=UTC ORACLE_OUT=/path/anilist_http.json go test ./internal/anilist -run TestWriteAnilistHTTPOracle -count=1

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/animelist"
	"github.com/Pnakoryn/mimamori/internal/metadata"
	"github.com/Pnakoryn/mimamori/internal/provider"
)

// hT0 is the fake clock's start.
var hT0 = time.Unix(1_800_000_000, 0).UTC()

type hReply struct {
	Status  int               `json:"status"`
	Headers map[string]string `json:"headers"`
	Body    string            `json:"body"`
}

type hRequest struct {
	Method    string            `json:"method"`
	Path      string            `json:"path"`
	Headers   map[string]string `json:"headers"`
	Query     string            `json:"query"`
	Variables json.RawMessage   `json:"variables"` // null when the body has none
}

// hCall is one call of a case: op names the function, args its arguments.
type hCall struct {
	Op   string         `json:"op"`
	Args map[string]any `json:"args"`
}

type hResult struct {
	Result any    `json:"result"`
	Error  string `json:"error"`
}

type hCase struct {
	name    string
	token   string // the client's (or the list instance's) token; "" sends none
	replies []hReply
	calls   []hCall
}

func hR(status int, body string, headers ...string) hReply {
	h := map[string]string{}
	for i := 0; i+1 < len(headers); i += 2 {
		h[headers[i]] = headers[i+1]
	}
	return hReply{Status: status, Headers: h, Body: body}
}

func hOK(body string, headers ...string) hReply { return hR(200, body, headers...) }

func hC(op string, args ...any) hCall {
	a := map[string]any{}
	for i := 0; i+1 < len(args); i += 2 {
		a[args[i].(string)] = args[i+1]
	}
	return hCall{Op: op, Args: a}
}

// The output shapes (the same as anilist_pure.json and metadata.json).
type hExtID struct {
	Namespace string `json:"namespace"`
	ID        string `json:"id"`
}

type hTitle struct {
	Text string `json:"text"`
	Kind string `json:"kind"`
}

type hAiring struct {
	Episode int     `json:"episode"`
	At      *string `json:"at"`
	AtUnix  *int64  `json:"at_unix"`
}

type hRelation struct {
	Type   string `json:"type"`
	Target hExtID `json:"target"`
}

type hMedia struct {
	ID         hExtID      `json:"id"`
	IDs        []hExtID    `json:"ids"`
	Titles     []hTitle    `json:"titles"`
	Format     string      `json:"format"`
	Status     string      `json:"status"`
	Episodes   int         `json:"episodes"`
	NextAiring *hAiring    `json:"next_airing"`
	Year       int         `json:"year"`
	Relations  []hRelation `json:"relations"`
	Cover      string      `json:"cover"`
}

func hID(e provider.ExternalID) hExtID { return hExtID{string(e.Namespace), e.ID} }

func hIDs(ids provider.IDs) []hExtID {
	out := []hExtID{}
	for _, e := range ids {
		out = append(out, hID(e))
	}
	return out
}

func hOut(m metadata.Media) hMedia {
	o := hMedia{ID: hID(m.ID), IDs: hIDs(m.IDs), Titles: []hTitle{}, Relations: []hRelation{},
		Format: string(m.Format), Status: string(m.Status), Episodes: m.Episodes, Year: m.Year, Cover: m.Cover}
	for _, t := range m.Titles {
		o.Titles = append(o.Titles, hTitle{t.Text, string(t.Kind)})
	}
	if a := m.NextAiring; a != nil {
		o.NextAiring = &hAiring{Episode: a.Episode}
		if !a.At.IsZero() {
			s, u := a.At.UTC().Format(time.RFC3339Nano), a.At.Unix()
			o.NextAiring.At, o.NextAiring.AtUnix = &s, &u
		}
	}
	for _, r := range m.Relations {
		o.Relations = append(o.Relations, hRelation{string(r.Type), hID(r.Target)})
	}
	return o
}

func hMedias(ms []metadata.Media) []hMedia {
	out := []hMedia{}
	for _, m := range ms {
		out = append(out, hOut(m))
	}
	return out
}

func hEntry(e animelist.Entry) map[string]any {
	var m any
	if e.Media != nil {
		m = hOut(*e.Media)
	}
	return map[string]any{"id": hID(e.ID), "ids": hIDs(e.IDs), "status": string(e.Status), "progress": e.Progress, "media": m}
}

func hUnix(t time.Time) *int64 {
	if t.IsZero() {
		return nil
	}
	u := t.Unix()
	return &u
}

func hErrText(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

// hExtIDArg reads an {"namespace","id"} argument.
func hExtIDArg(v any) provider.ExternalID {
	m := v.(map[string]string)
	return provider.ExternalID{Namespace: provider.Namespace(m["namespace"]), ID: m["id"]}
}

func hAt(s string) time.Time {
	t, err := time.Parse(time.RFC3339, s)
	if err != nil {
		panic(err)
	}
	return t
}

// hRun runs one case and returns its row.
func hRun(t *testing.T, c hCase) map[string]any {
	t.Helper()
	var (
		requests []hRequest
		next     int
	)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		var body struct {
			Query     string          `json:"query"`
			Variables json.RawMessage `json:"variables"`
		}
		if err := json.Unmarshal(raw, &body); err != nil {
			t.Errorf("%s: request body %q: %v", c.name, raw, err)
		}
		vars := json.RawMessage("null")
		if len(body.Variables) > 0 {
			var b bytes.Buffer
			if err := json.Compact(&b, body.Variables); err != nil {
				t.Errorf("%s: %v", c.name, err)
			}
			vars = b.Bytes()
		}
		h := map[string]string{}
		for _, k := range []string{"Authorization", "Content-Type", "Accept"} {
			if v := r.Header.Get(k); v != "" {
				h[k] = v
			}
		}
		requests = append(requests, hRequest{Method: r.Method, Path: r.URL.Path, Headers: h, Query: body.Query, Variables: vars})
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
		_, _ = io.WriteString(w, rep.Body)
	}))
	defer srv.Close()

	now := hT0
	var sleeps []int64
	clock := func() time.Time { return now }
	sleep := func(_ context.Context, d time.Duration) error {
		if d > 0 {
			sleeps = append(sleeps, int64(d))
			now = now.Add(d)
		}
		return nil
	}
	token := c.token
	client := New(Options{URL: srv.URL, HTTPClient: srv.Client(), Token: StaticToken(token), Now: clock, Sleep: sleep})
	deps := provider.Deps{HTTP: srv.Client(), Now: clock, Secret: func(context.Context, string) (string, error) { return token, nil }}
	var (
		list animelist.Provider
		meta metadata.Provider
	)
	getList := func() animelist.Provider {
		if list == nil {
			p, err := Adapter(WithSleep(sleep)).New(provider.Instance{Kind: provider.KindList, Name: Type, Type: Type,
				Settings: map[string]any{"url": srv.URL}}, deps)
			if err != nil {
				t.Fatal(err)
			}
			list = p
		}
		return list
	}
	getMeta := func() metadata.Provider {
		if meta == nil {
			p, err := MetadataAdapter(WithSleep(sleep)).New(provider.Instance{Kind: provider.KindMetadata, Name: Type, Type: Type,
				Settings: map[string]any{"url": srv.URL}}, provider.Deps{HTTP: srv.Client(), Now: clock})
			if err != nil {
				t.Fatal(err)
			}
			meta = p
		}
		return meta
	}

	ctx := context.Background()
	var results []hResult
	for _, call := range c.calls {
		var (
			res any
			err error
		)
		a := call.Args
		switch call.Op {
		case "do":
			var out json.RawMessage
			var vars any
			if v, ok := a["variables"]; ok {
				vars = v
			}
			err = client.Do(ctx, a["query"].(string), vars, &out)
			if err == nil {
				res = out
			}
		case "viewer":
			var u User
			if u, err = client.Viewer(ctx); err == nil {
				res = map[string]any{"id": u.ID, "name": u.Name, "score_format": u.MediaListOptions.ScoreFormat}
			}
		case "media_by_ids":
			var ms []Media
			ms, err = client.MediaByIDs(ctx, a["ids"].([]int64))
			conv := []hMedia{}
			for _, m := range ms {
				conv = append(conv, hOut(toMedia(m)))
			}
			res = conv
		case "rate_limit":
			n, ok := client.RateLimit()
			res = map[string]any{"remaining": n, "known": ok}
		case "list":
			var sts []animelist.Status
			for _, s := range a["statuses"].([]string) {
				sts = append(sts, animelist.Status(s))
			}
			var es []animelist.Entry
			if es, err = getList().List(ctx, sts); err == nil {
				rows := []any{}
				for _, e := range es {
					rows = append(rows, hEntry(e))
				}
				res = rows
			}
		case "account":
			var acc animelist.Account
			if acc, err = getList().Viewer(ctx); err == nil {
				res = map[string]any{"id": acc.ID, "name": acc.Name, "expires_unix": hUnix(acc.Expires), "score_format": acc.ScoreFormat}
			}
		case "lookup":
			var ids []provider.ExternalID
			for _, v := range a["ids"].([]map[string]string) {
				ids = append(ids, hExtIDArg(v))
			}
			var ms []metadata.Media
			if ms, err = getMeta().Lookup(ctx, ids); err == nil {
				res = hMedias(ms)
			}
		case "search":
			var ms []metadata.Media
			if ms, err = getMeta().(metadata.Searcher).Search(ctx, a["query"].(string)); err == nil {
				res = hMedias(ms)
			}
		case "season":
			var es []metadata.SeasonEntry
			if es, err = getMeta().(metadata.SeasonLister).Season(ctx, a["season"].(string), a["year"].(int)); err == nil {
				rows := []any{}
				for _, e := range es {
					rows = append(rows, map[string]any{"media": hOut(e.Media), "start_unix": hUnix(e.Start)})
				}
				res = rows
			}
		case "save_entry":
			u := animelist.EntryUpdate{Status: animelist.Status(a["status"].(string))}
			if v, ok := a["progress"]; ok {
				n := v.(int)
				u.Progress = &n
			}
			if v, ok := a["score"]; ok {
				f := v.(float64)
				u.Score = &f
			}
			if v, ok := a["started_at"]; ok {
				at := hAt(v.(string))
				u.StartedAt = &at
			}
			if v, ok := a["completed_at"]; ok {
				at := hAt(v.(string))
				u.CompletedAt = &at
			}
			var e animelist.Entry
			if e, err = getList().(animelist.ListWriter).SaveEntry(ctx, hExtIDArg(a["id"]), u); err == nil {
				res = hEntry(e)
			}
		case "delete_entry":
			err = getList().(animelist.ListWriter).DeleteEntry(ctx, hExtIDArg(a["id"]))
		case "set_progress":
			err = getList().(animelist.ProgressWriter).SetProgress(ctx, hExtIDArg(a["id"]), a["progress"].(int),
				animelist.Status(a["status"].(string)))
		default:
			t.Fatalf("%s: unknown op %s", c.name, call.Op)
		}
		results = append(results, hResult{Result: res, Error: hErrText(err)})
	}
	if requests == nil {
		requests = []hRequest{}
	}
	if sleeps == nil {
		sleeps = []int64{}
	}
	replies := c.replies
	if replies == nil {
		replies = []hReply{}
	}
	return map[string]any{"case": c.name, "token": c.token, "start_unix": hT0.Unix(), "replies": replies, "calls": c.calls,
		"requests": requests, "sleeps_ns": sleeps, "results": results, "unused_replies": len(c.replies) - next}
}

// hMediaJSON is a small valid AniList media with the given id.
func hMediaJSON(id int) string {
	return fmt.Sprintf(`{"id":%d,"idMal":%d,"title":{"romaji":"Show %d","english":null,"native":"ショー%d"},"synonyms":[],"format":"TV","status":"FINISHED","episodes":12,"seasonYear":2020,"startDate":{"year":2020,"month":1,"day":5},"nextAiringEpisode":null,"coverImage":{"large":"https://img.test/%d.jpg"},"relations":{"edges":[{"relationType":"SEQUEL","node":{"id":%d}}]}}`,
		id, id+100000, id, id, id, id+1)
}

func hPage(next bool, media ...string) string {
	return fmt.Sprintf(`{"data":{"Page":{"pageInfo":{"hasNextPage":%v},"media":[%s]}}}`, next, strings.Join(media, ","))
}

func hChunk(next bool, entries ...string) string {
	return fmt.Sprintf(`{"data":{"MediaListCollection":{"hasNextChunk":%v,"lists":[{"entries":[%s]}]}}}`, next, strings.Join(entries, ","))
}

func hListEntry(status string, progress, id int) string {
	return fmt.Sprintf(`{"status":%q,"progress":%d,"media":%s}`, status, progress, hMediaJSON(id))
}

const hViewer = `{"data":{"Viewer":{"id":42,"name":"alice","mediaListOptions":{"scoreFormat":"POINT_10_DECIMAL"}}}}`

func hSaved(status string, progress, id int) string {
	return fmt.Sprintf(`{"data":{"SaveMediaListEntry":{"id":9001,"status":%q,"progress":%d,"media":%s}}}`, status, progress, hMediaJSON(id))
}

func hAL(id string) map[string]string { return map[string]string{"namespace": "anilist", "id": id} }

func TestWriteAnilistHTTPOracle(t *testing.T) {
	out := os.Getenv("ORACLE_OUT")
	if out == "" {
		t.Skip("ORACLE_OUT not set")
	}
	if _, off := time.Now().Zone(); off != 0 {
		t.Fatal("run with TZ=UTC: SaveEntry sends dates in local time")
	}
	readFixture := func(name string) string {
		b, err := os.ReadFile(filepath.Join("testdata", name))
		if err != nil {
			t.Fatal(err)
		}
		return string(b)
	}
	chunk1, chunk2 := readFixture("list_chunk1.json"), readFixture("list_chunk2.json")
	jwtTok := pJWTh(`{"alg":"RS256"}`, `{"exp":1830000000,"sub":"42"}`)
	const q = `query { Viewer { id } }`
	long := "x" + strings.Repeat("é", 150) // 301 bytes: the 200-byte snippet cuts a rune in two
	reset := fmt.Sprint(hT0.Unix() + 30)

	var cases []hCase
	add := func(name, token string, replies []hReply, calls ...hCall) {
		cases = append(cases, hCase{name: name, token: token, replies: replies, calls: calls})
	}
	do := hC("do", "query", q)
	doVars := func(v map[string]any) hCall {
		return hC("do", "query", `query ($id: Int) { Media(id: $id) { id } }`, "variables", v)
	}

	// --- Client.Do.
	add("do: ok", "tok", []hReply{hOK(`{"data":{"Viewer":{"id":1}}}`)}, do)
	add("do: no token sends no Authorization", "", []hReply{hOK(`{"data":{}}`)}, do)
	add("do: variables", "tok", []hReply{hOK(`{"data":{"Media":{"id":5}}}`)}, doVars(map[string]any{"id": 5}))
	add("do: data null", "tok", []hReply{hOK(`{"data":null}`)}, do)
	add("do: no data key", "tok", []hReply{hOK(`{}`)}, do)
	add("do: bad JSON", "tok", []hReply{hOK(`not json`)}, do)
	add("do: empty body", "tok", []hReply{hOK(``)}, do)
	add("do: data of a wrong type", "tok", []hReply{hOK(`{"data":"x"}`)}, do)
	add("do: 429 with Retry-After then ok", "tok", []hReply{hR(429, `{"errors":[{"message":"Too Many Requests.","status":429}]}`, "Retry-After", "3"), hOK(`{"data":{}}`)}, do)
	add("do: 429 without Retry-After then ok", "tok", []hReply{hR(429, ``), hOK(`{"data":{}}`)}, do)
	add("do: 429 Retry-After padded", "tok", []hReply{hR(429, ``, "Retry-After", " 7 "), hOK(`{"data":{}}`)}, do)
	add("do: 429 Retry-After 0", "tok", []hReply{hR(429, ``, "Retry-After", "0"), hOK(`{"data":{}}`)}, do)
	add("do: 429 Retry-After negative", "tok", []hReply{hR(429, ``, "Retry-After", "-5"), hOK(`{"data":{}}`)}, do)
	add("do: 429 Retry-After garbage", "tok", []hReply{hR(429, ``, "Retry-After", "soon"), hOK(`{"data":{}}`)}, do)
	add("do: 429 Retry-After past HTTP date", "tok", []hReply{hR(429, ``, "Retry-After", "Wed, 21 Oct 2015 07:28:00 GMT"), hOK(`{"data":{}}`)}, do)
	add("do: 429 four times", "tok", []hReply{hR(429, `{"errors":[{"message":"Too Many Requests.","status":429}]}`, "Retry-After", "2"),
		hR(429, ``, "Retry-After", "2"), hR(429, ``, "Retry-After", "2"), hR(429, `slow down`, "Retry-After", "2")}, do)
	add("do: 500 then ok", "tok", []hReply{hR(500, `oops`), hOK(`{"data":{}}`)}, do)
	add("do: 500 502 503 then ok", "tok", []hReply{hR(500, ``), hR(502, ``), hR(503, ``), hOK(`{"data":{}}`)}, do)
	add("do: 5xx four times", "tok", []hReply{hR(500, `a`), hR(502, `b`), hR(503, `c`), hR(504, `<html>Gateway Timeout</html>`)}, do)
	add("do: 500 with GraphQL errors", "tok", []hReply{hR(500, `{"errors":[{"message":"Internal Server Error","status":500}]}`), hR(500, `{"errors":[{"message":"x"},{"message":"y"}]}`),
		hR(500, ``), hR(500, `{"errors":[{"message":"Internal Server Error","status":500}]}`)}, do)
	add("do: 429 then 500 then ok", "tok", []hReply{hR(429, ``, "Retry-After", "1"), hR(500, ``), hOK(`{"data":{}}`)}, do)
	add("do: 400 is not retried", "tok", []hReply{hR(400, `{"errors":[{"message":"Validation error","status":400},{"message":"second","status":400}]}`)}, do)
	add("do: 404 is not retried", "tok", []hReply{hR(404, `{"errors":[{"message":"Not Found.","status":404}]}`)}, do)
	add("do: 403 with a plain body", "tok", []hReply{hR(403, "  Forbidden \n")}, do)
	add("do: long body is cut", "tok", []hReply{hR(418, long)}, do)
	add("do: long ASCII body is cut", "tok", []hReply{hR(418, strings.Repeat("x", 250))}, do)
	add("do: 200 with GraphQL errors", "tok", []hReply{hOK(`{"data":null,"errors":[{"message":"Not Found.","status":404}]}`)}, do)
	add("do: 200 with errors and data", "tok", []hReply{hOK(`{"data":{"Viewer":{"id":1}},"errors":[{"message":"partial"}]}`)}, do)
	add("do: 401", "tok", []hReply{hR(401, `{"errors":[{"message":"Invalid token","status":401}]}`)}, do)
	add("do: 401 without body", "tok", []hReply{hR(401, ``)}, do)
	add("do: 400 invalid token message", "tok", []hReply{hR(400, `{"errors":[{"message":"INVALID TOKEN provided","status":400}]}`)}, do)
	add("do: 200 with an error of status 401", "tok", []hReply{hOK(`{"errors":[{"message":"Unauthorized.","status":401}]}`)}, do)
	add("do: 429 with 401 errors", "tok", []hReply{hR(429, `{"errors":[{"message":"Invalid token","status":401}]}`, "Retry-After", "1"), hOK(`{"data":{}}`)}, do)
	// The limiter.
	add("limiter: remaining 0 with reset waits for the reset", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "0", "X-RateLimit-Reset", reset), hOK(`{"data":{}}`, "X-RateLimit-Remaining", "89")},
		do, hC("rate_limit"), do, hC("rate_limit"))
	add("limiter: remaining 0 without reset waits a minute", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "0"), hOK(`{"data":{}}`)}, do, do, hC("rate_limit"))
	add("limiter: reset in the past", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "0", "X-RateLimit-Reset", fmt.Sprint(hT0.Unix()-10)), hOK(`{"data":{}}`), hOK(`{"data":{}}`)}, do, do, hC("rate_limit"), do)
	add("limiter: bad reset falls back to a minute", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "0", "X-RateLimit-Reset", "soon"), hOK(`{"data":{}}`)}, do, do)
	add("limiter: remaining left means no wait", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "5", "X-RateLimit-Reset", reset), hOK(`{"data":{}}`)}, hC("rate_limit"), do, hC("rate_limit"), do)
	add("limiter: negative remaining", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "-1", "X-RateLimit-Reset", reset), hOK(`{"data":{}}`)}, do, do)
	add("limiter: unreadable remaining is ignored", "tok",
		[]hReply{hOK(`{"data":{}}`, "X-RateLimit-Remaining", "many"), hOK(`{"data":{}}`)}, do, hC("rate_limit"), do)
	add("limiter: 429 blocks the next call too", "tok",
		[]hReply{hR(429, ``, "Retry-After", "10"), hOK(`{"data":{}}`), hOK(`{"data":{}}`)}, do, do)
	add("limiter: Retry-After longer than the reset", "tok",
		[]hReply{hR(429, ``, "Retry-After", "90", "X-RateLimit-Remaining", "0", "X-RateLimit-Reset", reset), hOK(`{"data":{}}`)}, do)
	add("limiter: reset longer than Retry-After", "tok",
		[]hReply{hR(429, ``, "Retry-After", "5", "X-RateLimit-Remaining", "0", "X-RateLimit-Reset", reset), hOK(`{"data":{}}`)}, do)

	// --- Viewer and the account.
	add("viewer: ok", "tok", []hReply{hOK(hViewer)}, hC("viewer"))
	add("viewer: null", "tok", []hReply{hOK(`{"data":{"Viewer":null}}`)}, hC("viewer"))
	add("viewer: 401", "tok", []hReply{hR(401, ``)}, hC("viewer"))
	add("account: JWT token has an expiry", jwtTok, []hReply{hOK(hViewer)}, hC("account"))
	add("account: opaque token", "opaque", []hReply{hOK(hViewer)}, hC("account"))
	add("account: no token makes no request", "", nil, hC("account"))
	add("account: token is an OAuth record", `{"access_token":"rec-tok","refresh_token":"r"}`, []hReply{hOK(hViewer)}, hC("account"))
	add("account: unreadable OAuth record", `{"refresh_token":"r"}`, nil, hC("account"))

	// --- FetchList through List.
	add("list: the chunk fixtures", "tok", []hReply{hOK(hViewer), hOK(chunk1), hOK(chunk2)}, hC("list", "statuses", []string{}))
	add("list: statuses are sent", "tok", []hReply{hOK(hViewer), hOK(chunk2)}, hC("list", "statuses", []string{"CURRENT", "REPEATING"}))
	add("list: one chunk", "tok", []hReply{hOK(hViewer), hOK(hChunk(false, hListEntry("CURRENT", 3, 11), hListEntry("PLANNING", 0, 12)))}, hC("list", "statuses", []string{}))
	add("list: empty", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaListCollection":{"hasNextChunk":false,"lists":[]}}}`)}, hC("list", "statuses", []string{}))
	add("list: dedupe across lists and chunks, id 0 dropped", "tok", []hReply{hOK(hViewer),
		hOK(`{"data":{"MediaListCollection":{"hasNextChunk":true,"lists":[{"entries":[` + hListEntry("CURRENT", 1, 21) + `,` + hListEntry("COMPLETED", 9, 21) + `]},{"entries":[` +
			hListEntry("PAUSED", 2, 22) + `,{"status":"CURRENT","progress":1,"media":{"id":0}}]}]}}}`),
		hOK(hChunk(false, hListEntry("DROPPED", 4, 22), hListEntry("REPEATING", 5, 23)))}, hC("list", "statuses", []string{}))
	twenty := []hReply{hOK(hViewer)}
	for i := range 20 {
		twenty = append(twenty, hOK(hChunk(true, hListEntry("CURRENT", 1, 100+i))))
	}
	add("list: more than 20 chunks", "tok", twenty, hC("list", "statuses", []string{}))
	nineteen := []hReply{hOK(hViewer)}
	for i := range 19 {
		nineteen = append(nineteen, hOK(hChunk(true, hListEntry("CURRENT", 1, 200+i))))
	}
	nineteen = append(nineteen, hOK(hChunk(false, hListEntry("CURRENT", 1, 300))))
	add("list: exactly 20 chunks", "tok", nineteen, hC("list", "statuses", []string{}))
	add("list: a failing media fails the list", "tok", []hReply{hOK(hViewer),
		hOK(hChunk(false, hListEntry("CURRENT", 1, 31), `{"status":"CURRENT","progress":1,"media":{"id":32,"title":{"romaji":"Bad"},"format":"SERIES"}}`))}, hC("list", "statuses", []string{}))
	add("list: viewer fails", "tok", []hReply{hR(401, ``)}, hC("list", "statuses", []string{}))
	add("list: a chunk fails", "tok", []hReply{hOK(hViewer), hOK(hChunk(true, hListEntry("CURRENT", 1, 41))), hR(400, `{"errors":[{"message":"bad chunk"}]}`)}, hC("list", "statuses", []string{}))
	add("list: no token", "", nil, hC("list", "statuses", []string{}))
	add("list: odd statuses and progress pass through", "tok", []hReply{hOK(hViewer),
		hOK(hChunk(false, hListEntry("", 0, 81), hListEntry("weird", -1, 82), hListEntry("REPEATING", 3, 83)))}, hC("list", "statuses", []string{}))
	add("list: a media with blank titles fails the list", "tok", []hReply{hOK(hViewer),
		hOK(hChunk(false, hListEntry("CURRENT", 1, 84), `{"status":"PLANNING","progress":0,"media":{"id":85,"title":{"romaji":" ","english":"\t","native":""},"synonyms":["  "]}}`))},
		hC("list", "statuses", []string{}))

	// --- MediaByIDs, Lookup, Search, Season.
	var ids51 []int64
	var media51 []string
	for i := range 51 {
		ids51 = append(ids51, int64(500+i))
		media51 = append(media51, hMediaJSON(500+i))
	}
	add("media_by_ids: one batch", "", []hReply{hOK(hPage(false, hMediaJSON(1), hMediaJSON(2)))}, hC("media_by_ids", "ids", []int64{1, 2, 3}))
	add("media_by_ids: 51 ids in two batches", "", []hReply{hOK(hPage(false, media51[:50]...)), hOK(hPage(false, media51[50]))}, hC("media_by_ids", "ids", ids51))
	add("media_by_ids: none", "", nil, hC("media_by_ids", "ids", []int64{}))
	add("media_by_ids: second batch fails", "", []hReply{hOK(hPage(false, media51[:50]...)), hR(400, `{"errors":[{"message":"nope"}]}`)}, hC("media_by_ids", "ids", ids51))
	var look51 []map[string]string
	for i := range 51 {
		look51 = append(look51, hAL(fmt.Sprint(600+i)))
	}
	add("lookup: mixed namespaces and malformed IDs", "", []hReply{hOK(hPage(false, hMediaJSON(10), hMediaJSON(11))), hOK(hPage(false, hMediaJSON(11), hMediaJSON(12)))},
		hC("lookup", "ids", []map[string]string{hAL("10"), hAL("11"), {"namespace": "mal", "id": "100011"}, {"namespace": "mal", "id": "100012"},
			hAL("0"), hAL("-3"), hAL("abc"), hAL("01"), {"namespace": "kitsu", "id": "7"}, hAL("")}))
	add("lookup: 51 IDs in two batches", "", []hReply{hOK(hPage(false, hMediaJSON(600))), hOK(hPage(false, hMediaJSON(650)))}, hC("lookup", "ids", look51))
	add("lookup: nothing to ask", "", nil, hC("lookup", "ids", []map[string]string{{"namespace": "kitsu", "id": "1"}}))
	add("lookup: bad media are left out", "", []hReply{hOK(hPage(false, `{"id":0,"title":{"romaji":"Zero"}}`, `{"id":13,"title":{"romaji":" "}}`, hMediaJSON(14)))},
		hC("lookup", "ids", []map[string]string{hAL("13"), hAL("14")}))
	add("lookup: error", "", []hReply{hR(400, `{"errors":[{"message":"bad"}]}`)}, hC("lookup", "ids", []map[string]string{hAL("1")}))
	add("search: hits", "", []hReply{hOK(hPage(false, hMediaJSON(20), `{"id":0}`, `{"id":21,"title":{},"format":"TV"}`, hMediaJSON(22)))}, hC("search", "query", "Frieren"))
	add("search: no hits", "", []hReply{hOK(hPage(false))}, hC("search", "query", "  x  "))
	add("search: error", "", []hReply{hR(500, ``), hR(500, ``), hR(500, ``), hR(500, `down`)}, hC("search", "query", "q"))
	add("season: two pages", "", []hReply{
		hOK(hPage(true, `{"id":10,"title":{"romaji":"Show 1"},"format":"TV","status":"RELEASING","startDate":{"year":2027,"month":1,"day":8},"relations":{"edges":[]}}`,
			`{"id":11,"title":{"romaji":"Part 1"},"format":"TV","status":"RELEASING","startDate":{"year":2027,"month":1},"relations":{"edges":[]}}`,
			`{"id":0,"title":{"romaji":"Broken"},"format":"TV"}`)),
		hOK(hPage(true, `{"id":20,"title":{"romaji":"Show 2"},"format":"TV","startDate":{"year":2027,"month":2,"day":30}}`, `{"id":21,"format":"SERIES","title":{"romaji":"Bad"}}`)),
	}, hC("season", "season", "WINTER", "year", 2027))
	add("season: stops without a next page", "", []hReply{hOK(hPage(false, hMediaJSON(30)))}, hC("season", "season", "FALL", "year", 2026))
	add("season: unknown name makes no request", "", nil, hC("season", "season", "winter", "year", 2027))
	add("season: error", "", []hReply{hR(400, `{"errors":[{"message":"bad season"}]}`)}, hC("season", "season", "SPRING", "year", 2027))
	var dated []string
	for i, d := range []string{`{"year":2027,"month":13,"day":1}`, `{"year":2027,"month":0,"day":0}`, `{"year":2027,"month":-1,"day":1}`,
		`{"year":2027,"month":12,"day":32}`, `{"year":2027,"month":1,"day":400}`, `{"year":2028,"month":2,"day":29}`,
		`{"year":0,"month":1,"day":1}`, `{"year":-1,"month":6,"day":15}`, `{"year":2027,"month":null,"day":1}`,
		`{"year":2027,"month":4}`, `{"year":2027,"month":2,"day":30}`} {
		dated = append(dated, fmt.Sprintf(`{"id":%d,"title":{"romaji":"Dated %d"},"format":"TV","startDate":%s}`, 70+i, i, d))
	}
	add("season: start date variants", "", []hReply{hOK(hPage(false, dated...))}, hC("season", "season", "WINTER", "year", 2027))
	add("season: failing check and no titles are left out", "", []hReply{hOK(hPage(false,
		`{"id":41,"title":{"romaji":"S"},"format":"SERIES","startDate":{"year":2027,"month":1,"day":1}}`,
		`{"id":42,"startDate":{"year":2027,"month":1,"day":1}}`,
		hMediaJSON(43)))}, hC("season", "season", "SUMMER", "year", 2027))

	// --- Writes.
	add("save_entry: status only", "tok", []hReply{hOK(hSaved("PLANNING", 0, 40))}, hC("save_entry", "id", hAL("40"), "status", "PLANNING"))
	add("save_entry: everything", "tok", []hReply{hOK(hSaved("COMPLETED", 12, 41))}, hC("save_entry", "id", hAL("41"), "status", "COMPLETED",
		"progress", 12, "score", 7.5, "started_at", "2026-01-05T12:00:00Z", "completed_at", "2026-03-30T12:00:00Z"))
	add("save_entry: score 0 is not sent", "tok", []hReply{hOK(hSaved("CURRENT", 0, 42))}, hC("save_entry", "id", hAL("42"), "status", "CURRENT", "progress", 0, "score", 0.0))
	add("save_entry: unknown status makes no request", "tok", nil, hC("save_entry", "id", hAL("43"), "status", "WATCHING"))
	add("save_entry: negative progress makes no request", "tok", nil, hC("save_entry", "id", hAL("43"), "status", "CURRENT", "progress", -1))
	add("save_entry: not an AniList ID", "tok", nil, hC("save_entry", "id", map[string]string{"namespace": "mal", "id": "5"}, "status", "CURRENT"))
	add("save_entry: invalid ID", "tok", nil, hC("save_entry", "id", hAL("007"), "status", "CURRENT"))
	add("save_entry: not found", "tok", []hReply{hR(404, `{"errors":[{"message":"Not Found.","status":404}]}`)}, hC("save_entry", "id", hAL("44"), "status", "CURRENT"))
	add("save_entry: not found inside a 200", "tok", []hReply{hOK(`{"data":{"SaveMediaListEntry":null},"errors":[{"message":"Not Found."}]}`)}, hC("save_entry", "id", hAL("44"), "status", "CURRENT"))
	add("save_entry: validation error", "tok", []hReply{hR(400, `{"errors":[{"message":"validation","status":400}]}`)}, hC("save_entry", "id", hAL("45"), "status", "CURRENT"))
	add("save_entry: no entry returned", "tok", []hReply{hOK(`{"data":{"SaveMediaListEntry":null}}`)}, hC("save_entry", "id", hAL("46"), "status", "CURRENT"))
	add("save_entry: another media returned", "tok", []hReply{hOK(hSaved("CURRENT", 0, 99))}, hC("save_entry", "id", hAL("47"), "status", "CURRENT"))
	add("save_entry: returned media fails its check", "tok", []hReply{hOK(`{"data":{"SaveMediaListEntry":{"status":"CURRENT","progress":0,"media":{"id":48,"title":{"romaji":"X"},"format":"SERIES"}}}}`)},
		hC("save_entry", "id", hAL("48"), "status", "CURRENT"))
	add("save_entry: no token", "", nil, hC("save_entry", "id", hAL("49"), "status", "CURRENT"))
	add("delete_entry: on the list", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaList":{"id":777}}}`), hOK(`{"data":{"DeleteMediaListEntry":{"deleted":true}}}`)},
		hC("delete_entry", "id", hAL("50")))
	add("delete_entry: not on the list (404)", "tok", []hReply{hOK(hViewer), hR(404, `{"errors":[{"message":"Not Found.","status":404}]}`)}, hC("delete_entry", "id", hAL("51")))
	add("delete_entry: MediaList null", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaList":null}}`)}, hC("delete_entry", "id", hAL("52")))
	add("delete_entry: entry id 0", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaList":{"id":0}}}`)}, hC("delete_entry", "id", hAL("53")))
	add("delete_entry: not deleted", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaList":{"id":778}}}`), hOK(`{"data":{"DeleteMediaListEntry":{"deleted":false}}}`)},
		hC("delete_entry", "id", hAL("54")))
	add("delete_entry: removed meanwhile", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaList":{"id":779}}}`), hR(404, `{"errors":[{"message":"Not Found."}]}`)},
		hC("delete_entry", "id", hAL("55")))
	add("delete_entry: delete fails", "tok", []hReply{hOK(hViewer), hOK(`{"data":{"MediaList":{"id":780}}}`), hR(400, `{"errors":[{"message":"denied"}]}`)},
		hC("delete_entry", "id", hAL("56")))
	add("delete_entry: lookup fails", "tok", []hReply{hOK(hViewer), hR(400, `{"errors":[{"message":"bad lookup"}]}`)}, hC("delete_entry", "id", hAL("57")))
	add("delete_entry: invalid ID makes no request", "tok", nil, hC("delete_entry", "id", hAL("+5")))
	add("set_progress: ok", "tok", []hReply{hOK(hSaved("CURRENT", 6, 60))}, hC("set_progress", "id", hAL("60"), "progress", 6, "status", "CURRENT"))
	add("set_progress: negative", "tok", nil, hC("set_progress", "id", hAL("61"), "progress", -2, "status", "CURRENT"))
	add("set_progress: error", "tok", []hReply{hR(401, ``)}, hC("set_progress", "id", hAL("62"), "progress", 1, "status", "COMPLETED"))

	b := []byte("[\n")
	for i, c := range cases {
		j, err := json.Marshal(hRun(t, c))
		if err != nil {
			t.Fatal(err)
		}
		b = append(b, j...)
		if i < len(cases)-1 {
			b = append(b, ',')
		}
		b = append(b, '\n')
	}
	b = append(b, "]\n"...)
	if err := os.WriteFile(out, b, 0o600); err != nil {
		t.Fatal(err)
	}
}

// pJWTh is a JWT with the given header and claims and a fake signature.
func pJWTh(header, claims string) string {
	enc := func(s string) string { return base64.RawURLEncoding.EncodeToString([]byte(s)) }
	return enc(header) + "." + enc(claims) + ".sig"
}
