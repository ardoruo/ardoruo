<script lang="ts">
  import { HOUSE_AGING_LABELS, type HouseAgingState } from '../../api/houses';
  import { housingStore } from '../../stores/housing.svelte';
  import { worldOpsStore } from '../../stores/world_ops.svelte';
  import type {
    CharacterDetail,
    CharacterHouseSummary,
    CharacterSkillLock,
    CharacterSummary,
  } from '../../api/accounts';
  import Badge from '../ui/Badge.svelte';
  import Alert from '../ui/Alert.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Table from '../ui/Table.svelte';

  type TabKey = 'stats' | 'skills' | 'assets' | 'houses';
  type BadgeVariant = 'success' | 'secondary' | 'destructive' | 'outline';

  let {
    open = false,
    character = null,
    detail = null,
    loading = false,
    error = null,
    onclose,
    onretry,
  }: {
    /** 是否顯示抽屜。 */
    open?: boolean;
    /** 目前選取的角色摘要（切換角色時更新）。 */
    character?: CharacterSummary | null;
    /** 已載入的角色詳情。 */
    detail?: CharacterDetail | null;
    /** 是否正在載入角色詳情。 */
    loading?: boolean;
    /** 詳情載入失敗訊息。 */
    error?: string | null;
    /** 關閉抽屜。 */
    onclose?: () => void;
    /** 重新載入目前角色詳情。 */
    onretry?: () => void;
  } = $props();

  const TABS: ReadonlyArray<{ key: TabKey; label: string }> = [
    { key: 'stats', label: '基礎屬性' },
    { key: 'skills', label: '技能' },
    { key: 'assets', label: '背包與銀行' },
    { key: 'houses', label: '名下房屋' },
  ];

  const SKILL_LOCK_LABELS: Readonly<Record<CharacterSkillLock, string>> = {
    up: '上升',
    down: '下降',
    locked: '鎖定',
  };

  const SKILL_LOCK_VARIANTS: Readonly<Record<CharacterSkillLock, BadgeVariant>> = {
    up: 'success',
    down: 'secondary',
    locked: 'outline',
  };

  const AGING_VARIANTS: Readonly<Record<HouseAgingState, BadgeVariant>> = {
    unknown: 'outline',
    active: 'success',
    idle: 'secondary',
    condemned: 'destructive',
  };

  let activeTab = $state<TabKey>('stats');
  let skillsDescending = $state(true);
  let lastCharacterId = $state<number | null>(null);

  const headerName = $derived(character?.name ?? detail?.name ?? '角色詳情');
  const headerOnline = $derived(detail?.online ?? null);
  const headerSerial = $derived(detail?.owner_serial ?? character?.entity_id ?? null);

  const sortedSkills = $derived.by(() => {
    const skills = detail?.skills ?? [];
    return [...skills].sort((left, right) =>
      skillsDescending ? right.value - left.value : left.value - right.value,
    );
  });

  const visibleHouses = $derived(
    (detail?.houses ?? []).filter((house) => !housingStore.isDemolished(house.house_id)),
  );

  const assetGroups = $derived.by(() => {
    if (detail === null) {
      return [];
    }

    return [
      {
        key: 'equipped' as const,
        label: '裝備欄物品',
        gold: 0,
        items: detail.equipped_items,
        empty: '裝備欄目前沒有物品。',
      },
      {
        key: 'backpack' as const,
        label: '背包物品',
        gold: detail.backpack_gold,
        items: detail.backpack_items,
        empty: '背包內目前沒有物品。',
      },
      {
        key: 'bank' as const,
        label: '銀行物品',
        gold: detail.bank_gold,
        items: detail.bank_items,
        empty: '銀行箱內目前沒有物品。',
      },
    ];
  });

  // 切換角色時回到預設分頁，避免沿用上一位角色的檢視狀態。
  $effect(() => {
    const id = character?.entity_id ?? null;
    if (id === lastCharacterId) {
      return;
    }

    lastCharacterId = id;
    activeTab = 'stats';
    skillsDescending = true;
  });

  // 抽屜開啟期間鎖定背景捲動。
  $effect(() => {
    if (!open) {
      return;
    }

    const original = document.body.style.overflow;
    document.body.style.overflow = 'hidden';

    return () => {
      document.body.style.overflow = original;
    };
  });

  function handleKeydown(event: KeyboardEvent): void {
    if (open && event.key === 'Escape') {
      event.preventDefault();
      onclose?.();
    }
  }

  function handleBackdrop(event: MouseEvent): void {
    if (event.target === event.currentTarget) {
      onclose?.();
    }
  }

  function formatNumber(value: number): string {
    return Number.isFinite(value) ? value.toLocaleString('zh-TW') : '—';
  }

  function formatSkill(value: number): string {
    return Number.isFinite(value) ? value.toFixed(1) : '—';
  }

  function formatRatio(current: number, max: number): string {
    return `${formatNumber(current)} / ${formatNumber(max)}`;
  }

  function formatPercent(current: number, max: number): number {
    if (!Number.isFinite(current) || !Number.isFinite(max) || max <= 0) {
      return 0;
    }

    return Math.min(100, Math.max(0, Math.round((current / max) * 100)));
  }

  function formatSerial(serial: number | null | undefined): string {
    if (serial === undefined || serial === null) {
      return '未記錄';
    }

    return `0x${serial.toString(16).toUpperCase().padStart(8, '0')}`;
  }

  function formatHue(hue: number): string {
    return `0x${hue.toString(16).toUpperCase().padStart(4, '0')}`;
  }

  function formatHouseSize(house: CharacterHouseSummary): string {
    return `${formatNumber(house.half_width * 2)} × ${formatNumber(house.half_length * 2)}`;
  }

  function openHouseInManager(house: CharacterHouseSummary): void {
    if (detail === null) {
      return;
    }

    housingStore.openHouse({
      house_id: house.house_id,
      name: house.name,
      owner_serial: detail.owner_serial,
      owner_name: detail.name,
      map_id: house.map_id,
      x: house.x,
      y: house.y,
      z: house.z,
    });
  }

  function traceItemSerial(serial: number | null | undefined): void {
    if (serial === undefined || serial === null) {
      return;
    }

    worldOpsStore.openItem(serial);
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
  <div
    class="fixed inset-0 z-50 flex justify-end bg-background/80 backdrop-blur-sm"
    role="presentation"
    onclick={handleBackdrop}
  >
    <div
      class="relative flex h-full w-full max-w-2xl flex-col border-l border-border bg-card shadow-2xl lg:max-w-3xl"
      role="dialog"
      aria-modal="true"
      aria-label={`角色詳情：${headerName}`}
    >
      <div class="flex items-start justify-between gap-3 border-b border-border p-5">
        <div class="min-w-0 space-y-2">
          <div class="flex flex-wrap items-center gap-2">
            <h2 class="truncate text-lg font-semibold">{headerName}</h2>
            {#if headerOnline !== null}
              <Badge variant={headerOnline ? 'success' : 'secondary'}>
                {headerOnline ? '線上' : '離線'}
              </Badge>
            {/if}
            {#if detail !== null}
              <Badge variant="outline">帳號 {detail.account_name}</Badge>
            {/if}
            {#if character?.deleted}
              <Badge variant="destructive">已刪除</Badge>
            {/if}
          </div>
          <p class="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
            <span>Serial {formatSerial(headerSerial)}</span>
            {#if character !== null}
              <span aria-hidden="true">·</span>
              <span>
                累計遊玩 {formatSkill(character.total_play_time / 3600)} 小時
              </span>
            {/if}
          </p>
        </div>
        <Button
          variant="ghost"
          size="icon"
          aria-label="關閉角色詳情"
          autofocus
          onclick={() => onclose?.()}
        >
          <svg
            class="h-4 w-4"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            aria-hidden="true"
          >
            <path stroke-linecap="round" d="M6 6l12 12M18 6L6 18" />
          </svg>
        </Button>
      </div>

      <div class="flex-1 space-y-4 overflow-y-auto p-5">
        {#if loading}
          <div class="space-y-4" aria-busy="true" aria-live="polite">
            <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
              {#each [0, 1, 2, 3] as index (index)}
                <div class="h-20 animate-pulse rounded-lg bg-muted"></div>
              {/each}
            </div>
            <div class="h-48 animate-pulse rounded-lg bg-muted"></div>
            <span class="sr-only">正在載入角色詳情…</span>
          </div>
        {:else if error !== null}
          <Alert variant="destructive" title="角色詳情載入失敗">
            <p>{error}</p>
            {#if onretry !== undefined}
              <Button variant="outline" size="sm" class="mt-3" onclick={() => onretry?.()}>
                重試
              </Button>
            {/if}
          </Alert>
        {:else if detail === null}
          <Card class="p-5">
            <p class="text-sm text-muted-foreground">此角色暫無可顯示的詳細資料。</p>
          </Card>
        {:else}
          <div
            role="tablist"
            aria-label="角色詳情分頁"
            class="grid grid-cols-2 gap-1 rounded-lg border border-border bg-muted p-1 sm:inline-flex sm:w-auto"
          >
            {#each TABS as tab (tab.key)}
              <Button
                type="button"
                size="sm"
                role="tab"
                aria-selected={activeTab === tab.key}
                variant={activeTab === tab.key ? 'default' : 'ghost'}
                class="w-full sm:w-auto"
                onclick={() => (activeTab = tab.key)}
              >
                {tab.label}
              </Button>
            {/each}
          </div>

          {#if activeTab === 'stats'}
            <div role="tabpanel" aria-label="基礎屬性" class="space-y-4">
              <Card class="p-5">
                <h3 class="text-sm font-semibold">三圍屬性</h3>
                <dl class="mt-3 grid grid-cols-3 gap-3">
                  <div>
                    <dt class="text-xs text-muted-foreground">STR</dt>
                    <dd class="mt-1 text-2xl font-semibold tabular-nums">
                      {formatNumber(detail.stats.strength)}
                    </dd>
                  </div>
                  <div>
                    <dt class="text-xs text-muted-foreground">DEX</dt>
                    <dd class="mt-1 text-2xl font-semibold tabular-nums">
                      {formatNumber(detail.stats.dexterity)}
                    </dd>
                  </div>
                  <div>
                    <dt class="text-xs text-muted-foreground">INT</dt>
                    <dd class="mt-1 text-2xl font-semibold tabular-nums">
                      {formatNumber(detail.stats.intelligence)}
                    </dd>
                  </div>
                </dl>
              </Card>

              <Card class="p-5">
                <h3 class="text-sm font-semibold">生命 / 魔力 / 體力</h3>
                <div class="mt-4 space-y-4">
                  {#each [
                    { label: 'HP', current: detail.stats.hit_points, max: detail.stats.max_hit_points, bar: 'bg-emerald-500' },
                    { label: 'Mana', current: detail.stats.mana, max: detail.stats.max_mana, bar: 'bg-sky-500' },
                    { label: 'Stamina', current: detail.stats.stamina, max: detail.stats.max_stamina, bar: 'bg-amber-500' },
                  ] as vital (vital.label)}
                    <div class="space-y-1.5">
                      <div class="flex items-center justify-between text-xs">
                        <span class="font-medium">{vital.label}</span>
                        <span class="font-mono tabular-nums text-muted-foreground">
                          {formatRatio(vital.current, vital.max)}
                        </span>
                      </div>
                      <div class="h-2 overflow-hidden rounded-full bg-muted">
                        <div
                          class="h-full rounded-full {vital.bar}"
                          style:width={`${formatPercent(vital.current, vital.max)}%`}
                        ></div>
                      </div>
                    </div>
                  {/each}
                </div>
              </Card>

              <Card class="p-5">
                <h3 class="text-sm font-semibold">所在位置</h3>
                <dl class="mt-3 grid grid-cols-2 gap-3 text-sm sm:grid-cols-4">
                  <div>
                    <dt class="text-xs text-muted-foreground">地圖</dt>
                    <dd class="mt-1 font-mono tabular-nums">{detail.location.map_id}</dd>
                  </div>
                  <div>
                    <dt class="text-xs text-muted-foreground">X</dt>
                    <dd class="mt-1 font-mono tabular-nums">{detail.location.x}</dd>
                  </div>
                  <div>
                    <dt class="text-xs text-muted-foreground">Y</dt>
                    <dd class="mt-1 font-mono tabular-nums">{detail.location.y}</dd>
                  </div>
                  <div>
                    <dt class="text-xs text-muted-foreground">Z</dt>
                    <dd class="mt-1 font-mono tabular-nums">{detail.location.z}</dd>
                  </div>
                </dl>
              </Card>
            </div>
          {:else if activeTab === 'skills'}
            <Card class="overflow-hidden">
              <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border p-4">
                <div>
                  <h3 class="text-sm font-semibold">技能列表</h3>
                  <p class="mt-0.5 text-xs text-muted-foreground">
                    {sortedSkills.length.toLocaleString('zh-TW')} 項技能 · 依技能值排序
                  </p>
                </div>
                <Button
                  variant="outline"
                  size="sm"
                  onclick={() => (skillsDescending = !skillsDescending)}
                >
                  {skillsDescending ? '高 → 低' : '低 → 高'}
                </Button>
              </div>

              {#if sortedSkills.length === 0}
                <p class="p-5 text-sm text-muted-foreground">此角色尚未學習任何技能。</p>
              {:else}
                <Table>
                  <thead class="bg-muted/40 text-muted-foreground">
                    <tr>
                      <th class="h-9 px-4 text-left align-middle font-medium">技能</th>
                      <th class="h-9 px-4 text-right align-middle font-medium">數值</th>
                      <th class="h-9 px-4 text-right align-middle font-medium">上限</th>
                      <th class="h-9 px-4 text-right align-middle font-medium">鎖定</th>
                    </tr>
                  </thead>
                  <tbody class="divide-y divide-border">
                    {#each sortedSkills as skill (skill.id)}
                      <tr>
                        <td class="px-4 py-2.5">
                          <div class="flex items-center gap-2">
                            <span class="font-medium">{skill.name}</span>
                            <span class="font-mono text-xs text-muted-foreground">
                              #{skill.id}
                            </span>
                          </div>
                        </td>
                        <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                          {formatSkill(skill.value)}
                        </td>
                        <td class="px-4 py-2.5 text-right font-mono tabular-nums text-muted-foreground">
                          {formatSkill(skill.cap)}
                        </td>
                        <td class="px-4 py-2.5 text-right">
                          <Badge variant={SKILL_LOCK_VARIANTS[skill.lock_state]}>
                            {SKILL_LOCK_LABELS[skill.lock_state]}
                          </Badge>
                        </td>
                      </tr>
                    {/each}
                  </tbody>
                </Table>
              {/if}
            </Card>
          {:else if activeTab === 'assets'}
            <div role="tabpanel" aria-label="背包與銀行資產" class="space-y-4">
              <Card class="border-emerald-500/30 bg-emerald-500/5 p-5">
                <div class="flex flex-wrap items-end justify-between gap-3">
                  <div>
                    <p class="text-xs font-medium uppercase tracking-wide text-emerald-600 dark:text-emerald-400">
                      銀行金幣總額
                    </p>
                    <p class="mt-1 text-3xl font-semibold tabular-nums text-emerald-600 dark:text-emerald-400">
                      {formatNumber(detail.bank_gold)}
                    </p>
                  </div>
                  <dl class="space-y-1 text-right text-sm text-muted-foreground">
                    <div class="flex items-center justify-end gap-2">
                      <dt>背包金幣</dt>
                      <dd class="font-mono tabular-nums text-foreground">
                        {formatNumber(detail.backpack_gold)}
                      </dd>
                    </div>
                    <div class="flex items-center justify-end gap-2">
                      <dt>合計</dt>
                      <dd class="font-mono tabular-nums text-foreground">
                        {formatNumber(detail.total_gold)}
                      </dd>
                    </div>
                  </dl>
                </div>
              </Card>

              {#each assetGroups as group (group.key)}
                <Card class="overflow-hidden">
                  <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border p-4">
                    <div>
                      <h3 class="text-sm font-semibold">{group.label}</h3>
                      <p class="mt-0.5 text-xs text-muted-foreground">
                        {group.items.length.toLocaleString('zh-TW')} 件物品
                      </p>
                    </div>
                    {#if group.key !== 'equipped'}
                      <Badge variant="outline">{formatNumber(group.gold)} 金幣</Badge>
                    {/if}
                  </div>

                  {#if group.items.length === 0}
                    <p class="p-5 text-sm text-muted-foreground">{group.empty}</p>
                  {:else}
                    <Table>
                      <thead class="bg-muted/40 text-muted-foreground">
                        <tr>
                          <th class="h-9 px-4 text-left align-middle font-medium">Serial</th>
                          <th class="h-9 px-4 text-left align-middle font-medium">名稱</th>
                          <th class="h-9 px-4 text-right align-middle font-medium">數量</th>
                          <th class="h-9 px-4 text-right align-middle font-medium">Hue</th>
                          <th class="h-9 px-4 text-right align-middle font-medium">價值</th>
                        </tr>
                      </thead>
                      <tbody class="divide-y divide-border">
                        {#each group.items as item, index (`${group.key}-${item.serial ?? item.item_id}-${index}`)}
                          <tr>
                            <td class="whitespace-nowrap px-4 py-2.5 font-mono text-xs">
                              {#if item.serial !== undefined && item.serial !== null}
                                <button
                                  type="button"
                                  class="text-primary underline-offset-2 hover:underline"
                                  title="在世界運維追蹤此 Serial"
                                  onclick={() => traceItemSerial(item.serial)}
                                >
                                  {formatSerial(item.serial)}
                                </button>
                              {:else}
                                {formatSerial(item.serial)}
                              {/if}
                            </td>
                            <td class="px-4 py-2.5">{item.name}</td>
                            <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                              {formatNumber(item.amount)}
                            </td>
                            <td class="px-4 py-2.5 text-right font-mono text-xs text-muted-foreground">
                              {formatHue(item.hue)}
                            </td>
                            <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                              {formatNumber(item.value)}
                            </td>
                          </tr>
                        {/each}
                      </tbody>
                    </Table>
                  {/if}
                </Card>
              {/each}
            </div>
          {:else}
            <Card class="overflow-hidden">
              <div class="flex flex-wrap items-center justify-between gap-2 border-b border-border p-4">
                <div>
                  <h3 class="text-sm font-semibold">名下房屋</h3>
                  <p class="mt-0.5 text-xs text-muted-foreground">
                    {visibleHouses.length.toLocaleString('zh-TW')} 棟房產
                  </p>
                </div>
              </div>

              {#if visibleHouses.length === 0}
                <p class="p-5 text-sm text-muted-foreground">此角色目前沒有登記房屋。</p>
              {:else}
                <Table>
                  <thead class="bg-muted/40 text-muted-foreground">
                    <tr>
                      <th class="h-9 px-4 text-left align-middle font-medium">名稱</th>
                      <th class="h-9 whitespace-nowrap px-4 text-left align-middle font-medium">座標</th>
                      <th class="h-9 whitespace-nowrap px-4 text-right align-middle font-medium">類型</th>
                      <th class="h-9 whitespace-nowrap px-4 text-left align-middle font-medium">老化狀態</th>
                      <th class="h-9 whitespace-nowrap px-4 text-right align-middle font-medium">Lockdown</th>
                      <th class="h-9 whitespace-nowrap px-4 text-right align-middle font-medium">Secure</th>
                      <th class="h-9 whitespace-nowrap px-4 text-right align-middle font-medium">操作</th>
                    </tr>
                  </thead>
                  <tbody class="divide-y divide-border">
                    {#each visibleHouses as house (house.house_id)}
                      <tr>
                        <td class="px-4 py-2.5">
                          <p class="font-medium">{house.name}</p>
                          <p class="font-mono text-xs text-muted-foreground">
                            {formatSerial(house.house_serial)}
                          </p>
                        </td>
                        <td class="whitespace-nowrap px-4 py-2.5 font-mono text-xs">
                          地圖 {house.map_id} ({house.x}, {house.y}, {house.z})
                        </td>
                        <td class="whitespace-nowrap px-4 py-2.5 text-right">
                          <p class="font-mono text-xs">Multi {house.multi_id}</p>
                          <p class="text-xs text-muted-foreground">{formatHouseSize(house)}</p>
                        </td>
                        <td class="whitespace-nowrap px-4 py-2.5">
                          <Badge variant={AGING_VARIANTS[house.aging_state]}>
                            {HOUSE_AGING_LABELS[house.aging_state]}
                          </Badge>
                        </td>
                        <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                          {formatNumber(house.lockdown_count)}
                        </td>
                        <td class="px-4 py-2.5 text-right font-mono tabular-nums">
                          {formatNumber(house.secure_count)}
                        </td>
                        <td class="whitespace-nowrap px-4 py-2.5 text-right">
                          <Button
                            variant="outline"
                            size="sm"
                            aria-label={`在房屋管理頁定位「${house.name}」（#${house.house_id}）`}
                            onclick={() => openHouseInManager(house)}
                          >
                            前往管理
                          </Button>
                        </td>
                      </tr>
                    {/each}
                  </tbody>
                </Table>
              {/if}
            </Card>
          {/if}
        {/if}
      </div>
    </div>
  </div>
{/if}
