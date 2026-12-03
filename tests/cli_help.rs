use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn emutrim(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_emutrim"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn command_help_succeeds_and_describes_supported_syntax() {
    for (args, expected) in [
        (&["start", "--help"][..], "--headless"),
        (&["doctor", "--help"], "--json"),
        (&["status", "--help"], "<SERIAL>"),
        (&["stop", "--help"], "<SERIAL|AVD>"),
        (&["reset", "--help"], "-wipe-data"),
        (&["slim", "--help"], "--dry-run"),
        (&["restore", "--help"], "off is an alias"),
        (&["watch", "--help"], "--skip=GROUP"),
        (&["stats", "--help"], "--seconds=N"),
        (
            &["tune-avd", "--help"],
            "4096 MB for API 37+ or detected 16 KB images",
        ),
        (&["list-avds", "--help"], "Usage: emutrim list-avds"),
        (
            &["managed", "--help"],
            "root|status|setup [AVD] [--image=PACKAGE]|clean",
        ),
        (&["managed", "root", "--help"], "managed root"),
        (&["managed", "status", "--help"], "managed status"),
        (&["managed", "setup", "--help"], "Apple Silicon macOS"),
        (
            &["managed", "clean", "--help"],
            "previews managed payload cleanup",
        ),
    ] {
        let output = emutrim(args);
        assert!(output.status.success(), "{args:?}: {:?}", output.stderr);
        assert!(String::from_utf8_lossy(&output.stdout).contains(expected));
    }
}

#[test]
fn reset_help_states_scope_confirmation_and_preserved_data() {
    let output = emutrim(&["reset", "--help"]);
    let help = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "managed AVD",
        "dry-run",
        "Running AVDs are refused",
        "sdcard.img",
        "leaves AVD stopped",
        "incomplete reset blocks",
    ] {
        assert!(help.contains(expected), "missing {expected:?}: {help}");
    }
}

#[test]
fn json_argument_errors_are_single_valid_documents_and_nonzero() {
    for args in [
        &["doctor", "--json", "--unknown"][..],
        &["list-avds", "--json", "--unknown"][..],
    ] {
        let output = emutrim(args);
        assert!(!output.status.success());
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["ok"], false);
        assert!(value["error"]["code"].is_string());
    }
}

#[test]
fn help_does_not_clean_managed_files_and_invalid_arguments_still_fail() {
    let root = std::env::temp_dir().join(format!(
        "emutrim-help-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let marker = root.join("managed/keep");
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "keep").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_emutrim"))
        .args(["managed", "clean", "--yes", "--help"])
        .env("EMUTRIM_HOME", &root)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(marker.is_file());

    assert!(!emutrim(&["start", "--unknown"]).status.success());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn logs_lookup_does_not_mutate_unknown_or_unsafe_directories() {
    use std::os::unix::fs::PermissionsExt;

    let root = std::env::current_dir()
        .unwrap()
        .join(".emutrim-dev")
        .join(format!(
            "logs-read-only-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let logs = root.join("logs");
    let avd = logs.join("42");
    let unknown = avd.join("notes");
    let numeric_unrelated = avd.join("1-2-3");
    let unsafe_recognized = avd.join("4-5-6");
    fs::create_dir_all(&unknown).unwrap();
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&avd, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&numeric_unrelated).unwrap();
    fs::write(numeric_unrelated.join("metadata.json"), b"{}").unwrap();
    fs::create_dir(&unsafe_recognized).unwrap();
    fs::write(
        unsafe_recognized.join("metadata.json"),
        br#"{"schema":1,"avd":"B","pid":null,"process_start_identity":null,"started_at_unix_ms":4,"updated_at_unix_ms":4,"console_port":null,"adb_port":null,"arguments":[],"lifecycle_result":"failed","child_exit_status":null,"failure_kind":"Other","failure":"test"}"#,
    )
    .unwrap();
    for name in ["stdout.log", "stderr.log"] {
        fs::write(unsafe_recognized.join(name), b"").unwrap();
    }
    for path in [&unknown, &numeric_unrelated, &unsafe_recognized] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let output = Command::new(env!("CARGO_BIN_EXE_emutrim"))
        .args(["logs", "B"])
        .env("EMUTRIM_HOME", &root)
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for path in [&unknown, &numeric_unrelated, &unsafe_recognized] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    fs::remove_dir_all(root).unwrap();
}
