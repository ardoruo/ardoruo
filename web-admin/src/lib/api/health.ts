import { apiFetch } from './client';

/** 對齊後端 `GET /api/v1/health` 的回應主體。 */
export interface HealthResponse {
  status: string;
  server_name: string;
  version: string;
  uptime_seconds: number;
  ecs_alive: boolean;
  ecs_time_ms: number;
}

/**
 * 呼叫健康檢查端點（經 `apiFetch` 自動附帶 Bearer Token）。
 * 401 會由 `apiFetch` 清除憑證並觸發登入狀態重置。
 */
export function fetchHealth(): Promise<HealthResponse> {
  return apiFetch<HealthResponse>('/v1/health', { timeoutMs: 5_000 });
}

/** 將秒數格式化為易讀的運作時間（繁體中文）。 */
export function formatUptime(totalSeconds: number): string {
  const seconds = Math.max(0, Math.floor(totalSeconds));
  const days = Math.floor(seconds / 86_400);
  const hours = Math.floor((seconds % 86_400) / 3_600);
  const minutes = Math.floor((seconds % 3_600) / 60);

  if (days > 0) {
    return `${days} 天 ${hours} 小時`;
  }
  if (hours > 0) {
    return `${hours} 小時 ${minutes} 分`;
  }
  if (minutes > 0) {
    return `${minutes} 分 ${seconds % 60} 秒`;
  }
  return `${seconds} 秒`;
}
