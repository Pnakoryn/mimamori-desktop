//! The notifications a run produces, before delivery (Go `runner.notify`, mimamori v0.1.0
//! `internal/orchestrator/notify.go`, without dry run and token expiry). Delivery, the kind
//! switches, repeat suppression and the problem/recovered state of a step are step 10's:
//! [`events`] returns every event in Go's emit order.

use std::collections::BTreeMap;

use mimamori_core::gates;
use mimamori_core::layout::display_title;
use rusqlite::Connection;
use sha2::{Digest as _, Sha256};

use super::followed::followed;
use super::{RunResult, STATUS_DEGRADED, STATUS_FAILED, STATUS_OK};
use crate::diskguard;
use crate::dispatch::{Action, Report};
use crate::library;
use crate::planner::Plan;
use crate::store::{self, Approval};

const DAY: i64 = 86_400;
/// How often a lasting condition is announced again.
const ATTENTION_REPEAT: i64 = 7 * DAY;
/// A missing mount is worth hearing about again after a day.
const LIBRARY_PROBLEM_REPEAT: i64 = DAY;
/// The most file names (and queued picks) one message lists.
const LISTED: usize = 8;
/// How late a locked group must be; the notice is sent once per episode.
const GROUP_WAIT_AFTER: i64 = DAY;
const GROUP_WAIT_REPEAT: i64 = 30 * DAY;

/// The kind of a notification event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    Added,
    Completed,
    Stalled,
    Failed,
    Attention,
    Unidentified,
    Approval,
    DiskSpace,
    GroupWait,
    Problem,
    /// The `AniList` login expires soon or has expired (step 10).
    TokenExpiry,
}

impl EventKind {
    /// Go's name of the kind.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Completed => "completed",
            Self::Stalled => "stalled",
            Self::Failed => "failed",
            Self::Attention => "attention",
            Self::Unidentified => "unidentified",
            Self::Approval => "approval",
            Self::DiskSpace => "disk_space",
            Self::GroupWait => "group_wait",
            Self::Problem => "problem",
            Self::TokenExpiry => "token_expiry",
        }
    }
}

/// One notification event of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    pub title: String,
    pub message: String,
    pub key: String,
    /// Seconds before the same key may notify again.
    pub repeat: i64,
}

impl Event {
    fn new(kind: EventKind, title: String, message: String) -> Event {
        Event {
            kind,
            title,
            message,
            key: String::new(),
            repeat: 0,
        }
    }

    fn keyed(mut self, key: String, repeat: i64) -> Event {
        self.key = key;
        self.repeat = repeat;
        self
    }
}

/// Every notification of a run, in Go's emit order, and the warnings Go logs (Go
/// `runner.notify`). `problems` and `unknown` are the library problems and the paths of the
/// unidentified files the run's scan left; `crossing` is the disk-space crossing the dispatch
/// step observed. Nothing is filtered: every kind is made, every repeat kept, and each ok,
/// degraded or failed step is a `Problem` event (key `step.<name>`, message its error, empty
/// when ok) for delivery to turn into "Problem" or "Recovered".
#[must_use]
pub fn events(
    c: &Connection,
    res: &RunResult,
    problems: &[library::Problem],
    unknown: &[String],
    crossing: Option<&diskguard::Crossing>,
    gates: &gates::Config,
    now: i64,
) -> (Vec<Event>, Vec<String>) {
    let mut evs = Vec::new();
    let mut warnings = Vec::new();
    if let Some(x) = crossing {
        evs.push(Event::new(
            EventKind::DiskSpace,
            x.title.clone(),
            x.message.clone(),
        ));
    }
    for s in &res.stats.steps {
        let message = match s.status.as_str() {
            STATUS_OK => String::new(),
            STATUS_DEGRADED | STATUS_FAILED => s.error.clone(),
            _ => continue,
        };
        evs.push(
            Event::new(EventKind::Problem, format!("the {} step", s.name), message)
                .keyed(format!("step.{}", s.name), 0),
        );
    }
    if let Some(rep) = &res.dispatch {
        for e in &rep.entries {
            let t = &e.series_title;
            match e.action {
                Action::Added => evs.push(Event::new(
                    EventKind::Added,
                    format!("Download added: {t}"),
                    e.title.clone(),
                )),
                Action::Failed => evs.push(Event::new(
                    EventKind::Failed,
                    format!("Could not add: {t}"),
                    format!("{}\n{}", e.title, e.err.as_deref().unwrap_or_default()),
                )),
                _ => {}
            }
        }
        if res.queue {
            approvals(c, rep, &mut evs, &mut warnings);
        }
    }
    if let Some(t) = &res.track {
        let kinds = [
            (EventKind::Completed, "Download completed", "", &t.completed),
            (
                EventKind::Stalled,
                "Download stalled and removed",
                "No progress for too long; another release will be picked.",
                &t.stalled,
            ),
            (
                EventKind::Failed,
                "Download failed",
                "The download client reports an error.",
                &t.failed,
            ),
        ];
        for (kind, title, note, hashes) in kinds {
            downloads(c, kind, title, note, hashes, &mut evs, &mut warnings);
        }
    }
    if let Some(plan) = &res.plan {
        plan_events(plan, &mut evs);
    }
    for p in problems {
        evs.push(
            Event::new(
                EventKind::Attention,
                "Library problem".to_owned(),
                p.message.clone(),
            )
            .keyed(
                format!("library:{}:{}", p.kind.as_str(), p.series_id),
                LIBRARY_PROBLEM_REPEAT,
            ),
        );
    }
    if !unknown.is_empty() {
        evs.push(unidentified(unknown));
    }
    group_wait(c, gates, now, &mut evs, &mut warnings);
    (evs, warnings)
}

/// The plan's series that need attention, then the ones it gave up on.
fn plan_events(plan: &Plan, evs: &mut Vec<Event>) {
    for a in &plan.attention {
        let joined = a.reasons.join("\n");
        let msg = if joined.is_empty() {
            "Episode files could not be placed; map the folder to this series.".to_owned()
        } else {
            joined
        };
        evs.push(
            Event::new(
                EventKind::Attention,
                format!("Needs attention: {}", a.series_title),
                msg,
            )
            .keyed(a.series_id.to_string(), ATTENTION_REPEAT),
        );
    }
    for g in &plan.gave_up {
        let ranges = g.ranges();
        evs.push(
            Event::new(
                EventKind::Attention,
                format!("Gave up: {}", g.series_title),
                format!(
                    "No release of episodes {ranges} downloaded after 3 tries. Search for one \
                     yourself, or use Download again."
                ),
            )
            .keyed(format!("gaveup:{}:{ranges}", g.series_id), ATTENTION_REPEAT),
        );
    }
}

/// The picks this run queued for approval as one event (Go `notifyApprovals`, without links
/// and buttons). A queue read that fails drops the event.
fn approvals(c: &Connection, rep: &Report, evs: &mut Vec<Event>, warnings: &mut Vec<String>) {
    let mut queued: Vec<Approval> = Vec::new();
    for e in rep.entries.iter().filter(|e| e.action == Action::Queued) {
        match store::get_approval(c, e.approval_id.unwrap_or(0)) {
            Ok(a) => queued.push(a),
            Err(err) => {
                warnings.push(format!("notify: cannot read the approval queue: {err}"));
                return;
            }
        }
    }
    let Some(first) = queued.first() else {
        return;
    };
    // Go ignores a failed read here: the lines fall back to "series <id>".
    let titles: BTreeMap<i64, String> = store::list_series_rows(c)
        .unwrap_or_default()
        .iter()
        .map(|s| {
            let t = display_title(s.id, &s.title_romaji, &s.title_english, &s.title_native);
            (s.id, t)
        })
        .collect();
    let mut lines: Vec<String> = queued
        .iter()
        .take(LISTED)
        .map(|a| {
            let name = titles
                .get(&a.series_id)
                .filter(|t| !t.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("series {}", a.series_id));
            format!("{name}{}: {}", episode_text(&a.episodes), a.title)
        })
        .collect();
    if queued.len() > lines.len() {
        lines.push(format!("… and {} more", queued.len() - lines.len()));
    }
    let title = if queued.len() > 1 {
        format!("{} downloads wait for your approval", queued.len())
    } else {
        format!("Approval needed: {}", first.title)
    };
    evs.push(Event::new(EventKind::Approval, title, lines.join("\n")));
}

/// The episodes of a queued pick: `" ep 3"`, `" eps 1-12"`, `""` without any.
fn episode_text(eps: &[u32]) -> String {
    match (eps.iter().min(), eps.iter().max()) {
        (Some(lo), Some(hi)) if lo == hi => format!(" ep {lo}"),
        (Some(lo), Some(hi)) => format!(" eps {lo}-{hi}"),
        _ => String::new(),
    }
}

/// The downloads with the given info hashes (Go `notifyDownloads`).
fn downloads(
    c: &Connection,
    kind: EventKind,
    title: &str,
    note: &str,
    hashes: &[String],
    evs: &mut Vec<Event>,
    warnings: &mut Vec<String>,
) {
    if hashes.is_empty() {
        return;
    }
    let rows = match store::list_downloads(c) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("notify: cannot list downloads: {e}"));
            return;
        }
    };
    for h in hashes {
        let row = rows
            .iter()
            .rev()
            .find(|r| r.info_hash.eq_ignore_ascii_case(h));
        let mut name = h.clone();
        let mut msg = note.to_owned();
        if let Some(row) = row {
            if let Some(s) = row
                .series_id
                .and_then(|id| store::get_series_row(c, id).ok())
            {
                name = display_title(s.id, &s.title_romaji, &s.title_english, &s.title_native);
            }
            if let (Some(from), Some(to)) = (row.ep_from, row.ep_to) {
                let eps = if from == to {
                    format!("Episode {from}")
                } else {
                    format!("Episodes {from}-{to}")
                };
                format!("{eps}. {note}").trim().clone_into(&mut msg);
            }
        }
        evs.push(Event::new(kind, format!("{title}: {name}"), msg));
    }
}

/// The files the scan could not place, once per set of files (Go `notifyUnidentified`; the
/// key is a SHA-256 prefix where Go's is SHA-1).
fn unidentified(unknown: &[String]) -> Event {
    let mut paths = unknown.to_vec();
    paths.sort();
    let sum = Sha256::digest(paths.join("\n").as_bytes());
    let key = sum[..8].iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    });
    let shown = paths.len().min(LISTED);
    let mut msg = paths[..shown].join("\n");
    if paths.len() > shown {
        use std::fmt::Write as _;
        let _ = write!(msg, "\n… and {} more", paths.len() - shown);
    }
    Event::new(
        EventKind::Unidentified,
        format!("{} unidentified files in the library", paths.len()),
        msg,
    )
    .keyed(key, ATTENTION_REPEAT)
}

/// A locked group more than a day late with the episode that aired last while other groups
/// released it (Go `notifyGroupWait`).
fn group_wait(
    c: &Connection,
    gates: &gates::Config,
    now: i64,
    evs: &mut Vec<Event>,
    warnings: &mut Vec<String>,
) {
    let locks = match store::group_locks(c) {
        Ok(l) => l,
        Err(e) => return warnings.push(format!("notify: cannot read the group locks: {e}")),
    };
    let series = match store::list_series_rows(c) {
        Ok(s) => s,
        Err(e) => return warnings.push(format!("notify: cannot list the series: {e}")),
    };
    let aired = match store::last_aired(c) {
        Ok(a) => a,
        Err(e) => return warnings.push(format!("notify: cannot list the series: {e}")),
    };
    let is_followed = match followed(c, gates) {
        Ok(f) => f,
        Err(e) => return warnings.push(format!("notify: cannot read the gates: {e}")),
    };
    for s in &series {
        let Some(l) = locks.get(&s.id) else {
            continue;
        };
        let Some(&(ep, at)) = aired.get(&s.id) else {
            continue;
        };
        if !is_followed(s)
            || l.origin == mimamori_core::rules::LockOrigin::Unlocked
            || l.group.is_empty()
            || now - at <= GROUP_WAIT_AFTER
        {
            continue;
        }
        let groups = match store::episode_groups(c, s.id, ep) {
            Ok(g) => g,
            Err(e) => {
                warnings.push(format!("notify: cannot read the episode's groups: {e}"));
                continue;
            }
        };
        let locked = l.group.to_lowercase();
        if groups.iter().any(|g| g.to_lowercase() == locked) {
            continue;
        }
        let mut others: Vec<&String> = Vec::new();
        for g in &groups {
            if !g.is_empty() && !others.iter().any(|o| o.to_lowercase() == g.to_lowercase()) {
                others.push(g);
            }
        }
        if others.is_empty() {
            continue;
        }
        others.sort();
        let title = if s.title_romaji.is_empty() {
            &s.title_english
        } else {
            &s.title_romaji
        };
        let others: Vec<&str> = others.iter().map(|s| s.as_str()).collect();
        evs.push(
            Event::new(
                EventKind::GroupWait,
                format!("Waiting for {}: {title} ep {ep}", l.group),
                format!(
                    "Other groups have it: {}. Remove or change the lock on the series page.",
                    others.join(", ")
                ),
            )
            .keyed(format!("{}:{ep}", s.id), GROUP_WAIT_REPEAT),
        );
    }
}
