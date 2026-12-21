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
| `bb-record` | Live capture: raw-byte stream loop, receive timestamps, stall and sequence-reset markers, reconnect markers, action list snapshot. |
| `bb-replay` | Playback clock (play, pause, seek, speed, loop) shared by all clients, and the gRPC server. Later: fault injection, action emulation. |
| `bb-cli` | Headless `record`, `play`, `info`, `frame`, `bookmarks`, `rules`, `import`, `export` for scripts and CI. |
| `app/` | Tauri 2 shell and Svelte 5 frontend. |
| `bb-rules` | Auto-bookmark rules (TOML) on events, field-catalog ids, proto paths and stream markers. |
| `bb-edit` (later) | Clip lists, trim, split, concatenate, exports, anonymisation. |

## Recording format (`.bbrec`, SQLite)

- `meta(key, value)`: format version, schema package, SDK version, game version, recorded at, app version.
- `chunks`: about one second of frames each, zstd-compressed. Columns for first frame index, frame count,
  time range and sequence range, so a seek reads one chunk.
  Each record inside a chunk: receive time (µs since the start), length, raw `TelemetryStreamResponse` bytes.
- `markers(t_us, kind, detail)`: connect, disconnect, sequence gap, recorder notes.
- `actions(t_us, data)`: `ListTriggerableActionsResponse` snapshots.
- `bookmarks(id, kind, t_start_us, t_end_us, label, color, note, source)`: points (`t_end_us` null) and
  ranges. `source` is `manual`, `hotkey` or `rule:<name>`; running rules again replaces only `rule:` rows.

WAL mode and one transaction per chunk, so a crash loses at most the last second.

## Milestones

### M0 spike (this scaffold)
- [x] Workspace, `bb-format` with SQLite chunks, SDK capture import and export.
- [x] `bb-record`: raw-byte recorder with timestamps, gap and disconnect markers, reconnect.
- [x] `bb-replay`: shared playback clock and a raw-byte `GameTelemetryService` server with a passphrase check.
- [x] `bb-cli`: `record`, `play`, `info`, `import`, `export`.
- [x] Tauri 2 + Svelte 5 shell: open a recording, start the replay server, play, pause, seek, speed, loop, record.
- [x] Record a real session (2026-12-21, 45 s on foot, see findings below).
- [x] Measure frame size and compression on real data. The one-second chunk size stays.
- [ ] Check the official Telemetry Viewer against the replay server.
- [ ] Record a session with a vehicle, weapons, quantum travel and debug info turned on.

### Findings from the first real recording
- **`FrameHeader.sequence` counts game frames, not stream frames.** It rose by 4 per frame on
  median (about 76/s at 19 frames/s) and never went backwards. The SDK docs say "increases by 1
  for each frame"; that isn't what the game does. The recorder now marks only a sequence that
  doesn't rise (`sequence_reset`) and waits longer than 250 ms (`stall`). bb 0.1.0 wrote a
  false `sequence_gap` marker for nearly every frame; readers ignore that kind.
- **Cadence:** frames arrived every 51.9 ms on median (50.2–54.8), so about 19.3 frames/s, not 20.
  `game_time_unix_ms` steps unevenly (14–77 ms) but tracks the receive clock over the session.
- **Size:** about 307 bytes per frame on foot (actor and game only). zstd shrinks chunks 12x:
  about 0.5 KiB/s, or 1.8 MiB per hour.
- **Schema:** every frame re-encodes to its exact bytes, so this game build sends no fields that
  schema v1 doesn't know.

### M1 record and play
- [x] Passphrase in the OS keychain (`keyring` 4: Windows Credential Manager, macOS Keychain,
  Secret Service). Never written to a file and never sent back to the UI.
- [x] Priming: the first frame a client gets, and the first after a seek, jump or loop, carries
  the last known contract details (`ActorContract.details` comes only when the revision changes).
  Stepping one frame forward doesn't count as a jump. `bb play --no-prime` turns it off.
- [x] Header rewriting (default `continuous`): `sequence` keeps rising across seek, loop and
  pause, by the recording's own step between consecutive frames and by the median step across a
  jump. Only the header is replaced; every other byte stays as recorded, unknown fields included.
  `original` sends the recorded bytes; `now` also sets `game_time_unix_ms` to the current time.
- [ ] Shift `ends_at_unix_ms` and universe time along with game time in `now` mode.
- [x] Timing modes: as recorded, or a fixed interval (`bb play --timing 50`). The clock counts
  from its last deadline, so Windows timer overshoot doesn't slow playback.
- [ ] "As fast as possible" timing (a 1 ms interval comes close).
- [x] Timeline v1: state lanes (game state, menu, game mode, vehicle, location), presence lanes
  (vehicle, weapons, turret, actor, force feedback, debug info, contract), events and markers.
  Click or drag to seek.
- [x] uPlot charts of pinned catalog fields, values in display units, min/max downsampling to
  2,000 points, playhead, click to seek. Pins persist between sessions.
- [x] Frame inspector: catalog values as the Viewer formats them, the JSON tree (from the SDK's
  `.proto` files via prost-reflect), both with changes from the previous frame marked.
- [x] `bb frame <file> [index] [--catalog | --overview]`, and `sc-blackbox <file>.bbrec` opens a file.
- Lazy chunk loading: deferred. Real data costs about 22 MB per hour in memory, so a whole
  recording fits for now.

### M2 fake game
- [x] One-off faults: disconnect (connections dropped at the TCP level, like a crash), restart
  (disconnect, then refuse connections for a while), end streams (status OK), stall, corrupt
  frame, regenerate passphrase (streams end `UNAUTHENTICATED`, only the new one works),
  lockout (`RESOURCE_EXHAUSTED` for 1 s), kick one client.
- [x] Lasting conditions: lose a share of frames, jitter, no passphrase yet (`UNAVAILABLE`).
- [x] Game-like auth: 5 wrong passphrases within 1 s lock every caller out for 1 s, even with
  the right one. The game's numbers aren't documented; these are guesses.
- [x] `TriggerGameAction` modes: game rules (default), OK to everything, or one status for all.
  Game rules: only recorded actions (`UNKNOWN_ACTION`), holds only for holdable ones
  (`HOLD_NOT_ALLOWED`), 200 ms between triggers of an action and nothing while its hold runs
  (`RATE_LIMITED`, holds capped at 10 s), `FILTERED` while the frame being played has a menu
  open or is loading or in the front end. Calls are logged with the playhead, the client and
  the answer, and drawn on the timeline. Nothing is forwarded to a game.
- [ ] `MAP_INACTIVE` by action category (for example ship actions while on foot). The game's
  rule isn't documented.
- [ ] Per-action fixed answers (one status for every call exists).
- [x] Client list: address, user agent, frames sent, skipped (slow reader) and dropped (faults).
- [x] CLI: faults typed on stdin while `bb play` runs, `--at <time>=<command>` at recording
  times, `--drop`, `--jitter`, `--actions`, `--wait-for-client`, `--until-end` (exit code 3 if no
  client got a frame), `--summary <file.json>`. `bb export` already writes SDK captures for
  `MockServer::replay_file`.

### M3 bookmarks
- [x] Point and range bookmarks with label, note and color, stored in the `.bbrec`. App: a
  Bookmarks lane on the timeline, a list to edit, delete, go to or loop a range, `B` to bookmark
  the playhead, `I`/`O` to select, "Add selection", "Loop selection". CLI: `bb bookmarks`.
- [x] Global hotkeys while the game has focus (default Ctrl+Alt+B bookmark, Ctrl+Alt+R
  start/end range, Ctrl+Alt+S save instant replay; configurable). `RegisterHotKey` (what
  `tauri-plugin-global-shortcut` uses) doesn't fire while Star Citizen has focus, most likely
  because the game reads the keyboard through Raw Input with `RIDEV_NOHOTKEYS`; the game isn't
  elevated. On Windows a thread now polls `GetAsyncKeyState` every 10 ms instead, as OBS does;
  the keys also reach the game. Other systems keep the plugin. `bb record` takes `mark`,
  `range` and `save` on stdin instead.
- [x] Rule engine (`bb-rules`, TOML, see `crates/bb-rules/rules.example.toml`): game events,
  stream markers, field equals/above/below with hysteresis, `changes` (label `{value}`),
  sub-frame `present`, `all`/`any`/`not`, on catalog ids or proto paths. Point rules fire on the
  rising edge with a cooldown; range rules join gaps (`join_within`) and drop short ones
  (`min_duration`). Enum values match by their short name (`TRAVELING`). Runs live while
  recording (`bb record --rules`, app checkbox) and over files (`bb rules`, app "Run on this
  recording").
- [x] Playback limited to a range (`bb play --range 1:00-1:30`, `--bookmark <id|label>`, app Loop).
- [x] Instant replay: keep the last N minutes in memory, with or without a file being written
  (`bb record --replay 5m`, app "Instant replay only"); save on a hotkey or `save`. Saved clips
  start at 0, carry `instant_replay`/`offset_us` meta and the bookmarks inside the window, and
  their first frame is primed with the contract details that scrolled out of the window.
- [ ] Rules over field catalog values that need several frames (rates, "dropped by 20 within 2 s").
- [ ] Try the polling hotkeys in the real game, borderless and exclusive full screen.
- [x] Mission readings: the catalog doesn't cover `tracked_contract`, so the inspector (and
  `bb frame --catalog`) adds contract title, giver, objective, objectives done, time limit and
  id, with the details the game sends once per revision kept for the frames after.
- [x] Change stepping: next/previous frame where a reading (catalog or contract) changes, with
  fields to ignore (`N` / `Shift+N`), and "Play to next change", which plays at the set speed so
  clients see every frame and pauses there (`Command::PlayUntil`). `bb frame x.bbrec --changes
  [--ignore heart_rate]` lists every change.
- [x] Skip idle: while playing, jump over stretches where nothing changes (`Command::SkipIdle`,
  the change frames from `bb_inspect::change_frames`, events included). Plays `keep` (default
  1 s) after each change, then lands on the frame before the next one. App: "Skip idle" in the
  transport row, using the inspector's ignored readings; CLI: `bb play --skip-idle [s] --ignore`.
  Decided against dropping duplicate frames from recordings: zstd already stores them at about
  12x, and a replay with gaps would no longer behave like the game.
- [ ] Rules over contract details (`equals`/`present` see them only in the frame that carries
  them; `changes` already works).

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
