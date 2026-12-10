<script lang="ts">
  import { onMount } from 'svelte';

  import { listAiNpcs, type AiTierMode, type NpcAiSummary } from '../../api/ai';
  import { ApiError } from '../../api/client';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Input from '../ui/Input.svelte';
  import Select from '../ui/Select.svelte';
  import Table from '../ui/Table.svelte';

  type ModeFilter = 'all' | AiTierMode;
  type BadgeVariant = 'default' | 'secondary' | 'success' | 'outline' | 'destructive';

  interface Props {
    /** 由父層提供的 NPC 清單；省略時由元件自行載入並輪詢。 */
    npcs?: NpcAiSummary[];
    /** 由父層提供的載入狀態；省略時使用內部狀態。 */
    loading?: boolean;
    /** 由父層提供的錯誤訊息；省略時使用內部狀態。 */
    error?: string | null;
    /** 目前選中的 ECS 實體位元識別碼（未提供時由元件內部維護）。 */
    selectedEntityId?: number | null;
    /** 自行載入時的輪詢間隔（毫秒）。 */
    pollIntervalMs?: number;
    /** 點選列時回呼選中的 NPC，供父層開啟除錯檢視器。 */
    onselect?: (npc: NpcAiSummary) => void;
  }

  let {
    npcs = undefined,
    loading = undefined,
    error = undefined,
    selectedEntityId = null,
    pollIntervalMs = 5_000,
    onselect,
  }: Props = $props();

  const MODE_OPTIONS: ReadonlyArray<{ value: ModeFilter; label: string }> = [
    { value: 'all', label: '全部模式' },
    { value: 'utility_ai', label: 'Utility AI' },
    { value: 'goap', label: 'GOAP' },
    { value: 'llm_light_gbm', label: 'LLM + LightGBM' },
  ];

  const MODE_META: Record<AiTierMode, { label: string; variant: BadgeVariant; dot: string }> = {
    utility_ai: { label: 'Utility AI', variant: 'secondary', dot: 'bg-muted-foreground' },
    goap: { label: 'GOAP', variant: 'default', dot: 'bg-sky-500' },
    llm_light_gbm: { label: 'LLM + LightGBM', variant: 'success', dot: 'bg-emerald-500' },
  };

  let internalNpcs = $state<NpcAiSummary[]>([]);
  let internalLoading = $state(false);
  let internalError = $state<string | null>(null);
  let internalSelected = $state<number | null>(null);
  let lastUpdatedAt = $state<number | null>(null);
  let refreshing = $state(false);
  let query = $state('');
  let mode = $state<ModeFilter>('all');
  let requestController: AbortController | null = null;

  const isManaged = $derived(npcs !== undefined);
  const rows = $derived(npcs ?? internalNpcs);
  const isLoading = $derived(loading ?? internalLoading);
  const activeError = $derived(error ?? internalError);
  const activeSelectedEntityId = $derived(selectedEntityId ?? internalSelected);
  const hasFilters = $derived(query.trim().length > 0 || mode !== 'all');

  const modeCounts = $derived.by(() => {
    const counts: Record<ModeFilter, number> = {
      all: rows.length,
      utility_ai: 0,
      goap: 0,
      llm_light_gbm: 0,
    };

    for (const npc of rows) {
      counts[npc.mode] += 1;
    }

    return counts;
  });

  const modeFilterOptions = $derived(
    MODE_OPTIONS.map((option) => ({
      value: option.value,
      label: `${option.label}（${modeCounts[option.value]}）`,
    })),
  );

  const filteredNpcs = $derived.by(() => {
    const keyword = query.trim().toLowerCase();

    return rows
      .filter((npc) => {
        if (mode !== 'all' && npc.mode !== mode) {
          return false;
        }

        if (keyword.length === 0) {
          return true;
        }

        return [
          npc.name,
          npc.template_id,
          String(npc.serial),
          String(npc.entity_id),
          npc.behavior,
          npc.decision_summary,
        ].some((field) => field.toLowerCase().includes(keyword));
      })
      .sort((left, right) => left.name.localeCompare(right.name, 'zh-TW'));
  });

  const lastUpdatedText = $derived(
    lastUpdatedAt === null
      ? '尚未取得'
      : new Date(lastUpdatedAt).toLocaleTimeString('zh-TW', { hour12: false }),
  );

  const statusDotClass = $derived(
    activeError !== null ? 'bg-destructive' : refreshing ? 'bg-amber-500 animate-pulse' : 'bg-emerald-500',
  );

  function describeError(cause: unknown): string {
    if (cause instanceof ApiError) {
      const details =
        typeof cause.details === 'string' && cause.details.trim().length > 0
          ? `（${cause.details}）`
          : '';
      return `${cause.message}${details}`;
    }

    return cause instanceof Error ? cause.message : '發生未知錯誤。';
  }

  async function refresh(): Promise<void> {
    if (isManaged) {
      return;
    }

    requestController?.abort();
    const controller = new AbortController();
    requestController = controller;
    refreshing = true;
    if (!isLoading) {
      internalLoading = true;
    }

    try {
      const next = await listAiNpcs({}, controller.signal);
      if (controller.signal.aborted) {
        return;
      }
      internalNpcs = next;
      internalError = null;
      lastUpdatedAt = Date.now();
    } catch (cause) {
      if (controller.signal.aborted) {
        return;
      }
      internalError = describeError(cause);
    } finally {
      if (!controller.signal.aborted) {
        internalLoading = false;
        refreshing = false;
      }
    }
  }

  onMount(() => {
    if (isManaged) {
      return;
    }

    void refresh();
    const timer = setInterval(() => {
      void refresh();
    }, Math.max(1_000, pollIntervalMs));

    return () => {
      clearInterval(timer);
      requestController?.abort();
    };
  });

  function selectNpc(npc: NpcAiSummary): void {
    internalSelected = npc.entity_id;
    onselect?.(npc);
  }

  function resetFilters(): void {
    query = '';
    mode = 'all';
  }

  function formatNpcId(npc: NpcAiSummary): string {
    return npc.serial > 0 ? `#${npc.serial}` : `entity:${npc.entity_id}`;
  }

  function formatInferenceMs(value: number): string {
    if (!Number.isFinite(value) || value < 0) {
      return '—';
    }

    if (value === 0) {
      return '0 ms';
    }

    return `${value < 10 ? value.toFixed(1) : Math.round(value)} ms`;
  }

  function latencyClass(value: number): string {
    if (!Number.isFinite(value) || value <= 0) {
      return 'text-muted-foreground';
    }
    if (value >= 50) {
      return 'text-destructive';
    }
    if (value >= 16) {
      return 'text-amber-500';
    }
    return 'text-emerald-500';
  }

  function formatCoords(npc: NpcAiSummary): string {
    return `Map ${npc.map_id} · ${npc.x}, ${npc.y}, ${npc.z}`;
  }
</script>

<Card class="overflow-hidden">
  <div class="flex flex-wrap items-start justify-between gap-3 border-b border-border p-5">
    <div class="space-y-1">
      <div class="flex flex-wrap items-center gap-2">
        <h2 class="text-base font-semibold">智能 NPC 清單</h2>
        <Badge variant="secondary">{rows.length} 個 NPC</Badge>
        {#if isLoading}
          <Badge variant="outline">載入中…</Badge>
        {/if}
      </div>
      <p class="text-sm text-muted-foreground">
        檢視世界中的三階 AI NPC 模式、最近推論耗時與座標；點選任一列可開啟右側除錯檢視器。
      </p>
    </div>

    <div class="flex w-full flex-wrap items-center gap-2 sm:w-auto">
      <div class="min-w-48 flex-1 sm:flex-none">
        <Input
          bind:value={query}
          type="search"
          placeholder="搜尋名稱、範本或 ID…"
          aria-label="依名稱關鍵字搜尋智能 NPC"
          class="sm:w-64"
        />
      </div>

      <label class="sr-only" for="npc-ai-mode-filter">依模式篩選</label>
      <Select
        id="npc-ai-mode-filter"
        class="w-full sm:w-44"
        value={mode}
        options={modeFilterOptions}
        onchange={(event) => {
          mode = event.currentTarget.value as ModeFilter;
        }}
      />

      {#if hasFilters}
        <Button variant="ghost" size="sm" onclick={resetFilters}>清除篩選</Button>
      {/if}

      {#if !isManaged}
        <Button
          variant="secondary"
          size="sm"
          onclick={() => void refresh()}
          disabled={refreshing}
        >
          {refreshing ? '更新中…' : '立即重新整理'}
        </Button>
      {/if}
    </div>
  </div>

  <div class="flex flex-wrap items-center gap-x-4 gap-y-1 border-b border-border px-5 py-2.5 text-xs text-muted-foreground">
    <span class="inline-flex items-center gap-2">
      <span class="h-2 w-2 rounded-full {statusDotClass}" aria-hidden="true"></span>
      {#if isManaged}
        由父層資料源驅動
      {:else}
        每 {Math.max(1, Math.round(pollIntervalMs / 1000))} 秒輪詢
      {/if}
    </span>
    <span>最後更新 {lastUpdatedText}</span>
    <span class="inline-flex items-center gap-2">
      <span class="h-2 w-2 rounded-full bg-muted-foreground" aria-hidden="true"></span>
      Utility {modeCounts.utility_ai}
    </span>
    <span class="inline-flex items-center gap-2">
      <span class="h-2 w-2 rounded-full bg-sky-500" aria-hidden="true"></span>
      GOAP {modeCounts.goap}
    </span>
    <span class="inline-flex items-center gap-2">
      <span class="h-2 w-2 rounded-full bg-emerald-500" aria-hidden="true"></span>
      LLM {modeCounts.llm_light_gbm}
    </span>
  </div>

  {#if activeError !== null}
    <div class="border-b border-border px-5 py-4">
      <ApiErrorBanner
        message={activeError}
        title="NPC AI 清單載入失敗"
        compact
        onretry={isManaged ? undefined : () => void refresh()}
      />
    </div>
  {/if}

  <Table>
    <caption class="sr-only">世界中智能 NPC 的模式、推論耗時與座標清單</caption>
    <thead class="border-b border-border bg-muted/40 text-muted-foreground">
      <tr>
        <th class="h-10 px-5 text-left align-middle font-medium">NPC</th>
        <th class="hidden h-10 whitespace-nowrap px-4 text-left align-middle font-medium sm:table-cell">
          範本
        </th>
        <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">模式</th>
        <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">最近推論</th>
        <th class="hidden h-10 whitespace-nowrap px-5 text-left align-middle font-medium md:table-cell">
          座標
        </th>
      </tr>
    </thead>
    <tbody>
      {#if isLoading && rows.length === 0}
        {#each [0, 1, 2, 3, 4] as row (row)}
          <tr class="border-b border-border last:border-0">
            <td colspan="5" class="p-4">
              <div class="h-4 w-full animate-pulse rounded bg-muted"></div>
            </td>
          </tr>
        {/each}
      {:else if rows.length === 0}
        <tr>
          <td colspan="5" class="p-0">
            <EmptyState
              compact
              title="尚無智能 NPC 快照"
              description="目前世界中沒有帶有三階 AI 組件的 NPC，或 ECS 尚未回報任何快照。"
            />
          </td>
        </tr>
      {:else if filteredNpcs.length === 0}
        <tr>
          <td colspan="5" class="p-0">
            <EmptyState
              compact
              title="沒有符合條件的 NPC"
              description="請調整模式或關鍵字篩選條件。"
            />
          </td>
        </tr>
      {:else}
        {#each filteredNpcs as npc (npc.entity_id)}
          {@const modeMeta = MODE_META[npc.mode]}
          {@const isSelected = activeSelectedEntityId === npc.entity_id}
          <tr
            class="cursor-pointer border-b border-border align-middle transition-colors last:border-0 {isSelected
              ? 'bg-accent/60'
              : 'hover:bg-muted/40'}"
            aria-selected={isSelected}
            tabindex="0"
            onclick={() => selectNpc(npc)}
            onkeydown={(event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                selectNpc(npc);
              }
            }}
          >
            <td class="px-5 py-3">
              <div class="flex items-center gap-3">
                <span
                  class="h-8 w-1 shrink-0 rounded-full {isSelected ? 'bg-primary' : 'bg-transparent'}"
                  aria-hidden="true"
                ></span>
                <div class="flex min-w-0 flex-col gap-0.5">
                  <span class="flex items-center gap-1.5 font-medium">
                    <span class="truncate">{npc.name.length > 0 ? npc.name : '未命名 NPC'}</span>
                    {#if isSelected}
                      <span class="text-xs text-primary" aria-hidden="true">已選取</span>
                    {/if}
                  </span>
                  <span class="font-mono text-xs text-muted-foreground">{formatNpcId(npc)}</span>
                </div>
              </div>
            </td>
            <td class="hidden px-4 py-3 sm:table-cell">
              <span class="font-mono text-xs text-muted-foreground">{npc.template_id}</span>
            </td>
            <td class="whitespace-nowrap px-4 py-3">
              <Badge variant={modeMeta.variant}>
                <span class="h-1.5 w-1.5 rounded-full {modeMeta.dot}" aria-hidden="true"></span>
                {modeMeta.label}
              </Badge>
            </td>
            <td class="whitespace-nowrap px-4 py-3 text-right">
              <span class="font-mono text-sm tabular-nums {latencyClass(npc.inference_ms)}">
                {formatInferenceMs(npc.inference_ms)}
              </span>
            </td>
            <td class="hidden whitespace-nowrap px-5 py-3 font-mono text-xs text-muted-foreground md:table-cell">
              {formatCoords(npc)}
            </td>
          </tr>
        {/each}
      {/if}
    </tbody>
  </Table>

  <div class="border-t border-border px-5 py-2.5 text-xs text-muted-foreground">
    顯示 {filteredNpcs.length} / {rows.length} 個 NPC
    {#if activeSelectedEntityId !== null}
      · 已選取實體 <span class="font-mono">{activeSelectedEntityId}</span>
    {/if}
  </div>
</Card>
