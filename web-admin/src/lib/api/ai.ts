import { apiFetch } from './client';

/** 三階 NPC AI 決策模式（對齊後端 `AiTierMode` 的 snake_case 序列化）。 */
export type AiTierMode = 'utility_ai' | 'goap' | 'llm_light_gbm';

/** Utility AI 回應曲線（對齊後端 `AiResponseCurve` 的外部標籤序列化）。 */
export type AiResponseCurve =
  | 'linear'
  | 'quadratic'
  | 'inverse_linear'
  | 'inverse_quadratic'
  | 'sigmoid'
  | { step: { threshold: number } };

/** Utility AI 權重與曲線參數（對齊後端 `UtilityAiParams`）。 */
export interface UtilityAiParams {
  /** 攻擊權重（0–1） */
  attack_weight: number;
  /** 逃跑權重（0–1） */
  flee_weight: number;
  /** 治療權重（0–1） */
  heal_weight: number;
  /** 巡邏權重（0–1） */
  patrol_weight: number;
  /** 曲線係數（0.1–8） */
  curve_coefficient: number;
  response_curve: AiResponseCurve;
}

/** GOAP 可規劃目標（對齊後端 `GoapGoal`）。 */
export type GoapGoal =
  | 'idle'
  | 'wander'
  | 'patrol'
  | 'attack'
  | 'flee'
  | 'heal'
  | 'loot'
  | 'follow'
  | 'return_home';

/** 單一 GOAP 目標與優先級。 */
export interface GoapGoalPriority {
  goal: GoapGoal;
  /** 優先級（1–100，越高越先規劃） */
  priority: number;
}

/** GOAP 規劃參數（對齊後端 `GoapParams`）。 */
export interface GoapParams {
  /** 目標優先級清單（非空、最多 32 項、目標不可重複） */
  goals: GoapGoalPriority[];
  /** 最大規劃深度（1–32） */
  max_plan_depth: number;
}

/** LLM + LightGBM 推論參數（對齊後端 `LlmLightGbmParams`）。 */
export interface LlmLightGbmParams {
  /** 觸發 LLM 推論的半徑（格，1–64） */
  trigger_radius_tiles: number;
  /** 同一 NPC 兩次 LLM 推論的最小間隔秒數（0–3600） */
  llm_cooldown_secs: number;
  /** LightGBM 快速分類的最低信心門檻（0–1） */
  lightgbm_confidence_threshold: number;
}

/** 統一 NPC AI 設定（單體級或範本級皆可承載，對齊後端 `NpcAiConfig`）。 */
export interface NpcAiConfig {
  mode: AiTierMode;
  utility_ai: UtilityAiParams;
  goap: GoapParams;
  llm_lightgbm: LlmLightGbmParams;
}

/** 智能 NPC 清單項目（對齊後端 `AiNpcSnapshot`）。 */
export interface NpcAiSummary {
  /** 網絡序列號；無序列號實體為 `0` */
  serial: number;
  /** ECS 實體位元識別碼 */
  entity_id: number;
  name: string;
  template_id: string;
  mode: AiTierMode;
  map_id: number;
  x: number;
  y: number;
  z: number;
  /** 最近目標的網絡序列號 */
  recent_target: number | null;
  /** 最近目標最後已知位置 `[x, y]` */
  recent_target_position: [number, number] | null;
  /** LightGBM 意圖分數（非 LLM 模式為 0） */
  lightgbm_intent_score: number;
  decision_source: string;
  behavior: string;
  decision_summary: string;
  /** 最近一次推論耗時（毫秒） */
  inference_ms: number;
  /** 最近決策時間（Unix 毫秒） */
  last_decision_at_ms: number;
}

/** 三模式各自活躍 NPC 數（對齊後端 `AiModeNpcCounts`）。 */
export interface AiModeNpcCounts {
  utility_ai: number;
  goap: number;
  llm_light_gbm: number;
}

/** 各模式決策次數與平均耗時（對齊後端 `AiModeDecisionLatency`）。 */
export interface AiModeDecisionLatency {
  utility_ai_avg_ms: number;
  goap_avg_ms: number;
  llm_light_gbm_avg_ms: number;
  utility_ai_decisions: number;
  goap_decisions: number;
  llm_light_gbm_decisions: number;
}

/** 三階 AI 統計快照（對齊後端 `AiMetricsSnapshot`）。 */
export interface AiMetricsSnapshot {
  active_npcs: AiModeNpcCounts;
  decision_latency: AiModeDecisionLatency;
  /** LLM 近 60 秒呼叫次數（即每分鐘頻率） */
  llm_calls_per_minute: number;
  llm_calls_total: number;
  concurrent_in_flight: number;
  max_concurrent: number;
  circuit_fallback_total: number;
}

/** 執行期 LLM 配額狀態（對齊後端 `AiQuotaRuntimeStatus`）。 */
export interface AiQuota {
  max_concurrent: number;
  max_requests_per_second: number;
  max_tokens_per_second: number;
  window_millis: number;
  in_flight: number;
  available_permits: number;
  inference_timeout_millis: number;
}

/** 可線上熱調整並持久化的配額設定（對齊後端 `AiQuotaSettings`）。 */
export interface AiQuotaSettings {
  /** 最大併發推論數（至少 1） */
  max_concurrent: number;
  /** 每秒最大請求數（至少 1） */
  max_requests_per_second: number;
  /** 單次 LLM 推論超時（毫秒，至少 1） */
  inference_timeout_millis: number;
}

/** 熔斷器狀態（對齊後端 `AiCircuitState`）。 */
export type AiCircuitState = 'closed' | 'open' | 'half_open';

/** 熔斷器設定（對齊後端 `AiCircuitBreakerConfig`）。 */
export interface AiCircuitBreakerConfig {
  failure_threshold: number;
  open_duration_millis: number;
  half_open_max_probes: number;
  inference_timeout_millis: number;
}

/** 熔斷與降級指標（對齊後端 `AiCircuitMetrics`）。 */
export interface AiCircuitMetrics {
  llm_successes: number;
  llm_failures: number;
  timeouts: number;
  quota_rejections: number;
  circuit_open_rejections: number;
  fallbacks_total: number;
  lightgbm_fallbacks: number;
  utility_fallbacks: number;
  state_transitions: number;
}

/** 執行期熔斷器狀態（對齊後端 `AiCircuitRuntimeStatus`）。 */
export interface AiCircuitRuntimeStatus {
  state: AiCircuitState;
  consecutive_failures: number;
  config: AiCircuitBreakerConfig;
  metrics: AiCircuitMetrics;
}

/** `GET /api/v1/ai/metrics` 回應（對齊後端 `AiMetricsResponse`）。 */
export interface AiMetrics {
  metrics: AiMetricsSnapshot;
  quota: AiQuota;
  circuit: AiCircuitRuntimeStatus;
}

/** AI 設定的持久化範圍（對齊後端 `AiConfigScope`）。 */
export type AiConfigScope = 'entity' | 'template';

/** `PUT /api/v1/ai/npcs/:id` 的查詢選項。 */
export interface AiNpcUpdateOptions {
  /** 明確指定更新範圍；省略時由後端依 ID 格式推斷 */
  scope?: AiConfigScope;
  signal?: AbortSignal;
}

/** NPC AI 熱更新成功回應（對齊後端 `AiNpcUpdateResponse`）。 */
export interface AiNpcUpdateResponse {
  scope: AiConfigScope;
  /** 持久化識別鍵（序列號、`entity_id:<bits>` 或範本 ID） */
  target_key: string;
  /** 符合條件的 NPC 數 */
  matched: number;
  /** 實際完成熱更新的 NPC 數 */
  updated: number;
  mode: AiTierMode;
  /** 持久化時間（Unix 毫秒） */
  updated_at_ms: number;
}

/** 智能 NPC 列表篩選條件（對齊後端 `AiNpcListQuery`）。 */
export interface AiNpcListQuery {
  mode?: AiTierMode;
  /** 範本 ID（大小寫不敏感精確比對） */
  template?: string;
  /** 關鍵字（名稱、範本、序列號、實體位元、行為與決策摘要） */
  keyword?: string;
}

/** `PUT /api/v1/ai/quota` 回應（對齊後端 `AiQuotaUpdateResponse`）。 */
export interface AiQuotaUpdateResponse {
  settings: AiQuotaSettings;
  quota: AiQuota;
  updated_at_ms: number;
}

/** AI 端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const AI_NPCS_PATH = '/v1/ai/npcs';
export const AI_METRICS_PATH = '/v1/ai/metrics';
export const AI_QUOTA_PATH = '/v1/ai/quota';

/** 組合單一 NPC 的熱更新路徑；保留後端的 `template:`／`entity_id:` 前綴語意。 */
export function aiNpcPath(id: string | number): string {
  return `${AI_NPCS_PATH}/${encodeURIComponent(String(id).trim())}`;
}

function buildQueryString(query: AiNpcListQuery): string {
  const params = new URLSearchParams();
  const mode = query.mode?.trim();
  const template = query.template?.trim();
  const keyword = query.keyword?.trim();

  if (mode !== undefined && mode.length > 0) {
    params.set('mode', mode);
  }
  if (template !== undefined && template.length > 0) {
    params.set('template', template);
  }
  if (keyword !== undefined && keyword.length > 0) {
    params.set('keyword', keyword);
  }

  const serialized = params.toString();
  return serialized.length === 0 ? '' : `?${serialized}`;
}

/**
 * 查詢世界中的智能 NPC 清單。
 *
 * ECS 未在橋接超時內回應時後端回傳 `503`，非法 `mode` 回 `400`，
 * 皆由 `apiFetch` 轉為 `ApiError` 拋出。
 */
export function listAiNpcs(
  query: AiNpcListQuery = {},
  signal?: AbortSignal,
): Promise<NpcAiSummary[]> {
  return apiFetch<NpcAiSummary[]>(`${AI_NPCS_PATH}${buildQueryString(query)}`, { signal });
}

/**
 * 熱切換單體或整類範本的 NPC AI 設定。
 *
 * 後端先驗證 `NpcAiConfig`（非法回 `400`）並持久化，再即時套用至 ECS；
 * 查無目標回 `404`，服務未掛載或 ECS 無回應回 `503`。
 */
export function updateNpcAi(
  id: string | number,
  config: NpcAiConfig,
  options: AiNpcUpdateOptions = {},
): Promise<AiNpcUpdateResponse> {
  const query = options.scope === undefined ? '' : `?scope=${encodeURIComponent(options.scope)}`;

  return apiFetch<AiNpcUpdateResponse>(`${aiNpcPath(id)}${query}`, {
    method: 'PUT',
    json: config,
    signal: options.signal,
  });
}

/** 取得三階 AI 即時算力指標、配額與熔斷器狀態。 */
export function fetchAiMetrics(signal?: AbortSignal): Promise<AiMetrics> {
  return apiFetch<AiMetrics>(AI_METRICS_PATH, { signal });
}

/**
 * 線上熱更新 LLM 配額：即時套用至 `AiQuotaGuard` 與推論超時並持久化。
 *
 * 任一欄位小於 1 時後端回 `400`。
 */
export function updateAiQuota(
  settings: AiQuotaSettings,
  signal?: AbortSignal,
): Promise<AiQuotaUpdateResponse> {
  return apiFetch<AiQuotaUpdateResponse>(AI_QUOTA_PATH, {
    method: 'PUT',
    json: settings,
    signal,
  });
}

/** 雙模型種類（對齊後端 `ModelKind` 的 snake_case 序列化）。 */
export type AiModelKind = 'llm' | 'lightgbm';

/** 本機模型狀態碼（對齊後端 `LocalModelState::status_code`）。 */
export type AiLocalModelStateCode = 'not_downloaded' | 'downloading' | 'ready' | 'corrupted';

/**
 * 本機模型狀態（對齊後端 `LocalModelState` 的 serde 表示）。
 *
 * 後端使用 `#[serde(rename_all = "snake_case")]` 的預設外部標籤：
 * 無酬載的 `NotDownloaded` 序列化為字串 `"not_downloaded"`，其餘帶酬載的
 * 變體序列化為 `{ downloading: { ... } }` 形式的物件。
 */
export type AiLocalModelState =
  | 'not_downloaded'
  | { downloading: { progress_pct: number } }
  | { ready: { version: string; sha256: string; local_path: string } }
  | { corrupted: { reason: string } };

/** 單一模型執行期狀態（對齊後端 `AiModelStatusResponse`）。 */
export interface AiModelStatus {
  kind: AiModelKind;
  /** 開關是否啟用 */
  enabled: boolean;
  /** 是否已就緒 */
  ready: boolean;
  /** 是否可用（開關啟用且就緒） */
  operational: boolean;
  state_code: AiLocalModelStateCode;
  state: AiLocalModelState;
  /** 下載進度百分比（非下載中為 `null`） */
  progress_pct: number | null;
  /** 是否有下載在途 */
  download_inflight: boolean;
}

/** `GET /api/v1/ai/models` 回應（對齊後端 `AiModelsResponse`）。 */
export interface AiModels {
  models: AiModelStatus[];
  /** LLM 熔斷器狀態（未掛載時為 `null`） */
  llm_circuit_state: string | null;
}

/** `PUT /api/v1/ai/models/toggles` 請求（未提供的欄位保持原值）。 */
export interface AiModelTogglesRequest {
  llm_enabled?: boolean;
  lightgbm_enabled?: boolean;
}

/** `PUT /api/v1/ai/models/toggles` 回應（對齊後端 `AiModelTogglesResponse`）。 */
export interface AiModelTogglesResponse {
  toggles: DualModelToggles;
  models: AiModelStatus[];
}

/** 雙模型開關狀態（對齊後端 `DualModelToggles`）。 */
export interface DualModelToggles {
  llm_enabled: boolean;
  lightgbm_enabled: boolean;
}

/** `POST /api/v1/ai/models/:kind/download` 回應（對齊後端 `AiModelDownloadResponse`）。 */
export interface AiModelDownloadResponse {
  kind: AiModelKind;
  queued: boolean;
}

/** 雙模型端點路徑（相對 `apiFetch` 的 Base URL `/api`）。 */
export const AI_MODELS_PATH = '/v1/ai/models';
export const AI_MODEL_TOGGLES_PATH = '/v1/ai/models/toggles';

/** 組合單一模型的下載觸發路徑。 */
export function aiModelDownloadPath(kind: AiModelKind): string {
  return `${AI_MODELS_PATH}/${encodeURIComponent(kind)}/download`;
}

/**
 * 查詢 LLM／LightGBM 的開關、本機狀態與下載在途資訊。
 *
 * 雙模型執行期未掛載時後端回 `503`。
 */
export function fetchAiModels(signal?: AbortSignal): Promise<AiModels> {
  return apiFetch<AiModels>(AI_MODELS_PATH, { signal });
}

/**
 * 獨立切換雙模型開關並持久化至 SQLite。
 *
 * 空主體或非法欄位回 `400`；LLM 熔斷器開啟時拒絕啟用 LLM、儲存暫時忙碌時
 * 回 `409`；儲存未掛載或不可用回 `503`。
 */
export function updateAiModelToggles(
  request: AiModelTogglesRequest,
  signal?: AbortSignal,
): Promise<AiModelTogglesResponse> {
  return apiFetch<AiModelTogglesResponse>(AI_MODEL_TOGGLES_PATH, {
    method: 'PUT',
    json: request,
    signal,
  });
}

/**
 * 觸發單一模型的非同步按需下載。
 *
 * 非法 `kind` 回 `400`；已有下載在途或佇列已滿回 `409`；背景工作未啟動回 `503`。
 */
export function downloadAiModel(
  kind: AiModelKind,
  signal?: AbortSignal,
): Promise<AiModelDownloadResponse> {
  return apiFetch<AiModelDownloadResponse>(aiModelDownloadPath(kind), {
    method: 'POST',
    signal,
  });
}
