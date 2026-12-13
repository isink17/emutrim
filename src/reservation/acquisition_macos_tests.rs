use super::Namespace;
use crate::reservation_acquisition::native_namespace_path;
use crate::reservation_schema::{AvdIdentity, MacosProcessIdentity, Record, State};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc, Mutex,
};
use std::time::Duration;

// The production range is fixed. Serialize socket probes and use an isolated pair.
static SOCKETS: Mutex<()> = Mutex::new(());
const TEST_PORT: u16 = 5560;

fn record(state: State) -> Record {
    Record {
        schema_version: 1,
        port: 5554,
        serial: "emulator-5554".into(),
        avd: Some(AvdIdentity {
            name: "Alpha".into(),
            path: std::env::current_dir().unwrap().join("Alpha.avd"),
        }),
        state,
        windows_job: None,
        macos_process: None,
    }
}

fn owner() -> MacosProcessIdentity {
    MacosProcessIdentity {
        pid: 42,
        start_time: "Mon Nov 23 21:04:24 2026".into(),
    }
}

fn test_record(port: u16, state: State) -> Record {
    Record {
        schema_version: 1,
        port,
        serial: format!("emulator-{port}"),
        avd: record(state).avd,
        state,
        windows_job: None,
        macos_process: None,
    }
}

struct Fixture {
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "emutrim-reservation-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        Self { root }
    }
    fn open(&self) -> Namespace {
        Namespace::open(&self.root).unwrap()
    }
    fn open_test_pair(&self) -> Namespace {
        let namespace = self.open();
        fs::write(
            self.root.join(format!("{TEST_PORT}.lock")),
            serde_json::to_vec(&test_record(TEST_PORT, State::SafeAbort)).unwrap(),
        )
        .unwrap();
        namespace
    }
    fn test_pair_namespace(&self) -> Namespace {
        let namespace = self.open();
        for port in [TEST_PORT, TEST_PORT + 2] {
            fs::write(
                self.root.join(format!("{port}.lock")),
                serde_json::to_vec(&test_record(port, State::SafeAbort)).unwrap(),
            )
            .unwrap();
        }
        namespace
    }
    fn avd(&self) -> AvdIdentity {
        AvdIdentity {
            name: "Alpha".into(),
            path: self.root.join("Alpha.avd"),
        }
    }
    fn read(&self, port: u16) -> Record {
        Record::parse(
            &fs::read(self.root.join(format!("{port}.lock"))).unwrap(),
            port,
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.root.exists() {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }
}

struct Helper {
    child: Child,
    input: ChildStdin,
    events: mpsc::Receiver<String>,
}
impl Helper {
    fn start(fixture: &Fixture, port: u16, mode: &str, home: &str) -> Self {
        let cwd = fixture.root.join(if home.ends_with("one") {
            "work-one"
        } else {
            "work-two"
        });
        fs::create_dir_all(&cwd).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "reservation_acquisition::macos::tests::helper_entry",
                "--nocapture",
            ])
            .env("ET12_TEST_ROOT", &fixture.root)
            .env("ET12_TEST_PORT", port.to_string())
            .env("ET12_TEST_MODE", mode)
            .env("EMUTRIM_HOME", home)
            .env("HOME", home)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Some(event) = line.strip_prefix("ET12:") {
                    if tx.send(event.into()).is_err() {
                        break;
                    }
                }
            }
        });
        Self {
            child,
            input,
            events,
        }
    }
    fn event(&self) -> String {
        self.events
            .recv_timeout(Duration::from_secs(10))
            .expect("helper did not reach barrier")
    }
    fn go(&mut self) {
        self.input.write_all(b"x").unwrap();
        self.input.flush().unwrap();
    }
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}
impl Drop for Helper {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.child.kill().unwrap();
        }
        self.child.wait().unwrap();
    }
}

fn signal(event: &str) {
    println!("ET12:{event}");
    io::stdout().flush().unwrap();
}
fn barrier() {
    let mut byte = [0];
    io::stdin().read_exact(&mut byte).unwrap();
}

#[test]
fn helper_entry() {
    if std::env::var_os("ET12_TEST_ROOT").is_none() {
        return;
    }
    let mode = std::env::var("ET12_TEST_MODE").unwrap();
    if mode == "native" {
        signal(&native_namespace_path().unwrap().to_string_lossy());
        return;
    }
    let port: u16 = std::env::var("ET12_TEST_PORT").unwrap().parse().unwrap();
    if mode == "idle" {
        signal("idle");
        barrier();
        return;
    }
    let root = PathBuf::from(std::env::var_os("ET12_TEST_ROOT").unwrap());
    let namespace = Namespace::open(&root).unwrap();
    signal("ready");
    barrier();
    let mut reservation = match namespace.acquire(
        port,
        AvdIdentity {
            name: "Alpha".into(),
            path: root.join("Alpha.avd"),
        },
    ) {
        Ok(guard) => guard,
        Err(error) => {
            signal(&format!("error:{:?}", error.kind()));
            return;
        }
    };
    if mode == "spawn-gap" {
        reservation.confirm_sockets().unwrap();
        reservation.launch_intent().unwrap();
        signal("intent");
        // The parent fixture creates a real synthetic process as the simulated
        // spawn side effect. Exit without recording its identity or running Drop.
        barrier();
        std::process::exit(23);
    }
    match mode.as_str() {
        "intent" | "spawned" => {
            reservation.confirm_sockets().unwrap();
            reservation.launch_intent().unwrap();
            if mode == "spawned" {
                reservation.spawned_unverified().unwrap();
            }
        }
        "interrupted" => {
            // Exact process interruption boundary: truncate/write an incomplete
            // record on the locked inode; no product spawn is performed.
            let mut file = OpenOptions::new()
                .write(true)
                .open(root.join(format!("{port}.lock")))
                .unwrap();
            file.set_len(0).unwrap();
            file.write_all(b"{\"schema_version\":").unwrap();
            file.sync_all().unwrap();
        }
        "hold" => {}
        _ => panic!("unknown helper mode"),
    }
    signal("held");
    barrier();
    drop(reservation);
}

#[test]
fn native_namespace_ignores_environment_and_working_directory() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let _namespace = fixture.open();
    let expected = native_namespace_path().unwrap();
    for home in ["/unrelated/home-one", "/unrelated/home-two"] {
        let helper = Helper::start(&fixture, 5554, "native", home);
        assert_eq!(PathBuf::from(helper.event()), expected);
    }
    assert!(expected.ends_with(".emutrim-reservations-v1"));
}

#[test]
fn independent_processes_compete_on_same_pair_and_can_hold_different_pairs() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let before = fs::read(fixture.root.join("5558.lock")).unwrap();
    let mut first = Helper::start(&fixture, 5554, "hold", "/home/one");
    let mut second = Helper::start(&fixture, 5554, "hold", "/home/two");
    assert_eq!(first.event(), "ready");
    assert_eq!(second.event(), "ready");
    first.go();
    second.go();
    let outcomes = [first.event(), second.event()];
    assert_eq!(outcomes.iter().filter(|s| s.as_str() == "held").count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|s| s.as_str() == "error:WouldBlock")
            .count(),
        1
    );
    let mut other = Helper::start(&fixture, 5556, "hold", "/home/three");
    assert_eq!(other.event(), "ready");
    other.go();
    assert_eq!(other.event(), "held");
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
    assert!(namespace.acquire(5556, fixture.avd()).is_err());
    let winner = if outcomes[0] == "held" {
        &mut first
    } else {
        &mut second
    };
    winner.go();
    assert!(winner.child.wait().unwrap().success());
    assert!(namespace.acquire(5554, fixture.avd()).is_ok());
    assert!(namespace.acquire(5556, fixture.avd()).is_err());
    assert_eq!(fs::read(fixture.root.join("5558.lock")).unwrap(), before);
}

#[test]
fn child_crashes_before_intent_recover_but_after_intent_quarantine() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for mode in ["hold", "intent", "spawned", "interrupted"] {
        let fixture = Fixture::new();
        let namespace = fixture.test_pair_namespace();
        let mut helper = Helper::start(&fixture, TEST_PORT, mode, "/other/home");
        assert_eq!(helper.event(), "ready");
        helper.go();
        assert_eq!(helper.event(), "held");
        helper.kill();
        let result = namespace.acquire(TEST_PORT, fixture.avd());
        if mode == "hold" {
            assert!(result.is_ok());
        } else if mode == "interrupted" {
            assert!(result.is_err());
            assert_eq!(
                fs::read(fixture.root.join(format!("{TEST_PORT}.lock"))).unwrap(),
                b"{\"schema_version\":"
            );
        } else {
            assert!(result.is_err());
            assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
        }
    }
}

#[test]
fn spawned_child_does_not_inherit_reservation_lock() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let guard = namespace.acquire(5554, fixture.avd()).unwrap();
    let idle = Helper::start(&fixture, 5554, "idle", "/other/home");
    assert_eq!(idle.event(), "idle");
    drop(guard);
    assert!(idle.child.id() != std::process::id());
    assert!(
        namespace.acquire(5554, fixture.avd()).is_ok(),
        "live unrelated exec child inherited lock"
    );
}

#[test]
fn crash_between_simulated_spawn_and_identity_record_preserves_quarantine() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.test_pair_namespace();
    let mut holder = Helper::start(&fixture, TEST_PORT, "spawn-gap", "/home/one");
    assert_eq!(holder.event(), "ready");
    holder.go();
    assert_eq!(holder.event(), "intent");
    let mut payload = Helper::start(&fixture, TEST_PORT, "idle", "/home/two");
    assert_eq!(payload.event(), "idle");
    holder.go();
    assert_eq!(holder.child.wait().unwrap().code(), Some(23));
    assert_eq!(fixture.read(TEST_PORT).state, State::LaunchIntent);
    assert!(namespace.acquire(TEST_PORT, fixture.avd()).is_err());
    assert!(
        payload.child.try_wait().unwrap().is_none(),
        "unrelated synthetic process was affected"
    );
    assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
    drop(payload);
    assert!(
        namespace.acquire(TEST_PORT, fixture.avd()).is_err(),
        "process disappearance cleared quarantine"
    );
}

#[test]
fn state_ordering_refuses_post_intent_retirement_and_verified_reuse() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut guard = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    assert!(guard.launch_intent().is_err());
    assert!(guard.spawned_unverified().is_err());
    guard.confirm_sockets().unwrap();
    guard.abort_before_intent().unwrap();
    drop(guard);
    let mut guard = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    guard.confirm_sockets().unwrap();
    guard.launch_intent().unwrap();
    assert!(guard.abort_before_intent().is_err());
    guard.spawned_unverified().unwrap();
    guard.quarantine().unwrap();
    drop(guard);
    assert!(namespace.acquire(TEST_PORT, fixture.avd()).is_err());
    assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
    fs::write(
        fixture.root.join("5556.lock"),
        serde_json::to_vec(&Record {
            port: 5556,
            serial: "emulator-5556".into(),
            ..record(State::VerifiedActive)
        })
        .unwrap(),
    )
    .unwrap();
    assert!(namespace.acquire(5556, fixture.avd()).is_err());
    assert_eq!(fixture.read(5556).state, State::Quarantined);
}

#[test]
fn retired_windows_record_remains_unavailable_on_macos() {
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let mut retired = test_record(TEST_PORT, State::Retired);
    retired.windows_job = Some(crate::reservation_schema::WindowsJobIdentity {
        generation: "0123456789abcdef0123456789abcdef".into(),
        process_id: Some(42),
        process_creation_ticks: Some(1234),
    });
    fs::write(
        fixture.root.join(format!("{TEST_PORT}.lock")),
        serde_json::to_vec(&retired).unwrap(),
    )
    .unwrap();

    assert!(namespace.acquire(TEST_PORT, fixture.avd()).is_err());
    assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
    assert_eq!(fixture.read(TEST_PORT).windows_job, retired.windows_job);
}

struct FakeOwnedLaunch {
    events: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
    cleanup_fails: bool,
}

impl crate::lifecycle::OwnedLaunch for FakeOwnedLaunch {
    fn terminate_descendants(&mut self) -> io::Result<()> {
        self.events.borrow_mut().push("descendants");
        if self.cleanup_fails {
            Err(io::Error::other("descendant cleanup failed"))
        } else {
            Ok(())
        }
    }

    fn terminate_launcher(&mut self) -> io::Result<()> {
        self.events.borrow_mut().push("launcher");
        if self.cleanup_fails {
            Err(io::Error::other("launcher cleanup failed"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn reserved_spawn_error_quarantines_without_verification_or_cleanup() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut reservation = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let error = crate::lifecycle::run_reserved_transaction(
        &mut reservation,
        || {
            events.borrow_mut().push("spawn");
            Err::<FakeOwnedLaunch, _>(io::Error::other("spawn failed"))
        },
        |_| {
            events.borrow_mut().push("verify");
            Ok(((), owner()))
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("spawn failed"));
    assert!(error.to_string().contains("reservation quarantined"));
    assert_eq!(*events.borrow(), ["spawn"]);
    assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
}

#[test]
fn launch_intent_hook_observes_quarantine_only_concurrency_boundary() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut reservation = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    let observed = std::cell::Cell::new(false);
    let launch = FakeOwnedLaunch {
        events: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
        cleanup_fails: false,
    };
    let result = crate::lifecycle::run_reserved_transaction_with_hook(
        &mut reservation,
        || Ok(launch),
        |_| Ok::<_, io::Error>(((), owner())),
        || {
            observed.set(
                fixture.read(TEST_PORT).state == State::LaunchIntent
                    && namespace.acquire(TEST_PORT, fixture.avd()).is_err(),
            );
        },
    );
    assert!(result.is_ok());
    assert!(observed.get());
    assert_eq!(fixture.read(TEST_PORT).state, State::VerifiedActive);
}

#[test]
fn spawned_state_persistence_failure_cleans_up_and_never_verifies() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut reservation = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let launch_events = events.clone();
    let path = fixture.root.join(format!("{TEST_PORT}.lock"));
    let error = crate::lifecycle::run_reserved_transaction(
        &mut reservation,
        move || {
            launch_events.borrow_mut().push("spawn");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
            Ok(FakeOwnedLaunch {
                events: launch_events,
                cleanup_fails: false,
            })
        },
        |_| {
            events.borrow_mut().push("verify");
            Ok(((), owner()))
        },
    )
    .unwrap_err();
    fs::set_permissions(
        fixture.root.join(format!("{TEST_PORT}.lock")),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(error.to_string().contains("quarantine persistence failed"));
    assert_eq!(
        *events.borrow(),
        ["spawn", "descendants", "launcher", "descendants"]
    );
    assert_eq!(fixture.read(TEST_PORT).state, State::LaunchIntent);
    drop(reservation);
    assert!(namespace.acquire(TEST_PORT, fixture.avd()).is_err());
    assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
}

#[test]
fn verification_failure_cleans_and_quarantines_and_surfaces_cleanup_failure() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut reservation = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let launch_events = events.clone();
    let error = crate::lifecycle::run_reserved_transaction(
        &mut reservation,
        move || {
            launch_events.borrow_mut().push("spawn");
            Ok(FakeOwnedLaunch {
                events: launch_events,
                cleanup_fails: true,
            })
        },
        |launch| {
            launch.events.borrow_mut().push("verify");
            Err::<((), MacosProcessIdentity), _>(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "QEMU mismatch",
            ))
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("QEMU mismatch"));
    assert!(error.to_string().contains("descendant cleanup failed"));
    assert_eq!(
        *events.borrow(),
        ["spawn", "verify", "descendants", "launcher"]
    );
    assert_eq!(fixture.read(TEST_PORT).state, State::Quarantined);
}

#[test]
fn fully_verified_reserved_launch_persists_verified_active_and_refuses_reuse() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut reservation = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let launch_events = events.clone();
    let result = crate::lifecycle::run_reserved_transaction(
        &mut reservation,
        move || {
            launch_events.borrow_mut().push("spawn");
            Ok(FakeOwnedLaunch {
                events: launch_events,
                cleanup_fails: false,
            })
        },
        |launch| {
            launch
                .events
                .borrow_mut()
                .push("verified identity and boot");
            Ok(("ready", owner()))
        },
    )
    .unwrap();
    assert_eq!(result, "ready");
    assert_eq!(*events.borrow(), ["spawn", "verified identity and boot"]);
    assert_eq!(fixture.read(TEST_PORT).state, State::VerifiedActive);
    assert_eq!(fixture.read(TEST_PORT).macos_process, Some(owner()));
    drop(reservation);
    assert!(namespace.acquire(TEST_PORT, fixture.avd()).is_err());
    assert_eq!(fixture.read(TEST_PORT).state, State::VerifiedActive);
}

#[test]
fn verified_active_is_only_reached_from_spawned_and_is_never_reused() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut guard = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    assert!(guard.verified_active(owner()).is_err());
    guard.confirm_sockets().unwrap();
    assert!(guard.verified_active(owner()).is_err());
    guard.launch_intent().unwrap();
    assert!(guard.verified_active(owner()).is_err());
    guard.spawned_unverified().unwrap();
    guard.verified_active(owner()).unwrap();
    drop(guard);
    assert!(namespace.acquire(TEST_PORT, fixture.avd()).is_err());
    assert_eq!(fixture.read(TEST_PORT).state, State::VerifiedActive);
}

#[test]
fn all_65_post_intent_pairs_are_refused_and_quarantined() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    for port in (5554..=5682).step_by(2) {
        fs::write(
            fixture.root.join(format!("{port}.lock")),
            serde_json::to_vec(&test_record(port, State::LaunchIntent)).unwrap(),
        )
        .unwrap();
    }
    for port in (5554..=5682).step_by(2) {
        assert!(namespace.acquire(port, fixture.avd()).is_err());
        assert_eq!(fixture.read(port).state, State::Quarantined);
    }
    assert_eq!((5554..=5682).step_by(2).count(), 65);
}

#[test]
fn each_partially_occupied_socket_refuses_confirmation() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    for occupied in [TEST_PORT, TEST_PORT + 1] {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, occupied)).unwrap();
        let mut guard = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
        assert!(guard.confirm_sockets().is_err());
        assert_eq!(fixture.read(TEST_PORT).state, State::Reserved);
        assert!(guard.launch_intent().is_err());
        guard.abort_before_intent().unwrap();
        drop(listener);
    }
}

#[test]
fn replacement_inode_is_refused_by_holder_and_new_acquisition() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let mut guard = namespace.acquire(5554, fixture.avd()).unwrap();
    let path = fixture.root.join("5554.lock");
    fs::rename(&path, fixture.root.join("old.lock")).unwrap();
    fs::write(
        &path,
        serde_json::to_vec(&record(State::SafeAbort)).unwrap(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(guard.quarantine().is_err());
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
    assert_eq!(
        Record::parse(&fs::read(fixture.root.join("old.lock")).unwrap(), 5554)
            .unwrap()
            .state,
        State::Reserved
    );
}

#[test]
fn symlinks_unsafe_permissions_and_incomplete_initialization_fail_closed() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let path = fixture.root.join("5554.lock");
    let original = fs::read(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&path, fixture.root.join("original.lock")).unwrap();
    symlink(fixture.root.join("original.lock"), &path).unwrap();
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
    assert_eq!(
        fs::read(fixture.root.join("original.lock")).unwrap(),
        original
    );
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Namespace::open(&fixture.root).is_err());
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o700)).unwrap();
    let incomplete = Fixture::new();
    fs::create_dir(&incomplete.root).unwrap();
    fs::set_permissions(&incomplete.root, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(Namespace::open(&incomplete.root).is_err());
    assert!(!incomplete.root.join("manifest.json").exists());
}

#[test]
fn corrupt_records_and_manifest_are_not_repaired() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let path = fixture.root.join("5554.lock");
    for bytes in [
        &b""[..],
        &b"{}"[..],
        &b"{\"schema_version\":1,\"schema_version\":1}"[..],
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(namespace.acquire(5554, fixture.avd()).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::write(fixture.root.join("manifest.json"), b"{}").unwrap();
    assert!(namespace.acquire(5556, fixture.avd()).is_err());
    assert!(Namespace::open(&fixture.root).is_err());
}

#[test]
fn acl_grants_root_symlinks_and_missing_inodes_are_refused() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let original = fs::read(fixture.root.join("5554.lock")).unwrap();
    assert!(Command::new("/bin/chmod")
        .args(["+a", "everyone allow read"])
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
    assert_eq!(fs::read(fixture.root.join("5554.lock")).unwrap(), original);
    assert!(Command::new("/bin/chmod")
        .arg("-N")
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    let alias = Fixture::new();
    symlink(&fixture.root, &alias.root).unwrap();
    assert!(Namespace::open(&alias.root).is_err());
    fs::remove_file(&alias.root).unwrap();
    fs::remove_file(fixture.root.join("5554.lock")).unwrap();
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
    assert!(!fixture.root.join("5554.lock").exists());
    let reopened = Namespace::open(&fixture.root).unwrap();
    assert!(reopened.acquire(5554, fixture.avd()).is_err());
    assert!(!fixture.root.join("5554.lock").exists());
}

fn rewrite_manifest_devices(fixture: &Fixture, device: u64) {
    let path = fixture.root.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["root"]["device"] = device.into();
    for pair in manifest["pairs"].as_array_mut().unwrap() {
        pair["device"] = device.into();
    }
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
}

#[test]
fn device_number_from_previous_boot_keeps_namespace_usable_and_inodes_bound() {
    use std::os::unix::fs::MetadataExt;
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    drop(fixture.open());
    let live = fs::metadata(&fixture.root).unwrap().dev() as u64;
    rewrite_manifest_devices(&fixture, live + 2);

    let namespace = Namespace::open(&fixture.root).unwrap();
    let inventory = crate::reservation::inspect_at(&fixture.root).unwrap();
    assert_eq!(inventory.len(), 65);
    assert!(inventory.iter().all(|item| item.record.is_some()));
    drop(namespace.acquire(5554, fixture.avd()).unwrap());
    assert_eq!(fixture.read(5554).state, State::Reserved);

    let path = fixture.root.join("5556.lock");
    let original = fs::read(&path).unwrap();
    fs::rename(&path, fixture.root.join("old.lock")).unwrap();
    fs::write(&path, &original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(namespace.acquire(5556, fixture.avd()).is_err());
    assert!(crate::reservation::inspect_at(&fixture.root).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
}

struct Owner(Child);

impl Owner {
    fn start() -> Self {
        Self(Command::new("/bin/sleep").arg("60").spawn().unwrap())
    }
    fn identity(&self) -> MacosProcessIdentity {
        let watch = crate::platform::ProcessWatch::open(self.0.id()).unwrap();
        MacosProcessIdentity {
            pid: watch.pid(),
            start_time: watch.start_time().into(),
        }
    }
    fn exit(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn verified_active(namespace: &Namespace, fixture: &Fixture, port: u16, owner: &Owner) {
    let mut guard = namespace.acquire(port, fixture.avd()).unwrap();
    guard.confirm_sockets().unwrap();
    guard.launch_intent().unwrap();
    guard.spawned_unverified().unwrap();
    guard.verified_active(owner.identity()).unwrap();
}

fn authority(fixture: &Fixture, port: u16, owner: &Owner) -> Option<super::Retirement> {
    Namespace::open(&fixture.root)
        .unwrap()
        .open_for_retirement(port, &format!("emulator-{port}"), "Alpha", owner.0.id())
        .unwrap()
}

fn lock_bytes(fixture: &Fixture, port: u16) -> Vec<u8> {
    fs::read(fixture.root.join(format!("{port}.lock"))).unwrap()
}

#[test]
fn stop_retirement_requires_exit_then_pair_is_reused_with_fresh_identity() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let recorded = fixture.read(TEST_PORT);
    assert_eq!(recorded.macos_process, Some(owner.identity()));

    let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
    let error = retirement.retire().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fixture.read(TEST_PORT), recorded);

    owner.exit();
    retirement.retire().unwrap();
    let retired = fixture.read(TEST_PORT);
    assert_eq!(retired.state, State::Retired);
    assert_eq!(retired.macos_process, recorded.macos_process);
    drop(retirement);

    let mut next = namespace.acquire(TEST_PORT, fixture.avd()).unwrap();
    assert_eq!(fixture.read(TEST_PORT).state, State::Reserved);
    assert_eq!(fixture.read(TEST_PORT).macos_process, None);
    next.confirm_sockets().unwrap();
}

#[test]
fn orphan_recovery_requires_exit_and_serializes_allocation() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let expected = fixture.read(TEST_PORT);
    let mut recovery = Namespace::open(&fixture.root)
        .unwrap()
        .open_orphan_recovery(TEST_PORT, &expected)
        .unwrap();

    assert!(Namespace::open(&fixture.root)
        .unwrap()
        .acquire(TEST_PORT, fixture.avd())
        .is_err());
    owner.exit();
    let adb = crate::adb::test_support::FakeAdb::start_with_devices("", |_, _| Vec::new());
    recovery.recover_orphaned_at(adb.addr()).unwrap();
    assert_eq!(fixture.read(TEST_PORT).state, State::Retired);
}

#[test]
fn occupied_console_or_adb_port_blocks_retirement() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
    owner.exit();
    for occupied in [TEST_PORT, TEST_PORT + 1] {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, occupied)).unwrap();
        assert!(retirement.retire().is_err());
        assert_eq!(fixture.read(TEST_PORT).state, State::VerifiedActive);
        drop(listener);
    }
    retirement.retire().unwrap();
    assert_eq!(fixture.read(TEST_PORT).state, State::Retired);
}

#[test]
fn other_process_or_launch_identity_gets_no_retirement_authority() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let owner = Owner::start();
    let other = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let before = lock_bytes(&fixture, TEST_PORT);
    let open = |serial: &str, name: &str, pid: u32| {
        Namespace::open(&fixture.root)
            .unwrap()
            .open_for_retirement(TEST_PORT, serial, name, pid)
            .unwrap()
            .is_some()
    };
    let serial = format!("emulator-{TEST_PORT}");
    assert!(!open(&serial, "Alpha", other.0.id()));
    assert!(!open("emulator-5554", "Alpha", owner.0.id()));
    assert!(!open(&serial, "Beta", owner.0.id()));

    // Same PID, different start time: a reused PID never proves the recorded launch.
    let mut stale = fixture.read(TEST_PORT);
    stale.macos_process.as_mut().unwrap().start_time = "native-v1:1.000001".into();
    fs::write(
        fixture.root.join(format!("{TEST_PORT}.lock")),
        serde_json::to_vec(&stale).unwrap(),
    )
    .unwrap();
    assert!(!open(&serial, "Alpha", owner.0.id()));
    fs::write(fixture.root.join(format!("{TEST_PORT}.lock")), &before).unwrap();
    assert!(open(&serial, "Alpha", owner.0.id()));
    assert_eq!(lock_bytes(&fixture, TEST_PORT), before);
}

#[test]
fn quarantined_and_unowned_post_intent_records_are_never_retired_or_rewritten() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let owner = Owner::start();
    let mut quarantined = test_record(TEST_PORT, State::Quarantined);
    quarantined.macos_process = Some(owner.identity());
    let legacy_active = test_record(TEST_PORT + 2, State::VerifiedActive);
    for record in [&quarantined, &legacy_active] {
        fs::write(
            fixture.root.join(format!("{}.lock", record.port)),
            serde_json::to_vec(record).unwrap(),
        )
        .unwrap();
    }
    let before = lock_bytes(&fixture, TEST_PORT);
    let serial = format!("emulator-{TEST_PORT}");
    assert!(Namespace::open(&fixture.root)
        .unwrap()
        .open_for_retirement(TEST_PORT, &serial, "Alpha", owner.0.id())
        .unwrap()
        .is_none());
    let error = namespace.acquire(TEST_PORT, fixture.avd()).err().unwrap();
    assert_eq!(
        crate::reservation_acquisition::Unavailable::of(&error),
        Some(crate::reservation_acquisition::Unavailable::Quarantined)
    );
    assert_eq!(lock_bytes(&fixture, TEST_PORT), before);
    // A VERIFIED_ACTIVE record without a recorded owner cannot be retired; acquisition
    // keeps quarantining it as before.
    assert!(Namespace::open(&fixture.root)
        .unwrap()
        .open_for_retirement(
            TEST_PORT + 2,
            &format!("emulator-{}", TEST_PORT + 2),
            "Alpha",
            owner.0.id()
        )
        .unwrap()
        .is_none());
    assert!(namespace.acquire(TEST_PORT + 2, fixture.avd()).is_err());
    assert_eq!(fixture.read(TEST_PORT + 2).state, State::Quarantined);
}

#[test]
fn retired_pair_goes_to_exactly_one_concurrent_acquirer() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
    owner.exit();
    // The stop holds the pair lock until retirement is durable.
    assert_eq!(
        crate::reservation_acquisition::Unavailable::of(
            &namespace.acquire(TEST_PORT, fixture.avd()).err().unwrap()
        ),
        Some(crate::reservation_acquisition::Unavailable::LockHeld)
    );
    retirement.retire().unwrap();
    drop(retirement);

    let barrier = std::sync::Barrier::new(8);
    let winners = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let namespace = Namespace::open(&fixture.root).unwrap();
                let result = namespace.acquire(TEST_PORT, fixture.avd());
                if result.is_ok() {
                    winners.fetch_add(1, Ordering::SeqCst);
                }
                barrier.wait();
            });
        }
    });
    assert_eq!(winners.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.read(TEST_PORT).state, State::Reserved);
}

#[test]
fn failed_or_abandoned_retirement_leaves_pair_unavailable() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let recorded = lock_bytes(&fixture, TEST_PORT);

    let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
    assert!(retirement.retire().is_err());
    drop(retirement);
    owner.exit();
    assert_eq!(lock_bytes(&fixture, TEST_PORT), recorded);
    // Without a stop that observed the exit, the dead owner proves nothing.
    assert!(!matches!(
        Namespace::open(&fixture.root).unwrap().open_for_retirement(
            TEST_PORT,
            &format!("emulator-{TEST_PORT}"),
            "Alpha",
            owner.0.id()
        ),
        Ok(Some(_))
    ));
    let error = namespace.acquire(TEST_PORT, fixture.avd()).err().unwrap();
    assert_eq!(
        crate::reservation_acquisition::Unavailable::of(&error),
        Some(crate::reservation_acquisition::Unavailable::PostIntent)
    );
    assert_eq!(lock_bytes(&fixture, TEST_PORT), recorded);
}

#[test]
fn retirement_touches_only_its_own_pair() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.test_pair_namespace();
    let mut owner = Owner::start();
    let neighbour = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    verified_active(&namespace, &fixture, TEST_PORT + 2, &neighbour);
    fs::write(
        fixture.root.join("5554.lock"),
        serde_json::to_vec(&test_record(5554, State::Quarantined)).unwrap(),
    )
    .unwrap();
    let others: Vec<_> = (5554..=5682)
        .step_by(2)
        .filter(|port| *port != TEST_PORT)
        .map(|port| (port, lock_bytes(&fixture, port)))
        .collect();
    let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
    owner.exit();
    retirement.retire().unwrap();
    for (port, bytes) in others {
        assert_eq!(lock_bytes(&fixture, port), bytes, "pair {port} changed");
    }
}

#[test]
fn repeated_start_stop_cycles_reuse_one_pair_beyond_pool_size() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    for _ in 0..66 {
        let mut owner = Owner::start();
        verified_active(&namespace, &fixture, TEST_PORT, &owner);
        let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
        owner.exit();
        retirement.retire().unwrap();
    }
    assert_eq!(fixture.read(TEST_PORT).state, State::Retired);
}

fn rewrite_owner_start(fixture: &Fixture, start_time: &str) {
    let mut record = fixture.read(TEST_PORT);
    record.macos_process.as_mut().unwrap().start_time = start_time.into();
    fs::write(
        fixture.root.join(format!("{TEST_PORT}.lock")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}

#[test]
fn legacy_lstart_record_still_retires_after_exit() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    let output = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &owner.0.id().to_string()])
        .output()
        .unwrap();
    let lstart = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    rewrite_owner_start(&fixture, &lstart);
    let mut retirement = authority(&fixture, TEST_PORT, &owner).unwrap();
    assert_eq!(
        retirement.retire().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    owner.exit();
    retirement.retire().unwrap();
    let retired = fixture.read(TEST_PORT);
    assert_eq!(retired.state, State::Retired);
    assert_eq!(retired.macos_process.unwrap().start_time, lstart);
}

#[test]
fn malformed_native_identity_never_grants_retirement() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let mut owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    rewrite_owner_start(&fixture, "native-v1:12x.000001");
    let before = lock_bytes(&fixture, TEST_PORT);
    owner.exit();
    assert!(Namespace::open(&fixture.root)
        .unwrap()
        .open_for_retirement(
            TEST_PORT,
            &format!("emulator-{TEST_PORT}"),
            "Alpha",
            owner.0.id()
        )
        .is_err());
    assert_eq!(lock_bytes(&fixture, TEST_PORT), before);
}

#[test]
fn legacy_identity_mismatch_on_live_pid_never_grants_retirement() {
    let _sockets = SOCKETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let fixture = Fixture::new();
    let namespace = fixture.open_test_pair();
    let owner = Owner::start();
    verified_active(&namespace, &fixture, TEST_PORT, &owner);
    rewrite_owner_start(&fixture, "Thu Jan  1 00:00:00 1970");
    let before = lock_bytes(&fixture, TEST_PORT);
    assert!(Namespace::open(&fixture.root)
        .unwrap()
        .open_for_retirement(
            TEST_PORT,
            &format!("emulator-{TEST_PORT}"),
            "Alpha",
            owner.0.id()
        )
        .is_err());
    assert_eq!(lock_bytes(&fixture, TEST_PORT), before);
}
