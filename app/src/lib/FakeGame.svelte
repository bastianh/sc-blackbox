<script lang="ts">
  // Makes the replay server misbehave like the game can, and shows who is connected and what
  // they asked the game to do. Nothing here reaches a real game.
  import {
    ACTION_STATUSES,
    api,
    type ActionMode,
    type ActionStatus,
    type Conditions,
    type Fault,
    type ServerStats,
  } from "./api";
  import { formatTime } from "./format";

  interface Props {
    server: ServerStats;
    onerror: (message: string) => void;
  }
  let { server, onerror }: Props = $props();

  let newPassphrase = $state("");
  let outageSeconds = $state(5);
  let stallMs = $state(2000);

  const fault = (f: Fault) => api.serverFault(f).catch((e) => onerror(String(e)));
  const setConditions = (change: Partial<Conditions>) =>
    api.serverConditions({ ...server.conditions, ...change }).catch((e) => onerror(String(e)));

  const modeValue = (m: ActionMode) => (m.kind === "always" ? `always:${m.value}` : m.kind);
  function setMode(value: string) {
    const mode: ActionMode = value.startsWith("always:")
      ? { kind: "always", value: value.slice(7) as ActionStatus }
      : ({ kind: value } as ActionMode);
    api.serverActionMode(mode).catch((e) => onerror(String(e)));
  }

  // "rateLimited" -> "rate limited"
  const words = (s: string) => s.replace(/[A-Z]/g, (c) => " " + c.toLowerCase());
  const time = (unix_ms: number) => new Date(unix_ms).toLocaleTimeString();

  async function regenerate() {
    await fault({ kind: "regeneratePassphrase", passphrase: newPassphrase });
    newPassphrase = "";
  }
</script>

<div class="row head">
  <h2 class="inline-h">Fake game</h2>
  {#if server.outage}<span class="state state-unauthenticated">Restarting</span>{/if}
  {#if server.stalled}<span class="state state-retrying">Stalled</span>{/if}
  {#if server.locked_out}<span class="state state-unauthenticated">Locked out</span>{/if}
  {#if server.conditions.no_passphrase_yet}<span class="state state-retrying">No passphrase yet</span>{/if}
</div>

<div class="sections">
  <div>
    <h3>Faults</h3>
    <div class="row buttons">
      <button onclick={() => fault({ kind: "disconnect" })} title="Drop every connection at once, like a game crash">Disconnect</button>
      <span class="combo">
        <button onclick={() => fault({ kind: "outage", ms: outageSeconds * 1000 })} title="Drop every connection and refuse new ones for a while, like a game restart">Restart for</button>
        <input type="number" min="1" max="600" bind:value={outageSeconds} aria-label="Restart seconds" /> s
      </span>
      <button onclick={() => fault({ kind: "endStreams" })} title="End every stream with status OK">End streams</button>
      <span class="combo">
        <button onclick={() => fault({ kind: "stall", ms: stallMs })} title="Send no frames for a while, like a hitch">Stall for</button>
        <input type="number" min="50" max="60000" step="50" bind:value={stallMs} aria-label="Stall milliseconds" /> ms
      </span>
      <button onclick={() => fault({ kind: "corruptFrame" })} title="Send each client one frame that doesn't decode">Corrupt frame</button>
      <button onclick={() => fault({ kind: "lockout" })} title="RESOURCE_EXHAUSTED for a second, as after a burst of wrong passphrases">Lock out 1 s</button>
    </div>
    <div class="row">
      <input bind:value={newPassphrase} placeholder="New passphrase" aria-label="New passphrase" />
      <button onclick={regenerate} disabled={!newPassphrase.trim()} title="Streams end with UNAUTHENTICATED; only the new passphrase works afterwards">
        Regenerate passphrase
      </button>
    </div>
  </div>

  <div>
    <h3>Conditions</h3>
    <div class="row">
      <label class="inline">
        Lose
        <input
          type="number"
          min="0"
          max="100"
          step="1"
          value={server.conditions.drop_percent}
          onchange={(e) => setConditions({ drop_percent: Number(e.currentTarget.value) })}
        />
        % of frames
      </label>
      <label class="inline">
        Jitter up to
        <input
          type="number"
          min="0"
          max="5000"
          step="10"
          value={server.conditions.jitter_ms}
          onchange={(e) => setConditions({ jitter_ms: Number(e.currentTarget.value) })}
        />
        ms
      </label>
      <label class="inline" title="Every call fails with UNAVAILABLE, as before the player made a passphrase">
        <input
          type="checkbox"
          checked={server.conditions.no_passphrase_yet}
          onchange={(e) => setConditions({ no_passphrase_yet: e.currentTarget.checked })}
        />
        No passphrase yet
      </label>
    </div>
    <h3>TriggerGameAction</h3>
    <label class="inline">
      Answer
      <select value={modeValue(server.action_mode)} onchange={(e) => setMode(e.currentTarget.value)}>
        <option value="gameLike">by the game's rules</option>
        <option value="accept">OK to everything</option>
        {#each ACTION_STATUSES as s}
          <option value="always:{s}">always {words(s).toUpperCase()}</option>
        {/each}
      </select>
    </label>
  </div>
</div>

<h3>Clients</h3>
{#if server.client_list.length}
  <table>
    <thead>
      <tr><th>#</th><th>Address</th><th>Client</th><th>Since</th><th>Sent</th><th>Skipped</th><th>Dropped</th><th></th></tr>
    </thead>
    <tbody>
      {#each server.client_list as c (c.id)}
        <tr>
          <td>{c.id}</td>
          <td class="mono">{c.peer ?? "—"}</td>
          <td class="mono ua" title={c.user_agent}>{c.user_agent ?? "—"}</td>
          <td>{time(c.connected_unix_ms)}</td>
          <td>{c.frames_sent}</td>
          <td class={{ warn: c.frames_skipped > 0 }} title="Frames it missed by reading too slowly">{c.frames_skipped}</td>
          <td title="Frames a fault took away">{c.frames_dropped}</td>
          <td><button class="small" onclick={() => fault({ kind: "kick", client: c.id })}>Kick</button></td>
        </tr>
      {/each}
    </tbody>
  </table>
{:else}
  <p class="muted">No client is streaming.</p>
{/if}

{#if server.triggers.length}
  <h3>TriggerGameAction calls ({server.triggers_total}, never sent to a game)</h3>
  <ul class="log">
    {#each server.triggers.slice().reverse() as t}
      <li>
        <span class="muted">{time(t.unix_ms)}</span>
        {#if t.t_us !== null}<span class="muted">@ {formatTime(t.t_us)}</span>{/if}
        <span class="mono">{t.action_name}</span>{t.hold_ms ? ` · hold ${t.hold_ms} ms` : ""}
        <span class={["status", t.status === "ok" ? "ok" : "refused"]} title={t.message}>{words(t.status).toUpperCase()}</span>
        {#if t.status !== "ok"}<span class="muted">{t.message}</span>{/if}
      </li>
    {/each}
  </ul>
{/if}

<style>
  .head {
    margin-bottom: 8px;
  }
  .sections {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(380px, 1fr));
    gap: 8px 24px;
  }
  h3 {
    margin-top: 8px;
  }
  .buttons {
    margin-bottom: 8px;
  }
  .combo {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .combo input,
  label input[type="number"] {
    width: 72px;
    flex: none;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12px;
  }
  th {
    text-align: left;
    color: var(--muted);
    font-weight: normal;
  }
  td,
  th {
    padding: 3px 6px;
    border-bottom: 1px solid var(--border);
  }
  .mono {
    font-family: ui-monospace, Consolas, monospace;
  }
  .ua {
    max-width: 24ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .status {
    font-size: 11px;
    padding: 0 6px;
    border-radius: 8px;
  }
  .status.ok {
    background: #12361d;
    color: var(--ok);
  }
  .status.refused {
    background: #3a2e0f;
    color: var(--warn);
  }
</style>
