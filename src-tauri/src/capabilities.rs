use serde::Serialize;

use crate::settings::AppSettings;
use crate::supervisor::{ProcessMatch, SupervisorState, SupervisorStatus};
use crate::timecode::{TimecodeState, TimecodeStatus};

const PROCESS_SUPERVISE: &str = "process.supervise";
const TIMECODE_OBSERVE: &str = "timecode.ltc.observe";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityCandidate {
    pub id: &'static str,
    pub version: u8,
}

pub fn derive(settings: &AppSettings) -> Vec<CapabilityCandidate> {
    let mut capabilities = Vec::with_capacity(2);
    if settings.resolume.enabled && !settings.resolume.application_path.trim().is_empty() {
        capabilities.push(CapabilityCandidate {
            id: PROCESS_SUPERVISE,
            version: 1,
        });
    }
    if settings.timecode.enabled && !settings.timecode.device_id.trim().is_empty() {
        capabilities.push(CapabilityCandidate {
            id: TIMECODE_OBSERVE,
            version: 1,
        });
    }
    capabilities
}

/// The candidates whose module was seen working at runtime. Supervision needs
/// the application on disk and no process it can match only by name; timecode
/// observation needs audio arriving from the input.
pub fn probed(
    candidates: &[CapabilityCandidate],
    supervisor: &SupervisorStatus,
    timecode: &TimecodeStatus,
) -> Vec<CapabilityCandidate> {
    let supervising = match supervisor.state {
        SupervisorState::Present => supervisor.matched_by == ProcessMatch::MatchedByPath,
        SupervisorState::AbsentDisarmed
        | SupervisorState::AbsentArmed
        | SupervisorState::Launching
        | SupervisorState::LaunchFailed
        | SupervisorState::Backoff => true,
        SupervisorState::Disabled
        | SupervisorState::NotConfigured
        | SupervisorState::PathMissing => false,
    };
    let observing = matches!(
        timecode.state,
        TimecodeState::Locked | TimecodeState::NoLock
    );
    candidates
        .iter()
        .filter(|candidate| match candidate.id {
            PROCESS_SUPERVISE => supervising,
            TIMECODE_OBSERVE => observing,
            _ => false,
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_candidates_only_for_configured_modules() {
        let mut settings = AppSettings::default();
        assert!(derive(&settings).is_empty());
        settings.resolume.enabled = true;
        settings.resolume.application_path = "/Applications/Resolume Arena.app".into();
        assert_eq!(
            derive(&settings),
            vec![CapabilityCandidate {
                id: "process.supervise",
                version: 1
            }]
        );
        settings.timecode.enabled = true;
        settings.timecode.device_id = "device-1".into();
        assert_eq!(derive(&settings).len(), 2);
    }
    #[test]
    fn a_configured_module_counts_only_once_it_was_seen_working() {
        let mut settings = AppSettings::default();
        settings.resolume.enabled = true;
        settings.resolume.application_path = "Arena.app".into();
        settings.timecode.enabled = true;
        settings.timecode.device_id = "device-1".into();
        let candidates = derive(&settings);
        let mut supervisor = SupervisorStatus::not_configured();
        let mut timecode = TimecodeStatus::not_started();

        supervisor.state = SupervisorState::PathMissing;
        assert!(probed(&candidates, &supervisor, &timecode).is_empty());

        supervisor.state = SupervisorState::Present;
        supervisor.matched_by = ProcessMatch::MatchedByName;
        assert!(probed(&candidates, &supervisor, &timecode).is_empty());

        supervisor.matched_by = ProcessMatch::MatchedByPath;
        timecode.state = TimecodeState::NoLock;
        assert_eq!(probed(&candidates, &supervisor, &timecode), candidates);
        assert!(probed(&[], &supervisor, &timecode).is_empty());
    }
}
