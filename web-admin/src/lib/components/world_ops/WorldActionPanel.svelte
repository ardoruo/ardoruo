<script lang="ts">
  import { ApiError } from '../../api/client';
  import {
    createSpawner,
    setEntityAttribute,
    spawnEntity,
    teleportEntity,
    type GmActionOutcome,
  } from '../../api/world_service';

  type Notice = { variant: 'success' | 'destructive'; message: string };

  const ATTRIBUTE_OPTIONS = [
    { value: 'str', label: '力量（str）' },
    { value: 'dex', label: '敏捷（dex）' },
    { value: 'int', label: '智力（int）' },
    { value: 'hp', label: '生命值（hp）' },
    { value: 'maxhp', label: '生命上限（maxhp）' },
    { value: 'mana', label: '法力（mana）' },
    { value: 'stam', label: '耐力（stam）' },
    { value: 'ai_mode', label: 'AI 模式（utility／goap／llm）' },
    { value: 'amount', label: '堆疊數量（amount）' },
    { value: 'hue', label: '染色（hue）' },
  ] as const;

  let busy = $state(false);
  let notice = $state<Notice | null>(null);
  let lastOutcome = $state<GmActionOutcome | null>(null);

  // 生成實體
  let spawnTemplate = $state('0x0EED');
  let spawnAmount = $state('1');
  let spawnMap = $state('1');
  let spawnX = $state('1500');
  let spawnY = $state('1600');
  let spawnZ = $state('0');

  // 傳送實體
  let teleportSerial = $state('');
  let teleportMap = $state('1');
  let teleportX = $state('1500');
  let teleportY = $state('1600');
  let teleportZ = $state('0');

  // 屬性修改
  let attributeSerial = $state('');
  let attributeKey = $state('str');
  let attributeValue = $state('100');

  // 刷怪點佈設
  let spawnerTemplate = $state('orc');
  let spawnerCount = $state('3');
  let spawnerRespawn = $state('60');
  let spawnerMap = $state('1');
  let spawnerX = $state('1500');
  let spawnerY = $state('1600');
  let spawnerZ = $state('0');

  function readInt(raw: string, label: string): number {
    const value = Number.parseInt(raw.trim(), 10);
    if (!Number.isFinite(value)) {
      throw new Error(`${label} 必須為整數`);
    }
    return value;
  }

  function describeError(error: unknown): string {
    if (error instanceof ApiError) {
      return error.message;
    }
    return error instanceof Error ? error.message : String(error);
  }

  async function run(action: () => Promise<GmActionOutcome>) {
    busy = true;
    notice = null;
    try {
      const outcome = await action();
      lastOutcome = outcome;
      notice = { variant: 'success', message: outcome.detail };
    } catch (error) {
      notice = { variant: 'destructive', message: describeError(error) };
    } finally {
      busy = false;
    }
  }

  function submitSpawn() {
    void run(() =>
      spawnEntity({
        template: spawnTemplate,
        amount: spawnAmount.trim() ? readInt(spawnAmount, '數量') : null,
        map_id: readInt(spawnMap, '位面'),
        x: readInt(spawnX, 'X 座標'),
        y: readInt(spawnY, 'Y 座標'),
        z: readInt(spawnZ, 'Z 高度'),
      }),
    );
  }

  function submitTeleport() {
    void run(() =>
      teleportEntity({
        serial: readInt(teleportSerial, '序列號'),
        map_id: readInt(teleportMap, '位面'),
        x: readInt(teleportX, 'X 座標'),
        y: readInt(teleportY, 'Y 座標'),
        z: readInt(teleportZ, 'Z 高度'),
      }),
    );
  }

  function submitAttribute() {
    void run(() =>
      setEntityAttribute(readInt(attributeSerial, '序列號'), {
        attribute: attributeKey,
        value: attributeValue,
      }),
    );
  }

  function submitSpawner() {
    void run(() =>
      createSpawner({
        template: spawnerTemplate,
        count: readInt(spawnerCount, '同時存活上限'),
        respawn_secs: readInt(spawnerRespawn, '重生秒數'),
        map_id: readInt(spawnerMap, '位面'),
        x: readInt(spawnerX, 'X 座標'),
        y: readInt(spawnerY, 'Y 座標'),
        z: readInt(spawnerZ, 'Z 高度'),
      }),
    );
  }
</script>

<section class="space-y-4" aria-label="世界動作">
  {#if notice}
    <p
      class="rounded-md border px-3 py-2 text-sm {notice.variant === 'success'
        ? 'border-emerald-600/40 bg-emerald-600/10 text-emerald-300'
        : 'border-destructive/40 bg-destructive/10 text-destructive'}"
      role="status"
    >
      {notice.message}
    </p>
  {/if}

  {#if lastOutcome}
    <p class="text-xs text-muted-foreground">
      最近動作：<code>{lastOutcome.command}</code>
      {#if lastOutcome.serial !== null}
        · 序列號 <code>0x{lastOutcome.serial.toString(16).toUpperCase().padStart(8, '0')}</code>
      {/if}
    </p>
  {/if}

  <div class="grid gap-4 lg:grid-cols-2">
    <form
      class="space-y-3 rounded-lg border border-border bg-card p-4"
      onsubmit={(event) => {
        event.preventDefault();
        submitSpawn();
      }}
    >
      <h3 class="text-sm font-semibold">生成物品／NPC（與 <code>[add</code> 同源）</h3>
      <label class="block text-xs text-muted-foreground">
        範本／ItemID／BodyID
        <input
          class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
          bind:value={spawnTemplate}
        />
      </label>
      <div class="grid grid-cols-2 gap-2">
        <label class="block text-xs text-muted-foreground">
          數量
          <input
            type="number"
            min="1"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnAmount}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          位面
          <input
            type="number"
            min="0"
            max="5"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnMap}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          X
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnX}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          Y
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnY}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          Z
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnZ}
          />
        </label>
      </div>
      <button
        type="submit"
        class="w-full rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground disabled:opacity-50"
        disabled={busy}
      >
        生成
      </button>
    </form>

    <form
      class="space-y-3 rounded-lg border border-border bg-card p-4"
      onsubmit={(event) => {
        event.preventDefault();
        submitTeleport();
      }}
    >
      <h3 class="text-sm font-semibold">傳送實體（與 <code>[goto</code> 同源）</h3>
      <label class="block text-xs text-muted-foreground">
        網絡序列號（十進位）
        <input
          inputmode="numeric"
          class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
          bind:value={teleportSerial}
        />
      </label>
      <div class="grid grid-cols-2 gap-2">
        <label class="block text-xs text-muted-foreground">
          位面
          <input
            type="number"
            min="0"
            max="5"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={teleportMap}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          X
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={teleportX}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          Y
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={teleportY}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          Z
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={teleportZ}
          />
        </label>
      </div>
      <button
        type="submit"
        class="w-full rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground disabled:opacity-50"
        disabled={busy}
      >
        傳送
      </button>
    </form>

    <form
      class="space-y-3 rounded-lg border border-border bg-card p-4"
      onsubmit={(event) => {
        event.preventDefault();
        submitAttribute();
      }}
    >
      <h3 class="text-sm font-semibold">修改屬性（與 <code>[set</code> 同源）</h3>
      <div class="grid grid-cols-2 gap-2">
        <label class="block text-xs text-muted-foreground">
          網絡序列號
          <input
            inputmode="numeric"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={attributeSerial}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          屬性
          <select
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={attributeKey}
          >
            {#each ATTRIBUTE_OPTIONS as option (option.value)}
              <option value={option.value}>{option.label}</option>
            {/each}
          </select>
        </label>
      </div>
      <label class="block text-xs text-muted-foreground">
        數值（AI 模式請填 utility／goap／llm）
        <input
          class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
          bind:value={attributeValue}
        />
      </label>
      <button
        type="submit"
        class="w-full rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground disabled:opacity-50"
        disabled={busy}
      >
        套用
      </button>
    </form>

    <form
      class="space-y-3 rounded-lg border border-border bg-card p-4"
      onsubmit={(event) => {
        event.preventDefault();
        submitSpawner();
      }}
    >
      <h3 class="text-sm font-semibold">佈設刷怪點（與 <code>[spawner</code> 同源）</h3>
      <label class="block text-xs text-muted-foreground">
        怪物範本
        <input
          class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
          bind:value={spawnerTemplate}
        />
      </label>
      <div class="grid grid-cols-2 gap-2">
        <label class="block text-xs text-muted-foreground">
          存活上限
          <input
            type="number"
            min="1"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnerCount}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          重生秒數
          <input
            type="number"
            min="1"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnerRespawn}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          位面
          <input
            type="number"
            min="0"
            max="5"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnerMap}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          X
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnerX}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          Y
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnerY}
          />
        </label>
        <label class="block text-xs text-muted-foreground">
          Z
          <input
            type="number"
            class="mt-1 w-full rounded-md border border-input bg-background px-2 py-1.5 text-sm"
            bind:value={spawnerZ}
          />
        </label>
      </div>
      <button
        type="submit"
        class="w-full rounded-md bg-primary px-3 py-1.5 text-sm font-medium text-primary-foreground disabled:opacity-50"
        disabled={busy}
      >
        佈設
      </button>
    </form>
  </div>
</section>
