<script lang="ts">
  import { onDestroy } from 'svelte';

  import { ApiError } from '../lib/api/client';
  import {
    ACCOUNT_ACCESS_LEVEL_LABELS,
    DEFAULT_ACCOUNT_PAGE_SIZE,
    DEFAULT_BROADCAST_HUE,
    MAX_BROADCAST_MESSAGE_CHARS,
    broadcastMessage,
    getCharacter,
    listAccounts,
    updateAccount,
    type AccountSummary,
    type BroadcastResponse,
    type CharacterDetail,
    type CharacterPurgeSummary,
    type CharacterSummary,
    type UpdateAccountPayload,
  } from '../lib/api/accounts';
  import AccountTable from '../lib/components/accounts/AccountTable.svelte';
  import CharacterInspectorDrawer from '../lib/components/accounts/CharacterInspectorDrawer.svelte';
  import Alert from '../lib/components/ui/Alert.svelte';
  import Badge from '../lib/components/ui/Badge.svelte';
  import Button from '../lib/components/ui/Button.svelte';
  import Dialog from '../lib/components/ui/Dialog.svelte';
  import Input from '../lib/components/ui/Input.svelte';
  import Label from '../lib/components/ui/Label.svelte';

  const SEARCH_DEBOUNCE_MS = 300;
  const PAGE_SIZE = DEFAULT_ACCOUNT_PAGE_SIZE;

  type Notice = {
    variant: 'success' | 'warning' | 'destructive';
    message: string;
  };

  let query = $state('');
  let page = $state(1);
  let accounts = $state<AccountSummary[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let loadError = $state<string | null>(null);
  let busyUsername = $state<string | null>(null);
  let notice = $state<Notice | null>(null);
  /** 每次手動重新整理遞增，通知子元件同步刷新展開中的角色資料。 */
  let refreshToken = $state(0);

  let broadcastOpen = $state(false);
  let broadcastMessageText = $state('');
  let broadcastHue = $state(String(DEFAULT_BROADCAST_HUE));
  let broadcasting = $state(false);
  let broadcastError = $state<string | null>(null);
  let broadcastResult = $state<BroadcastResponse | null>(null);

  let inspectorCharacter = $state<CharacterSummary | null>(null);
  let inspectorDetail = $state<CharacterDetail | null>(null);
  let inspectorLoading = $state(false);
  let inspectorError = $state<string | null>(null);
  let inspectorController: AbortController | null = null;
  let listController: AbortController | null = null;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  const inspectorCache = new Map<number, CharacterDetail>();

  onDestroy(() => {
    listController?.abort();
    inspectorController?.abort();
  });

  const broadcastCharCount = $derived(Array.from(broadcastMessageText.trim()).length);
  const broadcastTooLong = $derived(broadcastCharCount > MAX_BROADCAST_MESSAGE_CHARS);
  const defaultHueHex = DEFAULT_BROADCAST_HUE.toString(16).toUpperCase().padStart(4, '0');

  function describeError(error: unknown): string {
    if (error instanceof ApiError) {
      const details =
        typeof error.details === 'string' && error.details.trim().length > 0
          ? `（${error.details}）`
          : '';
      return `${error.message}${details}`;
    }

    return error instanceof Error ? error.message : '發生未知錯誤。';
  }

  /**
   * 載入帳號分頁清單。
   *
   * 一律先取消前一個請求，避免搜尋／分頁／重新整理交錯時，
   * 較慢的舊回應覆蓋較新的資料。
   */
  async function loadAccounts(
    keyword: string,
    targetPage: number,
    options: { reloadCharacters?: boolean } = {},
  ): Promise<void> {
    listController?.abort();
    const controller = new AbortController();
    listController = controller;

    loading = true;
    loadError = null;

    try {
      const result = await listAccounts(
        { q: keyword.trim(), page: targetPage, page_size: PAGE_SIZE },
        controller.signal,
      );

      if (controller.signal.aborted) {
        return;
      }

      accounts = result.accounts;
      total = result.total;

      if (options.reloadCharacters === true) {
        // 同步更新抽屜標題所用的角色摘要（若目前頁面仍包含該角色）。
        const inspectorTarget = inspectorCharacter;
        if (inspectorTarget !== null) {
          const refreshedCharacter = result.accounts
            .flatMap((item) => item.characters)
            .find((character) => character.entity_id === inspectorTarget.entity_id);
          if (refreshedCharacter !== undefined) {
            inspectorCharacter = refreshedCharacter;
          }
        }

        // 清單已換成最新資料後，再要求展開列重新取得角色線上狀態。
        refreshToken += 1;
      }
    } catch (error) {
      if (controller.signal.aborted) {
        return;
      }

      loadError = describeError(error);
    } finally {
      // 僅最新請求能結束載入狀態，避免被取消的舊請求提前解除 loading。
      if (listController === controller) {
        listController = null;
        if (!controller.signal.aborted) {
          loading = false;
        }
      }
    }
  }

  // 關鍵字輸入 debounce 300ms；頁碼變更立即查詢。
  $effect(() => {
    const keyword = query;
    const targetPage = page;
    const delay = keyword.trim().length > 0 ? SEARCH_DEBOUNCE_MS : 0;

    const timer = setTimeout(() => {
      if (searchTimer === timer) {
        searchTimer = null;
      }
      void loadAccounts(keyword, targetPage);
    }, delay);
    searchTimer = timer;

    return () => {
      clearTimeout(timer);
      if (searchTimer === timer) {
        searchTimer = null;
      }
      listController?.abort();
    };
  });

  function handleQueryChange(value: string): void {
    query = value;
    if (page !== 1) {
      page = 1;
    }
  }

  function handlePageChange(next: number): void {
    page = Math.max(1, next);
  }

  async function refresh(): Promise<void> {
    // 取消尚未觸發的搜尋 debounce，讓手動重新整理立即向後端查詢。
    if (searchTimer !== null) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }

    // 角色詳情快取一律失效，避免抽屜與展開列沿用重新整理前的資料。
    inspectorCache.clear();

    // 先更新帳號清單（含角色摘要），再依最新資料重載展開列與抽屜詳情。
    await loadAccounts(query, page, { reloadCharacters: true });

    if (inspectorCharacter !== null) {
      void loadInspector(inspectorCharacter);
    }
  }

  async function loadInspector(character: CharacterSummary): Promise<void> {
    inspectorController?.abort();
    const controller = new AbortController();
    inspectorController = controller;
    inspectorLoading = true;
    inspectorDetail = null;
    inspectorError = null;

    try {
      const detail = await getCharacter(character.entity_id, controller.signal);
      if (controller.signal.aborted) {
        return;
      }

      inspectorDetail = detail;
      inspectorCache.set(character.entity_id, detail);
    } catch (error) {
      if (controller.signal.aborted) {
        return;
      }

      inspectorError = describeError(error);
    } finally {
      if (!controller.signal.aborted) {
        inspectorLoading = false;
      }
    }
  }

  function openInspector(character: CharacterSummary): void {
    inspectorController?.abort();
    inspectorController = null;
    inspectorCharacter = character;
    inspectorError = null;

    const cached = inspectorCache.get(character.entity_id);
    if (cached !== undefined) {
      inspectorDetail = cached;
      inspectorLoading = false;
      return;
    }

    void loadInspector(character);
  }

  function retryInspector(): void {
    const character = inspectorCharacter;
    if (character === null) {
      return;
    }

    inspectorCache.delete(character.entity_id);
    void loadInspector(character);
  }

  function closeInspector(): void {
    inspectorController?.abort();
    inspectorController = null;
    inspectorCharacter = null;
    inspectorDetail = null;
    inspectorError = null;
    inspectorLoading = false;
  }

  async function handleUpdate(
    account: AccountSummary,
    patch: UpdateAccountPayload,
  ): Promise<void> {
    if (busyUsername !== null) {
      return;
    }

    busyUsername = account.username;
    notice = null;

    try {
      const result = await updateAccount(account.username, patch);
      const updated = result.account;
      accounts = accounts.map((item) =>
        item.username === updated.username ? updated : item,
      );

      let message: string;
      if (patch.status === 'Banned') {
        message = `已封禁帳號「${updated.username}」。`;
      } else if (patch.status === 'Active') {
        message = `已解除帳號「${updated.username}」的封禁。`;
      } else {
        const level = patch.access_level ?? updated.access_level;
        message = `已將帳號「${updated.username}」的權限調整為「${ACCOUNT_ACCESS_LEVEL_LABELS[level]}」。`;
      }

      if (result.kicked_sessions > 0) {
        message += ` 已踢除 ${result.kicked_sessions.toLocaleString('zh-TW')} 條線上會話。`;
      }

      notice =
        result.kick_warning !== undefined && result.kick_warning !== null
          ? { variant: 'warning', message: `${message} 踢線警告：${result.kick_warning}` }
          : { variant: 'success', message };
    } catch (error) {
      notice = { variant: 'destructive', message: describeError(error) };
    } finally {
      busyUsername = null;
    }
  }

  function handlePurged(
    character: CharacterSummary,
    summary: CharacterPurgeSummary,
  ): void {
    inspectorCache.delete(character.entity_id);
    if (inspectorCharacter?.entity_id === character.entity_id) {
      closeInspector();
    }

    notice = {
      variant: 'success',
      message: `已永久清空角色「${character.name}」的全部信息，角色紀錄已從帳號「${summary.account_name}」移除。`,
    };
    void refresh();
  }

  function openBroadcast(): void {
    broadcastMessageText = '';
    broadcastHue = String(DEFAULT_BROADCAST_HUE);
    broadcastError = null;
    broadcastResult = null;
    broadcastOpen = true;
  }

  function closeBroadcast(): void {
    if (broadcasting) {
      return;
    }

    broadcastOpen = false;
  }

  async function submitBroadcast(): Promise<void> {
    if (broadcasting) {
      return;
    }

    const message = broadcastMessageText.trim();
    if (message.length === 0) {
      broadcastError = '廣播訊息不可為空。';
      return;
    }

    const charCount = Array.from(message).length;
    if (charCount > MAX_BROADCAST_MESSAGE_CHARS) {
      broadcastError = `廣播訊息長度超過上限（目前 ${charCount} 字元，上限 ${MAX_BROADCAST_MESSAGE_CHARS} 字元）。`;
      return;
    }

    const hueText = broadcastHue.trim();
    const hue = hueText.length === 0 ? DEFAULT_BROADCAST_HUE : Number(hueText);
    if (!Number.isInteger(hue) || hue < 0 || hue > 0xffff) {
      broadcastError = '字色 Hue 必須是 0–65535 的整數。';
      return;
    }

    broadcasting = true;
    broadcastError = null;
    broadcastResult = null;

    try {
      const result = await broadcastMessage({ message, hue });
      broadcastResult = result;
      broadcastMessageText = '';
    } catch (error) {
      broadcastError = describeError(error);
    } finally {
      broadcasting = false;
    }
  }
</script>

<section class="space-y-6" aria-label="帳號與角色管理">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <p class="text-sm font-medium text-muted-foreground">帳號清單與角色財產</p>
    <Button size="sm" onclick={openBroadcast}>
      <svg
        class="h-4 w-4"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="1.8"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          d="M10.34 4.06a1.5 1.5 0 012.32 1.25v13.38a1.5 1.5 0 01-2.32 1.25l-4.59-3.06H4.5A1.5 1.5 0 013 15.38V8.62A1.5 1.5 0 014.5 7.12h1.25l4.59-3.06zM16.5 8.25a5.25 5.25 0 010 7.5M19.5 5.25a9 9 0 010 13.5"
        />
      </svg>
      全服廣播
    </Button>
  </div>

  {#if notice !== null}
    <Alert variant={notice.variant}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span>{notice.message}</span>
        <Button variant="ghost" size="sm" onclick={() => (notice = null)}>關閉</Button>
      </div>
    </Alert>
  {/if}

  <AccountTable
    {accounts}
    {loading}
    error={loadError}
    {busyUsername}
    {query}
    {total}
    {page}
    pageSize={PAGE_SIZE}
    {refreshToken}
    onquerychange={handleQueryChange}
    onpagechange={handlePageChange}
    onretry={refresh}
    onupdate={handleUpdate}
    oninspect={openInspector}
    onpurged={handlePurged}
  />
</section>

<CharacterInspectorDrawer
  open={inspectorCharacter !== null}
  character={inspectorCharacter}
  detail={inspectorDetail}
  loading={inspectorLoading}
  error={inspectorError}
  onclose={closeInspector}
  onretry={retryInspector}
/>

<Dialog
  open={broadcastOpen}
  title="全服廣播"
  description={`向所有線上會話發送系統訊息，上限 ${MAX_BROADCAST_MESSAGE_CHARS} 字元。`}
  onclose={closeBroadcast}
>
  <div class="space-y-4">
    <div class="space-y-2">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <Label for="broadcast-message">訊息內容</Label>
        <Badge variant={broadcastTooLong ? 'destructive' : 'secondary'}>
          {broadcastCharCount} / {MAX_BROADCAST_MESSAGE_CHARS}
        </Badge>
      </div>
      <textarea
        id="broadcast-message"
        bind:value={broadcastMessageText}
        rows="4"
        placeholder="例如：伺服器將於 10 分鐘後進行維護。"
        class="w-full resize-y rounded-md border border-input bg-transparent px-3 py-2 text-sm leading-relaxed shadow-sm transition-colors placeholder:text-muted-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50"
        disabled={broadcasting}
      ></textarea>
    </div>

    <div class="space-y-2">
      <Label for="broadcast-hue">字色 Hue</Label>
      <Input
        id="broadcast-hue"
        type="number"
        min="0"
        max="65535"
        step="1"
        bind:value={broadcastHue}
        disabled={broadcasting}
      />
      <p class="text-xs text-muted-foreground">
        0–65535 的整數；預設 {DEFAULT_BROADCAST_HUE}（0x{defaultHueHex}）。
      </p>
    </div>

    {#if broadcastError !== null}
      <Alert variant="destructive" title="全服廣播失敗">{broadcastError}</Alert>
    {/if}

    {#if broadcastResult !== null}
      <Alert variant={broadcastResult.delivered_count > 0 ? 'success' : 'warning'}>
        {#if broadcastResult.delivered_count > 0}
          已送達 {broadcastResult.delivered_count.toLocaleString('zh-TW')} 條線上會話（Hue
          {broadcastResult.hue}）。
        {:else}
          目前沒有線上會話，訊息未送達任何玩家（Hue {broadcastResult.hue}）。
        {/if}
      </Alert>
    {/if}
  </div>

  {#snippet footer()}
    <Button variant="outline" onclick={closeBroadcast} disabled={broadcasting}>關閉</Button>
    <Button
      onclick={() => void submitBroadcast()}
      disabled={broadcasting || broadcastCharCount === 0 || broadcastTooLong}
      aria-busy={broadcasting}
    >
      {#if broadcasting}
        <span
          class="h-3.5 w-3.5 animate-spin rounded-full border-2 border-current border-t-transparent"
          aria-hidden="true"
        ></span>
      {/if}
      {broadcasting ? '傳送中…' : '送出廣播'}
    </Button>
  {/snippet}
</Dialog>
