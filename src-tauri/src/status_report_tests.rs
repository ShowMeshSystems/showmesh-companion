use super::*;
use crate::arming::{ArmingOverride, NightSessionState};
use crate::capabilities::CapabilityCandidate;
use crate::coordinator::CoordinatorLink;
use crate::crash_reports::CrashReportStatus;
use crate::settings::{AppSettings, Secret};
use crate::supervisor::{ProcessMatch, SupervisorStatus};
use crate::timecode::TimecodeStatus;

fn snapshot() -> AppSnapshot {
    AppSnapshot {
        settings: AppSettings {
            companion_name: " Booth / Mac ".into(),
            ..AppSettings::default()
        },
        capabilities: Vec::new(),
        night_state: NightSessionState::Unknown,
        coordinator: CoordinatorLink::default().status(0),
        arming_override: ArmingOverride::None,
        effective_armed: false,
        arming_reason: "Settings policy is Always disarmed.".into(),
        supervisor: SupervisorStatus::disabled(),
        timecode: TimecodeStatus::disabled(),
        settings_notice: None,
        coordinator_token_set: true,
        crash_reports: CrashReportStatus::starting(),
        status_report: StatusReport::starting(),
    }
}

fn body_json(snapshot: &AppSnapshot) -> serde_json::Value {
    serde_json::to_value(build_body(snapshot)).unwrap()
}

#[test]
fn the_body_uses_exactly_the_coordinators_member_names() {
    let mut full = snapshot();
    full.settings.coordinator_token = Secret::new("smt_very_secret");
    full.effective_armed = true;
    full.arming_reason = "Following Show Night: live.".into();
    full.capabilities = vec![CapabilityCandidate {
        id: "process.supervise",
        version: 1,
    }];
    full.supervisor.state = SupervisorState::Present;
    full.supervisor.matched_by = ProcessMatch::MatchedByPath;
    full.supervisor.reason = "seen".into();
    full.timecode.state = TimecodeState::Locked;
    full.timecode.reason = "decoded".into();
    full.timecode.detected_frame_rate = Some(LtcFrameRate::Fps29_97Ndf);
    full.timecode.frame_age_ms = Some(40);

    assert_eq!(
        body_json(&full),
        serde_json::json!({
            "schemaVersion": 1,
            "companionId": "Booth-Mac",
            "name": "Booth / Mac",
            "version": env!("CARGO_PKG_VERSION"),
            "capabilities": [{"id": "process.supervise", "version": 1}],
            "arming": {"armed": true, "reason": "Following Show Night: live."},
            "resolumeSupervision": {"state": "present", "reason": "seen"},
            "timecode": {
                "state": "locked",
                "reason": "decoded",
                "detectedFrameRate": "29.97-ndf",
                "lastFrameAgeMs": 40
            }
        })
    );
}

#[test]
fn no_timecode_is_sent_as_null_and_disarmed_as_false() {
    let body = body_json(&snapshot());
    assert_eq!(body["arming"]["armed"], false);
    assert!(body["timecode"]["detectedFrameRate"].is_null());
    assert!(body["timecode"]["lastFrameAgeMs"].is_null());
}

#[test]
fn every_supervisor_state_has_the_contracts_word() {
    for (state, word) in [
        (SupervisorState::Disabled, "disabled"),
        (SupervisorState::NotConfigured, "not-configured"),
        (SupervisorState::PathMissing, "path-missing"),
        (SupervisorState::Present, "present"),
        (SupervisorState::AbsentDisarmed, "absent-disarmed"),
        (SupervisorState::AbsentArmed, "absent-armed"),
        (SupervisorState::Launching, "launching"),
        (SupervisorState::LaunchFailed, "launch-failed"),
        (SupervisorState::Backoff, "backoff"),
    ] {
        let mut snapshot = snapshot();
        snapshot.supervisor.state = state;
        assert_eq!(body_json(&snapshot)["resolumeSupervision"]["state"], word);
    }
}

#[test]
fn every_timecode_state_and_rate_has_the_contracts_word() {
    for (state, word) in [
        (TimecodeState::Disabled, "disabled"),
        (TimecodeState::NotConfigured, "not-configured"),
        (TimecodeState::NotStarted, "not-started"),
        (TimecodeState::DeviceUnavailable, "device-unavailable"),
        (TimecodeState::ChannelUnavailable, "channel-unavailable"),
        (TimecodeState::NoAudio, "no-audio"),
        (TimecodeState::NoLock, "no-lock"),
        (TimecodeState::Locked, "locked"),
        (TimecodeState::DecodeFailed, "decode-failed"),
    ] {
        let mut snapshot = snapshot();
        snapshot.timecode.state = state;
        assert_eq!(body_json(&snapshot)["timecode"]["state"], word);
    }
    for (rate, word) in [
        (LtcFrameRate::Fps24, "24"),
        (LtcFrameRate::Fps25, "25"),
        (LtcFrameRate::Fps29_97Df, "29.97-df"),
        (LtcFrameRate::Fps29_97Ndf, "29.97-ndf"),
        (LtcFrameRate::Fps30, "30"),
    ] {
        let mut snapshot = snapshot();
        snapshot.timecode.detected_frame_rate = Some(rate);
        assert_eq!(body_json(&snapshot)["timecode"]["detectedFrameRate"], word);
    }
}

#[test]
fn the_body_stays_inside_the_coordinators_limits() {
    let mut long = snapshot();
    long.settings.companion_name = "é".repeat(300);
    long.arming_reason = "\u{1}".repeat(5_000);
    long.supervisor.reason = "\u{1}".repeat(5_000);
    long.timecode.reason = "\u{1}".repeat(5_000);
    long.supervisor.state = SupervisorState::AbsentArmed;
    long.capabilities = vec![
        CapabilityCandidate {
            id: "process.supervise",
            version: 1,
        };
        40
    ];
    let body = body_json(&long);
    assert_eq!(body["name"].as_str().unwrap().chars().count(), 128);
    assert_eq!(body["capabilities"].as_array().unwrap().len(), 32);
    assert!(body.to_string().len() < 16 * 1024);
}

fn answer(show: &str) -> String {
    format!(
        r#"{{"serverTime":"2026-12-24T18:00:00Z","reportIntervalSeconds":5,"notReportingAfterSeconds":15,"showTimecode":{show}}}"#
    )
}

#[test]
fn each_show_rate_answer_gives_its_own_expectation() {
    use ExpectedFrameRate as Expected;
    for (show, expected) in [
        (
            r#"{"state":"set","frameRate":"24"}"#,
            Expected::Known(LtcFrameRate::Fps24),
        ),
        (
            r#"{"state":"set","frameRate":"25"}"#,
            Expected::Known(LtcFrameRate::Fps25),
        ),
        (
            r#"{"state":"set","frameRate":"29.97"}"#,
            Expected::Known(LtcFrameRate::Fps29_97Ndf),
        ),
        (
            r#"{"state":"set","frameRate":"30"}"#,
            Expected::Known(LtcFrameRate::Fps30),
        ),
        (
            r#"{"state":"set","frameRate":"60"}"#,
            Expected::Unrecognized,
        ),
        (
            r#"{"state":"later","frameRate":null}"#,
            Expected::Unrecognized,
        ),
        (r#"{"state":"not_set","frameRate":null}"#, Expected::NotSet),
        (
            r#"{"state":"unreadable","frameRate":null}"#,
            Expected::Unreadable,
        ),
    ] {
        assert_eq!(
            classify(200, &answer(show)),
            SendOutcome::Received {
                interval: Duration::from_secs(5),
                expected
            },
            "{show}"
        );
    }
}

#[test]
fn each_answer_code_has_its_own_outcome() {
    assert_eq!(classify(401, ""), SendOutcome::TokenRejected);
    assert_eq!(classify(403, ""), SendOutcome::TokenRejected);
    assert_eq!(classify(404, ""), SendOutcome::NotSupported);
    for code in [400, 409, 413] {
        assert!(matches!(classify(code, ""), SendOutcome::Refused(_)));
    }
    for code in [301, 500, 503] {
        assert!(matches!(
            classify(code, ""),
            SendOutcome::CoordinatorError(_)
        ));
    }
    assert!(matches!(
        classify(200, "<html>proxy</html>"),
        SendOutcome::CoordinatorError(_)
    ));
}

fn target(url: &str, token: &str) -> Target {
    Target {
        base_url: url.into(),
        token: token.into(),
        companion_name: "Booth".into(),
    }
}

fn received(expected: ExpectedFrameRate) -> SendOutcome {
    SendOutcome::Received {
        interval: Duration::from_secs(5),
        expected,
    }
}

#[test]
fn a_lost_coordinator_leaves_the_rate_marked_last_known_until_the_address_changes() {
    const URL: &str = "http://one:8080";
    let known = ExpectedFrameRate::Known(LtcFrameRate::Fps25);
    let kept = ExpectedFrameRate::LastKnown(LtcFrameRate::Fps25);
    let body = build_body(&snapshot());
    let now = Instant::now();
    let mut reporter = StatusReporter::new();
    reporter.retarget(target(URL, "a"));
    reporter.record(body.clone(), now, received(known), 7);
    assert_eq!(reporter.report().expected_rate(URL), known);

    for _ in 0..2 {
        reporter.record(body.clone(), now, SendOutcome::NoAnswer("gone".into()), 8);
        assert_eq!(reporter.report().expected_rate(URL), kept);
        assert_eq!(reporter.report().last_received_at_ms, Some(7));
    }
    reporter.retarget(target(URL, "b"));
    assert_eq!(reporter.report().expected_rate(URL), kept);

    // Before the reporter notices the new address, and after.
    let other = "http://two:8080";
    assert_eq!(
        reporter.report().expected_rate(other),
        ExpectedFrameRate::Unobserved
    );
    reporter.retarget(target(other, "b"));
    reporter.retarget(target(URL, "b"));
    assert_eq!(
        reporter.report().expected_rate(URL),
        ExpectedFrameRate::Unobserved
    );
}

#[test]
fn missing_settings_send_nothing_and_say_which_is_missing() {
    let body = build_body(&snapshot());
    let mut reporter = StatusReporter::new();
    for (url, token, word) in [("", "", "address"), ("http://one:8080", "", "token")] {
        assert!(reporter.retarget(target(url, token)));
        assert_eq!(reporter.report().state, StatusReportState::NotConfigured);
        assert!(reporter.report().reason.contains(word));
        assert_eq!(reporter.due(&body, Instant::now()), None);
    }
}

#[test]
fn the_timeout_is_always_shorter_than_the_interval() {
    let body = build_body(&snapshot());
    let start = Instant::now();
    for seconds in [0, 1, 5, 60, 9_000] {
        let mut reporter = StatusReporter::new();
        reporter.retarget(target("http://one:8080", "a"));
        let text = answer(r#"{"state":"not_set","frameRate":null}"#).replace(
            r#""reportIntervalSeconds":5"#,
            &format!(r#""reportIntervalSeconds":{seconds}"#),
        );
        reporter.record(body.clone(), start, classify(200, &text), 1);
        let timeout = reporter
            .due(&body, start + Duration::from_secs(60))
            .unwrap();
        assert!(timeout < reporter.interval, "{seconds}");
        assert!(reporter.interval >= Duration::from_secs(1));
    }
}

#[test]
fn only_a_real_change_is_sent_before_the_interval() {
    let mut first = snapshot();
    first.timecode.state = TimecodeState::NoLock;
    first.timecode.frame_age_ms = Some(40);
    first.arming_reason = "Held for 9 s.".into();
    first.supervisor.reason = "Waiting after 9 failure(s).".into();
    first.timecode.reason = "Observed level: 0.0100.".into();
    let start = Instant::now();
    let mut reporter = StatusReporter::new();
    reporter.retarget(target("http://one:8080", "a"));
    reporter.record(
        build_body(&first),
        start,
        received(ExpectedFrameRate::NotSet),
        1,
    );
    type Edit<'a> = &'a dyn Fn(&mut AppSnapshot);
    let due = |edit: Edit, seconds| {
        let mut next = snapshot();
        next.timecode = first.timecode.clone();
        next.arming_reason = first.arming_reason.clone();
        next.supervisor.reason = first.supervisor.reason.clone();
        edit(&mut next);
        let now = start + Duration::from_secs(seconds);
        reporter.due(&build_body(&next), now).is_some()
    };

    let moving: [(&str, Edit); 4] = [
        ("frame age", &|s| s.timecode.frame_age_ms = Some(2_040)),
        ("arming reason", &|s| {
            s.arming_reason = "Held for 10 s.".into()
        }),
        ("supervision reason", &|s| {
            s.supervisor.reason = "Waiting after 10 failure(s).".into()
        }),
        ("timecode reason", &|s| {
            s.timecode.reason = "Observed level: 0.2345.".into()
        }),
    ];
    for (what, edit) in moving {
        assert!(!due(edit, 4), "{what} alone was sent early");
        assert!(due(edit, 5), "{what} stopped the regular report");
    }
    assert!(due(&|s| s.timecode.state = TimecodeState::Locked, 1));
    assert!(due(&|s| s.arming_reason = "Held.".into(), 1));
}
