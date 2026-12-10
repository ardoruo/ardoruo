import { onDestroy } from 'svelte';
import { ApiError } from '../api/client';
import { fetchSystemMetrics, type SystemMetrics } from '../api/system';

/** 前景輪詢間隔（毫秒）。 */
export const METRICS_POLL_INTERVAL_MS = 4_000;
/** 頁面隱藏時的降頻輪詢間隔（毫秒）。 */
export const METRICS_HIDDEN_POLL_INTERVAL_MS = 16_000;
/** 保留的歷史樣本上限。 */
export const METRICS_HISTORY_LIMIT = 60;

/** 單筆歷史取樣（供折線圖繪製）。 */
export interface MetricsSample {
  /** 取樣完成時間（Unix 毫秒） */
  timestamp: number;
  metrics: SystemMetrics;
}

/** 系統指標輪詢 Store 的公開介面。 */
export interface MetricsStore {
  /** 最近一次成功取得的指標；尚未取得時為 `null` */
  readonly current: SystemMetrics | null;
  /** 最近 {@link METRICS_HISTORY_LIMIT} 筆歷史樣本（由舊到新） */
  readonly history: MetricsSample[];
  /** 是否由使用者暫停輪詢 */
  readonly paused: boolean;
  /** 是否有請求進行中 */
  readonly loading: boolean;
  /** 最近一次請求的錯誤訊息；成功後歸零 */
  readonly error: string | null;
  /** 最近一次成功取樣時間（Unix 毫秒） */
  readonly lastUpdatedAt: number | null;
  /** 頁面目前是否隱藏而降頻中 */
  readonly throttled: boolean;
  /** 啟動輪詢（重複呼叫為幂等；已暫停時不啟動） */
  start(): void;
  /** 停止輪詢並移除事件監聽（保留既有資料，可再次 `start`） */
  stop(): void;
  /** 暫停輪詢（保留計時器外的所有狀態） */
  pause(): void;
  /** 恢復輪詢並立即重新整理一次 */
  resume(): void;
  /** 立即重新整理一次（請求進行中時忽略） */
  refresh(): Promise<void>;
  /** 清空歷史樣本（例如登出後重置圖表） */
  clearHistory(): void;
  /** 永久銷毀：清除 `setInterval`、移除監聽，且不再接受任何輪詢 */
  destroy(): void;
}

/** 建立獨立的系統指標輪詢 Store（每個實例擁有自己的計時器與歷史）。 */
export function createMetricsStore(): MetricsStore {
  let current = $state<SystemMetrics | null>(null);
  let history = $state<MetricsSample[]>([]);
  let paused = $state(false);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let lastUpdatedAt = $state<number | null>(null);
  let throttled = $state(false);

  let timer: ReturnType<typeof setInterval> | null = null;
  let inFlight = false;
  let listening = false;
  let disposed = false;

  function clearTimer(): void {
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  }

  function handleVisibilityChange(): void {
    if (disposed || typeof document === 'undefined') {
      return;
    }

    const hidden = document.visibilityState === 'hidden';
    if (hidden === throttled) {
      return;
    }

    throttled = hidden;

    if (paused) {
      return;
    }

    schedule();

    // 回到前景時立刻補一次資料，避免圖表停留在隱藏期間的舊值。
    if (!hidden) {
      void refresh();
    }
  }

  function attachVisibilityListener(): void {
    if (listening || typeof document === 'undefined') {
      return;
    }

    throttled = document.visibilityState === 'hidden';
    document.addEventListener('visibilitychange', handleVisibilityChange);
    listening = true;
  }

  function detachVisibilityListener(): void {
    if (!listening || typeof document === 'undefined') {
      return;
    }

    document.removeEventListener('visibilitychange', handleVisibilityChange);
    listening = false;
    throttled = false;
  }

  function schedule(): void {
    clearTimer();

    if (disposed || paused) {
      return;
    }

    timer = setInterval(
      () => {
        void refresh();
      },
      throttled ? METRICS_HIDDEN_POLL_INTERVAL_MS : METRICS_POLL_INTERVAL_MS,
    );
  }

  async function refresh(): Promise<void> {
    if (disposed || inFlight) {
      return;
    }

    inFlight = true;
    loading = true;

    try {
      const metrics = await fetchSystemMetrics();

      if (disposed) {
        return;
      }

      const sampledAt = Date.now();
      current = metrics;
      lastUpdatedAt = sampledAt;
      error = null;
      history = [...history, { timestamp: sampledAt, metrics }].slice(-METRICS_HISTORY_LIMIT);
    } catch (cause) {
      if (disposed) {
        return;
      }

      error = cause instanceof ApiError ? cause.message : '無法取得系統指標。';
    } finally {
      inFlight = false;
      loading = false;
    }
  }

  function start(): void {
    if (disposed || paused || timer !== null) {
      return;
    }

    attachVisibilityListener();
    schedule();
    void refresh();
  }

  function stop(): void {
    clearTimer();
    detachVisibilityListener();
  }

  function pause(): void {
    if (paused) {
      return;
    }

    paused = true;
    clearTimer();
  }

  function resume(): void {
    if (!paused || disposed) {
      return;
    }

    paused = false;
    attachVisibilityListener();
    schedule();
    void refresh();
  }

  function clearHistory(): void {
    history = [];
  }

  function destroy(): void {
    if (disposed) {
      return;
    }

    disposed = true;
    clearTimer();
    detachVisibilityListener();
  }

  return {
    get current() {
      return current;
    },
    get history() {
      return history;
    },
    get paused() {
      return paused;
    },
    get loading() {
      return loading;
    },
    get error() {
      return error;
    },
    get lastUpdatedAt() {
      return lastUpdatedAt;
    },
    get throttled() {
      return throttled;
    },
    start,
    stop,
    pause,
    resume,
    refresh,
    clearHistory,
    destroy,
  };
}

/** 應用層共用的系統指標 Store。 */
export const metrics = createMetricsStore();

/**
 * 元件初始化時呼叫：啟動共用 Store 並於卸載時清除 `setInterval`。
 *
 * 僅能在 Svelte 元件初始化期間（頂層 script）呼叫；其他情境請直接使用
 * {@link MetricsStore.start} / {@link MetricsStore.destroy}。
 */
export function attachMetricsPolling(store: MetricsStore = metrics): void {
  store.start();
  onDestroy(() => store.destroy());
}
