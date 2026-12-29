//! `player::play` through the service handle (step 10): the errors before any player starts.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::engine_fake::FakeEngine;
use mimamori_service::app::{Handle, StartOptions};
use mimamori_service::engine::TorrentEngine;
use mimamori_service::paths::Dirs;
use mimamori_service::player::{self, PlayError};
use mimamori_service::store::set_setting;
use serde_json::json;

fn dirs(name: &str) -> Dirs {
    let root: PathBuf =
        std::env::temp_dir().join(format!("mimamori-playflow-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let d = Dirs::under(&root);
    d.create_all().expect("dirs");
    d
}

#[tokio::test(flavor = "multi_thread")]
async fn play_needs_a_player_and_a_file() {
    let d = dirs("errors");
    let fake: Arc<dyn TorrentEngine> = Arc::new(FakeEngine::new());
    let (h, _ev) = Handle::start(
        d.clone(),
        StartOptions {
            engine: Some(fake),
            offline: true,
        },
    )
    .expect("start");

    let err = h
        .call(|st, ctx| player::play(st, ctx, 1, 4).map(|_| ()))
        .await
        .expect("call");
    assert!(matches!(err, Err(PlayError::NoPlayer)), "{err:?}");

    let program = d.db().with_file_name("my-mpv");
    std::fs::write(&program, b"").expect("fake mpv");
    let err = h
        .call(move |st, ctx| {
            let c = st.conn();
            set_setting(c, "player.kind", &json!("mpv"), 1).expect("set");
            set_setting(
                c,
                "player.path",
                &json!(program.to_str().expect("utf-8")),
                1,
            )
            .expect("set");
            player::play(st, ctx, 1, 4).map(|_| ())
        })
        .await
        .expect("call");
    match err {
        Err(
            e @ PlayError::NoFile {
                series_id: 1,
                ep: 4,
            },
        ) => {
            assert_eq!(e.to_string(), "episode 4 is not on disk");
        }
        other => panic!("expected NoFile, got {other:?}"),
    }
    h.shutdown();
}
