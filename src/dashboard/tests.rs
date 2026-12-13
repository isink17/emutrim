use super::*;
use crate::control::{LimitStatus, Observed};
use crate::managed::operation::Operation;
use std::net::{IpAddr, Shutdown};
use std::sync::{Arc, Barrier};
use std::thread;

fn instance(avd: &str, ownership: &'static str, lifecycle: Lifecycle, pids: &[u32]) -> Instance {
    let observed = match lifecycle {
        Lifecycle::Ready => Observed::Ready,
        Lifecycle::Stopped => Observed::Stopped,
        Lifecycle::Booting => Observed::Booting,
        Lifecycle::Starting => Observed::Starting,
        _ => Observed::Unknown,
    };
    Instance {
        avd: avd.into(),
        ownership,
        api: Some("35".into()),
        ram_mb: Some(2048),
        observed,
        lifecycle,
        reasons: if ownership == "external" {
            vec!["external AVDs are read-only".into()]
        } else {
            vec![]
        },
        serial: (!pids.is_empty()).then(|| "emulator-5588".into()),
        console_port: (!pids.is_empty()).then_some(5588),
        adb_state: None,
        boot_completed: None,
        process_pids: pids.to_vec(),
        reservations: vec![],
        pending_reset: false,
        active_operation: None,
        last_operation: None,
        operations: vec![],
    }
}

fn fleet(instances: Vec<Instance>) -> FleetStatus {
    FleetStatus {
        schema_version: 1,
        adb_available: true,
        limit: Some(LimitStatus {
            effective: 4,
            configured: 4,
            command: None,
            ceiling: 10,
            in_use: 1,
            active: vec!["B".into()],
        }),
        instances,
        errors: vec![],
    }
}

fn metric(pid: u32, cpu: Option<f64>, resident: Option<u64>) -> (u32, ProcessMetric) {
    (
        pid,
        ProcessMetric {
            pid,
            cpu_percent: cpu,
            resident_bytes: resident,
            unavailable: (cpu.is_none() || resident.is_none())
                .then(|| "CPU needs a second sample".into()),
        },
    )
}

fn snapshot(fleet: Result<FleetStatus, String>, processes: &[(u32, ProcessMetric)]) -> Snapshot {
    Snapshot {
        collected_at: Instant::now(),
        collected_unix: 1_700_000_000,
        collection_ms: 120,
        fleet,
        processes: processes.iter().cloned().collect(),
        logical_cores: Some(10),
    }
}

const MIB: u64 = 1024 * 1024;

#[test]
fn listener_is_ipv4_loopback_only() {
    let listener = listener(0).unwrap();
    assert_eq!(
        listener.local_addr().unwrap().ip(),
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    );
}

#[test]
fn counts_split_managed_lifecycles_and_external_instances() {
    let fleet = fleet(vec![
        instance("A", "managed", Lifecycle::Ready, &[1]),
        instance("B", "managed", Lifecycle::Booting, &[2]),
        instance("C", "managed", Lifecycle::Stopping, &[3]),
        instance("D", "managed", Lifecycle::Stopped, &[]),
        instance("E", "managed", Lifecycle::Unknown, &[]),
        instance("F", "external", Lifecycle::Ready, &[]),
        instance("G", "external", Lifecycle::Stopped, &[]),
    ]);
    assert_eq!(
        counts(&fleet),
        Counts {
            managed: 5,
            running: 1,
            transitioning: 2,
            stopped: 1,
            attention: 1,
            external: 2,
            external_running: 1,
        }
    );
}

#[test]
fn fleet_usage_counts_a_pid_shared_by_two_instances_once_and_skips_external() {
    let mut external = instance("X", "external", Lifecycle::Ready, &[]);
    external.process_pids = vec![9];
    let fleet = fleet(vec![
        instance("A", "managed", Lifecycle::Ready, &[1, 2]),
        instance("B", "managed", Lifecycle::Ready, &[2, 3]),
        external,
    ]);
    let processes: BTreeMap<_, _> = [
        metric(1, Some(10.0), Some(100 * MIB)),
        metric(2, Some(5.0), Some(50 * MIB)),
        metric(3, Some(1.0), Some(10 * MIB)),
        metric(9, Some(99.0), Some(999 * MIB)),
    ]
    .into();
    let usage = fleet_usage(&fleet, &processes);
    assert_eq!(usage.processes, 3);
    assert_eq!(usage.cpu_percent, Some(16.0));
    assert_eq!(usage.resident_bytes, Some(160 * MIB));
}

#[test]
fn attribution_is_kept_only_when_the_later_listing_still_names_the_avd() {
    let sampled: BTreeMap<_, _> = [1, 2, 3]
        .into_iter()
        .map(|pid| {
            let (pid, metric) = metric(pid, Some(1.0), Some(MIB));
            (pid, (Some("start".to_owned()), metric))
        })
        .collect();
    let claimed: BTreeMap<_, _> = [1, 2, 3]
        .into_iter()
        .map(|pid| (pid, BTreeSet::from(["emutrim_mac_b".to_owned()])))
        .collect();
    let after = Ok(vec![
        (
            1,
            vec!["EmuTrim_Mac_B".to_owned()],
            Some("start".to_owned()),
        ),
        (2, vec!["Other".to_owned()], Some("start".to_owned())),
        (3, vec!["EmuTrim_Mac_B".to_owned()], None),
    ]);
    let verified = verify_attribution(sampled.clone(), &claimed, &after);
    assert_eq!(verified[&1].cpu_percent, Some(1.0));
    assert_eq!(verified[&2].cpu_percent, None);
    assert_eq!(verified[&2].resident_bytes, None);
    assert!(verified[&2]
        .unavailable
        .as_deref()
        .unwrap()
        .contains("different AVD"));
    assert!(verified[&3]
        .unavailable
        .as_deref()
        .unwrap()
        .contains("could not be verified"));

    let failed = verify_attribution(sampled, &claimed, &Err("ps failed".into()));
    assert!(failed
        .values()
        .all(|metric| metric.resident_bytes.is_none()));
    assert!(failed[&1]
        .unavailable
        .as_deref()
        .unwrap()
        .contains("ps failed"));
}

#[test]
fn attribution_rejects_pid_reuse_even_when_the_avd_is_the_same() {
    let (_, metric) = metric(1, Some(1.0), Some(MIB));
    let sampled = BTreeMap::from([(1, (Some("old".into()), metric))]);
    let claimed = BTreeMap::from([(1, BTreeSet::from(["emutrim_mac_b".into()]))]);
    let after = Ok(vec![(1, vec!["EmuTrim_Mac_B".into()], Some("new".into()))]);

    let verified = verify_attribution(sampled, &claimed, &after);
    assert_eq!(verified[&1].cpu_percent, None);
    assert_eq!(verified[&1].resident_bytes, None);
    assert!(verified[&1]
        .unavailable
        .as_deref()
        .unwrap()
        .contains("identity changed"));
}

#[test]
fn attribution_rejects_missing_post_sample_identity() {
    let (_, metric) = metric(1, Some(1.0), Some(MIB));
    let sampled = BTreeMap::from([(1, (Some("old".into()), metric))]);
    let claimed = BTreeMap::from([(1, BTreeSet::from(["emutrim_mac_b".into()]))]);
    let after: Result<Vec<ProcessListing>, _> = Err("identity read failed".into());

    let verified = verify_attribution(sampled, &claimed, &after);
    assert_eq!(verified[&1].cpu_percent, None);
    assert_eq!(verified[&1].resident_bytes, None);
    assert!(verified[&1]
        .unavailable
        .as_deref()
        .unwrap()
        .contains("identity read failed"));
}

#[test]
fn byte_units_are_binary_and_explicit() {
    assert_eq!(bytes(512 * MIB), "512 MiB");
    assert_eq!(bytes(1536 * MIB), "1.50 GiB");
    assert_eq!(clock(1_700_000_000), "22:13:20 UTC");
    assert_eq!(ago(100, 100), "0s ago");
    assert_eq!(ago(0, 7200), "2h ago");
}

#[test]
fn render_escapes_untrusted_values_and_has_no_untrusted_controls_or_scripts() {
    let mut hostile = instance("<img src=x>&", "managed", Lifecycle::Failed, &[]);
    hostile.reasons = vec!["<script>alert(1)</script>".into()];
    hostile.api = Some("\"35\"".into());
    hostile.last_operation = Some(LastOperation {
        operation: Operation::Start,
        result: "failed",
        finished_unix: Some(1_699_999_990),
        error: Some("\"><b>boom".into()),
    });
    let mut fleet = fleet(vec![hostile]);
    fleet.errors = vec!["ADB: <bad>".into()];
    let html = render(
        Some(&snapshot(Ok(fleet), &[])),
        Instant::now(),
        1_700_000_000,
    );
    assert!(html.contains("&lt;img src=x&gt;&amp;"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("ADB: &lt;bad&gt;"));
    assert!(html.contains("&quot;&gt;&lt;b&gt;boom"));
    assert!(html.contains("<script src=\"/dashboard.js\" defer></script>"));
    assert!(html.contains("<link rel=\"stylesheet\" href=\"/dashboard.css\">"));
    assert!(!html.contains("nonce="));
    assert!(!html.contains("http-equiv=\"refresh\""));
    assert!(LIVE_SCRIPT.contains("fetch('/api/fleet'"));
    assert!(LIVE_SCRIPT.contains("refreshInFlight"));
    assert!(LIVE_SCRIPT.contains("refreshQueued"));
    assert!(LIVE_SCRIPT.contains("const makeRow = () =>"));
    assert!(LIVE_SCRIPT.contains("const updateRow = (row, instance, usage) =>"));
    assert!(LIVE_SCRIPT.contains("const pendingOperations = new Map()"));
    assert!(LIVE_SCRIPT.contains("image.installed ? image.name"));
    assert!(!LIVE_SCRIPT.contains("row.innerHTML"));
    assert!(!LIVE_SCRIPT.contains("row.contains(document.activeElement)"));
    assert!(html.contains("data-live-error"));
    assert!(LIVE_SCRIPT.contains("Live update failed; showing the last collected values."));
    assert!(!html.contains("<img"));
    assert!(html.contains("data-add-device"));
    assert!(html.contains("Add device"));
    assert!(html.contains("Remove device"));
    assert!(html.contains("last start <span class=\"pill bad\">failed</span> 10s ago"));
}

#[test]
fn running_instance_shows_metrics_stopped_shows_dash_and_missing_values_are_unavailable() {
    let fleet = fleet(vec![
        instance("Running", "managed", Lifecycle::Ready, &[11, 12]),
        instance("Warming", "managed", Lifecycle::Booting, &[21]),
        instance("Idle", "managed", Lifecycle::Stopped, &[]),
    ]);
    let processes = [
        metric(11, Some(40.0), Some(1024 * MIB)),
        metric(12, Some(2.5), Some(512 * MIB)),
        metric(21, None, Some(300 * MIB)),
    ];
    let snapshot = snapshot(Ok(fleet), &processes);
    let html = render(Some(&snapshot), Instant::now(), 1_700_000_000);
    let row = |name: &str| {
        let start = html.find(&format!("class=\"avd\">{name}<")).unwrap();
        html[start..html[start..].find("</tr>").unwrap() + start].to_owned()
    };
    assert!(row("Running").contains("42.5%"));
    assert!(row("Running").contains("1.50 GiB"));
    assert!(row("Running").contains("2048 MB"));
    assert!(row("Warming").contains("title=\"PID 21: CPU needs a second sample\">unavailable"));
    assert!(row("Warming").contains("300 MiB"));
    assert!(row("Idle").contains("<td class=\"num muted\">—</td>"));
    assert!(!row("Idle").contains("0.0%"));
    // One instance lacks CPU, so the fleet total is unavailable rather than a partial 42.5%.
    let cpu_card = &html[html.find("Fleet CPU").unwrap()..];
    assert!(cpu_card[..200].contains("unavailable"));
    assert!(html.contains("1/4"));
    assert!(html.contains("100% = one core · host 10 cores"));
}

#[test]
fn external_instances_are_marked_read_only_and_not_measured() {
    let fleet = fleet(vec![instance(
        "Pixel_External",
        "external",
        Lifecycle::Ready,
        &[],
    )]);
    let html = render(
        Some(&snapshot(Ok(fleet), &[])),
        Instant::now(),
        1_700_000_000,
    );
    assert!(html.contains("class=\"external\""));
    assert!(html.contains("external · read-only"));
    assert!(html.contains(">not measured<"));
    assert!(!html.contains("<li>external AVDs are read-only</li>"));
}

#[test]
fn stale_errors_and_missing_snapshot_are_visible() {
    let mut old = snapshot(Ok(fleet(vec![])), &[]);
    old.collected_at = Instant::now() - Duration::from_secs(30);
    let html = render(Some(&old), Instant::now(), 1_700_000_000);
    assert!(html.contains("Stale observation."));
    assert!(html.contains("No managed or external AVDs found."));

    let fresh = render(Some(&snapshot(Ok(fleet(vec![])), &[])), Instant::now(), 0);
    assert!(!fresh.contains("Stale observation."));

    let mut no_adb = fleet(vec![]);
    no_adb.adb_available = false;
    no_adb.limit = None;
    let html = render(Some(&snapshot(Ok(no_adb), &[])), Instant::now(), 0);
    assert!(html.contains("ADB unavailable."));
    assert!(html.contains("instance limit unreadable"));

    let failed = render(
        Some(&snapshot(Err("managed root <unreadable>".into()), &[])),
        Instant::now(),
        0,
    );
    assert!(failed.contains("Fleet status unavailable."));
    assert!(failed.contains("managed root &lt;unreadable&gt;"));

    let collecting = render(None, Instant::now(), 0);
    assert!(collecting.contains("Collecting the first observation"));
    assert!(collecting.contains("data-card=\"Concurrency\""));
    assert!(collecting.contains("data-live-rows"));
    assert!(collecting.contains("data-add-dialog"));
    assert!(collecting.contains("data-confirm-dialog"));
}

#[test]
fn api_reports_unavailable_values_as_null_not_zero() {
    let fleet = fleet(vec![
        instance("A", "managed", Lifecycle::Booting, &[1]),
        instance("Idle", "managed", Lifecycle::Stopped, &[]),
        instance("Ext", "external", Lifecycle::Ready, &[]),
    ]);
    let snapshot = snapshot(Ok(fleet), &[metric(1, None, Some(MIB))]);
    let json: serde_json::Value =
        serde_json::from_str(&api_json(&snapshot, Instant::now())).unwrap();
    assert_eq!(json["cpu_unit"], "percent of one logical core");
    assert_eq!(json["stale"], false);
    assert_eq!(json["fleet_usage"]["cpu_percent"], serde_json::Value::Null);
    assert_eq!(json["fleet_usage"]["resident_bytes"], MIB);
    assert_eq!(
        json["instance_usage"][0]["usage"]["cpu_percent"],
        serde_json::Value::Null
    );
    assert_eq!(json["instance_usage"][1]["usage"]["processes"], 0);
    assert_eq!(json["instance_usage"][2]["usage"], serde_json::Value::Null);
    assert_eq!(json["counts"]["transitioning"], 1);
    assert_eq!(json["fleet"]["instances"][0]["avd"], "A");
}

fn response_for(request: &str, snapshot: Option<Snapshot>) -> String {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let empty = || crate::commands::devices::Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: Some("/tmp/lab".into()),
            testlab_exists: false,
            testlab_evidence_exists: false,
            testlab_managed_avd_count: 0,
            testlab_avds: vec![],
            managed_setup_status: None,
            test_assets: vec![],
            evidence_entries: vec![],
            evidence_error: None,
            adb_available: false,
            reservations: vec![],
            reservation_error: None,
        };
        let (jobs, _receiver) = std::sync::mpsc::sync_channel(1);
        respond(
            listener.accept().unwrap().0,
            snapshot.as_ref(),
            &empty,
            &Arc::default(),
            &jobs,
        )
        .unwrap()
    });
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    server.join().unwrap();
    response
}

#[test]
fn server_routes_only_loopback_get_requests() {
    let get = |path: &str, host: &str| {
        response_for(
            &format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"),
            Some(snapshot(Ok(fleet(vec![])), &[])),
        )
    };
    assert!(get("/", "localhost").contains("200 OK"));
    let page = get("/", "127.0.0.1:8765");
    assert!(page.contains(
        "Content-Security-Policy: default-src 'none'; style-src 'self'; script-src 'self'"
    ));
    assert!(!page.contains("unsafe-inline") && !page.contains("unsafe-eval"));
    assert!(get("/dashboard.js", "localhost").contains("200 OK"));
    assert!(get("/dashboard.css", "localhost").contains("200 OK"));
    let api = get("/api/fleet", "localhost");
    assert!(api.contains("200 OK") && api.contains("application/json"));
    let inventory = get("/inventory", "localhost");
    assert!(inventory.contains("200 OK") && inventory.contains("Port Reservations"));
    assert!(inventory.contains("<link rel=\"stylesheet\" href=\"/dashboard.css\">"));
    assert!(inventory.contains("<script src=\"/dashboard.js\" defer></script>"));
    assert!(!inventory.contains("<style>") && !inventory.contains("style=\""));
    assert!(get("/other", "localhost").contains("404 Not Found"));
    assert!(get("/", "attacker.example").contains("403 Forbidden"));
    assert!(
        response_for("POST / HTTP/1.1\r\nHost: localhost\r\n\r\n", None)
            .contains("405 Method Not Allowed")
    );
    assert!(
        response_for("GET /api/fleet HTTP/1.1\r\nHost: localhost\r\n\r\n", None)
            .contains("503 Service Unavailable")
    );
    assert!(
        response_for("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", None)
            .contains("Collecting the first observation")
    );
    assert!(response_for(
        "POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: https://attacker.example\r\nContent-Length: 0\r\n\r\n",
        None
    )
    .contains("403 Forbidden"));
    assert!(response_for(
        "POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: http://127.0.0.1:8765\r\nContent-Length: 0\r\n\r\n",
        None
    )
    .contains("403 Forbidden"));
    let reset_response = response_for(
        &format!("POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:8765\r\nX-CSRF-Token: {}\r\nContent-Type: application/json\r\nContent-Length: 21\r\n\r\n{{\"operation\":\"reset\"}}", csrf_token().unwrap()),
        None
    );
    assert!(reset_response.contains("destructive operation requires confirmation"));
    assert!(response_for(
        "POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nContent-Length: 18446744073709551615\r\n\r\n",
        None
    )
    .contains("413 Payload Too Large"));
    let add_invalid = response_for(
        &format!("POST /api/managed/avds HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:8765\r\nX-CSRF-Token: {}\r\nContent-Type: application/json\r\nContent-Length: 21\r\n\r\n{{\"name\":\"../invalid\"}}", csrf_token().unwrap()),
        None,
    );
    assert!(add_invalid.contains("400 Bad Request"));
    let remove_unconfirmed = response_for(
        &format!("POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:8765\r\nX-CSRF-Token: {}\r\nContent-Type: application/json\r\nContent-Length: 22\r\n\r\n{{\"operation\":\"remove\"}}", csrf_token().unwrap()),
        None,
    );
    assert!(remove_unconfirmed.contains("destructive operation requires confirmation"));
}

#[test]
fn operation_admission_excludes_same_avd_and_allows_independent_avds() {
    let mut manager = OperationManager::default();
    let first = manager.admit("B".into()).unwrap();
    assert_eq!(
        manager.admit("B".into()),
        Err("operation already in progress")
    );
    assert!(manager.admit("C".into()).is_ok());
    manager.finish(&first, OperationState::Succeeded, None);
    assert!(manager.admit("B".into()).is_ok());
}

#[test]
fn concurrent_admission_has_one_winner_for_one_avd() {
    let manager = Arc::new(std::sync::Mutex::new(OperationManager::default()));
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for _ in 0..2 {
        let manager = Arc::clone(&manager);
        let barrier = Arc::clone(&barrier);
        workers.push(thread::spawn(move || {
            barrier.wait();
            manager.lock().unwrap().admit("B".into()).is_ok()
        }));
    }
    barrier.wait();
    let wins = workers
        .into_iter()
        .filter_map(|worker| worker.join().ok())
        .filter(|won| *won)
        .count();
    assert_eq!(wins, 1);
}

#[test]
fn operation_admission_is_bounded_and_releases_on_failure() {
    let mut manager = OperationManager::default();
    for name in ["A", "B", "C", "D"] {
        manager.admit(name.into()).unwrap();
    }
    assert_eq!(
        manager.admit("E".into()),
        Err("dashboard operation capacity reached")
    );
    let id = manager.active.get("A").cloned().unwrap();
    manager.finish(&id, OperationState::Failed, Some("worker failed".into()));
    assert!(manager.admit("E".into()).is_ok());
}

#[test]
fn operation_history_evicts_oldest_by_creation_order_not_id_text() {
    let mut manager = OperationManager {
        next_id: 9,
        ..Default::default()
    };
    for index in 0..=MAX_OPERATION_HISTORY {
        let id = manager.admit(format!("A{index}")).unwrap();
        manager.finish(&id, OperationState::Succeeded, None);
    }
    assert_eq!(manager.results.len(), MAX_OPERATION_HISTORY);
    assert!(!manager.results.keys().any(|id| id.ends_with("-9")));
}

#[test]
fn request_framing_and_csrf_are_bounded_and_strict() {
    assert_eq!(csrf_token().unwrap().len(), 64);
    assert!(response_for(
        "POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n",
        None
    )
    .contains("400 Bad Request"));
    assert!(response_for(
        "POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:8765\r\nX-CSRF-Token: bad\r\nContent-Type: application/json\r\nContent-Length: 0\r\n\r\n",
        None
    )
    .contains("403 Forbidden"));
    let token = csrf_token().unwrap();
    assert!(response_for(
        &format!("POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:8765\r\nX-CSRF-Token: {token}\r\nX-CSRF-Token: {token}\r\nContent-Length: 0\r\n\r\n"),
        None
    )
    .contains("400 Bad Request"));
    let truncated = format!(
        "POST /api/instances/A/operations HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:8765\r\nX-CSRF-Token: {}\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\n{{}}",
        csrf_token().unwrap()
    );
    assert!(response_for(&truncated, None).contains("400 Bad Request"));
}
