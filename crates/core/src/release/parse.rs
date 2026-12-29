//! The release parser: `parse` reads a name into an [`Info`].
//!
//! The pipeline:
//!  1. Clean up: unify spaces, strip a file extension, turn `.`/`_` word separators into spaces.
//!  2. Tokenize into bracketed groups, words and stand-alone separators.
//!  3. Take the group: the leading `[...]`, else a scene `-GROUP` suffix or a trailing `[GROUP]`.
//!  4. Split the rest into sections at `|` and the first section into segments at `/`.
//!     The first section holds the release; later ones are aliases. A segment written in
//!     CJK script is passed over for the title when a Latin-script one follows.
//!  5. The title is the run of words up to the first marker, keyword, bracket or separator
//!     that does not continue it (`Title - Subtitle - 02` keeps `- Subtitle`).
//!  6. The words and brackets after the title are scanned in order. The first episode
//!     marker wins: `SxxEyy`, `Episode N`, `EPnn`, `第N话`, `- 12`, a bracketed range, a range
//!     after a season marker. Season, part, version, year and type come from the same scan.
//!  7. Only when nothing marked an episode does a number at the end of the title count,
//!     and then only if what follows it looks like release tags (`Bleach TYBW 41 (Web
//!     1080p)`), so `Steins;Gate 0`, `Mob Psycho 100 S2` and `Elf 17 (1987)` keep it.
//!  8. Derived fields: type from S00 and `.5` episodes, batch from ranges, keywords and packs.

use super::brackets::{BClass, classify_bracket, is_tech_item};
use super::keywords::{
    Kw, cinema_tag, is_dub_prefix, keyword, resolution, source_of, type_keyword,
};
use super::numbers::{
    atoi, leading_digits, parse_cjk_marker, parse_cjk_number, parse_episodes, parse_ordinal,
    parse_prefixed_episode, parse_roman, parse_se, parse_season_token, scan_version,
    skip_range_sep, year_of,
};
use super::tokenize::{
    TokKind, Token, clean_space, closer, core, has_cjk, has_latin, normalize_separators, tokenize,
};
use super::{Episodes, Info, Kind, Source};

/// Caps the input. Real names stay well under 300 bytes; the cap keeps the look-ahead in the
/// title rules cheap on hostile input.
const MAX_NAME_LEN: usize = 1024;

const EXTENSIONS: [&str; 12] = [
    "mkv", "mp4", "avi", "m4v", "webm", "wmv", "flv", "mov", "ogm", "m2ts", "rmvb", "ts",
];

/// Reads a release name. It never fails: whatever it cannot find stays empty. Names longer
/// than 1 KiB are cut to that length first.
#[must_use]
pub fn parse(name: &str) -> Info {
    let mut p = Parser::default();
    p.run(name);
    p.info.media(name);
    p.info
}

#[derive(Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors the Go parser's state"
)]
struct Parser {
    info: Info,

    title: Vec<String>,
    /// The token right after the primary title run.
    follower: Option<Token>,
    alts: Vec<String>,

    season_set: bool,
    /// Inside a bracket that lists several seasons.
    no_season: bool,
    type_rank: u8,
    /// An S00 marker: a special.
    s00: bool,
    /// A free-text `+` was seen: what follows is an add-on (`+ OVA`, `+ SPs 01-06`).
    plus: bool,
    /// A technical bracket closed the release part: later free text is an alias.
    tail: bool,
    /// A technical word was seen in free text: later bare numbers are not episodes.
    tech_seen: bool,
    in_bracket: bool,
    /// Parsing the first section, where a year in the title run counts.
    in_primary: bool,
    batch_word: bool,
    alt_movie: bool,
    /// A later `|` section has an `SxxEyy` marker.
    strong_late: bool,
}

fn classify(s: &str) -> BClass {
    classify_bracket(s, is_marker)
}

impl Parser {
    fn run(&mut self, name: &str) {
        let name = &name[..name.floor_char_boundary(MAX_NAME_LEN)];
        let mut s = clean_space(name);
        if let Some(i) = s.rfind('.')
            && i > 0
            && s.len() - i <= 5
        {
            let ext = s[i + 1..].to_lowercase();
            if EXTENSIONS.contains(&ext.as_str()) {
                self.info.extension = ext;
                s = s[..i].trim().to_owned();
            }
        }
        let s = normalize_separators(&s);
        let toks = tokenize(&s);
        let toks = self.take_group(toks);
        self.scan_batch_words(&toks);
        let toks = self.skip_leading(&toks);

        let sections = split_sep(&toks, "|");
        self.in_primary = true;
        self.primary(&sections[0]);
        self.in_primary = false;
        for sec in &sections[1..] {
            for t in sec {
                if t.kind == TokKind::Word && parse_se(core(&t.text)).is_some() {
                    self.strong_late = true;
                }
            }
        }
        self.trailing_number();
        for sec in &sections[1..] {
            self.secondary(sec);
        }
        self.finish();
    }

    /// Removes and records the release group.
    fn take_group(&mut self, mut toks: Vec<Token>) -> Vec<Token> {
        let Some(first) = toks.first() else {
            return toks;
        };
        if first.kind == TokKind::Bracket && (first.open == '[' || first.open == '【') {
            let c = classify(&first.text);
            if c != BClass::Checksum && c != BClass::Resolution {
                self.info.group.clone_from(&first.text);
                toks.remove(0);
                return toks;
            }
        }
        // Scene style: the last word of the first section, followed only by brackets,
        // ends in "-GROUP" after a codec ("H.264-VARYG", "x265-iAHD") or is "-GROUP" itself.
        let end = toks
            .iter()
            .position(|t| t.is_sep("|"))
            .unwrap_or(toks.len());
        for i in (0..end).rev() {
            let t = &toks[i];
            if t.kind == TokKind::Bracket {
                continue;
            }
            if t.kind != TokKind::Word {
                break;
            }
            let Some(dash) = t.text.rfind('-') else { break };
            if dash == t.text.len() - 1 {
                break;
            }
            let (prefix, group) = (t.text[..dash].to_owned(), &t.text[dash + 1..]);
            if !is_group_name(group) || (!prefix.is_empty() && !is_codec(&prefix)) {
                break;
            }
            group.clone_into(&mut self.info.group);
            if prefix.is_empty() {
                toks.remove(i);
            } else {
                toks[i].text = prefix;
            }
            return toks;
        }
        // A single-word group in a trailing bracket: "... Dual Kira [SEV]".
        if let Some(t) = toks.last()
            && t.kind == TokKind::Bracket
            && t.open == '['
            && is_group_name(&t.text)
            && keyword(&t.text) == Kw::None
            && classify(&t.text) == BClass::Text
        {
            self.info.group.clone_from(&t.text);
            toks.pop();
        }
        toks
    }

    /// Looks for batch keywords anywhere outside the group.
    fn scan_batch_words(&mut self, toks: &[Token]) {
        for t in toks {
            if t.text.contains("全集") {
                self.batch_word = true;
            }
            if t.text.split(|r: char| !r.is_ascii_alphabetic()).any(|w| {
                matches!(
                    w.to_lowercase().as_str(),
                    "batch" | "complete" | "collection" | "pack"
                )
            }) {
                self.batch_word = true;
                return;
            }
        }
    }

    /// Drops separators and tag brackets in front of the title, recording what they say
    /// (`[Shridhuu][1080p] Title`, `(2020) Title`, `(OVA) Title`, `- Title`).
    fn skip_leading(&mut self, toks: &[Token]) -> Vec<Token> {
        let mut start = 0;
        while start < toks.len() {
            let t = &toks[start];
            if t.is_dash() || (t.kind == TokKind::Word && is_decoration(&t.text)) {
                start += 1; // "【喵萌奶茶屋】★01月新番★[Title]"
                continue;
            }
            if t.kind != TokKind::Bracket {
                break;
            }
            let c = classify(&t.text);
            if matches!(
                c,
                BClass::Empty
                    | BClass::Checksum
                    | BClass::Year
                    | BClass::Version
                    | BClass::Type
                    | BClass::Tech
                    | BClass::Lang
                    | BClass::Resolution
            ) {
                self.bracket(t, c, true, true);
                start += 1;
                continue;
            }
            break; // Other brackets end the leading run.
        }
        let mut toks = toks[start..].to_vec();
        if toks.first().is_none_or(|t| t.kind != TokKind::Bracket) {
            return toks;
        }
        // The title itself is bracketed. Followed by free text, the brackets belong to the
        // title ("[Oshi no Ko] 3rd Season"); otherwise everything is bracketed and the
        // content is the title ("[DBD-Raws][彗星路西法/Comet Lucifer][01-12TV]").
        let t = toks[0].clone();
        if toks.len() > 1 && toks[1].kind == TokKind::Word {
            let close = closer(t.open).unwrap_or(' ');
            toks[0] = Token {
                kind: TokKind::Word,
                text: format!("{}{}{}", t.open, t.text, close),
                open: '\0',
            };
            return toks;
        }
        let mut inner = tokenize(&t.text.replace('/', " / "));
        inner.extend(toks.drain(1..));
        inner
    }

    /// Parses the first `|` section: the title and everything about the release.
    fn primary(&mut self, sec: &[Token]) {
        let segs = split_sep(sec, "/");
        let mut pick = 0;
        if has_cjk(&words_text(&segs[0])) {
            for (i, seg) in segs.iter().enumerate().skip(1) {
                let s = words_text(seg);
                if has_latin(&s) && !has_cjk(&s) {
                    pick = i;
                    break;
                }
            }
        }
        for (i, seg) in segs.iter().enumerate() {
            if i < pick {
                let t = self.title_run(seg).0;
                self.add_alt(&t.join(" "));
                continue;
            }
            let (title, rest) = self.title_run(seg);
            if i == pick {
                self.title = title;
                self.follower = rest.first().cloned();
            } else {
                self.add_alt(&title.join(" "));
            }
            self.scan(rest, true);
        }
    }

    /// Takes the title from the front of `seg` and returns the remaining tokens.
    fn title_run<'a>(&mut self, seg: &'a [Token]) -> (Vec<String>, &'a [Token]) {
        let mut title: Vec<String> = Vec::new();
        for (i, t) in seg.iter().enumerate() {
            match t.kind {
                TokKind::Bracket => {
                    // SubsPlease and others treat "(The Final Season)" as part of the title.
                    if !title.is_empty() && t.open == '(' && contains_fold(&t.text, "final season")
                    {
                        title.push(format!("({})", t.text));
                        continue;
                    }
                    return (title, &seg[i..]);
                }
                TokKind::Sep => {
                    if !t.is_dash() && !t.is_tilde() {
                        return (title, &seg[i..]);
                    }
                    if title.is_empty() {
                        continue;
                    }
                    if title.len() == 1 && is_dub_prefix(&title[0]) {
                        title.clear();
                        continue;
                    }
                    if i + 1 < seg.len()
                        && seg[i + 1].kind == TokKind::Word
                        && self.continues_title(seg, i + 1)
                    {
                        title.push(t.text.clone());
                        continue;
                    }
                    return (title, &seg[i..]);
                }
                TokKind::Word => {
                    if self.stops_title(seg, i, title.len()) {
                        return (title, &seg[i..]);
                    }
                    title.push(t.text.clone());
                }
            }
        }
        (title, &[])
    }

    /// Reports whether the word after a ` - ` or ` ~ ` is more title. A number is the
    /// episode, unless it reads as the start of a subtitle: no leading zero and followed by
    /// a title word (`Fairy Tail - 100 Years Quest - 25`).
    fn continues_title(&mut self, seg: &[Token], j: usize) -> bool {
        let c = core(&seg[j].text);
        if is_numberish(c) {
            if c.starts_with('0')
                || !is_all_digits(c)
                || j + 1 >= seg.len()
                || seg[j + 1].kind != TokKind::Word
            {
                return false;
            }
            return !is_numberish(core(&seg[j + 1].text)) && !self.stops_title(seg, j + 1, 2);
        }
        !self.stops_title(seg, j, 1)
    }

    /// Reports whether the word at `i` ends the title: a marker, a technical keyword, a
    /// release type, or a year followed by tags.
    fn stops_title(&mut self, seg: &[Token], i: usize, n: usize) -> bool {
        let w = &seg[i].text;
        let c = core(w);
        if c.is_empty() {
            return false;
        }
        if is_marker(seg, i) {
            return true;
        }
        let next = next_word(seg, i).map(|(_, c)| c);
        if let Some(typ) = type_keyword(c) {
            let prev_dash = i > 0 && seg[i - 1].is_dash();
            if typ == Kind::Ova || typ == Kind::Ona {
                return true;
            }
            if c.eq_ignore_ascii_case("special") {
                return prev_dash || ends_run(seg, i + 1) || next.is_some_and(is_numberish);
            }
            if c.eq_ignore_ascii_case("recap") {
                return prev_dash
                    || ends_run(seg, i + 1)
                    || next.is_some_and(|x| x.eq_ignore_ascii_case("part"));
            }
            if typ == Kind::Movie {
                if prev_dash {
                    return true;
                }
                if let Some(nx) = next
                    && is_numberish(nx)
                    && year_of(nx) == 0
                {
                    let raw = &seg[i + 1].text;
                    return !raw.ends_with(':')
                        && (ends_run(seg, i + 2) || self.stops_title(seg, i + 2, n + 2));
                }
                return false;
            }
            return true; // Specials, SP, SPs
        }
        if keyword(w) != Kw::None {
            return true;
        }
        if n > 0 && year_of(c) > 0 && (ends_run(seg, i + 1) || self.stops_title(seg, i + 1, n + 1))
        {
            if self.in_primary {
                self.set_year(year_of(c));
            }
            return true;
        }
        false
    }

    /// Reads markers, tags and numbers from the tokens after a title. `primary` is false for
    /// alias sections, where only release-wide facts (resolution, checksum, ...) count.
    fn scan(&mut self, toks: &[Token], primary: bool) {
        let mut i = 0;
        while i < toks.len() {
            let t = &toks[i];
            match t.kind {
                TokKind::Bracket => self.bracket(t, classify(&t.text), primary, false),
                TokKind::Sep => {
                    if t.is_sep("+") && primary {
                        self.plus = true;
                    }
                    if t.is_dash() && primary && !self.plus && self.info.episodes.is_none() {
                        if let Some(j) = self.episode_at(toks, i + 1) {
                            i = j;
                        } else if self.info.episode_title.is_empty()
                            && !self.tail
                            && !self.in_bracket
                        {
                            // The words are still scanned below; only their text is kept here.
                            self.info.episode_title = self.title_run(&toks[i..]).0.join(" ");
                        }
                    }
                }
                TokKind::Word => i = self.word(toks, i, primary),
            }
            i += 1;
        }
    }

    /// Reads `12`, `12v2`, `01-12` or `01 ~ 13` starting at token `i`; returns the index of
    /// the last token read.
    fn episode_at(&mut self, toks: &[Token], i: usize) -> Option<usize> {
        let t = toks.get(i).filter(|t| t.kind == TokKind::Word)?;
        let (mut e, mut ver) = parse_episodes(core(&t.text), false)?;
        let mut last = i;
        if i + 2 < toks.len()
            && (toks[i + 1].is_tilde() || toks[i + 1].is_dash())
            && toks[i + 2].kind == TokKind::Word
            && e.is_single()
            && let Some((e2, v2)) = parse_episodes(core(&toks[i + 2].text), false)
            && e2.is_single()
            && e2.first > e.first
            && (toks[i + 1].is_tilde()
                || (i > 0 && core(&toks[i - 1].text).eq_ignore_ascii_case("episode")))
        {
            e.last = e2.first;
            ver = v2;
            last = i + 2;
        }
        self.set_episodes(e);
        self.set_version(ver);
        Some(last)
    }

    /// Handles the word at `i` and returns the index of the last token it consumed.
    #[allow(
        clippy::too_many_lines,
        clippy::float_cmp,
        clippy::many_single_char_names
    )]
    fn word(&mut self, toks: &[Token], i: usize, primary: bool) -> usize {
        let w = &toks[i].text;
        let c = core(w);
        let (v, rest) = scan_version(c);
        if v > 0 && rest.is_empty() {
            self.set_version(v);
            return i;
        }
        let k = keyword(w);
        if k != Kw::None {
            self.tech(w, k);
            if !self.in_bracket && matches!(k, Kw::Video | Kw::Audio | Kw::Source) {
                self.tech_seen = true;
            }
            return i;
        }
        if !primary || self.plus {
            return i;
        }
        if self.tail && !self.in_bracket {
            // After the release tags: an alias ("[Batch] Kage no Jitsuryokusha ni Naritakute!")
            // or a repeated episode marker ("{Corrected Names} Episode 02").
            if self.info.episodes.is_none() && is_marker(toks, i) {
                return self.marker(toks, i);
            }
            let (title, rest) = self.title_run(&toks[i..]);
            if title.is_empty() {
                return i;
            }
            self.add_alt(&title.join(" "));
            return toks.len() - rest.len() - 1;
        }
        if is_marker(toks, i) {
            return self.marker(toks, i);
        }
        let next = next_word(toks, i).map_or("", |(_, c)| c);
        if let Some(typ) = type_keyword(c) {
            if !self.no_season {
                // "(S1, S2, S2 OVA, S3)" lists a collection's contents
                self.set_type(typ);
            }
            if !next.is_empty()
                && is_numberish(next)
                && year_of(next) == 0
                && self.info.episodes.is_none()
            {
                self.episode_at(toks, i + 1);
                return i + 1;
            }
            return i;
        }
        if c == "第"
            && i + 2 < toks.len()
            && toks[i + 2].kind == TokKind::Word
            && let Some(n) = parse_cjk_number(next)
            && matches!(core(&toks[i + 2].text), "话" | "話" | "集")
        {
            let n = f64::from(n);
            self.set_episodes(Episodes { first: n, last: n });
            return i + 2;
        }
        // A bare number after the title and before the tags: "Fate Zero S2 14-25",
        // "Occultic;Nine ~ Batch 01-12", "Sonic X (JPN) 01-78".
        if self.info.episodes.is_none() && !self.tech_seen && !self.in_bracket {
            let y = year_of(c);
            if y > 0 {
                self.set_year(y);
                return i;
            }
            if let Some((e, _)) = parse_episodes(c, false)
                && e.first == e.first.trunc()
            {
                return self.episode_at(toks, i).unwrap_or(i);
            }
        }
        i
    }

    /// Handles a season, episode, part or volume marker at `i` (`is_marker` is true).
    fn marker(&mut self, toks: &[Token], i: usize) -> usize {
        let c = core(&toks[i].text);
        let tail = self.tail && !self.in_bracket;
        if let Some((season, e, ver)) = parse_se(c) {
            if !tail {
                self.set_season(season);
            }
            self.set_episodes(e);
            self.set_version(ver);
            return i;
        }
        if tail {
            // Only episode markers count after the tags.
            let next = next_word(toks, i).map_or("", |(_, c)| c);
            if let Some((e, ver)) = parse_prefixed_episode(c) {
                self.set_episodes(e);
                self.set_version(ver);
            } else if c.eq_ignore_ascii_case("episode")
                && let Some((e, _)) = parse_episodes(next, false)
            {
                self.set_episodes(e);
                return i + 1;
            }
            return i;
        }
        if let Some((s, ver, is_range)) = parse_season_token(c) {
            if !is_range || !self.in_bracket {
                self.set_season(s);
            }
            self.set_version(ver);
            // Scene "S04.P2" puts the part right after the season.
            if let Some((_, n)) = next_word(toks, i)
                && let [b'P' | b'p', d] = n.as_bytes()
                && d.is_ascii_digit()
            {
                self.set_part(u32::from(d - b'0'));
                return i + 1;
            }
            return i;
        }
        if let Some((e, ver)) = parse_prefixed_episode(c) {
            self.set_episodes(e);
            self.set_version(ver);
            return i;
        }
        if let Some((n, is_season)) = parse_cjk_marker(c) {
            if is_season {
                self.set_season(n);
            } else {
                let n = f64::from(n);
                self.set_episodes(Episodes { first: n, last: n });
            }
            return i;
        }
        let (v, rest) = scan_version(c);
        if v > 0 && rest.is_empty() {
            self.set_version(v);
            return i;
        }
        let (raw, next) = next_word(toks, i).unwrap_or(("", ""));
        match c.to_lowercase().as_str() {
            "season" => {
                let (n, ver) = season_number(next).unwrap_or((0, 0));
                self.set_season(n);
                self.set_version(ver);
                return i + 1;
            }
            "episode" | "ep" => {
                if self.info.episodes.is_none() {
                    return self.episode_at(toks, i + 1).unwrap_or(i + 1);
                }
                return i + 1;
            }
            "volume" | "vol" => return i + 1,
            _ => {}
        }
        if is_part_word(c) {
            let n = part_value(c, raw, next).unwrap_or(0);
            self.set_part(n);
            return i + 1;
        }
        if let Some(n) = parse_ordinal(c) {
            self.set_season(n);
            return i + 1;
        }
        i
    }

    /// Handles a bracketed group after (or before) the title.
    fn bracket(&mut self, t: &Token, c: BClass, primary: bool, leading: bool) {
        match c {
            BClass::Checksum => {
                if self.info.checksum.is_empty() {
                    self.info.checksum = t.text.to_uppercase();
                }
            }
            BClass::Year => {
                if primary && !self.in_bracket {
                    self.set_year(year_of(&t.text));
                }
            }
            BClass::Version => {
                self.set_version(scan_version(&t.text).0);
            }
            BClass::Resolution => {
                if self.info.resolution == 0 {
                    self.info.resolution = super::keywords::is_bracket_resolution(&t.text);
                }
            }
            BClass::Type => {
                let words: Vec<&str> = t.text.split_whitespace().collect();
                let typ = type_keyword(words[0]).unwrap_or_default();
                self.set_type(typ);
                if words.len() == 2
                    && self.info.episodes.is_none()
                    && !self.plus
                    && let Some((e, _)) = parse_episodes(words[1], false)
                {
                    self.set_episodes(e);
                }
            }
            BClass::Episodes => {
                if primary
                    && self.info.episodes.is_none()
                    && !self.plus
                    && let Some((e, ver)) = parse_episodes(&t.text, true)
                {
                    self.set_episodes(e);
                    self.set_version(ver);
                }
            }
            BClass::Meta => self.sub(&t.text, primary, true),
            BClass::Tech => {
                self.sub(&t.text, false, false);
                if primary && !leading && !self.in_bracket {
                    self.tail = true;
                }
            }
            BClass::Text => self.text_bracket(&t.text, primary),
            // Other classes carry nothing to record.
            _ => {}
        }
    }

    /// Scans the inside of a bracket. Meta brackets (`(Season 2 pt. 2)`, `(S1 Complete)`)
    /// carry markers; their `+` is local (`(Season 4 Part 03+04)`).
    fn sub(&mut self, inner: &str, primary: bool, meta: bool) {
        let toks = tokenize(inner);
        let (saved_plus, saved_in, saved_no_season) = (self.plus, self.in_bracket, self.no_season);
        self.plus = false;
        self.in_bracket = true;
        if meta {
            // "(S1, S2, S2 OVA, S3)", "[S1-S4+OVA]": a list of seasons is a collection.
            let mut n = 0;
            for t in &toks {
                if t.kind == TokKind::Word {
                    if let Some((_, _, is_range)) = parse_season_token(core(&t.text)) {
                        n += 1;
                        if is_range {
                            n += 1;
                        }
                    }
                } else if t.is_sep("+") && n > 0 {
                    n += 1; // "S01+02+03"
                }
            }
            self.no_season = n > 1;
        }
        self.scan(&toks, primary && meta);
        self.plus = saved_plus;
        self.in_bracket = saved_in;
        self.no_season = saved_no_season;
    }

    /// Handles a bracket of free text: alternative titles, possibly mixed with tags
    /// (`(Ore dake Level Up na Ken, Dual-Audio, Multi-Subs)`).
    fn text_bracket(&mut self, inner: &str, primary: bool) {
        let mut run: Vec<&str> = Vec::new();
        for part in inner.split([',', ';', '|']) {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if is_tech_item(part) {
                self.flush_run(&mut run, primary);
                self.sub(part, false, false);
                continue;
            }
            run.push(part);
        }
        self.flush_run(&mut run, primary);
    }

    fn flush_run(&mut self, run: &mut Vec<&str>, primary: bool) {
        if run.is_empty() {
            return;
        }
        let item = run.join(", ");
        run.clear();
        let toks = tokenize(&item);
        self.note_movie(&toks);
        if !primary {
            return;
        }
        let t = self.title_run(&toks).0;
        self.add_alt(&t.join(" "));
    }

    /// Remembers `Movie` in an alias (`(Shin Gintama Movie: Yoshiwara Daienjou)`), unless it
    /// is an add-on after `+`.
    fn note_movie(&mut self, toks: &[Token]) {
        for t in toks {
            if t.is_sep("+") {
                return;
            }
            if t.kind == TokKind::Word && core(&t.text).eq_ignore_ascii_case("movie") {
                self.alt_movie = true;
                return;
            }
        }
    }

    /// Handles a later `|` section: aliases, plus an episode number when the first section
    /// had none, or an alternative episode number when it had one.
    fn secondary(&mut self, sec: &[Token]) {
        let unwrapped;
        let sec = if let [t] = sec
            && t.kind == TokKind::Bracket
            && classify(&t.text) == BClass::Text
        {
            unwrapped = tokenize(&t.text);
            &unwrapped[..]
        } else {
            sec
        };
        for seg in split_sep(sec, "/") {
            let (title, rest) = self.title_run(&seg);
            self.note_movie(&seg);
            self.add_alt(&title.join(" "));
            self.alt_episode(!title.is_empty(), rest);
            self.scan(rest, false);
        }
    }

    fn alt_episode(&mut self, has_title: bool, rest: &[Token]) {
        let Some(cur) = self.info.episodes else {
            if has_title
                && rest.len() >= 2
                && rest[0].is_dash()
                && rest[1].kind == TokKind::Word
                && let Some((s, _, false)) = parse_season_token(core(&rest[1].text))
            {
                self.set_season(s);
            }
            for t in rest {
                if t.kind != TokKind::Word {
                    continue;
                }
                if let Some((season, e, ver)) = parse_se(core(&t.text)) {
                    self.set_season(season);
                    self.set_episodes(e);
                    self.set_version(ver);
                    return;
                }
            }
            return;
        };
        if rest.len() < 2 || self.info.episode_alt != 0.0 || rest[1].kind != TokKind::Word {
            return;
        }
        let ok = if has_title {
            rest[0].is_dash()
        } else {
            rest[0].kind == TokKind::Word && core(&rest[0].text).eq_ignore_ascii_case("episode")
        };
        if !ok {
            return;
        }
        let Some((e, _)) = parse_episodes(core(&rest[1].text), false) else {
            return;
        };
        #[allow(clippy::float_cmp, reason = "compared as the Go code does")]
        if e.is_single() && e.first != cur.first {
            self.info.episode_alt = e.first;
        }
    }

    /// Decides whether a number at the end of the title is the episode.
    #[allow(clippy::float_cmp)]
    fn trailing_number(&mut self) {
        let n = self.title.len();
        if self.info.episodes.is_some() || n < 2 || self.strong_late {
            return;
        }
        let last = &self.title[n - 1];
        let Some((e, ver)) = parse_episodes(last, false) else {
            return;
        };
        if e.first != e.first.trunc() || e.last != e.last.trunc() {
            return;
        }
        if matches!(
            core(&self.title[n - 2]).to_lowercase().as_str(),
            "no" | "#" | "part" | "pt" | "vol" | "volume" | "cour" | "movie" | "season"
        ) {
            return;
        }
        if e.is_single() {
            if e.first == 0.0 || year_of(last) > 0 || !self.follower_is_tags() {
                return;
            }
        } else if let Some(f) = &self.follower {
            if f.kind == TokKind::Bracket && classify(&f.text) == BClass::Year {
                return;
            }
            if f.kind == TokKind::Word
                && (is_marker(std::slice::from_ref(f), 0) || year_of(core(&f.text)) > 0)
            {
                return;
            }
        }
        self.set_episodes(e);
        self.set_version(ver);
        self.title.pop();
    }

    /// Reports whether the title run ended at release tags (or at the end).
    fn follower_is_tags(&self) -> bool {
        let Some(f) = &self.follower else {
            return true;
        };
        match f.kind {
            TokKind::Bracket => matches!(
                classify(&f.text),
                BClass::Tech
                    | BClass::Checksum
                    | BClass::Lang
                    | BClass::Resolution
                    | BClass::Version
                    | BClass::Empty
            ),
            TokKind::Word => {
                let (v, rest) = scan_version(core(&f.text));
                if v > 0 && rest.is_empty() {
                    return true;
                }
                !matches!(keyword(&f.text), Kw::None | Kw::Lang)
            }
            // A separator follows: nothing to decide on.
            TokKind::Sep => false,
        }
    }

    fn set_episodes(&mut self, e: Episodes) {
        if self.info.episodes.is_none() {
            self.info.episodes = Some(e);
        }
    }

    fn set_version(&mut self, v: u32) {
        if v > 0 && self.info.version == 0 {
            self.info.version = v;
        }
    }

    fn set_season(&mut self, n: u32) {
        if self.no_season {
            return;
        }
        if n == 0 {
            self.s00 = true;
            return;
        }
        if !self.season_set {
            self.info.season = n;
            self.season_set = true;
        }
    }

    fn set_part(&mut self, n: u32) {
        if n > 0 && self.info.part == 0 {
            self.info.part = n;
        }
    }

    fn set_year(&mut self, y: u32) {
        if y > 0 && self.info.year == 0 {
            self.info.year = y;
        }
    }

    fn set_type(&mut self, t: Kind) {
        let r = match t {
            Kind::Tv => 0,
            Kind::Special => 1,
            Kind::Movie | Kind::Ona => 2,
            Kind::Ova => 3,
        };
        if r > self.type_rank {
            self.info.kind = t;
            self.type_rank = r;
        }
    }

    fn tech(&mut self, w: &str, k: Kw) {
        let l = core(w).to_lowercase();
        let h = resolution(&l);
        if self.info.resolution == 0 && h > 0 {
            self.info.resolution = h;
        }
        if let Some(tag) = cinema_tag(w) {
            self.info.source = Source::Cinema;
            self.info.recording = tag;
        } else if self.info.source == Source::Unknown {
            self.info.source = source_of(w);
        }
        if k == Kw::Video && h == 0 {
            self.info.video_terms.push(core(w).to_owned());
        }
    }

    fn add_alt(&mut self, s: &str) {
        let s = trim_title(s);
        if s.is_empty() || self.alts.contains(&s) {
            return;
        }
        self.alts.push(s);
    }

    #[allow(clippy::float_cmp)]
    fn finish(&mut self) {
        self.info.title = trim_title(&self.title.join(" "));
        for w in &self.title.clone() {
            match core(w).to_lowercase().as_str() {
                "movie" | "gekijouban" => self.set_type(Kind::Movie),
                "special" => self.set_type(Kind::Special),
                _ => {}
            }
        }
        let alts = std::mem::take(&mut self.alts);
        let in_ = &mut self.info;
        in_.alt_titles = alts.into_iter().filter(|a| *a != in_.title).collect();
        if in_.title.is_empty() && !in_.alt_titles.is_empty() {
            in_.title = in_.alt_titles.remove(0);
        }
        if self.s00 {
            self.info.s00 = true;
            self.set_type(Kind::Special);
        }
        if self
            .info
            .episodes
            .is_some_and(|e| e.first != e.first.trunc())
        {
            self.set_type(Kind::Special);
        }
        let in_ = &mut self.info;
        if self.alt_movie && in_.kind == Kind::Tv && in_.episodes.is_none() && in_.season == 0 {
            self.set_type(Kind::Movie);
        }
        let in_ = &mut self.info;
        in_.is_batch = match in_.episodes {
            Some(e) if e.is_single() => false,
            Some(e) => e.last - e.first >= 2.0 || self.batch_word,
            None => {
                let pack = in_.extension.is_empty()
                    && in_.checksum.is_empty()
                    && in_.kind != Kind::Movie
                    && (in_.year == 0 || in_.season > 0 || in_.part > 0);
                self.batch_word || pack
            }
        };
        if in_.version == 0 {
            in_.version = 1;
        }
    }
}

fn is_group_name(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 32 || !b[0].is_ascii_alphanumeric() || b[0].is_ascii_digit() {
        return false;
    }
    b.iter()
        .all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

fn is_codec(s: &str) -> bool {
    s == "264" || s == "265" || matches!(keyword(s), Kw::Video | Kw::Audio)
}

/// Reports a leading `★...★` banner used by Chinese groups.
fn is_decoration(w: &str) -> bool {
    w.starts_with('★') && w.ends_with('★') && w.len() > "★★".len()
}

fn split_sep(toks: &[Token], sep: &str) -> Vec<Vec<Token>> {
    toks.split(|t| t.is_sep(sep))
        .map(<[Token]>::to_vec)
        .collect()
}

fn words_text(toks: &[Token]) -> String {
    toks.iter()
        .filter(|t| t.kind == TokKind::Word)
        .map(|t| t.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && leading_digits(s) == s.len()
}

fn is_numberish(c: &str) -> bool {
    parse_episodes(c, false).is_some()
}

fn contains_fold(s: &str, sub: &str) -> bool {
    s.to_lowercase().contains(sub)
}

/// The raw text and core of the word after `i`, if the next token is a word.
fn next_word(toks: &[Token], i: usize) -> Option<(&str, &str)> {
    toks.get(i + 1)
        .filter(|t| t.kind == TokKind::Word)
        .map(|t| (t.text.as_str(), core(&t.text)))
}

/// Reports whether position `i` ends a phrase: end of tokens, a bracket or a separator.
fn ends_run(toks: &[Token], i: usize) -> bool {
    toks.get(i).is_none_or(|t| t.kind != TokKind::Word)
}

/// Reads the number after `Part`, `pt.` or `Cour`. Part numbers of 5 and up name the series
/// (`Lupin the Third Part 6`), as does `Part N:`.
fn part_value(word: &str, raw: &str, next: &str) -> Option<u32> {
    if raw.ends_with(':') {
        return None;
    }
    let n = parse_roman(next).or_else(|| {
        let d = leading_digits(next);
        (d != 0 && d <= 2 && d == next.len()).then(|| atoi(next))
    })?;
    if word.eq_ignore_ascii_case("part") && n >= 5 {
        return None;
    }
    (n > 0).then_some(n)
}

fn is_part_word(c: &str) -> bool {
    ["part", "pt", "cour"]
        .iter()
        .any(|p| c.eq_ignore_ascii_case(p))
}

/// Reads the number after `Season`: `2`, `01v3`, `4:`, `1-2` (first), `S1`, `II`.
fn season_number(c: &str) -> Option<(u32, u32)> {
    if let Some((s, v, _)) = parse_season_token(c) {
        return Some((s, v));
    }
    if let Some(n) = parse_roman(c)
        && c == c.to_uppercase()
    {
        return Some((n, 0));
    }
    let d = leading_digits(c);
    if d == 0 || d > 2 {
        return None;
    }
    let n = atoi(&c[..d]);
    let (ver, rest) = scan_version(&c[d..]);
    if rest.is_empty() {
        return Some((n, ver));
    }
    if let Some(r) = skip_range_sep(rest)
        && ver == 0
        && !r.is_empty()
        && leading_digits(r) == r.len()
    {
        return Some((n, 0));
    }
    None
}

/// Reports season, episode, part, volume and version markers at `i`.
fn is_marker(toks: &[Token], i: usize) -> bool {
    let c = core(&toks[i].text);
    if parse_se(c).is_some()
        || parse_season_token(c).is_some()
        || parse_prefixed_episode(c).is_some()
        || parse_cjk_marker(c).is_some()
    {
        return true;
    }
    let (v, rest) = scan_version(c);
    if v > 0 && rest.is_empty() {
        return true;
    }
    let Some((raw, next)) = next_word(toks, i) else {
        return false;
    };
    match c.to_lowercase().as_str() {
        "season" => return season_number(next).is_some(),
        "episode" | "ep" | "volume" | "vol" => return is_numberish(next),
        _ => {}
    }
    if is_part_word(c) {
        return part_value(c, raw, next).is_some();
    }
    parse_ordinal(c).is_some() && next.eq_ignore_ascii_case("season")
}

/// Removes separators and punctuation left at the ends of a title.
fn trim_title(s: &str) -> String {
    let mut s = s.trim();
    loop {
        let mut t = s.trim_end_matches([' ', ',', ';', ':']);
        for sep in [" -", " –", " —", " ~", " ～", " |", " /", " +"] {
            t = t.strip_suffix(sep).unwrap_or(t);
        }
        if t == s {
            break;
        }
        s = t;
    }
    if s == "-" || s == "~" {
        return String::new();
    }
    s.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::{Audio, Codec, Subs, parse_codec};

    fn episodes_of(i: &Info) -> Vec<f64> {
        match i.episodes {
            None => vec![],
            Some(e) if e.is_single() => vec![e.first],
            Some(e) => vec![e.first, e.last],
        }
    }

    #[derive(Default)]
    struct W {
        title: &'static str,
        group: &'static str,
        season: u32,
        part: u32,
        episodes: &'static [f64],
        version: u32,
        kind: Kind,
        year: u32,
        is_batch: bool,
    }

    // These names are not in the golden corpus. They check that the rules generalise beyond
    // the cases they were written against.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn parse_held_out() {
        let tests: Vec<(&str, W)> = vec![
            (
                "S02E01-The Devil Screams in Sasazuka [308D4707].mkv",
                W {
                    title: "",
                    season: 2,
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "S02E01-E02-Some Title [AB12CD34].mkv",
                W {
                    title: "",
                    season: 2,
                    episodes: &[1.0, 2.0],
                    ..W::default()
                },
            ),
            (
                "S02E13-My Dream Home [C9DE2770].mkv",
                W {
                    title: "",
                    season: 2,
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "Mushoku Tensei S02E13-My Dream Home [C9DE2770].mkv",
                W {
                    title: "Mushoku Tensei",
                    season: 2,
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Kimetsu no Yaiba - 05 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Kimetsu no Yaiba",
                    group: "SubsPlease",
                    episodes: &[5.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Spy x Family Season 2 - 12 [1080p][Multiple Subtitle][ABCD1234]",
                W {
                    title: "Spy x Family",
                    group: "Erai-raws",
                    season: 2,
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[HorribleSubs] Boku no Hero Academia - 88 [720p].mkv",
                W {
                    title: "Boku no Hero Academia",
                    group: "HorribleSubs",
                    episodes: &[88.0],
                    ..W::default()
                },
            ),
            (
                "[Judas] Vinland Saga (Season 2) [1080p][HEVC x265 10bit][Multi-Subs] (Batch)",
                W {
                    title: "Vinland Saga",
                    group: "Judas",
                    season: 2,
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[EMBER] Sono Bisque Doll wa Koi wo Suru S02E03 [1080p] [HEVC WEBRip] (My Dress-Up Darling Season 2)",
                W {
                    title: "Sono Bisque Doll wa Koi wo Suru",
                    group: "EMBER",
                    season: 2,
                    episodes: &[3.0],
                    ..W::default()
                },
            ),
            (
                "Frieren Beyond Journeys End S01E28 1080p CR WEB-DL AAC2.0 H 264-VARYG (Sousou no Frieren, Multi-Subs)",
                W {
                    title: "Frieren Beyond Journeys End",
                    group: "VARYG",
                    season: 1,
                    episodes: &[28.0],
                    ..W::default()
                },
            ),
            (
                "[Yameii] Wind Breaker - S02E05 [English Dub] [CR WEB-DL 1080p H264 AAC] [12345678]",
                W {
                    title: "Wind Breaker",
                    group: "Yameii",
                    season: 2,
                    episodes: &[5.0],
                    ..W::default()
                },
            ),
            (
                "[Anime Time] Dandadan (Season 1) [BD] [Dual Audio][1080p][HEVC 10bit x265][AAC][Eng Sub] [Batch]",
                W {
                    title: "Dandadan",
                    group: "Anime Time",
                    season: 1,
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[DKB] Jujutsu Kaisen - S01E24 [1080p][HEVC x265 10bit][Multi-Subs][weekly]",
                W {
                    title: "Jujutsu Kaisen",
                    group: "DKB",
                    season: 1,
                    episodes: &[24.0],
                    ..W::default()
                },
            ),
            (
                "[Golumpa] Toradora! - 25 (OVA) [English Dub] [FuniDub 720p x264 AAC] [MKV] [ABCDEF12]",
                W {
                    title: "Toradora!",
                    group: "Golumpa",
                    episodes: &[25.0],
                    kind: Kind::Ova,
                    ..W::default()
                },
            ),
            (
                "[Commie] Hyouka - 11.5 [BD 720p AAC] [ABCDEF12].mkv",
                W {
                    title: "Hyouka",
                    group: "Commie",
                    episodes: &[11.5],
                    kind: Kind::Special,
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] 2.5-jigen no Ririsa - 24 [1080p CR WEB-DL AVC AAC][MultiSub][ABCDEF12]",
                W {
                    title: "2.5-jigen no Ririsa",
                    group: "Erai-raws",
                    episodes: &[24.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Kono Subarashii Sekai ni Shukufuku wo! 3 - 11 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Kono Subarashii Sekai ni Shukufuku wo! 3",
                    group: "SubsPlease",
                    episodes: &[11.0],
                    ..W::default()
                },
            ),
            (
                "[ToonsHub] Dragon Ball DAIMA S01E20 1080p NF WEB-DL AAC2.0 H.264 (Multi-Subs)",
                W {
                    title: "Dragon Ball DAIMA",
                    group: "ToonsHub",
                    season: 1,
                    episodes: &[20.0],
                    ..W::default()
                },
            ),
            (
                "Kimi ni Todoke 3rd Season - 05 [1080p][ABCDEF12].mkv",
                W {
                    title: "Kimi ni Todoke",
                    season: 3,
                    episodes: &[5.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Kaijuu 8-gou 2nd Season - 01 [1080p CR WEB-DL AVC AAC][MultiSub][ABCDEF12]",
                W {
                    title: "Kaijuu 8-gou",
                    group: "Erai-raws",
                    season: 2,
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] 100-man no Inochi no Ue ni Ore wa Tatteiru - 12 (1080p) [ABCDEF12].mkv",
                W {
                    title: "100-man no Inochi no Ue ni Ore wa Tatteiru",
                    group: "SubsPlease",
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[Coalgirls] Clannad After Story (1920x1080 Blu-ray FLAC)",
                W {
                    title: "Clannad After Story",
                    group: "Coalgirls",
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Bleach - Sennen Kessen-hen - Soukoku-tan - 01 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Bleach - Sennen Kessen-hen - Soukoku-tan",
                    group: "SubsPlease",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[Some-Stuffs]_Pocket_Monster_Diamond_Pearl_035_(1280x720)_[ABCDEF12].mp4",
                W {
                    title: "Pocket Monster Diamond Pearl",
                    group: "Some-Stuffs",
                    episodes: &[35.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Shikanoko Nokonoko Koshitantan - 01v2 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Shikanoko Nokonoko Koshitantan",
                    group: "SubsPlease",
                    episodes: &[1.0],
                    version: 2,
                    ..W::default()
                },
            ),
            (
                "One Punch Man S03E01 1080p WEB H264-SENPAI",
                W {
                    title: "One Punch Man",
                    group: "SENPAI",
                    season: 3,
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Dungeon Meshi - 01 ~ 24 [1080p][Multiple Subtitle]",
                W {
                    title: "Dungeon Meshi",
                    group: "Erai-raws",
                    episodes: &[1.0, 24.0],
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[Judas] Naruto Shippuden (Season 01-21) [1080p][HEVC x265 10bit][Dual-Audio][Multi-Subs] (Batch)",
                W {
                    title: "Naruto Shippuden",
                    group: "Judas",
                    season: 1,
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[ASW] Mahoutsukai no Yome S2 - 24 [1080p HEVC x265 10Bit][AAC]",
                W {
                    title: "Mahoutsukai no Yome",
                    group: "ASW",
                    season: 2,
                    episodes: &[24.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Tsuki ga Michibiku Isekai Douchuu 2nd Season - 25 END [1080p][Multiple Subtitle]",
                W {
                    title: "Tsuki ga Michibiku Isekai Douchuu",
                    group: "Erai-raws",
                    season: 2,
                    episodes: &[25.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Mushoku Tensei S2 - 00 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Mushoku Tensei",
                    group: "SubsPlease",
                    season: 2,
                    episodes: &[0.0],
                    ..W::default()
                },
            ),
            (
                "[ANE] Yosuga no Sora - Ep01 [BDRip 1080p x264 FLAC]",
                W {
                    title: "Yosuga no Sora",
                    group: "ANE",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[Kawaiika-Raws] Toaru Kagaku no Railgun T 01 [BDRip 1920x1080 HEVC FLAC].mkv",
                W {
                    title: "Toaru Kagaku no Railgun T",
                    group: "Kawaiika-Raws",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "Akira (1988) [BDRip 1080p x265 10bit FLAC]",
                W {
                    title: "Akira",
                    year: 1988,
                    ..W::default()
                },
            ),
            (
                "[Ohys-Raws] Kanojo, Okarishimasu 3rd Season - 12 END (MBS 1280x720 x264 AAC).mp4",
                W {
                    title: "Kanojo, Okarishimasu",
                    group: "Ohys-Raws",
                    season: 3,
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "Ijiranaide, Nagatoro-san - 2nd Attack - 01 [1080p].mkv",
                W {
                    title: "Ijiranaide, Nagatoro-san - 2nd Attack",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Ore no Imouto ga Konna ni Kawaii Wake ga Nai. 2 - 13 [1080p]",
                W {
                    title: "Ore no Imouto ga Konna ni Kawaii Wake ga Nai. 2",
                    group: "Erai-raws",
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "[Lilith-Raws] Kage no Jitsuryokusha ni Naritakute! S02 - 01 [Baha][WEB-DL][1080p][AVC AAC][CHT][MP4]",
                W {
                    title: "Kage no Jitsuryokusha ni Naritakute!",
                    group: "Lilith-Raws",
                    season: 2,
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Sword Art Online - Alicization - War of Underworld - 23 [1080p].mkv",
                W {
                    title: "Sword Art Online - Alicization - War of Underworld",
                    group: "Erai-raws",
                    episodes: &[23.0],
                    ..W::default()
                },
            ),
            (
                "[Anime Time] Hunter x Hunter (2011) [BD] [Dual Audio][1080p][HEVC 10bit x265][AAC][Eng Sub] [Batch]",
                W {
                    title: "Hunter x Hunter",
                    group: "Anime Time",
                    year: 2011,
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Dr. Stone - New World - 11 (1080p)",
                W {
                    title: "Dr. Stone - New World",
                    group: "SubsPlease",
                    episodes: &[11.0],
                    ..W::default()
                },
            ),
            (
                "[GJM] Sounan Desu ka - 12 (BD 1080p) [ABCDEF12]",
                W {
                    title: "Sounan Desu ka",
                    group: "GJM",
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[Ohys-Raws] Steins;Gate 0 - 23 END (AT-X 1280x720 x264 AAC).mp4",
                W {
                    title: "Steins;Gate 0",
                    group: "Ohys-Raws",
                    episodes: &[23.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Kusuriya no Hitorigoto 2nd Season - 01 ~ 24 [1080p][Multiple Subtitle] [ENG]",
                W {
                    title: "Kusuriya no Hitorigoto",
                    group: "Erai-raws",
                    season: 2,
                    episodes: &[1.0, 24.0],
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Mob Psycho 100 III - 01 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Mob Psycho 100 III",
                    group: "SubsPlease",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Boku no Kokoro no Yabai Yatsu S2 - 13 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Boku no Kokoro no Yabai Yatsu",
                    group: "SubsPlease",
                    season: 2,
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Shingeki no Kyojin - The Final Season Part 2 - 12 [1080p]",
                W {
                    title: "Shingeki no Kyojin - The Final Season",
                    group: "Erai-raws",
                    part: 2,
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Kaguya-sama wa Kokurasetai S3 - 13 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Kaguya-sama wa Kokurasetai",
                    group: "SubsPlease",
                    season: 3,
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "[EMBER] Kimi no Na wa. (2016) [1080p] [Dual Audio HEVC BDRip] (Your Name.) (Movie)",
                W {
                    title: "Kimi no Na wa.",
                    group: "EMBER",
                    year: 2016,
                    kind: Kind::Movie,
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Kimetsu no Yaiba - Hashira Geiko-hen - 08 END [1080p CR WEB-DL AVC AAC][MultiSub][ABCDEF12]",
                W {
                    title: "Kimetsu no Yaiba - Hashira Geiko-hen",
                    group: "Erai-raws",
                    episodes: &[8.0],
                    ..W::default()
                },
            ),
            (
                "[ToonsHub] Solo Leveling S01E01-E12 1080p CR WEB-DL DUAL AAC2.0 H.264 (Ore dake Level Up na Ken, Dual-Audio, Multi-Subs) [BATCH]",
                W {
                    title: "Solo Leveling",
                    group: "ToonsHub",
                    season: 1,
                    episodes: &[1.0, 12.0],
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Ao no Exorcist - Shimane Illuminati-hen - 12 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Ao no Exorcist - Shimane Illuminati-hen",
                    group: "SubsPlease",
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[LostYears] Vinland Saga - S02E24 (WEB 1080p x264 10-bit AAC) [Dual-Audio] | Vinland Saga Season 2 - 48",
                W {
                    title: "Vinland Saga",
                    group: "LostYears",
                    season: 2,
                    episodes: &[24.0],
                    ..W::default()
                },
            ),
            (
                "[Nekomoe kissaten] Bocchi the Rock! - 05 [WebRip 1080p HEVC-10bit AAC ASSx2].mkv",
                W {
                    title: "Bocchi the Rock!",
                    group: "Nekomoe kissaten",
                    episodes: &[5.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Tensei shitara Dainana Ouji Datta node S2 - 03 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Tensei shitara Dainana Ouji Datta node",
                    group: "SubsPlease",
                    season: 2,
                    episodes: &[3.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Ninja Kamui - 01 ~ 13 [1080p][Multiple Subtitle][BATCH]",
                W {
                    title: "Ninja Kamui",
                    group: "Erai-raws",
                    episodes: &[1.0, 13.0],
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Ranma 1-2 (2024) - 12 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Ranma 1-2",
                    group: "SubsPlease",
                    year: 2024,
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Overlord IV - 01 ~ 13 [1080p][BATCH]",
                W {
                    title: "Overlord IV",
                    group: "Erai-raws",
                    episodes: &[1.0, 13.0],
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Dandadan - 13 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Dandadan",
                    group: "SubsPlease",
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Ore wa Subete wo Parry suru - 07 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Ore wa Subete wo Parry suru",
                    group: "SubsPlease",
                    episodes: &[7.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Fairy Tail - 100 Years Quest - 25 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Fairy Tail - 100 Years Quest",
                    group: "SubsPlease",
                    episodes: &[25.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Gekijouban Jujutsu Kaisen 0 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Gekijouban Jujutsu Kaisen 0",
                    group: "SubsPlease",
                    kind: Kind::Movie,
                    ..W::default()
                },
            ),
            (
                "【喵萌奶茶屋】★01月新番★[葬送的芙莉莲 / Sousou no Frieren][29][1080p][简日双语]",
                W {
                    title: "Sousou no Frieren",
                    group: "喵萌奶茶屋",
                    episodes: &[29.0],
                    ..W::default()
                },
            ),
            (
                "[ANi] 葬送的芙莉蓮 - 29 [1080P][Baha][WEB-DL][AAC AVC][CHT][MP4]",
                W {
                    title: "葬送的芙莉蓮",
                    group: "ANi",
                    episodes: &[29.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] 22 7 - 12 (1080p)",
                W {
                    title: "22 7",
                    group: "SubsPlease",
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Tokyo 24-ku - 12 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Tokyo 24-ku",
                    group: "SubsPlease",
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[EMBER] One Piece (1999) (Season 21) [1080p] [HEVC WEBRip] (Wano Country Arc) (Batch)",
                W {
                    title: "One Piece",
                    group: "EMBER",
                    season: 21,
                    year: 1999,
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Kami-tachi ni Hirowareta Otoko 2 - 12 END [1080p]",
                W {
                    title: "Kami-tachi ni Hirowareta Otoko 2",
                    group: "Erai-raws",
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[Mysteria] Ghost in the Shell - Stand Alone Complex 2nd GIG - 01 [BD 1080p]",
                W {
                    title: "Ghost in the Shell - Stand Alone Complex 2nd GIG",
                    group: "Mysteria",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "Dan Da Dan S01E01 That's How Love Starts, Ya Know 1080p NF WEB-DL DDP5.1 H 264-VARYG",
                W {
                    title: "Dan Da Dan",
                    group: "VARYG",
                    season: 1,
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[Cattleya] Sakamoto Days - S01E05 - The Assassin (CR WEB-DL 1080p AAC H264) [ABCDEF12]",
                W {
                    title: "Sakamoto Days",
                    group: "Cattleya",
                    season: 1,
                    episodes: &[5.0],
                    ..W::default()
                },
            ),
            (
                "Sousou.no.Frieren.S01.1080p.BluRay.FLAC2.0.x264-DTOne",
                W {
                    title: "Sousou no Frieren",
                    group: "DTOne",
                    season: 1,
                    is_batch: true,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Haikyuu!! Movie - Gomisuteba no Kessen (1080p) [ABCDEF12].mkv",
                W {
                    title: "Haikyuu!! Movie - Gomisuteba no Kessen",
                    group: "SubsPlease",
                    kind: Kind::Movie,
                    ..W::default()
                },
            ),
            (
                "[EMBER] Chainsaw Man - The Movie: Reze Arc (2025) [1080p] [HEVC WEBRip] (Movie)",
                W {
                    title: "Chainsaw Man - The Movie: Reze Arc",
                    group: "EMBER",
                    kind: Kind::Movie,
                    year: 2025,
                    ..W::default()
                },
            ),
            (
                "[SubsPlease] Ore dake Level Up na Ken S2 - Arise from the Shadow - 13 (1080p) [ABCDEF12].mkv",
                W {
                    title: "Ore dake Level Up na Ken",
                    group: "SubsPlease",
                    season: 2,
                    episodes: &[13.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] NieR Automata Ver1.1a Part 2 - 12 [1080p]",
                W {
                    title: "NieR Automata Ver1.1a",
                    group: "Erai-raws",
                    part: 2,
                    episodes: &[12.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] Kimi to Boku no Saigo no Senjou, Aruiwa Sekai ga Hajimaru Seisen Season II - 01 [1080p]",
                W {
                    title: "Kimi to Boku no Saigo no Senjou, Aruiwa Sekai ga Hajimaru Seisen",
                    group: "Erai-raws",
                    season: 2,
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[HorribleSubs] Shingeki no Kyojin S3 - 59 [1080p].mkv",
                W {
                    title: "Shingeki no Kyojin",
                    group: "HorribleSubs",
                    season: 3,
                    episodes: &[59.0],
                    ..W::default()
                },
            ),
            (
                "[Erai-raws] 7-nin no Nakama to Isekai Seikatsu - 01 [1080p]",
                W {
                    title: "7-nin no Nakama to Isekai Seikatsu",
                    group: "Erai-raws",
                    episodes: &[1.0],
                    ..W::default()
                },
            ),
            (
                "[ASW] Ao no Hako - 01-25 [1080p HEVC x265 10Bit][AAC] (Batch)",
                W {
                    title: "Ao no Hako",
                    group: "ASW",
                    episodes: &[1.0, 25.0],
                    is_batch: true,
                    ..W::default()
                },
            ),
        ];
        for (name, w) in tests {
            let i = parse(name);
            let version = w.version.max(1);
            assert_eq!(
                (
                    i.title.as_str(),
                    i.group.as_str(),
                    i.season,
                    i.part,
                    episodes_of(&i),
                    i.version,
                    i.kind,
                    i.year,
                    i.is_batch
                ),
                (
                    w.title,
                    w.group,
                    w.season,
                    w.part,
                    w.episodes.to_vec(),
                    version,
                    w.kind,
                    w.year,
                    w.is_batch
                ),
                "parse({name:?})"
            );
        }
    }

    #[test]
    fn parse_fields() {
        let i = parse("[SubsPlease] Sousou no Frieren S2 - 10v2 (1080p) [7d35515e].mkv");
        assert_eq!(i.checksum, "7D35515E");
        assert_eq!(i.extension, "mkv");
        assert_eq!(i.resolution, 1080);
        assert_eq!(i.version, 2);
        let i = parse("[Kaizoku] Jujutsu Kaisen - 48 (WEB 1080p HEVC EAC-3) [A8D631E4] (Season 3)");
        assert_eq!(i.source, Source::Web);
        assert_eq!(i.video_terms, ["HEVC"]);
        assert_eq!(i.season, 3);
        let i = parse(
            "[LostYears] My Happy Marriage - S02E07 (WEB 1080p) | (Watashi no Shiawase na Kekkon - 20)",
        );
        assert!((i.episode_alt - 20.0).abs() < f64::EPSILON);
        assert_eq!(i.alt_titles, ["Watashi no Shiawase na Kekkon"]);
    }

    #[test]
    fn parse_cinema_recording() {
        for (name, tag) in [
            ("[Group] Film [720p CAM V1]", "CAM"),
            ("[Group] Film [1080p][CAM]", "CAM"),
            ("Film.2026.HDTS.x264", "HDTS"),
            ("Film (TELESYNC)", "TELESYNC"),
            ("Film 2026 TS 1080p", "TS"),
            ("[Group] Film [TC][720p]", "TC"),
            ("[Group] Film [Telecine][720p]", "TELECINE"),
            ("[Group] Film [CAMRip][720p]", "CAMRIP"),
            ("[Group] Film [1080p HDCAM]", "HDCAM"),
            ("[Group] Film [BD 1080p CAM]", "CAM"),
            ("[Group] Film [Remux 1080p] [Group2] [HDTS]", "HDTS"),
            ("[Group] Film [CAM-Rip][720p]", "CAMRIP"),
            ("Film.2026.hd-ts.x264", "HDTS"),
            ("Film 2026 TS-1080p", "TS"),
        ] {
            let i = parse(name);
            assert!(
                i.source == Source::Cinema && i.recording == tag,
                "{name:?}: source {:?} recording {:?}, want cinema {tag:?}",
                i.source,
                i.recording
            );
        }
        for (name, want) in [
            ("[Group] Camp Show - 03 [1080p]", Source::Unknown),
            ("[TSGroup] Show - 03", Source::Unknown),
            ("[Cam Group] Show - 03 [1080p]", Source::Unknown),
            ("[Group] Show - 03 [1080p].ts", Source::Unknown),
            ("Show - 03 [1080p].ts", Source::Unknown),
            ("[Group] Show Cam - 03 [1080p]", Source::Unknown),
            ("[Group] Hits-Show - 03 [1080p]", Source::Unknown),
            ("[Group] Show - 03 [1080p].TS", Source::Unknown),
            ("[Group] Film [WEB 1080p]", Source::Web),
            ("[Group] Film [BD 1080p]", Source::Bd),
            ("[Group] Film [1080p WEB-DL][Ts Cam]", Source::Web),
        ] {
            let i = parse(name);
            assert!(
                i.source == want && i.recording.is_empty(),
                "{name:?}: source {:?} recording {:?}, want {want:?}",
                i.source,
                i.recording
            );
        }
    }

    #[test]
    fn parse_degenerate() {
        for name in [
            "", " ", "[", "]", "()", "[]", "-", "|", "/ / /", "+", "[a", "第话", "S", "S01E",
            "01-", "...",
        ] {
            assert_eq!(parse(name).version, 1, "parse({name:?})");
        }
    }

    #[test]
    fn episode_title() {
        for (name, title, ep_title) in [
            (
                "[Anime Time] Kaiju No. 8 (Kaijuu 8-gou) - Hoshina's Day Off [1080p][HEVC 10bit x265][AAC][Dual-Audio] [Multi Sub]",
                "Kaiju No. 8",
                "Hoshina's Day Off",
            ),
            (
                "[SubsPlease] Sousou no Frieren S2 - 10 (1080p) [7D35515E].mkv",
                "Sousou no Frieren",
                "",
            ),
            (
                "[Erai-raws] Steins Gate 0 - Special [1080p].mkv",
                "Steins Gate 0",
                "",
            ),
            (
                "[Erai-raws] Shingeki no Kyojin: Kanketsu-hen - The Last Attack - Movie [720p CR WEB-DL AVC EAC3][MultiSub][56FA4EDF]",
                "Shingeki no Kyojin: Kanketsu-hen - The Last Attack",
                "",
            ),
            (
                "[Erai-raws] Bocchi the Rock! - Recap Part 1 [720p CR WEB-DL AVC EAC3][MultiSub][CFF56779]",
                "Bocchi the Rock!",
                "",
            ),
        ] {
            let i = parse(name);
            assert_eq!(
                (i.title.as_str(), i.episode_title.as_str()),
                (title, ep_title),
                "{name}"
            );
        }
    }

    // Names outside the golden corpus: the tags are read from the technical part only.
    #[test]
    fn parse_media() {
        let tests = [
            (
                "[Yameii] Saga of Tanya the Evil - S02E01 v2 [English Dub] [CR WEB-DL 1080p H264 AAC] [A1B2C3D4]",
                Audio::Dub,
                Subs::Unknown,
                Codec::Avc,
                0,
            ),
            (
                "[AnoZu] Saga of Tanya the Evil - S02E01 [1080p x265 10bit] [Dual-Audio]",
                Audio::Dual,
                Subs::Unknown,
                Codec::Hevc,
                10,
            ),
            (
                "[SubsPlease] Saga of Tanya the Evil S2 - 01 (1080p) [ABCD1234].mkv",
                Audio::Unknown,
                Subs::Unknown,
                Codec::Unknown,
                0,
            ),
            (
                "[Erai-raws] Show - 01 [1080p CR WEB-DL AVC AAC][MultiSub]",
                Audio::Unknown,
                Subs::Multi,
                Codec::Avc,
                0,
            ),
            (
                "[Group] Show - 01 [1080p][HEVC][EngHardSub]",
                Audio::Unknown,
                Subs::Hard,
                Codec::Hevc,
                0,
            ),
            (
                "[Group] Show - 01 (BD 1080p Hi10 FLAC) [Eng Sub]",
                Audio::Unknown,
                Subs::Soft,
                Codec::Unknown,
                10,
            ),
            (
                "Show.S01E01.1080p.WEB-DL.DUAL.AAC2.0.H.264-VARYG",
                Audio::Dual,
                Subs::Unknown,
                Codec::Avc,
                0,
            ),
            (
                "Show S01E01 1080p AV1 8-bit MULTi Multi-Audio (Multi-Subs)",
                Audio::Multi,
                Subs::Multi,
                Codec::Av1,
                8,
            ),
            (
                "[Group] Dubbed Dreams - 01 (1080p)",
                Audio::Dub,
                Subs::Unknown,
                Codec::Unknown,
                0,
            ), // a known false positive: title words are not told apart
            (
                "[Group] Dual Survival - 01 [1080p]",
                Audio::Unknown,
                Subs::Unknown,
                Codec::Unknown,
                0,
            ),
            (
                "[SubsPlease Dub] Show - 01 (1080p)",
                Audio::Unknown,
                Subs::Unknown,
                Codec::Unknown,
                0,
            ), // the group name is not a tag
        ];
        for (name, audio, subs, codec, depth) in tests {
            let i = parse(name);
            assert_eq!(
                (i.audio, i.subs, i.codec, i.bit_depth),
                (audio, subs, codec, depth),
                "{name}"
            );
        }
        assert_eq!(
            parse("[Yameii] Show - 01 [English Dub] [1080p]").dub_language,
            "English"
        );
        assert_eq!(parse_codec("H.265"), Codec::Hevc);
        assert_eq!(parse_codec("x264"), Codec::Avc);
        assert_eq!(parse_codec("divx"), Codec::Unknown);
    }
}
