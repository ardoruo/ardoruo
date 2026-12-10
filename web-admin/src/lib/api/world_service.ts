import { apiFetch } from './client';

/** 世界動作結果（後端 `GmActionOutcome`）。 */
export interface GmActionOutcome {
  command: string;
  serial: number | null;
  detail: string;
}

/** 藍圖清單項目（後端 `BlueprintSummary`）。 */
export interface BlueprintSummary {
  name: string;
  map_id: number;
  component_count: number;
  created_at_ms: number;
}

export interface BlueprintListResponse {
  blueprints: BlueprintSummary[];
}

/** 藍圖中的單一建築組件。 */
export interface BlueprintComponent {
  item_id: number;
  hue: number;
  amount: number;
  facing: number;
  dx: number;
  dy: number;
  dz: number;
  name: string;
}

/** 藍圖文件（後端 `BlueprintDocument`）。 */
export interface BlueprintDocument {
  name: string;
  map_id: number;
  origin: [number, number, number];
  created_at_ms: number;
  components: BlueprintComponent[];
}

/** 單筆 GM 稽核紀錄（後端 `GmAuditRecord`）。 */
export interface GmAuditRecord {
  timestamp_utc8: string;
  operator: string;
  access_level: number;
  session_id: number;
  player_serial: number;
  command: string;
  args: string;
  target_serial: number | null;
  target_detail: string | null;
  outcome: string;
}

/** 稽核日誌分頁結果。 */
export interface AuditLogPage {
  total: number;
  returned: number;
  entries: GmAuditRecord[];
}

/** 求助單（後端 `HelpPageDto`）。 */
export interface HelpPage {
  id: number;
  account_name: string;
  character_name: string;
  category: string;
  message: string;
  map_id: number;
  x: number;
  y: number;
  z: number;
  status: string;
  assigned_to: string | null;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface HelpPageListResponse {
  pages: HelpPage[];
}

export type HelpPageStatusFilter = 'all' | 'open' | 'claimed' | 'closed';

export interface SpawnEntityPayload {
  template: string;
  amount?: number | null;
  map_id: number;
  x: number;
  y: number;
  z: number;
  operator?: string;
}

export interface TeleportEntityPayload {
  serial: number;
  map_id: number;
  x: number;
  y: number;
  z: number;
  operator?: string;
}

export interface SetAttributePayload {
  attribute: string;
  value: string;
  operator?: string;
}

export interface CreateSpawnerPayload {
  template: string;
  count: number;
  respawn_secs: number;
  map_id: number;
  x: number;
  y: number;
  z: number;
  operator?: string;
}

export interface BlueprintOriginPayload {
  map_id: number;
  x: number;
  y: number;
  z: number;
  operator?: string;
}

export interface AuditLogQuery {
  operator?: string;
  command?: string;
  outcome?: string;
  limit?: number;
}

export const BLUEPRINTS_PATH = '/v1/blueprints';
export const AUDIT_LOG_PATH = '/v1/audit-log';
export const HELP_PAGES_PATH = '/v1/help-pages';

/** 生成物品或 NPC（與遊戲內 `[add` 共用 `WorldService`）。 */
export function spawnEntity(payload: SpawnEntityPayload): Promise<GmActionOutcome> {
  return apiFetch<GmActionOutcome>('/v1/world/spawn', { method: 'POST', json: payload });
}

/** 傳送指定序列號實體。 */
export function teleportEntity(payload: TeleportEntityPayload): Promise<GmActionOutcome> {
  return apiFetch<GmActionOutcome>('/v1/world/teleport', { method: 'POST', json: payload });
}

/** 修改指定序列號實體屬性（與 `[set` 共用 `WorldService`）。 */
export function setEntityAttribute(
  serial: number,
  payload: SetAttributePayload,
): Promise<GmActionOutcome> {
  return apiFetch<GmActionOutcome>(`/v1/world/entities/${serial}/attribute`, {
    method: 'POST',
    json: payload,
  });
}

/** 佈設刷怪點（與 `[spawner` 共用 `WorldService`）。 */
export function createSpawner(payload: CreateSpawnerPayload): Promise<GmActionOutcome> {
  return apiFetch<GmActionOutcome>('/v1/spawners', { method: 'POST', json: payload });
}

export function listBlueprints(signal?: AbortSignal): Promise<BlueprintListResponse> {
  return apiFetch<BlueprintListResponse>(BLUEPRINTS_PATH, { signal });
}

export function getBlueprint(name: string, signal?: AbortSignal): Promise<BlueprintDocument> {
  return apiFetch<BlueprintDocument>(`${BLUEPRINTS_PATH}/${encodeURIComponent(name)}`, { signal });
}

/** 匯出範圍內鎖定建築為藍圖（與 `[export` 共用 `WorldService`）。 */
export function exportBlueprint(
  name: string,
  payload: BlueprintOriginPayload & { radius: number },
): Promise<GmActionOutcome> {
  return apiFetch<GmActionOutcome>(`${BLUEPRINTS_PATH}/${encodeURIComponent(name)}/export`, {
    method: 'POST',
    json: payload,
  });
}

/** 還原藍圖至指定原點（與 `[import` 共用 `WorldService`）。 */
export function importBlueprint(
  name: string,
  payload: BlueprintOriginPayload,
): Promise<GmActionOutcome> {
  return apiFetch<GmActionOutcome>(`${BLUEPRINTS_PATH}/${encodeURIComponent(name)}/import`, {
    method: 'POST',
    json: payload,
  });
}

export function listHelpPages(
  status: HelpPageStatusFilter,
  signal?: AbortSignal,
): Promise<HelpPageListResponse> {
  return apiFetch<HelpPageListResponse>(`${HELP_PAGES_PATH}?status=${status}`, { signal });
}

/** 認領或結案求助單（與 `[pagego` 共用 `HelpPageService`）。 */
export function updateHelpPage(
  id: number,
  status: 'claimed' | 'closed',
  assignedTo?: string,
): Promise<{ id: number; accepted: boolean }> {
  return apiFetch<{ id: number; accepted: boolean }>(`${HELP_PAGES_PATH}/${id}`, {
    method: 'PATCH',
    json: { status, assigned_to: assignedTo ?? null },
  });
}

export function listAuditLog(
  query: AuditLogQuery = {},
  signal?: AbortSignal,
): Promise<AuditLogPage> {
  const params = new URLSearchParams();
  if (query.operator?.trim()) {
    params.set('operator', query.operator.trim());
  }
  if (query.command?.trim()) {
    params.set('command', query.command.trim());
  }
  if (query.outcome?.trim()) {
    params.set('outcome', query.outcome.trim());
  }
  if (query.limit) {
    params.set('limit', String(query.limit));
  }
  const suffix = params.toString();
  return apiFetch<AuditLogPage>(suffix ? `${AUDIT_LOG_PATH}?${suffix}` : AUDIT_LOG_PATH, {
    signal,
  });
}
