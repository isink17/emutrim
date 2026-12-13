use super::{AvdIdentity, Record, State};

pub(super) fn record(state: State) -> Record {
    let windows_job = (state == State::Retired).then(|| super::WindowsJobIdentity {
        generation: "0123456789abcdef0123456789abcdef".into(),
        process_id: Some(42),
        process_creation_ticks: Some(1234),
    });
    Record {
        schema_version: 1,
        port: 5554,
        serial: "emulator-5554".into(),
        avd: Some(AvdIdentity {
            name: "Alpha".into(),
            path: std::env::current_dir().unwrap().join("Alpha.avd"),
        }),
        state,
        windows_job,
        macos_process: None,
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
        State::Retired,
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
fn windows_job_metadata_is_optional_strict_and_state_bound() {
    let old = serde_json::to_vec(&record(State::VerifiedActive)).unwrap();
    assert!(!String::from_utf8_lossy(&old).contains("windows_job"));
    assert_eq!(
        Record::parse(&old, 5554).unwrap(),
        record(State::VerifiedActive)
    );

    let mut launch = serde_json::to_value(record(State::LaunchIntent)).unwrap();
    launch["windows_job"] = serde_json::json!({
        "generation": "0123456789abcdef0123456789abcdef",
        "process_id": null,
        "process_creation_ticks": null
    });
    assert!(Record::parse(&serde_json::to_vec(&launch).unwrap(), 5554).is_ok());

    for invalid_job in [
        serde_json::json!({"generation":"bad","process_id":null,"process_creation_ticks":null}),
        serde_json::json!({"generation":"0123456789abcdef0123456789abcdef","process_id":12,"process_creation_ticks":null}),
        serde_json::json!({"generation":"0123456789abcdef0123456789abcdef","process_id":12,"process_creation_ticks":34,"extra":true}),
    ] {
        let mut invalid = launch.clone();
        invalid["windows_job"] = invalid_job;
        assert!(Record::parse(&serde_json::to_vec(&invalid).unwrap(), 5554).is_err());
    }

    let mut spawned = launch;
    spawned["state"] = serde_json::json!("SPAWNED_UNVERIFIED");
    assert!(Record::parse(&serde_json::to_vec(&spawned).unwrap(), 5554).is_err());
}

#[test]
fn retired_requires_auditable_avd_and_complete_windows_job_identity() {
    use super::WindowsJobIdentity;
    let mut valid = record(State::Retired);
    valid.windows_job = Some(WindowsJobIdentity {
        generation: "0123456789abcdef0123456789abcdef".into(),
        process_id: Some(42),
        process_creation_ticks: Some(1234),
    });
    assert_eq!(
        Record::parse(&serde_json::to_vec(&valid).unwrap(), 5554).unwrap(),
        valid
    );
    assert_eq!(
        serde_json::to_value(State::Retired).unwrap(),
        serde_json::Value::String("RETIRED".into())
    );

    let mut no_avd = valid.clone();
    no_avd.avd = None;
    assert!(Record::parse(&serde_json::to_vec(&no_avd).unwrap(), 5554).is_err());
    let mut no_job = valid.clone();
    no_job.windows_job = None;
    assert!(Record::parse(&serde_json::to_vec(&no_job).unwrap(), 5554).is_err());
    for (process_id, process_creation_ticks) in [(None, None), (Some(42), None), (None, Some(1234))]
    {
        let mut incomplete = valid.clone();
        incomplete.windows_job.as_mut().unwrap().process_id = process_id;
        incomplete
            .windows_job
            .as_mut()
            .unwrap()
            .process_creation_ticks = process_creation_ticks;
        assert!(Record::parse(&serde_json::to_vec(&incomplete).unwrap(), 5554).is_err());
    }
}

#[test]
fn safe_abort_still_has_no_post_intent_job_identity() {
    let mut safe_abort = record(State::SafeAbort);
    safe_abort.windows_job = None;
    assert!(Record::parse(&serde_json::to_vec(&safe_abort).unwrap(), 5554).is_ok());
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

#[test]
fn macos_process_identity_is_only_valid_after_verification() {
    let owner = super::MacosProcessIdentity {
        pid: 42,
        start_time: "Mon Nov 23 21:04:24 2026".into(),
    };
    for state in [State::VerifiedActive, State::Retired, State::Quarantined] {
        let mut valid = record(state);
        valid.windows_job = None;
        valid.macos_process = Some(owner.clone());
        let parsed = Record::parse(&serde_json::to_vec(&valid).unwrap(), 5554);
        if cfg!(windows) {
            assert!(parsed.is_err());
        } else {
            assert_eq!(parsed.unwrap(), valid);
        }
    }
    for state in [
        State::Reserved,
        State::SocketsConfirmed,
        State::LaunchIntent,
        State::SpawnedUnverified,
    ] {
        let mut invalid = record(state);
        invalid.macos_process = Some(owner.clone());
        assert!(Record::parse(&serde_json::to_vec(&invalid).unwrap(), 5554).is_err());
    }
    let mut both = record(State::Retired);
    both.macos_process = Some(owner.clone());
    assert!(Record::parse(&serde_json::to_vec(&both).unwrap(), 5554).is_err());
    let mut anonymous = record(State::Retired);
    anonymous.windows_job = None;
    assert!(Record::parse(&serde_json::to_vec(&anonymous).unwrap(), 5554).is_err());
    for (pid, start_time) in [(0, "Mon"), (42, ""), (42, "bad\ntime")] {
        let mut invalid = record(State::VerifiedActive);
        invalid.macos_process = Some(super::MacosProcessIdentity {
            pid,
            start_time: start_time.into(),
        });
        assert!(Record::parse(&serde_json::to_vec(&invalid).unwrap(), 5554).is_err());
    }
}

#[test]
fn windows_never_accepts_macos_process_identity() {
    let mut retired = record(State::Retired);
    assert!(!retired.has_foreign_identity(true));
    retired.windows_job = None;
    retired.macos_process = Some(super::MacosProcessIdentity {
        pid: 42,
        start_time: "Mon Nov 23 21:04:24 2026".into(),
    });
    assert!(retired.has_foreign_identity(true));
    assert!(!retired.has_foreign_identity(false));
}
