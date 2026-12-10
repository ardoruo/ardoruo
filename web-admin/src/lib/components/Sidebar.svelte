<script lang="ts">
  import { NAV_ITEMS, type NavItemId } from '../navigation';
  import { auth } from '../stores/auth.svelte';
  import Badge from './ui/Badge.svelte';

  let {
    activePage,
    onNavigate,
  }: {
    activePage: NavItemId;
    onNavigate: (id: NavItemId) => void;
  } = $props();
</script>

<aside
  class="hidden w-64 shrink-0 flex-col border-r border-sidebar-border bg-sidebar text-sidebar-foreground md:flex"
>
  <div class="flex h-16 shrink-0 items-center gap-3 border-b border-sidebar-border px-5">
    <div
      class="flex h-9 w-9 items-center justify-center rounded-lg bg-sidebar-primary text-sm font-bold text-sidebar-primary-foreground"
    >
      AU
    </div>
    <div class="leading-tight">
      <p class="text-sm font-semibold">ArdorUO</p>
      <p class="text-xs text-muted-foreground">管理後台</p>
    </div>
  </div>

  <nav class="flex-1 space-y-1 overflow-y-auto p-3" aria-label="主要導覽">
    {#each NAV_ITEMS as item (item.id)}
      <button
        type="button"
        class="group flex w-full items-center gap-3 rounded-md px-3 py-2 text-left text-sm transition-colors {item.id ===
        activePage
          ? 'bg-sidebar-accent font-medium text-sidebar-accent-foreground'
          : 'text-muted-foreground hover:bg-sidebar-accent/60 hover:text-sidebar-foreground'}"
        aria-current={item.id === activePage ? 'page' : undefined}
        onclick={() => onNavigate(item.id)}
      >
        <svg
          class="h-4 w-4 shrink-0"
          fill="none"
          viewBox="0 0 24 24"
          stroke-width="1.6"
          stroke="currentColor"
          aria-hidden="true"
        >
          <path stroke-linecap="round" stroke-linejoin="round" d={item.icon} />
        </svg>
        <span class="truncate">{item.label}</span>
      </button>
    {/each}
  </nav>

  <div class="shrink-0 space-y-2 border-t border-sidebar-border p-4 text-xs text-muted-foreground">
    <div class="flex items-center justify-between">
      <span>v0.1.0</span>
      <Badge variant="secondary">
        {auth.storageKind === 'local' ? 'localStorage' : 'sessionStorage'}
      </Badge>
    </div>
    <p>Bevy ECS · Axum · Rhai</p>
  </div>
</aside>
