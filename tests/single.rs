//! Single instance (docs/decisions/2026-12-13-7-workspace-runtime.md, "Single instance"): a
//! second start finds the first, asks it to show its window and is told to exit.

use std::sync::mpsc;
use std::time::Duration;

use mimamori_desktop::single::{Claim, claim, serve};

#[test]
fn a_second_start_hands_over_to_the_first() {
    let socket = format!("mimamori-desktop-test-{}.sock", std::process::id());
    let Claim::First(listener) = claim(&socket).expect("first claim") else {
        panic!("the first start must listen");
    };
    let (tx, rx) = mpsc::channel();
    let _server = serve(listener, move || {
        let _ = tx.send(());
    });
    assert!(matches!(
        claim(&socket).expect("second claim"),
        Claim::Second
    ));
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the first start is asked to show its window");
    assert!(matches!(
        claim(&socket).expect("third claim"),
        Claim::Second
    ));
    rx.recv_timeout(Duration::from_secs(5))
        .expect("again for a third start");
}
