use super::{is_link_or_reparse, read_dirs, validate_tree_no_links, Layout};
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

const BASE_PACKAGES: [&str; 3] = ["cmdline-tools;latest", "platform-tools", "emulator"];
const MAC_AVD: &str = "EmuTrim_Mac_Acceptance_20260927";
const WINDOWS_AVD: &str = "EmuTrim_Managed";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Host {
    WindowsX64,
    MacArm64,
}

impl Host {
    pub(super) fn current() -> io::Result<Self> {
        host_for(cfg!(windows), cfg!(target_os = "macos"), env::consts::ARCH).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "managed setup supports Windows x86_64 and Apple Silicon macOS only",
            )
        })
    }

    fn abi(self) -> &'static str {
        match self {
            Self::WindowsX64 => "x86_64",
            Self::MacArm64 => "arm64-v8a",
        }
    }

    fn manifest_name(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x86_64",
            Self::MacArm64 => "macos-aarch64",
        }
    }

    fn fresh_avd(self) -> &'static str {
        match self {
            Self::WindowsX64 => WINDOWS_AVD,
            Self::MacArm64 => MAC_AVD,
        }
    }
}

fn host_for(windows: bool, macos: bool, arch: &str) -> Option<Host> {
    match (windows, macos, arch) {
        (true, false, "x86_64") => Some(Host::WindowsX64),
        (false, true, "aarch64") => Some(Host::MacArm64),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SystemImage {
    platform: String,
    version: Vec<u32>,
    tag: String,
    abi: String,
}

impl SystemImage {
    pub(super) fn manifest_package(&self) -> String {
        format!("system-images;{};{};{}", self.platform, self.tag, self.abi)
    }

    fn cli_package(&self) -> String {
        format!("system-images/{}/{}/{}", self.platform, self.tag, self.abi)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum AndroidSdkTool {
    AndroidCli(PathBuf),
    SdkManager(PathBuf),
}

impl AndroidSdkTool {
    fn label(&self) -> &'static str {
        match self {
            Self::AndroidCli(_) => "Android CLI",
            Self::SdkManager(_) => "sdkmanager",
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::AndroidCli(path) | Self::SdkManager(path) => path,
        }
    }

    fn list(&self, layout: &Layout) -> io::Result<Output> {
        let mut command = match self {
            Self::AndroidCli(path) => {
                let mut command = Command::new(path);
                command
                    .arg(format!("--sdk={}", layout.sdk.display()))
                    .args(["sdk", "list", "--all"])
                    .env_remove("JAVA_HOME");
                command
            }
            Self::SdkManager(path) if cfg!(windows) => {
                let args = vec![
                    format!("--sdk_root={}", layout.sdk.display()),
                    "--channel=0".to_owned(),
                    "--list".to_owned(),
                ];
                return run_batch(path, &args, layout, false);
            }
            Self::SdkManager(path) => {
                let mut command = Command::new(path);
                command.args([
                    format!("--sdk_root={}", layout.sdk.display()),
                    "--channel=0".to_owned(),
                    "--list".to_owned(),
                ]);
                command
            }
        };
        with_managed_environment(&mut command, layout).output()
    }

    fn install(&self, layout: &Layout, packages: &[String]) -> io::Result<bool> {
        if packages.is_empty() {
            return Ok(true);
        }
        let status = match self {
            Self::AndroidCli(path) => {
                let mut command = Command::new(path);
                command
                    .arg(format!("--sdk={}", layout.sdk.display()))
                    .arg("sdk")
                    .arg("install")
                    .args(packages.iter().map(|package| package.replace(';', "/")))
                    .env_remove("JAVA_HOME");
                with_managed_environment(&mut command, layout).status()?
            }
            Self::SdkManager(path) if cfg!(windows) => {
                let mut args = vec![format!("--sdk_root={}", layout.sdk.display())];
                args.extend(packages.iter().cloned());
                return Ok(run_batch(path, &args, layout, true)?.status.success());
            }
            Self::SdkManager(path) => {
                let mut command = Command::new(path);
                command
                    .arg(format!("--sdk_root={}", layout.sdk.display()))
                    .args(packages);
                with_managed_environment(&mut command, layout).status()?
            }
        };
        Ok(status.success())
    }
}

fn with_managed_environment<'a>(command: &'a mut Command, layout: &Layout) -> &'a mut Command {
    command
        .env("ANDROID_HOME", &layout.sdk)
        .env("ANDROID_SDK_ROOT", &layout.sdk)
        .env("ANDROID_AVD_HOME", &layout.avd)
        .env("ANDROID_USER_HOME", layout.tmp.join("android-user"))
        .env("ANDROID_EMULATOR_HOME", layout.tmp.join("emulator-home"))
        .env("TMPDIR", &layout.tmp)
        .env("TEMP", &layout.tmp)
        .env("TMP", &layout.tmp)
}

fn run_batch(path: &Path, args: &[String], layout: &Layout, inherit: bool) -> io::Result<Output> {
    let mut command = batch_process(path, args)?;
    with_managed_environment(&mut command, layout);
    if inherit {
        let status = command.status()?;
        Ok(Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    } else {
        Ok(command.output()?)
    }
}

fn batch_process(path: &Path, args: &[String]) -> io::Result<Command> {
    let command_line = batch_command_line(path, args)?;
    let mut command = Command::new("cmd.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command
            .arg("/D")
            .arg("/S")
            .arg("/C")
            .raw_arg(format!(" \"{command_line}\""));
    }
    #[cfg(not(windows))]
    command.args(["/D", "/C", &command_line]);
    Ok(command)
}

fn batch_command_line(path: &Path, args: &[String]) -> io::Result<String> {
    let path = path.to_string_lossy();
    if path.chars().any(is_cmd_metachar)
        || args
            .iter()
            .any(|arg| arg.chars().any(is_cmd_metachar) || arg.contains('"'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsafe character in Windows batch-tool argument",
        ));
    }
    let mut line = format!("\"{path}\"");
    for arg in args {
        line.push(' ');
        if arg.chars().any(char::is_whitespace) {
            line.push('"');
            line.push_str(arg);
            line.push('"');
        } else {
            line.push_str(arg);
        }
    }
    Ok(line)
}

fn is_cmd_metachar(ch: char) -> bool {
    matches!(
        ch,
        '%' | '!' | '^' | '&' | '|' | '<' | '>' | '(' | ')' | '"'
    )
}

fn cli_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(profile) = env::var_os("USERPROFILE") {
        paths.push(PathBuf::from(profile).join("AppData/AndroidCLI/android.exe"));
    }
    if let Some(path) = env::var_os("PATH") {
        paths.extend(env::split_paths(&path).map(|dir| {
            dir.join(if cfg!(windows) {
                "android.exe"
            } else {
                "android"
            })
        }));
    }
    paths.extend(sdk_roots().into_iter().flat_map(|root| {
        read_dirs(&root.join("cmdline-tools"))
            .unwrap_or_default()
            .into_iter()
            .map(|version| {
                version.join("bin").join(if cfg!(windows) {
                    "android.exe"
                } else {
                    "android"
                })
            })
            .collect::<Vec<_>>()
    }));
    unique_files(paths)
}

fn sdkmanager_candidates() -> Vec<PathBuf> {
    unique_files(
        sdk_roots()
            .into_iter()
            .flat_map(|root| {
                read_dirs(&root.join("cmdline-tools"))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|version| {
                        version.join("bin").join(if cfg!(windows) {
                            "sdkmanager.bat"
                        } else {
                            "sdkmanager"
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect(),
    )
}

fn sdk_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(path) = env::var_os(key).filter(|path| !path.is_empty()) {
            roots.push(PathBuf::from(path));
        }
    }
    if cfg!(windows) {
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("Android/Sdk"));
        }
    } else if let Some(home) = env::var_os("HOME") {
        roots.push(PathBuf::from(home).join("Library/Android/sdk"));
    }
    roots
}

fn unique_files(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|path| path.is_file())
        .filter(|path| {
            let key = if cfg!(windows) {
                path.to_string_lossy().to_ascii_lowercase()
            } else {
                path.to_string_lossy().into_owned()
            };
            seen.insert(key)
        })
        .collect()
}

fn run_candidate(tool: &AndroidSdkTool, layout: &Layout) -> io::Result<Vec<SystemImage>> {
    let version = match tool {
        AndroidSdkTool::SdkManager(path) if cfg!(windows) => {
            run_batch(path, &["--version".to_owned()], layout, false)?
        }
        _ => {
            let mut command = Command::new(tool.path());
            command.arg("--version");
            if matches!(tool, AndroidSdkTool::AndroidCli(_)) {
                command.env_remove("JAVA_HOME");
            }
            command.output()?
        }
    };
    if !version.status.success() {
        return Err(io::Error::other(format!(
            "{} --version exited {}",
            tool.label(),
            version.status
        )));
    }
    let listing = tool.list(layout)?;
    if !listing.status.success() {
        return Err(io::Error::other(format!(
            "{} catalog listing exited {}; stderr: {}",
            tool.label(),
            listing.status,
            String::from_utf8_lossy(&listing.stderr).trim()
        )));
    }
    let host = Host::current()?;
    validate_catalog(true, &listing.stdout, host, tool.label())
}

fn validate_catalog(
    exit_success: bool,
    stdout: &[u8],
    host: Host,
    tool: &str,
) -> io::Result<Vec<SystemImage>> {
    if !exit_success {
        return Err(io::Error::other(format!(
            "{tool} catalog listing failed despite its output"
        )));
    }
    let images = parse_images(&String::from_utf8_lossy(stdout));
    if !images
        .iter()
        .any(|image| image.tag == "google_apis" && image.abi == host.abi())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{tool} catalog has no ordinary google_apis image for {}",
                host.abi()
            ),
        ));
    }
    Ok(images)
}

fn discover_tool(layout: &Layout) -> io::Result<(AndroidSdkTool, Vec<SystemImage>)> {
    let host = Host::current()?;
    let mut candidates = Vec::new();
    if host == Host::WindowsX64 {
        candidates.extend(cli_candidates().into_iter().map(AndroidSdkTool::AndroidCli));
    }
    candidates.extend(
        sdkmanager_candidates()
            .into_iter()
            .map(AndroidSdkTool::SdkManager),
    );
    let mut errors = Vec::new();
    for candidate in candidates {
        match run_candidate(&candidate, layout) {
            Ok(images) => return Ok((candidate, images)),
            Err(error) => errors.push(format!("{}: {error}", candidate.path().display())),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!(
            "no healthy Android SDK management tool found; {}",
            errors.join("; ")
        ),
    ))
}

fn parse_images(text: &str) -> Vec<SystemImage> {
    let mut images = Vec::new();
    for line in text.lines() {
        for token in line.split_whitespace() {
            let normalized = token.trim_matches(|ch: char| {
                !ch.is_ascii_alphanumeric() && ch != '/' && ch != ';' && ch != '.' && ch != '-'
            });
            let parts: Vec<_> = normalized.split(['/', ';']).collect();
            if parts.len() != 4 || parts[0] != "system-images" || parts[2] != "google_apis" {
                continue;
            }
            let Some(version) = parse_platform(parts[1]) else {
                continue;
            };
            if !matches!(parts[3], "x86_64" | "arm64-v8a") {
                continue;
            }
            let image = SystemImage {
                platform: parts[1].to_owned(),
                version,
                tag: parts[2].to_owned(),
                abi: parts[3].to_owned(),
            };
            if !images.contains(&image) {
                images.push(image);
            }
        }
    }
    images
}

fn parse_platform(platform: &str) -> Option<Vec<u32>> {
    crate::avd::parse_numeric_version(platform.strip_prefix("android-")?)
}

fn select_image(images: &[SystemImage], host: Host) -> io::Result<SystemImage> {
    images
        .iter()
        .filter(|image| image.tag == "google_apis" && image.abi == host.abi())
        .max_by(|left, right| compare_versions(&left.version, &right.version))
        .cloned()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no stable ordinary google_apis {} system image listed",
                    host.abi()
                ),
            )
        })
}

fn compare_versions(left: &[u32], right: &[u32]) -> Ordering {
    left.iter().cmp(right.iter())
}

#[derive(Debug, Default)]
pub(super) struct Request {
    pub(super) name: Option<String>,
    pub(super) image: Option<String>,
}

pub(super) fn run(layout: &Layout, request: &Request, allow_install: bool) -> io::Result<()> {
    let host = Host::current()?;
    // Only the root may exist before locking; clean holds the lock while it deletes the tree.
    reject_reparse_ancestors(&layout.root)?;
    fs::create_dir_all(&layout.root)?;
    let _lock = super::lock_manifest(layout)?;
    prepare_managed_dirs(layout)?;
    let plan = load_or_plan(layout, host, request)?;
    let mut manifest = plan.manifest;
    let mut required: Vec<String> = BASE_PACKAGES.iter().map(|p| (*p).to_owned()).collect();
    for image in std::iter::once(&plan.default_image).chain(plan.targets.iter().map(|t| &t.1)) {
        let package = image.manifest_package();
        if !required.contains(&package) {
            required.push(package);
        }
    }
    let original_manifest = manifest.clone();
    let manifest_exists = path_present(&layout.manifest)?;
    let mut packages = string_array(&manifest["sdk_packages"]).unwrap_or_default();
    for package in &required {
        if !packages.contains(package) {
            packages.push(package.clone());
        }
    }
    if !allow_install {
        let mut missing = Vec::new();
        for package in &required {
            if !package_installed(layout, package)? {
                missing.push(package.clone());
            }
        }
        if !missing.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "dashboard add requires installed managed SDK packages: {}; run `emutrim managed setup` explicitly first",
                    missing.join(", ")
                ),
            ));
        }
    }
    manifest["system_image"] = plan.default_image.manifest_package().into();
    manifest["sdk_packages"] = serde_json::json!(packages);
    manifest["arch"] = host.abi().into();
    manifest["host"] = host.manifest_name().into();
    if manifest_needs_write(manifest_exists, &original_manifest, &manifest) {
        write_manifest(layout, &manifest)?;
    }

    let mut selected_tool = plan.tool;
    let mut missing = Vec::new();
    for package in &required {
        if !package_installed(layout, package)? {
            missing.push(package.clone());
        }
    }
    if !missing.is_empty() {
        let tool = match selected_tool.take() {
            Some(tool) => tool,
            None => discover_tool(layout)?.0,
        };
        println!(
            "{}",
            install_notice(&missing, &install_hint(&tool, layout, &missing))
        );
        if !tool.install(layout, &missing)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} failed installing {}; if prompted, accept required licenses interactively and rerun: {}",
                    tool.label(),
                    missing.join(", "),
                    install_hint(&tool, layout, &missing)
                ),
            ));
        }
        for package in &missing {
            if !package_installed(layout, package)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    // sdkmanager exits 0 when it skips packages whose licenses were declined.
                    format!(
                        "SDK package {package} remains absent after installation; if licenses were not accepted, accept them interactively and rerun: {}",
                        install_hint(&tool, layout, &missing)
                    ),
                ));
            }
        }
    }

    for (name, image) in &plan.targets {
        let avd_path = layout.avd.join(format!("{name}.avd"));
        if plan.new_name.as_deref() == Some(name.as_str()) {
            // The new AVD's paths were absent under the manifest lock, so a failure removes only them.
            let created = create_avd(layout, name, image).and_then(|()| {
                register_avd(layout, &mut manifest, name, image, &plan.default_image)
            });
            if let Err(error) = created {
                // A manifest that already lists the AVD owns it, so its files must stay.
                if super::read_manifest(layout).is_ok_and(|current| {
                    current["avds"]
                        .as_array()
                        .is_some_and(|avds| avds.iter().any(|avd| avd == name.as_str()))
                }) {
                    return Err(error);
                }
                let ini = layout.avd.join(format!("{name}.ini"));
                return Err(match clear_partial_avd(layout, &avd_path, &ini) {
                    Ok(()) => error,
                    Err(cleanup) => io::Error::new(
                        error.kind(),
                        format!("{error}; removing the partial AVD also failed: {cleanup}"),
                    ),
                });
            }
            println!("managed system image: {}", image.manifest_package());
        } else if validate_avd(layout, name, image)?.is_none() {
            create_avd(layout, name, image)?;
        }
        if repair_managed_avd_ram(layout, name, image)? {
            println!("managed AVD RAM compatibility setting repaired");
        }
        println!("managed AVD ready: {}", avd_path.display());
        println!("{}", ready_message(name));
    }
    Ok(())
}

fn register_avd(
    layout: &Layout,
    manifest: &mut serde_json::Value,
    name: &str,
    image: &SystemImage,
    default_image: &SystemImage,
) -> io::Result<()> {
    manifest["avds"]
        .as_array_mut()
        .ok_or_else(|| super::invalid_manifest("manifest avds must be an array"))?
        .push(name.into());
    if image != default_image {
        if !manifest["avd_images"].is_object() {
            manifest["avd_images"] = serde_json::json!({});
        }
        manifest["avd_images"][name] = image.manifest_package().into();
    }
    write_manifest(layout, manifest)
}

fn create_avd(layout: &Layout, name: &str, image: &SystemImage) -> io::Result<()> {
    let avd_path = layout.avd.join(format!("{name}.avd"));
    let avd_ini = layout.avd.join(format!("{name}.ini"));
    let manager = avdmanager_path(&layout.sdk);
    if !manager.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("avdmanager missing: {}", manager.display()),
        ));
    }
    clear_partial_avd(layout, &avd_path, &avd_ini)?;
    let args = vec![
        "create".to_owned(),
        "avd".to_owned(),
        "--name".to_owned(),
        name.to_owned(),
        "--package".to_owned(),
        image.manifest_package(),
        "--path".to_owned(),
        avd_path.to_string_lossy().into_owned(),
        "--device".to_owned(),
        "pixel_2".to_owned(),
    ];
    let output = if cfg!(windows) {
        run_batch(&manager, &args, layout, false)?
    } else {
        let mut command = Command::new(manager);
        command.args(&args);
        with_managed_environment(&mut command, layout).output()?
    };
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "avdmanager failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    validate_avd(layout, name, image)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "AVD creation did not produce a valid managed config.ini and .ini",
        )
    })
}

fn install_notice(missing: &[String], license_hint: &str) -> String {
    format!(
        "installing SDK packages: {}\n\
         estimate for a full first-time setup: about 7 GB disk for SDK packages plus up to 6 GB for the AVD once used \
         (measured on Apple Silicon with API 37; download size is smaller and varies)\n\
         licenses are never accepted automatically; to review and accept them first, run: {license_hint}",
        missing.join(", ")
    )
}

fn ready_message(name: &str) -> String {
    format!("managed AVD name: {name}\nstart it with: emutrim start {name} --managed --headless")
}

fn repair_managed_avd_ram(layout: &Layout, name: &str, image: &SystemImage) -> io::Result<bool> {
    if validate_avd(layout, name, image)?.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "managed AVD ownership validation failed before RAM repair",
        ));
    }
    let root = layout.root.canonicalize()?;
    let avd = layout.avd.join(format!("{name}.avd")).canonicalize()?;
    if !avd.starts_with(&root) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "managed AVD path escapes configured root",
        ));
    }
    crate::avd::repair_managed_ram_config(&avd.join("config.ini"))
}

#[derive(Debug)]
struct Plan {
    manifest: serde_json::Value,
    default_image: SystemImage,
    targets: Vec<(String, SystemImage)>,
    new_name: Option<String>,
    tool: Option<AndroidSdkTool>,
}

fn host_image(package: &str, host: Host) -> Option<SystemImage> {
    parse_images(package)
        .into_iter()
        .find(|image| image.manifest_package() == package || image.cli_package() == package)
        .filter(|image| image.abi == host.abi())
}

pub(super) fn valid_host_image(package: &str) -> io::Result<bool> {
    let host = Host::current()?;
    Ok(host_image(package, host).is_some_and(|image| image.manifest_package() == package))
}

fn string_array(value: &serde_json::Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn same_avd_name(left: &str, right: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

fn refuse_unowned_paths(layout: &Layout, name: &str) -> io::Result<()> {
    for path in [
        layout.avd.join(format!("{name}.avd")),
        layout.avd.join(format!("{name}.ini")),
    ] {
        if path_present(&path)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("managed AVD {name} exists without ownership metadata; refusing overwrite"),
            ));
        }
    }
    Ok(())
}

fn load_or_plan(layout: &Layout, host: Host, request: &Request) -> io::Result<Plan> {
    if let Some(name) = &request.name {
        if !super::safe_avd_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid AVD name {name:?}; use letters, digits, '.', '_' or '-'"),
            ));
        }
    }
    let requested_image = match &request.image {
        Some(package) => Some(host_image(package, host).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "unsupported system image {package:?}; expected system-images;android-<API>;google_apis;{}",
                    host.abi()
                ),
            )
        })?),
        None => None,
    };
    if !path_present(&layout.manifest)? {
        let (tool, image) = match requested_image {
            Some(image) => (None, image),
            None => {
                let (tool, listing) = discover_tool(layout)?;
                (Some(tool), select_image(&listing, host)?)
            }
        };
        let name = request
            .name
            .clone()
            .unwrap_or_else(|| host.fresh_avd().to_owned());
        refuse_unowned_paths(layout, &name)?;
        let manifest = serde_json::json!({
            "schema": 1,
            "sdk_packages": [],
            "system_image": image.manifest_package(),
            "arch": host.abi(),
            "host": host.manifest_name(),
            "avds": [],
        });
        return Ok(Plan {
            manifest,
            default_image: image.clone(),
            targets: vec![(name.clone(), image)],
            new_name: Some(name),
            tool,
        });
    }
    let manifest = super::read_manifest(layout)?;
    if manifest["host"].as_str() != Some(host.manifest_name())
        || manifest["arch"].as_str() != Some(host.abi())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "managed manifest belongs to a different host or architecture",
        ));
    }
    let default_image = manifest["system_image"]
        .as_str()
        .ok_or_else(|| super::invalid_manifest("managed system_image is missing"))?;
    let default_image = host_image(default_image, host)
        .filter(|image| image.manifest_package() == default_image)
        .ok_or_else(|| {
            super::invalid_manifest("managed system_image is not an eligible host image")
        })?;
    let names = string_array(&manifest["avds"])
        .filter(|names| names.iter().all(|name| super::safe_avd_name(name)))
        .ok_or_else(|| super::invalid_manifest("managed AVD identity is invalid"))?;
    let mut targets = Vec::with_capacity(names.len() + 1);
    for name in &names {
        let image = match manifest.get("avd_images") {
            None => None,
            Some(images) => {
                let images = images
                    .as_object()
                    .ok_or_else(|| super::invalid_manifest("managed avd_images is malformed"))?;
                if images.keys().any(|key| !names.contains(key)) {
                    return Err(super::invalid_manifest(
                        "managed avd_images names an unknown AVD",
                    ));
                }
                match images.get(name) {
                    None => None,
                    Some(package) => Some(
                        package
                            .as_str()
                            .and_then(|package| {
                                host_image(package, host)
                                    .filter(|image| image.manifest_package() == package)
                            })
                            .ok_or_else(|| {
                                super::invalid_manifest(
                                    "managed AVD image is not an eligible host image",
                                )
                            })?,
                    ),
                }
            }
        };
        targets.push((name.clone(), image.unwrap_or_else(|| default_image.clone())));
    }
    let packages = string_array(&manifest["sdk_packages"])
        .ok_or_else(|| super::invalid_manifest("managed sdk_packages is malformed"))?;
    let known = |package: &String| {
        BASE_PACKAGES.contains(&package.as_str())
            || host_image(package, host).is_some_and(|image| &image.manifest_package() == package)
    };
    let unique: std::collections::HashSet<_> = packages.iter().collect();
    let used = BASE_PACKAGES
        .iter()
        .map(|package| (*package).to_owned())
        .chain(std::iter::once(default_image.manifest_package()))
        .chain(targets.iter().map(|target| target.1.manifest_package()));
    if unique.len() != packages.len()
        || !packages.iter().all(known)
        || used.into_iter().any(|package| !packages.contains(&package))
    {
        return Err(super::invalid_manifest(
            "managed sdk_packages are unknown or incomplete",
        ));
    }
    let mut new_name = None;
    if request.name.is_some() || names.is_empty() {
        let name = request
            .name
            .clone()
            .unwrap_or_else(|| host.fresh_avd().to_owned());
        if names.iter().any(|existing| same_avd_name(existing, &name)) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("managed AVD {name} already exists; choose another name"),
            ));
        }
        refuse_unowned_paths(layout, &name)?;
        targets = vec![(
            name.clone(),
            requested_image.unwrap_or_else(|| default_image.clone()),
        )];
        new_name = Some(name);
    } else if requested_image.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--image requires a new AVD name",
        ));
    }
    Ok(Plan {
        manifest,
        default_image,
        targets,
        new_name,
        tool: None,
    })
}

fn prepare_managed_dirs(layout: &Layout) -> io::Result<()> {
    for path in [
        &layout.root,
        &layout.managed,
        &layout.sdk,
        &layout.avd,
        &layout.tmp,
    ] {
        reject_reparse_ancestors(path)?;
        fs::create_dir_all(path)?;
        reject_reparse_ancestors(path)?;
    }
    let root = layout.root.canonicalize()?;
    for path in [&layout.managed, &layout.sdk, &layout.avd, &layout.tmp] {
        let canonical = path.canonicalize()?;
        if canonical == root || !canonical.starts_with(&root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "managed path escapes configured root",
            ));
        }
    }
    ensure_emulator_home(layout)?;
    Ok(())
}

pub(super) fn ensure_emulator_home(layout: &Layout) -> io::Result<()> {
    let home = layout.tmp.join("emulator-home");
    reject_reparse_ancestors(&home)?;
    fs::create_dir_all(&home)?;
    reject_reparse_ancestors(&home)?;
    let root = layout.root.canonicalize()?;
    let managed = layout.managed.canonicalize()?;
    let tmp = layout.tmp.canonicalize()?;
    let canonical_home = home.canonicalize()?;
    if managed.parent() != Some(root.as_path())
        || tmp.parent() != Some(managed.as_path())
        || canonical_home.parent() != Some(tmp.as_path())
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "managed Emulator home escapes managed root",
        ));
    }
    Ok(())
}

fn reject_reparse_ancestors(path: &Path) -> io::Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component.as_os_str()),
            _ => current.push(component.as_os_str()),
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if is_link_or_reparse(&metadata) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "managed path contains symlink or reparse point: {}",
                        current.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn package_installed(layout: &Layout, package: &str) -> io::Result<bool> {
    let path = match package {
        "cmdline-tools;latest" => avdmanager_path(&layout.sdk),
        "platform-tools" => {
            layout
                .sdk
                .join("platform-tools")
                .join(if cfg!(windows) { "adb.exe" } else { "adb" })
        }
        "emulator" => crate::avd::emulator_path(&layout.sdk),
        _ => layout
            .sdk
            .join(package.replace(';', "/"))
            .join("package.xml"),
    };
    reject_reparse_ancestors(&path)?;
    Ok(path.is_file())
}

fn avdmanager_path(sdk: &Path) -> PathBuf {
    sdk.join("cmdline-tools/latest/bin")
        .join(tool_filename("avdmanager", cfg!(windows)))
}

fn tool_filename(stem: &str, windows: bool) -> String {
    if windows {
        format!("{stem}.bat")
    } else {
        stem.to_owned()
    }
}

fn validate_avd(layout: &Layout, name: &str, image: &SystemImage) -> io::Result<Option<()>> {
    let avd = layout.avd.join(format!("{name}.avd"));
    let ini = layout.avd.join(format!("{name}.ini"));
    let avd_exists = path_present(&avd)?;
    let ini_exists = path_present(&ini)?;
    if !avd_exists && !ini_exists {
        return Ok(None);
    }
    for (path, is_dir) in [(&avd, true), (&ini, false)] {
        match fs::symlink_metadata(path) {
            Ok(meta) if is_link_or_reparse(&meta) => {
                return Err(super::invalid_manifest(
                    "managed AVD path is a reparse point",
                ))
            }
            Ok(meta) if is_dir && !meta.is_dir() => {
                return Err(super::invalid_manifest(
                    "managed AVD payload is not a directory",
                ))
            }
            Ok(meta) if !is_dir && !meta.is_file() => {
                return Err(super::invalid_manifest("managed AVD ini is not a file"))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            _ => {}
        }
    }
    if avd_exists {
        validate_tree_no_links(&avd)?;
    }
    if ini_exists {
        let text = fs::read_to_string(&ini)?;
        let recorded = text
            .lines()
            .find_map(|line| line.strip_prefix("path="))
            .ok_or_else(|| super::invalid_manifest("managed AVD .ini has no path"))?;
        if !path_identity_eq(Path::new(recorded), &avd) {
            return Err(super::invalid_manifest(
                "managed AVD .ini points outside its owned directory",
            ));
        }
    }
    if avd_exists && ini_exists {
        let avd_base = layout.avd.canonicalize()?;
        if !avd.canonicalize()?.starts_with(&avd_base) {
            return Err(super::invalid_manifest(
                "managed AVD path escapes managed AVD home",
            ));
        }
        let config = avd.join("config.ini");
        if !config.is_file()
            || !fs::read_to_string(config)?.lines().any(|line| {
                line.strip_prefix("image.sysdir.1=").is_some_and(|value| {
                    let value = value.replace('\\', "/");
                    let value = value.trim_end_matches('/');
                    value == image.cli_package() || value == image.manifest_package()
                })
            })
        {
            return Err(super::invalid_manifest(
                "managed AVD config does not match manifest image",
            ));
        }
        return Ok(Some(()));
    }
    Ok(None)
}

fn path_identity_eq(left: &Path, right: &Path) -> bool {
    if !left.is_absolute() || left.components().any(|part| part == Component::ParentDir) {
        return false;
    }
    let left = left.canonicalize().unwrap_or_else(|_| left.to_owned());
    let right = right.canonicalize().unwrap_or_else(|_| right.to_owned());
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

fn path_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn clear_partial_avd(layout: &Layout, avd: &Path, ini: &Path) -> io::Result<()> {
    if path_present(avd)? {
        reject_reparse_ancestors(avd)?;
        validate_tree_no_links(avd)?;
        fs::remove_dir_all(avd)?;
    }
    if path_present(ini)? {
        reject_reparse_ancestors(ini)?;
        let metadata = fs::symlink_metadata(ini)?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(super::invalid_manifest("partial managed AVD ini is unsafe"));
        }
        let text = fs::read_to_string(ini)?;
        let recorded = text.lines().find_map(|line| line.strip_prefix("path="));
        if recorded.is_none_or(|recorded| !path_identity_eq(Path::new(recorded), avd)) {
            return Err(super::invalid_manifest(
                "partial managed AVD ini identity is unsafe",
            ));
        }
        fs::remove_file(ini)?;
    }
    let _ = layout;
    Ok(())
}

fn write_manifest(layout: &Layout, manifest: &serde_json::Value) -> io::Result<()> {
    let temp = super::prepare_manifest(&layout.manifest, manifest)?;
    super::replace_file(&temp, &layout.manifest)
}

fn manifest_needs_write(
    exists: bool,
    original: &serde_json::Value,
    updated: &serde_json::Value,
) -> bool {
    !exists || original != updated
}

fn install_hint(tool: &AndroidSdkTool, layout: &Layout, packages: &[String]) -> String {
    match tool {
        AndroidSdkTool::AndroidCli(path) => format!(
            "\"{}\" --sdk=\"{}\" sdk install {}",
            path.display(),
            layout.sdk.display(),
            packages
                .iter()
                .map(|p| p.replace(';', "/"))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        AndroidSdkTool::SdkManager(path) => format!(
            "\"{}\" --sdk_root=\"{}\" --licenses",
            path.display(),
            layout.sdk.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_messages_label_estimates_and_name_the_real_avd() {
        let notice = install_notice(&["emulator".into()], "sdkmanager --licenses");
        assert!(notice.contains("installing SDK packages: emulator"));
        assert!(notice.contains("estimate for a full first-time setup:"));
        assert!(notice.contains("never accepted automatically"));
        assert!(notice.ends_with("sdkmanager --licenses"));
        assert_eq!(
            ready_message("EmuTrim_X"),
            "managed AVD name: EmuTrim_X\nstart it with: emutrim start EmuTrim_X --managed --headless"
        );
    }
    use crate::test_support::temp_root;

    const CATALOG: &str = "\
system-images/android-36/google_apis/x86_64 5.0.0 description\n\
system-images;android-36.1;google_apis;x86_64 5.0.0 description\n\
system-images/android-37.0/google_apis/x86_64 6.0.0 description\n\
system-images/android-37.1/google_apis_ps16k/x86_64 1.0.0 description\n\
system-images/android-37.2/google_apis_ps16k/x86_64 1.0.0 description\n\
system-images/android-37.2-beta3/google_apis_ps16k/x86_64 1.0.0 description\n\
system-images/android-35-ext15/google_apis/x86_64 1.0.0 description\n\
system-images/android-36/google_apis_playstore/x86_64 1.0.0 description\n\
system-images/android-37.0/google_apis/arm64-v8a 6.0.0 description\n\
system-images/android-37.1/google_apis_ps16k/arm64-v8a 1.0.0 description\n";

    #[test]
    fn prepare_managed_dirs_creates_emulator_home() {
        let root = temp_root("emulator home");
        let layout = fixture_layout(root.to_path_buf());
        prepare_managed_dirs(&layout).unwrap();
        assert!(layout.tmp.join("emulator-home").is_dir());
    }

    #[test]
    fn parses_slash_and_semicolon_catalog_forms_and_selects_numeric_latest() {
        let images = parse_images(CATALOG);
        let win = select_image(&images, Host::WindowsX64).unwrap();
        let mac = select_image(&images, Host::MacArm64).unwrap();
        assert_eq!(
            win.manifest_package(),
            "system-images;android-37.0;google_apis;x86_64"
        );
        assert_eq!(
            mac.manifest_package(),
            "system-images;android-37.0;google_apis;arm64-v8a"
        );
        assert_eq!(
            parse_images("system-images;android-36.1;google_apis;x86_64")[0].version,
            [36, 1]
        );
    }

    #[test]
    fn rejects_specialized_preview_extension_and_wrong_abi_images() {
        let images = parse_images(CATALOG);
        assert_eq!(images.len(), 4);
        assert!(select_image(&[], Host::WindowsX64).is_err());
        assert!(parse_platform("android-37.2-beta3").is_none());
        assert!(parse_platform("android-35-ext15").is_none());
        assert!(parse_platform("android-CANARY").is_none());
        assert_eq!(compare_versions(&[37, 1], &[37, 0]), Ordering::Greater);
        assert_eq!(compare_versions(&[37, 0], &[36, 1]), Ordering::Greater);
    }

    #[test]
    fn host_policy_rejects_unsupported_architectures() {
        assert_eq!(host_for(true, false, "x86_64"), Some(Host::WindowsX64));
        assert_eq!(host_for(false, true, "aarch64"), Some(Host::MacArm64));
        assert_eq!(host_for(true, false, "aarch64"), None);
        assert_eq!(host_for(false, true, "x86_64"), None);
        assert_eq!(host_for(false, false, "x86_64"), None);
    }

    #[test]
    fn windows_batch_tool_names_are_centralized() {
        assert_eq!(tool_filename("sdkmanager", true), "sdkmanager.bat");
        assert_eq!(tool_filename("avdmanager", true), "avdmanager.bat");
        assert_eq!(tool_filename("sdkmanager", false), "sdkmanager");
        assert_eq!(tool_filename("avdmanager", false), "avdmanager");
    }

    #[test]
    fn nonzero_listing_is_unhealthy_even_when_stdout_has_valid_catalog() {
        assert!(
            validate_catalog(false, CATALOG.as_bytes(), Host::WindowsX64, "Android CLI").is_err()
        );
        assert!(
            validate_catalog(true, b"no package rows", Host::WindowsX64, "Android CLI").is_err()
        );
    }

    #[test]
    fn fresh_manifest_is_written_even_when_plan_already_matches() {
        let manifest = serde_json::json!({"schema": 1});
        assert!(manifest_needs_write(false, &manifest, &manifest));
        assert!(!manifest_needs_write(true, &manifest, &manifest));
        assert!(manifest_needs_write(
            true,
            &manifest,
            &serde_json::json!({"schema": 1, "avds": []})
        ));
    }

    #[test]
    fn existing_manifest_keeps_its_image_and_avd_name() {
        let root = temp_root("existing managed");
        let layout = fixture_layout(root.to_path_buf());
        fs::create_dir_all(&layout.managed).unwrap();
        let manifest = serde_json::json!({
            "schema": 1,
            "sdk_packages": ["cmdline-tools;latest", "platform-tools", "emulator", "system-images;android-36.1;google_apis;x86_64"],
            "system_image": "system-images;android-36.1;google_apis;x86_64",
            "arch": "x86_64",
            "host": "windows-x86_64",
            "avds": ["ExistingManaged"],
        });
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let plan = load_or_plan(&layout, Host::WindowsX64, &Request::default()).unwrap();
        assert_eq!(
            plan.manifest["avds"],
            serde_json::json!(["ExistingManaged"])
        );
        assert_eq!(
            plan.default_image.manifest_package(),
            "system-images;android-36.1;google_apis;x86_64"
        );
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(plan.targets[0].0, "ExistingManaged");
        assert_eq!(plan.targets[0].1, plan.default_image);
        assert!(plan.new_name.is_none());
        assert!(plan.tool.is_none());
    }

    const X86_DEFAULT: &str = "system-images;android-36.1;google_apis;x86_64";
    const X86_OTHER: &str = "system-images;android-37.0;google_apis;x86_64";

    fn multi_fixture(
        label: &str,
        extra: serde_json::Value,
    ) -> (crate::test_support::TempRoot, Layout) {
        let root = temp_root(label);
        let layout = fixture_layout(root.to_path_buf());
        fs::create_dir_all(&layout.avd).unwrap();
        let mut manifest = serde_json::json!({
            "schema": 1,
            "sdk_packages": ["cmdline-tools;latest", "platform-tools", "emulator", X86_DEFAULT],
            "system_image": X86_DEFAULT,
            "arch": "x86_64",
            "host": "windows-x86_64",
            "avds": ["ExistingManaged"],
        });
        for (key, value) in extra.as_object().unwrap() {
            manifest[key] = value.clone();
        }
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        (root, layout)
    }

    fn named(name: &str, image: Option<&str>) -> Request {
        Request {
            name: Some(name.into()),
            image: image.map(Into::into),
        }
    }

    #[test]
    fn second_avd_reuses_shared_sdk_and_default_image_without_catalog() {
        let (_root, layout) = multi_fixture("second avd", serde_json::json!({}));
        let plan = load_or_plan(&layout, Host::WindowsX64, &named("Second", None)).unwrap();
        assert_eq!(plan.new_name.as_deref(), Some("Second"));
        assert_eq!(
            plan.targets,
            vec![("Second".to_owned(), plan.default_image.clone())]
        );
        assert!(
            plan.tool.is_none(),
            "an existing environment needs no SDK catalog"
        );

        let plan =
            load_or_plan(&layout, Host::WindowsX64, &named("Third", Some(X86_OTHER))).unwrap();
        assert_eq!(plan.targets[0].1.manifest_package(), X86_OTHER);
        let cli_form = "system-images/android-37.0/google_apis/x86_64";
        let plan =
            load_or_plan(&layout, Host::WindowsX64, &named("Fourth", Some(cli_form))).unwrap();
        assert_eq!(plan.targets[0].1.manifest_package(), X86_OTHER);
    }

    #[test]
    fn duplicate_unowned_and_invalid_requests_are_refused() {
        let (_root, layout) = multi_fixture("duplicate avd", serde_json::json!({}));
        let kind = |request: Request| {
            load_or_plan(&layout, Host::WindowsX64, &request)
                .err()
                .map(|error| error.kind())
        };
        assert_eq!(
            kind(named("ExistingManaged", None)),
            Some(io::ErrorKind::AlreadyExists)
        );
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(
                kind(named("existingmanaged", None)),
                Some(io::ErrorKind::AlreadyExists)
            );
        }
        fs::create_dir(layout.avd.join("Stray.avd")).unwrap();
        assert_eq!(
            kind(named("Stray", None)),
            Some(io::ErrorKind::AlreadyExists)
        );
        assert_eq!(
            kind(named("../Escape", None)),
            Some(io::ErrorKind::InvalidInput)
        );
        let arm = "system-images;android-37.0;google_apis;arm64-v8a";
        assert_eq!(
            kind(named("Second", Some(arm))),
            Some(io::ErrorKind::InvalidInput)
        );
        let playstore = "system-images;android-37.0;google_apis_playstore;x86_64";
        assert_eq!(
            kind(named("Second", Some(playstore))),
            Some(io::ErrorKind::InvalidInput)
        );
        let image_only = Request {
            name: None,
            image: Some(X86_OTHER.into()),
        };
        assert_eq!(kind(image_only), Some(io::ErrorKind::InvalidInput));
        assert!(layout.avd.join("Stray.avd").is_dir());
    }

    #[test]
    fn per_avd_images_load_and_must_be_owned_and_installed() {
        let packages = serde_json::json!([
            "cmdline-tools;latest",
            "platform-tools",
            "emulator",
            X86_DEFAULT,
            X86_OTHER
        ]);
        let (_root, layout) = multi_fixture(
            "per avd images",
            serde_json::json!({"avds": ["ExistingManaged", "Second"], "avd_images": {"Second": X86_OTHER}, "sdk_packages": packages}),
        );
        let plan = load_or_plan(&layout, Host::WindowsX64, &Request::default()).unwrap();
        let images: Vec<_> = plan
            .targets
            .iter()
            .map(|(name, image)| (name.as_str(), image.manifest_package()))
            .collect();
        assert_eq!(
            images,
            vec![
                ("ExistingManaged", X86_DEFAULT.to_owned()),
                ("Second", X86_OTHER.to_owned())
            ]
        );

        for extra in [
            serde_json::json!({"avds": ["ExistingManaged", "Second"], "avd_images": {"Second": X86_OTHER}}),
            serde_json::json!({"avd_images": {"Ghost": X86_OTHER}, "sdk_packages": packages}),
            serde_json::json!({"avd_images": {"ExistingManaged": "system-images;android-37.0;google_apis;arm64-v8a"}}),
            serde_json::json!({"avd_images": ["Second"]}),
            serde_json::json!({"sdk_packages": ["cmdline-tools;latest", "platform-tools", "emulator", X86_DEFAULT, X86_DEFAULT]}),
            serde_json::json!({"sdk_packages": ["cmdline-tools;latest", "platform-tools", "emulator", X86_DEFAULT, "unknown"]}),
        ] {
            let (_root, layout) = multi_fixture("bad per avd images", extra.clone());
            let error = load_or_plan(&layout, Host::WindowsX64, &Request::default()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{extra}");
        }
    }

    #[test]
    fn registering_a_new_avd_keeps_existing_entries_and_records_only_differing_images() {
        let (_root, layout) = multi_fixture("register avd", serde_json::json!({}));
        let default = host_image(X86_DEFAULT, Host::WindowsX64).unwrap();
        let other = host_image(X86_OTHER, Host::WindowsX64).unwrap();
        let mut manifest = crate::managed::read_manifest(&layout).unwrap();
        register_avd(&layout, &mut manifest, "Second", &default, &default).unwrap();
        register_avd(&layout, &mut manifest, "Third", &other, &default).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(
            written["avds"],
            serde_json::json!(["ExistingManaged", "Second", "Third"])
        );
        assert_eq!(
            written["avd_images"],
            serde_json::json!({"Third": X86_OTHER})
        );
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn fake_sdk(label: &str, avdmanager: &str) -> (crate::test_support::TempRoot, Layout) {
        use std::os::unix::fs::PermissionsExt;
        let image = "system-images;android-36;google_apis;arm64-v8a";
        let root = temp_root(label);
        let layout = fixture_layout(root.to_path_buf());
        prepare_managed_dirs(&layout).unwrap();
        for (path, body) in [
            (avdmanager_path(&layout.sdk), avdmanager),
            (layout.sdk.join("platform-tools/adb"), ""),
            (crate::avd::emulator_path(&layout.sdk), ""),
            (
                layout
                    .sdk
                    .join("system-images/android-36/google_apis/arm64-v8a/package.xml"),
                "",
            ),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let existing = layout.avd.join("Existing.avd");
        fs::create_dir_all(&existing).unwrap();
        fs::write(
            existing.join("config.ini"),
            "image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\ntarget=android-36\nhw.ramSize=4096\n",
        )
        .unwrap();
        fs::write(existing.join("userdata.img"), b"keep").unwrap();
        fs::write(
            layout.avd.join("Existing.ini"),
            format!("path={}\n", existing.display()),
        )
        .unwrap();
        let manifest = serde_json::json!({
            "schema": 1,
            "sdk_packages": ["cmdline-tools;latest", "platform-tools", "emulator", image],
            "system_image": image,
            "arch": "arm64-v8a",
            "host": "macos-aarch64",
            "avds": ["Existing"],
        });
        fs::write(&layout.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
        (root, layout)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    const FAKE_AVDMANAGER: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do case "$1" in --name) name=$2;; --path) path=$2;; esac; shift; done
mkdir -p "$path"
printf 'partial\n' > "$path/userdata.img"
[ -n "$FAIL" ] && { echo "creation failed" >&2; exit 1; }
printf 'image.sysdir.1=system-images/android-36/google_apis/arm64-v8a/\ntarget=android-36\nhw.ramSize=4096\n' > "$path/config.ini"
printf 'path=%s\n' "$path" > "$(dirname "$path")/$name.ini"
"#;

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn failed_creation_leaves_manifest_and_other_avd_untouched() {
        let script = FAKE_AVDMANAGER.replace("[ -n \"$FAIL\" ]", "true");
        let (_root, layout) = fake_sdk("failed creation", &script);
        let before = fs::read(&layout.manifest).unwrap();
        let error = run(&layout, &named("Second", None), true).unwrap_err();
        assert!(error.to_string().contains("avdmanager failed"), "{error}");
        assert_eq!(fs::read(&layout.manifest).unwrap(), before);
        assert!(!layout.avd.join("Second.avd").exists());
        assert!(!layout.avd.join("Second.ini").exists());
        assert_eq!(
            fs::read(layout.avd.join("Existing.avd/userdata.img")).unwrap(),
            b"keep"
        );
        // The failed name stays free for a retry.
        let (_retry_root, retry) = fake_sdk("retry creation", FAKE_AVDMANAGER);
        run(&retry, &named("Second", None), true).unwrap();
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn added_avd_shares_installed_sdk_and_is_registered_after_creation() {
        let (_root, layout) = fake_sdk("added avd", FAKE_AVDMANAGER);
        let sdk_before = crate::managed::disk_usage(&layout.sdk).unwrap();
        run(&layout, &named("Second", None), true).unwrap();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&layout.manifest).unwrap()).unwrap();
        assert_eq!(manifest["avds"], serde_json::json!(["Existing", "Second"]));
        assert!(manifest.get("avd_images").is_none());
        assert_eq!(crate::managed::disk_usage(&layout.sdk).unwrap(), sdk_before);
        assert!(layout.avd.join("Second.avd/config.ini").is_file());
        assert_eq!(
            fs::read(layout.avd.join("Existing.avd/userdata.img")).unwrap(),
            b"keep"
        );
        let error = run(&layout, &named("Second", None), true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(crate::managed::resolve_managed_avd(&layout, "Second").is_ok());
        assert!(crate::managed::resolve_managed_avd(&layout, "Existing").is_ok());
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn locked_setup_creates_nothing_beyond_the_root() {
        let root = temp_root("locked fresh setup");
        let layout = fixture_layout(root.to_path_buf());
        fs::create_dir_all(&layout.root).unwrap();
        let held = crate::managed::lock_manifest(&layout).unwrap();
        let error = run(&layout, &Request::default(), true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(!layout.managed.exists());
        drop(held);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn setup_refuses_while_another_command_holds_the_manifest_lock() {
        let (_root, layout) = fake_sdk("locked setup", FAKE_AVDMANAGER);
        let before = fs::read(&layout.manifest).unwrap();
        let held = crate::managed::lock_manifest(&layout).unwrap();
        let error = run(&layout, &named("Second", None), true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(fs::read(&layout.manifest).unwrap(), before);
        assert!(!layout.avd.join("Second.avd").exists());
        drop(held);
        run(&layout, &named("Second", None), true).unwrap();
    }

    #[test]
    fn managed_paths_with_spaces_keep_native_boundaries() {
        let root = temp_root("Test User EmuTrim");
        let layout = fixture_layout(root.to_path_buf());
        assert!(layout.sdk.to_string_lossy().contains("Test User EmuTrim"));
        assert_eq!(
            crate::avd::emulator_path(&layout.sdk),
            layout.sdk.join(if cfg!(windows) {
                "emulator/emulator.exe"
            } else {
                "emulator/emulator"
            })
        );
        assert_eq!(
            layout.avd.join("EmuTrim_Managed.avd"),
            root.join("managed/avd/EmuTrim_Managed.avd")
        );
    }

    #[test]
    fn partial_owned_avd_is_recoverable_but_mismatched_ini_is_rejected() {
        let root = temp_root("partial managed AVD");
        let layout = fixture_layout(root.to_path_buf());
        fs::create_dir_all(&layout.avd).unwrap();
        let image = parse_images("system-images;android-37.0;google_apis;x86_64")
            .pop()
            .unwrap();
        let avd = layout.avd.join("EmuTrim_Managed.avd");
        fs::create_dir_all(&avd).unwrap();
        assert!(validate_avd(&layout, "EmuTrim_Managed", &image)
            .unwrap()
            .is_none());
        let ini = layout.avd.join("EmuTrim_Managed.ini");
        fs::write(&ini, "path=C:\\outside\\owned.avd\n").unwrap();
        assert!(validate_avd(&layout, "EmuTrim_Managed", &image).is_err());
    }

    #[test]
    fn setup_repairs_only_owned_api37_ram_and_is_idempotent() {
        let root = temp_root("managed API 37 RAM repair");
        let layout = fixture_layout(root.to_path_buf());
        prepare_managed_dirs(&layout).unwrap();
        let image = parse_images("system-images;android-37.0;google_apis;x86_64")
            .pop()
            .unwrap();
        let avd = layout.avd.join("EmuTrim_Managed.avd");
        fs::create_dir_all(&avd).unwrap();
        fs::write(
            layout.avd.join("EmuTrim_Managed.ini"),
            format!("path={}\n", avd.display()),
        )
        .unwrap();
        let config = avd.join("config.ini");
        fs::write(
            &config,
            "target=android-37.0\nhw.ramSize=2048\ncustom.key=keep\nimage.sysdir.1=system-images;android-37.0;google_apis;x86_64\n",
        )
        .unwrap();

        assert!(repair_managed_avd_ram(&layout, "EmuTrim_Managed", &image).unwrap());
        let repaired = fs::read_to_string(&config).unwrap();
        assert!(repaired.contains("hw.ramSize=4096\n"));
        assert!(repaired.contains("custom.key=keep\n"));
        assert!(!repair_managed_avd_ram(&layout, "EmuTrim_Managed", &image).unwrap());
        assert_eq!(fs::read_to_string(&config).unwrap(), repaired);
    }

    #[test]
    fn setup_never_repairs_avd_outside_managed_root() {
        let root = temp_root("external AVD RAM stays untouched");
        let layout = fixture_layout(root.join("emutrim"));
        prepare_managed_dirs(&layout).unwrap();
        let image = parse_images("system-images;android-37.0;google_apis;x86_64")
            .pop()
            .unwrap();
        let external = root.join("external").join("EmuTrim_Managed.avd");
        fs::create_dir_all(&external).unwrap();
        let config = external.join("config.ini");
        let original = "target=android-37.0\nhw.ramSize=2048\nimage.sysdir.1=system-images;android-37.0;google_apis;x86_64\n";
        fs::write(&config, original).unwrap();

        assert!(repair_managed_avd_ram(&layout, "EmuTrim_Managed", &image).is_err());
        assert_eq!(fs::read_to_string(config).unwrap(), original);
    }

    fn fixture_layout(root: PathBuf) -> Layout {
        let managed = root.join("managed");
        Layout {
            root,
            sdk: managed.join("sdk"),
            avd: managed.join("avd"),
            tmp: managed.join("tmp"),
            manifest: managed.join("manifest.json"),
            managed,
        }
    }

    #[test]
    fn windows_batch_arguments_keep_spaces_quoted_and_reject_shell_metacharacters() {
        let line = batch_command_line(
            Path::new(r"C:\SDK Tools\sdkmanager.bat"),
            &[
                "--sdk_root=C:\\Managed SDK".into(),
                "system-images;android-37.0;google_apis;x86_64".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            line,
            r#""C:\SDK Tools\sdkmanager.bat" "--sdk_root=C:\Managed SDK" system-images;android-37.0;google_apis;x86_64"#
        );
        assert!(batch_command_line(Path::new(r"C:\bad&path\sdkmanager.bat"), &[]).is_err());
    }

    #[test]
    #[cfg(windows)]
    fn windows_batch_invocation_preserves_argument_with_spaces() {
        let root = temp_root("batch tool with spaces");
        let script = root.join("fake sdkmanager.bat");
        fs::write(&script, "@echo off\r\necho [%~1]\r\n").unwrap();
        let output = batch_process(&script, &["value with spaces".to_owned()])
            .unwrap()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "status={}, stdout={}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("[value with spaces]"));
    }

    #[test]
    fn cli_package_normalizes_manifest_identity_to_slash_path() {
        let image = parse_images("system-images;android-37.0;google_apis;x86_64")
            .pop()
            .unwrap();
        assert_eq!(
            image.manifest_package(),
            "system-images;android-37.0;google_apis;x86_64"
        );
        assert_eq!(
            image.cli_package(),
            "system-images/android-37.0/google_apis/x86_64"
        );
    }
}
