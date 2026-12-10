<script lang="ts">
  import type { Snippet } from 'svelte';

  type Variant = 'default' | 'secondary' | 'success' | 'outline' | 'destructive';

  let {
    variant = 'default',
    class: className = '',
    children,
  }: { variant?: Variant; class?: string; children: Snippet } = $props();

  const variantClasses: Record<Variant, string> = {
    default: 'border-transparent bg-primary text-primary-foreground',
    secondary: 'border-transparent bg-secondary text-secondary-foreground',
    success: 'border-transparent bg-emerald-500/15 text-emerald-500',
    outline: 'border-border text-foreground',
    destructive: 'border-transparent bg-destructive text-white',
  };
</script>

<span
  class="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-xs font-medium {variantClasses[variant]} {className}"
>
  {@render children()}
</span>
