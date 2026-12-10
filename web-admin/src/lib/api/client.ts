import { auth } from '../stores/auth.svelte';

/** 預設相對路徑；Vite 開發代理會將 `/api` 轉發至 `http://127.0.0.1:8080`。 */
export const DEFAULT_API_BASE_URL = '/api';
export const DEFAULT_TIMEOUT_MS = 10_000;

let apiBaseUrl = DEFAULT_API_BASE_URL;
let unauthorizedHandler: (() => void) | null = null;

export function getApiBaseUrl(): string {
  return apiBaseUrl;
}

/** 設定自訂 Base URL（例如獨立部署時的 `https://admin.example.com/api`）。 */
export function setApiBaseUrl(baseUrl: string): void {
  const trimmed = baseUrl.trim();
  apiBaseUrl = trimmed.length === 0 ? DEFAULT_API_BASE_URL : trimmed.replace(/\/+$/, '');
}

/** 註冊 401 後的導向／提示行為；傳入 `null` 可清除。 */
export function setUnauthorizedHandler(handler: (() => void) | null): void {
  unauthorizedHandler = handler;
}

export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly details: unknown;

  constructor(status: number, message: string, code = 'http_error', details: unknown = null) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

export type ApiFetchOptions = Omit<RequestInit, 'body'> & {
  /** 以 JSON 傳送主體（自動設定 `Content-Type` 並序列化）。 */
  json?: unknown;
  /** 原始主體（與 `json` 互斥，`json` 優先）。 */
  body?: BodyInit | null;
  /** 單次請求覆寫 Base URL。 */
  baseUrl?: string;
  /** 是否附帶 `Authorization`（預設 `true`）。 */
  auth?: boolean;
  /** 請求逾時毫秒數（預設 10000）。 */
  timeoutMs?: number;
};

function resolveUrl(path: string, baseUrl: string): string {
  if (/^https?:\/\//i.test(path)) {
    return path;
  }

  const base = baseUrl.replace(/\/+$/, '');
  const suffix = path.startsWith('/') ? path : `/${path}`;
  return `${base}${suffix}`;
}

function readErrorField(payload: unknown, field: 'code' | 'message'): string | null {
  if (payload === null || typeof payload !== 'object' || !(field in payload)) {
    return null;
  }

  const value = (payload as Record<string, unknown>)[field];
  return typeof value === 'string' && value.trim().length > 0 ? value : null;
}

async function parseResponseBody(response: Response): Promise<unknown> {
  if (response.status === 204 || response.status === 205) {
    return null;
  }

  const contentType = response.headers.get('content-type') ?? '';
  if (!contentType.includes('application/json')) {
    return null;
  }

  try {
    return await response.json();
  } catch {
    return null;
  }
}

function notifyUnauthorized(path: string): void {
  unauthorizedHandler?.();

  if (typeof window !== 'undefined') {
    window.dispatchEvent(
      new CustomEvent('ardoruo:unauthorized', { detail: { status: 401, path } }),
    );
  }
}

/**
 * 統一 API 請求封裝：
 * - 自動附帶 `Authorization: Bearer <token>`
 * - 401 時清除憑證、重設登入狀態並觸發導向回呼
 * - 非 2xx 一律拋出 `ApiError`（含後端統一錯誤格式的 `code` / `message` / `details`）
 */
export async function apiFetch<T>(path: string, options: ApiFetchOptions = {}): Promise<T> {
  const {
    json,
    body,
    baseUrl = apiBaseUrl,
    auth: withAuth = true,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    headers,
    signal,
    ...rest
  } = options;

  const requestHeaders = new Headers(headers);
  if (!requestHeaders.has('Accept')) {
    requestHeaders.set('Accept', 'application/json');
  }

  let requestBody: BodyInit | null | undefined = body;
  if (json !== undefined) {
    requestHeaders.set('Content-Type', 'application/json');
    requestBody = JSON.stringify(json);
  }

  if (withAuth) {
    const token = auth.getToken();
    if (token !== null) {
      requestHeaders.set('Authorization', `Bearer ${token}`);
    }
  }

  const controller = new AbortController();
  let timedOut = false;
  const onExternalAbort = () => controller.abort();
  if (signal !== undefined && signal !== null) {
    if (signal.aborted) {
      controller.abort();
    } else {
      signal.addEventListener('abort', onExternalAbort, { once: true });
    }
  }
  const timer = setTimeout(() => {
    timedOut = true;
    controller.abort();
  }, timeoutMs);

  let response: Response;
  try {
    response = await fetch(resolveUrl(path, baseUrl), {
      ...rest,
      method: rest.method ?? (requestBody === undefined || requestBody === null ? 'GET' : 'POST'),
      headers: requestHeaders,
      body: requestBody,
      signal: controller.signal,
    });
  } catch (error) {
    if (timedOut) {
      throw new ApiError(0, `API 請求逾時（${timeoutMs}ms）`, 'timeout', error);
    }
    if (signal?.aborted) {
      throw new ApiError(0, 'API 請求已取消', 'aborted', error);
    }

    const detail = error instanceof Error ? error.message : String(error);
    throw new ApiError(0, `無法連線至 API：${detail}`, 'network_error', error);
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener('abort', onExternalAbort);
  }

  const payload = await parseResponseBody(response);

  if (response.status === 401) {
    auth.clearToken();
    notifyUnauthorized(path);
    throw new ApiError(
      401,
      readErrorField(payload, 'message') ?? '登入憑證無效或已過期。',
      readErrorField(payload, 'code') ?? 'unauthorized',
      payload,
    );
  }

  if (!response.ok) {
    throw new ApiError(
      response.status,
      readErrorField(payload, 'message') ?? `API 請求失敗（HTTP ${response.status}）`,
      readErrorField(payload, 'code') ?? 'http_error',
      payload,
    );
  }

  return payload as T;
}
