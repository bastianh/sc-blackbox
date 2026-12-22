# sc-blackbox

> [!IMPORTANT]
> **Built with AI.** AI tools were used to develop this project.

Record the telemetry stream of your own Star Citizen game client, then replay it through a
stand-in for the game's telemetry service. Your telemetry app connects to the replay exactly as
it connects to the game, so you can develop and test it without running the game.

**Unofficial.** Not affiliated with or endorsed by Cloud Imperium Games. Built on the
[Star Citizen SDK](https://github.com/cig-oss/starcitizen-sdk) and subject to its Developer
Terms: free, non-commercial use only. Recordings contain your player data (name, location,
balance); keep them to yourself unless you remove it.

Status: M3 (bookmarks) done. See [PLAN.md](PLAN.md).

## Screenshots

A recording with its timeline, bookmarks, charts and frame inspector:

![An open recording with timeline, bookmarks, charts and frame inspector](docs/screenshots/recording.png)

Recording from the game and the replay server:

![The start screen with the record card and the replay server](docs/screenshots/start.png)

## What works

- **Record** every frame from the game as raw bytes, with receive times. Marks connects,
  disconnects, stalls and sequence resets. Snapshots the triggerable action list. Reconnects after a failure.
- **Replay** through `GameTelemetryService` on any address, with the passphrase check, the
  recorded action list, and a log of `TriggerGameAction` calls (logged only, never sent to a game).
  Play, pause, seek, step, speed and loop. All clients share one playhead.
- **Fake game** faults for testing a client's error handling: disconnects, outages, stalls,
  corrupt frames, passphrase changes, lockouts, frame loss and jitter.
- **Bookmarks**: points and ranges, by hand, by global hotkey while you play, or from rules
  (TOML) that run live or over older recordings. Play or loop just one range.
- **Instant replay**: keep the last minutes in memory and save them when something happens.
- **Convert** to and from SDK capture files (`sc_telemetry_mock::capture`).

## Layout

| Path | Contents |
|---|---|
| `crates/bb-format` | `.bbrec` format: one SQLite file, zstd chunks of raw frames. SDK capture import and export. |
| `crates/bb-record` | Recorder. |
| `crates/bb-replay` | Playback clock and replay server. |
| `crates/bb-rules` | Auto-bookmark rule engine. |
| `crates/bb-cli` | The `bb` command. |
| `app/` | Tauri 2 + Svelte 5 app. |

The SDK crates are path dependencies on `../starcitizen-sdk`. Clone the SDK next to this repo.

## Prerequisites

Rust 1.88 or later, `protoc` on your `PATH` (the SDK's build script runs it), Node.js 22 or
later. On Windows, the WebView2 runtime (Windows 10 and 11 usually include it).

## CLI

```
cargo build -p bb-cli          # builds target/debug/bb(.exe)
```

Record (the passphrase comes from **Options > Comms, FOIP, VR & Head Tracking** in the game;
the environment variable keeps it out of your shell history):

```
$env:SC_TELEMETRY_PASSPHRASE = "<passphrase>"
bb record -o session.bbrec --game-version 4.x
```

Replay. While the game runs it holds port 2942, so pick another port; with the game closed,
the default `127.0.0.1:2942` makes the replay a drop-in for it:

```
bb play session.bbrec --addr 127.0.0.1:2950 --passphrase test --loop
```

By default the replay keeps `FrameHeader.sequence` rising across seeks, loops and pauses, like
the game's, and hands clients that join mid-recording the contract details they missed. Only
the header changes; every other byte is as recorded. `--header original --no-prime` sends the
recorded bytes unchanged; `--timing 50` sends a frame every 50 ms instead of as recorded.

`--skip-idle` jumps over stretches where no reading changes: after each change it plays one
more second (`--skip-idle 3` for three), then jumps to the frame before the next change, so the
change itself arrives as recorded. Frames with events always play. Readings that change all the
time can be left out with `--ignore heart_rate`. Skipped frames never go out; clients see a jump,
as after a seek.

`bb play` is also a fake game for testing a client's error handling. While it runs, type
`help` for the faults it can inject: `disconnect`, `outage 5s`, `stall 2s`, `corrupt`,
`regen <passphrase>`, `lockout`, `drop 10`, `jitter 40`, `nopass on`, `actions filtered`...
`TriggerGameAction` follows the game's rules by default (rate limit, holds, `FILTERED` while a
menu is open); nothing is ever forwarded to a game. For CI, schedule faults at recording times
and stop at the end:

```
bb play session.bbrec --addr 127.0.0.1:2950 --wait-for-client --until-end `
  --at 10s=disconnect --at "20s=stall 2s" --summary replay.json
```

It exits with code 3 if no client received a frame; `replay.json` has the client list and every
trigger call with its answer.

### Bookmarks and rules

```
bb bookmarks x.bbrec                          # list (--json for scripts)
bb bookmarks x.bbrec add 1:23.5 --label "crash"
bb bookmarks x.bbrec add 2:00 --to 2:45 --label "dogfight" --color "#ff7b72"
bb bookmarks x.bbrec delete 4
bb rules --example > rules.toml               # every option, explained
bb rules x.bbrec --rules rules.toml --dry-run # show what the rules find
bb rules x.bbrec --rules rules.toml           # replace the bookmarks rules made before
bb play x.bbrec --bookmark dogfight --loop    # or --range 2:00-2:45
```

`bb record --rules rules.toml` bookmarks while recording. `bb record --replay 5m` keeps the
last five minutes in memory (with `-o` it also writes the whole session; without, only what you
save). While it runs, type `mark [label]`, `range [label]` (again to end it), or
`save [file]`. Saved replays go to `--replay-dir` as `replay-<UTC time>.bbrec`.

Other commands: `bb info [--frames]`, `bb frame x.bbrec 100 [--catalog | --overview]`,
`bb frame x.bbrec --changes [--ignore heart_rate]` (every frame where a reading or the mission changes),
`bb import <capture.pb> -o x.bbrec`, `bb export x.bbrec -o capture.pb`.

The SDK's `.proto` files are read at build time from `../starcitizen-sdk`; set
`SC_TELEMETRY_PROTO_DIR` to point elsewhere.

No session yet? `cargo run -p bb-format --example sample -- sample.bbrec` writes a 30-second
synthetic recording.

## App

```
cd app
npm install
npx tauri dev
```

Global hotkeys (configurable under **Hotkeys** in the record card) work while the game has
focus: Ctrl+Alt+B bookmarks, Ctrl+Alt+R starts and ends a range, Ctrl+Alt+S saves the instant
replay. On Windows the app polls the keys, because the game blocks registered hotkeys; the keys
also reach the game. In a recording: `B` bookmarks the playhead, `I` and `O` select, `Esc`
clears, `N` / `Shift+N` jump to the next / previous change in the inspector.

## Tests

```
cargo test --workspace
```

The tests run the recorder against the SDK's `MockServer` and the SDK client against the
replay server.

## Licence

The code in this repository is under the [MIT licence](LICENSE). That doesn't cover the Star
Citizen SDK it builds on: the SDK, and any build that contains it, stays under the SDK's
Developer Terms (free, non-commercial use only).
