//! The ledger, gate and deletion-detection parts of the harness (Go `harness.go` `runStep`,
//! `storeVariant`, `checkHeld`): `set_ledger`, variants and series gates, unmounting the
//! library, confirming a removal, and the `held` and `episodes_held` checks.

use std::collections::BTreeMap;
use std::path::Path;

use mimamori_core::gates::{self, Patch};
use mimamori_core::ledger::{ACTOR_USER, EpisodeState};
use mimamori_core::library::format_ranges;
use mimamori_service::ledger;
use mimamori_service::library;
use mimamori_service::orchestrator::RunResult;
use mimamori_service::store::{self, ExternalId, Store};
use mimamori_service::wanted::SETTING_GATES;
use serde_json::Value;

use super::checks::{episodes, ranges};
use super::scenario::{Held, LedgerSet, Variant};

/// Go `storeVariant`: the stored global overrides and the per-series ones, each series made to
/// exist the way a list sync makes it (a monitored row with its `AniList` ID).
pub fn store_variant(st: &Store, v: &Variant, now: i64) -> Result<(), String> {
    let c = st.conn();
    if let Some(g) = &v.stored_gates {
        store::set_setting(c, SETTING_GATES, g, now).map_err(|e| format!("stored gates: {e}"))?;
    }
    for (id, p) in v.series_gates.iter().flatten() {
        store::upsert_series(c, *id, now).map_err(|e| format!("series {id}: {e}"))?;
        store::put_external_id(
            c,
            &ExternalId {
                namespace: "anilist".to_owned(),
                id: id.to_string(),
                series_id: *id,
                source: "list:anilist".to_owned(),
                entry: true,
                updated_at: now,
            },
            now,
        )
        .map_err(|e| format!("series {id} ID: {e}"))?;
        store::set_series_gates(c, *id, &p.to_string(), now)
            .map_err(|e| format!("series {id} gates: {e}"))?;
    }
    Ok(())
}

/// `set_series_gates`: a patch per series; an empty one clears.
pub fn set_series_gates(st: &Store, m: &BTreeMap<i64, Value>, now: i64) -> Result<(), String> {
    for (id, p) in m {
        let empty = p.as_object().is_some_and(Patch::is_empty) || p.is_null();
        let r = if empty {
            store::clear_series_gates(st.conn(), *id)
        } else {
            store::set_series_gates(st.conn(), *id, &p.to_string(), now)
        };
        r.map_err(|e| format!("set_series_gates {id}: {e}"))?;
    }
    Ok(())
}

/// `set_ledger`: the user moves episodes, like the series page.
pub fn set_ledger(st: &mut Store, sets: &[LedgerSet], now: i64) -> Result<(), String> {
    for ls in sets {
        let state = EpisodeState::parse(&ls.state)
            .ok_or_else(|| format!("set_ledger: unknown state {:?}", ls.state))?;
        let eps = episodes(&ls.episodes)?;
        ledger::set(st, ls.series, &eps, state, ACTOR_USER, &ls.reason, now)
            .map_err(|e| format!("set_ledger {ls:?}: {e}"))?;
    }
    Ok(())
}

/// Moves every entry of `from` into `to`.
pub fn move_entries(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let e = e.map_err(|e| format!("{}: {e}", from.display()))?;
        std::fs::rename(e.path(), to.join(e.file_name()))
            .map_err(|er| format!("{}: {er}", e.path().display()))?;
    }
    Ok(())
}

/// `confirm_removal`.
pub fn confirm_removal(st: &Store, ids: &[i64]) -> Result<(), String> {
    for id in ids {
        library::confirm_removal(st.conn(), *id)
            .map_err(|e| format!("confirm_removal {id}: {e}"))?;
    }
    Ok(())
}

/// The base gates with the variant's merge patch laid over the config's.
pub fn variant_patch(config: Option<&Value>, v: Option<&Variant>) -> Result<Option<Patch>, String> {
    let obj = |x: Option<&Value>| -> Result<Option<Patch>, String> {
        x.map(|v| {
            v.as_object()
                .cloned()
                .ok_or_else(|| format!("gates {v}: not an object"))
        })
        .transpose()
    };
    let base = obj(config)?;
    let over = obj(v.and_then(|v| v.gates.as_ref()))?;
    Ok(gates::merge(base.as_ref(), over.as_ref()))
}

/// Go `checkHeld`: the complete set of held groups.
pub fn check_held(res: &RunResult, want: &[Held], fails: &mut Vec<String>) -> Result<(), String> {
    let mut got: Vec<(i64, String, String, String)> = res
        .plan
        .iter()
        .flat_map(|p| &p.held)
        .map(|h| {
            let mut r = h.reason.clone();
            if !h.release.is_empty() {
                r.push_str(": ");
                r.push_str(&h.release);
            }
            (
                h.series_id,
                format_ranges(&h.episodes),
                h.gate.as_str().to_owned(),
                r,
            )
        })
        .collect();
    if got.len() != want.len() {
        fails.push(format!(
            "{} held groups, want {}:\n{got:?}",
            got.len(),
            want.len()
        ));
        return Ok(());
    }
    for h in want {
        let eps = ranges(&h.episodes)?;
        let i = got.iter().position(|g| {
            g.0 == h.series && g.1 == eps && g.2 == h.gate && g.3.contains(h.reason.as_str())
        });
        match i {
            Some(i) => {
                got.remove(i);
            }
            None => fails.push(format!(
                "no held group {{series {}, episodes {}, gate {}, reason {:?}}} among:\n{got:?}",
                h.series, h.episodes, h.gate, h.reason
            )),
        }
    }
    Ok(())
}
