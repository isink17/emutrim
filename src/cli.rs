pub fn print_help() {
    let managed_root = if cfg!(windows) {
        "%USERPROFILE%\\.emutrim"
    } else {
        "~/.emutrim"
    };
    let stats_note = if cfg!(windows) {
        "stats reports Windows process metrics."
    } else if cfg!(target_os = "macos") {
        "stats is not supported on macOS."
    } else {
        "stats is not available on this platform."
    };
    println!("emutrim {}\n\nUsage:\n  emutrim devices [--json]\n  emutrim dashboard\n  emutrim doctor [AVD] [--serial=SERIAL] [--managed] [--json]\n  emutrim status <SERIAL> [--json]\n  emutrim stop <SERIAL|AVD>\n  emutrim logs <AVD>\n  emutrim restart <AVD> [--headless]\n  emutrim fleet [--json]\n  emutrim start <AVD> [--managed] [--ram=N] [--reservation-port=N] [--reservation-sha256=HEX] [--no-slim] [--timings] [--cold-boot] [--headless]\n  emutrim watch [SERIAL | --serial=SERIAL] [--adb-port=N] [--dry-run] [--keep=PACKAGE] [--skip=GROUP]\n  emutrim slim [SERIAL | --serial=SERIAL] [--dry-run] [--keep=PACKAGE] [--skip=GROUP]\n  emutrim restore [SERIAL | --serial=SERIAL]\n  emutrim off [SERIAL | --serial=SERIAL]\n  emutrim stats <SERIAL> [--seconds=N]\n  emutrim tune-avd [AVD] [--managed] [--ram=N]\n  emutrim list-avds [--managed] [--json]\n  emutrim managed root|status|limit [1-10|default]|setup [AVD] [--image=PACKAGE]|clean [--yes]\n  emutrim --version, -V\n\nDefault EmuTrim managed root: {managed_root}; override: EMUTRIM_HOME.\nManaged launch output and metadata are retained under <root>/logs; use logs <AVD> to locate the latest attempt.\nstart launches and waits for the exact transport to finish booting, then applies reversible slimming unless --no-slim is set. --timings reports startup phases; --cold-boot bypasses Quick Boot for that launch. --headless adds only -no-window. --reservation-port selects one exact console/ADB pair and fails closed when unavailable. --reservation-sha256 additionally requires the exact Windows RETIRED record hash and AVD identity under the namespace lock; it requires --reservation-port.\nstatus is read-only; unavailable values are omitted in human output and null in JSON. stop requires exact authenticated console identity and never targets physical devices.\nGuest mutation requires verified emulator identity and completed boot. Runtime ADB uses the smart socket; no adb.exe subprocess.\n{stats_note}", env!("CARGO_PKG_VERSION"));
    println!("  emutrim clear [AVD_NAME|all] [--yes]");
    println!("  emutrim reset <AVD_NAME> [--yes] [--reservation-port=N]");
}

pub fn command_help(command: &str, args: &[String]) -> Option<&'static str> {
    if !args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return None;
    }
    Some(match command {
        "devices" => "Usage: emutrim devices [--json]\n\nRead-only inventory of connected ADB targets, installed AVDs, and the EmuTrim test-lab root. Does not start the ADB server.",
        "dashboard" => "Usage: emutrim dashboard\n\nServe the read-only fleet dashboard on 127.0.0.1:8765 (/ fleet, /api/fleet JSON, /inventory targets, reservations and test lab).",
        "start" => "Usage: emutrim start <AVD> [--managed] [--ram=N] [--reservation-port=N] [--reservation-sha256=HEX] [--no-slim] [--cold-boot] [--timings] [--headless]\n\n--headless adds -no-window. --ram=N sets RAM in MB; omitted uses AVD's configured RAM. --reservation-port selects one exact console/ADB pair and fails closed when unavailable. --reservation-sha256 additionally requires the exact Windows RETIRED record hash and AVD identity under the namespace lock; it requires --reservation-port. --no-slim skips slimming after boot. --cold-boot bypasses Quick Boot for this launch. --timings reports startup phases.",
        "status" => "Usage: emutrim status <SERIAL> [--json]\n\nSERIAL is required. Reports transport, emulator/physical/unknown identity, available boot and saved state, AVD name, and managed/external/unknown ownership. Physical devices are read-only.",
        "logs" => "Usage: emutrim logs <AVD>\n\nPrints the latest managed launch diagnostics directory.",
        "stop" => "Usage: emutrim stop <SERIAL|AVD>\n\nSERIAL targets exact emulator. AVD name requires one exact authenticated console match. Physical devices are refused; shutdown does not require boot completion. Existing stopped AVD reports already stopped; ambiguous identity refuses.",
        "clear" => "Usage: emutrim clear [AVD_NAME|all] [--yes]\n\nClears EmuTrim-managed AVD definitions and their mutable AVD files only. With a named target or all and no --yes, performs a fully validated dry run. clear without a target uses an interactive selector and confirmation; --yes skips confirmation after selection. Running targets and uncertain console authentication are refused. External AVDs, SDK packages, and system images are never removed. managed clean --yes removes the broader managed payload.",
        "reset" => "Usage: emutrim reset <AVD_NAME> [--yes] [--reservation-port=N]\n\nResets positively verified EmuTrim-managed AVD guest userdata with Emulator -wipe-data. Without --yes, validates and prints a dry-run plan. Running AVDs are refused. Preserves AVD definition, managed SDK/system image, and sdcard.img; leaves AVD stopped. --reservation-port selects one exact console/ADB pair and fails closed when unavailable. An incomplete reset blocks start, slim, restore/off, watch, and clear for this AVD until reset is retried with --yes.",
        "doctor" => "Usage: emutrim doctor [AVD] [--serial=SERIAL] [--managed] [--json]\n\nChecks SDK, Emulator, ADB, installed AVDs, and optional AVD or running target. --managed selects EmuTrim-managed Android assets. --json emits structured checks.",
        "slim" => "Usage: emutrim slim [SERIAL | --serial=SERIAL] [--adb-port=N] [--dry-run] [--keep=PACKAGE] [--skip=GROUP]\n\n--skip groups: animations,bglimit,sync,location,setup,bluetooth. Without a serial, requires exactly one running emulator.",
        "restore" | "off" => "Usage: emutrim restore [SERIAL | --serial=SERIAL] [--adb-port=N]\n       emutrim off [SERIAL | --serial=SERIAL] [--adb-port=N]\n\nRestores saved original state. Without a serial, requires exactly one running emulator. off is an alias for restore.",
        "watch" => "Usage: emutrim watch [SERIAL | --serial=SERIAL] [--adb-port=N] [--dry-run] [--keep=PACKAGE] [--skip=GROUP]\n\n--skip groups: animations,bglimit,sync,location,setup,bluetooth. Watches ADB device events and handles eligible emulators.",
        "stats" => stats_help(),
        "tune-avd" => "Usage: emutrim tune-avd [AVD] [--managed] [--ram=N]\n\nWithout --ram, selects 4096 MB for API 37+ or detected 16 KB images and 1536 MB otherwise. Missing image.sysdir.1 is an error. Without AVD, exactly one AVD must be installed in the selected environment. Backs up config.ini before changing RAM and GPU settings.",
        "list-avds" => "Usage: emutrim list-avds [--managed] [--json]\n\nLists installed AVDs in the selected environment.",
        "managed" => managed_help(args),
        _ => return None,
    })
}

fn stats_help() -> &'static str {
    if cfg!(windows) {
        "Usage: emutrim stats <SERIAL> [--seconds=N]\n\nN must be 1..=300 (default 1). Reports Windows process metrics."
    } else if cfg!(target_os = "macos") {
        "Usage: emutrim stats <SERIAL> [--seconds=N]\n\nN must be 1..=300 (default 1). stats is not supported on macOS."
    } else {
        "Usage: emutrim stats <SERIAL> [--seconds=N]\n\nN must be 1..=300 (default 1). stats is not available on this platform."
    }
}

fn managed_help(args: &[String]) -> &'static str {
    match args.iter().find(|arg| arg.as_str() != "--help" && arg.as_str() != "-h").map(String::as_str) {
        Some("root") => "Usage: emutrim managed root\n\nPrints managed data paths. EMUTRIM_HOME overrides the default root.",
        Some("status") => "Usage: emutrim managed status\n\nReports managed SDK, AVD, manifest, and disk usage.",
        Some("setup") => "Usage: emutrim managed setup [AVD] [--image=PACKAGE]\n\nSets up managed Android assets on Windows x86_64 and Apple Silicon macOS arm64. Without AVD, prepares or repairs the managed AVDs. With AVD, adds a new managed AVD that shares the installed SDK; existing names are refused. --image=system-images;android-<API>;google_apis;<host ABI> selects its image; installed packages are reused.",
        Some("clean") => "Usage: emutrim managed clean [--yes]\n\nWithout --yes, previews managed payload cleanup. --yes removes managed payloads after safety checks.",
        _ => "Usage: emutrim managed root|status|setup [AVD] [--image=PACKAGE]|clean [--yes]\n\nUse 'emutrim managed <command> --help' for command details.",
    }
}
