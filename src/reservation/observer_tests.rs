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
