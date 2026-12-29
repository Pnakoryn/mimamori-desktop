# Planner pass: sync over a borrowed connection, the sources on their own

Issue #95 (port step 8), `mimamori_service::planner` and `store::planner`.

## Context
mimamori's `internal/planner` `Plan` loads the wanted reports, adds the recently seen releases, polls the feeds, backfills and picks. The desktop ports it without the backfill stage first (the next packet adds it), and without the parts the desktop leaves out.

## Decision
- **Sync, on `&Connection`**, like `listsync`, `follow` and `wanted`. `Planner<'a>` borrows the primary source, the airing sources and both engines for one pass; the caller builds the engines from the store before each pass (`rules::load`, `recognition::Editor::reload`).
- **The sources write through their own connection** (`source::ConnStore`, a second store on the same file). The planner holds no transaction open while it asks a source, so it sees what a source stored when it records the release's match.
- **Left out (#95):** the fallback source, indexers, `Budgeted`, quality upgrades and replacements. Every source ranks the same, so of two copies of one torrent the later wins unless one comes from an airing source; a primary failure ends every further query of the pass.
- **Capabilities:** a source that declares none answers `Capabilities::default()`. Airing sources are those with `latest_feed && info_hash && !text_search`; releases of a source without `seeders` carry unknown seeders.
- **Cancellation:** a source answering `source::Error::Cancelled` ends the pass with `Error::Cancelled`, without logging the query. Other source errors are logged and end only that source.
- **Times are Unix seconds** from `Options::now`. `Plan::at` is now; `save` writes the search states and, when the feeds were polled, the stamp `planner:feeds_polled_at` as decimal text.
- **`Options::default()` is the desktop's** (#95 owner decision 2); `Planner::new` also replaces zero or invalid values as Go's `defaults()` does.
- **Schema:** Go's `search_state` table joins `0001_init.sql` in place (not yet released).
- **`list_episode_history`** reads by id descending and returns oldest first, as Go's `ListEpisodeHistory`; an unknown state is a column error.

## Consequences
The oracle `store_planner.json` checks every feeds-only case (plan, queries sent, tables). The backfill packet adds the search state of a target, `searchSeries`, the backoff and the other `unresolvedReason` branches on top of `planner::run`.
