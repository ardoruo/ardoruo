import { apiFetch } from './client';

/** 房屋老化／衰敗狀態（對齊後端 `HouseAgingState` 的 snake_case 序列化）。 */
export type HouseAgingState = 'unknown' | 'active' | 'idle' | 'condemned';

/** 老化狀態的繁體中文顯示名稱。 */
export const HOUSE_AGING_LABELS: Readonly<Record<HouseAgingState, string>> = {
  unknown: '未記錄',
  active: '正常維護',
  idle: '閒置衰退',
  condemned: '列入拆除',
};

/** 房屋列表預設每頁筆數（與後端 `DEFAULT_HOUSE_PAGE_SIZE` 一致）。 */
export const DEFAULT_HOUSE_PAGE_SIZE = 20;

/** 房屋列表每頁筆數上限（與後端 `MAX_HOUSE_PAGE_SIZE` 一致）。 */
export const MAX_HOUSE_PAGE_SIZE = 200;

/** 全服房屋摘要（對齊後端 `AdminHouseSummary`）。 */
export interface AdminHouseSummary {
  /** 房屋持久化 ID */
  house_id: number;
  /** 房屋 Multi 主實體序列號 */
  house_serial: number;
  /** 屋主網絡序列號 */
  owner_serial: number;
  /** 屋主角色名稱；離線無法解析時省略 */
  owner_name?: string | null;
  /** 屋主帳號 ID；未記錄時省略 */
  owner_account_id?: string | null;
  /** 房屋名稱 */
  name: string;
  /** Multi ID（多磚類型） */
  multi_id: number;
  /** 佔地半寬 */
  half_width: number;
  /** 佔地半長 */
  half_length: number;
  /** 地圖 ID */
  map_id: number;
  /** X 座標 */
  x: number;
  /** Y 座標 */
  y: number;
  /** Z 座標 */
  z: number;
  /** 老化／衰敗狀態 */
  aging_state: HouseAgingState;
  /** Lockdown 物件數 */
  lockdown_count: number;
  /** Secure 儲物箱數 */
  secure_count: number;
  /** 房屋附屬組件數（牆體／地板／門窗等） */
  component_count: number;
}

/** `GET /api/v1/houses` 查詢參數。 */
export interface HouseListQuery {
  /** 屋主網絡序列號（十進位／`0x` 十六進位）或屋主名稱 */
  owner?: string;
  /** 地圖 ID（`0..=5`） */
  map?: number | string;
  /** 老化／衰敗狀態 */
  aging?: HouseAgingState;
  /** 頁碼（從 1 開始） */
  page?: number;
  /** 每頁筆數（1–200） */
  page_size?: number;
}

/** 房屋分頁查詢回應（對齊後端 `HouseListResponse`）。 */
export interface HouseListResponse {
  /** 符合條件的房屋總數（不受分頁限制） */
  total: number;
  /** 實際套用的頁碼 */
  page: number;
  /** 實際套用的每頁筆數 */
  page_size: number;
  /** 當頁房屋摘要 */
  houses: AdminHouseSummary[];
}

/** `DELETE /api/v1/houses/{id}` 的選項。 */
export interface DemolishHouseOptions {
  /**
   * 是否將回收物件送入屋主銀行箱（預設 `true`；`false` 改放安全回收箱）。
   * 實際套用值回傳於 [`HouseDemolitionResult.refunded_to_bank`]。
   */
  refund_to_bank?: boolean;
  signal?: AbortSignal;
}

/** 房屋強制拆除結果（對齊後端 `HouseDemolitionResponse`）。 */
export interface HouseDemolitionResult {
  /** 房屋持久化 ID */
  house_id: number;
  /** 實際移除的 ECS 實體數 */
  removed_entities: number;
  /** 回收的物件根數 */
  recovered_items: number;
  /** 回收物件中的容器數 */
  recovered_containers: number;
  /** 是否送入屋主銀行箱 */
  refunded_to_bank: boolean;
  /** 回收目標容器序列號 */
  target_container_serial: number;
}

/** 房屋端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const HOUSES_PATH = '/v1/houses';

/** 組合單一房屋端點路徑；ID 支援十進位、`0x` 十六進位與 `house:` 前綴。 */
export function housePath(id: string | number): string {
  return `${HOUSES_PATH}/${encodeURIComponent(String(id).trim())}`;
}

function buildHouseQueryString(query: HouseListQuery): string {
  const params = new URLSearchParams();
  const owner = query.owner?.trim();
  const map = query.map === undefined ? '' : String(query.map).trim();

  if (owner !== undefined && owner.length > 0) {
    params.set('owner', owner);
  }
  if (map.length > 0) {
    params.set('map', map);
  }
  if (query.aging !== undefined) {
    params.set('aging', query.aging);
  }
  if (query.page !== undefined) {
    params.set('page', String(query.page));
  }
  if (query.page_size !== undefined) {
    params.set('page_size', String(query.page_size));
  }

  const serialized = params.toString();
  return serialized.length === 0 ? '' : `?${serialized}`;
}

/**
 * 查詢全服房屋清單（支援屋主／地圖／老化狀態篩選與分頁）。
 *
 * 篩選值格式錯誤回 `400`、房屋服務未初始化回 `503`，
 * 皆由 `apiFetch` 轉為 `ApiError` 拋出。
 */
export function listHouses(
  query: HouseListQuery = {},
  signal?: AbortSignal,
): Promise<HouseListResponse> {
  return apiFetch<HouseListResponse>(`${HOUSES_PATH}${buildHouseQueryString(query)}`, { signal });
}

/**
 * 強制拆除指定房屋並回收屋內物件。
 *
 * 房屋不存在回 `404`、ECS 橋接不可用或拆除失敗回 `503`；
 * 成功時後端回傳回收摘要，稽核日誌由後端自動寫入。
 */
export function demolishHouse(
  id: string | number,
  options: DemolishHouseOptions = {},
): Promise<HouseDemolitionResult> {
  const params = new URLSearchParams();
  if (options.refund_to_bank !== undefined) {
    params.set('refund_to_bank', options.refund_to_bank ? 'true' : 'false');
  }

  const serialized = params.toString();
  const query = serialized.length === 0 ? '' : `?${serialized}`;

  return apiFetch<HouseDemolitionResult>(`${housePath(id)}${query}`, {
    method: 'DELETE',
    timeoutMs: 30_000,
    signal: options.signal,
  });
}

/** 取得老化狀態的繁體中文標籤（未知值原樣回傳）。 */
export function houseAgingLabel(state: string): string {
  return state in HOUSE_AGING_LABELS
    ? HOUSE_AGING_LABELS[state as HouseAgingState]
    : state;
}
