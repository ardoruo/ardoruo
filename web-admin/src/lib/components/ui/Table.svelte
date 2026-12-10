<script lang="ts">
  import type { Snippet } from 'svelte';

  let { class: className = '', children }: { class?: string; children: Snippet } = $props();
</script>

<div class="relative w-full overflow-x-auto">
  <table class="w-full caption-bottom text-sm {className}">
    {@render children()}
  </table>
</div>
