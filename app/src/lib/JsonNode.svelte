<script lang="ts">
  // One node of a frame's JSON tree. Values that differ from the previous frame are marked.
  import JsonNode from "./JsonNode.svelte";

  interface Props {
    name: string;
    value: unknown;
    prev: unknown;
    depth: number;
  }
  let { name, value, prev, depth }: Props = $props();

  const isObject = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === "object";
  const branch = $derived(isObject(value));
  const changed = $derived(prev !== undefined && JSON.stringify(value) !== JSON.stringify(prev));
  const added = $derived(prev === undefined && depth > 0);
  const entries = $derived(isObject(value) ? Object.entries(value) : []);
  const childPrev = (key: string) => (isObject(prev) ? prev[key] : undefined);

  let toggled = $state<boolean | null>(null);
  const open = $derived(toggled ?? depth < 2);

  function show(v: unknown) {
    if (typeof v === "string") return JSON.stringify(v);
    if (typeof v === "number" && !Number.isInteger(v)) return String(Number(v.toPrecision(7)));
    return String(v);
  }
</script>

{#if branch}
  <div class="node">
    <button class={["key", { changed }]} onclick={() => (toggled = !open)}>
      <span class="caret">{open ? "▾" : "▸"}</span>{name}
      <span class="muted">{Array.isArray(value) ? `[${entries.length}]` : `{${entries.length}}`}</span>
    </button>
    {#if open}
      <div class="children">
        {#each entries as [key, child] (key)}
          <JsonNode name={key} value={child} prev={childPrev(key)} depth={depth + 1} />
        {/each}
      </div>
    {/if}
  </div>
{:else}
  <div class={["leaf", { changed, added }]} title={changed ? `was ${show(prev)}` : undefined}>
    <span class="key-text">{name}</span>
    <span class="val val-{typeof value}">{show(value)}</span>
  </div>
{/if}

<style>
  .node,
  .leaf {
    font-family: ui-monospace, Consolas, monospace;
    font-size: 12px;
    line-height: 18px;
  }
  .key {
    background: none;
    border: none;
    padding: 0;
    color: var(--text);
    font: inherit;
  }
  .caret {
    display: inline-block;
    width: 12px;
    color: var(--muted);
  }
  .children {
    padding-left: 14px;
    border-left: 1px solid var(--border);
    margin-left: 5px;
  }
  .leaf {
    display: flex;
    gap: 8px;
    padding-left: 12px;
    border-radius: 2px;
  }
  .key-text {
    color: #9da7b3;
  }
  .val-number {
    color: #79c0ff;
  }
  .val-string {
    color: #a5d6a7;
  }
  .val-boolean {
    color: #d2a8ff;
  }
  .changed {
    background: #3a2e0f;
  }
  .key.changed {
    color: var(--warn);
    background: none;
  }
  .added {
    background: #12361d;
  }
</style>
