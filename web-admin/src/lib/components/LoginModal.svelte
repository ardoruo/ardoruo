<script lang="ts">
  import { auth, type TokenStorageKind } from '../stores/auth.svelte';
  import Alert from './ui/Alert.svelte';
  import Badge from './ui/Badge.svelte';
  import Button from './ui/Button.svelte';
  import Card from './ui/Card.svelte';
  import Input from './ui/Input.svelte';
  import Select from './ui/Select.svelte';

  const STORAGE_OPTIONS = [
    { value: 'local', label: 'localStorage（跨分頁保留）' },
    { value: 'session', label: 'sessionStorage（關閉分頁即清除）' },
  ] as const;

  let tokenInput = $state('');
  let storageKind = $state<TokenStorageKind>(auth.storageKind);
  let revealToken = $state(false);
  let errorMessage = $state<string | null>(null);

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    const trimmed = tokenInput.trim();

    if (trimmed.length === 0) {
      errorMessage = '請輸入管理員 Bearer Token。';
      return;
    }

    errorMessage = null;
    auth.setStorageKind(storageKind);
    auth.setToken(trimmed);
    tokenInput = '';
  }
</script>

<div class="flex min-h-screen items-center justify-center bg-background px-4 py-10">
  <div class="w-full max-w-md space-y-6">
    <div class="text-center">
      <div
        class="mx-auto flex h-12 w-12 items-center justify-center rounded-xl bg-primary text-lg font-bold text-primary-foreground"
      >
        AU
      </div>
      <h1 class="mt-4 text-xl font-semibold">ArdorUO 管理後台</h1>
      <p class="mt-1 text-sm text-muted-foreground">請輸入管理員 Bearer Token 以進入控制台。</p>
    </div>

    <Card class="p-6">
      <form class="space-y-4" onsubmit={handleSubmit}>
        <div class="flex items-center justify-between">
          <label for="admin-token" class="text-sm font-medium">存取 Token</label>
          <Badge variant="outline">Bearer</Badge>
        </div>

        <div class="flex gap-2">
          <Input
            id="admin-token"
            type={revealToken ? 'text' : 'password'}
            placeholder="貼上 settings.toml 的 admin_token"
            autocomplete="current-password"
            bind:value={tokenInput}
          />
          <Button variant="outline" size="sm" onclick={() => (revealToken = !revealToken)}>
            {revealToken ? '隱藏' : '顯示'}
          </Button>
        </div>

        <div class="space-y-2">
          <label for="token-storage" class="text-sm font-medium">儲存方式</label>
          <Select
            id="token-storage"
            value={storageKind}
            options={STORAGE_OPTIONS}
            onchange={(event) => {
              storageKind = event.currentTarget.value as TokenStorageKind;
            }}
          />
        </div>

        {#if errorMessage !== null}
          <Alert variant="destructive" title="登入失敗">{errorMessage}</Alert>
        {/if}

        <Button type="submit" class="w-full">登入</Button>

        <p class="text-xs leading-relaxed text-muted-foreground">
          Token 來源：<code class="rounded bg-muted px-1 py-0.5">settings.toml</code> 的
          <code class="rounded bg-muted px-1 py-0.5">[web_admin].admin_token</code>，或環境變數
          <code class="rounded bg-muted px-1 py-0.5">ARDOR_ADMIN_TOKEN</code>。
        </p>
      </form>
    </Card>

    <p class="text-center text-xs text-muted-foreground">Axum · Bevy ECS · SQLite · Rhai</p>
  </div>
</div>
