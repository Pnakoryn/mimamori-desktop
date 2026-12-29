//! The release-source helpers (#95, step 8), ported from mimamori v0.1.0 `internal/source`
//! (`feed.go`, `limiter.go`, `source.go`). Every row of `testdata/go-oracle/source.json` must
//! give Go's output: `parse_size`, `normalize_hash`, `magnet_hash`, `parse_retry_after`,
//! `looks_like_html`, the `Limiter` step scripts under a fake clock, and `SharedLimiter`'s
//! identity rule, which the desktop keeps as one `Arc<Limiter>` shared by the clients of a
//! site.
//!
//! Intended differences from Go, and only these (`GO_ONLY`, each pinned to the Rust value):
//! - `ParseSize` of inf, NaN or a size past `i64::MAX`: Go converts it to `i64::MIN`, Rust
//!   gives 0 (unknown).
//! - `ParseSize` of `KİB`: Go lower-cases `İ` to `i`, Rust's Unicode lower case is `i̇`, so
//!   the unit is unknown and the size 0.
//! - `ParseRetryAfter` of a second count past Go's `Duration` range (more than
//!   9223372036 s): Go's multiplication wraps, Rust gives that many seconds.
//!
//! Mappings that are not differences: Rust's `Duration` cannot be negative, so a negative
//! interval or `delay` is passed as zero. Go's limiter treats both like zero: a slot at or
//! before now is free, so the next wait is the same.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mimamori_service::source::{
    Cancel, Error, Limiter, Now, Sleep, looks_like_html, magnet_hash, normalize_hash,
    parse_retry_after, parse_size,
};
use serde_json::Value;

/// The sections of `source.json` with their number of rows.
const SECTIONS: [(&str, usize); 7] = [
    ("parse_size", 208),
    ("normalize_hash", 91),
    ("magnet_hash", 93),
    ("retry_after", 120),
    ("looks_like_html", 36),
    ("limiter", 46),
    ("shared_limiter", 2),
];

/// `parse_size` rows where Rust gives 0 and Go does not (see the module comment).
const GO_ONLY_SIZE: [&str; 9] = [
    "edge inf B",
    "edge Inf MiB",
    "edge +Inf B",
    "edge NaN B",
    "edge nan KiB",
    "edge 9.3e18 B",
    "edge 8388608 TiB",
    "edge 9223372036854775807 B",
    "edge 1 KİB",
];

/// `retry_after` rows whose second count overflows Go's `Duration`: Rust gives the seconds.
const GO_ONLY_RETRY_AFTER: [&str; 6] = [
    "edge \"9223372037\" at 1767225600",
    "edge \"99999999999\" at 1767225600",
    "edge \"9223372036854775807\" at 1767225600",
    "edge \"9223372037\" at 1800000000",
    "edge \"99999999999\" at 1800000000",
    "edge \"9223372036854775807\" at 1800000000",
];

fn oracle() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/go-oracle/source.json");
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    serde_json::from_str(&s).expect("source.json")
}

fn rows<'a>(file: &'a Value, section: &str) -> &'a [Value] {
    file[section]
        .as_array()
        .unwrap_or_else(|| panic!("section {section}"))
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str()
        .unwrap_or_else(|| panic!("{k} is not a string in {v}"))
}

fn i(v: &Value, k: &str) -> i64 {
    v[k].as_i64()
        .unwrap_or_else(|| panic!("{k} is not an integer in {v}"))
}

/// A Go `time.Duration` in nanoseconds as a Rust `Duration`; negative is zero (see the
/// module comment).
fn dur(ns: i64) -> Duration {
    u64::try_from(ns).map_or(Duration::ZERO, Duration::from_nanos)
}

/// A Rust `Duration` as Go's nanoseconds (wider, so that no row overflows it).
fn ns(d: Duration) -> i128 {
    i128::try_from(d.as_nanos()).expect("fits i128")
}

/// Fails with every mismatch, one per line.
fn assert_none(what: &str, bad: &[String], checked: usize) {
    assert!(
        bad.is_empty(),
        "{what}: {} of {checked} rows differ:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

#[test]
fn every_section_is_covered() {
    let file = oracle();
    let names: Vec<&str> = file
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    for (section, n) in SECTIONS {
        assert_eq!(rows(&file, section).len(), n, "rows of {section}");
    }
    assert_eq!(names.len(), SECTIONS.len(), "sections {names:?}");
    for name in GO_ONLY_SIZE {
        assert!(
            rows(&file, "parse_size")
                .iter()
                .any(|r| s(r, "case") == name),
            "GO_ONLY_SIZE names a missing row: {name}"
        );
    }
    for name in GO_ONLY_RETRY_AFTER {
        assert!(
            rows(&file, "retry_after")
                .iter()
                .any(|r| s(r, "case") == name),
            "GO_ONLY_RETRY_AFTER names a missing row: {name}"
        );
    }
}

#[test]
fn parse_size_matches_go() {
    let file = oracle();
    let rows = rows(&file, "parse_size");
    let mut bad = Vec::new();
    for r in rows {
        let (c, input) = (s(r, "case"), s(r, "in"));
        let want = if GO_ONLY_SIZE.contains(&c) {
            0
        } else {
            i(r, "out")
        };
        let got = parse_size(input);
        if got != want {
            bad.push(format!("{c}: parse_size({input:?}) = {got}, want {want}"));
        }
    }
    assert_none("parse_size", &bad, rows.len());
}

#[test]
fn hashes_match_go() {
    let file = oracle();
    let mut bad = Vec::new();
    let mut checked = 0;
    for (section, f) in [
        ("normalize_hash", normalize_hash as fn(&str) -> String),
        ("magnet_hash", magnet_hash),
    ] {
        for r in rows(&file, section) {
            checked += 1;
            let (c, input, want) = (s(r, "case"), s(r, "in"), s(r, "out"));
            let got = f(input);
            if got != want {
                bad.push(format!(
                    "{section} {c}: ({input:?}) = {got:?}, want {want:?}"
                ));
            }
        }
    }
    assert_none("hashes", &bad, checked);
}

#[test]
fn retry_after_matches_go() {
    let file = oracle();
    let rows = rows(&file, "retry_after");
    let mut bad = Vec::new();
    for r in rows {
        let (c, input) = (s(r, "case"), s(r, "in"));
        let now = Duration::from_secs(u64::try_from(i(r, "now_unix")).expect("now_unix"));
        let want = if GO_ONLY_RETRY_AFTER.contains(&c) {
            i128::from(input.parse::<i64>().expect("a second count")) * 1_000_000_000
        } else {
            i128::from(i(r, "out_ns"))
        };
        let got = ns(parse_retry_after(input, now));
        if got != want {
            bad.push(format!(
                "{c}: parse_retry_after({input:?}) = {got} ns, want {want}"
            ));
        }
    }
    assert_none("retry_after", &bad, rows.len());
}

#[test]
fn looks_like_html_matches_go() {
    let file = oracle();
    let rows = rows(&file, "looks_like_html");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let body = match r.get("in_b64") {
            Some(b) => STANDARD
                .decode(b.as_str().expect("in_b64"))
                .expect("base64"),
            None => s(r, "in").as_bytes().to_vec(),
        };
        let want = r["out"].as_bool().expect("out");
        if looks_like_html(&body) != want {
            bad.push(format!("{c}: looks_like_html is {}, want {want}", !want));
        }
    }
    assert_none("looks_like_html", &bad, rows.len());
}

/// The fake clock: `Sleep` records every wait it is asked for (zero included) and moves the
/// clock by it.
struct Clock {
    now: Arc<Mutex<Duration>>,
    asked: Arc<Mutex<Vec<Duration>>>,
}

impl Clock {
    fn new(start: Duration) -> Clock {
        Clock {
            now: Arc::new(Mutex::new(start)),
            asked: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn now_fn(&self) -> Now {
        let now = Arc::clone(&self.now);
        Arc::new(move || *now.lock().expect("clock"))
    }

    fn sleep_fn(&self) -> Sleep {
        let (now, asked) = (Arc::clone(&self.now), Arc::clone(&self.asked));
        Arc::new(move |d: Duration| {
            asked.lock().expect("asked").push(d);
            *now.lock().expect("clock") += d;
            Box::pin(async {})
        })
    }

    fn limiter(&self, interval: Duration) -> Limiter {
        Limiter::new(interval, self.now_fn(), self.sleep_fn())
    }

    fn now(&self) -> Duration {
        *self.now.lock().expect("clock")
    }

    /// The waits asked since the last call, summed (zero when none).
    fn take_asked(&self) -> Duration {
        self.asked.lock().expect("asked").drain(..).sum()
    }
}

/// Runs one limiter script; returns its mismatches.
async fn run_script(r: &Value) -> Vec<String> {
    let c = s(r, "case");
    let start = Duration::from_secs(u64::try_from(i(r, "start_unix")).expect("start_unix"));
    let clock = Clock::new(start);
    let lim = clock.limiter(dur(i(r, "interval_ns")));
    let mut bad = Vec::new();
    for (n, step) in r["steps"].as_array().expect("steps").iter().enumerate() {
        let op = s(step, "op");
        let (mut sleep, mut error) = (None, String::new());
        match op {
            "wait" => {
                if let Err(e) = lim.wait(&Cancel::new()).await {
                    error = e.to_string();
                }
                sleep = Some(clock.take_asked());
            }
            // Go reserves the slot and its clock then refuses to sleep; the slot Rust
            // reserves is the one `wait` would sleep for (`wait_contract` checks the rest).
            "wait_cancelled" => {
                sleep = Some(lim.reserve());
                error = Error::Cancelled.to_string();
            }
            "delay" => lim.delay(dur(i(step, "ns"))),
            "idle" => *clock.now.lock().expect("clock") += dur(i(step, "ns")),
            other => panic!("{c}: unknown op {other}"),
        }
        if let Some(d) = sleep {
            let want = i128::from(i(step, "sleep_ns"));
            if ns(d) != want {
                bad.push(format!(
                    "{c}: step {n} ({op}) waits {} ns, want {want}",
                    ns(d)
                ));
            }
        }
        if error != s(step, "error") {
            bad.push(format!(
                "{c}: step {n} ({op}) error {error:?}, want {:?}",
                s(step, "error")
            ));
        }
        let elapsed = ns(clock.now()) - ns(start);
        if elapsed != i128::from(i(step, "elapsed_ns")) {
            bad.push(format!(
                "{c}: step {n} ({op}) ends at +{elapsed} ns, want +{}",
                i(step, "elapsed_ns")
            ));
        }
    }
    bad
}

#[tokio::test(flavor = "current_thread")]
async fn limiter_matches_go() {
    let file = oracle();
    let rows = rows(&file, "limiter");
    let mut bad = Vec::new();
    for r in rows {
        bad.extend(run_script(r).await);
    }
    assert_none("limiter", &bad, rows.len());
}

/// A cancelled wait reserves its slot, asks for no sleep and fails with Go's text.
#[tokio::test(flavor = "current_thread")]
async fn wait_contract() {
    let clock = Clock::new(Duration::from_secs(1_700_000_000));
    let lim = clock.limiter(Duration::from_secs(3));
    let cancel = Cancel::new();
    cancel.cancel();
    assert!(cancel.is_cancelled());
    assert_eq!(lim.wait(&cancel).await, Err(Error::Cancelled));
    assert_eq!(
        clock.take_asked(),
        Duration::ZERO,
        "a cancelled wait sleeps"
    );
    assert_eq!(
        lim.reserve(),
        Duration::from_secs(3),
        "the slot was not reserved"
    );
    cancel.reset();
    assert!(!cancel.is_cancelled());
    assert_eq!(lim.wait(&cancel).await, Ok(()));
    assert_eq!(clock.take_asked(), Duration::from_secs(6));
    assert_eq!(lim.interval(), Duration::from_secs(3));
}

/// Go's `SharedLimiter(key, interval)`: the same key gives the same limiter, whose first
/// interval wins. The desktop builds one `Arc<Limiter>` per site and clones it, so each row
/// builds a limiter for the first call of a key and clones it for the later ones; the
/// clones must share their slots and the first interval.
#[test]
fn shared_limiter_matches_go() {
    let file = oracle();
    let rows = rows(&file, "shared_limiter");
    let mut bad = Vec::new();
    for r in rows {
        let c = s(r, "case");
        let calls = r["calls"].as_array().expect("calls");
        let same_as = r["same_as"].as_array().expect("same_as");
        let want_iv = r["interval_ns"].as_array().expect("interval_ns");
        let clock = Clock::new(Duration::from_secs(1_700_000_000));
        let mut keys: Vec<(&str, Arc<Limiter>)> = Vec::new();
        let mut got: Vec<Arc<Limiter>> = Vec::new();
        for call in calls {
            let key = s(call, "key");
            let lim = if let Some((_, l)) = keys.iter().find(|(k, _)| *k == key) {
                Arc::clone(l)
            } else {
                let l = Arc::new(clock.limiter(dur(i(call, "interval_ns"))));
                keys.push((key, Arc::clone(&l)));
                l
            };
            got.push(lim);
        }
        for (n, lim) in got.iter().enumerate() {
            let first = usize::try_from(same_as[n].as_u64().expect("same_as")).expect("index");
            if !Arc::ptr_eq(lim, &got[first]) {
                bad.push(format!("{c}: call {n} is not call {first}'s limiter"));
            }
            let want = i128::from(want_iv[n].as_i64().expect("interval_ns"));
            if ns(lim.interval()) != want {
                bad.push(format!(
                    "{c}: call {n} interval {} ns, want {want}",
                    ns(lim.interval())
                ));
            }
        }
        // Two handles of one key share the slots: after one reserves, the other waits.
        for (n, lim) in got.iter().enumerate() {
            let first = usize::try_from(same_as[n].as_u64().expect("same_as")).expect("index");
            if first == n {
                continue;
            }
            let _ = got[first].reserve();
            let wait = lim.reserve();
            if wait.is_zero() {
                bad.push(format!("{c}: call {n} does not share call {first}'s slots"));
            }
        }
    }
    assert_none("shared_limiter", &bad, rows.len());
}

#[test]
fn error_texts_match_go() {
    assert_eq!(
        Error::Blocked.to_string(),
        "source: blocked by protection page"
    );
    assert_eq!(
        Error::Status(503).to_string(),
        "source: unexpected HTTP status 503"
    );
    assert_eq!(Error::Cancelled.to_string(), "context canceled");
    for text in ["nyaa: parse feed: EOF", "store: upsert release: boom", "x"] {
        assert_eq!(Error::Parse(text.into()).to_string(), text);
        assert_eq!(Error::Store(text.into()).to_string(), text);
        assert_eq!(Error::Http(text.into()).to_string(), text);
    }
}
