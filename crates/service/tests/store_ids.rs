//! The `external_ids`, `id_conflicts` and `external_id_rejections` functions the Go oracle
//! does not call (mimamori v0.1.0 `internal/store/ids.go`): status changes, held series,
//! listing, and the error paths.

use mimamori_service::store::{
    self, Error, ExternalId, IdConflict, Rejection, Store, delete_external_id, held_series,
    list_id_conflicts, list_rejections, put_external_id, record_id_conflict, reject_external_id,
    set_id_conflict_status, upsert_series,
};

fn conflict(kind: &str, id: &str, series: i64, other: i64, hold: bool) -> IdConflict {
    IdConflict {
        kind: kind.into(),
        namespace: "mal".into(),
        external_id: id.into(),
        series_id: series,
        other_series_id: other,
        source: "list:anilist".into(),
        hold,
        detail: format!("d{id}"),
        ..IdConflict::default()
    }
}

#[test]
fn conflict_status_and_held_series() {
    let mut st = Store::open_in_memory().expect("store");
    st.transaction(|c| {
        let a = record_id_conflict(c, &conflict("taken", "1", 5, 7, true), 100)?;
        let b = record_id_conflict(c, &conflict("differs", "2", 5, 0, true), 100)?;
        record_id_conflict(c, &conflict("taken", "3", 8, 9, false), 100)?;
        assert_eq!((a.id, b.id, a.status.as_str()), (1, 2, "open"));
        assert_eq!(a.series(), vec![5, 7]);
        assert_eq!(b.series(), vec![5]);

        set_id_conflict_status(c, b.id, "resolved", "kept apart", 200)?;
        assert!(matches!(
            set_id_conflict_status(c, 99, "resolved", "", 200),
            Err(Error::NotFound)
        ));
        let resolved = list_id_conflicts(c, "resolved")?;
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            (resolved[0].resolution.as_str(), resolved[0].updated_at),
            ("kept apart", 200)
        );
        assert_eq!(list_id_conflicts(c, "")?.len(), 3);

        // Only open holding conflicts hold, each of their series.
        let held = held_series(c)?;
        let reason = "ID conflict #1: d1; merge the series or keep them apart".to_owned();
        assert_eq!(
            held.into_iter().collect::<Vec<_>>(),
            vec![(5, vec![reason.clone()]), (7, vec![reason])]
        );
        Ok(())
    })
    .expect("transaction");
}

#[test]
fn external_ids_and_rejections() {
    let mut st = Store::open_in_memory().expect("store");
    st.transaction(|c| {
        upsert_series(c, 5, 10)?;
        let e = ExternalId {
            namespace: "mal".into(),
            id: "1".into(),
            series_id: 5,
            source: "user".into(),
            entry: true,
            updated_at: 0,
        };
        put_external_id(c, &e, 20)?;
        assert_eq!(
            store::get_external_id(c, "mal", "1")?,
            ExternalId {
                updated_at: 20,
                ..e.clone()
            }
        );
        for bad in [
            ExternalId {
                namespace: String::new(),
                ..e.clone()
            },
            ExternalId {
                series_id: 0,
                ..e.clone()
            },
        ] {
            let err = put_external_id(c, &bad, 20).expect_err("incomplete");
            assert_eq!(
                err.to_string(),
                format!("store: incomplete external ID {}:{}", bad.namespace, bad.id)
            );
        }
        delete_external_id(c, "mal", "1")?;
        assert!(matches!(
            delete_external_id(c, "mal", "1"),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            store::get_external_id(c, "mal", "1"),
            Err(Error::NotFound)
        ));

        reject_external_id(c, "mal", "1", 5, 30)?;
        reject_external_id(c, "mal", "1", 5, 40)?;
        assert_eq!(
            list_rejections(c)?,
            vec![Rejection {
                namespace: "mal".into(),
                id: "1".into(),
                series_id: 5
            }]
        );
        Ok(())
    })
    .expect("transaction");
}
