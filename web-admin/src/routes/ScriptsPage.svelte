<script lang="ts">
  import { onMount } from 'svelte';

  import { ApiError } from '../lib/api/client';
  import {
    deleteScript,
    getScript,
    listScripts,
    parseScriptCompileDiagnostic,
    toggleScript,
    updateScript,
    type ScriptCompileDiagnostic,
    type ScriptMutationResult,
    type ScriptSummary,
  } from '../lib/api/scripts';
  import CodeEditor from '../lib/components/scripts/CodeEditor.svelte';
  import CompileFeedbackBar from '../lib/components/scripts/CompileFeedbackBar.svelte';
  import NewScriptModal from '../lib/components/scripts/NewScriptModal.svelte';
  import ScriptList from '../lib/components/scripts/ScriptList.svelte';
  import ApiErrorBanner from '../lib/components/ui/ApiErrorBanner.svelte';
  import Badge from '../lib/components/ui/Badge.svelte';
  import Button from '../lib/components/ui/Button.svelte';
  import Card from '../lib/components/ui/Card.svelte';
  import EmptyState from '../lib/components/ui/EmptyState.svelte';

  const STATUS_LABEL: Record<ScriptSummary['status'], string> = {
    loaded: '載入成功',
    compile_error: '語法錯誤',
    disabled: '已停用',
  };

  const STATUS_VARIANT: Record<
    ScriptSummary['status'],
    'success' | 'destructive' | 'secondary'
  > = {
    loaded: 'success',
    compile_error: 'destructive',
    disabled: 'secondary',
  };

  let scripts = $state<ScriptSummary[]>([]);
  let loading = $state(true);
  let refreshing = $state(false);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let actionId = $state<string | null>(null);
  let selectedId = $state<string | null>(null);
  let showCreate = $state(false);

  let editorContent = $state('');
  let editorFilename = $state<string | null>(null);
  let editorLoading = $state(false);
  let editorError = $state<string | null>(null);
  let saving = $state(false);
  let saveError = $state<string | null>(null);
  let compileDiagnostic = $state<ScriptCompileDiagnostic | null>(null);
  let lastSaveResult = $state<ScriptMutationResult | null>(null);
  /** 最近一次載入或成功儲存的內容，用於判斷是否有未儲存變更。 */
  let savedContent = $state('');

  let showUnsavedDialog = $state(false);
  let pendingSelectionId = $state<string | null>(null);
  let pendingNavigationButton = $state<HTMLButtonElement | null>(null);
  let bypassNavigationGuard = false;

  const selectedScript = $derived(scripts.find((script) => script.id === selectedId) ?? null);
  const busy = $derived(loading || refreshing);
  const isDirty = $derived(
    selectedScript !== null && !editorLoading && editorContent !== savedContent,
  );

  function describeError(error: unknown): string {
    if (error instanceof ApiError) {
      if (error.status === 403) {
        return `${error.message}（內核腳本受保護，無法停用或刪除。）`;
      }

      const details =
        typeof error.details === 'string' && error.details.trim().length > 0
          ? `（${error.details}）`
          : '';
      return `${error.message}${details}`;
    }

    return error instanceof Error ? error.message : '發生未知錯誤。';
  }

  async function loadScripts(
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
      const list = await listScripts(signal);
      scripts = list;

      if (selectedId !== null && !list.some((script) => script.id === selectedId)) {
        selectedId = null;
      }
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
    void loadScripts(controller.signal, 'initial');
    document.addEventListener('click', handleDocumentClickCapture, true);

    return () => {
      controller.abort();
      document.removeEventListener('click', handleDocumentClickCapture, true);
    };
  });

  // 瀏覽器重新整理或關閉分頁時，若有未儲存變更則攔截離開。
  $effect(() => {
    if (!isDirty) {
      return;
    }

    const handler = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = '';
    };

    window.addEventListener('beforeunload', handler);
    return () => window.removeEventListener('beforeunload', handler);
  });

  // 選取腳本時載入完整原始碼；切換或離開時取消尚未完成的請求。
  $effect(() => {
    const id = selectedId;

    if (id === null) {
      editorContent = '';
      savedContent = '';
      editorFilename = null;
      editorLoading = false;
      editorError = null;
      lastSaveResult = null;
      return;
    }

    const controller = new AbortController();
    editorLoading = true;
    editorError = null;
    saveError = null;
    lastSaveResult = null;
    compileDiagnostic = null;

    void (async () => {
      try {
        const detail = await getScript(id, controller.signal);
        if (controller.signal.aborted) {
          return;
        }

        editorContent = detail.content;
        savedContent = detail.content;
        editorFilename = detail.name;
      } catch (error) {
        if (controller.signal.aborted) {
          return;
        }

        editorError = describeError(error);
      } finally {
        if (!controller.signal.aborted) {
          editorLoading = false;
        }
      }
    })();

    return () => controller.abort();
  });

  function refresh(): void {
    void loadScripts(undefined, 'refresh');
  }

  async function handleCreated(result: ScriptMutationResult): Promise<void> {
    selectedId = result.id;
    actionError = null;
    await loadScripts(undefined, 'refresh');
  }

  async function handleSave(content: string): Promise<void> {
    const target = selectedScript;

    if (target === null || saving) {
      return;
    }

    saving = true;
    saveError = null;
    compileDiagnostic = null;
    lastSaveResult = null;

    try {
      const result = await updateScript(target.id, content);
      scripts = scripts.map((item) => (item.id === result.id ? result : item));
      savedContent = content;
      lastSaveResult = result;
    } catch (error) {
      const diagnostic = parseScriptCompileDiagnostic(error);

      if (diagnostic !== null) {
        compileDiagnostic = diagnostic;
      } else {
        saveError = describeError(error);
      }
    } finally {
      saving = false;
    }
  }

  /** 選取腳本前先檢查未儲存變更，必要時開啟二次確認對話框。 */
  function requestScriptSelection(script: ScriptSummary): void {
    if (script.id === selectedId || saving) {
      return;
    }

    if (isDirty) {
      pendingSelectionId = script.id;
      pendingNavigationButton = null;
      showUnsavedDialog = true;
      return;
    }

    selectedId = script.id;
  }

  function cancelUnsavedChanges(): void {
    showUnsavedDialog = false;
    pendingSelectionId = null;
    pendingNavigationButton = null;
  }

  function discardChangesAndProceed(): void {
    const targetId = pendingSelectionId;
    const navButton = pendingNavigationButton;

    showUnsavedDialog = false;
    pendingSelectionId = null;
    pendingNavigationButton = null;
    // 使用者確認放棄變更，先同步基準內容以避免再次攔截。
    savedContent = editorContent;

    bypassNavigationGuard = true;
    try {
      if (targetId !== null) {
        selectedId = targetId;
      } else if (navButton !== null) {
        navButton.click();
      }
    } finally {
      bypassNavigationGuard = false;
    }
  }

  /** 攔截側邊欄導覽，避免未儲存變更在切換分頁時遺失。 */
  function handleDocumentClickCapture(event: MouseEvent): void {
    if (bypassNavigationGuard || !isDirty) {
      return;
    }

    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }

    const navButton = target.closest<HTMLButtonElement>('nav[aria-label="主要導覽"] button');
    if (navButton === null || navButton.getAttribute('aria-current') === 'page') {
      return;
    }

    event.preventDefault();
    event.stopImmediatePropagation();
    pendingSelectionId = null;
    pendingNavigationButton = navButton;
    showUnsavedDialog = true;
  }

  function handleWindowKeydown(event: KeyboardEvent): void {
    if (showUnsavedDialog && event.key === 'Escape') {
      event.preventDefault();
      cancelUnsavedChanges();
    }
  }

  async function handleToggle(script: ScriptSummary): Promise<void> {
    if (script.is_core || actionId !== null) {
      return;
    }

    actionId = script.id;
    actionError = null;

    try {
      const updated = await toggleScript(script.id);
      scripts = scripts.map((item) => (item.id === updated.id ? updated : item));
    } catch (error) {
      actionError = describeError(error);
    } finally {
      actionId = null;
    }
  }

  async function handleDelete(script: ScriptSummary): Promise<void> {
    if (script.is_core || actionId !== null) {
      return;
    }

    const confirmed = window.confirm(`確定要刪除腳本「${script.name}」？此操作無法復原。`);
    if (!confirmed) {
      return;
    }

    actionId = script.id;
    actionError = null;

    try {
      await deleteScript(script.id);
      scripts = scripts.filter((item) => item.id !== script.id);

      if (selectedId === script.id) {
        selectedId = null;
      }
    } catch (error) {
      actionError = describeError(error);
    } finally {
      actionId = null;
    }
  }
</script>

<div class="space-y-6">
  <div class="flex flex-wrap items-center justify-end gap-2">
    <Button variant="outline" size="sm" onclick={refresh} disabled={busy}>重新整理</Button>
    <Button size="sm" onclick={() => (showCreate = true)}>新增自訂腳本</Button>
  </div>

  {#if actionError !== null}
    <ApiErrorBanner
      message={actionError}
      title="腳本操作失敗"
      compact
      ondismiss={() => (actionError = null)}
    />
  {/if}

  <ScriptList
    {scripts}
    loading={busy}
    error={loadError}
    {selectedId}
    busyId={actionId}
    onselect={requestScriptSelection}
    onretry={refresh}
    ontoggle={handleToggle}
    ondelete={handleDelete}
  />

  <Card class="p-5">
    {#if selectedScript !== null}
      <div class="flex flex-wrap items-start justify-between gap-4">
        <div class="space-y-1">
          <div class="flex flex-wrap items-center gap-2">
            <h3 class="text-base font-semibold">{selectedScript.name}</h3>
            <Badge variant={STATUS_VARIANT[selectedScript.status]}>
              {STATUS_LABEL[selectedScript.status]}
            </Badge>
            {#if selectedScript.is_core}
              <Badge variant="destructive">內核保護</Badge>
            {/if}
            {#if isDirty}
              <Badge variant="outline">未儲存</Badge>
            {/if}
          </div>
          <p class="font-mono text-xs text-muted-foreground">{selectedScript.id}</p>
        </div>
        <dl class="flex flex-wrap gap-x-6 gap-y-2 text-sm">
          <div>
            <dt class="text-xs text-muted-foreground">平均耗時</dt>
            <dd class="font-mono tabular-nums">
              {selectedScript.average_execution_ms.toFixed(2)} ms
            </dd>
          </div>
          <div>
            <dt class="text-xs text-muted-foreground">執行次數</dt>
            <dd class="tabular-nums">{selectedScript.total_executions.toLocaleString('zh-TW')}</dd>
          </div>
          <div>
            <dt class="text-xs text-muted-foreground">分類</dt>
            <dd>{selectedScript.category}</dd>
          </div>
        </dl>
      </div>

      <div class="mt-4 flex flex-wrap items-center justify-between gap-2 border-t border-border pt-4">
        <p class="text-sm text-muted-foreground">
          編輯後點選「儲存並熱重載」，或按
          <kbd class="rounded border border-border bg-muted px-1.5 py-0.5 font-mono text-[10px]">
            ⌘/Ctrl
          </kbd>
          +
          <kbd class="rounded border border-border bg-muted px-1.5 py-0.5 font-mono text-[10px]">
            S
          </kbd>
          快捷儲存。
        </p>
        <Button
          size="sm"
          onclick={() => void handleSave(editorContent)}
          disabled={saving || editorLoading || editorError !== null}
          aria-busy={saving}
        >
          {#if saving}
            <span
              class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
              aria-hidden="true"
            ></span>
          {/if}
          {saving ? '儲存中…' : '儲存並熱重載'}
        </Button>
      </div>

      {#if selectedScript.error !== null && compileDiagnostic === null && saveError === null}
        <p
          class="mt-4 whitespace-pre-wrap break-words rounded-lg border border-border bg-muted/30 p-3 font-mono text-xs text-muted-foreground"
        >
          <span class="font-sans font-medium text-foreground">目前註冊表錯誤：</span>
          {selectedScript.error}
        </p>
      {/if}

      <div class="mt-4">
        {#if editorLoading}
          <Card class="p-6 text-center text-sm text-muted-foreground">
            正在載入腳本內容…
          </Card>
        {:else if editorError !== null}
          <ApiErrorBanner message={editorError} title="腳本內容載入失敗" compact />
        {:else}
          <CodeEditor
            bind:value={editorContent}
            filename={editorFilename}
            diagnostic={compileDiagnostic}
            onsave={handleSave}
          />

          <div class="mt-3">
            <CompileFeedbackBar
              {saving}
              result={lastSaveResult}
              diagnostic={compileDiagnostic}
              error={saveError}
              isCore={selectedScript.is_core}
            />
          </div>
        {/if}
      </div>
    {:else}
      <EmptyState
        title="尚未選擇腳本"
        description="請從上方列表選擇腳本，或點選「新增自訂腳本」建立第一支腳本。"
      />
    {/if}
  </Card>
</div>

<NewScriptModal bind:open={showCreate} oncreated={handleCreated} />

<svelte:window onkeydown={handleWindowKeydown} />

{#if showUnsavedDialog}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-background/80 p-4 backdrop-blur-sm"
    role="presentation"
  >
    <div
      class="w-full max-w-md"
      role="dialog"
      aria-modal="true"
      aria-labelledby="unsaved-dialog-title"
      aria-describedby="unsaved-dialog-description"
    >
      <Card>
        <div class="space-y-3 border-b border-border p-5">
          <div class="flex flex-wrap items-center gap-2">
            <Badge variant="destructive">未儲存變更</Badge>
            <h3 id="unsaved-dialog-title" class="text-base font-semibold">確定要放棄編輯內容？</h3>
          </div>
          <p id="unsaved-dialog-description" class="text-sm text-muted-foreground">
            腳本「{editorFilename ?? selectedScript?.name ?? '目前腳本'}
            」有尚未儲存的變更，切換或離開後將無法復原。
          </p>
        </div>
        <div class="flex flex-wrap items-center justify-end gap-2 p-5">
          <Button variant="outline" onclick={cancelUnsavedChanges}>繼續編輯</Button>
          <Button variant="destructive" onclick={discardChangesAndProceed}>放棄變更並繼續</Button>
        </div>
      </Card>
    </div>
  </div>
{/if}
