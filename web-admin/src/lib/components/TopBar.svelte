<script module lang="ts">
  export type ConnectionStatus = 'checking' | 'online' | 'offline';
</script>

<script lang="ts">
  import { formatUptime, type HealthResponse } from '../api/health';
  import type { NavItem } from '../navigation';
  import Badge from './ui/Badge.svelte';
  import Button from './ui/Button.svelte';

  let {
    activeItem,
    status,
    health,
    errorMessage,
    onRetry,
    onLogout,
  }: {
    activeItem: NavItem;
    status: ConnectionStatus;
    health: HealthResponse | null;
    errorMessage: string | null;
    onRetry: () => void;
    onLogout: () => void;
  } = $props();

  let dark = $state(
    typeof document !== 'undefined' && document.documentElement.classList.contains('dark'),
  );

  function toggleTheme() {
    dark = !dark;
    document.documentElement.classList.toggle('dark', dark);
  }
</script>

<header
  class="flex min-h-16 shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-background/80 px-4 py-2 backdrop-blur sm:px-6 md:h-16 md:flex-nowrap md:py-0"
>
  <nav class="min-w-0" aria-label="目前位置">
    <ol class="flex items-center gap-1.5 text-sm">
      <li class="hidden text-muted-foreground sm:block">ArdorUO</li>
      <li class="hidden text-muted-foreground sm:block" aria-hidden="true">/</li>
      <li class="truncate font-semibold" aria-current="page">{activeItem.label}</li>
    </ol>
  </nav>

  <div class="flex flex-wrap items-center justify-end gap-2 sm:gap-3">
    {#if status === 'online' && health !== null}
      <Badge variant="success" class="whitespace-nowrap">
        <span class="h-1.5 w-1.5 rounded-full bg-emerald-500" aria-hidden="true"></span>
        v{health.version}<span class="hidden sm:inline"> · 運作 {formatUptime(health.uptime_seconds)}</span>
      </Badge>
    {:else if status === 'checking'}
      <Badge variant="secondary" class="whitespace-nowrap">
        <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" aria-hidden="true"></span>
        連線檢查中
      </Badge>
    {:else}
      <Badge variant="destructive" class="whitespace-nowrap">
        <span class="h-1.5 w-1.5 rounded-full bg-white" aria-hidden="true"></span>
        連線失敗
      </Badge>
      {#if errorMessage !== null}
        <span class="hidden max-w-56 truncate text-xs text-destructive lg:block" title={errorMessage}>
          {errorMessage}
        </span>
      {/if}
      <Button variant="outline" size="sm" onclick={onRetry}>重連</Button>
    {/if}

    <Button variant="outline" size="sm" onclick={toggleTheme}>
      {dark ? '淺色模式' : '深色模式'}
    </Button>
    <Button variant="destructive" size="sm" onclick={onLogout}>登出</Button>
  </div>
</header>
