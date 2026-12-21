# sc-blackbox plan

Working title. An unofficial desktop app that records the telemetry stream of your own
Star Citizen game client and replays it through a stand-in for the game's telemetry service,
so you can build telemetry apps without running the game.

Not affiliated with Cloud Imperium Games. Uses the Star Citizen SDK
(`E:\dev\starcitizen-sdk`, upstream `cig-oss/starcitizen-sdk`) under its Developer Terms:
free, non-commercial use only.

## Decisions

| Topic | Decision |
|---|---|
| Repository | Its own repo. SDK crates are path dependencies during development; switch to git dependencies pinned to the `sc-<game version>` tag before a release. |
| Recording format | One SQLite file (`.bbrec`). |
| Frontend | Tauri 2, Svelte 5, Vite, uPlot. |
| Priority | Record and play first, then the "fake game" tooling, then bookmarks, then editing. |

## What the SDK gives us, and its limits

| SDK fact | Consequence |
|---|---|
| `sc-telemetry-mock` replays SDK capture files: length-delimited frames, **no header, no timestamps**, at a fixed interval. | We store our own format with receive times and metadata. We import and export SDK captures. |
| `MockServer` is a test fixture: random port, frame list fixed when a stream opens, no pause or seek, panics on errors. | We implement `GameTelemetryService` ourselves. |
| `sc-telemetry-client::stream` publishes frames on a `watch` channel: **newest frame only**. | The recorder runs its own stream loop, so it never drops frames. |
| prost drops unknown fields when it decodes. | We record and replay the **raw wire bytes** through a pass-through codec. A recording from a newer game patch keeps fields that our pinned schema doesn't know. |
| `ActorContract.details` is sent only when `revision` changes. `GameFrame.debug` refreshes once a second. | Seek, loop and cut must prime a client with the last known values. |
| The passphrase must not be stored in clear text. Section 5 of the licence covers player data. | Passphrase in the OS keychain. Recordings stay local. Exports can remove player details. |

## Architecture

```
Game :2942 ──gRPC──► Recorder ──► .bbrec ◄──► Timeline / Editor UI
                                    │
                         Replay engine (clock, seek, faults)
                                    │
             gRPC server :2942 ──► your app / Telemetry Viewer / StarDeck
```

| Crate | Role |
|---|---|
| `bb-format` | `.bbrec` reader and writer, chunk index, metadata, SDK capture import and export. |
| `bb-record` | Live capture: raw-byte stream loop, receive timestamps, sequence gaps, reconnect markers, action list snapshot. |
| `bb-replay` | Playback clock (play, pause, seek, speed, loop) shared by all clients, and the gRPC server. Later: fault injection, action emulation. |
| `bb-cli` | Headless `record`, `play`, `info`, `import`, `export` for scripts and CI. |
| `app/` | Tauri 2 shell and Svelte 5 frontend. |
| `bb-rules` (later) | Auto-bookmark rules on field-catalog ids and proto paths. |
| `bb-edit` (later) | Clip lists, trim, split, concatenate, exports, anonymisation. |

## Recording format (`.bbrec`, SQLite)

- `meta(key, value)`: format version, schema package, SDK version, game version, recorded at, app version.
- `chunks`: about one second of frames each, zstd-compressed. Columns for first frame index, frame count,
  time range and sequence range, so a seek reads one chunk.
  Each record inside a chunk: receive time (µs since the start), length, raw `TelemetryStreamResponse` bytes.
- `markers(t_us, kind, detail)`: connect, disconnect, sequence gap, recorder notes.
- `actions(t_us, data)`: `ListTriggerableActionsResponse` snapshots.
- `bookmarks(kind, t_start_us, t_end_us, label, color, note, source)`: created now, used from M3.

WAL mode and one transaction per chunk, so a crash loses at most the last second.

## Milestones

### M0 spike (this scaffold)
- [x] Workspace, `bb-format` with SQLite chunks, SDK capture import and export.
- [x] `bb-record`: raw-byte recorder with timestamps, gap and disconnect markers, reconnect.
- [x] `bb-replay`: shared playback clock and a raw-byte `GameTelemetryService` server with a passphrase check.
- [x] `bb-cli`: `record`, `play`, `info`, `import`, `export`.
- [x] Tauri 2 + Svelte 5 shell: open a recording, start the replay server, play, pause, seek, speed, loop, record.
- [ ] Record a real session and check the official Telemetry Viewer against the replay server.
- [ ] Measure frame size and compression on real data, and adjust the chunk size.

### M1 record and play
- Passphrase in the OS keychain.
- Seek priming: the first frame after a seek or loop carries the last known contract details.
- Header rewriting: continuous `sequence`, optional time shift of `game_time_unix_ms`,
  `ends_at_unix_ms` and universe time to "now".
- Timing modes: as recorded, fixed interval, as fast as possible.
- Timeline v1: lanes for sub-frame presence, game state and events, uPlot charts of pinned fields.
- Frame inspector: raw tree, catalog-formatted values, diff against the previous frame.
- Lazy chunk loading for long recordings.

### M2 fake game
- Fault injection: disconnect, end stream, stall, drop frames, jitter, corrupt frame,
  passphrase regenerated (`UNAUTHENTICATED`), wrong-passphrase burst (`RESOURCE_EXHAUSTED`),
  no passphrase yet (`UNAVAILABLE`).
- Actions: serve the recorded action list, log every `TriggerGameAction` on the timeline.
  Responses fixed per action, or game-like: 200 ms rate limit, holdable check, 10 s hold cap,
  `FILTERED` while the current frame has the menu open. Never forwards anything to a game.
- Client list with per-client frame counts.
- CLI for CI: `bb play --until-end --exit-code`, export to SDK capture for `MockServer::replay_file`.

### M3 bookmarks
- Manual point and range bookmarks, global hotkey while in game.
- Rule engine (TOML): events, value changes, thresholds with hysteresis, sub-frame presence,
  stream anomalies, range rules ("while in quantum travel"). Runs live and on older files.
- Instant replay: keep the last N minutes in memory, save on a hotkey.

### M4 editing
- Non-destructive clip lists over immutable source recordings.
- Trim, split, delete range, extract ranges or bookmarked ranges, concatenate.
- Export: `.bbrec`, SDK capture, JSON Lines, CSV of chosen catalog fields.
- Remove player details on export: player name, shard, contract giver, UEC.

### M5 later
- Value overrides over a range, synthetic scenarios from keyframes, diff two recordings,
  sync with a screen recording.

## Open points
- Final name. It must not look official (see the SDK's `TRADEMARKS.md`).
- Licence for this repository's own code.
