<script lang="ts">
  import type { CharacterSummary } from '../../api/accounts';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Dialog from '../ui/Dialog.svelte';

  let {
    character,
    online = null,
    loading = false,
    busy = false,
    onkick,
    onrescue,
    onpurge,
    onview,
  }: {
    /** 所屬帳號下的角色摘要。 */
    character: CharacterSummary;
    /** 線上狀態；`null` 代表尚未取得。 */
    online?: boolean | null;
    /** 是否正在載入角色線上狀態。 */
    loading?: boolean;
    /** 是否正在執行干預指令。 */
    busy?: boolean;
    /** 確認後踢除角色。 */
    onkick?: () => void | Promise<void>;
    /** 確認後將角色救援傳送至安全點。 */
    onrescue?: () => void | Promise<void>;
    /** 確認後永久清空已刪除角色的全部信息。 */
    onpurge?: () => void | Promise<void>;
    /** 開啟角色詳情預覽。 */
    onview?: () => void;
  } = $props();

  type RowAction = 'kick' | 'rescue' | 'purge';

  let pendingAction = $state<RowAction | null>(null);
  let confirming = $state(false);

  const kickDisabled = $derived(loading || online !== true || busy || character.deleted);
  const purgeDisabled = $derived(busy || !character.deleted);
  const statusText = $derived(
    character.deleted
      ? '已刪除'
      : loading
        ? '檢查中…'
        : online === true
          ? '線上'
          : online === false
            ? '離線'
            : '狀態未知',
  );
  const statusDot = $derived(
    character.deleted
      ? 'bg-destructive/50'
      : loading
        ? 'bg-amber-500 animate-pulse'
        : online === true
          ? 'bg-emerald-500'
          : online === false
            ? 'bg-muted-foreground/40'
            : 'bg-muted-foreground/25',
  );
  const pendingTitle = $derived(
    pendingAction === 'kick'
      ? '確認踢下線'
      : pendingAction === 'rescue'
        ? '確認救援傳送'
        : '確認清空全部信息',
  );
  const pendingDescription = $derived(
    pendingAction === 'kick'
      ? `角色「${character.name}」將被立即踢出遊戲並收到系統訊息。`
      : pendingAction === 'rescue'
        ? `角色「${character.name}」將被傳送至 Britain 安全點 (1438, 1695, 0)。`
        : `將永久刪除角色「${character.name}」的所有存檔資料，此操作不可復原。`,
  );
  const pendingHint = $derived(
    pendingAction === 'kick'
      ? '請確認已掌握違規事證；踢線後玩家可立即重新登入。'
      : pendingAction === 'rescue'
        ? '救援傳送會同步更新角色座標並推送移動封包，請確認角色目前線上。'
        : '將移除角色本體、屬性、技能、座標、背包與銀行資產、名下房屋、船隻與獸欄寵物，以及任務進度。',
  );
  const confirmLabel = $derived(
    pendingAction === 'kick'
      ? '確認踢下線'
      : pendingAction === 'rescue'
        ? '確認傳送'
        : '確認清空',
  );

  function requestAction(action: RowAction): void {
    if (busy) {
      return;
    }
    if (action === 'kick' && kickDisabled) {
      return;
    }
    if (action === 'purge' && purgeDisabled) {
      return;
    }

    pendingAction = action;
  }

  function cancelAction(): void {
    if (confirming) {
      return;
    }

    pendingAction = null;
  }

  async function confirmAction(): Promise<void> {
    const action = pendingAction;
    if (action === null || confirming) {
      return;
    }

    confirming = true;
    try {
      if (action === 'kick') {
        await onkick?.();
      } else if (action === 'rescue') {
        await onrescue?.();
      } else {
        await onpurge?.();
      }
      pendingAction = null;
    } finally {
      confirming = false;
    }
  }

  function formatPlaytime(seconds: number): string {
    if (!Number.isFinite(seconds) || seconds <= 0) {
      return '0 小時';
    }

    return `${(seconds / 3600).toFixed(1)} 小時`;
  }
</script>

<div class="flex flex-wrap items-center justify-between gap-3 py-2.5">
  <div class="flex min-w-0 items-center gap-3">
    <span class="h-2.5 w-2.5 shrink-0 rounded-full {statusDot}" aria-hidden="true"></span>
    <div class="min-w-0">
      <div class="flex flex-wrap items-center gap-2">
        <span class="truncate text-sm font-medium">{character.name}</span>
        <span class="text-xs text-muted-foreground">{statusText}</span>
        {#if character.deleted}
          <Badge variant="outline">已刪除</Badge>
        {/if}
      </div>
      <p class="truncate text-xs text-muted-foreground">
        ID 0x{character.entity_id.toString(16).toUpperCase().padStart(8, '0')} · 遊玩
        {formatPlaytime(character.total_play_time)}
      </p>
    </div>
  </div>

  <div class="flex flex-wrap items-center gap-2">
    {#if character.deleted}
      <Button
        variant="destructive"
        size="sm"
        disabled={purgeDisabled}
        aria-label={`清空角色「${character.name}」的全部信息`}
        onclick={() => requestAction('purge')}
      >
        清空全部信息
      </Button>
    {:else}
      <Button
        variant="outline"
        size="sm"
        disabled={kickDisabled}
        onclick={() => requestAction('kick')}
      >
        踢下線
      </Button>
      <Button
        variant="outline"
        size="sm"
        disabled={loading || busy}
        onclick={() => requestAction('rescue')}
      >
        救援傳送
      </Button>
    {/if}
    <Button
      variant="ghost"
      size="sm"
      aria-haspopup="dialog"
      aria-label={`檢視角色「${character.name}」的完整詳情`}
      onclick={() => onview?.()}
      disabled={busy}
    >
      檢視詳情
    </Button>
  </div>
</div>

<Dialog
  open={pendingAction !== null}
  title={pendingTitle}
  description={pendingDescription}
  size="sm"
  onclose={cancelAction}
>
  <p class="text-sm text-muted-foreground">
    {pendingHint}
  </p>

  {#snippet footer()}
    <Button variant="outline" onclick={cancelAction} disabled={confirming}>取消</Button>
    <Button
      variant={pendingAction === 'rescue' ? 'default' : 'destructive'}
      onclick={() => void confirmAction()}
      disabled={confirming}
      aria-busy={confirming}
    >
      {#if confirming}
        <span
          class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
          aria-hidden="true"
        ></span>
      {/if}
      {confirming ? '執行中…' : confirmLabel}
    </Button>
  {/snippet}
</Dialog>
