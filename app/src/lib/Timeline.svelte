<script lang="ts">
  // Lanes of a recording over time. Click or drag anywhere on the tracks to move the playhead.
  import type { Bookmark, EventMark, Lane, MarkerInfo, TriggerCall } from "./api";
  import { formatTime } from "./format";

  interface Props {
    lanes: Lane[];
    events: EventMark[];
    markers: MarkerInfo[];
    /// TriggerGameAction calls to the replay, at the playhead they arrived at.
    triggers: TriggerCall[];
    bookmarks: Bookmark[];
    /// In and out points set with I and O, not yet a bookmark.
    selection: [number, number | null] | null;
    /// The part playback is limited to.
    range: [number, number] | null;
    duration_us: number;
    t_us: number;
    onseek: (t_us: number) => void;
    onbookmark: (b: Bookmark) => void;
  }
  let {
    lanes,
    events,
    markers,
    triggers,
    bookmarks,
    selection,
    range,
    duration_us,
    t_us,
    onseek,
    onbookmark,
  }: Props = $props();
  const rangeMarks = $derived(bookmarks.filter((b) => b.t_end_us !== null));
  const pointMarks = $derived(bookmarks.filter((b) => b.t_end_us === null));
  const placedTriggers = $derived(triggers.filter((t) => t.t_us !== null));

  const pct = (t: number) => (duration_us > 0 ? (t / duration_us) * 100 : 0);
  const ticks = $derived([0, 0.25, 0.5, 0.75, 1].map((f) => f * duration_us));

  let tracks: HTMLDivElement;
  let dragging = false;

  function seekAt(e: PointerEvent) {
    const r = tracks.getBoundingClientRect();
    const f = Math.min(1, Math.max(0, (e.clientX - r.left) / r.width));
    onseek(Math.round(f * duration_us));
  }
  function down(e: PointerEvent) {
    dragging = true;
    tracks.setPointerCapture(e.pointerId);
    seekAt(e);
  }
  function move(e: PointerEvent) {
    if (dragging) seekAt(e);
  }
  function up() {
    dragging = false;
  }

  function hue(label: string) {
    let h = 7;
    for (const c of label) h = (h * 31 + c.charCodeAt(0)) % 360;
    return h;
  }
</script>

<div class="tl">
  <div class="labels">
    {#each lanes as lane}
      <div class="label" title={lane.name}>{lane.name}</div>
    {/each}
    {#if events.length}<div class="label">Events</div>{/if}
    <div class="label">Markers</div>
    {#if placedTriggers.length}<div class="label">Triggers</div>{/if}
    <div class="label">Bookmarks</div>
    <div class="label axis"></div>
  </div>
  <div
    class="tracks"
    bind:this={tracks}
    onpointerdown={down}
    onpointermove={move}
    onpointerup={up}
    onpointercancel={up}
    role="slider"
    tabindex="-1"
    aria-label="Playhead"
    aria-valuemin={0}
    aria-valuemax={duration_us}
    aria-valuenow={t_us}
  >
    {#each lanes as lane}
      <div class="track">
        {#each lane.spans as s}
          <div
            class={["span", { presence: lane.kind === "presence" }]}
            style:left="{pct(s.t_start_us)}%"
            style:width="{Math.max(0.2, pct(s.t_end_us - s.t_start_us))}%"
            style:--h={hue(s.label || lane.name)}
            title="{lane.name}{s.label ? `: ${s.label}` : ''} · {formatTime(s.t_start_us)} – {formatTime(s.t_end_us)}"
          >
            {lane.kind === "state" ? s.label : ""}
          </div>
        {/each}
      </div>
    {/each}
    {#if events.length}
      <div class="track">
        {#each events as e}
          <div class="tick event" style:left="{pct(e.t_us)}%" title="{formatTime(e.t_us)} {e.kind}"></div>
        {/each}
      </div>
    {/if}
    <div class="track">
      {#each markers as m}
        <div
          class="tick marker-{m.kind}"
          style:left="{pct(m.t_us)}%"
          title="{formatTime(m.t_us)} {m.kind}{m.detail ? `: ${m.detail}` : ''}"
        ></div>
      {/each}
    </div>
    {#if placedTriggers.length}
      <div class="track">
        {#each placedTriggers as t}
          <div
            class={["tick", t.status === "ok" ? "trigger-ok" : "trigger-refused"]}
            style:left="{pct(t.t_us ?? 0)}%"
            title="{formatTime(t.t_us ?? 0)} {t.action_name}: {t.status}"
          ></div>
        {/each}
      </div>
    {/if}
    <div class="track bookmarks">
      {#each rangeMarks as b (b.id)}
        <button
          class="bm-range"
          style:left="{pct(b.t_start_us)}%"
          style:width="{Math.max(0.3, pct((b.t_end_us ?? b.t_start_us) - b.t_start_us))}%"
          style:--c={b.color ?? "#4fb3ff"}
          title="{b.label} · {formatTime(b.t_start_us)} – {formatTime(b.t_end_us ?? 0)} · {b.source}"
          onpointerdown={(e) => e.stopPropagation()}
          onclick={() => onbookmark(b)}
        >
          {b.label}
        </button>
      {/each}
      {#each pointMarks as b (b.id)}
        <button
          class="bm-point"
          style:left="{pct(b.t_start_us)}%"
          style:--c={b.color ?? "#f0b429"}
          title="{b.label} · {formatTime(b.t_start_us)} · {b.source}"
          aria-label={b.label}
          onpointerdown={(e) => e.stopPropagation()}
          onclick={() => onbookmark(b)}
        ></button>
      {/each}
    </div>
    <div class="track axis">
      {#each ticks as t, i}
        <span class={{ end: i === ticks.length - 1 }} style:left="{pct(t)}%">{formatTime(t)}</span>
      {/each}
    </div>
    {#if range}
      <div class="band range" style:left="{pct(range[0])}%" style:width="{pct(range[1] - range[0])}%"></div>
    {/if}
    {#if selection}
      {#if selection[1] === null}
        <div class="in-point" style:left="{pct(selection[0])}%"></div>
      {:else}
        <div
          class="band selection"
          style:left="{pct(Math.min(selection[0], selection[1]))}%"
          style:width="{pct(Math.abs(selection[1] - selection[0]))}%"
        ></div>
      {/if}
    {/if}
    <div class="playhead" style:left="{pct(t_us)}%"></div>
  </div>
</div>

<style>
  .tl {
    display: grid;
    grid-template-columns: 110px 1fr;
    gap: 0 8px;
    user-select: none;
  }
  .label,
  .track {
    height: 20px;
    margin-bottom: 3px;
  }
  .label {
    color: var(--muted);
    font-size: 12px;
    line-height: 20px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tracks {
    position: relative;
    cursor: col-resize;
    outline: none;
  }
  .track {
    position: relative;
    background: #0b0e13;
    border-radius: 3px;
  }
  .track.axis {
    background: none;
    font-size: 11px;
    color: var(--muted);
  }
  .axis span {
    position: absolute;
    top: 3px;
    transform: translateX(-50%);
  }
  .axis span:first-child {
    transform: none;
  }
  .axis span.end {
    transform: translateX(-100%);
  }
  .span {
    position: absolute;
    top: 2px;
    bottom: 2px;
    background: hsl(var(--h) 40% 30%);
    border-radius: 2px;
    font-size: 11px;
    line-height: 16px;
    padding: 0 4px;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    color: #e6edf3;
  }
  .span.presence {
    background: #1f4f7a;
  }
  .tick {
    position: absolute;
    top: 2px;
    bottom: 2px;
    width: 2px;
    margin-left: -1px;
    background: var(--muted);
  }
  .tick.trigger-ok {
    background: var(--ok);
  }
  .tick.trigger-refused {
    background: var(--warn);
  }
  .tick.event {
    background: #c678dd;
  }
  .bm-range,
  .bm-point {
    position: absolute;
    top: 2px;
    bottom: 2px;
    padding: 0 4px;
    border: none;
    cursor: pointer;
    font: inherit;
  }
  .bm-range {
    background: color-mix(in srgb, var(--c) 45%, #0b0e13);
    border-left: 2px solid var(--c);
    border-radius: 2px;
    font-size: 11px;
    line-height: 16px;
    color: #e6edf3;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
    text-align: left;
  }
  .bm-point {
    width: 4px;
    margin-left: -2px;
    padding: 0;
    background: var(--c);
    border-radius: 1px;
  }
  .bm-range:hover,
  .bm-point:hover {
    outline: 1px solid #e6edf3;
  }
  .band {
    position: absolute;
    top: 0;
    bottom: 20px;
    pointer-events: none;
  }
  .band.selection {
    background: rgb(79 179 255 / 0.15);
    border-left: 1px dashed #4fb3ff;
    border-right: 1px dashed #4fb3ff;
  }
  .band.range {
    background: rgb(63 185 80 / 0.1);
    border-left: 2px solid var(--ok);
    border-right: 2px solid var(--ok);
  }
  .in-point {
    position: absolute;
    top: 0;
    bottom: 20px;
    width: 0;
    border-left: 1px dashed #4fb3ff;
    pointer-events: none;
  }
  .playhead {
    position: absolute;
    top: 0;
    bottom: 20px;
    width: 2px;
    margin-left: -1px;
    background: var(--warn);
    pointer-events: none;
  }
</style>
