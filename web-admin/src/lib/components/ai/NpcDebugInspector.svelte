<script lang="ts">
  import { onMount } from 'svelte';

  import { listAiNpcs, updateNpcAi, type AiConfigScope, type AiTierMode, type NpcAiConfig, type NpcAiSummary } from '../../api/ai';
  import { ApiError } from '../../api/client';
  import AiModeConfigEditor from './AiModeConfigEditor.svelte';
  import Alert from '../ui/Alert.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Progress from '../ui/Progress.svelte';

  type BadgeVariant = 'default' | 'secondary' | 'success' | 'outline' | 'destructive';

  interface IntentDefinition {
    key: string;
    label: string;
  }

  interface IntentRow extends IntentDefinition {
    /** 分數（0–1）；`null` 表示後端快照未回報此意圖。 */
    score: number | null;
    leading: boolean;
  }

  interface Props {
    /** 目前選中的智能 NPC；`null` 時顯示未選取提示。 */
    npc?: NpcAiSummary | null;
    /**
     * 各意圖預測分數（鍵為意圖識別碼，值為 0–1 分數）。
     * 未提供時僅呈現快照回報的領先意圖分數。
     */
    intentScores?: Record<string, number> | null;
    /** 關閉側欄回呼。 */
    onclose?: () => void;
    /** 熱套用成功後回呼，供父層同步重新整理 NPC 清單。 */
    onupdated?: () => void;
  }

  let { npc = null, intentScores = null, onclose, onupdated }: Props = $props();

  const REFRESH_INTERVAL_MS = 2_000;

  const MODE_META: Record<AiTierMode, { label: string; variant: BadgeVariant; dot: string }> = {
    utility_ai: { label: 'Utility AI', variant: 'secondary', dot: 'bg-muted-foreground' },
    goap: { label: 'GOAP', variant: 'default', dot: 'bg-sky-500' },
    llm_light_gbm: { label: 'LLM + LightGBM', variant: 'success', dot: 'bg-emerald-500' },
  };

  const INTENT_DEFINITIONS: ReadonlyArray<IntentDefinition> = [
    { key: 'attack', label: '攻擊' },
    { key: 'combat_chase', label: '戰鬥追擊' },
    { key: 'flee', label: '逃跑' },
    { key: 'patrol', label: '巡邏' },
    { key: 'wander', label: '漫遊' },
    { key: 'guard', label: '守衛' },
    { key: 'interact', label: '互動' },
    { key: 'return_home', label: '返回根據地' },
    { key: 'idle', label: '待機' },
  ];

  let snapshot = $state<NpcAiSummary | null>(null);
  let autoRefresh = $state(true);
  let refreshing = $state(false);
  let error = $state<string | null>(null);
  let lastUpdatedAt = $state<number | null>(null);
  let trackedEntityId = $state<number | null>(null);
  let propEntityId = $state<number | null>(null);
  let requestController: AbortController | null = null;

  const initialConfig = createDefaultConfig('utility_ai');
  let config = $state<NpcAiConfig>(initialConfig);
  let appliedConfig = $state(JSON.stringify(initialConfig));
  let configEntityId = $state<number | null>(null);
  let scope = $state<AiConfigScope>('entity');
  let applying = $state(false);
  let applyError = $state<string | null>(null);
  let applyMessage = $state<string | null>(null);

  const selectedEntityId = $derived(snapshot?.entity_id ?? null);
  const modeMeta = $derived(snapshot === null ? null : MODE_META[snapshot.mode]);
  const configDirty = $derived(JSON.stringify(config) !== appliedConfig);
  const canApply = $derived(
    snapshot !== null &&
      !applying &&
      (scope === 'entity' || snapshot.template_id.trim().length > 0),
  );

  const behaviorKey = $derived(normalizeIntentKey(snapshot?.behavior ?? ''));

  const resolvedIntentRows = $derived.by<IntentRow[]>(() => {
    if (snapshot === null) {
      return [];
    }

    const provided = intentScores;
    if (provided !== null && Object.keys(provided).length > 0) {
      return Object.entries(provided)
        .filter(([, score]) => Number.isFinite(score))
        .map(([key, score]) => ({
          key,
          label: INTENT_DEFINITIONS.find((definition) => definition.key === key)?.label ?? key,
          score,
          leading: key === behaviorKey,
        }))
        .sort((left, right) => right.score - left.score);
    }

    const leaderScore = Number.isFinite(snapshot.lightgbm_intent_score)
      ? snapshot.lightgbm_intent_score
      : null;

    return INTENT_DEFINITIONS.map((definition) => ({
      ...definition,
      score: definition.key === behaviorKey ? leaderScore : null,
      leading: definition.key === behaviorKey,
    })).sort((left, right) => Number(right.leading) - Number(left.leading));
  });

  const hasIntentBreakdown = $derived(
    intentScores !== null && Object.keys(intentScores).length > 0,
  );

  const lastUpdatedText = $derived(
    lastUpdatedAt === null
      ? '尚未取得'
      : new Date(lastUpdatedAt).toLocaleTimeString('zh-TW', { hour12: false }),
  );

  const inferenceClass = $derived(latencyClass(snapshot?.inference_ms ?? 0));

  function normalizeIntentKey(behavior: string): string {
    return behavior
      .trim()
      .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
      .replace(/[\s-]+/g, '_')
      .toLowerCase();
  }

  function createDefaultConfig(mode: AiTierMode): NpcAiConfig {
    return {
      mode,
      utility_ai: {
        attack_weight: 0.35,
        flee_weight: 0.25,
        heal_weight: 0.2,
        patrol_weight: 0.2,
        curve_coefficient: 1,
        response_curve: 'linear',
      },
      goap: {
        goals: [
          { goal: 'flee', priority: 90 },
          { goal: 'attack', priority: 80 },
          { goal: 'heal', priority: 70 },
          { goal: 'patrol', priority: 50 },
        ],
        max_plan_depth: 8,
      },
      llm_lightgbm: {
        trigger_radius_tiles: 12,
        llm_cooldown_secs: 5,
        lightgbm_confidence_threshold: 0.6,
      },
    };
  }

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
    const targetEntityId = snapshot?.entity_id;
    if (targetEntityId === undefined) {
      return;
    }

    requestController?.abort();
    const controller = new AbortController();
    requestController = controller;
    refreshing = true;

    try {
      const list = await listAiNpcs({}, controller.signal);
      if (controller.signal.aborted) {
        return;
      }

      const next = list.find((candidate) => candidate.entity_id === targetEntityId);
      if (next === undefined) {
        error = '所選 NPC 已不在目前的世界快照中，可能已被移除或死亡。';
        return;
      }

      snapshot = next;
      error = null;
      lastUpdatedAt = Date.now();
    } catch (cause) {
      if (controller.signal.aborted) {
        return;
      }
      error = describeError(cause);
    } finally {
      if (!controller.signal.aborted) {
        refreshing = false;
      }
    }
  }

  async function applyConfig(): Promise<void> {
    const target = snapshot;
    if (target === null || applying) {
      return;
    }

    const targetId =
      scope === 'entity'
        ? target.serial > 0
          ? String(target.serial)
          : `entity_id:${target.entity_id}`
        : target.template_id.trim();

    if (targetId.length === 0) {
      applyError = '此 NPC 未提供範本 ID，無法套用至同範本所有 NPC。';
      return;
    }

    applying = true;
    applyError = null;
    applyMessage = null;

    try {
      const response = await updateNpcAi(targetId, config, { scope });
      const nextConfig = { ...config, mode: response.mode };
      config = nextConfig;
      appliedConfig = JSON.stringify(nextConfig);
      snapshot = { ...target, mode: response.mode };

      const modeLabel = MODE_META[response.mode].label;
      applyMessage =
        response.scope === 'template'
          ? `已套用至範本「${response.target_key}」：更新 ${response.updated} / ${response.matched} 個 NPC，模式 ${modeLabel}。`
          : `已套用至 ${formatNpcId(target)}，模式 ${modeLabel}。`;

      onupdated?.();
      await refresh();
    } catch (cause) {
      applyError = describeError(cause);
    } finally {
      applying = false;
    }
  }

  function formatNpcId(target: NpcAiSummary): string {
    return target.serial > 0 ? `#${target.serial}` : `entity:${target.entity_id}`;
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

  function clampPercent(score: number): number {
    if (!Number.isFinite(score)) {
      return 0;
    }

    const scaled = score >= 0 && score <= 1 ? score * 100 : score;
    return Math.min(100, Math.max(0, scaled));
  }

  function formatScore(score: number | null): string {
    if (score === null || !Number.isFinite(score)) {
      return '—';
    }

    return `${clampPercent(score).toFixed(1)}%`;
  }

  function formatTimestamp(value: number): string {
    if (!Number.isFinite(value) || value <= 0) {
      return '—';
    }

    return new Date(value).toLocaleString('zh-TW', {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hour12: false,
    });
  }

  $effect(() => {
    const incoming = npc;
    if (incoming === null) {
      propEntityId = null;
      if (snapshot !== null) {
        snapshot = null;
      }
      error = null;
      trackedEntityId = null;
      lastUpdatedAt = null;
      return;
    }

    const changedEntity = propEntityId !== incoming.entity_id;
    propEntityId = incoming.entity_id;
    if (snapshot !== incoming) {
      snapshot = incoming;
    }

    if (changedEntity) {
      error = null;
      trackedEntityId = null;
      lastUpdatedAt = Date.now();
    }
  });

  $effect(() => {
    const current = snapshot;
    const entityId = current?.entity_id ?? null;
    if (entityId === null) {
      configEntityId = null;
      return;
    }

    if (entityId === configEntityId) {
      return;
    }

    configEntityId = entityId;
    const defaults = createDefaultConfig(current?.mode ?? 'utility_ai');
    config = defaults;
    appliedConfig = JSON.stringify(defaults);
    scope = 'entity';
    applyError = null;
    applyMessage = null;
  });

  $effect(() => {
    const entityId = selectedEntityId;
    if (entityId === null || entityId === trackedEntityId) {
      return;
    }

    trackedEntityId = entityId;
    void refresh();
  });

  $effect(() => {
    if (!autoRefresh || selectedEntityId === null) {
      return;
    }

    const timer = setInterval(() => {
      void refresh();
    }, REFRESH_INTERVAL_MS);

    return () => {
      clearInterval(timer);
    };
  });

  onMount(() => () => requestController?.abort());
</script>

<aside class="space-y-4 lg:sticky lg:top-4" aria-label="智能 NPC 決策除錯側欄">
  {#if snapshot === null}
    <Card class="p-6">
      <div class="flex flex-col items-center gap-2 text-center">
        <div class="flex h-10 w-10 items-center justify-center rounded-full bg-muted text-muted-foreground">
          <svg class="h-5 w-5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
            <path d="M12 3v3m0 12v3M3 12h3m12 0h3M5.6 5.6l2.1 2.1m8.6 8.6 2.1 2.1m0-12.8-2.1 2.1m-8.6 8.6-2.1 2.1" stroke-linecap="round" />
          </svg>
        </div>
        <h3 class="text-sm font-semibold">除錯檢視器</h3>
        <p class="text-sm text-muted-foreground">從左側智能 NPC 清單點選任一列，即可檢視該 NPC 的決策追蹤資訊。</p>
      </div>
    </Card>
  {:else}
    {@const mode = modeMeta}
    <Card class="overflow-hidden">
      <div class="flex items-start justify-between gap-3 border-b border-border p-5">
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <h3 class="truncate text-base font-semibold">{snapshot.name.length > 0 ? snapshot.name : '未命名 NPC'}</h3>
            {#if mode !== null}
              <Badge variant={mode.variant}>
                <span class="h-1.5 w-1.5 rounded-full {mode.dot}" aria-hidden="true"></span>
                {mode.label}
              </Badge>
            {/if}
          </div>
          <p class="font-mono text-xs text-muted-foreground">
            {formatNpcId(snapshot)} · 範本 {snapshot.template_id}
          </p>
        </div>

        {#if onclose !== undefined}
          <Button variant="ghost" size="icon" aria-label="關閉除錯檢視器" onclick={() => onclose()}>
            <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
              <path d="M6 6l12 12M18 6 6 18" stroke-linecap="round" />
            </svg>
          </Button>
        {/if}
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border px-5 py-2.5 text-xs text-muted-foreground">
        <span class="inline-flex items-center gap-2" aria-live="polite">
          <span class="h-2 w-2 rounded-full {error !== null ? 'bg-destructive' : refreshing ? 'bg-amber-500 animate-pulse' : 'bg-emerald-500'}" aria-hidden="true"></span>
          {refreshing ? '更新中…' : `最後更新 ${lastUpdatedText}`}
        </span>

        <div class="flex items-center gap-2">
          <button
            type="button"
            role="switch"
            aria-checked={autoRefresh}
            class="inline-flex items-center gap-2 rounded-md px-1.5 py-1 text-xs transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
            onclick={() => (autoRefresh = !autoRefresh)}
          >
            <span
              class="relative inline-flex h-4.5 w-8 shrink-0 items-center rounded-full transition-colors {autoRefresh
                ? 'bg-primary'
                : 'bg-muted-foreground/30'}"
              aria-hidden="true"
            >
              <span
                class="inline-block h-3.5 w-3.5 rounded-full bg-background shadow-sm transition-transform {autoRefresh
                  ? 'translate-x-4'
                  : 'translate-x-0.5'}"
              ></span>
            </span>
            每 2 秒自動重新整理
          </button>

          <Button variant="outline" size="sm" onclick={() => void refresh()} disabled={refreshing}>
            立即重新整理
          </Button>
        </div>
      </div>

      {#if error !== null}
        <div class="border-b border-border px-5 py-3">
          <Alert variant="destructive" title="NPC 狀態載入失敗">{error}</Alert>
        </div>
      {/if}

      <div class="space-y-5 p-5">
        <section class="space-y-3" aria-labelledby="npc-inspector-target-heading">
          <h4 id="npc-inspector-target-heading" class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            當前目標與行為
          </h4>
          <div class="grid gap-3 sm:grid-cols-2">
            <div class="rounded-lg border border-border bg-muted/30 p-3">
              <p class="text-xs text-muted-foreground">追蹤目標</p>
              <p class="mt-1 font-mono text-sm font-medium">
                {snapshot.recent_target !== null ? `#${snapshot.recent_target}` : '無目標'}
              </p>
              {#if snapshot.recent_target_position !== null}
                <p class="mt-0.5 font-mono text-xs text-muted-foreground">
                  座標 {snapshot.recent_target_position[0]}, {snapshot.recent_target_position[1]}
                </p>
              {/if}
            </div>

            <div class="rounded-lg border border-border bg-muted/30 p-3">
              <p class="text-xs text-muted-foreground">當前行為</p>
              <p class="mt-1 text-sm font-medium">{snapshot.behavior.length > 0 ? snapshot.behavior : '—'}</p>
              <p class="mt-0.5 text-xs text-muted-foreground">來源 {snapshot.decision_source}</p>
            </div>

            <div class="rounded-lg border border-border bg-muted/30 p-3">
              <p class="text-xs text-muted-foreground">NPC 座標</p>
              <p class="mt-1 font-mono text-sm">Map {snapshot.map_id} · {snapshot.x}, {snapshot.y}, {snapshot.z}</p>
            </div>

            <div class="rounded-lg border border-border bg-muted/30 p-3">
              <p class="text-xs text-muted-foreground">最近決策時間</p>
              <p class="mt-1 font-mono text-sm">{formatTimestamp(snapshot.last_decision_at_ms)}</p>
            </div>
          </div>
        </section>

        <section class="space-y-3" aria-labelledby="npc-inspector-intent-heading">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <h4 id="npc-inspector-intent-heading" class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
              LightGBM 意圖預測分數
            </h4>
            <Badge variant="outline">領先意圖 {formatScore(snapshot.lightgbm_intent_score)}</Badge>
          </div>

          <ul class="space-y-2.5">
            {#each resolvedIntentRows as intent (intent.key)}
              <li class={intent.leading ? '' : 'opacity-70'}>
                <div class="mb-1 flex items-center justify-between gap-2 text-xs">
                  <span class="flex items-center gap-1.5">
                    {#if intent.leading}
                      <span class="h-1.5 w-1.5 rounded-full bg-primary" aria-hidden="true"></span>
                    {/if}
                    <span class={intent.leading ? 'font-medium' : ''}>{intent.label}</span>
                  </span>
                  <span class="font-mono tabular-nums {intent.score === null ? 'text-muted-foreground' : ''}">
                    {formatScore(intent.score)}
                  </span>
                </div>
                <Progress
                  value={intent.score === null ? 0 : clampPercent(intent.score)}
                  variant={intent.leading ? 'success' : intent.score === null ? 'default' : 'default'}
                  label={`${intent.label} 意圖分數`}
                  class={intent.score === null ? 'opacity-40' : ''}
                />
              </li>
            {/each}
          </ul>

          {#if !hasIntentBreakdown}
            <p class="text-xs text-muted-foreground">
              目前快照僅回報領先意圖分數；其餘意圖以「—」表示，待後端提供完整分數分布後自動呈現。
            </p>
          {/if}
        </section>

        <section class="space-y-3" aria-labelledby="npc-inspector-summary-heading">
          <h4 id="npc-inspector-summary-heading" class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            LLM 決策摘要與延遲
          </h4>

          <div class="rounded-lg border border-border bg-muted/30 p-3">
            <p class="whitespace-pre-wrap break-words text-sm">
              {snapshot.decision_summary.length > 0 ? snapshot.decision_summary : '尚無決策摘要。'}
            </p>
          </div>

          <div class="grid gap-3 sm:grid-cols-2">
            <div class="rounded-lg border border-border p-3">
              <p class="text-xs text-muted-foreground">推論延遲</p>
              <p class="mt-1 font-mono text-lg font-semibold tabular-nums {inferenceClass}">
                {formatInferenceMs(snapshot.inference_ms)}
              </p>
            </div>
            <div class="rounded-lg border border-border p-3">
              <p class="text-xs text-muted-foreground">決策模式</p>
              <p class="mt-1 flex items-center gap-2 text-sm font-medium">
                {#if mode !== null}
                  <span class="h-1.5 w-1.5 rounded-full {mode.dot}" aria-hidden="true"></span>
                  {mode.label}
                {/if}
              </p>
            </div>
          </div>

          {#if snapshot.mode !== 'llm_light_gbm'}
            <Alert variant="info" title="目前非 LLM + LightGBM 模式">
              <p>此 NPC 目前由其他決策層負責，摘要與延遲僅供追蹤參考；切換至 LLM + LightGBM 模式後將產生 LightGBM 意圖分數。</p>
            </Alert>
          {/if}
        </section>
      </div>
    </Card>

    <div class="space-y-3">
      <AiModeConfigEditor bind:config disabled={applying} />

      <Card class="space-y-4 p-4">
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="space-y-1">
            <h3 class="text-sm font-semibold">熱套用範圍</h3>
            <p class="text-xs text-muted-foreground">
              選擇僅更新此 NPC，或將目前參數套用至同範本的所有 NPC。
            </p>
          </div>
          {#if configDirty}
            <Badge variant="outline" class="text-amber-500">有未套用變更</Badge>
          {:else}
            <Badge variant="secondary">設定已同步</Badge>
          {/if}
        </div>

        <div role="radiogroup" aria-label="NPC AI 熱套用範圍" class="grid gap-2 sm:grid-cols-2">
          <button
            type="button"
            role="radio"
            aria-checked={scope === 'entity'}
            class="rounded-lg border p-3 text-left transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring {scope ===
            'entity'
              ? 'border-primary bg-primary/10'
              : 'border-border hover:bg-muted/40'}"
            onclick={() => (scope = 'entity')}
          >
            <span class="flex items-center gap-2 text-sm font-medium">
              <span class="h-2 w-2 rounded-full {scope === 'entity' ? 'bg-primary' : 'bg-muted-foreground/40'}" aria-hidden="true"></span>
              僅套用此 NPC
            </span>
            <span class="mt-1 block font-mono text-xs text-muted-foreground">{formatNpcId(snapshot)}</span>
          </button>

          <button
            type="button"
            role="radio"
            aria-checked={scope === 'template'}
            class="rounded-lg border p-3 text-left transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring {scope ===
            'template'
              ? 'border-primary bg-primary/10'
              : 'border-border hover:bg-muted/40'}"
            onclick={() => (scope = 'template')}
          >
            <span class="flex items-center gap-2 text-sm font-medium">
              <span class="h-2 w-2 rounded-full {scope === 'template' ? 'bg-primary' : 'bg-muted-foreground/40'}" aria-hidden="true"></span>
              套用同範本所有 NPC
            </span>
            <span class="mt-1 block truncate font-mono text-xs text-muted-foreground">
              {snapshot.template_id.length > 0 ? snapshot.template_id : '此 NPC 未提供範本 ID'}
            </span>
          </button>
        </div>

        <p class="text-xs text-muted-foreground">
          列表 API 未提供既有參數，首次開啟以系統預設值為基準；套用時將以目前編輯內容完整覆寫目標設定並即時熱切換。
        </p>

        {#if applyError !== null}
          <Alert variant="destructive" title="NPC AI 熱套用失敗">
            <p>{applyError}</p>
          </Alert>
        {/if}

        {#if applyMessage !== null}
          <Alert variant="success" title="NPC AI 已熱套用">
            <p>{applyMessage}</p>
          </Alert>
        {/if}

        <Button class="w-full" onclick={() => void applyConfig()} disabled={!canApply}>
          {#if applying}
            套用中…
          {:else if scope === 'template'}
            套用至同範本所有 NPC
          {:else}
            套用至此 NPC
          {/if}
        </Button>
      </Card>
    </div>
  {/if}
</aside>
