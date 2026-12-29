//! The approval service (#109), ported from mimamori v0.1.0 `internal/approval`: deciding the
//! picks on the ask list. Approving hands the pick to the dispatcher and reopens it when
//! nothing was added; rejecting blocks the release for the series or marks its episodes
//! skipped, in one transaction with the decision.

use std::fmt;

use mimamori_core::gates::quote;
use mimamori_core::ledger::EpisodeState;

use crate::diskguard;
use crate::dispatch::{self, Action, Dispatcher};
use crate::engine::TorrentEngine;
use crate::ledger;
use crate::store::{self, Approval, ApprovalStatus, Store};

/// The decider recorded for the owner.
pub const BY_USER: &str = "user";
/// The ledger reason of a rejected pick.
pub const REJECT_REASON: &str = "rejected in the approval queue";

/// What rejecting a pick does to its episodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectMode {
    /// Blocks the release for the series; the episodes stay wanted.
    Block,
    /// Marks the episodes skipped.
    Skip,
}

/// Reads a mode from a request; empty is `Block`.
///
/// # Errors
/// `Error::Mode` for any other text.
pub fn parse_reject_mode(s: &str) -> Result<RejectMode, Error> {
    match s {
        "" | "block" => Ok(RejectMode::Block),
        "skip" => Ok(RejectMode::Skip),
        _ => Err(Error::Mode(format!(
            "reject mode must be {} or {}, not {}",
            quote("block"),
            quote("skip"),
            quote(s)
        ))),
    }
}

/// The result of deciding one pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub approval: Approval,
    /// What the dispatcher did with an approved pick (`None` for a rejected one).
    pub entry: Option<dispatch::Entry>,
}

/// A pick that could not be decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub id: i64,
    pub err: String,
}

/// The result of deciding several picks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub done: Vec<Outcome>,
    pub failed: Vec<Failure>,
}

/// A decision failure.
#[derive(Debug)]
pub enum Error {
    /// The pick was decided already, or expired.
    NotPending,
    /// A bad reject mode (the text as it is).
    Mode(String),
    Store(store::Error),
    /// The dispatcher could not add the pick; it waits again.
    Add {
        title: String,
        err: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotPending => {
                f.write_str("approval: the pick is not pending (decided already, or expired)")
            }
            Error::Mode(t) => f.write_str(t),
            Error::Store(store::Error::NotFound) => f.write_str("store: not found"),
            Error::Store(e) => e.fmt(f),
            Error::Add { title, err } => write!(f, "add {}: {err}", quote(title)),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) => Some(e),
            _ => None,
        }
    }
}

impl From<store::Error> for Error {
    fn from(e: store::Error) -> Self {
        Error::Store(e)
    }
}

/// Decides ask-list picks.
pub struct Service<'a> {
    pub engine: &'a dyn TorrentEngine,
    pub guard: Option<&'a diskguard::Guard>,
    pub opts: dispatch::Options,
}

impl Service<'_> {
    fn now(&self) -> i64 {
        i64::try_from((self.opts.now)().as_secs()).unwrap_or(i64::MAX)
    }

    /// Marks the pending picks past their expiry as expired; returns how many.
    ///
    /// # Errors
    /// `Error::Store` on a write failure.
    pub fn expire(&self, st: &mut Store) -> Result<usize, Error> {
        Ok(store::expire_approvals(st.conn(), self.now())?)
    }

    /// Hands pick `id` to the engine; a pick the engine could not take waits again.
    ///
    /// # Errors
    /// `NotPending` when it was decided or expired, `Store` (`NotFound`) for an unknown id,
    /// `Add` when nothing was added.
    pub fn approve(&self, st: &mut Store, id: i64, by: &str) -> Result<Outcome, Error> {
        let ok = store::decide_approval(st.conn(), id, ApprovalStatus::Approved, by, self.now())?;
        if !ok {
            store::get_approval(st.conn(), id)?;
            return Err(Error::NotPending);
        }
        let mut a = store::get_approval(st.conn(), id)?;
        let mut opts = self.opts.clone();
        opts.queue = false;
        let d = Dispatcher {
            engine: self.engine,
            guard: self.guard,
            opts,
        };
        let entry = match d.approve(st, &a) {
            Ok(e) => e,
            Err(e) => {
                let mut text = e.to_string();
                if let Err(re) = store::reopen_approval(st.conn(), id, &text) {
                    text = format!("{text}\n{re}");
                }
                return Err(Error::Add {
                    title: a.title,
                    err: text,
                });
            }
        };
        let mut note = if entry.action == Action::Skipped {
            "already tracked".to_owned()
        } else {
            entry.action.as_str().to_owned()
        };
        if let Some(e) = &entry.err {
            note.push_str(": ");
            note.push_str(e);
        }
        // A failure to record the note does not undo the decision.
        let _ = store::set_approval_note(st.conn(), id, &note);
        a.note = note;
        Ok(Outcome {
            approval: a,
            entry: Some(entry),
        })
    }

    /// Drops pick `id`: blocks its release for the series, or marks its episodes skipped.
    ///
    /// # Errors
    /// As `approve`; a refused ledger move rolls the decision back.
    pub fn reject(
        &self,
        st: &mut Store,
        id: i64,
        by: &str,
        mode: RejectMode,
    ) -> Result<Outcome, Error> {
        let now = self.now();
        let a = st.transaction_with(|c| {
            if !store::decide_approval(c, id, ApprovalStatus::Rejected, by, now)? {
                store::get_approval(c, id)?;
                return Err(Error::NotPending);
            }
            let a = store::get_approval(c, id)?;
            match mode {
                RejectMode::Block => {
                    store::block_release(c, a.series_id, &a.info_hash, &a.title, now, by)?;
                }
                RejectMode::Skip if !a.episodes.is_empty() => {
                    ledger::set_tx(
                        c,
                        a.series_id,
                        &a.episodes,
                        EpisodeState::Skipped,
                        "approval",
                        REJECT_REASON,
                        now,
                    )?;
                }
                RejectMode::Skip => {}
            }
            Ok::<_, Error>(a)
        })?;
        Ok(Outcome {
            approval: a,
            entry: None,
        })
    }

    /// Approves (`approve`) or rejects one pick; `mode` is ignored when approving.
    ///
    /// # Errors
    /// As `approve` and `reject`.
    pub fn decide(
        &self,
        st: &mut Store,
        id: i64,
        approve: bool,
        by: &str,
        mode: RejectMode,
    ) -> Result<Outcome, Error> {
        if approve {
            self.approve(st, id, by)
        } else {
            self.reject(st, id, by, mode)
        }
    }

    /// Approves the given picks, or every pending one when `ids` is empty.
    ///
    /// # Errors
    /// `Store` when the pending picks cannot be listed.
    pub fn approve_all(&self, st: &mut Store, by: &str, ids: &[i64]) -> Result<Batch, Error> {
        self.each(st, ids, |s, st, id| s.approve(st, id, by))
    }

    /// Rejects the given picks, or every pending one when `ids` is empty.
    ///
    /// # Errors
    /// As `approve_all`.
    pub fn reject_all(
        &self,
        st: &mut Store,
        by: &str,
        mode: RejectMode,
        ids: &[i64],
    ) -> Result<Batch, Error> {
        self.each(st, ids, |s, st, id| s.reject(st, id, by, mode))
    }

    /// Expires what is overdue, then approves or rejects the picks.
    ///
    /// # Errors
    /// As `expire` and `approve_all`.
    pub fn decide_all(
        &self,
        st: &mut Store,
        approve: bool,
        by: &str,
        mode: RejectMode,
        ids: &[i64],
    ) -> Result<Batch, Error> {
        self.expire(st)?;
        if approve {
            self.approve_all(st, by, ids)
        } else {
            self.reject_all(st, by, mode, ids)
        }
    }

    fn each(
        &self,
        st: &mut Store,
        ids: &[i64],
        mut one: impl FnMut(&Self, &mut Store, i64) -> Result<Outcome, Error>,
    ) -> Result<Batch, Error> {
        let ids: Vec<i64> = if ids.is_empty() {
            store::list_approvals(st.conn(), 0, &[ApprovalStatus::Pending])?
                .iter()
                .map(|a| a.id)
                .collect()
        } else {
            ids.to_vec()
        };
        let mut b = Batch::default();
        for id in ids {
            match one(self, st, id) {
                Ok(o) => b.done.push(o),
                Err(Error::NotPending) => {}
                Err(e) => b.failed.push(Failure {
                    id,
                    err: e.to_string(),
                }),
            }
        }
        Ok(b)
    }
}
