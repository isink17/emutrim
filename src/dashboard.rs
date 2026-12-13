//! Loopback fleet dashboard over the ET-14 control status; external AVDs remain read-only.
//!
//! A collector thread derives `control` status and samples host resources every
//! `COLLECT_INTERVAL`; HTTP requests only render the latest snapshot, so a page never waits
//! for ADB, process inspection or a CPU sampling interval.

use crate::commands::devices::escape_html as esc;
use crate::control::{self, FleetStatus, Instance, Lifecycle};
use crate::managed::operation::{ActiveOperation, LastOperation};
use crate::managed::{self, Layout};
use crate::metrics::{self, ProcessMetric, Sampler, Usage};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PORT: u16 = 8765;
const COLLECT_INTERVAL: Duration = Duration::from_secs(2);
const STALE_AFTER: Duration = Duration::from_secs(10);
const REFRESH_SECONDS: u32 = 3;
const MAX_DASHBOARD_WORKERS: usize = 4;
const MAX_OPERATION_HISTORY: usize = 64;

fn csrf_token() -> Option<&'static str> {
    static TOKEN: OnceLock<Option<String>> = OnceLock::new();
    TOKEN
        .get_or_init(|| {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).ok()?;
            Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
        })
        .as_deref()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OperationState {
    Accepted,
    Running,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug)]
struct OperationResult {
    avd: String,
    state: OperationState,
    error: Option<String>,
    order: u64,
}

#[derive(Default)]
struct OperationManager {
    active: BTreeMap<String, String>,
    results: BTreeMap<String, OperationResult>,
    workers: usize,
    next_id: u64,
}

impl OperationManager {
    fn admit(&mut self, avd: String) -> Result<String, &'static str> {
        if self.active.contains_key(&avd) {
            return Err("operation already in progress");
        }
        if self.workers >= MAX_DASHBOARD_WORKERS {
            return Err("dashboard operation capacity reached");
        }
        let id = format!("{}-{}", unix_now(), self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        self.active.insert(avd.clone(), id.clone());
        self.results.insert(
            id.clone(),
            OperationResult {
                avd,
                state: OperationState::Accepted,
                error: None,
                order: self.next_id,
            },
        );
        self.workers += 1;
        self.trim();
        Ok(id)
    }

    fn update(&mut self, id: &str, state: OperationState, error: Option<String>) {
        if let Some(result) = self.results.get_mut(id) {
            result.state = state;
            result.error = error;
        }
    }

    fn finish(&mut self, id: &str, state: OperationState, error: Option<String>) {
        if let Some(result) = self.results.get_mut(id) {
            self.active.remove(&result.avd);
            result.state = state;
            result.error = error;
            self.workers = self.workers.saturating_sub(1);
        }
    }

    fn trim(&mut self) {
        while self.results.len() > MAX_OPERATION_HISTORY {
            if let Some(id) = self
                .results
                .iter()
                .filter(|(id, _)| !self.active.values().any(|active| active == *id))
                .min_by_key(|(_, result)| result.order)
                .map(|(id, _)| id.clone())
            {
                self.results.remove(&id);
            } else {
                break;
            }
        }
    }
}

fn decode_path_segment(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let raw = value.as_bytes();
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'%' {
            if index + 2 >= raw.len() {
                return None;
            }
            let hex = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            };
            bytes.push(hex(raw[index + 1])? * 16 + hex(raw[index + 2])?);
            index += 3;
        } else {
            bytes.push(raw[index]);
            index += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

pub(crate) struct Snapshot {
    pub collected_at: Instant,
    pub collected_unix: u64,
    pub collection_ms: u64,
    pub fleet: Result<FleetStatus, String>,
    /// Metrics only for PIDs whose managed AVD attribution held before and after sampling.
    pub processes: BTreeMap<u32, ProcessMetric>,
    pub logical_cores: Option<usize>,
}

type Shared = Arc<Mutex<Option<Arc<Snapshot>>>>;
type Operations = Arc<Mutex<OperationManager>>;
type JobSender = mpsc::SyncSender<OperationJob>;

struct OperationJob {
    id: String,
    avd: String,
    operation: String,
    image: Option<String>,
    manager: Operations,
}

fn execute_operation(job: OperationJob) {
    job.manager
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .update(&job.id, OperationState::Running, None);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match job.operation.as_str() {
            "start" => control::start(
                &crate::StartArgs {
                    name: job.avd.clone(),
                    headless: true,
                    ..Default::default()
                },
                &crate::lifecycle::print_progress,
            )
            .map(|_| ()),
            "stop" => control::stop(&job.avd).map(|_| ()),
            "restart" => control::restart(
                &crate::StartArgs {
                    name: job.avd.clone(),
                    headless: true,
                    ..Default::default()
                },
                &crate::lifecycle::print_progress,
            )
            .map(|_| ()),
            "reset" => control::reset(&job.avd, None, &crate::lifecycle::print_progress),
            "remove" => control::clear(&job.avd).map(|_| ()),
            "add" => managed::setup_named(&Layout::resolve()?, &job.avd, job.image.as_deref())
                .map_err(Into::into),
            _ => unreachable!(),
        }
    }));
    let result = match outcome {
        Ok(Ok(())) => (OperationState::Succeeded, None),
        Ok(Err(error)) => (OperationState::Failed, Some(safe_error(&error.message))),
        Err(_) => (
            OperationState::Failed,
            Some("operation worker panicked".into()),
        ),
    };
    job.manager
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .finish(&job.id, result.0, result.1);
}
type ProcessListing = (u32, Vec<String>, Option<String>);

pub(crate) fn run() -> io::Result<()> {
    if csrf_token().is_none() {
        return Err(io::Error::other("secure dashboard token unavailable"));
    }
    let listener = listener(PORT)?;
    let shared: Shared = Arc::default();
    let operations: Operations = Arc::default();
    let (job_sender, job_receiver) = mpsc::sync_channel(MAX_DASHBOARD_WORKERS);
    let job_receiver = Arc::new(Mutex::new(job_receiver));
    for index in 0..MAX_DASHBOARD_WORKERS {
        let receiver = Arc::clone(&job_receiver);
        thread::Builder::new()
            .name(format!("dashboard-operation-{index}"))
            .spawn(move || loop {
                let job = receiver
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .recv();
                match job {
                    Ok(job) => execute_operation(job),
                    Err(_) => break,
                }
            })?;
    }
    let collector = Arc::clone(&shared);
    thread::Builder::new()
        .name("dashboard-collector".into())
        .spawn(move || {
            let mut sampler = Sampler::default();
            loop {
                let snapshot = collect(&mut sampler);
                *collector
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(snapshot));
                thread::sleep(COLLECT_INTERVAL);
            }
        })?;
    println!("EmuTrim dashboard: http://{}", listener.local_addr()?);
    for stream in listener.incoming().flatten() {
        let snapshot = shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let _ = respond(
            stream,
            snapshot.as_deref(),
            &crate::commands::devices::inventory,
            &operations,
            &job_sender,
        );
    }
    Ok(())
}

fn listener(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn collect(sampler: &mut Sampler) -> Snapshot {
    let started = Instant::now();
    let layout = Layout::resolve();
    let fleet = layout
        .as_ref()
        .map(|layout| control::derive(&control::gather(layout)))
        .map_err(|error| error.to_string());
    let mut processes = BTreeMap::new();
    if let (Ok(layout), Ok(fleet)) = (&layout, &fleet) {
        let claimed = claimed_pids(fleet);
        let pids = claimed.keys().copied().collect();
        let sampled = sampler.sample(&pids, Instant::now(), crate::platform::process_sample);
        let after = managed::managed_processes(layout)
            .map(|listing| {
                listing
                    .into_iter()
                    .map(|(pid, avds)| {
                        (
                            pid,
                            avds,
                            crate::platform::process_sample(pid)
                                .ok()
                                .map(|sample| sample.start),
                        )
                    })
                    .collect()
            })
            .map_err(|error| error.to_string());
        processes = verify_attribution(sampled, &claimed, &after);
    }
    Snapshot {
        collected_at: Instant::now(),
        collected_unix: unix_now(),
        collection_ms: started.elapsed().as_millis() as u64,
        fleet,
        processes,
        logical_cores: thread::available_parallelism().ok().map(usize::from),
    }
}

/// Managed AVDs each PID was attributed to by the status listing.
fn claimed_pids(fleet: &FleetStatus) -> BTreeMap<u32, BTreeSet<String>> {
    let mut claimed: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    for instance in fleet.instances.iter().filter(|i| i.ownership == "managed") {
        for pid in &instance.process_pids {
            claimed
                .entry(*pid)
                .or_default()
                .insert(instance.avd.to_ascii_lowercase());
        }
    }
    claimed
}

/// A reading counts only when a process listing taken after it still attributes the PID to
/// the same AVDs. With the listing before sampling this brackets the reading, so a PID reused
/// by an unrelated process in between is not charged to an instance.
fn verify_attribution(
    sampled: BTreeMap<u32, (Option<String>, ProcessMetric)>,
    claimed: &BTreeMap<u32, BTreeSet<String>>,
    after: &Result<Vec<ProcessListing>, String>,
) -> BTreeMap<u32, ProcessMetric> {
    sampled
        .into_iter()
        .map(|(pid, (sampled_start, mut metric))| {
            let reason = match after {
                Err(error) => Some(format!("process identity not re-verified: {error}")),
                Ok(listing) => {
                    let now: Option<BTreeSet<String>> = listing
                        .iter()
                        .find(|(listed, _, _)| *listed == pid)
                        .map(|(_, avds, _)| {
                            avds.iter().map(|avd| avd.to_ascii_lowercase()).collect()
                        });
                    let start = listing
                        .iter()
                        .find(|(listed, _, _)| *listed == pid)
                        .and_then(|(_, _, start)| start.as_deref());
                    match now {
                        Some(avds)
                            if claimed.get(&pid).is_some_and(|c| c.is_subset(&avds))
                                && sampled_start.is_some()
                                && sampled_start.as_deref() == start =>
                        {
                            None
                        }
                        Some(_) if start.is_none() => {
                            Some("process identity could not be verified".to_owned())
                        }
                        Some(_) if sampled_start.as_deref() != start => {
                            Some("process identity changed during sampling".to_owned())
                        }
                        Some(_) => Some("PID now runs a different AVD".to_owned()),
                        None => Some("process exited during sampling".to_owned()),
                    }
                }
            };
            if let Some(reason) = reason {
                metric.cpu_percent = None;
                metric.resident_bytes = None;
                metric.unavailable = Some(reason);
            }
            (pid, metric)
        })
        .collect()
}

fn instance_usage(instance: &Instance, processes: &BTreeMap<u32, ProcessMetric>) -> Usage {
    metrics::usage(&instance.process_pids, processes)
}

fn fleet_usage(fleet: &FleetStatus, processes: &BTreeMap<u32, ProcessMetric>) -> Usage {
    metrics::usage(
        fleet
            .instances
            .iter()
            .filter(|instance| instance.ownership == "managed")
            .flat_map(|instance| &instance.process_pids),
        processes,
    )
}

#[derive(Default, Debug, PartialEq, Serialize)]
struct Counts {
    managed: usize,
    running: usize,
    transitioning: usize,
    stopped: usize,
    attention: usize,
    external: usize,
    external_running: usize,
}

fn counts(fleet: &FleetStatus) -> Counts {
    let mut counts = Counts::default();
    for instance in &fleet.instances {
        if instance.ownership != "managed" {
            counts.external += 1;
            if matches!(instance.lifecycle, Lifecycle::Ready | Lifecycle::Booting) {
                counts.external_running += 1;
            }
            continue;
        }
        counts.managed += 1;
        match instance.lifecycle {
            Lifecycle::Ready => counts.running += 1,
            Lifecycle::Stopped => counts.stopped += 1,
            Lifecycle::Failed | Lifecycle::Unknown => counts.attention += 1,
            _ => counts.transitioning += 1,
        }
    }
    counts
}

#[derive(Serialize)]
struct ApiInstance<'a> {
    avd: &'a str,
    ownership: &'a str,
    usage: Option<Usage>,
}

#[derive(Serialize)]
struct Api<'a> {
    schema_version: u32,
    collected_unix: u64,
    age_ms: u64,
    stale: bool,
    collection_ms: u64,
    cpu_unit: &'static str,
    memory_unit: &'static str,
    logical_cores: Option<usize>,
    error: Option<&'a str>,
    counts: Option<Counts>,
    fleet_usage: Option<Usage>,
    instance_usage: Vec<ApiInstance<'a>>,
    processes: Vec<&'a ProcessMetric>,
    fleet: Option<&'a FleetStatus>,
}

fn api_json(snapshot: &Snapshot, now: Instant) -> String {
    let fleet = snapshot.fleet.as_ref().ok();
    let age = now.saturating_duration_since(snapshot.collected_at);
    let api = Api {
        schema_version: 1,
        collected_unix: snapshot.collected_unix,
        age_ms: age.as_millis() as u64,
        stale: age > STALE_AFTER,
        collection_ms: snapshot.collection_ms,
        cpu_unit: "percent of one logical core",
        memory_unit: "bytes of host resident memory",
        logical_cores: snapshot.logical_cores,
        error: snapshot.fleet.as_ref().err().map(String::as_str),
        counts: fleet.map(counts),
        fleet_usage: fleet.map(|fleet| fleet_usage(fleet, &snapshot.processes)),
        instance_usage: fleet
            .map(|fleet| {
                fleet
                    .instances
                    .iter()
                    .map(|instance| ApiInstance {
                        avd: &instance.avd,
                        ownership: instance.ownership,
                        usage: (instance.ownership == "managed")
                            .then(|| instance_usage(instance, &snapshot.processes)),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        processes: snapshot.processes.values().collect(),
        fleet,
    };
    serde_json::to_string(&api).unwrap_or_else(|_| "{}".into())
}

fn bytes(value: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let mib = value as f64 / MIB;
    if mib >= 1024.0 {
        format!("{:.2} GiB", mib / 1024.0)
    } else {
        format!("{mib:.0} MiB")
    }
}

fn ago(unix: u64, now_unix: u64) -> String {
    let seconds = now_unix.saturating_sub(unix);
    match seconds {
        0..=59 => format!("{seconds}s ago"),
        60..=3599 => format!("{}m ago", seconds / 60),
        3600..=86_399 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

fn clock(unix: u64) -> String {
    let day = unix % 86_400;
    format!(
        "{:02}:{:02}:{:02} UTC",
        day / 3600,
        day % 3600 / 60,
        day % 60
    )
}

fn kebab<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

fn tone(lifecycle: Lifecycle) -> &'static str {
    match lifecycle {
        Lifecycle::Ready => "good",
        Lifecycle::Stopped => "neutral",
        Lifecycle::Failed | Lifecycle::Unknown => "bad",
        _ => "warn",
    }
}

fn pill(tone: &str, text: &str) -> String {
    format!("<span class=\"pill {tone}\">{}</span>", esc(text))
}

fn unavailable(reasons: &[String]) -> String {
    format!(
        "<span class=\"na\" title=\"{}\">unavailable</span>",
        esc(&reasons.join("; "))
    )
}

fn operation_cell(instance: &Instance, now_unix: u64) -> String {
    let active = match &instance.active_operation {
        Some(ActiveOperation::Recorded {
            operation,
            pid,
            started_unix,
        }) => format!(
            "<div>{} <span class=\"muted\">running · PID {pid} · {}</span></div>",
            pill("warn", &kebab(operation)),
            ago(*started_unix, now_unix)
        ),
        Some(ActiveOperation::Unknown) => {
            format!("<div>{}</div>", pill("warn", "operation lock held"))
        }
        None => String::new(),
    };
    let last = match &instance.last_operation {
        Some(LastOperation {
            operation,
            result,
            finished_unix,
            error,
        }) => format!(
            "<div class=\"muted\" title=\"{}\">last {} {}{}</div>",
            esc(error.as_deref().unwrap_or("")),
            esc(&kebab(operation)),
            pill(
                if *result == "succeeded" {
                    "good"
                } else {
                    "bad"
                },
                result
            ),
            finished_unix
                .map(|finished| format!(" {}", ago(finished, now_unix)))
                .unwrap_or_default()
        ),
        None => String::new(),
    };
    if active.is_empty() && last.is_empty() {
        "<span class=\"muted\">—</span>".into()
    } else {
        format!("{active}{last}")
    }
}

fn resource_cells(instance: &Instance, processes: &BTreeMap<u32, ProcessMetric>) -> String {
    if instance.ownership != "managed" {
        let note = "<span class=\"muted\" title=\"External AVDs run outside the managed SDK; their processes are not inspected.\">not measured</span>";
        return format!("<td class=\"num\">{note}</td><td class=\"num\">{note}</td>");
    }
    if instance.process_pids.is_empty() {
        return "<td class=\"num muted\">—</td><td class=\"num muted\">—</td>".into();
    }
    let usage = instance_usage(instance, processes);
    let cpu = usage.cpu_percent.map_or_else(
        || unavailable(&usage.unavailable),
        |cpu| format!("{cpu:.1}%"),
    );
    let memory = usage
        .resident_bytes
        .map_or_else(|| unavailable(&usage.unavailable), bytes);
    let pids = instance
        .process_pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "<td class=\"num\">{cpu}</td><td class=\"num\">{memory}<div class=\"muted small\">PID {}</div></td>",
        esc(&pids)
    )
}

fn instance_row(
    instance: &Instance,
    processes: &BTreeMap<u32, ProcessMetric>,
    now_unix: u64,
) -> String {
    let external = instance.ownership != "managed";
    let ownership = if external {
        pill("ext", "external · read-only")
    } else {
        pill("neutral", "managed")
    };
    let target = match (&instance.serial, instance.console_port) {
        (Some(serial), Some(port)) => format!(
            "<code>{}</code><div class=\"muted small\">console {port}</div>",
            esc(serial)
        ),
        (Some(serial), None) => format!("<code>{}</code>", esc(serial)),
        _ => "<span class=\"muted\">—</span>".into(),
    };
    let mut state = pill(tone(instance.lifecycle), &kebab(&instance.lifecycle));
    if kebab(&instance.observed) != kebab(&instance.lifecycle) {
        state.push_str(&format!(
            " <span class=\"muted small\">observed {}</span>",
            esc(&kebab(&instance.observed))
        ));
    }
    if instance.pending_reset {
        state.push_str(&format!(" {}", pill("warn", "reset pending")));
    }
    let reasons = if instance.reasons.is_empty() || external && instance.reasons.len() == 1 {
        String::new()
    } else {
        format!(
            "<ul class=\"reasons\">{}</ul>",
            instance
                .reasons
                .iter()
                .filter(|reason| reason.as_str() != "external AVDs are read-only")
                .map(|reason| format!("<li>{}</li>", esc(reason)))
                .collect::<String>()
        )
    };
    let controls = if external {
        "<span class=\"muted small\">read-only</span>".to_owned()
    } else {
        let buttons = instance
            .operations
            .iter()
            .filter(|availability| {
                matches!(
                    availability.operation,
                    control::Control::Start | control::Control::Stop | control::Control::Restart
                )
            })
            .map(|availability| {
                let operation = kebab(&availability.operation);
                format!(
                    "<button class=\"control control-{operation}\" data-operation=\"{operation}\" data-avd=\"{}\" {} title=\"{}\">{operation}</button>",
                    esc(&instance.avd),
                    if availability.available { "" } else { "disabled" },
                    esc(availability.reason.as_deref().unwrap_or("")),
                )
            })
            .collect::<String>();
        let reset = instance
            .operations
            .iter()
            .find(|availability| availability.operation == control::Control::Reset);
        let reset = format!("<button class=\"control control-reset\" data-operation=\"reset\" data-avd=\"{}\" {} title=\"{}\">Reset data</button>", esc(&instance.avd), if reset.is_some_and(|availability| availability.available) { "" } else { "disabled" }, esc(reset.and_then(|availability| availability.reason.as_deref()).unwrap_or("")));
        let remove = instance
            .operations
            .iter()
            .find(|availability| availability.operation == control::Control::Clear);
        let remove = format!("<button class=\"control control-remove\" data-operation=\"remove\" data-avd=\"{}\" {} title=\"{}\">Remove device</button>", esc(&instance.avd), if remove.is_some_and(|availability| availability.available) { "" } else { "disabled" }, esc(remove.and_then(|availability| availability.reason.as_deref()).unwrap_or("")));
        format!("<div class=\"controls\" data-controls>{buttons}<div class=\"secondary-controls\">{reset}{remove}</div></div><div class=\"control-status muted small\" data-control-status aria-live=\"polite\"></div>")
    };
    format!(
        "<tr data-instance-key=\"{}\" class=\"{}\"><td><div class=\"avd\">{}</div><div class=\"tags\">{ownership}<span class=\"muted small\">API {}</span></div></td><td>{target}</td><td>{state}{reasons}</td><td>{controls}<div class=\"operation\">{}</div></td>{}<td class=\"num\">{}</td></tr>",
        esc(&format!("{}|{}", instance.ownership, instance.avd)),
        if external { "external" } else { "" },
        esc(&instance.avd),
        instance.api.as_deref().map(esc).unwrap_or_else(|| "?".into()),
        operation_cell(instance, now_unix),
        resource_cells(instance, processes),
        instance
            .ram_mb
            .map_or_else(|| "<span class=\"muted\">—</span>".into(), |ram| format!("{ram} MB")),
    )
}

fn card(label: &str, value: &str, note: &str) -> String {
    format!(
        "<div class=\"card\" data-card=\"{}\"><div class=\"label\">{}</div><div class=\"value\">{value}</div><div class=\"note\">{note}</div></div>",
        esc(label),
        esc(label)
    )
}

const STYLE: &str = r#"
:root{color-scheme:light dark;--bg:#f6f7f9;--surface:#fff;--raised:#eef1f4;--border:#d7dde4;--text:#17212b;--muted:#586675;--accent:#155bb5;--good:#17643f;--good-bg:#e5f3eb;--warn:#765000;--warn-bg:#fff3d5;--bad:#a12626;--bad-bg:#fbe9e8;--ext:#5b6470;--ext-bg:#e9edf1;--mono:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace}
@media(prefers-color-scheme:dark){:root:not([data-theme="light"]):not([data-theme="dark"]),:root[data-theme="dark"]{--bg:#11161c;--surface:#171d24;--raised:#202831;--border:#34404c;--text:#e8edf2;--muted:#a4b0bc;--accent:#8dbbff;--good:#79d2a0;--good-bg:#193528;--warn:#f2cb75;--warn-bg:#3b3018;--bad:#ff9d98;--bad-bg:#3e2020;--ext:#c1cbd5;--ext-bg:#29313a}}
:root[data-theme="dark"]{--bg:#11161c;--surface:#171d24;--raised:#202831;--border:#34404c;--text:#e8edf2;--muted:#a4b0bc;--accent:#8dbbff;--good:#79d2a0;--good-bg:#193528;--warn:#f2cb75;--warn-bg:#3b3018;--bad:#ff9d98;--bad-bg:#3e2020;--ext:#c1cbd5;--ext-bg:#29313a}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font:14px/1.45 system-ui,-apple-system,"Segoe UI",sans-serif}a{color:var(--accent);text-underline-offset:3px}a:focus-visible{outline:2px solid var(--accent);outline-offset:3px}
main{max-width:1440px;margin:auto;padding:24px clamp(16px,3vw,40px) 44px}header{display:flex;justify-content:space-between;align-items:flex-end;gap:16px;flex-wrap:wrap;margin-bottom:18px;border-bottom:1px solid var(--border);padding-bottom:14px}
h1{font-size:1.5rem;letter-spacing:-.02em;margin:0}.brand{font:600 .72rem var(--mono);letter-spacing:.1em;color:var(--accent);text-transform:uppercase;margin-bottom:3px}.meta{color:var(--muted);font-size:.78rem;text-align:right}.meta code{font-size:.78rem}
.cards{display:grid;grid-template-columns:repeat(7,minmax(0,1fr));gap:8px;margin-bottom:16px}.card{background:var(--surface);border:1px solid var(--border);border-radius:5px;padding:9px 10px;min-width:0}.label{color:var(--muted);font-size:.7rem;text-transform:uppercase;letter-spacing:.06em;font-weight:600}.value{font:600 1.35rem var(--mono);margin:3px 0;font-variant-numeric:tabular-nums;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}.note{color:var(--muted);font-size:.72rem;line-height:1.35}.bar{height:3px;background:var(--raised);margin-top:7px;overflow:hidden}.bar>i{display:block;height:100%;background:var(--accent)}
.callout{border-radius:4px;padding:8px 11px;margin:0 0 12px;border:1px solid var(--border)}.callout.bad{background:var(--bad-bg);color:var(--bad)}.callout.warn{background:var(--warn-bg);color:var(--warn)}section{background:var(--surface);border:1px solid var(--border);border-radius:5px;overflow:hidden}
.live-error[hidden]{display:none}
.notice-list{display:grid;gap:6px;margin-bottom:12px}.notice-list:empty{display:none}.notice-list .callout{margin:0}.theme-picker{display:inline-flex;align-items:center;gap:5px;margin-left:10px}.theme-picker select{border:1px solid var(--border);border-radius:4px;padding:3px 6px;background:var(--surface);color:var(--text);font:inherit}
.scroll{overflow-x:auto}table{width:100%;border-collapse:collapse;min-width:900px}th{font-size:.69rem;text-transform:uppercase;letter-spacing:.06em;color:var(--muted);text-align:left;background:var(--raised);padding:8px 11px}td{padding:10px 11px;border-top:1px solid var(--border);vertical-align:top}.num{text-align:right;font-family:var(--mono);font-variant-numeric:tabular-nums;white-space:nowrap}th.num{text-align:right}code{font:.85em var(--mono)}.avd{font-weight:600;font-family:var(--mono)}
.tags{display:flex;gap:6px;align-items:center;margin-top:4px;flex-wrap:wrap}.external td{background:color-mix(in srgb,var(--ext-bg) 48%,transparent)}tr.external td:first-child{box-shadow:inset 3px 0 var(--ext)}
.pill{display:inline-block;border:1px solid currentColor;border-radius:3px;padding:1px 5px;font-size:.7rem;font-weight:600;white-space:nowrap}.pill.good{background:var(--good-bg);color:var(--good)}.pill.warn{background:var(--warn-bg);color:var(--warn)}.pill.bad{background:var(--bad-bg);color:var(--bad)}.pill.neutral{background:var(--raised);color:var(--muted)}.pill.ext{background:var(--ext-bg);color:var(--ext)}
.controls{display:flex;gap:6px;flex-wrap:wrap;margin-bottom:4px}.control{min-height:30px;padding:4px 8px;border:1px solid var(--border);border-radius:4px;background:var(--surface);color:var(--text);font:600 .72rem var(--mono);cursor:pointer;text-transform:capitalize}.control:hover:not(:disabled),.control:focus-visible{border-color:var(--accent);color:var(--accent)}.control:disabled{opacity:.45;cursor:not-allowed}.control-reset{color:var(--bad)}
.add-device{display:flex;align-items:center;gap:8px;flex-wrap:wrap;padding:10px 11px;border-bottom:1px solid var(--border)}.add-device input{min-height:30px;padding:4px 8px;border:1px solid var(--border);border-radius:4px;background:var(--surface);color:var(--text);font: .8rem var(--mono)}.add-device button{min-height:30px;padding:4px 8px;border:1px solid var(--accent);border-radius:4px;background:var(--accent);color:white;font-weight:600;cursor:pointer}
.secondary-controls{border-top:1px solid var(--border);padding-top:5px;margin-top:5px}.secondary-controls .control{font-size:.68rem}.operation-results{max-height:150px;overflow:auto;padding:0 10px}.operation-result{padding:6px 0;border-bottom:1px solid var(--border);font-size:.78rem}.operation-result.good{color:var(--good)}.operation-result.bad{color:var(--bad)}dialog{max-width:min(440px,calc(100vw - 32px));border:1px solid var(--border);border-radius:6px;background:var(--surface);color:var(--text);box-shadow:0 18px 60px #0005}dialog::backdrop{background:#0008}dialog .add-device{display:block;padding:0;border:0}dialog .add-device label{display:block;margin:10px 0 4px;font-size:.8rem}dialog .add-device input,dialog .add-device select{display:block;width:100%;min-height:34px}dialog .dialog-actions{display:flex;justify-content:flex-end;gap:8px;margin-top:18px}.dialog-actions button{min-height:34px;padding:5px 12px;border:1px solid var(--border);border-radius:4px;background:var(--surface);color:var(--text);font:600 .8rem system-ui;cursor:pointer}.dialog-actions .confirm{background:var(--bad);border-color:var(--bad);color:white}
.muted{color:var(--muted)}.small{font-size:.75rem}.na{color:var(--warn);border-bottom:1px dotted currentColor;cursor:help;font-size:.8rem}.reasons{margin:4px 0 0;padding-left:16px;color:var(--muted);font-size:.75rem}.empty{padding:24px;text-align:center;color:var(--muted)}footer{color:var(--muted);font-size:.75rem;margin-top:12px}td code{white-space:nowrap}
.inventory{font-size:15px}.inventory .shell{max-width:1480px;padding:24px clamp(16px,3vw,40px) 44px}.inventory .topbar{align-items:center;margin-bottom:20px}.inventory .brand{font:600 .72rem var(--mono);letter-spacing:.1em;text-transform:uppercase}.inventory .metrics{display:grid;grid-template-columns:repeat(5,minmax(0,1fr));gap:8px;margin:12px 0 18px}.inventory .metric{padding:10px 12px}.inventory .metric-label{display:block;color:var(--muted);font-size:.75rem}.inventory .metric-value{display:block;font:600 1.15rem var(--mono);font-variant-numeric:tabular-nums;overflow-wrap:anywhere}.inventory .metric-value.compact{font-size:.9rem}.inventory .metric-value.path-value{font-size:.85rem;overflow-wrap:anywhere}.inventory section{padding:18px;margin:12px 0;overflow:visible}.inventory .section-intro{color:var(--muted);margin:0 0 12px}.inventory .callout{padding:9px 12px;margin:10px 0}.inventory .warn-callout{color:var(--warn);background:var(--warn-bg)}.inventory .bad-callout{color:var(--bad);background:var(--bad-bg)}.inventory .table-wrap{overflow-x:auto;max-width:100%;margin:12px 0}.inventory table{width:100%;min-width:760px;border-collapse:collapse;font-size:.88rem}.inventory caption{text-align:left;padding:5px 0 10px;color:var(--muted)}.inventory th,.inventory td{text-align:left;vertical-align:top;padding:9px 10px;border-bottom:1px solid var(--border)}.inventory th{background:var(--raised);font-size:.74rem;letter-spacing:.03em;color:var(--muted);white-space:nowrap}.inventory .badge{display:inline-flex;align-items:center;gap:5px;border:1px solid var(--border);border-radius:999px;padding:2px 8px;font-size:.76rem;font-weight:600;white-space:normal}.inventory .badge::before{content:"";width:6px;height:6px;flex:none;border-radius:50%;background:currentColor}.inventory .lab-grid{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:8px}.inventory .empty-note{color:var(--muted);padding:8px 0}.inventory .path{display:block;min-width:180px;max-width:380px;overflow-wrap:anywhere;white-space:normal}
@media(max-width:1100px){.cards{grid-template-columns:repeat(4,minmax(0,1fr))}}@media(max-width:640px){main{padding:16px 12px 32px}header{align-items:flex-start;flex-direction:column}.meta{text-align:left}.cards{grid-template-columns:repeat(2,minmax(0,1fr))}.value{font-size:1.15rem}}
@media(prefers-reduced-motion:reduce){*{scroll-behavior:auto!important;transition:none!important;animation:none!important}}
"#;

fn page(title_suffix: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"><title>EmuTrim Fleet{title_suffix}</title><link rel=\"stylesheet\" href=\"/dashboard.css\"></head><body data-csrf=\"{}\"><main>{body}</main><script src=\"/dashboard.js\" defer></script></body></html>",
        esc(csrf_token().unwrap_or(""))
    )
}

const LIVE_SCRIPT: &str = r#"
(() => {
  const savedTheme = localStorage.getItem('emutrim-theme');
  if (!document.querySelector('[data-live-rows]')) {
    if (savedTheme === 'light' || savedTheme === 'dark') document.documentElement.dataset.theme = savedTheme;
    return;
  }
  const interval = 3000;
  const lifecycleTone = {ready: 'good', stopped: 'neutral', failed: 'bad', unknown: 'bad'};
  const esc = (value) => String(value ?? '').replace(/[&<>\"']/g, (char) => ({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;',"'":'&#39;'}[char]));
  const card = (name) => document.querySelector(`[data-card="${name}"] .value`);
  const setCard = (name, value) => { const node = card(name); if (node) node.textContent = value; };
  const ago = (seconds) => seconds < 60 ? `${seconds}s ago` : `${Math.floor(seconds / 60)}m ago`;
  const text = (node, value) => {
    if (node.childElementCount) return;
    if (node.textContent !== value) node.textContent = value;
  };
  const child = (tag, className) => { const node = document.createElement(tag); if (className) node.className = className; return node; };
  const resourceCell = (node, value, own, title, pids) => {
    node.className = `num${value === '—' ? ' muted' : ''}`;
    node.title = title;
    node.replaceChildren();
    if (value === 'unavailable') {
      const unavailable = child('span', 'na'); unavailable.title = title; text(unavailable, value); node.append(unavailable);
    } else if (value === 'not measured') {
      const measured = child('span', 'muted'); text(measured, value); node.append(measured);
    } else {
      text(node, value);
    }
    if (own && pids) { const attribution = child('div', 'muted small'); text(attribution, `PID ${pids}`); node.append(attribution); }
  };
  const rowParts = (row) => {
    const cells = [...row.children];
    const avd = cells[0].querySelector('.avd');
    const tags = cells[0].querySelector('.tags');
    const pill = cells[2].querySelector('.pill');
    return {
      avd, ownership: tags.children[0], api: tags.children[1], serial: cells[1], target: cells[1],
      state: pill, operation: cells[3].querySelector('.operation'), cpu: cells[4], memory: cells[5], ram: cells[6],
      reasons: cells[2].querySelector('.reasons'),
    };
  };
  const makeRow = () => {
    const row = document.createElement('tr');
    const first = child('td'); first.append(child('div', 'avd'), child('div', 'tags'));
    const target = child('td');
    const state = child('td'); state.append(child('span', 'pill'));
    const operation = child('td');
    const controls = child('div', 'controls'); controls.dataset.controls = '';
    const secondary = child('div', 'secondary-controls');
    operation.append(controls, child('div', 'operation'));
    const status = child('div', 'control-status muted small');
    status.dataset.controlStatus = '';
    operation.append(status);
    const remove = child('button', 'control control-remove');
    remove.dataset.operation = 'remove';
    remove.textContent = 'Remove device';
    secondary.append(remove); controls.append(secondary);
    row.append(first, target, state, operation, child('td', 'num'), child('td', 'num'), child('td', 'num'));
    const tags = first.lastChild;
    tags.append(child('span'), child('span', 'muted small'));
    return row;
  };
  const updateRow = (row, instance, usage) => {
    const own = instance.ownership === 'managed';
    const parts = rowParts(row);
    const value = usage || {};
    const cpu = !own ? 'not measured' : instance.process_pids.length === 0 ? '—' : value.cpu_percent == null ? 'unavailable' : `${value.cpu_percent.toFixed(1)}%`;
    const memory = !own ? 'not measured' : instance.process_pids.length === 0 ? '—' : value.resident_bytes == null ? 'unavailable' : `${Math.round(value.resident_bytes / 1048576)} MiB`;
    if (row.className !== (own ? '' : 'external')) row.className = own ? '' : 'external';
    text(parts.avd, instance.avd);
    text(parts.ownership, own ? 'managed' : 'external · read-only');
    if (parts.ownership.className !== `pill ${own ? 'neutral' : 'ext'}`) parts.ownership.className = `pill ${own ? 'neutral' : 'ext'}`;
    text(parts.api, `API ${instance.api || '?'}`);
    parts.target.replaceChildren();
    if (instance.serial) { const serial = child('code'); text(serial, instance.serial); parts.target.append(serial); }
    else { const unavailable = child('span', 'muted'); text(unavailable, '—'); parts.target.append(unavailable); }
    if (instance.console_port != null) { const console = child('div', 'muted small'); text(console, `console ${instance.console_port}`); parts.target.append(console); }
    const stateCell = row.children[2]; stateCell.replaceChildren();
    const lifecycle = instance.lifecycle || 'unknown';
    const state = child('span', `pill ${lifecycleTone[lifecycle] || 'warn'}`); text(state, lifecycle); stateCell.append(state);
    if (instance.observed && instance.observed !== lifecycle) { const observed = child('span', 'muted small'); text(observed, `observed ${instance.observed}`); stateCell.append(observed); }
    if (instance.pending_reset) { const reset = child('span', 'pill warn'); text(reset, 'reset pending'); stateCell.append(reset); }
    if (instance.reasons?.length && !( !own && instance.reasons.length === 1)) {
      const list = child('ul', 'reasons');
      instance.reasons.filter((reason) => reason !== 'external AVDs are read-only').forEach((reason) => { const item = child('li'); text(item, reason); list.append(item); });
      if (list.children.length) stateCell.append(list);
    }
    const status = row.querySelector('[data-control-status]');
    if (!instance.active_operation && row.dataset.operationUnavailable) {
      status.textContent = 'operation result unavailable';
    }
    const controls = row.querySelector('[data-controls]');
    if (!own) {
      controls?.remove();
      row.querySelector('[data-control-status]')?.remove();
    } else if (controls) {
      ['start', 'stop', 'restart'].forEach((operation) => {
        const availability = (instance.operations || []).find((item) => item.operation === operation);
        let button = controls.querySelector(`[data-operation="${operation}"]`);
        if (!button) {
          button = child('button', `control control-${operation}`);
          button.dataset.operation = operation;
          button.textContent = operation === 'reset' ? 'Reset data' : operation;
          controls.insertBefore(button, controls.querySelector('.secondary-controls'));
        }
        button.dataset.avd = instance.avd;
        button.disabled = !availability || !availability.available || Boolean(row.dataset.pending);
        button.title = availability?.reason || '';
      });
      const secondary = controls.querySelector('.secondary-controls');
      let reset = controls.querySelector('[data-operation="reset"]');
      if (!reset) { reset = child('button', 'control control-reset'); reset.dataset.operation = 'reset'; reset.textContent = 'Reset data'; secondary.append(reset); }
      reset.dataset.avd = instance.avd;
      const resetAvailability = (instance.operations || []).find((item) => item.operation === 'reset');
      reset.disabled = !resetAvailability || !resetAvailability.available || Boolean(row.dataset.pending);
      reset.title = resetAvailability?.reason || '';
      let remove = controls.querySelector('[data-operation="remove"]');
      if (!remove) {
        remove = child('button', 'control control-remove');
        remove.dataset.operation = 'remove';
        remove.textContent = 'Remove device';
        secondary.append(remove);
      }
      remove.dataset.avd = instance.avd;
      const clearAvailability = (instance.operations || []).find((item) => item.operation === 'clear');
      remove.disabled = !clearAvailability || !clearAvailability.available || Boolean(row.dataset.pending);
      remove.title = clearAvailability?.reason || '';
    }
    if (row.dataset.pending) {
      status.textContent = 'operation in progress…';
    }
    if (row.dataset.operationUnavailable && !row.dataset.pending) {
      status.textContent = 'operation result unavailable';
    }
    parts.operation.textContent = instance.active_operation
      ? 'operation in progress…'
      : instance.last_operation
        ? `${instance.last_operation.operation} ${instance.last_operation.result}${instance.last_operation.finished_unix ? ` · ${ago(Math.max(0, Math.floor(Date.now()/1000)-instance.last_operation.finished_unix))}` : ''}`
        : '—';
    const pids = instance.process_pids?.length ? ` · PID ${instance.process_pids.join(', ')}` : '';
    const memoryTitle = own && value.unavailable ? value.unavailable.join?.('; ') || value.unavailable : own ? `Managed process memory${pids}` : 'External AVD resources are not inspected';
    const cpuTitle = own && value.unavailable ? value.unavailable.join?.('; ') || value.unavailable : own ? `Managed process CPU${pids}` : 'External AVD resources are not inspected';
    resourceCell(parts.cpu, cpu, own, cpuTitle, '');
    resourceCell(parts.memory, memory, own, memoryTitle, instance.process_pids?.join(', ') || '');
    text(parts.ram, instance.ram_mb == null ? '—' : `${instance.ram_mb} MB`);
  };
  const update = (data) => {
    if (data.error) data.error = String(data.error);
    const counts = data.counts || {};
    setCard('Running', counts.running ?? 'unavailable');
    const runningNote = document.querySelector('[data-card="Running"] .note'); if (runningNote) runningNote.textContent = counts.managed == null ? 'managed count unavailable' : `of ${counts.managed} managed`;
    setCard('Transitioning', counts.transitioning ?? 'unavailable');
    setCard('Stopped', counts.stopped ?? 'unavailable');
    const stoppedNote = document.querySelector('[data-card="Stopped"] .note'); if (stoppedNote) stoppedNote.textContent = counts.attention == null ? 'attention count unavailable' : `${counts.attention} need attention`;
    setCard('External', counts.external ?? 'unavailable');
    const externalNote = document.querySelector('[data-card="External"] .note'); if (externalNote) externalNote.textContent = counts.external_running == null ? 'read-only · running count unavailable' : `${counts.external_running} running · read-only`;
    const limit = data.fleet?.limit;
    setCard('Concurrency', limit ? `${limit.in_use}/${limit.effective}` : 'unavailable');
    const limitNote = document.querySelector('[data-card="Concurrency"] .note'); if (limitNote) limitNote.textContent = limit ? `${limit.effective ? Math.min(100, Math.floor(limit.in_use * 100 / limit.effective)) : 0}% of limit · ceiling ${limit.ceiling}` : 'instance limit unavailable';
    const usage = data.fleet_usage || {};
    setCard('Fleet CPU', usage.cpu_percent == null ? 'unavailable' : `${usage.cpu_percent.toFixed(1)}%`);
    setCard('Host memory', usage.resident_bytes == null ? 'unavailable' : `${Math.round(usage.resident_bytes / 1048576)} MiB`);
    const cpuNote = document.querySelector('[data-card="Fleet CPU"] .note'); if (cpuNote) cpuNote.textContent = data.logical_cores == null ? '100% = one core' : `100% = one core · host ${data.logical_cores} cores`;
    const memoryNote = document.querySelector('[data-card="Host memory"] .note'); if (memoryNote) memoryNote.textContent = usage.processes == null ? 'resident · process count unavailable' : `resident · ${usage.processes} managed processes`;
    const notices = document.querySelector('[data-live-notices]');
    if (notices) {
      notices.replaceChildren();
      const notice = (kind, title, detail) => { const item = child('p', `callout ${kind}`); const strong = child('strong'); text(strong, `${title} `); item.append(strong); item.append(document.createTextNode(detail)); notices.append(item); };
      if (data.error) notice('bad', 'Fleet status unavailable.', data.error);
      if (data.fleet && !data.fleet.adb_available) notice('bad', 'ADB unavailable.', 'Instance states that need ADB are reported unknown.');
      (data.fleet?.errors || []).forEach((error) => notice('bad', 'Incomplete observation.', error));
      if (data.stale) notice('warn', 'Stale observation.', `Collected ${Math.floor(data.age_ms / 1000)}s ago; values may no longer be current.`);
    }
    if (data.error || !data.fleet) document.querySelector('[data-live-rows]')?.replaceChildren();
    const rows = document.querySelector('[data-live-rows]');
    if (rows && data.fleet) {
      const existing = new Map([...rows.children].map((row) => [row.dataset.instanceKey, row]));
      const fragment = document.createDocumentFragment();
      data.fleet.instances.forEach((instance) => {
      const key = `${instance.ownership}|${instance.avd}`;
      const item = (data.instance_usage || []).find((candidate) => `${candidate.ownership}|${candidate.avd}` === key);
      const row = existing.get(key) || makeRow();
      row.dataset.instanceKey = key;
      updateRow(row, instance, item && item.usage);
      fragment.append(row);
    });
      if (!data.fleet.instances.length) { const empty = child('tr'); const cell = child('td', 'empty'); cell.setAttribute('colspan', '7'); text(cell, 'No managed or external AVDs found.'); empty.append(cell); fragment.append(empty); }
      rows.replaceChildren(fragment);
    }
    const meta = document.querySelector('[data-live-meta]');
    if (meta && data.collected_unix != null) meta.textContent = `Observed ${new Date(data.collected_unix * 1000).toISOString().slice(11, 19)} UTC (${ago(Math.floor(data.age_ms / 1000))}) · collection ${data.collection_ms} ms`;
    const error = document.querySelector('[data-live-error]');
    if (error) { error.hidden = true; error.textContent = ''; }
    document.body.classList.toggle('stale', Boolean(data.stale));
  };
  const pendingOperations = new Map();
  const operationResults = document.querySelector('[data-operation-results]');
  const showOperationResult = (entry, message, bad = false) => {
    if (!operationResults) return;
    while (operationResults.children.length >= 20) operationResults.children[operationResults.children.length - 1].remove();
    const item = child('div', `operation-result ${bad ? 'bad' : 'good'}`);
    item.textContent = `${entry.operation} ${entry.avd} · ${new Date().toLocaleTimeString()}: ${message}`;
    operationResults.prepend(item);
  };
  const settleOperation = (operationId, result) => {
    const entry = pendingOperations.get(operationId);
    const terminal = result && ['succeeded', 'failed', 'unavailable'].includes(result.state);
    if (!entry || !terminal) return;
    pendingOperations.delete(operationId);
    const row = entry.row && entry.row.isConnected ? entry.row : null;
    if (row && row.dataset.operationId === operationId) {
      delete row.dataset.pending;
      delete row.dataset.operationId;
      if (result.state === 'unavailable') row.dataset.operationUnavailable = '1';
      const status = row.querySelector('[data-control-status]');
      if (status) status.textContent = result.state === 'succeeded' ? 'operation succeeded' : result.state === 'unavailable' ? 'operation result unavailable' : (result.error || 'operation failed');
      const addStatus = row.querySelector('[data-add-status]');
      if (addStatus) addStatus.textContent = result.state === 'succeeded' ? 'Device added.' : result.state === 'unavailable' ? 'Add result unavailable.' : (result.error || 'Add failed');
      row.querySelector('input')?.removeAttribute('disabled');
      row.querySelector('button[type="submit"]')?.removeAttribute('disabled');
    }
    showOperationResult(entry, result.state === 'succeeded' ? 'succeeded' : result.state === 'unavailable' ? 'result unavailable' : (result.error || 'failed'), result.state !== 'succeeded');
  };
  let refreshInFlight = false;
  let refreshQueued = false;
  let refreshTimer = null;
  let refreshSequence = 0;
  const settlePending = () => Promise.all([...pendingOperations].map(([operationId]) => {
    return fetch(`/api/operations/${encodeURIComponent(operationId)}`, {cache: 'no-store'})
      .then((response) => {
        if (response.status === 404) return {state: 'unavailable'};
        if (!response.ok) throw new Error('operation result unavailable');
        return response.json();
      })
      .then((result) => {
        settleOperation(operationId, result);
      }).catch(() => {});
  }));
  const scheduleRefresh = () => {
    if (refreshTimer !== null) window.clearTimeout(refreshTimer);
    refreshTimer = window.setTimeout(() => { refreshTimer = null; refresh(); }, interval);
  };
  const refresh = () => {
    if (refreshTimer !== null) { window.clearTimeout(refreshTimer); refreshTimer = null; }
    if (refreshInFlight) { refreshQueued = true; return; }
    refreshInFlight = true;
    const sequence = ++refreshSequence;
    fetch('/api/fleet', { cache: 'no-store' })
    .then((response) => response.ok ? response.json() : Promise.reject(new Error('collection unavailable')))
    .then((data) => { if (sequence === refreshSequence) update(data); return settlePending(); })
    .catch(() => {
      const error = document.querySelector('[data-live-error]');
      if (error) { error.hidden = false; error.textContent = 'Live update failed; showing the last collected values.'; }
      document.body.classList.add('stale');
    })
    .finally(() => {
      refreshInFlight = false;
      if (refreshQueued) { refreshQueued = false; refresh(); }
      else scheduleRefresh();
    });
  };
  const imageSelect = document.querySelector('[data-add-device] select');
  if (imageSelect) fetch('/api/managed/images', {cache: 'no-store'}).then((response) => response.ok ? response.json() : Promise.reject(new Error('installed image list unavailable'))).then((data) => {
    (data.images || []).forEach((image) => { const option = document.createElement('option'); option.value = image.name; option.textContent = image.installed ? image.name : `${image.name} (not installed)`; option.disabled = !image.installed; imageSelect.append(option); });
    imageSelect.disabled = !(data.images || []).some((image) => image.installed);
  }).catch(() => { imageSelect.disabled = true; });
  const addOpen = document.querySelector('[data-add-open]');
  const addDialog = document.querySelector('[data-add-dialog]');
  if (addOpen && addDialog) {
    addOpen.addEventListener('click', () => { addDialog.showModal(); addDialog.querySelector('input')?.focus(); });
    addDialog.querySelector('[data-add-cancel]')?.addEventListener('click', () => addDialog.close('cancel'));
    addDialog.addEventListener('close', () => { if (addDialog.returnValue !== 'submit') addOpen.focus(); });
  }
  const theme = document.querySelector('select[data-theme]');
  if (theme) {
    const saved = localStorage.getItem('emutrim-theme');
    if (['system', 'light', 'dark'].includes(saved)) theme.value = saved;
    if (theme.value !== 'system') document.documentElement.dataset.theme = theme.value;
    theme.addEventListener('change', () => {
      if (theme.value === 'system') { delete document.documentElement.dataset.theme; localStorage.removeItem('emutrim-theme'); }
      else { document.documentElement.dataset.theme = theme.value; localStorage.setItem('emutrim-theme', theme.value); }
    });
  }
  const dialog = document.querySelector('[data-confirm-dialog]');
  const dialogText = document.querySelector('[data-confirm-text]');
  let confirmedAction = null;
  const finishDialog = (confirmed) => {
    if (!confirmedAction) return;
    const {button, row, operation} = confirmedAction;
    confirmedAction = null;
    if (confirmed) runOperation(button, row, operation, true);
    else window.setTimeout(() => {
      const target = [...document.querySelectorAll('[data-operation]')].find((control) => control.dataset.operation === operation && control.dataset.avd === button.dataset.avd);
      (target || button).focus();
    }, 0);
  };
  if (dialog) {
    dialog.addEventListener('close', () => finishDialog(dialog.returnValue === 'confirm'));
    dialog.addEventListener('cancel', (event) => { event.preventDefault(); dialog.close('cancel'); finishDialog(false); });
    dialog.querySelector('[data-dialog-cancel]')?.addEventListener('click', () => { dialog.close('cancel'); finishDialog(false); });
    dialog.querySelector('[data-dialog-confirm]')?.addEventListener('click', () => { dialog.close('confirm'); finishDialog(true); });
  }
  const runOperation = (button, row, operation, destructive) => {
    row ||= {dataset: {}, querySelectorAll: () => [], querySelector: () => null, isConnected: false};
    row.dataset.pending = '1';
    delete row.dataset.operationUnavailable;
    row.querySelectorAll('button').forEach((control) => { control.disabled = true; });
    const status = row.querySelector('[data-control-status]');
    if (status) status.textContent = `${operation} requested…`;
    fetch(`/api/instances/${encodeURIComponent(button.dataset.avd)}/operations`, {
      method: 'POST', headers: {'Content-Type':'application/json', 'X-CSRF-Token': document.body.dataset.csrf},
      body: JSON.stringify({operation, confirm: destructive})
    }).then(async (response) => {
      const data = await response.json();
      if (!response.ok) throw new Error(data.error || 'operation rejected');
      row.dataset.operationId = data.operation_id;
      pendingOperations.set(data.operation_id, {row, avd: button.dataset.avd, operation});
      if (status) status.textContent = `${operation} started; progress is shown in the row.`;
      refresh();
    }).catch((error) => { delete row.dataset.pending; if (status) status.textContent = error.message; });
  };
  refresh();
  document.addEventListener('click', (event) => {
    const button = event.target.closest('[data-operation]');
    if (!button || button.disabled) return;
    const row = button.closest('tr');
    const operation = button.dataset.operation;
    const destructive = operation === 'reset' || operation === 'remove';
    if (destructive) {
      confirmedAction = {button, row, operation};
      dialogText.textContent = operation === 'remove'
        ? `Remove ${button.dataset.avd}? This permanently deletes its managed AVD data.`
        : `Reset data for ${button.dataset.avd}? This permanently wipes guest data.`;
      dialog.returnValue = 'cancel'; dialog.showModal(); dialog.querySelector('[data-dialog-cancel]')?.focus(); return;
    }
    runOperation(button, row, operation, false);
  });
  document.addEventListener('submit', (event) => {
    const form = event.target.closest('[data-add-device]');
    if (!form) return;
    event.preventDefault();
    if (addDialog?.open) addDialog.close('submit');
    const input = form.querySelector('input');
    const image = form.querySelector('select');
    const submit = form.querySelector('button[type="submit"]');
    const status = form.querySelector('[data-add-status]');
    const name = input.value.trim();
    if (!name) { status.textContent = 'Enter a managed AVD name.'; return; }
    input.disabled = true;
    submit.disabled = true;
    status.textContent = 'Add requested…';
    fetch('/api/managed/avds', { method: 'POST', headers: {'Content-Type':'application/json', 'X-CSRF-Token': document.body.dataset.csrf}, body: JSON.stringify({name, image: image.value || undefined}) })
      .then(async (response) => { const data = await response.json(); if (!response.ok) throw new Error(data.error || 'add rejected'); form.dataset.operationId = data.operation_id; pendingOperations.set(data.operation_id, {row: form, avd: name, operation: 'add'}); status.textContent = 'Add started; waiting for setup result…'; input.value = ''; })
      .catch((error) => { delete form.dataset.operationId; input.disabled = false; submit.disabled = false; status.textContent = error.message; refresh(); });
  });
})();
"#;

fn render(snapshot: Option<&Snapshot>, now: Instant, now_unix: u64) -> String {
    let Some(snapshot) = snapshot else {
        let header = "<header><div><div class=\"brand\">EmuTrim</div><h1>Fleet</h1></div><div class=\"meta\">Loopback · managed controls · external AVDs read-only · <a href=\"/inventory\">Inventory</a> · <a href=\"/api/fleet\">JSON</a><br><span data-live-meta>Collecting first observation…</span></div></header>";
        let notices = "<p class=\"callout warn\">Collecting the first observation…</p>";
        let cards = [
            "Running",
            "Transitioning",
            "Stopped",
            "External",
            "Concurrency",
            "Fleet CPU",
            "Host memory",
        ]
        .iter()
        .map(|name| card(name, "unavailable", "waiting for first observation"))
        .collect::<String>();
        return page(
            "",
            &dashboard_shell(
                header,
                notices,
                &cards,
                "<tr><td class=\"empty\" colspan=\"7\">Collecting the first observation…</td></tr>",
            ),
        );
    };
    let age = now.saturating_duration_since(snapshot.collected_at);
    let mut notices = String::new();
    if age > STALE_AFTER {
        notices.push_str(&format!(
            "<p class=\"callout warn\"><strong>Stale observation.</strong> Collected {}s ago; collection may be stuck. Values below may no longer be current.</p>",
            age.as_secs()
        ));
    }
    let header = format!(
        "<header><div><div class=\"brand\">EmuTrim</div><h1>Fleet</h1></div><div class=\"meta\">Loopback · managed controls · external AVDs read-only · <a href=\"/inventory\">Inventory</a> · <a href=\"/api/fleet\">JSON</a><br><span data-live-meta>Observed {} ({}s ago) · collection {} ms</span></div></header>",
        clock(snapshot.collected_unix),
        age.as_secs(),
        snapshot.collection_ms
    );
    let fleet = match &snapshot.fleet {
        Ok(fleet) => fleet,
        Err(error) => {
            notices.push_str(&format!(
                "<p class=\"callout bad\"><strong>Fleet status unavailable.</strong> {}</p>",
                esc(error)
            ));
            let cards = [
                "Running",
                "Transitioning",
                "Stopped",
                "External",
                "Concurrency",
                "Fleet CPU",
                "Host memory",
            ]
            .iter()
            .map(|name| card(name, "unavailable", "fleet status unavailable"))
            .collect::<String>();
            return page(
                " · error",
                &dashboard_shell(
                    &header,
                    &notices,
                    &cards,
                    "<tr><td class=\"empty\" colspan=\"7\">Fleet status unavailable.</td></tr>",
                ),
            );
        }
    };
    for error in &fleet.errors {
        notices.push_str(&format!(
            "<p class=\"callout bad\"><strong>Incomplete observation.</strong> {}</p>",
            esc(error)
        ));
    }
    if !fleet.adb_available {
        notices.push_str("<p class=\"callout bad\"><strong>ADB unavailable.</strong> Instance states that need ADB are reported unknown.</p>");
    }
    let counts = counts(fleet);
    let usage = fleet_usage(fleet, &snapshot.processes);
    let limit = match &fleet.limit {
        Some(limit) => {
            let percent = (limit.in_use * 100)
                .checked_div(limit.effective)
                .unwrap_or(0)
                .min(100);
            card(
                "Concurrency",
                &format!("{}/{}", limit.in_use, limit.effective),
                &format!("{percent}% of limit · ceiling {}", limit.ceiling),
            )
        }
        None => card(
            "Concurrency",
            &unavailable(&["instance limit unreadable".into()]),
            "see errors",
        ),
    };
    let cores = snapshot
        .logical_cores
        .map(|cores| format!("100% = one core · host {cores} cores"))
        .unwrap_or_else(|| "100% = one core".into());
    let cpu = usage.cpu_percent.map_or_else(
        || unavailable(&usage.unavailable),
        |cpu| format!("{cpu:.1}%"),
    );
    let memory = usage
        .resident_bytes
        .map_or_else(|| unavailable(&usage.unavailable), bytes);
    let cards = [
        card(
            "Running",
            &counts.running.to_string(),
            &format!("of {} managed", counts.managed),
        ),
        card(
            "Transitioning",
            &counts.transitioning.to_string(),
            "starting · booting · stopping · resetting",
        ),
        card(
            "Stopped",
            &counts.stopped.to_string(),
            &format!("{} need attention", counts.attention),
        ),
        card(
            "External",
            &counts.external.to_string(),
            &format!("{} running · read-only", counts.external_running),
        ),
        limit,
        card("Fleet CPU", &cpu, &esc(&cores)),
        card(
            "Host memory",
            &memory,
            &format!("resident · {} managed processes", usage.processes),
        ),
    ]
    .concat();
    let rows = fleet
        .instances
        .iter()
        .map(|instance| instance_row(instance, &snapshot.processes, now_unix))
        .collect::<String>();
    let rows = if rows.is_empty() {
        "<tr><td class=\"empty\" colspan=\"7\">No managed or external AVDs found.</td></tr>"
            .to_owned()
    } else {
        rows
    };
    page("", &dashboard_shell(&header, &notices, &cards, &rows))
}

fn dashboard_shell(header: &str, notices: &str, cards: &str, rows: &str) -> String {
    let add_form = "<button class=\"control\" type=\"button\" data-add-open>Add managed device</button><dialog data-add-dialog aria-labelledby=\"add-title\"><form class=\"add-device\" data-add-device><h2 id=\"add-title\">Add managed device</h2><p class=\"muted small\">Choose an installed compatible image. Provisioning prerequisites must already be installed; this form does not download SDK components or accept licenses.</p><label for=\"add-device-name\">Device name</label><input id=\"add-device-name\" name=\"name\" autocomplete=\"off\" maxlength=64 pattern=\"[A-Za-z0-9._-]+\" required><label for=\"add-device-image\">System image</label><select id=\"add-device-image\" aria-label=\"Installed system image\"><option value=\"\">Installed default image</option></select><div class=\"dialog-actions\"><button type=\"button\" data-add-cancel>Cancel</button><button type=\"submit\">Add device</button></div><span data-add-status class=\"muted small\" aria-live=\"polite\"></span></form></dialog>";
    let table = format!("<div class=\"fleet-actions\">{add_form}<label class=\"theme-picker\">Appearance <select data-theme aria-label=\"Appearance\"><option value=\"system\">System</option><option value=\"light\">Light</option><option value=\"dark\">Dark</option></select></label></div><div class=\"operation-results\" data-operation-results aria-live=\"polite\"></div><div class=\"scroll\"><table><thead><tr><th>AVD</th><th>Target</th><th>Lifecycle</th><th>Operation</th><th class=\"num\">CPU</th><th class=\"num\">Host memory</th><th class=\"num\">Guest RAM</th></tr></thead><tbody data-live-rows>{rows}</tbody></table></div><dialog data-confirm-dialog aria-labelledby=\"confirm-title\"><h2 id=\"confirm-title\">Confirm destructive action</h2><p data-confirm-text></p><div class=\"dialog-actions\"><button type=\"button\" data-dialog-cancel autofocus>Cancel</button><button type=\"button\" class=\"confirm\" data-dialog-confirm>Confirm</button></div></dialog>");
    format!("{header}<p class=\"callout warn live-error\" data-live-error hidden></p><div class=\"notice-list\" data-live-notices>{notices}</div><div class=\"cards\">{cards}</div><section>{table}</section><footer>CPU: share of one logical core over the last sampling interval ({}s); host memory: resident memory of the managed Emulator processes, not configured guest RAM. Shared helpers without an AVD (for example netsimd) are not attributed. Live values poll every {REFRESH_SECONDS}s.</footer>", COLLECT_INTERVAL.as_secs())
}

fn respond(
    mut stream: TcpStream,
    snapshot: Option<&Snapshot>,
    inventory: &dyn Fn() -> crate::commands::devices::Inventory,
    operations: &Operations,
    jobs: &JobSender,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut request = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    let mut complete = false;
    while request.len() < 2048 {
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        if stream.read(&mut byte)? == 0 {
            break;
        }
        request.push(byte[0]);
        if request.ends_with(b"\r\n\r\n") {
            complete = true;
            break;
        }
    }
    let header_text = std::str::from_utf8(&request).unwrap_or("");
    let mut content_lengths = Vec::new();
    let mut hosts = Vec::new();
    let mut origins = Vec::new();
    let mut csrf_tokens = Vec::new();
    let mut malformed_content_length = false;
    let mut transfer_encoding = false;
    let mut content_type = None;
    for header in header_text.lines().skip(1) {
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                match value.trim().parse::<usize>() {
                    Ok(length) => content_lengths.push(length),
                    Err(_) => malformed_content_length = true,
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                transfer_encoding = true;
            } else if name.eq_ignore_ascii_case("content-type") {
                content_type = Some(value.trim());
            } else if name.eq_ignore_ascii_case("host") {
                hosts.push(value.trim());
            } else if name.eq_ignore_ascii_case("origin") {
                origins.push(value.trim());
            } else if name.eq_ignore_ascii_case("x-csrf-token") {
                csrf_tokens.push(value.trim());
            }
        }
    }
    let framing_error = content_lengths.len() > 1
        && content_lengths.windows(2).any(|pair| pair[0] != pair[1])
        || transfer_encoding
        || malformed_content_length
        || hosts.len() != 1
        || origins.len() > 1
        || csrf_tokens.len() > 1;
    let content_length = content_lengths.first().copied().unwrap_or(0);
    let body_too_large = content_length > 16 * 1024;
    let request_line = header_text.lines().next().unwrap_or("");
    let mut request_parts = request_line.split_whitespace();
    let request_method = request_parts.next().unwrap_or("");
    let request_path = request_parts.next().unwrap_or("");
    let request_host = hosts.first().copied().unwrap_or("");
    let request_origin = origins.first().copied().unwrap_or("");
    let request_csrf = csrf_tokens.first().copied();
    let request_mutation = (request_path.starts_with("/api/instances/")
        && request_path.ends_with("/operations"))
        || request_path == "/api/managed/avds";
    let csrf_valid = csrf_token().is_some_and(|token| request_csrf == Some(token));
    let body_authorized = matches!(
        request_host,
        "127.0.0.1" | "127.0.0.1:8765" | "localhost" | "localhost:8765"
    ) && (request_method == "GET"
        || !request_mutation
        || ((request_origin == "http://127.0.0.1:8765"
            && matches!(request_host, "127.0.0.1" | "127.0.0.1:8765"))
            || (request_origin == "http://localhost:8765"
                && matches!(request_host, "localhost" | "localhost:8765")))
            && csrf_valid);
    let header_end = request
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
        .unwrap_or(request.len());
    let header_valid = !framing_error && !body_too_large && body_authorized;
    let mut body = if header_valid {
        request[header_end..].to_vec()
    } else {
        Vec::new()
    };
    while header_valid && body.len() < content_length && body.len() < 16 * 1024 {
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        let remaining = (content_length - body.len()).min(16 * 1024 - body.len());
        let mut chunk = vec![0; remaining];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    let body_truncated = header_valid && body.len() < content_length;
    let text = header_text;
    let line = text.lines().next().unwrap_or("");
    let host = text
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
    let plain = "text/plain; charset=utf-8";
    let origin = origins.first().copied().unwrap_or("");
    let valid_host = matches!(
        host,
        "127.0.0.1" | "127.0.0.1:8765" | "localhost" | "localhost:8765"
    );
    let mutation_path = (path.starts_with("/api/instances/") && path.ends_with("/operations"))
        || path == "/api/managed/avds";
    let secure_headers = valid_host
        && (method == "GET"
            || !mutation_path
            || (((origin == "http://127.0.0.1:8765"
                && matches!(host, "127.0.0.1" | "127.0.0.1:8765"))
                || (origin == "http://localhost:8765"
                    && matches!(host, "localhost" | "localhost:8765")))
                && csrf_valid));
    let (status, content_type, body) = if !complete || !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        ("400 Bad Request", plain, "Bad request".to_owned())
    } else if framing_error {
        (
            "400 Bad Request",
            plain,
            "Invalid request framing".to_owned(),
        )
    } else if body_too_large {
        (
            "413 Payload Too Large",
            plain,
            "Request body too large".to_owned(),
        )
    } else if body_truncated {
        (
            "400 Bad Request",
            plain,
            "Truncated request body".to_owned(),
        )
    } else if method != "GET" && method != "POST" {
        (
            "405 Method Not Allowed",
            plain,
            "Method not allowed".to_owned(),
        )
    } else if !secure_headers {
        ("403 Forbidden", plain, "Forbidden".to_owned())
    } else {
        match (method, path) {
            ("GET", operation_path) if operation_path.starts_with("/api/operations/") => {
                let id = operation_path
                    .strip_prefix("/api/operations/")
                    .unwrap_or("");
                let result = operations
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .results
                    .get(id)
                    .cloned();
                match result {
                    Some(result) => {
                        let state = match result.state {
                            OperationState::Accepted => "accepted",
                            OperationState::Running => "running",
                            OperationState::Succeeded => "succeeded",
                            OperationState::Failed => "failed",
                        };
                        (
                            "200 OK",
                            "application/json",
                            format!(
                                "{{\"operation_id\":{},\"avd\":{},\"state\":{},\"error\":{}}}",
                                serde_json::to_string(id).unwrap(),
                                serde_json::to_string(&result.avd).unwrap(),
                                serde_json::to_string(state).unwrap(),
                                serde_json::to_string(&result.error).unwrap()
                            ),
                        )
                    }
                    None => (
                        "404 Not Found",
                        "application/json",
                        "{\"error\":\"unknown operation\"}".into(),
                    ),
                }
            }
            ("GET", "/") => (
                "200 OK",
                "text/html; charset=utf-8",
                render(snapshot, Instant::now(), unix_now()),
            ),
            ("GET", "/dashboard.css") => ("200 OK", "text/css; charset=utf-8", STYLE.to_owned()),
            ("GET", "/dashboard.js") => (
                "200 OK",
                "application/javascript; charset=utf-8",
                LIVE_SCRIPT.to_owned(),
            ),
            ("GET", "/api/fleet") => match snapshot {
                Some(snapshot) => (
                    "200 OK",
                    "application/json",
                    api_json(snapshot, Instant::now()),
                ),
                None => (
                    "503 Service Unavailable",
                    "application/json",
                    "{\"error\":\"collecting the first observation\"}".to_owned(),
                ),
            },
            ("GET", "/api/managed/images") => ("200 OK", "application/json", installed_images()),
            ("GET", "/inventory") => (
                "200 OK",
                "text/html; charset=utf-8",
                inventory_page(&inventory()),
            ),
            ("POST", operation_path)
                if operation_path.starts_with("/api/instances/")
                    && operation_path.ends_with("/operations") =>
            {
                if !secure_headers || content_type != Some("application/json") {
                    (
                        "403 Forbidden",
                        "application/json",
                        "{\"error\":\"cross-origin or invalid CSRF token\"}".into(),
                    )
                } else {
                    let name = operation_path
                        .strip_prefix("/api/instances/")
                        .and_then(|path| path.strip_suffix("/operations"))
                        .and_then(decode_path_segment)
                        .unwrap_or_default();
                    let payload: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_default();
                    let operation = payload
                        .get("operation")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let confirmed = payload
                        .get("confirm")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    if name.is_empty()
                        || name.contains('/')
                        || name.contains('\\')
                        || name.contains("..")
                        || name.chars().any(char::is_control)
                    {
                        (
                            "400 Bad Request",
                            "application/json",
                            "{\"error\":\"invalid managed AVD name\"}".into(),
                        )
                    } else if matches!(operation, "reset" | "remove") && !confirmed {
                        (
                            "400 Bad Request",
                            "application/json",
                            "{\"error\":\"destructive operation requires confirmation\"}".into(),
                        )
                    } else if !matches!(
                        operation,
                        "start" | "stop" | "restart" | "reset" | "remove"
                    ) {
                        (
                            "400 Bad Request",
                            "application/json",
                            "{\"error\":\"unsupported operation\"}".into(),
                        )
                    } else {
                        let name = name.to_owned();
                        let operation = operation.to_owned();
                        let control = match operation.as_str() {
                            "start" => Some(control::Control::Start),
                            "stop" => Some(control::Control::Stop),
                            "restart" => Some(control::Control::Restart),
                            "reset" => Some(control::Control::Reset),
                            "remove" => Some(control::Control::Clear),
                            _ => None,
                        };
                        let control = match control {
                            Some(control) => control,
                            None => unreachable!(),
                        };
                        match control::authorize_operation(&name, control) {
                            Err(error) => (
                                "403 Forbidden",
                                "application/json",
                                format!(
                                    "{{\"error\":{}}}",
                                    serde_json::to_string(&error.message)
                                        .unwrap_or_else(|_| "\"operation rejected\"".into())
                                ),
                            ),
                            Ok(()) => {
                                let admission = operations
                                    .lock()
                                    .unwrap_or_else(|poison| poison.into_inner())
                                    .admit(name.clone());
                                match admission {
                                    Err(error) => return_json("409 Conflict", error),
                                    Ok(id) => {
                                        let job = OperationJob {
                                            id: id.clone(),
                                            avd: name,
                                            operation,
                                            image: None,
                                            manager: Arc::clone(operations),
                                        };
                                        if let Err(error) = jobs.try_send(job) {
                                            operations
                                                .lock()
                                                .unwrap_or_else(|poison| poison.into_inner())
                                                .finish(
                                                    &id,
                                                    OperationState::Failed,
                                                    Some(match error {
                                                        mpsc::TrySendError::Full(_) => {
                                                            "dashboard operation capacity reached"
                                                                .into()
                                                        }
                                                        mpsc::TrySendError::Disconnected(_) => {
                                                            "operation workers unavailable".into()
                                                        }
                                                    }),
                                                );
                                            return_json(
                                                "503 Service Unavailable",
                                                "operation worker unavailable",
                                            )
                                        } else {
                                            (
                                                "202 Accepted",
                                                "application/json",
                                                format!(
                                                    "{{\"accepted\":true,\"operation_id\":{}}}",
                                                    serde_json::to_string(&id).unwrap()
                                                ),
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            ("POST", "/api/managed/avds") => {
                if content_type != Some("application/json") {
                    return_json("403 Forbidden", "cross-origin or invalid CSRF token")
                } else {
                    let payload: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_default();
                    let name = payload
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    if name.is_empty()
                        || name.contains('/')
                        || name.contains('\\')
                        || name.contains("..")
                        || name.chars().any(char::is_control)
                    {
                        (
                            "400 Bad Request",
                            "application/json",
                            "{\"error\":\"invalid managed AVD name\"}".into(),
                        )
                    } else {
                        let name = name.to_owned();
                        let admission = {
                            let mut manager = operations
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner());
                            manager.admit(name.clone())
                        };
                        match admission {
                            Err(error) => return_json("409 Conflict", error),
                            Ok(id) => {
                                let job = OperationJob {
                                    id: id.clone(),
                                    avd: name,
                                    operation: "add".into(),
                                    image: payload
                                        .get("image")
                                        .and_then(serde_json::Value::as_str)
                                        .map(str::to_owned),
                                    manager: Arc::clone(operations),
                                };
                                if jobs.try_send(job).is_err() {
                                    operations
                                        .lock()
                                        .unwrap_or_else(|poison| poison.into_inner())
                                        .finish(
                                            &id,
                                            OperationState::Failed,
                                            Some("operation worker unavailable".into()),
                                        );
                                    return_json(
                                        "503 Service Unavailable",
                                        "operation worker unavailable",
                                    )
                                } else {
                                    (
                                        "202 Accepted",
                                        "application/json",
                                        format!(
                                            "{{\"accepted\":true,\"operation_id\":{}}}",
                                            serde_json::to_string(&id).unwrap()
                                        ),
                                    )
                                }
                            }
                        }
                    }
                }
            }
            ("POST", _) => (
                "405 Method Not Allowed",
                plain,
                "Method not allowed".to_owned(),
            ),
            _ => ("404 Not Found", plain, "Not found".to_owned()),
        }
    };
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n{body}", body.len())
}

fn return_json(status: &str, error: &str) -> (&'static str, &'static str, String) {
    let status = match status {
        "409 Conflict" => "409 Conflict",
        "503 Service Unavailable" => "503 Service Unavailable",
        _ => "500 Internal Server Error",
    };
    (
        status,
        "application/json",
        format!(
            "{{\"error\":{}}}",
            serde_json::to_string(error).unwrap_or_else(|_| "\"operation rejected\"".into())
        ),
    )
}

fn inventory_page(inventory: &crate::commands::devices::Inventory) -> String {
    let mut html = crate::commands::devices::render_inventory(inventory);
    if let (Some(start), Some(end)) = (html.find("<style>"), html.find("</style>")) {
        if end >= start {
            html.replace_range(
                start..end + "</style>".len(),
                "<link rel=\"stylesheet\" href=\"/dashboard.css\"><script src=\"/dashboard.js\" defer></script>",
            );
        }
    }
    html
}

fn safe_error(error: &str) -> String {
    if error.len() > 256 || error.contains('/') || error.contains('\\') {
        "operation failed".into()
    } else {
        error.to_owned()
    }
}

fn installed_images() -> String {
    let images = Layout::resolve()
        .and_then(|layout| managed::configured_images(&layout))
        .unwrap_or_default()
        .into_iter()
        .map(|(name, installed)| serde_json::json!({"name": name, "installed": installed}))
        .collect::<Vec<_>>();
    serde_json::json!({"images": images}).to_string()
}

#[cfg(test)]
#[path = "dashboard/tests.rs"]
mod tests;
