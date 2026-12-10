<script lang="ts">
  import { onDestroy, onMount } from 'svelte';

  import { ApiError } from '../../api/client';
  import {
    exportBlueprint,
    getBlueprint,
    importBlueprint,
    listBlueprints,
    type BlueprintDocument,
    type BlueprintSummary,
    type GmActionOutcome,
  } from '../../api/world_service';

  type Notice = { variant: 'success' | 'destructive'; message: string };

  const REFRESH_INTERVAL_MS = 15_000;

  let blueprints = $state<BlueprintSummary[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let notice = $state<Notice | null>(null);
  let busy = $state(false);

  let selected = $state<string | null>(null);
  let detail = $state<BlueprintDocument | null>(null);

  let exportName = $state('Britain');
  let exportRadius = $state('32');
  let originMap = $state('1');
  let originX = $state('1500');
  let originY = $state('1600');
  let originZ = $state('0');

  let refreshTimer: ReturnType<typeof setInterval> | null = null;
  let abortController: AbortController | null = null;

  function describeError(value: unknown): string {
    return value instanceof ApiError ? value.message : String(value);
  }

  function readInt(raw: string, label: string): number {
    const parsed = Number.parseInt(raw.trim(), 10);
    if (!Number.isFinite(parsed)) {
      throw new Error(`${label} 必須為整數`);
    }
    return parsed;
  }

  async function refresh() {
    abortController?.abort();
    abortController = new AbortController();
    try {
      const response = await listBlueprints(abortController.signal);
      blueprints = response.blueprints;
      error = null;
    } catch (value) {
      if (value instanceof ApiError && value.status === 0) {
        return;
      }
      error = describeError(value);
    } finally {
      loading = false;
    }
  }

  async function select(name: string) {
    selected = name;
    detail = null;
    try {
      detail = await getBlueprint(name);
    } catch (value) {
      notice = { variant: 'destructive', message: describeError(value) };
    }
  }

  async function run(action: () => Promise<GmActionOutcome>) {
    busy = true;
    notice = null;
    try {
      const outcome = await action();
      notice = { variant: 'success', message: outcome.detail };
      await refresh();
    } catch (value) {
      notice = { variant: 'destructive', message: describeError(value) };
    } finally {
      busy = false;
    }
  }

  function submitExport(event: SubmitEvent) {
    event.preventDefault();
    void run(() =>
      exportBlueprint(exportName.trim(), {
        radius: readInt(exportRadius, '半徑'),
        map_id: readInt(originMap, '位面'),
        x: readInt(originX, 'X 座標'),
        y: readInt(originY, 'Y 座標'),
        z: readInt(originZ, 'Z 高度'),
      }),
    );
  }

  function submitImport() {
    const name = selected;
    if (name === null) {
      notice = { variant: 'destructive', message: '請先選擇欲還原的藍圖' };
      return;
    }
    void run(() =>
      importBlueprint(name, {
        map_id: readInt(originMap, '位面'),
        x: readInt(originX, 'X 座標'),
        y: readInt(originY, 'Y 座標'),
        z: readInt(originZ, 'Z 高度'),
      }),
    );
  }

  onMount(() => {
    void refresh();
    refreshTimer = setInterval(() => void refresh(), REFRESH_INTERVAL_MS);
  });

  onDestroy(() => {
    if (refreshTimer !== null) {
      clearInterval(refreshTimer);
    }
    abortController?.abort();
  });
</script>

<section class="space-y-4" aria-label="建築藍圖">
  {#if notice}
    <p
      class="rounded-md border px-3 py-2 text-sm {notice.variant === 'success'
        ? 'border-emerald-600/40 bg-emerald-600/10 text-emerald-300'
        : 'border-destructive/40 bg-destructive/10 text-destructive'}"
      role="status"
    >
      {notice.message}
    </p>
  {/if}
  {#if error}
    <p class="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive">
      讀取藍圖清單失敗：{error}
    </p>
  {/if}

  <div class="grid gap-4 lg:grid-cols-2">
    <div class="space-y-2 rounded-lg border border-border bg-card p-4">
      <div class="flex items-center justify-between">
        <h3 class="text-sm font-semibold">藍圖清單</h3>
        <button
          type="button"
          class="rounded-md border border-border px-2 py-1 text-xs"
          onclick={() => void refresh()}
        >
          重新整理
        </button>
      </div>
      {#if loading}
        <p class="text-xs text-muted-foreground">載入中…</p>
      {:else if blueprints.length === 0}
        <p class="text-xs text-muted-foreground">目前尚無藍圖檔案（`data/blueprints`）。</p>
      {:else}
        <ul class="divide-y divide-border">
          {#each blueprints as blueprint (blueprint.name)}
            <li>
              <button
                type="button"
                class="flex w-full items-center justify-between px-1 py-2 text-left text-sm hover:bg-muted/40 {selected ===
                blueprint.name
                  ? 'bg-muted/60'
                  : ''}"
                onclick={() => void select(blueprint.name)}
              >
                <span>{blueprint.name}</span>
                <span class="text-xs text-muted-foreground">
                  位面 {blueprint.map_id} · {blueprint.component_count} 組件
                </span>
              </button>
            </li>
          {/each}
        </ul>
      {/if}

      {#if detail}
        <div class="rounded-md border border-border bg-muted/30 p-2 text-xs">
          <p>
            原點 [{detail.origin.join(', ')}]，共 {detail.components.length} 個組件
          </p>
          <ul class="mt-1 max-h-40 space-y-0.5 overflow-auto">
            {#each detail.components.slice(0, 40) as component, index (index)}
              <li class="text-muted-foreground">
                <code>0x{component.item_id.toString(16).toUpperCase().padStart(4, '0')}</code>
                {component.name}（Δ {component.dx}, {component.dy}, {component.dz}）
              </li>
            {/each}
          </ul>
          {#if detail.components.length > 40}
            <p class="mt-1 text-muted-foreground">僅顯示前 40 個組件。</p>
          {/if}
        </div>
      {/if}
    </div>

    <div class="space-y-4">
      <form class="space-y-3 rounded-lg border border-border bg-card p-4" onsubmit={submitExport}>
        <h3 class="text-sm font-semibold">匯出藍圖（與 <code>[export</code> 同源）</h3>
        <div class="grid grid-cols-2 gap-2">
          <label class="block text-xs text-muted-foreground">
            區域名稱
            <input
              class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
              bind:value={exportName}
            />
          </label>
          <label class="block text-xs text-muted-foreground">
            半徑
            <input
              type="number"
              min="1"
              class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
              bind:value={exportRadius}
            />
          </label>
          <label class="block text-xs text-muted-foreground">
            原點位面
            <input
              type="number"
              class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
              bind:value={originMap}
            />
          </label>
          <label class="block text-xs text-muted-foreground">
            原點 X
            <input
              type="number"
              class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
              bind:value={originX}
            />
          </label>
          <label class="block text-xs text-muted-foreground">
            原點 Y
            <input
              type="number"
              class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
              bind:value={originY}
            />
          </label>
          <label class="block text-xs text-muted-foreground">
            原點 Z
            <input
              type="number"
              class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
              bind:value={originZ}
            />
          </label>
        </div>
        <button
          type="submit"
          class="w-full rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground disabled:opacity-50"
          disabled={busy}
        >
          匯出
        </button>
      </form>

      <div class="space-y-3 rounded-lg border border-border bg-card p-4">
        <h3 class="text-sm font-semibold">還原藍圖（與 <code>[import</code> 同源）</h3>
        <p class="text-xs text-muted-foreground">
          目前選取：<strong>{selected ?? '未選擇'}</strong>（原點沿用上方欄位）
        </p>
        <button
          type="button"
          class="w-full rounded-md border border-border px-3 py-1.5 text-sm font-medium hover:bg-muted/40 disabled:opacity-50"
          disabled={busy || selected === null}
          onclick={submitImport}
        >
          還原至原點
        </button>
      </div>
    </div>
  </div>
</section>
