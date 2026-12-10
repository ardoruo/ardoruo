<script lang="ts">
  import type { ScriptCompileDiagnostic, ScriptMutationResult } from '../../api/scripts';
  import Badge from '../ui/Badge.svelte';

  let {
    saving = false,
    result = null,
    diagnostic = null,
    error = null,
    isCore = false,
  }: {
    /** 是否正在儲存並熱重載。 */
    saving?: boolean;
    /** 最近一次成功儲存的結果（含編譯耗時與備份路徑）。 */
    result?: ScriptMutationResult | null;
    /** 後端回傳的預編譯診斷（含行列號與訊息）。 */
    diagnostic?: ScriptCompileDiagnostic | null;
    /** 非語法錯誤的一般儲存失敗訊息。 */
    error?: string | null;
    /** 目前腳本是否為內核保護腳本。 */
    isCore?: boolean;
  } = $props();

  function formatDuration(ms: number): string {
    if (!Number.isFinite(ms) || ms < 0) {
      return '—';
    }

    if (ms === 0) {
      return '0 ms';
    }

    if (ms < 1) {
      return `${ms.toFixed(3)} ms`;
    }

    if (ms < 100) {
      return `${ms.toFixed(2)} ms`;
    }

    return `${ms.toFixed(1)} ms`;
  }

  function fileName(path: string): string {
    const normalized = path.replace(/\\/g, '/');
    const segments = normalized.split('/');
    return segments[segments.length - 1] ?? path;
  }
</script>

{#if saving}
  <div
    class="flex flex-wrap items-center gap-2 rounded-lg border border-border bg-muted/40 p-3 text-sm text-muted-foreground"
    role="status"
    aria-live="polite"
  >
    <span
      class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
      aria-hidden="true"
    ></span>
    正在預編譯並熱重載…
  </div>
{:else if diagnostic !== null}
  <div class="rounded-lg border border-destructive/40 bg-destructive/10 p-3" role="alert">
    <div class="flex flex-wrap items-center gap-2">
      <Badge variant="destructive">預編譯失敗</Badge>
      {#if diagnostic.line > 0}
        <span class="font-mono text-xs text-destructive">
          第 {diagnostic.line} 行，第 {diagnostic.column} 欄
        </span>
      {:else}
        <span class="text-xs text-destructive">後端未提供錯誤位置</span>
      {/if}
    </div>

    <details class="mt-2" open>
      <summary class="cursor-pointer text-xs font-medium text-destructive">詳細錯誤堆疊</summary>
      <pre
        class="mt-1 overflow-x-auto whitespace-pre-wrap break-words rounded-md bg-background/50 p-2 font-mono text-xs text-destructive">{diagnostic.message}</pre>
    </details>
  </div>
{:else if error !== null}
  <div class="rounded-lg border border-destructive/40 bg-destructive/10 p-3" role="alert">
    <div class="flex flex-wrap items-center gap-2">
      <Badge variant="destructive">儲存失敗</Badge>
    </div>
    <pre
      class="mt-1 overflow-x-auto whitespace-pre-wrap break-words font-mono text-xs text-destructive">{error}</pre>
  </div>
{:else if result !== null}
  <div
    class="rounded-lg border border-emerald-500/30 bg-emerald-500/10 p-3"
    role="status"
    aria-live="polite"
  >
    <div class="flex flex-wrap items-center gap-2">
      <Badge variant="success">編譯成功</Badge>
      <span class="text-xs text-emerald-500">
        編譯耗時
        <span class="font-mono tabular-nums">{formatDuration(result.compile_time_ms)}</span>
      </span>

      {#if result.backup_path !== null}
        <Badge variant="outline">已建立 .bak 備份</Badge>
        <code
          class="max-w-full truncate rounded bg-background/50 px-1.5 py-0.5 font-mono text-[11px] text-foreground"
          title={result.backup_path}
        >
          {fileName(result.backup_path)}
        </code>
      {:else if isCore}
        <Badge variant="destructive">內核腳本未備份</Badge>
      {/if}

      {#if isCore}
        <Badge variant="destructive">內核腳本</Badge>
      {/if}
    </div>

    <p class="mt-1 text-xs text-muted-foreground">
      {isCore
        ? '內核腳本已於原子寫入前強制備份舊版，新內容已熱套用至執行中的引擎。'
        : '新內容已通過預編譯並熱套用至執行中的引擎。'}
    </p>
  </div>
{:else}
  <div
    class="rounded-lg border border-dashed border-border bg-muted/20 p-3 text-xs text-muted-foreground"
  >
    尚未儲存。編輯後點選「儲存並熱重載」或按 ⌘/Ctrl + S 觸發預編譯。
  </div>
{/if}
