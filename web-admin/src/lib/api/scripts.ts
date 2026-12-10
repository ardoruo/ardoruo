import { ApiError, apiFetch } from './client';

/** 腳本分類（對齊後端 `ScriptCategory` 的 snake_case 序列化）。 */
export type ScriptCategory = 'core' | 'custom' | 'system';

/** 腳本載入狀態（對齊後端 `ScriptStatus` 的 snake_case 序列化）。 */
export type ScriptLoadStatus = 'loaded' | 'compile_error' | 'disabled';

/** 前端狀態燈號：載入成功（綠）／編譯錯誤（紅）／已停用（灰）。 */
export type ScriptStatusLight = 'green' | 'red' | 'gray';

/** 腳本列表項目（對齊後端 `ScriptSummary`）。 */
export interface ScriptSummary {
  /** 正規化後的相對腳本 ID（例如 `custom/arena.rhai`） */
  id: string;
  /** 檔名（ID 最後一段，例如 `arena.rhai`） */
  name: string;
  /** 相對於 `scripts/` 根目錄的路徑 */
  relative_path: string;
  category: ScriptCategory;
  status: ScriptLoadStatus;
  status_light: ScriptStatusLight;
  /** 是否為內核保護腳本（`core`／`system`） */
  is_core: boolean;
  /** 平均執行耗時（毫秒） */
  average_execution_ms: number;
  /** 累計執行次數 */
  total_executions: number;
  /** 最後一次載入（或載入嘗試）的 Unix 毫秒時間戳；從未載入時為 `null` */
  last_loaded_at_ms: number | null;
  /** 最近一次編譯或載入錯誤訊息；正常時為 `null` */
  error: string | null;
}

/** 單一腳本詳情（列表摘要 + 原始碼內容）。 */
export interface ScriptDetail extends ScriptSummary {
  /** 腳本原始碼內容 */
  content: string;
  /** 原始碼位元組數（UTF-8） */
  size_bytes: number;
  /** 內容的 SHA256（小寫十六進位）；未計算時為 `null` */
  sha256: string | null;
}

/**
 * 編譯錯誤診斷（對齊後端 `ScriptCompileDiagnostic`）。
 *
 * 後端目前將診斷以格式化字串放在錯誤回應的 `details` 欄位
 * （`第 N 行，第 M 欄：訊息`），可透過 [`parseScriptCompileDiagnostic`] 解析。
 */
export interface ScriptCompileDiagnostic {
  /** 錯誤起始行號（1-based）；後端無法定位時為 `0` */
  line: number;
  /** 錯誤起始欄號（1-based）；後端無法定位時為 `0` */
  column: number;
  /** 錯誤摘要（不含位置後綴） */
  message: string;
}

/** 新增／更新腳本的請求主體（對齊後端 `ScriptWritePayload`）。 */
export interface ScriptWritePayload {
  /** 相對腳本 ID；`createScript` 必填（僅限 `custom/` 下），`updateScript` 以路徑參數為準 */
  id?: string;
  /** 完整 Rhai 原始碼內容 */
  content: string;
}

/** 新增／更新腳本的成功結果（對齊後端 `ScriptMutationResponse`）。 */
export interface ScriptMutationResult extends ScriptSummary {
  /** 純編譯耗時（毫秒） */
  compile_time_ms: number;
  /** 寫入內容的 SHA256（小寫十六進位） */
  sha256: string;
  /** 舊版備份路徑；新腳本或未備份時為 `null` */
  backup_path: string | null;
}

/** 啟用／停用切換的成功結果（對齊後端 `ScriptToggleResponse`）。 */
export interface ScriptToggleResult extends ScriptSummary {
  /** 切換後是否為啟用狀態 */
  enabled: boolean;
}

/** 腳本端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const SCRIPTS_PATH = '/v1/scripts';

/**
 * 組合腳本端點路徑：保留 `/` 作為路徑分隔，僅逐段編碼以避免特殊字元破壞 URL。
 */
export function scriptPath(id: string): string {
  const normalized = id.replace(/^\/+/, '');
  const encoded = normalized
    .split('/')
    .map((segment) => encodeURIComponent(segment))
    .join('/');

  return `${SCRIPTS_PATH}/${encoded}`;
}

/**
 * 取得所有腳本摘要（依 ID 排序）。
 *
 * 腳本服務未掛載時後端回傳 `503`，由 `apiFetch` 轉為 `ApiError` 拋出。
 */
export function listScripts(signal?: AbortSignal): Promise<ScriptSummary[]> {
  return apiFetch<ScriptSummary[]>(SCRIPTS_PATH, { signal });
}

/** 取得單一腳本詳情（含原始碼）；不存在回 `404`、路徑逃逸回 `403`。 */
export function getScript(id: string, signal?: AbortSignal): Promise<ScriptDetail> {
  return apiFetch<ScriptDetail>(scriptPath(id), { signal });
}

/**
 * 建立自訂腳本（僅允許 `scripts/custom/` 下的 `.rhai`）。
 *
 * 流程包含預編譯檢查與熱載入，故放寬逾時；重複檔名回 `409`。
 */
export function createScript(
  payload: ScriptWritePayload,
  signal?: AbortSignal,
): Promise<ScriptMutationResult> {
  return apiFetch<ScriptMutationResult>(SCRIPTS_PATH, {
    method: 'POST',
    json: payload,
    timeoutMs: 30_000,
    signal,
  });
}

/**
 * 更新既有腳本並熱重載。
 *
 * 語法錯誤時後端回 `422`（`code` 為 `unprocessable_entity`），可用
 * [`parseScriptCompileDiagnostic`] 擷取精準行列號。
 */
export function updateScript(
  id: string,
  content: string,
  signal?: AbortSignal,
): Promise<ScriptMutationResult> {
  return apiFetch<ScriptMutationResult>(scriptPath(id), {
    method: 'PUT',
    json: { content } satisfies ScriptWritePayload,
    timeoutMs: 30_000,
    signal,
  });
}

/** 切換非內核腳本的啟用／停用狀態；內核腳本一律回 `403`。 */
export function toggleScript(id: string, signal?: AbortSignal): Promise<ScriptToggleResult> {
  return apiFetch<ScriptToggleResult>(`${scriptPath(id)}/toggle`, {
    method: 'PATCH',
    timeoutMs: 30_000,
    signal,
  });
}

/** 刪除自訂腳本；內核腳本一律回 `403`，成功時後端回 `204 No Content`。 */
export async function deleteScript(id: string, signal?: AbortSignal): Promise<void> {
  await apiFetch<null>(scriptPath(id), { method: 'DELETE', signal });
}

const COMPILE_DIAGNOSTIC_PATTERN = /^第\s*(\d+)\s*行[，,]\s*第\s*(\d+)\s*欄[：:]\s*([\s\S]*)$/;

/**
 * 從預編譯失敗的 `ApiError` 擷取結構化診斷。
 *
 * 僅在錯誤為 `422` 且 `details` 符合後端格式化字串時回傳診斷，其餘回傳 `null`。
 */
export function parseScriptCompileDiagnostic(error: unknown): ScriptCompileDiagnostic | null {
  if (!(error instanceof ApiError) || error.status !== 422) {
    return null;
  }

  if (typeof error.details !== 'string') {
    return null;
  }

  const matched = COMPILE_DIAGNOSTIC_PATTERN.exec(error.details.trim());
  if (matched === null) {
    return null;
  }

  const [, line, column, message] = matched;
  return {
    line: Number.parseInt(line, 10),
    column: Number.parseInt(column, 10),
    message: message.trim(),
  };
}
