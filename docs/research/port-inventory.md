# Port inventory: mimamori (Go) to mimamori-desktop (Rust)

Research issue #5. Source: the mimamori repo (Go, GPLv3), read-only.
Sizes are non-test Go lines (`*.go` without `_test.go`), measured with `wc -l`. The
whole tree is about 95,000 lines; `internal/web` alone is 30,000 of them.

Verdicts:

- **port**: the logic carries over as is; translate it to Rust and keep the behaviour.
- **rewrite**: the job stays but the shape changes (SQLite layer, async runtime, in-process torrent engine, desktop shell, OS keyring), so the Go code is a spec, not a template.
- **drop**: server-only. Items marked *probably drop, owner decides* are my recommendation, not a decision.

## Totals

| Verdict | Go lines | Share |
|---|---:|---:|
| port | 29,700 | 31 % |
| rewrite | 28,500 | 30 % |
| drop | 36,800 | 39 % |

`internal/web` (30,023) is 82 % of the drop column. Without it, the part that has to
be rebuilt is about 58,000 lines of Go; in Rust, expect roughly the same or somewhat
less, since the Go store, config and glue shrink when the server-only parts leave.

## Package table

### Port (about 29,700)

| Package | Lines | Why |
|---|---:|---|
| `internal/recognition` | 3,887 | Title normalisation, identification against the catalog, season/part resolution, fuzzy match, learned overrides. Pure logic with a golden corpus. Re-derived from Taiga's ideas: reimplement from behaviour and the corpus, never from Taiga code (GPLv3, kept separate even though this repo is GPLv3 too). Its `editor.go`/`overrides.go` (about 430) touch the store and become rewrite glue. |
| `internal/release` | 2,382 | Release-name parser (`[Group] Title S2 - 10 (1080p) [CRC].mkv` into typed Info). Pure, the corpus is its gate (98 % per field). Hardest single port; do it first. |
| `internal/rules` | 2,042 | Candidate filters and ranking (rule engine, presets, default ranking, group lock, v2 beats v1). Pure over `Candidate`. Depends on `store.Series`/`RuleCondition` types, which become plain Rust structs. |
| `internal/planner` | 2,773 | Which queries to send and which releases cover the wanted episodes (select, fallback, upgrades, gave-up, group lock, airing). Port the algorithm; its store reads become a trait. |
| `internal/library` | 2,778 | Library scan: folders and files to episodes per series (archives, batches, specials, removals safety, attention list). Fixture-driven (`testdata/layouts`). Filesystem work moves from `os` to `std::fs`/`walkdir`. |
| `internal/source` (nyaa, animetosho, torznab, subsplease; root, feed, limiter) | 2,602 | Release-source adapters: RSS/JSON/Torznab XML parsing, rate limiting, DDoS-challenge detection. Fixture-driven (`testdata` per adapter). `example` (216) and `sourcetest` (229) are not counted here: example is a template (drop), sourcetest becomes a Rust contract-test helper. |
| `internal/anilist` | 1,612 | AniList GraphQL client: list sync, write (progress/score/complete), viewer, season, rate limiter, OAuth. Mapping to the catalog is covered by fixtures. Desktop auth changes (see `oauth`). |
| `internal/metadata` (+ `offline`) | 1,068 | Title, synonym and episode-count lookup (AniList, offline anime-offline-database JSONL). Pure plus HTTP. |
| `internal/gates` | 897 | Which missing episodes may be downloaded (ledger, list status, recently downloaded, presets). Pure, table-driven. |
| `internal/idmap` | 872 | Cross-provider ID mapping (anilist/mal/kitsu onto one series ID, anime-relations cross references, offline DB). Pure core. |
| `internal/wanted` | 743 | Expected minus local minus in-flight minus archived, then gates. Pure `Compute(Input)`, table-driven. |
| `internal/animelist` | 671 | List-provider vocabulary (statuses, entries, Provider trait). Becomes a Rust trait plus types. |
| `internal/manual` | 923 | Manual search and grab of the series page; reuses planner and rules. |
| `internal/layout` | 1,252 | Show/season/episode offset mapping for the on-disk layout (Jellyfin-style names, cours, SanitizeName). Pure with a store read; a good table-test source. Keep the layout rules; whether the Jellyfin naming stays is the owner's call. |
| `internal/organise` | 578 | Clean file names in the series folder (template, mode). Pure plus `std::fs`. |
| `internal/relations` | 519 | anime-relations rule file parser and episode redirect, plus daily refresh. The data file `anime-relations.txt` (1,458 lines) is erengy's, taken from the Taiga ecosystem: check its licence before bundling it in the Rust repo. |
| `internal/approval` | 511 | Approval queue for mode "approve". Useful on the desktop (a "pending picks" list). Store coupling is small. |
| `internal/mal`, `internal/kitsu` | 725 + 936 | MyAnimeList (OAuth2 PKCE) and Kitsu list adapters. Later, after AniList; owner decides whether the desktop app wants them at v1. |
| `internal/covers` | 437 | Cover fetch with fail-closed limits (https, AniList host, 2 MiB). Port the limits. |
| `internal/oauth` | 531 | PKCE, pin/paste, refresh. Desktop wants a loopback redirect or deep link instead of the server callback, so the flow code changes, the token logic ports. |
| `internal/upgrade` | 205 | Quality upgrade decision (cutoff). Pure, table-driven. |
| `internal/season` | 193 | Season page listing (one AniList season, daily cache). |
| `internal/follow` | 210 | Follow/unfollow a series (writes to the list and the catalog). |
| `internal/franchise` | 112 | Prequel chain fetch and cache. |
| `internal/diskguard` | 190 | Pause downloads below a free-space threshold. |
| `internal/diskspace` | 53 | Free space per platform (`fs2`/`sysinfo` replaces it in Rust). |

### Rewrite (about 28,500)

| Package | Lines | Why |
|---|---:|---|
| `internal/client/embedded` | 2,459 | The Go embedded engine is built on `anacrolix/torrent`. The Rust engine is the new core of the desktop app (candidates: `librqbit`, or `cratetorrent` and others; separate research issue). Keep the contract: add by magnet/infohash/.torrent, status, pause/remove, stall detection, rules, storage layout, network bind. |
| `internal/client` (root), `torrentfile`, `clienttest` | 422 + 198 + 313 | The `DownloadClient` abstraction with capabilities and path mapping, plus the contract suite every client passes. Becomes a Rust trait with one implementation (the built-in engine); the contract tests keep their value as the engine's spec. Path mapping is only needed for external clients (drops with them). |
| `internal/store` | 5,270 | SQLite persistence with 40+ migrations and `MergeSeries`. Rewrite on `rusqlite` or `sqlx`; keep the schema ideas, not the migration history (a fresh desktop app starts at its own v1 schema). Consider whether to keep the schema compatible so a user can import a server DB. |
| `internal/orchestrator` | 2,255 | The pipeline (sync, scan, track, wanted, plan, dispatch) and its scheduler. Re-expressed as async tasks plus a UI event stream; the step order and backoff rules stay. |
| `internal/dispatch` | 2,225 | Carries out a plan and follows downloads to completion. Talks to a client over HTTP-style polling; with the in-process engine it becomes event driven. |
| `internal/listsync` | 1,380 | Writes list-provider entries into the catalog. Logic ports, but is tied to the store API. |
| `internal/ledger` | 707 | Per-episode state machine with history. Port the state model; storage is new. |
| `internal/config`, `internal/settings` | 1,805 + 1,155 | TOML file plus DB settings. A desktop app has one settings store (file or DB) edited in the UI; defaults and validation rules port as data. |
| `internal/secrets` | 637 | AES-GCM sealed credentials with a key file. Replace with the OS keyring (`keyring` crate), with an encrypted-file fallback. |
| `internal/backup` | 686 | VACUUM INTO snapshot, config, restore. Becomes export/import of the app data. |
| `internal/doctor`, `internal/setup` | 1,381 + 226 | Diagnostics and "is it set up". Shrinks to a first-run wizard and a diagnostics panel (AniList, nyaa, library path, engine port). |
| `internal/notify` | 572 | ntfy, Discord and generic webhooks. Desktop notifications replace it; whether to keep webhooks is the owner's call. |
| `internal/adapters`, `internal/provider` | 557 + 959 | Adapter registry and per-instance config. Rust: traits plus a static registry (enum or `inventory`). |
| `internal/watchdone`, `internal/watchsync` | 421 + 274 | "Finished watching" and progress sync from a media server's played state. The inputs change from Jellyfin to external-player tracking (the new feature); keep the forward-only and never-lower rules. |
| `internal/e2e` | 2,679 | Whole-pipeline scenario runner against fakes. The Rust version needs its own runner, but the 60 YAML scenarios are data and should run unchanged (see shared test set). |
| `cmd/mimamori` | 1,944 | CLI (serve, doctor, backup, lists, auth, mcp, smoke, overrides...). The desktop binary has a GUI main; keep a small headless CLI only if useful for tests. |

### Drop (about 36,800)

| Package | Lines | Why |
|---|---:|---|
| `internal/web` (root, `api`, `mcp`, `route`, `assetmin`, `ui`) | 30,023 | HTTP server, JSON API, web UI, MCP server, auth, tokens, scopes, CSRF. The desktop shell replaces it. The UI work and its page logic are a design reference only. The MCP server (3,224) is *probably drop, owner decides*: it exists to let agents drive a server; a desktop app could expose it later. |
| `internal/client/qbittorrent`, `deluge`, `transmission` | 1,006 + 805 + 548 | External download clients. *Probably drop, owner decides*: the built-in engine is the point of the rewrite. If the owner wants qBittorrent kept, it is a small isolated port (about 1,000 lines) behind the client trait. |
| `internal/mediaserver` | 515 | Jellyfin library refresh. *Probably drop, owner decides.* |
| `internal/mcpbridge` | 287 | stdio relay to a running server's `/mcp`. Server-only. |
| `internal/audit` | 56 | Redaction for the server audit log. |
| `internal/demo` | 678 | Demo data for `make dev`. Replaced by a fixture seeder in tests if needed. |
| `internal/smoke` | 2,123 | Smoke suite of a deployed instance over its API. |
| `internal/live` | 283 | Live integration tests (build tag). Keep the idea as `#[ignore]` tests. |
| `internal/source/example`, `sourcetest` | 216 + 229 | Adapter template (drop) and contract suite (re-create as a Rust test helper, see above). |
| `internal/nonet`, `internal/version` | 27 + 18 | Test guard and ldflags version. Cargo handles both. |

Package sizes under 100 lines not listed above are in the row they belong to. The
table covers every directory under `internal/` and `cmd/`.

## Shared test set

Goal: one set of language-neutral case files in a shared location that both the Go and
the Rust tests read. No code is copied; each language has a small harness that loads the
files and asserts.

### What is already shared-ready (data files, no Go in them)

All paths below are relative to the mimamori repo.

| Data | Size | Read by | Notes |
|---|---|---|---|
| `testdata/releases/*.json` (9 files + README) | 502 real nyaa release names, each with expected parse fields (`title`, `group`, `season`, `part`, `episodes`, `episode_alt`, `version`, `resolution`, `source`, `audio`, `subs`, `codec`, `bit_depth`, `is_batch`, `type`, `checksum`, `extension`, `ambiguous`) and an identification label (`anilist_id`, `anilist_episodes`, `anilist_ambiguous`) | `internal/release/corpus_test.go` (parse gate, 98 % per field), `internal/recognition/corpus_test.go` (identification gate) | The core of the port. The README holds the conventions (what counts as title, batch, season); copy it with the data. |
| `testdata/catalog/anilist.json` | 1,000 AniList `Media` entries (about 490 KB, with `relations`) | `internal/recognition/corpus_test.go`, `internal/library/helpers_test.go`, `internal/e2e` | The fixed catalog the labels refer to. Do not regenerate. |
| `testdata/catalog/offline-subset.jsonl` | 986 entries, about 960 KB | `internal/recognition/corpus_offline_test.go`, metadata offline tests | Derived from manami anime-offline-database, ODbL plus DbCL: the attribution in its README must travel with it. |
| `testdata/recognition/normalize.yaml` + `schema.json` | 102 cases `Normalize(in, level) == want` | `internal/recognition/cases_test.go` | Already a case table with a JSON schema. Easiest first export. |
| `internal/library/testdata/layouts/*` | 8 layouts (`flat`, `seasons`, `absolute`, `batch`, `specials`, `continuous`, `multi`, `unplaced`), each an empty-file tree plus `expected.json` (folders, present, unknown, ignored, untracked) | `internal/library/layouts_test.go` (`TestLayouts`) | Scan correctness against the fixed catalog and anime-relations. Move to the shared set. |
| `internal/e2e/testdata/scenarios/*.yaml` | 60 YAML scenarios (config, anilist ids, library files, feeds, steps with expected picks) | `internal/e2e` | Whole-pipeline: recognition, wanted, planner, rules together. Cover absolute numbering, same-title seasons, backoff, animetosho fallback, specials. Needs the Rust runner (rewrite) but no change to the files. Scenarios about qBittorrent adoption, Jellyfin or outages (09, 10, 11, 12, 24) are partly server-only: tag them. |
| `internal/source/{nyaa,animetosho,torznab,subsplease}/testdata` | RSS/JSON/Torznab XML fixtures, caps, edge, empty, error, DDoS-challenge HTML | adapter tests | Raw HTTP bodies, directly reusable as the Rust adapters' input fixtures. Expected output lives in the Go tests today: add `*.expected.json` next to each. |
| `internal/anilist/testdata` (`list_chunk1.json`, `list_chunk2.json`, `viewer.json`) | AniList list pages and viewer | `internal/anilist/sync_test.go` (`TestSyncFixtures`) | Raw API bodies; the expected catalog rows are inline in Go and should be exported as JSON. |
| `internal/relations/anime-relations.txt` | 1,458 lines | `relations`, `library`, `recognition` | Input data; check licence before bundling (erengy/anime-relations). |
| `internal/release/testdata/fuzz` | Go fuzz corpus | fuzz test | Go-format seeds; extract names as extra parser inputs (property: no panic), not exact answers. |
| `internal/metadata/offline/testdata/sample.jsonl`, `internal/mal/testdata`, `internal/kitsu/testdata` | API bodies | adapter tests | Same shape as AniList fixtures; needed when MAL/Kitsu are ported. |

### Inline Go tables that should be exported (small, pure, high value)

These use `[]struct{...}` tables in the test file; each can be turned into a JSON
or YAML case file of `{name, input, want}` with a few lines of Go to dump it once.

| Go test | Exports to | Why it matters |
|---|---|---|
| `internal/recognition/season_test.go`, `normalize_equiv_test.go`, `fuzzy_test.go`, `hint_test.go`, `reverse_test.go`, `ids_test.go` | `testdata/recognition/*.yaml` (same schema family as `normalize.yaml`; add per-file schemas) | Season handling, title equivalence, fuzzy score, ID redirects. Corpus-style tests in the same package (`corpus_test.go`, `corpus_offline_test.go`) already read shared data. |
| `internal/release/release_test.go`, `media_test.go` | `testdata/releases/*.json` (extend with media/format cases) | Hand-written parser cases beyond the nyaa corpus. |
| `internal/rules/engine_test.go` (`TestOperators`, `TestRankingOrder`, `TestBuckets`, `TestDefaultRules`, `TestPrefer`), `preset_test.go`, `defaults_test.go`, `media_test.go` | `testdata/ranking/*.json`: candidates in, ordered ids and rule outcomes out | Ranking is the one area with no shared data today. Candidates are built by a `cand(...)` helper; export as plain JSON objects (group, resolution, version, seeders, codec, local file, series fields) and the winner order. |
| `internal/wanted/wanted_test.go`, `internal/gates/gates_test.go`, `presets_test.go` | `testdata/wanted/*.json`: `Input` in, wanted episodes out | Pure, already tables. |
| `internal/upgrade/upgrade_test.go` | `testdata/upgrade/*.json` | Pure decision table. |
| `internal/relations/relations_test.go` | `testdata/relations/*.json`: rule text or file, query (id, episode), redirect | Pure, already tables. |
| `internal/layout/*` (`cour_test`, `mapping_formats_test`, `mapping_seasons_test`), `internal/organise/template_test.go` | `testdata/layout/*.json`: series + franchise rows in, folder/season/offset/file name out | Name and offset rules decide the on-disk result. Store reads must be exported as the input rows. |
| `internal/idmap/mapper_test.go`, `offline_test.go` (14 tests, not table-driven) | `testdata/idmap/*.json`: provider entries plus offline rows in, series groups and conflicts out | AniList/MAL/Kitsu ID merging is behaviour-heavy and not yet in data form; write each scenario as input and expected output once. |
| `internal/planner/*_test.go` (59 tests, mostly store-driven) | later: `testdata/planner/*.json`, only after the shared e2e scenarios | Too store-coupled to export cheaply; the e2e scenarios cover the same ground end to end. |

Not worth sharing: `internal/store`, `config`, `secrets`, `backup`, `web/*`, `client/*`
contract suites (these test the Go implementation of things that are rewritten or dropped).

### How to share

1. **One data directory, one owner.** Keep `testdata/` where it is in the Go repo for
   now and add a copy step (or a git submodule / `git subtree`) into `mimamori-desktop/testdata/shared/`
   at a pinned commit. Do not make Rust read through a path into the Go repo: it breaks
   in CI. Cases are added in one place and synced; the Go tests keep running against
   the originals. Longer term, a third repo or the desktop repo becomes the source and
   Go (if it lives on) reads from it.
2. **Formats.** Reuse what exists: JSON for the release corpus and catalog, YAML for
   `normalize.yaml` and e2e scenarios, JSONL for the offline database. For new
   exports use JSON with a `schema.json` beside each file, like `testdata/recognition/schema.json`. Both
   harnesses should reject unknown fields and duplicate case names (the Go harness already does).
3. **Rust harnesses.** `serde_json` and `serde_yaml` (or `serde_norway`) with
   `deny_unknown_fields`, one `#[test]` that walks a directory, one subtest per case name (`rstest` or a manual loop that collects failures and reports each).
4. **Gates, not just equality.** The corpus has thresholds (98 % per parse field, an
   identification gate, `ambiguous` allowances). The Rust harness must reproduce the
   same aggregate gates and the "unidentified is correct for ambiguous labels" rule,
   or a port that scores 97 % on a field would look green.
5. **Exports by script, once.** A throwaway Go test (`go test -run TestExport...`) that
   dumps each inline table to JSON, reviewed by hand and committed as data. No
   generator stays in the tree afterwards.
6. **Licences.** `offline-subset.jsonl` carries ODbL/DbCL attribution; the 502 release
   names are real nyaa titles (facts, no copyright concern in the names themselves,
   but keep the collection note). `anime-relations.txt` needs its upstream licence checked.

## Suggested port order

Each step ends with its shared tests green before the next starts.

1. **Test set and Rust harness skeleton.** Sync `testdata/`, write loaders and the
   corpus gates (parse accuracy, identification accuracy). Failing at first is expected.
2. **`release` parser** (2,382) against `testdata/releases/*.json`. Biggest risk;
   everything else depends on it.
3. **`recognition`** (3,887, without the store glue): normalisation first
   (`normalize.yaml`), then identification against `catalog/anilist.json`, then
   `relations` (519) for absolute/continuous numbering.
4. **`rules`** (2,042), `upgrade` (205), `gates` (897), `wanted` (743): pure logic;
   export the ranking and wanted tables first.
5. **Domain types and storage.** A new Rust schema (series, episodes, ledger,
   settings), with `ledger` (707), `store` (rewrite). Decide here whether to keep the Go
   schema for import.
6. **`library` scan** (2,778) plus `layout` (1,252) and `organise` (578) against the
   layout fixtures.
7. **Metadata and lists**: `anilist` (1,612), `animelist`, `metadata`, `idmap` (872),
   `listsync`, `follow`, `season`, `franchise`, `covers`, `oauth` (desktop flow).
8. **Sources**: nyaa, AnimeTosho, Torznab, SubsPlease (2,602) against the HTTP fixtures;
   then `planner` (2,773) and `manual` (923).
9. **Torrent engine and dispatch**: Rust engine behind the client trait,
   `dispatch`, `orchestrator`, `diskguard`, `approval`. Run the e2e scenarios here,
   with the engine replaced by a fake first.
10. **Desktop shell and the new parts**: UI, settings, keyring, notifications, backup,
    first-run, external-player tracking (replaces `watchsync`/`watchdone` inputs).
11. **Optional, owner decides**: MAL and Kitsu (1,661), qBittorrent client (1,006),
    webhook notifications, MCP, Jellyfin refresh.

## Open decisions for the owner

- Q1: Keep any external download client (qBittorrent first)? Recommendation: no for v1.
- Q2: Keep MAL and Kitsu in v1? Recommendation: AniList only at v1, MAL/Kitsu as later adapters.
- Q3: Keep the Jellyfin folder layout and naming? Recommendation: keep `layout` and `organise` (the library stays readable by Jellyfin and Plex), drop only the Jellyfin refresh call.
- Q4: Keep MCP? Recommendation: drop at v1.
- Q5: Can the Rust store import a server database? Recommendation: no, offer a one-time list re-sync from AniList and a library rescan instead.
- Q6: Where does the shared `testdata/` live long term? Recommendation: copy at a pinned commit now, move the source of truth to the desktop repo once the Go app is frozen.
