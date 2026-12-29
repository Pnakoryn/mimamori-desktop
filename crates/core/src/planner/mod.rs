//! The planner's pure parts, ported from mimamori v0.1.0 `internal/planner` (`titles.go`,
//! `select.go`, `gaveup.go`): the search texts of a series, the episodes a release holds, the
//! per-series pick, giving up on episodes whose releases keep dying, and the JSON text of a
//! parsed release name. No IO.

mod gaveup;
mod select;
mod titles;

use std::fmt::Write;

use crate::library::names::go_json_string;
use crate::release::Info;

pub use gaveup::{
    DEAD_RELEASES_WHY, Download, DownloadState, EpisodeEvent, GaveUp, MAX_DEAD_RELEASES, dead,
    gave_up_episodes, may_give_up,
};
pub use select::{
    Choice, ChooseOptions, MAX_RANGE, Pickable, Selection, Target, UNLISTED_GROUP, choose,
    episodes_of, name_episodes, unmatched_numbers,
};
pub use titles::{search_text, search_titles};

fn json_strings(v: &[String]) -> String {
    if v.is_empty() {
        return "null".to_owned();
    }
    let parts: Vec<String> = v.iter().map(|s| go_json_string(s)).collect();
    format!("[{}]", parts.join(","))
}

/// Go's `json.Marshal(release.Info)`: the text stored in `releases.parsed_json`.
#[must_use]
pub fn info_json(info: &Info) -> String {
    let episodes = info.episodes.map_or_else(
        || "null".to_owned(),
        |e| format!("{{\"First\":{},\"Last\":{}}}", e.first, e.last),
    );
    let mut o = String::from("{");
    let _ = write!(
        o,
        "\"Title\":{},\"AltTitles\":{},\"Group\":{},\"Season\":{},\"S00\":{},\"Part\":{},\
         \"Episodes\":{},\"EpisodeTitle\":{},\"EpisodeAlt\":{},\"Version\":{},\
         \"Resolution\":{},\"VideoTerms\":{},\"Audio\":{},\"DubLanguage\":{},\"Subs\":{},\
         \"Codec\":{},\"BitDepth\":{},\"Source\":{},\"Recording\":{},\"Type\":{},\"Year\":{},\
         \"Checksum\":{},\"Extension\":{},\"IsBatch\":{}}}",
        go_json_string(&info.title),
        json_strings(&info.alt_titles),
        go_json_string(&info.group),
        info.season,
        info.s00,
        info.part,
        episodes,
        go_json_string(&info.episode_title),
        info.episode_alt,
        info.version,
        info.resolution,
        json_strings(&info.video_terms),
        info.audio as u8,
        go_json_string(&info.dub_language),
        info.subs as u8,
        info.codec as u8,
        info.bit_depth,
        info.source as u8,
        go_json_string(&info.recording),
        info.kind as u8,
        info.year,
        go_json_string(&info.checksum),
        go_json_string(&info.extension),
        info.is_batch,
    );
    o
}
