//! The release parser's quality gate, ported from mimamori's `internal/release/corpus_test.go`
//! (`reference/mimamori/internal/release/corpus_test.go`): title (normalised), episodes, group,
//! audio, subs, codec and bit depth must each be right for at least 98 % of the golden corpus in
//! `testdata/shared/releases`, and every miss on any field must be a listed known issue.
//! Set `RELEASE_CORPUS_VERBOSE=1` to print every miss.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use mimamori_core::release::{Info, Kind, parse};
use serde::Deserialize;

/// One entry of `testdata/shared/releases/*.json`; conventions in its README.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    title: String,
    #[serde(default)]
    alt_titles: Vec<String>,
    group: String,
    #[serde(default)]
    season: u32,
    #[serde(default)]
    part: u32,
    #[serde(default)]
    episodes: Vec<f64>,
    #[serde(default)]
    episode_alt: f64,
    #[serde(default)]
    version: u32,
    #[serde(default)]
    resolution: u32,
    #[serde(default)]
    source: String,
    #[serde(default)]
    audio: String,
    #[serde(default)]
    subs: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bit_depth: u32,
    is_batch: bool,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    year: u32,
    #[serde(default)]
    checksum: String,
    #[serde(default)]
    extension: String,
    #[serde(default)]
    ambiguous: bool,
    #[serde(default)]
    note: String,
    // Identification labels: read by the recognition corpus, not here.
    #[allow(dead_code)]
    anilist_id: serde_json::Value,
    #[allow(dead_code)]
    #[serde(default)]
    anilist_episodes: serde_json::Value,
    #[allow(dead_code)]
    #[serde(default)]
    anilist_ambiguous: serde_json::Value,
    #[allow(dead_code)]
    #[serde(default)]
    anilist_note: serde_json::Value,
}

fn load() -> Vec<(String, Case)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/shared/releases");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no corpus files in {}", dir.display());
    let mut all = Vec::new();
    let mut names = HashSet::new();
    for f in files {
        let stem = f.file_stem().expect("stem").to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&f).expect("read corpus file");
        let cases: Vec<Case> =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        for c in cases {
            assert!(names.insert(c.name.clone()), "duplicate case {}", c.name);
            all.push((stem.clone(), c));
        }
    }
    all
}

/// The comparison identification needs: case, punctuation and spacing do not matter.
fn loose(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

#[allow(clippy::float_cmp)]
fn episodes_of(info: &Info) -> Vec<f64> {
    match &info.episodes {
        None => vec![],
        Some(e) if e.first == e.last => vec![e.first],
        Some(e) => vec![e.first, e.last],
    }
}

#[allow(clippy::float_cmp)]
fn same_episodes(want: &[f64], got: &[f64]) -> bool {
    let want = if want.len() == 2 && want[0] == want[1] {
        &want[..1]
    } else {
        want
    };
    want == got
}

fn kind_name(k: Kind) -> String {
    if k == Kind::Tv {
        String::new()
    } else {
        k.to_string()
    }
}

type Check = fn(&Case, &Info) -> bool;
type Show = fn(&Case, &Info) -> String;

/// (field, gate, ok, show): the gate is the minimum accuracy over the corpus, 0 for fields
/// where the known-issue list pins every miss instead.
#[allow(clippy::float_cmp, clippy::too_many_lines)]
fn fields() -> Vec<(&'static str, f64, Check, Show)> {
    vec![
        (
            "title~",
            0.98,
            |c, i| loose(&i.title) == loose(&c.title),
            |c, i| format!("{:?}, want {:?}", i.title, c.title),
        ),
        (
            "episodes",
            0.98,
            |c, i| same_episodes(&c.episodes, &episodes_of(i)),
            |c, i| format!("{:?}, want {:?}", episodes_of(i), c.episodes),
        ),
        (
            "group",
            0.98,
            |c, i| i.group == c.group,
            |c, i| format!("{:?}, want {:?}", i.group, c.group),
        ),
        (
            "audio",
            0.98,
            |c, i| i.audio.to_string() == c.audio,
            |c, i| format!("{:?}, want {:?}", i.audio.to_string(), c.audio),
        ),
        (
            "subs",
            0.98,
            |c, i| i.subs.to_string() == c.subs,
            |c, i| format!("{:?}, want {:?}", i.subs.to_string(), c.subs),
        ),
        (
            "codec",
            0.98,
            |c, i| i.codec.to_string() == c.codec,
            |c, i| format!("{:?}, want {:?}", i.codec.to_string(), c.codec),
        ),
        (
            "bit_depth",
            0.98,
            |c, i| i.bit_depth == c.bit_depth,
            |c, i| format!("{}, want {}", i.bit_depth, c.bit_depth),
        ),
        (
            "title",
            0.0,
            |c, i| i.title == c.title,
            |c, i| format!("{:?}, want {:?}", i.title, c.title),
        ),
        (
            "season",
            0.0,
            |c, i| i.season == c.season,
            |c, i| format!("{}, want {}", i.season, c.season),
        ),
        (
            "part",
            0.0,
            |c, i| i.part == c.part,
            |c, i| format!("{}, want {}", i.part, c.part),
        ),
        (
            "version",
            0.0,
            |c, i| i.version == c.version.max(1),
            |c, i| format!("{}, want {}", i.version, c.version.max(1)),
        ),
        (
            "resolution",
            0.0,
            |c, i| i.resolution == c.resolution,
            |c, i| format!("{}, want {}", i.resolution, c.resolution),
        ),
        (
            "source",
            0.0,
            |c, i| i.source.to_string() == c.source,
            |c, i| format!("{:?}, want {:?}", i.source.to_string(), c.source),
        ),
        (
            "is_batch",
            0.0,
            |c, i| i.is_batch == c.is_batch,
            |c, i| format!("{}, want {}", i.is_batch, c.is_batch),
        ),
        (
            "type",
            0.0,
            |c, i| kind_name(i.kind) == c.kind,
            |c, i| format!("{:?}, want {:?}", kind_name(i.kind), c.kind),
        ),
        (
            "year",
            0.0,
            |c, i| i.year == c.year,
            |c, i| format!("{}, want {}", i.year, c.year),
        ),
        (
            "episode_alt",
            0.0,
            |c, i| i.episode_alt == c.episode_alt,
            |c, i| format!("{}, want {}", i.episode_alt, c.episode_alt),
        ),
        (
            "checksum",
            0.0,
            |c, i| i.checksum == c.checksum,
            |c, i| format!("{:?}, want {:?}", i.checksum, c.checksum),
        ),
        (
            "extension",
            0.0,
            |c, i| i.extension == c.extension,
            |c, i| format!("{:?}, want {:?}", i.extension, c.extension),
        ),
    ]
}

/// Every corpus case the parser gets wrong, keyed by "<field> <name>", with the reason. The same
/// list as mimamori's: the gate fields have none.
const KNOWN_ISSUES: &[(&str, &str)] = &[
    (
        "season [HorribleSubs] Nanbaka ~ Batch 01-25 (S1) 01-13 (2nd Season) 01-12 [480p].mkv (Soft) (2016+2017) ~ [WolfPack]",
        "ambiguous multi-season batch; the (S1) label of the first sub-range is read as the season",
    ),
    (
        "source [anime4life.] MM! Complete BD_1080p DTS-HD Dual Audio",
        "BD_1080p is read as BD; the corpus has no source here but bd for BD1080p",
    ),
    (
        "source [tribute]_mcdull_movie_2016_[bd_1920x804_h265_10bit][6c26a202].mkv (a13522)",
        "bd_1920x804 is read as BD; the corpus has no source",
    ),
    (
        "is_batch [MeruMeruSubs] Hataraki Man - 01-02",
        "a two-episode range is read as a double-episode file, as in numeric.json",
    ),
    (
        "is_batch [shincaps] BOUNTY DOG ~Getsumen no Eve~ - 01-02 (Eisei Gekijou 1440x1080 MPEG2 AAC)",
        "a two-episode range is read as a double-episode file, as in numeric.json",
    ),
    (
        "is_batch [Kawaiika-Raws] (2020) Kamisama ni Natta Hi | The Day I Became a God [BDRip 1920x1080 HEVC FLAC]",
        "a year without a season reads as a single film",
    ),
    (
        "is_batch [Cleo] Kaze no Tani no Nausicaä | Nausicaä of the Valley of the Wind [Dual Audio 10bit BD1080p][HEVC-x265]",
        "a film the name does not mark as one reads as a pack",
    ),
    (
        "is_batch [Blasphemboys] Minna Agechau♡ / I'm All Yours / みんなあげちゃう♡ OVA (1987) [LD AVC FLAC]",
        "an OVA with a year reads as a single release",
    ),
    (
        "is_batch [Anime Time] Kaiju No. 8 (Kaijuu 8-gou) - Hoshina's Day Off [1080p][HEVC 10bit x265][AAC][Dual-Audio] [Multi Sub]",
        "a special named only by its subtitle reads as a pack",
    ),
    (
        "is_batch [Kametsu] DanMachi - OVA (BD 1080p Hi10 FLAC) [Dual-Audio]",
        "a single OVA without a file extension reads as a pack",
    ),
    (
        "type [Abystoma] Crying Freeman 1-6 [Complete] (BD 720p) [Dual Audio]",
        "type not derivable from name",
    ),
    (
        "type [shincaps] BOUNTY DOG ~Getsumen no Eve~ - 01-02 (Eisei Gekijou 1440x1080 MPEG2 AAC)",
        "type not derivable from name",
    ),
    (
        "type [Commie] Ghost in the Shell SAC_2045 - Sustainable War [69DF4071].mkv",
        "type not derivable from name",
    ),
    (
        "type [Cleo] Kaze no Tani no Nausicaä | Nausicaä of the Valley of the Wind [Dual Audio 10bit BD1080p][HEVC-x265]",
        "type not derivable from name",
    ),
    (
        "type [Kametsu] Fate/Stay Night: Heaven's Feel I. Presage Flower (2017) (BD 1080p Hi10 FLAC) [Dual-Audio]",
        "type not derivable from name",
    ),
    (
        "type [Kametsu] Yu-Gi-Oh! The Dark Side of Dimensions (2016) (BD 1080p Hi10 FLAC) [Dual-Audio]",
        "type not derivable from name",
    ),
    (
        "type [smol] Liz and the Blue Bird (2018) (BD 1080p 1920x1036 HEVC Opus) [Dual Audio] | Liz to Aoi Tori",
        "type not derivable from name",
    ),
    (
        "type [Polarwindz] Elf 17 (1987) (BD 1080p HEVC Opus)",
        "type not derivable from name",
    ),
    (
        "type [Beatrice-Raws] Wasurenagumo [BDRip 1920x1080 HEVC FLAC].mkv",
        "type not derivable from name",
    ),
    (
        "type [Commie] Tamako Love Story [BD 1080p AAC] [3A514F6F].mkv",
        "type not derivable from name",
    ),
    (
        "type [ZoroSenpai] Vampire Hunter D: Bloodlust (2000) v2 (BD 1080p AVC x264 8-bit DDP 5.1) [Dual-Audio]",
        "type not derivable from name",
    ),
    (
        "type [Anime Time] Kaiju No. 8 (Kaijuu 8-gou) - Hoshina's Day Off [1080p][HEVC 10bit x265][AAC][Dual-Audio] [Multi Sub]",
        "a special named only by its subtitle",
    ),
    (
        "type [izu] Given ~ 10th mix (2025) [WEB 1080p x264 FLAC ENG] | ギヴン 10th mix OAD / OVA",
        "OVA appears only in the alias section, which does not set the type",
    ),
    (
        "type [PMR] Fate kaleid liner Prisma Illya Licht Nameless Girl (2021) (BD Remux 1080p AVC FLAC) | Fate/kaleid liner Prisma☆Illya: Licht - Namae no Nai Shoujo",
        "type not derivable from name",
    ),
    (
        "type [Yameii] The Prince of Tennis: A Gift from Atobe (2005) [English Dub] [CR WEB-DL 720p H264 AAC] [32313C73] (Tennis no Ouji-sama: Atobe kara no Okurimono - Kimi ni Sasageru Tennipri Matsuri)",
        "type not derivable from name",
    ),
];

#[test]
#[allow(clippy::cast_precision_loss)]
fn corpus() {
    let cases = load();
    let verbose = std::env::var_os("RELEASE_CORPUS_VERBOSE").is_some();
    let known: BTreeMap<&str, &str> = KNOWN_ISSUES.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    let parsed: Vec<Info> = cases.iter().map(|(_, c)| parse(&c.name)).collect();
    for (field, gate, ok, show) in fields() {
        let mut good = 0usize;
        for ((file, c), info) in cases.iter().zip(&parsed) {
            if ok(c, info) {
                good += 1;
                continue;
            }
            if verbose {
                eprintln!("{field:<11} [{file}] {}\n\tgot {}", c.name, show(c, info));
            }
            let key = format!("{field} {}", c.name);
            if !known.contains_key(key.as_str()) {
                errors.push(format!(
                    "{field}: {}\n\tgot {} (not a known issue)",
                    c.name,
                    show(c, info)
                ));
            }
            seen.insert(key);
        }
        let acc = good as f64 / cases.len() as f64;
        eprintln!("{field:<11} {:5.1}% ({good}/{})", 100.0 * acc, cases.len());
        if acc < gate {
            errors.push(format!(
                "{field} accuracy {:.1}% is below the {:.1}% gate",
                100.0 * acc,
                100.0 * gate
            ));
        }
    }
    for key in known.keys() {
        if !seen.contains(*key) {
            errors.push(format!(
                "known issue now passes, remove it from KNOWN_ISSUES: {key}"
            ));
        }
    }
    assert!(
        errors.is_empty(),
        "{} corpus failures:\n{}",
        errors.len(),
        errors.join("\n")
    );
}

/// Fields the corpus also states but the gate does not compare (alt titles, the ambiguous flag,
/// notes) must still parse, so a typo in the data fails here.
#[test]
fn corpus_loads() {
    let cases = load();
    assert_eq!(cases.len(), 502, "the v0.1.0 corpus has 502 cases");
    assert!(cases.iter().any(|(_, c)| !c.alt_titles.is_empty()));
    assert!(cases.iter().any(|(_, c)| c.ambiguous));
    assert!(cases.iter().any(|(_, c)| !c.note.is_empty()));
}
