//! A release source that answers from a table (#95): the Rust twin of the fake sources of
//! mimamori's step-8 store generators (`poSource` in `store_planner_oracle_test.go`). It answers
//! a query by its `describeQuery` key (`key_of`), or fails with the error text listed under
//! that key; it records every query it receives; and before answering it stores each returned
//! release that has an info hash, as the real sources do, under its own name and seen at `now`.
//!
//! The store write goes through a second connection to the same database file (`with_store`),
//! as a real source's store adapter does, so the planner under test sees the rows when it
//! records a release's match.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use mimamori_service::source::{Capabilities, Error, Query, Release, Source};
use mimamori_service::store::{self, Store};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Any number (or null, for an `Option`) of the oracle as the type the field has.
pub fn num<T: DeserializeOwned>(v: &Value) -> T {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("number {v}: {e}"))
}

fn text(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

/// Go's `describeQuery`: the key a fake answers by, and the `key` of a recorded query.
pub fn key_of(q: &Query) -> String {
    match (q.user.as_str(), q.text.as_str(), q.category.as_str()) {
        (u, t, _) if !u.is_empty() && !t.is_empty() => format!("u={u} {t}"),
        (u, _, _) if !u.is_empty() => format!("u={u}"),
        (_, t, _) if !t.is_empty() => t.to_owned(),
        (_, _, "") => "latest feed".to_owned(),
        (_, _, c) => format!("c={c}"),
    }
}

/// A query in the oracle's shape (`poQueryJSON`).
pub fn query_json(q: &Query) -> Value {
    json!({"key": key_of(q), "text": q.text, "user": q.user, "category": q.category,
        "filter": q.filter, "season": q.season, "episode": q.episode})
}

/// A release of the oracle (`poRelJSON`; the hash is `infohash`, or `info_hash` in
/// `store_manual.json`).
pub fn release(v: &Value) -> Release {
    let hash = v.get("infohash").or_else(|| v.get("info_hash"));
    Release {
        source: text(&v["source"]),
        info_hash: text(hash.unwrap_or_else(|| panic!("release without a hash key: {v}"))),
        title: text(&v["title"]),
        link: text(&v["link"]),
        view_url: text(&v["view_url"]),
        category: text(&v["category"]),
        size: num(&v["size"]),
        seeders: num(&v["seeders"]),
        leechers: num(&v["leechers"]),
        downloads: num(&v["downloads"]),
        trusted: v["trusted"].as_bool().expect("trusted"),
        remake: v["remake"].as_bool().expect("remake"),
        pub_date: num(&v["pub_date"]),
    }
}

/// A release in the oracle's shape (`poRelJSON`).
pub fn release_json(r: &Release) -> Value {
    json!({"source": r.source, "infohash": r.info_hash, "title": r.title, "link": r.link,
        "view_url": r.view_url, "category": r.category, "size": r.size, "seeders": r.seeders,
        "leechers": r.leechers, "downloads": r.downloads, "trusted": r.trusted,
        "remake": r.remake, "pub_date": r.pub_date})
}

/// The oracle's capabilities object; null (a source that declares none) is all false.
pub fn capabilities(v: &Value) -> Capabilities {
    if v.is_null() {
        return Capabilities::default();
    }
    let f = |k: &str| {
        v[k].as_bool()
            .unwrap_or_else(|| panic!("capability {k}: {v}"))
    };
    Capabilities {
        text_search: f("text_search"),
        latest_feed: f("latest_feed"),
        uploader: f("uploader"),
        category: f("category"),
        filter: f("filter"),
        info_hash: f("info_hash"),
        seeders: f("seeders"),
        trusted: f("trusted"),
    }
}

pub struct FakeSource {
    name: String,
    caps: Capabilities,
    answers: BTreeMap<String, Vec<Release>>,
    errors: BTreeMap<String, String>,
    store: Option<Mutex<Store>>,
    now: i64,
    calls: Mutex<Vec<Query>>,
}

impl FakeSource {
    pub fn new(
        name: &str,
        caps: Capabilities,
        answers: BTreeMap<String, Vec<Release>>,
        errors: BTreeMap<String, String>,
    ) -> FakeSource {
        FakeSource {
            name: name.to_owned(),
            caps,
            answers,
            errors,
            store: None,
            now: 0,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Stores what it answers in the database at `db`, seen at `now`.
    pub fn with_store(mut self, db: &Path, now: i64) -> FakeSource {
        self.store = Some(Mutex::new(
            Store::open(db).expect("open the fake's connection"),
        ));
        self.now = now;
        self
    }

    /// A source of `store_planner.json` (`{name, capabilities, answers, errors}`).
    pub fn from_planner(v: &Value) -> FakeSource {
        let answers = v["answers"]
            .as_object()
            .expect("answers")
            .iter()
            .map(|(k, rs)| {
                let rels = rs.as_array().expect("answer").iter().map(release).collect();
                (k.clone(), rels)
            })
            .collect();
        let errors = v["errors"]
            .as_object()
            .expect("errors")
            .iter()
            .map(|(k, e)| (k.clone(), text(e)))
            .collect();
        FakeSource::new(
            &text(&v["name"]),
            capabilities(&v["capabilities"]),
            answers,
            errors,
        )
    }

    /// The queries received, in order.
    pub fn calls(&self) -> Vec<Query> {
        self.calls.lock().expect("calls").clone()
    }
}

impl Source for FakeSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn search(&self, q: &Query) -> Result<Vec<Release>, Error> {
        self.calls.lock().expect("calls").push(q.clone());
        let key = key_of(q);
        if let Some(msg) = self.errors.get(&key) {
            return Err(Error::Http(msg.clone()));
        }
        let rels = self.answers.get(&key).cloned().unwrap_or_default();
        if let Some(st) = &self.store {
            let st = st.lock().expect("store");
            for r in rels.iter().filter(|r| !r.info_hash.is_empty()) {
                let stored = Release {
                    source: self.name.clone(),
                    ..r.clone()
                };
                store::upsert_release(st.conn(), &stored.to_stored(), self.now)
                    .map_err(|e| Error::Store(e.to_string()))?;
            }
        }
        Ok(rels)
    }

    fn capabilities(&self) -> Capabilities {
        self.caps
    }
}
