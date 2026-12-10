<script lang="ts">
  import { onDestroy } from 'svelte';

  import { ApiError } from '../lib/api/client';
  import {
    DEFAULT_HOUSE_PAGE_SIZE,
    MAX_HOUSE_PAGE_SIZE,
    demolishHouse,
    listHouses,
    type AdminHouseSummary,
    type HouseAgingState,
  } from '../lib/api/houses';
  import HouseTable from '../lib/components/houses/HouseTable.svelte';
  import Alert from '../lib/components/ui/Alert.svelte';
  import Button from '../lib/components/ui/Button.svelte';
  import { housingStore, type HousingFocus } from '../lib/stores/housing.svelte';

  const SEARCH_DEBOUNCE_MS = 300;
  const PAGE_SIZE = DEFAULT_HOUSE_PAGE_SIZE;

  type Notice = {
    variant: 'success' | 'warning' | 'destructive';
    message: string;
  };

  let owner = $state('');
  let mapFilter = $state('all');
  let agingFilter = $state('all');
  let page = $state(1);
  let pageSize = $state(PAGE_SIZE);
  let houses = $state<AdminHouseSummary[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let busyHouseId = $state<number | null>(null);
  let notice = $state<Notice | null>(null);

  let focusedHouse = $state<HousingFocus | null>(null);
  let highlightedHouseId = $state<number | null>(null);
  let lastFocusToken = 0;

  let requestController: AbortController | null = null;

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

  function abortActiveLoad(): void {
    requestController?.abort();
    requestController = null;
  }

  async function loadHouses(
    keyword: string,
    mapValue: string,
    agingValue: string,
    targetPage: number,
    size: number,
  ): Promise<void> {
    abortActiveLoad();
    const controller = new AbortController();
    requestController = controller;
    loading = true;
    loadError = null;

    try {
      const result = await listHouses(
        {
          owner: keyword.trim(),
          map: mapValue === 'all' ? undefined : mapValue,
          aging: agingValue === 'all' ? undefined : (agingValue as HouseAgingState),
          page: targetPage,
          page_size: size,
        },
        controller.signal,
      );

      if (controller.signal.aborted) {
        return;
      }

      houses = result.houses;
      total = result.total;
    } catch (error) {
      if (controller.signal.aborted) {
        return;
      }

      loadError = describeError(error);
    } finally {
      if (!controller.signal.aborted) {
        loading = false;
      }
    }
  }

  // 從角色詳情抽屜跳轉時，套用屋主篩選、放大每頁筆數並高亮目標房屋。
  $effect(() => {
    const focus = housingStore.focusHouse;
    const token = housingStore.focusToken;

    if (focus === null || token === lastFocusToken) {
      return;
    }

    lastFocusToken = token;
    focusedHouse = focus;
    highlightedHouseId = focus.house_id;
    owner = String(focus.owner_serial);
    mapFilter = 'all';
    agingFilter = 'all';
    page = 1;
    pageSize = MAX_HOUSE_PAGE_SIZE;
    housingStore.clearFocus();
  });

  // 屋主關鍵字 debounce 300ms；地圖／老化狀態／頁碼變更立即查詢。
  $effect(() => {
    const keyword = owner;
    const mapValue = mapFilter;
    const agingValue = agingFilter;
    const targetPage = page;
    const targetPageSize = pageSize;
    const delay = keyword.trim().length > 0 ? SEARCH_DEBOUNCE_MS : 0;

    const timer = setTimeout(() => {
      void loadHouses(keyword, mapValue, agingValue, targetPage, targetPageSize);
    }, delay);

    return () => {
      clearTimeout(timer);
      abortActiveLoad();
    };
  });

  onDestroy(abortActiveLoad);

  function resetFocusHighlight(): void {
    if (focusedHouse === null && highlightedHouseId === null) {
      return;
    }

    focusedHouse = null;
    highlightedHouseId = null;
    pageSize = PAGE_SIZE;
  }

  function clearFocus(): void {
    housingStore.clearFocus();
    focusedHouse = null;
    highlightedHouseId = null;
    pageSize = PAGE_SIZE;
    owner = '';
    mapFilter = 'all';
    agingFilter = 'all';
    page = 1;
  }

  function handleOwnerChange(value: string): void {
    resetFocusHighlight();
    owner = value;
    if (page !== 1) {
      page = 1;
    }
  }

  function handleMapChange(value: string): void {
    resetFocusHighlight();
    mapFilter = value;
    if (page !== 1) {
      page = 1;
    }
  }

  function handleAgingChange(value: string): void {
    resetFocusHighlight();
    agingFilter = value;
    if (page !== 1) {
      page = 1;
    }
  }

  function handlePageChange(next: number): void {
    resetFocusHighlight();
    page = Math.max(1, next);
  }

  function refresh(): void {
    void loadHouses(owner, mapFilter, agingFilter, page, pageSize);
  }

  async function handleDemolish(house: AdminHouseSummary): Promise<void> {
    if (busyHouseId !== null) {
      return;
    }

    busyHouseId = house.house_id;
    notice = null;

    try {
      const result = await demolishHouse(house.house_id, { refund_to_bank: true });
      housingStore.markDemolished(result.house_id);

      if (focusedHouse?.house_id === result.house_id) {
        focusedHouse = null;
        highlightedHouseId = null;
      }

      const destination = result.refunded_to_bank ? '屋主銀行箱' : '安全回收箱';
      notice = {
        variant: 'success',
        message:
          `已拆除房屋「${house.name}」（#${house.house_id}）：移除 ${result.removed_entities} 個實體，` +
          `回收 ${result.recovered_items} 件物品與 ${result.recovered_containers} 個容器，已存入${destination}。`,
      };

      if (houses.length <= 1 && page > 1) {
        page = page - 1;
      } else {
        await loadHouses(owner, mapFilter, agingFilter, page, pageSize);
      }
    } catch (error) {
      notice = { variant: 'destructive', message: `拆除失敗：${describeError(error)}` };
    } finally {
      busyHouseId = null;
    }
  }
</script>

<section class="space-y-6" aria-label="房屋管理">
  {#if focusedHouse !== null}
    <Alert variant="info">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span>
          已定位房屋「{focusedHouse.name}」（#{focusedHouse.house_id}）· 屋主
          {focusedHouse.owner_name} · 地圖 {focusedHouse.map_id}
          ({focusedHouse.x}, {focusedHouse.y}, {focusedHouse.z})
        </span>
        <Button variant="ghost" size="sm" onclick={clearFocus}>清除定位</Button>
      </div>
    </Alert>
  {/if}

  {#if notice !== null}
    <Alert variant={notice.variant}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span>{notice.message}</span>
        <Button variant="ghost" size="sm" onclick={() => (notice = null)}>關閉</Button>
      </div>
    </Alert>
  {/if}

  <HouseTable
    {houses}
    {loading}
    error={loadError}
    {busyHouseId}
    owner={owner}
    map={mapFilter}
    aging={agingFilter}
    {total}
    {page}
    {pageSize}
    {highlightedHouseId}
    onownerchange={handleOwnerChange}
    onmapchange={handleMapChange}
    onagingchange={handleAgingChange}
    onpagechange={handlePageChange}
    onretry={refresh}
    ondemolish={handleDemolish}
  />
</section>
