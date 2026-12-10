<script lang="ts">
  import { onMount } from 'svelte';

  import { ApiError } from '../../api/client';
  import { listBackups, triggerManualSave, type BackupManifest } from '../../api/config';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Alert from '../ui/Alert.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Table from '../ui/Table.svelte';

  let backups = $state<BackupManifest[]>([]);
  let loading = $state(true);
  let refreshing = $state(false);
  let saving = $state(false);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let successMessage = $state<string | null>(null);

  const busy = $derived(saving || refreshing);

  function describeError(error: unknown): string {
    if (error instanceof ApiError) {
      if (error.status === 409) {
        return `${error.message}（已有備份正在執行，請稍候再試。）`;
      }

      const details =
        typeof error.details === 'string' && error.details.trim().length > 0
          ? `（${error.details}）`
          : '';
      return `${error.message}${details}`;
    }

    return error instanceof Error ? error.message : '發生未知錯誤。';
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

  function formatTimestamp(ms: number): string {
    const date = new Date(ms);
    if (Number.isNaN(date.getTime())) {
      return '—';
    }

    return date.toLocaleString('zh-TW', { hour12: false });
  }

  function formatDuration(ms: number): string {
    if (!Number.isFinite(ms) || ms < 0) {
      return '—';
    }

    return ms < 1_000 ? `${Math.round(ms)} ms` : `${(ms / 1_000).toFixed(2)} 秒`;
  }

  async function loadBackupList(
    signal?: AbortSignal,
    mode: 'initial' | 'refresh' = 'refresh',
  ): Promise<void> {
    if (mode === 'initial') {
      loading = true;
    } else {
      refreshing = true;
    }
    loadError = null;

    try {
      backups = await listBackups(signal);
    } catch (error) {
      if (signal?.aborted) {
        return;
      }
      loadError = describeError(error);
    } finally {
      if (!signal?.aborted) {
        if (mode === 'initial') {
          loading = false;
        } else {
          refreshing = false;
        }
      }
    }
  }

  onMount(() => {
    const controller = new AbortController();
    void loadBackupList(controller.signal, 'initial');
    return () => controller.abort();
  });

  async function handleManualSave(): Promise<void> {
    if (saving) {
      return;
    }

    saving = true;
    actionError = null;
    successMessage = null;

    try {
      const result = await triggerManualSave();
      successMessage = `備份完成：${result.file_name}（${formatBytes(result.size_bytes)}，耗時 ${formatDuration(result.total_duration_ms)}）。`;
      await loadBackupList(undefined, 'refresh');
    } catch (error) {
      actionError = describeError(error);
    } finally {
      saving = false;
    }
  }

  function refreshList(): void {
    void loadBackupList(undefined, 'refresh');
  }
</script>

<Card class="overflow-hidden">
  <div class="flex flex-wrap items-start justify-between gap-3 border-b border-border p-5">
    <div class="space-y-1">
      <div class="flex flex-wrap items-center gap-2">
        <h2 class="text-base font-semibold">存檔與熱備份</h2>
        <Badge variant="secondary">{backups.length} 筆</Badge>
        {#if refreshing}
          <Badge variant="outline">更新清單中…</Badge>
        {/if}
      </div>
      <p class="text-sm text-muted-foreground">
        立即觸發完整世界存檔，並以 <code class="rounded bg-muted px-1 py-0.5">VACUUM INTO</code>
        建立 SQLite 熱備份。
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <Button variant="outline" size="sm" onclick={refreshList} disabled={busy}>重新整理</Button>
      <Button size="sm" onclick={handleManualSave} disabled={busy} aria-busy={saving}>
        {#if saving}
          <span
            class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
            aria-hidden="true"
          ></span>
        {/if}
        {saving ? '存檔備份中…' : '立即存檔並建立熱備份'}
      </Button>
    </div>
  </div>

  {#if actionError !== null}
    <div class="px-5 pt-4">
      <ApiErrorBanner
        message={actionError}
        title="存檔或備份失敗"
        compact
        ondismiss={() => (actionError = null)}
      />
    </div>
  {/if}
  {#if successMessage !== null}
    <div class="px-5 pt-4">
      <Alert variant="success" title="操作完成">{successMessage}</Alert>
    </div>
  {/if}
  {#if loadError !== null}
    <div class="px-5 pt-4">
      <ApiErrorBanner
        message={loadError}
        title="備份清單載入失敗"
        compact
        onretry={() => void refreshList()}
      />
    </div>
  {/if}

  <div class="pt-4">
    <Table>
      <caption class="sr-only">歷史備份清單</caption>
      <thead class="border-b border-border bg-muted/40 text-muted-foreground">
        <tr>
          <th class="h-10 px-5 text-left align-middle font-medium">備份檔名</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">建立時間</th>
          <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">大小</th>
          <th class="h-10 px-4 text-left align-middle font-medium">MD5</th>
          <th class="h-10 whitespace-nowrap px-5 text-left align-middle font-medium">完整性</th>
        </tr>
      </thead>
      <tbody>
        {#if loading}
          {#each [0, 1, 2] as row (row)}
            <tr class="border-b border-border last:border-0">
              <td colspan="5" class="p-4">
                <div class="h-4 w-full animate-pulse rounded bg-muted"></div>
              </td>
            </tr>
          {/each}
        {:else if backups.length === 0}
          <tr>
            <td colspan="5" class="p-0">
              <EmptyState
                compact
                title="尚無備份紀錄"
                description="點選「立即存檔並建立熱備份」即可產生第一筆。"
              />
            </td>
          </tr>
        {:else}
          {#each backups as backup (backup.backup_id)}
            <tr class="border-b border-border transition-colors last:border-0 hover:bg-muted/40">
              <td class="px-5 py-3">
                <span class="font-mono text-xs" title={backup.file_name}>{backup.file_name}</span>
              </td>
              <td class="whitespace-nowrap px-4 py-3 text-muted-foreground">
                {formatTimestamp(backup.created_at_ms)}
              </td>
              <td class="whitespace-nowrap px-4 py-3 text-right tabular-nums">
                {formatBytes(backup.size_bytes)}
              </td>
              <td class="px-4 py-3">
                <span class="block max-w-[14rem] break-all font-mono text-[11px] text-muted-foreground">
                  {backup.checksum_md5}
                </span>
              </td>
              <td class="whitespace-nowrap px-5 py-3">
                <Badge variant={backup.sqlite_integrity === 'ok' ? 'success' : 'destructive'}>
                  {backup.sqlite_integrity === 'ok' ? 'OK' : backup.sqlite_integrity || '未知'}
                </Badge>
              </td>
            </tr>
          {/each}
        {/if}
      </tbody>
    </Table>
  </div>
</Card>
