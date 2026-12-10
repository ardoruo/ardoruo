<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    title,
    description,
    pageLabel,
    badge,
    actions,
  }: {
    /** 頁面主標題（與側邊導覽目前項目一致）。 */
    title: string;
    /** 頁面用途摘要。 */
    description: string;
    /** 麵包屑末端顯示的頁面名稱。 */
    pageLabel: string;
    /** 標題右側狀態徽章。 */
    badge?: Snippet;
    /** 頁面層級操作按鈕。 */
    actions?: Snippet;
  } = $props();
</script>

<div class="flex flex-wrap items-start justify-between gap-3">
  <div class="min-w-0">
    <nav aria-label="麵包屑">
      <ol class="flex items-center gap-1.5 text-xs text-muted-foreground">
        <li>ArdorUO</li>
        <li aria-hidden="true">/</li>
        <li class="truncate font-medium text-foreground" aria-current="page">{pageLabel}</li>
      </ol>
    </nav>

    <div class="mt-1 flex flex-wrap items-center gap-2">
      <h2 class="text-lg font-semibold">{title}</h2>
      {#if badge !== undefined}
        {@render badge()}
      {/if}
    </div>
    <p class="mt-1 text-sm text-muted-foreground">{description}</p>
  </div>

  {#if actions !== undefined}
    <div class="flex shrink-0 flex-wrap items-center gap-2">
      {@render actions()}
    </div>
  {/if}
</div>
