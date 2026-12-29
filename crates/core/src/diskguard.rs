//! The disk guard's pure rules (#109), ported from mimamori v0.1.0 `internal/diskguard` and
//! `internal/diskspace`'s `Human`.

/// A watched folder and its free bytes, or the reader's error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dir {
    pub path: String,
    pub free: Result<u64, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub min: u64,
    pub dirs: Vec<Dir>,
    pub low: bool,
    /// Low only because a folder cannot be measured while the guard was low.
    pub held: bool,
}

impl Status {
    /// Some folder was measured.
    #[must_use]
    pub fn measured(&self) -> bool {
        self.dirs.iter().any(|d| d.free.is_ok())
    }

    /// Some folder could not be measured.
    #[must_use]
    pub fn unreadable(&self) -> bool {
        self.dirs.iter().any(|d| d.free.is_err())
    }

    /// Why the guard is low; empty when it is not.
    #[must_use]
    pub fn reason(&self) -> String {
        if self.held {
            if let Some(d) = self.dirs.iter().find(|d| d.free.is_err()) {
                return format!(
                    "{} cannot be measured; staying low until every watched folder is readable",
                    d.path
                );
            }
        } else if let Some((d, free)) = self.dirs.iter().find_map(|d| {
            d.free
                .as_ref()
                .ok()
                .filter(|f| **f < self.min)
                .map(|f| (d, *f))
        }) {
            return format!(
                "{} has {} free, below min_free_space ({})",
                d.path,
                human(free),
                human(self.min)
            );
        }
        String::new()
    }
}

/// Binary units, truncated: `5 GiB`, `1023 KiB`.
#[must_use]
pub fn human(n: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut i = 0;
    while i + 1 < UNITS.len() && n >> (10 * (i + 2)) > 0 {
        i += 1;
    }
    format!("{} {}", n >> (10 * (i + 1)), UNITS[i])
}

/// The folders as given; low when a measured one is below `min` and `min > 0`.
#[must_use]
pub fn measure(min: u64, dirs: Vec<Dir>) -> Status {
    let low = min > 0 && dirs.iter().any(|d| matches!(d.free, Ok(f) if f < min));
    Status {
        min,
        dirs,
        low,
        held: false,
    }
}

/// The guard's state: off gives the zero `Status`; an unreadable folder keeps a stored low.
#[must_use]
pub fn status(min: u64, dirs: Vec<Dir>, stored_low: bool) -> Status {
    if min == 0 {
        return Status::default();
    }
    let mut st = measure(min, dirs);
    if !st.low && stored_low && st.unreadable() {
        st.low = true;
        st.held = true;
    }
    st
}

/// Observe's decision: `Some(new state)` when the state changed since `was_low`.
#[must_use]
pub fn crossing(st: &Status, was_low: bool) -> Option<bool> {
    (st.min != 0 && st.measured() && st.low != was_low).then_some(st.low)
}
