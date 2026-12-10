<script lang="ts">
  import { ApiError } from '../../api/client';
  import {
    formatSerial,
    locationLabel,
    traceItem,
    type ItemTraceSnapshot,
  } from '../../api/world_ops';
  import { worldOpsStore } from '../../stores/world_ops.svelte';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Input from '../ui/Input.svelte';

  const KIND_LABELS: Readonly<Record<string, string>> = {
    player: '持有者',
    container: '容器',
    house_secure: '房屋儲物箱',
  };

  let serialInput = $state('');
  let result = $state<ItemTraceSnapshot | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let lastFocusToken = 0;

  let requestController: AbortController | null = null;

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

  function abortActiveTrace(): void {
    requestController?.abort();
    requestController = null;
  }

  async function runTrace(raw: string): Promise<void> {
    abortActiveTrace();
    const controller = new AbortController();
    requestController = controller;
    loading = true;
    error = null;

    try {
      const snapshot = await traceItem(raw, controller.signal);
      if (controller.signal.aborted) {
        return;
      }
      result = snapshot;
    } catch (traceError) {
      if (controller.signal.aborted) {
        return;
      }
      result = null;
      error = describeError(traceError);
    } finally {
      if (!controller.signal.aborted) {
        loading = false;
      }
    }
  }

  // 角色詳情資產分頁點擊 Serial 時，自動帶入並查詢。
  $effect(() => {
    const serial = worldOpsStore.focusSerial;
    const token = worldOpsStore.focusToken;
    if (serial === null || token === lastFocusToken) {
      return;
    }
    lastFocusToken = token;
    serialInput = formatSerial(serial);
    worldOpsStore.clearFocus();
    void runTrace(String(serial));
  });

  function handleSubmit(event: SubmitEvent): void {
    event.preventDefault();
    const trimmed = serialInput.trim();
    if (trimmed.length === 0) {
      error = '請輸入物品 Serial（十進位或 0x 十六進位）。';
      return;
    }
    void runTrace(trimmed);
  }

  function formatNumber(value: number | null | undefined): string {
    return value === undefined || value === null ? '—' : value.toLocaleString('zh-TW');
  }

  function formatItemId(itemId: number): string {
    return `0x${itemId.toString(16).toUpperCase().padStart(4, '0')}`;
  }

  function formatHue(hue: number): string {
    return `0x${hue.toString(16).toUpperCase().padStart(4, '0')}`;
  }

  function coordinates(snapshot: ItemTraceSnapshot): string {
    if (snapshot.x === null || snapshot.y === null) {
      return '無獨立座標（容器內）';
    }
    return `地圖 ${snapshot.map_id ?? '—'} (${snapshot.x}, ${snapshot.y}, ${snapshot.z ?? '—'})`;
  }
</script>

<div class="space-y-4">
  <form class="flex flex-wrap items-end gap-2" onsubmit={handleSubmit}>
    <div class="min-w-[16rem] flex-1 sm:max-w-md">
      <label class="mb-1 block text-xs font-medium text-muted-foreground" for="item-serial-input">
        物品 Serial（十進位或 0x 十六進位）
      </label>
      <Input
        id="item-serial-input"
        placeholder="例如 0x40001234 或 1073746484"
        autocomplete="off"
        spellcheck={false}
        value={serialInput}
        oninput={(event) => (serialInput = event.currentTarget.value)}
      />
    </div>
    <Button type="submit" disabled={loading}>{loading ? '追蹤中…' : '全服追蹤'}</Button>
    {#if result !== null}
      <Button
        variant="ghost"
        size="sm"
        onclick={() => {
          result = null;
          error = null;
          serialInput = '';
        }}
      >
        清除結果
      </Button>
    {/if}
  </form>

  {#if error !== null}
    <ApiErrorBanner message={error} title="物品追蹤失敗" compact />
  {/if}

  {#if loading && result === null}
    <Card class="p-6">
      <div class="space-y-2">
        <div class="h-4 w-1/3 animate-pulse rounded bg-muted"></div>
        <div class="h-4 w-2/3 animate-pulse rounded bg-muted"></div>
      </div>
    </Card>
  {:else if result === null}
    <Card class="p-6">
      <EmptyState
        title="輸入物品 Serial 開始追蹤"
        description="支援十進位或 0x 十六進位；亦可從角色詳情的資產分頁點擊 Serial 快速帶入。"
      />
    </Card>
  {:else if !result.found}
    <Card class="p-6">
      <EmptyState
        title="查無此物品"
        description={`執行期世界中找不到 Serial ${formatSerial(result.serial)}；物品可能已離線、銷毀或尚未載入。`}
      />
    </Card>
  {:else}
    <div class="grid gap-4 lg:grid-cols-5">
      <Card class="p-5 lg:col-span-3">
        <div class="flex flex-wrap items-start justify-between gap-2">
          <div>
            <h3 class="text-base font-semibold">{result.name || '未命名物品'}</h3>
            <p class="font-mono text-xs text-muted-foreground">{formatSerial(result.serial)}</p>
          </div>
          <Badge variant={result.location_kind === 'house_secure' ? 'success' : 'secondary'}>
            {locationLabel(result.location_kind)}
          </Badge>
        </div>

        <dl class="mt-4 grid grid-cols-2 gap-3 text-sm sm:grid-cols-3">
          <div>
            <dt class="text-xs text-muted-foreground">圖形 ID</dt>
            <dd class="mt-1 font-mono">{formatItemId(result.item_id)}</dd>
          </div>
          <div>
            <dt class="text-xs text-muted-foreground">數量</dt>
            <dd class="mt-1 font-mono tabular-nums">{formatNumber(result.amount)}</dd>
          </div>
          <div>
            <dt class="text-xs text-muted-foreground">價值</dt>
            <dd class="mt-1 font-mono tabular-nums">{formatNumber(result.value)}</dd>
          </div>
          <div>
            <dt class="text-xs text-muted-foreground">Hue</dt>
            <dd class="mt-1 font-mono">{formatHue(result.hue)}</dd>
          </div>
          <div class="col-span-2">
            <dt class="text-xs text-muted-foreground">座標</dt>
            <dd class="mt-1 font-mono text-xs">{coordinates(result)}</dd>
          </div>
        </dl>
      </Card>

      <Card class="p-5 lg:col-span-2">
        <h3 class="text-sm font-semibold">歸屬</h3>
        <dl class="mt-3 space-y-3 text-sm">
          <div>
            <dt class="text-xs text-muted-foreground">持有者</dt>
            <dd class="mt-1 flex flex-wrap items-center gap-2">
              <span class="font-medium">{result.owner_name ?? '未記錄'}</span>
              {#if result.owner_serial !== null}
                <span class="font-mono text-xs text-muted-foreground">
                  {formatSerial(result.owner_serial)}
                </span>
              {/if}
              {#if result.owner_online === true}
                <Badge variant="success">在線</Badge>
              {:else if result.owner_online === false}
                <Badge variant="secondary">離線</Badge>
              {/if}
            </dd>
          </div>
          <div>
            <dt class="text-xs text-muted-foreground">所屬容器</dt>
            <dd class="mt-1">
              {#if result.container_serial !== null || result.container_name !== null}
                <span class="font-medium">{result.container_name ?? '未命名容器'}</span>
                <span class="ml-1 font-mono text-xs text-muted-foreground">
                  {formatSerial(result.container_serial)}
                </span>
              {:else}
                <span class="text-muted-foreground">—</span>
              {/if}
            </dd>
          </div>
        </dl>
      </Card>
    </div>

    <Card class="p-5">
      <h3 class="text-sm font-semibold">歸屬鏈</h3>
      {#if result.chain.length === 0}
        <p class="mt-2 text-sm text-muted-foreground">此物品沒有上層容器或持有者。</p>
      {:else}
        <ol class="mt-3 space-y-2">
          {#each result.chain as node, index (index)}
            <li class="flex flex-wrap items-center gap-2 text-sm">
              <span
                class="flex h-6 w-6 items-center justify-center rounded-full border border-border bg-muted/40 text-xs font-medium text-muted-foreground"
              >
                {index + 1}
              </span>
              <Badge variant="outline">{KIND_LABELS[node.kind] ?? node.kind}</Badge>
              <span class="font-medium">{node.name ?? '未命名'}</span>
              {#if node.serial !== null}
                <span class="font-mono text-xs text-muted-foreground">
                  {formatSerial(node.serial)}
                </span>
              {/if}
            </li>
          {/each}
        </ol>
      {/if}
    </Card>
  {/if}
</div>
