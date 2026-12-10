<script lang="ts">
  import { onMount } from 'svelte';

  import {
    downloadAiModel,
    fetchAiMetrics,
    fetchAiModels,
    updateAiModelToggles,
    type AiCircuitState,
    type AiLocalModelStateCode,
    type AiMetrics,
    type AiModelKind,
    type AiModelStatus,
    type AiModels,
  } from '../../api/ai';
  import { ApiError } from '../../api/client';
  import Alert from '../ui/Alert.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Progress from '../ui/Progress.svelte';

  /** 一般輪詢間隔（毫秒）；下載在途時自動加速追蹤進度。 */
  const POLL_INTERVAL_MS = 3_000;
  /** 有模型下載在途時的加速輪詢間隔（毫秒）。 */
  const DOWNLOAD_POLL_INTERVAL_MS = 1_000;

  type BadgeVariant = 'default' | 'secondary' | 'success' | 'outline' | 'destructive';

  /** 模型顯示用的靜態描述（後端僅回傳種類，顯示文案由前端維護）。 */
  const MODEL_META: Record<AiModelKind, { title: string; description: string }> = {
    llm: {
      title: 'LLM 對話與目標推論',
      description: '需經思考閘門與配額保護；關閉或未就緒時自動降級至 LightGBM／Utility AI。',
    },
    lightgbm: {
      title: 'LightGBM 結構化決策',
      description: '採原生 `.txt` 模型於本機推論，輸出必經 ActionId 白名單。',
    },
  };

  const MODEL_ORDER: AiModelKind[] = ['llm', 'lightgbm'];

  let snapshot = $state<AiModels | null>(null);
  let metrics = $state<AiMetrics | null>(null);
  let loading = $state(true);
  let refreshing = $state(false);
  let errorMessage = $state<string | null>(null);
  let actionMessage = $state<string | null>(null);
  let toggling = $state<AiModelKind | null>(null);
  let downloading = $state<AiModelKind | null>(null);
  let lastUpdatedAt = $state<number | null>(null);
  let requestController: AbortController | null = null;
  let pollTimer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  const models = $derived(snapshot?.models ?? []);
  const circuit = $derived(metrics?.circuit ?? null);
  const circuitMetrics = $derived(circuit?.metrics ?? null);

  const lastUpdatedText = $derived(
    lastUpdatedAt === null
      ? '尚未取得'
      : new Date(lastUpdatedAt).toLocaleTimeString('zh-TW', { hour12: false }),
  );

  const circuitState = $derived.by<AiCircuitState | null>(() => {
    const raw = snapshot?.llm_circuit_state ?? metrics?.circuit.state ?? null;
    return raw === 'closed' || raw === 'open' || raw === 'half_open' ? raw : null;
  });

  const degraded = $derived.by(() => {
    if (snapshot === null) {
      return false;
    }

    const circuitBlocked = circuitState !== null && circuitState !== 'closed';
    const modelsBlocked = snapshot.models.some((model) => model.enabled && !model.ready);
    return circuitBlocked || modelsBlocked;
  });

  /** 目前實際生效的決策／對話路由（依雙模型可用性推導）。 */
  const routingLabel = $derived.by(() => {
    const llm = findModel('llm');
    const lightgbm = findModel('lightgbm');
    if (llm === null || lightgbm === null) {
      return '等待後端回報雙模型狀態。';
    }
    if (llm.operational && lightgbm.operational) {
      return 'LLM 對話／目標推論 + LightGBM 結構化決策（全功能）。';
    }
    if (llm.operational) {
      return 'LLM 對話正常；LightGBM 不可用時決策降級至 Utility AI。';
    }
    if (lightgbm.operational) {
      return 'LightGBM 決策正常；LLM 不可用時對話降級至預設台詞。';
    }
    return '雙模型皆不可用：決策降級至 Utility AI，對話使用預設台詞。';
  });

  const circuitLabel = $derived(
    circuitState === null
      ? '未掛載'
      : circuitState === 'closed'
        ? '正常（閉合）'
        : circuitState === 'half_open'
          ? '半開探測'
          : '已開啟（降級中）',
  );

  const circuitVariant = $derived<BadgeVariant>(
    circuitState === null
      ? 'outline'
      : circuitState === 'closed'
        ? 'success'
        : circuitState === 'half_open'
          ? 'secondary'
          : 'destructive',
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

  function findModel(kind: AiModelKind): AiModelStatus | null {
    return models.find((model) => model.kind === kind) ?? null;
  }

  function stateLabel(code: AiLocalModelStateCode): string {
    switch (code) {
      case 'not_downloaded':
        return '未下載';
      case 'downloading':
        return '下載中';
      case 'ready':
        return '已就緒';
      case 'corrupted':
        return '已損壞';
    }
  }

  function stateVariant(code: AiLocalModelStateCode): BadgeVariant {
    switch (code) {
      case 'not_downloaded':
        return 'outline';
      case 'downloading':
        return 'secondary';
      case 'ready':
        return 'success';
      case 'corrupted':
        return 'destructive';
    }
  }

  function stateDetail(model: AiModelStatus): string {
    const state = model.state;
    if (typeof state === 'string') {
      return '尚未取得本機模型，可一鍵按需下載。';
    }
    if ('ready' in state) {
      const sha256 = state.ready.sha256.trim();
      const shortSha = sha256.length > 16 ? `${sha256.slice(0, 16)}…` : sha256;
      return `${state.ready.version} · ${state.ready.local_path}${
        shortSha.length > 0 ? ` · SHA-256 ${shortSha}` : ''
      }`;
    }
    if ('downloading' in state) {
      return `進度 ${state.downloading.progress_pct}%（背景工作回報後更新）`;
    }
    if ('corrupted' in state) {
      return state.corrupted.reason;
    }
    return '尚未取得本機模型，可一鍵按需下載。';
  }

  /** 格式化指標計數；後端尚未回報時以破折號呈現。 */
  function formatCount(value: number | null | undefined): string {
    return typeof value === 'number' && Number.isFinite(value)
      ? value.toLocaleString('zh-TW')
      : '—';
  }

  /** 降級提示文字：開關關閉、模型未就緒或熔斷開啟時說明目前的降級路徑。 */
  function degradationHint(model: AiModelStatus): string | null {
    if (!model.enabled) {
      return model.kind === 'llm'
        ? 'LLM 開關關閉，對話與目標推論降級至 LightGBM／Utility AI。'
        : 'LightGBM 開關關閉，決策降級至 Utility AI。';
    }
    if (model.ready) {
      return null;
    }
    return model.kind === 'llm'
      ? `LLM 已啟用但${stateLabel(model.state_code)}，呼叫會降級並回傳預設台詞。`
      : `LightGBM 已啟用但${stateLabel(model.state_code)}，決策降級至 Utility AI。`;
  }

  async function loadAll(initial = false): Promise<void> {
    requestController?.abort();
    const controller = new AbortController();
    requestController = controller;
    refreshing = true;
    if (initial) {
      loading = true;
    }

    try {
      const [modelsResult, metricsResult] = await Promise.allSettled([
        fetchAiModels(controller.signal),
        fetchAiMetrics(controller.signal),
      ]);
      if (controller.signal.aborted) {
        return;
      }

      if (modelsResult.status === 'fulfilled') {
        snapshot = modelsResult.value;
        errorMessage = null;
      } else {
        errorMessage = describeError(modelsResult.reason);
      }

      if (metricsResult.status === 'fulfilled') {
        metrics = metricsResult.value;
      } else if (modelsResult.status === 'fulfilled') {
        // 指標端點失敗不影響模型面板，僅保留舊快照並提示。
        errorMessage ??= describeError(metricsResult.reason);
      }

      if (modelsResult.status === 'fulfilled') {
        lastUpdatedAt = Date.now();
      }
    } finally {
      if (!controller.signal.aborted) {
        loading = false;
        refreshing = false;
      }
    }
  }

  /** 是否有下載在途；用於動態縮短輪詢間隔。 */
  function hasActiveDownload(): boolean {
    return (
      snapshot?.models.some(
        (model) => model.download_inflight || model.state_code === 'downloading',
      ) ?? false
    );
  }

  /** 以單一計時器鏈接下一輪輪詢，避免重複排程與下載期間的進度延遲。 */
  function schedulePoll(delayMs: number): void {
    if (disposed) {
      return;
    }
    if (pollTimer !== null) {
      clearTimeout(pollTimer);
    }
    pollTimer = setTimeout(() => {
      pollTimer = null;
      void loadAll().finally(() => {
        schedulePoll(hasActiveDownload() ? DOWNLOAD_POLL_INTERVAL_MS : POLL_INTERVAL_MS);
      });
    }, delayMs);
  }

  onMount(() => {
    disposed = false;
    void loadAll(true).finally(() => {
      schedulePoll(hasActiveDownload() ? DOWNLOAD_POLL_INTERVAL_MS : POLL_INTERVAL_MS);
    });

    return () => {
      disposed = true;
      if (pollTimer !== null) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
      requestController?.abort();
    };
  });

  async function toggleModel(model: AiModelStatus): Promise<void> {
    toggling = model.kind;
    actionMessage = null;
    try {
      const request =
        model.kind === 'llm'
          ? { llm_enabled: !model.enabled }
          : { lightgbm_enabled: !model.enabled };
      const response = await updateAiModelToggles(request);
      if (snapshot !== null) {
        snapshot = { ...snapshot, models: response.models };
      }
      actionMessage = `${MODEL_META[model.kind].title} 已${model.enabled ? '停用' : '啟用'}。`;
    } catch (cause) {
      errorMessage = describeError(cause);
    } finally {
      toggling = null;
    }
  }

  async function triggerDownload(model: AiModelStatus): Promise<void> {
    downloading = model.kind;
    actionMessage = null;
    try {
      await downloadAiModel(model.kind);
      actionMessage = `${MODEL_META[model.kind].title} 已排入背景下載佇列。`;
      await loadAll();
      schedulePoll(DOWNLOAD_POLL_INTERVAL_MS);
    } catch (cause) {
      errorMessage = describeError(cause);
    } finally {
      downloading = null;
    }
  }

  function canDownload(model: AiModelStatus): boolean {
    return !model.download_inflight && model.state_code !== 'downloading';
  }
</script>

<section class="space-y-4" aria-label="雙模型控制面板">
  <Card class="flex flex-wrap items-center justify-between gap-3 p-4">
    <div class="space-y-1">
      <div class="flex flex-wrap items-center gap-2">
        <h3 class="text-sm font-semibold">雙模型開關與本機模型狀態</h3>
        <Badge variant={circuitVariant}>LLM 熔斷：{circuitLabel}</Badge>
        {#if degraded}
          <Badge variant="destructive">降級中</Badge>
        {:else}
          <Badge variant="success">運作正常</Badge>
        {/if}
      </div>
      <p class="text-xs text-muted-foreground">
        最後更新 {lastUpdatedText} · 每 {POLL_INTERVAL_MS / 1000} 秒同步開關與下載進度（下載中加速至
        {DOWNLOAD_POLL_INTERVAL_MS / 1000} 秒）
      </p>
    </div>

    <Button variant="secondary" size="sm" onclick={() => void loadAll()} disabled={refreshing}>
      {refreshing ? '更新中…' : '立即重新整理'}
    </Button>
  </Card>

  {#if errorMessage !== null}
    <Alert variant="destructive" title="雙模型狀態連線異常">
      <p>{errorMessage}</p>
    </Alert>
  {/if}

  {#if actionMessage !== null}
    <Alert variant="success" title="操作完成">
      <p>{actionMessage}</p>
    </Alert>
  {/if}

  {#if circuitState === 'open'}
    <Alert variant="destructive" title="LLM 熔斷器已開啟">
      <p>
        {#if circuit !== null}
          連續失敗 <span class="font-mono font-semibold">{circuit.consecutive_failures}</span> 次，
        {/if}
        LLM 呼叫一律降級至 LightGBM／Utility AI；熔斷期間後端暫停雙模型開關切換，待恢復後再操作。
      </p>
    </Alert>
  {:else if circuitState === 'half_open'}
    <Alert variant="warning" title="LLM 熔斷器半開探測中">
      <p>
        系統正以有限探測請求確認 LLM 是否恢復，期間失敗仍會立即降級；請觀察下方降級計數是否持續增加。
      </p>
    </Alert>
  {/if}

  {#if loading && snapshot === null}
    <div class="grid gap-4 lg:grid-cols-2" aria-live="polite" aria-busy="true">
      {#each [0, 1] as item (item)}
        <Card class="p-5">
          <div class="h-4 w-40 animate-pulse rounded bg-muted"></div>
          <div class="mt-4 h-3 w-full animate-pulse rounded-full bg-muted"></div>
          <div class="mt-4 h-9 w-32 animate-pulse rounded bg-muted"></div>
        </Card>
      {/each}
    </div>
  {:else if snapshot === null}
    <Card class="p-6">
      <p class="text-sm text-destructive">
        {errorMessage ?? '目前無法取得雙模型狀態，後端雙模型執行期可能尚未初始化。'}
      </p>
      <Button variant="outline" size="sm" class="mt-3" onclick={() => void loadAll()}>
        重新載入
      </Button>
    </Card>
  {:else}
    <div class="grid gap-4 lg:grid-cols-2">
      {#each MODEL_ORDER as kind (kind)}
        {@const model = findModel(kind)}
        {@const meta = MODEL_META[kind]}
        <Card class="flex flex-col gap-4 p-5">
          {#if model === null}
            <div class="space-y-1">
              <h4 class="text-sm font-semibold">{meta.title}</h4>
              <p class="text-xs text-muted-foreground">後端未回報此模型狀態。</p>
            </div>
          {:else}
            <div class="flex flex-wrap items-start justify-between gap-2">
              <div class="space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <h4 class="text-sm font-semibold">{meta.title}</h4>
                  <Badge variant={model.enabled ? 'default' : 'outline'}>
                    {model.enabled ? '開關：開' : '開關：關'}
                  </Badge>
                  <Badge variant={stateVariant(model.state_code)}>
                    {stateLabel(model.state_code)}
                  </Badge>
                  {#if model.operational}
                    <Badge variant="success">可用</Badge>
                  {/if}
                  {#if model.download_inflight}
                    <Badge variant="secondary">下載在途</Badge>
                  {/if}
                </div>
                <p class="text-xs text-muted-foreground">{meta.description}</p>
              </div>

              <div class="flex shrink-0 items-center gap-2">
                <Button
                  variant={model.enabled ? 'outline' : 'default'}
                  size="sm"
                  onclick={() => void toggleModel(model)}
                  disabled={toggling !== null || downloading !== null || circuitState === 'open'}
                  title={circuitState === 'open'
                    ? 'LLM 熔斷器開啟期間後端暫停雙模型開關切換'
                    : undefined}
                >
                  {toggling === kind ? '套用中…' : model.enabled ? '停用' : '啟用'}
                </Button>
                <Button
                  variant="secondary"
                  size="sm"
                  onclick={() => void triggerDownload(model)}
                  disabled={downloading !== null || !canDownload(model)}
                >
                  {downloading === kind
                    ? '排入中…'
                    : model.download_inflight || model.state_code === 'downloading'
                      ? '下載中…'
                      : model.state_code === 'ready'
                        ? '重新下載'
                        : '下載模型'}
                </Button>
              </div>
            </div>

            {#if model.state_code === 'downloading'}
              <div class="space-y-1">
                <Progress
                  value={model.progress_pct ?? 0}
                  variant="warning"
                  label={`${meta.title} 下載進度`}
                />
                <p class="text-xs text-muted-foreground text-right font-mono">
                  {model.progress_pct ?? 0}%
                </p>
              </div>
            {/if}

            <p class="break-all rounded-md border border-border bg-muted/40 px-3 py-2 font-mono text-xs text-muted-foreground">
              {stateDetail(model)}
            </p>

            {#if degradationHint(model) !== null}
              <Alert variant="warning" title="降級狀態">
                <p>{degradationHint(model)}</p>
              </Alert>
            {/if}
          {/if}
        </Card>
      {/each}
    </div>

    <Card class="p-5">
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div class="space-y-1">
          <h4 class="text-sm font-semibold">降級路徑與熔斷觀測</h4>
          <p class="text-xs text-muted-foreground">{routingLabel}</p>
        </div>
        <Badge variant={circuitVariant}>LLM 熔斷：{circuitLabel}</Badge>
      </div>

      <dl class="mt-4 grid gap-3 text-sm sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-6">
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">降級總次數</dt>
          <dd class="mt-1 font-mono font-semibold">
            {formatCount(circuitMetrics?.fallbacks_total ?? metrics?.metrics.circuit_fallback_total)}
          </dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">降級至 LightGBM</dt>
          <dd class="mt-1 font-mono font-semibold">{formatCount(circuitMetrics?.lightgbm_fallbacks)}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">再降級至 Utility AI</dt>
          <dd class="mt-1 font-mono font-semibold">{formatCount(circuitMetrics?.utility_fallbacks)}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">推論超時</dt>
          <dd class="mt-1 font-mono font-semibold">{formatCount(circuitMetrics?.timeouts)}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">配額拒絕</dt>
          <dd class="mt-1 font-mono font-semibold">{formatCount(circuitMetrics?.quota_rejections)}</dd>
        </div>
        <div class="rounded-lg border border-border p-3">
          <dt class="text-xs text-muted-foreground">熔斷繞過</dt>
          <dd class="mt-1 font-mono font-semibold">
            {formatCount(circuitMetrics?.circuit_open_rejections)}
          </dd>
        </div>
      </dl>
    </Card>

    <p class="text-xs text-muted-foreground">
      `[待確認規格]` 下載進度以背景工作回報的本機狀態為準；Manifest 來源與 SHA-256
      校驗流程定案前，下載觸發後可能維持「未下載」並在後端記錄失敗原因。
    </p>
  {/if}
</section>
