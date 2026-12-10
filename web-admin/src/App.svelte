<script lang="ts">
  import LoginModal from './lib/components/LoginModal.svelte';
  import Sidebar from './lib/components/Sidebar.svelte';
  import TopBar, { type ConnectionStatus } from './lib/components/TopBar.svelte';
  import Badge from './lib/components/ui/Badge.svelte';
  import Card from './lib/components/ui/Card.svelte';
  import EmptyState from './lib/components/ui/EmptyState.svelte';
  import PageHeader from './lib/components/ui/PageHeader.svelte';
  import { ApiError } from './lib/api/client';
  import { fetchHealth, type HealthResponse } from './lib/api/health';
  import { NAV_ITEMS, type NavItemId } from './lib/navigation';
  import { auth } from './lib/stores/auth.svelte';
  import { housingStore } from './lib/stores/housing.svelte';
  import { worldOpsStore } from './lib/stores/world_ops.svelte';
  import DashboardPage from './routes/DashboardPage.svelte';
  import ConfigPage from './routes/ConfigPage.svelte';
  import ScriptsPage from './routes/ScriptsPage.svelte';
  import AiControlPage from './routes/AiControlPage.svelte';
  import AccountsPage from './routes/AccountsPage.svelte';
  import HousesPage from './routes/HousesPage.svelte';
  import WorldOpsPage from './routes/WorldOpsPage.svelte';

  const HEALTH_POLL_INTERVAL_MS = 30_000;

  let activePage = $state<NavItemId>('dashboard');
  const isAuthenticated = $derived(auth.isAuthenticated);
  const activeItem = $derived(NAV_ITEMS.find((item) => item.id === activePage) ?? NAV_ITEMS[0]);

  let connectionStatus = $state<ConnectionStatus>('checking');
  let connectionHealth = $state<HealthResponse | null>(null);
  let connectionError = $state<string | null>(null);

  async function checkConnection() {
    connectionStatus = 'checking';
    connectionError = null;

    try {
      const health = await fetchHealth();
      connectionHealth = health;

      if (health.status === 'ok' && health.ecs_alive) {
        connectionStatus = 'online';
      } else {
        connectionStatus = 'offline';
        connectionError = 'ECS 世界未回應健康檢查。';
      }
    } catch (error) {
      connectionHealth = null;
      connectionStatus = 'offline';
      connectionError =
        error instanceof ApiError ? error.message : '無法連線至管理服務，請確認後端已啟動。';
    }
  }

  // 登入後立即驗證 Token 與後端連線，之後每 30 秒輪詢一次。
  $effect(() => {
    if (!isAuthenticated) {
      connectionStatus = 'checking';
      connectionHealth = null;
      connectionError = null;
      return;
    }

    void checkConnection();
    const timer = setInterval(() => {
      void checkConnection();
    }, HEALTH_POLL_INTERVAL_MS);

    return () => clearInterval(timer);
  });

  function handleLogout() {
    auth.reset();
    activePage = 'dashboard';
  }

  // 角色詳情抽屜要求前往房屋管理頁時，切換路由。
  $effect(() => {
    if (housingStore.requestedPage === 'housing') {
      activePage = 'housing';
      housingStore.consumeRequestedPage();
    }
  });

  // 角色詳情資產分頁要求追蹤物品時，切換至世界運維頁。
  $effect(() => {
    if (worldOpsStore.requestedPage === 'world-ops') {
      activePage = 'world-ops';
      worldOpsStore.consumeRequestedPage();
    }
  });
</script>

{#if !isAuthenticated}
  <LoginModal />
{:else}
  <div class="flex min-h-screen bg-background text-foreground">
    <Sidebar {activePage} onNavigate={(id) => (activePage = id)} />

    <div class="flex min-w-0 flex-1 flex-col">
      <TopBar
        {activeItem}
        status={connectionStatus}
        health={connectionHealth}
        errorMessage={connectionError}
        onRetry={checkConnection}
        onLogout={handleLogout}
      />

      <nav
        class="border-b border-border bg-background/80 px-3 py-2 backdrop-blur md:hidden"
        aria-label="主要導覽（行動版）"
      >
        <div class="flex gap-1 overflow-x-auto pb-1">
          {#each NAV_ITEMS as item (item.id)}
            <button
              type="button"
              class="inline-flex shrink-0 items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium transition-colors {item.id ===
              activePage
                ? 'bg-secondary text-secondary-foreground'
                : 'text-muted-foreground hover:bg-accent hover:text-accent-foreground'}"
              aria-current={item.id === activePage ? 'page' : undefined}
              onclick={() => (activePage = item.id)}
            >
              <svg
                class="h-3.5 w-3.5 shrink-0"
                fill="none"
                viewBox="0 0 24 24"
                stroke-width="1.6"
                stroke="currentColor"
                aria-hidden="true"
              >
                <path stroke-linecap="round" stroke-linejoin="round" d={item.icon} />
              </svg>
              <span>{item.label}</span>
            </button>
          {/each}
        </div>
      </nav>

      <main class="flex-1 p-4 sm:p-6">
        <div class="mx-auto max-w-5xl space-y-6">
          <PageHeader
            title={activeItem.label}
            description={activeItem.description}
            pageLabel={activeItem.label}
          >
            {#snippet badge()}
              {#if activePage === 'dashboard'}
                <Badge variant="success">即時監控</Badge>
              {:else if activePage === 'config'}
                <Badge variant="success">熱更新</Badge>
              {:else if activePage === 'scripts'}
                <Badge variant="success">線上管理</Badge>
              {:else if activePage === 'npc-ai'}
                <Badge variant="success">算力監控</Badge>
              {:else if activePage === 'accounts'}
                <Badge variant="success">帳號管理</Badge>
              {:else if activePage === 'housing'}
                <Badge variant="success">地產稽核</Badge>
              {:else if activePage === 'world-ops'}
                <Badge variant="success">世界運維</Badge>
              {:else}
                <Badge variant="secondary">模組骨架</Badge>
              {/if}
            {/snippet}
          </PageHeader>

          {#if activePage === 'dashboard'}
            <DashboardPage />
          {:else if activePage === 'config'}
            <ConfigPage />
          {:else if activePage === 'scripts'}
            <ScriptsPage />
          {:else if activePage === 'npc-ai'}
            <AiControlPage />
          {:else if activePage === 'accounts'}
            <AccountsPage />
          {:else if activePage === 'housing'}
            <HousesPage />
          {:else if activePage === 'world-ops'}
            <WorldOpsPage />
          {:else}
            <Card class="p-6">
              <EmptyState
                title="功能開發中"
                description="此分頁將於後續階段接入後端 API，目前僅提供導覽與版面骨架。"
              />
            </Card>
          {/if}
        </div>
      </main>
    </div>
  </div>
{/if}
