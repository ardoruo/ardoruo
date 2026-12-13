import { apiFetch } from './client';

/** 可由管理後台熱更新的遊戲全域參數（對齊後端 `GameRuntimeConfig`）。 */
export interface GameConfig {
  /** 單一技能上限 */
  skill_cap: number;
  /** 屬性總量上限 */
  stat_cap: number;
  /** 技能成長倍率 */
  skill_gain_multiplier: number;
  /** 謀殺計數完全衰減所需時數 */
  murder_decay_hours: number;
  /** 世界自動存檔間隔秒數 */
  world_save_interval_secs: number;
  /** 地上物品自動回收秒數（0 代表停用自動回收） */
  item_decay_secs: number;
}

/** 備份 manifest（對齊後端 `BackupManifest`，即 `<backup_id>.manifest.json`）。 */
export interface BackupManifest {
  backup_id: string;
  /** 建立時間的 Unix 時間戳（毫秒） */
  created_at_ms: number;
  /** 備份來源 SQLite 主檔路徑 */
  source_path: string;
  file_name: string;
  size_bytes: number;
  /** 備份檔的 MD5 檢查碼 */
  checksum_md5: string;
  /** `PRAGMA integrity_check` 結果，正常為 `"ok"` */
  sqlite_integrity: string;
  schema_version: number;
}

/**
 * `POST /api/v1/system/save` 回應主體。
 *
 * 後端以 `#[serde(flatten)]` 攤平 manifest，因此欄位與 [`BackupManifest`]
 * 同層，另附各階段耗時（毫秒）。
 */
export interface ManualSaveResult extends BackupManifest {
  /** 端到端總耗時（毫秒） */
  total_duration_ms: number;
  /** ECS 派發增量快照耗時（毫秒） */
  world_save_duration_ms: number;
  /** 背景快照與 SQLite WAL checkpoint 落盤耗時（毫秒） */
  flush_duration_ms: number;
  /** `VACUUM INTO` 熱備份與完整性檢查耗時（毫秒） */
  backup_duration_ms: number;
}

/** 全域參數端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const GAME_CONFIG_PATH = '/v1/config/game';
/** 手動存檔／熱備份端點路徑。 */
export const MANUAL_SAVE_PATH = '/v1/system/save';
/** 備份清單端點路徑。 */
export const BACKUPS_PATH = '/v1/system/backups';

/** 手動存檔需等待 ECS 存檔、WAL flush 與 `VACUUM INTO`，故放寬逾時。 */
export const MANUAL_SAVE_TIMEOUT_MS = 120_000;

/**
 * 取得當前遊戲全域參數。
 *
 * 後端未寫入任何紀錄時回傳預設值；儲存未初始化或讀取失敗時，`apiFetch`
 * 會以 `ApiError`（`503`／`500`）拋出，交由呼叫端呈現錯誤。
 */
export function getGameConfig(signal?: AbortSignal): Promise<GameConfig> {
  return apiFetch<GameConfig>(GAME_CONFIG_PATH, { signal });
}

/**
 * 更新遊戲全域參數（完整物件）。
 *
 * 後端先以 `validate()` 檢查範圍（非法值回 `400`），再寫入 SQLite 並熱套用
 * 至 ECS，回傳實際套用的設定。
 */
export function updateGameConfig(config: GameConfig, signal?: AbortSignal): Promise<GameConfig> {
  return apiFetch<GameConfig>(GAME_CONFIG_PATH, {
    method: 'PUT',
    json: config,
    signal,
  });
}

/**
 * 觸發一次完整世界存檔與 SQLite 熱備份。
 *
 * 已有另一筆備份執行中時後端回 `409 Conflict`，ECS 未回應回 `503`，
 * 兩者皆由 `apiFetch` 轉為 `ApiError` 拋出。
 */
export function triggerManualSave(signal?: AbortSignal): Promise<ManualSaveResult> {
  return apiFetch<ManualSaveResult>(MANUAL_SAVE_PATH, {
    method: 'POST',
    timeoutMs: MANUAL_SAVE_TIMEOUT_MS,
    signal,
  });
}

/** 列出備份目錄中的所有 manifest（後端已依 `created_at_ms` 新到舊排序）。 */
export function listBackups(signal?: AbortSignal): Promise<BackupManifest[]> {
  return apiFetch<BackupManifest[]>(BACKUPS_PATH, { signal });
}
