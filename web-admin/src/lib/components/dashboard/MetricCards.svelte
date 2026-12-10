<script lang="ts">
  import Badge from '../ui/Badge.svelte';
  import Card from '../ui/Card.svelte';
  import {
    processCpuSharePercent,
    systemMemoryUsagePercent,
    type SystemMetrics,
  } from '../../api/system';

  type Level = 'ok' | 'warning' | 'danger' | 'pending';
  type BadgeVariant = 'success' | 'outline' | 'destructive';

  const CPU_WARNING_PERCENT = 75;
  const CPU_DANGER_PERCENT = 90;
  const MEMORY_WARNING_PERCENT = 80;
  const MEMORY_DANGER_PERCENT = 92;
  // 線上人數屬容量警戒：依實際承載上限調整（目前以 150／300 人為分界）。
  const PLAYERS_WARNING_COUNT = 150;
  const PLAYERS_DANGER_COUNT = 300;
  // SQLite 檔案大小警戒：5 GiB 轉橘、20 GiB 轉紅。
  const SQLITE_WARNING_BYTES = 5 * 1024 ** 3;
  const SQLITE_DANGER_BYTES = 20 * 1024 ** 3;

  const ICON_CPU = 'M9 3v2M15 3v2M9 19v2M15 19v2M3 9h2M3 15h2M19 9h2M19 15h2M7 7h10v10H7z';
  const ICON_MEMORY = 'M4 7h16v10H4zM8 7V4M12 7V4M16 7V4M8 20v-3M12 20v-3M16 20v-3';
  const ICON_PLAYERS =
    'M16 19v-1a4 4 0 0 0-4-4H7a4 4 0 0 0-4 4v1M9.5 11a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7M21 19v-1a4 4 0 0 0-3-3.87M16 4.13a4 4 0 0 1 0 7.75';
  const ICON_DATABASE =
    'M12 3c4.418 0 8 1.343 8 3s-3.582 3-8 3-8-1.343-8-3 3.582-3 8-3M4 6v12c0 1.657 3.582 3 8 3s8-1.343 8-3V6M4 12c0 1.657 3.582 3 8 3s8-1.343 8-3';

  let {
    metrics,
    error = null,
    loading = false,
    class: className = '',
  }: {
    /** 最近一次系統指標快照；`null` 代表尚未取得資料 */
    metrics: SystemMetrics | null;
    /** 輪詢錯誤訊息（有舊資料時仍會與卡片並存顯示） */
    error?: string | null;
    /** 是否有請求進行中 */
    loading?: boolean;
    class?: string;
  } = $props();

  interface MetricCard {
    id: string;
    label: string;
    icon: string;
    value: string;
    detail: string;
    level: Level;
  }

  function levelFor(value: number, warning: number, danger: number): Level {
    if (value >= danger) {
      return 'danger';
    }
    if (value >= warning) {
      return 'warning';
    }
    return 'ok';
  }

  function formatBytes(bytes: number): string {
    if (!Number.isFinite(bytes) || bytes <= 0) {
      return '0 B';
    }

    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const value = bytes / 1024 ** exponent;
    const digits = exponent === 0 || value >= 100 ? 0 : value >= 10 ? 1 : 2;

    return `${value.toFixed(digits)} ${units[exponent]}`;
  }

  function formatCount(count: number): string {
    return Math.max(0, Math.round(count)).toLocaleString('zh-TW');
  }

  function formatPercent(value: number): string {
    return `${Number.isFinite(value) ? value.toFixed(1) : '0.0'}%`;
  }

  const cards = $derived.by<MetricCard[]>(() => {
    const snapshot = metrics;

    if (snapshot === null) {
      return [
        { id: 'cpu', label: 'CPU 使用率', icon: ICON_CPU },
        { id: 'memory', label: '記憶體佔用', icon: ICON_MEMORY },
        { id: 'players', label: '線上玩家', icon: ICON_PLAYERS },
        { id: 'sqlite', label: 'SQLite 資料庫', icon: ICON_DATABASE },
      ].map((card) => ({
        ...card,
        value: '—',
        detail: loading ? '等待首次輪詢…' : '尚無取樣資料',
        level: 'pending' as const,
      }));
    }

    const memoryPercent = systemMemoryUsagePercent(snapshot);
    const sqlite = snapshot.sqlite;
    const processCpuShare = processCpuSharePercent(snapshot);
    const processCpuDetail =
      snapshot.logical_cpu_count > 0
        ? `ArdorUO ${formatPercent(snapshot.process_cpu_usage_percent)}（單核基準，全機 ${formatPercent(
            processCpuShare,
          )}／${snapshot.logical_cpu_count} 核）`
        : `ArdorUO ${formatPercent(snapshot.process_cpu_usage_percent)}（單核基準）`;

    return [
      {
        id: 'cpu',
        label: 'CPU 使用率',
        icon: ICON_CPU,
        value: formatPercent(snapshot.cpu_usage_percent),
        detail: `主機全核平均（警戒 ${CPU_WARNING_PERCENT}%／${CPU_DANGER_PERCENT}%）· ${processCpuDetail}`,
        level: levelFor(snapshot.cpu_usage_percent, CPU_WARNING_PERCENT, CPU_DANGER_PERCENT),
      },
      {
        id: 'memory',
        label: '記憶體佔用',
        icon: ICON_MEMORY,
        value: formatBytes(snapshot.process_memory_bytes),
        detail: `系統 ${formatBytes(snapshot.system_used_memory_bytes)} / ${formatBytes(
          snapshot.system_total_memory_bytes,
        )}（${formatPercent(memoryPercent)}）`,
        level: levelFor(memoryPercent, MEMORY_WARNING_PERCENT, MEMORY_DANGER_PERCENT),
      },
      {
        id: 'players',
        label: '線上玩家',
        icon: ICON_PLAYERS,
        value: formatCount(snapshot.connected_players),
        detail: `${formatCount(snapshot.entity_count)} 個世界實體`,
        level: levelFor(snapshot.connected_players, PLAYERS_WARNING_COUNT, PLAYERS_DANGER_COUNT),
      },
      {
        id: 'sqlite',
        label: 'SQLite 資料庫',
        icon: ICON_DATABASE,
        value: formatBytes(sqlite.total_bytes),
        detail: `主檔 ${formatBytes(sqlite.main_bytes)} · WAL ${formatBytes(
          sqlite.wal_bytes,
        )} · SHM ${formatBytes(sqlite.shm_bytes)}`,
        level: levelFor(sqlite.total_bytes, SQLITE_WARNING_BYTES, SQLITE_DANGER_BYTES),
      },
    ];
  });

  const levelBadges: Record<
    Level,
    { label: string; variant: BadgeVariant; class: string }
  > = {
    ok: { label: '正常', variant: 'success', class: '' },
    warning: {
      label: '注意',
      variant: 'outline',
      class: 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400',
    },
    danger: { label: '危險', variant: 'destructive', class: '' },
    pending: { label: '等待資料', variant: 'outline', class: 'text-muted-foreground' },
  };

  function ringClass(level: Level): string {
    if (level === 'danger') {
      return 'ring-1 ring-destructive/50';
    }
    if (level === 'warning') {
      return 'ring-1 ring-amber-500/40';
    }
    return '';
  }

  function iconClass(level: Level): string {
    if (level === 'danger') {
      return 'bg-destructive/15 text-destructive';
    }
    if (level === 'warning') {
      return 'bg-amber-500/15 text-amber-600 dark:text-amber-400';
    }
    return 'bg-muted text-muted-foreground';
  }

  function valueClass(level: Level): string {
    if (level === 'danger') {
      return 'text-destructive';
    }
    if (level === 'warning') {
      return 'text-amber-600 dark:text-amber-400';
    }
    return '';
  }
</script>

<section class="space-y-3 {className}" aria-label="系統資源即時指標">
  {#if error}
    <div
      role="alert"
      class="flex items-start gap-2 rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive"
    >
      <svg
        class="mt-0.5 h-4 w-4 shrink-0"
        fill="none"
        viewBox="0 0 24 24"
        stroke-width="1.6"
        stroke="currentColor"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          d="M12 9v4m0 4h.01M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z"
        />
      </svg>
      <span>{error}</span>
    </div>
  {/if}

  <div class="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
    {#each cards as card (card.id)}
      <Card class="min-w-0 p-5 {ringClass(card.level)}">
        <div class="flex items-start justify-between gap-3">
          <div class="flex min-w-0 items-center gap-2 text-sm font-medium text-muted-foreground">
            <span
              class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg {iconClass(card.level)}"
            >
              <svg
                class="h-4 w-4"
                fill="none"
                viewBox="0 0 24 24"
                stroke-width="1.6"
                stroke="currentColor"
                aria-hidden="true"
              >
                <path stroke-linecap="round" stroke-linejoin="round" d={card.icon} />
              </svg>
            </span>
            <span class="truncate">{card.label}</span>
          </div>
          <Badge variant={levelBadges[card.level].variant} class={levelBadges[card.level].class}>
            {levelBadges[card.level].label}
          </Badge>
        </div>

        <p
          class="mt-4 truncate text-2xl font-semibold tracking-tight tabular-nums {valueClass(
            card.level,
          )}"
        >
          {card.value}
        </p>
        <p class="mt-1 text-xs leading-relaxed text-muted-foreground">{card.detail}</p>
      </Card>
    {/each}
  </div>
</section>
