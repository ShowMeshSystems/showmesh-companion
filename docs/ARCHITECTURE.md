# Architecture

ShowMesh Companion is an endpoint agent, not a second show controller. ShowMesh remains the source of show state; the companion applies local policy and reports observed facts.

Everything described here is implemented and unit-tested. None of it has been observed running on real hardware. Where this document describes behavior, read it as the behavior the code is written to produce, not as behavior anyone has watched happen.

## Runtime shape

The Tauri host owns settings, arming state, module lifecycle, and capability derivation. The webview is a local settings and status surface. Users should never need to construct or edit a configuration file.

Four threads run beside the Tauri main thread, plus the coordinator poll, the crash report scanner, and the status reporter described under Transport.

- **The supervisor poll thread** wakes every 2 seconds. It reads settings, night state, and the arming override, resolves the arming decision, refreshes the process list, and runs one supervision tick. It also rewrites the tray status lines. It never holds the tray handle lock while calling into the menu, because `set_text` blocks on the main thread and the main thread is where menu clicks are handled; holding the lock across that call deadlocked the application.
- **The audio capture thread** owns the cpal input stream. It has to: a `cpal::Stream` is not `Send`, so it cannot be created on one thread and stored somewhere shared. The thread receives configure, disable, and shutdown commands over a channel, and on a 300 millisecond timeout it retries a stream that failed to open, so an interface that appears later is picked up without operator action.
- **The status ticker** emits a `timecode-status` event at 10 Hz. The settings window updates the live timecode readout by writing to specific DOM nodes on that event. It must never re-render the page from the tick: a full re-render at 10 Hz would destroy focus and in-progress edits in the settings form.
- **The device enumeration refresher** rebuilds the audio input list every 2 seconds into a cache. Enumeration is done off the main thread because it can block. Until the first enumeration completes, the cache reports "not enumerated yet" rather than an empty list, so a configured device is never called missing merely because nothing has been listed.

Inside the capture thread, the realtime audio callback does no allocation and takes no blocking lock. It writes timestamps and the smoothed input level through atomics, and publishes the decoded frame and detected rate through a `try_lock` it is allowed to lose. Losing one publish costs one frame of freshness; blocking the callback would cost audio.

Modules implement independent observation concerns:

- `process.supervise` observes a configured local process and, when armed, may launch it if absent. It never kills or forcibly restarts the application.
- `timecode.ltc.observe` captures and decodes LTC from a configured local audio input. It reports input evidence only, not application-consumption evidence.

The application derives capability candidates from complete configuration. A status report advertises a candidate only when its module was also seen working: supervision when the application path exists and no process matches by name only, timecode observation while audio arrives from the input. Disabled, incomplete, unavailable, and unobserved states must not be collapsed into one state.

## Arming

The default policy follows the Show Night session. Preparation through fade-out is armed; inactive and stopped are disarmed. Unknown controller state is disarmed rather than guessed. A local operator can temporarily arm for the current night or disarm until the next night boundary, from the settings window or from the tray, through one shared code path so the two surfaces cannot drift.

Night state comes from the coordinator (see Transport). Overrides expire against observed night boundaries: arm-until-night-ends clears when the night becomes inactive or stopped, and disarm-until-next-night clears when the next night enters preparing. With no coordinator, an override ends only when it is cleared.

## Process supervision

Supervision is a state machine over four phases: idle, launching, running, and backoff. A tick observes the process list and decides one action.

Matching prefers the configured application path. On macOS a configured `.app` bundle matches any executable inside it. A process that matches only by executable name is reported as present but not operational, and blocks a launch: the companion will not start a second copy of something it cannot positively identify.

- A launch is attempted only when the module is enabled, the path exists, the process is absent, and the decision is armed.
- After a launch the supervisor waits a 20 second grace window for a matching process to appear. If none appears, the attempt is a failure.
- A launched process that disappears inside a 60 second stability window is also a failure, which is what stops a crash-looping application from being relaunched every poll.
- Failures back off exponentially from 2 seconds, capped at 60 seconds, and retry forever. There is no attempt limit and no give-up state.
- Two launches can never happen inside 10 seconds of each other, regardless of how the state machine was reset.

macOS launches through `open -a` so the bundle is started the way the Finder would start it. Windows spawns the configured executable directly.

## Timecode observation

The decoder consumes one channel of the input stream, recovers the LTC biphase-mark bitstream, and emits frames on the sync word. The frame rate is detected from the wire by measuring the sample interval between decoded frames over a window of up to 96 frames, and drop frame is taken from the flag in the bitstream. Detection needs at least 60 intervals before it will report a rate at all, because 29.97 and 30 differ by one part in a thousand and cannot be separated from a short sample.

Status distinguishes: disabled, not configured, device unavailable, channel unavailable, no audio, audio but no lock, locked, and stream failure. These are separate states on purpose. "No audio at all" and "audio arriving but nothing decoding" send an operator to different cables.

## Settings and state on disk

Settings and the arming override are written to the application config directory through a staging file and a rename, and the file being replaced is retained as one previous generation (`settings.json.previous`, `state.json.previous`). The retained generation is what the recovery path reads.

On load, a file that will not parse, or that parses into values that fail validation, is moved aside as `.invalid`. The previous generation is used if it parses and validates; otherwise defaults are loaded. Either way the settings window is told what happened, so a silently reset configuration is not possible.

## Transport

The companion reads Show Night from the coordinator and sends it two kinds of report: its own status and Resolume crash reports. Every connection is outbound. The coordinator sends no commands, and nothing in the companion listens on the network.

A fifth thread polls `GET /api/v1/night/session` on the configured address every 2 seconds, with a 3 second timeout. The route is open to unauthenticated reads, so this poll sends no credential. `session.state` maps one to one onto the companion's night states; a state the companion does not recognise is a failed poll, never a guess. The poll runs on its own thread so a slow coordinator cannot delay a supervision tick.

`CoordinatorLink` in `coordinator.rs` records the last observed state per address. A failed poll after a successful one holds that state and reports how long the coordinator has been silent. A failed poll before any success leaves the night unknown. Changing the address discards everything observed from the old one. The held state lives in memory only.

### Crash reports

A sixth thread, in `crash_reports.rs`, scans for Resolume Arena crash reports every 30 seconds, starting 5 seconds after launch. It runs apart from the supervisor and the coordinator poll so a slow upload, with its 30 second timeout, can never delay a supervision tick or a Show Night read. It scans `~/Library/Logs/DiagnosticReports` and its `Retired` folder for files named after the executable in the configured application path (`Arena` for `Arena.app`), followed by `-` or `_`, ending in `.ips` or `.crash`.

Arena ships its own crash handler, BugSplat, which shows Resolume's crash window and usually stops macOS from writing an `.ips` file at all. It saves Arena's log, a memory summary and configuration files into `~/Library/Caches/com.resolume.arena/lastCrash.zip`, replacing that zip on every crash. BugSplat sends the stack trace to Resolume and does not keep it, so the zip holds no stack trace. The scanner reads the zip and treats each entry as its own report, named by its entry name, with the zip's modification time as the capture time. An entry already in the ledger is skipped, so after a crash only the files whose content changed are sent. The loose `lastCrash.*` files beside the zip are not read, because Arena may rewrite them while it runs. A zip that cannot be read, for example one still being written, is reported as the last problem and tried again on the next scan.

Each new report is hashed and sent to `POST /api/v1/companion-reports` with a bearer token, at most five per scan, oldest first.

The token belongs to a coordinator principal with the `companion` role, which grants only `companion:report`. It is the companion's first credential, and it cannot change show configuration. It is stored in `settings.json`, written with owner-only permissions on macOS and Linux, wrapped in a type whose `Debug` output never shows it, and replaced with an empty string in every snapshot sent to the webview.

Answers are classified by the coordinator's contract. 200 and 201 mean stored (201 new, 200 already held), and 400 and 413 mean refused. Both are recorded by content hash in `crash-reports.json` and never sent again. 401 and 403 mean the token is rejected, which stops the scan. Anything else, including no answer, is retried on the next scan. A lost or corrupt ledger costs only a resend, which the coordinator deduplicates by companion and hash. The companion id sent is the companion name mapped onto `[A-Za-z0-9._-]`, at most 64 characters.

Disabled, not configured (no address or no token), not available on this platform, watching, token rejected, coordinator unreachable, and folder unreadable are distinct states in the tray and the settings window.

### Status reports

A seventh thread, in `status_report.rs`, sends the companion's status to `POST /api/v1/companion-status` with the same token as crash reports. It looks for work every 250 milliseconds and sends at the interval the coordinator's last answer stated (5 seconds until the first answer, limited to 1 to 60), and within about a second of a change. The frame age and numbers inside a reason do not count as a change. It has its own thread and holds no application lock during a request, so a slow coordinator cannot delay supervision, the Show Night poll, or audio capture. The request timeout is at most half the interval and never over 3 seconds.

The body is built from the same snapshot the window shows, by a pure function that maps every state to the coordinator's word explicitly. Nothing is queued: each attempt sends the status of that moment. Quitting sends nothing, because the coordinator already notices silence.

Not configured, connecting, reporting, token rejected, not supported (404 from an older coordinator), refused, coordinator error, and coordinator unreachable are distinct states. A rejected token, an unsupported route, and a refused status wait 60 seconds before the next attempt, or until the address, token, or companion name changes. Other failures are retried at the normal interval. Redirects are not followed, because a redirected POST becomes a GET that this route also answers with 200.

Registration is not implemented. It needs an enrollment model in the core repository, and the domain model here must not depend on MQTT topics or any single broker library when it arrives.

### Expected LTC frame rate

The coordinator holds the show's LTC rate in `audio.settings.ltcFrameRate`, which needs a scope a companion must not hold. The answer to a status report carries the rate instead, or says that none is set or that it could not be read. The show's timecode is non-drop at every rate, so its 29.97 is the detected `29.97-ndf`.

The comparison needs a lock and a detected rate. Without them, or without the show's rate, the companion says why it cannot compare and never reports a mismatch.

When status reports stop getting through, the last rate is kept and marked as last known. A saved show rate seldom changes, and dropping it would hide a mismatch exactly while the coordinator is down. This follows the same rule as the held Show Night state. Changing the address or removing the token forgets it, and it is never written to disk.

## Accepted design decisions

These were decided deliberately. Reopening them should be a decision, not a drive-by change.

- **LTC frame rate is detected from the wire and never configured locally.** There is no frame rate setting and there should not be one. An operator-entered rate would be one more thing to get wrong, and the wire already carries the answer.
- **The expected frame rate comes only from the coordinator.** The companion can detect what it is receiving, but only the coordinator can say what it should be receiving. Until the coordinator has given a rate, the companion says it cannot compare rather than comparing against a guess.
- **Supervision retries forever, with backoff capped at 60 seconds.** A companion that gave up after some number of attempts would be silently absent on the night it was needed. Backoff bounds the damage of a persistent failure without ever ending the attempt.
- **There is no kill, stop, or forced-restart control.** Supervision starts what is absent. It does not take anything away from an operator who is using it.
- **A lost coordinator holds the last observed night state.** Disarming on a coordinator outage would stop supervision exactly when the control plane is down, which contradicts the rule that a running show survives coordinator loss. A coordinator that has never answered still resolves to unknown and disarmed.
- **A configured audio device that is absent never falls back to the default input.** Falling back would produce confident, wrong timecode evidence from the wrong hardware. The companion reports the device as unavailable and stays quiet.

## Evidence and release gates

Local process presence, LTC received, coordinator connectivity, and target application behavior are separate evidence layers. The UI and protocol must preserve that distinction. Concretely: a matched process is not a working Resolume, a decoded LTC frame is not a consumed LTC frame, and a configured coordinator address is not a connection.

There is a fifth layer that this document must not blur: implemented is not verified. The modules above are unit-tested against synthesized input. They have not run against Resolume, an audio interface, an LTC generator, or a packaged installer.

Before a release can claim platform support, retained installers must be installed and exercised on macOS 11 and a current macOS release, plus Windows 10 and 11. Signing, notarization, code signing, upgrade behavior, login launch, crash recovery, and hardware audio inputs are independent acceptance gates. `docs/BENCH-VERIFICATION.md` holds the checklist, including the specific failure modes code review flagged and code cannot rule out.
