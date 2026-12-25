mod arming;
mod audio_devices;
mod capabilities;
mod capture;
mod coordinator;
mod crash_reports;
mod locks;
#[allow(dead_code)]
mod ltc;
mod settings;
mod state;
mod status_report;
mod supervisor;
mod timecode;
mod tray;

use std::sync::Arc;
use std::time::{Duration, Instant};

use arming::{ArmingOverride, NightSessionState};
use audio_devices::AudioInputDevice;
use capture::{CaptureManager, CaptureTarget};
use coordinator::{CoordinatorLink, CoordinatorStatus};
use crash_reports::{CrashReportStatus, CrashReporter, UploadConfig};
use locks::Mutex;
use serde::Serialize;
use settings::{AppSettings, Secret, SettingsStore, TimecodeSettings};
use state::StateStore;
use status_report::{StatusReport, StatusReporter, Target};
use supervisor::{SupervisionState, SupervisorStatus};
use sysinfo::System;
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, State, Wry};
use timecode::TimecodeStatus;

const SUPERVISOR_POLL_INTERVAL: Duration = Duration::from_secs(2);
const COORDINATOR_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MENU_LINE_LIMIT: usize = 78;
const DEVICE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const TIMECODE_TICK_INTERVAL: Duration = Duration::from_millis(100);
const TIMECODE_STATUS_EVENT: &str = "timecode-status";
const SNAPSHOT_EVENT: &str = "app-snapshot";
const STATUS_REPORT_EVENT: &str = "status-report";
const CRASH_REPORT_FIRST_SCAN_DELAY: Duration = Duration::from_secs(5);

/// Picks one line of the tray menu.
type TrayItem = fn(&tray::TrayHandles) -> &MenuItem<Wry>;

struct AppState {
    settings: Mutex<AppSettings>,
    settings_notice: Mutex<Option<String>>,
    settings_store: SettingsStore,
    state_store: StateStore,
    arming_override: Mutex<ArmingOverride>,
    night_state: Mutex<NightSessionState>,
    coordinator: Mutex<CoordinatorLink>,
    supervisor: Mutex<SupervisorStatus>,
    supervision_runtime: Mutex<SupervisionState>,
    tray_handles: Mutex<Option<tray::TrayHandles>>,
    device_cache: Arc<audio_devices::DeviceCache>,
    capture: CaptureManager,
    crash_reports: Mutex<CrashReportStatus>,
    status_report: Mutex<StatusReport>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppSnapshot {
    settings: AppSettings,
    capabilities: Vec<capabilities::CapabilityCandidate>,
    night_state: NightSessionState,
    coordinator: CoordinatorStatus,
    arming_override: ArmingOverride,
    effective_armed: bool,
    arming_reason: String,
    supervisor: SupervisorStatus,
    timecode: TimecodeStatus,
    settings_notice: Option<String>,
    coordinator_token_set: bool,
    crash_reports: CrashReportStatus,
    status_report: StatusReport,
}

impl AppState {
    fn snapshot(&self) -> Result<AppSnapshot, String> {
        let mut settings = self
            .settings
            .lock()
            .map_err(|_| "settings lock is poisoned")?
            .clone();
        // The window never receives the token itself, only whether one is saved.
        let coordinator_token_set = !settings.coordinator_token.is_empty();
        settings.coordinator_token = Secret::default();
        let crash_reports = self
            .crash_reports
            .lock()
            .map_err(|_| "crash-report lock is poisoned")?
            .clone();
        let night_guard = self
            .night_state
            .lock()
            .map_err(|_| "night-state lock is poisoned")?;
        let override_guard = self
            .arming_override
            .lock()
            .map_err(|_| "arming-override lock is poisoned")?;
        let night_state = *night_guard;
        let arming_override = *override_guard;
        drop(override_guard);
        drop(night_guard);
        let arming = arming::resolve(settings.arming_policy, night_state, arming_override);
        let capabilities = capabilities::derive(&settings);
        let supervisor = self
            .supervisor
            .lock()
            .map_err(|_| "supervisor lock is poisoned")?
            .clone();
        let timecode = self.timecode_status(&settings);
        let status_report = self
            .status_report
            .lock()
            .map_err(|_| "status-report lock is poisoned")?
            .clone();
        let coordinator = self
            .coordinator
            .lock()
            .map_err(|_| "coordinator lock is poisoned")?
            .status(capture::now_ms());
        let settings_notice = self
            .settings_notice
            .lock()
            .map_err(|_| "settings-notice lock is poisoned")?
            .clone();

        Ok(AppSnapshot {
            settings,
            capabilities,
            night_state,
            coordinator,
            arming_override,
            effective_armed: arming.armed,
            arming_reason: arming.reason,
            supervisor,
            timecode,
            settings_notice,
            coordinator_token_set,
            crash_reports,
            status_report,
        })
    }

    fn poll_supervisor(&self, system: &mut System) {
        let settings = match self.settings.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => return,
        };
        let night_guard = match self.night_state.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let override_guard = match self.arming_override.lock() {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let night_state = *night_guard;
        let arming_override = *override_guard;
        drop(override_guard);
        drop(night_guard);
        let decision = arming::resolve(settings.arming_policy, night_state, arming_override);

        let runtime = match self.supervision_runtime.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => return,
        };

        let (status, next_runtime) = supervisor::tick(
            &settings.resolume,
            decision.armed,
            system,
            &runtime,
            Instant::now(),
        );
        let timecode = self.timecode_status(&settings);
        let coordinator_reason = self.coordinator_reason();
        self.refresh_tray(
            decision.armed,
            &decision.reason,
            &coordinator_reason,
            &status.reason,
            &timecode,
        );

        if let Ok(mut guard) = self.supervision_runtime.lock() {
            *guard = next_runtime;
        }
        if let Ok(mut guard) = self.supervisor.lock() {
            *guard = status;
        }
    }

    fn refresh_tray(
        &self,
        armed: bool,
        arming_reason: &str,
        coordinator_reason: &str,
        supervisor_reason: &str,
        timecode: &TimecodeStatus,
    ) {
        let status_reports = self
            .status_report
            .lock()
            .map(|report| report.reason.clone())
            .unwrap_or_default();
        let crash_reports = self
            .crash_reports
            .lock()
            .map(|status| status.reason.clone())
            .unwrap_or_default();
        let armed = if armed { "Armed" } else { "Disarmed" };
        self.set_tray_text(&[
            (|tray| &tray.armed_item, format!("{armed}: {arming_reason}")),
            (
                |tray| &tray.coordinator_item,
                menu_line("Coordinator", coordinator_reason),
            ),
            (
                |tray| &tray.supervisor_item,
                menu_line("Resolume", supervisor_reason),
            ),
            (
                |tray| &tray.timecode_item,
                menu_line("LTC", &timecode.reason),
            ),
            (
                |tray| &tray.timecode_rate_item,
                menu_line("LTC rate", &timecode.frame_rate_text),
            ),
            (
                |tray| &tray.status_report_item,
                menu_line("Status reports", &status_reports),
            ),
            (
                |tray| &tray.crash_report_item,
                menu_line("Crash reports", &crash_reports),
            ),
        ]);
    }

    /// The only place that changes tray text. `set_text` waits for the main
    /// thread, so the caller must hold no application lock.
    fn set_tray_text(&self, lines: &[(TrayItem, String)]) {
        locks::assert_none_held();
        let Some(handles) = self.tray_handles() else {
            return;
        };
        for (item, text) in lines {
            let _ = item(&handles).set_text(text);
        }
    }

    fn tray_handles(&self) -> Option<tray::TrayHandles> {
        let guard = self.tray_handles.lock().ok()?;
        guard.as_ref().cloned()
    }

    fn report_tray_error(&self, error: &str) {
        self.set_tray_text(&[(|tray| &tray.armed_item, menu_line("Warning", error))]);
    }

    fn timecode_status(&self, settings: &AppSettings) -> TimecodeStatus {
        let settings_status = TimecodeStatus::from_settings(
            &settings.timecode,
            self.device_cache.devices().as_deref(),
        );
        let observation = self.capture.observation();
        let expected = self
            .status_report
            .lock()
            .map(|report| report.expected_rate(&settings.coordinator_url))
            .unwrap_or_default();
        TimecodeStatus::combine(settings_status, Some(&observation), capture::now_ms())
            .with_expected_rate(expected)
    }

    fn reconfigure_capture(&self, settings: &TimecodeSettings) {
        self.capture.configure(capture_target(settings));
    }

    fn apply_override(&self, value: ArmingOverride) -> Result<AppSnapshot, String> {
        let mut arming_override = self
            .arming_override
            .lock()
            .map_err(|_| "arming-override lock is poisoned")?;
        let saved = self.state_store.save(value);
        // A disarm is honoured even when it cannot be saved; an arm is not.
        let applied = saved.is_ok() || value == ArmingOverride::DisarmUntilNextNight;
        if applied {
            *arming_override = value;
        }
        drop(arming_override);
        let snapshot = self.snapshot()?;
        if applied {
            self.refresh_tray(
                snapshot.effective_armed,
                &snapshot.arming_reason,
                &snapshot.coordinator.reason,
                &snapshot.supervisor.reason,
                &snapshot.timecode,
            );
        }
        match saved {
            Ok(()) => Ok(snapshot),
            Err(error) => Err(unsaved_override_message(value, &error)),
        }
    }

    fn coordinator_reason(&self) -> String {
        self.coordinator
            .lock()
            .map(|link| link.status(capture::now_ms()).reason)
            .unwrap_or_else(|_| "The coordinator connection state could not be read.".into())
    }

    /// Polls the coordinator once. Returns true when the night state or the
    /// connection state changed, so the caller can push a fresh snapshot.
    fn poll_coordinator(&self, agent: &ureq::Agent) -> bool {
        let configured_url = match self.settings.lock() {
            Ok(guard) => guard.coordinator_url.clone(),
            Err(_) => return false,
        };
        let (base_url, retargeted, before) = {
            let Ok(mut link) = self.coordinator.lock() else {
                return false;
            };
            let before = link.status(0).state;
            let retargeted = link.retarget(&configured_url);
            (link.base_url().to_string(), retargeted, before)
        };
        if retargeted && let Ok(mut night) = self.night_state.lock() {
            *night = NightSessionState::Unknown;
        }
        if base_url.is_empty() {
            return retargeted;
        }

        let result = coordinator::fetch_night_session(agent, &base_url);
        let night_changed = {
            let Ok(mut link) = self.coordinator.lock() else {
                return false;
            };
            if link.base_url() != base_url {
                return true;
            }
            match result {
                Ok(observed) => {
                    link.record_success(observed);
                    drop(link);
                    let previous = self.night_state.lock().map(|night| *night).ok();
                    let changed = previous != Some(observed);
                    if changed {
                        // The night state applies even when the expired override cannot be saved.
                        let _ = self.apply_night_state(observed);
                    }
                    changed
                }
                Err(error) => {
                    link.record_failure(error, capture::now_ms());
                    false
                }
            }
        };
        let after = self
            .coordinator
            .lock()
            .map(|link| link.status(0).state)
            .unwrap_or(before);
        retargeted || night_changed || before != after
    }

    fn upload_config(&self) -> Option<UploadConfig> {
        let settings = self.settings.lock().ok()?;
        Some(UploadConfig {
            enabled: settings.crash_reports.enabled,
            base_url: coordinator::normalize_base_url(&settings.coordinator_url),
            token: settings.coordinator_token.expose().to_string(),
            companion_id: coordinator::normalize_companion_id(&settings.companion_name),
            executable_prefix: crash_reports::executable_prefix(
                &settings.resolume.application_path,
            ),
        })
    }

    /// Runs one crash-report scan. Returns true when the status changed.
    fn scan_crash_reports(&self, reporter: &mut CrashReporter, agent: &ureq::Agent) -> bool {
        let Some(config) = self.upload_config() else {
            return false;
        };
        let status = reporter.scan(
            &config,
            &crash_reports::report_folders(),
            capture::now_ms(),
            &mut |report| {
                crash_reports::upload(
                    agent,
                    &config.base_url,
                    &config.token,
                    &config.companion_id,
                    report,
                )
            },
        );
        let Ok(mut current) = self.crash_reports.lock() else {
            return false;
        };
        let changed = current.reason != status.reason
            || current.sent_count != status.sent_count
            || current.last_error != status.last_error;
        *current = status;
        changed
    }

    fn status_target(&self) -> Option<Target> {
        let settings = self.settings.lock().ok()?;
        Some(Target {
            base_url: coordinator::normalize_base_url(&settings.coordinator_url),
            token: settings.coordinator_token.expose().to_string(),
            companion_name: settings.companion_name.clone(),
        })
    }

    /// Sends the newest status when one is due. Holds no lock while the
    /// request runs. Returns true when the reporting state was updated.
    fn report_status(
        &self,
        reporter: &mut StatusReporter,
        agent: &ureq::Agent,
        now: Instant,
    ) -> bool {
        let Some(target) = self.status_target() else {
            return false;
        };
        let retargeted = reporter.retarget(target.clone());
        if retargeted {
            self.publish_status_report(reporter);
        }
        let Ok(snapshot) = self.snapshot() else {
            return retargeted;
        };
        let body = status_report::build_body(&snapshot);
        let Some(timeout) = reporter.due(&body, now) else {
            return retargeted;
        };
        let outcome = status_report::send(agent, &target, &body, timeout);
        // An answer to settings that changed meanwhile says nothing about the new ones.
        if self.status_target().as_ref() != Some(&target) {
            return retargeted;
        }
        reporter.record(body, now, outcome, capture::now_ms());
        self.publish_status_report(reporter);
        true
    }

    fn publish_status_report(&self, reporter: &StatusReporter) {
        if let Ok(mut report) = self.status_report.lock() {
            *report = reporter.report().clone();
        }
    }

    fn apply_night_state(&self, next: NightSessionState) -> Result<(), String> {
        let mut night_state = self
            .night_state
            .lock()
            .map_err(|_| "night-state lock is poisoned")?;
        let mut arming_override = self
            .arming_override
            .lock()
            .map_err(|_| "arming-override lock is poisoned")?;
        let previous = *night_state;
        let resolved_override = arming::expire_override(previous, next, *arming_override);
        *night_state = next;
        *arming_override = resolved_override;
        drop(arming_override);
        drop(night_state);
        self.state_store.save(resolved_override)
    }
}

fn capture_target(settings: &TimecodeSettings) -> Option<CaptureTarget> {
    if !settings.enabled || settings.channel == 0 {
        return None;
    }
    let device_id = settings.device_id.trim();
    if device_id.is_empty() {
        return None;
    }
    Some(CaptureTarget {
        device_id: device_id.to_string(),
        channel: settings.channel,
    })
}

fn unsaved_override_message(value: ArmingOverride, error: &str) -> String {
    let fact = match value {
        ArmingOverride::DisarmUntilNextNight => {
            "Relaunching is disarmed until the companion quits. The choice could not be saved, so disarm again after a restart"
        }
        ArmingOverride::ArmUntilNightEnds => {
            "Relaunching was not armed. The choice could not be saved, so try again"
        }
        ArmingOverride::None => {
            "The override was not cleared. The change could not be saved, so try again"
        }
    };
    format!("{fact}: {error}")
}

fn menu_line(label: &str, reason: &str) -> String {
    let mut line = format!("{label}: {reason}");
    if line.chars().count() > MENU_LINE_LIMIT {
        line = line.chars().take(MENU_LINE_LIMIT - 1).collect();
        line.push('\u{2026}');
    }
    line
}

#[tauri::command]
fn get_snapshot(state: State<'_, AppState>) -> Result<AppSnapshot, String> {
    state.snapshot()
}

#[tauri::command]
fn save_settings(
    mut settings: AppSettings,
    clear_coordinator_token: Option<bool>,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    // The window never holds the saved token, so a blank field means keep it.
    if settings.coordinator_token.is_empty() && clear_coordinator_token != Some(true) {
        settings.coordinator_token = state
            .settings
            .lock()
            .map_err(|_| "settings lock is poisoned")?
            .coordinator_token
            .clone();
    }
    settings.validate()?;
    state.settings_store.save(&settings)?;
    state.reconfigure_capture(&settings.timecode);
    *state
        .settings_notice
        .lock()
        .map_err(|_| "settings-notice lock is poisoned")? = None;
    *state
        .settings
        .lock()
        .map_err(|_| "settings lock is poisoned")? = settings;
    state.snapshot()
}

#[tauri::command]
fn set_arming_override(
    value: ArmingOverride,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    let result = state.apply_override(value);
    // A disarm that could not be saved is still in force, so the window must show it.
    if result.is_err()
        && let Ok(snapshot) = state.snapshot()
    {
        let _ = app.emit(SNAPSHOT_EVENT, &snapshot);
    }
    result
}

#[tauri::command]
fn list_audio_inputs(state: State<'_, AppState>) -> Vec<AudioInputDevice> {
    state.device_cache.devices().unwrap_or_default()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .map_err(|error| error.to_string())?;
            let settings_store = SettingsStore::new(config_dir.clone());
            let loaded = settings_store
                .load()
                .map_err(|error| format!("could not load settings: {error}"))?;
            let settings = loaded.settings;
            let state_store = StateStore::new(config_dir.clone());
            let arming_override = state_store
                .load()
                .map_err(|error| format!("could not load saved state: {error}"))?;
            let decision = arming::resolve(
                settings.arming_policy,
                NightSessionState::Unknown,
                arming_override,
            );
            let device_cache = Arc::new(audio_devices::DeviceCache::new());
            let devices_ready =
                audio_devices::spawn_refresh(Arc::clone(&device_cache), DEVICE_REFRESH_INTERVAL);
            audio_devices::await_first_enumeration(&devices_ready);
            let initial_timecode = TimecodeStatus::from_settings(
                &settings.timecode,
                device_cache.devices().as_deref(),
            );
            let initial_timecode_settings = settings.timecode.clone();
            let mut system = System::new();
            let (initial_status, initial_runtime) = supervisor::tick(
                &settings.resolume,
                decision.armed,
                &mut system,
                &SupervisionState::default(),
                Instant::now(),
            );
            app.manage(AppState {
                settings: Mutex::new(settings),
                settings_notice: Mutex::new(loaded.notice),
                settings_store,
                state_store,
                arming_override: Mutex::new(arming_override),
                night_state: Mutex::new(NightSessionState::Unknown),
                coordinator: Mutex::new(CoordinatorLink::default()),
                supervisor: Mutex::new(initial_status.clone()),
                supervision_runtime: Mutex::new(initial_runtime),
                tray_handles: Mutex::new(None),
                device_cache,
                capture: CaptureManager::start(),
                crash_reports: Mutex::new(CrashReportStatus::starting()),
                status_report: Mutex::new(StatusReport::starting()),
            });

            app.state::<AppState>()
                .reconfigure_capture(&initial_timecode_settings);

            #[cfg(target_os = "macos")]
            app.handle()
                .set_activation_policy(tauri::ActivationPolicy::Accessory)?;

            let tray_handles = tray::build(app.handle())?;
            *app.state::<AppState>()
                .tray_handles
                .lock()
                .map_err(|_| "tray lock is poisoned")? = Some(tray_handles);
            app.state::<AppState>().refresh_tray(
                decision.armed,
                &decision.reason,
                &app.state::<AppState>().coordinator_reason(),
                &initial_status.reason,
                &initial_timecode,
            );

            if let Some(window) = app.get_webview_window("main") {
                let close_window = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = close_window.set_skip_taskbar(true);
                        let _ = close_window.hide();
                    }
                });
            }

            let handle: AppHandle = app.handle().clone();
            std::thread::spawn(move || {
                let mut system = system;
                loop {
                    std::thread::sleep(SUPERVISOR_POLL_INTERVAL);
                    let state = handle.state::<AppState>();
                    state.poll_supervisor(&mut system);
                }
            });

            let coordinator_handle: AppHandle = app.handle().clone();
            std::thread::spawn(move || {
                let agent = coordinator::http_agent();
                loop {
                    let state = coordinator_handle.state::<AppState>();
                    if state.poll_coordinator(&agent)
                        && let Ok(snapshot) = state.snapshot()
                    {
                        let _ = coordinator_handle.emit(SNAPSHOT_EVENT, &snapshot);
                    }
                    std::thread::sleep(COORDINATOR_POLL_INTERVAL);
                }
            });

            let crash_handle: AppHandle = app.handle().clone();
            std::thread::spawn(move || {
                let agent = crash_reports::http_agent();
                let mut reporter = CrashReporter::new(config_dir);
                std::thread::sleep(CRASH_REPORT_FIRST_SCAN_DELAY);
                loop {
                    let state = crash_handle.state::<AppState>();
                    if state.scan_crash_reports(&mut reporter, &agent)
                        && let Ok(snapshot) = state.snapshot()
                    {
                        let _ = crash_handle.emit(SNAPSHOT_EVENT, &snapshot);
                    }
                    std::thread::sleep(crash_reports::SCAN_INTERVAL);
                }
            });

            let status_handle: AppHandle = app.handle().clone();
            std::thread::spawn(move || {
                let agent = status_report::http_agent();
                let mut reporter = StatusReporter::new();
                loop {
                    let state = status_handle.state::<AppState>();
                    if state.report_status(&mut reporter, &agent, Instant::now()) {
                        let _ = status_handle.emit(STATUS_REPORT_EVENT, reporter.report());
                    }
                    std::thread::sleep(status_report::TICK);
                }
            });

            let timecode_handle: AppHandle = app.handle().clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(TIMECODE_TICK_INTERVAL);
                    let state = timecode_handle.state::<AppState>();
                    let Ok(settings) = state.settings.lock() else {
                        continue;
                    };
                    let timecode = state.timecode_status(&settings);
                    drop(settings);
                    let _ = timecode_handle.emit(TIMECODE_STATUS_EVENT, timecode);
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            save_settings,
            set_arming_override,
            list_audio_inputs
        ])
        .run(tauri::generate_context!())
        .expect("error while running showmesh-companion");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn temp_state() -> AppState {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "showmesh-companion-lib-test-{}-{id}",
            std::process::id()
        ));
        AppState {
            settings: Mutex::new(AppSettings::default()),
            settings_notice: Mutex::new(None),
            settings_store: SettingsStore::new(dir.clone()),
            state_store: StateStore::new(dir),
            arming_override: Mutex::new(ArmingOverride::None),
            night_state: Mutex::new(NightSessionState::Unknown),
            coordinator: Mutex::new(CoordinatorLink::default()),
            supervisor: Mutex::new(SupervisorStatus::not_configured()),
            supervision_runtime: Mutex::new(SupervisionState::default()),
            tray_handles: Mutex::new(None),
            device_cache: Arc::new(audio_devices::DeviceCache::new()),
            capture: CaptureManager::start(),
            crash_reports: Mutex::new(CrashReportStatus::starting()),
            status_report: Mutex::new(StatusReport::starting()),
        }
    }

    fn temp_state_that_cannot_save() -> AppState {
        let mut state = temp_state();
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let blocker = std::env::temp_dir().join(format!(
            "showmesh-companion-lib-test-blocker-{}-{id}",
            std::process::id()
        ));
        std::fs::write(&blocker, b"not a directory").unwrap();
        state.state_store = StateStore::new(blocker.join("config"));
        state
    }

    #[test]
    fn the_snapshot_reports_a_saved_token_without_revealing_it() {
        let state = temp_state();
        state.settings.lock().unwrap().coordinator_token = Secret::new("smt_very_secret");

        let snapshot = state.snapshot().unwrap();

        assert!(snapshot.coordinator_token_set);
        assert!(snapshot.settings.coordinator_token.is_empty());
        let wire = serde_json::to_string(&snapshot).unwrap();
        assert!(!wire.contains("very_secret"));
    }

    fn refresh_tray_of(state: &AppState) {
        let timecode = TimecodeStatus::disabled();
        state.refresh_tray(false, "a", "b", "c", &timecode);
    }

    #[test]
    fn the_tray_is_refreshed_with_no_application_lock_held() {
        let state = temp_state();
        refresh_tray_of(&state);
        state.poll_supervisor(&mut System::new());
        state.report_tray_error("x");
        state.apply_override(ArmingOverride::None).unwrap();
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "an application lock is held")]
    fn refreshing_the_tray_under_a_lock_is_caught() {
        let state = temp_state();
        let _guard = state.night_state.lock().unwrap();
        refresh_tray_of(&state);
    }

    #[test]
    fn a_disarm_that_cannot_be_saved_still_stops_relaunching() {
        let state = temp_state_that_cannot_save();
        state.settings.lock().unwrap().arming_policy = arming::ArmingPolicy::AlwaysArmed;

        let Err(message) = state.apply_override(ArmingOverride::DisarmUntilNextNight) else {
            panic!("the failed save was not reported");
        };

        assert!(message.starts_with("Relaunching is disarmed until the companion quits"));
        assert_eq!(
            *state.arming_override.lock().unwrap(),
            ArmingOverride::DisarmUntilNextNight
        );
        assert!(!state.snapshot().unwrap().effective_armed);
    }

    #[test]
    fn an_arm_that_cannot_be_saved_is_not_applied() {
        let state = temp_state_that_cannot_save();

        let Err(message) = state.apply_override(ArmingOverride::ArmUntilNightEnds) else {
            panic!("the failed save was not reported");
        };

        assert!(message.starts_with("Relaunching was not armed"));
        assert_eq!(*state.arming_override.lock().unwrap(), ArmingOverride::None);
        assert!(!state.snapshot().unwrap().effective_armed);
    }

    #[test]
    fn clearing_a_disarm_that_cannot_be_saved_keeps_the_disarm() {
        let state = temp_state_that_cannot_save();
        *state.arming_override.lock().unwrap() = ArmingOverride::DisarmUntilNextNight;

        assert!(state.apply_override(ArmingOverride::None).is_err());

        assert_eq!(
            *state.arming_override.lock().unwrap(),
            ArmingOverride::DisarmUntilNextNight
        );
    }

    /// Serves one canned night-session answer per accepted connection, then closes.
    fn coordinator_answering(states: &'static [&'static str]) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for state in states {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let body = format!(
                    r#"{{"serverTime":"2026-10-14T18:00:00Z","session":{{"state":"{state}"}}}}"#
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        address
    }

    fn following(state: &AppState, address: &str) {
        let mut settings = state.settings.lock().unwrap();
        settings.coordinator_url = address.to_string();
        settings.arming_policy = arming::ArmingPolicy::FollowShowNight;
    }

    #[test]
    fn a_live_night_on_the_coordinator_arms_supervision() {
        let state = temp_state();
        following(&state, &coordinator_answering(&["live"]));

        assert!(state.poll_coordinator(&coordinator::http_agent()));

        let snapshot = state.snapshot().unwrap();
        assert_eq!(snapshot.night_state, NightSessionState::Live);
        assert!(snapshot.effective_armed);
        assert_eq!(
            snapshot.coordinator.state,
            coordinator::LinkState::Connected
        );
    }

    #[test]
    fn losing_the_coordinator_mid_night_keeps_supervision_armed() {
        let state = temp_state();
        following(&state, &coordinator_answering(&["live"]));
        let agent = coordinator::http_agent();
        state.poll_coordinator(&agent);

        assert!(state.poll_coordinator(&agent));

        let snapshot = state.snapshot().unwrap();
        assert_eq!(snapshot.night_state, NightSessionState::Live);
        assert!(snapshot.effective_armed);
        assert_eq!(
            snapshot.coordinator.state,
            coordinator::LinkState::Unreachable
        );
        assert!(snapshot.coordinator.holding);
    }

    #[test]
    fn a_coordinator_never_reached_leaves_supervision_disarmed() {
        let state = temp_state();
        following(&state, &coordinator_answering(&[]));

        state.poll_coordinator(&coordinator::http_agent());

        let snapshot = state.snapshot().unwrap();
        assert_eq!(snapshot.night_state, NightSessionState::Unknown);
        assert!(!snapshot.effective_armed);
        assert_eq!(
            snapshot.coordinator.state,
            coordinator::LinkState::NeverConnected
        );
    }

    #[test]
    fn the_night_ending_on_the_coordinator_expires_an_arm_override() {
        let state = temp_state();
        following(&state, &coordinator_answering(&["fading-out", "stopped"]));
        let agent = coordinator::http_agent();
        state.poll_coordinator(&agent);
        state
            .apply_override(ArmingOverride::ArmUntilNightEnds)
            .unwrap();

        state.poll_coordinator(&agent);

        let snapshot = state.snapshot().unwrap();
        assert_eq!(snapshot.night_state, NightSessionState::Stopped);
        assert_eq!(snapshot.arming_override, ArmingOverride::None);
        assert!(!snapshot.effective_armed);
    }

    #[test]
    fn clearing_the_coordinator_address_drops_the_held_state() {
        let state = temp_state();
        following(&state, &coordinator_answering(&["live"]));
        state.poll_coordinator(&coordinator::http_agent());

        state.settings.lock().unwrap().coordinator_url.clear();
        assert!(state.poll_coordinator(&coordinator::http_agent()));

        let snapshot = state.snapshot().unwrap();
        assert_eq!(snapshot.night_state, NightSessionState::Unknown);
        assert!(!snapshot.effective_armed);
        assert_eq!(
            snapshot.coordinator.state,
            coordinator::LinkState::NotConfigured
        );
    }

    #[test]
    fn apply_night_state_expires_override_across_night_boundary() {
        let state = temp_state();
        state
            .state_store
            .save(ArmingOverride::ArmUntilNightEnds)
            .unwrap();
        *state.night_state.lock().unwrap() = NightSessionState::FadingOut;
        *state.arming_override.lock().unwrap() = ArmingOverride::ArmUntilNightEnds;

        state.apply_night_state(NightSessionState::Stopped).unwrap();

        assert_eq!(
            *state.night_state.lock().unwrap(),
            NightSessionState::Stopped
        );
        assert_eq!(*state.arming_override.lock().unwrap(), ArmingOverride::None);
        assert_eq!(state.state_store.load().unwrap(), ArmingOverride::None);
    }

    #[test]
    fn apply_night_state_keeps_override_across_a_non_boundary_transition() {
        let state = temp_state();
        state
            .state_store
            .save(ArmingOverride::ArmUntilNightEnds)
            .unwrap();
        *state.night_state.lock().unwrap() = NightSessionState::Preshow;
        *state.arming_override.lock().unwrap() = ArmingOverride::ArmUntilNightEnds;

        state.apply_night_state(NightSessionState::Live).unwrap();

        assert_eq!(*state.night_state.lock().unwrap(), NightSessionState::Live);
        assert_eq!(
            *state.arming_override.lock().unwrap(),
            ArmingOverride::ArmUntilNightEnds
        );
        assert_eq!(
            state.state_store.load().unwrap(),
            ArmingOverride::ArmUntilNightEnds
        );
    }
    /// A coordinator stub that keeps every request and gives the current
    /// answer. `None` closes the connection without answering.
    struct StatusStub {
        address: String,
        requests: Arc<Mutex<Vec<String>>>,
        answer: Arc<Mutex<Option<(u16, String)>>>,
    }

    impl StatusStub {
        fn start(answer: Option<(u16, String)>) -> Self {
            use std::io::{BufRead, BufReader, Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let stub = Self {
                address: format!("http://{}", listener.local_addr().unwrap()),
                requests: Arc::default(),
                answer: Arc::new(Mutex::new(answer)),
            };
            let (requests, answer) = (Arc::clone(&stub.requests), Arc::clone(&stub.answer));
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut reader = BufReader::new(stream.unwrap());
                    let (mut request, mut length) = (String::new(), 0);
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                        request.push_str(&line);
                        if line.trim().is_empty() {
                            break;
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    request.push_str(&String::from_utf8(body).unwrap());
                    requests.lock().unwrap().push(request);
                    if let Some((code, body)) = answer.lock().unwrap().clone() {
                        let _ = write!(
                            reader.get_mut(),
                            "HTTP/1.1 {code} Stub\r\nLocation: /elsewhere\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    }
                }
            });
            stub
        }

        fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        fn last_body(&self) -> serde_json::Value {
            let requests = self.requests.lock().unwrap();
            let (_, body) = requests.last().unwrap().split_once("\r\n\r\n").unwrap();
            serde_json::from_str(body).unwrap()
        }
    }

    fn received(rate: &str) -> Option<(u16, String)> {
        Some((
            200,
            format!(
                r#"{{"serverTime":"2026-12-24T18:00:00Z","reportIntervalSeconds":5,"notReportingAfterSeconds":15,"showTimecode":{{"state":"set","frameRate":"{rate}"}}}}"#
            ),
        ))
    }

    /// Drives the reporter with a made-up clock, one tick at a time.
    struct Reporting {
        state: AppState,
        reporter: StatusReporter,
        agent: ureq::Agent,
        now: Instant,
    }

    impl Reporting {
        fn to(stub: &StatusStub) -> Self {
            let state = temp_state();
            {
                let mut settings = state.settings.lock().unwrap();
                settings.coordinator_url = stub.address.clone();
                settings.coordinator_token = Secret::new("smt_very_secret");
            }
            Self {
                state,
                reporter: StatusReporter::new(),
                agent: status_report::http_agent(),
                now: Instant::now(),
            }
        }

        fn run_for(&mut self, duration: Duration) {
            let end = self.now + duration;
            while self.now < end {
                self.state
                    .report_status(&mut self.reporter, &self.agent, self.now);
                self.now += status_report::TICK;
            }
        }

        fn report(&self) -> StatusReport {
            self.state.status_report.lock().unwrap().clone()
        }
    }

    use status_report::StatusReportState;

    #[test]
    fn a_status_is_sent_at_the_coordinators_interval_with_the_token() {
        let stub = StatusStub::start(received("25"));
        let mut reporting = Reporting::to(&stub);

        reporting.run_for(Duration::from_secs(20));

        assert_eq!(stub.count(), 4);
        let request = stub.requests.lock().unwrap()[0].clone();
        assert!(request.starts_with("POST /api/v1/companion-status "));
        assert!(request.contains("Authorization: Bearer smt_very_secret"));
        assert!(!stub.last_body().to_string().contains("very_secret"));
        assert_eq!(reporting.report().state, StatusReportState::Reporting);
        let wire = serde_json::to_string(&reporting.state.snapshot().unwrap()).unwrap();
        assert!(!wire.contains("very_secret"));
    }

    #[test]
    fn a_change_is_sent_soon_but_not_more_than_once_a_second() {
        let stub = StatusStub::start(received("25"));
        let mut reporting = Reporting::to(&stub);
        reporting.run_for(Duration::from_secs(2));
        assert_eq!(stub.count(), 1);

        reporting.state.settings.lock().unwrap().arming_policy = arming::ArmingPolicy::AlwaysArmed;
        reporting.run_for(status_report::TICK);
        assert_eq!(stub.count(), 2);
        assert_eq!(stub.last_body()["arming"]["armed"], true);

        for tick in 0..12 {
            reporting.state.settings.lock().unwrap().arming_policy = if tick % 2 == 0 {
                arming::ArmingPolicy::AlwaysDisarmed
            } else {
                arming::ArmingPolicy::AlwaysArmed
            };
            reporting.run_for(status_report::TICK);
        }
        assert!(stub.count() <= 5, "{} requests", stub.count());
    }

    #[test]
    fn after_an_outage_only_the_newest_status_is_sent() {
        let stub = StatusStub::start(received("25"));
        let mut reporting = Reporting::to(&stub);
        reporting.run_for(Duration::from_secs(1));

        *stub.answer.lock().unwrap() = None;
        for name in ["First", "Second", "Third"] {
            reporting.state.settings.lock().unwrap().companion_name = name.into();
            reporting.run_for(Duration::from_secs(1));
        }
        assert_eq!(
            reporting.report().state,
            StatusReportState::CoordinatorUnreachable
        );
        reporting.state.supervisor.lock().unwrap().reason = "newest".into();
        let during = stub.count();

        *stub.answer.lock().unwrap() = received("25");
        reporting.run_for(Duration::from_secs(5));

        assert_eq!(stub.count(), during + 1);
        assert_eq!(stub.last_body()["name"], "Third");
        assert_eq!(stub.last_body()["resolumeSupervision"]["reason"], "newest");
        assert_eq!(reporting.report().state, StatusReportState::Reporting);
    }

    #[test]
    fn an_answer_that_will_not_change_is_retried_once_a_minute() {
        for (code, expected) in [
            (401, StatusReportState::TokenRejected),
            (403, StatusReportState::TokenRejected),
            (404, StatusReportState::NotSupported),
            (400, StatusReportState::Refused),
            (409, StatusReportState::Refused),
            (413, StatusReportState::Refused),
        ] {
            let stub = StatusStub::start(Some((code, String::new())));
            let mut reporting = Reporting::to(&stub);
            reporting.run_for(Duration::from_secs(30));
            reporting.state.settings.lock().unwrap().arming_policy =
                arming::ArmingPolicy::AlwaysArmed;
            reporting.run_for(Duration::from_secs(29));
            assert_eq!(stub.count(), 1, "HTTP {code}");
            assert_eq!(reporting.report().state, expected);
            reporting.run_for(Duration::from_secs(2));
            assert_eq!(stub.count(), 2, "HTTP {code} is tried again after 60 s");

            *stub.answer.lock().unwrap() = received("25");
            reporting.state.settings.lock().unwrap().coordinator_token = Secret::new("smt_new");
            reporting.run_for(status_report::TICK);
            assert_eq!(stub.count(), 3, "a new token is tried at once");
            assert_eq!(reporting.report().state, StatusReportState::Reporting);
        }
    }

    #[test]
    fn a_redirect_is_not_followed_and_not_taken_as_received() {
        let stub = StatusStub::start(Some((301, String::new())));
        let mut reporting = Reporting::to(&stub);
        reporting.run_for(status_report::TICK);
        assert_eq!(stub.count(), 1);
        assert_eq!(
            reporting.report().state,
            StatusReportState::CoordinatorError
        );
    }

    #[test]
    fn a_coordinator_that_never_answers_holds_nothing_up() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stub = StatusStub {
            address: format!("http://{}", listener.local_addr().unwrap()),
            requests: Arc::default(),
            answer: Arc::default(),
        };
        let mut reporting = Reporting::to(&stub);
        let state = &reporting.state;
        let started = Instant::now();
        std::thread::scope(|scope| {
            let sending = scope.spawn(|| {
                state.report_status(&mut reporting.reporter, &reporting.agent, started);
                started.elapsed()
            });
            let connection = listener.accept().unwrap();
            state.snapshot().unwrap();
            state.poll_supervisor(&mut System::new());
            state
                .apply_override(ArmingOverride::DisarmUntilNextNight)
                .unwrap();
            assert!(!sending.is_finished(), "the request was still waiting");
            assert!(sending.join().unwrap() < Duration::from_secs(5));
            drop(connection);
        });
        assert_eq!(
            reporting.report().state,
            StatusReportState::CoordinatorUnreachable
        );
    }

    /// Run against a disposable coordinator with
    /// `SHOWMESH_TEST_COORDINATOR_URL=... SHOWMESH_TEST_COMPANION_TOKEN=... cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn reports_to_a_running_coordinator() {
        let variable = |name| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let state = temp_state();
        {
            let mut settings = state.settings.lock().unwrap();
            settings.companion_name = "Bench Companion".into();
            settings.coordinator_url = variable("SHOWMESH_TEST_COORDINATOR_URL");
            settings.coordinator_token = Secret::new(variable("SHOWMESH_TEST_COMPANION_TOKEN"));
        }
        let agent = status_report::http_agent();
        state.report_status(&mut StatusReporter::new(), &agent, Instant::now());

        let report = state.status_report.lock().unwrap().clone();
        assert_eq!(
            report.state,
            StatusReportState::Reporting,
            "{}",
            report.reason
        );
        println!("{}", state.snapshot().unwrap().timecode.frame_rate_text);
    }

    #[test]
    fn a_new_address_drops_the_old_shows_rate_at_once() {
        let stub = StatusStub::start(received("25"));
        let mut reporting = Reporting::to(&stub);
        reporting.run_for(status_report::TICK);
        let text = |state: &AppState| state.snapshot().unwrap().timecode.frame_rate_text;
        assert!(text(&reporting.state).contains("no timecode is being read"));

        reporting.state.settings.lock().unwrap().coordinator_url = "http://other:8080".into();

        assert!(text(&reporting.state).contains("has not given the show's rate"));
    }
}
