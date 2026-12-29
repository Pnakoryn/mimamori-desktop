//! The followed rule (Go `followedFunc`, mimamori v0.1.0 `internal/orchestrator/followed.go`):
//! the `SubsPlease` schedule lock and the group-wait notice share it.

use mimamori_core::gates;
use rusqlite::Connection;

use crate::store::{self, SeriesRow};
use crate::wanted;

/// Whether a series counts as followed: it is monitored and, only when the list-status gate
/// is on, its list status is one the gate lets download (exact match). The gates are `gates`
/// with the stored global overrides.
///
/// # Errors
/// As [`wanted::global_gates`]: a stored gate override that does not decode or fit.
pub fn followed(
    c: &Connection,
    gates: &gates::Config,
) -> Result<impl Fn(&SeriesRow) -> bool + use<>, store::Error> {
    let g = wanted::global_gates(c, gates)?.list_status;
    Ok(move |s: &SeriesRow| s.monitored && (!g.enabled || g.statuses.contains(&s.list_status)))
}
