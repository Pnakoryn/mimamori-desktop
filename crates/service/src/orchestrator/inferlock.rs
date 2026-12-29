//! Inferred group locks (Go `inferGroupLocks`): a series with present files and no lock row is
//! locked to the group with the most present files.
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeMap;

use mimamori_core::library::FileStatus;
use mimamori_core::rules::{Engine, LockOrigin};

use crate::store::{self, Store};

/// One group's files of a series.
struct Tally {
    /// The text of the most recently scanned file.
    group: String,
    n: usize,
    last: i64,
}

/// Locks every series that has present files and no `series_group_lock` row to its main group
/// and reloads the engine's locks when one was written. Never fails: the warnings are returned
/// (Go logs them), since a failed inference must not fail the scan.
pub fn infer_group_locks(st: &mut Store, rules: &mut Engine, now: i64) -> Vec<String> {
    let c = st.conn();
    let files = match store::list_local_files(c) {
        Ok(f) => f,
        Err(e) => return vec![format!("infer group locks: list files: {e}")],
    };
    let mut by_series: BTreeMap<i64, BTreeMap<String, Tally>> = BTreeMap::new();
    for f in &files {
        let g = f.group.trim();
        let Some(id) = f.series_id else { continue };
        if f.status != FileStatus::Present || g.is_empty() {
            continue;
        }
        let t = by_series
            .entry(id)
            .or_default()
            .entry(g.to_lowercase())
            .or_insert_with(|| Tally {
                group: String::new(),
                n: 0,
                last: i64::MIN,
            });
        t.n += 1;
        if f.scanned_at >= t.last {
            t.last = f.scanned_at;
            g.clone_into(&mut t.group);
        }
    }
    let mut warnings = Vec::new();
    let mut locked = false;
    for (id, m) in &by_series {
        let best = m.values().fold(None::<&Tally>, |best, t| match best {
            Some(b)
                if (b.n, b.last, std::cmp::Reverse(&b.group))
                    >= (t.n, t.last, std::cmp::Reverse(&t.group)) =>
            {
                Some(b)
            }
            _ => Some(t),
        });
        let Some(best) = best else { continue };
        match store::lock_group_if_unset(c, *id, &best.group, LockOrigin::Inferred, now) {
            Ok(true) => locked = true,
            Ok(false) => {}
            Err(e) => warnings.push(format!(
                "lock release group failed: series {id}, group {:?}: {e}",
                best.group
            )),
        }
    }
    if locked {
        match store::group_locks(c) {
            Ok(locks) => *rules = rules.clone().with_group_locks(locks),
            Err(e) => warnings.push(format!("infer group locks: reload locks: {e}")),
        }
    }
    warnings
}
