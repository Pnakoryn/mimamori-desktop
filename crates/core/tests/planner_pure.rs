//! The planner's pure parts (#95, step 8), ported from mimamori v0.1.0 `internal/planner`
//! (`titles.go`, `select.go`, `gaveup.go`). Every row of the pure sections of
//! `testdata/go-oracle/store_planner.json` must give what Go gives: `search_text`,
//! `search_titles`, `episodes_of`, `choose` and `gave_up`. `info_json` is checked against the
//! `releases.parsed_json` text Go wrote for every release of the file's plan cases (Go stores
//! `json.Marshal(release.Parse(title))` there).
//!
//! Intended differences from Go, and only these:
//! - Go map-order ambiguity: where a skipped batch overlaps several picked batches, Go names one
//!   of them in map order. The file names the one with the lowest candidate index and lists the
//!   others in the row's `ambiguous`; any of them is accepted (`GO_ONLY`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mimamori_core::gates::quote;
use mimamori_core::ledger::EpisodeState;
use mimamori_core::planner::{
    self, ChooseOptions, Download, DownloadState, EpisodeEvent, Selection, Target,
};
use mimamori_core::recognition::{Match, Title, TitleKind};
use mimamori_core::release::{self, Episodes, Info};
use mimamori_core::rules::{
    self, Bucket, Candidate, Decision, Engine, GroupPriority, default_ranking,
};
use serde_json::{Value, json};

/// The only allowed differences from Go (see the header).
const GO_ONLY: [&str; 1] = ["choose: the batch an overlap reason names, in Go's map order"];

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/go-oracle/store_planner.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("store_planner.json")
}

fn rows<'a>(o: &'a Value, section: &str, at_least: usize) -> &'a Vec<Value> {
    let r = o[section]
        .as_array()
        .unwrap_or_else(|| panic!("no section {section}"));
    assert!(
        r.len() >= at_least,
        "section {section}: {} rows, want at least {at_least}",
        r.len()
    );
    r
}

fn name(r: &Value) -> &str {
    r["name"].as_str().unwrap_or("")
}

fn str_of(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn u32_of(v: &Value) -> u32 {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or_else(|| panic!("not a u32: {v}"))
}

fn opt_u32(v: &Value) -> Option<u32> {
    (!v.is_null()).then(|| u32_of(v))
}

fn u32s(v: &Value) -> Vec<u32> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(u32_of)
        .collect()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(str_of)
        .collect()
}

/// `[first, last]` or null.
fn range(v: &Value) -> Option<Episodes> {
    let a = v.as_array()?;
    Some(Episodes {
        first: a[0].as_f64().expect("first"),
        last: a[1].as_f64().expect("last"),
    })
}

fn kind(s: &str) -> TitleKind {
    match s {
        "main" => TitleKind::Main,
        "synonym" => TitleKind::Synonym,
        "user" => TitleKind::User,
        "folder" => TitleKind::Folder,
        other => panic!("unknown title kind {other}"),
    }
}

#[test]
fn search_text_matches_go() {
    let o = oracle();
    let mut bad = Vec::new();
    for r in rows(&o, "search_text", 300) {
        let input = str_of(&r["in"]);
        let got = planner::search_text(&input);
        if got != str_of(&r["out"]) {
            bad.push(format!(
                "search_text({input:?}) = {got:?}, want {}",
                r["out"]
            ));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn search_titles_matches_go() {
    let o = oracle();
    let mut bad = Vec::new();
    for r in rows(&o, "search_titles", 200) {
        let s = &r["series"];
        let titles: Vec<Title> = r["titles"]
            .as_array()
            .expect("titles")
            .iter()
            .map(|t| Title {
                text: str_of(&t["title"]),
                kind: kind(t["kind"].as_str().expect("kind")),
            })
            .collect();
        let got = planner::search_titles(
            s["title_romaji"].as_str().expect("romaji"),
            s["title_english"].as_str().expect("english"),
            &strings(&r["queries"]),
            &titles,
        );
        if got != strings(&r["want"]) {
            bad.push(format!("{}: got {got:?}, want {}", name(r), r["want"]));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn episodes_of_matches_go() {
    let o = oracle();
    let mut bad = Vec::new();
    for r in rows(&o, "episodes_of", 2000) {
        let c = Candidate {
            info: Info {
                episodes: range(&r["info_episodes"]),
                is_batch: r["info_is_batch"].as_bool().expect("info_is_batch"),
                ..Info::default()
            },
            matched: Match {
                episodes: range(&r["match_episodes"]),
                ..Match::default()
            },
            ..Candidate::default()
        };
        let (eps, explicit) = planner::episodes_of(&c, opt_u32(&r["series_episodes"]));
        let got = json!({
            "eps": eps,
            "explicit": explicit,
            "name_episodes": planner::name_episodes(&c),
            "unmatched_numbers": planner::unmatched_numbers(&c),
        });
        if got != r["want"] {
            bad.push(format!(
                "{} ({}): got {got}, want {}",
                name(r),
                r["title"],
                r["want"]
            ));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

fn choose_target(t: &Value) -> Target {
    Target {
        series_id: t["series_id"].as_i64().expect("series_id"),
        airing_status: str_of(&t["airing_status"]),
        episodes: opt_u32(&t["episodes"]),
        wanted: u32s(&t["wanted"]),
        requested: u32s(&t["requested"]).into_iter().collect(),
        replace: u32s(&t["replace"]).into_iter().collect(),
        gave_up: u32s(&t["gave_up"]).into_iter().collect(),
    }
}

fn choose_engine(groups: &Value) -> Engine {
    let gp: Vec<GroupPriority> = groups
        .as_array()
        .expect("groups")
        .iter()
        .map(|g| GroupPriority {
            group: str_of(&g["group"]),
            rank: i32::try_from(g["rank"].as_i64().expect("rank")).expect("rank"),
            series_id: g["series_id"].as_i64().expect("series_id"),
        })
        .collect();
    Engine::new(&[], &gp, &default_ranking(&["1080p".to_owned()])).expect("engine")
}

fn choose_candidates(r: &Value, t: &Target) -> Vec<Candidate> {
    let series = rules::Series {
        id: t.series_id,
        airing_status: t.airing_status.clone(),
        episodes: t.episodes,
        ..rules::Series::default()
    };
    r["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|c| Candidate {
            release: rules::Release {
                source: "fake".to_owned(),
                info_hash: str_of(&c["infohash"]),
                title: str_of(&c["title"]),
                seeders: u32_of(&c["seeders"]),
                ..rules::Release::default()
            },
            info: Info {
                group: str_of(&c["info"]["group"]),
                episodes: range(&c["info"]["episodes"]),
                is_batch: c["info"]["is_batch"].as_bool().expect("is_batch"),
                ..Info::default()
            },
            matched: Match {
                identified: c["match"]["identified"].as_bool().expect("identified"),
                confidence: c["match"]["confidence"].as_f64().expect("confidence"),
                series_id: c["match"]["series_id"].as_i64().expect("series_id"),
                episodes: range(&c["match"]["episodes"]),
                ..Match::default()
            },
            series: Some(series.clone()),
            ..Candidate::default()
        })
        .collect()
}

fn choose_results(r: &Value) -> Vec<Decision> {
    r["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|x| {
            let b = &x["bucket"];
            Decision {
                bucket: Bucket {
                    series_id: b["series_id"].as_i64().expect("series_id"),
                    has_episodes: b["has_episodes"].as_bool().expect("has_episodes"),
                    first: b["first"].as_f64().expect("first"),
                    last: b["last"].as_f64().expect("last"),
                    batch: b["batch"].as_bool().expect("batch"),
                },
                accepted: x["accepted"].as_bool().expect("accepted"),
                rank: u32_of(&x["rank"]),
                of: 0,
                reasons: Vec::new(),
            }
        })
        .collect()
}

fn choose_downloads(r: &Value) -> BTreeMap<String, DownloadState> {
    r["downloads"]
        .as_object()
        .expect("downloads")
        .iter()
        .map(|(h, s)| {
            let st = s.as_str().expect("state");
            (
                h.clone(),
                DownloadState::parse(st).unwrap_or_else(|| panic!("state {st}")),
            )
        })
        .collect()
}

/// The texts Go may have written for one `why`: the file's, and for an ambiguous overlap the
/// same text naming each listed batch instead of the first.
fn accepted_whys(r: &Value, idx: usize, want: &str) -> Vec<String> {
    let mut out = vec![want.to_owned()];
    for a in r["ambiguous"].as_array().expect("ambiguous") {
        if a["idx"].as_u64() != u64::try_from(idx).ok() {
            continue;
        }
        let titles = strings(&a["titles"]);
        let first = quote(&titles[0]);
        for t in &titles[1..] {
            out.push(want.replacen(&first, &quote(t), 1));
        }
    }
    out
}

fn choose_json(sel: &Selection) -> Value {
    let picks: Vec<Value> = sel
        .picks
        .iter()
        .map(|c| {
            let o = &c.opt;
            json!({"idx": o.idx, "eps": o.eps, "wanted": o.wanted, "batch": o.batch,
                "explicit": o.explicit, "rank": o.rank, "group": o.group, "listed": o.listed,
                "again": o.again, "reason": c.reason})
        })
        .collect();
    json!({"picks": picks, "covered": sel.covered, "picked": sel.picked})
}

#[test]
fn choose_matches_go() {
    let o = oracle();
    let mut bad = Vec::new();
    let mut ambiguous = 0;
    for r in rows(&o, "choose", 300) {
        let t = choose_target(&r["target"]);
        let eng = choose_engine(&r["groups"]);
        let cands = choose_candidates(r, &t);
        let res = choose_results(r);
        let opts = ChooseOptions {
            batch_min_coverage: r["options"]["batch_min_coverage"]
                .as_f64()
                .expect("batch_min_coverage"),
            batch_max_group_rank: u32_of(&r["options"]["batch_max_group_rank"]),
        };
        let sel = planner::choose(&eng, &opts, &t, &cands, &res, &choose_downloads(r));
        let want = &r["want"];
        let got = choose_json(&sel);
        for k in ["picks", "covered", "picked"] {
            if got[k] != want[k] {
                bad.push(format!(
                    "{}: {k}\n  got  {}\n  want {}",
                    name(r),
                    got[k],
                    want[k]
                ));
            }
        }
        let want_why: BTreeMap<usize, String> = want["why"]
            .as_array()
            .expect("why")
            .iter()
            .map(|w| {
                let idx = usize::try_from(w["idx"].as_u64().expect("idx")).expect("idx");
                (idx, str_of(&w["why"]))
            })
            .collect();
        let got_keys: BTreeSet<&usize> = sel.why.keys().collect();
        let want_keys: BTreeSet<&usize> = want_why.keys().collect();
        if got_keys != want_keys {
            bad.push(format!(
                "{}: why for candidates {got_keys:?}, want {want_keys:?}",
                name(r)
            ));
        }
        for (idx, w) in &want_why {
            let ok = accepted_whys(r, *idx, w);
            if ok.len() > 1 {
                ambiguous += 1;
            }
            match sel.why.get(idx) {
                Some(g) if ok.contains(g) => {}
                g => bad.push(format!(
                    "{}: why[{idx}] = {g:?}, want one of {ok:?}",
                    name(r)
                )),
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} differ (allowed differences: {GO_ONLY:?}):\n{}",
        bad.len(),
        bad.join("\n")
    );
    assert!(ambiguous >= 1, "the file's ambiguous row was not reached");
}

fn gave_up_download(d: &Value) -> Download {
    Download {
        state: DownloadState::parse(d["state"].as_str().expect("state")).expect("state"),
        progress: d["progress"].as_f64().expect("progress"),
        ep_from: opt_u32(&d["ep_from"]),
        ep_to: opt_u32(&d["ep_to"]),
        episodes: (!d["episodes"].is_null()).then(|| u32s(&d["episodes"])),
        added_at: d["added_at"].as_i64().expect("added_at"),
    }
}

fn gave_up_event(e: &Value) -> EpisodeEvent {
    let to = e["to"].as_str().expect("to");
    EpisodeEvent {
        episode: u32_of(&e["episode"]),
        to: EpisodeState::parse(to).unwrap_or_else(|| panic!("state {to}")),
        actor: str_of(&e["actor"]),
        at: e["at"].as_i64().expect("at"),
    }
}

#[test]
fn gave_up_matches_go() {
    let o = oracle();
    let mut bad = Vec::new();
    for r in rows(&o, "gave_up", 200) {
        let dls: Vec<Download> = r["downloads"]
            .as_array()
            .expect("downloads")
            .iter()
            .map(gave_up_download)
            .collect();
        let hist: Vec<EpisodeEvent> = r["history"]
            .as_array()
            .expect("history")
            .iter()
            .map(gave_up_event)
            .collect();
        let got = json!({
            "dead": dls.iter().map(planner::dead).collect::<Vec<_>>(),
            "may_give_up": planner::may_give_up(&dls),
            "gave_up_episodes": planner::gave_up_episodes(&dls, &hist, &u32s(&r["eps"])),
        });
        if got != r["want"] {
            bad.push(format!("{}: got {got}, want {}", name(r), r["want"]));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn info_json_matches_go() {
    let o = oracle();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for case in rows(&o, "cases", 400) {
        // A hash the case's sources answer under two titles keeps the later title but the
        // earlier title's parse (Go upserts the title, then matches once per hash per run).
        let shared = shared_hashes(&case["call"]["sources"]);
        for rows in [
            &case["seed"]["releases"],
            &case["want"]["tables"]["releases"],
        ] {
            for row in rows.as_array().into_iter().flatten() {
                let parsed = str_of(&row["parsed_json"]);
                if parsed != "{}" && !shared.contains(&str_of(&row["infohash"])) {
                    seen.insert((str_of(&row["title"]), parsed));
                }
            }
        }
    }
    assert!(seen.len() >= 1000, "only {} stored releases", seen.len());
    let mut bad = Vec::new();
    for (title, want) in &seen {
        let got = planner::info_json(&release::parse(title));
        if &got != want {
            bad.push(format!("{title:?}:\n  got  {got}\n  want {want}"));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// The info hashes that some answer in `sources` carries under more than one title.
fn shared_hashes(sources: &Value) -> BTreeSet<String> {
    fn walk(v: &Value, titles: &mut BTreeMap<String, BTreeSet<String>>) {
        match v {
            Value::Object(m) => {
                if let (Some(Value::String(h)), Some(Value::String(t))) =
                    (m.get("infohash"), m.get("title"))
                {
                    titles.entry(h.clone()).or_default().insert(t.clone());
                }
                m.values().for_each(|x| walk(x, titles));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, titles)),
            _ => {}
        }
    }
    let mut titles = BTreeMap::new();
    walk(sources, &mut titles);
    titles
        .into_iter()
        .filter(|(_, t)| t.len() > 1)
        .map(|(h, _)| h)
        .collect()
}
