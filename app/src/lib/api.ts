// Typed wrappers over the Tauri commands in src-tauri/src/main.rs.
import { invoke } from "@tauri-apps/api/core";

export interface MarkerInfo {
  t_us: number;
  kind: string;
  detail: string;
}

export interface RecordingInfo {
  path: string;
  frames: number;
  duration_us: number;
  meta: Record<string, string>;
  markers: MarkerInfo[];
  actions: number;
}

export interface PlayState {
  index: number;
  frame_count: number;
  t_us: number;
  duration_us: number;
  playing: boolean;
  speed: number;
  looping: boolean;
  frames_sent: number;
}

export interface TriggerCall {
  unix_ms: number;
  action_name: string;
  hold_ms: number | null;
}

export interface ServerStats {
  addr: string;
  clients: number;
  streams_opened: number;
  frames_sent: number;
  rejected_calls: number;
  triggers: TriggerCall[];
}

export interface RecorderStatus {
  path: string;
  state: "Connecting" | "Streaming" | "Retrying" | "Unauthenticated" | "Stopped";
  frames: number;
  bytes: number;
  elapsed_us: number;
  stalls: number;
  sequence_resets: number;
  disconnects: number;
  last_sequence: number;
  last_error: string | null;
}

export interface Status {
  player: PlayState | null;
  server: ServerStats | null;
  recorder: RecorderStatus | null;
}

export interface RecordSummary {
  path: string;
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
  | { kind: "loop"; value: boolean };

export const api = {
  openRecording: (path: string) => invoke<RecordingInfo>("open_recording", { path }),
  transport: (command: Transport) => invoke<void>("transport", { command }),
  serverStart: (addr: string, passphrase: string | null) =>
    invoke<ServerStats>("server_start", { addr, passphrase }),
  serverStop: () => invoke<void>("server_stop"),
  recordStart: (args: {
    addr: string;
    passphrase: string;
    path: string;
    gameVersion: string | null;
    note: string | null;
  }) => invoke<void>("record_start", args),
  recordStop: () => invoke<RecordSummary>("record_stop"),
  status: () => invoke<Status>("status"),
};
