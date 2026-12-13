<script lang="ts">
  import { onMount } from 'svelte';

  import { getGameConfig, updateGameConfig, type GameConfig } from '../../api/config';
  import { ApiError } from '../../api/client';
  import Alert from '../ui/Alert.svelte';
  import ApiErrorBanner from '../ui/ApiErrorBanner.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Input from '../ui/Input.svelte';
  import Label from '../ui/Label.svelte';

  /** 單一欄位的中繼資料與前端防呆範圍（與後端 `GameRuntimeConfig::validate` 對齊）。 */
  interface FieldDefinition {
    key: keyof GameConfig;
    id: string;
    label: string;
    description: string;
    unit: string;
    min: number;
    max: number;
    step: number;
    integer: boolean;
    /** `true` 代表下限為開區間（例如紅名衰減時間必須大於 0）。 */
    exclusiveMin: boolean;
    /** 提供給說明文字與錯誤訊息的範圍描述。 */
    range: string;
  }

  type Draft = Record<keyof GameConfig, string>;
  type ErrorMap = Partial<Record<keyof GameConfig, string>>;

  const fields: FieldDefinition[] = [
    {
      key: 'skill_cap',
      id: 'config-skill-cap',
      label: '技能上限',
      description: '單一技能可提升的上限。',
      unit: '點',
      min: 0,
      max: 1_000,
      step: 0.1,
      integer: false,
      exclusiveMin: false,
      range: '需介於 0–1000 點',
    },
    {
      key: 'stat_cap',
      id: 'config-stat-cap',
      label: '屬性上限',
      description: '角色屬性總量上限。',
      unit: '點',
      min: 1,
      max: 10_000,
      step: 1,
      integer: true,
      exclusiveMin: false,
      range: '需介於 1–10000 點',
    },
    {
      key: 'skill_gain_multiplier',
      id: 'config-skill-gain',
      label: '技能成長倍率',
      description: '技能練習時的成長速度倍率。',
      unit: '倍',
      min: 0,
      max: 1_000,
      step: 0.1,
      integer: false,
      exclusiveMin: false,
      range: '需介於 0–1000 倍',
    },
    {
      key: 'murder_decay_hours',
      id: 'config-murder-decay',
      label: '紅名衰減時間',
      description: '謀殺計數完全衰減所需的時間。',
      unit: '小時',
      min: 0,
      max: 87_600,
      step: 0.5,
      integer: false,
      exclusiveMin: true,
      range: '需大於 0 且不超過 87600 小時',
    },
    {
      key: 'world_save_interval_secs',
      id: 'config-save-interval',
      label: '世界存檔間隔',
      description: 'ECS 自動存檔的間隔時間。',
      unit: '秒',
      min: 1,
      max: 604_800,
      step: 1,
      integer: true,
      exclusiveMin: false,
      range: '需介於 1–604800 秒',
    },
    {
      key: 'item_decay_secs',
      id: 'config-item-decay',
      label: '地上物品回收時間',
      description: '地上無人撿取物品的自動腐朽回收時間（設為 0 可停用自動回收）。',
      unit: '秒',
      min: 0,
      max: 604_800,
      step: 1,
      integer: true,
      exclusiveMin: false,
      range: '需介於 0–604800 秒',
    },
  ];

  let saved = $state<GameConfig | null>(null);
  let draft = $state<Draft>({
    skill_cap: '',
    stat_cap: '',
    skill_gain_multiplier: '',
    murder_decay_hours: '',
    world_save_interval_secs: '',
    item_decay_secs: '',
  });

  let loading = $state(true);
  let saving = $state(false);
  let loadError = $state<string | null>(null);
  let formError = $state<string | null>(null);
  let successMessage = $state<string | null>(null);

  function toDraft(config: GameConfig): Draft {
    return {
      skill_cap: String(config.skill_cap),
      stat_cap: String(config.stat_cap),
      skill_gain_multiplier: String(config.skill_gain_multiplier),
      murder_decay_hours: String(config.murder_decay_hours),
      world_save_interval_secs: String(config.world_save_interval_secs),
      item_decay_secs: String(config.item_decay_secs),
    };
  }

  function validateField(field: FieldDefinition, raw: string): string | null {
    const trimmed = raw.trim();
    if (trimmed.length === 0) {
      return `請輸入${field.label}。`;
    }

    const value = Number(trimmed);
    if (!Number.isFinite(value)) {
      return `${field.label}必須是有效數字。`;
    }

    if (field.integer && !Number.isInteger(value)) {
      return `${field.label}必須是整數。`;
    }

    const belowMin = field.exclusiveMin ? value <= field.min : value < field.min;
    if (belowMin || value > field.max) {
      return `${field.label}${field.range}。`;
    }

    return null;
  }

  const errors = $derived.by(() => {
    const next: ErrorMap = {};
    for (const field of fields) {
      const error = validateField(field, draft[field.key]);
      if (error !== null) {
        next[field.key] = error;
      }
    }
    return next;
  });

  const invalidCount = $derived(Object.keys(errors).length);

  function differs(field: FieldDefinition): boolean {
    if (saved === null) {
      return false;
    }

    const trimmed = draft[field.key].trim();
    if (trimmed.length === 0) {
      return true;
    }

    const value = Number(trimmed);
    if (!Number.isFinite(value)) {
      return true;
    }

    return value !== saved[field.key];
  }

  const changedCount = $derived(fields.filter(differs).length);
  const hasChanges = $derived(changedCount > 0);
  const canSubmit = $derived(saved !== null && !saving && invalidCount === 0 && hasChanges);

  const status = $derived.by(() => {
    if (loading) {
      return { label: '載入中', variant: 'outline' as const };
    }
    if (saved === null) {
      return { label: '載入失敗', variant: 'destructive' as const };
    }
    if (invalidCount > 0) {
      return { label: `${invalidCount} 項待修正`, variant: 'destructive' as const };
    }
    if (changedCount > 0) {
      return { label: `${changedCount} 項未儲存`, variant: 'secondary' as const };
    }
    return { label: '已同步', variant: 'success' as const };
  });

  function formatValue(value: number): string {
    return value.toLocaleString('zh-TW', { maximumFractionDigits: 4 });
  }

  function originalValue(field: FieldDefinition): string {
    return saved === null ? '—' : formatValue(saved[field.key]);
  }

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

  async function loadConfig(signal?: AbortSignal): Promise<void> {
    loading = true;
    loadError = null;
    formError = null;
    successMessage = null;

    try {
      const config = await getGameConfig(signal);
      saved = config;
      draft = toDraft(config);
    } catch (error) {
      if (signal?.aborted) {
        return;
      }
      loadError = describeError(error);
    } finally {
      if (!signal?.aborted) {
        loading = false;
      }
    }
  }

  onMount(() => {
    const controller = new AbortController();
    void loadConfig(controller.signal);
    return () => controller.abort();
  });

  function buildPayload(): GameConfig {
    return {
      skill_cap: Number(draft.skill_cap),
      stat_cap: Number(draft.stat_cap),
      skill_gain_multiplier: Number(draft.skill_gain_multiplier),
      murder_decay_hours: Number(draft.murder_decay_hours),
      world_save_interval_secs: Number(draft.world_save_interval_secs),
      item_decay_secs: Number(draft.item_decay_secs),
    };
  }

  function handleReset(): void {
    if (saved === null) {
      return;
    }

    draft = toDraft(saved);
    formError = null;
    successMessage = null;
  }

  async function handleSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    formError = null;
    successMessage = null;

    if (saved === null) {
      formError = '尚未載入目前設定，請先重新載入。';
      return;
    }

    if (invalidCount > 0) {
      formError = `有 ${invalidCount} 項數值超出允許範圍，請修正後再儲存。`;
      return;
    }

    if (!hasChanges) {
      formError = '尚未修改任何參數。';
      return;
    }

    saving = true;
    try {
      const applied = await updateGameConfig(buildPayload());
      saved = applied;
      draft = toDraft(applied);
      successMessage = '已儲存並立即熱套用至 ECS。';
    } catch (error) {
      formError = describeError(error);
    } finally {
      saving = false;
    }
  }
</script>

<Card class="overflow-hidden">
  <div class="flex flex-wrap items-start justify-between gap-3 border-b border-border p-5">
    <div class="space-y-1">
      <h2 class="text-base font-semibold">全域遊戲參數</h2>
      <p class="text-sm text-muted-foreground">
        調整後即時熱套用至 ECS，並持久化於 SQLite，重啟後仍會保留。
      </p>
    </div>
    <Badge variant={status.variant}>{status.label}</Badge>
  </div>

  {#if loading}
    <div class="space-y-4 p-5" aria-live="polite" aria-busy="true">
      {#each [0, 1, 2, 3] as row (row)}
        <div class="space-y-2">
          <div class="h-4 w-24 animate-pulse rounded bg-muted"></div>
          <div class="h-9 w-full animate-pulse rounded-md bg-muted"></div>
        </div>
      {/each}
      <p class="text-sm text-muted-foreground">正在載入全域參數…</p>
    </div>
  {:else if saved === null}
    <div class="p-5">
      <ApiErrorBanner
        message={loadError ?? '無法載入全域參數。'}
        title="全域參數載入失敗"
        onretry={() => void loadConfig()}
      />
    </div>
  {:else}
    <form class="space-y-5 p-5" novalidate aria-busy={saving} onsubmit={handleSubmit}>
      <div class="grid gap-5 sm:grid-cols-2">
        {#each fields as field (field.key)}
          <div class="space-y-2">
            <div class="flex items-center justify-between gap-2">
              <Label for={field.id}>{field.label}</Label>
              {#if differs(field)}
                <Badge variant="secondary" class="shrink-0">
                  已修改 · 原 {originalValue(field)}
                </Badge>
              {/if}
            </div>

            <div class="relative">
              <Input
                id={field.id}
                type="number"
                min={field.min}
                max={field.max}
                step={field.step}
                bind:value={draft[field.key]}
                disabled={saving}
                aria-invalid={errors[field.key] !== undefined}
                aria-describedby={errors[field.key] !== undefined
                  ? `${field.id}-error`
                  : `${field.id}-help`}
                class="pr-16 {errors[field.key] !== undefined
                  ? 'border-destructive/70 focus-visible:ring-destructive/60'
                  : differs(field)
                    ? 'border-amber-500/70 focus-visible:ring-amber-500/60'
                    : ''}"
              />
              <span
                class="pointer-events-none absolute inset-y-0 right-3 flex items-center text-xs text-muted-foreground"
              >
                {field.unit}
              </span>
            </div>

            <p id={`${field.id}-help`} class="text-xs text-muted-foreground">
              {field.description}（{field.range}）
            </p>

            {#if errors[field.key] !== undefined}
              <p id={`${field.id}-error`} class="text-xs font-medium text-destructive" role="alert">
                {errors[field.key]}
              </p>
            {/if}
          </div>
        {/each}
      </div>

      <div class="space-y-3 border-t border-border pt-5">
        {#if formError !== null}
          <Alert variant="destructive" title="儲存失敗">{formError}</Alert>
        {/if}
        {#if successMessage !== null}
          <Alert variant="success" title="設定已儲存">{successMessage}</Alert>
        {/if}

        <div class="flex flex-wrap items-center justify-between gap-3">
          <p class="text-xs text-muted-foreground" aria-live="polite">
            {#if invalidCount > 0}
              有 {invalidCount} 項數值超出允許範圍，已禁止儲存。
            {:else if hasChanges}
              共 {changedCount} 項變更，儲存後立即熱套用。
            {:else}
              所有欄位與伺服器目前設定一致。
            {/if}
          </p>

          <div class="flex items-center gap-2">
            <Button
              type="button"
              variant="outline"
              onclick={handleReset}
              disabled={saving || !hasChanges}
            >
              重設變更
            </Button>
            <Button type="submit" disabled={!canSubmit}>
              {saving ? '儲存中…' : '儲存並套用'}
            </Button>
          </div>
        </div>
      </div>
    </form>
  {/if}
</Card>
