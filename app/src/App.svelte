<script lang="ts">
  import { open, save } from "@tauri-apps/plugin-dialog";
  import {
    api,
    type FrameDetail,
    type HeaderMode,
    type RecordingInfo,
    type Series,
    type Status,
    type Transport,
  } from "./lib/api";
  import Chart from "./lib/Chart.svelte";
  import { formatBytes, formatTime } from "./lib/format";
  import Inspector from "./lib/Inspector.svelte";
  import Timeline from "./lib/Timeline.svelte";

  const FILTERS = [{ name: "Recording", extensions: ["bbrec"] }];
  const COLORS = ["#4fb3ff", "#f0b429", "#3fb950", "#ff7b72", "#d2a8ff", "#56d4dd"];
  const PINNED_KEY = "bb.pinned";
  const SERIES_POINTS = 2000;

  let status = $state<Status>({ player: null, server: null, recorder: null });
  let recording = $state<RecordingInfo | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Record form. The passphrase stays in the OS keychain; the UI only knows whether one is saved.
  let recAddr = $state("127.0.0.1:2942");
  let recPassphrase = $state("");
  let recShow = $state(false);
  let recRemember = $state(true);
  let recSaved = $state(false);
  let recGameVersion = $state("");
  let recNote = $state("");

  // Server form
  let srvAddr = $state("127.0.0.1:2942");
  let srvPassphrase = $state("test");
  let srvAnyPassphrase = $state(false);

  // Charts and inspector
  let pinned = $state<string[]>(JSON.parse(localStorage.getItem(PINNED_KEY) ?? "null") ?? []);
  let series = $state<Series | null>(null);
  let detail = $state<FrameDetail | null>(null);

  const player = $derived(status.player);
  const recorder = $derived(status.recorder);
  const recorderActive = $derived(
    recorder !== null && recorder.state !== "Stopped" && recorder.state !== "Unauthenticated",
  );
  const fields = $derived(recording?.overview.fields ?? []);
  const fieldById = $derived(new Map(fields.map((f) => [f.id, f])));
  const charted = $derived(pinned.filter((id) => fieldById.has(id)));
  const chartedFields = $derived(charted.map((id) => fieldById.get(id)!));
  const unpinned = $derived(
    fields.filter((f) => !pinned.includes(f.id)).sort((a, b) => Number(b.varies) - Number(a.varies)),
  );
  const currentText = $derived(new Map((detail?.readings ?? []).map((r) => [r.id, r.text])));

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

  $effect(() => {
    api.passphraseSaved().then((saved) => (recSaved = saved), () => (recSaved = false));
    api.startupFile().then((path) => path && openFile(path));
  });

  // The inspector follows the playhead. One request at a time; the newest index wins.
  let detailWanted = -1;
  let detailBusy = false;
  async function fetchDetail() {
    if (detailBusy) return;
    detailBusy = true;
    try {
      let shown = -1;
      while (shown !== detailWanted) {
        const index = detailWanted;
        detail = await api.frameDetail(index);
        shown = index;
      }
    } catch (e) {
      error = String(e);
    } finally {
      detailBusy = false;
    }
  }
  $effect(() => {
    const index = player?.index;
    if (index === undefined || !recording) return;
    detailWanted = index;
    fetchDetail();
  });

  $effect(() => {
    localStorage.setItem(PINNED_KEY, JSON.stringify(pinned));
  });

  $effect(() => {
    const ids = charted;
    if (!recording || ids.length === 0) {
      series = null;
      return;
    }
    let alive = true;
    api.series(ids, SERIES_POINTS).then(
      (s) => alive && (series = s),
      (e) => alive && (error = String(e)),
    );
    return () => {
      alive = false;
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
    if (!info) return;
    detail = null;
    series = null;
    recording = info;
    if (!pinned.some((id) => info.overview.fields.some((f) => f.id === id))) {
      // Nothing pinned that this recording has: chart a few measurements that move.
      pinned = info.overview.fields
        .filter((f) => f.varies && f.continuous)
        .slice(0, 3)
        .map((f) => f.id);
    }
  }

  const transport = (command: Transport) => run(() => api.transport(command));

  async function startRecording() {
    const path = await save({ filters: FILTERS, defaultPath: defaultFileName() });
    if (!path) return;
    notice = null;
    const typed = recPassphrase.trim() || null;
    const ok = await run(() =>
      api.recordStart({
        addr: recAddr,
        passphrase: typed,
        remember: recRemember,
        path,
        gameVersion: recGameVersion.trim() || null,
        note: recNote.trim() || null,
      }),
    );
    if (ok !== undefined && typed) {
      recPassphrase = "";
      if (recRemember) recSaved = true;
    }
  }

  async function forgetPassphrase() {
    await run(() => api.passphraseForget());
    recSaved = await api.passphraseSaved().catch(() => false);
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

  function pin(id: string) {
    if (!pinned.includes(id)) pinned = [...pinned, id];
  }
  function unpin(id: string) {
    pinned = pinned.filter((p) => p !== id);
  }

  function setTiming(value: string) {
    transport({
      kind: "timing",
      value: value === "recorded" ? { kind: "recorded" } : { kind: "fixedMs", value: Number(value) },
    });
  }

  function onKey(e: KeyboardEvent) {
    const tag = (e.target as HTMLElement)?.tagName;
    if (!player || tag === "INPUT" || tag === "SELECT") return;
    if (e.key === " ") {
      e.preventDefault();
      transport({ kind: player.playing ? "pause" : "play" });
    } else if (e.key === "ArrowLeft") {
      transport({ kind: "step", value: e.shiftKey ? -20 : -1 });
    } else if (e.key === "ArrowRight") {
      transport({ kind: "step", value: e.shiftKey ? 20 : 1 });
    } else if (e.key === "Home") {
      transport({ kind: "seek", value: 0 });
    } else if (e.key === "End") {
      transport({ kind: "seek", value: player.frame_count - 1 });
    }
  }
</script>

<svelte:window onkeydown={onKey} />

<header>
  <h1>sc-blackbox</h1>
  <span class="tag">unofficial · not affiliated with Cloud Imperium Games</span>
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
  <div class="pair">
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
              placeholder={recSaved ? "Saved in the system keychain" : "Options › Comms, FOIP, VR & Head Tracking"}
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
          <button class="primary" onclick={startRecording} disabled={!recPassphrase.trim() && !recSaved}>Record…</button>
          {#if recPassphrase.trim()}
            <label class="inline"><input type="checkbox" bind:checked={recRemember} /> Remember in the system keychain</label>
          {:else if recSaved}
            <button class="link inline-link" onclick={forgetPassphrase}>Forget the saved passphrase</button>
          {/if}
        {/if}
      </div>
      {#if recorder}
        <div class="row stats">
          <span class="state state-{recorder.state.toLowerCase()}">{recorder.state}</span>
          <span>{formatTime(recorder.elapsed_us)}</span>
          <span>{recorder.frames} frames</span>
          <span>{formatBytes(recorder.bytes)}</span>
          <span>seq {recorder.last_sequence}</span>
          {#if recorder.stalls}<span class="warn">{recorder.stalls} stalls</span>{/if}
          {#if recorder.sequence_resets}<span class="warn">{recorder.sequence_resets} sequence resets</span>{/if}
          {#if recorder.disconnects}<span class="warn">{recorder.disconnects} disconnects</span>{/if}
        </div>
      {/if}
      {#if recorder?.last_error}<p class="muted">{recorder.last_error}</p>{/if}
      {#if recorder && !recorderActive}
        <button class="link" onclick={stopRecording}>Finish and open the recording</button>
      {/if}
    </section>

    <section class="card">
      <h2>Replay server</h2>
      <p class="muted">Point your app at this address. It serves the open recording as if it were the game.</p>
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
  </div>

  <section class="card">
    <div class="row">
      <h2 class="inline-h">Recording</h2>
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
        <span>{recording.overview.events.length} events</span>
        <span>{recording.actions ? "action list recorded" : "no action list"}</span>
        {#if recording.meta.game_version}<span>game {recording.meta.game_version}</span>{/if}
        {#if recording.meta.note}<span>“{recording.meta.note}”</span>{/if}
        {#if recording.meta.finished === "0"}<span class="warn">not finished (cut short)</span>{/if}
      </div>

      <Timeline
        lanes={recording.overview.lanes}
        events={recording.overview.events}
        markers={recording.markers}
        duration_us={player.duration_us}
        t_us={player.t_us}
        onseek={(t) => transport({ kind: "seekTime", value: t })}
      />

      <div class="row transport">
        <button onclick={() => transport({ kind: "seek", value: 0 })} title="First frame (Home)">⏮</button>
        <button onclick={() => transport({ kind: "step", value: -1 })} title="Previous frame (←, Shift for 20)">◀︎|</button>
        {#if player.playing}
          <button class="primary" onclick={() => transport({ kind: "pause" })} title="Pause (Space)">Pause</button>
        {:else}
          <button class="primary" onclick={() => transport({ kind: "play" })} title="Play (Space)">Play</button>
        {/if}
        <button onclick={() => transport({ kind: "step", value: 1 })} title="Next frame (→, Shift for 20)">|▶︎</button>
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

      <div class="row output">
        <span class="muted">Replay output</span>
        <label class="inline" title="Recorded: the gaps as received. Fixed: one frame every N ms.">
          Timing
          <select
            value={player.timing.kind === "recorded" ? "recorded" : String(player.timing.value)}
            onchange={(e) => setTiming(e.currentTarget.value)}
          >
            <option value="recorded">as recorded</option>
            {#each [20, 33, 50, 100, 250] as ms}
              <option value={String(ms)}>every {ms} ms</option>
            {/each}
          </select>
        </label>
        <label
          class="inline"
          title="Continuous: the sequence keeps rising across seeks, loops and pauses, like the game's. Original: the recorded bytes, unchanged."
        >
          Header
          <select
            value={player.header_mode}
            onchange={(e) => transport({ kind: "headerMode", value: e.currentTarget.value as HeaderMode })}
          >
            <option value="continuous">continuous sequence</option>
            <option value="continuousNow">continuous, game time = now</option>
            <option value="original">original bytes</option>
          </select>
        </label>
        <label
          class="inline"
          title="The game sends contract details only when they change. Priming adds them to the first frame a client gets, and after every seek."
        >
          <input
            type="checkbox"
            checked={player.prime}
            onchange={(e) => transport({ kind: "prime", value: e.currentTarget.checked })}
          />
          Prime contract details
          {#if player.primable_frames === 0}<span class="muted">(none in this recording)</span>{/if}
        </label>
        {#if status.server}<span class="muted">sent seq {player.sent_sequence}</span>{/if}
      </div>
    {/if}
  </section>

  {#if recording}
    <div class="workspace">
      <section class="card">
        <div class="row">
          <h2 class="inline-h">Charts</h2>
          <select
            value=""
            onchange={(e) => {
              pin(e.currentTarget.value);
              e.currentTarget.value = "";
            }}
            disabled={unpinned.length === 0}
          >
            <option value="" disabled>Add a field…</option>
            {#each unpinned as f (f.id)}
              <option value={f.id}>{f.long_label ?? f.label}{f.unit ? ` (${f.unit})` : ""}{f.varies ? "" : " · constant"}</option>
            {/each}
          </select>
        </div>
        {#if series && series.columns.length === charted.length}
          {#each chartedFields as f, i (f.id)}
            <Chart
              t={series.t}
              values={series.columns[i]}
              label={f.long_label ?? f.label}
              unit={f.unit}
              continuous={f.continuous}
              color={COLORS[i % COLORS.length]}
              current={currentText.get(f.id) ?? null}
              playhead_s={(player?.t_us ?? 0) / 1e6}
              onseek={(s) => transport({ kind: "seekTime", value: Math.max(0, Math.round(s * 1e6)) })}
              onremove={() => unpin(f.id)}
            />
          {/each}
        {:else if charted.length === 0}
          <p class="muted">Pick a field to chart, or use Chart in the inspector.</p>
        {/if}
      </section>

      <section class="card">
        <Inspector {detail} {pinned} onpin={pin} />
      </section>
    </div>
  {/if}
</main>
