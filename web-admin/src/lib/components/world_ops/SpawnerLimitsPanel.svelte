<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';

  import { ApiError } from '../../api/client';
  import {
    getSpawnerLimits,
    getSpawnerSummary,
    reloadSpawnerLimits,
    SPAWN_LIMIT_CATEGORIES,
    updateSpawnerLimits,
    type CategoryLimitOverride,
    type CategoryLimitRule,
    type ScopeLimitOverrideSet,
    type SpawnerDensityConfig,
    type SpawnerFacetSummary,
    type SpawnerHierarchySummary,
    type SpawnLimitCategoryKey,
  } from '../../api/world_ops';
  import Alert from '../ui/Alert.svelte';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Input from '../ui/Input.svelte';
  import Select from '../ui/Select.svelte';

  type ScopeMode = 'global' | 'facet' | 'region';
  type Notice = { variant: 'success' | 'destructive'; message: string };
  type FieldKey = keyof CategoryLimitRule;

  const FACET_LABELS: Readonly<Record<number, string>> = {
    0: 'Felucca (Map 0)',
    1: 'Trammel (Map 1)',
    2: 'Ilshenar (Map 2)',
    3: 'Malas (Map 3)',
    4: 'Tokuno Islands (Map 4)',
    5: 'Ter Mur (Map 5)',
  };

  const FIELD_KEYS: ReadonlyArray<FieldKey> = [
    'max_per_spawner',
    'local_species_cap',
    'local_radius',
  ];

  const LIMITS_RANGE: Readonly<Record<FieldKey, { min: number; max: number; label: string }>> = {
    max_per_spawner: { min: 1, max: 100, label: '單點上限' },
    local_species_cap: { min: 0, max: 200, label: '局部同種上限' },
    local_radius: { min: 0, max: 512, label: '局部檢查半徑（格）' },
  };

  let config = $state<SpawnerDensityConfig | null>(null);
  let summary = $state<SpawnerHierarchySummary | null>(null);
  let loading = $state(true);
  let summaryLoading = $state(false);
  let saving = $state(false);
  let reloading = $state(false);
  let error = $state<string | null>(null);
  let summaryError = $state<string | null>(null);
  let validationError = $state<string | null>(null);
  let notice = $state<Notice | null>(null);

  let scopeMode = $state<ScopeMode>('global');
  let selectedMapId = $state('1');
  let selectedRegionId = $state('wilderness');
  let pruneExcess = $state(false);

  let loadController: AbortController | null = null;
  let summaryController: AbortController | null = null;
  let actionController: AbortController | null = null;
  let destroyed = false;

  function formatApiError(err: unknown, fallback: string): string {
    if (err instanceof ApiError) {
      const payload = err.details;
      const detailText =
        payload !== null &&
        typeof payload === 'object' &&
        'details' in payload &&
        typeof (payload as Record<string, unknown>).details === 'string'
          ? ((payload as Record<string, unknown>).details as string).trim()
          : '';
      if (detailText.length > 0 && !err.message.includes(detailText)) {
        return `${err.message}（${detailText}）`;
      }
      return err.message;
    }
    return fallback;
  }

  function setErrorStable(next: string | null) {
    if (error !== next) {
      error = next;
    }
  }

  function setSummaryErrorStable(next: string | null) {
    if (summaryError !== next) {
      summaryError = next;
    }
  }

  function setNoticeStable(next: Notice | null) {
    if (
      notice?.variant === next?.variant &&
      notice?.message === next?.message
    ) {
      return;
    }
    notice = next;
  }

  function facetLabel(mapId: number): string {
    return FACET_LABELS[mapId] ?? `Map ${mapId}`;
  }

  function regionKey(mapId: string, regionId: string): string {
    return `${mapId}:${regionId}`;
  }

  function hasAnyOverride(set: ScopeLimitOverrideSet | undefined): boolean {
    if (!set) return false;
    return SPAWN_LIMIT_CATEGORIES.some(({ key }) => {
      const ov = set[key];
      return (
        ov !== undefined &&
        (ov.max_per_spawner !== undefined ||
          ov.local_species_cap !== undefined ||
          ov.local_radius !== undefined)
      );
    });
  }

  let facetSummaryById = $derived.by<ReadonlyMap<number, SpawnerFacetSummary>>(() => {
    const map = new Map<number, SpawnerFacetSummary>();
    for (const f of summary?.facets ?? []) {
      map.set(f.map_id, f);
    }
    return map;
  });

  let regionNameByKey = $derived.by<ReadonlyMap<string, string>>(() => {
    const map = new Map<string, string>();
    for (const f of summary?.facets ?? []) {
      const mapId = String(f.map_id);
      for (const r of f.regions) {
        map.set(regionKey(mapId, r.region_id), r.region_name);
      }
    }
    return map;
  });

  // 以原始型別字串簽章隔離「覆寫存在狀態」與「欄位數值編輯」，
  // 避免單純調整既有覆寫數值時觸發下拉選項與覆寫清單整批重建。
  let overriddenFacetKeysSig = $derived.by<string>(() => {
    if (!config) return '';
    const keys: string[] = [];
    for (const mapId of Object.keys(config.facets).sort()) {
      if (hasAnyOverride(config.facets[mapId])) {
        keys.push(mapId);
      }
    }
    return keys.join('\0');
  });

  let overriddenRegionKeysSig = $derived.by<string>(() => {
    if (!config) return '';
    const keys: string[] = [];
    for (const rKey of Object.keys(config.regions).sort()) {
      if (hasAnyOverride(config.regions[rKey])) {
        keys.push(rKey);
      }
    }
    return keys.join('\0');
  });

  let overriddenFacetKeys = $derived.by<ReadonlyArray<string>>(() =>
    overriddenFacetKeysSig ? overriddenFacetKeysSig.split('\0') : [],
  );

  let overriddenFacetSet = $derived.by<ReadonlySet<string>>(() => new Set(overriddenFacetKeys));

  let overriddenRegionKeys = $derived.by<ReadonlyArray<string>>(() =>
    overriddenRegionKeysSig ? overriddenRegionKeysSig.split('\0') : [],
  );

  let overriddenRegionSet = $derived.by<ReadonlySet<string>>(() => new Set(overriddenRegionKeys));

  let selectedFacetSummary = $derived.by<SpawnerFacetSummary | null>(() => {
    return facetSummaryById.get(Number(selectedMapId)) ?? null;
  });

  let facetOptions = $derived.by<ReadonlyArray<{ value: string; label: string }>>(() => {
    const out: Array<{ value: string; label: string }> = [];
    for (let id = 0; id <= 5; id += 1) {
      const key = String(id);
      const overridden = overriddenFacetSet.has(key);
      const facetData = facetSummaryById.get(id);
      const countText = facetData ? ` · ${facetData.counts.total} 刷怪點` : '';
      const mark = overridden ? ' [已覆寫]' : '';
      out.push({ value: key, label: `${facetLabel(id)}${countText}${mark}` });
    }
    return out;
  });

  let regionOptions = $derived.by<ReadonlyArray<{ value: string; label: string }>>(() => {
    const regions = selectedFacetSummary?.regions ?? [];
    const seen = new Set<string>();
    const out: Array<{ value: string; label: string }> = [];

    for (const r of regions) {
      seen.add(r.region_id);
      const k = regionKey(selectedMapId, r.region_id);
      const mark = overriddenRegionSet.has(k) ? ' [已覆寫]' : '';
      const kind = r.region_kind ? ` (${r.region_kind})` : '';
      out.push({
        value: r.region_id,
        label: `${r.region_name}${kind} · ${r.counts.total} 點${mark}`,
      });
    }

    // 補上已覆寫但當前無刷怪點摘要的區域，以及預設 wilderness
    if (!seen.has('wilderness')) {
      const k = regionKey(selectedMapId, 'wilderness');
      const mark = overriddenRegionSet.has(k) ? ' [已覆寫]' : '';
      out.push({ value: 'wilderness', label: `野外 (wilderness)${mark}` });
      seen.add('wilderness');
    }
    const prefix = `${selectedMapId}:`;
    for (const key of overriddenRegionKeys) {
      if (key.startsWith(prefix)) {
        const rid = key.slice(prefix.length);
        if (rid && !seen.has(rid)) {
          out.push({ value: rid, label: `${rid} [已覆寫]` });
          seen.add(rid);
        }
      }
    }
    return out;
  });

  // 切換位面時，若當前選擇的區域不在新位面清單中，自動切換至首個區域
  $effect(() => {
    if (scopeMode !== 'region') return;
    const options = regionOptions;
    const currentRegionId = untrack(() => selectedRegionId);
    if (options.length > 0 && !options.some((o) => o.value === currentRegionId)) {
      selectedRegionId = options[0].value;
    }
  });

  /** 計算指定類別在目前編輯層級的「繼承來源值」與「最終生效值」 */
  function resolveInheritedField(
    category: SpawnLimitCategoryKey,
    field: FieldKey,
  ): { inheritedValue: number; inheritedFrom: string } {
    if (!config) return { inheritedValue: 0, inheritedFrom: '全域' };
    const globalVal = config.global_defaults[category][field];
    if (scopeMode === 'facet') {
      return { inheritedValue: globalVal, inheritedFrom: '全域' };
    }
    const facetVal = config.facets[selectedMapId]?.[category]?.[field];
    if (facetVal !== undefined) {
      return { inheritedValue: facetVal, inheritedFrom: '位面' };
    }
    return { inheritedValue: globalVal, inheritedFrom: '全域' };
  }

  function getFieldInputValue(category: SpawnLimitCategoryKey, field: FieldKey): string {
    if (!config) return '';
    if (scopeMode === 'global') {
      return String(config.global_defaults[category][field]);
    }
    if (scopeMode === 'facet') {
      const v = config.facets[selectedMapId]?.[category]?.[field];
      return v === undefined ? '' : String(v);
    }
    const k = regionKey(selectedMapId, selectedRegionId);
    const v = config.regions[k]?.[category]?.[field];
    return v === undefined ? '' : String(v);
  }

  function getEffectiveRule(category: SpawnLimitCategoryKey): CategoryLimitRule {
    if (!config) return { max_per_spawner: 1, local_species_cap: 0, local_radius: 0 };
    let rule: CategoryLimitRule = { ...config.global_defaults[category] };
    if (scopeMode === 'facet' || scopeMode === 'region') {
      const fOv = config.facets[selectedMapId]?.[category];
      if (fOv) {
        rule = {
          max_per_spawner: fOv.max_per_spawner ?? rule.max_per_spawner,
          local_species_cap: fOv.local_species_cap ?? rule.local_species_cap,
          local_radius: fOv.local_radius ?? rule.local_radius,
        };
      }
    }
    if (scopeMode === 'region') {
      const rOv = config.regions[regionKey(selectedMapId, selectedRegionId)]?.[category];
      if (rOv) {
        rule = {
          max_per_spawner: rOv.max_per_spawner ?? rule.max_per_spawner,
          local_species_cap: rOv.local_species_cap ?? rule.local_species_cap,
          local_radius: rOv.local_radius ?? rule.local_radius,
        };
      }
    }
    return rule;
  }

  function isCategoryOverriddenInCurrentScope(category: SpawnLimitCategoryKey): boolean {
    if (!config || scopeMode === 'global') return false;
    const set =
      scopeMode === 'facet'
        ? config.facets[selectedMapId]
        : config.regions[regionKey(selectedMapId, selectedRegionId)];
    const ov = set?.[category];
    return (
      ov !== undefined &&
      (ov.max_per_spawner !== undefined ||
        ov.local_species_cap !== undefined ||
        ov.local_radius !== undefined)
    );
  }

  function setFieldValue(category: SpawnLimitCategoryKey, field: FieldKey, raw: string) {
    if (!config) return;
    validationError = null;
    notice = null;
    const trimmed = raw.trim();

    if (scopeMode === 'global') {
      if (trimmed === '') return;
      const parsed = Number(trimmed);
      if (!Number.isInteger(parsed)) return;
      config.global_defaults[category][field] = parsed;
      return;
    }

    const mapTarget = scopeMode === 'facet' ? config.facets : config.regions;
    const targetKey =
      scopeMode === 'facet' ? selectedMapId : regionKey(selectedMapId, selectedRegionId);

    if (trimmed === '') {
      const existing = mapTarget[targetKey]?.[category];
      if (existing) {
        delete existing[field];
        if (
          existing.max_per_spawner === undefined &&
          existing.local_species_cap === undefined &&
          existing.local_radius === undefined
        ) {
          delete mapTarget[targetKey][category];
        }
        if (!hasAnyOverride(mapTarget[targetKey])) {
          delete mapTarget[targetKey];
        }
      }
      return;
    }

    const parsed = Number(trimmed);
    if (!Number.isInteger(parsed)) return;
    if (!mapTarget[targetKey]) {
      mapTarget[targetKey] = {};
    }
    if (!mapTarget[targetKey][category]) {
      mapTarget[targetKey][category] = {};
    }
    (mapTarget[targetKey][category] as CategoryLimitOverride)[field] = parsed;
  }

  function clearCurrentScopeOverrides() {
    if (!config || scopeMode === 'global') return;
    notice = null;
    validationError = null;
    if (scopeMode === 'facet') {
      delete config.facets[selectedMapId];
    } else {
      delete config.regions[regionKey(selectedMapId, selectedRegionId)];
    }
  }

  function syncLegacyFields(target: SpawnerDensityConfig) {
    target.animal_local_radius = target.global_defaults.animal.local_radius;
    target.animal_local_species_cap = target.global_defaults.animal.local_species_cap;
    target.monster_local_radius = target.global_defaults.monster.local_radius;
    target.monster_local_species_cap = target.global_defaults.monster.local_species_cap;
    target.wandering_healer_local_radius = target.global_defaults.wandering_healer.local_radius;
    target.wandering_healer_local_cap = target.global_defaults.wandering_healer.local_species_cap;
  }

  function validateLocal(target: SpawnerDensityConfig): string | null {
    const checkVal = (val: number, field: FieldKey, scopeLabel: string, catLabel: string) => {
      const { min, max, label } = LIMITS_RANGE[field];
      if (!Number.isInteger(val) || val < min || val > max) {
        return `${scopeLabel}「${catLabel}」的${label}必須為 ${min}..=${max} 的整數（目前為 ${val}）`;
      }
      return null;
    };

    for (const meta of SPAWN_LIMIT_CATEGORIES) {
      const rule = target.global_defaults[meta.key];
      for (const field of FIELD_KEYS) {
        const err = checkVal(rule[field], field, '全域預設', meta.label);
        if (err) return err;
      }
    }

    for (const [mapId, set] of Object.entries(target.facets)) {
      for (const meta of SPAWN_LIMIT_CATEGORIES) {
        const ov = set[meta.key];
        if (!ov) continue;
        for (const field of FIELD_KEYS) {
          const val = ov[field];
          if (val !== undefined) {
            const err = checkVal(val, field, `位面 ${mapId}`, meta.label);
            if (err) return err;
          }
        }
      }
    }

    for (const [rKey, set] of Object.entries(target.regions)) {
      for (const meta of SPAWN_LIMIT_CATEGORIES) {
        const ov = set[meta.key];
        if (!ov) continue;
        for (const field of FIELD_KEYS) {
          const val = ov[field];
          if (val !== undefined) {
            const err = checkVal(val, field, `區域 ${rKey}`, meta.label);
            if (err) return err;
          }
        }
      }
    }

    return null;
  }

  let overrideSummaryList = $derived.by<
    Array<{ mode: 'facet' | 'region'; mapId: string; regionId?: string; label: string }>
  >(() => {
    const items: Array<{ mode: 'facet' | 'region'; mapId: string; regionId?: string; label: string }> =
      [];
    for (const mapId of overriddenFacetKeys) {
      items.push({
        mode: 'facet',
        mapId,
        label: `位面：${facetLabel(Number(mapId))}`,
      });
    }
    for (const rKey of overriddenRegionKeys) {
      const idx = rKey.indexOf(':');
      if (idx > 0) {
        const mapId = rKey.slice(0, idx);
        const rid = rKey.slice(idx + 1);
        const rName = regionNameByKey.get(rKey) ?? rid;
        items.push({
          mode: 'region',
          mapId,
          regionId: rid,
          label: `區域：${facetLabel(Number(mapId))} / ${rName}`,
        });
      }
    }
    return items;
  });

  async function fetchAll() {
    if (loadController !== null && loading) {
      return;
    }
    loadController?.abort();
    const controller = new AbortController();
    loadController = controller;
    loading = true;
    try {
      const [limitsResult, summaryResult] = await Promise.allSettled([
        getSpawnerLimits(controller.signal),
        getSpawnerSummary(controller.signal),
      ]);
      if (destroyed || controller.signal.aborted) return;

      if (limitsResult.status === 'fulfilled') {
        config = limitsResult.value;
        setErrorStable(null);
      } else {
        setErrorStable(formatApiError(limitsResult.reason, '無法載入刷怪數量上限設定'));
      }

      if (summaryResult.status === 'fulfilled') {
        summary = summaryResult.value;
        setSummaryErrorStable(null);
      } else {
        setSummaryErrorStable(
          formatApiError(
            summaryResult.reason,
            '區域目錄摘要暫時無法載入（仍可編輯並儲存上限設定）',
          ),
        );
      }
    } finally {
      if (loadController === controller) {
        loadController = null;
      }
      if (!destroyed && !controller.signal.aborted) {
        loading = false;
      }
    }
  }

  async function retrySummaryOnly() {
    if (summaryLoading) return;
    summaryController?.abort();
    const controller = new AbortController();
    summaryController = controller;
    summaryLoading = true;
    try {
      const res = await getSpawnerSummary(controller.signal);
      if (destroyed || controller.signal.aborted) return;
      summary = res;
      setSummaryErrorStable(null);
    } catch (err) {
      if (destroyed || controller.signal.aborted) return;
      setSummaryErrorStable(
        formatApiError(err, '區域目錄摘要暫時無法載入（仍可編輯並儲存上限設定）'),
      );
    } finally {
      if (summaryController === controller) {
        summaryController = null;
      }
      if (!destroyed && !controller.signal.aborted) {
        summaryLoading = false;
      }
    }
  }

  async function handleSave() {
    if (!config || saving || reloading) return;
    validationError = null;
    syncLegacyFields(config);
    const localErr = validateLocal(config);
    if (localErr) {
      validationError = localErr;
      return;
    }

    actionController?.abort();
    const controller = new AbortController();
    actionController = controller;
    saving = true;
    try {
      const outcome = await updateSpawnerLimits(config, pruneExcess, controller.signal);
      if (destroyed || controller.signal.aborted) return;
      config = outcome.config;
      const pruneMsg = pruneExcess
        ? `，並已安全清理 ${outcome.pruned_entities} 個超量既有實體`
        : '（僅約束後續新生成與休眠喚醒）';
      setNoticeStable({
        variant: 'success',
        message: `多層級數量上限設定已儲存至 SQLite 並熱套用至世界${pruneMsg}。`,
      });
    } catch (err) {
      if (destroyed || controller.signal.aborted) return;
      const message = formatApiError(err, '儲存數量上限設定失敗');
      setNoticeStable({ variant: 'destructive', message });
    } finally {
      if (actionController === controller) {
        actionController = null;
      }
      if (!destroyed) {
        saving = false;
      }
    }
  }

  async function handleReloadFromDb() {
    if (reloading || saving) return;
    validationError = null;
    actionController?.abort();
    const controller = new AbortController();
    actionController = controller;
    reloading = true;
    try {
      const outcome = await reloadSpawnerLimits(controller.signal);
      if (destroyed || controller.signal.aborted) return;
      config = outcome.config;
      setErrorStable(null);
      setNoticeStable({
        variant: 'success',
        message: '已自 SQLite 重新載入刷怪數量上限設定並熱套用至 ECS。',
      });
    } catch (err) {
      if (destroyed || controller.signal.aborted) return;
      const message = formatApiError(err, '重載數量上限設定失敗');
      setNoticeStable({ variant: 'destructive', message });
    } finally {
      if (actionController === controller) {
        actionController = null;
      }
      if (!destroyed) {
        reloading = false;
      }
    }
  }

  function jumpToOverride(item: { mode: 'facet' | 'region'; mapId: string; regionId?: string }) {
    scopeMode = item.mode;
    selectedMapId = item.mapId;
    if (item.mode === 'region' && item.regionId) {
      selectedRegionId = item.regionId;
    }
  }

  onMount(() => {
    void fetchAll();
  });

  onDestroy(() => {
    destroyed = true;
    loadController?.abort();
    summaryController?.abort();
    actionController?.abort();
  });
</script>

<div class="space-y-4">
  {#if error}
    <ApiErrorBanner message={error} onretry={loading ? undefined : () => void fetchAll()} />
  {/if}

  {#if summaryError && config}
    <ApiErrorBanner
      title="區域目錄摘要暫時不可用"
      message={summaryError}
      compact
      onretry={summaryLoading ? undefined : () => void retrySummaryOnly()}
    />
  {/if}

  {#if validationError}
    <Alert variant="destructive">{validationError}</Alert>
  {/if}

  {#if notice}
    <Alert variant={notice.variant}>{notice.message}</Alert>
  {/if}

  <Card class="p-4 sm:p-5">
    <div class="mb-4 space-y-1">
      <h3 class="text-base font-semibold text-foreground">多層級生物與 NPC 數量上限設置</h3>
      <p class="text-xs text-muted-foreground">
        依「全域預設 → 位面（Facet）→ 城鎮／地下城／區域（Region）」逐級設定動物、怪物與各類 NPC 上限；子層級留空欄位會自動向上繼承。
      </p>
    </div>
    {#if loading && !config}
      <p class="py-6 text-center text-sm text-muted-foreground">正在載入多層級上限設定與區域目錄…</p>
    {:else if !config}
      <div class="flex flex-col items-center gap-3 py-6 text-center">
        <p class="text-sm text-muted-foreground">目前無法取得多層級上限設定，請確認後端服務狀態後重試。</p>
        <Button variant="outline" size="sm" onclick={() => void fetchAll()} disabled={loading}>
          {loading ? '重試載入中…' : '重新載入設定'}
        </Button>
      </div>
    {:else}
      <div class="space-y-5">
        <!-- 層級切換器 -->
        <div class="grid gap-3 rounded-lg border border-border bg-muted/20 p-3 md:grid-cols-3">
          <div class="space-y-1.5">
            <span class="block text-xs font-medium text-muted-foreground">設定層級</span>
            <div class="flex gap-1 rounded-md border border-border bg-background p-1">
              <button
                type="button"
                class="flex-1 rounded px-2 py-1.5 text-xs font-medium transition-colors {scopeMode ===
                'global'
                  ? 'bg-primary text-primary-foreground'
                  : 'text-muted-foreground hover:text-foreground'}"
                onclick={() => (scopeMode = 'global')}
              >
                全域預設
              </button>
              <button
                type="button"
                class="flex-1 rounded px-2 py-1.5 text-xs font-medium transition-colors {scopeMode ===
                'facet'
                  ? 'bg-primary text-primary-foreground'
                  : 'text-muted-foreground hover:text-foreground'}"
                onclick={() => (scopeMode = 'facet')}
              >
                位面覆寫
              </button>
              <button
                type="button"
                class="flex-1 rounded px-2 py-1.5 text-xs font-medium transition-colors {scopeMode ===
                'region'
                  ? 'bg-primary text-primary-foreground'
                  : 'text-muted-foreground hover:text-foreground'}"
                onclick={() => (scopeMode = 'region')}
              >
                區域覆寫
              </button>
            </div>
          </div>

          {#if scopeMode === 'facet' || scopeMode === 'region'}
            <div class="space-y-1.5">
              <label for="limits-facet-select" class="block text-xs font-medium text-muted-foreground">
                選擇位面（Facet）
              </label>
              <Select
                id="limits-facet-select"
                bind:value={selectedMapId}
                options={facetOptions}
              />
            </div>
          {/if}

          {#if scopeMode === 'region'}
            <div class="space-y-1.5">
              <label for="limits-region-select" class="block text-xs font-medium text-muted-foreground">
                選擇城鎮／地下城／區域
              </label>
              <Select
                id="limits-region-select"
                bind:value={selectedRegionId}
                options={regionOptions}
              />
            </div>
          {/if}
        </div>

        <!-- 當前層級摘要與一鍵清除覆寫 -->
        <div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
          <div>
            {#if scopeMode === 'global'}
              目前編輯：<strong class="text-foreground">全域預設</strong>（所有未單獨覆寫的位面與區域皆套用此組數值）
            {:else if scopeMode === 'facet'}
              目前編輯：<strong class="text-foreground">{facetLabel(Number(selectedMapId))}</strong>（留空欄位將自動繼承全域預設）
            {:else}
              目前編輯：<strong class="text-foreground"
                >{facetLabel(Number(selectedMapId))} / {selectedRegionId}</strong
              >（留空欄位將依序向上繼承位面覆寫或全域預設）
            {/if}
          </div>
          {#if scopeMode !== 'global'}
            <Button
              variant="outline"
              size="sm"
              onclick={clearCurrentScopeOverrides}
              disabled={saving}
            >
              清除本層覆寫（恢復繼承）
            </Button>
          {/if}
        </div>

        <!-- 6 大類別上限設定卡片 -->
        <div class="grid gap-3 md:grid-cols-2">
          {#each SPAWN_LIMIT_CATEGORIES as meta (meta.key)}
            {@const effective = getEffectiveRule(meta.key)}
            {@const overridden = isCategoryOverriddenInCurrentScope(meta.key)}
            <div class="space-y-3 rounded-lg border border-border bg-background p-3.5">
              <div class="flex items-start justify-between gap-2">
                <div>
                  <div class="flex items-center gap-2">
                    <h4 class="text-sm font-semibold text-foreground">{meta.label}</h4>
                    <Badge
                      variant={meta.group === '怪物'
                        ? 'destructive'
                        : meta.group === '動物'
                          ? 'success'
                          : 'default'}
                    >
                      {meta.group}
                    </Badge>
                    {#if overridden}
                      <Badge variant="outline">已覆寫</Badge>
                    {/if}
                  </div>
                  <p class="mt-0.5 text-xs text-muted-foreground">{meta.description}</p>
                </div>
              </div>

              <div class="grid grid-cols-3 gap-2">
                {#each FIELD_KEYS as field (field)}
                  {@const metaRange = LIMITS_RANGE[field]}
                  {@const inherited = resolveInheritedField(meta.key, field)}
                  <div class="space-y-1">
                    <label
                      for="limit-{meta.key}-{field}"
                      class="block text-[11px] font-medium text-muted-foreground"
                    >
                      {metaRange.label}
                    </label>
                    <Input
                      id="limit-{meta.key}-{field}"
                      type="number"
                      min={metaRange.min}
                      max={metaRange.max}
                      step={1}
                      value={getFieldInputValue(meta.key, field)}
                      placeholder={scopeMode === 'global'
                        ? String(metaRange.min)
                        : `繼承${inherited.inheritedFrom}：${inherited.inheritedValue}`}
                      oninput={(e) =>
                        setFieldValue(meta.key, field, (e.currentTarget as HTMLInputElement).value)}
                    />
                  </div>
                {/each}
              </div>

              <div class="flex flex-wrap gap-x-3 gap-y-1 rounded bg-muted/30 px-2.5 py-1.5 text-[11px] text-muted-foreground">
                <span>
                  生效值：單點 <strong class="text-foreground">{effective.max_per_spawner}</strong>
                </span>
                <span>
                  局部同種 <strong class="text-foreground">{effective.local_species_cap}</strong>
                  {effective.local_species_cap === 0 ? '（停用生成）' : ''}
                </span>
                <span>
                  半徑 <strong class="text-foreground">{effective.local_radius}</strong> 格
                  {effective.local_radius === 0 ? '（僅控單點）' : ''}
                </span>
              </div>
            </div>
          {/each}
        </div>

        <!-- 既有實體處理策略與儲存動作 -->
        <div class="flex flex-col gap-3 rounded-lg border border-border bg-muted/20 p-3.5 sm:flex-row sm:items-center sm:justify-between">
          <label class="flex cursor-pointer items-start gap-2.5 text-xs">
            <input
              type="checkbox"
              class="mt-0.5 h-4 w-4 rounded border-input accent-primary"
              bind:checked={pruneExcess}
            />
            <span>
              <strong class="text-foreground">儲存後立即清理場上超出新上限的既有刷怪實體</strong>
              <span class="mt-0.5 block text-muted-foreground">
                未勾選時僅約束後續新生成與休眠喚醒；勾選後會於 ECS Tick 安全移除超量刷怪實體（不影響玩家與已馴服寵物）。
              </span>
            </span>
          </label>

          <div class="flex shrink-0 flex-wrap gap-2">
            <Button
              variant="outline"
              size="sm"
              onclick={() => void handleReloadFromDb()}
              disabled={saving || reloading}
            >
              {reloading ? '重載中…' : '從資料庫重載'}
            </Button>
            <Button
              variant="default"
              size="sm"
              onclick={() => void handleSave()}
              disabled={saving || reloading}
            >
              {saving ? '儲存與套用中…' : '儲存並熱套用'}
            </Button>
          </div>
        </div>

        <!-- 已設定覆寫清單 -->
        {#if overrideSummaryList.length > 0}
          <div class="space-y-2 border-t border-border pt-3">
            <h4 class="text-xs font-semibold text-muted-foreground">
              已自訂覆寫範圍（{overrideSummaryList.length}）— 點擊快速切換編輯
            </h4>
            <div class="flex flex-wrap gap-1.5">
              {#each overrideSummaryList as item (`${item.mode}-${item.mapId}-${item.regionId ?? ''}`)}
                <button
                  type="button"
                  class="rounded-md border border-border bg-background px-2.5 py-1 text-xs text-foreground transition-colors hover:bg-muted"
                  onclick={() => jumpToOverride(item)}
                >
                  {item.label}
                </button>
              {/each}
            </div>
          </div>
        {/if}
      </div>
    {/if}
  </Card>
</div>
