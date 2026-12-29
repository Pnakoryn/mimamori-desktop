//! anime-relations, ported from mimamori v0.1.0 (`reference/mimamori/internal/relations`:
//! `relations.go`, `fetch.go`'s `Embedded`, and `relations_test.go`). The expected refs,
//! rules, embedded counts and error lines are the Go code's own output.

use mimamori_core::relations::{Hop, Meta, Range, Ref, Rule, Table};

fn must_parse(rules: &str) -> Table {
    let text = format!("::meta\n- version: 1.0.0\n- last_modified: 2020-01-01\n::rules\n{rules}");
    Table::parse(&text).unwrap_or_else(|e| panic!("parse: {e}"))
}

/// Name, source ID, episode, and the expected `redirect` result.
type RedirectCase = (&'static str, u32, u32, Option<(u32, u32)>);

#[test]
fn redirect() {
    let tab = must_parse(
        "
# comment
- 1|2|100:14-26 -> 1|2|200:1-13
- 1|2|300:13-24 -> ~|~|400:1-12!
- 1|2|500:13 -> 1|2|600:1
- 1|2|700:25-28 -> 1|2|~:1-4
- 1|2|800:51-? -> 1|2|900:1-?
- 1|2|?:1 -> 1|2|1001:1
- 1|2|1100:3 -> 1|2|?:1
- 1|2|1200:5-6 -> 1|2|1300:~
",
    );
    assert_eq!(tab.len(), 7, "unknown AniList IDs skipped, ! expanded");
    let cases: &[RedirectCase] = &[
        ("range start", 100, 14, Some((200, 1))),
        ("range middle", 100, 20, Some((200, 7))),
        ("range end", 100, 26, Some((200, 13))),
        ("below range", 100, 13, None),
        ("above range", 100, 27, None),
        ("unknown id", 999, 1, None),
        ("bang source", 300, 13, Some((400, 1))),
        ("bang dest self-redirect", 400, 5, Some((400, 5))),
        ("bang dest outside", 400, 13, None),
        ("single episode", 500, 13, Some((600, 1))),
        ("single episode miss", 500, 14, None),
        ("tilde dest id (same as source)", 700, 26, Some((700, 2))),
        ("open range", 800, 60, Some((900, 10))),
        ("open range start", 800, 51, Some((900, 1))),
        ("unknown anilist source skipped", 1001, 1, None),
        ("unknown anilist dest skipped", 1100, 3, None),
        ("tilde dest range", 1200, 6, Some((1300, 6))),
    ];
    for &(name, id, ep, want) in cases {
        assert_eq!(tab.redirect(id, ep), want, "{name}: redirect({id}, {ep})");
    }
}

#[test]
fn parse_errors() {
    for s in [
        "- garbage\n",
        "- 1|2:1 -> 1|2|3:1\n",
        "- 1|2|3:x -> 1|2|4:1\n",
        "- 1|2|3:5-2 -> 1|2|4:1\n",
        "- 1|2|abc:1 -> 1|2|4:1\n",
        "stray\n",
    ] {
        assert!(
            Table::parse(&format!("::rules\n{s}")).is_err(),
            "parse({s:?}) accepted"
        );
    }
    // Every bad line is reported, by its 1-based line number, in one error.
    let err = Table::parse("::rules\n- 1|2|3:1 -> 1|2|4:1\nstray\n- 1|2|3:x -> 1|2|4:1\n")
        .expect_err("two bad lines")
        .to_string();
    assert!(err.contains("line 3: unexpected \"stray\""), "{err}");
    assert!(err.contains("line 4: source: bad episode \"x\""), "{err}");
}

#[test]
fn refs_and_rules() {
    let tab = must_parse(
        "
# Show -> ~ 2nd Season
- 1|2|100:14-26 -> 1|2|200:1-13!
- 5|?|300:13-24 -> ~|~|400:1-12!
- ?|?|500:13 -> 7|8|600:1
- 1|2|700:25-28 -> 1|2|~:1-4
",
    );
    let r = |mal, kitsu, anilist| Ref {
        mal,
        kitsu,
        anilist,
    };
    // A ref with at least two known IDs, once each, in file order.
    assert_eq!(
        tab.refs(),
        vec![
            r(1, 2, 100),
            r(1, 2, 200),
            r(5, 0, 300),
            r(5, 0, 400),
            r(7, 8, 600),
            r(1, 2, 700)
        ]
    );
    let range = |start, end| Range {
        start,
        end,
        open: false,
    };
    let rule = |src_id, dst_id, src, dst, title: &str| Rule {
        src_id,
        dst_id,
        src,
        dst,
        src_title: title.to_owned(),
    };
    // The comment names the source for every rule up to the next blank line; the "!"
    // self-redirect starts at the destination, so it takes the destination's title.
    assert_eq!(
        tab.rules(),
        vec![
            rule(100, 200, range(14, 26), range(1, 13), "Show"),
            rule(200, 200, range(1, 13), range(1, 13), "Show 2nd Season"),
            rule(300, 400, range(13, 24), range(1, 12), "Show"),
            rule(400, 400, range(1, 12), range(1, 12), "Show 2nd Season"),
            rule(500, 600, range(13, 13), range(1, 1), "Show"),
            rule(700, 700, range(25, 28), range(1, 4), "Show"),
        ]
    );
    assert_eq!(
        tab.meta,
        Meta {
            version: "1.0.0".into(),
            last_modified: "2020-01-01".into()
        }
    );
}

#[test]
fn embedded_snapshot() {
    let tab = Table::embedded().unwrap_or_else(|e| panic!("snapshot has parse errors: {e}"));
    // testdata/shared/relations/anime-relations.txt as synced from mimamori v0.1.0.
    assert_eq!(tab.len(), 770);
    assert_eq!(tab.refs().len(), 909);
    assert_eq!(
        tab.meta,
        Meta {
            version: "1.3.0".into(),
            last_modified: "2026-10-11".into()
        }
    );
    // 86 -> 86 2nd Season (AniList 116589 -> 131586), with a "!" self-redirect.
    assert_eq!(tab.redirect(116_589, 13), Some((131_586, 2)));
    assert_eq!(tab.redirect(131_586, 3), Some((131_586, 3)));
}

#[test]
fn sources_into() {
    let tab = must_parse(
        "
# Show -> ~ 2nd Season
- 1|2|100:14-26 -> 1|2|200:1-13!
# Show 2nd Season -> Show 2nd Season Part 2
- 1|2|200:14-25 -> 1|2|300:1-12!
# Show -> ~ 2nd Season Part 2
- 1|2|100:27-38 -> 1|2|300:1-12
- 1|2|700:25-28 -> 1|2|~:1-4
- 1|2|800:1-5 -> 1|2|900:1-5
- 1|2|800:1-10 -> 1|2|950:1-10

- 1|2|810:20-30 -> 1|2|950:1-11
",
    );
    let hop = |src_id, title: &str, episode| Hop {
        src_id,
        src_title: title.to_owned(),
        episode,
    };
    let cases: Vec<(&str, u32, u32, Vec<Hop>)> = vec![
        ("one source", 200, 20, vec![hop(100, "Show", 7)]),
        (
            "two sources, one range each",
            300,
            20,
            vec![hop(200, "Show 2nd Season", 7)],
        ),
        ("other source", 300, 30, vec![hop(100, "Show", 4)]),
        ("outside every range", 200, 40, vec![]),
        ("self-redirect is not a source", 200, 5, vec![]),
        (
            "same-entry renumbering is left to redirect",
            700,
            26,
            vec![],
        ),
        ("a source whose first rule leads elsewhere", 950, 3, vec![]),
        ("rule without comment", 950, 25, vec![hop(810, "", 6)]),
        ("unknown destination", 999, 1, vec![]),
    ];
    for (name, dest, ep, want) in cases {
        assert_eq!(
            tab.sources_into(dest, ep),
            want,
            "{name}: sources_into({dest}, {ep})"
        );
    }
}

#[test]
fn into_embedded() {
    let tab = Table::embedded().expect("snapshot");
    // Re:Zero: SubsPlease numbers on from season 1 (AniList 21355) into the 4th season.
    assert_eq!(
        tab.sources_into(189_046, 80),
        vec![Hop {
            src_id: 21_355,
            src_title: "Re:Zero kara Hajimeru Isekai Seikatsu".into(),
            episode: 14
        }]
    );
}

#[test]
fn range_contains() {
    let closed = Range {
        start: 3,
        end: 5,
        open: false,
    };
    assert!(!closed.contains(2) && closed.contains(3) && closed.contains(5) && !closed.contains(6));
    let open = Range {
        start: 13,
        end: 0,
        open: true,
    };
    assert!(!open.contains(12) && open.contains(13) && open.contains(10_000));
}

#[test]
fn an_absurd_episode_number_does_not_wrap() {
    let t = Table::parse("::rules\n- 1|2|3:1-? -> 4|5|6:13-?\n").expect("rules");
    assert_eq!(t.redirect(3, 2), Some((6, 14)));
    assert_eq!(t.redirect(3, u32::MAX), Some((6, u32::MAX)));
}
