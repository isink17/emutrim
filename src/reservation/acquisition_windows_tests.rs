use super::{native_namespace_path, security_invariant, Namespace, NativeUser, SE_DACL_PROTECTED};
use crate::reservation_schema::{
    AvdIdentity, Record, State, CONSOLE_PORT_COUNT, FIRST_CONSOLE_PORT,
};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "emutrim-et22-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.join("reservations-v1"))
    }
    fn open(&self) -> Namespace {
        Namespace::open(&self.0).unwrap_or_else(|error| {
            panic!("opening fixture namespace {}: {error}", self.0.display())
        })
    }
    fn avd(&self) -> AvdIdentity {
        AvdIdentity {
            name: "TestAvd".into(),
            path: self.0.join("TestAvd.avd"),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn private_dacl_is_protected_for_directories_and_files() {
    let fixture = Fixture::new();
    let user = NativeUser::current().unwrap();
    let dir = fixture.0.clone();
    let mut security = super::PrivateSecurity::new(&user, true).unwrap();
    let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(dir.as_os_str())
        .chain(Some(0))
        .collect();
    assert_ne!(
        unsafe { super::CreateDirectoryW(wide.as_ptr(), security.attributes()) },
        0
    );
    drop(security);
    let directory = super::open_directory(&dir, true).unwrap();
    assert_descriptor_protected(&directory, &user);
    drop(directory);

    let path = fixture.0.with_extension("lock");
    let mut security = super::PrivateSecurity::new(&user, false).unwrap();
    let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str())
        .chain(Some(0))
        .collect();
    let handle = unsafe {
        super::CreateFileW(
            wide.as_ptr(),
            super::GENERIC_READ | super::GENERIC_WRITE | super::WRITE_DAC,
            super::FILE_SHARE_READ | super::FILE_SHARE_WRITE | super::FILE_SHARE_DELETE,
            security.attributes().cast(),
            1,
            super::FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(handle, -1isize as super::Handle);
    drop(security);
    let file = unsafe { std::fs::File::from_raw_handle(handle.cast()) };
    assert_descriptor_protected(&file, &user);
}

fn assert_descriptor_protected(file: &fs::File, user: &NativeUser) {
    use std::os::windows::io::AsRawHandle;
    let mut owner = std::ptr::null_mut();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    let status = unsafe {
        super::GetSecurityInfo(
            file.as_raw_handle().cast(),
            super::SE_FILE_OBJECT,
            super::OWNER_SECURITY_INFORMATION | super::DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(status, 0);
    assert!(!dacl.is_null());
    let mut control = 0u16;
    let mut revision = 0u32;
    assert_ne!(
        unsafe { super::GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) },
        0
    );
    assert_ne!(control & SE_DACL_PROTECTED, 0, "control={control:#06x}");
    unsafe { super::LocalFree(descriptor) };
    security_invariant(file, user).unwrap();
}

#[test]
fn token_sid_and_known_folder_ignore_environment_and_cwd() {
    let sid = NativeUser::current().unwrap();
    assert!(!sid.sid.is_empty());
    let expected = native_namespace_path().unwrap();
    let temp = std::env::temp_dir();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "reservation_acquisition::windows::tests::native_path_helper",
            "--nocapture",
        ])
        .current_dir(&temp)
        .env("ET22_PATH_HELPER", "1")
        .env("EMUTRIM_HOME", temp.join("bad-home"))
        .env("USERPROFILE", temp.join("bad-profile"))
        .env("LOCALAPPDATA", temp.join("bad-local"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "path helper failed: stdout={} stderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let output = String::from_utf8_lossy(&result.stdout);
    let actual = PathBuf::from(
        output
            .lines()
            .find_map(|line| line.strip_prefix("NAMESPACE="))
            .unwrap(),
    );
    assert_eq!(actual, expected);
    assert!(actual.ends_with("EmuTrim\\reservations-v1"));
}

#[test]
fn native_path_helper() {
    if std::env::var_os("ET22_PATH_HELPER").is_some() {
        println!("NAMESPACE={}", native_namespace_path().unwrap().display());
    }
}

#[test]
fn local_app_data_parent_has_only_trusted_write_authority() {
    let user = NativeUser::current().unwrap();
    let namespace = native_namespace_path().unwrap();
    let local_app_data = namespace
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap();
    let handle = super::open_directory(local_app_data, false).unwrap();
    super::local_app_data_parent_invariant(&handle, &user).unwrap();
}

#[test]
fn readonly_observer_reports_safe_reserved_post_intent_and_invalid_states() {
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let clean_record = fs::read(fixture.0.join("5554.lock")).unwrap();
    let clean = super::inspect_at(&fixture.0).unwrap();
    assert_eq!(fs::read(fixture.0.join("5554.lock")).unwrap(), clean_record);
    assert_eq!(clean.len(), CONSOLE_PORT_COUNT);
    assert!(clean
        .iter()
        .all(|item| item.record.as_ref().unwrap().state == State::SafeAbort));

    let port = 5680;
    let mut reservation = namespace.acquire(port, fixture.avd()).unwrap();
    let reserved_record = fs::read(fixture.0.join(format!("{port}.lock"))).unwrap();
    let held = super::inspect_at(&fixture.0).unwrap();
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        reserved_record
    );
    let item = held.iter().find(|item| item.port == port).unwrap();
    assert_eq!(item.record.as_ref().unwrap().state, State::Reserved);
    assert_eq!(item.locked, None);
    reservation.confirm_sockets().unwrap();
    reservation.launch_intent().unwrap();
    let post_intent = super::inspect_at(&fixture.0).unwrap();
    assert_eq!(
        post_intent
            .iter()
            .find(|item| item.port == port)
            .unwrap()
            .record
            .as_ref()
            .unwrap()
            .state,
        State::LaunchIntent
    );
    drop(reservation);

    let path = fixture.0.join("5554.lock");
    let mut record_file = super::private_file(&path, true).unwrap();
    record_file.set_len(0).unwrap();
    use std::io::Write;
    record_file.write_all(b"{}").unwrap();
    record_file.sync_all().unwrap();
    let invalid = super::inspect_at(&fixture.0).unwrap();
    let item = invalid.iter().find(|item| item.port == 5554).unwrap();
    assert!(item.record.is_none());
    assert!(item.reason.as_deref().unwrap().starts_with("invalid:"));
}

#[test]
fn readonly_observer_rejects_unsafe_namespace_security() {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.0).unwrap();
    assert!(super::inspect_at(&fixture.0).is_err());
}

#[test]
fn namespace_initializes_exact_pair_set_and_reopens() {
    let fixture = Fixture::new();
    let namespace = fixture.open();
    drop(namespace);
    assert_eq!(
        fs::read_dir(&fixture.0).unwrap().count(),
        CONSOLE_PORT_COUNT + 1
    );
    let reopened = fixture.open();
    let reservation = reopened.acquire(FIRST_CONSOLE_PORT, fixture.avd()).unwrap();
    assert_eq!(reservation.record.state, State::Reserved);
}

#[test]
fn retirement_namespace_open_never_initializes_missing_paths() {
    let fixture = Fixture::new();
    assert!(!fixture.0.exists());
    assert!(Namespace::open_existing(&fixture.0).is_err());
    assert!(!fixture.0.exists());
}

#[test]
fn retirement_authority_does_not_rewrite_non_verified_record() {
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let before = fs::read(fixture.0.join("5554.lock")).unwrap();
    assert!(namespace.open_verified_active_for_retirement(5554).is_err());
    assert_eq!(fs::read(fixture.0.join("5554.lock")).unwrap(), before);
}

#[test]
fn malformed_manifest_and_replaced_registered_file_fail_closed() {
    let fixture = Fixture::new();
    drop(fixture.open());
    fs::write(fixture.0.join("manifest.json"), b"{}").unwrap();
    assert!(Namespace::open(&fixture.0).is_err());

    let other = Fixture::new();
    drop(other.open());
    let path = other.0.join("5554.lock");
    fs::remove_file(&path).unwrap();
    fs::write(
        &path,
        serde_json::to_vec(&Record {
            schema_version: 1,
            port: 5554,
            serial: "emulator-5554".into(),
            avd: None,
            state: State::SafeAbort,
            windows_job: None,
            macos_process: None,
        })
        .unwrap(),
    )
    .unwrap();
    assert!(Namespace::open(&other.0).is_err());
}

#[test]
fn post_intent_record_is_never_reclaimed_after_lock_release() {
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let mut reservation = namespace.acquire(5554, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    reservation.launch_intent().unwrap();
    drop(reservation);
    assert!(namespace.acquire(5554, fixture.avd()).is_err());
}

fn write_pair_record(root: &std::path::Path, record: &Record) {
    let mut file = super::private_file(&root.join(format!("{}.lock", record.port)), true).unwrap();
    file.set_len(0).unwrap();
    file.write_all(&serde_json::to_vec(record).unwrap())
        .unwrap();
    file.sync_all().unwrap();
}

fn free_test_pair() -> u16 {
    use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let start = NEXT.fetch_add(2, Ordering::Relaxed) % CONSOLE_PORT_COUNT;
    for offset in 0..CONSOLE_PORT_COUNT {
        let port = FIRST_CONSOLE_PORT + (((start + offset) % CONSOLE_PORT_COUNT) as u16) * 2;
        if let (Ok(console), Ok(adb)) = (
            TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)),
            TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port + 1)),
        ) {
            drop((console, adb));
            return port;
        }
    }
    panic!("no free ET-22 test port pair")
}

#[test]
fn retired_pair_reacquisition_clears_old_job_and_keeps_new_avd() {
    let fixture = Fixture::new();
    drop(fixture.open());
    let port = 5680;
    write_pair_record(
        &fixture.0,
        &Record {
            schema_version: 1,
            port,
            serial: format!("emulator-{port}"),
            avd: Some(fixture.avd()),
            state: State::Retired,
            windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
                generation: "0123456789abcdef0123456789abcdef".into(),
                process_id: Some(12345),
                process_creation_ticks: Some(67890),
            }),
            macos_process: None,
        },
    );
    let namespace = fixture.open();
    let reservation = namespace
        .acquire(
            port,
            AvdIdentity {
                name: "NewAvd".into(),
                path: fixture.0.join("NewAvd.avd"),
            },
        )
        .unwrap();
    assert_eq!(reservation.record.state, State::Reserved);
    assert_eq!(reservation.record.avd.as_ref().unwrap().name, "NewAvd");
    assert!(reservation.record.windows_job.is_none());
    let persisted = Record::parse(
        &fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        port,
    )
    .unwrap();
    assert_eq!(persisted.state, State::Reserved);
    assert!(persisted.windows_job.is_none());
    assert_eq!(persisted.avd.unwrap().name, "NewAvd");
}

#[test]
fn authorized_acquisition_accepts_fresh_safe_abort_with_null_initial_metadata() {
    let fixture = Fixture::new();
    drop(fixture.open());
    let port = 5682;
    let record = Record {
        schema_version: 1,
        port,
        serial: format!("emulator-{port}"),
        avd: None,
        state: State::SafeAbort,
        windows_job: None,
        macos_process: None,
    };
    write_pair_record(&fixture.0, &record);
    let bytes = fs::read(fixture.0.join(format!("{port}.lock"))).unwrap();
    let expected = super::sha256_hex(&bytes).unwrap();
    let namespace = fixture.open();
    let reservation = namespace
        .acquire_authorized(port, fixture.avd(), &expected)
        .unwrap();
    assert_eq!(reservation.record.state, State::Reserved);
    assert_eq!(reservation.record.avd.as_ref(), Some(&fixture.avd()));
    assert!(reservation.record.windows_job.is_none());
}

#[test]
fn authorized_acquisition_matches_hash_retired_state_avd_and_quiescent_prior_job() {
    let fixture = Fixture::new();
    drop(fixture.open());
    let port = 5680;
    let record = Record {
        schema_version: 1,
        port,
        serial: format!("emulator-{port}"),
        avd: Some(fixture.avd()),
        state: State::Retired,
        windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
            generation: format!(
                "{:032x}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ),
            process_id: Some(u32::MAX),
            process_creation_ticks: Some(67890),
        }),
        macos_process: None,
    };
    let bytes = serde_json::to_vec(&record).unwrap();
    write_pair_record(&fixture.0, &record);
    let expected = super::sha256_hex(&bytes).unwrap();
    let namespace = fixture.open();
    let reservation = namespace
        .acquire_authorized(port, fixture.avd(), &expected)
        .unwrap();
    assert_eq!(reservation.record.state, State::Reserved);
    assert_eq!(reservation.record.avd.as_ref(), Some(&fixture.avd()));
    assert!(reservation.record.windows_job.is_none());
}

#[test]
fn authorized_acquisition_refuses_hash_avd_or_state_mismatch_without_write() {
    let fixture = Fixture::new();
    drop(fixture.open());
    let port = 5678;
    let record = Record {
        schema_version: 1,
        port,
        serial: format!("emulator-{port}"),
        avd: Some(fixture.avd()),
        state: State::Retired,
        windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
            generation: format!(
                "{:032x}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ),
            process_id: Some(u32::MAX),
            process_creation_ticks: Some(67890),
        }),
        macos_process: None,
    };
    write_pair_record(&fixture.0, &record);
    let original = fs::read(fixture.0.join(format!("{port}.lock"))).unwrap();
    let expected = super::sha256_hex(&original).unwrap();
    let namespace = fixture.open();
    let hash_mismatch = namespace
        .acquire_authorized(port, fixture.avd(), &"0".repeat(64))
        .err()
        .expect("changed record hash must be refused");
    assert_eq!(
        hash_mismatch.to_string(),
        "authorized reservation record SHA256 changed before acquisition"
    );
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        original
    );
    assert!(namespace
        .acquire_authorized(
            port,
            AvdIdentity {
                name: "OtherAvd".into(),
                path: fixture.0.join("OtherAvd.avd"),
            },
            &expected,
        )
        .is_err());
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        original
    );
    let mut verified_active = record.clone();
    verified_active.state = State::VerifiedActive;
    write_pair_record(&fixture.0, &verified_active);
    let active_bytes = fs::read(fixture.0.join(format!("{port}.lock"))).unwrap();
    let active_hash = super::sha256_hex(&active_bytes).unwrap();
    assert!(namespace
        .acquire_authorized(port, fixture.avd(), &active_hash)
        .is_err());
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        active_bytes
    );
}

#[test]
fn authorized_acquisition_rejects_bad_hash_and_running_prior_process_without_write() {
    use crate::platform::PersistentJob;

    let fixture = Fixture::new();
    drop(fixture.open());
    let port = 5676;
    let job = PersistentJob::create_unique().unwrap();
    let record = Record {
        schema_version: 1,
        port,
        serial: format!("emulator-{port}"),
        avd: Some(fixture.avd()),
        state: State::Retired,
        windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
            generation: job.generation().into(),
            process_id: Some(std::process::id()),
            process_creation_ticks: Some(
                job.process_identity(std::process::id())
                    .unwrap()
                    .unwrap()
                    .creation_ticks(),
            ),
        }),
        macos_process: None,
    };
    write_pair_record(&fixture.0, &record);
    let original = fs::read(fixture.0.join(format!("{port}.lock"))).unwrap();
    let expected = super::sha256_hex(&original).unwrap();
    let namespace = fixture.open();
    assert!(namespace
        .acquire_authorized(port, fixture.avd(), "not-a-hash")
        .is_err());
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        original
    );
    assert!(namespace
        .acquire_authorized(port, fixture.avd(), &expected)
        .is_err());
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        original
    );
}

#[test]
fn authorized_acquisition_rejects_nonquiescent_prior_job_without_write() {
    use crate::platform::{spawn_in_job, PersistentJob};
    use std::process::Command;

    let fixture = Fixture::new();
    drop(fixture.open());
    let port = 5678;
    let job = PersistentJob::create_unique().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "platform::windows::tests::persistent_job_descendant_helper",
            "--nocapture",
        ])
        .env("ET22_JOB_DESCENDANT", "1")
        .env("ET22_JOB_SLEEP_MS", "30000");
    let child = spawn_in_job(command, &job, false, None).unwrap();
    assert!(job.active_process_count().unwrap() > 0);
    let record = Record {
        schema_version: 1,
        port,
        serial: format!("emulator-{port}"),
        avd: Some(fixture.avd()),
        state: State::Retired,
        windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
            generation: job.generation().into(),
            process_id: Some(u32::MAX),
            process_creation_ticks: Some(67890),
        }),
        macos_process: None,
    };
    write_pair_record(&fixture.0, &record);
    let original = fs::read(fixture.0.join(format!("{port}.lock"))).unwrap();
    let expected = super::sha256_hex(&original).unwrap();
    let namespace = fixture.open();
    let error = match namespace.acquire_authorized(port, fixture.avd(), &expected) {
        Ok(_) => panic!("non-quiescent prior Job was accepted"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("prior Job is still active"));
    assert_eq!(
        fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        original
    );
    job.terminate(1).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "prior Job child did not exit after termination"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn native_sha256_matches_known_vector() {
    assert_eq!(
        super::sha256_hex(b"abc").unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn other_post_intent_states_remain_unavailable() {
    let fixture = Fixture::new();
    drop(fixture.open());
    for state in [
        State::LaunchIntent,
        State::SpawnedUnverified,
        State::VerifiedActive,
        State::Quarantined,
    ] {
        let port = 5668;
        let windows_job = Some(crate::reservation_schema::WindowsJobIdentity {
            generation: "0123456789abcdef0123456789abcdef".into(),
            process_id: (state != State::LaunchIntent).then_some(12345),
            process_creation_ticks: (state != State::LaunchIntent).then_some(67890),
        });
        write_pair_record(
            &fixture.0,
            &Record {
                schema_version: 1,
                port,
                serial: format!("emulator-{port}"),
                avd: Some(fixture.avd()),
                state,
                windows_job,
                macos_process: None,
            },
        );
        assert!(
            fixture.open().acquire(port, fixture.avd()).is_err(),
            "{state:?}"
        );
    }
}

#[test]
fn retirement_authority_holds_pair_lock_and_persists_retired_with_identity() {
    use crate::platform::PersistentJob;
    let fixture = Fixture::new();
    drop(fixture.open());
    let port = free_test_pair();
    let job = PersistentJob::create_unique().unwrap();
    let generation = job.generation().to_owned();
    write_pair_record(
        &fixture.0,
        &Record {
            schema_version: 1,
            port,
            serial: format!("emulator-{port}"),
            avd: Some(fixture.avd()),
            state: State::VerifiedActive,
            windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
                generation,
                process_id: Some(12345),
                process_creation_ticks: Some(67890),
            }),
            macos_process: None,
        },
    );
    let mut retirement = fixture
        .open()
        .open_verified_active_for_retirement(port)
        .unwrap();
    assert_eq!(retirement.record().state, State::VerifiedActive);
    assert!(fixture.open().acquire(port, fixture.avd()).is_err());
    let old_job = retirement.record().windows_job.clone();
    retirement.retire_with_socket_proof(&job).unwrap();
    drop(retirement);
    let persisted = Record::parse(
        &fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        port,
    )
    .unwrap();
    assert_eq!(persisted.state, State::Retired);
    assert_eq!(persisted.windows_job, old_job);
    assert!(fixture.open().acquire(port, fixture.avd()).is_ok());
}

#[test]
fn retirement_refuses_occupied_console_or_adb_socket() {
    use crate::platform::PersistentJob;
    use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
    for occupied_offset in [0, 1] {
        let fixture = Fixture::new();
        drop(fixture.open());
        let port = free_test_pair();
        let job = PersistentJob::create_unique().unwrap();
        let generation = job.generation().to_owned();
        write_pair_record(
            &fixture.0,
            &Record {
                schema_version: 1,
                port,
                serial: format!("emulator-{port}"),
                avd: Some(fixture.avd()),
                state: State::VerifiedActive,
                windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
                    generation,
                    process_id: Some(12345),
                    process_creation_ticks: Some(67890),
                }),
                macos_process: None,
            },
        );
        let mut retirement = fixture
            .open()
            .open_verified_active_for_retirement(port)
            .unwrap();
        let _occupied = TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            port + occupied_offset,
        ))
        .unwrap();
        assert!(retirement.retire_with_socket_proof(&job).is_err());
        drop(retirement);
        let persisted = Record::parse(
            &fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
            port,
        )
        .unwrap();
        assert_eq!(persisted.state, State::VerifiedActive);
    }
}

#[test]
fn active_synthetic_job_member_prevents_retirement() {
    use crate::platform::{spawn_in_job, PersistentJob};
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};
    let fixture = Fixture::new();
    drop(fixture.open());
    let port = free_test_pair();
    let job = PersistentJob::create_unique().unwrap();
    write_pair_record(
        &fixture.0,
        &Record {
            schema_version: 1,
            port,
            serial: format!("emulator-{port}"),
            avd: Some(fixture.avd()),
            state: State::VerifiedActive,
            windows_job: Some(crate::reservation_schema::WindowsJobIdentity {
                generation: job.generation().into(),
                process_id: Some(12345),
                process_creation_ticks: Some(67890),
            }),
            macos_process: None,
        },
    );
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "platform::windows::tests::persistent_job_diagnostic_sleep_child",
            "--nocapture",
        ])
        .env("ET22_DIAGNOSTIC_SLEEP_CHILD", "1");
    let member = spawn_in_job(command, &job, false, None).unwrap();
    let mut retirement = fixture
        .open()
        .open_verified_active_for_retirement(port)
        .unwrap();
    let result = retirement.retire_with_socket_proof(&job);
    member.terminate_job().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while member.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "synthetic Job member did not exit"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(result.is_err());
    let persisted = Record::parse(
        &fs::read(fixture.0.join(format!("{port}.lock"))).unwrap(),
        port,
    )
    .unwrap();
    assert_eq!(persisted.state, State::VerifiedActive);
}

#[test]
fn persistent_job_identity_is_durable_before_and_after_spawn() {
    let fixture = Fixture::new();
    let namespace = fixture.open();
    let mut reservation = namespace.acquire(5678, fixture.avd()).unwrap();
    reservation.confirm_sockets().unwrap();
    let generation = "0123456789abcdef0123456789abcdef";
    reservation.launch_intent_for_job(generation).unwrap();
    let launch_intent =
        Record::parse(&fs::read(fixture.0.join("5678.lock")).unwrap(), 5678).unwrap();
    assert_eq!(launch_intent.state, State::LaunchIntent);
    let identity = launch_intent.windows_job.unwrap();
    assert_eq!(identity.generation, generation);
    assert_eq!(identity.process_id, None);
    assert_eq!(identity.process_creation_ticks, None);

    reservation
        .spawned_unverified_with_identity(12345, 67890)
        .unwrap();
    let spawned = Record::parse(&fs::read(fixture.0.join("5678.lock")).unwrap(), 5678).unwrap();
    assert_eq!(spawned.state, State::SpawnedUnverified);
    let identity = spawned.windows_job.unwrap();
    assert_eq!(identity.process_id, Some(12345));
    assert_eq!(identity.process_creation_ticks, Some(67890));
    reservation.verified_active().unwrap();
}

#[test]
fn reparse_root_is_rejected_when_symlink_creation_is_available() {
    let fixture = Fixture::new();
    let target = Fixture::new();
    fs::create_dir(&target.0).unwrap();
    let link = fixture.0.with_extension("junction");
    if std::os::windows::fs::symlink_dir(&target.0, &link).is_ok() {
        assert!(Namespace::open(&link).is_err());
        let _ = fs::remove_dir(&link);
    }
}

fn helper_args(root: &std::path::Path, port: u16, mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "reservation_acquisition::windows::tests::lock_helper",
            "--nocapture",
        ])
        .env("ET22_HELPER_ROOT", root)
        .env("ET22_HELPER_PORT", port.to_string())
        .env("ET22_HELPER_MODE", mode);
    command
}

struct HoldingHelper {
    child: Child,
    input: ChildStdin,
}

impl HoldingHelper {
    fn start(fixture: &Fixture) -> Self {
        assert!(
            fixture.0.is_dir(),
            "lock fixture disappeared before helper start: {}",
            fixture.0.display()
        );
        let mut child = helper_args(&fixture.0, 5554, "hold")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let mut reader = BufReader::new(output);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut output = String::new();
            let result = (|| {
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? == 0 {
                        break;
                    }
                    let locked = line.trim() == "LOCKED";
                    output.push_str(&line);
                    if locked {
                        break;
                    }
                }
                Ok::<_, std::io::Error>(output)
            })();
            let _ = sender.send(result);
        });
        let ready = match receiver.recv_timeout(std::time::Duration::from_secs(15)) {
            Ok(Ok(ready)) => ready,
            Ok(Err(error)) => panic!("reading lock helper output: {error}"),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut stderr);
                }
                panic!(
                    "lock helper timed out on {}: {error}; stderr={stderr}",
                    fixture.0.display()
                );
            }
        };
        if !ready.lines().any(|line| line.trim() == "LOCKED") {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                use std::io::Read;
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!(
                "lock helper did not acquire {}: stdout={ready:?} stderr={stderr}",
                fixture.0.display()
            );
        }
        Self {
            input: child.stdin.take().unwrap(),
            child,
        }
    }
}

#[test]
fn cooperating_process_lock_is_pair_scoped_and_released_on_exit() {
    let fixture = Fixture::new();
    drop(fixture.open());
    let mut first = HoldingHelper::start(&fixture);
    let second = helper_args(&fixture.0, 5554, "probe")
        .current_dir(std::env::temp_dir())
        .env("EMUTRIM_HOME", "C:\\different")
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("same=blocked distinct=ok"));
    first.input.write_all(b"exit\n").unwrap();
    first.child.wait().unwrap();
    let after_exit = helper_args(&fixture.0, 5554, "probe")
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(after_exit.status.success());
    assert!(String::from_utf8_lossy(&after_exit.stdout).contains("same=ok distinct=ok"));
}

#[test]
fn lock_helper() {
    let Ok(root) = std::env::var("ET22_HELPER_ROOT") else {
        return;
    };
    let port: u16 = std::env::var("ET22_HELPER_PORT").unwrap().parse().unwrap();
    let mode = std::env::var("ET22_HELPER_MODE").unwrap();
    let root = PathBuf::from(root);
    eprintln!("lock helper opening namespace {}", root.display());
    let namespace = Namespace::open(&root)
        .unwrap_or_else(|error| panic!("helper opening namespace {}: {error}", root.display()));
    eprintln!("lock helper opened namespace {}", root.display());
    let avd = AvdIdentity {
        name: "TestAvd".into(),
        path: PathBuf::from("C:\\TestAvd.avd"),
    };
    if mode == "hold" {
        let _reservation = namespace.acquire(port, avd).unwrap();
        eprintln!("lock helper acquired pair {port}");
        println!("LOCKED");
        std::io::stdout().flush().unwrap();
        let mut command = String::new();
        std::io::stdin().read_line(&mut command).unwrap();
        return;
    }
    let same = match namespace.acquire(port, avd.clone()) {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => "blocked",
        Ok(_) => "ok",
        Err(error) => panic!("same pair acquire failed unexpectedly: {error}"),
    };
    let distinct = match namespace.acquire(port + 2, avd) {
        Ok(_) => "ok",
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => "blocked",
        Err(error) => panic!("distinct pair acquire failed unexpectedly: {error}"),
    };
    println!("same={same} distinct={distinct}");
}
