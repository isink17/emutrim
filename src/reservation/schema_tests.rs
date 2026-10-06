use super::{AvdIdentity, Record, State};

pub(super) fn record(state: State) -> Record {
    Record {
        schema_version: 1,
        port: 5554,
        serial: "emulator-5554".into(),
        avd: Some(AvdIdentity {
            name: "Alpha".into(),
            path: std::env::current_dir().unwrap().join("Alpha.avd"),
        }),
        state,
    }
}

#[test]
fn record_validation_rejects_unknown_duplicate_and_ambiguous_fields() {
    for state in [
        State::Reserved,
        State::SocketsConfirmed,
        State::LaunchIntent,
        State::SpawnedUnverified,
        State::VerifiedActive,
        State::SafeAbort,
        State::Quarantined,
    ] {
        let expected = record(state);
        assert_eq!(
            Record::parse(&serde_json::to_vec(&expected).unwrap(), 5554).unwrap(),
            expected
        );
    }
    let mut value = serde_json::to_value(record(State::Reserved)).unwrap();
    for (key, bad) in [
        ("schema_version", serde_json::json!(2)),
        ("serial", serde_json::json!("emulator-5556")),
        ("state", serde_json::json!("UNKNOWN")),
        ("avd", serde_json::Value::Null),
        ("extra", serde_json::json!(true)),
    ] {
        let mut invalid = value.clone();
        invalid[key] = bad;
        assert!(Record::parse(&serde_json::to_vec(&invalid).unwrap(), 5554).is_err());
    }
    value["avd"]["path"] = serde_json::json!("relative");
    assert!(Record::parse(&serde_json::to_vec(&value).unwrap(), 5554).is_err());
    assert!(Record::parse(b"{\"schema_version\":1,\"schema_version\":1}", 5554).is_err());
    assert!(Record::parse(&vec![b' '; 16385], 5554).is_err());
    assert!(Record::parse(&serde_json::to_vec(&record(State::Reserved)).unwrap(), 5555).is_err());
}

#[test]
fn unknown_future_schema_fails_closed() {
    let mut value = serde_json::to_value(record(State::Reserved)).unwrap();
    value["schema_version"] = serde_json::json!(2);
    assert!(Record::parse(&serde_json::to_vec(&value).unwrap(), 5554).is_err());
}

#[test]
fn supported_port_range_has_exact_even_console_boundaries() {
    use super::{valid_port, CONSOLE_PORT_COUNT, FIRST_CONSOLE_PORT, LAST_CONSOLE_PORT};
    let ports: Vec<_> = (FIRST_CONSOLE_PORT..=LAST_CONSOLE_PORT)
        .step_by(2)
        .collect();
    assert_eq!(ports.len(), CONSOLE_PORT_COUNT);
    assert_eq!(ports.first(), Some(&5554));
    assert_eq!(ports.last(), Some(&5682));
    assert!(valid_port(5554));
    assert!(valid_port(5682));
    assert!(!valid_port(5555));
    assert!(!valid_port(5684));
}
