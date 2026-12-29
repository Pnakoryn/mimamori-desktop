//! Airing seasons, ported from mimamori v0.1.0 (`internal/season/season.go`, the pure part).

use std::fmt::{self, Display};

use serde::Deserialize;

use crate::metadata::quote;

const NAMES: [&str; 4] = ["WINTER", "SPRING", "SUMMER", "FALL"];

/// The name is any string, as in Go.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Season {
    pub name: String,
    pub year: i64,
}

impl Season {
    #[must_use]
    pub fn next(&self) -> Season {
        match NAMES.iter().position(|n| *n == self.name) {
            Some(3) => Season {
                name: NAMES[0].into(),
                year: self.year + 1,
            },
            Some(i) => Season {
                name: NAMES[i + 1].into(),
                year: self.year,
            },
            None => Season {
                name: NAMES[0].into(),
                year: self.year,
            },
        }
    }

    #[must_use]
    pub fn prev(&self) -> Season {
        match NAMES.iter().position(|n| *n == self.name) {
            Some(0) | None => Season {
                name: NAMES[3].into(),
                year: self.year - 1,
            },
            Some(i) => Season {
                name: NAMES[i - 1].into(),
                year: self.year,
            },
        }
    }

    /// Whether the name is one of the four seasons.
    ///
    /// # Errors
    /// Go's text for an unknown name.
    pub fn check(&self) -> Result<(), String> {
        if NAMES.contains(&self.name.as_str()) {
            Ok(())
        } else {
            Err(format!("season: unknown season {}", quote(&self.name)))
        }
    }

    #[must_use]
    pub fn slug(&self) -> String {
        format!("{}-{}", self.year, self.name.to_lowercase())
    }
}

impl Display for Season {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut cs = self.name.chars();
        match cs.next() {
            None => write!(f, "{}", self.year),
            Some(c) => write!(f, "{c}{} {}", cs.as_str().to_lowercase(), self.year),
        }
    }
}

/// The season of an instant (UTC).
#[must_use]
pub fn of(unix: i64) -> Season {
    // Civil date from days since 1970-01-01 (Hinnant's algorithm).
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let idx = usize::try_from((month - 1) / 3).unwrap_or(0);
    Season {
        name: NAMES[idx].into(),
        year,
    }
}

/// Go's `strings.ToUpper`: the simple case mapping (a rune whose upper case is more than one
/// rune stays).
fn go_upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        })
        .collect()
}

/// `<year>-<name>`, any case; the year is positive.
///
/// # Errors
/// Go's text.
pub fn parse(s: &str) -> Result<Season, String> {
    let bad = || {
        format!(
            "season {}: want <year>-<winter|spring|summer|fall>, e.g. 2027-winter",
            quote(s)
        )
    };
    let (y, n) = s.split_once('-').ok_or_else(bad)?;
    let year: i64 = y.parse().map_err(|_| bad())?;
    let name = go_upper(n);
    if year <= 0 || !NAMES.contains(&name.as_str()) {
        return Err(bad());
    }
    Ok(Season { name, year })
}

/// Whether a list status counts as watched.
#[must_use]
pub fn watched(status: &str) -> bool {
    matches!(status, "COMPLETED" | "CURRENT" | "REPEATING")
}
