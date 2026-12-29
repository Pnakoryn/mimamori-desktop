//! The watched rule and the tracker (step 10): decides from a player's events when an episode
//! counts as watched. Pure: no IO, no threads, no clock.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};

/// The furthest played position must reach this fraction of the duration.
pub const REACHED: f64 = 0.85;
/// The union of the played ranges must cover this fraction of the duration.
pub const PLAYED: f64 = 0.50;
/// A position jump of at most this many seconds without a seek event counts as played.
pub const SEEK_TOLERANCE: f64 = 5.0;

#[derive(Clone, Debug, PartialEq)]
pub enum EndReason {
    Eof,
    Stopped,
    Quit,
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlayerEvent {
    FileStarted {
        path: PathBuf,
        entry: Option<i64>,
    },
    Duration(f64),
    Position(f64),
    Paused(bool),
    Seek,
    PlaylistPos {
        pos: i64,
        count: i64,
    },
    FileEnded {
        entry: Option<i64>,
        reason: EndReason,
    },
    Exited {
        code: Option<i32>,
    },
}

/// Sorted, disjoint, merged played ranges in seconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ranges(Vec<(f64, f64)>);

impl Ranges {
    #[must_use]
    pub fn new() -> Ranges {
        Ranges::default()
    }

    #[must_use]
    pub fn from_pairs(pairs: &[(f64, f64)]) -> Ranges {
        let mut r = Ranges::new();
        for &(s, e) in pairs {
            r.add(s, e);
        }
        r
    }

    /// Adds a range; empty, reversed and non-finite ranges are ignored. Overlapping and
    /// touching ranges merge.
    pub fn add(&mut self, start: f64, end: f64) {
        if !(start.is_finite() && end.is_finite() && end > start) {
            return;
        }
        let (mut s, mut e) = (start, end);
        let mut out = Vec::with_capacity(self.0.len() + 1);
        let mut placed = false;
        for &(a, b) in &self.0 {
            if b < s {
                out.push((a, b));
            } else if a > e {
                if !placed {
                    out.push((s, e));
                    placed = true;
                }
                out.push((a, b));
            } else {
                s = s.min(a);
                e = e.max(b);
            }
        }
        if !placed {
            out.push((s, e));
        }
        self.0 = out;
    }

    pub fn merge(&mut self, other: &Ranges) {
        for &(s, e) in &other.0 {
            self.add(s, e);
        }
    }

    #[must_use]
    pub fn total(&self) -> f64 {
        self.0.iter().map(|(s, e)| e - s).sum()
    }

    /// End of the furthest range, 0.0 when empty.
    #[must_use]
    pub fn max_end(&self) -> f64 {
        self.0.last().map_or(0.0, |r| r.1)
    }

    #[must_use]
    pub fn pairs(&self) -> &[(f64, f64)] {
        &self.0
    }
}

/// The rule: reached 85 % of a known duration and played at least 50 % of it.
#[must_use]
pub fn is_watched(duration: Option<f64>, played: &Ranges) -> bool {
    match duration {
        Some(d) if d.is_finite() && d > 0.0 => {
            played.max_end() >= REACHED * d && played.total() >= PLAYED * d
        }
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub path: PathBuf,
    pub entry: Option<i64>,
    pub duration: Option<f64>,
    pub played: Ranges,
    pub max_played: f64,
    pub resume_at: Option<f64>,
    pub seeks: u32,
    pub end: Option<EndReason>,
    pub watched: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Watched(Verdict),
    Ended(Verdict),
}

#[derive(Default)]
struct File {
    entry: Option<i64>,
    played: Ranges,
    last: Option<f64>,
    duration: Option<f64>,
    seeks: u32,
    after_seek: bool,
    end: Option<EndReason>,
    watched: bool,
}

impl File {
    fn verdict(&self, path: &Path) -> Verdict {
        let at_eof = self.end == Some(EndReason::Eof);
        let resume_at = if self.watched || at_eof {
            None
        } else {
            self.last.filter(|&p| p > 0.0)
        };
        Verdict {
            path: path.to_path_buf(),
            entry: self.entry,
            duration: self.duration,
            played: self.played.clone(),
            max_played: self.played.max_end(),
            resume_at,
            seeks: self.seeks,
            end: self.end.clone(),
            watched: self.watched,
        }
    }

    /// Marks the file watched the first time the rule holds.
    fn check(&mut self) -> bool {
        if !self.watched && is_watched(self.duration, &self.played) {
            self.watched = true;
            return true;
        }
        false
    }
}

#[derive(Default)]
pub struct Tracker {
    remembered: HashMap<PathBuf, Ranges>,
    files: HashMap<PathBuf, File>,
    current: Option<PathBuf>,
    paused: bool,
    exited: bool,
}

impl Tracker {
    #[must_use]
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// Ranges from earlier sessions for a file path; they count toward both thresholds.
    pub fn remember(&mut self, path: PathBuf, played: Ranges) {
        match self.remembered.entry(path) {
            Entry::Occupied(mut o) => o.get_mut().merge(&played),
            Entry::Vacant(v) => {
                v.insert(played);
            }
        }
    }

    fn verdict_of(&self, path: &PathBuf) -> Verdict {
        self.files[path].verdict(path)
    }

    /// Ends the open file with `reason`, if any.
    fn end_current(&mut self, reason: Option<EndReason>) -> Option<Update> {
        let path = self.current.take()?;
        if let Some(f) = self.files.get_mut(&path) {
            f.end = reason;
        }
        Some(Update::Ended(self.verdict_of(&path)))
    }

    fn current_mut(&mut self) -> Option<(&PathBuf, &mut File)> {
        let path = self.current.as_ref()?;
        self.files.get_mut(path).map(|f| (path, f))
    }

    fn watched_update(&self) -> Update {
        let path = self.current.as_ref().expect("a current file");
        Update::Watched(self.verdict_of(path))
    }

    #[must_use]
    pub fn feed(&mut self, e: &PlayerEvent) -> Vec<Update> {
        if self.exited {
            return Vec::new();
        }
        let mut out = Vec::new();
        match e {
            PlayerEvent::FileStarted { path, entry } => {
                out.extend(self.end_current(None));
                let remembered = self.remembered.get(path).cloned();
                let f = self.files.entry(path.clone()).or_default();
                if let Some(r) = remembered {
                    f.played.merge(&r);
                }
                f.entry = *entry;
                f.last = None;
                f.after_seek = false;
                f.end = None;
                self.current = Some(path.clone());
            }
            PlayerEvent::Duration(d) => {
                let Some((_, f)) = self.current_mut() else {
                    return out;
                };
                f.duration = Some(*d).filter(|d| d.is_finite() && *d > 0.0);
                if f.check() {
                    out.push(self.watched_update());
                }
            }
            PlayerEvent::Seek => {
                if let Some((_, f)) = self.current_mut() {
                    f.seeks += 1;
                    f.after_seek = true;
                }
            }
            PlayerEvent::Paused(b) => self.paused = *b,
            PlayerEvent::Position(p) => {
                let paused = self.paused;
                let Some((_, f)) = self.current_mut() else {
                    return out;
                };
                if !p.is_finite() {
                    return out;
                }
                if let Some(last) = f.last
                    && !(f.after_seek || paused)
                    && (p - last) > 0.0
                    && (p - last) <= SEEK_TOLERANCE
                {
                    f.played.add(last, *p);
                }
                f.after_seek = false;
                f.last = Some(*p);
                if f.check() {
                    out.push(self.watched_update());
                }
            }
            PlayerEvent::FileEnded { reason, .. } => {
                let Some((_, f)) = self.current_mut() else {
                    return out;
                };
                let mut newly = false;
                if *reason == EndReason::Eof
                    && !f.after_seek
                    && let (Some(d), Some(last)) = (f.duration, f.last)
                    && (0.0..=SEEK_TOLERANCE).contains(&(d - last))
                {
                    f.played.add(last, d);
                    newly = f.check();
                }
                if newly {
                    out.push(self.watched_update());
                }
                out.extend(self.end_current(Some(reason.clone())));
            }
            PlayerEvent::Exited { .. } => {
                out.extend(self.end_current(None));
                self.exited = true;
            }
            PlayerEvent::PlaylistPos { .. } => {}
        }
        out
    }
}
