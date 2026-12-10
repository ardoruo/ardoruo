<script lang="ts">
  type Variant = 'default' | 'success' | 'warning' | 'destructive';

  let {
    value,
    variant = 'default',
    label,
    class: className = '',
  }: {
    value: number;
    variant?: Variant;
    label?: string;
    class?: string;
  } = $props();

  const percent = $derived(
    Number.isFinite(value) ? Math.min(100, Math.max(0, value)) : 0,
  );

  const variantClasses: Record<Variant, string> = {
    default: 'bg-primary',
    success: 'bg-emerald-500',
    warning: 'bg-amber-500',
    destructive: 'bg-destructive',
  };
</script>

<div
  class="h-2 w-full overflow-hidden rounded-full bg-secondary {className}"
  role="progressbar"
  aria-valuemin={0}
  aria-valuemax={100}
  aria-valuenow={Math.round(percent)}
  aria-label={label}
>
  <div
    class="h-full rounded-full transition-[width] duration-300 ease-out {variantClasses[variant]}"
    style:width={`${percent}%`}
  ></div>
</div>
