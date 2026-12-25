import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type ArmingPolicy = "follow-show-night" | "always-armed" | "always-disarmed";
type ArmingOverride = "none" | "arm-until-night-ends" | "disarm-until-next-night";

interface Settings {
  companionName: string;
  coordinatorUrl: string;
  coordinatorToken: string;
  armingPolicy: ArmingPolicy;
  launchAtLogin: boolean;
  resolume: { enabled: boolean; applicationPath: string };
  timecode: { enabled: boolean; deviceId: string; channel: number };
  crashReports: { enabled: boolean };
}

type CrashReportState =
  | "disabled"
  | "not-configured"
  | "unavailable"
  | "watching"
  | "token-rejected"
  | "coordinator-unreachable"
  | "folder-unreadable";

interface CrashReportStatus {
  state: CrashReportState;
  reason: string;
  sentCount: number;
  lastSentAtMs: number | null;
  lastError: string | null;
}

type StatusReportState =
  | "not-configured"
  | "connecting"
  | "reporting"
  | "token-rejected"
  | "not-supported"
  | "refused"
  | "coordinator-error"
  | "coordinator-unreachable";

interface StatusReport {
  state: StatusReportState;
  reason: string;
  lastReceivedAtMs: number | null;
}

interface AudioInputDevice {
  id: string;
  name: string;
  channels: number | null;
  defaultSampleRate: number | null;
  configKnown: boolean;
}

type TimecodeState =
  | "disabled"
  | "not-configured"
  | "not-started"
  | "device-unavailable"
  | "channel-unavailable"
  | "no-audio"
  | "no-lock"
  | "locked"
  | "decode-failed";

interface ObservedFrame {
  hours: number;
  minutes: number;
  seconds: number;
  frames: number;
  dropFrame: boolean;
}

interface TimecodeStatus {
  state: TimecodeState;
  reason: string;
  operational: boolean;
  level: number | null;
  frame: ObservedFrame | null;
  frameAgeMs: number | null;
  detectedFrameRate: string | null;
  frameRateComparison:
    | "match"
    | "mismatch"
    | "unknown-expected-unobserved"
    | "unknown-expected-not-set"
    | "unknown-expected-unreadable"
    | "unknown-expected-unrecognized"
    | "unknown-no-timecode"
    | "unknown-observed-rate";
  frameRateText: string;
}

interface Snapshot {
  settings: Settings;
  capabilities: Array<{ id: string; version: number }>;
  nightState: string;
  coordinator: {
    state: "not-configured" | "never-connected" | "connected" | "unreachable";
    reason: string;
    holding: boolean;
  };
  armingOverride: ArmingOverride;
  effectiveArmed: boolean;
  armingReason: string;
  supervisor: {
    state: string;
    reason: string;
    operational: boolean;
    consecutiveFailures: number;
    lastError: string | null;
    matchedBy: string;
  };
  timecode: TimecodeStatus;
  settingsNotice: string | null;
  coordinatorTokenSet: boolean;
  crashReports: CrashReportStatus;
  statusReport: StatusReport;
}

function requireAppRoot(): HTMLElement {
  const root = document.querySelector<HTMLElement>("#app");
  if (!root) throw new Error("app root is missing");
  return root;
}

const app = requireAppRoot();

let snapshot: Snapshot | null = null;
let draft: Settings | null = null;
let error: string | null = null;
let saving = false;
let clearTokenDraft = false;
let audioDevices: AudioInputDevice[] = [];
let audioDevicesError: string | null = null;
let audioDevicesLoading = false;

function escapeHtml(value: string): string {
  return value.replace(/[&<>'"]/g, (character) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", "'": "&#39;", '"': "&quot;",
  })[character] ?? character);
}

function readForm(): Settings | null {
  const form = document.querySelector<HTMLFormElement>("#settings-form");
  if (!form) return null;
  const data = new FormData(form);
  return {
    companionName: String(data.get("companionName") ?? ""),
    coordinatorUrl: String(data.get("coordinatorUrl") ?? ""),
    coordinatorToken: String(data.get("coordinatorToken") ?? "").trim(),
    armingPolicy: String(data.get("armingPolicy")) as ArmingPolicy,
    launchAtLogin: data.has("launchAtLogin"),
    resolume: { enabled: data.has("resolumeEnabled"), applicationPath: String(data.get("applicationPath") ?? "") },
    timecode: { enabled: data.has("timecodeEnabled"), deviceId: String(data.get("deviceId") ?? ""), channel: Number(data.get("channel") ?? 1) },
    crashReports: { enabled: data.has("crashReportsEnabled") },
  };
}

// Any control inside the form re-renders the page, which would discard edits the
// operator has typed but not saved. Capture them first so the re-render restores them.
function captureDraft(): void {
  const current = readForm();
  if (current) draft = current;
  const clear = document.querySelector<HTMLInputElement>('input[name="clearCoordinatorToken"]');
  if (clear) clearTokenDraft = clear.checked;
}

function render(): void {
  if (!snapshot) {
    app.innerHTML = `<div class="loading"><p class="eyebrow">ShowMesh Companion</p><h1>${error ? "Could not open settings" : "Opening companion…"}</h1><p>${escapeHtml(error ?? "Reading local settings.")}</p>${error ? '<button id="retry" class="button secondary">Try again</button>' : ""}</div>`;
    document.querySelector("#retry")?.addEventListener("click", load);
    return;
  }

  const settings = draft ?? snapshot.settings;
  const capabilities = snapshot.capabilities.length
    ? snapshot.capabilities.map((capability) => `<li><span>${escapeHtml(capability.id)}</span><small>v${capability.version}</small></li>`).join("")
    : '<li class="empty">No capability candidates exist until a module is configured.</li>';

  app.innerHTML = `
    <header class="app-header">
      <div>
        <p class="eyebrow">ShowMesh Companion</p>
        <h1>${escapeHtml(settings.companionName)}</h1>
      </div>
      <div class="arm-state ${snapshot.effectiveArmed ? "armed" : "disarmed"}">
        <span class="state-dot" aria-hidden="true"></span>
        <div><small>Supervision</small><strong>${snapshot.effectiveArmed ? "Armed" : "Disarmed"}</strong></div>
      </div>
    </header>

    ${snapshot.settingsNotice ? `<p class="form-error" role="alert">${escapeHtml(snapshot.settingsNotice)}</p>` : ""}

    <section class="status-band" aria-label="Current state">
      <div><span>Show Night</span><strong>${escapeHtml(snapshot.nightState)}${snapshot.coordinator.holding ? " (held)" : ""}</strong></div>
      <div><span>Process monitor</span><strong>${escapeHtml(snapshot.supervisor.state)}</strong></div>
      <div><span>LTC</span><strong id="status-timecode-state">${escapeHtml(snapshot.timecode.state)}</strong></div>
      <div><span>Coordinator</span><strong>${escapeHtml(coordinatorLabel(snapshot.coordinator.state))}</strong></div>
      <div><span>Status reports</span><strong id="status-report-label">${escapeHtml(statusReportLabel(snapshot.statusReport.state))}</strong></div>
      <div><span>Crash reports</span><strong>${escapeHtml(crashReportLabel(snapshot.crashReports.state))}</strong></div>
      <p>${escapeHtml(snapshot.armingReason)} ${escapeHtml(snapshot.coordinator.reason)}</p>
    </section>

    <form id="settings-form">
      <section class="section">
        <div class="section-heading"><div><p class="eyebrow">Connection</p><h2>Identity and controller</h2></div><p>Settings stay on this computer. No configuration file editing is required.</p></div>
        <div class="field-grid">
          <label><span>Companion name</span><input name="companionName" required value="${escapeHtml(settings.companionName)}" /></label>
          <label><span>Coordinator address</span><input name="coordinatorUrl" type="url" placeholder="http://showmesh.local:8080" value="${escapeHtml(settings.coordinatorUrl)}" /></label>
          <label><span>Coordinator token</span><input name="coordinatorToken" type="password" autocomplete="off" spellcheck="false" placeholder="${snapshot.coordinatorTokenSet ? "A token is saved. Leave blank to keep it." : "Paste a companion token"}" value="${escapeHtml(settings.coordinatorToken)}" /></label>
        </div>
        ${snapshot.coordinatorTokenSet ? `<label class="check"><input name="clearCoordinatorToken" type="checkbox" ${clearTokenDraft ? "checked" : ""}/><span><strong>Remove the saved token</strong><small>The companion stops reporting its status and sending crash reports until a new token is saved.</small></span></label>` : ""}
        <p class="module-notice">The token is used only to report this app's status and to send crash reports. Issue one on the coordinator with the companion role. It is saved on this computer and is never shown again here.</p>
        <p class="module-notice"><strong>Status reports:</strong> <span id="status-report-reason">${escapeHtml(snapshot.statusReport.reason)}</span> Last received: <span id="status-report-received">${escapeHtml(formatReceivedAt(snapshot.statusReport.lastReceivedAtMs))}</span></p>
        <label class="check"><input name="launchAtLogin" type="checkbox" ${settings.launchAtLogin ? "checked" : ""}/><span><strong>Open at login</strong><small>This preference is saved, but the application does not register itself with the operating system yet.</small></span></label>
      </section>

      <section class="section">
        <div class="section-heading"><div><p class="eyebrow">Policy</p><h2>When supervision is armed</h2></div><p>Following Show Night arms during preparation and stays armed through fade-out.</p></div>
        <div class="segmented" role="radiogroup" aria-label="Arming policy">
          ${policyOption("follow-show-night", "Follow Show Night", settings.armingPolicy)}
          ${policyOption("always-armed", "Always armed", settings.armingPolicy)}
          ${policyOption("always-disarmed", "Always disarmed", settings.armingPolicy)}
        </div>
        <div class="override-row">
          <span><strong>Temporary override</strong><small>${escapeHtml(snapshot.armingOverride)}</small></span>
          <button type="button" class="button secondary" data-override="arm-until-night-ends">Arm for this night</button>
          <button type="button" class="button secondary" data-override="disarm-until-next-night">Disarm until next night</button>
          <button type="button" class="button ghost" data-override="none">Clear</button>
        </div>
        <p class="module-notice">A temporary override is saved on this computer and stays in force after a restart. Arm for this night ends when the coordinator reports the night inactive or stopped. Disarm until next night ends when it reports the next night preparing. Without a coordinator, an override stays until you clear it here or from the tray menu.</p>
      </section>

      <section class="section modules">
        <div class="section-heading"><div><p class="eyebrow">Modules</p><h2>Local capabilities</h2></div><p>Only configured modules are eligible to advertise a capability.</p></div>
        <article class="module">
          <div class="module-title"><div><h3>Resolume supervision</h3><p>Observe Arena locally and launch it only when absent and armed.</p></div><label class="switch"><input name="resolumeEnabled" type="checkbox" ${settings.resolume.enabled ? "checked" : ""}/><span aria-hidden="true"></span><b>Enabled</b></label></div>
          <label><span>Resolume Arena application</span><input name="applicationPath" placeholder="/Applications/Resolume Arena/Arena.app" value="${escapeHtml(settings.resolume.applicationPath)}" /></label>
          <p class="module-notice">A running process is observed evidence only. It is not proof that Resolume is operating correctly.</p>
          <dl class="detail-grid">
            <div><dt>State</dt><dd>${escapeHtml(snapshot.supervisor.state)}</dd></div>
            <div><dt>Matched by</dt><dd>${escapeHtml(snapshot.supervisor.matchedBy)}</dd></div>
            <div><dt>Consecutive failures</dt><dd>${snapshot.supervisor.consecutiveFailures}</dd></div>
            <div><dt>Last OS error</dt><dd>${snapshot.supervisor.lastError ? escapeHtml(snapshot.supervisor.lastError) : "None"}</dd></div>
          </dl>
        </article>
        <article class="module">
          <div class="module-title"><div><h3>LTC observation</h3><p>Decode timecode received on this computer without claiming an application consumed it.</p></div><label class="switch"><input name="timecodeEnabled" type="checkbox" ${settings.timecode.enabled ? "checked" : ""}/><span aria-hidden="true"></span><b>Enabled</b></label></div>
          <div class="field-grid compact">
            <label><span>Audio input</span><select name="deviceId">${deviceOptions(audioDevices, settings.timecode.deviceId)}</select></label>
            <label><span>Channel</span><input name="channel" type="number" min="1" ${selectedDeviceChannelMax(audioDevices, settings.timecode.deviceId)} value="${settings.timecode.channel}" /></label>
          </div>
          <div class="device-actions">
            <button type="button" class="button secondary" id="refresh-devices" ${audioDevicesLoading ? "disabled" : ""}>${audioDevicesLoading ? "Refreshing…" : "Refresh device list"}</button>
          </div>
          ${audioDevicesError ? `<p class="form-error" role="alert">${escapeHtml(audioDevicesError)}</p>` : ""}
          ${timecodeLive(snapshot.timecode)}
        </article>
        <article class="module">
          <div class="module-title"><div><h3>Crash reports</h3><p>Send Resolume Arena crash reports from this Mac to the coordinator.</p></div><label class="switch"><input name="crashReportsEnabled" type="checkbox" ${settings.crashReports.enabled ? "checked" : ""}/><span aria-hidden="true"></span><b>Enabled</b></label></div>
          <p class="module-notice">${escapeHtml(snapshot.crashReports.reason)}</p>
          <dl class="detail-grid">
            <div><dt>State</dt><dd>${escapeHtml(crashReportLabel(snapshot.crashReports.state))}</dd></div>
            <div><dt>Sent</dt><dd>${snapshot.crashReports.sentCount}</dd></div>
            <div><dt>Last sent</dt><dd>${snapshot.crashReports.lastSentAtMs === null ? "Never" : escapeHtml(new Date(snapshot.crashReports.lastSentAtMs).toLocaleString())}</dd></div>
            <div><dt>Last problem</dt><dd>${snapshot.crashReports.lastError ? escapeHtml(snapshot.crashReports.lastError) : "None"}</dd></div>
          </dl>
        </article>
      </section>

      <section class="section capability-section">
        <div class="section-heading"><div><p class="eyebrow">Configuration preview</p><h2>Capability candidates</h2></div><p>The status report lists each of these only after it was seen working on this computer.</p></div>
        <ul class="capabilities">${capabilities}</ul>
      </section>

      ${error ? `<p class="form-error" role="alert">${escapeHtml(error)}</p>` : ""}
      <footer><p>${escapeHtml(snapshot.supervisor.reason)}</p><button class="button primary" type="submit" ${saving ? "disabled" : ""}>${saving ? "Saving…" : "Save settings"}</button></footer>
    </form>`;

  document.querySelector<HTMLFormElement>("#settings-form")?.addEventListener("submit", save);
  document.querySelectorAll<HTMLButtonElement>("[data-override]").forEach((button) => {
    button.addEventListener("click", () => {
      captureDraft();
      void setOverride(button.dataset.override as ArmingOverride);
    });
  });
  document
    .querySelector<HTMLSelectElement>('select[name="deviceId"]')
    ?.addEventListener("change", handleDeviceChange);
  document
    .querySelector<HTMLButtonElement>("#refresh-devices")
    ?.addEventListener("click", () => {
      captureDraft();
      void loadAudioDevices();
    });
}

function handleDeviceChange(event: Event): void {
  const select = event.currentTarget as HTMLSelectElement;
  const device = audioDevices.find((candidate) => candidate.id === select.value);
  const channelInput = document.querySelector<HTMLInputElement>('input[name="channel"]');
  if (!channelInput) return;
  if (device?.channels) {
    channelInput.max = String(device.channels);
  } else {
    channelInput.removeAttribute("max");
  }
}

function deviceOptions(devices: AudioInputDevice[], selectedId: string): string {
  const known = devices.some((device) => device.id === selectedId);
  const options: string[] = [];
  if (!selectedId) {
    options.push('<option value="" selected>Choose an audio input…</option>');
  } else if (!known) {
    options.push(
      `<option value="${escapeHtml(selectedId)}" selected>${escapeHtml(selectedId)} (not currently available)</option>`,
    );
  }
  for (const device of devices) {
    const detail = !device.configKnown
      ? " (configuration unavailable)"
      : device.channels !== null
        ? ` (${device.channels} channel${device.channels === 1 ? "" : "s"})`
        : "";
    options.push(
      `<option value="${escapeHtml(device.id)}" ${device.id === selectedId ? "selected" : ""}>${escapeHtml(device.name)}${detail}</option>`,
    );
  }
  if (!options.length) {
    options.push('<option value="">No audio input devices were found.</option>');
  }
  return options.join("");
}

function selectedDeviceChannelMax(devices: AudioInputDevice[], selectedId: string): string {
  const device = devices.find((candidate) => candidate.id === selectedId);
  return device?.channels ? `max="${device.channels}"` : "";
}

function coordinatorLabel(state: Snapshot["coordinator"]["state"]): string {
  switch (state) {
    case "not-configured": return "Not configured";
    case "never-connected": return "Not connected";
    case "connected": return "Connected";
    case "unreachable": return "Unreachable";
  }
}

function crashReportLabel(state: CrashReportState): string {
  switch (state) {
    case "disabled": return "Off";
    case "not-configured": return "Not configured";
    case "unavailable": return "Not available";
    case "watching": return "Watching";
    case "token-rejected": return "Token rejected";
    case "coordinator-unreachable": return "Coordinator unreachable";
    case "folder-unreadable": return "Folder unreadable";
  }
}

function statusReportLabel(state: StatusReportState): string {
  switch (state) {
    case "not-configured": return "Not configured";
    case "connecting": return "Connecting";
    case "reporting": return "Reporting";
    case "token-rejected": return "Token rejected";
    case "not-supported": return "Not supported";
    case "refused": return "Refused";
    case "coordinator-error": return "Coordinator error";
    case "coordinator-unreachable": return "Coordinator unreachable";
  }
}

function formatReceivedAt(ms: number | null): string {
  return ms === null ? "Never" : new Date(ms).toLocaleString();
}

function policyOption(value: ArmingPolicy, label: string, selected: ArmingPolicy): string {
  return `<label><input type="radio" name="armingPolicy" value="${value}" ${value === selected ? "checked" : ""}/><span>${label}</span></label>`;
}

function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

function formatTimecodeValue(frame: ObservedFrame | null): string {
  if (!frame) return "--:--:--:--";
  return `${pad2(frame.hours)}:${pad2(frame.minutes)}:${pad2(frame.seconds)}:${pad2(frame.frames)}`;
}

function formatFrameRate(rate: string | null): string {
  return rate ? `${rate} fps` : "Not detected";
}

function formatDropFrame(frame: ObservedFrame | null): string {
  if (!frame) return "Unknown";
  return frame.dropFrame ? "Drop frame" : "Non-drop frame";
}

function formatAge(ms: number | null): string {
  if (ms === null) return "No frame decoded yet";
  if (ms < 1000) return `${ms} ms ago`;
  return `${(ms / 1000).toFixed(1)} s ago`;
}

function formatLevel(level: number | null): string {
  if (level === null) return "Unknown";
  return level.toFixed(3);
}

function timecodeLive(status: Snapshot["timecode"]): string {
  return `
    <div class="timecode-live" id="timecode-live" data-state="${status.state}">
      <div class="timecode-value" id="tc-value">${formatTimecodeValue(status.frame)}</div>
      <dl class="timecode-meta">
        <div><dt>Lock state</dt><dd id="tc-state">${escapeHtml(status.state)}</dd></div>
        <div><dt>Frame rate</dt><dd id="tc-rate">${formatFrameRate(status.detectedFrameRate)}</dd></div>
        <div><dt>Drop frame</dt><dd id="tc-drop">${formatDropFrame(status.frame)}</dd></div>
        <div><dt>Last frame</dt><dd id="tc-age">${formatAge(status.frameAgeMs)}</dd></div>
        <div><dt>Input level</dt><dd id="tc-level">${formatLevel(status.level)}</dd></div>
      </dl>
      <p class="module-notice" id="tc-reason">${escapeHtml(status.reason)}</p>
      <p class="module-notice">Rate compared with the show. <span id="tc-comparison">${escapeHtml(status.frameRateText)}</span></p>
      <p class="timecode-caveat">This is timecode received by this computer. It is not evidence that Resolume, or any other consumer, received or followed it.</p>
    </div>`;
}

function setText(selector: string, value: string): void {
  const element = document.querySelector<HTMLElement>(selector);
  if (element) element.textContent = value;
}

// Called from the 10 Hz "timecode-status" event. Must never call render(): a full
// re-render on every tick would destroy focus and in-progress edits in the settings form.
function updateTimecodeLive(status: TimecodeStatus): void {
  if (snapshot) snapshot.timecode = status;
  const container = document.querySelector<HTMLElement>("#timecode-live");
  if (container) container.dataset.state = status.state;
  setText("#tc-value", formatTimecodeValue(status.frame));
  setText("#tc-state", status.state);
  setText("#tc-rate", formatFrameRate(status.detectedFrameRate));
  setText("#tc-drop", formatDropFrame(status.frame));
  setText("#tc-age", formatAge(status.frameAgeMs));
  setText("#tc-level", formatLevel(status.level));
  setText("#tc-reason", status.reason);
  setText("#tc-comparison", status.frameRateText);
  setText("#status-timecode-state", status.state);
}

// Sent after every report, so like the timecode tick it must never call render().
function updateStatusReport(report: StatusReport): void {
  if (snapshot) snapshot.statusReport = report;
  setText("#status-report-label", statusReportLabel(report.state));
  setText("#status-report-reason", report.reason);
  setText("#status-report-received", formatReceivedAt(report.lastReceivedAtMs));
}

async function load(): Promise<void> {
  error = null;
  render();
  try {
    snapshot = await invoke<Snapshot>("get_snapshot");
  } catch (cause) {
    error = String(cause);
  }
  render();
}

async function loadAudioDevices(): Promise<void> {
  audioDevicesLoading = true;
  render();
  try {
    audioDevices = await invoke<AudioInputDevice[]>("list_audio_inputs");
    audioDevicesError = null;
  } catch (cause) {
    audioDevicesError = String(cause);
  }
  audioDevicesLoading = false;
  render();
}

async function save(event: SubmitEvent): Promise<void> {
  event.preventDefault();
  if (!snapshot) return;
  const settings = readForm();
  if (!settings) return;
  const clearCoordinatorToken =
    document.querySelector<HTMLInputElement>('input[name="clearCoordinatorToken"]')?.checked ?? false;
  saving = true;
  draft = settings;
  clearTokenDraft = clearCoordinatorToken;
  error = null;
  render();
  try {
    snapshot = await invoke<Snapshot>("save_settings", { settings, clearCoordinatorToken });
    draft = null;
    clearTokenDraft = false;
  } catch (cause) {
    error = String(cause);
  }
  saving = false;
  render();
}

async function setOverride(value: ArmingOverride): Promise<void> {
  error = null;
  try {
    snapshot = await invoke<Snapshot>("set_arming_override", { value });
  } catch (cause) {
    error = String(cause);
  }
  render();
}

// The tray can change arming state while this window is hidden, so the window
// must never render a snapshot it took when it was last visible.
function adoptSnapshot(next: Snapshot): void {
  captureDraft();
  snapshot = next;
  render();
}

async function refresh(): Promise<void> {
  try {
    const next = await invoke<Snapshot>("get_snapshot");
    error = null;
    adoptSnapshot(next);
  } catch (cause) {
    error = String(cause);
    render();
  }
}

window.addEventListener("focus", () => void refresh());
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) void refresh();
});

void load();
void loadAudioDevices();
void listen<TimecodeStatus>("timecode-status", (event) => updateTimecodeLive(event.payload));
void listen<StatusReport>("status-report", (event) => updateStatusReport(event.payload));
void listen<Snapshot>("app-snapshot", (event) => adoptSnapshot(event.payload));
