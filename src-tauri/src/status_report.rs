use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::AppSnapshot;
use crate::capabilities;
use crate::coordinator::{self, AnswerClass};
use crate::supervisor::SupervisorState;
use crate::timecode::{ExpectedFrameRate, LtcFrameRate, TimecodeState};

/// How often the thread looks for something to send.
pub const TICK: Duration = Duration::from_millis(250);
const STATUS_PATH: &str = "/api/v1/companion-status";
const SCHEMA_VERSION: u32 = 1;
/// Used until the coordinator's first answer states its own interval.
const FIRST_INTERVAL: Duration = Duration::from_secs(5);
const MAX_INTERVAL_SECS: u64 = 60;
const MAX_TIMEOUT: Duration = Duration::from_secs(3);
const MIN_SEND_GAP: Duration = Duration::from_secs(1);
/// Wait after an answer that will not change until somebody changes something.
const HOLD: Duration = Duration::from_secs(60);
const MAX_CAPABILITIES: usize = 32;
const MAX_NAME_CHARS: usize = 128;
const MAX_REASON_CHARS: usize = 512;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusBody {
    schema_version: u32,
    companion_id: String,
    name: String,
    version: &'static str,
    capabilities: Vec<capabilities::CapabilityCandidate>,
    arming: ArmingBody,
    resolume_supervision: SupervisionBody,
    timecode: TimecodeBody,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct ArmingBody {
    armed: bool,
    reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct SupervisionBody {
    state: &'static str,
    reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TimecodeBody {
    state: &'static str,
    reason: String,
    detected_frame_rate: Option<&'static str>,
    last_frame_age_ms: Option<u64>,
}

pub fn build_body(snapshot: &AppSnapshot) -> StatusBody {
    let name = &snapshot.settings.companion_name;
    let mut capabilities = capabilities::probed(
        &snapshot.capabilities,
        &snapshot.supervisor,
        &snapshot.timecode,
    );
    capabilities.truncate(MAX_CAPABILITIES);
    StatusBody {
        schema_version: SCHEMA_VERSION,
        companion_id: coordinator::normalize_companion_id(name),
        name: cut(name.trim(), MAX_NAME_CHARS),
        version: env!("CARGO_PKG_VERSION"),
        capabilities,
        arming: ArmingBody {
            armed: snapshot.effective_armed,
            reason: cut(&snapshot.arming_reason, MAX_REASON_CHARS),
        },
        resolume_supervision: SupervisionBody {
            state: supervision_word(snapshot.supervisor.state),
            reason: cut(&snapshot.supervisor.reason, MAX_REASON_CHARS),
        },
        timecode: TimecodeBody {
            state: timecode_word(snapshot.timecode.state),
            reason: cut(&snapshot.timecode.reason, MAX_REASON_CHARS),
            detected_frame_rate: snapshot.timecode.detected_frame_rate.map(rate_word),
            last_frame_age_ms: snapshot.timecode.frame_age_ms,
        },
    }
}

fn cut(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn supervision_word(state: SupervisorState) -> &'static str {
    match state {
        SupervisorState::Disabled => "disabled",
        SupervisorState::NotConfigured => "not-configured",
        SupervisorState::PathMissing => "path-missing",
        SupervisorState::Present => "present",
        SupervisorState::AbsentDisarmed => "absent-disarmed",
        SupervisorState::AbsentArmed => "absent-armed",
        SupervisorState::Launching => "launching",
        SupervisorState::LaunchFailed => "launch-failed",
        SupervisorState::Backoff => "backoff",
    }
}

fn timecode_word(state: TimecodeState) -> &'static str {
    match state {
        TimecodeState::Disabled => "disabled",
        TimecodeState::NotConfigured => "not-configured",
        TimecodeState::NotStarted => "not-started",
        TimecodeState::DeviceUnavailable => "device-unavailable",
        TimecodeState::ChannelUnavailable => "channel-unavailable",
        TimecodeState::NoAudio => "no-audio",
        TimecodeState::NoLock => "no-lock",
        TimecodeState::Locked => "locked",
        TimecodeState::DecodeFailed => "decode-failed",
    }
}

fn rate_word(rate: LtcFrameRate) -> &'static str {
    match rate {
        LtcFrameRate::Fps24 => "24",
        LtcFrameRate::Fps25 => "25",
        LtcFrameRate::Fps29_97Df => "29.97-df",
        LtcFrameRate::Fps29_97Ndf => "29.97-ndf",
        LtcFrameRate::Fps30 => "30",
    }
}

impl StatusBody {
    /// The body without what moves on every report: the frame age and the
    /// numbers inside a reason. Two equal results need no early report.
    fn without_moving_parts(&self) -> Self {
        let mut body = self.clone();
        body.timecode.last_frame_age_ms = None;
        for reason in [
            &mut body.arming.reason,
            &mut body.resolume_supervision.reason,
            &mut body.timecode.reason,
        ] {
            reason.retain(|character| !character.is_ascii_digit());
        }
        body
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerBody {
    report_interval_seconds: u64,
    show_timecode: ShowTimecode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShowTimecode {
    state: String,
    frame_rate: Option<String>,
}

/// The show's timecode is non-drop at every rate, so its 29.97 is the
/// detected 29.97 non-drop.
fn expected_rate(show: &ShowTimecode) -> ExpectedFrameRate {
    match (show.state.as_str(), show.frame_rate.as_deref()) {
        ("set", Some("24")) => ExpectedFrameRate::Known(LtcFrameRate::Fps24),
        ("set", Some("25")) => ExpectedFrameRate::Known(LtcFrameRate::Fps25),
        ("set", Some("29.97")) => ExpectedFrameRate::Known(LtcFrameRate::Fps29_97Ndf),
        ("set", Some("30")) => ExpectedFrameRate::Known(LtcFrameRate::Fps30),
        ("not_set", _) => ExpectedFrameRate::NotSet,
        ("unreadable", _) => ExpectedFrameRate::Unreadable,
        _ => ExpectedFrameRate::Unrecognized,
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum SendOutcome {
    Received {
        interval: Duration,
        expected: ExpectedFrameRate,
    },
    TokenRejected,
    NotSupported,
    Refused(String),
    CoordinatorError(String),
    NoAnswer(String),
}

pub fn classify(code: u16, body: &str) -> SendOutcome {
    match coordinator::classify_answer(code) {
        AnswerClass::Accepted => match serde_json::from_str::<AnswerBody>(body) {
            Ok(answer) => SendOutcome::Received {
                interval: Duration::from_secs(
                    answer.report_interval_seconds.clamp(1, MAX_INTERVAL_SECS),
                ),
                expected: expected_rate(&answer.show_timecode),
            },
            Err(_) => SendOutcome::CoordinatorError("its answer could not be read".into()),
        },
        AnswerClass::TokenRejected => SendOutcome::TokenRejected,
        AnswerClass::Refused(why) => SendOutcome::Refused(why.into()),
        AnswerClass::Other(404) => SendOutcome::NotSupported,
        AnswerClass::Other(409) => SendOutcome::Refused(
            "too many companions use this token, so give this one its own token".into(),
        ),
        AnswerClass::Other(code) => SendOutcome::CoordinatorError(format!("HTTP {code}")),
    }
}

/// Redirects are not followed: a redirected POST becomes a GET, and the GET
/// on this route answers 200 without receiving a status.
pub fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new().redirects(0).build()
}

pub fn send(
    agent: &ureq::Agent,
    target: &Target,
    body: &StatusBody,
    timeout: Duration,
) -> SendOutcome {
    let request = agent
        .post(&format!("{}{STATUS_PATH}", target.base_url))
        .timeout(timeout);
    match coordinator::send_with_token(request, &target.token, body) {
        Ok(response) => {
            let code = response.status();
            match response.into_string() {
                Ok(text) => classify(code, &text),
                Err(error) if code == 200 => SendOutcome::NoAnswer(error.to_string()),
                Err(_) => classify(code, ""),
            }
        }
        Err(error) => SendOutcome::NoAnswer(error),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusReportState {
    NotConfigured,
    Connecting,
    Reporting,
    TokenRejected,
    NotSupported,
    Refused,
    CoordinatorError,
    CoordinatorUnreachable,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    pub state: StatusReportState,
    pub reason: String,
    pub last_received_at_ms: Option<u64>,
    #[serde(skip)]
    base_url: String,
    #[serde(skip)]
    expected: ExpectedFrameRate,
}

impl StatusReport {
    fn new(state: StatusReportState, reason: &str) -> Self {
        Self {
            state,
            reason: reason.into(),
            last_received_at_ms: None,
            base_url: String::new(),
            expected: ExpectedFrameRate::Unobserved,
        }
    }

    pub fn starting() -> Self {
        Self::new(
            StatusReportState::Connecting,
            "No status has been sent yet.",
        )
    }

    /// The show's rate from this coordinator address. A rate from another
    /// address is never used, even before the reporter notices the change.
    pub fn expected_rate(&self, configured_url: &str) -> ExpectedFrameRate {
        if coordinator::normalize_base_url(configured_url) == self.base_url {
            self.expected
        } else {
            ExpectedFrameRate::Unobserved
        }
    }
}

/// Where statuses go and as whom. A change of any part ends a hold.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct Target {
    pub base_url: String,
    pub token: String,
    pub companion_name: String,
}

/// Decides when to send. It keeps no status to send later: every attempt
/// takes the body of that moment.
pub struct StatusReporter {
    target: Target,
    report: StatusReport,
    interval: Duration,
    last_attempt: Option<Instant>,
    last_sent: Option<StatusBody>,
}

impl StatusReporter {
    pub fn new() -> Self {
        Self {
            target: Target::default(),
            report: StatusReport::starting(),
            interval: FIRST_INTERVAL,
            last_attempt: None,
            last_sent: None,
        }
    }

    pub fn report(&self) -> &StatusReport {
        &self.report
    }

    /// Applies the current settings. Returns true when the report changed. A
    /// new address, or no address or token, forgets the show's rate.
    pub fn retarget(&mut self, target: Target) -> bool {
        if target == self.target && self.report.state != StatusReportState::Connecting {
            return false;
        }
        let missing = if target.base_url.is_empty() {
            Some("Not sent: no coordinator address is set. Enter one in settings.")
        } else if target.token.is_empty() {
            Some("Not sent: no coordinator token is set. Paste one in settings.")
        } else {
            None
        };
        if target == self.target && missing.is_none() {
            return false;
        }
        let same_address = target.base_url == self.target.base_url;
        let mut report = match missing {
            Some(reason) => StatusReport::new(StatusReportState::NotConfigured, reason),
            None => StatusReport::starting(),
        };
        report.base_url = target.base_url.clone();
        if same_address && missing.is_none() {
            report.expected = last_known(self.report.expected);
            report.last_received_at_ms = self.report.last_received_at_ms;
        }
        if !same_address {
            self.interval = FIRST_INTERVAL;
        }
        self.target = target;
        self.report = report;
        self.last_attempt = None;
        self.last_sent = None;
        true
    }

    /// The timeout for a request due now, or `None` when nothing is due. It
    /// is always shorter than the report interval.
    pub fn due(&self, body: &StatusBody, now: Instant) -> Option<Duration> {
        if self.report.state == StatusReportState::NotConfigured {
            return None;
        }
        if let Some(last_attempt) = self.last_attempt {
            let changed = self
                .last_sent
                .as_ref()
                .is_some_and(|sent| sent.without_moving_parts() != body.without_moving_parts());
            let wait = match self.report.state {
                StatusReportState::TokenRejected
                | StatusReportState::NotSupported
                | StatusReportState::Refused => HOLD,
                StatusReportState::Reporting if changed => MIN_SEND_GAP.min(self.interval),
                _ => self.interval,
            };
            if now.saturating_duration_since(last_attempt) < wait {
                return None;
            }
        }
        Some(MAX_TIMEOUT.min(self.interval / 2))
    }

    pub fn record(
        &mut self,
        body: StatusBody,
        started: Instant,
        outcome: SendOutcome,
        now_ms: u64,
    ) {
        self.last_attempt = Some(started);
        self.last_sent = Some(body);
        let (state, reason) = match outcome {
            SendOutcome::Received { interval, expected } => {
                self.interval = interval;
                self.report.expected = expected;
                self.report.last_received_at_ms = Some(now_ms);
                self.report.state = StatusReportState::Reporting;
                self.report.reason = "The coordinator receives this app's status.".into();
                return;
            }
            SendOutcome::TokenRejected => (
                StatusReportState::TokenRejected,
                "The coordinator rejected the token. Paste a new companion token in settings."
                    .into(),
            ),
            SendOutcome::NotSupported => (
                StatusReportState::NotSupported,
                "This coordinator does not support this yet. Update the coordinator to see this app's status there.".into(),
            ),
            SendOutcome::Refused(why) => (
                StatusReportState::Refused,
                format!("The coordinator refused the status: {why}."),
            ),
            SendOutcome::CoordinatorError(why) => (
                StatusReportState::CoordinatorError,
                format!("The coordinator could not take the status: {why}. Trying again."),
            ),
            SendOutcome::NoAnswer(why) => (
                StatusReportState::CoordinatorUnreachable,
                format!("The coordinator does not answer: {why}. Trying again."),
            ),
        };
        self.report.expected = last_known(self.report.expected);
        self.report.state = state;
        self.report.reason = reason;
    }
}

fn last_known(expected: ExpectedFrameRate) -> ExpectedFrameRate {
    match expected {
        ExpectedFrameRate::Known(rate) | ExpectedFrameRate::LastKnown(rate) => {
            ExpectedFrameRate::LastKnown(rate)
        }
        ExpectedFrameRate::Unobserved
        | ExpectedFrameRate::NotSet
        | ExpectedFrameRate::Unreadable
        | ExpectedFrameRate::Unrecognized => ExpectedFrameRate::Unobserved,
    }
}

#[cfg(test)]
#[path = "status_report_tests.rs"]
mod tests;
