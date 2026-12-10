<script lang="ts">
  import { onDestroy, onMount } from 'svelte';

  import { ApiError } from '../../api/client';
  import { listAuditLog, type GmAuditRecord } from '../../api/world_service';

  const REFRESH_INTERVAL_MS = 15_000;
  const OUTCOME_OPTIONS = ['', 'ok', 'failed', 'denied', 'pending', 'cancelled'] as const;

  let command = $state('');
  let operator = $state('');
  let outcome = $state('');
  let limit = $state('100');

  let entries = $state<GmAuditRecord[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state<string | null>(null);

  let refreshTimer: ReturnType<typeof setInterval> | null = null;
  let abortController: AbortController | null = null;

  function describeError(value: unknown): string {
    return value instanceof ApiError ? value.message : String(value);
  }

  async function refresh() {
    abortController?.abort();
    abortController = new AbortController();
    try {
      const page = await listAuditLog(
        {
          command,
          operator,
          outcome,
          limit: Number.parseInt(limit, 10) || 100,
        },
        abortController.signal,
      );
      entries = page.entries;
      total = page.total;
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
</script>

<section class="space-y-4" aria-label="稽核日誌">
  <form
    class="grid gap-2 rounded-lg border border-border bg-card p-4 sm:grid-cols-5"
    onsubmit={(event) => {
      event.preventDefault();
      void refresh();
    }}
  >
    <label class="block text-xs text-muted-foreground">
      執行者
      <input
        class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
        placeholder="角色名或 Web Admin"
        bind:value={operator}
      />
    </label>
    <label class="block text-xs text-muted-foreground">
      指令
      <input
        class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
        placeholder="add／spawner／import"
        bind:value={command}
      />
    </label>
    <label class="block text-xs text-muted-foreground">
      結果
      <select
        class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
        bind:value={outcome}
      >
        {#each OUTCOME_OPTIONS as option (option)}
          <option value={option}>{option === '' ? '全部' : option}</option>
        {/each}
      </select>
    </label>
    <label class="block text-xs text-muted-foreground">
      筆數上限
      <input
        type="number"
        min="1"
        max="1000"
        class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
        bind:value={limit}
      />
    </label>
    <div class="flex items-end">
      <button
        type="submit"
        class="w-full rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground disabled:opacity-50"
        disabled={loading}
      >
        查詢
      </button>
    </div>
  </form>

  {#if error}
    <p class="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive">
      讀取稽核日誌失敗：{error}
    </p>
  {/if}

  {#if loading}
    <p class="text-xs text-muted-foreground">載入中…</p>
  {:else if entries.length === 0}
    <p class="text-xs text-muted-foreground">目前沒有符合條件的稽核紀錄。</p>
  {:else}
    <p class="text-xs text-muted-foreground">共 {total} 筆（新到舊）</p>
    <div class="max-h-[28rem] overflow-auto rounded-lg border border-border bg-card">
      <table class="w-full text-xs">
        <thead
          class="sticky top-0 border-b border-border bg-card text-xs uppercase text-muted-foreground"
        >
          <tr>
            <th class="px-3 py-2 text-left">時間</th>
            <th class="px-3 py-2 text-left">執行者</th>
            <th class="px-3 py-2 text-left">指令</th>
            <th class="px-3 py-2 text-left">參數</th>
            <th class="px-3 py-2 text-left">目標</th>
            <th class="px-3 py-2 text-left">結果</th>
          </tr>
        </thead>
        <tbody>
          {#each entries as entry, index (index)}
            <tr class="border-b border-border/60">
              <td class="whitespace-nowrap px-3 py-1.5">{entry.timestamp_utc8}</td>
              <td class="px-3 py-1.5">
                {entry.operator}
                <span class="block text-muted-foreground">Lv.{entry.access_level}</span>
              </td>
              <td class="px-3 py-1.5"><code>{entry.command}</code></td>
              <td class="max-w-[16rem] truncate px-3 py-1.5 text-muted-foreground">
                {entry.args || '—'}
              </td>
              <td class="px-3 py-1.5 text-muted-foreground">
                {#if entry.target_serial !== null}
                  <code>0x{entry.target_serial.toString(16).toUpperCase().padStart(8, '0')}</code>
                {/if}
                {#if entry.target_detail}
                  <span class="block">{entry.target_detail}</span>
                {/if}
                {#if entry.target_serial === null && !entry.target_detail}—{/if}
              </td>
              <td class="px-3 py-1.5">
                <span
                  class="rounded px-1.5 py-0.5 {entry.outcome === 'ok'
                    ? 'bg-emerald-600/15 text-emerald-300'
                    : entry.outcome === 'failed'
                      ? 'bg-destructive/15 text-destructive'
                      : 'bg-muted'}"
                >
                  {entry.outcome}
                </span>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>
