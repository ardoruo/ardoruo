<script lang="ts">
  import MetricCards from '../lib/components/dashboard/MetricCards.svelte';
  import TickChart from '../lib/components/dashboard/TickChart.svelte';
  import Badge from '../lib/components/ui/Badge.svelte';
  import Button from '../lib/components/ui/Button.svelte';
  import Card from '../lib/components/ui/Card.svelte';
  import {
    METRICS_HIDDEN_POLL_INTERVAL_MS,
    METRICS_HISTORY_LIMIT,
    METRICS_POLL_INTERVAL_MS,
    metrics,
  } from '../lib/stores/metrics.svelte';

  // 進入儀表板即啟動 4 秒輪詢；切換分頁時僅停止計時器，保留既有樣本供返回時續用。
  $effect(() => {
    metrics.start();
    return () => metrics.stop();
  });

  const lastSave = $derived(metrics.current?.last_save ?? null);

  const statusDotClass = $derived(
    metrics.error !== null
      ? 'bg-destructive'
      : metrics.paused
        ? 'bg-amber-500'
        : 'bg-emerald-500',
  );

  const statusText = $derived(
    metrics.error !== null
      ? '指標連線異常'
      : metrics.paused
        ? '已暫停輪詢'
        : metrics.throttled
          ? `分頁隱藏 · 降頻至 ${METRICS_HIDDEN_POLL_INTERVAL_MS / 1000} 秒`
          : `即時輪詢中 · 每 ${METRICS_POLL_INTERVAL_MS / 1000} 秒`,
  );

  const lastUpdatedText = $derived(
    metrics.lastUpdatedAt !== null
      ? new Date(metrics.lastUpdatedAt).toLocaleTimeString('zh-TW', { hour12: false })
      : '尚未取得',
  );

  function togglePause(): void {
    if (metrics.paused) {
      metrics.resume();
    } else {
      metrics.pause();
    }
  }

  function refreshNow(): void {
    void metrics.refresh();
  }
</script>

<section class="space-y-6" aria-label="伺服器儀表板">
  <Card class="flex flex-wrap items-center justify-between gap-3 p-4">
    <div class="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-sm">
      <span class="inline-flex items-center gap-2">
        <span
          class="h-2 w-2 rounded-full {statusDotClass} {metrics.loading ? 'animate-pulse' : ''}"
          aria-hidden="true"
        ></span>
        <span class="font-medium">{statusText}</span>
      </span>
      <span class="text-muted-foreground">最後更新 {lastUpdatedText}</span>
      <Badge variant="secondary">
        樣本 {metrics.history.length} / {METRICS_HISTORY_LIMIT}
      </Badge>
    </div>

    <div class="flex shrink-0 items-center gap-2">
      <Button variant="outline" size="sm" onclick={togglePause}>
        {metrics.paused ? '恢復輪詢' : '暫停輪詢'}
      </Button>
      <Button variant="secondary" size="sm" onclick={refreshNow} disabled={metrics.loading}>
        {metrics.loading ? '更新中…' : '立即重新整理'}
      </Button>
    </div>
  </Card>

  <MetricCards metrics={metrics.current} error={metrics.error} loading={metrics.loading} />

  <TickChart samples={metrics.history} lastSave={lastSave} />
</section>
