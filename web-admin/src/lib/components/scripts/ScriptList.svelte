<script lang="ts">
  import type { ScriptCategory, ScriptSummary } from '../../api/scripts';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Input from '../ui/Input.svelte';
  import Table from '../ui/Table.svelte';

  type CategoryFilter = 'all' | ScriptCategory;

  let {
    scripts,
    loading = false,
    error = null,
    selectedId = null,
    busyId = null,
    onselect,
    onretry,
    ontoggle,
    ondelete,
  }: {
    /** 由父層載入的腳本摘要清單。 */
    scripts: ScriptSummary[];
    /** 是否正在載入清單。 */
    loading?: boolean;
    /** 清單載入失敗訊息；非 `null` 時顯示錯誤橫幅。 */
    error?: string | null;
    /** 目前選中的腳本 ID（未提供時由元件內部維護）。 */
    selectedId?: string | null;
    /** 正在執行啟停或刪除操作的腳本 ID。 */
    busyId?: string | null;
    /** 點選列時回呼選中的腳本。 */
    onselect?: (script: ScriptSummary) => void;
    /** 載入失敗時的重試回呼。 */
    onretry?: () => void;
    /** 要求切換腳本啟用狀態（僅非內核腳本）。 */
    ontoggle?: (script: ScriptSummary) => void;
    /** 要求刪除腳本（僅非內核腳本）。 */
    ondelete?: (script: ScriptSummary) => void;
  } = $props();

  const CATEGORY_OPTIONS: ReadonlyArray<{ value: CategoryFilter; label: string }> = [
    { value: 'all', label: '全部' },
    { value: 'core', label: '內核' },
    { value: 'system', label: '系統' },
    { value: 'custom', label: '自訂' },
  ];

  const CATEGORY_META: Record<
    ScriptCategory,
    { label: string; variant: 'default' | 'secondary' | 'outline' | 'destructive' }
  > = {
    core: { label: '內核', variant: 'destructive' },
    system: { label: '系統', variant: 'secondary' },
    custom: { label: '自訂', variant: 'outline' },
  };

  const STATUS_META: Record<
    ScriptSummary['status'],
    { label: string; dot: string; text: string }
  > = {
    loaded: { label: '載入成功', dot: 'bg-emerald-500', text: 'text-emerald-500' },
    compile_error: { label: '語法錯誤', dot: 'bg-destructive', text: 'text-destructive' },
    disabled: { label: '已停用', dot: 'bg-muted-foreground/40', text: 'text-muted-foreground' },
  };

  let query = $state('');
  let category = $state<CategoryFilter>('all');
  let internalSelectedId = $state<string | null>(null);
  let expandedId = $state<string | null>(null);

  const activeSelectedId = $derived(selectedId ?? internalSelectedId);
  const hasFilters = $derived(query.trim().length > 0 || category !== 'all');

  const categoryCounts = $derived.by(() => {
    const counts: Record<CategoryFilter, number> = {
      all: scripts.length,
      core: 0,
      system: 0,
      custom: 0,
    };

    for (const script of scripts) {
      counts[script.category] += 1;
    }

    return counts;
  });

  const filteredScripts = $derived.by(() => {
    const keyword = query.trim().toLowerCase();

    return scripts.filter((script) => {
      if (category !== 'all' && script.category !== category) {
        return false;
      }

      if (keyword.length === 0) {
        return true;
      }

      return [script.name, script.id, script.relative_path].some((field) =>
        field.toLowerCase().includes(keyword),
      );
    });
  });

  function formatExecutionTime(ms: number): string {
    if (!Number.isFinite(ms) || ms < 0) {
      return '—';
    }

    if (ms === 0) {
      return '0 ms';
    }

    if (ms < 0.01) {
      return '< 0.01 ms';
    }

    return `${ms < 10 ? ms.toFixed(2) : ms.toFixed(1)} ms`;
  }

  function formatCount(value: number): string {
    return value.toLocaleString('zh-TW');
  }

  function selectScript(script: ScriptSummary): void {
    internalSelectedId = script.id;
    onselect?.(script);
  }

  function toggleError(scriptId: string): void {
    expandedId = expandedId === scriptId ? null : scriptId;
  }

  function resetFilters(): void {
    query = '';
    category = 'all';
  }
</script>

<Card class="overflow-hidden">
  <div class="flex flex-wrap items-start justify-between gap-3 border-b border-border p-5">
    <div class="space-y-1">
      <div class="flex flex-wrap items-center gap-2">
        <h2 class="text-base font-semibold">Rhai 腳本清單</h2>
        <Badge variant="secondary">{formatCount(scripts.length)} 個腳本</Badge>
        {#if loading}
          <Badge variant="outline">載入中…</Badge>
        {/if}
        {#if onretry !== undefined}
          <Button variant="outline" size="sm" onclick={() => onretry()} disabled={loading}>
            重新整理
          </Button>
        {/if}
      </div>
      <p class="text-sm text-muted-foreground">
        檢視腳本載入狀態與執行效能；紅色燈號可展開語法錯誤摘要。
      </p>
    </div>

    <div class="flex w-full flex-wrap items-center gap-2 sm:w-auto">
      <div class="min-w-48 flex-1 sm:flex-none">
        <Input
          bind:value={query}
          type="search"
          placeholder="搜尋腳本名稱或路徑…"
          aria-label="搜尋腳本"
          class="sm:w-64"
        />
      </div>
      {#if hasFilters}
        <Button variant="ghost" size="sm" onclick={resetFilters}>清除篩選</Button>
      {/if}
    </div>
  </div>

  <div class="flex flex-wrap items-center gap-2 border-b border-border px-5 py-3">
    {#each CATEGORY_OPTIONS as option (option.value)}
      <Button
        variant={category === option.value ? 'default' : 'ghost'}
        size="sm"
        aria-pressed={category === option.value}
        onclick={() => (category = option.value)}
      >
        {option.label}
        <span class="text-xs tabular-nums opacity-70">{formatCount(categoryCounts[option.value])}</span>
      </Button>
    {/each}
  </div>

  {#if error !== null}
    <div class="border-b border-border px-5 py-4">
      <ApiErrorBanner
        message={error}
        title="腳本清單載入失敗"
        compact
        onretry={onretry}
      />
    </div>
  {/if}

  <Table>
    <caption class="sr-only">Rhai 腳本清單與載入狀態</caption>
    <thead class="border-b border-border bg-muted/40 text-muted-foreground">
      <tr>
        <th class="h-10 px-5 text-left align-middle font-medium">狀態</th>
        <th class="h-10 px-4 text-left align-middle font-medium">腳本</th>
        <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">分類</th>
        <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">平均耗時</th>
        <th class="h-10 whitespace-nowrap px-4 text-right align-middle font-medium">執行次數</th>
        <th class="h-10 whitespace-nowrap px-5 text-right align-middle font-medium">操作</th>
      </tr>
    </thead>
    <tbody>
      {#if loading}
        {#each [0, 1, 2, 3] as row (row)}
          <tr class="border-b border-border last:border-0">
            <td colspan="6" class="p-4">
              <div class="h-4 w-full animate-pulse rounded bg-muted"></div>
            </td>
          </tr>
        {/each}
      {:else if scripts.length === 0}
        <tr>
          <td colspan="6" class="p-0">
            <EmptyState
              compact
              title="尚無掃描到的腳本"
              description="請確認 scripts/ 目錄內容，或點選上方「重新整理」重新掃描。"
            />
          </td>
        </tr>
      {:else if filteredScripts.length === 0}
        <tr>
          <td colspan="6" class="p-0">
            <EmptyState
              compact
              title="沒有符合條件的腳本"
              description="請調整搜尋關鍵字或切換分類篩選。"
            />
          </td>
        </tr>
      {:else}
        {#each filteredScripts as script (script.id)}
          {@const statusMeta = STATUS_META[script.status]}
          {@const categoryMeta = CATEGORY_META[script.category]}
          {@const isSelected = activeSelectedId === script.id}
          {@const isExpanded = expandedId === script.id}
          <tr
            class="cursor-pointer border-b border-border align-middle transition-colors last:border-0 {isSelected
              ? 'bg-accent/60'
              : 'hover:bg-muted/40'}"
            aria-selected={isSelected}
            onclick={() => selectScript(script)}
            onkeydown={(event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                selectScript(script);
              }
            }}
            tabindex="0"
          >
            <td class="whitespace-nowrap px-5 py-3">
              {#if script.status === 'compile_error'}
                <button
                  type="button"
                  class="inline-flex items-center gap-2 rounded-md px-1.5 py-0.5 text-sm font-medium {statusMeta.text} hover:bg-destructive/10 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
                  title={script.error ?? '語法錯誤'}
                  aria-expanded={isExpanded}
                  aria-controls={`script-error-${script.id}`}
                  onclick={(event) => {
                    event.stopPropagation();
                    toggleError(script.id);
                  }}
                >
                  <span class="h-2 w-2 rounded-full {statusMeta.dot}" aria-hidden="true"></span>
                  {statusMeta.label}
                  <span class="text-xs opacity-70" aria-hidden="true">{isExpanded ? '收合' : '詳情'}</span>
                </button>
              {:else}
                <span
                  class="inline-flex items-center gap-2 px-1.5 py-0.5 text-sm {statusMeta.text}"
                  title={statusMeta.label}
                >
                  <span class="h-2 w-2 rounded-full {statusMeta.dot}" aria-hidden="true"></span>
                  {statusMeta.label}
                </span>
              {/if}
            </td>
            <td class="px-4 py-3">
              <div class="flex flex-col gap-0.5">
                <span class="flex items-center gap-1.5 font-medium">
                  {script.name}
                  {#if script.is_core}
                    <svg
                      class="h-3.5 w-3.5 text-muted-foreground"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      stroke-width="1.8"
                      role="img"
                      aria-label="內核保護腳本"
                    >
                      <rect x="5" y="11" width="14" height="9" rx="2" />
                      <path stroke-linecap="round" d="M8 11V8a4 4 0 0 1 8 0v3" />
                    </svg>
                  {/if}
                </span>
                <span class="font-mono text-xs text-muted-foreground" title={script.relative_path}>
                  {script.relative_path}
                </span>
              </div>
            </td>
            <td class="whitespace-nowrap px-4 py-3">
              <Badge variant={categoryMeta.variant}>{categoryMeta.label}</Badge>
            </td>
            <td class="whitespace-nowrap px-4 py-3 text-right font-mono text-xs tabular-nums">
              {formatExecutionTime(script.average_execution_ms)}
            </td>
            <td class="whitespace-nowrap px-4 py-3 text-right tabular-nums text-muted-foreground">
              {formatCount(script.total_executions)}
            </td>
            <td class="whitespace-nowrap px-5 py-3 text-right">
              {#if script.is_core}
                <span
                  class="inline-flex items-center gap-1.5 text-xs text-muted-foreground"
                  title="內核腳本不可停用或刪除"
                >
                  <svg
                    class="h-3.5 w-3.5"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.8"
                    aria-hidden="true"
                  >
                    <rect x="5" y="11" width="14" height="9" rx="2" />
                    <path stroke-linecap="round" d="M8 11V8a4 4 0 0 1 8 0v3" />
                  </svg>
                  唯讀
                </span>
              {:else if ontoggle !== undefined || ondelete !== undefined}
                <div class="flex items-center justify-end gap-1">
                  {#if ontoggle !== undefined}
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={busyId === script.id}
                      onclick={(event) => {
                        event.stopPropagation();
                        ontoggle?.(script);
                      }}
                    >
                      {busyId === script.id
                        ? '處理中…'
                        : script.status === 'disabled'
                          ? '啟用'
                          : '停用'}
                    </Button>
                  {/if}
                  {#if ondelete !== undefined}
                    <Button
                      variant="ghost"
                      size="sm"
                      class="text-destructive hover:text-destructive"
                      disabled={busyId === script.id}
                      onclick={(event) => {
                        event.stopPropagation();
                        ondelete?.(script);
                      }}
                    >
                      刪除
                    </Button>
                  {/if}
                </div>
              {:else}
                <span class="text-xs text-muted-foreground">—</span>
              {/if}
            </td>
          </tr>
          {#if isExpanded}
            <tr class="border-b border-border bg-destructive/5 last:border-0">
              <td colspan="6" class="px-5 py-4">
                <div id={`script-error-${script.id}`} class="space-y-1">
                  <p class="text-xs font-semibold uppercase tracking-wide text-destructive">錯誤摘要</p>
                  <p class="whitespace-pre-wrap break-words font-mono text-xs text-foreground">
                    {script.error ?? '後端未提供錯誤訊息。'}
                  </p>
                </div>
              </td>
            </tr>
          {/if}
        {/each}
      {/if}
    </tbody>
  </Table>
</Card>
