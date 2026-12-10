<script lang="ts">
  import type { SaveMetricsSnapshot } from '../../api/system';
  import type { MetricsSample } from '../../stores/metrics.svelte';
  import Badge from '../ui/Badge.svelte';
  import Card from '../ui/Card.svelte';

  type Health = 'unknown' | 'ok' | 'warning' | 'danger';

  const CHART_WIDTH = 720;
  const CHART_HEIGHT = 240;
  const PLOT_LEFT = 48;
  const PLOT_RIGHT = CHART_WIDTH - 16;
  const PLOT_TOP = 16;
  const PLOT_BOTTOM = CHART_HEIGHT - 32;
  const PLOT_WIDTH = PLOT_RIGHT - PLOT_LEFT;
  const PLOT_HEIGHT = PLOT_BOTTOM - PLOT_TOP;

  // 世界自動存檔間隔為 5 分鐘；超過 2 個週期未存檔視為注意、3 個週期視為危險。
  const SAVE_STALE_WARNING_MS = 10 * 60_000;
  const SAVE_STALE_DANGER_MS = 15 * 60_000;
  const SAVE_DURATION_WARNING_MS = 500;
  const SAVE_DURATION_DANGER_MS = 2_000;

  let {
    samples,
    lastSave = null,
    budgetMs = 25,
  }: {
    /** 依時間排序的 Tick 歷史樣本（由舊到新） */
    samples: MetricsSample[];
    /** 最近一次存檔快照；`null` 代表尚未取得指標 */
    lastSave?: SaveMetricsSnapshot | null;
    /** 目標 Tick 預算（毫秒，40Hz 為 25ms） */
    budgetMs?: number;
  } = $props();

  // 依賴 samples 讓相對時間（「幾分鐘前」）隨每次輪詢重新計算。
  const now = $derived.by(() => {
    void samples.length;
    return Date.now();
  });

  const latest = $derived(samples.length > 0 ? samples[samples.length - 1] : null);

  function safeMs(value: number): number {
    return Number.isFinite(value) && value > 0 ? value : 0;
  }

  function formatClock(ms: number): string {
    return new Date(ms).toLocaleTimeString('zh-TW', {
      hour12: false,
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  }

  function formatRelative(ms: number, reference: number): string {
    const minutes = Math.max(0, Math.floor((reference - ms) / 60_000));

    if (minutes < 1) {
      return '剛剛';
    }
    if (minutes < 60) {
      return `${minutes} 分鐘前`;
    }

    return `${Math.floor(minutes / 60)} 小時前`;
  }

  const chart = $derived.by(() => {
    const values = samples.map((sample) => safeMs(sample.metrics.tick.max_ms));
    const peak = Math.max(budgetMs, ...values);
    const domainMax = Math.max(40, Math.ceil((peak * 1.1) / 20) * 20);
    const yFor = (value: number): number =>
      PLOT_BOTTOM - (Math.min(Math.max(value, 0), domainMax) / domainMax) * PLOT_HEIGHT;
    const xFor = (index: number): number =>
      samples.length <= 1 ? PLOT_RIGHT : PLOT_LEFT + (index / (samples.length - 1)) * PLOT_WIDTH;

    const averagePoints = samples
      .map((sample, index) => `${xFor(index).toFixed(1)},${yFor(sample.metrics.tick.average_ms).toFixed(1)}`)
      .join(' ');
    const maxPoints = samples
      .map((sample, index) => `${xFor(index).toFixed(1)},${yFor(sample.metrics.tick.max_ms).toFixed(1)}`)
      .join(' ');

    const yTicks = [0, 1, 2, 3, 4].map((step) => {
      const value = (domainMax / 4) * step;
      return { value, y: yFor(value) };
    });

    return {
      averagePoints,
      maxPoints,
      yTicks,
      budgetY: yFor(budgetMs),
      latestAverageX: samples.length > 0 ? xFor(samples.length - 1) : null,
      latestAverageY:
        latest === null ? null : yFor(latest.metrics.tick.average_ms),
      latestMaxY: latest === null ? null : yFor(latest.metrics.tick.max_ms),
    };
  });

  const saveStatus = $derived.by<{
    health: Health;
    label: string;
    dotClass: string;
    badgeVariant: 'success' | 'outline' | 'destructive';
    badgeClass: string;
    detail: string;
  }>(() => {
    const savedAt = lastSave?.last_saved_at_unix_ms ?? null;

    if (lastSave === null || savedAt === null) {
      return {
        health: 'unknown',
        label: '尚未存檔',
        dotClass: 'bg-muted-foreground/50',
        badgeVariant: 'outline',
        badgeClass: 'text-muted-foreground',
        detail: '等待首次世界存檔',
      };
    }

    const age = Math.max(0, now - savedAt);
    const duration = safeMs(lastSave.last_duration_ms);

    if (duration >= SAVE_DURATION_DANGER_MS || age >= SAVE_STALE_DANGER_MS) {
      return {
        health: 'danger',
        label: '危險',
        dotClass: 'bg-destructive',
        badgeVariant: 'destructive',
        badgeClass: '',
        detail: '存檔耗時過長或已超過 15 分鐘未存檔',
      };
    }

    if (duration >= SAVE_DURATION_WARNING_MS || age >= SAVE_STALE_WARNING_MS) {
      return {
        health: 'warning',
        label: '注意',
        dotClass: 'bg-amber-500',
        badgeVariant: 'outline',
        badgeClass: 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400',
        detail: '存檔耗時偏高或已超過 10 分鐘未存檔',
      };
    }

    return {
      health: 'ok',
      label: '健康',
      dotClass: 'bg-emerald-500',
      badgeVariant: 'success',
      badgeClass: '',
      detail: '存檔週期與耗時正常',
    };
  });

  const lastSavedText = $derived(
    lastSave?.last_saved_at_unix_ms != null
      ? `${formatClock(lastSave.last_saved_at_unix_ms)}（${formatRelative(
          lastSave.last_saved_at_unix_ms,
          now,
        )}）`
      : '—',
  );

  const durationText = $derived(
    lastSave !== null ? `${safeMs(lastSave.last_duration_ms).toFixed(1)} ms` : '—',
  );

  const axisLabelClass = 'fill-muted-foreground';
</script>

<Card class="p-5">
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div>
      <h3 class="text-sm font-semibold">Tick 延遲趨勢</h3>
      <p class="mt-1 text-xs text-muted-foreground">
        最近 {samples.length} / 60 筆樣本 · 目標預算 {budgetMs}ms @ 40Hz
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <Badge variant="outline" class="border-sky-500/40 bg-sky-500/10 text-sky-600 dark:text-sky-400">
        平均 {latest !== null ? latest.metrics.tick.average_ms.toFixed(2) : '—'} ms
      </Badge>
      <Badge
        variant="outline"
        class="border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400"
      >
        最大 {latest !== null ? latest.metrics.tick.max_ms.toFixed(2) : '—'} ms
      </Badge>
    </div>
  </div>

  <div class="mt-4 flex flex-wrap items-center gap-x-5 gap-y-2 text-xs text-muted-foreground">
    <span class="inline-flex items-center gap-1.5">
      <span class="h-0.5 w-4 rounded-full bg-sky-500" aria-hidden="true"></span>
      平均耗時
    </span>
    <span class="inline-flex items-center gap-1.5">
      <span class="h-0.5 w-4 rounded-full bg-amber-500" aria-hidden="true"></span>
      最大耗時
    </span>
    <span class="inline-flex items-center gap-1.5">
      <span class="h-0.5 w-4 rounded-full border-t border-dashed border-destructive" aria-hidden="true"></span>
      目標預算 {budgetMs}ms
    </span>
  </div>

  <div class="mt-2 overflow-hidden">
    <svg
      class="h-auto w-full"
      viewBox="0 0 {CHART_WIDTH} {CHART_HEIGHT}"
      preserveAspectRatio="xMidYMid meet"
      role="img"
      aria-label={`Tick 延遲折線圖，共 ${samples.length} 筆樣本，目標預算 ${budgetMs} 毫秒`}
    >
      {#each chart.yTicks as tick (tick.value)}
        <line
          x1={PLOT_LEFT}
          x2={PLOT_RIGHT}
          y1={tick.y}
          y2={tick.y}
          class="stroke-border"
          stroke-width="1"
          stroke-dasharray="2 4"
        />
        <text
          x={PLOT_LEFT - 8}
          y={tick.y + 4}
          text-anchor="end"
          class={axisLabelClass}
          font-size="11"
        >
          {tick.value.toFixed(0)}
        </text>
      {/each}

      <line
        x1={PLOT_LEFT}
        x2={PLOT_RIGHT}
        y1={chart.budgetY}
        y2={chart.budgetY}
        class="stroke-destructive/70"
        stroke-width="1.5"
        stroke-dasharray="6 4"
      />

      {#if samples.length > 0}
        <polyline
          points={chart.maxPoints}
          fill="none"
          class="text-amber-500"
          stroke="currentColor"
          stroke-width="1.75"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
        <polyline
          points={chart.averagePoints}
          fill="none"
          class="text-sky-500"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
        />
        {#if chart.latestAverageX !== null && chart.latestAverageY !== null}
          <circle
            cx={chart.latestAverageX}
            cy={chart.latestAverageY}
            r="3"
            class="fill-sky-500"
          />
        {/if}
        {#if chart.latestAverageX !== null && chart.latestMaxY !== null}
          <circle cx={chart.latestAverageX} cy={chart.latestMaxY} r="2.5" class="fill-amber-500" />
        {/if}
        <text x={PLOT_LEFT} y={CHART_HEIGHT - 8} class={axisLabelClass} font-size="11">
          {formatClock(samples[0].timestamp)}
        </text>
        {#if samples.length > 1}
          <text
            x={PLOT_RIGHT}
            y={CHART_HEIGHT - 8}
            text-anchor="end"
            class={axisLabelClass}
            font-size="11"
          >
            {formatClock(samples[samples.length - 1].timestamp)}
          </text>
        {/if}
      {:else}
        <text
          x={PLOT_LEFT + PLOT_WIDTH / 2}
          y={PLOT_TOP + PLOT_HEIGHT / 2}
          text-anchor="middle"
          class={axisLabelClass}
          font-size="12"
        >
          等待取樣資料…
        </text>
      {/if}
    </svg>
  </div>

  <div
    class="mt-4 flex flex-col gap-3 border-t border-border pt-4 sm:flex-row sm:items-center sm:justify-between"
  >
    <div class="flex flex-wrap items-center gap-2">
      <span class="h-2.5 w-2.5 rounded-full {saveStatus.dotClass}" aria-hidden="true"></span>
      <span class="text-sm font-medium">存檔狀態</span>
      <Badge variant={saveStatus.badgeVariant} class={saveStatus.badgeClass}>
        {saveStatus.label}
      </Badge>
      <span class="text-xs text-muted-foreground">{saveStatus.detail}</span>
    </div>

    <dl class="flex flex-wrap gap-x-6 gap-y-1 text-sm">
      <div class="flex items-center gap-2">
        <dt class="text-muted-foreground">上次存檔</dt>
        <dd class="font-medium tabular-nums">{lastSavedText}</dd>
      </div>
      <div class="flex items-center gap-2">
        <dt class="text-muted-foreground">耗時</dt>
        <dd class="font-medium tabular-nums">{durationText}</dd>
      </div>
    </dl>
  </div>
</Card>
