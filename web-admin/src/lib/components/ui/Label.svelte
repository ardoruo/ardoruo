<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    for: htmlFor,
    class: className = '',
    children,
  }: { for?: string; class?: string; children: Snippet } = $props();
</script>

<label for={htmlFor} class="text-sm font-medium leading-none {className}">
  {@render children()}
</label>
