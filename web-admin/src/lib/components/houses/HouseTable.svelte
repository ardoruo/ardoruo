<script lang="ts">
  import {
    HOUSE_AGING_LABELS,
    type AdminHouseSummary,
    type HouseAgingState,
  } from '../../api/houses';
  import Alert from '../ui/Alert.svelte';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Dialog from '../ui/Dialog.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Input from '../ui/Input.svelte';
  import Label from '../ui/Label.svelte';
  import Select from '../ui/Select.svelte';
  import Table from '../ui/Table.svelte';

  type BadgeVariant = 'success' | 'secondary' | 'destructive' | 'outline';

  let {
    houses,
    loading = false,
    error = null,
    busyHouseId = null,
    owner = '',
    map = 'all',
    aging = 'all',
    total = 0,
    page = 1,
    pageSize = 20,
    highlightedHouseId = null,
    onownerchange,
    onmapchange,
    onagingchange,
    onpagechange,
    onretry,
    ondemolish,
  }: {
    /** 當頁房屋摘要。 */
    houses: AdminHouseSummary[];
    /** 是否正在載入清單。 */
    loading?: boolean;
    /** 清單載入失敗訊息；非 `null` 時顯示錯誤橫幅。 */
    error?: string | null;
    /** 正在拆除的房屋 ID。 */
    busyHouseId?: number | null;
    /** 屋主關鍵字（名稱／序列號）。 */
    owner?: string;
    /** 地圖篩選（`all` 或 `0`–`5`）。 */
    map?: string;
    /** 老化狀態篩選（`all` 或 `HouseAgingState`）。 */
    aging?: string;
    /** 符合條件的房屋總數。 */
    total?: number;
    /** 目前頁碼（從 1 開始）。 */
    page?: number;
    /** 每頁筆數。 */
    pageSize?: number;
    /** 需高亮標示的房屋 ID（由角色詳情跳轉定位時設定）。 */
    highlightedHouseId?: number | null;
    /** 屋主關鍵字變更回呼。 */
    onownerchange?: (value: string) => void;
    /** 地圖篩選變更回呼。 */
    onmapchange?: (value: string) => void;
    /** 老化狀態篩選變更回呼。 */
    onagingchange?: (value: string) => void;
    /** 要求切換頁碼。 */
    onpagechange?: (page: number) => void;
    /** 載入失敗時的重試回呼。 */
    onretry?: () => void;
    /** 確認後強制拆除房屋（由父層呼叫 `DELETE`）。 */
    ondemolish?: (house: AdminHouseSummary) => void | Promise<void>;
  } = $props();

  const MAP_OPTIONS: ReadonlyArray<{ value: string; label: string }> = [
    { value: 'all', label: '全部地圖' },
    ...Array.from({ length: 6 }, (_, index) => ({
      value: String(index),
      label: `地圖 ${index}`,
    })),
  ];

  const AGING_OPTIONS: ReadonlyArray<{ value: string; label: string }> = [
    { value: 'all', label: '全部老化狀態' },
    ...(Object.keys(HOUSE_AGING_LABELS) as HouseAgingState[]).map((state) => ({
      value: state,
      label: HOUSE_AGING_LABELS[state],
    })),
  ];

  const AGING_VARIANTS: Readonly<Record<HouseAgingState, BadgeVariant>> = {
    unknown: 'outline',
    active: 'success',
    idle: 'secondary',
    condemned: 'destructive',
  };

  let pendingHouse = $state<AdminHouseSummary | null>(null);
  let confirmation = $state('');
  let submitting = $state(false);

  const totalPages = $derived(Math.max(1, Math.ceil(total / Math.max(1, pageSize))));
  const rangeStart = $derived(total === 0 ? 0 : (page - 1) * pageSize + 1);
  const rangeEnd = $derived(Math.min(total, page * pageSize));
  const confirmationMatches = $derived(
    pendingHouse !== null && confirmation.trim() === String(pendingHouse.house_id),
  );

  function requestDemolish(house: AdminHouseSummary): void {
    if (loading || busyHouseId !== null) {
      return;
    }

    pendingHouse = house;
    confirmation = '';
  }

  function cancelDemolish(): void {
    if (submitting) {
      return;
    }

    pendingHouse = null;
    confirmation = '';
  }

  async function confirmDemolish(): Promise<void> {
    const target = pendingHouse;
    if (target === null || !confirmationMatches || submitting) {
      return;
    }

    submitting = true;
    try {
      await ondemolish?.(target);
    } finally {
      submitting = false;
      pendingHouse = null;
      confirmation = '';
    }
  }

  function resetFilters(): void {
    onownerchange?.('');
    onmapchange?.('all');
    onagingchange?.('all');
  }

  function formatNumber(value: number): string {
    return Number.isFinite(value) ? value.toLocaleString('zh-TW') : '—';
  }

  function formatSerial(serial: number | null | undefined): string {
    if (serial === undefined || serial === null) {
      return '未記錄';
    }

    return `0x${serial.toString(16).toUpperCase().padStart(8, '0')}`;
  }

  function formatSize(house: AdminHouseSummary): string {
    return `${formatNumber(house.half_width * 2)} × ${formatNumber(house.half_length * 2)}`;
  }
</script>

<div class="space-y-4">
  <div class="flex flex-wrap items-center gap-2">
    <div class="relative min-w-[14rem] flex-1 sm:max-w-sm">
      <span
        class="pointer-events-none absolute inset-y-0 left-3 flex items-center text-muted-foreground"
        aria-hidden="true"
      >
        <svg
          class="h-4 w-4"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
        >
          <path stroke-linecap="round" d="M21 21l-4.35-4.35M11 18a7 7 0 100-14 7 7 0 000 14z" />
        </svg>
      </span>
      <Input
        type="search"
        class="pl-9"
        placeholder="搜尋屋主名稱或序列號…"
        aria-label="搜尋房屋屋主"
        value={owner}
        oninput={(event) => onownerchange?.(event.currentTarget.value)}
      />
    </div>

    <Select
      class="w-full sm:w-36"
      aria-label="依地圖篩選房屋"
      value={map}
      options={MAP_OPTIONS}
      onchange={(event) => onmapchange?.(event.currentTarget.value)}
    />
    <Select
      class="w-full sm:w-40"
      aria-label="依老化狀態篩選房屋"
      value={aging}
      options={AGING_OPTIONS}
      onchange={(event) => onagingchange?.(event.currentTarget.value)}
    />
    <Button variant="outline" size="sm" onclick={resetFilters}>清除篩選</Button>
  </div>

  <div class="flex flex-wrap items-center justify-between gap-3">
    <p class="text-xs text-muted-foreground" aria-live="polite">
      共 {total.toLocaleString('zh-TW')} 棟 · 顯示 {rangeStart}–{rangeEnd}
    </p>
    <Button variant="outline" size="sm" onclick={() => onretry?.()} disabled={loading}>
      重新整理
    </Button>
  </div>

  {#if error !== null}
    <ApiErrorBanner
      message={error}
      title="房屋清單載入失敗"
      compact
      onretry={onretry}
    />
  {/if}

  <Card class="overflow-hidden">
    <Table>
      <thead class="border-b border-border bg-muted/40 text-muted-foreground">
        <tr>
          <th class="h-10 px-5 text-left align-middle font-medium">房屋</th>
          <th class="h-10 px-4 text-left align-middle font-medium">屋主</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">座標</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">多磚類型</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">老化狀態</th>
          <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">鎖定／儲物箱</th>
          <th class="h-10 whitespace-nowrap px-5 text-right align-middle font-medium">操作</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-border">
        {#if loading && houses.length === 0}
          {#each [0, 1, 2] as row (row)}
            <tr>
              <td class="px-5 py-4" colspan="7">
                <div class="h-4 w-full max-w-md animate-pulse rounded bg-muted"></div>
              </td>
            </tr>
          {/each}
        {:else if houses.length === 0}
          <tr>
            <td class="p-0" colspan="7">
              <EmptyState
                compact
                title={owner.trim().length > 0 || map !== 'all' || aging !== 'all'
                  ? '找不到符合篩選條件的房屋'
                  : '尚無房屋資料'}
                description={owner.trim().length > 0 || map !== 'all' || aging !== 'all'
                  ? '請調整屋主、地圖或老化狀態條件。'
                  : '目前資料庫沒有登記任何房屋。'}
              />
            </td>
          </tr>
        {:else}
          {#each houses as house (house.house_id)}
            {@const busy = busyHouseId === house.house_id}
            {@const highlighted = highlightedHouseId === house.house_id}
            <tr
              id={`house-row-${house.house_id}`}
              class="transition-colors hover:bg-muted/30 {highlighted
                ? 'bg-emerald-500/10 ring-1 ring-inset ring-emerald-500/40'
                : ''}"
              class:opacity-60={busy}
            >
              <td class="px-5 py-3">
                <p class="font-medium">{house.name}</p>
                <p class="font-mono text-xs text-muted-foreground">
                  #{house.house_id} · {formatSerial(house.house_serial)}
                </p>
              </td>
              <td class="max-w-[14rem] px-4 py-3">
                <p class="truncate font-medium">{house.owner_name ?? '未解析'}</p>
                <p class="truncate text-xs text-muted-foreground">
                  帳號 {house.owner_account_id ?? '—'}
                </p>
                <p class="font-mono text-xs text-muted-foreground">
                  {formatSerial(house.owner_serial)}
                </p>
              </td>
              <td class="whitespace-nowrap px-4 py-3 font-mono text-xs">
                地圖 {house.map_id} ({house.x}, {house.y}, {house.z})
              </td>
              <td class="whitespace-nowrap px-4 py-3">
                <p class="font-mono text-xs">Multi {house.multi_id}</p>
                <p class="text-xs text-muted-foreground">
                  {formatSize(house)} · {formatNumber(house.component_count)} 組件
                </p>
              </td>
              <td class="whitespace-nowrap px-4 py-3">
                <Badge variant={AGING_VARIANTS[house.aging_state]}>
                  {HOUSE_AGING_LABELS[house.aging_state]}
                </Badge>
              </td>
              <td class="whitespace-nowrap px-4 py-3 text-right text-xs">
                <p class="tabular-nums">Lockdown {formatNumber(house.lockdown_count)}</p>
                <p class="tabular-nums text-muted-foreground">
                  Secure {formatNumber(house.secure_count)}
                </p>
              </td>
              <td class="whitespace-nowrap px-5 py-3 text-right">
                <Button
                  variant="destructive"
                  size="sm"
                  disabled={loading || busyHouseId !== null}
                  onclick={() => requestDemolish(house)}
                >
                  強制拆除
                </Button>
              </td>
            </tr>
          {/each}
        {/if}
      </tbody>
    </Table>
  </Card>

  <div class="flex flex-wrap items-center justify-between gap-3">
    <p class="text-xs text-muted-foreground">第 {page} / {totalPages} 頁</p>
    <div class="flex items-center gap-2">
      <Button
        variant="outline"
        size="sm"
        disabled={loading || page <= 1}
        onclick={() => onpagechange?.(page - 1)}
      >
        上一頁
      </Button>
      <Button
        variant="outline"
        size="sm"
        disabled={loading || page >= totalPages}
        onclick={() => onpagechange?.(page + 1)}
      >
        下一頁
      </Button>
    </div>
  </div>
</div>

<Dialog
  open={pendingHouse !== null}
  title="確認強制拆除房屋"
  description={pendingHouse !== null
    ? `房屋「${pendingHouse.name}」（ID #${pendingHouse.house_id}）將被永久移除。`
    : ''}
  size="md"
  onclose={cancelDemolish}
>
  {#if pendingHouse !== null}
    <div class="space-y-4">
      <Alert variant="destructive" title="高風險不可逆操作">
        此操作會刪除房屋的 ECS 實體與 SQLite 紀錄，屋內 Lockdown／Secure
        物件將回收至屋主銀行箱。請確認屋主與房屋 ID 無誤。
      </Alert>

      <dl class="grid grid-cols-2 gap-3 text-sm">
        <div>
          <dt class="text-xs text-muted-foreground">屋主</dt>
          <dd class="mt-1 font-medium">{pendingHouse.owner_name ?? '未解析'}</dd>
        </div>
        <div>
          <dt class="text-xs text-muted-foreground">房屋 ID</dt>
          <dd class="mt-1 font-mono tabular-nums">#{pendingHouse.house_id}</dd>
        </div>
        <div>
          <dt class="text-xs text-muted-foreground">座標</dt>
          <dd class="mt-1 font-mono text-xs">
            地圖 {pendingHouse.map_id} ({pendingHouse.x}, {pendingHouse.y}, {pendingHouse.z})
          </dd>
        </div>
        <div>
          <dt class="text-xs text-muted-foreground">多磚 ID</dt>
          <dd class="mt-1 font-mono">Multi {pendingHouse.multi_id}</dd>
        </div>
      </dl>

      <div class="space-y-2">
        <Label for="house-demolish-confirm">
          請輸入房屋 ID <span class="font-mono">{pendingHouse.house_id}</span> 以確認
        </Label>
        <Input
          id="house-demolish-confirm"
          bind:value={confirmation}
          placeholder={String(pendingHouse.house_id)}
          inputmode="numeric"
          autocomplete="off"
          disabled={submitting}
        />
        {#if confirmation.length > 0 && !confirmationMatches}
          <p class="text-xs text-destructive">輸入的房屋 ID 不相符。</p>
        {/if}
      </div>
    </div>
  {/if}

  {#snippet footer()}
    <Button variant="outline" onclick={cancelDemolish} disabled={submitting}>取消</Button>
    <Button
      variant="destructive"
      onclick={() => void confirmDemolish()}
      disabled={!confirmationMatches || submitting}
      aria-busy={submitting}
    >
      {#if submitting}
        <span
          class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
          aria-hidden="true"
        ></span>
      {/if}
      {submitting ? '拆除中…' : '確認拆除'}
    </Button>
  {/snippet}
</Dialog>
