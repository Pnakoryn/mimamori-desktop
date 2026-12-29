//! The erengy/anime-relations rule file: parses the rules and redirects continuous or
//! absolute episode numbers to the right AniList entry. Ported from mimamori's
//! `internal/relations` (`relations.go`, and `Embedded` from `fetch.go`).
//!
//! Redirection uses the AniList column of each rule; rules whose AniList ID is unknown
//! ("?") on either side are skipped. The MyAnimeList and Kitsu columns name the same
//! entries, so every side of a rule is also a cross reference between the three sites
//! ([`Table::refs`]), one of the sources of the cross-provider ID mapping.

#![allow(clippy::doc_markdown)] // site names: AniList, MyAnimeList

use std::collections::{HashMap, HashSet};
use std::fmt;

/// The content of the `::meta` section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Meta {
    pub version: String,
    pub last_modified: String,
}

/// An inclusive episode range. `open` means the range has no upper bound ("13-?"); `end`
/// is then 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Range {
    pub start: u32,
    pub end: u32,
    pub open: bool,
}

impl Range {
    /// Whether `ep` lies inside the range.
    #[must_use]
    pub fn contains(&self, ep: u32) -> bool {
        ep >= self.start && (self.open || ep <= self.end)
    }
}

/// Redirects episodes `src` of AniList entry `src_id` to episodes `dst` of `dst_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub src_id: u32,
    pub dst_id: u32,
    pub src: Range,
    pub dst: Range,
    /// The source's title from the "# Source -> Destination" comment above the rule, ""
    /// when there is none.
    pub src_title: String,
}

/// One entry as a rule side names it: its MyAnimeList, Kitsu and AniList IDs, 0 when
/// unknown ("?").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Ref {
    pub mal: u32,
    pub kitsu: u32,
    pub anilist: u32,
}

impl Ref {
    fn known(&self) -> usize {
        [self.mal, self.kitsu, self.anilist]
            .iter()
            .filter(|&&v| v > 0)
            .count()
    }
}

/// A redirection into an entry, found by [`Table::sources_into`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    /// The entry whose numbering the episode is in; it may be untracked.
    pub src_id: u32,
    /// The source's title from the rule's comment, "" when unknown.
    pub src_title: String,
    /// The episode in the destination's own numbering.
    pub episode: u32,
}

/// Every malformed line of a rejected file, one message per line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    errors: Vec<String>,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.errors.join("\n"))
    }
}

impl std::error::Error for ParseError {}

/// A parsed rule set. It is immutable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Table {
    pub meta: Meta,
    refs: Vec<Ref>,
    rules: Vec<Rule>,
    /// Source AniList ID -> indices into `rules`, in file order.
    index: HashMap<u32, Vec<usize>>,
    /// Destination AniList ID -> indices of rules from other entries.
    into: HashMap<u32, Vec<usize>>,
}

impl Table {
    /// Reads an anime-relations file. Every malformed line is collected; any error
    /// rejects the whole file.
    ///
    /// # Errors
    /// A [`ParseError`] listing every bad line.
    pub fn parse(text: &str) -> Result<Table, ParseError> {
        let mut t = Table::default();
        let mut seen_ref = HashSet::new();
        let mut errors = Vec::new();
        let (mut section, mut comment) = (String::new(), String::new());
        for (i, raw) in text.lines().enumerate() {
            let n = i + 1;
            let line = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim();
            if line.is_empty() {
                comment.clear();
                continue;
            }
            if let Some(c) = line.strip_prefix('#') {
                c.trim().clone_into(&mut comment);
                continue;
            }
            if line.starts_with("::") {
                line.clone_into(&mut section);
                continue;
            }
            let Some(body) = line.strip_prefix("- ") else {
                errors.push(format!("relations: line {n}: unexpected {line:?}"));
                continue;
            };
            let body = body.trim();
            match section.as_str() {
                "::meta" => {
                    let Some((k, v)) = body.split_once(':') else {
                        errors.push(format!("relations: line {n}: bad meta {body:?}"));
                        continue;
                    };
                    match k.trim() {
                        "version" => v.trim().clone_into(&mut t.meta.version),
                        "last_modified" => v.trim().clone_into(&mut t.meta.last_modified),
                        _ => {}
                    }
                }
                "::rules" => match parse_rule(body) {
                    Err(e) => errors.push(format!("relations: line {n}: {e}")),
                    Ok((rules, refs)) => {
                        for r in refs {
                            if r.known() >= 2 && seen_ref.insert(r) {
                                t.refs.push(r);
                            }
                        }
                        let (src, dst) = comment_titles(&comment);
                        for (k, mut rule) in rules.into_iter().enumerate() {
                            // The "!" self-redirect starts at the destination.
                            rule.src_title = if k > 0 { dst.clone() } else { src.clone() };
                            let at = t.rules.len();
                            t.index.entry(rule.src_id).or_default().push(at);
                            if rule.src_id != rule.dst_id {
                                t.into.entry(rule.dst_id).or_default().push(at);
                            }
                            t.rules.push(rule);
                        }
                    }
                },
                _ => errors.push(format!(
                    "relations: line {n}: entry outside a known section"
                )),
            }
        }
        if errors.is_empty() {
            Ok(t)
        } else {
            Err(ParseError { errors })
        }
    }

    /// Parses the snapshot embedded from `testdata/shared/relations`, the offline
    /// fallback.
    ///
    /// # Errors
    /// A [`ParseError`] if the snapshot is malformed.
    pub fn embedded() -> Result<Table, ParseError> {
        Table::parse(include_str!(
            "../../../../testdata/shared/relations/anime-relations.txt"
        ))
    }

    /// The number of AniList rules.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Whether the table has no AniList rule.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// The AniList rules, in file order. The implicit self-redirect rules created by "!"
    /// directly follow the rule that made them.
    #[must_use]
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// The entries the rules name with at least two IDs, each once, in file order: cross
    /// references between MyAnimeList, Kitsu and AniList.
    #[must_use]
    pub fn refs(&self) -> &[Ref] {
        &self.refs
    }

    /// Index of the first rule (file order) that applies to `episode` of `id`.
    fn first(&self, id: u32, episode: u32) -> Option<usize> {
        self.index
            .get(&id)?
            .iter()
            .copied()
            .find(|&i| self.rules[i].src.contains(episode))
    }

    /// Maps episode `episode` of AniList entry `anilist_id` to the entry and episode it
    /// belongs to. The first matching rule in file order wins; `None` when no rule
    /// applies. A self-redirect rule ("!") returns the same entry and episode.
    #[must_use]
    pub fn redirect(&self, anilist_id: u32, episode: u32) -> Option<(u32, u32)> {
        let r = &self.rules[self.first(anilist_id, episode)?];
        // The number comes from a file name: an absurd one must not wrap.
        let dst = r.dst.start.saturating_add(episode - r.src.start);
        let dst = if r.dst.open { dst } else { dst.min(r.dst.end) };
        Some((r.dst_id, dst))
    }

    /// [`Table::redirect`] in reverse, for a name already known to belong to `dest_id`
    /// whose episode is in another entry's numbering ("Re:Zero - 80" in the folder of
    /// the 4th season, with the first season untracked): every source entry that
    /// redirects `episode` to `dest_id`, with the episode it lands on. For each source
    /// the rule `redirect` would pick decides, so a source whose first matching rule
    /// leads elsewhere is left out. Rules that renumber an entry onto itself are left
    /// out too: `redirect` already applies them.
    #[must_use]
    pub fn sources_into(&self, dest_id: u32, episode: u32) -> Vec<Hop> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for &i in self.into.get(&dest_id).map_or(&[][..], Vec::as_slice) {
            let r = &self.rules[i];
            if seen.contains(&r.src_id) || !r.src.contains(episode) {
                continue;
            }
            seen.insert(r.src_id);
            if let Some((d, ep)) = self.redirect(r.src_id, episode)
                && d == dest_id
            {
                let first = self.first(r.src_id, episode).map(|k| &self.rules[k]);
                out.push(Hop {
                    src_id: r.src_id,
                    src_title: first.map_or_else(String::new, |f| f.src_title.clone()),
                    episode: ep,
                });
            }
        }
        out
    }
}

/// Reads the titles of a "# Source -> Destination" rule comment. A destination starting
/// with "~" repeats the source title ("~ 2nd Season"). Both are "" when the comment has
/// another shape.
fn comment_titles(c: &str) -> (String, String) {
    let Some((s, d)) = c.split_once(" -> ") else {
        return (String::new(), String::new());
    };
    let (s, d) = (s.trim(), d.trim());
    if s.is_empty() || d.is_empty() {
        return (String::new(), String::new());
    }
    let d = d.strip_prefix('~').map_or_else(
        || d.to_owned(),
        |rest| format!("{s}{rest}").trim().to_owned(),
    );
    (s.to_owned(), d)
}

type ParsedRule = (Vec<Rule>, Vec<Ref>);

/// Parses "ids:range -> ids:range[!]". It returns no rules for rules without a usable
/// AniList ID, and two rules when "!" is present; refs are both sides' IDs.
fn parse_rule(s: &str) -> Result<ParsedRule, String> {
    let Some((left, right)) = s.split_once("->") else {
        return Err(format!("missing \"->\" in {s:?}"));
    };
    let right = right.trim();
    let self_redirect = right.ends_with('!');
    let right = right.strip_suffix('!').unwrap_or(right);

    let (src, src_range) =
        parse_side(left, Ref::default(), Range::default()).map_err(|e| format!("source: {e}"))?;
    let (dst, dst_range) =
        parse_side(right, src, src_range).map_err(|e| format!("destination: {e}"))?;
    let refs = vec![src, dst];
    if src.anilist == 0 || dst.anilist == 0 {
        return Ok((Vec::new(), refs));
    }
    let mut rules = vec![Rule {
        src_id: src.anilist,
        dst_id: dst.anilist,
        src: src_range,
        dst: dst_range,
        src_title: String::new(),
    }];
    if self_redirect {
        rules.push(Rule {
            src_id: dst.anilist,
            dst_id: dst.anilist,
            src: dst_range,
            dst: dst_range,
            src_title: String::new(),
        });
    }
    Ok((rules, refs))
}

/// Parses "mal|kitsu|anilist:range" (0 for an unknown ID). For the destination, "~"
/// repeats the source's value.
fn parse_side(s: &str, src: Ref, src_range: Range) -> Result<(Ref, Range), String> {
    let Some((ids, rng)) = s.trim().split_once(':') else {
        return Err(format!("missing ':' in {s:?}"));
    };
    let cols: Vec<&str> = ids.split('|').collect();
    if cols.len() != 3 {
        return Err(format!("want 3 ID columns, got {} in {ids:?}", cols.len()));
    }
    let mut out = [0u32; 3];
    let names = ["MyAnimeList", "Kitsu", "AniList"];
    let from_src = [src.mal, src.kitsu, src.anilist];
    for i in 0..3 {
        out[i] = match cols[i].trim() {
            "?" => 0,
            "~" => from_src[i],
            col => match col.parse::<u32>() {
                Ok(v) if v > 0 => v,
                _ => return Err(format!("bad {} ID {col:?}", names[i])),
            },
        };
    }
    let ref_ = Ref {
        mal: out[0],
        kitsu: out[1],
        anilist: out[2],
    };
    let rng = rng.trim();
    if rng == "~" {
        return Ok((ref_, src_range));
    }
    parse_range(rng).map(|r| (ref_, r))
}

fn parse_range(s: &str) -> Result<Range, String> {
    let (lo, hi) = match s.split_once('-') {
        Some((lo, hi)) => (lo, Some(hi)),
        None => (s, None),
    };
    let start: u32 = lo.parse().map_err(|_| format!("bad episode {s:?}"))?;
    match hi {
        None => Ok(Range {
            start,
            end: start,
            open: false,
        }),
        Some("?") => Ok(Range {
            start,
            end: 0,
            open: true,
        }),
        Some(hi) => match hi.parse::<u32>() {
            Ok(end) if end >= start => Ok(Range {
                start,
                end,
                open: false,
            }),
            _ => Err(format!("bad episode range {s:?}")),
        },
    }
}
