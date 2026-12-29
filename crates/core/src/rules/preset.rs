//! Seeded defaults, quality presets and language choices, ported from mimamori's
//! `internal/rules` (`preset.go`, the non-store part of `defaults.go`).
//!
//! The default UI offers a few named setups instead of the rules and ranking editors. A
//! preset is a small change to the seeded rules: the preferred resolutions and the upper
//! size limit per episode. Everything else stays at its default. A stored setup that
//! differs from every preset in anything else is `Custom` and is never changed by the
//! presets.

use super::{Criterion, Op};
use super::{MediaConfig, MediaPrefs, Policy, Ranking, RuleCondition, StoredRule, default_ranking};

/// Settings key holding the [`Ranking`] as JSON.
pub const SETTING_RANKING: &str = "rules.ranking";

/// Settings key holding the name of the preset the user chose, as JSON. It only breaks a
/// tie between presets that describe the same setup; what the rules and the ranking
/// actually say decides ([`detect_preset`]).
pub const SETTING_PRESET: &str = "quality.preset";

/// The seeder floor of the seeded `below min seeders` rule (mimamori's
/// `config.MinSeeders`).
pub const MIN_SEEDERS: u32 = 1;

const DEFAULT_MIN_EPISODE_SIZE: &str = "50MiB";
const DEFAULT_MAX_EPISODE_SIZE: &str = "16GiB";

const RULE_TOO_LARGE: &str = "episode too large";
const RULE_MIN_SEEDERS: &str = "below min seeders";

/// The user's configured preferences the rules read (mimamori's `config.Preferences`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preferences {
    /// The global group priority list.
    pub groups: Vec<String>,
    /// The preferred resolutions, best first.
    pub resolution: Vec<String>,
}

impl Default for Preferences {
    fn default() -> Preferences {
        Preferences {
            groups: Vec::new(),
            resolution: vec!["1080p".to_owned(), "720p".to_owned()],
        }
    }
}

/// The most times one episode's file is replaced by an upgrade (mimamori's
/// `config.UpgradeMaxPerEpisode`).
pub const UPGRADE_MAX_PER_EPISODE: u32 = 2;

/// Whether a file that reached the cutoff still takes revisions, v2 of the same group and
/// resolution (mimamori's `config.UpgradeVersionsAfterCutoff`).
pub const UPGRADE_VERSIONS_AFTER_CUTOFF: bool = true;

/// Quality-upgrade settings (mimamori's `config.Upgrades`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upgrades {
    /// Whether files are replaced by better releases at all.
    pub enabled: bool,
    /// The resolution from which a file is good enough; empty means the first preferred one.
    pub cutoff_resolution: String,
    /// The group rank from which a file is good enough; 0 turns the group part off.
    pub cutoff_group_rank: i32,
    /// Whether watched episodes are left alone.
    pub skip_watched: bool,
}

impl Default for Upgrades {
    fn default() -> Upgrades {
        Upgrades {
            enabled: false,
            cutoff_resolution: String::new(),
            cutoff_group_rank: 1,
            skip_watched: true,
        }
    }
}

/// The rule set seeded on first start.
#[must_use]
pub fn default_rules() -> Vec<StoredRule> {
    let cond = |f: &str, op: Op, v: &str| RuleCondition {
        field: f.to_owned(),
        op: op.as_str().to_owned(),
        value: v.to_owned(),
    };
    let rule = |priority: i32, name: &str, mode: &str, conditions: Vec<RuleCondition>| StoredRule {
        id: 0,
        name: name.to_owned(),
        enabled: true,
        priority,
        action: "discard".to_owned(),
        match_mode: mode.to_owned(),
        scope: Vec::new(),
        conditions,
    };
    vec![
        rule(
            100,
            "remake",
            "all",
            vec![cond("release.remake", Op::Eq, "true")],
        ),
        rule(
            90,
            "bad keyword",
            "any",
            vec![
                cond(
                    "release.title",
                    Op::Regex,
                    r"(?i)\b(avi|divx|rmvb|wmv|xvid)\b",
                ),
                // LQ and SD only inside brackets: "SD Gundam" is a title.
                cond(
                    "release.title",
                    Op::Regex,
                    r"(?i)[\[(][^\])]*\b(lq|sd)\b[^\])]*[\])]",
                ),
            ],
        ),
        rule(
            80,
            "unidentified or low confidence",
            "all",
            vec![cond("match.identified", Op::Eq, "false")],
        ),
        rule(
            70,
            RULE_MIN_SEEDERS,
            "all",
            vec![cond("release.seeders", Op::Lt, &MIN_SEEDERS.to_string())],
        ),
        rule(
            60,
            "episode too small",
            "all",
            vec![
                cond("release.size_per_episode", Op::Gt, "0"),
                cond("release.size_per_episode", Op::Lt, DEFAULT_MIN_EPISODE_SIZE),
            ],
        ),
        rule(
            60,
            RULE_TOO_LARGE,
            "all",
            vec![cond(
                "release.size_per_episode",
                Op::Gt,
                DEFAULT_MAX_EPISODE_SIZE,
            )],
        ),
    ]
}

/// A named quality setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Today's defaults: the resolutions of [`Preferences`], the default limits.
    Best,
    /// Prefers 1080p and keeps out files that only a 4K or remux release reaches.
    P1080,
    /// Prefers 720p and limits the size per episode.
    Small,
    /// Any other setup; it is detected, never applied.
    Custom,
}

impl Preset {
    /// The presets that can be applied, in display order.
    pub const CHOICES: [Preset; 3] = [Preset::Best, Preset::P1080, Preset::Small];

    /// The preset named `s` (exactly); Go's unknown names act as [`Preset::Custom`].
    #[must_use]
    pub fn parse(s: &str) -> Option<Preset> {
        match s {
            "best" => Some(Preset::Best),
            "1080p" => Some(Preset::P1080),
            "small" => Some(Preset::Small),
            "custom" => Some(Preset::Custom),
            _ => None,
        }
    }

    /// The preset's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::Best => "best",
            Preset::P1080 => "1080p",
            Preset::Small => "small",
            Preset::Custom => "custom",
        }
    }

    /// Reports a preset that can be applied.
    #[must_use]
    pub fn valid(self) -> bool {
        Preset::CHOICES.contains(&self)
    }

    /// The preset's name in the UI.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Preset::Best => "Best available",
            Preset::P1080 => "1080p preferred",
            Preset::Small => "Smaller files",
            Preset::Custom => "Custom",
        }
    }

    /// Says in a sentence what the preset does.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Preset::Best => "The usual order: 1080p, then 720p. Files up to 16 GiB per episode.",
            Preset::P1080 => {
                "1080p first, then 720p and 480p. Skips files over 4 GiB per episode, such as 4K and remuxes."
            }
            Preset::Small => "720p first, then 480p and 1080p. Skips files over 1 GiB per episode.",
            Preset::Custom => "Your own rules and ranking, edited under Rules.",
        }
    }

    /// The preferred resolutions of a preset, best first.
    #[must_use]
    pub fn resolutions(self, prefs: &Preferences) -> Vec<String> {
        let list = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        match self {
            Preset::P1080 => list(&["1080p", "720p", "480p"]),
            Preset::Small => list(&["720p", "480p", "1080p"]),
            Preset::Best | Preset::Custom => prefs.resolution.clone(),
        }
    }

    /// The `episode too large` limit of a preset.
    #[must_use]
    pub fn max_episode_size(self) -> &'static str {
        match self {
            Preset::P1080 => "4GiB",
            Preset::Small => "1GiB",
            Preset::Best | Preset::Custom => DEFAULT_MAX_EPISODE_SIZE,
        }
    }

    /// Reports whether the stored rules and ranking are exactly this preset. The language
    /// policies, which have their own choice, and the group lists are not part of a preset.
    #[must_use]
    pub fn matches(self, rs: &[StoredRule], rk: &Ranking, prefs: &Preferences) -> bool {
        if !self.valid() {
            return false;
        }
        let want = preset_rules(self);
        if rs.len() != want.len() {
            return false;
        }
        // The seeded names are unique.
        if !want.iter().all(|w| rs.iter().any(|g| same_rule(w, g))) {
            return false;
        }
        let rk = rk.clone().with_media();
        if rk.criteria != Criterion::ALL || rk.resolutions != self.resolutions(prefs) {
            return false;
        }
        let m = rk.media.unwrap_or_default();
        m.series.is_empty()
            && m.global.codecs.as_ref().is_none_or(Vec::is_empty)
            && m.global.bit_depths.as_ref().is_none_or(Vec::is_empty)
            && m.global.sources.as_ref().is_none_or(Vec::is_empty)
    }
}

/// The rules a preset stands for: the seeded rules with its size limit.
fn preset_rules(p: Preset) -> Vec<StoredRule> {
    let mut rs = default_rules();
    for r in &mut rs {
        if r.name == RULE_TOO_LARGE {
            p.max_episode_size().clone_into(&mut r.conditions[0].value);
        }
    }
    rs
}

/// Compares two rules apart from their ID. The seeder floor of `below min seeders` is not
/// compared: it is seeded with the fixed [`MIN_SEEDERS`] and the user may have changed it,
/// which does not make the setup custom.
fn same_rule(want: &StoredRule, got: &StoredRule) -> bool {
    if want.name != got.name
        || want.enabled != got.enabled
        || want.priority != got.priority
        || want.action != got.action
        || want.match_mode != got.match_mode
        || !got.scope.is_empty()
    {
        return false;
    }
    if want.name == RULE_MIN_SEEDERS {
        return got.conditions.len() == 1
            && got.conditions[0].field == want.conditions[0].field
            && got.conditions[0].op == want.conditions[0].op;
    }
    want.conditions == got.conditions
}

/// The preset the stored setup is. `chosen` is the stored choice ([`SETTING_PRESET`]); it
/// wins when the setup still matches it, otherwise the first preset that matches does.
/// Anything else is [`Preset::Custom`].
#[must_use]
pub fn detect_preset(
    chosen: Preset,
    rs: &[StoredRule],
    rk: &Ranking,
    prefs: &Preferences,
) -> Preset {
    if chosen.matches(rs, rk, prefs) {
        return chosen;
    }
    Preset::CHOICES
        .into_iter()
        .find(|p| p.matches(rs, rk, prefs))
        .unwrap_or(Preset::Custom)
}

/// The rules and ranking that make preset `p`, and whether they were rebuilt. When the
/// current setup is a preset already (`current` is not [`Preset::Custom`]) only the
/// resolutions and the size limit change, in place: rules keep their IDs and anything else
/// stays. Otherwise the setup is custom and is replaced by the preset (`rebuilt` is true:
/// the caller deletes every stored rule and creates the returned ones, which have ID 0);
/// the language policies of the old ranking are kept, its criteria order, other format
/// preferences and per-series overrides are not.
#[must_use]
pub fn apply_preset(
    p: Preset,
    current: Preset,
    rs: &[StoredRule],
    rk: &Ranking,
    prefs: &Preferences,
) -> (Vec<StoredRule>, Ranking, bool) {
    let res = p.resolutions(prefs);
    if current != Preset::Custom {
        let mut out = rs.to_vec();
        for r in &mut out {
            if r.name == RULE_TOO_LARGE {
                p.max_episode_size().clone_into(&mut r.conditions[0].value);
            }
        }
        let mut nrk = rk.clone().with_media();
        nrk.resolutions = res;
        return (out, nrk, false);
    }
    let mut nrk = default_ranking(&res);
    if let Some(m) = &rk.media {
        let g = &m.global;
        nrk.media = Some(MediaConfig {
            global: MediaPrefs {
                sub: g.sub,
                dual: g.dual,
                dub: g.dub,
                hardsub: g.hardsub,
                cinema: g.cinema,
                ..MediaPrefs::default()
            },
            ..MediaConfig::default()
        });
    }
    (preset_rules(p), nrk, true)
}

/// The one audio and subtitle choice of the default UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// Prefers the original audio with subtitles (the default).
    Subs,
    /// Prefers dual or multi audio.
    Dual,
    /// Prefers dub-only releases.
    Dub,
    /// Any other combination of policies; it is detected, never applied.
    Custom,
}

impl Language {
    /// The choices that can be applied, in display order.
    pub const CHOICES: [Language; 3] = [Language::Subs, Language::Dual, Language::Dub];

    /// The language named `s` (exactly); Go's unknown names act as [`Language::Custom`].
    #[must_use]
    pub fn parse(s: &str) -> Option<Language> {
        match s {
            "subs" => Some(Language::Subs),
            "dual" => Some(Language::Dual),
            "dub" => Some(Language::Dub),
            "custom" => Some(Language::Custom),
            _ => None,
        }
    }

    /// The language's name as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Language::Subs => "subs",
            Language::Dual => "dual",
            Language::Dub => "dub",
            Language::Custom => "custom",
        }
    }

    /// The choice's name in the UI.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Language::Subs => "Subtitles",
            Language::Dual => "Dual audio",
            Language::Dub => "Dubbed",
            Language::Custom => "Custom",
        }
    }

    /// Says in a sentence what the choice does.
    #[must_use]
    pub fn summary(self) -> &'static str {
        match self {
            Language::Subs => "Original audio with subtitles first; dual audio next; dubs last.",
            Language::Dual => "Dual or multi audio first; subtitles next; dubs last.",
            Language::Dub => "Dubs first; dual audio next; subtitles last.",
            Language::Custom => "You chose the languages and formats yourself.",
        }
    }

    /// The policies of the choice for sub, dual and dub releases. Hardsub is not part of
    /// the choice.
    #[must_use]
    pub fn prefs(self) -> (Policy, Policy, Policy) {
        match self {
            Language::Dual => (Policy::Allow, Policy::Prefer, Policy::Avoid),
            Language::Dub => (Policy::Avoid, Policy::Allow, Policy::Prefer),
            Language::Subs | Language::Custom => (Policy::Prefer, Policy::Allow, Policy::Avoid),
        }
    }
}

/// Reads the language choice from the global preferences.
#[must_use]
pub fn detect_language(media: Option<&MediaConfig>) -> Language {
    let global = MediaPrefs::defaults().merge(&media.map_or_default(|m| m.global.clone()));
    Language::CHOICES
        .into_iter()
        .find(|l| {
            let (sub, dual, dub) = l.prefs();
            global.sub == Some(sub) && global.dual == Some(dual) && global.dub == Some(dub)
        })
        .unwrap_or(Language::Custom)
}

/// Sets the sub, dual and dub policies of the global preferences, nothing else.
#[must_use]
pub fn apply_language(rk: &Ranking, l: Language) -> Ranking {
    let mut rk = rk.clone().with_media();
    if let Some(m) = &mut rk.media {
        let (s, d, u) = l.prefs();
        m.global.sub = Some(s);
        m.global.dual = Some(d);
        m.global.dub = Some(u);
    }
    rk
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_preset_leaves_its_inputs_unchanged() {
        let prefs = Preferences::default();
        let mut rs = default_rules();
        for (i, r) in rs.iter_mut().enumerate() {
            r.id = i64::try_from(i).unwrap() + 1;
        }
        let rk = default_ranking(&prefs.resolution);
        let (rs0, rk0) = (rs.clone(), rk.clone());
        let (out, nrk, rebuilt) = apply_preset(Preset::Small, Preset::Best, &rs, &rk, &prefs);
        assert!(!rebuilt);
        assert_eq!(rs, rs0);
        assert_eq!(rk, rk0);
        assert_eq!(
            out.iter().map(|r| r.id).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6]
        );
        assert!(Preset::Small.matches(&out, &nrk, &prefs));
        assert!(!Preset::Best.matches(&out, &nrk, &prefs));
    }

    #[test]
    fn custom_never_matches() {
        let prefs = Preferences::default();
        let rk = default_ranking(&prefs.resolution);
        assert!(!Preset::Custom.matches(&default_rules(), &rk, &prefs));
        assert!(Preset::Best.matches(&default_rules(), &rk, &prefs));
    }
}
