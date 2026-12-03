//! Host resource metrics for managed Emulator processes, sampled in the background.
//!
//! CPU is the change in user plus system CPU time between two readings of the same process
//! divided by the wall time between them, in percent of one logical core: a process keeping
//! two cores busy reads 200%, and the host maximum is `logical cores × 100%`. A process needs
//! two readings with the same start identity before it has a CPU value. Memory is host
//! resident memory, not the guest RAM configured for the AVD.

use crate::platform::ProcessSample;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::time::Instant;

/// Readings closer together than this give no CPU value; scheduler accounting is too coarse.
const MIN_INTERVAL_SECONDS: f64 = 0.2;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ProcessMetric {
    pub pid: u32,
    pub cpu_percent: Option<f64>,
    pub resident_bytes: Option<u64>,
    /// Why a value is missing; `None` when both values are present.
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct Usage {
    pub processes: usize,
    /// `None` when any counted process lacks a value, never a partial sum.
    pub cpu_percent: Option<f64>,
    pub resident_bytes: Option<u64>,
    pub unavailable: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Sampler {
    previous: HashMap<u32, (String, f64, Instant)>,
}

impl Sampler {
    /// Reads every PID once. Readings of PIDs not asked for are forgotten.
    pub fn sample(
        &mut self,
        pids: &BTreeSet<u32>,
        now: Instant,
        read: impl Fn(u32) -> io::Result<ProcessSample>,
    ) -> BTreeMap<u32, (Option<String>, ProcessMetric)> {
        let mut next = HashMap::new();
        let mut metrics = BTreeMap::new();
        for &pid in pids {
            let entry = match read(pid) {
                Ok(sample) => {
                    let (cpu_percent, unavailable) = match self.previous.get(&pid) {
                        None => (None, Some("CPU needs a second sample".to_owned())),
                        Some((start, _, _)) if *start != sample.start => (
                            None,
                            Some(
                                "PID now belongs to a new process; CPU needs a second sample"
                                    .to_owned(),
                            ),
                        ),
                        Some((_, cpu, at)) => {
                            let wall = now.saturating_duration_since(*at).as_secs_f64();
                            if wall < MIN_INTERVAL_SECONDS {
                                (None, Some("samples too close together".to_owned()))
                            } else if sample.cpu_seconds < *cpu {
                                (None, Some("CPU time went backwards".to_owned()))
                            } else {
                                (Some((sample.cpu_seconds - cpu) / wall * 100.0), None)
                            }
                        }
                    };
                    next.insert(pid, (sample.start.clone(), sample.cpu_seconds, now));
                    (
                        Some(sample.start),
                        ProcessMetric {
                            pid,
                            cpu_percent,
                            resident_bytes: Some(sample.resident_bytes),
                            unavailable,
                        },
                    )
                }
                Err(error) => (
                    None,
                    ProcessMetric {
                        pid,
                        cpu_percent: None,
                        resident_bytes: None,
                        unavailable: Some(error.to_string()),
                    },
                ),
            };
            metrics.insert(pid, entry);
        }
        self.previous = next;
        metrics
    }
}

/// Sums each distinct PID once, so a process listed for several instances is not counted twice.
pub(crate) fn usage<'a>(
    pids: impl IntoIterator<Item = &'a u32>,
    metrics: &BTreeMap<u32, ProcessMetric>,
) -> Usage {
    let pids: BTreeSet<u32> = pids.into_iter().copied().collect();
    let mut usage = Usage {
        processes: pids.len(),
        cpu_percent: Some(0.0),
        resident_bytes: Some(0),
        unavailable: Vec::new(),
    };
    for pid in pids {
        let metric = metrics.get(&pid);
        match metric.and_then(|metric| metric.cpu_percent) {
            Some(cpu) => usage.cpu_percent = usage.cpu_percent.map(|sum| sum + cpu),
            None => usage.cpu_percent = None,
        }
        match metric.and_then(|metric| metric.resident_bytes) {
            Some(bytes) => usage.resident_bytes = usage.resident_bytes.map(|sum| sum + bytes),
            None => usage.resident_bytes = None,
        }
        let reason = match metric {
            None => Some("not sampled"),
            Some(metric) => metric.unavailable.as_deref(),
        };
        if let Some(reason) = reason {
            usage.unavailable.push(format!("PID {pid}: {reason}"));
        }
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::Duration;

    fn reading(start: &str, cpu_seconds: f64, resident_bytes: u64) -> io::Result<ProcessSample> {
        Ok(ProcessSample {
            start: start.into(),
            cpu_seconds,
            resident_bytes,
        })
    }

    fn metric(sampled: &BTreeMap<u32, (Option<String>, ProcessMetric)>, pid: u32) -> ProcessMetric {
        sampled[&pid].1.clone()
    }

    #[test]
    fn cpu_is_cpu_time_over_wall_time_in_percent_of_one_core() {
        let mut sampler = Sampler::default();
        let pids = BTreeSet::from([7]);
        let t0 = Instant::now();
        let first = sampler.sample(&pids, t0, |_| reading("s", 10.0, 1 << 30));
        assert_eq!(metric(&first, 7).cpu_percent, None);
        assert_eq!(metric(&first, 7).resident_bytes, Some(1 << 30));
        assert!(metric(&first, 7)
            .unavailable
            .unwrap()
            .contains("second sample"));

        // 3 CPU seconds in 2 wall seconds: one and a half cores busy.
        let second = sampler.sample(&pids, t0 + Duration::from_secs(2), |_| {
            reading("s", 13.0, 1 << 30)
        });
        assert_eq!(metric(&second, 7).cpu_percent, Some(150.0));
        assert_eq!(metric(&second, 7).unavailable, None);
        assert_eq!(second[&7].0.as_deref(), Some("s"));
    }

    #[test]
    fn short_interval_and_backwards_cpu_time_give_no_value() {
        let mut sampler = Sampler::default();
        let pids = BTreeSet::from([7]);
        let t0 = Instant::now();
        sampler.sample(&pids, t0, |_| reading("s", 10.0, 1));
        let close = sampler.sample(&pids, t0 + Duration::from_millis(50), |_| {
            reading("s", 10.1, 1)
        });
        assert_eq!(metric(&close, 7).cpu_percent, None);
        let backwards =
            sampler.sample(&pids, t0 + Duration::from_secs(2), |_| reading("s", 9.0, 1));
        assert_eq!(metric(&backwards, 7).cpu_percent, None);
        assert!(metric(&backwards, 7)
            .unavailable
            .unwrap()
            .contains("backwards"));
    }

    #[test]
    fn reused_pid_never_inherits_the_previous_process_cpu_time() {
        let mut sampler = Sampler::default();
        let pids = BTreeSet::from([7]);
        let t0 = Instant::now();
        sampler.sample(&pids, t0, |_| reading("old", 500.0, 1));
        let reused = sampler.sample(&pids, t0 + Duration::from_secs(2), |_| {
            reading("new", 1.0, 2)
        });
        assert_eq!(metric(&reused, 7).cpu_percent, None);
        assert!(metric(&reused, 7)
            .unavailable
            .unwrap()
            .contains("new process"));
        let next = sampler.sample(&pids, t0 + Duration::from_secs(4), |_| {
            reading("new", 2.0, 2)
        });
        assert_eq!(metric(&next, 7).cpu_percent, Some(50.0));
    }

    #[test]
    fn unreadable_and_vanished_processes_are_unavailable_and_forgotten() {
        let mut sampler = Sampler::default();
        let t0 = Instant::now();
        sampler.sample(&BTreeSet::from([7, 8]), t0, |_| reading("s", 1.0, 1));
        let failing = sampler.sample(&BTreeSet::from([7]), t0 + Duration::from_secs(2), |_| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
        });
        let failed = metric(&failing, 7);
        assert_eq!((failed.cpu_percent, failed.resident_bytes), (None, None));
        assert!(failed.unavailable.unwrap().contains("denied"));
        assert_eq!(failing[&7].0, None);
        // PID 8 was not asked for and PID 7 failed: neither keeps an old reading.
        let calls = RefCell::new(0);
        let later = sampler.sample(&BTreeSet::from([7, 8]), t0 + Duration::from_secs(4), |_| {
            *calls.borrow_mut() += 1;
            reading("s", 3.0, 1)
        });
        assert_eq!(*calls.borrow(), 2);
        assert_eq!(metric(&later, 7).cpu_percent, None);
        assert_eq!(metric(&later, 8).cpu_percent, None);
    }

    #[test]
    fn usage_counts_each_pid_once_and_never_reports_a_partial_sum() {
        let metrics = BTreeMap::from([
            (
                1,
                ProcessMetric {
                    pid: 1,
                    cpu_percent: Some(20.0),
                    resident_bytes: Some(100),
                    unavailable: None,
                },
            ),
            (
                2,
                ProcessMetric {
                    pid: 2,
                    cpu_percent: Some(5.0),
                    resident_bytes: Some(50),
                    unavailable: None,
                },
            ),
            (
                3,
                ProcessMetric {
                    pid: 3,
                    cpu_percent: None,
                    resident_bytes: Some(10),
                    unavailable: Some("CPU needs a second sample".into()),
                },
            ),
        ]);
        let shared = usage(&[1, 2, 1, 2], &metrics);
        assert_eq!(shared.processes, 2);
        assert_eq!(shared.cpu_percent, Some(25.0));
        assert_eq!(shared.resident_bytes, Some(150));
        assert!(shared.unavailable.is_empty());

        let partial = usage(&[1, 3], &metrics);
        assert_eq!(partial.cpu_percent, None);
        assert_eq!(partial.resident_bytes, Some(110));
        assert_eq!(partial.unavailable, ["PID 3: CPU needs a second sample"]);

        let missing = usage(&[9], &metrics);
        assert_eq!((missing.cpu_percent, missing.resident_bytes), (None, None));
        assert_eq!(missing.unavailable, ["PID 9: not sampled"]);

        let none = usage(&[], &metrics);
        assert_eq!(
            (none.processes, none.cpu_percent, none.resident_bytes),
            (0, Some(0.0), Some(0))
        );
    }
}
