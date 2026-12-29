//! Audio, subtitle and codec tags.

use std::fmt;

use super::Info;
use super::keywords::resolution;
use super::tokenize::{closer, is_closer};

/// Which audio tracks a release carries, as far as the name tells. The default means the
/// name says nothing, which for anime almost always means the original Japanese audio with
/// subtitles.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Audio {
    /// The name says nothing.
    #[default]
    Unknown,
    /// A dub only (`English Dub`).
    Dub,
    /// The original and a dubbed track (`Dual Audio`).
    Dual,
    /// Several dubbed tracks (`Multi Audio`).
    Multi,
}

impl fmt::Display for Audio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Audio::Unknown => "",
            Audio::Dub => "dub",
            Audio::Dual => "dual",
            Audio::Multi => "multi",
        })
    }
}

/// How a release carries subtitles. The default means the name does not say.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Subs {
    /// The name does not say.
    #[default]
    Unknown,
    /// Selectable subtitle tracks (`Eng Sub`, `Subbed`).
    Soft,
    /// Several subtitle languages (`Multi-Subs`).
    Multi,
    /// Burned into the video (`HardSub`).
    Hard,
}

impl fmt::Display for Subs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Subs::Unknown => "",
            Subs::Soft => "sub",
            Subs::Multi => "multi",
            Subs::Hard => "hard",
        })
    }
}

/// The video codec. The default means the name does not say (or names one this crate does
/// not rank).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Codec {
    /// Not stated, or not ranked.
    #[default]
    Unknown,
    /// H.264.
    Avc,
    /// H.265.
    Hevc,
    /// AV1.
    Av1,
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Codec::Unknown => "",
            Codec::Avc => "avc",
            Codec::Hevc => "hevc",
            Codec::Av1 => "av1",
        })
    }
}

/// Reads a codec as written in a preference or a condition: `hevc`, `x265`, `h.264`, `AV1`.
/// Returns [`Codec::Unknown`] for anything else.
#[must_use]
pub fn parse_codec(s: &str) -> Codec {
    codec_word(&s.trim().to_lowercase())
}

pub(crate) fn codec_word(w: &str) -> Codec {
    match w.replace('.', "").as_str() {
        "hevc" | "x265" | "h265" => Codec::Hevc,
        "avc" | "x264" | "h264" => Codec::Avc,
        "av1" => Codec::Av1,
        _ => Codec::Unknown,
    }
}

/// The audio codec words that follow `Dual` in `Dual EAC3 AAC`.
fn is_audio_codec(w: &str) -> bool {
    matches!(
        w,
        "aac" | "flac" | "opus" | "dts" | "eac3" | "ac3" | "e" | "ddp" | "dd" | "truehd"
    )
}

/// Reports a word that only occurs in the technical part of a name: a resolution, a codec or
/// a source.
fn tech_word(w: &str) -> bool {
    resolution(w) > 0
        || codec_word(w) != Codec::Unknown
        || is_audio_codec(w)
        || matches!(
            w,
            "web"
                | "webrip"
                | "bd"
                | "bdrip"
                | "bluray"
                | "dvd"
                | "hdtv"
                | "bit"
                | "10bit"
                | "8bit"
                | "hi10"
        )
}

impl Info {
    /// Reads the audio, subtitle, codec and bit-depth tags. It looks at everything but the
    /// leading release group and works on words, so `[Dual-Audio]`, `(Dual Audio)` and
    /// `Dual.Audio` are the same. Single-word tags that are ordinary words (`sub`, `dual`)
    /// only count inside brackets, where release tags live.
    pub(crate) fn media(&mut self, name: &str) {
        let name = &name[..name.floor_char_boundary(1024)];
        let mut rest = name.trim();
        if rest.starts_with('[')
            && let Some(i) = rest.find(']').filter(|&i| i > 0)
        {
            rest = &rest[i + 1..];
        }
        let mut depth = 0usize;
        let mut seg = String::new();
        for r in rest.chars() {
            if closer(r).is_some() {
                self.flush_segment(&mut seg, depth > 0);
                depth += 1;
            } else if is_closer(r) {
                self.flush_segment(&mut seg, depth > 0);
                depth = depth.saturating_sub(1);
            } else {
                seg.push(r);
            }
        }
        self.flush_segment(&mut seg, depth > 0);
    }

    fn flush_segment(&mut self, seg: &mut String, bracketed: bool) {
        if !seg.is_empty() {
            self.media_segment(&seg.to_lowercase(), bracketed);
            seg.clear();
        }
    }

    fn media_segment(&mut self, s: &str, bracketed: bool) {
        let words: Vec<&str> = s
            .split(|r: char| !r.is_ascii_lowercase() && !r.is_ascii_digit())
            .filter(|w| !w.is_empty())
            .collect();
        let english = words.iter().any(|&w| w == "english" || w == "eng");
        let at = |i: usize| words.get(i).copied().unwrap_or("");
        let mut tech = false; // a technical word came earlier in the segment
        for (i, &w) in words.iter().enumerate() {
            let next = at(i + 1);
            let prev = if i > 0 { words[i - 1] } else { "" };
            let was_tech = tech;
            tech = tech || tech_word(w);
            if (w == "dual"
                && (next == "audio"
                    || is_audio_codec(next)
                    || was_tech
                    || (bracketed && words.len() == 1)))
                || w == "dualaudio"
            {
                self.set_audio(Audio::Dual);
            } else if (w == "multi" && next == "audio") || w == "multiaudio" {
                self.set_audio(Audio::Multi);
            } else if matches!(w, "dub" | "dubs" | "dubbed") || (w.len() > 3 && w.ends_with("dub"))
            {
                self.set_audio(Audio::Dub);
                if english || w.starts_with("eng") {
                    "English".clone_into(&mut self.dub_language);
                }
            } else if matches!(w, "hardsub" | "hardsubs" | "hardsubbed" | "enghardsub")
                || (w == "hard" && (next == "sub" || next == "subs"))
            {
                self.subs = Subs::Hard;
            } else if matches!(w, "multisub" | "multisubs")
                || ((w == "multi" || w == "multiple")
                    && matches!(next, "sub" | "subs" | "subtitle" | "subtitles"))
            {
                if self.subs != Subs::Hard {
                    self.subs = Subs::Multi;
                }
            } else if (bracketed || was_tech || prev == "eng" || prev == "english")
                && matches!(
                    w,
                    "sub"
                        | "subs"
                        | "subbed"
                        | "softsub"
                        | "softsubs"
                        | "subtitle"
                        | "subtitles"
                        | "engsub"
                        | "engsubs"
                )
            {
                if self.subs == Subs::Unknown {
                    self.subs = Subs::Soft;
                }
            } else if matches!(w, "hi10" | "hi10p" | "10bit" | "10bits") {
                self.bit_depth = 10;
            } else if matches!(w, "8bit" | "8bits") {
                self.bit_depth = 8;
            } else if (w == "10" || w == "8") && (next == "bit" || next == "bits") {
                self.bit_depth = if w == "10" { 10 } else { 8 };
            } else if (w == "h" || w == "x") && (next == "264" || next == "265") {
                self.set_codec(codec_word(&format!("{w}{next}")));
            } else {
                self.set_codec(codec_word(w));
            }
        }
    }

    fn set_audio(&mut self, a: Audio) {
        // A dub tag next to a dual-audio tag ("Dual Audio ... English Dub") describes the
        // second track, not a dub-only release.
        if self.audio == Audio::Unknown || (a > self.audio && self.audio == Audio::Dub) {
            self.audio = a;
        }
    }

    fn set_codec(&mut self, c: Codec) {
        if c != Codec::Unknown && self.codec == Codec::Unknown {
            self.codec = c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(name: &str) -> Info {
        let mut i = Info::default();
        i.media(name);
        i
    }

    #[test]
    fn dual_audio_and_codec() {
        let i = media("[Group] Show - 01 (BD 1080p HEVC x265 10bit Dual Audio) [ABCD1234].mkv");
        assert_eq!(i.audio, Audio::Dual);
        assert_eq!(i.codec, Codec::Hevc);
        assert_eq!(i.bit_depth, 10);
        assert_eq!(media("Show.Dual.Audio.H.264").audio, Audio::Dual);
        assert_eq!(media("Show.H.264").codec, Codec::Avc);
    }

    #[test]
    fn dub_and_subs() {
        let i = media("Show [English Dub] [Multi-Subs]");
        assert_eq!(i.audio, Audio::Dub);
        assert_eq!(i.dub_language, "English");
        assert_eq!(i.subs, Subs::Multi);
        assert_eq!(media("Show [HardSub]").subs, Subs::Hard);
        assert_eq!(media("Show (Eng Sub)").subs, Subs::Soft);
        assert_eq!(media("Show sub").subs, Subs::Unknown);
        assert_eq!(media("Show 10 bit").bit_depth, 10);
    }

    #[test]
    fn skips_group_and_handles_non_ascii() {
        assert_eq!(media("[Dual Audio] Show").audio, Audio::Unknown);
        let i = media("[ä] Show ä (Dual Audio) 第2期 ä");
        assert_eq!(i.audio, Audio::Dual);
        let long = format!("{}[dual]", "ä".repeat(600));
        let _ = media(&long);
    }
}
