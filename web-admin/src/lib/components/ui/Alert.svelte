<script lang="ts">
  import type { Snippet } from 'svelte';

  type Variant = 'info' | 'success' | 'warning' | 'destructive';

  let {
    variant = 'info',
    title,
    class: className = '',
    children,
  }: {
    variant?: Variant;
    title?: string;
    class?: string;
    children: Snippet;
  } = $props();

  const boxClasses: Record<Variant, string> = {
    info: 'border-border bg-muted/40 text-foreground',
    success: 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400',
    warning: 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400',
    destructive: 'border-destructive/40 bg-destructive/10 text-destructive',
  };

  const dotClasses: Record<Variant, string> = {
    info: 'bg-muted-foreground',
    success: 'bg-emerald-500',
    warning: 'bg-amber-500',
    destructive: 'bg-destructive',
  };
</script>

<div class="rounded-lg border p-4 {boxClasses[variant]} {className}" role="alert">
  <div class="flex items-start gap-3">
    <span class="mt-1.5 h-2 w-2 shrink-0 rounded-full {dotClasses[variant]}" aria-hidden="true"></span>
    <div class="min-w-0 flex-1 space-y-1">
      {#if title !== undefined && title.length > 0}
        <p class="text-sm font-semibold">{title}</p>
      {/if}
      <div class="text-sm">
        {@render children()}
      </div>
    </div>
  </div>
</div>
