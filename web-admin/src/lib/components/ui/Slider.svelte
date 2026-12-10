<script lang="ts">
  import Label from './Label.svelte';

  interface Props {
    id: string;
    label: string;
    description?: string;
    value?: number;
    min: number;
    max: number;
    step: number;
    unit?: string;
    digits?: number;
    disabled?: boolean;
    onValueChange?: (value: number) => void;
  }

  let {
    id,
    label,
    description = '',
    value = $bindable(0),
    min,
    max,
    step,
    unit = '',
    digits = 2,
    disabled = false,
    onValueChange,
  }: Props = $props();

  const display = $derived(
    Number.isFinite(value)
      ? value.toLocaleString('zh-TW', { maximumFractionDigits: digits })
      : '—',
  );

  function handleInput(event: Event): void {
    const next = Number((event.currentTarget as HTMLInputElement).value);
    if (!Number.isFinite(next)) {
      return;
    }

    value = Math.min(max, Math.max(min, next));
    onValueChange?.(value);
  }
</script>

<div class="space-y-2">
  <div class="flex items-center justify-between gap-2">
    <Label for={id}>{label}</Label>
    <span
      class="rounded-md border border-border bg-muted px-2 py-0.5 font-mono text-xs text-muted-foreground"
    >
      {display}{unit}
    </span>
  </div>

  <input
    {id}
    type="range"
    {min}
    {max}
    {step}
    value={value}
    {disabled}
    oninput={handleInput}
    class="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-secondary accent-primary [&::-webkit-slider-thumb]:h-4 [&::-webkit-slider-thumb]:w-4 [&::-webkit-slider-thumb]:appearance-none [&::-webkit-slider-thumb]:rounded-full [&::-webkit-slider-thumb]:bg-primary [&::-webkit-slider-thumb]:shadow disabled:cursor-not-allowed disabled:opacity-50"
  />

  {#if description.length > 0}
    <p class="text-xs text-muted-foreground">{description}</p>
  {/if}
</div>
