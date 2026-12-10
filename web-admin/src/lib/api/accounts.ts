import { apiFetch } from './client';
import type { HouseAgingState } from './houses';

/** 帳號狀態（對齊後端 `AccountStatus` 的 PascalCase 序列化）。 */
export type AccountStatus = 'Active' | 'Banned' | 'Suspended' | 'Inactive';

/** 帳號權限等級（對齊後端 `AccountAccessLevel` 的 PascalCase 序列化）。 */
export type AccountAccessLevel =
  | 'Player'
  | 'Counselor'
  | 'GameMaster'
  | 'Seer'
  | 'Administrator'
  | 'Owner';

/** 帳號狀態的繁體中文顯示名稱。 */
export const ACCOUNT_STATUS_LABELS: Readonly<Record<AccountStatus, string>> = {
  Active: '正常',
  Banned: '已封禁',
  Suspended: '停權中',
  Inactive: '未啟用',
};

/** 權限等級的繁體中文顯示名稱。 */
export const ACCOUNT_ACCESS_LEVEL_LABELS: Readonly<Record<AccountAccessLevel, string>> = {
  Player: '玩家',
  Counselor: '顧問',
  GameMaster: '遊戲管理員',
  Seer: '先知',
  Administrator: '管理員',
  Owner: '擁有者',
};

/** 帳號列表預設每頁筆數（與後端 `DEFAULT_ACCOUNT_PAGE_SIZE` 一致）。 */
export const DEFAULT_ACCOUNT_PAGE_SIZE = 20;

/** 帳號列表每頁筆數上限（與後端 `MAX_ACCOUNT_PAGE_SIZE` 一致）。 */
export const MAX_ACCOUNT_PAGE_SIZE = 200;

/** 踢線未提供原因時後端採用的預設系統訊息。 */
export const DEFAULT_KICK_REASON = '管理員已將你踢出遊戲';

/** 全服廣播訊息長度上限（Unicode 字元數，與後端一致）。 */
export const MAX_BROADCAST_MESSAGE_CHARS = 256;

/** 全服廣播未指定字色時後端採用的預設 Hue。 */
export const DEFAULT_BROADCAST_HUE = 0x03b2;

/** 角色摘要（對齊後端 `CharacterDto`）。 */
export interface CharacterSummary {
  /** 角色名稱 */
  name: string;
  /** 角色網絡序列號 */
  entity_id: number;
  /** 建立時間（Unix 秒） */
  created_at: number;
  /** 最後登入時間（Unix 秒） */
  last_played: number;
  /** 累計遊玩秒數 */
  total_play_time: number;
  /** 是否已軟刪除 */
  deleted: boolean;
  /** 目前是否在線（已刪除角色一律為 `false`） */
  online: boolean;
}

/** 角色顯示狀態分組：在線 → 離線 → 已刪除。 */
export type CharacterPresence = 'online' | 'offline' | 'deleted';

/** 取得角色的顯示狀態分組。 */
export function characterPresence(character: CharacterSummary): CharacterPresence {
  if (character.deleted) {
    return 'deleted';
  }

  return character.online ? 'online' : 'offline';
}

const CHARACTER_PRESENCE_RANK: Readonly<Record<CharacterPresence, number>> = {
  online: 0,
  offline: 1,
  deleted: 2,
};

/**
 * 依「在線 → 離線 → 已刪除」排序角色清單。
 *
 * 同狀態內以最後登入時間新到舊排序，再以名稱升冪作為穩定決勝鍵；
 * 與後端帳號清單 DTO 的排序規則一致，確保展開列表不會跳動。
 */
export function sortCharacters(characters: readonly CharacterSummary[]): CharacterSummary[] {
  return [...characters].sort((left, right) => {
    const rank =
      CHARACTER_PRESENCE_RANK[characterPresence(left)] -
      CHARACTER_PRESENCE_RANK[characterPresence(right)];
    if (rank !== 0) {
      return rank;
    }

    if (right.last_played !== left.last_played) {
      return right.last_played - left.last_played;
    }

    return left.name.localeCompare(right.name, 'zh-TW');
  });
}

/** 帳號摘要（對齊後端 `AccountDto`；後端已遮蔽密碼與會話欄位）。 */
export interface AccountSummary {
  /** 帳號 ID（使用者名稱） */
  username: string;
  /** 電子郵件 */
  email: string;
  /** 建立時間（Unix 秒） */
  created_at: number;
  /** 最後登入時間（Unix 秒） */
  last_login: number;
  /** 帳號狀態 */
  status: AccountStatus;
  /** 權限等級 */
  access_level: AccountAccessLevel;
  /** 角色摘要清單 */
  characters: CharacterSummary[];
  /** 最近登入 IP 清單 */
  ip_addresses: string[];
  /** 連續登入失敗次數 */
  failed_attempts: number;
  /** 最後一次登入失敗時間（Unix 秒） */
  last_failed_attempt: number;
}

/** `GET /api/v1/accounts` 查詢參數。 */
export interface AccountListQuery {
  /** 帳號名稱／電子郵件關鍵字 */
  q?: string;
  /** 頁碼（從 1 開始） */
  page?: number;
  /** 每頁筆數（1–200） */
  page_size?: number;
}

/** 帳號分頁查詢回應（對齊後端 `AccountListResponse`）。 */
export interface AccountListResponse {
  /** 符合條件的帳號總數 */
  total: number;
  /** 實際套用的頁碼 */
  page: number;
  /** 實際套用的每頁筆數 */
  page_size: number;
  /** 當頁帳號摘要 */
  accounts: AccountSummary[];
}

/** `PATCH /api/v1/accounts/{id}` 請求主體；至少需提供其中一項。 */
export interface UpdateAccountPayload {
  /** 目標帳號狀態（`Banned` 封號、`Active` 解封） */
  status?: AccountStatus;
  /** 目標權限等級 */
  access_level?: AccountAccessLevel;
}

/** 帳號更新回應（對齊後端 `AccountUpdateResponse`）。 */
export interface AccountUpdateResponse {
  /** 更新後的帳號摘要 */
  account: AccountSummary;
  /** 封號時實際踢除的線上會話數 */
  kicked_sessions: number;
  /** 踢線未完成時的原因；成功或未觸發時省略 */
  kick_warning?: string | null;
}

/** 角色技能鎖定狀態（對齊後端 `CharacterSkillLock`）。 */
export type CharacterSkillLock = 'up' | 'down' | 'locked';

/** 角色基礎屬性（對齊後端 `CharacterStats`）。 */
export interface CharacterStats {
  strength: number;
  dexterity: number;
  intelligence: number;
  hit_points: number;
  max_hit_points: number;
  mana: number;
  max_mana: number;
  stamina: number;
  max_stamina: number;
}

/** 單一技能摘要（對齊後端 `CharacterSkill`）。 */
export interface CharacterSkill {
  /** 技能索引（ClassicUO 標準 0..=57） */
  id: number;
  /** 技能名稱 */
  name: string;
  /** 目前技能值 */
  value: number;
  /** 技能上限 */
  cap: number;
  /** 鎖定狀態 */
  lock_state: CharacterSkillLock;
}

/** 角色座標（對齊後端 `CharacterLocation`）。 */
export interface CharacterLocation {
  /** 地圖 ID */
  map_id: number;
  /** X 座標 */
  x: number;
  /** Y 座標 */
  y: number;
  /** Z 座標 */
  z: number;
}

/** 背包／銀行單一物件摘要（對齊後端 `CharacterItemSummary`）。 */
export interface CharacterItemSummary {
  /** 物件網絡序列號；僅舊版存檔尚未補齊時省略 */
  serial?: number | null;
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
  /** 單件重量 */
  weight: number;
  /** 容器內 X 位置 */
  container_x?: number | null;
  /** 容器內 Y 位置 */
  container_y?: number | null;
}

/** 角色名下房屋摘要（對齊後端 `CharacterHouseSummary`）。 */
export interface CharacterHouseSummary {
  /** 房屋持久化 ID */
  house_id: number;
  /** 房屋 Multi 主實體序列號 */
  house_serial: number;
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
  /** Secure 儲物箱物件數 */
  secure_count: number;
}

/** 角色全維度詳情（對齊後端 `CharacterDetailDto`）。 */
export interface CharacterDetail {
  /** 角色持久化實體 ID */
  character_id: number;
  /** 角色網絡序列號（房屋擁有者比對鍵） */
  owner_serial: number;
  /** 角色名稱 */
  name: string;
  /** 所屬帳號名稱 */
  account_name: string;
  /** 是否線上 */
  online: boolean;
  /** 基礎屬性 */
  stats: CharacterStats;
  /** 技能清單 */
  skills: CharacterSkill[];
  /** 座標 */
  location: CharacterLocation;
  /** 背包金幣 */
  backpack_gold: number;
  /** 銀行金幣 */
  bank_gold: number;
  /** 背包與銀行金幣合計 */
  total_gold: number;
  /** 裝備欄物件 */
  equipped_items: CharacterItemSummary[];
  /** 背包物件 */
  backpack_items: CharacterItemSummary[];
  /** 銀行物件 */
  bank_items: CharacterItemSummary[];
  /** 名下房屋 */
  houses: CharacterHouseSummary[];
}

/** `POST /api/v1/players/{id}/kick` 請求主體（可省略）。 */
export interface KickPlayerPayload {
  /** 斷線原因（同時作為系統訊息內容；空白時採用 [`DEFAULT_KICK_REASON`]） */
  reason?: string;
}

/** 踢線結果（對齊後端 `KickPlayerResponse`）。 */
export interface KickPlayerResponse {
  /** 目標角色持久化實體 ID */
  character_id: number;
  /** 實際送出斷線指令的會話數 */
  kicked_sessions: number;
  /** 實際套用的斷線原因 */
  reason: string;
}

/**
 * 已刪除角色「清空全部信息」結果（對齊後端 `CharacterCleanupSummary`）。
 *
 * 僅能對已軟刪除且離線的角色執行；未刪除或仍在線時後端回傳 `409 Conflict`。
 */
export interface CharacterPurgeSummary {
  /** 角色持久化實體 ID */
  character_id: number;
  /** 角色名稱 */
  character_name: string;
  /** 所屬帳號名稱 */
  account_name: string;
  /** 是否移除角色實體存檔 */
  entity_data_removed: boolean;
  /** 是否移除帳號下的角色紀錄 */
  character_record_removed: boolean;
  /** 移除的背包／銀行／裝備物品快照件數 */
  inventory_items_removed: number;
  /** 移除的房屋數 */
  houses_removed: number;
  /** 移除的房屋附屬組件數 */
  house_components_removed: number;
  /** 移除的房屋 Lockdown 容器關聯數 */
  house_lockdowns_removed: number;
  /** 移除的房屋 Secure 容器關聯數 */
  house_secures_removed: number;
  /** 移除的船隻數 */
  ships_removed: number;
  /** 移除的獸欄寵物數 */
  stabled_pets_removed: number;
  /** 是否清除任務進度資料 */
  quest_data_cleared: boolean;
}

/**
 * `POST /api/v1/players/{id}/rescue` 請求主體（可省略）。
 *
 * 全部欄位缺省時採用 Britain 安全點 `(1438, 1695, 0, map 0)`；
 * 一旦提供任一欄位，`x` 與 `y` 必須同時存在。
 */
export interface RescuePlayerPayload {
  /** 目標 X 座標 */
  x?: number;
  /** 目標 Y 座標 */
  y?: number;
  /** 目標 Z 高度 */
  z?: number;
  /** 目標地圖 ID（`0..=5`） */
  map_id?: number;
}

/** 救援傳送結果（對齊後端 `RescuePlayerResponse`）。 */
export interface RescuePlayerResponse {
  /** 目標角色持久化實體 ID */
  character_id: number;
  /** 實際送達的地圖 ID */
  map_id: number;
  /** 實際送達的 X 座標 */
  x: number;
  /** 實際送達的 Y 座標 */
  y: number;
  /** 實際送達的 Z 高度 */
  z: number;
}

/** `POST /api/v1/world/broadcast` 請求主體。 */
export interface BroadcastPayload {
  /** 廣播訊息內容（去除前後空白後 1–256 字元） */
  message: string;
  /** 選填字色（Hue；缺省 [`DEFAULT_BROADCAST_HUE`]） */
  hue?: number;
}

/** 全服廣播結果（對齊後端 `BroadcastResponse`）。 */
export interface BroadcastResponse {
  /** 實際送達的 `InGame` 會話數 */
  delivered_count: number;
  /** 實際套用的字色（Hue） */
  hue: number;
}

/** 帳號端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const ACCOUNTS_PATH = '/v1/accounts';
/** 角色端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const CHARACTERS_PATH = '/v1/characters';
/** 線上玩家干預端點前綴（相對 `apiFetch` 的 Base URL `/api`）。 */
export const PLAYERS_PATH = '/v1/players';
/** 世界級操作端點前綴（相對 `apiFetch` 的 Base URL `/api`）。 */
export const WORLD_PATH = '/v1/world';

/** 組合單一帳號端點路徑。 */
export function accountPath(id: string): string {
  return `${ACCOUNTS_PATH}/${encodeURIComponent(id.trim())}`;
}

/** 組合單一角色端點路徑；ID 支援十進位、`0x` 十六進位與 `character:` 前綴。 */
export function characterPath(id: string | number): string {
  return `${CHARACTERS_PATH}/${encodeURIComponent(String(id).trim())}`;
}

/** 組合線上玩家干預端點路徑（`action` 為 `kick`／`rescue`）。 */
export function playerActionPath(
  id: string | number,
  action: 'kick' | 'rescue',
): string {
  return `${PLAYERS_PATH}/${encodeURIComponent(String(id).trim())}/${action}`;
}

function buildAccountQueryString(query: AccountListQuery): string {
  const params = new URLSearchParams();
  const keyword = query.q?.trim();

  if (keyword !== undefined && keyword.length > 0) {
    params.set('q', keyword);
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
 * 查詢帳號分頁列表（`q` 同時比對帳號名稱與電子郵件）。
 *
 * 帳號儲存未初始化回 `503`，由 `apiFetch` 轉為 `ApiError` 拋出。
 */
export function listAccounts(
  query: AccountListQuery = {},
  signal?: AbortSignal,
): Promise<AccountListResponse> {
  return apiFetch<AccountListResponse>(`${ACCOUNTS_PATH}${buildAccountQueryString(query)}`, {
    signal,
  });
}

/**
 * 更新帳號狀態或權限等級（至少提供一項，否則後端回 `400`）。
 *
 * 設定為 `Banned` 時後端會一併踢除該帳號的線上會話，並回傳
 * `kicked_sessions` 與可能的 `kick_warning`。
 */
export function updateAccount(
  id: string,
  payload: UpdateAccountPayload,
  signal?: AbortSignal,
): Promise<AccountUpdateResponse> {
  return apiFetch<AccountUpdateResponse>(accountPath(id), {
    method: 'PATCH',
    json: payload,
    timeoutMs: 15_000,
    signal,
  });
}

/**
 * 取得角色全維度詳情（屬性、技能、座標、背包／銀行物件與名下房屋）。
 *
 * 角色不存在回 `404`、聚合服務未初始化回 `503`。
 */
export function getCharacter(
  id: string | number,
  signal?: AbortSignal,
): Promise<CharacterDetail> {
  return apiFetch<CharacterDetail>(characterPath(id), { signal });
}

/**
 * 清空指定「已刪除」角色的全部持久化資料（不可復原）。
 *
 * 角色仍在線、尚未刪除或不存在時回 `4xx`；橋接不可用或清理失敗回 `5xx`。
 * 成功時回傳各類資料的清理數量摘要。
 */
export function purgeCharacter(
  id: string | number,
  signal?: AbortSignal,
): Promise<CharacterPurgeSummary> {
  return apiFetch<CharacterPurgeSummary>(`${characterPath(id)}/purge`, {
    method: 'POST',
    timeoutMs: 30_000,
    signal,
  });
}

/**
 * 踢除指定線上角色。
 *
 * 角色離線或 ECS 拒絕執行回 `404`，橋接不可用回 `503`。
 */
export function kickPlayer(
  id: string | number,
  payload: KickPlayerPayload = {},
  signal?: AbortSignal,
): Promise<KickPlayerResponse> {
  return apiFetch<KickPlayerResponse>(playerActionPath(id, 'kick'), {
    method: 'POST',
    json: payload,
    signal,
  });
}

/**
 * 將指定線上角色救援傳送至安全座標（缺省為 Britain 安全點）。
 *
 * 自訂座標缺少 `x` 或 `y`、地圖無效時回 `400`；角色離線回 `404`。
 */
export function rescuePlayer(
  id: string | number,
  payload: RescuePlayerPayload = {},
  signal?: AbortSignal,
): Promise<RescuePlayerResponse> {
  return apiFetch<RescuePlayerResponse>(playerActionPath(id, 'rescue'), {
    method: 'POST',
    json: payload,
    signal,
  });
}

/**
 * 向所有 `InGame` 會話發送全服廣播。
 *
 * 訊息為空或超過 [`MAX_BROADCAST_MESSAGE_CHARS`] 字元回 `400`；
 * 橋接不可用回 `503`。成功時回傳實際送達人數與套用字色。
 */
export function broadcastMessage(
  payload: BroadcastPayload,
  signal?: AbortSignal,
): Promise<BroadcastResponse> {
  return apiFetch<BroadcastResponse>(`${WORLD_PATH}/broadcast`, {
    method: 'POST',
    json: payload,
    signal,
  });
}
