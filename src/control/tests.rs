use super::*;
use crate::managed::operation::{Operation, View};

fn evidence() -> Evidence {
    Evidence {
        managed: Ok(vec!["A".into(), "B".into()]),
        external: vec!["Pixel".into()],
        processes: Ok(Vec::new()),
        adb: Ok(Vec::new()),
        reservations: Ok(Vec::new()),
        pending_resets: Ok(Vec::new()),
        operations: BTreeMap::new(),
        limit: Ok(LimitStatus {
            effective: 2,
            configured: 2,
            command: None,
            ceiling: 10,
            in_use: 0,
            active: Vec::new(),
        }),
        metadata: BTreeMap::from([(
            ("managed", "A".to_owned()),
            crate::avd::InventoryMetadata {
                api: Some("37.0".into()),
                ram_mb: Some(4096),
            },
        )]),
    }
}

fn running(evidence: &mut Evidence, name: &str, port: u16, boot: Option<Result<bool, String>>) {
    let pid = 1000 + u32::from(port);
    evidence
        .processes
        .as_mut()
        .unwrap()
        .push((pid, vec![name.to_owned()]));
    if let Some(boot) = boot {
        evidence
            .adb
            .as_mut()
            .unwrap()
            .push(target(name, port, "device", Some(boot)));
    }
    let limit = evidence.limit.as_mut().unwrap();
    limit.in_use += 1;
    limit.active.push(name.to_ascii_lowercase());
}

fn target(name: &str, port: u16, state: &str, boot: Option<Result<bool, String>>) -> AdbTarget {
    AdbTarget {
        serial: format!("emulator-{port}"),
        state: state.into(),
        console_port: Some(port),
        console_name: Some(name.into()),
        boot_completed: boot,
    }
}

fn reservation(name: &str, port: u16, state: &str) -> InventoryItem {
    InventoryItem {
        console_port: port,
        adb_port: port + 1,
        state: state.into(),
        schema_version: Some(1),
        locked: None,
        avd_name: Some(name.into()),
        avd_path: None,
        quarantined: state == "quarantined",
        reason: None,
    }
}

fn active(operation: Operation) -> View {
    View {
        active: Some(ActiveOperation::Recorded {
            operation,
            pid: 7,
            started_unix: 1,
        }),
        last: None,
    }
}

fn last(operation: Operation, result: &'static str) -> View {
    View {
        active: None,
        last: Some(LastOperation {
            operation,
            result,
            finished_unix: Some(2),
            error: (result == "failed").then(|| "boom".into()),
        }),
    }
}

fn instance<'a>(status: &'a FleetStatus, name: &str, ownership: &str) -> &'a Instance {
    status
        .instances
        .iter()
        .find(|instance| instance.avd == name && instance.ownership == ownership)
        .unwrap()
}

fn available(instance: &Instance, operation: Control) -> Result<(), String> {
    let entry = instance
        .operations
        .iter()
        .find(|entry| entry.operation == operation)
        .unwrap();
    match entry.available {
        true => Ok(()),
        false => Err(entry.reason.clone().unwrap()),
    }
}

#[test]
fn stopped_managed_avd_can_start_reset_and_clear_but_not_stop() {
    let status = derive(&evidence());
    let a = instance(&status, "A", "managed");
    assert_eq!(
        (a.observed, a.lifecycle),
        (Observed::Stopped, Lifecycle::Stopped)
    );
    assert!(a.reasons.is_empty());
    available(a, Control::Start).unwrap();
    available(a, Control::Reset).unwrap();
    available(a, Control::Clear).unwrap();
    assert_eq!(
        available(a, Control::Stop).unwrap_err(),
        "instance is stopped"
    );
    assert_eq!(
        available(a, Control::Restart).unwrap_err(),
        "instance is stopped"
    );
    assert!(status.errors.is_empty());
}

#[test]
fn observed_state_follows_process_transport_and_boot() {
    let mut evidence = evidence();
    running(&mut evidence, "A", 5554, Some(Ok(true)));
    running(&mut evidence, "B", 5556, Some(Ok(false)));
    let status = derive(&evidence);
    let a = instance(&status, "A", "managed");
    assert_eq!(a.lifecycle, Lifecycle::Ready);
    assert_eq!(a.serial.as_deref(), Some("emulator-5554"));
    assert_eq!(a.console_port, Some(5554));
    assert_eq!(a.process_pids, [6554]);
    assert_eq!(a.boot_completed, Some(true));
    available(a, Control::Stop).unwrap();
    available(a, Control::Restart).unwrap();
    assert!(available(a, Control::Start)
        .unwrap_err()
        .contains("not stopped"));
    assert!(available(a, Control::Reset)
        .unwrap_err()
        .contains("not stopped"));
    assert_eq!(
        instance(&status, "B", "managed").lifecycle,
        Lifecycle::Booting
    );

    let mut evidence = self::evidence();
    running(&mut evidence, "A", 5554, None);
    assert_eq!(
        instance(&derive(&evidence), "A", "managed").lifecycle,
        Lifecycle::Starting
    );
    evidence
        .adb
        .as_mut()
        .unwrap()
        .push(target("A", 5554, "offline", None));
    assert_eq!(
        instance(&derive(&evidence), "A", "managed").lifecycle,
        Lifecycle::Booting
    );
}

#[test]
fn adb_unavailable_while_emulator_runs_is_unknown_not_stopped() {
    let mut evidence = evidence();
    running(&mut evidence, "A", 5554, None);
    evidence.adb = Err("connection refused".into());
    let status = derive(&evidence);
    let a = instance(&status, "A", "managed");
    assert_eq!(
        (a.observed, a.lifecycle),
        (Observed::Unknown, Lifecycle::Unknown)
    );
    assert!(a.reasons[0].contains("ADB is unavailable"));
    assert!(!status.adb_available);
    assert_eq!(status.errors, ["ADB: connection refused"]);
    available(a, Control::Stop).unwrap();
    assert!(available(a, Control::Start).is_err());
    // A stopped managed AVD needs no ADB evidence: no process proves nothing runs it.
    assert_eq!(
        instance(&status, "B", "managed").lifecycle,
        Lifecycle::Stopped
    );
}

#[test]
fn missing_or_conflicting_evidence_is_never_stopped() {
    type Case = (&'static str, Box<dyn Fn(&mut Evidence)>);
    let cases: Vec<Case> = vec![
        (
            "process inspection failed",
            Box::new(|e| e.processes = Err("ps failed".into())),
        ),
        (
            "ADB reports AVD without process",
            Box::new(|e| {
                e.adb
                    .as_mut()
                    .unwrap()
                    .push(target("A", 5554, "device", Some(Ok(true))))
            }),
        ),
        (
            "verified reservation without process",
            Box::new(|e| e.reservations = Ok(vec![reservation("A", 5554, "verified-active")])),
        ),
        (
            "spawned-unverified reservation",
            Box::new(|e| e.reservations = Ok(vec![reservation("A", 5554, "spawned-unverified")])),
        ),
        (
            "unidentified managed process",
            Box::new(|e| e.processes = Ok(vec![(9, Vec::new())])),
        ),
        (
            "two transports",
            Box::new(|e| {
                e.processes = Ok(vec![(9, vec!["A".into()])]);
                let adb = e.adb.as_mut().unwrap();
                adb.push(target("A", 5554, "device", Some(Ok(true))));
                adb.push(target("A", 5556, "device", Some(Ok(true))));
            }),
        ),
        (
            "boot state unreadable",
            Box::new(|e| {
                e.processes = Ok(vec![(9, vec!["A".into()])]);
                e.adb.as_mut().unwrap().push(target(
                    "A",
                    5554,
                    "device",
                    Some(Err("shell failed".into())),
                ));
            }),
        ),
    ];
    for (case, apply) in cases {
        let mut evidence = evidence();
        apply(&mut evidence);
        let a = instance(&derive(&evidence), "A", "managed").clone();
        assert_eq!(a.observed, Observed::Unknown, "{case}");
        assert_eq!(a.lifecycle, Lifecycle::Unknown, "{case}");
        assert!(!a.reasons.is_empty(), "{case}");
        assert!(available(&a, Control::Start).is_err(), "{case}");
        assert!(available(&a, Control::Clear).is_err(), "{case}");
        assert!(available(&a, Control::Reset).is_err(), "{case}");
    }
}

#[test]
fn retired_and_quarantined_records_do_not_make_a_stopped_avd_unknown() {
    let mut evidence = evidence();
    evidence.reservations = Ok(vec![
        reservation("A", 5554, "retired"),
        reservation("A", 5556, "quarantined"),
        reservation("B", 5558, "verified-active"),
    ]);
    let status = derive(&evidence);
    let a = instance(&status, "A", "managed");
    assert_eq!(a.lifecycle, Lifecycle::Stopped);
    assert_eq!(
        a.reservations,
        [ReservationView {
            console_port: 5556,
            state: "quarantined".into()
        }]
    );
    assert!(a.reasons[0].contains("quarantined"));
    assert_eq!(
        instance(&status, "B", "managed").lifecycle,
        Lifecycle::Unknown
    );
}

#[test]
fn active_operation_sets_lifecycle_and_blocks_every_control() {
    for (operation, observed_running, expected) in [
        (Operation::Start, false, Lifecycle::Starting),
        (Operation::Start, true, Lifecycle::Booting),
        (Operation::Stop, true, Lifecycle::Stopping),
        (Operation::Restart, true, Lifecycle::Restarting),
        (Operation::Reset, true, Lifecycle::Resetting),
        (Operation::Clear, false, Lifecycle::Stopped),
    ] {
        let mut evidence = evidence();
        if observed_running {
            running(&mut evidence, "A", 5554, Some(Ok(false)));
        }
        evidence.operations.insert("A".into(), active(operation));
        let status = derive(&evidence);
        let a = instance(&status, "A", "managed");
        assert_eq!(a.lifecycle, expected, "{operation:?}");
        assert!(matches!(
            a.active_operation,
            Some(ActiveOperation::Recorded { .. })
        ));
        for entry in &a.operations {
            assert!(!entry.available);
            assert_eq!(
                entry.reason.as_deref(),
                Some("another lifecycle operation holds this AVD")
            );
        }
        // Isolation: another AVD is unaffected.
        available(instance(&status, "B", "managed"), Control::Start).unwrap();
    }
    let mut evidence = evidence();
    evidence.operations.insert(
        "A".into(),
        View {
            active: Some(ActiveOperation::Unknown),
            last: None,
        },
    );
    let a = instance(&derive(&evidence), "A", "managed").clone();
    assert_eq!(a.lifecycle, Lifecycle::Unknown);
    assert!(a.reasons[0].contains("not recorded"));
}

#[test]
fn failed_stop_with_emulator_still_active_is_failed() {
    let mut evidence = evidence();
    running(&mut evidence, "A", 5554, Some(Ok(true)));
    evidence
        .operations
        .insert("A".into(), last(Operation::Stop, "failed"));
    let a = instance(&derive(&evidence), "A", "managed").clone();
    assert_eq!(
        (a.observed, a.lifecycle),
        (Observed::Ready, Lifecycle::Failed)
    );
    assert_eq!(
        a.last_operation.as_ref().unwrap().error.as_deref(),
        Some("boom")
    );
    available(&a, Control::Stop).unwrap();
}

#[test]
fn interrupted_start_leaving_a_process_is_failed_and_a_clean_failure_is_stopped() {
    let mut evidence = evidence();
    running(&mut evidence, "A", 5554, None);
    evidence
        .operations
        .insert("A".into(), last(Operation::Start, "interrupted"));
    evidence
        .operations
        .insert("B".into(), last(Operation::Start, "failed"));
    let status = derive(&evidence);
    assert_eq!(
        instance(&status, "A", "managed").lifecycle,
        Lifecycle::Failed
    );
    let b = instance(&status, "B", "managed");
    assert_eq!(b.lifecycle, Lifecycle::Stopped);
    assert_eq!(b.last_operation.as_ref().unwrap().result, "failed");
}

#[test]
fn pending_reset_blocks_start_and_restart_but_allows_reset() {
    let mut evidence = evidence();
    evidence.pending_resets = Ok(vec!["A".into()]);
    let status = derive(&evidence);
    let a = instance(&status, "A", "managed");
    assert!(a.pending_reset);
    assert!(available(a, Control::Start)
        .unwrap_err()
        .contains("pending reset"));
    available(a, Control::Reset).unwrap();
    assert!(!instance(&status, "B", "managed").pending_reset);

    let mut evidence = self::evidence();
    evidence.pending_resets = Err("malformed pending reset marker".into());
    let a = instance(&derive(&evidence), "A", "managed").clone();
    assert!(a.pending_reset);
    assert!(available(&a, Control::Start).is_err());
}

#[test]
fn limit_blocks_new_instances_only() {
    let mut evidence = evidence();
    running(&mut evidence, "A", 5554, Some(Ok(true)));
    running(&mut evidence, "X", 5556, Some(Ok(true)));
    let status = derive(&evidence);
    let b = instance(&status, "B", "managed");
    assert_eq!(
        available(b, Control::Start).unwrap_err(),
        "managed instance limit reached (2 of 2)"
    );
    assert_eq!(
        available(b, Control::Reset).unwrap_err(),
        "managed instance limit reached (2 of 2)"
    );
    available(b, Control::Clear).unwrap();
    available(instance(&status, "A", "managed"), Control::Restart).unwrap();
    assert_eq!(status.limit.as_ref().unwrap().in_use, 2);

    let mut evidence = self::evidence();
    evidence.limit = Err("manifest max_instances must be an integer from 1 to 10".into());
    let b = instance(&derive(&evidence), "B", "managed").clone();
    assert!(available(&b, Control::Start)
        .unwrap_err()
        .contains("instance limit unavailable"));
}

#[test]
fn external_avds_are_read_only_and_never_attributed_ambiguously() {
    let mut evidence = evidence();
    evidence
        .adb
        .as_mut()
        .unwrap()
        .push(target("Pixel", 5560, "device", Some(Ok(true))));
    let status = derive(&evidence);
    let pixel = instance(&status, "Pixel", "external");
    assert_eq!(pixel.lifecycle, Lifecycle::Ready);
    assert_eq!(pixel.serial.as_deref(), Some("emulator-5560"));
    for entry in &pixel.operations {
        assert!(!entry.available);
        assert_eq!(entry.reason.as_deref(), Some("external AVDs are read-only"));
    }

    let mut evidence = self::evidence();
    evidence.external = vec!["A".into()];
    evidence.processes = Ok(vec![(9, vec!["A".into()])]);
    evidence
        .adb
        .as_mut()
        .unwrap()
        .push(target("A", 5554, "device", Some(Ok(true))));
    let status = derive(&evidence);
    let external = instance(&status, "A", "external");
    assert_eq!(external.lifecycle, Lifecycle::Unknown);
    assert_eq!(external.serial, None);
    assert_eq!(
        instance(&status, "A", "managed").lifecycle,
        Lifecycle::Ready
    );

    let mut evidence = self::evidence();
    evidence.adb = Err("down".into());
    assert_eq!(
        instance(&derive(&evidence), "Pixel", "external").lifecycle,
        Lifecycle::Unknown
    );
}

#[test]
fn unreadable_manifest_reports_error_and_no_managed_instances() {
    let mut evidence = evidence();
    evidence.managed = Err("unsupported managed manifest schema".into());
    let status = derive(&evidence);
    assert!(status
        .instances
        .iter()
        .all(|instance| instance.ownership == "external"));
    assert_eq!(
        status.errors,
        ["managed manifest: unsupported managed manifest schema"]
    );
}

#[test]
fn controls_refuse_external_and_unknown_avds_with_structured_errors() {
    let layout = crate::managed::operation::tests::layout();
    let error = require_managed(&layout, "Pixel", &["Pixel".into()]).unwrap_err();
    assert_eq!(error.kind, ErrorKind::ReadOnly);
    let error = require_managed(&layout, "Nope", &["Pixel".into()]).unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);
}

#[test]
fn control_errors_keep_cli_messages_and_kinds() {
    for (kind, expected) in [
        (io::ErrorKind::NotFound, ErrorKind::NotFound),
        (io::ErrorKind::WouldBlock, ErrorKind::Busy),
        (io::ErrorKind::PermissionDenied, ErrorKind::Refused),
        (io::ErrorKind::InvalidInput, ErrorKind::InvalidInput),
        (io::ErrorKind::Other, ErrorKind::Failed),
    ] {
        let error = ControlError::from(io::Error::new(kind, "exact message"));
        assert_eq!(error.kind, expected);
        let back = io::Error::from(error);
        assert_eq!(
            (back.kind(), back.to_string()),
            (kind, "exact message".into())
        );
    }
}

#[test]
fn status_json_uses_stable_lowercase_names() {
    let mut evidence = evidence();
    running(&mut evidence, "A", 5554, Some(Ok(true)));
    evidence
        .operations
        .insert("B".into(), active(Operation::Reset));
    let json = serde_json::to_value(derive(&evidence)).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["instances"][0]["avd"], "A");
    assert_eq!(json["instances"][0]["lifecycle"], "ready");
    assert_eq!(json["instances"][0]["api"], "37.0");
    assert_eq!(json["instances"][0]["ram_mb"], 4096);
    assert_eq!(json["instances"][1]["api"], serde_json::Value::Null);
    assert_eq!(json["instances"][0]["operations"][1]["operation"], "stop");
    assert_eq!(json["instances"][1]["lifecycle"], "resetting");
    assert_eq!(json["instances"][1]["active_operation"]["kind"], "recorded");
    assert_eq!(
        json["instances"][1]["active_operation"]["operation"],
        "reset"
    );
    assert_eq!(json["instances"][2]["ownership"], "external");
    assert_eq!(json["limit"]["in_use"], 1);
}

#[test]
fn restart_holds_the_avd_lock_from_stop_through_start() {
    use crate::managed::operation::{begin, observe};
    let layout = crate::managed::operation::tests::layout();
    let excluded = |phase: &str| {
        assert!(
            matches!(
                observe(&layout, "A").active,
                Some(ActiveOperation::Recorded {
                    operation: Operation::Restart,
                    ..
                })
            ),
            "{phase}"
        );
        for operation in [
            Operation::Start,
            Operation::Stop,
            Operation::Reset,
            Operation::Clear,
        ] {
            let error = begin(&layout, "a", operation).err().unwrap();
            assert_eq!(
                error.kind(),
                io::ErrorKind::WouldBlock,
                "{phase} {operation:?}"
            );
        }
        begin(&layout, "B", Operation::Start)
            .unwrap()
            .finish(Ok(()))
            .unwrap();
    };
    let port = restart_locked(
        &layout,
        "A",
        || {
            excluded("stop");
            Ok(())
        },
        || {
            excluded("start");
            Ok(5554)
        },
    )
    .unwrap();
    assert_eq!(port, 5554);
    let view = observe(&layout, "A");
    assert_eq!(view.active, None);
    let last = view.last.unwrap();
    assert_eq!(
        (last.operation, last.result),
        (Operation::Restart, "succeeded")
    );
}

#[test]
fn restart_refused_after_stop_is_a_failed_restart_and_releases_the_lock() {
    use crate::managed::operation::{begin, observe};
    let layout = crate::managed::operation::tests::layout();
    let error = restart_locked(
        &layout,
        "A",
        || Ok(()),
        || -> io::Result<()> {
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "managed instance limit reached",
            ))
        },
    )
    .unwrap_err();
    assert_eq!(ControlError::from(error).kind, ErrorKind::Busy);
    let last = observe(&layout, "A").last.unwrap();
    assert_eq!(
        (last.operation, last.result),
        (Operation::Restart, "failed")
    );
    begin(&layout, "A", Operation::Start)
        .unwrap()
        .finish(Ok(()))
        .unwrap();
    // A busy AVD refuses restart before stopping anything.
    let _held = begin(&layout, "A", Operation::Reset).unwrap();
    let error = restart_locked(
        &layout,
        "A",
        || -> io::Result<()> { panic!("stop must not run") },
        || Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
}
