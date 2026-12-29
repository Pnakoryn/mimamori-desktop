//! The update check (#203): which answers of the feed are a newer version.

use mimamori_service::update::newer;

fn answer(tag: &str, extra: &str) -> Vec<u8> {
    format!(
        r#"{{"tag_name":"{tag}","html_url":"https://example.org/r/{tag}","body":" Fixes. "{extra}}}"#
    )
    .into_bytes()
}

#[test]
fn a_higher_version_is_offered_with_its_page_and_notes() {
    let got = newer(&answer("v0.10.0", ""), "0.9.12")
        .expect("answer")
        .expect("newer");
    assert_eq!(
        (got.version.as_str(), got.url.as_str(), got.notes.as_str()),
        ("0.10.0", "https://example.org/r/v0.10.0", "Fixes.")
    );
}

#[test]
fn the_same_an_older_and_an_unfinished_one_are_not() {
    for (tag, extra) in [
        ("v0.9.12", ""),
        ("v0.9.2", ""),
        ("v1.0.0-rc.1", ""),
        ("nightly", ""),
        ("v1.0.0", r#","draft":true"#),
        ("v1.0.0", r#","prerelease":true"#),
    ] {
        assert_eq!(
            newer(&answer(tag, extra), "0.9.12"),
            Ok(None),
            "{tag}{extra}"
        );
    }
}

#[test]
fn an_answer_that_is_no_release_is_an_error() {
    assert!(newer(b"<html>", "0.1.0").is_err());
    assert!(newer(br#"{"message":"Not Found"}"#, "0.1.0").is_err());
    // The page is opened in the browser: only a web address will do.
    let file = br#"{"tag_name":"v9.0.0","html_url":"file:///etc/passwd"}"#;
    assert!(newer(file, "0.1.0").is_err());
}

#[test]
fn long_notes_are_cut_between_characters() {
    let body = format!(
        r#"{{"tag_name":"v9.0.0","html_url":"https://e.org","body":"{}"}}"#,
        "見".repeat(5_000)
    );
    let got = newer(body.as_bytes(), "0.1.0")
        .expect("answer")
        .expect("newer");
    assert_eq!(got.notes.chars().count(), 4_001);
    assert!(got.notes.ends_with('…'));
}
