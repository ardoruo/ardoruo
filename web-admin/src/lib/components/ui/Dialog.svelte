<script lang="ts">
  import type { Snippet } from 'svelte';

  import Button from './Button.svelte';
  import Card from './Card.svelte';

  type Size = 'sm' | 'md' | 'lg';

  let {
    open = $bindable(false),
    title,
    description,
    size = 'md',
    onclose,
    children,
    footer,
  }: {
    /** 是否顯示對話框（支援 `bind:open`）。 */
    open?: boolean;
    /** 對話框標題（同時作為 `aria-label`）。 */
    title: string;
    /** 選填的副標題說明。 */
    description?: string;
    /** 最大寬度（`sm` 384px／`md` 512px／`lg` 672px）。 */
    size?: Size;
    /** 使用者按下 Esc、點選遮罩或關閉鈕時回呼；由呼叫端決定是否實際關閉。 */
    onclose?: () => void;
    children: Snippet;
    footer?: Snippet;
  } = $props();

  const sizeClasses: Record<Size, string> = {
    sm: 'max-w-sm',
    md: 'max-w-lg',
    lg: 'max-w-2xl',
  };

  function handleBackdrop(event: MouseEvent): void {
    if (event.target === event.currentTarget) {
      onclose?.();
    }
  }

  function handleKeydown(event: KeyboardEvent): void {
    if (open && event.key === 'Escape') {
      event.preventDefault();
      onclose?.();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-background/80 p-4 backdrop-blur-sm"
    role="presentation"
    onclick={handleBackdrop}
  >
    <div class="w-full {sizeClasses[size]}" role="dialog" aria-modal="true" aria-label={title}>
      <Card class="max-h-[90vh] overflow-y-auto">
        <div class="flex items-start justify-between gap-3 border-b border-border p-5">
          <div class="space-y-1">
            <h2 class="text-base font-semibold">{title}</h2>
            {#if description !== undefined && description.length > 0}
              <p class="text-sm text-muted-foreground">{description}</p>
            {/if}
          </div>
          <Button variant="ghost" size="icon" aria-label="關閉視窗" onclick={() => onclose?.()}>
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

        <div class="p-5">
          {@render children()}
        </div>

        {#if footer !== undefined}
          <div class="flex flex-wrap items-center justify-end gap-2 border-t border-border p-5">
            {@render footer()}
          </div>
        {/if}
      </Card>
    </div>
  </div>
{/if}
