//! Delivery of the notification events: switch, repeats, problem/recovered.
//!
//! A port of Go's `notify.Manager` (`Emit`, `Problem`). All state is in the store
//! (`kv_cache` rows `notify:<kind>:<key>` and `problem.<key>`), so each thread holds its own
//! `Deliver`.

use std::collections::BTreeSet;

use mimamori_core::rules::utc_date;

use super::notify::{Event, EventKind};
use crate::app_settings::AppSettings;
use crate::login::{self, TokenRecord};
use crate::store::{self, Store};

/// Go's `problemTTL`: how long a problem state is kept.
pub const PROBLEM_TTL: i64 = 400 * 86_400;
/// Go's `tokenExpiryRepeat`.
pub const TOKEN_EXPIRY_REPEAT: i64 = 86_400;
/// The kinds the desktop notifies.
pub const NOTIFIED: [EventKind; 7] = [
    EventKind::Approval,
    EventKind::Completed,
    EventKind::DiskSpace,
    EventKind::Stalled,
    EventKind::Failed,
    EventKind::Problem,
    EventKind::TokenExpiry,
];

/// Decides which events are shown as notifications.
#[derive(Clone, Debug)]
pub struct Deliver {
    kinds: BTreeSet<EventKind>,
}

impl Default for Deliver {
    fn default() -> Self {
        Self::new()
    }
}

impl Deliver {
    /// Delivers the kinds of [`NOTIFIED`].
    #[must_use]
    pub fn new() -> Deliver {
        Deliver::with_kinds(NOTIFIED.into_iter().collect())
    }

    #[must_use]
    pub fn with_kinds(kinds: BTreeSet<EventKind>) -> Deliver {
        Deliver { kinds }
    }

    fn enabled(&self, st: &Store, kind: EventKind) -> bool {
        self.kinds.contains(&kind) && AppSettings::read(st.conn()).notify
    }

    /// Go's `Emit`: the event when it is to be shown now.
    fn emit(&self, st: &Store, e: Event, now: i64) -> Option<Event> {
        if !self.enabled(st, e.kind) {
            return None;
        }
        if !e.key.is_empty() && e.repeat > 0 {
            let ck = format!("notify:{}:{}", e.kind.as_str(), e.key);
            if store::cache_get(st.conn(), &ck, now)
                .ok()
                .flatten()
                .is_some()
            {
                return None;
            }
            // Go only logs a write error.
            let _ = store::cache_set(st.conn(), &ck, b"1", Some(now + e.repeat));
        }
        Some(e)
    }

    /// What is shown of `e`: a step's problem goes through [`Deliver::problem`].
    #[must_use]
    pub fn filter(&self, st: &Store, e: Event, now: i64) -> Option<Event> {
        if e.kind == EventKind::Problem && e.key.starts_with("step.") {
            let err = (!e.message.is_empty()).then_some(e.message.as_str());
            return self.problem(st, &e.key, &e.title, err, now);
        }
        self.emit(st, e, now)
    }

    #[must_use]
    pub fn filter_all(&self, st: &Store, evs: Vec<Event>, now: i64) -> Vec<Event> {
        evs.into_iter()
            .filter_map(|e| self.filter(st, e, now))
            .collect()
    }

    /// Go's `Manager.Problem`: one event when `err` first appears, one when it is gone.
    #[must_use]
    pub fn problem(
        &self,
        st: &Store,
        key: &str,
        what: &str,
        err: Option<&str>,
        now: i64,
    ) -> Option<Event> {
        let c = st.conn();
        let ck = format!("problem.{key}");
        let stored = store::cache_get(c, &ck, now)
            .ok()?
            .is_some_and(|v| !v.is_empty());
        let remember = |v: &[u8]| {
            let _ = store::cache_set(c, &ck, v, Some(now + PROBLEM_TTL));
        };
        let event = |title: String, message: String| Event {
            kind: EventKind::Problem,
            title,
            message,
            key: String::new(),
            repeat: 0,
        };
        match err {
            Some(err) if !stored => {
                if !self.enabled(st, EventKind::Problem) {
                    return None;
                }
                let sent = self.emit(st, event(format!("Problem: {what}"), err.to_owned()), now);
                remember(b"1");
                sent
            }
            None if stored => {
                let sent = self.emit(
                    st,
                    event(format!("Recovered: {what}"), "It works again.".to_owned()),
                    now,
                );
                remember(b"");
                sent
            }
            _ => None,
        }
    }

    /// The reminder that the `AniList` login expires within 14 days, once a day.
    #[must_use]
    pub fn login_expiry(&self, st: &Store, rec: &TokenRecord, now: i64) -> Option<Event> {
        let exp = rec.expires_at?;
        let left = exp - now;
        if left > login::EXPIRY_WARNING {
            return None;
        }
        let message = if left <= 0 {
            format!(
                "The AniList login expired on {}. Log in again under Settings, AniList.",
                utc_date(exp)
            )
        } else {
            format!(
                "The AniList login expires on {} (in {} days). Log in again under Settings, AniList.",
                utc_date(exp),
                left / 86_400
            )
        };
        self.emit(
            st,
            Event {
                kind: EventKind::TokenExpiry,
                title: "AniList login expires soon".to_owned(),
                message,
                key: "anilist".to_owned(),
                repeat: TOKEN_EXPIRY_REPEAT,
            },
            now,
        )
    }
}
