use crate::{adb, avd};
use serde::Serialize;
use std::io;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct TestAsset {
    pub id: String,
    pub kind: String,
    pub display_name: String,
    pub path: Option<String>,
    pub ownership: String,
    pub exists: Option<bool>,
    pub size_bytes: Option<u64>,
    pub cleanup_method: Option<String>,
    pub cleanup: String,
    pub blocker: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvidenceEntry {
    pub relative_path: String,
    pub kind: String,
    pub size_bytes: Option<u64>,
    pub modified_unix_seconds: Option<u64>,
    pub format: Option<String>,
    pub cleanup: String,
    pub blocker: Option<String>,
}

#[derive(Serialize)]
pub struct Inventory {
    pub targets: Vec<Target>,
    pub avds: Vec<InstalledAvd>,
    pub testlab_root: Option<String>,
    pub testlab_exists: bool,
    pub testlab_evidence_exists: bool,
    pub testlab_managed_avd_count: usize,
    pub testlab_avds: Vec<InstalledAvd>,
    pub managed_setup_status: Option<String>,
    pub test_assets: Vec<TestAsset>,
    pub evidence_entries: Vec<EvidenceEntry>,
    pub evidence_error: Option<String>,
    pub adb_available: bool,
    pub reservations: Vec<crate::reservation::InventoryItem>,
    pub reservation_error: Option<String>,
}

#[derive(Clone, Debug)]
struct TargetEvidence {
    serial: String,
    state: String,
    emulator_name: Option<String>,
    console_port: Option<u16>,
}

fn model(
    targets: Vec<TargetEvidence>,
    mut avds: Vec<InstalledAvd>,
) -> (Vec<Target>, Vec<InstalledAvd>) {
    let names = targets
        .iter()
        .filter_map(|target| target.emulator_name.as_deref())
        .fold(std::collections::BTreeMap::new(), |mut counts, name| {
            *counts.entry(name.to_owned()).or_insert(0usize) += 1;
            counts
        });
    let targets = targets
        .into_iter()
        .map(|target| {
            let identity = if target.emulator_name.is_some() {
                "emulator"
            } else if target.console_port.is_none()
                && matches!(target.state.as_str(), "device" | "offline" | "unauthorized")
            {
                "physical"
            } else {
                "unknown"
            };
            let attachment = target.emulator_name.as_ref().and_then(|name| {
                if names.get(name) != Some(&1) {
                    return None;
                }
                let candidates = avds
                    .iter()
                    .filter(|avd| avd.name == *name)
                    .collect::<Vec<_>>();
                (candidates.len() == 1).then(|| candidates[0])
            });
            let avd_name = target.emulator_name.clone();
            let ownership = attachment
                .map(|avd| avd.ownership.clone())
                .unwrap_or_else(|| "unknown".into());
            Target {
                serial: target.serial,
                state: target.state,
                identity: identity.into(),
                verified: target.emulator_name.is_some(),
                avd_name,
                avd_attached: attachment.is_some(),
                ownership,
                console_port: (identity == "emulator")
                    .then_some(target.console_port)
                    .flatten(),
            }
        })
        .collect::<Vec<_>>();
    for avd in &mut avds {
        let attached = targets
            .iter()
            .filter(|target| target.avd_attached && target.avd_name.as_deref() == Some(&avd.name))
            .collect::<Vec<_>>();
        if attached.len() == 1 {
            avd.state = "running".into();
            avd.serial = Some(attached[0].serial.clone());
        } else if attached.is_empty()
            && !targets
                .iter()
                .any(|target| target.identity == "emulator" && !target.avd_attached)
        {
            avd.state = "stopped".into();
        }
    }
    (targets, avds)
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn state_class(value: &str) -> &'static str {
    match value.to_ascii_lowercase().as_str() {
        "verified" | "running" | "complete" | "eligible" | "available" => "good",
        "offline" | "incomplete" | "unknown" | "not set up" => "warn",
        "quarantined" | "invalid" | "inaccessible" | "blocked" | "error" | "unavailable" => "bad",
        _ => "neutral",
    }
}

fn badge(value: &str) -> String {
    format!(
        "<span class=\"badge {}\">{}</span>",
        state_class(value),
        escape_html(value)
    )
}

fn empty_row(columns: usize, message: &str) -> String {
    format!(
        "<tr><td class=\"empty\" colspan=\"{columns}\">{}</td></tr>",
        escape_html(message)
    )
}

fn table(id: &str, caption: &str, headers: &[&str], rows: String, empty: &str) -> String {
    let rows = if rows.is_empty() {
        empty_row(headers.len(), empty)
    } else {
        rows
    };
    let heads = headers
        .iter()
        .map(|header| format!("<th scope=\"col\">{}</th>", escape_html(header)))
        .collect::<String>();
    format!("<div class=\"table-wrap\"><table id=\"{id}\"><caption>{}</caption><thead><tr>{heads}</tr></thead><tbody>{rows}</tbody></table></div>", escape_html(caption))
}

fn render(inventory: &Inventory) -> String {
    let targets = inventory
        .targets
        .iter()
        .map(|target| {
            format!(
        "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
        escape_html(&target.serial), badge(&target.state), badge(&target.identity),
        badge(if target.verified { "verified" } else { "unknown" }),
        target.avd_name.as_deref().map(escape_html).unwrap_or_else(|| "—".into()),
        if target.identity == "physical" { "read-only · protected".to_owned() } else { escape_html(&target.ownership) },
        target.console_port.map_or_else(|| "—".into(), |port| format!("<code>{port}</code>")),
    )
        })
        .collect::<String>();
    let avds = inventory.avds.iter().map(|avd| format!(
        "<tr><td><strong>{}</strong></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td><code>{}</code></td><td><code class=\"path\">{}</code></td></tr>",
        escape_html(&avd.name), badge(&avd.origin), escape_html(&avd.ownership),
        avd.api.as_deref().map(escape_html).unwrap_or_else(|| "—".into()),
        avd.ram_mb.map_or_else(|| "—".into(), |ram| format!("{ram} MB")),
        badge(&avd.state), avd.serial.as_deref().map(escape_html).unwrap_or_else(|| "—".into()),
        avd.config_path.as_deref().map(escape_html).unwrap_or_else(|| "—".into()),
    )).collect::<String>();
    let adb_status = if inventory.adb_available {
        "available"
    } else {
        "unavailable"
    };
    let reservations = inventory.reservations.iter().map(|item| format!(
        "<tr class=\"{}\"><td><code>{} / {}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
        if item.quarantined { "quarantine-row" } else { "" }, item.console_port, item.adb_port, badge(if item.state == "verified-active" { "Recorded: Verified Active" } else { &item.state }),
        item.avd_name.as_deref().map(escape_html).unwrap_or_else(|| "—".into()),
        item.locked.map_or_else(|| String::from("unknown"), |locked| if locked { "held".into() } else { "not held".into() }),
        if item.quarantined { badge("Quarantined · unavailable; automatic reuse disabled") } else { "No".into() },
        item.reason.as_deref().map(escape_html).unwrap_or_else(|| "—".into()),
    )).collect::<String>();
    let assets = inventory
        .test_assets
        .iter()
        .map(|asset| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                escape_html(&asset.display_name),
                escape_html(&asset.kind),
                escape_html(&asset.ownership),
                badge(&asset.cleanup),
                asset
                    .cleanup_method
                    .as_deref()
                    .map(escape_html)
                    .unwrap_or_else(|| "—".into()),
                asset
                    .blocker
                    .as_deref()
                    .map(escape_html)
                    .unwrap_or_else(|| "—".into())
            )
        })
        .collect::<String>();
    let evidence = inventory
        .evidence_entries
        .iter()
        .map(|entry| {
            format!(
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                escape_html(&entry.relative_path),
                escape_html(&entry.kind),
                entry
                    .size_bytes
                    .map_or_else(|| "—".into(), |size| format!("{size} bytes")),
                badge(&entry.cleanup),
                entry
                    .blocker
                    .as_deref()
                    .map(escape_html)
                    .unwrap_or_else(|| "—".into())
            )
        })
        .collect::<String>();
    let setup_status = inventory
        .managed_setup_status
        .as_deref()
        .unwrap_or("unknown");
    let lab_avds = inventory
        .testlab_avds
        .iter()
        .map(|avd| {
            format!(
                "<li>{} ({})</li>",
                escape_html(&avd.name),
                escape_html(&avd.state)
            )
        })
        .collect::<String>();
    let verified = inventory
        .targets
        .iter()
        .filter(|target| target.verified)
        .count();
    let quarantine_count = inventory
        .reservations
        .iter()
        .filter(|item| item.quarantined)
        .count();
    let reservation_count = inventory.reservation_error.as_ref().map_or_else(
        || inventory.reservations.len().to_string(),
        |_| "unknown".into(),
    );
    let quarantined_count = inventory
        .reservation_error
        .as_ref()
        .map_or_else(|| quarantine_count.to_string(), |_| "unknown".into());
    let targets = table(
        "targets",
        "Connected target inventory",
        &[
            "Serial",
            "ADB state",
            "Type",
            "Identity",
            "AVD",
            "Ownership",
            "Console port",
        ],
        targets,
        "No connected targets were reported.",
    );
    let avds = table(
        "avds",
        "Installed Android Virtual Devices",
        &[
            "Name",
            "Origin",
            "Ownership",
            "API",
            "RAM",
            "State",
            "Attached serial",
            "Config path",
        ],
        avds,
        "No installed AVDs were reported.",
    );
    let reservations = table(
        "reservations",
        "Console and ADB port reservations",
        &[
            "Port pair",
            "Recorded state",
            "Recorded AVD",
            "Live lock",
            "Quarantine",
            "Reason",
        ],
        reservations,
        "No reservation pairs were reported.",
    );
    let assets = table(
        "assets",
        "Test Lab assets and cleanup eligibility",
        &[
            "Asset",
            "Kind",
            "Ownership",
            "Cleanup status",
            "Cleanup scope",
            "Blocker",
        ],
        assets,
        "No Test Lab assets found.",
    );
    let evidence = format!("{}{}", inventory.evidence_error.as_deref().map(|error| format!("<p class=\"callout bad-callout\"><strong>Evidence inspection error:</strong> {}</p>", escape_html(error))).unwrap_or_default(), table("evidence", "Test Lab evidence and logs", &["Relative path", "Kind", "Size", "Cleanup", "Blocker"], evidence, "No evidence files found."));
    let adb_callout = if inventory.adb_available {
        String::new()
    } else {
        "<p class=\"callout bad-callout\"><strong>ADB unavailable.</strong> Connected target inventory may be incomplete.</p>".into()
    };
    let lab_avds = if lab_avds.is_empty() {
        "<p class=\"empty-note\">No disposable managed AVDs found.</p>".into()
    } else {
        format!("<ul>{lab_avds}</ul>")
    };
    let reservation_callout = if let Some(error) = inventory.reservation_error.as_deref() {
        format!("<p class=\"callout bad-callout\"><strong>Reservation observation unavailable.</strong> {}</p>", escape_html(error))
    } else {
        String::new()
    };
    format!("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>EmuTrim Device Manager</title><meta name=\"color-scheme\" content=\"light dark\"><style>
    :root{{--bg:#f4f6f8;--surface:#fff;--raised:#f8fafb;--border:#d9e0e6;--text:#17212b;--muted:#526171;--accent:#2864a8;--good:#17613d;--good-bg:#e8f5ed;--warn:#754b00;--warn-bg:#fff4d8;--bad:#9b2c2c;--bad-bg:#fcebea;--radius:10px;--space-1:.5rem;--space-2:1rem;--space-3:1.5rem}}@media(prefers-color-scheme:dark){{:root{{--bg:#151a20;--surface:#1d242c;--raised:#222b35;--border:#3b4652;--text:#e5ebf0;--muted:#b2bfca;--accent:#8bbaff;--good:#8dd9a9;--good-bg:#20372b;--warn:#f2cb75;--warn-bg:#3d321c;--bad:#ff9d98;--bad-bg:#402725}}}}*{{box-sizing:border-box}}body{{margin:0;background:var(--bg);color:var(--text);font:16px/1.5 system-ui,-apple-system,BlinkMacSystemFont,\"Segoe UI\",sans-serif}}.shell{{max-width:1480px;margin:auto;padding:28px clamp(16px,3vw,40px) 56px}}h1,h2,h3,p{{margin-top:0}}h1{{font-size:1.65rem;line-height:1.2;margin-bottom:.25rem}}h2{{font-size:1.18rem;margin-bottom:.3rem}}h3{{font-size:1rem;margin-bottom:.5rem}}.subtle,.section-intro,caption{{color:var(--muted)}}.topbar{{display:flex;justify-content:space-between;align-items:center;gap:1rem;margin-bottom:1.5rem}}.brand{{font-weight:700;color:var(--accent);font-size:.9rem;letter-spacing:.03em}}.top-status{{display:flex;gap:.5rem;flex-wrap:wrap;justify-content:flex-end}}.badge,.indicator{{display:inline-flex;align-items:center;gap:.35rem;border:1px solid var(--border);border-radius:999px;padding:.15rem .55rem;font-size:.82rem;font-weight:600;white-space:nowrap}}.badge::before,.indicator::before{{content:\"\";width:.42rem;height:.42rem;border-radius:50%;background:currentColor}}.good{{color:var(--good);background:var(--good-bg)}}.warn{{color:var(--warn);background:var(--warn-bg)}}.bad{{color:var(--bad);background:var(--bad-bg)}}.neutral{{color:var(--muted);background:var(--raised)}}.metrics{{display:grid;grid-template-columns:repeat(6,minmax(0,1fr));gap:.75rem;margin:1rem 0 1.5rem}}.metric,section{{background:var(--surface);border:1px solid var(--border);border-radius:var(--radius)}}.metric{{padding:.9rem 1rem}}.metric-label{{display:block;color:var(--muted);font-size:.85rem}}.metric-value{{display:block;font-size:1.35rem;font-weight:700;font-variant-numeric:tabular-nums}}section{{padding:1.25rem;margin:1rem 0 1.25rem;min-width:0}}.section-intro{{margin-bottom:1rem;font-size:.92rem}}.callout{{padding:.8rem 1rem;border-radius:8px;border:1px solid var(--border);margin:1rem 0}}.warn-callout{{color:var(--warn);background:var(--warn-bg);border-color:color-mix(in srgb,var(--warn) 35%,var(--border))}}.bad-callout{{color:var(--bad);background:var(--bad-bg);border-color:color-mix(in srgb,var(--bad) 35%,var(--border))}}.table-wrap{{overflow-x:auto;max-width:100%;margin:1rem 0}}table{{border-collapse:collapse;width:100%;min-width:760px;font-size:.9rem}}caption{{text-align:left;padding:.35rem 0 .65rem;font-size:.84rem}}th,td{{text-align:left;vertical-align:top;padding:.65rem .7rem;border-bottom:1px solid var(--border)}}th{{position:sticky;top:0;background:var(--raised);font-size:.78rem;letter-spacing:.02em;color:var(--muted);white-space:nowrap}}tbody tr:hover{{background:var(--raised)}}tbody tr:last-child td{{border-bottom:0}}code{{font: .88em ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-variant-numeric:tabular-nums}}.path{{display:block;min-width:180px;max-width:380px;overflow-wrap:anywhere;white-space:normal}}.quarantine-row{{background:var(--bad-bg)}}.quarantine-row td:first-child{{box-shadow:inset 3px 0 var(--bad)}}.empty{{color:var(--muted);padding:1.1rem}}.empty-note{{color:var(--muted);padding:.5rem 0}}.lab-grid{{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:.75rem}}ul{{margin:.5rem 0 1rem;padding-left:1.2rem}}@media(max-width:1050px){{.metrics{{grid-template-columns:repeat(3,minmax(0,1fr))}}.lab-grid{{grid-template-columns:repeat(2,minmax(0,1fr))}}}}@media(max-width:700px){{.shell{{padding:18px 12px 36px}}.topbar{{align-items:flex-start;flex-direction:column}}.top-status{{justify-content:flex-start}}.metrics{{grid-template-columns:repeat(2,minmax(0,1fr));gap:.5rem}}.metric{{padding:.7rem}}section{{padding:.9rem;margin:.75rem 0}}table{{min-width:700px}}}}@media(max-width:360px){{.metric-value{{font-size:1.15rem}}}}
    </style></head><body><main class=\"shell\"><header class=\"topbar\"><div><div class=\"brand\">EmuTrim</div><h1>Device Manager</h1><p class=\"subtle\">Local read-only fleet and test-lab inventory</p></div><div class=\"top-status\">{}<span class=\"badge neutral\">Local · read-only</span></div></header>{}<div class=\"metrics\"><div class=\"metric\"><span class=\"metric-label\">Connected targets</span><span class=\"metric-value\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Verified emulators</span><span class=\"metric-value\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Installed AVDs</span><span class=\"metric-value\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Observed reservation pairs</span><span class=\"metric-value\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Quarantined pairs</span><span class=\"metric-value\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Test Lab setup</span><span class=\"metric-value\" style=\"font-size:1rem\">{}</span></div></div><section><h2>Connected Targets</h2><p class=\"section-intro\">Live ADB inventory, with emulator identity shown separately from device state.</p>{targets}</section><section><h2>Installed AVDs</h2><p class=\"section-intro\">Managed and external virtual devices. Config paths remain available as secondary detail.</p>{avds}</section><section><h2>Port Reservations</h2><p class=\"section-intro\">Supported console ports 5554–5682 (65 pairs) · fail-closed ownership model. Observed reservation count reflects available inventory data.</p><p class=\"callout warn-callout\"><strong>Fail-closed ownership:</strong> unknown live-lock status or absent process evidence does not prove safe reuse. Quarantined pairs are intentionally unavailable; automatic reuse is disabled.</p>{}{reservations}</section><section><h2>Test Lab</h2><p class=\"section-intro\">Engineering and disposable test assets</p><div class=\"lab-grid\"><div class=\"metric\"><span class=\"metric-label\">Root</span><span class=\"metric-value\" style=\"font-size:.9rem;overflow-wrap:anywhere\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Managed setup</span><span class=\"metric-value\" style=\"font-size:1rem\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Disposable AVDs</span><span class=\"metric-value\">{}</span></div><div class=\"metric\"><span class=\"metric-label\">Evidence entries</span><span class=\"metric-value\">{}</span></div></div>{lab_avds}<h3>Assets</h3>{assets}<h3>Evidence &amp; Logs</h3>{evidence}</section></main></body></html>", badge(adb_status), adb_callout, inventory.targets.len(), verified, inventory.avds.len(), reservation_count, quarantined_count, badge(setup_status), reservation_callout, inventory.testlab_root.as_deref().map(escape_html).unwrap_or_else(|| "unknown".into()), badge(setup_status), inventory.testlab_managed_avd_count, inventory.evidence_entries.len())
}

fn respond(mut stream: TcpStream, inventory: &Inventory) -> io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    let mut request = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    let mut complete = false;
    while request.len() < 2048 {
        if stream.read(&mut byte)? == 0 {
            break;
        }
        request.push(byte[0]);
        if request.ends_with(b"\r\n\r\n") {
            complete = true;
            break;
        }
    }
    let line = std::str::from_utf8(&request)
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let host = std::str::from_utf8(&request)
        .unwrap_or("")
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("host").then(|| value.trim())
        })
        .unwrap_or("");
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    let (status, content_type, body) = if !complete || !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        (
            "400 Bad Request",
            "text/plain; charset=utf-8",
            "Bad request".to_owned(),
        )
    } else if method != "GET" {
        (
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            "Method not allowed".to_owned(),
        )
    } else if path != "/" {
        (
            "404 Not Found",
            "text/plain; charset=utf-8",
            "Not found".to_owned(),
        )
    } else if !matches!(
        host,
        "127.0.0.1" | "127.0.0.1:8765" | "localhost" | "localhost:8765"
    ) {
        (
            "403 Forbidden",
            "text/plain; charset=utf-8",
            "Forbidden".to_owned(),
        )
    } else {
        ("200 OK", "text/html; charset=utf-8", render(inventory))
    };
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n{body}", body.len())
}

pub fn dashboard() -> io::Result<()> {
    let listener = dashboard_listener(8765)?;
    println!("EmuTrim Device Manager: http://{}", listener.local_addr()?);
    for stream in listener.incoming().flatten() {
        let inventory = inventory();
        let _ = respond(stream, &inventory);
    }
    Ok(())
}

fn dashboard_listener(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
}

#[derive(Serialize)]
pub struct Target {
    serial: String,
    state: String,
    identity: String,
    verified: bool,
    avd_name: Option<String>,
    avd_attached: bool,
    ownership: String,
    console_port: Option<u16>,
}

#[derive(Serialize)]
pub struct InstalledAvd {
    name: String,
    origin: String,
    ownership: String,
    config_path: Option<String>,
    api: Option<String>,
    ram_mb: Option<u32>,
    state: String,
    serial: Option<String>,
}

fn discover_avds(bases: Vec<(std::path::PathBuf, bool)>) -> Vec<InstalledAvd> {
    let mut avds = Vec::new();
    for (base, managed) in bases {
        let Ok(names) = avd::list_mode_at(&base, managed) else {
            continue;
        };
        for name in names {
            let config_path = avd::config_path_at(&base, &name, managed).ok();
            let metadata = avd::inventory_metadata_at(&base, &name, managed).ok();
            avds.push(InstalledAvd {
                ownership: if managed {
                    super::status::ownership(&name)
                } else {
                    "unknown".into()
                },
                origin: if managed { "managed" } else { "external" }.into(),
                config_path: config_path.map(|path| path.display().to_string()),
                api: metadata.as_ref().and_then(|metadata| metadata.api.clone()),
                ram_mb: metadata.and_then(|metadata| metadata.ram_mb),
                name,
                state: "unknown".into(),
                serial: None,
            });
        }
    }
    avds.sort_by(|a, b| a.name.cmp(&b.name).then(a.origin.cmp(&b.origin)));
    avds
}

fn testlab_managed_avd_count(root: Option<&std::path::Path>, avds: &[InstalledAvd]) -> usize {
    let Some(root) = root.and_then(|root| root.join("managed/avd").canonicalize().ok()) else {
        return 0;
    };
    avds.iter()
        .filter(|avd| avd.origin == "managed")
        .filter_map(|avd| avd.config_path.as_deref())
        .filter_map(|path| std::path::Path::new(path).canonicalize().ok())
        .filter(|path| path.starts_with(&root))
        .count()
}

fn managed_setup_status(root: &Path, avds: &[InstalledAvd]) -> String {
    let managed = root.join("managed");
    match std::fs::symlink_metadata(&managed) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return "not set up".into(),
        Err(_) => return "unknown".into(),
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => return "unknown".into(),
        Ok(_) => {}
    };
    let manifest_path = managed.join("manifest.json");
    let Ok(meta) = std::fs::symlink_metadata(&manifest_path) else {
        return "incomplete".into();
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return "unknown".into();
    }
    let Ok(bytes) = std::fs::read(&manifest_path) else {
        return "unknown".into();
    };
    let Ok(manifest) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return "unknown".into();
    };
    if manifest["schema"].as_u64() != Some(1) {
        return "unknown".into();
    }
    let Some(packages) = manifest["sdk_packages"].as_array().and_then(|items| {
        items
            .iter()
            .map(serde_json::Value::as_str)
            .collect::<Option<Vec<_>>>()
    }) else {
        return "incomplete".into();
    };
    if packages.is_empty() || manifest["system_image"].as_str().is_none() {
        return "incomplete".into();
    }
    let package_file = |path: PathBuf| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
    };
    let sdk = managed.join("sdk");
    let platform_tools = if cfg!(windows) { "adb.exe" } else { "adb" };
    let emulator = if cfg!(windows) {
        "emulator.exe"
    } else {
        "emulator"
    };
    let avdmanager = if cfg!(windows) {
        "avdmanager.bat"
    } else {
        "avdmanager"
    };
    if !packages.iter().all(|package| match *package {
        "platform-tools" => package_file(sdk.join("platform-tools").join(platform_tools)),
        "emulator" => package_file(sdk.join("emulator").join(emulator)),
        "cmdline-tools;latest" => {
            package_file(sdk.join("cmdline-tools/latest/bin").join(avdmanager))
        }
        package if package.starts_with("system-images;") => package
            .split(';')
            .skip(1)
            .fold(sdk.clone(), |path, part| path.join(part))
            .is_dir(),
        _ => false,
    }) {
        return "incomplete".into();
    }
    let Some(names) = manifest["avds"].as_array().and_then(|items| {
        items
            .iter()
            .map(serde_json::Value::as_str)
            .collect::<Option<Vec<_>>>()
    }) else {
        return "incomplete".into();
    };
    if names.is_empty()
        || !names
            .iter()
            .all(|name| avds.iter().any(|avd| avd.name == *name))
    {
        return "incomplete".into();
    }
    "complete".into()
}

const MAX_EVIDENCE_ENTRIES: usize = 512;
const MAX_EVIDENCE_DEPTH: usize = 8;

fn inspect_evidence(root: &Path) -> (Vec<EvidenceEntry>, Option<String>) {
    inspect_evidence_with(
        root,
        |path| std::fs::read_dir(path),
        |path| std::fs::symlink_metadata(path),
    )
}

fn inspect_evidence_with(
    root: &Path,
    read_directory: impl Fn(&Path) -> io::Result<std::fs::ReadDir>,
    entry_metadata: impl Fn(&Path) -> io::Result<std::fs::Metadata>,
) -> (Vec<EvidenceEntry>, Option<String>) {
    let evidence = root.join("evidence");
    let root_metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) => {
            return (
                Vec::new(),
                Some(format!("test-lab root unavailable: {error}")),
            )
        }
    };
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return (
            Vec::new(),
            Some("test-lab root is not a real directory".into()),
        );
    }
    let metadata = match std::fs::symlink_metadata(&evidence) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(error) => {
            return (
                Vec::new(),
                Some(format!("evidence directory unavailable: {error}")),
            )
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return (
            Vec::new(),
            Some("evidence root is not a real directory".into()),
        );
    }
    let expected = root.canonicalize().map(|path| path.join("evidence"));
    let canonical_root = match evidence.canonicalize() {
        Ok(path) if expected.as_ref().is_ok_and(|expected| path == *expected) => path,
        Ok(_) => {
            return (
                Vec::new(),
                Some("evidence root resolves outside its path".into()),
            )
        }
        Err(error) => {
            return (
                Vec::new(),
                Some(format!("evidence root inaccessible: {error}")),
            )
        }
    };
    let mut pending = vec![(evidence, 0usize)];
    let mut entries = Vec::new();
    while let Some((directory, depth)) = pending.pop() {
        let children = match read_directory(&directory) {
            Ok(children) => children,
            Err(error) => return (entries, Some(format!("{}: {error}", directory.display()))),
        };
        for child in children {
            if entries.len() >= MAX_EVIDENCE_ENTRIES {
                return (
                    entries,
                    Some(format!(
                        "evidence entry limit ({MAX_EVIDENCE_ENTRIES}) reached"
                    )),
                );
            }
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    return (
                        entries,
                        Some(format!("evidence entry inaccessible: {error}")),
                    )
                }
            };
            let path = child.path();
            let relative = match path.strip_prefix(root.join("evidence")) {
                Ok(path)
                    if !path
                        .components()
                        .any(|part| !matches!(part, std::path::Component::Normal(_))) =>
                {
                    path
                }
                _ => return (entries, Some("evidence entry escaped root".into())),
            };
            let metadata = match entry_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    entries.push(EvidenceEntry {
                        relative_path: relative.to_string_lossy().into_owned(),
                        kind: "inaccessible".into(),
                        size_bytes: None,
                        modified_unix_seconds: None,
                        format: path
                            .extension()
                            .and_then(|value| value.to_str())
                            .map(str::to_ascii_lowercase),
                        cleanup: "Unknown".into(),
                        blocker: Some(format!("filesystem entry inaccessible: {error}")),
                    });
                    continue;
                }
            };
            let is_symlink = metadata.file_type().is_symlink();
            let real_dir = metadata.is_dir() && !is_symlink;
            let regular = metadata.is_file() && !is_symlink;
            let canonical = if regular || real_dir {
                path.canonicalize().ok()
            } else {
                None
            };
            let safe = canonical
                .as_ref()
                .is_some_and(|path| path.starts_with(&canonical_root));
            let (kind, cleanup, blocker) = if is_symlink {
                (
                    "unsafe",
                    "Blocked",
                    Some("symlink in evidence tree".to_owned()),
                )
            } else if !real_dir && !regular {
                (
                    "special",
                    "Blocked",
                    Some("unsupported filesystem object".to_owned()),
                )
            } else if !safe {
                (
                    if real_dir { "directory" } else { "file" },
                    "Blocked",
                    Some("path is inaccessible or escapes evidence root".to_owned()),
                )
            } else if real_dir && depth >= MAX_EVIDENCE_DEPTH {
                (
                    "directory",
                    "Blocked",
                    Some(format!(
                        "evidence depth limit ({MAX_EVIDENCE_DEPTH}) reached"
                    )),
                )
            } else {
                (
                    if real_dir { "directory" } else { "file" },
                    "Not applicable",
                    None,
                )
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs());
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .map(str::to_ascii_lowercase);
            entries.push(EvidenceEntry {
                relative_path: relative.to_string_lossy().into_owned(),
                kind: kind.into(),
                size_bytes: regular.then_some(metadata.len()),
                modified_unix_seconds: modified,
                format: extension,
                cleanup: cleanup.into(),
                blocker,
            });
            if real_dir && safe && depth < MAX_EVIDENCE_DEPTH {
                pending.push((path, depth + 1));
            }
        }
    }
    entries.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    (entries, None)
}

fn test_assets(
    root: Option<&Path>,
    root_exists: bool,
    evidence: &[EvidenceEntry],
    _error: Option<&str>,
    avds: &[InstalledAvd],
) -> Vec<TestAsset> {
    let mut assets = Vec::new();
    let Some(root) = root else { return assets };
    let clean_plan = crate::managed::plan_managed_clean(&crate::managed::Layout {
        root: root.to_path_buf(),
        managed: root.join("managed"),
        sdk: root.join("managed/sdk"),
        avd: root.join("managed/avd"),
        tmp: root.join("managed/tmp"),
        manifest: root.join("managed/manifest.json"),
    });
    let add = |assets: &mut Vec<TestAsset>,
               id: &str,
               kind: &str,
               path: &Path,
               owned: bool,
               assessment: &str,
               reason: Option<String>| {
        let metadata = std::fs::symlink_metadata(path).ok();
        let exists = metadata.is_some();
        let safe = metadata
            .as_ref()
            .is_some_and(|meta| !meta.file_type().is_symlink());
        let (cleanup, blocker) = if !exists {
            ("Not applicable", None)
        } else if matches!(id, "managed-sdk" | "manifest" | "managed-tmp") {
            if let Some(reason) = &clean_plan.blocker {
                ("Blocked", Some(reason.clone()))
            } else {
                ("Eligible", None)
            }
        } else if !safe {
            (
                "Blocked",
                Some("unsafe symlink or filesystem indirection".into()),
            )
        } else if !owned {
            ("Unknown", Some("ownership cannot be established".into()))
        } else if id == "managed-avd" || id == "managed-root" {
            ("Not applicable", None)
        } else {
            (assessment, reason)
        };
        assets.push(TestAsset {
            id: id.into(),
            kind: kind.into(),
            display_name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            path: Some(path.display().to_string()),
            ownership: if owned { "test-lab" } else { "unknown" }.into(),
            exists: Some(exists),
            size_bytes: metadata
                .filter(|meta| meta.is_file())
                .map(|meta| meta.len()),
            cleanup_method: if matches!(id, "managed-sdk" | "manifest" | "managed-tmp") {
                Some("managed clean (whole managed tree)".into())
            } else if id.starts_with("avd:") {
                Some("managed clear".into())
            } else {
                None
            },
            cleanup: cleanup.into(),
            blocker,
        });
    };
    add(
        &mut assets,
        "testlab-root",
        "test-lab root",
        root,
        root_exists,
        "Not applicable",
        None,
    );
    for (id, kind, path) in [
        ("managed-root", "managed payload root", root.join("managed")),
        ("managed-sdk", "managed SDK", root.join("managed/sdk")),
        (
            "managed-avd",
            "managed AVD directory",
            root.join("managed/avd"),
        ),
        ("manifest", "manifest", root.join("managed/manifest.json")),
        (
            "managed-tmp",
            "managed temporary/runtime tree",
            root.join("managed/tmp"),
        ),
    ] {
        add(
            &mut assets,
            id,
            kind,
            &path,
            root_exists,
            "Unknown",
            Some("cleanup plan unavailable".into()),
        );
    }
    for avd in avds.iter().filter(|avd| avd.origin == "managed") {
        let layout = crate::managed::Layout {
            root: root.to_path_buf(),
            managed: root.join("managed"),
            sdk: root.join("managed/sdk"),
            avd: root.join("managed/avd"),
            tmp: root.join("managed/tmp"),
            manifest: root.join("managed/manifest.json"),
        };
        let (owned, assessment) = crate::managed::assess_testlab_avd_cleanup(&layout, &avd.name);
        let (cleanup, blocker) = match (owned, assessment) {
            (true, Ok(())) => ("Eligible", None),
            (true, Err(reason)) => ("Blocked", Some(reason)),
            (false, Err(reason)) => ("Unknown", Some(reason)),
            (false, Ok(())) => (
                "Unknown",
                Some("AVD ownership could not be established".into()),
            ),
        };
        for (kind, path) in [
            (
                "managed AVD definition",
                root.join("managed/avd").join(format!("{}.ini", avd.name)),
            ),
            (
                "managed AVD mutable directory",
                root.join("managed/avd").join(format!("{}.avd", avd.name)),
            ),
        ] {
            let metadata = std::fs::symlink_metadata(&path).ok();
            assets.push(TestAsset {
                id: format!("avd:{}:{}", avd.name, kind),
                kind: kind.into(),
                display_name: format!("{} ({kind})", avd.name),
                path: Some(path.display().to_string()),
                ownership: if owned { "test-lab" } else { "unknown" }.into(),
                exists: Some(metadata.is_some()),
                size_bytes: metadata
                    .filter(|meta| meta.is_file())
                    .map(|meta| meta.len()),
                cleanup_method: Some("managed clear".into()),
                cleanup: cleanup.into(),
                blocker: blocker.clone(),
            });
        }
    }
    let evidence_path = root.join("evidence");
    let evidence_meta = std::fs::symlink_metadata(&evidence_path).ok();
    let evidence_safe = evidence_meta
        .as_ref()
        .is_some_and(|meta| meta.is_dir() && !meta.file_type().is_symlink());
    let evidence_owned = evidence_safe
        && evidence_path
            .canonicalize()
            .ok()
            .zip(root.canonicalize().ok())
            .is_some_and(|(evidence, root)| evidence == root.join("evidence"));
    assets.push(TestAsset {
        id: "evidence-directory".into(),
        kind: "evidence directory".into(),
        display_name: "evidence".into(),
        path: Some(evidence_path.display().to_string()),
        ownership: if evidence_owned {
            "test-lab"
        } else {
            "unknown"
        }
        .into(),
        exists: Some(evidence_meta.is_some()),
        size_bytes: None,
        cleanup_method: None,
        cleanup: if evidence_owned || evidence_meta.is_none() {
            "Not applicable"
        } else {
            "Blocked"
        }
        .into(),
        blocker: if evidence_meta.is_some() && !evidence_owned {
            Some("evidence path is a symlink, inaccessible, or outside the test-lab root".into())
        } else {
            None
        },
    });
    for entry in evidence {
        assets.push(TestAsset {
            id: format!("evidence:{}", entry.relative_path),
            kind: format!("evidence {}", entry.kind),
            display_name: entry.relative_path.clone(),
            path: Some(
                root.join("evidence")
                    .join(&entry.relative_path)
                    .display()
                    .to_string(),
            ),
            ownership: "test-lab".into(),
            exists: Some(true),
            size_bytes: entry.size_bytes,
            cleanup_method: None,
            cleanup: entry.cleanup.clone(),
            blocker: entry.blocker.clone(),
        });
    }
    assets
}

fn discover(
    addr: SocketAddr,
    bases: Vec<(std::path::PathBuf, bool)>,
    console_owner: impl Fn(u16) -> bool,
    console_avd_name: impl Fn(u16) -> Option<String>,
) -> (Vec<Target>, Vec<InstalledAvd>, bool) {
    let (targets, adb_available) = match adb::track::devices(addr) {
        Ok(devices) => (devices, true),
        Err(_) => (Vec::new(), false),
    };
    let avds = discover_avds(bases);
    let evidence = targets
        .into_iter()
        .map(|target| {
            let port = avd::console_port(&target.serial);
            let qemu = (target.state == "device" && port.is_some())
                .then(|| adb::shell::shell_v2(addr, &target.serial, "getprop ro.kernel.qemu").ok())
                .flatten()
                .is_some_and(|output| output.status == 0 && output.stdout.trim() == "1");
            let console_name = (qemu && port.is_some_and(&console_owner))
                .then(|| port.and_then(&console_avd_name))
                .flatten();
            TargetEvidence {
                serial: target.serial,
                state: target.state,
                emulator_name: console_name,
                console_port: port,
            }
        })
        .collect();
    let (targets, avds) = model(evidence, avds);
    (targets, avds, adb_available)
}

pub fn inventory() -> Inventory {
    inventory_at(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5037), None)
}

fn inventory_at(addr: SocketAddr, avd_bases: Option<Vec<(std::path::PathBuf, bool)>>) -> Inventory {
    inventory_with(
        addr,
        avd_bases,
        crate::reservation::inspect(),
        |port| {
            crate::platform::console_owner_pid(port)
                .ok()
                .flatten()
                .is_some()
        },
        |port| avd::console::avd_name(port).ok(),
    )
}

fn inventory_with(
    addr: SocketAddr,
    avd_bases: Option<Vec<(std::path::PathBuf, bool)>>,
    reservation_result: io::Result<Vec<crate::reservation::ReservationInfo>>,
    console_owner: impl Fn(u16) -> bool,
    console_avd_name: impl Fn(u16) -> Option<String>,
) -> Inventory {
    let testlab_root = std::env::var_os("EMUTRIM_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
                .map(|home| home.join(".emutrim-testlab"))
        });
    let (targets, avds, adb_available) = discover(
        addr,
        avd_bases.unwrap_or_else(avd::installed_bases),
        console_owner,
        console_avd_name,
    );
    let testlab_avds = testlab_root
        .as_deref()
        .map(|root| discover_avds(vec![(root.join("managed/avd"), true)]))
        .unwrap_or_default();
    let managed_setup_status = testlab_root
        .as_deref()
        .map(|root| managed_setup_status(root, &testlab_avds));
    let (reservations, reservation_error) = match reservation_result {
        Ok(records) => (crate::reservation::inventory_items(records), None),
        Err(error) => (Vec::new(), Some(error.to_string())),
    };
    let (evidence_entries, evidence_error) = testlab_root
        .as_deref()
        .map(inspect_evidence)
        .unwrap_or_default();
    let testlab_exists = testlab_root.as_ref().is_some_and(|path| path.is_dir());
    let test_assets = test_assets(
        testlab_root.as_deref(),
        testlab_exists,
        &evidence_entries,
        evidence_error.as_deref(),
        &testlab_avds,
    );
    Inventory {
        targets,
        testlab_exists,
        testlab_evidence_exists: testlab_root
            .as_ref()
            .is_some_and(|path| path.join("evidence").is_dir()),
        testlab_managed_avd_count: testlab_managed_avd_count(
            testlab_root.as_deref(),
            &testlab_avds,
        ),
        testlab_avds,
        managed_setup_status,
        test_assets,
        evidence_entries,
        evidence_error,
        avds,
        testlab_root: testlab_root.map(|path| path.display().to_string()),
        adb_available,
        reservations,
        reservation_error,
    }
}

pub fn run(args: Vec<String>) -> io::Result<()> {
    let json = args.as_slice() == ["--json"];
    if !args.is_empty() && !json {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: devices [--json]",
        ));
    }
    let inventory = inventory();
    if json {
        crate::output::success(inventory);
        return Ok(());
    }
    println!(
        "Targets{}:",
        if inventory.adb_available {
            ""
        } else {
            " (ADB unavailable)"
        }
    );
    for target in inventory.targets {
        println!(
            "  {}\t{}\t{}\t{}",
            target.serial,
            target.state,
            target.identity,
            target.avd_name.as_deref().unwrap_or("-")
        );
    }
    println!("Installed AVDs:");
    for avd in inventory.avds {
        println!(
            "  {}\t{}\t{}\tAPI {}\t{} MB",
            avd.name,
            avd.origin,
            avd.state,
            avd.api.as_deref().unwrap_or("?"),
            avd.ram_mb.map_or_else(|| "?".into(), |ram| ram.to_string())
        );
    }
    if let Some(error) = inventory.reservation_error {
        println!("Reservations: unavailable ({error})");
    } else {
        let quarantined = inventory
            .reservations
            .iter()
            .filter(|item| item.quarantined)
            .count();
        let uncertain = inventory
            .reservations
            .iter()
            .filter(|item| matches!(item.state.as_str(), "unknown" | "invalid" | "inaccessible"))
            .count();
        println!("Reservations: {} pairs; {quarantined} quarantined; {uncertain} unknown/invalid/inaccessible; live lock status unknown", inventory.reservations.len());
        for item in inventory.reservations.iter().filter(|item| {
            item.quarantined
                || matches!(item.state.as_str(), "unknown" | "invalid" | "inaccessible")
        }) {
            println!(
                "  emulator-{}\t{}\t{}",
                item.console_port,
                item.state,
                item.reason.as_deref().unwrap_or("reuse is not established")
            );
        }
    }
    println!(
        "Test lab: {}",
        inventory.testlab_root.as_deref().unwrap_or("unknown")
    );
    println!(
        "Managed setup: {}",
        inventory
            .managed_setup_status
            .as_deref()
            .unwrap_or("unknown")
    );
    if !inventory.test_assets.is_empty() {
        println!("Test assets:");
        for asset in &inventory.test_assets {
            if asset.cleanup != "Not applicable" || asset.blocker.is_some() {
                println!(
                    "  {}\t{}{}\t{}",
                    asset.display_name,
                    asset.cleanup,
                    asset
                        .cleanup_method
                        .as_deref()
                        .map(|method| format!(" via {method}"))
                        .unwrap_or_default(),
                    asset.blocker.as_deref().unwrap_or("-")
                );
            }
        }
    }
    println!(
        "Evidence/logs: {}{}",
        inventory.evidence_entries.len(),
        inventory
            .evidence_error
            .as_deref()
            .map(|reason| format!(" (incomplete: {reason})"))
            .unwrap_or_default()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    fn fixture_root() -> PathBuf {
        static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "e-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn avd(name: &str, origin: &str) -> InstalledAvd {
        InstalledAvd {
            name: name.into(),
            origin: origin.into(),
            ownership: "unknown".into(),
            config_path: None,
            api: None,
            ram_mb: None,
            state: "unknown".into(),
            serial: None,
        }
    }

    fn target(serial: &str, state: &str, emulator_name: Option<&str>) -> TargetEvidence {
        TargetEvidence {
            serial: serial.into(),
            state: state.into(),
            emulator_name: emulator_name.map(str::to_owned),
            console_port: avd::console_port(serial),
        }
    }

    fn avd_fixture(root: &std::path::Path, name: &str) -> (PathBuf, bool) {
        let base = root.join("avd");
        let directory = base.join(format!("{name}.avd"));
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("config.ini"),
            "target=android-36\nhw.ramSize=2048\n",
        )
        .unwrap();
        (base, false)
    }

    fn run_discovery(
        server: &crate::adb::test_support::FakeAdb,
        bases: Vec<(PathBuf, bool)>,
        owner: impl Fn(u16) -> bool,
        name: impl Fn(u16) -> Option<String>,
    ) -> (Vec<Target>, Vec<InstalledAvd>, bool) {
        discover(server.addr(), bases, owner, name)
    }

    #[test]
    fn managed_setup_status_distinguishes_absent_partial_and_malformed() {
        let root = fixture_root();
        assert_eq!(managed_setup_status(&root, &[]), "not set up");
        fs::create_dir_all(root.join("managed/sdk/.cache")).unwrap();
        fs::write(root.join("managed/sdk/.cache/metadata"), b"cache").unwrap();
        assert_eq!(managed_setup_status(&root, &[]), "incomplete");
        fs::write(root.join("managed/manifest.json"), b"{").unwrap();
        assert_eq!(managed_setup_status(&root, &[]), "unknown");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn evidence_discovery_covers_empty_nested_files_links_limits_and_indirection() {
        use std::os::unix::fs::symlink;
        let root = fixture_root();
        assert!(inspect_evidence(&root).0.is_empty()); // absent
        fs::create_dir_all(root.join("evidence")).unwrap();
        assert!(inspect_evidence(&root).0.is_empty()); // empty
        fs::write(root.join("evidence/run.json"), b"not parsed").unwrap();
        fs::create_dir_all(root.join("evidence/nested/deeper")).unwrap();
        fs::write(root.join("evidence/nested/deeper/unknown.bin"), b"x").unwrap();
        let entries = inspect_evidence(&root).0;
        assert_eq!(entries.len(), 4);
        assert!(entries
            .iter()
            .any(|entry| entry.relative_path == "run.json" && entry.size_bytes == Some(10)));
        assert!(entries.iter().any(|entry| entry.relative_path == "nested"));
        assert!(entries
            .iter()
            .any(|entry| entry.format.as_deref() == Some("bin")));
        symlink(root.join("evidence/run.json"), root.join("evidence/link")).unwrap();
        assert_eq!(
            inspect_evidence(&root)
                .0
                .iter()
                .find(|entry| entry.relative_path == "link")
                .unwrap()
                .cleanup,
            "Blocked"
        );
        fs::remove_dir_all(root.join("evidence")).unwrap();
        symlink(root.join("outside"), root.join("evidence")).unwrap();
        assert!(inspect_evidence(&root).1.is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn evidence_discovery_rejects_special_objects_and_over_limit_shape() {
        use std::os::unix::fs::FileTypeExt;
        use std::os::unix::net::UnixListener;
        let root = fixture_root();
        fs::create_dir_all(root.join("evidence")).unwrap();
        let socket_path = root.join("evidence/s");
        let _socket = UnixListener::bind(&socket_path).unwrap();
        assert_eq!(
            inspect_evidence(&root)
                .0
                .iter()
                .find(|entry| entry.relative_path == "s")
                .unwrap()
                .kind,
            "special"
        );
        assert!(fs::symlink_metadata(socket_path)
            .unwrap()
            .file_type()
            .is_socket());
        for index in 0..=MAX_EVIDENCE_ENTRIES {
            fs::write(
                root.join("evidence").join(format!("entry-{index}.log")),
                b"",
            )
            .unwrap();
        }
        assert!(inspect_evidence(&root).1.unwrap().contains("entry limit"));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn evidence_root_special_rejection_and_assets_keep_normal_and_test_roots_separate() {
        use std::os::unix::fs::symlink;
        let root = fixture_root();
        fs::create_dir_all(root.join("normal/managed")).unwrap();
        fs::create_dir_all(root.join("lab/evidence")).unwrap();
        fs::write(root.join("lab/evidence/log.txt"), b"log").unwrap();
        symlink(root.join("normal"), root.join("lab-link")).unwrap();
        assert!(inspect_evidence(&root.join("lab-link")).1.is_some());
        let (entries, error) = inspect_evidence(&root.join("lab"));
        assert!(error.is_none());
        assert_eq!(entries.len(), 1);
        let assets = test_assets(Some(&root.join("lab")), true, &entries, None, &[]);
        assert!(assets
            .iter()
            .any(|asset| asset.id == "evidence:log.txt" && asset.ownership == "test-lab"));
        assert!(!assets
            .iter()
            .any(|asset| asset.path.as_deref()
                == Some(root.join("normal/managed").to_str().unwrap())));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inaccessible_evidence_entry_is_reported_and_preserves_siblings() {
        let root = fixture_root();
        fs::create_dir_all(root.join("evidence")).unwrap();
        fs::write(root.join("evidence/denied.log"), b"secret not read").unwrap();
        fs::write(root.join("evidence/visible.log"), b"metadata only").unwrap();
        let denied = root.join("evidence/denied.log");
        let (entries, error) = inspect_evidence_with(
            &root,
            |path| std::fs::read_dir(path),
            |path| {
                if path == denied {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "fixture denial",
                    ))
                } else {
                    fs::symlink_metadata(path)
                }
            },
        );
        assert!(error.is_none());
        let entry = entries
            .iter()
            .find(|entry| entry.relative_path == "denied.log")
            .unwrap();
        assert_eq!(entry.kind, "inaccessible");
        assert_eq!(entry.cleanup, "Unknown");
        assert!(entry.blocker.as_deref().unwrap().contains("fixture denial"));
        assert!(entries
            .iter()
            .any(|entry| entry.relative_path == "visible.log"));
        let assets = test_assets(Some(&root), true, &entries, None, &[]);
        let asset = assets
            .iter()
            .find(|asset| asset.id == "evidence:denied.log")
            .unwrap();
        assert_eq!(asset.cleanup, "Unknown");
        assert!(asset.blocker.is_some());
        let json = serde_json::to_value(asset).unwrap();
        assert_eq!(json["cleanup"], "Unknown");
        assert!(render(&Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: Some(root.display().to_string()),
            testlab_exists: true,
            testlab_evidence_exists: true,
            testlab_managed_avd_count: 0,
            testlab_avds: vec![],
            managed_setup_status: None,
            test_assets: assets,
            evidence_entries: entries,
            evidence_error: None,
            adb_available: false,
            reservations: vec![],
            reservation_error: None
        })
        .contains("fixture denial"));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_asset_assessment_blocks_partial_malformed_symlink_and_keeps_evidence_not_applicable() {
        use std::os::unix::fs::symlink;
        let root = fixture_root();
        fs::create_dir_all(root.join("managed/sdk")).unwrap();
        fs::create_dir_all(root.join("managed/avd")).unwrap();
        fs::create_dir_all(root.join("evidence")).unwrap();
        fs::write(
            root.join("managed/manifest.json"),
            br#"{"schema":1,"avds":[]}"#,
        )
        .unwrap();
        let (entries, error) = inspect_evidence(&root);
        let assets = test_assets(Some(&root), true, &entries, error.as_deref(), &[]);
        assert_eq!(
            assets
                .iter()
                .find(|asset| asset.id == "managed-sdk")
                .unwrap()
                .cleanup,
            "Eligible"
        );
        assert_eq!(
            assets
                .iter()
                .find(|asset| asset.id == "manifest")
                .unwrap()
                .cleanup_method
                .as_deref(),
            Some("managed clean (whole managed tree)")
        );
        assert_eq!(managed_setup_status(&root, &[]), "incomplete");
        assert_eq!(
            assets
                .iter()
                .find(|asset| asset.id == "evidence-directory")
                .unwrap()
                .cleanup,
            "Not applicable"
        );
        fs::write(root.join("managed/manifest.json"), b"{").unwrap();
        let assets = test_assets(Some(&root), true, &[], None, &[]);
        assert_eq!(
            assets
                .iter()
                .find(|asset| asset.id == "manifest")
                .unwrap()
                .cleanup,
            "Eligible"
        );
        assert_eq!(managed_setup_status(&root, &[]), "unknown");
        symlink(root.join("outside"), root.join("evidence-link")).unwrap();
        fs::remove_dir_all(root.join("evidence")).unwrap();
        symlink(root.join("outside"), root.join("evidence")).unwrap();
        let assets = test_assets(Some(&root), true, &[], Some("unsafe evidence"), &[]);
        assert_eq!(
            assets
                .iter()
                .find(|asset| asset.id == "evidence-directory")
                .unwrap()
                .cleanup,
            "Blocked"
        );
        assert!(inspect_evidence(&root).1.is_some());
        fs::remove_file(root.join("evidence")).unwrap();
        fs::remove_file(root.join("evidence-link")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn asset_cleanup_scope_comes_from_managed_clean_and_managed_clear_plans() {
        let root = fixture_root();
        let managed = root.join("managed");
        let sdk = managed.join("sdk");
        let avd_root = managed.join("avd");
        fs::create_dir_all(sdk.join(".cache")).unwrap();
        fs::create_dir_all(&avd_root).unwrap();
        fs::create_dir_all(root.join("evidence")).unwrap();
        fs::write(sdk.join(".cache/metadata"), b"partial cache").unwrap();
        fs::write(managed.join("manifest.json"), br#"{"schema":1,"avds":[]}"#).unwrap();
        fs::write(root.join("evidence/run.log"), b"metadata only").unwrap();
        let (evidence, error) = inspect_evidence(&root);
        let assets = test_assets(Some(&root), true, &evidence, error.as_deref(), &[]);
        for id in ["managed-sdk", "manifest"] {
            let asset = assets.iter().find(|asset| asset.id == id).unwrap();
            assert_eq!(asset.cleanup, "Eligible");
            assert_eq!(
                asset.cleanup_method.as_deref(),
                Some("managed clean (whole managed tree)")
            );
        }
        assert!(serde_json::to_value(&assets[0])
            .unwrap()
            .get("cleanup_method")
            .is_some());
        for id in [
            "managed-root",
            "managed-avd",
            "evidence-directory",
            "evidence:run.log",
        ] {
            let asset = assets.iter().find(|asset| asset.id == id).unwrap();
            assert_eq!(asset.cleanup, "Not applicable");
            assert!(asset.cleanup_method.is_none());
        }
        fs::write(
            managed.join("manifest.json"),
            br#"{"schema":1,"avds":["Disposable"]}"#,
        )
        .unwrap();
        let avd_dir = avd_root.join("Disposable.avd");
        fs::create_dir_all(&avd_dir).unwrap();
        fs::write(avd_dir.join("config.ini"), "target=android-36\n").unwrap();
        fs::write(
            avd_root.join("Disposable.ini"),
            format!("path={}\n", avd_dir.display()),
        )
        .unwrap();
        let test_avds = discover_avds(vec![(avd_root, true)]);
        let assets = test_assets(Some(&root), true, &evidence, None, &test_avds);
        for asset in assets
            .iter()
            .filter(|asset| asset.id.starts_with("avd:Disposable:"))
        {
            assert_eq!(
                asset.cleanup,
                if cfg!(target_os = "linux") {
                    "Blocked"
                } else {
                    "Eligible"
                }
            );
            if cfg!(target_os = "linux") {
                assert!(asset.blocker.as_deref().unwrap().contains("unsupported"));
            }
            assert_eq!(asset.cleanup_method.as_deref(), Some("managed clear"));
        }
        assert_eq!(
            assets
                .iter()
                .filter(|asset| asset.id.starts_with("avd:Disposable:"))
                .count(),
            2
        );
        assert!(!assets
            .iter()
            .any(|asset| asset.id.starts_with("avd:External:")));
        let dashboard = render(&Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: Some(root.display().to_string()),
            testlab_exists: true,
            testlab_evidence_exists: true,
            testlab_managed_avd_count: 1,
            testlab_avds: test_avds,
            managed_setup_status: Some("incomplete".into()),
            test_assets: assets,
            evidence_entries: evidence,
            evidence_error: None,
            adb_available: false,
            reservations: vec![],
            reservation_error: None,
        });
        assert!(dashboard.contains("Cleanup scope"));
        assert!(dashboard.contains("managed clean (whole managed tree)"));
        assert!(dashboard.contains("managed clear"));
        assert!(dashboard.contains("Not applicable"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn complete_inventory_pipeline_handles_unavailable_empty_and_malformed_adb() {
        use crate::adb::test_support::FakeAdb;
        let root = fixture_root();
        let base = avd_fixture(&root, "StillInstalled");
        let unavailable = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = unavailable.local_addr().unwrap();
        drop(unavailable);
        let (targets, avds, available) = discover(addr, vec![base.clone()], |_| false, |_| None);
        assert!(!available);
        assert!(targets.is_empty());
        assert_eq!(avds[0].name, "StillInstalled");
        assert_eq!(avds[0].state, "stopped");

        let empty = FakeAdb::start_with_devices("", |_, _| Vec::new());
        let (targets, avds, available) =
            run_discovery(&empty, vec![base.clone()], |_| false, |_| None);
        assert!(available && targets.is_empty());
        assert_eq!(avds[0].state, "stopped");

        let malformed = FakeAdb::start_with_devices("line-without-state\n", |_, _| Vec::new());
        let (targets, avds, available) = run_discovery(&malformed, vec![base], |_| false, |_| None);
        assert!(!available && targets.is_empty());
        assert_eq!(avds[0].name, "StillInstalled");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn complete_inventory_pipeline_classifies_targets_and_requires_every_emulator_proof() {
        use crate::adb::test_support::{frame, FakeAdb};
        let snapshots = "USB123\tdevice\nUSB456\tunauthorized\nemulator-5554\toffline\nemulator-5556\tdevice\nemulator-5558\tdevice\nemulator-5560\tdevice\nemulator-5562\tdevice\nUSB789\tsurprise\n";
        let server = FakeAdb::start_with_devices(snapshots, |serial, command| {
            let (status, output) = match (serial, command) {
                ("emulator-5556", "getprop ro.kernel.qemu") => (0, "1\n"),
                ("emulator-5558", "getprop ro.kernel.qemu") => (0, "0\n"),
                ("emulator-5560", "getprop ro.kernel.qemu") => (1, "1\n"),
                ("emulator-5562", "getprop ro.kernel.qemu") => (0, "1\n"),
                _ => (0, ""),
            };
            [frame(1, output.as_bytes()), frame(3, &[status])].concat()
        });
        let (targets, _, available) = discover(
            server.addr(),
            vec![],
            |port| port == 5556,
            |port| (port == 5556).then(|| "Uninstalled".into()),
        );
        assert!(available);
        let get = |serial: &str| targets.iter().find(|t| t.serial == serial).unwrap();
        assert_eq!(get("USB123").identity, "physical");
        assert_eq!(get("USB456").identity, "physical");
        assert_eq!(get("emulator-5554").identity, "unknown");
        assert_eq!(get("emulator-5554").state, "offline");
        assert_eq!(get("emulator-5556").identity, "emulator");
        assert_eq!(
            get("emulator-5556").avd_name.as_deref(),
            Some("Uninstalled")
        );
        assert!(!get("emulator-5556").avd_attached);
        assert_eq!(get("emulator-5558").identity, "unknown");
        assert_eq!(get("emulator-5560").identity, "unknown"); // shell-v2 failed
        assert_eq!(get("emulator-5562").identity, "unknown"); // no console owner
        assert_eq!(get("USB789").identity, "unknown");
        for serial in [
            "USB123",
            "USB456",
            "emulator-5554",
            "emulator-5558",
            "emulator-5560",
            "emulator-5562",
            "USB789",
        ] {
            assert!(get(serial).avd_name.is_none());
        }
    }

    #[test]
    fn complete_inventory_pipeline_attaches_only_exact_unique_verified_avds() {
        use crate::adb::test_support::{frame, FakeAdb};
        let root = fixture_root();
        let external = avd_fixture(&root.join("external"), "Pixel");
        let managed_base = root.join("managed/avd");
        let managed_dir = managed_base.join("Pixel.avd");
        fs::create_dir_all(&managed_dir).unwrap();
        fs::write(
            managed_base.join("Pixel.ini"),
            format!("path={}\n", managed_dir.canonicalize().unwrap().display()),
        )
        .unwrap();
        fs::write(managed_dir.join("config.ini"), "target=android-36\n").unwrap();
        fs::write(managed_dir.join("config.ini"), "target=android-36\n").unwrap();
        let server = FakeAdb::start_with_devices(
            "emulator-5554\tdevice\nemulator-5556\tdevice\nemulator-5558\tdevice\n",
            |_, command| {
                let output = if command == "getprop ro.kernel.qemu" {
                    "1\n"
                } else {
                    ""
                };
                [frame(1, output.as_bytes()), frame(3, &[0])].concat()
            },
        );
        let (targets, avds, _) = discover(
            server.addr(),
            vec![external.clone(), (managed_base.clone(), true)],
            |_| true,
            |port| match port {
                5554 => Some("Pixel".into()),
                5556 => Some("Other".into()),
                5558 => Some("Pixel".into()),
                _ => None,
            },
        );
        assert_eq!(targets.len(), 3);
        assert!(targets.iter().all(|t| t.verified));
        assert!(targets.iter().all(|t| !t.avd_attached)); // Pixel duplicate; Other absent; two Pixel transports.
        assert!(avds.iter().all(|a| a.state == "unknown"));

        let unique = FakeAdb::start_with_devices("emulator-5554\tdevice\n", |_, command| {
            let output = if command == "getprop ro.kernel.qemu" {
                "1\n"
            } else {
                ""
            };
            [frame(1, output.as_bytes()), frame(3, &[0])].concat()
        });
        let unique_root = root.join("unique");
        let unique_base = avd_fixture(&unique_root, "Pixel");
        let (targets, avds, _) = discover(
            unique.addr(),
            vec![unique_base],
            |_| true,
            |_| Some("Pixel".into()),
        );
        assert!(targets[0].avd_attached);
        assert_eq!(avds[0].state, "running");
        assert_eq!(avds[0].serial.as_deref(), Some("emulator-5554"));

        let no_transport = FakeAdb::start_with_devices("", |_, _| Vec::new());
        let (targets, avds, _) = discover(
            no_transport.addr(),
            vec![(managed_base, true)],
            |_| false,
            |_| None,
        );
        assert!(targets.is_empty());
        assert_eq!(avds[0].state, "stopped");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventory_json_keeps_unavailable_fields_nullable() {
        let target = Target {
            serial: "emulator-5554".into(),
            state: "offline".into(),
            identity: "unknown".into(),
            verified: false,
            avd_name: None,
            avd_attached: false,
            ownership: "unknown".into(),
            console_port: Some(5554),
        };
        let value = serde_json::to_value(target).unwrap();
        assert_eq!(value["serial"], "emulator-5554");
        assert_eq!(value["state"], "offline");
        assert!(value["avd_name"].is_null());
        assert_eq!(value["verified"], false);
        let inventory = Inventory {
            targets: vec![Target {
                serial: "emulator-5554".into(),
                state: "offline".into(),
                identity: "unknown".into(),
                verified: false,
                avd_name: None,
                avd_attached: false,
                ownership: "unknown".into(),
                console_port: Some(5554),
            }],
            avds: vec![],
            testlab_root: None,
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
            reservation_error: Some("unavailable".into()),
        };
        let value = serde_json::to_value(inventory).unwrap();
        assert!(value["targets"][0]["avd_name"].is_null());
        assert!(value["targets"][0]["ownership"] == "unknown");
        assert!(value["reservation_error"].is_string());
    }

    #[test]
    fn inventory_json_uses_injected_adb_snapshot_and_schema_envelope() {
        use crate::adb::test_support::FakeAdb;
        let server = FakeAdb::start_with_devices("USB123\tdevice\n", |_, _| Vec::new());
        let inventory =
            inventory_with(server.addr(), Some(vec![]), Ok(vec![]), |_| false, |_| None);
        assert!(inventory.adb_available);
        assert_eq!(inventory.targets.len(), 1);
        let json = serde_json::to_value(inventory).unwrap();
        assert_eq!(json["targets"][0]["serial"], "USB123");
        assert!(json["targets"][0]["avd_name"].is_null());
        let envelope = serde_json::json!({ "schema_version": 1, "ok": true, "data": json });
        assert_eq!(envelope["schema_version"], 1);
        assert_eq!(envelope["data"]["adb_available"], true);
    }

    #[test]
    fn installed_avd_json_separates_origin_and_ownership() {
        let avd = InstalledAvd {
            name: "Studio_Pixel".into(),
            origin: "external".into(),
            ownership: "unknown".into(),
            config_path: None,
            api: None,
            ram_mb: None,
            state: "stopped".into(),
            serial: None,
        };
        let value = serde_json::to_value(avd).unwrap();
        assert_eq!(value["origin"], "external");
        assert_eq!(value["ownership"], "unknown");
        assert!(value["api"].is_null());
        assert!(value["serial"].is_null());
    }

    #[test]
    fn model_keeps_physical_offline_unknown_and_unexpected_states_separate() {
        let (got, _) = model(
            vec![
                target("USB123", "device", None),
                target("emulator-5554", "offline", None),
                target("USB456", "unauthorized", None),
                target("mystery", "surprise", None),
            ],
            vec![],
        );
        assert_eq!(got[0].identity, "physical");
        assert_eq!(got[1].identity, "unknown");
        assert_eq!(got[2].identity, "physical");
        for item in &got[1..] {
            assert!(!item.verified);
            assert!(item.avd_name.is_none());
        }
        assert_eq!(got[3].identity, "unknown");
    }

    #[test]
    fn model_attaches_only_one_verified_emulator_to_one_unambiguous_avd() {
        let (got, _) = model(
            vec![target("emulator-5554", "device", Some("Pixel"))],
            vec![avd("Pixel", "external")],
        );
        assert_eq!(got[0].identity, "emulator");
        assert_eq!(got[0].avd_name.as_deref(), Some("Pixel"));
        assert!(got[0].avd_attached);

        let (_, records) = model(
            vec![
                target("emulator-5554", "device", Some("Pixel")),
                target("emulator-5556", "device", Some("Tablet")),
            ],
            vec![avd("Pixel", "external"), avd("Tablet", "managed")],
        );
        assert_eq!(records[0].serial.as_deref(), Some("emulator-5554"));
        assert_eq!(records[1].serial.as_deref(), Some("emulator-5556"));

        let (_, stopped) = model(vec![], vec![avd("Stopped", "external")]);
        assert_eq!(stopped[0].state, "stopped");

        let (duplicate_avds, duplicate_records) = model(
            vec![target("emulator-5554", "device", Some("Pixel"))],
            vec![avd("Pixel", "external"), avd("Pixel", "managed")],
        );
        assert_eq!(duplicate_avds[0].avd_name.as_deref(), Some("Pixel"));
        assert!(!duplicate_avds[0].avd_attached);
        assert!(duplicate_records.iter().all(|avd| avd.state == "unknown"));

        let (duplicate_transports, _) = model(
            vec![
                target("emulator-5554", "device", Some("Pixel")),
                target("emulator-5556", "device", Some("Pixel")),
            ],
            vec![avd("Pixel", "external")],
        );
        assert!(duplicate_transports
            .iter()
            .all(|target| target.avd_name.as_deref() == Some("Pixel") && !target.avd_attached));
    }

    #[test]
    fn model_does_not_attach_physical_devices_or_uninstalled_avds() {
        let (got, _) = model(
            vec![
                target("USB123", "device", None),
                target("emulator-5554", "device", Some("Missing")),
            ],
            vec![avd("Pixel", "external")],
        );
        assert!(got[0].avd_name.is_none());
        assert_eq!(got[1].avd_name.as_deref(), Some("Missing"));
        assert!(!got[1].avd_attached);
    }

    #[test]
    fn empty_inventory_and_missing_avd_metadata_remain_empty_or_unknown() {
        assert!(model(vec![], vec![]).0.is_empty());
        let avd = avd("Broken", "external");
        assert_eq!(avd.state, "unknown");
        assert!(avd.api.is_none() && avd.ram_mb.is_none() && avd.serial.is_none());
    }

    #[test]
    fn discovery_keeps_external_and_managed_same_name_separate_and_optional_fields_null() {
        let root = fixture_root();
        let external = root.join("external");
        let managed = root.join("managed");
        for base in [&external, &managed] {
            fs::create_dir_all(base.join("Pixel.avd")).unwrap();
        }
        fs::write(
            external.join("Pixel.avd/config.ini"),
            "target=android-36\nhw.ramSize=2048\n",
        )
        .unwrap();
        let managed_avd = managed.join("Pixel.avd").canonicalize().unwrap();
        fs::write(
            managed.join("Pixel.ini"),
            format!("path={}\n", managed_avd.display()),
        )
        .unwrap();
        fs::write(
            managed.join("Pixel.avd/config.ini"),
            "target=android-37\nhw.ramSize=4096\n",
        )
        .unwrap();
        fs::create_dir_all(external.join("Broken.avd")).unwrap();
        fs::write(external.join("Broken.avd/config.ini"), "not a config\n").unwrap();
        fs::create_dir_all(external.join("Optional.avd")).unwrap();
        fs::write(
            external.join("Optional.avd/config.ini"),
            "target=android-36\n",
        )
        .unwrap();

        let avds = discover_avds(vec![(external.clone(), false), (managed.clone(), true)]);
        assert_eq!(avds.iter().filter(|avd| avd.name == "Pixel").count(), 2);
        assert!(avds
            .iter()
            .any(|avd| avd.name == "Pixel" && avd.origin == "external"));
        assert!(avds
            .iter()
            .any(|avd| avd.name == "Pixel" && avd.origin == "managed"));
        let broken = avds.iter().find(|avd| avd.name == "Broken").unwrap();
        assert!(broken.api.is_none() && broken.ram_mb.is_none());
        let optional = avds.iter().find(|avd| avd.name == "Optional").unwrap();
        assert_eq!(optional.api.as_deref(), Some("36"));
        assert!(optional.ram_mb.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_path_mismatch_is_excluded_and_test_lab_count_uses_its_own_root() {
        let root = fixture_root();
        fs::create_dir_all(root.join("managed/avd/Managed.avd")).unwrap();
        fs::write(
            root.join("managed/avd/Managed.ini"),
            "path=/outside/Managed.avd\n",
        )
        .unwrap();
        let managed = discover_avds(vec![(root.join("managed/avd"), true)]);
        assert!(managed.is_empty());

        let testlab = root.join(".emutrim-testlab");
        fs::create_dir_all(&testlab).unwrap();
        let empty_lab = Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: Some(testlab.display().to_string()),
            testlab_exists: true,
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
        assert!(empty_lab.testlab_exists);
        assert!(!empty_lab.testlab_evidence_exists);
        assert!(render(&empty_lab).contains("Disposable AVDs"));
        let lab_avd = testlab.join("managed/avd/Disposable.avd");
        fs::create_dir_all(&lab_avd).unwrap();
        fs::write(
            testlab.join("managed/avd/Disposable.ini"),
            format!("path={}\n", lab_avd.canonicalize().unwrap().display()),
        )
        .unwrap();
        fs::write(
            lab_avd.join("config.ini"),
            "target=android-36\nhw.ramSize=2048\n",
        )
        .unwrap();
        let lab_avds = discover_avds(vec![(testlab.join("managed/avd"), true)]);
        assert_eq!(testlab_managed_avd_count(Some(&testlab), &lab_avds), 1);
        assert_eq!(testlab_managed_avd_count(None, &lab_avds), 0);
        let empty = Inventory {
            targets: vec![],
            avds: lab_avds,
            testlab_root: Some(testlab.display().to_string()),
            testlab_exists: testlab.is_dir(),
            testlab_evidence_exists: testlab.join("evidence").is_dir(),
            testlab_managed_avd_count: 1,
            testlab_avds: vec![],
            managed_setup_status: None,
            test_assets: vec![],
            evidence_entries: vec![],
            evidence_error: None,
            adb_available: false,
            reservations: vec![],
            reservation_error: None,
        };
        assert!(empty.testlab_exists);
        assert!(!empty.testlab_evidence_exists);
        assert!(render(&empty).contains("No evidence files found."));
        fs::remove_dir_all(root).unwrap();
    }

    fn response_for(request: &str, inventory: Inventory) -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server =
            thread::spawn(move || respond(listener.accept().unwrap().0, &inventory).unwrap());
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        server.join().unwrap();
        response
    }

    #[test]
    fn dashboard_listener_is_ipv4_loopback_only() {
        let listener = dashboard_listener(0).unwrap();
        assert_eq!(
            listener.local_addr().unwrap().ip(),
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        );
    }

    #[test]
    fn html_escapes_dynamic_values_and_renders_empty_inventory() {
        let inventory = Inventory {
            targets: vec![Target {
                serial: "<script>".into(),
                state: "device".into(),
                identity: "physical".into(),
                verified: false,
                avd_name: None,
                avd_attached: false,
                ownership: "unknown".into(),
                console_port: None,
            }],
            avds: vec![avd("A&B", "external")],
            testlab_root: Some("/tmp/<lab>".into()),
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
        let html = render(&inventory);
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("/tmp/&lt;lab&gt;"));
        assert!(html.contains("Managed setup"));
        assert!(html.contains("No evidence files found."));
        assert!(html.contains("ADB unavailable."));
        assert!(html.contains("read-only · protected"));
        assert!(html.contains("Local · read-only"));
        for forbidden in [
            "Delete", "Clear", "Force", "Recover", "Kill", "Reset", "Start", "Stop",
        ] {
            assert!(!html.contains(&format!(">{forbidden}<")));
        }
        assert!(!html.contains("<script>"));
        let empty = render(&Inventory {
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
        });
        assert!(empty.contains("No connected targets were reported."));
        assert!(empty.contains("No installed AVDs were reported."));
        assert!(empty.contains("Connected targets</span><span class=\"metric-value\">0"));
        assert!(empty.contains("Installed AVDs</span><span class=\"metric-value\">0"));
        assert!(empty.contains("Port Reservations"));
        assert!(empty.contains("fail-closed ownership"));
        assert!(empty.contains("No reservation pairs were reported."));
    }

    #[test]
    fn reservation_dashboard_keeps_quarantine_and_recorded_state_semantics() {
        let mut quarantined = crate::reservation::InventoryItem {
            console_port: 5556,
            adb_port: 5557,
            state: "quarantined".into(),
            schema_version: Some(1),
            locked: None,
            avd_name: Some("<script>bad & name".into()),
            avd_path: None,
            quarantined: true,
            reason: Some("operator recorded \"reason\" & details".into()),
        };
        let mut recorded = quarantined.clone();
        recorded.console_port = 5558;
        recorded.adb_port = 5559;
        recorded.state = "verified-active".into();
        recorded.quarantined = false;
        recorded.reason = None;
        quarantined.locked = None;
        let html = render(&Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: None,
            testlab_exists: false,
            testlab_evidence_exists: false,
            testlab_managed_avd_count: 0,
            testlab_avds: vec![],
            managed_setup_status: None,
            test_assets: vec![],
            evidence_entries: vec![],
            evidence_error: None,
            adb_available: true,
            reservations: vec![quarantined, recorded],
            reservation_error: None,
        });
        assert!(html.contains("Quarantined · unavailable; automatic reuse disabled"));
        assert!(html.contains("Recorded: Verified Active"));
        assert!(html.contains("unknown"));
        assert!(html.contains("&lt;script&gt;bad &amp; name"));
        assert!(html.contains("operator recorded &quot;reason&quot; &amp; details"));
        assert!(!html.contains("<script>bad"));
        assert!(!html.contains(">Active</span>"));
    }

    #[test]
    fn reservation_observer_error_never_infers_available_capacity() {
        let html = render(&Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: None,
            testlab_exists: false,
            testlab_evidence_exists: false,
            testlab_managed_avd_count: 0,
            testlab_avds: vec![],
            managed_setup_status: Some("incomplete".into()),
            test_assets: vec![],
            evidence_entries: vec![],
            evidence_error: Some("permission denied".into()),
            adb_available: false,
            reservations: vec![],
            reservation_error: Some("observer unavailable".into()),
        });
        assert!(html.contains("Reservation observation unavailable."));
        assert!(
            html.contains("Observed reservation pairs</span><span class=\"metric-value\">unknown")
        );
        assert!(html.contains("Quarantined pairs</span><span class=\"metric-value\">unknown"));
        assert!(html.contains("65 pairs"));
        assert!(html.contains("Evidence inspection error:"));
        assert!(html.contains("incomplete"));
        assert!(!html.contains("Available reservation pairs"));
    }

    #[test]
    fn inventory_model_preserves_reservation_uncertainty() {
        let item = crate::reservation::InventoryItem {
            console_port: 5554,
            adb_port: 5555,
            state: "quarantined".into(),
            schema_version: Some(1),
            locked: None,
            avd_name: Some("Alpha".into()),
            avd_path: Some(PathBuf::from("/avds/Alpha.avd")),
            quarantined: true,
            reason: Some("durable launch intent".into()),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["state"], "quarantined");
        assert!(json["locked"].is_null());
        let html = render(&Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: None,
            testlab_exists: false,
            testlab_evidence_exists: false,
            testlab_managed_avd_count: 0,
            testlab_avds: vec![],
            managed_setup_status: None,
            test_assets: vec![],
            evidence_entries: vec![],
            evidence_error: None,
            adb_available: false,
            reservations: vec![item],
            reservation_error: None,
        });
        assert!(html.contains("quarantined"));
        assert!(html.contains("durable launch intent"));
        assert!(html.contains("unknown</td>"));
    }

    #[test]
    fn cli_reservation_summary_keeps_quarantine_and_unknown_distinct() {
        let item = crate::reservation::InventoryItem {
            console_port: 5554,
            adb_port: 5555,
            state: "unknown".into(),
            schema_version: Some(1),
            locked: None,
            avd_name: None,
            avd_path: None,
            quarantined: false,
            reason: Some("anonymous SAFE_ABORT".into()),
        };
        let inventory = Inventory {
            targets: vec![],
            avds: vec![],
            testlab_root: None,
            testlab_exists: false,
            testlab_evidence_exists: false,
            testlab_managed_avd_count: 0,
            testlab_avds: vec![],
            managed_setup_status: None,
            test_assets: vec![],
            evidence_entries: vec![],
            evidence_error: None,
            adb_available: false,
            reservations: vec![item],
            reservation_error: None,
        };
        assert_eq!(inventory.reservations[0].state, "unknown");
        assert!(!inventory.reservations[0].quarantined);
        assert!(inventory.reservations[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("SAFE_ABORT"));
        let json = serde_json::to_value(&inventory).unwrap();
        assert_eq!(json["reservations"][0]["state"], "unknown");
        assert_eq!(json["reservations"][0]["quarantined"], false);
        let html = render(&inventory);
        assert!(html.contains("unknown"));
        assert!(html.contains("anonymous SAFE_ABORT"));
        assert!(!html.contains("<td>yes</td>"));
    }

    #[test]
    fn dashboard_serves_only_get_root() {
        let inventory = Inventory {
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
        assert!(
            response_for("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", inventory).contains("200 OK")
        );
        let inventory = Inventory {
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
        assert!(
            response_for("POST / HTTP/1.1\r\nHost: localhost\r\n\r\n", inventory)
                .contains("405 Method Not Allowed")
        );
        let inventory = Inventory {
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
        assert!(
            response_for("GET /other HTTP/1.1\r\nHost: localhost\r\n\r\n", inventory)
                .contains("404 Not Found")
        );
        let inventory = Inventory {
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
        assert!(response_for(
            "GET / HTTP/1.1\r\nHost: attacker.example\r\n\r\n",
            inventory
        )
        .contains("403 Forbidden"));
    }
}
