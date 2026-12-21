// Typed wrappers over the Tauri commands in src-tauri/src/main.rs.
import { invoke } from "@tauri-apps/api/core";

export interface MarkerInfo {
  t_us: number;
  kind: string;
  detail: string;
}

export interface Span {
  t_start_us: number;
  t_end_us: number;
  label: string;
}

export interface Lane {
  name: string;
  kind: "presence" | "state";
  spans: Span[];
}

export interface EventMark {
  t_us: number;
  index: number;
  kind: string;
}

export interface FieldInfo {
  id: string;
  label: string;
  long_label: string | null;
  unit: string | null;
  continuous: boolean;
  samples: number;
  varies: boolean;
}

export interface Overview {
  duration_us: number;
  lanes: Lane[];
  events: EventMark[];
  fields: FieldInfo[];
}

/// A point (t_end_us null) or range of a recording. `source` is "manual", "hotkey" or "rule:<name>".
export interface Bookmark {
  id: number;
  t_start_us: number;
  t_end_us: number | null;
  label: string;
  color: string | null;
  note: string;
  source: string;
}

export interface RecordingInfo {
  path: string;
  frames: number;
  duration_us: number;
  meta: Record<string, string>;
  markers: MarkerInfo[];
  actions: number;
  bookmarks: Bookmark[];
  overview: Overview;
}

export interface RulesRun {
  found: number;
  replaced: number;
  bookmarks: Bookmark[];
}

export interface Hotkeys {
  mark: string;
  range: string;
  save: string;
}

export interface HotkeyEvent {
  ok: boolean;
  message: string;
}

export interface Reading {
  id: string;
  label: string;
  long_label: string | null;
  text: string;
  number: number | null;
}

export interface FrameDetail {
  index: number;
  t_us: number;
  sequence: number;
  game_time_unix_ms: number;
  size: number;
  json: unknown;
  previous: unknown;
  readings: Reading[];
  previous_readings: Reading[];
  error: string | null;
}

export interface Series {
  t: number[];
  columns: (number | null)[][];
}

export type Timing = { kind: "recorded" } | { kind: "fixedMs"; value: number };
export type HeaderMode = "original" | "continuous" | "continuousNow";

export interface PlayState {
  index: number;
  frame_count: number;
  t_us: number;
  duration_us: number;
  playing: boolean;
  speed: number;
  looping: boolean;
  timing: Timing;
  header_mode: HeaderMode;
  prime: boolean;
  primable_frames: number;
  frames_sent: number;
  sent_sequence: number;
  range: [number, number] | null;
  range_us: [number, number] | null;
  stop_at: number | null;
  /// While skipping idle stretches: how long playing goes on after a change.
  skip_idle_ms: number | null;
  skipped_us: number;
}

export interface SkipSummary {
  changes: number;
  skippable_us: number;
}

export type ActionStatus =
  | "ok"
  | "unknownAction"
  | "mapInactive"
  | "rateLimited"
  | "failed"
  | "holdNotAllowed"
  | "filtered";

export const ACTION_STATUSES: ActionStatus[] = [
  "ok",
  "unknownAction",
  "mapInactive",
  "rateLimited",
  "failed",
  "holdNotAllowed",
  "filtered",
];

export type ActionMode =
  | { kind: "accept" }
  | { kind: "gameLike" }
  | { kind: "always"; value: ActionStatus };

export interface TriggerCall {
  unix_ms: number;
  t_us: number | null;
  peer: string | null;
  action_name: string;
  hold_ms: number | null;
  status: ActionStatus;
  message: string;
}

export interface ClientStats {
  id: number;
  peer: string | null;
  user_agent: string | null;
  connected_unix_ms: number;
  frames_sent: number;
  frames_skipped: number;
  frames_dropped: number;
}

export interface Conditions {
  drop_percent: number;
  jitter_ms: number;
  no_passphrase_yet: boolean;
}

export type Fault =
  | { kind: "disconnect" }
  | { kind: "outage"; ms: number }
  | { kind: "endStreams" }
  | { kind: "stall"; ms: number }
  | { kind: "corruptFrame" }
  | { kind: "regeneratePassphrase"; passphrase: string }
  | { kind: "lockout" }
  | { kind: "kick"; client: number };

export interface ServerStats {
  addr: string;
  clients: number;
  client_list: ClientStats[];
  streams_opened: number;
  frames_sent: number;
  rejected_calls: number;
  triggers: TriggerCall[];
  triggers_total: number;
  conditions: Conditions;
  action_mode: ActionMode;
  passphrase_required: boolean;
  locked_out: boolean;
  outage: boolean;
  stalled: boolean;
}

export interface RecorderStatus {
  path: string | null;
  state: "Connecting" | "Streaming" | "Retrying" | "Unauthenticated" | "Stopped";
  frames: number;
  bytes: number;
  elapsed_us: number;
  stalls: number;
  sequence_resets: number;
  disconnects: number;
  last_sequence: number;
  last_error: string | null;
  rules: number;
  bookmarks: number;
  last_bookmark: [string, number] | null;
  range_open_since_us: number | null;
  replay_us: number | null;
}

export interface Status {
  player: PlayState | null;
  server: ServerStats | null;
  recorder: RecorderStatus | null;
}

export interface RecordSummary {
  path: string | null;
  frames: number;
  duration_us: number;
  raw_bytes: number;
  stored_bytes: number;
}

export type Transport =
  | { kind: "play" }
  | { kind: "pause" }
  | { kind: "seek"; value: number }
  | { kind: "seekTime"; value: number }
  | { kind: "step"; value: number }
  | { kind: "speed"; value: number }
  | { kind: "loop"; value: boolean }
  | { kind: "timing"; value: Timing }
  | { kind: "headerMode"; value: HeaderMode }
  | { kind: "prime"; value: boolean }
  | { kind: "range"; value: [number, number] | null }
  | { kind: "playUntil"; value: number };

export const api = {
  openRecording: (path: string) => invoke<RecordingInfo>("open_recording", { path }),
  startupFile: () => invoke<string | null>("startup_file"),
  frameDetail: (index: number) => invoke<FrameDetail>("frame_detail", { index }),
  series: (ids: string[], maxPoints: number) => invoke<Series>("series", { ids, maxPoints }),
  transport: (command: Transport) => invoke<void>("transport", { command }),
  findChange: (from: number, forward: boolean, ignore: string[]) =>
    invoke<number | null>("find_change", { from, forward, ignore }),
  skipIdle: (keepMs: number | null, ignore: string[]) =>
    invoke<SkipSummary | null>("skip_idle", { keepMs, ignore }),
  bookmarkAdd: (bookmark: Bookmark) => invoke<Bookmark[]>("bookmark_add", { bookmark }),
  bookmarkUpdate: (bookmark: Bookmark) => invoke<Bookmark[]>("bookmark_update", { bookmark }),
  bookmarkDelete: (id: number) => invoke<Bookmark[]>("bookmark_delete", { id }),
  rulesExample: () => invoke<string>("rules_example"),
  rulesCheck: (text: string) => invoke<string[]>("rules_check", { text }),
  rulesRun: (text: string) => invoke<RulesRun>("rules_run", { text }),
  serverStart: (addr: string, passphrase: string | null) =>
    invoke<ServerStats>("server_start", { addr, passphrase }),
  serverStop: () => invoke<void>("server_stop"),
  serverFault: (fault: Fault) => invoke<void>("server_fault", { fault }),
  serverConditions: (conditions: Conditions) => invoke<void>("server_conditions", { conditions }),
  serverActionMode: (mode: ActionMode) => invoke<void>("server_action_mode", { mode }),
  passphraseSaved: () => invoke<boolean>("passphrase_saved"),
  passphraseForget: () => invoke<void>("passphrase_forget"),
  recordStart: (args: {
    addr: string;
    passphrase: string | null;
    remember: boolean;
    path: string | null;
    gameVersion: string | null;
    note: string | null;
    rules: string | null;
    replayMinutes: number | null;
  }) => invoke<void>("record_start", args),
  recordStop: () => invoke<RecordSummary>("record_stop"),
  recordMark: (label: string) => invoke<Bookmark>("record_mark", { label }),
  recordRange: (label: string) => invoke<Bookmark | null>("record_range", { label }),
  replaySave: (path: string | null, name: string | null) =>
    invoke<RecordSummary>("replay_save", { path, name }),
  hotkeysSet: (hotkeys: Hotkeys, replayDir: string | null) =>
    invoke<string[]>("hotkeys_set", { hotkeys, replayDir }),
  status: () => invoke<Status>("status"),
};
