//! The update check (`docs/decisions/2026-12-13-6-update-check.md`): one request to the release
//! feed, and the newer version when there is one. The app links to it and installs nothing.

use std::io::Read as _;

use serde::Deserialize;

use crate::http::BlockingGet;

/// The newest published release; drafts and pre-releases are not in it.
pub const FEED: &str = "https://api.github.com/repos/Pnakoryn/mimamori-desktop/releases/latest";

/// The most of the notes that is kept.
const MAX_NOTES: usize = 4_000;

/// A version newer than the running one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newer {
    /// Without the `v`.
    pub version: String,
    /// The release's page.
    pub url: String,
    pub notes: String,
}

#[derive(Deserialize)]
struct Answer {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// `1.2.3` or `v1.2.3`; anything else (a pre-release too) is no version to offer.
fn version(s: &str) -> Option<[u64; 3]> {
    let mut parts = s.strip_prefix('v').unwrap_or(s).split('.');
    let v = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(v)
}

/// The release in the feed's answer when it is newer than `current`.
///
/// # Errors
/// An answer that is no release, or whose page is not an `https` address (it is opened in the
/// browser).
pub fn newer(answer: &[u8], current: &str) -> Result<Option<Newer>, String> {
    let a: Answer = serde_json::from_slice(answer).map_err(|e| format!("the release feed: {e}"))?;
    if !a.html_url.starts_with("https://") {
        return Err("the release feed: the release has no https page".to_owned());
    }
    let (Some(new), Some(now)) = (version(&a.tag_name), version(current)) else {
        return Ok(None);
    };
    if a.draft || a.prerelease || new <= now {
        return Ok(None);
    }
    let mut notes = a.body.unwrap_or_default().trim().to_owned();
    if let Some((cut, _)) = notes.char_indices().nth(MAX_NOTES) {
        notes.truncate(cut);
        notes.push('…');
    }
    Ok(Some(Newer {
        version: a.tag_name.trim_start_matches('v').to_owned(),
        url: a.html_url,
        notes,
    }))
}

/// Asks `feed`. It runs its own runtime: call it on a plain thread.
///
/// # Errors
/// A failed request, any status but 200, or as [`newer`].
pub fn check(feed: &str, current: &str) -> Result<Option<Newer>, String> {
    let get = BlockingGet::new().map_err(|e| e.to_string())?;
    let mut reply = get.get(feed)?;
    if reply.status != 200 {
        return Err(format!("the release feed answered {}", reply.status));
    }
    let mut body = Vec::new();
    reply
        .body
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    newer(&body, current)
}
