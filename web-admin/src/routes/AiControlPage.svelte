<script lang="ts">
  import { onMount } from 'svelte';

  import { listAiNpcs, type NpcAiSummary } from '../lib/api/ai';
  import { ApiError } from '../lib/api/client';
  import AiModelPanel from '../lib/components/ai/AiModelPanel.svelte';
  import AiQuotaDashboard from '../lib/components/ai/AiQuotaDashboard.svelte';
  import NpcAiTable from '../lib/components/ai/NpcAiTable.svelte';
  import NpcDebugInspector from '../lib/components/ai/NpcDebugInspector.svelte';
  import Badge from '../lib/components/ui/Badge.svelte';
  import Button from '../lib/components/ui/Button.svelte';
  import Card from '../lib/components/ui/Card.svelte';

  const LIST_REFRESH_INTERVAL_MS = 5_000;

  let npcs = $state<NpcAiSummary[]>([]);
  let loading = $state(true);
  let refreshing = $state(false);
  let error = $state<string | null>(null);
  let selectedEntityId = $state<number | null>(null);
  let lastUpdatedAt = $state<number | null>(null);
  let requestController: AbortController | null = null;

  const selectedNpc = $derived(
    selectedEntityId === null
      ? null
      : (npcs.find((npc) => npc.entity_id === selectedEntityId) ?? null),
  );

  const llmCount = $derived(npcs.filter((npc) => npc.mode === 'llm_light_gbm').length);

  const lastUpdatedText = $derived(
    lastUpdatedAt === null
      ? '尚未取得'
      : new Date(lastUpdatedAt).toLocaleTimeString('zh-TW', { hour12: false }),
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

  async function loadNpcs(initial = false): Promise<void> {
    requestController?.abort();
    const controller = new AbortController();
    requestController = controller;
    refreshing = true;
    if (initial) {
      loading = true;
    }

    try {
      const list = await listAiNpcs({}, controller.signal);
      if (controller.signal.aborted) {
        return;
      }

      npcs = list;
      error = null;
      lastUpdatedAt = Date.now();

      if (
        selectedEntityId !== null &&
        !list.some((npc) => npc.entity_id === selectedEntityId)
      ) {
        selectedEntityId = null;
      }
    } catch (cause) {
      if (controller.signal.aborted) {
        return;
      }
      error = describeError(cause);
    } finally {
      if (!controller.signal.aborted) {
        loading = false;
        refreshing = false;
      }
    }
  }

  onMount(() => {
    void loadNpcs(true);
    const timer = setInterval(() => {
      void loadNpcs();
    }, LIST_REFRESH_INTERVAL_MS);

    return () => {
      clearInterval(timer);
      requestController?.abort();
    };
  });

  function handleSelect(npc: NpcAiSummary): void {
    selectedEntityId = npc.entity_id;
  }

  function handleUpdated(): void {
    void loadNpcs();
  }
</script>

<section class="space-y-6" aria-label="三階 NPC AI 控制台">
  <Card class="flex flex-wrap items-start justify-between gap-3 p-4">
    <div class="space-y-1">
      <div class="flex flex-wrap items-center gap-2">
        <h3 class="text-sm font-semibold">AI 調度與算力總覽</h3>
        <Badge variant="secondary">{npcs.length} 個智能 NPC</Badge>
        {#if refreshing}
          <Badge variant="outline">同步中…</Badge>
        {/if}
      </div>
      <p class="text-sm text-muted-foreground">
        即時監控三階 NPC 模式與決策追蹤，並線上調整單體／範本參數與全域推論配額。
      </p>
      <p class="text-xs text-muted-foreground">
        最後更新 {lastUpdatedText} · 每 {LIST_REFRESH_INTERVAL_MS / 1000} 秒同步列表
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <Badge variant="secondary">Utility AI</Badge>
      <Badge variant="default">GOAP</Badge>
      <Badge variant="success">LLM + LightGBM {llmCount}</Badge>
      <Button
        variant="secondary"
        size="sm"
        onclick={() => void loadNpcs()}
        disabled={refreshing}
      >
        {refreshing ? '更新中…' : '重新整理'}
      </Button>
    </div>
  </Card>

  <AiModelPanel />

  <div class="grid gap-4 xl:grid-cols-[minmax(0,1.65fr)_minmax(360px,1fr)] xl:items-start">
    <NpcAiTable
      {npcs}
      {loading}
      {error}
      {selectedEntityId}
      onselect={handleSelect}
    />

    <div class="min-w-0">
      <NpcDebugInspector
        npc={selectedNpc}
        onupdated={handleUpdated}
        onclose={() => (selectedEntityId = null)}
      />
    </div>
  </div>

  <AiQuotaDashboard />
</section>
