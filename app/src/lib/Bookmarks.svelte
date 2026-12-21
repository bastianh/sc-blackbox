<script lang="ts">
  // Bookmarks of the open recording, and the auto-bookmark rules.
  import { api, type Bookmark } from "./api";
  import { formatTime } from "./format";

  interface Props {
    bookmarks: Bookmark[];
    t_us: number;
    /// In and out points, to save as a range.
    selection: [number, number | null] | null;
    /// The rule file text, kept by the app so recordings can run it live.
    rulesText: string;
    rulesLive: boolean;
    onchange: (list: Bookmark[]) => void;
    onseek: (t_us: number) => void;
    onplay: (b: Bookmark) => void;
    onclearselection: () => void;
    onerror: (message: string) => void;
  }
  let {
    bookmarks,
    t_us,
    selection,
    rulesText = $bindable(),
    rulesLive = $bindable(),
    onchange,
    onseek,
    onplay,
    onclearselection,
    onerror,
  }: Props = $props();

  const PALETTE = ["#4fb3ff", "#f0b429", "#3fb950", "#ff7b72", "#d2a8ff", "#56d4dd", "#8b949e"];

  let filter = $state<"all" | "mine" | "rules">("all");
  let editing = $state<number | null>(null);
  let draft = $state<Bookmark | null>(null);
  let rulesResult = $state<string | null>(null);
  let rulesError = $state<string | null>(null);
  let rulesBusy = $state(false);

  const shown = $derived(
    bookmarks.filter((b) =>
      filter === "all" ? true : filter === "rules" ? b.source.startsWith("rule:") : !b.source.startsWith("rule:"),
    ),
  );
  const ruleCount = $derived(bookmarks.filter((b) => b.source.startsWith("rule:")).length);
  const fullSelection = $derived(
    selection && selection[1] !== null
      ? ([Math.min(selection[0], selection[1]), Math.max(selection[0], selection[1])] as [number, number])
      : null,
  );

  async function call(action: () => Promise<Bookmark[]>) {
    try {
      onchange(await action());
    } catch (e) {
      onerror(String(e));
    }
  }

  function blank(start: number, end: number | null, label: string): Bookmark {
    return { id: 0, t_start_us: start, t_end_us: end, label, color: null, note: "", source: "manual" };
  }

  export function addPoint() {
    call(() => api.bookmarkAdd(blank(t_us, null, `Bookmark ${bookmarks.length + 1}`)));
  }

  export function addRange() {
    if (!fullSelection) return;
    call(() => api.bookmarkAdd(blank(fullSelection[0], fullSelection[1], `Range ${bookmarks.length + 1}`)));
    onclearselection();
  }

  function edit(b: Bookmark) {
    editing = b.id;
    draft = { ...b };
  }

  async function save() {
    if (!draft) return;
    const b = draft;
    editing = null;
    draft = null;
    await call(() => api.bookmarkUpdate(b));
  }

  function remove(b: Bookmark) {
    if (editing === b.id) {
      editing = null;
      draft = null;
    }
    call(() => api.bookmarkDelete(b.id));
  }

  function setStart() {
    if (!draft) return;
    draft.t_start_us = t_us;
    if (draft.t_end_us !== null && draft.t_end_us < t_us) draft.t_end_us = t_us;
  }

  function setEnd() {
    if (!draft) return;
    if (t_us < draft.t_start_us) {
      draft.t_end_us = draft.t_start_us;
      draft.t_start_us = t_us;
    } else {
      draft.t_end_us = t_us;
    }
  }

  async function checkRules() {
    rulesError = null;
    rulesResult = null;
    try {
      const names = await api.rulesCheck(rulesText);
      rulesResult = names.length ? `${names.length} rule(s): ${names.join(", ")}.` : "No enabled rules.";
    } catch (e) {
      rulesError = String(e);
    }
  }

  async function runRules() {
    rulesError = null;
    rulesResult = null;
    rulesBusy = true;
    try {
      const run = await api.rulesRun(rulesText);
      onchange(run.bookmarks);
      rulesResult = `Found ${run.found} bookmark(s); replaced ${run.replaced} that rules made before.`;
    } catch (e) {
      rulesError = String(e);
    } finally {
      rulesBusy = false;
    }
  }

  async function resetRules() {
    rulesText = await api.rulesExample();
    rulesResult = "Example rules loaded.";
    rulesError = null;
  }

  function when(b: Bookmark) {
    return b.t_end_us === null ? formatTime(b.t_start_us) : `${formatTime(b.t_start_us)} – ${formatTime(b.t_end_us)}`;
  }

  function sourceName(source: string) {
    return source.startsWith("rule:") ? `rule ${source.slice(5)}` : source;
  }
</script>

<div class="row">
  <h2 class="inline-h">Bookmarks</h2>
  <button onclick={addPoint} title="Bookmark the playhead (B)">Add at playhead</button>
  <button onclick={addRange} disabled={!fullSelection} title="Set in and out with I and O first">Add selection</button>
  <select bind:value={filter} aria-label="Show">
    <option value="all">All ({bookmarks.length})</option>
    <option value="mine">Mine ({bookmarks.length - ruleCount})</option>
    <option value="rules">From rules ({ruleCount})</option>
  </select>
</div>

{#if shown.length === 0}
  <p class="muted">
    {bookmarks.length === 0
      ? "No bookmarks yet. Press B to bookmark the playhead, I and O to mark a range, or run rules below."
      : "None of this kind."}
  </p>
{:else}
  <ul class="list">
    {#each shown as b (b.id)}
      <li class={{ editing: editing === b.id }}>
        <div class="line">
          <span class="dot" style:background={b.color ?? (b.t_end_us === null ? "#f0b429" : "#4fb3ff")}></span>
          <button class="link time" onclick={() => onseek(b.t_start_us)} title="Go there">{when(b)}</button>
          <span class="label" title={b.note || b.label}>{b.label || "(no label)"}</span>
          <span class="source">{sourceName(b.source)}</span>
          {#if b.t_end_us !== null}
            <button class="small" onclick={() => onplay(b)} title="Play only this range, looping">Loop</button>
          {/if}
          <button class="small" onclick={() => (editing === b.id ? save() : edit(b))}>{editing === b.id ? "Done" : "Edit"}</button>
          <button class="small danger-text" onclick={() => remove(b)} title="Delete">✕</button>
        </div>
        {#if b.note && editing !== b.id}<div class="note">{b.note}</div>{/if}
        {#if editing === b.id && draft}
          <div class="editor">
            <label>Label <input bind:value={draft.label} onkeydown={(e) => e.key === "Enter" && save()} /></label>
            <label>Note <input bind:value={draft.note} onkeydown={(e) => e.key === "Enter" && save()} /></label>
            <div class="row">
              <span class="muted">Color</span>
              <button class={["swatch", "none", { on: draft.color === null }]} onclick={() => draft && (draft.color = null)} title="Default">∅</button>
              {#each PALETTE as c}
                <button
                  class={["swatch", { on: draft.color === c }]}
                  style:background={c}
                  aria-label="Color {c}"
                  onclick={() => draft && (draft.color = c)}
                ></button>
              {/each}
            </div>
            <div class="row">
              <span class="muted">{when(draft)}</span>
              <button class="small" onclick={setStart}>Start = playhead</button>
              <button class="small" onclick={setEnd}>End = playhead</button>
              {#if draft.t_end_us !== null}
                <button class="small" onclick={() => draft && (draft.t_end_us = null)}>Make a point</button>
              {/if}
            </div>
            {#if b.source.startsWith("rule:")}
              <p class="muted">Made by a rule: running the rules again replaces it.</p>
            {/if}
          </div>
        {/if}
      </li>
    {/each}
  </ul>
{/if}

<details class="rules">
  <summary>Auto-bookmark rules</summary>
  <p class="muted">
    TOML. Each <code>[[rule]]</code> bookmarks where its condition holds: events, field values (catalog ids or
    proto paths) with thresholds and hysteresis, changes, presence, and stream markers. The example explains
    every option.
  </p>
  <textarea bind:value={rulesText} spellcheck="false" rows="14"></textarea>
  <div class="row">
    <button onclick={checkRules}>Check</button>
    <button class="primary" onclick={runRules} disabled={rulesBusy}>Run on this recording</button>
    <button class="link" onclick={resetRules}>Load the example</button>
    <label class="inline"><input type="checkbox" bind:checked={rulesLive} /> Run while recording</label>
  </div>
  {#if rulesResult}<p class="ok-text">{rulesResult}</p>{/if}
  {#if rulesError}<pre class="error-text">{rulesError}</pre>{/if}
</details>

<style>
  .list {
    list-style: none;
    margin: 8px 0 0;
    padding: 0;
    max-height: 340px;
    overflow: auto;
  }
  .list li {
    border-bottom: 1px solid var(--border);
    padding: 4px 0;
  }
  .list li.editing {
    background: #0b0e13;
  }
  .line {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .dot {
    width: 10px;
    height: 10px;
    border-radius: 2px;
    flex: none;
  }
  .time {
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .label {
    flex: 1;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .source {
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
  }
  .note {
    color: var(--muted);
    font-size: 12px;
    margin-left: 18px;
  }
  .editor {
    display: grid;
    gap: 6px;
    padding: 6px 0 4px 18px;
  }
  .swatch {
    width: 18px;
    height: 18px;
    padding: 0;
    border-radius: 3px;
    border: 2px solid transparent;
  }
  .swatch.on {
    border-color: #e6edf3;
  }
  .swatch.none {
    background: none;
    color: var(--muted);
    font-size: 11px;
    line-height: 12px;
  }
  .danger-text {
    color: var(--danger, #ff7b72);
  }
  .rules {
    margin-top: 12px;
  }
  .rules summary {
    cursor: pointer;
    color: var(--muted);
  }
  textarea {
    width: 100%;
    box-sizing: border-box;
    font-family: ui-monospace, Consolas, monospace;
    font-size: 12px;
    background: #0b0e13;
    color: inherit;
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 6px;
  }
  .ok-text {
    color: var(--ok);
  }
  .error-text {
    color: var(--danger, #ff7b72);
    white-space: pre-wrap;
    font-size: 12px;
  }
</style>
