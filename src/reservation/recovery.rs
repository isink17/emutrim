//! Proof gate for explicitly authorized orphan recovery.
//!
//! The gate is deliberately independent of the host probes. Callers must gather all fields
//! while holding the reservation lock; a free socket or absent PID alone is never sufficient.

#![allow(dead_code)]

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OriginalIdentity {
    Gone,
    Running,
    Reused,
    Legacy,
    Unverifiable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Evidence {
    pub original: OriginalIdentity,
    pub console_owner: Option<u32>,
    pub adb_owner: Option<u32>,
    pub adb_transport_absent: bool,
    pub helper_pids: Vec<u32>,
    pub ports_free: bool,
    pub ambiguous: bool,
}

pub(crate) fn validate(evidence: &Evidence) -> Result<(), &'static str> {
    match evidence.original {
        OriginalIdentity::Gone | OriginalIdentity::Reused => {}
        OriginalIdentity::Running => return Err("recorded process identity is still running"),
        OriginalIdentity::Legacy => {
            return Err("legacy process identity cannot be recovered safely")
        }
        OriginalIdentity::Unverifiable => return Err("recorded process identity is unverifiable"),
    }
    if evidence.ambiguous {
        return Err("reservation ownership evidence is ambiguous");
    }
    if evidence.console_owner.is_some() {
        return Err("console port is still owned by a live process");
    }
    if evidence.adb_owner.is_some() {
        return Err("ADB port is still owned by a live process");
    }
    if !evidence.adb_transport_absent {
        return Err("exact ADB transport is still present or unavailable");
    }
    if !evidence.helper_pids.is_empty() {
        return Err("emulator shutdown helper is still running");
    }
    if !evidence.ports_free {
        return Err("reservation ports are not free");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clear() -> Evidence {
        Evidence {
            original: OriginalIdentity::Gone,
            console_owner: None,
            adb_owner: None,
            adb_transport_absent: true,
            helper_pids: vec![],
            ports_free: true,
            ambiguous: false,
        }
    }

    #[test]
    fn accepts_only_positive_quiescence_proof() {
        assert!(validate(&clear()).is_ok());
        let mut evidence = clear();
        evidence.original = OriginalIdentity::Legacy;
        assert_eq!(
            validate(&evidence),
            Err("legacy process identity cannot be recovered safely")
        );
        evidence = clear();
        evidence.original = OriginalIdentity::Reused;
        assert!(validate(&evidence).is_ok());
    }

    #[test]
    fn rejects_live_reused_or_ambiguous_occupants() {
        for mutate in [
            |e: &mut Evidence| e.original = OriginalIdentity::Running,
            |e: &mut Evidence| e.original = OriginalIdentity::Unverifiable,
            |e: &mut Evidence| e.console_owner = Some(10),
            |e: &mut Evidence| e.adb_owner = Some(11),
            |e: &mut Evidence| e.helper_pids = vec![12],
            |e: &mut Evidence| e.ports_free = false,
            |e: &mut Evidence| e.ambiguous = true,
        ] {
            let mut evidence = clear();
            mutate(&mut evidence);
            assert!(validate(&evidence).is_err());
        }
    }
}
