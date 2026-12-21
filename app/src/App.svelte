<script lang="ts">
  import { open, save } from "@tauri-apps/plugin-dialog";
  import { api, type RecordingInfo, type Status, type Transport } from "./lib/api";
  import { formatBytes, formatTime } from "./lib/format";

  const FILTERS = [{ name: "Recording", extensions: ["bbrec"] }];

  let status = $state<Status>({ player: null, server: null, recorder: null });
  let recording = $state<RecordingInfo | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Record form
  let recAddr = $state("127.0.0.1:2942");
  let recPassphrase = $state("");
  let recShow = $state(false);
  let recGameVersion = $state("");
  let recNote = $state("");

  // Server form
  let srvAddr = $state("127.0.0.1:2942");
  let srvPassphrase = $state("test");
  let srvAnyPassphrase = $state(false);

  // While dragging the seek slider, show the drag position, not the playhead.
  let scrubbing = $state<number | null>(null);

  const player = $derived(status.player);
  const recorder = $derived(status.recorder);
  const recorderActive = $derived(
    recorder !== null && recorder.state !== "Stopped" && recorder.state !== "Unauthenticated",
  );
  const sliderIndex = $derived(scrubbing ?? player?.index ?? 0);

  $effect(() => {
    let alive = true;
    const poll = async () => {
      try {
        const next = await api.status();
        if (alive) status = next;
      } catch (e) {
        if (alive) error = String(e);
      }
    };
    poll();
    const id = setInterval(poll, 200);
    return () => {
      alive = false;
      clearInterval(id);
    };
  });

  async function run<T>(action: () => Promise<T>): Promise<T | undefined> {
    error = null;
    try {
      return await action();
    } catch (e) {
      error = String(e);
      return undefined;
    }
  }

  async function openFile(path?: string) {
    const chosen = path ?? (await open({ filters: FILTERS, multiple: false, directory: false }));
    if (typeof chosen !== "string") return;
    const info = await run(() => api.openRecording(chosen));
    if (info) recording = info;
  }

  const transport = (command: Transport) => run(() => api.transport(command));

  async function startRecording() {
    const path = await save({ filters: FILTERS, defaultPath: defaultFileName() });
    if (!path) return;
    notice = null;
    await run(() =>
      api.recordStart({
        addr: recAddr,
        passphrase: recPassphrase,
        path,
        gameVersion: recGameVersion.trim() || null,
        note: recNote.trim() || null,
      }),
    );
  }

  async function stopRecording() {
    const summary = await run(() => api.recordStop());
    if (summary) {
      notice = `Saved ${summary.frames} frames (${formatTime(summary.duration_us)}, ${formatBytes(
        summary.stored_bytes,
      )}) to ${summary.path}.`;
      await openFile(summary.path);
    }
  }

  function defaultFileName() {
    const d = new Date();
    const pad = (n: number) => String(n).padStart(2, "0");
    return `session-${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(
      d.getHours(),
    )}${pad(d.getMinutes())}.bbrec`;
  }

  const startServer = () =>
    run(() => api.serverStart(srvAddr, srvAnyPassphrase ? null : srvPassphrase));
  const stopServer = () => run(() => api.serverStop());

  function markerLeft(t_us: number) {
    const d = recording?.duration_us ?? 0;
    return d > 0 ? `${(t_us / d) * 100}%` : "0%";
  }

  function onKey(e: KeyboardEvent) {
    if (!player || (e.target as HTMLElement)?.tagName === "INPUT") return;
    if (e.key === " ") {
      e.preventDefault();
      transport({ kind: player.playing ? "pause" : "play" });
    } else if (e.key === "ArrowLeft") {
      transport({ kind: "step", value: e.shiftKey ? -20 : -1 });
    } else if (e.key === "ArrowRight") {
      transport({ kind: "step", value: e.shiftKey ? 20 : 1 });
    }
  }
</script>

<svelte:window onkeydown={onKey} />

<header>
  <h1>sc-blackbox</h1>
  <span class="tag">unofficial · M0 spike</span>
</header>

{#if error}
  <div class="banner error" role="alert">
    {error}
    <button class="link" onclick={() => (error = null)}>Dismiss</button>
  </div>
{/if}
{#if notice}
  <div class="banner">{notice}</div>
{/if}

<main>
  <section class="card">
    <h2>Record from the game</h2>
    <div class="grid">
      <label>Address <input bind:value={recAddr} disabled={recorderActive} /></label>
      <label>
        Passphrase
        <span class="row">
          <input
            type={recShow ? "text" : "password"}
            bind:value={recPassphrase}
            disabled={recorderActive}
            placeholder="Options › Comms, FOIP, VR & Head Tracking"
          />
          <button class="small" onclick={() => (recShow = !recShow)}>{recShow ? "Hide" : "Show"}</button>
        </span>
      </label>
      <label>Game version <input bind:value={recGameVersion} disabled={recorderActive} placeholder="optional" /></label>
      <label>Note <input bind:value={recNote} disabled={recorderActive} placeholder="optional" /></label>
    </div>
    <div class="row">
      {#if recorderActive}
        <button class="danger" onclick={stopRecording}>Stop recording</button>
      {:else}
        <button class="primary" onclick={startRecording} disabled={!recPassphrase.trim()}>Record…</button>
      {/if}
      {#if recorder}
        <span class="state state-{recorder.state.toLowerCase()}">{recorder.state}</span>
        <span>{formatTime(recorder.elapsed_us)}</span>
        <span>{recorder.frames} frames</span>
        <span>{formatBytes(recorder.bytes)}</span>
        <span>seq {recorder.last_sequence}</span>
        {#if recorder.stalls}<span class="warn">{recorder.stalls} stalls</span>{/if}
        {#if recorder.sequence_resets}<span class="warn">{recorder.sequence_resets} sequence resets</span>{/if}
        {#if recorder.disconnects}<span class="warn">{recorder.disconnects} disconnects</span>{/if}
      {/if}
    </div>
    {#if recorder?.last_error}<p class="muted">{recorder.last_error}</p>{/if}
    {#if recorder && !recorderActive}
      <button class="link" onclick={stopRecording}>Finish and open the recording</button>
    {/if}
  </section>

  <section class="card">
    <h2>Recording</h2>
    <div class="row">
      <button onclick={() => openFile()}>Open…</button>
      {#if recording}
        <span class="path" title={recording.path}>{recording.path}</span>
      {:else}
        <span class="muted">No recording open.</span>
      {/if}
    </div>

    {#if recording && player}
      <div class="meta">
        <span>{recording.frames} frames</span>
        <span>{formatTime(recording.duration_us)}</span>
        <span>{recording.markers.length} markers</span>
        <span>{recording.actions ? "action list recorded" : "no action list"}</span>
        {#if recording.meta.game_version}<span>game {recording.meta.game_version}</span>{/if}
        {#if recording.meta.note}<span>“{recording.meta.note}”</span>{/if}
        {#if recording.meta.finished === "0"}<span class="warn">not finished (cut short)</span>{/if}
      </div>

      <div class="timeline">
        <div class="markers">
          {#each recording.markers as m}
            <span class="marker marker-{m.kind}" style:left={markerLeft(m.t_us)} title="{formatTime(m.t_us)} {m.kind} {m.detail}"></span>
          {/each}
        </div>
        <input
          type="range"
          min="0"
          max={Math.max(0, player.frame_count - 1)}
          value={sliderIndex}
          oninput={(e) => {
            scrubbing = Number(e.currentTarget.value);
            transport({ kind: "seek", value: scrubbing });
          }}
          onchange={() => (scrubbing = null)}
        />
      </div>

      <div class="row transport">
        <button onclick={() => transport({ kind: "seek", value: 0 })} title="First frame">⏮</button>
        <button onclick={() => transport({ kind: "step", value: -1 })} title="Previous frame (←)">◀︎|</button>
        {#if player.playing}
          <button class="primary" onclick={() => transport({ kind: "pause" })} title="Pause (Space)">Pause</button>
        {:else}
          <button class="primary" onclick={() => transport({ kind: "play" })} title="Play (Space)">Play</button>
        {/if}
        <button onclick={() => transport({ kind: "step", value: 1 })} title="Next frame (→)">|▶︎</button>
        <span class="clock">{formatTime(player.t_us)} / {formatTime(player.duration_us)}</span>
        <span class="muted">frame {player.index + 1} / {player.frame_count}</span>
        <label class="inline">
          Speed
          <select
            value={String(player.speed)}
            onchange={(e) => transport({ kind: "speed", value: Number(e.currentTarget.value) })}
          >
            {#each [0.1, 0.25, 0.5, 1, 2, 4, 10, 20] as s}
              <option value={String(s)}>{s}×</option>
            {/each}
          </select>
        </label>
        <label class="inline">
          <input
            type="checkbox"
            checked={player.looping}
            onchange={(e) => transport({ kind: "loop", value: e.currentTarget.checked })}
          />
          Loop
        </label>
      </div>
    {/if}
  </section>

  <section class="card">
    <h2>Replay server</h2>
    <p class="muted">
      Point your app (or the Telemetry Viewer) at this address. It serves the open recording as if it were the game.
    </p>
    <div class="grid">
      <label>Address <input bind:value={srvAddr} disabled={!!status.server} /></label>
      <label>
        Passphrase
        <span class="row">
          <input bind:value={srvPassphrase} disabled={!!status.server || srvAnyPassphrase} />
          <label class="inline"><input type="checkbox" bind:checked={srvAnyPassphrase} disabled={!!status.server} /> Accept any</label>
        </span>
      </label>
    </div>
    <div class="row">
      {#if status.server}
        <button class="danger" onclick={stopServer}>Stop server</button>
        <span class="state state-streaming">Listening on {status.server.addr}</span>
        <span>{status.server.clients} client{status.server.clients === 1 ? "" : "s"}</span>
        <span>{status.server.frames_sent} frames sent</span>
        {#if status.server.rejected_calls}<span class="warn">{status.server.rejected_calls} rejected calls</span>{/if}
      {:else}
        <button class="primary" onclick={startServer}>Start server</button>
      {/if}
    </div>
    {#if status.server?.triggers.length}
      <h3>TriggerGameAction calls (logged, never sent to a game)</h3>
      <ul class="log">
        {#each status.server.triggers.slice().reverse() as t}
          <li>
            <span class="muted">{new Date(t.unix_ms).toLocaleTimeString()}</span>
            {t.action_name}{t.hold_ms ? ` · hold ${t.hold_ms} ms` : ""}
          </li>
        {/each}
      </ul>
    {/if}
  </section>
</main>
