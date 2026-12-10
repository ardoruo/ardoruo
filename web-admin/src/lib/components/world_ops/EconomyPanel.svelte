<script lang="ts">
  import { onMount } from 'svelte';

  import { ApiError } from '../../api/client';
  import {
    formatSerial,
    getEconomySummary,
    locationLabel,
    type EconomySummarySnapshot,
  } from '../../api/world_ops';
  import { worldOpsStore } from '../../stores/world_ops.svelte';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Table from '../ui/Table.svelte';

  let summary = $state<EconomySummarySnapshot | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);

  function describeError(value: unknown): string {
    if (value instanceof ApiError) {
      const details =
        typeof value.details === 'string' && value.details.trim().length > 0
          ? `（${value.details}）`
          : '';
      return `${value.message}${details}`;
    }
    return value instanceof Error ? value.message : '發生未知錯誤。';
  }

  async function load(): Promise<void> {
    loading = true;
    error = null;

    try {
      summary = await getEconomySummary();
    } catch (loadError) {
      error = describeError(loadError);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void load();
  });

  function formatNumber(value: number): string {
    return Number.isFinite(value) ? value.toLocaleString('zh-TW') : '—';
  }

  function formatTimestamp(millis: number): string {
    if (!Number.isFinite(millis) || millis <= 0) {
      return '—';
    }
    return new Date(millis).toLocaleString('zh-TW', { hour12: false });
  }

  function share(total: number, part: number): string {
    if (total <= 0) {
      return '0%';
    }
    return `${((part / total) * 100).toFixed(1)}%`;
  }

  function trace(serial: number): void {
    if (serial <= 0) {
      return;
    }
    worldOpsStore.openItem(serial);
  }
</script>

<div class="space-y-4">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <p class="text-xs text-muted-foreground" aria-live="polite">
      快照時間：{summary === null ? '—' : formatTimestamp(summary.snapshot_at_ms)}
    </p>
    <Button variant="outline" size="sm" onclick={() => void load()} disabled={loading}>
      {loading ? '重新整理中…' : '重新整理'}
    </Button>
  </div>

  {#if error !== null}
    <ApiErrorBanner message={error} title="經濟總量載入失敗" compact onretry={() => void load()} />
  {/if}

  {#if summary === null}
    <Card class="p-6">
      {#if loading}
        <div class="space-y-2">
          <div class="h-6 w-1/3 animate-pulse rounded bg-muted"></div>
          <div class="h-4 w-2/3 animate-pulse rounded bg-muted"></div>
        </div>
      {:else}
        <EmptyState title="尚無經濟快照" description="請稍後重新整理以取得全服經濟總量。" />
      {/if}
    </Card>
  {:else}
    <div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
      <Card class="p-5">
        <p class="text-xs text-muted-foreground">流通總額（金幣＋支票）</p>
        <p class="mt-2 font-mono text-2xl font-semibold tabular-nums">
          {formatNumber(summary.total_gold)}
        </p>
        <p class="mt-1 text-xs text-muted-foreground">
          金幣 {formatNumber(summary.gold_total)} ／ 支票 {formatNumber(summary.cheque_total)}
        </p>
        <p class="mt-1 text-xs text-muted-foreground">
          {formatNumber(summary.gold_stack_count)} 個金幣堆疊（含離線背包與銀行）
        </p>
      </Card>
      <Card class="p-5">
        <p class="text-xs text-muted-foreground">世界物品總數</p>
        <p class="mt-2 font-mono text-2xl font-semibold tabular-nums">
          {formatNumber(summary.total_items)}
        </p>
        <p class="mt-1 text-xs text-muted-foreground">含所有地面與容器內物件</p>
      </Card>
      <Card class="p-5">
        <p class="text-xs text-muted-foreground">高價值物資件數</p>
        <p class="mt-2 font-mono text-2xl font-semibold tabular-nums">
          {formatNumber(summary.high_value_item_count)}
        </p>
        <p class="mt-1 text-xs text-muted-foreground">
          門檻 ≥ {formatNumber(summary.high_value_threshold)} 價值
        </p>
      </Card>
      <Card class="p-5">
        <p class="text-xs text-muted-foreground">高價值物資總值</p>
        <p class="mt-2 font-mono text-2xl font-semibold tabular-nums">
          {formatNumber(summary.high_value_total_value)}
        </p>
        <p class="mt-1 text-xs text-muted-foreground">依單件價值 × 數量累計</p>
      </Card>
    </div>

    <Card class="overflow-hidden">
      <div class="border-b border-border p-4">
        <h3 class="text-sm font-semibold">金幣分布明細</h3>
        <p class="mt-0.5 text-xs text-muted-foreground">依存放位置分類統計的流通金幣</p>
      </div>
      {#if summary.gold_by_location.length === 0}
        <EmptyState compact title="目前沒有流通金幣" />
      {:else}
        <Table>
          <thead class="bg-muted/40 text-muted-foreground">
            <tr>
              <th class="h-9 px-5 text-left align-middle font-medium">位置類別</th>
              <th class="h-9 px-4 text-right align-middle font-medium">金幣總額</th>
              <th class="h-9 px-4 text-right align-middle font-medium">堆疊數</th>
              <th class="h-9 px-5 text-right align-middle font-medium">占比</th>
            </tr>
          </thead>
          <tbody class="divide-y divide-border">
            {#each summary.gold_by_location as bucket (bucket.location)}
              <tr>
                <td class="px-5 py-2.5">{locationLabel(bucket.location)}</td>
                <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                  {formatNumber(bucket.total_gold)}
                </td>
                <td class="px-4 py-2.5 text-right font-mono tabular-nums text-muted-foreground">
                  {formatNumber(bucket.stack_count)}
                </td>
                <td class="px-5 py-2.5 text-right font-mono text-xs tabular-nums">
                  {share(summary.gold_total, bucket.total_gold)}
                </td>
              </tr>
            {/each}
          </tbody>
        </Table>
      {/if}
    </Card>

    <Card class="overflow-hidden">
      <div class="border-b border-border p-4">
        <h3 class="text-sm font-semibold">高價值物資（前 20 筆）</h3>
        <p class="mt-0.5 text-xs text-muted-foreground">點擊 Serial 可直接跳到物品全服追蹤</p>
      </div>
      {#if summary.high_value_items.length === 0}
        <EmptyState compact title="沒有達到門檻的高價值物資" />
      {:else}
        <Table>
          <thead class="bg-muted/40 text-muted-foreground">
            <tr>
              <th class="h-9 px-5 text-left align-middle font-medium">Serial</th>
              <th class="h-9 px-4 text-left align-middle font-medium">名稱</th>
              <th class="h-9 px-4 text-right align-middle font-medium">數量</th>
              <th class="h-9 px-4 text-right align-middle font-medium">單價</th>
              <th class="h-9 px-4 text-right align-middle font-medium">總值</th>
              <th class="h-9 px-5 text-right align-middle font-medium">位置</th>
            </tr>
          </thead>
          <tbody class="divide-y divide-border">
            {#each summary.high_value_items as item (item.serial === 0 ? `${item.item_id}-${item.name}` : item.serial)}
              <tr>
                <td class="whitespace-nowrap px-5 py-2.5 font-mono text-xs">
                  {#if item.serial > 0}
                    <button
                      type="button"
                      class="text-primary underline-offset-2 hover:underline"
                      onclick={() => trace(item.serial)}
                    >
                      {formatSerial(item.serial)}
                    </button>
                  {:else}
                    {formatSerial(item.serial)}
                  {/if}
                </td>
                <td class="px-4 py-2.5">{item.name || '未命名物品'}</td>
                <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                  {formatNumber(item.amount)}
                </td>
                <td class="px-4 py-2.5 text-right font-mono tabular-nums text-muted-foreground">
                  {formatNumber(item.value)}
                </td>
                <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                  {formatNumber(item.total_value)}
                </td>
                <td class="px-5 py-2.5 text-right text-xs">{locationLabel(item.location)}</td>
              </tr>
            {/each}
          </tbody>
        </Table>
      {/if}
    </Card>
  {/if}
</div>
