<script lang="ts">
  import { onMount } from 'svelte';

  import {
    fetchAiMetrics,
    updateAiQuota,
    type AiMetrics,
    type AiQuotaSettings,
  } from '../../api/ai';
  import { ApiError } from '../../api/client';
  import Alert from '../ui/Alert.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Input from '../ui/Input.svelte';
  import Label from '../ui/Label.svelte';
  import Progress from '../ui/Progress.svelte';

  const POLL_INTERVAL_MS = 3_000;

  type ProgressVariant = 'success' | 'warning' | 'destructive';
  type QuotaFieldKey =
    | 'max_concurrent'
    | 'max_requests_per_second'
    | 'inference_timeout_millis';

  interface QuotaForm {
    max_concurrent: string;
    max_requests_per_second: string;
    inference_timeout_millis: string;
  }

  interface DistributionItem {
    key: 'utility_ai' | 'goap' | 'llm_light_gbm';
    label: string;
    count: number;
    percent: number;
    avgMs: number;
    barClass: string;
  }

  const quotaFields: {
    key: QuotaFieldKey;
    id: string;
    label: string;
    unit: string;
    description: string;
  }[] = [
    {
      key: 'max_concurrent',
      id: 'ai-quota-max-concurrent',
      label: '最大併發推論數',
      unit: '個',
      description: '同時允許的 LLM 推論請求上限（至少 1）。',
    },
    {
      key: 'max_requests_per_second',
      id: 'ai-quota-max-requests',
      label: '每秒請求上限',
      unit: '次／秒',
      description: '滑動時間窗內允許的 LLM 請求速率（至少 1）。',
    },
    {
      key: 'inference_timeout_millis',
      id: 'ai-quota-timeout',
      label: '推論超時時間',
      unit: 'ms',
      description: '單次 LLM 推論的等待上限，逾時即降級（至少 1）。',
    },
  ];

  const emptyForm: QuotaForm = {
    max_concurrent: '',
    max_requests_per_second: '',
    inference_timeout_millis: '',
  };

  let snapshot = $state<AiMetrics | null>(null);
  let loading = $state(true);
  let refreshing = $state(false);
  let errorMessage = $state<string | null>(null);
  let lastUpdatedAt = $state<number | null>(null);
  let lastFallbackTotal = $state<number | null>(null);
  let fallbackNotice = $state<{ total: number; delta: number } | null>(null);
  let requestController: AbortController | null = null;

  let form = $state<QuotaForm>({ ...emptyForm });
  let formInitialized = $state(false);
  let saving = $state(false);
  let saveError = $state<string | null>(null);
  let saveMessage = $state<string | null>(null);

  const metrics = $derived(snapshot?.metrics ?? null);
  const quota = $derived(snapshot?.quota ?? null);
  const circuit = $derived(snapshot?.circuit ?? null);

  const activeTotal = $derived(
    metrics === null
      ? 0
      : metrics.active_npcs.utility_ai + metrics.active_npcs.goap + metrics.active_npcs.llm_light_gbm,
  );

  const distribution = $derived.by<DistributionItem[]>(() => {
    const active = metrics?.active_npcs;
    const latency = metrics?.decision_latency;
    const total = activeTotal;
    const entries: { key: DistributionItem['key']; label: string; count: number; avgMs: number; barClass: string }[] = [
      {
        key: 'utility_ai',
        label: 'Utility AI',
        count: active?.utility_ai ?? 0,
        avgMs: latency?.utility_ai_avg_ms ?? 0,
        barClass: 'bg-chart-1',
      },
      {
        key: 'goap',
        label: 'GOAP',
        count: active?.goap ?? 0,
        avgMs: latency?.goap_avg_ms ?? 0,
        barClass: 'bg-chart-2',
      },
      {
        key: 'llm_light_gbm',
        label: 'LLM + LightGBM',
        count: active?.llm_light_gbm ?? 0,
        avgMs: latency?.llm_light_gbm_avg_ms ?? 0,
        barClass: 'bg-chart-3',
      },
    ];

    return entries.map((entry) => ({
      ...entry,
      percent: total > 0 ? (entry.count / total) * 100 : 0,
    }));
  });

  const concurrencyPercent = $derived.by(() => {
    const max = metrics?.max_concurrent ?? 0;
    const inFlight = metrics?.concurrent_in_flight ?? 0;
    return max > 0 ? Math.min(100, (inFlight / max) * 100) : 0;
  });

  const concurrencyVariant = $derived<ProgressVariant>(
    concurrencyPercent >= 90 ? 'destructive' : concurrencyPercent >= 70 ? 'warning' : 'success',
  );

  const circuitOpen = $derived(circuit !== null && circuit.state !== 'closed');

  const circuitStateLabel = $derived(
    circuit === null
      ? '未知'
      : circuit.state === 'closed'
        ? '正常放行'
        : circuit.state === 'half_open'
          ? '半開探測'
          : '熔斷開啟',
  );

  const circuitStateVariant = $derived(
    circuit === null
      ? ('outline' as const)
      : circuit.state === 'closed'
        ? ('success' as const)
        : circuit.state === 'half_open'
          ? ('secondary' as const)
          : ('destructive' as const),
  );

  const statusDotClass = $derived(
    errorMessage !== null ? 'bg-destructive' : refreshing ? 'bg-amber-500 animate-pulse' : 'bg-emerald-500',
  );

  const lastUpdatedText = $derived(
    lastUpdatedAt === null
      ? '尚未取得'
      : new Date(lastUpdatedAt).toLocaleTimeString('zh-TW', { hour12: false }),
  );

  const formErrors = $derived.by<Partial<Record<QuotaFieldKey, string>>>(() => {
    const errors: Partial<Record<QuotaFieldKey, string>> = {};
    for (const field of quotaFields) {
      if (parsePositiveInt(form[field.key]) === null) {
        errors[field.key] = `${field.label}需為至少 1 的整數。`;
      }
    }
    return errors;
  });

  const invalidCount = $derived(Object.keys(formErrors).length);

  const hasChanges = $derived(
    snapshot !== null &&
      (form.max_concurrent !== String(snapshot.quota.max_concurrent) ||
        form.max_requests_per_second !== String(snapshot.quota.max_requests_per_second) ||
        form.inference_timeout_millis !== String(snapshot.quota.inference_timeout_millis)),
  );

  const canSubmit = $derived(!saving && invalidCount === 0 && hasChanges);

  const circuitMetrics = $derived(circuit?.metrics ?? null);

  function parsePositiveInt(raw: string): number | null {
    const value = Number(raw.trim());
    return Number.isSafeInteger(value) && value >= 1 ? value : null;
  }

  function describeError(error: unknown): string {
    if (error instanceof ApiError) {
      const details =
        typeof error.details === 'string' && error.details.trim().length > 0
          ? `（${error.details}）`
          : '';
      return `${error.message}${details}`;
    }

    return error instanceof Error ? error.message : '發生未知錯誤。';
  }

  function toForm(source: {
    max_concurrent: number;
    max_requests_per_second: number;
    inference_timeout_millis: number;
  }): QuotaForm {
    return {
      max_concurrent: String(source.max_concurrent),
      max_requests_per_second: String(source.max_requests_per_second),
      inference_timeout_millis: String(source.inference_timeout_millis),
    };
  }

  function applySnapshot(next: AiMetrics): void {
    const total = next.metrics.circuit_fallback_total;
    if (lastFallbackTotal !== null && total > lastFallbackTotal) {
      fallbackNotice = { total, delta: total - lastFallbackTotal };
    }
    lastFallbackTotal = total;

    if (!formInitialized) {
      form = toForm(next.quota);
      formInitialized = true;
    }

    snapshot = next;
    lastUpdatedAt = Date.now();
  }

  async function refresh(): Promise<void> {
    requestController?.abort();
    const controller = new AbortController();
    requestController = controller;
    refreshing = true;
    if (snapshot === null) {
      loading = true;
    }

    try {
      const next = await fetchAiMetrics(controller.signal);
      if (controller.signal.aborted) {
        return;
      }
      applySnapshot(next);
      errorMessage = null;
    } catch (error) {
      if (controller.signal.aborted) {
        return;
      }
      errorMessage = describeError(error);
    } finally {
      if (!controller.signal.aborted) {
        refreshing = false;
        loading = false;
      }
    }
  }

  onMount(() => {
    void refresh();
    const timer = setInterval(() => {
      void refresh();
    }, POLL_INTERVAL_MS);

    return () => {
      clearInterval(timer);
      requestController?.abort();
    };
  });

  function resetForm(): void {
    if (snapshot === null) {
      return;
    }

    form = toForm(snapshot.quota);
    saveError = null;
    saveMessage = null;
  }

  async function handleSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    saveError = null;
    saveMessage = null;

    if (invalidCount > 0) {
      saveError = `有 ${invalidCount} 項配額數值不合法，請修正後再套用。`;
      return;
    }

    const settings: AiQuotaSettings = {
      max_concurrent: parsePositiveInt(form.max_concurrent) ?? 1,
      max_requests_per_second: parsePositiveInt(form.max_requests_per_second) ?? 1,
      inference_timeout_millis: parsePositiveInt(form.inference_timeout_millis) ?? 1,
    };

    saving = true;
    try {
      const response = await updateAiQuota(settings);
      if (snapshot !== null) {
        snapshot = { ...snapshot, quota: response.quota };
      }
      form = toForm(response.settings);
      formInitialized = true;
      lastUpdatedAt = Date.now();
      saveMessage = `已套用並持久化：最大併發 ${response.settings.max_concurrent}、每秒 ${response.settings.max_requests_per_second} 次、超時 ${response.settings.inference_timeout_millis} ms。`;
    } catch (error) {
      saveError = describeError(error);
    } finally {
      saving = false;
    }
  }

  function formatNumber(value: number, digits = 0): string {
    return Number.isFinite(value)
      ? value.toLocaleString('zh-TW', { maximumFractionDigits: digits })
      : '—';
  }
</script>

<section class="space-y-6" aria-label="AI 算力儀表板">
  <Card class="flex flex-wrap items-center justify-between gap-3 p-4">
    <div class="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-sm">
      <span class="inline-flex items-center gap-2">
        <span class="h-2 w-2 rounded-full {statusDotClass}" aria-hidden="true"></span>
        <span class="font-medium">每 {POLL_INTERVAL_MS / 1000} 秒輪詢</span>
      </span>
      <span class="text-muted-foreground">最後更新 {lastUpdatedText}</span>
      <Badge variant={circuitStateVariant}>熔斷：{circuitStateLabel}</Badge>
    </div>

    <div class="flex shrink-0 items-center gap-2">
      <Button
        variant="secondary"
        size="sm"
        onclick={() => void refresh()}
        disabled={refreshing}
      >
        {refreshing ? '更新中…' : '立即重新整理'}
      </Button>
    </div>
  </Card>

  {#if errorMessage !== null}
    <Alert variant="destructive" title="AI 指標連線異常">
      <p>{errorMessage}</p>
      <p class="mt-2 text-xs opacity-80">
        系統會持續每 {POLL_INTERVAL_MS / 1000} 秒重試；請確認後端管理服務與 ECS 世界仍在運作。
      </p>
    </Alert>
  {/if}

  {#if fallbackNotice !== null}
    <Alert variant="warning" title="偵測到新的熔斷降級">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <p>
          熔斷降級次數於最近一輪輪詢增加 <span class="font-mono font-semibold">{fallbackNotice.delta}</span>
          次，累計 <span class="font-mono font-semibold">{fallbackNotice.total}</span> 次。
          LLM 可能正處於高延遲或配額受限狀態。
        </p>
        <Button variant="outline" size="sm" onclick={() => (fallbackNotice = null)}>知道了</Button>
      </div>
    </Alert>
  {/if}

  {#if circuitOpen && circuit !== null}
    <Alert variant="destructive" title="LLM 熔斷器已開啟">
      <p>
        連續失敗 <span class="font-mono font-semibold">{circuit.consecutive_failures}</span> 次，
        系統已自動降級至 LightGBM／Utility AI。請檢查 LLM Provider 延遲與配額設定。
      </p>
    </Alert>
  {/if}

  {#if loading && snapshot === null}
    <div class="grid gap-4 lg:grid-cols-3" aria-live="polite" aria-busy="true">
      <Card class="p-5 lg:col-span-2">
        <div class="h-4 w-40 animate-pulse rounded bg-muted"></div>
        <div class="mt-4 h-3 w-full animate-pulse rounded-full bg-muted"></div>
        <div class="mt-4 grid gap-2 sm:grid-cols-3">
          {#each [0, 1, 2] as item (item)}
            <div class="h-20 animate-pulse rounded-lg bg-muted"></div>
          {/each}
        </div>
      </Card>
      <Card class="p-5">
        <div class="h-4 w-32 animate-pulse rounded bg-muted"></div>
        <div class="mt-4 h-2 w-full animate-pulse rounded-full bg-muted"></div>
      </Card>
    </div>
  {:else if snapshot === null}
    <Card class="p-6">
      <p class="text-sm text-destructive">{errorMessage ?? '目前無法取得 AI 指標。'}</p>
      <Button variant="outline" size="sm" class="mt-3" onclick={() => void refresh()}>
        重新載入
      </Button>
    </Card>
  {:else}
    <div class="grid gap-4 lg:grid-cols-3">
      <Card class="p-5 lg:col-span-2">
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="space-y-1">
            <h3 class="text-sm font-semibold">三模式活躍 NPC 分布</h3>
            <p class="text-xs text-muted-foreground">
              目前共有 {activeTotal} 個智能 NPC 正由三階調度器決策。
            </p>
          </div>
          <Badge variant="secondary">{activeTotal} 個</Badge>
        </div>

        <div class="mt-4 flex h-3 w-full overflow-hidden rounded-full bg-secondary" aria-hidden="true">
          {#if activeTotal === 0}
            <div class="h-full w-full bg-muted"></div>
          {:else}
            {#each distribution as item (item.key)}
              {#if item.count > 0}
                <div
                  class="h-full {item.barClass} transition-[width] duration-300 ease-out"
                  style:width={`${item.percent}%`}
                  title={`${item.label}：${item.count} 個（${item.percent.toFixed(0)}%）`}
                ></div>
              {/if}
            {/each}
          {/if}
        </div>

        <ul class="mt-4 grid gap-2 sm:grid-cols-3">
          {#each distribution as item (item.key)}
            <li class="rounded-lg border border-border bg-background/40 p-3">
              <div class="flex items-center justify-between gap-2">
                <span class="flex items-center gap-2 text-sm font-medium">
                  <span class="h-2.5 w-2.5 rounded-full {item.barClass}" aria-hidden="true"></span>
                  {item.label}
                </span>
                <span class="font-mono text-sm">{item.count}</span>
              </div>
              <p class="mt-1 text-xs text-muted-foreground">
                {item.percent.toFixed(0)}% · 平均決策 {formatNumber(item.avgMs, 2)} ms
              </p>
            </li>
          {/each}
        </ul>
      </Card>

      <Card class="p-5">
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div class="space-y-1">
            <h3 class="text-sm font-semibold">LLM 併發負載</h3>
            <p class="text-xs text-muted-foreground">進行中的推論請求與可用許可。</p>
          </div>
          <Badge variant={concurrencyPercent >= 90 ? 'destructive' : concurrencyPercent >= 70 ? 'secondary' : 'success'}>
            {metrics?.concurrent_in_flight ?? 0} / {metrics?.max_concurrent ?? 0}
          </Badge>
        </div>

        <Progress
          value={concurrencyPercent}
          variant={concurrencyVariant}
          label="LLM 併發使用率"
          class="mt-4"
        />

        <dl class="mt-4 grid grid-cols-2 gap-3 text-sm">
          <div class="rounded-lg bg-muted/40 p-2">
            <dt class="text-xs text-muted-foreground">在途推論</dt>
            <dd class="mt-1 font-mono font-semibold">{metrics?.concurrent_in_flight ?? 0}</dd>
          </div>
          <div class="rounded-lg bg-muted/40 p-2">
            <dt class="text-xs text-muted-foreground">可用許可</dt>
            <dd class="mt-1 font-mono font-semibold">{quota?.available_permits ?? 0}</dd>
          </div>
          <div class="rounded-lg bg-muted/40 p-2">
            <dt class="text-xs text-muted-foreground">每秒請求上限</dt>
            <dd class="mt-1 font-mono font-semibold">{quota?.max_requests_per_second ?? 0}</dd>
          </div>
          <div class="rounded-lg bg-muted/40 p-2">
            <dt class="text-xs text-muted-foreground">推論超時</dt>
            <dd class="mt-1 font-mono font-semibold">{quota?.inference_timeout_millis ?? 0} ms</dd>
          </div>
        </dl>
      </Card>
    </div>

    <div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
      <Card class="p-4">
        <p class="text-xs text-muted-foreground">LLM 每分鐘呼叫</p>
        <p class="mt-1 text-2xl font-semibold font-mono">{metrics?.llm_calls_per_minute ?? 0}</p>
        <p class="mt-1 text-xs text-muted-foreground">累計 {metrics?.llm_calls_total ?? 0} 次</p>
      </Card>
      <Card class="p-4">
        <p class="text-xs text-muted-foreground">熔斷降級總次數</p>
        <p class="mt-1 text-2xl font-semibold font-mono">{metrics?.circuit_fallback_total ?? 0}</p>
        <p class="mt-1 text-xs text-muted-foreground">
          LightGBM {circuitMetrics?.lightgbm_fallbacks ?? 0} · Utility {circuitMetrics?.utility_fallbacks ?? 0}
        </p>
      </Card>
      <Card class="p-4">
        <p class="text-xs text-muted-foreground">LLM 成功／失敗</p>
        <p class="mt-1 text-2xl font-semibold font-mono">
          {circuitMetrics?.llm_successes ?? 0}
          <span class="text-base text-muted-foreground">／{circuitMetrics?.llm_failures ?? 0}</span>
        </p>
        <p class="mt-1 text-xs text-muted-foreground">超時 {circuitMetrics?.timeouts ?? 0} 次</p>
      </Card>
      <Card class="p-4">
        <p class="text-xs text-muted-foreground">熔斷狀態</p>
        <p class="mt-1 text-2xl font-semibold">{circuitStateLabel}</p>
        <p class="mt-1 text-xs text-muted-foreground">
          狀態轉移 {circuitMetrics?.state_transitions ?? 0} 次
        </p>
      </Card>
    </div>

    <Card class="overflow-hidden">
      <div class="flex flex-wrap items-start justify-between gap-3 border-b border-border p-5">
        <div class="space-y-1">
          <h3 class="text-sm font-semibold">線上調整算力配額</h3>
          <p class="text-sm text-muted-foreground">
            送出後立即套用至 AiQuotaGuard 並持久化於 SQLite，重啟後仍會保留。
          </p>
        </div>
        <Badge variant={hasChanges ? 'secondary' : 'success'}>
          {hasChanges ? '有未儲存變更' : '已同步'}
        </Badge>
      </div>

      <form class="space-y-4 p-5" novalidate aria-busy={saving} onsubmit={handleSubmit}>
        <div class="grid gap-4 sm:grid-cols-3">
          {#each quotaFields as field (field.key)}
            <div class="space-y-2">
              <div class="flex items-center justify-between gap-2">
                <Label for={field.id}>{field.label}</Label>
                <span class="text-xs text-muted-foreground">{field.unit}</span>
              </div>
              <Input
                id={field.id}
                type="number"
                min="1"
                step="1"
                bind:value={form[field.key]}
                disabled={saving}
                aria-invalid={formErrors[field.key] !== undefined}
                aria-describedby={formErrors[field.key] !== undefined
                  ? `${field.id}-error`
                  : `${field.id}-help`}
                class={formErrors[field.key] !== undefined ? 'border-destructive/70' : ''}
              />
              <p id={`${field.id}-help`} class="text-xs text-muted-foreground">
                {field.description}
              </p>
              {#if formErrors[field.key] !== undefined}
                <p id={`${field.id}-error`} class="text-xs font-medium text-destructive" role="alert">
                  {formErrors[field.key]}
                </p>
              {/if}
            </div>
          {/each}
        </div>

        {#if saveError !== null}
          <Alert variant="destructive" title="配額儲存失敗">{saveError}</Alert>
        {/if}
        {#if saveMessage !== null}
          <Alert variant="success" title="配額已更新">{saveMessage}</Alert>
        {/if}

        <div class="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-4">
          <p class="text-xs text-muted-foreground">
            目前伺服器設定：併發 {quota?.max_concurrent ?? 0}／每秒 {quota?.max_requests_per_second ?? 0} 次／超時 {quota?.inference_timeout_millis ?? 0} ms
          </p>
          <div class="flex items-center gap-2">
            <Button
              type="button"
              variant="outline"
              onclick={resetForm}
              disabled={saving || !hasChanges}
            >
              重設
            </Button>
            <Button type="submit" disabled={!canSubmit}>
              {saving ? '套用中…' : '儲存並套用'}
            </Button>
          </div>
        </div>
      </form>
    </Card>

    <Card class="p-5">
      <h3 class="text-sm font-semibold">熔斷器觀測指標</h3>
      <dl class="mt-3 grid gap-3 text-sm sm:grid-cols-2 lg:grid-cols-4">
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">配額拒絕</dt>
          <dd class="mt-1 font-mono font-semibold">{circuitMetrics?.quota_rejections ?? 0}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">熔斷繞過</dt>
          <dd class="mt-1 font-mono font-semibold">{circuitMetrics?.circuit_open_rejections ?? 0}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">連續失敗</dt>
          <dd class="mt-1 font-mono font-semibold">{circuit?.consecutive_failures ?? 0}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">熔斷門檻</dt>
          <dd class="mt-1 font-mono font-semibold">{circuit?.config.failure_threshold ?? 0} 次</dd>
        </div>
      </dl>
    </Card>
  {/if}
</section>
