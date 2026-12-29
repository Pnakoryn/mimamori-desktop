-- Schema v1 of the desktop database: mimamori v0.1.0's 0001_init.sql without the server-only and
-- later-step tables (#38, docs/decisions/2026-12-17-38-store-schema.md). Until the first release
-- this file is edited in place: no database exists yet that would need a migration (#49,
-- docs/decisions/2026-12-17-49-schema-leftovers.md). From the first release on, a change is a new
-- file, NNNN_<name>.sql with the next free number: never edit a released migration.

CREATE TABLE series (
    id             INTEGER PRIMARY KEY,  -- the AniList id; else allocated from 1,000,000,000 (as mimamori)
    title_romaji   TEXT NOT NULL DEFAULT '',
    title_english  TEXT NOT NULL DEFAULT '',
    title_native   TEXT NOT NULL DEFAULT '',
    format         TEXT NOT NULL DEFAULT '',
    airing_status  TEXT NOT NULL DEFAULT '',
    episodes       INTEGER,
    next_airing_ep INTEGER,
    next_airing_at INTEGER,
    season_year    INTEGER,
    list_status    TEXT NOT NULL DEFAULT '',
    progress       INTEGER NOT NULL DEFAULT 0,
    monitored      INTEGER NOT NULL DEFAULT 1,
    updated_at     INTEGER NOT NULL,
    last_aired_ep INTEGER,
    last_aired_at INTEGER,
    show_title TEXT NOT NULL DEFAULT '',
    show_season INTEGER,
    show_ep_offset INTEGER NOT NULL DEFAULT 0,
    show_source TEXT NOT NULL DEFAULT '',
    archived_at INTEGER,
    archive_path TEXT,
    archive_note TEXT NOT NULL DEFAULT '',
    cover_url TEXT,
    cover_file TEXT,
    tracked INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE series_titles (
    series_id  INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    title      TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('main', 'synonym', 'user', 'folder')),
    normalized TEXT NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (series_id, title)
);

-- The library folders the user added (#51). Every path in local_files, library_folders and
-- file_overrides is relative to its root, slash-separated.
CREATE TABLE library_roots (
    id       INTEGER PRIMARY KEY,
    path     TEXT NOT NULL UNIQUE,  -- absolute, as the OS spells it
    added_at INTEGER NOT NULL
);

CREATE TABLE local_files (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    series_id   INTEGER REFERENCES series(id) ON DELETE SET NULL,
    root_id     INTEGER NOT NULL REFERENCES library_roots(id) ON DELETE CASCADE,
    path        TEXT NOT NULL,
    size        INTEGER NOT NULL DEFAULT 0,
    mtime       INTEGER NOT NULL DEFAULT 0,
    ep_from     REAL,  -- ".5" episodes keep their fraction
    ep_to       REAL,
    group_name  TEXT NOT NULL DEFAULT '',
    resolution  TEXT NOT NULL DEFAULT '',
    version     INTEGER NOT NULL DEFAULT 1,
    parsed_json TEXT NOT NULL DEFAULT '{}',
    scanned_at  INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'unknown' CHECK (status IN ('present', 'unknown', 'ignored')),
    confidence REAL NOT NULL DEFAULT 0,
    method TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    folder_series_id INTEGER,
    suggestion INTEGER,
    ident_context TEXT NOT NULL DEFAULT '',
    -- Why an ignored file is ignored; reason is display text only. '' for other statuses.
    ignore_kind TEXT NOT NULL DEFAULT '' CHECK (ignore_kind IN
        ('', 'extras', 'not_episode', 'special', 'hardlink', 'override_extra', 'override_ignore')),
    UNIQUE (root_id, path)
);

CREATE TABLE releases (
    infohash    TEXT PRIMARY KEY,
    source      TEXT NOT NULL,
    title       TEXT NOT NULL,
    link        TEXT NOT NULL DEFAULT '',
    view_url    TEXT NOT NULL DEFAULT '',
    size        INTEGER NOT NULL DEFAULT 0,
    seeders     INTEGER NOT NULL DEFAULT 0,
    leechers    INTEGER NOT NULL DEFAULT 0,
    trusted     INTEGER NOT NULL DEFAULT 0,
    remake      INTEGER NOT NULL DEFAULT 0,
    pub_date    INTEGER,
    parsed_json TEXT NOT NULL DEFAULT '{}',
    series_id   INTEGER REFERENCES series(id) ON DELETE SET NULL,
    ep_from     INTEGER,
    ep_to       INTEGER,
    is_batch    INTEGER NOT NULL DEFAULT 0,
    confidence  REAL NOT NULL DEFAULT 0,
    first_seen  INTEGER NOT NULL,
    last_seen   INTEGER NOT NULL
);

CREATE TABLE runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    stats_json  TEXT NOT NULL DEFAULT '{}',
    error       TEXT NOT NULL DEFAULT ''
);

CREATE TABLE decisions (
    run_id       INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    infohash     TEXT NOT NULL,
    series_id    INTEGER REFERENCES series(id) ON DELETE SET NULL,
    verdict      TEXT NOT NULL CHECK (verdict IN ('picked', 'rejected', 'skipped')),
    reasons_json TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (run_id, infohash)
);

CREATE TABLE downloads (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    infohash    TEXT NOT NULL UNIQUE,
    series_id   INTEGER REFERENCES series(id) ON DELETE SET NULL,
    ep_from     INTEGER,
    ep_to       INTEGER,
    client_id   TEXT NOT NULL DEFAULT '',
    save_path   TEXT NOT NULL DEFAULT '',
    state       TEXT NOT NULL CHECK (state IN ('queued', 'downloading', 'completed', 'failed', 'stalled', 'removed')),
    added_at    INTEGER NOT NULL,
    finished_at INTEGER,
    error       TEXT NOT NULL DEFAULT '',
    stalled_since INTEGER,
    episodes TEXT,
    progress REAL NOT NULL DEFAULT 0
);

-- The built-in engine's torrents (#109): what the app re-adds after a restart and the totals
-- librqbit does not keep (uploaded bytes, completion time for the seed time).
CREATE TABLE engine_torrents (
    infohash     TEXT PRIMARY KEY,  -- lower-case hex
    series_id    INTEGER REFERENCES series(id) ON DELETE SET NULL,
    name         TEXT NOT NULL DEFAULT '',
    link         TEXT NOT NULL DEFAULT '',  -- the magnet or .torrent URL it was added from; '' for a file
    torrent      BLOB,  -- the .torrent file when it was added as one
    save_path    TEXT NOT NULL,
    stopped      INTEGER NOT NULL DEFAULT 0,  -- paused by the owner
    seeded       INTEGER NOT NULL DEFAULT 0,  -- seeding limit reached with seed action "stop"
    uploaded     INTEGER NOT NULL DEFAULT 0,  -- bytes, all sessions together
    added_at     INTEGER NOT NULL,  -- unix seconds; the queue order
    completed_at INTEGER  -- unix seconds when every piece was first verified; the seed time counts from here
);

CREATE TABLE rules (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    name              TEXT NOT NULL,
    enabled           INTEGER NOT NULL DEFAULT 1,
    priority          INTEGER NOT NULL DEFAULT 0,
    action            TEXT NOT NULL,
    match             TEXT NOT NULL DEFAULT 'all',
    scope_series_json TEXT NOT NULL DEFAULT '[]',
    conditions_json   TEXT NOT NULL DEFAULT '[]'
);

CREATE TABLE group_priority (
    group_name      TEXT NOT NULL,
    rank            INTEGER NOT NULL,
    scope_series_id INTEGER NOT NULL DEFAULT 0,  -- 0 = global
    PRIMARY KEY (group_name, scope_series_id)
);

CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE kv_cache (
    key        TEXT PRIMARY KEY,
    value      BLOB NOT NULL,
    expires_at INTEGER  -- NULL = never expires
);

CREATE TABLE series_queries (
    series_id INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    query     TEXT NOT NULL,
    PRIMARY KEY (series_id, query)
);

CREATE TABLE search_state (
    series_id      INTEGER PRIMARY KEY REFERENCES series(id) ON DELETE CASCADE,
    attempts       INTEGER NOT NULL DEFAULT 0,  -- consecutive fruitless searches
    last_search_at INTEGER NOT NULL,
    next_search_at INTEGER NOT NULL,
    wanted_json    TEXT NOT NULL DEFAULT '[]',  -- wanted episodes at the last search
    note           TEXT NOT NULL DEFAULT ''  -- outcome of the last search
);

CREATE TABLE ignore_patterns (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    series_id INTEGER NOT NULL DEFAULT 0,
    pattern   TEXT NOT NULL,
    UNIQUE (series_id, pattern)
);

CREATE TABLE pins (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT NOT NULL CHECK (kind IN ('infohash', 'prefix')),
    key        TEXT NOT NULL,
    series_id  INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    UNIQUE (kind, key)
);

CREATE TABLE library_folders (
    root_id    INTEGER NOT NULL REFERENCES library_roots(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,
    series_id  INTEGER REFERENCES series(id) ON DELETE SET NULL,  -- NULL = unmapped
    confidence REAL NOT NULL DEFAULT 0,
    method     TEXT NOT NULL CHECK (method IN ('manual', 'auto', 'created', 'none')),  -- manual = locked by the user
    suggestion INTEGER,  -- best guess when unmapped
    notes      TEXT NOT NULL DEFAULT '',
    scanned_at INTEGER NOT NULL,
    candidates TEXT NOT NULL DEFAULT '',
    -- 1: the series' own folder, where its downloads go. Only counts with a series_id: deleting
    -- a series sets series_id NULL and leaves own as it was, so no CHECK ties the two.
    own        INTEGER NOT NULL DEFAULT 0 CHECK (own IN (0, 1)),
    PRIMARY KEY (root_id, path)
);

CREATE TABLE episode_history (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    series_id     INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    episode       INTEGER NOT NULL,
    from_state    TEXT NOT NULL DEFAULT '',
    to_state      TEXT NOT NULL,
    actor         TEXT NOT NULL,
    reason        TEXT NOT NULL DEFAULT '',
    download_id   INTEGER,
    local_file_id INTEGER,
    at            INTEGER NOT NULL
);

CREATE TABLE series_gates (
    series_id  INTEGER PRIMARY KEY REFERENCES series(id) ON DELETE CASCADE,
    gates_json TEXT NOT NULL CHECK (json_valid(gates_json) AND json_type(gates_json) = 'object'),
    updated_at INTEGER NOT NULL
);

CREATE TABLE approvals (
    id          INTEGER PRIMARY KEY,
    series_id   INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    infohash    TEXT NOT NULL,  -- lower-case hex; the release is the releases row of this hash
    episodes    TEXT NOT NULL DEFAULT '[]',  -- JSON: the wanted episodes the release covers
    ep_from     INTEGER,  -- the range the download will record
    ep_to       INTEGER,
    reasons     TEXT NOT NULL DEFAULT '[]',  -- JSON: why the planner picked it
    run_id      INTEGER,
    status      TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'expired')),
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    decided_at  INTEGER,
    decided_by  TEXT NOT NULL DEFAULT '',  -- user, expiry
    note        TEXT NOT NULL DEFAULT ''   -- what happened when it was carried out
);

CREATE TABLE external_ids (
    namespace   TEXT NOT NULL,  -- provider.Namespace: anilist, mal, kitsu, anidb, ...
    external_id TEXT NOT NULL,
    series_id   INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    source      TEXT NOT NULL,  -- provenance: list:<instance>, metadata:<instance>, anime-relations, offline-db, user
    entry       INTEGER NOT NULL DEFAULT 0,  -- 1: the series' own entry at a list (the list's ID of it), 0: a cross reference
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (namespace, external_id)
);

CREATE TABLE series_relations (
    series_id     INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    namespace     TEXT NOT NULL,
    related_id    TEXT NOT NULL,
    relation_type TEXT NOT NULL,
    PRIMARY KEY (series_id, namespace, related_id, relation_type)
);

-- AniList entries outside the catalog that a franchise walk fetched (step 7 writes them); the
-- show mapping reads them for the franchise root (#51).
CREATE TABLE anilist_media (
    anilist_id    INTEGER PRIMARY KEY,
    format        TEXT NOT NULL DEFAULT '',
    season_year   INTEGER,
    title_romaji  TEXT NOT NULL DEFAULT '',
    title_english TEXT NOT NULL DEFAULT '',
    title_native  TEXT NOT NULL DEFAULT '',
    prequels      TEXT NOT NULL DEFAULT '',  -- comma-separated AniList ids
    fetched_at    INTEGER NOT NULL  -- unix seconds (UTC)
);

CREATE TABLE episode_state (
    series_id     INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    episode       INTEGER NOT NULL,
    state         TEXT NOT NULL CHECK (state IN ('wanted', 'downloading', 'on_disk', 'upgrading', 'acquired_removed', 'watched', 'skipped', 'blocked', 'unavailable')),
    download_id   INTEGER REFERENCES downloads(id) ON DELETE SET NULL,
    local_file_id INTEGER REFERENCES local_files(id) ON DELETE SET NULL,
    local_path    TEXT NOT NULL DEFAULT '',
    actor         TEXT NOT NULL,
    reason        TEXT NOT NULL DEFAULT '',
    updated_at    INTEGER NOT NULL,
    PRIMARY KEY (series_id, episode)
);

CREATE TABLE episode_keep (
    series_id  INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    episode    INTEGER NOT NULL,
    reason     TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (series_id, episode)
);

CREATE TABLE series_group_lock (
    series_id  INTEGER PRIMARY KEY REFERENCES series(id) ON DELETE CASCADE,
    group_name TEXT NOT NULL,
    origin     TEXT NOT NULL CHECK (origin IN ('schedule', 'download', 'inferred', 'manual', 'unlocked')),
    updated_at INTEGER NOT NULL,
    CHECK ((origin = 'unlocked') = (group_name = ''))
);

CREATE TABLE blocked_releases (
    series_id  INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    infohash   TEXT NOT NULL,  -- lower-case hex
    title      TEXT NOT NULL,  -- the release title when it was blocked
    blocked_at INTEGER NOT NULL,  -- unix seconds (UTC)
    blocked_by TEXT NOT NULL,  -- "user", "link" or "token:<name>"
    PRIMARY KEY (series_id, infohash)
);

CREATE TABLE episode_replacements (
    series_id    INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    episode      INTEGER NOT NULL,
    old_file_id  INTEGER NOT NULL,  -- local_files.id of the file to replace
    old_path     TEXT NOT NULL,  -- its path below library_root when asked
    infohash     TEXT NOT NULL,  -- the blocked release that produced it; '' when none is known
    requested_at INTEGER NOT NULL,  -- unix seconds (UTC)
    requested_by TEXT NOT NULL,
    PRIMARY KEY (series_id, episode)
);

CREATE TABLE upgrades (
    id          INTEGER PRIMARY KEY,
    series_id   INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    episode     INTEGER NOT NULL,
    infohash    TEXT NOT NULL,
    title       TEXT NOT NULL DEFAULT '',
    download_id INTEGER REFERENCES downloads(id) ON DELETE SET NULL,
    old_file_id INTEGER,  -- no foreign key: the row goes with the file
    old_path    TEXT NOT NULL DEFAULT '',
    old_quality TEXT NOT NULL DEFAULT '',
    new_quality TEXT NOT NULL DEFAULT '',
    reason      TEXT NOT NULL DEFAULT '',
    state       TEXT NOT NULL CHECK (state IN ('downloading', 'replaced', 'failed', 'rejected', 'cancelled')),
    note        TEXT NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    finished_at INTEGER
);

CREATE TABLE file_overrides (
    root_id    INTEGER NOT NULL REFERENCES library_roots(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('episode', 'extra', 'ignore')),
    series_id  INTEGER,
    ep_from    REAL,
    ep_to      REAL,
    created_at INTEGER NOT NULL,  -- unix seconds (UTC), like every other timestamp here
    PRIMARY KEY (root_id, path)
);

-- What the AniList account's list says about a series (#68): one row per series on the list,
-- written by the list sync, follow and unfollow. mimamori keeps status and progress; the desktop
-- also keeps the entry's other fields, so a list edit can show them and queue changes to them.
CREATE TABLE series_list_entries (
    series_id       INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    instance        TEXT NOT NULL,  -- the account: 'anilist'
    status          TEXT NOT NULL,  -- CURRENT, PLANNING, COMPLETED, DROPPED, PAUSED, REPEATING
    progress        INTEGER NOT NULL DEFAULT 0,
    score           REAL NOT NULL DEFAULT 0,  -- in the account's score format; 0 is no score
    repeat_count    INTEGER NOT NULL DEFAULT 0,  -- rewatches
    started_at      TEXT NOT NULL DEFAULT '',  -- AniList FuzzyDate: YYYY, YYYY-MM or YYYY-MM-DD; '' unknown
    completed_at    TEXT NOT NULL DEFAULT '',
    notes           TEXT NOT NULL DEFAULT '',
    list_updated_at INTEGER,  -- AniList's updatedAt, unix seconds (UTC); NULL when unknown
    updated_at      INTEGER NOT NULL,  -- when this row was written
    PRIMARY KEY (series_id, instance)
);

-- Offline list edits (#68): one per entry; NULL fields are not part of the edit.
CREATE TABLE list_edit_queue (
    series_id       INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    instance        TEXT NOT NULL,     -- the account: 'anilist'
    namespace       TEXT NOT NULL,     -- the entry's ID at the list
    external_id     TEXT NOT NULL,
    status          TEXT,
    progress        INTEGER,
    score           REAL,
    repeat_count    INTEGER,
    started_at      TEXT,
    completed_at    TEXT,
    notes           TEXT,
    base_updated_at INTEGER,           -- the entry's list_updated_at when first edited; NULL: no entry yet
    queued_at       INTEGER NOT NULL,  -- the last edit's time, unix seconds
    PRIMARY KEY (series_id, instance)
);

-- ID mappings that did not fit (#68): a claim (by source) puts namespace:external_id with
-- series_id. kind 'taken': the ID is mapped to other_series_id; 'differs': series_id has
-- other_id in the namespace (other_series_id is 0). hold marks a possible duplicate: while the
-- conflict is open neither series is planned. No foreign key: a conflict outlives a deleted
-- series until it is resolved, as in mimamori.
CREATE TABLE id_conflicts (
    id              INTEGER PRIMARY KEY,
    kind            TEXT NOT NULL CHECK (kind IN ('taken', 'differs')),
    namespace       TEXT NOT NULL,
    external_id     TEXT NOT NULL,
    series_id       INTEGER NOT NULL,
    other_series_id INTEGER NOT NULL DEFAULT 0,
    other_id        TEXT NOT NULL DEFAULT '',
    source          TEXT NOT NULL,
    hold            INTEGER NOT NULL DEFAULT 0,
    detail          TEXT NOT NULL DEFAULT '',
    status          TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved', 'dismissed')),
    resolution      TEXT NOT NULL DEFAULT '',
    created_at      INTEGER NOT NULL,  -- unix seconds
    updated_at      INTEGER NOT NULL,  -- unix seconds
    UNIQUE (kind, namespace, external_id, series_id, other_series_id)
);

-- External IDs the user detached from a series: the mapping never puts them back there.
CREATE TABLE external_id_rejections (
    namespace   TEXT NOT NULL,
    external_id TEXT NOT NULL,
    series_id   INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    created_at  INTEGER NOT NULL,  -- unix seconds
    PRIMARY KEY (namespace, external_id, series_id)
);

-- Where the user's player left an episode (step 10, docs/research/player-tracking.md "Watched
-- rule"): the resume point and the played ranges, summed across sessions. Keyed by episode, not
-- by file, so a rescan or an upgraded file keeps it.
CREATE TABLE playback (
    series_id   INTEGER NOT NULL REFERENCES series(id) ON DELETE CASCADE,
    episode     INTEGER NOT NULL,
    position    REAL,                         -- resume point in seconds; NULL: from the start
    duration    REAL,                         -- seconds, as the player reported it
    ranges_json TEXT NOT NULL DEFAULT '[]',   -- played ranges [[start, end], ...] in seconds, merged
    watched_at  INTEGER,                      -- when the watched rule was first met, unix seconds
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (series_id, episode)
);

CREATE INDEX id_conflicts_status ON id_conflicts(status, id);

CREATE INDEX series_titles_normalized ON series_titles(normalized);

CREATE INDEX local_files_series ON local_files(series_id);

CREATE INDEX releases_series ON releases(series_id);

CREATE INDEX downloads_series ON downloads(series_id);

CREATE INDEX library_folders_series ON library_folders(series_id);

CREATE UNIQUE INDEX library_folders_own ON library_folders(series_id) WHERE own = 1;

CREATE INDEX releases_last_seen ON releases(series_id, last_seen);

CREATE INDEX episode_history_episode ON episode_history(series_id, episode);

CREATE INDEX approvals_status ON approvals(status, id);

CREATE INDEX approvals_series ON approvals(series_id, status);

CREATE INDEX external_ids_series ON external_ids(series_id, namespace);

CREATE INDEX series_relations_related ON series_relations(namespace, related_id);

CREATE INDEX episode_state_download ON episode_state(download_id);

CREATE INDEX episode_state_file ON episode_state(local_file_id);

CREATE INDEX upgrades_episode ON upgrades(series_id, episode);

CREATE INDEX upgrades_download ON upgrades(download_id);

CREATE INDEX decisions_series ON decisions(series_id, run_id DESC, infohash);
