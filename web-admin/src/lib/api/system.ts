import { apiFetch } from './client';

/** ECS Tick 耗時快照（毫秒）。 */
export interface TickLatencySnapshot {
  /** 目前視窗內的有效樣本數 */
  sample_count: number;
  /** 視窗內平均耗時（毫秒） */
  average_ms: number;
  /** 視窗內 P95 耗時（毫秒） */
  p95_ms: number;
  /** 視窗內最大耗時（毫秒） */
  max_ms: number;
}

/** SQLite 主檔與 `-wal` / `-shm` 檔案大小（位元組）。 */
export interface SqliteFileSizes {
  main_bytes: number;
  wal_bytes: number;
  shm_bytes: number;
  total_bytes: number;
}

/** 最近一次世界存檔的狀態。 */
export interface SaveMetricsSnapshot {
  /** 最近一次成功存檔完成的 Unix 時間戳（毫秒）；從未存檔時為 `null` */
  last_saved_at_unix_ms: number | null;
  /** 最近一次存檔耗時（毫秒）；從未存檔時為 0 */
  last_duration_ms: number;
}

/** 對齊後端 `GET /api/v1/system/metrics` 的回應主體。 */
export interface SystemMetrics {
  /** 全域 CPU 使用率（百分比，0–100；全邏輯核心平均） */
  cpu_usage_percent: number;
  /** ArdorUO 進程 CPU 使用率（單核百分比，多核滿載可能超過 100） */
  process_cpu_usage_percent: number;
  /** 主機邏輯 CPU 核心數；0 代表平台未回報 */
  logical_cpu_count: number;
  /** 本程序常駐記憶體位元組數（RSS） */
  process_memory_bytes: number;
  /** 系統總記憶體位元組數 */
  system_total_memory_bytes: number;
  /** 系統已使用記憶體位元組數 */
  system_used_memory_bytes: number;
  /** 目前線上玩家數 */
  connected_players: number;
  /** 世界實體總數 */
  entity_count: number;
  tick: TickLatencySnapshot;
  sqlite: SqliteFileSizes;
  last_save: SaveMetricsSnapshot;
}

/** 系統指標端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const SYSTEM_METRICS_PATH = '/v1/system/metrics';

/**
 * 取得系統即時指標。
 *
 * ECS 未在橋接超時內回應時後端回傳 `503`，SQLite 檔案讀取失敗回傳 `500`，
 * 兩者皆會由 `apiFetch` 轉為 `ApiError` 拋出，交由呼叫端呈現錯誤訊息。
 */
export function fetchSystemMetrics(signal?: AbortSignal): Promise<SystemMetrics> {
  return apiFetch<SystemMetrics>(SYSTEM_METRICS_PATH, {
    timeoutMs: 6_000,
    signal,
  });
}

/** 系統已使用記憶體百分比（0–100）；總量為 0 時回傳 0。 */
export function systemMemoryUsagePercent(metrics: SystemMetrics): number {
  if (metrics.system_total_memory_bytes <= 0) {
    return 0;
  }

  return (metrics.system_used_memory_bytes / metrics.system_total_memory_bytes) * 100;
}

/**
 * ArdorUO 進程 CPU 使用率換算為全機占比（0–100）。
 *
 * `process_cpu_usage_percent` 為單核基準，多核滿載可能超過 100；除以邏輯核心數
 * 後才能與 `cpu_usage_percent`（全核心平均）比較。核心數未知（0）時回傳原始值。
 */
export function processCpuSharePercent(metrics: SystemMetrics): number {
  const raw = Number.isFinite(metrics.process_cpu_usage_percent)
    ? Math.max(0, metrics.process_cpu_usage_percent)
    : 0;

  return metrics.logical_cpu_count > 0 ? raw / metrics.logical_cpu_count : raw;
}
