<script lang="ts">
  import { onDestroy, untrack } from 'svelte';

  import {
    ACCOUNT_ACCESS_LEVEL_LABELS,
    ACCOUNT_STATUS_LABELS,
    getCharacter,
    kickPlayer,
    purgeCharacter,
    rescuePlayer,
    sortCharacters,
    type AccountAccessLevel,
    type AccountStatus,
    type AccountSummary,
    type CharacterDetail,
    type CharacterPurgeSummary,
    type CharacterSummary,
    type UpdateAccountPayload,
  } from '../../api/accounts';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Dialog from '../ui/Dialog.svelte';
  import EmptyState from '../ui/EmptyState.svelte';
  import Input from '../ui/Input.svelte';
  import Select from '../ui/Select.svelte';
  import Table from '../ui/Table.svelte';
  import CharacterRowActions from './CharacterRowActions.svelte';

  let {
    accounts,
    loading = false,
    error = null,
    busyUsername = null,
    query = '',
    total = 0,
    page = 1,
    pageSize = 20,
    refreshToken = 0,
    onquerychange,
    onpagechange,
    onretry,
    onupdate,
    oninspect,
    onpurged,
  }: {
    /** 當頁帳號摘要。 */
    accounts: AccountSummary[];
    /** 是否正在載入清單。 */
    loading?: boolean;
    /** 清單載入失敗訊息；非 `null` 時顯示錯誤橫幅。 */
    error?: string | null;
    /** 正在更新狀態／權限的帳號名稱。 */
    busyUsername?: string | null;
    /** 目前搜尋關鍵字（由父層維護）。 */
    query?: string;
    /** 符合條件的帳號總數。 */
    total?: number;
    /** 目前頁碼（從 1 開始）。 */
    page?: number;
    /** 每頁筆數。 */
    pageSize?: number;
    /** 每次手動重新整理遞增，用於同步刷新展開中的角色資料。 */
    refreshToken?: number;
    /** 搜尋字串變更回呼。 */
    onquerychange?: (value: string) => void;
    /** 要求切換頁碼。 */
    onpagechange?: (page: number) => void;
    /** 載入失敗時的重試回呼。 */
    onretry?: () => void;
    /** 要求更新帳號狀態或權限（由父層呼叫 `PATCH`）。 */
    onupdate?: (account: AccountSummary, patch: UpdateAccountPayload) => void | Promise<void>;
    /** 開啟角色詳情抽屜（資料載入由父層負責）。 */
    oninspect?: (character: CharacterSummary) => void;
    /** 已刪除角色清空成功後通知父層刷新帳號資料。 */
    onpurged?: (
      character: CharacterSummary,
      summary: CharacterPurgeSummary,
    ) => void | Promise<void>;
  } = $props();

  const STATUS_VARIANT: Readonly<
    Record<AccountStatus, 'success' | 'destructive' | 'secondary' | 'outline'>
  > = {
    Active: 'success',
    Banned: 'destructive',
    Suspended: 'secondary',
    Inactive: 'outline',
  };

  const ACCESS_LEVEL_OPTIONS: ReadonlyArray<{ value: string; label: string }> = (
    Object.keys(ACCOUNT_ACCESS_LEVEL_LABELS) as AccountAccessLevel[]
  ).map((level) => ({ value: level, label: ACCOUNT_ACCESS_LEVEL_LABELS[level] }));

  let pendingAccount = $state<AccountSummary | null>(null);
  let pendingAction = $state<'ban' | 'unban' | null>(null);

  let expandedUsername = $state<string | null>(null);
  let detailsByEntity = $state<Record<number, CharacterDetail>>({});
  let detailErrors = $state<Record<number, string>>({});
  let detailsLoading = $state(false);
  let actionBusyEntity = $state<number | null>(null);
  let actionNotice = $state<{
    entityId: number;
    variant: 'success' | 'warning' | 'destructive';
    message: string;
  } | null>(null);

  let expansionController: AbortController | null = null;

  const totalPages = $derived(Math.max(1, Math.ceil(total / Math.max(1, pageSize))));
  const rangeStart = $derived(total === 0 ? 0 : (page - 1) * pageSize + 1);
  const rangeEnd = $derived(Math.min(total, page * pageSize));
  const pendingLabel = $derived(pendingAction === 'ban' ? '封禁' : '解除封禁');

  onDestroy(() => expansionController?.abort());

  // 手動重新整理後，重新向後端取得目前展開帳號的角色線上狀態與詳情。
  $effect(() => {
    const token = refreshToken;
    if (token === 0) {
      return;
    }

    untrack(() => {
      const username = expandedUsername;
      if (username === null) {
        return;
      }

      const account = accounts.find((item) => item.username === username);
      if (account === undefined) {
        expandedUsername = null;
        return;
      }

      actionNotice = null;
      void loadCharacterStates(account);
    });
  });

  function describeError(error: unknown): string {
    if (error instanceof Error) {
      return error.message;
    }

    return '發生未知錯誤。';
  }


  function formatTimestamp(seconds: number): string {
    if (!Number.isFinite(seconds) || seconds <= 0) {
      return '—';
    }

    return new Date(seconds * 1000).toLocaleString('zh-TW', {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
    });
  }

  function summarizeCharacters(account: AccountSummary): string {
    const active = sortCharacters(account.characters).filter(
      (character) => !character.deleted,
    );
    if (active.length === 0) {
      return '尚無角色';
    }

    const names = active.slice(0, 3).map((character) => character.name);
    const suffix = active.length > names.length ? ` 等 ${active.length} 位` : '';
    return `${names.join('、')}${suffix}`;
  }

  function requestStatusToggle(account: AccountSummary): void {
    if (loading || busyUsername !== null) {
      return;
    }

    pendingAccount = account;
    pendingAction = account.status === 'Banned' ? 'unban' : 'ban';
  }

  function cancelStatusToggle(): void {
    pendingAccount = null;
    pendingAction = null;
  }

  function confirmStatusToggle(): void {
    const target = pendingAccount;
    const action = pendingAction;

    pendingAccount = null;
    pendingAction = null;

    if (target === null || action === null) {
      return;
    }

    void onupdate?.(target, { status: action === 'ban' ? 'Banned' : 'Active' });
  }

  function handleAccessLevelChange(account: AccountSummary, raw: string): void {
    const next = raw as AccountAccessLevel;
    if (next === account.access_level) {
      return;
    }

    void onupdate?.(account, { access_level: next });
  }

  async function toggleExpanded(account: AccountSummary): Promise<void> {
    if (expandedUsername === account.username) {
      expandedUsername = null;
      expansionController?.abort();
      expansionController = null;
      detailsLoading = false;
      actionNotice = null;
      return;
    }

    expandedUsername = account.username;
    actionNotice = null;
    await loadCharacterStates(account);
  }

  async function loadCharacterStates(account: AccountSummary): Promise<void> {
    expansionController?.abort();
    const controller = new AbortController();
    expansionController = controller;
    detailsLoading = true;
    detailErrors = {};

    try {
      const results = await Promise.all(
        account.characters.map(async (character) => {
          if (character.deleted) {
            return null;
          }

          try {
            return await getCharacter(character.entity_id, controller.signal);
          } catch (error) {
            if (!controller.signal.aborted) {
              detailErrors = {
                ...detailErrors,
                [character.entity_id]: describeError(error),
              };
            }
            return null;
          }
        }),
      );

      if (controller.signal.aborted) {
        return;
      }

      const next: Record<number, CharacterDetail> = {};
      for (const detail of results) {
        if (detail !== null) {
          next[detail.character_id] = detail;
        }
      }
      detailsByEntity = next;
    } finally {
      if (!controller.signal.aborted) {
        detailsLoading = false;
      }
    }
  }

  function patchCharacterOnline(entityId: number, online: boolean): void {
    const detail = detailsByEntity[entityId];
    if (detail === undefined) {
      return;
    }

    detailsByEntity = { ...detailsByEntity, [entityId]: { ...detail, online } };
  }

  async function handleKick(character: CharacterSummary): Promise<void> {
    if (actionBusyEntity !== null) {
      return;
    }

    actionBusyEntity = character.entity_id;
    actionNotice = null;

    try {
      const result = await kickPlayer(character.entity_id);
      const sessions =
        result.kicked_sessions > 1 ? `（${result.kicked_sessions} 條會話）` : '';
      actionNotice = {
        entityId: character.entity_id,
        variant: 'success',
        message: `已將角色「${character.name}」踢下線${sessions}，原因：${result.reason}`,
      };
      patchCharacterOnline(character.entity_id, false);
    } catch (error) {
      actionNotice = {
        entityId: character.entity_id,
        variant: 'destructive',
        message: `踢線失敗：${describeError(error)}`,
      };
    } finally {
      actionBusyEntity = null;
    }
  }

  async function handlePurge(character: CharacterSummary): Promise<void> {
    if (actionBusyEntity !== null) {
      return;
    }

    actionBusyEntity = character.entity_id;
    actionNotice = null;

    try {
      const summary = await purgeCharacter(character.entity_id);
      const details = [
        `${summary.inventory_items_removed.toLocaleString('zh-TW')} 件物品`,
        `${summary.houses_removed.toLocaleString('zh-TW')} 棟房屋`,
        `${summary.ships_removed.toLocaleString('zh-TW')} 艘船隻`,
        `${summary.stabled_pets_removed.toLocaleString('zh-TW')} 隻寵物`,
      ].join('、');

      actionNotice = {
        entityId: character.entity_id,
        variant: 'success',
        message: `已永久清空角色「${character.name}」的全部信息（${details}${summary.quest_data_cleared ? '，含任務進度' : ''}）。`,
      };

      await onpurged?.(character, summary);
    } catch (error) {
      actionNotice = {
        entityId: character.entity_id,
        variant: 'destructive',
        message: `清空角色失敗：${describeError(error)}`,
      };
    } finally {
      actionBusyEntity = null;
    }
  }

  async function handleRescue(character: CharacterSummary): Promise<void> {
    if (actionBusyEntity !== null) {
      return;
    }

    actionBusyEntity = character.entity_id;
    actionNotice = null;

    try {
      const result = await rescuePlayer(character.entity_id);
      actionNotice = {
        entityId: character.entity_id,
        variant: 'success',
        message: `已將角色「${character.name}」救援傳送至地圖 ${result.map_id}（${result.x}, ${result.y}, ${result.z}）。`,
      };

      const detail = detailsByEntity[character.entity_id];
      if (detail !== undefined) {
        detailsByEntity = {
          ...detailsByEntity,
          [character.entity_id]: {
            ...detail,
            location: {
              map_id: result.map_id,
              x: result.x,
              y: result.y,
              z: result.z,
            },
          },
        };
      }
    } catch (error) {
      actionNotice = {
        entityId: character.entity_id,
        variant: 'destructive',
        message: `救援傳送失敗：${describeError(error)}`,
      };
    } finally {
      actionBusyEntity = null;
    }
  }
</script>

<div class="space-y-4">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div class="relative w-full max-w-sm">
      <span
        class="pointer-events-none absolute inset-y-0 left-3 flex items-center text-muted-foreground"
        aria-hidden="true"
      >
        <svg
          class="h-4 w-4"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
        >
          <path stroke-linecap="round" d="M21 21l-4.35-4.35M11 18a7 7 0 100-14 7 7 0 000 14z" />
        </svg>
      </span>
      <Input
        type="search"
        class="pl-9"
        placeholder="搜尋帳號名稱或電子郵件…"
        aria-label="搜尋帳號"
        value={query}
        oninput={(event) => onquerychange?.(event.currentTarget.value)}
      />
    </div>

    <div class="flex items-center gap-3">
      <p class="text-xs text-muted-foreground" aria-live="polite">
        共 {total.toLocaleString('zh-TW')} 筆 · 顯示 {rangeStart}–{rangeEnd}
      </p>
      <Button
        variant="outline"
        size="sm"
        onclick={() => onretry?.()}
        disabled={loading}
        aria-busy={loading}
      >
        {loading ? '更新中…' : '重新整理'}
      </Button>
    </div>
  </div>

  {#if error !== null}
    <ApiErrorBanner
      message={error}
      title="帳號清單載入失敗"
      compact
      onretry={onretry}
    />
  {/if}

  <Card class="overflow-hidden">
    <Table>
      <thead class="border-b border-border bg-muted/40 text-muted-foreground">
        <tr>
          <th class="h-10 px-5 text-left align-middle font-medium">帳號</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">狀態</th>
          <th class="h-10 whitespace-nowrap px-4 text-left align-middle font-medium">權限</th>
          <th class="hidden h-10 px-4 text-left align-middle font-medium md:table-cell">角色</th>
          <th class="hidden h-10 whitespace-nowrap px-5 text-right align-middle font-medium lg:table-cell">
            最後登入
          </th>
        </tr>
      </thead>
      <tbody class="divide-y divide-border">
        {#if loading && accounts.length === 0}
          {#each [0, 1, 2] as row (row)}
            <tr>
              <td class="px-5 py-4" colspan="5">
                <div class="h-4 w-full max-w-md animate-pulse rounded bg-muted"></div>
              </td>
            </tr>
          {/each}
        {:else if accounts.length === 0}
          <tr>
            <td class="p-0" colspan="5">
              <EmptyState
                compact
                title={query.trim().length > 0 ? '找不到符合條件的帳號' : '尚無帳號資料'}
                description={query.trim().length > 0
                  ? '請調整搜尋關鍵字後重試。'
                  : '資料庫目前沒有可管理的帳號。'}
              />
            </td>
          </tr>
        {:else}
          {#each accounts as account (account.username)}
            {@const isBanned = account.status === 'Banned'}
            {@const busy = busyUsername === account.username}
            {@const sortedCharacters = sortCharacters(account.characters)}
            <tr class="transition-colors hover:bg-muted/30" class:opacity-60={busy}>
              <td class="px-5 py-3">
                <div class="flex items-start gap-2">
                  <button
                    type="button"
                    class="mt-0.5 rounded-md p-1 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
                    aria-expanded={expandedUsername === account.username}
                    aria-label={`展開帳號「${account.username}」的角色清單`}
                    onclick={() => void toggleExpanded(account)}
                  >
                    <svg
                      class="h-4 w-4 transition-transform {expandedUsername === account.username
                        ? 'rotate-90'
                        : ''}"
                      viewBox="0 0 24 24"
                      fill="none"
                      stroke="currentColor"
                      stroke-width="1.8"
                      aria-hidden="true"
                    >
                      <path stroke-linecap="round" stroke-linejoin="round" d="M9 5l7 7-7 7" />
                    </svg>
                  </button>
                  <div class="min-w-0">
                    <p class="truncate font-medium">{account.username}</p>
                    <p class="truncate text-xs text-muted-foreground">{account.email}</p>
                  </div>
                </div>
              </td>
              <td class="whitespace-nowrap px-4 py-3">
                <div class="flex flex-wrap items-center gap-2">
                  <Badge variant={STATUS_VARIANT[account.status]}>
                    {ACCOUNT_STATUS_LABELS[account.status]}
                  </Badge>
                  <button
                    type="button"
                    role="switch"
                    aria-checked={isBanned}
                    aria-label={`切換帳號「${account.username}」的封禁狀態`}
                    class="inline-flex items-center gap-2 rounded-md px-1.5 py-1 text-xs transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50"
                    disabled={busy}
                    onclick={() => requestStatusToggle(account)}
                  >
                    <span
                      class="relative inline-flex h-4.5 w-8 shrink-0 items-center rounded-full transition-colors {isBanned
                        ? 'bg-destructive'
                        : 'bg-emerald-500/80'}"
                      aria-hidden="true"
                    >
                      <span
                        class="inline-block h-3.5 w-3.5 rounded-full bg-background shadow-sm transition-transform {isBanned
                          ? 'translate-x-4'
                          : 'translate-x-0.5'}"
                      ></span>
                    </span>
                    {isBanned ? '已封禁' : '封禁'}
                  </button>
                </div>
              </td>
              <td class="whitespace-nowrap px-4 py-3">
                {#key `${account.username}:${account.access_level}:${busy}`}
                  <Select
                    aria-label={`調整帳號「${account.username}」的權限等級`}
                    value={account.access_level}
                    options={ACCESS_LEVEL_OPTIONS}
                    class="h-8 w-36 text-xs"
                    disabled={busy}
                    onchange={(event) =>
                      handleAccessLevelChange(account, event.currentTarget.value)}
                  />
                {/key}
              </td>
              <td class="hidden max-w-[16rem] px-4 py-3 md:table-cell">
                <p class="truncate text-xs text-muted-foreground" title={summarizeCharacters(account)}>
                  {summarizeCharacters(account)}
                </p>
                <p class="text-xs text-muted-foreground">
                  {account.characters.length.toLocaleString('zh-TW')} 位
                </p>
              </td>
              <td class="hidden whitespace-nowrap px-5 py-3 text-right text-xs text-muted-foreground lg:table-cell">
                {formatTimestamp(account.last_login)}
              </td>
            </tr>
            {#if expandedUsername === account.username}
              <tr class="bg-muted/20">
                <td colspan="5" class="px-5 py-2">
                  {#if actionNotice !== null && sortedCharacters.some((character) => character.entity_id === actionNotice?.entityId)}
                    <div
                      class="mb-2 rounded-lg border px-3 py-2 text-xs {actionNotice.variant === 'destructive'
                        ? 'border-destructive/40 bg-destructive/10 text-destructive'
                        : actionNotice.variant === 'warning'
                          ? 'border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-400'
                          : 'border-emerald-500/40 bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'}"
                      role="status"
                    >
                      {actionNotice.message}
                    </div>
                  {/if}

                  <div class="divide-y divide-border border-t border-border">
                    {#each sortedCharacters as character (character.entity_id)}
                      <CharacterRowActions
                        {character}
                        online={detailsByEntity[character.entity_id]?.online ?? character.online}
                        busy={actionBusyEntity === character.entity_id}
                        onkick={() => handleKick(character)}
                        onrescue={() => handleRescue(character)}
                        onpurge={() => handlePurge(character)}
                        onview={() => oninspect?.(character)}
                      />
                    {:else}
                      <p class="py-4 text-sm text-muted-foreground">此帳號尚無角色資料。</p>
                    {/each}
                  </div>

                  {#if detailsLoading}
                    <p class="pt-1 text-xs text-muted-foreground" aria-live="polite">
                      正在同步角色線上狀態…
                    </p>
                  {:else if Object.keys(detailErrors).length > 0}
                    <p class="pt-1 text-xs text-amber-600 dark:text-amber-400">
                      部分角色狀態載入失敗，踢線按鈕已停用。
                    </p>
                  {/if}
                </td>
              </tr>
            {/if}
          {/each}
        {/if}
      </tbody>
    </Table>
  </Card>

  <div class="flex flex-wrap items-center justify-between gap-3">
    <p class="text-xs text-muted-foreground">第 {page} / {totalPages} 頁</p>
    <div class="flex items-center gap-2">
      <Button
        variant="outline"
        size="sm"
        disabled={loading || page <= 1}
        onclick={() => onpagechange?.(page - 1)}
      >
        上一頁
      </Button>
      <Button
        variant="outline"
        size="sm"
        disabled={loading || page >= totalPages}
        onclick={() => onpagechange?.(page + 1)}
      >
        下一頁
      </Button>
    </div>
  </div>
</div>

<Dialog
  open={pendingAccount !== null}
  title={`確認${pendingLabel}`}
  description={pendingAccount !== null
    ? `帳號「${pendingAccount.username}」將${pendingAction === 'ban' ? '被立即封禁，線上會話會被踢除' : '解除封禁並恢復正常登入'}。`
    : ''}
  onclose={cancelStatusToggle}
>
  <p class="text-sm text-muted-foreground">
    {pendingAction === 'ban'
      ? '封禁後該帳號將無法登入，若角色線上會立即斷線。此操作可隨時透過同一開關復原。'
      : '請確認已排除誤判或客訴，解除後該帳號即可正常登入。'}
  </p>

  {#snippet footer()}
    <Button variant="outline" onclick={cancelStatusToggle}>取消</Button>
    <Button
      variant={pendingAction === 'ban' ? 'destructive' : 'default'}
      onclick={confirmStatusToggle}
    >
      確認{pendingLabel}
    </Button>
  {/snippet}
</Dialog>
