export type TokenStorageKind = 'local' | 'session';

/** Token 本體儲存鍵（localStorage 或 sessionStorage）。 */
export const TOKEN_STORAGE_KEY = 'ardoruo.admin.token';
/** 儲存方式偏好鍵（固定存於 localStorage）。 */
export const TOKEN_STORAGE_KIND_KEY = 'ardoruo.admin.tokenStorage';

const DEFAULT_STORAGE_KIND: TokenStorageKind = 'local';

function isTokenStorageKind(value: string | null): value is TokenStorageKind {
  return value === 'local' || value === 'session';
}

function getStorage(kind: TokenStorageKind): Storage | null {
  if (typeof window === 'undefined') {
    return null;
  }

  try {
    return kind === 'session' ? window.sessionStorage : window.localStorage;
  } catch {
    // 隱私模式或瀏覽器封鎖儲存空間時，降級為記憶體內的 Token（重整後失效）。
    return null;
  }
}

function readStorageKind(): TokenStorageKind {
  const preferences = getStorage('local');
  if (!preferences) {
    return DEFAULT_STORAGE_KIND;
  }

  try {
    const stored = preferences.getItem(TOKEN_STORAGE_KIND_KEY);
    return isTokenStorageKind(stored) ? stored : DEFAULT_STORAGE_KIND;
  } catch {
    return DEFAULT_STORAGE_KIND;
  }
}

function readToken(kind: TokenStorageKind): string | null {
  const storage = getStorage(kind);
  if (!storage) {
    return null;
  }

  try {
    const stored = storage.getItem(TOKEN_STORAGE_KEY);
    return stored !== null && stored.trim().length > 0 ? stored.trim() : null;
  } catch {
    return null;
  }
}

function writeToken(kind: TokenStorageKind, value: string | null): void {
  const storage = getStorage(kind);
  if (!storage) {
    return;
  }

  try {
    if (value === null) {
      storage.removeItem(TOKEN_STORAGE_KEY);
    } else {
      storage.setItem(TOKEN_STORAGE_KEY, value);
    }
  } catch {
    // 寫入失敗（例如配額不足）時僅保留記憶體狀態，不阻斷後續 API 呼叫。
  }
}

/** 目前 Token（Svelte 5 rune，變更即觸發相依畫面更新）。 */
let token = $state<string | null>(readToken(readStorageKind()));
/** 目前儲存方式（localStorage / sessionStorage）。 */
let storageKind = $state<TokenStorageKind>(readStorageKind());

function setToken(value: string | null): void {
  const normalized = typeof value === 'string' ? value.trim() : '';

  if (normalized.length === 0) {
    clearToken();
    return;
  }

  writeToken(storageKind, normalized);
  // 切換儲存方式後清除另一邊的殘留，避免讀到過期憑證。
  writeToken(storageKind === 'local' ? 'session' : 'local', null);
  token = normalized;
}

function clearToken(): void {
  writeToken('local', null);
  writeToken('session', null);
  token = null;
}

function setStorageKind(next: TokenStorageKind): void {
  if (next === storageKind) {
    return;
  }

  const currentToken = token;
  writeToken(storageKind, null);

  storageKind = next;

  const preferences = getStorage('local');
  if (preferences) {
    try {
      preferences.setItem(TOKEN_STORAGE_KIND_KEY, next);
    } catch {
      // 偏好寫入失敗不影響本次切換，僅在下次載入時回退預設值。
    }
  }

  if (currentToken !== null) {
    writeToken(next, currentToken);
  }
}

/** 401 或登出時呼叫：清除憑證並重置登入狀態（Token rune 歸零即觸發畫面更新）。 */
function reset(): void {
  clearToken();
}

export const auth = {
  get token(): string | null {
    return token;
  },
  get storageKind(): TokenStorageKind {
    return storageKind;
  },
  get isAuthenticated(): boolean {
    return token !== null;
  },
  get authorizationHeader(): string | null {
    return token === null ? null : `Bearer ${token}`;
  },
  getToken(): string | null {
    return token;
  },
  setToken,
  clearToken,
  reset,
  setStorageKind,
};
