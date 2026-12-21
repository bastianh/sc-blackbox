<script lang="ts">
  // One catalog field over time. Click the plot to move the playhead.
  import uPlot from "uplot";
  import "uplot/dist/uPlot.min.css";
  import { onMount } from "svelte";

  interface Props {
    t: number[];
    values: (number | null)[];
    label: string;
    unit: string | null;
    /// Lines for measurements, steps for states.
    continuous: boolean;
    color: string;
    /// The value at the playhead, as the catalog writes it.
    current: string | null;
    playhead_s: number;
    onseek: (seconds: number) => void;
    onremove: () => void;
  }
  let { t, values, label, unit, continuous, color, current, playhead_s, onseek, onremove }: Props =
    $props();

  const HEIGHT = 130;
  const AXIS = { stroke: "#8b949e", grid: { stroke: "#232a33", width: 1 }, ticks: { stroke: "#2a313c", width: 1 }, font: "11px system-ui" };

  let host: HTMLDivElement;
  let chart: uPlot | null = null;
  // Read by the draw hook; kept out of Svelte state so drawing doesn't track it.
  let playhead = 0;

  function formatSeconds(s: number) {
    const m = Math.floor(s / 60);
    const sec = s - m * 60;
    return m > 0 ? `${m}:${sec.toFixed(0).padStart(2, "0")}` : `${sec.toFixed(s < 10 ? 1 : 0)}s`;
  }

  onMount(() => {
    const opts: uPlot.Options = {
      width: host.clientWidth,
      height: HEIGHT,
      legend: { show: false },
      cursor: { drag: { x: false, y: false }, sync: { key: "bb-charts" } },
      scales: {
        x: { time: false },
        // Pad the data's range by 10%; a flat line gets a band around its value.
        y: {
          range: (_u, min, max) => {
            if (min == null || max == null) return [0, 1];
            const pad = max > min ? (max - min) * 0.1 : Math.max(1, Math.abs(min) * 0.1);
            return [min - pad, max + pad];
          },
        },
      },
      axes: [
        { ...AXIS, values: (_u, vals) => vals.map(formatSeconds) },
        { ...AXIS, size: 56 },
      ],
      series: [
        {},
        {
          stroke: color,
          width: 1.5,
          paths: continuous ? undefined : uPlot.paths.stepped!({ align: 1 }),
        },
      ],
      hooks: {
        draw: [
          (u) => {
            const x = u.valToPos(playhead, "x", true);
            if (x < u.bbox.left || x > u.bbox.left + u.bbox.width) return;
            const ctx = u.ctx;
            ctx.save();
            ctx.strokeStyle = "#f0b429";
            ctx.lineWidth = 2 * uPlot.pxRatio;
            ctx.beginPath();
            ctx.moveTo(x, u.bbox.top);
            ctx.lineTo(x, u.bbox.top + u.bbox.height);
            ctx.stroke();
            ctx.restore();
          },
        ],
      },
    };
    const created = new uPlot(opts, [t, values], host);
    chart = created;
    created.over.addEventListener("click", (e) => onseek(created.posToVal(e.offsetX, "x")));
    const resize = new ResizeObserver(() => created.setSize({ width: host.clientWidth, height: HEIGHT }));
    resize.observe(host);
    return () => {
      resize.disconnect();
      created.destroy();
      chart = null;
    };
  });

  $effect(() => {
    const data: uPlot.AlignedData = [t, values];
    chart?.setData(data);
  });

  $effect(() => {
    playhead = playhead_s;
    chart?.redraw(false, false);
  });
</script>

<div class="chart">
  <div class="head">
    <span class="swatch" style:background={color}></span>
    <span class="name">{label}</span>
    {#if unit}<span class="muted">{unit}</span>{/if}
    <span class="value">{current ?? "—"}</span>
    <button class="remove" onclick={onremove} title="Remove chart" aria-label="Remove chart">×</button>
  </div>
  <div bind:this={host}></div>
</div>

<style>
  .chart {
    margin-bottom: 10px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    margin-bottom: 2px;
  }
  .swatch {
    width: 10px;
    height: 3px;
    border-radius: 2px;
  }
  .name {
    font-weight: 600;
  }
  .value {
    margin-left: auto;
    font-family: ui-monospace, Consolas, monospace;
  }
  .remove {
    padding: 0 6px;
    line-height: 18px;
    background: none;
    border-color: transparent;
    color: var(--muted);
  }
</style>
