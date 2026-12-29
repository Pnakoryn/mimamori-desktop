//! The public types of `mimamori_core::release`, as the rest of the app reads them. Ported from
//! mimamori's `TestTypeAndSourceStrings` and the `ParseCodec` part of `TestParseMedia`
//! (`reference/mimamori/internal/release/release_test.go`, `media_test.go`).

use mimamori_core::release::{Audio, Codec, Episodes, Info, Kind, Source, Subs, parse_codec};

#[test]
fn kind_strings() {
    for (k, s) in [
        (Kind::Tv, "tv"),
        (Kind::Movie, "movie"),
        (Kind::Ova, "ova"),
        (Kind::Ona, "ona"),
        (Kind::Special, "special"),
    ] {
        assert_eq!(k.to_string(), s);
    }
    assert_eq!(Kind::default(), Kind::Tv);
}

#[test]
fn source_strings() {
    for (src, s) in [
        (Source::Unknown, ""),
        (Source::Bd, "bd"),
        (Source::Web, "web"),
        (Source::Dvd, "dvd"),
        (Source::Tv, "tv"),
        (Source::Ld, "ld"),
        (Source::Cinema, "cinema"),
    ] {
        assert_eq!(src.to_string(), s);
    }
    assert_eq!(Source::default(), Source::Unknown);
}

#[test]
fn media_strings() {
    for (a, s) in [
        (Audio::Unknown, ""),
        (Audio::Dub, "dub"),
        (Audio::Dual, "dual"),
        (Audio::Multi, "multi"),
    ] {
        assert_eq!(a.to_string(), s);
    }
    for (x, s) in [
        (Subs::Unknown, ""),
        (Subs::Soft, "sub"),
        (Subs::Multi, "multi"),
        (Subs::Hard, "hard"),
    ] {
        assert_eq!(x.to_string(), s);
    }
    for (c, s) in [
        (Codec::Unknown, ""),
        (Codec::Avc, "avc"),
        (Codec::Hevc, "hevc"),
        (Codec::Av1, "av1"),
    ] {
        assert_eq!(c.to_string(), s);
    }
    assert_eq!(Audio::default(), Audio::Unknown);
    assert_eq!(Subs::default(), Subs::Unknown);
    assert_eq!(Codec::default(), Codec::Unknown);
}

#[test]
fn codec_words() {
    for (w, c) in [
        ("H.265", Codec::Hevc),
        ("hevc", Codec::Hevc),
        (" x265 ", Codec::Hevc),
        ("x264", Codec::Avc),
        ("h.264", Codec::Avc),
        ("AVC", Codec::Avc),
        ("AV1", Codec::Av1),
        ("divx", Codec::Unknown),
        ("", Codec::Unknown),
    ] {
        assert_eq!(parse_codec(w), c, "parse_codec({w:?})");
    }
}

#[test]
#[allow(clippy::float_cmp)]
fn episodes_single() {
    assert!(
        Episodes {
            first: 3.0,
            last: 3.0
        }
        .is_single()
    );
    assert!(
        !Episodes {
            first: 1.0,
            last: 12.0
        }
        .is_single()
    );
    assert!(
        Episodes {
            first: 12.5,
            last: 12.5
        }
        .is_single()
    );
}

/// Every field of mimamori's `Info`, under its Rust name, with the zero values the parser starts
/// from (the parser itself sets `version` to 1).
#[test]
#[allow(clippy::float_cmp)]
fn info_fields() {
    let i = Info::default();
    let Info {
        title,
        alt_titles,
        group,
        season,
        s00,
        part,
        episodes,
        episode_title,
        episode_alt,
        version,
        resolution,
        video_terms,
        audio,
        dub_language,
        subs,
        codec,
        bit_depth,
        source,
        recording,
        kind,
        year,
        checksum,
        extension,
        is_batch,
    } = i;
    let _: (String, Vec<String>, String, u32, bool, u32) =
        (title, alt_titles, group, season, s00, part);
    let _: (Option<Episodes>, String, f64, u32, u32, Vec<String>) = (
        episodes,
        episode_title,
        episode_alt,
        version,
        resolution,
        video_terms,
    );
    let _: (Audio, String, Subs, Codec, u32, Source, String) = (
        audio,
        dub_language,
        subs,
        codec,
        bit_depth,
        source,
        recording,
    );
    let _: (Kind, u32, String, String, bool) = (kind, year, checksum, extension, is_batch);
}
