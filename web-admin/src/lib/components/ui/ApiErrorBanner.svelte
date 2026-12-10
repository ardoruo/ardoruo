<script lang="ts">
  import Button from './Button.svelte';

  let {
    message,
    title = 'API 請求失敗',
    compact = false,
    onretry,
    ondismiss,
  }: {
    /** 後端或網路錯誤訊息。 */
    message: string;
    /** 橫幅標題。 */
    title?: string;
    /** 嵌入表格或面板時使用較小留白。 */
    compact?: boolean;
    /** 重試回呼；未提供時不顯示重試按鈕。 */
    onretry?: () => void;
    /** 關閉回呼；未提供時不顯示關閉按鈕。 */
    ondismiss?: () => void;
  } = $props();
</script>

<div
  class="flex flex-wrap items-start gap-3 rounded-lg border border-destructive/40 bg-destructive/10 text-destructive {compact
    ? 'px-4 py-3'
    : 'p-4'}"
  role="alert"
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
      d="M12 9v3.75m0 3.75h.008v.008H12v-.008zM10.34 3.94l-8.4 14.4A1.5 1.5 0 003.24 20.7h17.52a1.5 1.5 0 001.3-2.36l-8.4-14.4a1.5 1.5 0 00-2.62 0z"
    />
  </svg>

  <div class="min-w-0 flex-1 space-y-1">
    <p class="text-sm font-semibold">{title}</p>
    <p class="break-words text-sm">{message}</p>
  </div>

  {#if onretry !== undefined || ondismiss !== undefined}
    <div class="flex shrink-0 items-center gap-2">
      {#if onretry !== undefined}
        <Button
          variant="outline"
          size="sm"
          class="border-destructive/40 text-destructive hover:bg-destructive/10"
          onclick={onretry}
        >
          重試
        </Button>
      {/if}
      {#if ondismiss !== undefined}
        <Button
          variant="ghost"
          size="sm"
          class="text-destructive hover:bg-destructive/10"
          onclick={ondismiss}
        >
          關閉
        </Button>
      {/if}
    </div>
  {/if}
</div>
