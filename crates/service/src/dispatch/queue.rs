//! The ask list (#109), ported from mimamori v0.1.0 `internal/dispatch/queue.go`: `enqueue`
//! (Dispatch in mode "ask") and `overlaps`.

use std::sync::PoisonError;

use crate::ledger;
use crate::planner::Pick;
use crate::store::{self, Approval, ApprovalStatus, DownloadState, NewApproval, Store};

use super::{
    Action, AddTarget, DEFAULT_APPROVAL_EXPIRY, Dispatcher, Entry, Error, LOCK, entry_of,
    episode_range, fail, index_torrents,
};

impl Dispatcher<'_> {
    /// Carries out an ask-list entry the owner approved (Go `Approve`): it is added whatever
    /// the mode, a tracked hash is not added again, a torrent the engine holds is adopted.
    ///
    /// # Errors
    /// `Error::Add` with Go's text when space is low, the hash is missing, the engine cannot
    /// be listed or the add fails; `Error::Store` when the downloads cannot be read. On an
    /// error nothing was recorded.
    pub fn approve(&self, st: &mut Store, a: &Approval) -> Result<Entry, Error> {
        let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.check_space(st)?;
        let hash = a.info_hash.to_lowercase();
        let mut e = Entry {
            series_id: a.series_id,
            series_title: String::new(),
            title: a.title.clone(),
            info_hash: hash.clone(),
            action: Action::Skipped,
            save_path: String::new(),
            err: None,
            approval_id: Some(a.id),
        };
        let t = AddTarget {
            series_id: a.series_id,
            title: a.title.clone(),
            link: a.link.clone(),
            source: a.source.clone(),
            from: a.ep_from,
            to: a.ep_to,
            episodes: a.episodes.clone(),
            reasons: a.reasons.clone(),
        };
        self.add_now(st, 0, &mut e, &t, &hash)?;
        Ok(e)
    }

    /// Adds a release the owner chose by hand (Go `Grab`), the way an approved pick is added.
    ///
    /// # Errors
    /// As `approve`.
    pub fn grab(&self, st: &mut Store, run_id: i64, p: &Pick) -> Result<Entry, Error> {
        let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut e = entry_of(p);
        let hash = e.info_hash.clone();
        if hash.is_empty() {
            return Err(Error::Add("release has no info hash".to_owned()));
        }
        self.check_space(st)?;
        self.add_now(st, run_id, &mut e, &AddTarget::of(p), &hash)?;
        Ok(e)
    }

    /// The paused error while free space is low.
    fn check_space(&self, st: &Store) -> Result<(), Error> {
        if let Some(g) = self.guard {
            let status = g.status(st.conn());
            if status.low {
                return Err(Error::Add(format!(
                    "paused until space recovers: {}",
                    status.reason()
                )));
            }
        }
        Ok(())
    }

    /// Adds one release whatever the mode (Go `addNow`; the lock is held). A completed
    /// download is added again, one in progress is left alone, a failed one is retried unless
    /// the engine still lists it as failed.
    fn add_now(
        &self,
        st: &mut Store,
        run_id: i64,
        e: &mut Entry,
        t: &AddTarget,
        hash: &str,
    ) -> Result<(), Error> {
        if hash.is_empty() {
            return Err(Error::Add("release has no info hash".to_owned()));
        }
        let prev = store::list_downloads(st.conn())?
            .into_iter()
            .rfind(|d| d.info_hash.eq_ignore_ascii_case(hash));
        if prev
            .as_ref()
            .is_some_and(|d| !matches!(d.state, DownloadState::Completed | DownloadState::Failed))
        {
            e.action = Action::Skipped;
            return Ok(());
        }
        let list = self
            .engine
            .list()
            .map_err(|err| Error::Add(format!("list client: {err}")))?;
        let mut live = index_torrents(list);
        if let (Some(lt), Some(p)) = (live.get(hash), &prev)
            && p.state == DownloadState::Failed
            && lt.state == crate::engine::State::Failed
            && !lt.refused()
        {
            e.action = Action::Skipped;
            return Ok(());
        }
        self.add(st, run_id, t, hash, &mut live, prev.as_ref(), e);
        if e.action == Action::Failed {
            return Err(Error::Add(e.err.clone().unwrap_or_default()));
        }
        ledger::reconcile(st, self.opts.now_secs())
            .map_err(|err| Error::Add(format!("episode ledger: {err}")))?;
        Ok(())
    }

    /// Puts a pick in the ask list (Go `enqueue`). A pick whose hash is pending already, or
    /// whose episodes another pending entry of the series covers, is skipped with that entry's
    /// ID: the planner proposes the same episodes every run until they are decided.
    pub(super) fn enqueue(&self, st: &mut Store, run_id: i64, p: &Pick, e: &mut Entry) {
        let now = self.opts.now_secs();
        let exp = if self.opts.approval_expiry > 0 {
            self.opts.approval_expiry
        } else {
            DEFAULT_APPROVAL_EXPIRY
        };
        let (ep_from, ep_to) = episode_range(p);
        let a = NewApproval {
            series_id: p.series_id,
            info_hash: p.release.info_hash.to_lowercase(),
            episodes: p.episodes.clone(),
            ep_from,
            ep_to,
            reasons: p.reasons.clone(),
            run_id: (run_id != 0).then_some(run_id),
            created_at: now,
            expires_at: now.saturating_add(exp),
        };
        let res = st.transaction(|c| {
            for q in store::list_approvals(c, 0, &[ApprovalStatus::Pending])? {
                if q.expires_at > now
                    && (q.info_hash == a.info_hash
                        || (q.series_id == a.series_id && overlaps(&q.episodes, &a.episodes)))
                {
                    return Ok((Action::Skipped, q.id));
                }
            }
            Ok((Action::Queued, store::insert_approval(c, &a)?))
        });
        match res {
            Ok((action, id)) => {
                e.action = action;
                e.approval_id = Some(id);
            }
            Err(err) => fail(
                st,
                run_id,
                e,
                &p.reasons,
                format!("queue for approval: {err}"),
            ),
        }
    }
}

/// Whether `a` and `b` share an episode.
#[must_use]
pub fn overlaps(a: &[u32], b: &[u32]) -> bool {
    a.iter().any(|x| b.contains(x))
}
