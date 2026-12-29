//! Media preferences and the ranking configuration, ported from mimamori's
//! `internal/rules` (`media.go`, `Ranking` of `rank.go`).

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::release::{Audio, Info, Source, Subs, parse_codec};

use super::text::{go_lower, quote};
use super::{Error, parse_resolution};

/// How the ranking treats one kind of release. Best to worst; reject also filters: a
/// release the policy rejects never passes. Go's empty policy is `None` where a policy is
/// optional.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// `prefer`
    Prefer,
    /// `allow`
    Allow,
    /// `avoid`
    Avoid,
    /// `reject`
    Reject,
}

impl Policy {
    /// The valid policies, best first.
    pub const ALL: [Policy; 4] = [Policy::Prefer, Policy::Allow, Policy::Avoid, Policy::Reject];

    /// The policy named `s` (exactly).
    #[must_use]
    pub fn parse(s: &str) -> Option<Policy> {
        Policy::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// The policy's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Policy::Prefer => "prefer",
            Policy::Allow => "allow",
            Policy::Avoid => "avoid",
            Policy::Reject => "reject",
        }
    }
}

/// Orders policies for the ranking: lower is better.
fn score(p: Option<Policy>) -> u32 {
    match p {
        Some(Policy::Prefer) => 0,
        Some(Policy::Avoid | Policy::Reject) => 2,
        _ => 1,
    }
}

/// The language and format preferences. Used as the global preferences every field is set
/// (the defaults fill the rest); used as a series' override a `None` field means "follow
/// the global preference". A `Some` empty list switches a list off for the series.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaPrefs {
    /// The policy for releases with the original audio and subtitles, the default reading
    /// of a name that says nothing about audio.
    #[serde(
        default,
        deserialize_with = "opt_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub sub: Option<Policy>,
    /// The policy for dual-audio and multi-audio releases.
    #[serde(
        default,
        deserialize_with = "opt_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub dual: Option<Policy>,
    /// The policy for dub-only releases.
    #[serde(
        default,
        deserialize_with = "opt_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub dub: Option<Policy>,
    /// The policy for releases with burned-in subtitles.
    #[serde(
        default,
        deserialize_with = "opt_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub hardsub: Option<Policy>,
    /// The policy for cinema recordings (CAM, telesync, telecine): reject or allow.
    /// Anything but allow rejects them.
    #[serde(
        default,
        deserialize_with = "opt_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub cinema: Option<Policy>,
    /// The codec preference, best first (`hevc`, `avc`, `av1`); empty is off.
    pub codecs: Option<Vec<String>>,
    /// The bit-depth preference, best first (10, 8); empty is off.
    pub bit_depths: Option<Vec<u32>>,
    /// The source preference, best first (`bd`, `web`); empty is off.
    pub sources: Option<Vec<String>>,
}

/// The global preferences and the per-series overrides, keyed by series ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaConfig {
    /// The global preferences.
    #[serde(default, deserialize_with = "null_default")]
    pub global: MediaPrefs,
    /// The per-series overrides.
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub series: BTreeMap<i64, MediaPrefs>,
}

/// A candidate's place on the audio, subtitle, codec, bit-depth and source axes under one
/// set of preferences. Lower scores rank higher.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaClass {
    /// The audio score.
    pub audio: u32,
    /// The subtitle score.
    pub subs: u32,
    /// The codec score.
    pub codec: u32,
    /// The bit-depth score.
    pub depth: u32,
    /// The source score.
    pub source: u32,
    /// What decided the audio score.
    pub audio_why: String,
    /// What decided the subtitle score.
    pub subs_why: String,
    /// What decided the codec score.
    pub codec_why: String,
    /// What decided the bit-depth score.
    pub depth_why: String,
    /// What decided the source score.
    pub source_why: String,
    /// Why a reject policy filters the candidate; `None` when it passes.
    pub reject: Option<String>,
}

impl MediaPrefs {
    /// Prefers subtitles over a dub, allows dual audio, avoids dub-only releases, rejects
    /// cinema recordings and does not rank by codec, bit depth or source.
    #[must_use]
    pub fn defaults() -> MediaPrefs {
        MediaPrefs {
            sub: Some(Policy::Prefer),
            dual: Some(Policy::Allow),
            dub: Some(Policy::Avoid),
            hardsub: Some(Policy::Allow),
            cinema: Some(Policy::Reject),
            ..MediaPrefs::default()
        }
    }

    /// Returns `self` with the fields `o` sets laid over it.
    #[must_use]
    pub fn merge(&self, o: &MediaPrefs) -> MediaPrefs {
        MediaPrefs {
            sub: o.sub.or(self.sub),
            dual: o.dual.or(self.dual),
            dub: o.dub.or(self.dub),
            hardsub: o.hardsub.or(self.hardsub),
            cinema: o.cinema.or(self.cinema),
            codecs: o.codecs.clone().or_else(|| self.codecs.clone()),
            bit_depths: o.bit_depths.clone().or_else(|| self.bit_depths.clone()),
            sources: o.sources.clone().or_else(|| self.sources.clone()),
        }
    }

    /// Reports a `MediaPrefs` that overrides nothing.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        *self == MediaPrefs::default()
    }

    /// Checks the policies and lists.
    ///
    /// # Errors
    /// A cinema policy that is not allow or reject, an unknown codec, a bit depth that is
    /// not 8 or 10, or an unknown source.
    pub fn validate(&self) -> Result<(), Error> {
        if let Some(c) = self.cinema
            && c != Policy::Reject
            && c != Policy::Allow
        {
            return Err(Error::new(format!(
                "rules: media: cinema policy {} is not allow or reject",
                quote(c.as_str())
            )));
        }
        for c in self.codecs.iter().flatten() {
            if parse_codec(c) == crate::release::Codec::Unknown {
                return Err(Error::new(format!(
                    "rules: media: unknown codec {} (use hevc, avc or av1)",
                    quote(c)
                )));
            }
        }
        for d in self.bit_depths.iter().flatten() {
            if *d != 8 && *d != 10 {
                return Err(Error::new(format!(
                    "rules: media: bit depth {d} is not 8 or 10"
                )));
            }
        }
        for s in self.sources.iter().flatten() {
            if !["bd", "web", "dvd", "tv", "ld"].contains(&go_lower(s).as_str()) {
                return Err(Error::new(format!(
                    "rules: media: unknown source {} (use bd, web, dvd, tv or ld)",
                    quote(s)
                )));
            }
        }
        Ok(())
    }

    /// Places a release on each axis under these preferences.
    #[must_use]
    pub fn classify(&self, info: &Info) -> MediaClass {
        let mut mc = MediaClass::default();
        let (pol, why) = match info.audio {
            Audio::Dub if info.dub_language.is_empty() => (self.dub, "dub".to_owned()),
            Audio::Dub => (self.dub, format!("{} dub", info.dub_language)),
            Audio::Dual => (self.dual, "dual audio".to_owned()),
            Audio::Multi => (self.dual, "multi audio".to_owned()),
            Audio::Unknown => (self.sub, "original audio with subtitles".to_owned()),
        };
        mc.audio_why = why;
        mc.audio = score(pol);
        if pol == Some(Policy::Reject) {
            mc.reject = Some(mc.audio_why.clone());
        }
        if info.subs == Subs::Hard {
            "hardsubbed".clone_into(&mut mc.subs_why);
            mc.subs = score(self.hardsub);
            if self.hardsub == Some(Policy::Reject) {
                mc.reject = Some(mc.subs_why.clone());
            }
        }
        if info.source == Source::Cinema && self.cinema != Some(Policy::Allow) {
            mc.reject = Some(if info.recording.is_empty() {
                "cinema recording".to_owned()
            } else {
                format!("cinema recording ({})", info.recording)
            });
        }
        (mc.codec, mc.codec_why) = list_rank(
            self.codecs.as_deref().unwrap_or_default(),
            &info.codec.to_string(),
            |s| parse_codec(s).to_string(),
            "codec",
        );
        (mc.depth, mc.depth_why) = depth_rank(
            self.bit_depths.as_deref().unwrap_or_default(),
            info.bit_depth,
        );
        (mc.source, mc.source_why) = list_rank(
            self.sources.as_deref().unwrap_or_default(),
            &info.source.to_string(),
            go_lower,
            "source",
        );
        mc
    }
}

/// The 0-based place of `got` in a preference list; with no list every value ranks 0.
/// Values not on the list, and names that do not state the value, come last.
fn list_rank(
    list: &[String],
    got: &str,
    norm: impl Fn(&str) -> String,
    what: &str,
) -> (u32, String) {
    if list.is_empty() {
        return (0, String::new());
    }
    let end = u32::try_from(list.len()).unwrap_or(u32::MAX);
    if got.is_empty() {
        return (end, format!("unstated {what}"));
    }
    let place = list
        .iter()
        .position(|s| norm(s) == got)
        .and_then(|i| u32::try_from(i).ok());
    (
        place.unwrap_or(end),
        format!("{} {what}", got.to_uppercase()),
    )
}

fn depth_rank(list: &[u32], got: u32) -> (u32, String) {
    if list.is_empty() {
        return (0, String::new());
    }
    let end = u32::try_from(list.len()).unwrap_or(u32::MAX);
    if got == 0 {
        return (end, "unstated bit depth".to_owned());
    }
    let place = list
        .iter()
        .position(|d| *d == got)
        .and_then(|i| u32::try_from(i).ok());
    (place.unwrap_or(end), format!("{got}-bit"))
}

impl MediaConfig {
    /// Checks the global preferences and every override (in ascending series ID).
    ///
    /// # Errors
    /// The first preferences that do not validate; an override's error is prefixed with
    /// `series <id>: `.
    pub fn validate(&self) -> Result<(), Error> {
        self.global.validate()?;
        for (id, p) in &self.series {
            p.validate()
                .map_err(|e| Error::new(format!("series {id}: {e}")))?;
        }
        Ok(())
    }

    /// The effective preferences of a series: the defaults, the global preferences, then
    /// the series' own (an override under ID 0 is ignored).
    #[must_use]
    pub fn for_series(&self, series_id: i64) -> MediaPrefs {
        let p = MediaPrefs::defaults().merge(&self.global);
        match self.series.get(&series_id) {
            Some(o) if series_id != 0 => p.merge(o),
            _ => p,
        }
    }
}

/// One ranking criterion. Earlier criteria in [`Ranking::criteria`] decide first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Criterion {
    /// Matching a higher-priority soft prefer rule wins.
    Prefer,
    /// The audio policy (sub, dual, dub) decides; a better-liked kind of audio wins.
    Audio,
    /// Soft subtitles beat hardsubs unless the hardsub policy says otherwise.
    Subtitles,
    /// A better rank on the group priority lists wins; unlisted groups come last.
    Group,
    /// An earlier entry of [`Ranking::resolutions`] wins; unlisted come last.
    Resolution,
    /// An earlier entry of the codec list wins; off while the list is empty.
    Codec,
    /// An earlier entry of the bit-depth list wins; off while the list is empty.
    BitDepth,
    /// An earlier entry of the source list wins; off while the list is empty.
    Source,
    /// The higher release version (v2 > v1) wins.
    Version,
    /// A trusted uploader wins.
    Trusted,
    /// More seeders win.
    Seeders,
    /// The per-episode size closest (by ratio) to the median of the accepted candidates at
    /// the same resolution in the bucket wins; unknown sizes come last.
    Size,
}

impl Serialize for Criterion {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Criterion {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Criterion::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown ranking criterion {s:?}")))
    }
}

impl Serialize for Policy {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// A policy that is missing, `null` or `""` is `None`.
fn opt_policy<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Policy>, D::Error> {
    match Option::<String>::deserialize(d)?.as_deref() {
        None | Some("") => Ok(None),
        Some(name) => Policy::parse(name)
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown policy {name:?}"))),
    }
}

/// `null` reads as the default, as Go's `json.Unmarshal` leaves the zero value.
fn null_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

impl Criterion {
    /// Every criterion, in the default order.
    pub const ALL: [Criterion; 12] = [
        Criterion::Prefer,
        Criterion::Audio,
        Criterion::Subtitles,
        Criterion::Group,
        Criterion::Resolution,
        Criterion::Codec,
        Criterion::BitDepth,
        Criterion::Source,
        Criterion::Version,
        Criterion::Trusted,
        Criterion::Seeders,
        Criterion::Size,
    ];

    /// The criterion named `s` (exactly).
    #[must_use]
    pub fn parse(s: &str) -> Option<Criterion> {
        Criterion::ALL.into_iter().find(|c| c.as_str() == s)
    }

    /// The criterion's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Criterion::Prefer => "prefer",
            Criterion::Audio => "audio",
            Criterion::Subtitles => "subtitles",
            Criterion::Group => "group",
            Criterion::Resolution => "resolution",
            Criterion::Codec => "codec",
            Criterion::BitDepth => "bit_depth",
            Criterion::Source => "source",
            Criterion::Version => "version",
            Criterion::Trusted => "trusted",
            Criterion::Seeders => "seeders",
            Criterion::Size => "size",
        }
    }
}

/// How accepted candidates are ordered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ranking {
    /// The criteria; earlier ones decide first.
    #[serde(default, deserialize_with = "null_default")]
    pub criteria: Vec<Criterion>,
    /// The preferred resolutions, best first (`1080p`, `720p`).
    #[serde(default, deserialize_with = "null_default")]
    pub resolutions: Vec<String>,
    /// The language and format preferences, global and per series. `None` means the
    /// defaults ([`Ranking::with_media`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaConfig>,
}

impl Ranking {
    /// Returns the ranking with `media` set: the default preferences when it has none.
    #[must_use]
    pub fn with_media(mut self) -> Ranking {
        self.media.get_or_insert_with(MediaConfig::default);
        self
    }

    /// Checks the criteria (no duplicates), the resolutions and the media preferences.
    ///
    /// # Errors
    /// The first problem found.
    pub fn validate(&self) -> Result<(), Error> {
        for (i, c) in self.criteria.iter().enumerate() {
            if self.criteria[..i].contains(c) {
                return Err(Error::new(format!(
                    "rules: duplicate ranking criterion {}",
                    quote(c.as_str())
                )));
            }
        }
        for s in &self.resolutions {
            parse_resolution(s).map_err(|e| Error::new(format!("rules: ranking: {e}")))?;
        }
        match &self.media {
            Some(m) => m.validate(),
            None => Ok(()),
        }
    }
}

/// The ranking of the issue: prefer rules, then audio, subtitles, group, resolution, codec,
/// bit depth, source, version, trusted, seeders, size.
#[must_use]
pub fn default_ranking(resolutions: &[String]) -> Ranking {
    Ranking {
        criteria: Criterion::ALL.to_vec(),
        resolutions: resolutions.to_vec(),
        media: Some(MediaConfig::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_an_empty_list() {
        let a = MediaPrefs {
            codecs: Some(vec!["hevc".into()]),
            ..MediaPrefs::default()
        };
        let b = MediaPrefs {
            codecs: Some(vec![]),
            ..MediaPrefs::default()
        };
        assert_eq!(a.merge(&b).codecs, Some(vec![]));
        assert_eq!(a.merge(&MediaPrefs::default()).codecs, a.codecs);
        assert!(!b.is_zero());
    }

    #[test]
    fn series_zero_override_is_ignored() {
        let mut m = MediaConfig::default();
        m.series.insert(
            0,
            MediaPrefs {
                sub: Some(Policy::Reject),
                ..MediaPrefs::default()
            },
        );
        assert_eq!(m.for_series(0), MediaPrefs::defaults());
    }

    #[test]
    fn default_ranking_json_is_gos() {
        let r = default_ranking(&["1080p".into(), "720p".into()]);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"criteria":["prefer","audio","subtitles","group","resolution","codec","bit_depth","source","version","trusted","seeders","size"],"resolutions":["1080p","720p"],"media":{"global":{"codecs":null,"bit_depths":null,"sources":null}}}"#
        );
    }

    #[test]
    fn reads_nulls_and_empties() {
        let r: Ranking = serde_json::from_str(
            r#"{"criteria":null,"media":{"global":{"sub":"","codecs":[]},"series":{"2":{}}}}"#,
        )
        .unwrap();
        let m = r.media.unwrap();
        assert!(r.criteria.is_empty() && r.resolutions.is_empty());
        assert_eq!(m.global.sub, None);
        assert_eq!(m.global.codecs, Some(vec![]));
        assert_eq!(m.series[&2], MediaPrefs::default());
        assert!(serde_json::from_str::<Ranking>(r#"{"criteria":["age"]}"#).is_err());
    }
}
