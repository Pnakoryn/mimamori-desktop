//! The folder and override edits of `store_library.json` (#51), shared by
//! `store_library_edits.rs` and `store_library_guard.rs`. Include it with
//! `#[path = "common/library_edit_ops.rs"] mod library_edit_ops;` next to `mod common;`
//! and `library_ops`.
#![allow(dead_code)]

use mimamori_core::layout::ShowMapping;
use mimamori_core::library::FileOverride;
use mimamori_service::layout;
use mimamori_service::library;
use mimamori_service::store::{Error, delete_file_override, set_file_override, set_show_mapping};
use serde_json::{Value, json};

use crate::common::ROOT_ID;
use crate::common::library::{Replay, StepResult};
use crate::library_ops::int;

/// The steps [`run_edit`] runs.
pub const EDITS: [&str; 6] = [
    "map_folder",
    "ensure_folder",
    "set_override",
    "delete_override",
    "set_show_mapping",
    "derive",
];

fn text(r: Result<(), Error>) -> StepResult {
    r.map(|()| Value::Null).map_err(|e| e.to_string())
}

/// Runs one edit step; `None` for a step it does not cover.
pub fn run_edit(r: &mut Replay<'_>, step: &Value, now: i64) -> Option<StepResult> {
    let s = |k: &str| step[k].as_str().unwrap_or_else(|| panic!("{k} in {step}"));
    let out = match step["op"].as_str().expect("op") {
        "map_folder" => text(library::map_folder(
            &mut r.st,
            int(step, "series_id"),
            s("dir"),
        )),
        "ensure_folder" => {
            match library::ensure_folder(&mut r.st, s("template"), int(step, "series_id"), now) {
                Ok(abs) => {
                    let rel = abs
                        .strip_prefix(&r.tree.root)
                        .expect("folder inside the root");
                    Ok(json!(rel.to_str().expect("utf-8")))
                }
                // Go wrapped the store's error; the port keeps the kind.
                Err(Error::NotFound) => Err("library: ensure folder: store: not found".to_owned()),
                Err(e) => Err(e.to_string()),
            }
        }
        "set_override" => text(set_file_override(
            r.st.conn(),
            &FileOverride {
                root_id: ROOT_ID,
                path: s("path").to_owned(),
                kind: s("kind").to_owned(),
                series_id: step["series_id"].as_i64().unwrap_or(0),
                ep_from: step["ep_from"].as_f64().unwrap_or(0.0),
                ep_to: step["ep_to"].as_f64().unwrap_or(0.0),
                created_at: now,
            },
        )),
        "delete_override" => text(delete_file_override(r.st.conn(), ROOT_ID, s("path"))),
        "set_show_mapping" => text(set_show_mapping(
            r.st.conn(),
            int(step, "series_id"),
            &ShowMapping {
                title: s("title").to_owned(),
                season: step["season"].as_i64(),
                ep_offset: int(step, "ep_offset"),
                source: s("source").to_owned(),
            },
        )),
        "derive" => layout::derive(r.st.conn())
            .map(|n| json!(n))
            .map_err(|e| e.to_string()),
        _ => return None,
    };
    Some(out)
}
