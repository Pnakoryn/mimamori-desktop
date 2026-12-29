//! The managed engine's rows (mimamori v0.1.0 `internal/store/embedded.go`): what librqbit does
//! not keep about a torrent.

use rusqlite::{Connection, params};

use super::Error;

/// One row of `engine_torrents`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineTorrent {
    /// Lower-case hex.
    pub info_hash: String,
    pub series_id: Option<i64>,
    pub name: String,
    /// The magnet or `.torrent` URL it was added from; `""` for a file.
    pub link: String,
    /// The `.torrent` file when it was added as one.
    pub torrent: Option<Vec<u8>>,
    pub save_path: String,
    /// Paused by the owner.
    pub stopped: bool,
    /// The seeding limit was reached with seed action "stop".
    pub seeded: bool,
    /// Bytes, all sessions together.
    pub uploaded: i64,
    /// Unix seconds; the queue order.
    pub added_at: i64,
    /// Unix seconds when every piece was first verified.
    pub completed_at: Option<i64>,
}

/// Inserts the row, or on the same hash updates every column but `added_at`. The hash is stored
/// lower-cased.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn upsert_engine_torrent(c: &Connection, t: &EngineTorrent) -> Result<(), Error> {
    c.execute(
        "INSERT INTO engine_torrents
            (infohash, series_id, name, link, torrent, save_path, stopped, seeded, uploaded,
             added_at, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(infohash) DO UPDATE SET
            series_id = excluded.series_id, name = excluded.name, link = excluded.link,
            torrent = excluded.torrent, save_path = excluded.save_path,
            stopped = excluded.stopped, seeded = excluded.seeded, uploaded = excluded.uploaded,
            completed_at = excluded.completed_at",
        params![
            t.info_hash.to_lowercase(),
            t.series_id,
            t.name,
            t.link,
            t.torrent,
            t.save_path,
            t.stopped,
            t.seeded,
            t.uploaded,
            t.added_at,
            t.completed_at,
        ],
    )?;
    Ok(())
}

/// Every row, oldest first.
///
/// # Errors
/// `Error::Sqlite` on read failure.
pub fn list_engine_torrents(c: &Connection) -> Result<Vec<EngineTorrent>, Error> {
    let mut st = c.prepare_cached(
        "SELECT infohash, series_id, name, link, torrent, save_path, stopped, seeded, uploaded,
                added_at, completed_at
         FROM engine_torrents ORDER BY added_at, infohash",
    )?;
    let rows = st.query_map([], |r| {
        Ok(EngineTorrent {
            info_hash: r.get(0)?,
            series_id: r.get(1)?,
            name: r.get(2)?,
            link: r.get(3)?,
            torrent: r.get(4)?,
            save_path: r.get(5)?,
            stopped: r.get(6)?,
            seeded: r.get(7)?,
            uploaded: r.get(8)?,
            added_at: r.get(9)?,
            completed_at: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Deletes the row of `info_hash`; a missing row is not an error.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn delete_engine_torrent(c: &Connection, info_hash: &str) -> Result<(), Error> {
    c.execute(
        "DELETE FROM engine_torrents WHERE infohash = ?1",
        params![info_hash.to_lowercase()],
    )?;
    Ok(())
}
