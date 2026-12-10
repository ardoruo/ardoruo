<script lang="ts">
  import type { HTMLSelectAttributes } from 'svelte/elements';

  let {
    value = $bindable(''),
    options,
    class: className = '',
    ...rest
  }: Omit<HTMLSelectAttributes, 'value'> & {
    value?: string;
    options: ReadonlyArray<{ value: string; label: string }>;
    class?: string;
  } = $props();
</script>

<select
  bind:value
  class="flex h-9 w-full cursor-pointer appearance-none rounded-md border border-input bg-transparent px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50 {className}"
  {...rest}
>
  {#each options as option (option.value)}
    <option value={option.value}>{option.label}</option>
  {/each}
</select>
