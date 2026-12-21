<script lang="ts">
  // The frame at the playhead: the catalog's readings (plus the tracked contract) and the raw
  // JSON, with what changed since the previous frame marked, and stepping from change to change.
  import type { FrameDetail, Reading } from "./api";
  import { formatTime } from "./format";
  import JsonNode from "./JsonNode.svelte";

  interface Props {
    detail: FrameDetail | null;
    pinned: string[];
    onpin: (id: string) => void;
    /// Readings that don't count as a change.
    ignored: string[];
    searching: boolean;
    /// The frame "play to next change" stops at, while it plays.
    stopAt: number | null;
    onignored: (ids: string[]) => void;
    onfind: (mode: "prev" | "next" | "play") => void;
  }
  let { detail, pinned, onpin, ignored, searching, stopAt, onignored, onfind }: Props = $props();

  function toggleIgnore(id: string) {
    onignored(ignored.includes(id) ? ignored.filter((i) => i !== id) : [...ignored, id]);
  }

  let tab = $state<"catalog" | "json">("catalog");
  let changedOnly = $state(false);

  const previous = $derived(new Map((detail?.previous_readings ?? []).map((r) => [r.id, r.text])));
  const isChanged = (r: Reading) => detail?.index !== 0 && previous.get(r.id) !== r.text;
  const rows = $derived(
    (detail?.readings ?? []).filter((r) => !changedOnly || (isChanged(r) && !ignored.includes(r.id))),
  );
  const gameTime = $derived(
    detail && detail.game_time_unix_ms > 0 ? new Date(detail.game_time_unix_ms).toISOString().slice(11, 23) : "—",
  );
</script>

<div class="head">
  <div class="tabs" role="tablist">
    <button role="tab" aria-selected={tab === "catalog"} class={{ active: tab === "catalog" }} onclick={() => (tab = "catalog")}>Catalog</button>
    <button role="tab" aria-selected={tab === "json"} class={{ active: tab === "json" }} onclick={() => (tab = "json")}>JSON</button>
  </div>
  {#if tab === "catalog"}
    <label class="inline"><input type="checkbox" bind:checked={changedOnly} /> Changed only</label>
  {/if}
</div>
<div class="find">
  <button class="small" onclick={() => onfind("prev")} disabled={searching || !detail} title="Previous change (Shift+N)">◀ Change</button>
  <button class="small" onclick={() => onfind("next")} disabled={searching || !detail} title="Next change (N)">Change ▶</button>
  <button
    class="small"
    onclick={() => onfind("play")}
    disabled={searching || !detail}
    title="Play at the set speed, so clients see every frame, and pause at the next change"
  >
    Play to next change
  </button>
  {#if stopAt !== null}<span class="muted">stops at frame {stopAt + 1}</span>{/if}
  {#if ignored.length}
    <span class="muted" title={ignored.join(", ")}>{ignored.length} ignored</span>
    <button class="link small" onclick={() => onignored([])}>Count all</button>
  {/if}
</div>

{#if detail}
  <div class="facts">
    <span>frame {detail.index + 1}</span>
    <span>{formatTime(detail.t_us)}</span>
    <span>seq {detail.sequence}</span>
    <span>game {gameTime} UTC</span>
    <span>{detail.size} B</span>
  </div>
  {#if detail.error}<p class="warn">This frame doesn't decode: {detail.error}</p>{/if}

  {#if tab === "catalog"}
    <table>
      <tbody>
        {#each rows as r (r.id)}
          <tr class={{ changed: isChanged(r) && !ignored.includes(r.id), ignored: ignored.includes(r.id) }}>
            <td class="label" title={r.id}>{r.long_label ?? r.label}</td>
            <td class="text">{r.text}</td>
            <td class="pin">
              <button
                class="small"
                onclick={() => toggleIgnore(r.id)}
                title={ignored.includes(r.id) ? "Count changes of this field again" : "Don't stop at changes of this field"}
              >
                {ignored.includes(r.id) ? "Count" : "Ignore"}
              </button>
            </td>
            <td class="pin">
              {#if r.number !== null}
                <button
                  class="small"
                  disabled={pinned.includes(r.id)}
                  onclick={() => onpin(r.id)}
                  title="Chart {r.id}"
                >
                  Chart
                </button>
              {/if}
            </td>
          </tr>
        {:else}
          <tr><td class="muted">{changedOnly ? "Nothing changed since the previous frame." : "No catalog field has data."}</td></tr>
        {/each}
      </tbody>
    </table>
  {:else if detail.json}
    <div class="tree">
      <JsonNode name="frame" value={detail.json} prev={detail.previous ?? undefined} depth={0} />
    </div>
  {/if}
{:else}
  <p class="muted">Open a recording to inspect its frames.</p>
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 8px;
  }
  .tabs button {
    border-radius: 0;
    padding: 4px 12px;
  }
  .tabs button:first-child {
    border-radius: 4px 0 0 4px;
  }
  .tabs button:last-child {
    border-radius: 0 4px 4px 0;
    margin-left: -1px;
  }
  .tabs button.active {
    background: #1f4f7a;
    border-color: #2f6ea3;
  }
  .find {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-bottom: 8px;
  }
  tr.ignored td {
    opacity: 0.5;
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 12px;
    color: var(--muted);
    font-size: 12px;
    margin-bottom: 8px;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 12px;
  }
  td {
    padding: 3px 6px;
    border-bottom: 1px solid var(--border);
  }
  td.label {
    color: var(--muted);
  }
  td.text {
    font-family: ui-monospace, Consolas, monospace;
  }
  td.pin {
    width: 1%;
    text-align: right;
  }
  td.pin button {
    padding: 1px 6px;
    font-size: 11px;
  }
  tr.changed td {
    background: #3a2e0f;
  }
  .tree {
    max-height: 70vh;
    overflow: auto;
  }
</style>
