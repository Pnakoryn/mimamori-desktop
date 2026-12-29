//! Quality-upgrade decision, ported from mimamori's `internal/upgrade`.
//!
//! Decides whether a release should replace the file of an episode on disk (Sonarr-style
//! quality upgrades with a cutoff, off by default).
//!
//! A release is an upgrade only when it is strictly better than the file on the quality
//! criteria of the configured ranking ([`Engine::compare_quality`]: audio, subtitles, group,
//! resolution, codec, bit depth, source, version, in the ranking's order) and the file has
//! not reached the cutoff. Seeders, trust, size and prefer rules do not count: they describe
//! the torrent, not the file. Because every replacement moves strictly up one fixed order,
//! releases that rank the same never replace each other, and with the per-episode cap and
//! the downloads archive (a hash is never downloaded twice) an upgrade cannot loop.

use std::cmp::Ordering;

use crate::release::Info;
use crate::rules::{Engine, UPGRADE_MAX_PER_EPISODE, UPGRADE_VERSIONS_AFTER_CUTOFF, Upgrades};

/// The copy of one episode in the library, with what the decision needs to know about it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct File {
    pub series_id: i64,
    pub episode: u32,
    /// Id of the `local_files` row.
    pub id: i64,
    /// Path relative to the library root.
    pub path: String,
    /// The file name parsed as a release name.
    pub info: Info,
    /// How many whole episodes the file holds.
    pub episodes: u32,
    /// Set when the user keeps this episode's file as it is.
    pub keep: bool,
    /// Set when the file came with a download of several episodes: replacing one of them
    /// would break the batch's seeding.
    pub from_batch: bool,
    /// How often the episode was upgraded already.
    pub replaced: u32,
    /// Set when the list progress is at or past the episode.
    pub watched: bool,
}

/// Describes a parsed release in a few words: "`SubsPlease` 1080p v2".
#[must_use]
pub fn quality(info: &Info) -> String {
    let mut parts = Vec::new();
    if !info.group.is_empty() {
        parts.push(info.group.clone());
    }
    if info.resolution > 0 {
        parts.push(format!("{}p", info.resolution));
    }
    if info.version > 1 {
        parts.push(format!("v{}", info.version));
    }
    if parts.is_empty() {
        return "unknown quality".to_owned();
    }
    parts.join(" ")
}

/// Whether the file may be upgraded at all, whatever the release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eligibility {
    pub ok: bool,
    /// The file reached the cutoff; it stays eligible for revisions (v2 of the same group
    /// and resolution) when the settings allow them.
    pub cutoff: bool,
    /// Why not (or, with `cutoff`, what the cutoff is).
    pub why: String,
}

fn no(why: String) -> Eligibility {
    Eligibility {
        ok: false,
        cutoff: false,
        why,
    }
}

fn times(n: u32) -> &'static str {
    if n == 1 { "time" } else { "times" }
}

/// Whether the file may be upgraded at all, whatever the release; `why` says why not.
#[must_use]
pub fn eligible(s: &Upgrades, rk: &Engine, f: &File) -> Eligibility {
    if !s.enabled {
        return no("upgrades are off".to_owned());
    }
    if f.keep {
        return no("the file is kept as it is (keep)".to_owned());
    }
    if f.episodes != 1 {
        return no("the file holds several episodes".to_owned());
    }
    if f.from_batch {
        return no(
            "the file came with a batch download (replacing it would break the batch's seeding)"
                .to_owned(),
        );
    }
    if f.info.resolution == 0 || f.info.group.trim().is_empty() {
        return no("the file's quality is unknown (no group or resolution in its name)".to_owned());
    }
    if f.replaced >= UPGRADE_MAX_PER_EPISODE {
        return no(format!(
            "upgraded {} {} already (at most {UPGRADE_MAX_PER_EPISODE} per episode)",
            f.replaced,
            times(f.replaced)
        ));
    }
    if s.skip_watched && f.watched {
        return no("watched already (list progress)".to_owned());
    }
    let (met, what) = cutoff_met(s, rk, f);
    if met {
        return Eligibility {
            ok: UPGRADE_VERSIONS_AFTER_CUTOFF,
            cutoff: true,
            why: format!("the file meets the cutoff ({what})"),
        };
    }
    Eligibility {
        ok: true,
        cutoff: false,
        why: String::new(),
    }
}

/// Whether the file is good enough that no more upgrades are wanted: its resolution is at or
/// above the cutoff resolution in the preference order, and its group is ranked at or above
/// the cutoff rank (when one is set and a group list exists). The text describes the cutoff.
#[must_use]
pub fn cutoff_met(s: &Upgrades, rk: &Engine, f: &File) -> (bool, String) {
    let (mut res_ok, mut group_ok) = (true, true);
    let mut parts: Vec<String> = Vec::new();
    if rk.resolutions() > 0 {
        let mut want = 1;
        let r = s.cutoff_resolution.trim();
        if r.is_empty() {
            parts.push("the first preferred resolution".to_owned());
        } else {
            if let Some(h) = parse_resolution(r) {
                want = rk.resolution_rank(h);
            }
            parts.push(r.to_owned());
        }
        // A cutoff outside the preference list is never met.
        res_ok = usize::try_from(want).is_ok_and(|w| w <= rk.resolutions())
            && rk.resolution_rank(f.info.resolution) <= want;
    }
    if let Ok(cut) = u32::try_from(s.cutoff_group_rank)
        && cut > 0
        && !rk.groups(f.series_id).is_empty()
    {
        group_ok = rk
            .group_rank(f.series_id, &f.info.group)
            .is_some_and(|r| r <= cut);
        parts.push(format!("group rank {cut} or better"));
    }
    if parts.is_empty() {
        parts.push("no resolution or group preferences".to_owned());
    }
    (res_ok && group_ok, parts.join(", "))
}

/// The decision on one release for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub upgrade: bool,
    /// Why, from the release's side: "better than the file: resolution 1080p vs 720p
    /// (preference 1 vs 2)" or "not an upgrade: ...".
    pub reason: String,
}

fn refuse(reason: String) -> Decision {
    Decision {
        upgrade: false,
        reason,
    }
}

/// Says whether the release (parsed name `cand`, torrent `title`) should replace the file.
/// The decision table, first match wins:
///
/// | case | upgrade |
/// |---|---|
/// | file not eligible (off, keep, several episodes, batch, unknown quality, cap, watched) | no |
/// | release has the file's name | no |
/// | release ranks the same as the file, or worse | no |
/// | cutoff met, and the release is not a revision of the file (same group and resolution) | no |
/// | cutoff met, revision, `UPGRADE_VERSIONS_AFTER_CUTOFF` | yes |
/// | strictly better | yes |
#[must_use]
pub fn decide(s: &Upgrades, rk: &Engine, f: &File, cand: &Info, title: &str) -> Decision {
    let el = eligible(s, rk, f);
    if !el.ok {
        return refuse(format!("not an upgrade: {}", el.why));
    }
    if same_name(&f.path, title) {
        return refuse("not an upgrade: the release has the file's name".to_owned());
    }
    let (d, how) = rk.compare_quality(f.series_id, cand, &f.info);
    match d {
        Ordering::Equal => {
            return refuse(format!(
                "not an upgrade: ranks the same as the file ({})",
                quality(&f.info)
            ));
        }
        Ordering::Greater => return refuse(format!("not an upgrade: {how}")),
        Ordering::Less => {}
    }
    if el.cutoff {
        if !revision(&f.info, cand) {
            return refuse(format!(
                "not an upgrade: {}; only revisions of the same release are taken",
                el.why
            ));
        }
        return Decision {
            upgrade: true,
            reason: format!("upgrade of {}: revision {how} ({})", f.path, el.why),
        };
    }
    Decision {
        upgrade: true,
        reason: format!("upgrade of {} ({}): {how}", f.path, quality(&f.info)),
    }
}

/// Whether `cand` is a later version of the file's release: same group and resolution,
/// higher version.
fn revision(file: &Info, cand: &Info) -> bool {
    file.group.trim().to_lowercase() == cand.group.trim().to_lowercase()
        && file.resolution == cand.resolution
        && cand.version.max(1) > file.version.max(1)
}

/// Whether a torrent title names the file itself: the client would write over it.
fn same_name(file_path: &str, title: &str) -> bool {
    let trimmed = file_path.trim_end_matches('/');
    let base = if file_path.is_empty() {
        "."
    } else if trimmed.is_empty() {
        "/"
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed)
    };
    let stem = base.rfind('.').map_or(base, |i| &base[..i]);
    let t = title.trim().to_lowercase();
    t == base.to_lowercase() || t == stem.to_lowercase()
}

/// A resolution setting as a height: "1080p", "4k", "720". Reads like Go's
/// `Sscanf("%d")`: an optional sign and the leading digits, the rest is ignored.
#[must_use]
pub fn parse_resolution(s: &str) -> Option<u32> {
    let l = s.trim().to_lowercase();
    if l == "4k" || l == "uhd" {
        return Some(2160);
    }
    let l = l.strip_suffix('p').unwrap_or(&l);
    let l = l.strip_suffix('i').unwrap_or(l);
    let (neg, digits) = match l.as_bytes().first() {
        Some(b'-') => (true, &l[1..]),
        Some(b'+') => (false, &l[1..]),
        _ => (false, l),
    };
    let end = digits
        .bytes()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 || neg {
        return None;
    }
    digits[..end].parse::<u32>().ok().filter(|&n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_singular_and_plural() {
        assert_eq!(times(1), "time");
        assert_eq!(times(0), "times");
        assert_eq!(times(2), "times");
    }

    #[test]
    fn same_name_base_and_stem() {
        assert!(same_name("a/b/Show - 01.mkv", " show - 01.MKV "));
        assert!(same_name("a/b/Show - 01.mkv", "show - 01"));
        assert!(!same_name("a/b/Show - 01.mkv", "show - 02"));
    }
}
