import { apiFetch } from './client';

/** 位置類別（對齊後端 `location_kind` 的 snake_case 序列化）。 */
export type WorldOpsLocationKind =
  | 'ground'
  | 'backpack'
  | 'bank'
  | 'trade'
  | 'corpse'
  | 'carried'
  | 'equipped'
  | 'house_secure'
  | 'house_lockdown'
  | 'offline_backpack'
  | 'offline_bank'
  | 'unknown';

/** 位置類別的繁體中文顯示名稱。 */
export const LOCATION_LABELS: Readonly<Record<WorldOpsLocationKind, string>> = {
  ground: '地面',
  backpack: '背包',
  bank: '銀行箱',
  trade: '交易容器',
  corpse: '屍體',
  carried: '游標持有',
  equipped: '已裝備',
  house_secure: '房屋儲物箱（Secure）',
  house_lockdown: '房屋鎖定（Lockdown）',
  offline_backpack: '離線角色背包',
  offline_bank: '離線角色銀行',
  unknown: '未知位置',
};

/** 刷怪點類別（對齊後端 `SpawnerCategory`）。 */
export type SpawnerCategory = 'npc' | 'monster' | 'animal';

/** 刷怪點類別篩選值。 */
export type SpawnerCategoryFilter = 'all' | SpawnerCategory;

/** 刷怪點類別中文顯示名稱。 */
export const SPAWNER_CATEGORY_LABELS: Readonly<Record<SpawnerCategory, string>> = {
  npc: 'NPC',
  monster: '怪物',
  animal: '動物',
};

/** 刷怪點各類別數量統計。 */
export interface SpawnerCategoryCounts {
  total: number;
  npc: number;
  monster: number;
  animal: number;
}

/** 單一區域（城鎮／地下城／野外）刷怪點統計摘要。 */
export interface SpawnerRegionSummary {
  region_id: string;
  region_name: string;
  region_kind: string | null;
  counts: SpawnerCategoryCounts;
}

/** 單一位面（Facet）刷怪點統計摘要。 */
export interface SpawnerFacetSummary {
  map_id: number;
  facet_name: string;
  counts: SpawnerCategoryCounts;
  regions: SpawnerRegionSummary[];
}

/** 全服「位面 → 區域 → 類別」輕量刷怪點統計摘要。 */
export interface SpawnerHierarchySummary {
  counts: SpawnerCategoryCounts;
  facets: SpawnerFacetSummary[];
}

/** 刷怪點執行期快照（對齊後端 `SpawnerSnapshot`）。 */
export interface SpawnerSnapshot {
  /** 刷怪點唯一識別碼 */
  spawn_id: string;
  /** 刷怪點類別（`npc` / `monster` / `animal`） */
  category: SpawnerCategory;
  /** 所在地圖 ID */
  map_id: number;
  /** 所屬區域識別碼 */
  region_id: string;
  /** 所屬區域顯示名稱 */
  region_name: string;
  /** 刷怪中心 X 座標 */
  x: number;
  /** 刷怪中心 Y 座標 */
  y: number;
  /** 刷怪中心 Z 高度 */
  z: number;
  /** 同時存活上限 */
  max_count: number;
  /** 目前存活數 */
  live_count: number;
  /** 尚待補齊／冷卻中的缺額 */
  pending_respawn: number;
  /** 下次重生剩餘毫秒數；無空槽位時為 `null` */
  next_respawn_ms: number | null;
  /** 最短重生延遲（秒） */
  min_delay_s: number;
  /** 最長重生延遲（秒） */
  max_delay_s: number;
  /** 生成條目名稱 */
  entry_names: string[];
}

/** `GET /api/v1/spawners` 查詢參數。 */
export interface SpawnerListQuery {
  /** 地圖 ID 篩選 */
  map?: number | string;
  /** 區域識別碼篩選 */
  region?: string;
  /** 類別篩選 */
  category?: SpawnerCategoryFilter;
  /** 關鍵字（比對刷怪點 ID、區域名稱或生成條目名稱） */
  keyword?: string;
  /** 1-based 頁碼 */
  page?: number;
  /** 每頁筆數 */
  page_size?: number;
}

/** 刷怪點清單回應（對齊後端 `SpawnerListResponse`）。 */
export interface SpawnerListResponse {
  /** 符合條件的刷怪點總數 */
  total: number;
  /** 目前頁碼（1-based） */
  page: number;
  /** 每頁筆數 */
  page_size: number;
  /** 總頁數 */
  total_pages: number;
  /** 本頁刷怪點快照清單 */
  spawners: SpawnerSnapshot[];
}

/** 一鍵重生刷怪點結果（對齊後端 `ForceRespawnOutcome`）。 */
export interface ForceRespawnOutcome {
  /** 刷怪點唯一識別碼 */
  spawn_id: string;
  /** 本次被排程立即重生的空槽位數量 */
  scheduled: number;
  /** 執行後存活數 */
  live_count: number;
  /** 同時存活上限 */
  max_count: number;
}

/** 物品歸屬鏈節點（對齊後端 `ItemTraceNode`）。 */
export interface ItemTraceNode {
  /** 節點類別（`player`／`container`／`house_secure`） */
  kind: string;
  /** 節點網絡序列號 */
  serial: number | null;
  /** 節點名稱（角色名或物件名） */
  name: string | null;
}

/** 物品 Serial 全服追蹤結果（對齊後端 `ItemTraceSnapshot`）。 */
export interface ItemTraceSnapshot {
  /** 查詢的網絡序列號 */
  serial: number;
  /** 是否於執行期世界中找到該物品 */
  found: boolean;
  /** 圖形 ID */
  item_id: number;
  /** 物件名稱 */
  name: string;
  /** 堆疊數量 */
  amount: number;
  /** 顏色 Hue */
  hue: number;
  /** 物件價值 */
  value: number;
  /** 所在位置類別 */
  location_kind: WorldOpsLocationKind;
  /** 所在地圖 ID */
  map_id: number | null;
  /** X 座標 */
  x: number | null;
  /** Y 座標 */
  y: number | null;
  /** Z 高度 */
  z: number | null;
  /** 持有者網絡序列號 */
  owner_serial: number | null;
  /** 持有者角色名稱 */
  owner_name: string | null;
  /** 持有者是否在線 */
  owner_online: boolean | null;
  /** 所屬容器序列號 */
  container_serial: number | null;
  /** 所屬容器名稱 */
  container_name: string | null;
  /** 持有者／容器歸屬鏈（由內而外） */
  chain: ItemTraceNode[];
}

/** 金幣分布單一位置桶（對齊後端 `EconomyGoldBucket`）。 */
export interface EconomyGoldBucket {
  /** 位置類別 */
  location: string;
  /** 該位置流通金幣總額 */
  total_gold: number;
  /** 金幣堆疊數 */
  stack_count: number;
}

/** 高價值物資單筆摘要（對齊後端 `EconomyHighValueItem`）。 */
export interface EconomyHighValueItem {
  /** 物件網絡序列號（無序列號時為 `0`） */
  serial: number;
  /** 物件名稱 */
  name: string;
  /** 圖形 ID */
  item_id: number;
  /** 堆疊數量 */
  amount: number;
  /** 單件價值 */
  value: number;
  /** 總價值（`value × amount`） */
  total_value: number;
  /** 所在位置類別 */
  location: string;
}

/** 全服經濟總量快照（對齊後端 `EconomySummarySnapshot`）。 */
export interface EconomySummarySnapshot {
  /** 快照產生時間（Unix 毫秒） */
  snapshot_at_ms: number;
  /** 全服流通總額（金幣小計 + 支票小計） */
  total_gold: number;
  /** 金幣小計（金幣堆疊數量合計） */
  gold_total: number;
  /** 支票小計（支票面額合計；含離線角色背包／銀行，非張數） */
  cheque_total: number;
  /** 金幣堆疊數 */
  gold_stack_count: number;
  /** 金幣位置分布 */
  gold_by_location: EconomyGoldBucket[];
  /** 世界物品總數 */
  total_items: number;
  /** 高價值物資門檻（單件價值） */
  high_value_threshold: number;
  /** 高價值物資件數 */
  high_value_item_count: number;
  /** 高價值物資總價值 */
  high_value_total_value: number;
  /** 高價值物資明細（依總價值排序，最多 20 筆） */
  high_value_items: EconomyHighValueItem[];
}

/** 刷怪點端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const SPAWNERS_PATH = '/v1/spawners';
/** 刷怪點層級統計摘要端點路徑。 */
export const SPAWNER_SUMMARY_PATH = '/v1/spawners/summary';
/** 物品追蹤端點路徑。 */
export const ITEM_TRACE_PATH = '/v1/items/trace';
/** 經濟總量端點路徑。 */
export const ECONOMY_SUMMARY_PATH = '/v1/economy/summary';

/** 組合單一刷怪點重生端點路徑。 */
export function spawnerRespawnPath(id: string): string {
  return `${SPAWNERS_PATH}/${encodeURIComponent(id.trim())}/respawn`;
}

/** 取得位置類別的繁體中文標籤（未知值原樣回傳）。 */
export function locationLabel(kind: string): string {
  return kind in LOCATION_LABELS ? LOCATION_LABELS[kind as WorldOpsLocationKind] : kind;
}

/** 將序列號格式化為 `0x` 十六進位（不足 8 碼補零）。 */
export function formatSerial(serial: number | null | undefined): string {
  if (serial === undefined || serial === null) {
    return '—';
  }
  return `0x${serial.toString(16).toUpperCase().padStart(8, '0')}`;
}

/** 取得刷怪點「位面 → 區域 → 類別」輕量統計摘要。 */
export function getSpawnerSummary(signal?: AbortSignal): Promise<SpawnerHierarchySummary> {
  return apiFetch<SpawnerHierarchySummary>(SPAWNER_SUMMARY_PATH, { signal });
}

/**
 * 依 Unicode 字元安全截斷過長名稱（預設最多顯示 30 個字元），
 * 確保不切斷多字節中文字元或 surrogate pair。
 */
export function truncateDisplayName(
  name: string,
  maxChars = 30,
): { text: string; truncated: boolean } {
  const chars = Array.from(name);
  if (chars.length <= maxChars) {
    return { text: name, truncated: false };
  }
  const keep = Math.max(1, maxChars - 1);
  return {
    text: `${chars.slice(0, keep).join('')}…`,
    truncated: true,
  };
}

/** 查詢刷怪點清單（支援位面、區域、類別、關鍵字與分頁篩選）。 */
export function listSpawners(
  query: SpawnerListQuery = {},
  signal?: AbortSignal,
): Promise<SpawnerListResponse> {
  const params = new URLSearchParams();
  const map = query.map === undefined ? '' : String(query.map).trim();
  const region = query.region?.trim() ?? '';
  const category = query.category?.trim() ?? '';
  const keyword = query.keyword?.trim() ?? '';

  if (map.length > 0) {
    params.set('map', map);
  }
  if (region.length > 0) {
    params.set('region', region);
  }
  if (category.length > 0 && category !== 'all') {
    params.set('category', category);
  }
  if (keyword.length > 0) {
    params.set('keyword', keyword);
  }
  if (query.page !== undefined && query.page > 0) {
    params.set('page', String(query.page));
  }
  if (query.page_size !== undefined && query.page_size > 0) {
    params.set('page_size', String(query.page_size));
  }

  const serialized = params.toString();
  const suffix = serialized.length === 0 ? '' : `?${serialized}`;
  return apiFetch<SpawnerListResponse>(`${SPAWNERS_PATH}${suffix}`, { signal });
}

/** 一鍵重生指定刷怪點並立即補點。 */
export function forceRespawnSpawner(
  id: string,
  signal?: AbortSignal,
): Promise<ForceRespawnOutcome> {
  return apiFetch<ForceRespawnOutcome>(spawnerRespawnPath(id), {
    method: 'POST',
    timeoutMs: 30_000,
    signal,
  });
}

/**
 * 依序列號追蹤物品；`serial` 可為十進位或 `0x` 十六進位字串。
 * 查無資料時後端回傳 `found: false`，不視為請求錯誤。
 */
export function traceItem(
  serial: string | number,
  signal?: AbortSignal,
): Promise<ItemTraceSnapshot> {
  const params = new URLSearchParams({ serial: String(serial).trim() });
  return apiFetch<ItemTraceSnapshot>(`${ITEM_TRACE_PATH}?${params.toString()}`, { signal });
}

/** 取得全服經濟總量快照。 */
export function getEconomySummary(signal?: AbortSignal): Promise<EconomySummarySnapshot> {
  return apiFetch<EconomySummarySnapshot>(ECONOMY_SUMMARY_PATH, { signal });
}

// ── 多層級刷怪與實體數量上限設定（位面 → 區域 → 動物／怪物／各類 NPC） ──

const SPAWNER_LIMITS_PATH = '/v1/spawners/limits';
const SPAWNER_LIMITS_RELOAD_PATH = '/v1/spawners/limits/reload';

/** 6 種細分生物與 NPC 上限管理類別 */
export type SpawnLimitCategoryKey =
  | 'animal'
  | 'monster'
  | 'town_npc'
  | 'wandering_healer'
  | 'guard'
  | 'vendor';

export interface SpawnLimitCategoryMeta {
  key: SpawnLimitCategoryKey;
  label: string;
  group: '動物' | '怪物' | 'NPC';
  description: string;
}

export const SPAWN_LIMIT_CATEGORIES: ReadonlyArray<SpawnLimitCategoryMeta> = [
  {
    key: 'animal',
    label: '動物（Animals）',
    group: '動物',
    description: '農場家畜（乳牛、公牛、綿羊、豬、母雞）與野外野生動物。',
  },
  {
    key: 'monster',
    label: '怪物（Monsters）',
    group: '怪物',
    description: '野外與地下城敵對怪物（骷髏、毒蛇、食人魔、獸人等）。',
  },
  {
    key: 'town_npc',
    label: '一般城鎮 NPC',
    group: 'NPC',
    description: '城鎮居民、任務 NPC、醫館固定治療師與一般功能角色。',
  },
  {
    key: 'wandering_healer',
    label: '野外流浪治療師',
    group: 'NPC',
    description: 'WanderingHealer 與野外大範圍巡遊治療師（建議維持較大檢查半徑）。',
  },
  {
    key: 'guard',
    label: '守衛（Guards）',
    group: 'NPC',
    description: '城鎮警衛、秩序／混沌守衛與各區域駐防衛兵。',
  },
  {
    key: 'vendor',
    label: '商人／銀行員',
    group: 'NPC',
    description: '銀行員、雜貨商、工匠、公會長、旅店與酒館供應商。',
  },
];

/** 單一類別完整規則（全域預設層） */
export interface CategoryLimitRule {
  max_per_spawner: number;
  local_species_cap: number;
  local_radius: number;
}

/** 單一類別可選覆寫（位面層／區域層；未定義表示向上繼承） */
export interface CategoryLimitOverride {
  max_per_spawner?: number;
  local_species_cap?: number;
  local_radius?: number;
}

/** 6 類別完整規則集合 */
export type ScopeLimitRuleSet = Record<SpawnLimitCategoryKey, CategoryLimitRule>;

/** 6 類別可選覆寫集合 */
export type ScopeLimitOverrideSet = Partial<Record<SpawnLimitCategoryKey, CategoryLimitOverride>>;

/** 多層級刷怪與實體數量上限設定（對齊後端 `SpawnerDensityConfig`） */
export interface SpawnerDensityConfig {
  animal_local_radius: number;
  animal_local_species_cap: number;
  monster_local_radius: number;
  monster_local_species_cap: number;
  wandering_healer_local_radius: number;
  wandering_healer_local_cap: number;
  wandering_healer_min_spacing: number;
  global_defaults: ScopeLimitRuleSet;
  facets: Record<string, ScopeLimitOverrideSet>;
  regions: Record<string, ScopeLimitOverrideSet>;
}

/** 儲存／重載後端熱套用結果（對齊後端 `SpawnerDensityApplyOutcome`） */
export interface SpawnerDensityApplyOutcome {
  config: SpawnerDensityConfig;
  pruned_entities: number;
}

/** 查詢多層級刷怪數量上限設定。 */
export function getSpawnerLimits(signal?: AbortSignal): Promise<SpawnerDensityConfig> {
  return apiFetch<SpawnerDensityConfig>(SPAWNER_LIMITS_PATH, { signal });
}

/** 儲存並熱套用多層級刷怪數量上限設定（可選立即清理超量既有實體）。 */
export function updateSpawnerLimits(
  config: SpawnerDensityConfig,
  pruneExcess = false,
  signal?: AbortSignal,
): Promise<SpawnerDensityApplyOutcome> {
  return apiFetch<SpawnerDensityApplyOutcome>(SPAWNER_LIMITS_PATH, {
    method: 'PUT',
    json: { config, prune_excess: pruneExcess },
    timeoutMs: 30_000,
    signal,
  });
}

/** 自 SQLite 重載刷怪數量上限設定並熱套用至 ECS。 */
export function reloadSpawnerLimits(signal?: AbortSignal): Promise<SpawnerDensityApplyOutcome> {
  return apiFetch<SpawnerDensityApplyOutcome>(SPAWNER_LIMITS_RELOAD_PATH, {
    method: 'POST',
    timeoutMs: 30_000,
    signal,
  });
}
