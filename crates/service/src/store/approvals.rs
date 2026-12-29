//! The ask list's rows, ported from mimamori v0.1.0 `internal/store/approvals.go`. The release
//! (title, link, group, ...) is read from the `releases` row of the approval's info hash.

use rusqlite::{Connection, params, params_from_iter};

use super::Error;
use super::wanted::bad_column;

/// How long a decided approval is kept (90 days), in seconds.
pub const DECIDED_RETENTION: i64 = 90 * 86_400;

/// Where an approval stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl ApprovalStatus {
    /// The status named by exactly this text.
    #[must_use]
    pub fn parse(s: &str) -> Option<ApprovalStatus> {
        match s {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }

    /// The stored text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }
}

/// One approval with its release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub id: i64,
    pub series_id: i64,
    pub info_hash: String,
    pub title: String,
    pub link: String,
    pub view_url: String,
    pub source: String,
    pub group: String,
    pub size: i64,
    pub seeders: i64,
    pub batch: bool,
    pub episodes: Vec<u32>,
    pub ep_from: Option<u32>,
    pub ep_to: Option<u32>,
    pub reasons: Vec<String>,
    pub run_id: Option<i64>,
    pub status: ApprovalStatus,
    pub created_at: i64,
    pub expires_at: i64,
    pub decided_at: Option<i64>,
    pub decided_by: String,
    pub note: String,
}

/// An approval to insert.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewApproval {
    pub series_id: i64,
    pub info_hash: String,
    pub episodes: Vec<u32>,
    pub ep_from: Option<u32>,
    pub ep_to: Option<u32>,
    pub reasons: Vec<String>,
    pub run_id: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
}

const SELECT: &str = "SELECT a.id, a.series_id, a.infohash,
        COALESCE(r.title, ''), COALESCE(r.link, ''), COALESCE(r.view_url, ''),
        COALESCE(r.source, ''), COALESCE(json_extract(r.parsed_json, '$.Group'), ''),
        COALESCE(r.size, 0), COALESCE(r.seeders, 0), COALESCE(r.is_batch, 0),
        a.episodes, a.ep_from, a.ep_to, a.reasons, a.run_id, a.status,
        a.created_at, a.expires_at, a.decided_at, a.decided_by, a.note
    FROM approvals a
    LEFT JOIN releases r ON r.rowid = (
        SELECT x.rowid FROM releases x WHERE lower(x.infohash) = lower(a.infohash)
        ORDER BY x.infohash = a.infohash DESC, x.rowid LIMIT 1)";

fn query(
    c: &Connection,
    tail: &str,
    args: &[rusqlite::types::Value],
) -> Result<Vec<Approval>, Error> {
    let mut st = c.prepare(&format!("{SELECT} {tail}"))?;
    let rows = st.query_map(params_from_iter(args), |r| {
        let status: String = r.get(16)?;
        let from: Option<u32> = r.get(12)?;
        let to: Option<u32> = r.get(13)?;
        let range = from.zip(to);
        Ok((
            Approval {
                id: r.get(0)?,
                series_id: r.get(1)?,
                info_hash: r.get(2)?,
                title: r.get(3)?,
                link: r.get(4)?,
                view_url: r.get(5)?,
                source: r.get(6)?,
                group: r.get(7)?,
                size: r.get(8)?,
                seeders: r.get(9)?,
                batch: r.get(10)?,
                episodes: Vec::new(),
                ep_from: range.map(|p| p.0),
                ep_to: range.map(|p| p.1),
                reasons: Vec::new(),
                run_id: r.get(15)?,
                status: ApprovalStatus::parse(&status)
                    .ok_or_else(|| bad_column(16, "status", &status))?,
                created_at: r.get(17)?,
                expires_at: r.get(18)?,
                decided_at: r.get(19)?,
                decided_by: r.get(20)?,
                note: r.get(21)?,
            },
            r.get::<_, String>(11)?,
            r.get::<_, String>(14)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mut a, eps, reasons) = row?;
        a.episodes = serde_json::from_str(&eps)?;
        a.reasons = serde_json::from_str(&reasons)?;
        out.push(a);
    }
    Ok(out)
}

/// Insert a pending approval and return its ID. The info hash is stored as given; run 0 is
/// stored as no run.
///
/// # Errors
/// `Error::Json` if the lists do not encode; `Error::Sqlite` on write failure.
pub fn insert_approval(c: &Connection, a: &NewApproval) -> Result<i64, Error> {
    c.execute(
        "INSERT INTO approvals (series_id, infohash, episodes, ep_from, ep_to, reasons, run_id,
                                status, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
        params![
            a.series_id,
            a.info_hash,
            serde_json::to_string(&a.episodes)?,
            a.ep_from,
            a.ep_to,
            serde_json::to_string(&a.reasons)?,
            a.run_id.filter(|&r| r != 0),
            a.created_at,
            a.expires_at,
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// One approval by ID.
///
/// # Errors
/// `Error::NotFound` without a row; `Error::Json` for a bad list; `Error::Sqlite` on query
/// failure or an unknown status.
pub fn get_approval(c: &Connection, id: i64) -> Result<Approval, Error> {
    query(c, "WHERE a.id = ?1", &[id.into()])?
        .pop()
        .ok_or(Error::NotFound)
}

/// Approvals, pending ones oldest first, then decided ones newest first; `limit` 0 is all,
/// no `statuses` is every status.
///
/// # Errors
/// `Error::Json` for a bad list; `Error::Sqlite` on query failure or an unknown status.
pub fn list_approvals(
    c: &Connection,
    limit: usize,
    statuses: &[ApprovalStatus],
) -> Result<Vec<Approval>, Error> {
    let mut tail = String::new();
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if !statuses.is_empty() {
        let marks = vec!["?"; statuses.len()].join(", ");
        tail = format!("WHERE a.status IN ({marks}) ");
        args.extend(statuses.iter().map(|s| s.as_str().to_owned().into()));
    }
    tail.push_str(
        "ORDER BY a.status <> 'pending', CASE WHEN a.status = 'pending' THEN a.id ELSE -a.id END",
    );
    if limit > 0 {
        tail.push_str(" LIMIT ?");
        args.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
    }
    query(c, &tail, &args)
}

/// How many approvals are pending.
///
/// # Errors
/// `Error::Sqlite` on query failure.
pub fn count_pending_approvals(c: &Connection) -> Result<usize, Error> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM approvals WHERE status = 'pending'",
        [],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Decide a pending approval that has not expired at `now`; whether a row changed.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn decide_approval(
    c: &Connection,
    id: i64,
    status: ApprovalStatus,
    by: &str,
    now: i64,
) -> Result<bool, Error> {
    let n = c.execute(
        "UPDATE approvals SET status = ?1, decided_at = ?2, decided_by = ?3
         WHERE id = ?4 AND status = 'pending' AND expires_at > ?2",
        params![status.as_str(), now, by, id],
    )?;
    Ok(n > 0)
}

/// Set an approval's note; a missing ID is no error.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn set_approval_note(c: &Connection, id: i64, note: &str) -> Result<(), Error> {
    c.execute(
        "UPDATE approvals SET note = ?1 WHERE id = ?2",
        params![note, id],
    )?;
    Ok(())
}

/// Mark overdue pending approvals expired, then delete decided ones older than
/// [`DECIDED_RETENTION`]; returns how many expired.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn expire_approvals(c: &Connection, now: i64) -> Result<usize, Error> {
    let n = c.execute(
        "UPDATE approvals SET status = 'expired', decided_at = ?1, decided_by = 'expiry'
         WHERE status = 'pending' AND expires_at <= ?1",
        [now],
    )?;
    c.execute(
        "DELETE FROM approvals WHERE decided_at IS NOT NULL AND decided_at < ?1",
        [now - DECIDED_RETENTION],
    )?;
    Ok(n)
}

/// Put an approved approval back to pending with a note; nothing changes for other statuses.
///
/// # Errors
/// `Error::Sqlite` on write failure.
pub fn reopen_approval(c: &Connection, id: i64, note: &str) -> Result<(), Error> {
    c.execute(
        "UPDATE approvals SET status = 'pending', decided_at = NULL, decided_by = '', note = ?1
         WHERE id = ?2 AND status = 'approved'",
        params![note, id],
    )?;
    Ok(())
}
