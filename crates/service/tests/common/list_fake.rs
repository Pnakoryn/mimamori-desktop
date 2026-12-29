//! The `AniList` account and metadata provider of `store_listsync.json` and `store_follow.json`
//! (#68): Rust twins of mimamori's `animelisttest.Fake` and `metadatatest.Fake` as the Go
//! generators wrap them. They record every call the way the generators do (`want.calls`,
//! `want.metadata_calls`), so a test compares the calls and the list afterwards
//! (`want.list_after`) with Go's.

use std::cell::{Cell, RefCell};

use mimamori_core::metadata::{ExternalId, Media};
use mimamori_service::listsync::{
    Account, Entry, EntryUpdate, ListService, MediaLookup, NotFound, STATUSES, ServiceError,
};
use serde_json::{Value, json};

/// An `{"namespace", "id"}` object.
pub fn ext_id(v: &Value) -> ExternalId {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("external id {v}: {e}"))
}

pub fn ext_id_json(id: &ExternalId) -> Value {
    json!({"namespace": id.namespace, "id": id.id})
}

/// A media in the shape of `metadata.json`.
pub fn media(v: &Value) -> Media {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("media {v}: {e}"))
}

/// A list entry; the fields Go's entries do not have keep their defaults.
pub fn entry(v: &Value) -> Entry {
    Entry {
        id: ext_id(&v["id"]),
        ids: v["ids"]
            .as_array()
            .expect("entry ids")
            .iter()
            .map(ext_id)
            .collect(),
        status: v["status"].as_str().expect("entry status").to_owned(),
        progress: v["progress"].as_i64().expect("entry progress"),
        media: media(&v["media"]),
        ..Entry::default()
    }
}

pub fn entries(v: &Value) -> Vec<Entry> {
    v.as_array()
        .map_or_else(Vec::new, |a| a.iter().map(entry).collect())
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array().map_or_else(Vec::new, |a| {
        a.iter()
            .map(|s| s.as_str().expect("string").to_owned())
            .collect()
    })
}

/// An entry as the generators write it (`FollowResult.entry`).
pub fn entry_json(e: &Entry) -> Value {
    json!({
        "id": ext_id_json(&e.id),
        "ids": e.ids.iter().map(ext_id_json).collect::<Vec<_>>(),
        "status": e.status,
        "progress": e.progress,
        "media": media_json(&e.media),
    })
}

pub fn media_json(m: &Media) -> Value {
    json!({
        "id": ext_id_json(&m.id),
        "ids": m.ids.iter().map(ext_id_json).collect::<Vec<_>>(),
        "titles": m.titles.iter().map(|t| json!({"text": t.text, "kind": t.kind})).collect::<Vec<_>>(),
        "format": m.format,
        "status": m.status,
        "episodes": m.episodes,
        "next_airing": m.next_airing.map(|a| json!({"episode": a.episode, "at_unix": a.at})),
        "year": m.year,
        "relations": m.relations.iter()
            .map(|r| json!({"type": r.kind, "target": ext_id_json(&r.target)}))
            .collect::<Vec<_>>(),
        "cover": m.cover,
    })
}

fn opt_error(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// The account (`call.list`): `animelisttest.Fake` holding `entries`, able to add `known` and
/// its entries' media (also after they were deleted).
pub struct FakeList {
    entries: RefCell<Vec<Entry>>,
    known: Vec<Media>,
    writable: bool,
    score_format: String,
    unauthorized: bool,
    list_error: Option<String>,
    save_error: Option<String>,
    delete_error: Option<String>,
    calls: RefCell<Vec<Value>>,
    viewer_calls: Cell<usize>,
}

impl FakeList {
    /// The account of a `call.list` object.
    pub fn from_call(v: &Value) -> FakeList {
        let entries = entries(&v["entries"]);
        // NewFake knows its entries' media; AddMedia (`known`) replaces them.
        let mut known: Vec<Media> = v["known"]
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().map(media).collect());
        for e in &entries {
            if !known.iter().any(|m| m.id == e.id) {
                known.push(e.media.clone());
            }
        }
        FakeList {
            entries: RefCell::new(entries),
            known,
            writable: v["writable"].as_bool().unwrap_or(true),
            score_format: v["score_format"].as_str().unwrap_or("").to_owned(),
            unauthorized: false,
            list_error: opt_error(&v["list_error"]),
            save_error: opt_error(&v["save_error"]),
            delete_error: opt_error(&v["delete_error"]),
            calls: RefCell::new(Vec::new()),
            viewer_calls: Cell::new(0),
        }
    }

    /// An empty account for `ScoreFormat`: its format, and whether Viewer fails.
    pub fn viewer_only(score_format: &str, unauthorized: bool) -> FakeList {
        let mut f = FakeList::from_call(&Value::Null);
        score_format.clone_into(&mut f.score_format);
        f.unauthorized = unauthorized;
        f
    }

    pub fn calls(&self) -> Vec<Value> {
        self.calls.borrow().clone()
    }

    pub fn viewer_calls(&self) -> usize {
        self.viewer_calls.get()
    }

    /// The entries after the call: ID, status and progress (`want.list_after`).
    pub fn after(&self) -> Vec<Value> {
        self.entries
            .borrow()
            .iter()
            .map(|e| json!({"id": ext_id_json(&e.id), "status": e.status, "progress": e.progress}))
            .collect()
    }
}

impl ListService for FakeList {
    fn can_write(&self) -> bool {
        self.writable
    }

    fn viewer(&self) -> Result<Account, ServiceError> {
        self.calls.borrow_mut().push(json!({"op": "viewer"}));
        self.viewer_calls.set(self.viewer_calls.get() + 1);
        if self.unauthorized {
            return Err("fake list: credentials rejected".into());
        }
        Ok(Account {
            id: "1".into(),
            name: "tester".into(),
            score_format: self.score_format.clone(),
        })
    }

    fn list(&self, statuses: &[&str]) -> Result<Vec<Entry>, ServiceError> {
        self.calls
            .borrow_mut()
            .push(json!({"op": "list", "statuses": statuses}));
        if let Some(e) = &self.list_error {
            return Err(e.clone().into());
        }
        Ok(self
            .entries
            .borrow()
            .iter()
            .filter(|e| statuses.is_empty() || statuses.contains(&e.status.as_str()))
            .cloned()
            .collect())
    }

    fn save_entry(&self, id: &ExternalId, update: &EntryUpdate) -> Result<Entry, ServiceError> {
        self.calls.borrow_mut().push(json!({
            "op": "save_entry", "id": ext_id_json(id), "status": update.status,
            "progress": update.progress,
        }));
        if let Some(e) = &self.save_error {
            return Err(e.clone().into());
        }
        if !STATUSES.contains(&update.status.as_str()) {
            return Err(format!("fake list: unknown status {:?}", update.status).into());
        }
        let mut entries = self.entries.borrow_mut();
        let i = if let Some(i) = entries.iter().position(|e| &e.id == id) {
            i
        } else {
            let m = self
                .known
                .iter()
                .find(|m| &m.id == id)
                .ok_or_else(|| NotFound(format!("fake list: {id}: not found")))?;
            entries.push(Entry {
                id: m.id.clone(),
                ids: m.ids.clone(),
                media: m.clone(),
                ..Entry::default()
            });
            entries.len() - 1
        };
        let e = &mut entries[i];
        e.status.clone_from(&update.status);
        if let Some(p) = update.progress {
            e.progress = p;
        }
        Ok(e.clone())
    }

    fn delete_entry(&self, id: &ExternalId) -> Result<(), ServiceError> {
        self.calls
            .borrow_mut()
            .push(json!({"op": "delete_entry", "id": ext_id_json(id)}));
        if let Some(e) = &self.delete_error {
            return Err(e.clone().into());
        }
        if id.namespace != "anilist" {
            return Err(NotFound(format!("fake list: {id}: not found")).into());
        }
        self.entries.borrow_mut().retain(|e| &e.id != id);
        Ok(())
    }
}

/// The metadata provider (`call.metadata`): `metadatatest.Fake`, which resolves `AniList` and
/// `MyAnimeList` IDs; records the IDs of every lookup.
pub struct FakeMeta {
    media: Vec<Media>,
    unavailable: bool,
    calls: RefCell<Vec<Value>>,
}

impl FakeMeta {
    pub fn from_call(v: &Value) -> FakeMeta {
        FakeMeta {
            media: v["media"]
                .as_array()
                .map_or_else(Vec::new, |a| a.iter().map(media).collect()),
            unavailable: v["unavailable"].as_bool().unwrap_or(false),
            calls: RefCell::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<Value> {
        self.calls.borrow().clone()
    }
}

impl MediaLookup for FakeMeta {
    fn lookup(&self, ids: &[ExternalId]) -> Result<Vec<Media>, ServiceError> {
        self.calls
            .borrow_mut()
            .push(Value::from_iter(ids.iter().map(ext_id_json)));
        if self.unavailable {
            return Err("fake metadata: unavailable".into());
        }
        Ok(self
            .media
            .iter()
            .filter(|m| {
                ids.iter().any(|id| {
                    m.ids
                        .iter()
                        .find(|x| x.namespace == id.namespace)
                        .is_some_and(|x| x.id == id.id)
                })
            })
            .cloned()
            .collect())
    }
}

/// A case's error flags as the generators write them (`want.refused`, ...): false when absent.
pub fn flag(want: &Value, name: &str) -> bool {
    want[name].as_bool().unwrap_or(false)
}
