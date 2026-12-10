<script lang="ts">
  import { onDestroy, onMount } from 'svelte';

  import { ApiError } from '../../api/client';
  import {
    HELP_PAGES_PATH,
    listHelpPages,
    updateHelpPage,
    type HelpPage,
    type HelpPageStatusFilter,
  } from '../../api/world_service';

  type Notice = { variant: 'success' | 'destructive'; message: string };

  const REFRESH_INTERVAL_MS = 10_000;
  const STATUS_TABS: ReadonlyArray<{ key: HelpPageStatusFilter; label: string }> = [
    { key: 'all', label: '全部' },
    { key: 'open', label: '待受理' },
    { key: 'claimed', label: '已受理' },
    { key: 'closed', label: '已結案' },
  ];

  const STATUS_LABELS: Record<string, string> = {
    open: '待受理',
    claimed: '已受理',
    closed: '已結案',
  };

  let status = $state<HelpPageStatusFilter>('all');
  let pages = $state<HelpPage[]>([]);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let notice = $state<Notice | null>(null);
  let busyId = $state<number | null>(null);
  let refreshTimer: ReturnType<typeof setInterval> | null = null;
  let abortController: AbortController | null = null;

  function describeError(value: unknown): string {
    return value instanceof ApiError ? value.message : String(value);
  }

  function formatTime(ms: number): string {
    if (!ms) {
      return '—';
    }
    const date = new Date(ms);
    return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString('zh-TW', { hour12: false });
  }

  async function refresh() {
    abortController?.abort();
    abortController = new AbortController();
    try {
      const response = await listHelpPages(status, abortController.signal);
      pages = response.pages;
      error = null;
    } catch (value) {
      if (value instanceof ApiError && value.status === 0) {
        return;
      }
      error = describeError(value);
    } finally {
      loading = false;
    }
  }

  async function submitStatus(id: number, next: 'claimed' | 'closed') {
    busyId = id;
    notice = null;
    try {
      const response = await updateHelpPage(id, next);
      notice = response.accepted
        ? { variant: 'success', message: `求助單 #${id} 已${next === 'claimed' ? '受理' : '結案'}` }
        : { variant: 'destructive', message: `求助單 #${id} 指令佇列已滿，請稍後重試` };
      pageRefreshDelay();
    } catch (value) {
      notice = { variant: 'destructive', message: describeError(value) };
    } finally {
      busyId = null;
    }
  }

  // 後端 worker 為非同步落盤，稍等再拉取以取得最新快取
  function pageRefreshDelay() {
    setTimeout(() => void refresh(), 600);
  }

  onMount(() => {
    void refresh();
    refreshTimer = setInterval(() => void refresh(), REFRESH_INTERVAL_MS);
  });

  onDestroy(() => {
    if (refreshTimer !== null) {
      clearInterval(refreshTimer);
    }
    abortController?.abort();
  });

  $effect(() => {
    status;
    void refresh();
  });
</script>

<section class="space-y-4" aria-label="求助單">
  <div class="flex flex-wrap gap-1 rounded-lg border border-border bg-muted/30 p-1">
    {#each STATUS_TABS as tab (tab.key)}
      <button
        type="button"
        class="flex-1 rounded-md px-3 py-1.5 text-xs font-medium {status === tab.key
          ? 'bg-background text-foreground shadow-sm'
          : 'text-muted-foreground hover:text-foreground'}"
        onclick={() => (status = tab.key)}
      >
        {tab.label}
      </button>
    {/each}
  </div>

  {#if notice}
    <p
      class="rounded-md border px-3 py-2 text-sm {notice.variant === 'success'
        ? 'border-emerald-600/40 bg-emerald-600/10 text-emerald-300'
        : 'border-destructive/40 bg-destructive/10 text-destructive'}"
      role="status"
    >
      {notice.message}
    </p>
  {/if}
  {#if error}
    <p class="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive">
      讀取求助單失敗：{error}（API：<code>{HELP_PAGES_PATH}</code>）
    </p>
  {/if}

  {#if loading}
    <p class="text-xs text-muted-foreground">載入中…</p>
  {:else if pages.length === 0}
    <p class="text-xs text-muted-foreground">目前沒有符合條件的求助單。</p>
  {:else}
    <div class="overflow-x-auto rounded-lg border border-border bg-card">
      <table class="w-full text-sm">
        <thead class="border-b border-border text-xs uppercase text-muted-foreground">
          <tr>
            <th class="px-3 py-2 text-left">單號</th>
            <th class="px-3 py-2 text-left">角色</th>
            <th class="px-3 py-2 text-left">分類</th>
            <th class="px-3 py-2 text-left">座標</th>
            <th class="px-3 py-2 text-left">狀態</th>
            <th class="px-3 py-2 text-left">受理人</th>
            <th class="px-3 py-2 text-left">建立時間</th>
            <th class="px-3 py-2 text-left">操作</th>
          </tr>
        </thead>
        <tbody>
          {#each pages as page (page.id)}
            <tr class="border-b border-border/60 align-top">
              <td class="px-3 py-2">#{page.id}</td>
              <td class="px-3 py-2">
                {page.character_name}
                <span class="block text-xs text-muted-foreground">{page.account_name}</span>
              </td>
              <td class="px-3 py-2">{page.category}</td>
              <td class="px-3 py-2 text-xs text-muted-foreground">
                位面 {page.map_id}<br />
                {page.x}, {page.y}, {page.z}
              </td>
              <td class="px-3 py-2">
                <span class="rounded bg-muted px-1.5 py-0.5 text-xs">
                  {STATUS_LABELS[page.status] ?? page.status}
                </span>
                <span class="mt-1 block max-w-xs text-xs text-muted-foreground">{page.message}</span>
              </td>
              <td class="px-3 py-2 text-xs">{page.assigned_to ?? '—'}</td>
              <td class="px-3 py-2 text-xs text-muted-foreground">
                {formatTime(page.created_at_ms)}
              </td>
              <td class="px-3 py-2">
                <div class="flex gap-1">
                  {#if page.status !== 'claimed'}
                    <button
                      type="button"
                      class="rounded-md border border-border px-2 py-1 text-xs hover:bg-muted/40 disabled:opacity-50"
                      disabled={busyId === page.id}
                      onclick={() => void submitStatus(page.id, 'claimed')}
                    >
                      受理
                    </button>
                  {/if}
                  {#if page.status !== 'closed'}
                    <button
                      type="button"
                      class="rounded-md border border-border px-2 py-1 text-xs hover:bg-muted/40 disabled:opacity-50"
                      disabled={busyId === page.id}
                      onclick={() => void submitStatus(page.id, 'closed')}
                    >
                      結案
                    </button>
                  {/if}
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>
