<script lang="ts">
  import { onDestroy, onMount } from 'svelte';

  import { ApiError } from '../../api/client';
  import {
    forceRespawnSpawner,
    getSpawnerSummary,
    listSpawners,
    SPAWNER_CATEGORY_LABELS,
    truncateDisplayName,
    type SpawnerCategory,
    type SpawnerCategoryCounts,
    type SpawnerCategoryFilter,
    type SpawnerFacetSummary,
    type SpawnerHierarchySummary,
    type SpawnerSnapshot,
  } from '../../api/world_ops';
  import Alert from '../ui/Alert.svelte';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Input from '../ui/Input.svelte';
  import Select from '../ui/Select.svelte';
  import Table from '../ui/Table.svelte';

  type Notice = { variant: 'success' | 'destructive'; message: string };

  const SEARCH_DEBOUNCE_MS = 300;
  const PAGE_SIZE = 30;
  const MAX_NAME_CHARS = 30;

  const FACET_LABELS: Readonly<Record<number, string>> = {
    0: 'Felucca',
    1: 'Trammel',
    2: 'Ilshenar',
    3: 'Malas',
    4: 'Tokuno Islands',
    5: 'Ter Mur',
  };

  const CATEGORY_TABS: ReadonlyArray<{ key: SpawnerCategoryFilter; label: string }> = [
    { key: 'all', label: '全部' },
    { key: 'npc', label: 'NPC' },
    { key: 'monster', label: '怪物' },
    { key: 'animal', label: '動物' },
  ];

  const EMPTY_COUNTS: SpawnerCategoryCounts = {
    total: 0,
    npc: 0,
    monster: 0,
    animal: 0,
  };

  let summary = $state<SpawnerHierarchySummary | null>(null);
  let summaryLoading = $state(true);
  let summaryError = $state<string | null>(null);

  let spawners = $state<SpawnerSnapshot[]>([]);
  let total = $state(0);
  let page = $state(1);
  let totalPages = $state(1);
  let loading = $state(true);
  let error = $state<string | null>(null);

  let keyword = $state('');
  let mapFilter = $state('all');
  let regionFilter = $state('all');
  let categoryFilter = $state<SpawnerCategoryFilter>('all');

  let busyId = $state<string | null>(null);
  let notice = $state<Notice | null>(null);
  let receivedAt = $state(Date.now());
  let nowTick = $state(Date.now());

  let summaryController: AbortController | null = null;
  let requestController: AbortController | null = null;

  function facetDisplayName(mapId: number, fallback?: string): string {
    return FACET_LABELS[mapId] ?? fallback ?? `地圖 ${mapId}`;
  }

  function categoryBadgeVariant(
    category: SpawnerCategory,
  ): 'default' | 'destructive' | 'success' {
    switch (category) {
      case 'npc':
        return 'default';
      case 'monster':
        return 'destructive';
      case 'animal':
        return 'success';
    }
  }

  function countForCategory(counts: SpawnerCategoryCounts, key: SpawnerCategoryFilter): number {
    switch (key) {
      case 'all':
        return counts.total;
      case 'npc':
        return counts.npc;
      case 'monster':
        return counts.monster;
      case 'animal':
        return counts.animal;
    }
  }

  let selectedFacetSummary = $derived.by<SpawnerFacetSummary | null>(() => {
    if (summary === null || mapFilter === 'all') {
      return null;
    }
    const targetMap = Number(mapFilter);
    return summary.facets.find((facet) => facet.map_id === targetMap) ?? null;
  });

  let activeScopeCounts = $derived.by<SpawnerCategoryCounts>(() => {
    if (summary === null) {
      return EMPTY_COUNTS;
    }
    if (selectedFacetSummary === null) {
      return summary.counts;
    }
    if (regionFilter === 'all') {
      return selectedFacetSummary.counts;
    }
    const matchedRegion = selectedFacetSummary.regions.find(
      (region) => region.region_id === regionFilter,
    );
    return matchedRegion?.counts ?? selectedFacetSummary.counts;
  });

  let facetOptions = $derived.by<ReadonlyArray<{ value: string; label: string }>>(() => {
    const facetsById = new Map<number, SpawnerFacetSummary>();
    for (const facet of summary?.facets ?? []) {
      facetsById.set(facet.map_id, facet);
    }

    const totalCount = summary?.counts.total ?? 0;
    const options: Array<{ value: string; label: string }> = [
      {
        value: 'all',
        label:
          summary === null ? '全部位面' : `全部位面（${totalCount.toLocaleString('zh-TW')}）`,
      },
    ];

    for (let mapId = 0; mapId <= 5; mapId += 1) {
      const facet = facetsById.get(mapId);
      const count = facet?.counts.total ?? 0;
      const name = facetDisplayName(mapId, facet?.facet_name);
      options.push({
        value: String(mapId),
        label: summary === null ? name : `${name}（${count.toLocaleString('zh-TW')}）`,
      });
    }

    for (const facet of facetsById.values()) {
      if (facet.map_id > 5) {
        options.push({
          value: String(facet.map_id),
          label: `${facetDisplayName(facet.map_id, facet.facet_name)}（${facet.counts.total.toLocaleString('zh-TW')}）`,
        });
      }
    }

    return options;
  });

  let regionOptions = $derived.by<ReadonlyArray<{ value: string; label: string }>>(() => {
    if (selectedFacetSummary === null) {
      return [{ value: 'all', label: '請先選擇位面' }];
    }
    return [
      {
        value: 'all',
        label: `全部區域（${selectedFacetSummary.counts.total.toLocaleString('zh-TW')}）`,
      },
      ...selectedFacetSummary.regions.map((region) => ({
        value: region.region_id,
        label: `${region.region_name}（${region.counts.total.toLocaleString('zh-TW')}）`,
      })),
    ];
  });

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

  function abortActiveSummary(): void {
    summaryController?.abort();
    summaryController = null;
  }

  function abortActiveLoad(): void {
    requestController?.abort();
    requestController = null;
  }

  async function loadSummary(autoSelectFacet: boolean): Promise<void> {
    abortActiveSummary();
    const controller = new AbortController();
    summaryController = controller;
    summaryLoading = true;
    summaryError = null;

    try {
      const result = await getSpawnerSummary(controller.signal);
      if (controller.signal.aborted) {
        return;
      }
      summary = result;
      if (autoSelectFacet && mapFilter === 'all' && result.facets.length > 0) {
        const firstNonEmpty =
          result.facets.find((facet) => facet.counts.total > 0) ?? result.facets[0];
        mapFilter = String(firstNonEmpty.map_id);
        regionFilter = 'all';
        page = 1;
      }
    } catch (err) {
      if (controller.signal.aborted) {
        return;
      }
      summaryError = describeError(err);
    } finally {
      if (!controller.signal.aborted) {
        summaryLoading = false;
      }
    }
  }

  async function loadList(
    search: string,
    mapValue: string,
    regionValue: string,
    categoryValue: SpawnerCategoryFilter,
    pageValue: number,
  ): Promise<void> {
    abortActiveLoad();
    const controller = new AbortController();
    requestController = controller;
    loading = true;
    error = null;

    try {
      const result = await listSpawners(
        {
          keyword: search.trim(),
          map: mapValue === 'all' ? undefined : mapValue,
          region: mapValue !== 'all' && regionValue !== 'all' ? regionValue : undefined,
          category: categoryValue,
          page: pageValue,
          page_size: PAGE_SIZE,
        },
        controller.signal,
      );
      if (controller.signal.aborted) {
        return;
      }
      spawners = result.spawners;
      total = result.total;
      page = result.page;
      totalPages = result.total_pages;
      receivedAt = Date.now();
    } catch (loadError) {
      if (controller.signal.aborted) {
        return;
      }
      error = describeError(loadError);
    } finally {
      if (!controller.signal.aborted) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const search = keyword;
    const mapValue = mapFilter;
    const regionValue = regionFilter;
    const categoryValue = categoryFilter;
    const pageValue = page;
    const delay = search.trim().length > 0 ? SEARCH_DEBOUNCE_MS : 0;

    const timer = setTimeout(() => {
      void loadList(search, mapValue, regionValue, categoryValue, pageValue);
    }, delay);

    return () => {
      clearTimeout(timer);
      abortActiveLoad();
    };
  });

  onMount(() => {
    void loadSummary(true);
    const timer = setInterval(() => {
      nowTick = Date.now();
    }, 1000);
    return () => {
      clearInterval(timer);
      abortActiveSummary();
    };
  });

  onDestroy(() => {
    abortActiveSummary();
    abortActiveLoad();
  });

  function refresh(): void {
    void loadSummary(false);
    void loadList(keyword, mapFilter, regionFilter, categoryFilter, page);
  }

  function handleMapChange(nextMap: string): void {
    mapFilter = nextMap;
    regionFilter = 'all';
    page = 1;
  }

  function handleRegionChange(nextRegion: string): void {
    regionFilter = nextRegion;
    page = 1;
  }

  function handleCategoryChange(nextCategory: SpawnerCategoryFilter): void {
    categoryFilter = nextCategory;
    page = 1;
  }

  function handleKeywordInput(nextKeyword: string): void {
    keyword = nextKeyword;
    page = 1;
  }

  function resetFilters(): void {
    keyword = '';
    mapFilter = 'all';
    regionFilter = 'all';
    categoryFilter = 'all';
    page = 1;
  }

  function goToPage(nextPage: number): void {
    const bounded = Math.max(1, Math.min(totalPages, nextPage));
    if (bounded !== page) {
      page = bounded;
    }
  }

  function remainingMs(spawner: SpawnerSnapshot): number | null {
    if (spawner.next_respawn_ms === null) {
      return null;
    }
    const elapsed = Math.max(0, nowTick - receivedAt);
    return Math.max(0, spawner.next_respawn_ms - elapsed);
  }

  function formatCountdown(millis: number | null): string {
    if (millis === null) {
      return '—';
    }
    const seconds = Math.ceil(millis / 1000);
    const minutes = Math.floor(seconds / 60);
    const rest = seconds % 60;
    return minutes > 0 ? `${minutes} 分 ${rest} 秒` : `${rest} 秒`;
  }

  async function handleRespawn(spawner: SpawnerSnapshot): Promise<void> {
    if (busyId !== null) {
      return;
    }
    busyId = spawner.spawn_id;
    notice = null;

    try {
      const result = await forceRespawnSpawner(spawner.spawn_id);
      notice = {
        variant: 'success',
        message:
          `已強制重生「${result.spawn_id}」：排程 ${result.scheduled.toLocaleString('zh-TW')} 個槽位，` +
          `目前存活 ${result.live_count.toLocaleString('zh-TW')} / ${result.max_count.toLocaleString('zh-TW')}。`,
      };
      await loadList(keyword, mapFilter, regionFilter, categoryFilter, page);
    } catch (respawnError) {
      notice = { variant: 'destructive', message: `重生失敗：${describeError(respawnError)}` };
    } finally {
      busyId = null;
    }
  }
</script>

<div class="space-y-4">
  <!-- 逐級篩選列：第一級位面 -> 第二級區域 -> 關鍵字 -->
  <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-[13rem_15rem_minmax(12rem,1fr)_auto]">
    <Select
      aria-label="第一級篩選：依位面選擇"
      value={mapFilter}
      options={facetOptions}
      onchange={(event) => handleMapChange(event.currentTarget.value)}
    />

    <Select
      aria-label="第二級篩選：依城鎮／地下城／區域選擇"
      value={regionFilter}
      options={regionOptions}
      disabled={mapFilter === 'all' || summaryLoading}
      onchange={(event) => handleRegionChange(event.currentTarget.value)}
    />

    <div class="relative">
      <span
        class="pointer-events-none absolute inset-y-0 left-3 flex items-center text-muted-foreground"
        aria-hidden="true"
      >
        <svg class="h-4 w-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8">
          <path stroke-linecap="round" d="M21 21l-4.35-4.35M11 18a7 7 0 100-14 7 7 0 000 14z" />
        </svg>
      </span>
      <Input
        type="search"
        class="pl-9"
        placeholder="搜尋刷怪點 ID、區域名稱或生物條目…"
        aria-label="搜尋刷怪點"
        value={keyword}
        oninput={(event) => handleKeywordInput(event.currentTarget.value)}
      />
    </div>

    <Button variant="outline" size="sm" class="h-9" onclick={resetFilters}>清除篩選</Button>
  </div>

  <!-- 類別篩選切換（全部 / NPC / 怪物 / 動物） -->
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div
      class="inline-flex flex-wrap gap-1 rounded-lg border border-border bg-muted/30 p-1"
      role="group"
      aria-label="依類別篩選刷怪點"
    >
      {#each CATEGORY_TABS as tab (tab.key)}
        {@const active = categoryFilter === tab.key}
        {@const count = countForCategory(activeScopeCounts, tab.key)}
        <button
          type="button"
          aria-pressed={active}
          class="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium transition-colors {active
            ? 'bg-background text-foreground shadow-sm'
            : 'text-muted-foreground hover:bg-background/60 hover:text-foreground'}"
          onclick={() => handleCategoryChange(tab.key)}
        >
          <span>{tab.label}</span>
          <span class="font-mono text-[11px] tabular-nums text-muted-foreground">
            {count.toLocaleString('zh-TW')}
          </span>
        </button>
      {/each}
    </div>

    <div class="flex items-center gap-3">
      <p class="text-xs text-muted-foreground" aria-live="polite">
        共 {total.toLocaleString('zh-TW')} 個刷怪點（第 {page} / {totalPages} 頁）
      </p>
      <Button variant="outline" size="sm" onclick={refresh} disabled={loading || summaryLoading}>
        重新整理
      </Button>
    </div>
  </div>

  {#if summaryError !== null}
    <ApiErrorBanner
      message={summaryError}
      title="位面與區域統計載入失敗"
      compact
      onretry={() => void loadSummary(false)}
    />
  {/if}

  {#if notice !== null}
    <Alert variant={notice.variant}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span>{notice.message}</span>
        <Button variant="ghost" size="sm" onclick={() => (notice = null)}>關閉</Button>
      </div>
    </Alert>
  {/if}

  {#if error !== null}
    <ApiErrorBanner message={error} title="刷怪點清單載入失敗" compact onretry={refresh} />
  {/if}

  <Card class="overflow-visible">
    <Table>
      <thead class="border-b border-border bg-muted/40 text-muted-foreground">
        <tr>
          <th class="h-10 px-5 text-left align-middle font-medium">刷怪點</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">類別</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">位面／區域／座標</th>
          <th class="h-10 px-4 text-left align-middle font-medium">生成條目</th>
          <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">存活／上限</th>
          <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">下次重生</th>
          <th class="h-10 whitespace-nowrap px-5 text-right align-middle font-medium">操作</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-border">
        {#if loading && spawners.length === 0}
          {#each [0, 1, 2] as row (row)}
            <tr>
              <td class="px-5 py-4" colspan="7">
                <div class="h-4 w-full max-w-md animate-pulse rounded bg-muted"></div>
              </td>
            </tr>
          {/each}
        {:else if spawners.length === 0}
          <tr>
            <td class="p-0" colspan="7">
              <EmptyState
                compact
                title={keyword.trim().length > 0 ||
                mapFilter !== 'all' ||
                regionFilter !== 'all' ||
                categoryFilter !== 'all'
                  ? '找不到符合篩選條件的刷怪點'
                  : '尚無刷怪點'}
                description={keyword.trim().length > 0 ||
                mapFilter !== 'all' ||
                regionFilter !== 'all' ||
                categoryFilter !== 'all'
                  ? '請調整位面、區域、類別或關鍵字條件。'
                  : '目前世界未載入任何刷怪點設定。'}
              />
            </td>
          </tr>
        {:else}
          {#each spawners as spawner (spawner.spawn_id)}
            {@const busy = busyId === spawner.spawn_id}
            {@const remaining = remainingMs(spawner)}
            {@const displayName = truncateDisplayName(spawner.spawn_id, MAX_NAME_CHARS)}
            {@const rawEntries = spawner.entry_names.length > 0 ? spawner.entry_names.join('、') : '—'}
            {@const displayEntries = truncateDisplayName(rawEntries, MAX_NAME_CHARS)}
            <tr class="transition-colors hover:bg-muted/30" class:opacity-60={busy}>
              <td class="px-5 py-3">
                <div class="group/tooltip relative inline-block max-w-full">
                  <button
                    type="button"
                    class="inline-block cursor-help text-left font-mono text-xs font-medium focus:outline-none focus:underline"
                    title={spawner.spawn_id}
                    aria-label={`刷怪點全名：${spawner.spawn_id}`}
                  >
                    {displayName.text}
                  </button>
                  {#if displayName.truncated}
                    <div
                      role="tooltip"
                      class="pointer-events-none absolute left-0 top-full z-50 mt-1 hidden w-max max-w-sm break-all rounded-md border border-border bg-popover px-2.5 py-1.5 font-mono text-xs text-popover-foreground shadow-md group-hover/tooltip:block group-focus-within/tooltip:block"
                    >
                      {spawner.spawn_id}
                    </div>
                  {/if}
                </div>
                <p class="text-xs text-muted-foreground">
                  延遲 {spawner.min_delay_s}–{spawner.max_delay_s} 秒
                </p>
              </td>
              <td class="whitespace-nowrap px-4 py-3">
                <Badge variant={categoryBadgeVariant(spawner.category)}>
                  {SPAWNER_CATEGORY_LABELS[spawner.category]}
                </Badge>
              </td>
              <td class="whitespace-nowrap px-4 py-3 text-xs">
                <p class="font-medium text-foreground">
                  {facetDisplayName(spawner.map_id)} · {spawner.region_name}
                </p>
                <p class="font-mono text-muted-foreground">
                  ({spawner.x}, {spawner.y}, {spawner.z})
                </p>
              </td>
              <td class="px-4 py-3">
                <div class="group/tooltip relative inline-block max-w-full">
                  <span
                    class="inline-block text-xs {displayEntries.truncated ? 'cursor-help' : ''}"
                    title={rawEntries}
                  >
                    {displayEntries.text}
                  </span>
                  {#if displayEntries.truncated}
                    <div
                      role="tooltip"
                      class="pointer-events-none absolute left-0 top-full z-50 mt-1 hidden w-max max-w-sm break-words rounded-md border border-border bg-popover px-2.5 py-1.5 text-xs text-popover-foreground shadow-md group-hover/tooltip:block"
                    >
                      {rawEntries}
                    </div>
                  {/if}
                </div>
              </td>
              <td class="whitespace-nowrap px-4 py-3 text-right">
                <p class="font-mono tabular-nums">
                  {spawner.live_count.toLocaleString('zh-TW')} / {spawner.max_count.toLocaleString('zh-TW')}
                </p>
                {#if spawner.pending_respawn > 0}
                  <p class="text-xs text-muted-foreground">
                    缺額 {spawner.pending_respawn.toLocaleString('zh-TW')}
                  </p>
                {:else}
                  <Badge variant="success">已滿</Badge>
                {/if}
              </td>
              <td class="whitespace-nowrap px-4 py-3 text-right font-mono text-xs tabular-nums">
                {formatCountdown(remaining)}
              </td>
              <td class="whitespace-nowrap px-5 py-3 text-right">
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={loading || busyId !== null}
                  onclick={() => void handleRespawn(spawner)}
                >
                  {busy ? '重生中…' : '一鍵重生'}
                </Button>
              </td>
            </tr>
          {/each}
        {/if}
      </tbody>
    </Table>
  </Card>

  {#if totalPages > 1}
    <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
      <span>
        顯示第 {((page - 1) * PAGE_SIZE + 1).toLocaleString('zh-TW')}–{Math.min(
          page * PAGE_SIZE,
          total,
        ).toLocaleString('zh-TW')} 筆，共 {total.toLocaleString('zh-TW')} 筆
      </span>
      <div class="flex items-center gap-2">
        <Button
          variant="outline"
          size="sm"
          disabled={loading || page <= 1}
          onclick={() => goToPage(page - 1)}
        >
          上一頁
        </Button>
        <span class="font-mono tabular-nums">
          {page} / {totalPages}
        </span>
        <Button
          variant="outline"
          size="sm"
          disabled={loading || page >= totalPages}
          onclick={() => goToPage(page + 1)}
        >
          下一頁
        </Button>
      </div>
    </div>
  {/if}
</div>
