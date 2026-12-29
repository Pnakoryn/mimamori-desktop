// SPDX-License-Identifier: GPL-3.0-or-later

package covers

// Writes the Go oracle for mimamori-desktop's port of internal/covers (#68, step 7): the pure
// SafeName, allowedURL (the AniList host allowlist) and FileOf, and Fetch, FetchAniList,
// PruneAniList and Remove over a real folder and an httptest image host. Small is not ported
// (the desktop UI scales covers itself), so it has no cases.
//
// The allowlist admits only https://s4.anilist.co, so the httptest host is reached as the
// package's own tests reach it: through the unexported fetch and fetchAniList with an allow
// function. call.allow is "prefix" (a URL starting with the test host's) or "real"
// (allowedURL, the exported Fetch and FetchAniList).
//
// Shape: {"masked": [], "cases": [{"name", "seed": {table: [row]}, "files": [file], "server":
// {path: reply}, "call", "want": {"result", "error", "error_kind", "tables", "files",
// "requests"}}]}.
//   - URLs: "{srv}" stands for the test host ("http://127.0.0.1:<port>"), in the seed, the
//     call and want.tables; "{root}" for the case's folder in error texts.
//   - files: path (relative to the case's folder; covers are under "covers/"), content
//     (base64, or "gen": {"repeat", "n"}) and mtime (Unix seconds); a path ending in "/" is a
//     folder. want.files is every file after the call: path, size, sha256 (a ".cover-*" temp
//     file never stays).
//   - server: path → {"status", "content_type", "location", "body"} (body as files'
//     content); another path is a 404. want.requests are the paths asked for, sorted.
//   - error_kind: "exact" (the text), "not_found" (a missing file: the port's own text),
//     "prefix" (starts with error_prefix), "any".
//
// Needs storedump_oracle_test.go next to it (package covers). Run:
// ORACLE_OUT=/path/store_covers.json go test ./internal/covers -run TestWriteStoreCoversOracle -count=1

import (
	"bytes"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/color/palette"
	"image/gif"
	"image/png"
	"io/fs"
	"math/rand/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/Pnakoryn/mimamori/internal/store"
	"github.com/Pnakoryn/mimamori/internal/store/storetest"
)

const scNow = 1791720000 // 2026-10-11T12:00:00Z

type scCase struct {
	Name   string             `json:"name"`
	Seed   map[string][]sdRow `json:"seed"`
	Files  []scFile           `json:"files"`
	Server map[string]scReply `json:"server"`
	Call   map[string]any     `json:"call"`
	Want   scWant             `json:"want"`
}

type scWant struct {
	Result      any                `json:"result"`
	Error       string             `json:"error,omitempty"`
	ErrorKind   string             `json:"error_kind,omitempty"`
	ErrorPrefix string             `json:"error_prefix,omitempty"`
	Tables      map[string][]sdRow `json:"tables"`
	Files       []scOutFile        `json:"files"`
	Requests    []string           `json:"requests"`
}

type scGen struct {
	Repeat string `json:"repeat"`
	N      int    `json:"n"`
}

type scBody struct {
	B64 *string `json:"b64,omitempty"`
	Gen *scGen  `json:"gen,omitempty"`
}

func (b scBody) bytes() []byte {
	if b.Gen != nil {
		return []byte(strings.Repeat(b.Gen.Repeat, b.Gen.N))
	}
	if b.B64 == nil {
		return nil
	}
	raw, err := base64.StdEncoding.DecodeString(*b.B64)
	if err != nil {
		panic(err)
	}
	return raw
}

func scB(raw []byte) scBody {
	s := base64.StdEncoding.EncodeToString(raw)
	return scBody{B64: &s}
}

type scFile struct {
	Path    string `json:"path"`
	Content scBody `json:"content"`
	Mtime   int64  `json:"mtime"`
}

type scReply struct {
	Status      int    `json:"status"`
	ContentType string `json:"content_type"`
	Location    string `json:"location,omitempty"`
	Body        scBody `json:"body"`
}

type scOutFile struct {
	Path   string  `json:"path"`
	Size   *int64  `json:"size"`
	SHA256 *string `json:"sha256"`
}

// ---- images ----

func scPNG(w, h int, gray bool) []byte {
	var img image.Image
	if gray {
		g := image.NewGray(image.Rect(0, 0, w, h))
		for i := range g.Pix {
			g.Pix[i] = 0x80
		}
		img = g
	} else {
		m := image.NewNRGBA(image.Rect(0, 0, w, h))
		for y := range h {
			for x := range w {
				m.SetNRGBA(x, y, color.NRGBA{R: uint8(x * 255 / max(1, w-1)), G: uint8(y * 255 / max(1, h-1)),
					B: uint8((x ^ y) & 0xff), A: uint8(128 + (x+y)%128)})
			}
		}
		img = m
	}
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		panic(err)
	}
	return buf.Bytes()
}

func scGIF(w, h int) []byte {
	m := image.NewPaletted(image.Rect(0, 0, w, h), palette.Plan9)
	for y := range h {
		for x := range w {
			m.SetColorIndex(x, y, uint8((x/4+y/4)%256))
		}
	}
	var buf bytes.Buffer
	if err := gif.Encode(&buf, m, nil); err != nil {
		panic(err)
	}
	return buf.Bytes()
}

// ---- worlds ----

type scSeries struct {
	id        int64
	url, file string // url may hold {srv}
}

type scWorld struct {
	series []scSeries
	files  []scFile
	server map[string]scReply
}

type scEnv struct {
	st    *store.Store
	sdir  string // the store's folder
	dir   string // the case's folder
	srv   *httptest.Server
	mu    sync.Mutex
	asked []string
}

func (e *scEnv) url(s string) string { return strings.ReplaceAll(s, "{srv}", e.srv.URL) }

func (w scWorld) build(t *testing.T) *scEnv {
	t.Helper()
	ctx := context.Background()
	sdir := storetest.Dir(t)
	st, err := store.Open(ctx, sdir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	e := &scEnv{st: st, sdir: sdir, dir: t.TempDir()}
	e.srv = httptest.NewServer(http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		e.mu.Lock()
		e.asked = append(e.asked, r.URL.Path)
		e.mu.Unlock()
		rep, ok := w.server[r.URL.Path]
		if !ok {
			http.NotFound(rw, r)
			return
		}
		if rep.ContentType != "" {
			rw.Header().Set("Content-Type", rep.ContentType)
		} else {
			rw.Header()["Content-Type"] = nil // no sniffing
		}
		if rep.Location != "" {
			rw.Header().Set("Location", rep.Location)
		}
		rw.WriteHeader(rep.Status)
		_, _ = rw.Write(rep.Body.bytes())
	}))
	t.Cleanup(e.srv.Close)
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, s := range w.series {
		must(st.UpsertSeries(ctx, store.Series{ID: s.id, TitleRomaji: fmt.Sprint("Series ", s.id), CoverURL: e.url(s.url),
			Monitored: true}))
		if s.file != "" {
			must(st.SetSeriesCoverFile(ctx, s.id, e.url(s.url), s.file))
		}
	}
	db, err := sql.Open("sqlite", filepath.Join(sdir, "mimamori.db"))
	must(err)
	_, err = db.ExecContext(ctx, `UPDATE series SET updated_at = 1767225600`)
	must(err)
	must(db.Close())
	e.dir, _ = filepath.EvalSymlinks(e.dir)
	for _, f := range w.files {
		p := filepath.Join(e.dir, filepath.FromSlash(f.Path))
		if strings.HasSuffix(f.Path, "/") {
			must(os.MkdirAll(p, 0o755))
		} else {
			must(os.MkdirAll(filepath.Dir(p), 0o755))
			must(os.WriteFile(p, f.Content.bytes(), 0o644))
		}
		at := time.Unix(f.Mtime, 0)
		must(os.Chtimes(p, at, at))
	}
	return e
}

// dump is sdDump with the test host written as {srv}.
func (e *scEnv) dump(t *testing.T) map[string][]sdRow {
	t.Helper()
	d := sdDump(t, e.sdir)
	for _, rows := range d {
		for _, r := range rows {
			for k, v := range r {
				if s, ok := v.(string); ok {
					r[k] = strings.ReplaceAll(s, e.srv.URL, "{srv}")
				}
			}
		}
	}
	return d
}

func (e *scEnv) files(t *testing.T) []scOutFile {
	t.Helper()
	out := []scOutFile{}
	err := filepath.WalkDir(e.dir, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(e.dir, p)
		rel = filepath.ToSlash(rel)
		if rel == "." {
			return nil
		}
		if d.IsDir() {
			out = append(out, scOutFile{Path: rel + "/"})
			return nil
		}
		if strings.HasPrefix(d.Name(), ".cover-") {
			t.Fatalf("temp file left: %s", rel)
		}
		raw, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		n := int64(len(raw))
		sum := sha256.Sum256(raw)
		h := hex.EncodeToString(sum[:])
		out = append(out, scOutFile{Path: rel, Size: &n, SHA256: &h})
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return out
}

// ---- calls ----

type scCall struct {
	fn     string
	allow  string // prefix, real
	dir    string // relative to the case folder
	want   map[int64]string
	file   string
	id     int64
	maxAge int64
	now    int64
	text   string // safe_name, allowed_url
}

func (c scCall) json() map[string]any {
	m := map[string]any{"fn": c.fn}
	switch c.fn {
	case "fetch":
		m["allow"], m["dir"] = c.allow, c.dir
	case "fetch_anilist":
		w := map[string]string{}
		for id, u := range c.want {
			w[strconv.FormatInt(id, 10)] = u
		}
		m["allow"], m["dir"], m["want"] = c.allow, c.dir, w
	case "prune_anilist":
		m["dir"], m["max_age_secs"], m["now"] = c.dir, c.maxAge, c.now
	case "remove":
		m["dir"], m["file"] = c.dir, c.file
	case "file_of":
		m["dir"], m["id"] = c.dir, c.id
	case "safe_name":
		m["file"] = c.text
	case "allowed_url":
		m["url"] = c.text
	}
	return m
}

func scSetErr(w *scWant, err error, root string) {
	if err == nil {
		return
	}
	w.Error = strings.ReplaceAll(err.Error(), root, "{root}")
	switch {
	case errors.Is(err, fs.ErrNotExist):
		w.ErrorKind = "not_found"
	case strings.HasPrefix(w.Error, "covers: unsafe"):
		w.ErrorKind = "exact"
	case strings.HasPrefix(w.Error, "covers: "):
		w.ErrorKind, w.ErrorPrefix = "prefix", "covers: "
	default:
		w.ErrorKind = "any"
	}
}

func (c scCall) run(t *testing.T, e *scEnv) scWant {
	t.Helper()
	ctx := context.Background()
	dir := filepath.Join(e.dir, filepath.FromSlash(c.dir))
	allow := allowedURL
	if c.allow == "prefix" {
		allow = func(u string) bool { return strings.HasPrefix(u, e.srv.URL) }
	}
	var w scWant
	switch c.fn {
	case "fetch":
		res, err := fetch(ctx, e.st, e.srv.Client(), dir, allow)
		w.Result = map[string]int{"fetched": res.Fetched, "failed": res.Failed, "skipped": res.Skipped}
		scSetErr(&w, err, e.dir)
	case "fetch_anilist":
		want := map[int64]string{}
		for id, u := range c.want {
			want[id] = e.url(u)
		}
		res, err := fetchAniList(ctx, e.srv.Client(), dir, want, allow)
		w.Result = map[string]int{"fetched": res.Fetched, "failed": res.Failed, "skipped": res.Skipped}
		scSetErr(&w, err, e.dir)
	case "prune_anilist":
		n, err := PruneAniList(dir, time.Duration(c.maxAge)*time.Second, time.Unix(c.now, 0))
		w.Result = n
		scSetErr(&w, err, e.dir)
	case "remove":
		Remove(dir, c.file)
	case "file_of":
		name, ok := FileOf(dir, c.id)
		w.Result = map[string]any{"name": name, "ok": ok}
	case "safe_name":
		w.Result = SafeName(c.text)
	case "allowed_url":
		w.Result = allowedURL(c.text)
	default:
		t.Fatalf("unknown fn %s", c.fn)
	}
	w.Files = e.files(t)
	e.mu.Lock()
	w.Requests = append([]string{}, e.asked...)
	e.mu.Unlock()
	slices.Sort(w.Requests)
	return w
}

// ---- cases ----

type scCaseIn struct {
	name string
	w    scWorld
	c    scCall
}

func scImg(ct string, raw []byte) scReply {
	return scReply{Status: 200, ContentType: ct, Body: scB(raw)}
}

func scFiles(paths ...string) []scFile {
	var out []scFile
	for _, p := range paths {
		out = append(out, scFile{Path: p, Content: scB([]byte("old " + p)), Mtime: scNow - 86400})
	}
	return out
}

func scFixed() []scCaseIn {
	big := scReply{Status: 200, ContentType: "image/jpeg", Body: scBody{Gen: &scGen{"x", 3 << 20}}}
	exact := scReply{Status: 200, ContentType: "image/jpeg", Body: scBody{Gen: &scGen{"y", 2 << 20}}}
	over := scReply{Status: 200, ContentType: "image/jpeg", Body: scBody{Gen: &scGen{"z", 2<<20 + 1}}}
	server := map[string]scReply{
		"/big": big, "/exact": exact, "/over": over,
		"/html":     {Status: 200, ContentType: "text/html", Body: scB([]byte("<html>"))},
		"/ok":       scImg("image/jpeg", []byte("jpegdata")),
		"/png":      scImg("image/png", []byte("pngdata")),
		"/webp":     scImg("image/webp", []byte("RIFFxxxxWEBP")),
		"/gif":      scImg("image/gif", []byte("GIF89a")),
		"/upper":    scImg("IMAGE/PNG", []byte("upper")),
		"/params":   scImg("image/jpeg; charset=binary", []byte("params")),
		"/svg":      scImg("image/svg+xml", []byte("<svg/>")),
		"/none":     {Status: 200, Body: scB([]byte("nocontenttype"))},
		"/bad-ct":   scImg("image/", []byte("bad")),
		"/500":      {Status: 500, ContentType: "image/png", Body: scB([]byte("err"))},
		"/204":      {Status: 204, ContentType: "image/png"},
		"/redirect": {Status: 302, Location: "/ok", ContentType: "text/plain"},
	}
	fetchAll := func(name string, files []scFile, series ...scSeries) scCaseIn {
		return scCaseIn{name, scWorld{series: series, files: files, server: server}, scCall{fn: "fetch", allow: "prefix", dir: "covers"}}
	}
	var out []scCaseIn
	// covers_test.go TestFetch, then the real allowlist.
	tf := []scSeries{{1, "{srv}/big", ""}, {2, "{srv}/html", ""}, {3, "{srv}/missing", ""}, {4, "{srv}/ok", ""},
		{9, "http://evil.example/x.jpg", ""}}
	out = append(out, fetchAll("TestFetch", nil, tf...))
	out = append(out, scCaseIn{"TestFetch/real allowlist", scWorld{series: tf, server: server},
		scCall{fn: "fetch", allow: "real", dir: "covers"}})
	out = append(out, fetchAll("TestFetchDoesNotFollowRedirects", nil, scSeries{1, "{srv}/redirect", ""}))
	var each []scSeries
	for i, p := range []string{"/exact", "/over", "/png", "/webp", "/gif", "/upper", "/params", "/svg", "/none",
		"/bad-ct", "/500", "/204", ""} {
		each = append(each, scSeries{int64(10 + i), "{srv}" + p, ""})
	}
	each[len(each)-1].url = ""
	out = append(out, fetchAll("every reply", nil, each...))
	out = append(out, fetchAll("cover_file set: skipped silently", nil, scSeries{1, "{srv}/ok", "1.jpg"}, scSeries{2, "{srv}/ok", ""}))
	out = append(out, fetchAll("a new type replaces the old file and its small one, not 40.*",
		scFiles("covers/4.png", "covers/4.small.jpg", "covers/40.jpg", "covers/4x.jpg"), scSeries{4, "{srv}/ok", ""}))
	out = append(out, fetchAll("same type overwritten", scFiles("covers/4.jpg"), scSeries{4, "{srv}/ok", ""}))
	out = append(out, fetchAll("a failure keeps the old file", scFiles("covers/4.png"), scSeries{4, "{srv}/500", ""}))
	out = append(out, fetchAll("no series", nil))
	out = append(out, fetchAll("nothing to fetch makes no folder", nil, scSeries{1, "", ""}, scSeries{2, "https://evil.example/x.jpg", ""}))
	out = append(out, fetchAll("the covers folder is a file", []scFile{{Path: "covers", Content: scB([]byte("x")), Mtime: scNow}},
		scSeries{1, "{srv}/ok", ""}))
	allowedSeries := []scSeries{{1, "https://s4.anilist.co/file/anilistcdn/media/anime/cover/large/bx1-abc.jpg", ""},
		{2, "https://s4.anilist.co:443/x.jpg", ""}}
	out = append(out, scCaseIn{"real allowlist: port 443 is refused", scWorld{series: allowedSeries[1:], server: server},
		scCall{fn: "fetch", allow: "real", dir: "covers"}})

	// FetchAniList: anilist_test.go TestFetchAniList and more.
	fa := func(name string, files []scFile, allow string, want map[int64]string) scCaseIn {
		return scCaseIn{name, scWorld{files: files, server: server}, scCall{fn: "fetch_anilist", allow: allow,
			dir: "covers/anilist", want: want}}
	}
	ta := map[int64]string{5: "{srv}/png", 6: "{srv}/png", 7: "", 8: "https://evil.example/x.jpg"}
	out = append(out, fa("TestFetchAniList/0-first", nil, "prefix", ta))
	out = append(out, fa("TestFetchAniList/1-second: files there", []scFile{
		{Path: "covers/anilist/5.png", Content: scB([]byte("pngdata")), Mtime: scNow},
		{Path: "covers/anilist/6.png", Content: scB([]byte("pngdata")), Mtime: scNow}}, "prefix", ta))
	out = append(out, fa("TestFetchAniList/2-real allowlist", nil, "real", map[int64]string{9: "{srv}/c"}))
	out = append(out, fa("every reply", nil, "prefix", map[int64]string{1: "{srv}/ok", 2: "{srv}/big", 3: "{srv}/html",
		4: "{srv}/redirect", 5: "{srv}/webp", 6: "{srv}/gif", 7: "{srv}/missing", 8: "{srv}/upper", 9: "{srv}/none",
		10: "{srv}/exact", 11: "{srv}/over", 12: "{srv}/204"}))
	out = append(out, fa("FileOf finds any type: a gif there", scFiles("covers/anilist/1.gif"), "prefix",
		map[int64]string{1: "{srv}/ok", 2: "{srv}/ok"}))
	out = append(out, fa("a folder named 3.jpg counts as a file", []scFile{{Path: "covers/anilist/3.jpg/", Mtime: scNow}},
		"prefix", map[int64]string{3: "{srv}/ok"}))
	out = append(out, fa("empty want", nil, "prefix", map[int64]string{}))

	// PruneAniList: anilist_test.go TestPruneAniList and the edges.
	day := int64(86400)
	prune := func(name string, maxAge int64, files ...scFile) scCaseIn {
		return scCaseIn{name, scWorld{files: files}, scCall{fn: "prune_anilist", dir: "covers/anilist", maxAge: maxAge, now: scNow}}
	}
	pf := func(p string, age int64) scFile {
		return scFile{Path: "covers/anilist/" + p, Content: scB([]byte("x")), Mtime: scNow - age}
	}
	out = append(out, prune("TestPruneAniList", 30*day, pf("1.jpg", 40*day), pf("1.small.jpg", 40*day), pf("2.png", 3600)))
	out = append(out, prune("missing folder", 3600))
	out = append(out, prune("age equal to max age is kept, one second more is not", 30*day, pf("1.jpg", 30*day),
		pf("2.jpg", 30*day+1), pf("3.png", 30*day-1)))
	out = append(out, prune("dot files, folders and lone small files stay", 0, pf(".hidden.jpg", 99*day),
		scFile{Path: "covers/anilist/sub/", Mtime: scNow - 99*day}, pf("7.small.jpg", 99*day), pf("8.webp", 99*day),
		pf("8.small.jpg", 0)))
	out = append(out, prune("a future mtime stays", 0, pf("1.jpg", -3600)))
	out = append(out, prune("unsafe-looking names are counted but Remove skips them", 0, pf("a..b.jpg", day), pf("x", day)))
	out = append(out, scCaseIn{"the folder is a file", scWorld{files: []scFile{{Path: "covers/anilist", Content: scB([]byte("x")),
		Mtime: scNow}}}, scCall{fn: "prune_anilist", dir: "covers/anilist", maxAge: 0, now: scNow}})

	// Remove.
	rm := func(name, file string, files ...string) scCaseIn {
		return scCaseIn{name, scWorld{files: scFiles(files...)}, scCall{fn: "remove", dir: "covers", file: file}}
	}
	out = append(out, rm("cover and small one", "4.jpg", "covers/4.jpg", "covers/4.small.jpg", "covers/4.png"))
	out = append(out, rm("missing file", "5.jpg", "covers/4.jpg"))
	out = append(out, rm("empty name", "", "covers/4.jpg"))
	out = append(out, rm("unsafe name", "../x.jpg", "x.jpg", "covers/4.jpg"))
	out = append(out, rm("no extension", "7", "covers/7", "covers/7.small.jpg"))
	out = append(out, rm("a small file itself", "7.small.jpg", "covers/7.small.jpg", "covers/7.small.small.jpg"))

	// FileOf.
	fo := func(name string, id int64, files ...scFile) scCaseIn {
		return scCaseIn{name, scWorld{files: files}, scCall{fn: "file_of", dir: "covers/anilist", id: id}}
	}
	f := func(p string) scFile {
		return scFile{Path: "covers/anilist/" + p, Content: scB([]byte("x")), Mtime: scNow}
	}
	out = append(out, fo("jpg before png", 5, f("5.png"), f("5.jpg")))
	out = append(out, fo("png before webp and gif", 5, f("5.gif"), f("5.webp"), f("5.png")))
	out = append(out, fo("webp before gif", 5, f("5.gif"), f("5.webp")))
	out = append(out, fo("gif", 5, f("5.gif")))
	out = append(out, fo("other types are not covers", 5, f("5.jpeg"), f("5.small.jpg"), f("05.jpg"), f("50.jpg")))
	out = append(out, fo("missing folder", 5))
	out = append(out, fo("negative id", -5, f("-5.jpg")))
	out = append(out, fo("a folder", 5, scFile{Path: "covers/anilist/5.jpg/", Mtime: scNow}))

	// SafeName, allowedURL.
	for _, s := range []string{"1.jpg", "", ".", "..", "a..b", "../1.jpg", "a/b", `a\b`, "/abs", "1.jpg/", " ", ".hidden",
		"x.small.jpg", "C:1.jpg", "1.jpg\x00", "日本.png", "...", "a.", ".a"} {
		out = append(out, scCaseIn{"safe_name " + strconv.Quote(s), scWorld{}, scCall{fn: "safe_name", text: s}})
	}
	for _, u := range []string{"https://s4.anilist.co/file/anilistcdn/media/anime/cover/large/bx1-abc.jpg",
		"http://s4.anilist.co/file/x.jpg", "https://s4.anilist.co.evil.example/x.jpg", "https://evil.example/https://s4.anilist.co/x.jpg",
		"https://user@s4.anilist.co/x.jpg", "https://s4.anilist.co:8443/x.jpg", "file:///etc/passwd", "", "https://127.0.0.1/x.jpg",
		"https://s4.anilist.co", "https://s4.anilist.co/", "https://S4.ANILIST.CO/x.jpg", "HTTPS://s4.anilist.co/x.jpg",
		"https://s4.anilist.co:/x.jpg", "https://s4.anilist.co:443/x.jpg", "https://:pw@s4.anilist.co/x.jpg",
		"https://s4.anilist.co/x.jpg?q=1#f", "https://s4.anilist.co/%zz", "https://s4.anilist.co\\@evil/x", "//s4.anilist.co/x.jpg",
		"https://s4.anilist.co./x.jpg", "https://[::1]/x.jpg", " https://s4.anilist.co/x.jpg", "https://s4.anilist.co/x y.jpg",
		"https://s4.anilist.co/\x7f", "https://s5.anilist.co/x.jpg", "https://anilist.co/x.jpg"} {
		out = append(out, scCaseIn{"allowed_url " + strconv.Quote(u), scWorld{}, scCall{fn: "allowed_url", text: u}})
	}
	return out
}

// scGrid: Fetch and FetchAniList over random series and replies.
func scGrid(r *rand.Rand) []scCaseIn {
	paths := []string{"/ok", "/png", "/webp", "/gif", "/html", "/500", "/redirect", "/missing", "/none", "/upper"}
	server := map[string]scReply{
		"/ok":       scImg("image/jpeg", []byte("jpegdata")),
		"/png":      scImg("image/png", scPNG(20, 30, false)),
		"/webp":     scImg("image/webp", []byte("RIFFxxxxWEBP")),
		"/gif":      scImg("image/gif", scGIF(8, 8)),
		"/html":     {Status: 200, ContentType: "text/html", Body: scB([]byte("<html>"))},
		"/500":      {Status: 500, ContentType: "image/png", Body: scB([]byte("err"))},
		"/redirect": {Status: 301, Location: "/ok"},
		"/none":     {Status: 200, Body: scB([]byte("x"))},
		"/upper":    scImg("Image/Jpeg", []byte("upper")),
	}
	pick := func() string {
		switch r.IntN(10) {
		case 0:
			return ""
		case 1:
			return "https://evil.example/x.jpg"
		}
		return "{srv}" + paths[r.IntN(len(paths))]
	}
	exts := []string{"jpg", "png", "webp", "gif", "small.jpg"}
	var out []scCaseIn
	for i := range 80 {
		var w scWorld
		w.server = server
		if i%2 == 0 {
			for id := int64(1); id <= int64(1+r.IntN(6)); id++ {
				s := scSeries{id: id, url: pick()}
				if s.url != "" && r.IntN(5) == 0 {
					s.file = fmt.Sprint(id, ".jpg")
				}
				w.series = append(w.series, s)
				if r.IntN(3) == 0 {
					w.files = append(w.files, scFiles(fmt.Sprint("covers/", id, ".", exts[r.IntN(len(exts))]))...)
				}
			}
			out = append(out, scCaseIn{fmt.Sprintf("grid/%03d-fetch", i), w, scCall{fn: "fetch", allow: "prefix", dir: "covers"}})
			continue
		}
		want := map[int64]string{}
		for id := int64(1); id <= int64(r.IntN(7)); id++ {
			want[id] = pick()
			if r.IntN(3) == 0 {
				w.files = append(w.files, scFiles(fmt.Sprint("covers/anilist/", id, ".", exts[r.IntN(len(exts))]))...)
			}
		}
		out = append(out, scCaseIn{fmt.Sprintf("grid/%03d-fetch_anilist", i), w, scCall{fn: "fetch_anilist", allow: "prefix",
			dir: "covers/anilist", want: want}})
	}
	return out
}

// ---- the oracle ----

func TestWriteStoreCoversOracle(t *testing.T) {
	path := os.Getenv("ORACLE_OUT")
	if path == "" {
		t.Skip("set ORACLE_OUT to write the oracle")
	}
	var cases []scCase
	ins := append(scFixed(), scGrid(rand.New(rand.NewPCG(68, 17)))...)
	for _, in := range ins {
		e := in.w.build(t)
		seed := e.dump(t)
		want := in.c.run(t, e)
		want.Tables = sdChanged(t, seed, e.dump(t))
		files := in.w.files
		if files == nil {
			files = []scFile{}
		}
		server := in.w.server
		if server == nil {
			server = map[string]scReply{}
		}
		cases = append(cases, scCase{Name: in.name, Seed: seed, Files: files, Server: server, Call: in.c.json(), Want: want})
	}
	var buf strings.Builder
	buf.WriteString(`{"masked": [],` + "\n" + `"cases": [` + "\n")
	for i, c := range cases {
		b, err := json.Marshal(c)
		if err != nil {
			t.Fatal(err)
		}
		buf.Write(b)
		if i < len(cases)-1 {
			buf.WriteString(",")
		}
		buf.WriteString("\n")
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(path, []byte(buf.String()), 0o644); err != nil {
		t.Fatal(err)
	}
	counts := map[string]int{}
	for _, c := range cases {
		counts[c.Call["fn"].(string)]++
	}
	t.Logf("%d cases: %v", len(cases), counts)
}
