//! The Downloads screen: rows, sections, header and the actions they yield.

use std::collections::BTreeMap;

use mimamori_desktop::screen::Action;
use mimamori_desktop::screen::downloads::{Message, Request, State};
use mimamori_service::app::AppEvent;
use mimamori_service::engine::managed::{RowState, Snapshot, TorrentRow};

fn row(hash: &str, name: &str) -> TorrentRow {
    TorrentRow {
        infohash: hash.into(),
        name: name.into(),
        series_id: None,
        state: RowState::Downloading,
        finished: false,
        progress: 0.0,
        have_bytes: 0,
        total_bytes: 0,
        down_bps: 0,
        up_bps: 0,
        ratio: 0.0,
        seed_ratio_limit: 0.0,
        seeded_secs: 0,
        seed_time_limit_secs: 0,
    }
}

fn state(snap: Snapshot) -> State {
    let mut st = State::default();
    let titles = BTreeMap::from([(1, "Frieren".to_string())]);
    st.update(Message::Loaded(Ok(titles)));
    st.event(&AppEvent::Torrents(snap));
    st
}

fn snap(rows: Vec<TorrentRow>) -> Snapshot {
    Snapshot {
        rows,
        ..Snapshot::default()
    }
}

#[test]
fn downloading_row() {
    let r = TorrentRow {
        series_id: Some(1),
        progress: 0.42,
        have_bytes: 588_000_000,
        total_bytes: 1_400_000_000,
        down_bps: 1_200_000,
        up_bps: 50_000,
        ..row("aa", "[Group] Frieren - 07")
    };
    let st = state(snap(vec![r]));
    let mut ui = iced_test::simulator(st.view());
    for t in [
        "Downloading",
        "Frieren",
        "[Group] Frieren - 07",
        "1.4 GB",
        "42 %",
        "down 1.2 MB/s  up 50 KB/s",
        "Pause",
        "Open folder",
    ] {
        assert!(ui.find(t).is_ok(), "{t}");
    }
    assert!(ui.find("Seeding").is_err());
}

#[test]
fn seeding_ratio() {
    let seeding = |limit| TorrentRow {
        finished: true,
        state: RowState::Seeding,
        progress: 1.0,
        total_bytes: 1_000_000_000,
        ratio: 0.8,
        seed_ratio_limit: limit,
        ..row("bb", "done")
    };
    let st = state(snap(vec![seeding(1.0)]));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("Seeding").is_ok());
    assert!(ui.find("ratio 0.80 / 1.00").is_ok());
    let st = state(snap(vec![seeding(0.0)]));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("ratio 0.80").is_ok());
}

#[test]
fn header_limits_and_pause_all() {
    let s = Snapshot {
        down_bps: 10_900_000,
        up_bps: 925_000,
        down_limit: Some(20_000_000),
        ..Snapshot::default()
    };
    let mut st = state(s.clone());
    let mut ui = iced_test::simulator(st.view());
    assert!(
        ui.find("down 10.9 MB/s / 20.0 MB/s limit  up 925 KB/s")
            .is_ok()
    );
    assert!(ui.click("Pause all").is_ok());
    let msgs: Vec<_> = ui.into_messages().collect();
    assert_eq!(msgs, vec![Message::PauseAll]);
    assert!(matches!(
        st.update(msgs[0].clone()),
        Action::Request(Request::PauseAll)
    ));

    let mut st = state(Snapshot {
        paused_all: true,
        ..s
    });
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.click("Resume all").is_ok());
    let msgs: Vec<_> = ui.into_messages().collect();
    assert!(matches!(
        st.update(msgs[0].clone()),
        Action::Request(Request::ResumeAll)
    ));
}

#[test]
fn paused_row_and_open_folder() {
    let r = TorrentRow {
        state: RowState::Paused,
        ..row("cc", "paused one")
    };
    let mut st = state(snap(vec![r]));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("Paused").is_ok());
    assert!(ui.click("Resume").is_ok());
    let msgs: Vec<_> = ui.into_messages().collect();
    assert!(matches!(
        st.update(msgs[0].clone()),
        Action::Request(Request::Resume(h)) if h == "cc"
    ));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.click("Open folder").is_ok());
    let msgs: Vec<_> = ui.into_messages().collect();
    assert!(matches!(
        st.update(msgs[0].clone()),
        Action::Request(Request::OpenFolder(h)) if h == "cc"
    ));
}

#[test]
fn empty_and_zero_total() {
    let st = state(Snapshot::default());
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("No downloads.").is_ok());

    let st = state(snap(vec![row("dd", "no metadata")]));
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("0 B").is_ok());
    assert!(ui.find("0 %").is_ok());
}

#[test]
fn error_line_and_actions() {
    let s = Snapshot {
        error: Some("boom".into()),
        ..Snapshot::default()
    };
    let st = state(s);
    let mut ui = iced_test::simulator(st.view());
    assert!(ui.find("The downloads could not be read: boom").is_ok());

    let mut st = State::default();
    assert!(matches!(
        st.update(Message::Folder(Ok(None))),
        Action::Say(m) if m == "This download has no folder yet."
    ));
}

/// Click `label`, feed the messages back, and return the last action.
fn press(st: &mut State, label: &str) -> Action<Request> {
    let mut ui = iced_test::simulator(st.view());
    ui.click(label).unwrap_or_else(|_| panic!("click {label}"));
    let msgs: Vec<_> = ui.into_messages().collect();
    msgs.into_iter().fold(Action::None, |_, m| st.update(m))
}

#[test]
fn a_magnet_is_added_and_the_box_cleared() {
    let mut st = state(snap(Vec::new()));
    assert_eq!(press(&mut st, "Add"), Action::None);
    st.update(Message::Magnet("magnet:?xt=x".into()));
    assert_eq!(
        press(&mut st, "Add"),
        Action::Request(Request::AddMagnet("magnet:?xt=x".into()))
    );
    // A refused link stays in the box.
    assert_eq!(
        st.update(Message::Added(Err("not a magnet".into()))),
        Action::Say("not a magnet".into())
    );
    assert_eq!(
        press(&mut st, "Add"),
        Action::Request(Request::AddMagnet("magnet:?xt=x".into()))
    );
    st.update(Message::Added(Ok(())));
    assert_eq!(press(&mut st, "Add"), Action::None);
    assert_eq!(
        press(&mut st, "Open .torrent file…"),
        Action::Request(Request::PickFile)
    );
}

#[test]
fn remove_asks_about_the_files_first() {
    let mut st = state(snap(vec![row("aa", "One")]));
    assert_eq!(press(&mut st, "Remove"), Action::None);
    assert_eq!(press(&mut st, "Cancel"), Action::None);
    press(&mut st, "Remove");
    assert_eq!(
        press(&mut st, "Keep the files"),
        Action::Request(Request::Remove {
            hash: "aa".into(),
            delete_files: false
        })
    );
    press(&mut st, "Remove");
    assert_eq!(
        press(&mut st, "Delete the files"),
        Action::Request(Request::Remove {
            hash: "aa".into(),
            delete_files: true
        })
    );
}
