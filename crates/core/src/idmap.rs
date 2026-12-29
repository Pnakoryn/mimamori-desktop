//! The pure part of the cross-provider ID mapping, ported from mimamori v0.1.0
//! `internal/idmap` (`offline.go`, `mapper.go`): the offline mapping database (manami's
//! anime-offline-database reduced to its cross references), its parsers, the anime-relations
//! cross references as a database, and the ranks of mapping sources. The weekly download
//! (`Offline.Load`/`Refresh`) is not ported: the app uses the embedded snapshot.
//! Error texts are Go's.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde::Deserialize;

use crate::metadata::{ExternalId, quote};
use crate::relations::Table;

/// A mapping the user made or confirmed.
pub const SOURCE_USER: &str = "user";
/// A cross reference from the anime-relations rules.
pub const SOURCE_RELATIONS: &str = "anime-relations";
/// A cross reference from the offline database.
pub const SOURCE_OFFLINE: &str = "offline-db";

/// The rank of a list's or the user's own entry ID: an entry ranks at least this unless its
/// source is the user's.
pub const RANK_PRIMARY: i64 = 60;

/// The source of what a list instance says.
#[must_use]
pub fn list_source(instance: &str) -> String {
    format!("list:{instance}")
}

/// The source of what a metadata provider instance says.
#[must_use]
pub fn metadata_source(instance: &str) -> String {
    format!("metadata:{instance}")
}

/// How much a mapping from `source` is trusted: a higher rank overrules a lower one.
#[must_use]
pub fn rank(source: &str) -> i64 {
    match source {
        SOURCE_USER => 100,
        SOURCE_RELATIONS => 20,
        s if s.starts_with("list:") => 50,
        s if s.starts_with("metadata:") => 40,
        _ => 10,
    }
}

/// The offline database as embedded: mimamori v0.1.0's `offline-ids.tsv` (`ODbL` 1.0, see
/// `idmap/offline-ids.LICENSE.md`).
pub const OFFLINE_SNAPSHOT: &[u8] = include_bytes!("idmap/offline-ids.tsv");

/// The parsed embedded snapshot.
///
/// # Errors
/// Never for the shipped file; the parse error otherwise.
pub fn embedded_offline() -> Result<Db, String> {
    let text = std::str::from_utf8(OFFLINE_SNAPSHOT).map_err(|e| e.to_string())?;
    parse_tsv(text)
}

/// The TSV columns, in order.
const COLUMNS: [&str; 4] = ["anilist", "mal", "kitsu", "anidb"];

/// `bufio.MaxScanTokenSize`: the longest line `parse_tsv` reads.
const MAX_TSV_LINE: usize = 64 * 1024;
/// The longest line `parse_manami` reads.
const MAX_MANAMI_LINE: usize = 16 << 20;

const TOO_LONG: &str = "idmap: read offline database: bufio.Scanner: token too long";

/// A parsed offline mapping database (Go's `DB`): entries of IDs of one show at several
/// sites. An ID two entries claim maps nothing.
#[derive(Debug, Clone, Default)]
pub struct Db {
    /// The date of the data, "" when unknown.
    pub updated: String,
    entries: Vec<Vec<ExternalId>>,
    /// The entry of each ID; `None` when several entries name it.
    index: HashMap<ExternalId, Option<usize>>,
}

impl Db {
    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every ID of the entry naming `id` (`id` included), or `None` when no entry or several
    /// do.
    #[must_use]
    pub fn lookup(&self, id: &ExternalId) -> Option<Vec<ExternalId>> {
        let i = (*self.index.get(id)?)?;
        Some(self.entries[i].clone())
    }

    /// The database as TSV, the format `parse_tsv` reads.
    #[must_use]
    pub fn write_tsv(&self) -> String {
        let mut out = format!(
            "# Cross references of manami-project/anime-offline-database (ODbL 1.0, contents DbCL 1.0).\n\
             # Derived database, available under the ODbL 1.0: see offline-ids.LICENSE.md.\n\
             # updated: {}\n# columns: {}\n",
            self.updated,
            COLUMNS.join(" ")
        );
        for ids in &self.entries {
            let cells: Vec<&str> = COLUMNS
                .iter()
                .map(|ns| {
                    ids.iter()
                        .find(|e| e.namespace == *ns)
                        .map_or("", |e| e.id.as_str())
                })
                .collect();
            let _ = writeln!(out, "{}", cells.join("\t"));
        }
        out
    }

    /// Adds an entry; one with fewer than two IDs maps nothing and is left out.
    fn add(&mut self, ids: Vec<ExternalId>) {
        if ids.len() < 2 {
            return;
        }
        let i = self.entries.len();
        for id in &ids {
            self.index
                .entry(id.clone())
                .and_modify(|e| {
                    if *e != Some(i) {
                        *e = None;
                    }
                })
                .or_insert(Some(i));
        }
        self.entries.push(ids);
    }
}

/// Go's `strconv.Atoi` succeeding with a positive number.
fn valid_id(s: &str) -> bool {
    s.parse::<i64>().is_ok_and(|n| n > 0)
}

fn ext(namespace: &str, id: &str) -> ExternalId {
    ExternalId {
        namespace: namespace.to_owned(),
        id: id.to_owned(),
    }
}

/// The lines of `text` as Go's `bufio.Scanner` with `ScanLines` gives them: split at `\n`,
/// one trailing `\r` dropped, no empty last line; a line of `max` bytes or more fails.
fn scan_lines(text: &str, max: usize) -> impl Iterator<Item = Result<&str, String>> {
    let mut rest = Some(text);
    std::iter::from_fn(move || {
        let r = rest.filter(|r| !r.is_empty())?;
        let (line, next) = match r.find('\n') {
            Some(i) => (&r[..i], Some(&r[i + 1..])),
            None => (r, None),
        };
        if line.len() >= max {
            rest = None;
            return Some(Err(TOO_LONG.to_owned()));
        }
        rest = next;
        Some(Ok(line.strip_suffix('\r').unwrap_or(line)))
    })
}

/// Parses the TSV form of the database (`write_tsv`'s): `#` comments (`# updated: x` sets
/// `updated`; the last one wins), blank lines, and lines of four columns (`anilist`, `mal`,
/// `kitsu`, `anidb`), each empty or a positive number.
///
/// # Errors
/// Go's text for a line with another column count, a bad ID or a line too long.
pub fn parse_tsv(text: &str) -> Result<Db, String> {
    let mut db = Db::default();
    for (n, line) in scan_lines(text, MAX_TSV_LINE).enumerate() {
        let line = line?;
        let n = n + 1;
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            if let Some(v) = comment.trim().strip_prefix("updated:") {
                v.trim().clone_into(&mut db.updated);
            }
            continue;
        }
        let cells: Vec<&str> = line.split('\t').collect();
        if cells.len() != COLUMNS.len() {
            return Err(format!(
                "idmap: offline database line {n}: want {} columns",
                COLUMNS.len()
            ));
        }
        let mut ids = Vec::new();
        for (ns, cell) in COLUMNS.iter().zip(cells) {
            if cell.is_empty() {
                continue;
            }
            if !valid_id(cell) {
                return Err(format!(
                    "idmap: offline database line {n}: bad ID {}",
                    quote(cell)
                ));
            }
            ids.push(ext(ns, cell));
        }
        db.add(ids);
    }
    Ok(db)
}

/// The sites `source_ids` reads, by URL prefix.
const SITES: [(&str, &str); 5] = [
    ("https://anilist.co/anime/", "anilist"),
    ("https://myanimelist.net/anime/", "mal"),
    ("https://kitsu.app/anime/", "kitsu"),
    ("https://kitsu.io/anime/", "kitsu"),
    ("https://anidb.net/anime/", "anidb"),
];

/// The IDs in manami's source URLs, in source order. A site named twice (even with the same
/// ID) is left out; other sites, `http://` and bad IDs are ignored.
#[must_use]
pub fn source_ids(sources: &[String]) -> Vec<ExternalId> {
    let mut found: Vec<(ExternalId, usize)> = Vec::new();
    for s in sources {
        let Some((ns, id)) = SITES
            .iter()
            .find_map(|(prefix, ns)| s.strip_prefix(prefix).map(|id| (*ns, id)))
        else {
            continue;
        };
        if !valid_id(id) {
            continue;
        }
        match found.iter_mut().find(|(e, _)| e.namespace == ns) {
            Some((_, n)) => *n += 1,
            None => found.push((ext(ns, id), 1)),
        }
    }
    found
        .into_iter()
        .filter(|(_, n)| *n == 1)
        .map(|(e, _)| e)
        .collect()
}

#[derive(Deserialize, Default)]
struct ManamiLicense {
    name: Option<String>,
}

#[derive(Deserialize)]
struct ManamiHeader {
    #[serde(default)]
    license: Option<ManamiLicense>,
    #[serde(default, rename = "lastUpdate")]
    last_update: Option<String>,
}

#[derive(Deserialize)]
struct ManamiEntry {
    #[serde(default)]
    sources: Option<Vec<String>>,
}

/// Parses manami's anime-offline-database in its JSON Lines form: line 1 the header (it must
/// name the `ODbL` licence and its `lastUpdate`), then one entry per line; whitespace-only
/// lines are skipped.
///
/// # Errors
/// Go's text for a missing header or licence, a line too long, or a line that is not an
/// entry (`idmap: offline database line N: ` and the JSON error).
pub fn parse_manami(text: &str) -> Result<Db, String> {
    let mut db = Db::default();
    let mut updated = String::new();
    for (n, line) in scan_lines(text, MAX_MANAMI_LINE).enumerate() {
        let line = line?;
        let n = n + 1;
        if line.trim().is_empty() {
            continue;
        }
        if n == 1 {
            let h: ManamiHeader = serde_json::from_str(line)
                .map_err(|e| format!("idmap: offline database line 1: {e}"))?;
            let licence = h.license.unwrap_or_default().name.unwrap_or_default();
            if !licence.contains("ODbL") {
                return Err(
                    "idmap: offline database: the header does not name the ODbL licence".into(),
                );
            }
            updated = h.last_update.unwrap_or_default();
            continue;
        }
        let e: ManamiEntry = serde_json::from_str(line)
            .map_err(|e| format!("idmap: offline database line {n}: {e}"))?;
        db.add(source_ids(&e.sources.unwrap_or_default()));
    }
    if updated.is_empty() {
        return Err("idmap: offline database has no header".into());
    }
    db.updated = updated;
    Ok(db)
}

/// The cross references of the anime-relations rules as a database (`updated` is "").
#[must_use]
pub fn relations_db(t: &Table) -> Db {
    let mut db = Db::default();
    for r in t.refs() {
        let ids = [("anilist", r.anilist), ("mal", r.mal), ("kitsu", r.kitsu)]
            .into_iter()
            .filter(|(_, id)| *id != 0)
            .map(|(ns, id)| ext(ns, &id.to_string()))
            .collect();
        db.add(ids);
    }
    db
}
