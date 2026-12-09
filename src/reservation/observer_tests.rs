use super::{inventory_items, ReservationInfo};
use crate::reservation_schema::{AvdIdentity, Record, State};

#[test]
fn observer_preserves_unknown_and_quarantine_semantics() {
    let record = Record {
        schema_version: 1,
        port: 5554,
        serial: "emulator-5554".into(),
        avd: Some(AvdIdentity {
            name: "Alpha".into(),
            path: std::env::current_dir().unwrap().join("Alpha.avd"),
        }),
        state: State::Quarantined,
        windows_job: None,
        macos_process: None,
    };
    let items = inventory_items(vec![
        ReservationInfo {
            port: 5554,
            adb_port: 5555,
            record: Some(record),
            locked: None,
            reason: None,
        },
        ReservationInfo {
            port: 5556,
            adb_port: 5557,
            record: None,
            locked: None,
            reason: Some("invalid: bad record".into()),
        },
    ]);
    assert_eq!(items[0].state, "quarantined");
    assert!(items[0].quarantined);
    assert_eq!(items[0].locked, None);
    assert_eq!(items[1].state, "invalid");
    assert!(!items[1].quarantined);
}

#[test]
fn observer_reports_retired_with_auditable_identity_and_without_quarantine() {
    let record = Record {
        schema_version: 1,
        port: 5554,
        serial: "emulator-5554".into(),
        avd: Some(AvdIdentity {
            name: "Alpha".into(),
            path: std::env::current_dir().unwrap().join("Alpha.avd"),
        }),
        state: State::Retired,
        windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
            generation: "0123456789abcdef0123456789abcdef".into(),
            process_id: Some(42),
            process_creation_ticks: Some(1234),
        }),
        macos_process: None,
    };
    let item = inventory_items(vec![ReservationInfo {
        port: 5554,
        adb_port: 5555,
        record: Some(record),
        locked: Some(false),
        reason: None,
    }])
    .remove(0);
    assert_eq!(item.state, "retired");
    assert!(!item.quarantined);
    assert_eq!(item.avd_name.as_deref(), Some("Alpha"));
    assert!(item.avd_path.is_some());
}

#[test]
fn never_used_safe_abort_is_reported_as_unused_not_unknown() {
    let item = inventory_items(vec![ReservationInfo {
        port: 5590,
        adb_port: 5591,
        record: Some(Record {
            schema_version: 1,
            port: 5590,
            serial: "emulator-5590".into(),
            avd: None,
            state: State::SafeAbort,
            windows_job: None,
            macos_process: None,
        }),
        locked: None,
        reason: None,
    }])
    .remove(0);
    assert_eq!(item.state, "unused");
    assert!(!item.quarantined);
}
