# ShowMesh Companion

ShowMesh Companion is a small, cross-platform desktop application that runs on an endpoint machine beside show software. It watches for Resolume Arena and relaunches it when Resolume is absent and the application is armed, and it reports LTC timecode observed on that machine. ShowMesh remains authoritative for show state; the companion applies bounded local policy and reports what it observed locally.

## What is implemented, and what is verified

Every module described below is implemented and covered by unit tests. None of it has been exercised on real hardware. The build was written and tested with no Resolume install, no audio interface, no LTC source, and no GUI session, so no runtime behavior has been observed: not the tray, not the settings window, not a launch of Resolume, not a decoded frame from a real interface. Treat the whole application as unproven until it has been worked through on a bench.

`docs/BENCH-VERIFICATION.md` is the checklist that closes that gap. It is a release gate, not a suggestion.

## What the application does

- **Resolume supervision.** A poll thread looks for a process matching the configured Resolume Arena path every 2 seconds. If the process is absent and the application is armed, it launches Resolume, waits for it to appear, and backs off after a failed attempt. It never kills, stops, or forcibly restarts anything, and it never will: that boundary is a project constraint, not a missing feature.
- **LTC observation.** A capture thread opens the configured audio input, decodes LTC from the configured channel, and reports the observed frame, the detected frame rate, the input level, and how long ago the last frame decoded. This is evidence that this computer received timecode. It is never evidence that Resolume or any other consumer received or followed it.
- **Crash reports (macOS).** Every 30 seconds a thread looks in `~/Library/Logs/DiagnosticReports` and its `Retired` folder for Resolume Arena crash reports (`.ips` and `.crash` files named after the Arena executable) and sends each new one to the coordinator. Each report is sent once: the content hashes the coordinator accepted or refused are kept in `crash-reports.json` in the application config directory. Files over 4 MB are not sent. On Windows and Linux the module reports that it is not available.

- **Status reports.** With a coordinator address and token set, the companion reports its own status to the coordinator: whether it is armed, what supervision observes, and what timecode it reads. The answer carries the show's timecode rate, which the companion compares with the rate it detects.

Each configured module contributes a capability candidate (`process.supervise` or `timecode.ltc.observe`). A status report lists a candidate only after the module was seen working on this computer.

## Using it

The tray icon is the primary surface. The application has no dock icon on macOS (it runs under the `Accessory` activation policy) and hides rather than quits when the settings window is closed. The tray menu shows live status lines (arming state, coordinator connection, Resolume supervision, LTC observation, LTC rate comparison, status reports, crash reports) and offers:

- Open settings.
- Arm until the night ends, Disarm until the next night, Clear override.
- Quit ShowMesh Companion.

A temporary override is saved on this computer and survives a restart. It outranks the configured arming policy in both directions.

The settings window is where everything is configured. There is no configuration file to hand-edit.

- Companion name, coordinator address, and coordinator token.
- Arming policy: Follow Show Night, Always armed, or Always disarmed.
- Resolume supervision: on or off, plus the path to the Resolume Arena application.
- LTC observation: on or off, plus the audio input device and the channel carrying LTC. The device list is refreshed every 2 seconds and can be refreshed on demand.
- A live timecode readout at 10 Hz, with lock state, detected frame rate, drop-frame flag, frame age, input level, and how the rate compares with the show's.
- Status reports: whether the coordinator receives them, why not, and when it last did.
- Crash reports: on or off (on by default), with the number sent, when the last one was sent, and the last problem.

Settings are validated when they are saved and again when they are loaded. A settings file that cannot be parsed, or that parses but holds unusable values, is kept aside as `settings.json.invalid`, and the application loads the previous saved generation if there is one, or defaults if there is not. The window says which happened.

`Open at login` is saved but does nothing yet: the application does not register itself with the operating system.

## Following Show Night

With a coordinator address set, the companion reads `GET /api/v1/night/session` every 2 seconds. That route needs no token. The Follow Show Night policy arms from preparing through fading out and disarms when the night is inactive or stopped. The tray and the settings window show whether the coordinator is connected.

If the coordinator stops answering after it has answered once, the companion keeps the last Show Night state it observed and says it is holding. A coordinator outage in the middle of a night therefore leaves Resolume supervision armed. The hold ends when the coordinator answers again, when an operator sets an override, or when the address is changed. A coordinator that has never answered leaves the night unknown, which is disarmed. The held state is not saved, so a companion restart during an outage starts from unknown.

## Reporting status

The companion sends its status to `POST /api/v1/companion-status` every few seconds, at the interval the coordinator states (5 seconds today), and within about a second of a change. It uses the same token as crash reports. There is no switch: remove the token to stop it. Once the coordinator hears nothing for 15 seconds it shows the companion as not reporting, so quitting sends nothing.

Each answer carries the show's timecode rate. The tray and the settings window then say `Match`, `Mismatch`, or `Cannot compare` with the reason, such as no rate being set for the show or no timecode being read here. The show's timecode is non-drop, so 29.97 drop-frame does not match a show rate of 29.97.

Neither the companion nor the coordinator knows 23.976 as a rate. The detector picks the nearest of 24, 25, 29.97 and 30 and accepts anything within 0.5 percent of it. Timecode running at 23.976 is therefore detected as 24 and shows a match against a 24 show, so a match does not rule out 23.976.

If reports stop getting through, the last rate the coordinator gave stays in use, marked `(last known)`. A new address or a removed token forgets it.

If the coordinator cannot be reached, the companion keeps trying at the same interval and sends only its newest status. A rejected token, a refused status, and an older coordinator that does not support status reports are each shown, and tried again once a minute or as soon as the address, token, or companion name changes. Crash reports do not depend on any of this.

Give each companion its own token. Two computers sharing a token and a companion name replace each other's status.

## Sending crash reports

Crash reports go to `POST /api/v1/companion-reports` on the coordinator, which needs a token. Issue one on the coordinator for a machine principal with the `companion` role, which can send this companion's reports and nothing else, then paste it into the Coordinator token field. Uploading needs a coordinator address, a token, and the Crash reports switch on; with any of those missing the module says which.

The token is saved in `settings.json`, which is written readable only by the current user. It is never sent to the settings window: the window only learns whether one is saved, and leaving the field blank keeps the saved token. To remove it, tick Remove the saved token and save.

The saved token is not tied to an address. If you save a new coordinator address and leave the token field blank, the saved token is sent to the new address with the first status report, about a quarter of a second later. Before switching to a coordinator that should not receive it, tick Remove the saved token or paste the new coordinator's token in the same save.

Uploads are retried on the next scan when the coordinator cannot be reached. A token the coordinator rejects stops the scan and is reported until a new one is saved. A report the coordinator refuses as invalid or too large is not sent again.

## Development

Requirements are Node.js, npm, Rust, and the platform prerequisites from the Tauri 2 documentation.

```sh
npm ci
npm run build
cargo test --manifest-path src-tauri/Cargo.toml
npm run tauri dev
```

The macOS deployment target is 11.0 (Big Sur). Windows 10 remains the required Windows floor. Neither floor has been verified with a packaged artifact on a real machine, and compilation is not evidence of platform support.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the runtime shape and the boundaries, and [docs/BENCH-VERIFICATION.md](docs/BENCH-VERIFICATION.md) for the hardware checklist.
