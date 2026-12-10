<script lang="ts">
  import { ApiError } from '../../api/client';
  import { createScript, type ScriptMutationResult } from '../../api/scripts';
  import Alert from '../ui/Alert.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Input from '../ui/Input.svelte';

  const DEFAULT_TEMPLATE = `// 自訂 Rhai 腳本
// 檔案位置：scripts/custom/
// 可使用已註冊的 Host API 與 ECS 世界互動。

print("自訂腳本已載入");
`;

  let {
    open = $bindable(false),
    oncreated,
    onclose,
  }: {
    /** 是否顯示 Modal（支援 `bind:open`）。 */
    open?: boolean;
    /** 建立成功後回呼，附帶後端回傳的腳本摘要。 */
    oncreated?: (script: ScriptMutationResult) => void | Promise<void>;
    /** 使用者取消或關閉 Modal 時回呼。 */
    onclose?: () => void;
  } = $props();

  let filename = $state('');
  let content = $state(DEFAULT_TEMPLATE);
  let submitting = $state(false);
  let errorMessage = $state<string | null>(null);

  $effect(() => {
    if (open) {
      filename = '';
      content = DEFAULT_TEMPLATE;
      errorMessage = null;
      submitting = false;
    }
  });

  function describeError(error: unknown): string {
    if (error instanceof ApiError) {
      if (error.status === 409) {
        return `${error.message}（請改用其他檔名。）`;
      }

      const details =
        typeof error.details === 'string' && error.details.trim().length > 0
          ? `（${error.details}）`
          : '';
      return `${error.message}${details}`;
    }

    return error instanceof Error ? error.message : '發生未知錯誤。';
  }

  /** 將使用者輸入正規化為 `custom/` 下的 `.rhai` 相對 ID。 */
  function buildScriptId(raw: string): { id: string; error: string | null } {
    let value = raw.trim();

    if (value.length === 0) {
      return { id: '', error: '請輸入腳本檔名。' };
    }

    if (value.startsWith('/') || value.includes('\\')) {
      return { id: '', error: '檔名必須是相對於 custom/ 的路徑，不可使用絕對路徑或反斜線。' };
    }

    if (/^[A-Za-z]:/.test(value)) {
      return { id: '', error: '檔名不可包含 Windows 磁碟機代號。' };
    }

    value = value.replace(/^custom\//i, '');

    if (value.toLowerCase().endsWith('.rhai.disabled')) {
      return { id: '', error: '新建腳本不得為停用狀態。' };
    }

    if (!value.toLowerCase().endsWith('.rhai')) {
      value = `${value}.rhai`;
    } else {
      value = `${value.slice(0, -5)}.rhai`;
    }

    const segments = value.split('/');
    if (
      segments.some(
        (segment) => segment.length === 0 || segment === '.' || segment === '..' || segment.includes(':'),
      )
    ) {
      return { id: '', error: '路徑不可包含空片段、`.`、`..` 或磁碟機代號。' };
    }

    if (value === '.rhai') {
      return { id: '', error: '請輸入有效的腳本檔名。' };
    }

    return { id: `custom/${value}`, error: null };
  }

  function close(): void {
    if (submitting) {
      return;
    }

    open = false;
    onclose?.();
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (open && event.key === 'Escape') {
      event.preventDefault();
      close();
    }
  }

  async function handleSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (submitting) {
      return;
    }

    if (content.trim().length === 0) {
      errorMessage = '腳本內容不可為空。';
      return;
    }

    const built = buildScriptId(filename);
    if (built.error !== null) {
      errorMessage = built.error;
      return;
    }

    submitting = true;
    errorMessage = null;

    try {
      const result = await createScript({ id: built.id, content });
      open = false;
      await oncreated?.(result);
    } catch (error) {
      errorMessage = describeError(error);
    } finally {
      submitting = false;
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
  <div class="fixed inset-0 z-50 flex items-center justify-center bg-background/80 p-4 backdrop-blur-sm">
    <div
      class="w-full max-w-2xl"
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-script-title"
      aria-describedby="new-script-description"
    >
      <Card class="max-h-[90vh] overflow-y-auto">
        <form class="flex flex-col" onsubmit={handleSubmit}>
          <div class="flex items-start justify-between gap-3 border-b border-border p-5">
            <div class="space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <h2 id="new-script-title" class="text-base font-semibold">新增自訂腳本</h2>
                <Badge variant="outline">custom/</Badge>
              </div>
              <p id="new-script-description" class="text-sm text-muted-foreground">
                腳本將建立於 <code class="rounded bg-muted px-1 py-0.5">scripts/custom/</code>
                ，經預編譯通過後立即載入。
              </p>
            </div>
            <Button
              variant="ghost"
              size="icon"
              aria-label="關閉新增腳本視窗"
              onclick={close}
              disabled={submitting}
            >
              <svg
                class="h-4 w-4"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="1.8"
                aria-hidden="true"
              >
                <path stroke-linecap="round" d="M6 6l12 12M18 6L6 18" />
              </svg>
            </Button>
          </div>

          <div class="space-y-4 p-5">
            <div class="space-y-2">
              <label for="new-script-filename" class="text-sm font-medium">檔案名稱</label>
              <div class="flex items-center gap-2">
                <span class="font-mono text-sm text-muted-foreground">custom/</span>
                <Input
                  id="new-script-filename"
                  bind:value={filename}
                  placeholder="my_script.rhai"
                  autocomplete="off"
                  spellcheck="false"
                  class="font-mono"
                  disabled={submitting}
                />
              </div>
              <p class="text-xs text-muted-foreground">
                可輸入子目錄（例如 <code class="rounded bg-muted px-1 py-0.5">events/my_script.rhai</code>）；
                未填副檔名時自動補上 <code class="rounded bg-muted px-1 py-0.5">.rhai</code>。
              </p>
            </div>

            <div class="space-y-2">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <label for="new-script-content" class="text-sm font-medium">腳本內容</label>
                <Badge variant="secondary">{content.length} 字元</Badge>
              </div>
              <textarea
                id="new-script-content"
                bind:value={content}
                rows="12"
                spellcheck="false"
                class="w-full resize-y rounded-md border border-input bg-transparent px-3 py-2 font-mono text-xs leading-relaxed shadow-sm transition-colors placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50"
                disabled={submitting}
              ></textarea>
            </div>

            {#if errorMessage !== null}
              <Alert variant="destructive" title="建立腳本失敗">{errorMessage}</Alert>
            {/if}
          </div>

          <div class="flex flex-wrap items-center justify-end gap-2 border-t border-border p-5">
            <Button variant="outline" onclick={close} disabled={submitting}>取消</Button>
            <Button type="submit" disabled={submitting} aria-busy={submitting}>
              {#if submitting}
                <span
                  class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
                  aria-hidden="true"
                ></span>
              {/if}
              {submitting ? '建立中…' : '建立並載入'}
            </Button>
          </div>
        </form>
      </Card>
    </div>
  </div>
{/if}
