<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    title,
    description = '',
    compact = false,
    action,
  }: {
    /** 空資料狀態主訊息。 */
    title: string;
    /** 補充說明或下一步提示。 */
    description?: string;
    /** 嵌入表格或卡片時使用較小留白。 */
    compact?: boolean;
    /** 額外操作按鈕（例如建立第一筆資料）。 */
    action?: Snippet;
  } = $props();
</script>

<div
  class="flex flex-col items-center justify-center gap-2 text-center {compact
    ? 'px-4 py-6'
    : 'px-6 py-10'}"
>
  <span
    class="flex h-10 w-10 items-center justify-center rounded-full border border-dashed border-border bg-muted/40 text-muted-foreground"
    aria-hidden="true"
  >
    <svg class="h-5 w-5" fill="none" viewBox="0 0 24 24" stroke-width="1.6" stroke="currentColor">
      <path
        stroke-linecap="round"
        stroke-linejoin="round"
        d="M2.25 13.5h3.86a2.25 2.25 0 012.012 1.244l.256.512a2.25 2.25 0 002.013 1.244h3.218a2.25 2.25 0 002.013-1.244l.256-.512a2.25 2.25 0 012.013-1.244h3.859m-19.5.338V18a2.25 2.25 0 002.25 2.25h15A2.25 2.25 0 0021.75 18v-4.162c0-.224-.034-.447-.1-.661l-1.955-6.322a2.25 2.25 0 00-2.15-1.605H6.455a2.25 2.25 0 00-2.15 1.605L2.35 13.177a2.25 2.25 0 00-.1.661z"
      />
    </svg>
  </span>

  <p class="text-sm font-medium">{title}</p>
  {#if description.length > 0}
    <p class="max-w-md text-xs text-muted-foreground">{description}</p>
  {/if}
  {#if action !== undefined}
    <div class="mt-1">{@render action()}</div>
  {/if}
</div>
