<script lang="ts">
  import EconomyPanel from '../lib/components/world_ops/EconomyPanel.svelte';
  import ItemTracePanel from '../lib/components/world_ops/ItemTracePanel.svelte';
  import SpawnerLimitsPanel from '../lib/components/world_ops/SpawnerLimitsPanel.svelte';
  import SpawnerPanel from '../lib/components/world_ops/SpawnerPanel.svelte';
  import WorldActionPanel from '../lib/components/world_ops/WorldActionPanel.svelte';
  import BlueprintPanel from '../lib/components/world_ops/BlueprintPanel.svelte';
  import HelpPagePanel from '../lib/components/world_ops/HelpPagePanel.svelte';
  import AuditLogPanel from '../lib/components/world_ops/AuditLogPanel.svelte';
  import { worldOpsStore } from '../lib/stores/world_ops.svelte';

  type TabKey =
    | 'spawners'
    | 'actions'
    | 'limits'
    | 'blueprints'
    | 'help-pages'
    | 'audit'
    | 'trace'
    | 'economy';

  const TABS: ReadonlyArray<{ key: TabKey; label: string; description: string }> = [
    { key: 'spawners', label: '刷怪點管理', description: '存活數、重生倒數與一鍵重生。' },
    { key: 'actions', label: '世界動作', description: '生成、傳送、屬性修改與刷怪點佈設。' },
    {
      key: 'limits',
      label: '數量上限設置',
      description: '位面與城鎮／區域之動物、怪物、NPC 上限。',
    },
    { key: 'blueprints', label: '建築藍圖', description: '藍圖清單、匯出與還原。' },
    { key: 'help-pages', label: '求助單', description: '受理、結案與遊戲內清單同步。' },
    { key: 'audit', label: '稽核日誌', description: 'GM 與 Web 操作共用紀錄。' },
    { key: 'trace', label: '物品 Serial 追蹤', description: '全服定位與歸屬鏈。' },
    { key: 'economy', label: '經濟總量快照', description: '金幣分布與高價值物資。' },
  ];

  let activeTab = $state<TabKey>('spawners');
  let lastFocusToken = 0;

  // 由角色詳情資產分頁要求追蹤物品時，自動切到追蹤分頁。
  $effect(() => {
    const token = worldOpsStore.focusToken;
    if (token === lastFocusToken) {
      return;
    }
    lastFocusToken = token;
    activeTab = 'trace';
  });
</script>

<section class="space-y-6" aria-label="世界運維">
  <div
    class="flex flex-wrap gap-1 rounded-lg border border-border bg-muted/30 p-1"
    role="tablist"
    aria-label="世界運維功能"
  >
    {#each TABS as tab (tab.key)}
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === tab.key}
        class="flex min-w-[8rem] flex-1 flex-col rounded-md px-3 py-2 text-left text-xs font-medium transition-colors {activeTab ===
        tab.key
          ? 'bg-background text-foreground shadow-sm'
          : 'text-muted-foreground hover:bg-background/60 hover:text-foreground'}"
        onclick={() => (activeTab = tab.key)}
      >
        <span>{tab.label}</span>
        <span class="mt-0.5 hidden text-[11px] font-normal text-muted-foreground sm:block">
          {tab.description}
        </span>
      </button>
    {/each}
  </div>

  {#if activeTab === 'spawners'}
    <SpawnerPanel />
  {:else if activeTab === 'actions'}
    <WorldActionPanel />
  {:else if activeTab === 'limits'}
    <SpawnerLimitsPanel />
  {:else if activeTab === 'blueprints'}
    <BlueprintPanel />
  {:else if activeTab === 'help-pages'}
    <HelpPagePanel />
  {:else if activeTab === 'audit'}
    <AuditLogPanel />
  {:else if activeTab === 'trace'}
    <ItemTracePanel />
  {:else}
    <EconomyPanel />
  {/if}
</section>
