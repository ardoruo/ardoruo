<script lang="ts">
  import type {
    AiResponseCurve,
    AiTierMode,
    GoapGoal,
    GoapParams,
    LlmLightGbmParams,
    NpcAiConfig,
    UtilityAiParams,
  } from '../../api/ai';
  import Alert from '../ui/Alert.svelte';
  import Badge from '../ui/Badge.svelte';
  import Button from '../ui/Button.svelte';
  import Card from '../ui/Card.svelte';
  import Slider from '../ui/Slider.svelte';

  interface Props {
    config: NpcAiConfig;
    disabled?: boolean;
    class?: string;
  }

  let { config = $bindable(), disabled = false, class: className = '' }: Props = $props();

  const MODE_ORDER: AiTierMode[] = ['utility_ai', 'goap', 'llm_light_gbm'];

  const MODE_LABELS: Record<AiTierMode, string> = {
    utility_ai: 'Utility AI',
    goap: 'GOAP',
    llm_light_gbm: 'LLM + LightGBM',
  };

  const MODE_HINTS: Record<AiTierMode, string> = {
    utility_ai: '以權重與回應曲線即時評分，適合大量低耗能的 NPC。',
    goap: '依目標優先級與規劃深度選擇行動，適合需要多步推理的 NPC。',
    llm_light_gbm: '近距離觸發 LLM 決策，並以 LightGBM 分數快速分類意圖。',
  };

  const GOAP_GOAL_LABELS: Record<GoapGoal, string> = {
    idle: '待機',
    wander: '漫遊',
    patrol: '巡邏',
    attack: '攻擊',
    flee: '逃離',
    heal: '治療',
    loot: '拾取戰利品',
    follow: '跟隨領袖',
    return_home: '返回根據地',
  };

  const GOAP_GOAL_ORDER: GoapGoal[] = [
    'flee',
    'attack',
    'heal',
    'patrol',
    'loot',
    'follow',
    'wander',
    'return_home',
    'idle',
  ];

  const PLAIN_CURVES = [
    'linear',
    'quadratic',
    'inverse_linear',
    'inverse_quadratic',
    'sigmoid',
  ] as const;

  type PlainCurve = (typeof PLAIN_CURVES)[number];

  const CURVE_LABELS: Record<PlainCurve | 'step', string> = {
    linear: '線性',
    quadratic: '二次曲線',
    inverse_linear: '反向線性',
    inverse_quadratic: '反向二次曲線',
    sigmoid: 'S 型曲線',
    step: '階梯曲線',
  };

  const CURVE_OPTIONS: { value: PlainCurve | 'step'; label: string }[] = [
    ...PLAIN_CURVES.map((value) => ({ value, label: CURVE_LABELS[value] })),
    { value: 'step', label: CURVE_LABELS.step },
  ];

  function isPlainCurve(value: string): value is PlainCurve {
    return (PLAIN_CURVES as readonly string[]).includes(value);
  }

  const activeMode = $derived(config.mode);
  const curveKind = $derived(
    typeof config.utility_ai.response_curve === 'string'
      ? config.utility_ai.response_curve
      : 'step',
  );
  const stepThreshold = $derived(
    typeof config.utility_ai.response_curve === 'object'
      ? config.utility_ai.response_curve.step.threshold
      : 0.5,
  );
  const sortedGoals = $derived(
    [...config.goap.goals].sort((left, right) => right.priority - left.priority),
  );
  const hasGoals = $derived(config.goap.goals.length > 0);

  function clampInteger(value: number, min: number, max: number): number {
    if (!Number.isFinite(value)) {
      return min;
    }

    return Math.min(max, Math.max(min, Math.round(value)));
  }

  function selectMode(mode: AiTierMode): void {
    if (disabled || config.mode === mode) {
      return;
    }

    config = { ...config, mode };
  }

  function updateUtility(patch: Partial<UtilityAiParams>): void {
    config = { ...config, utility_ai: { ...config.utility_ai, ...patch } };
  }

  function updateGoap(patch: Partial<GoapParams>): void {
    config = { ...config, goap: { ...config.goap, ...patch } };
  }

  function updateLlm(patch: Partial<LlmLightGbmParams>): void {
    config = { ...config, llm_lightgbm: { ...config.llm_lightgbm, ...patch } };
  }

  function handleCurveChange(event: Event): void {
    const next = (event.currentTarget as HTMLSelectElement).value;

    if (next === 'step') {
      updateUtility({ response_curve: { step: { threshold: stepThreshold } } });
      return;
    }

    if (isPlainCurve(next)) {
      updateUtility({ response_curve: next });
    }
  }

  function setGoalPriority(goal: GoapGoal, priority: number): void {
    const clamped = clampInteger(priority, 1, 100);
    const goals = config.goap.goals.map((entry) =>
      entry.goal === goal ? { ...entry, priority: clamped } : entry,
    );
    updateGoap({ goals });
  }

  function adjustGoalPriority(goal: GoapGoal, delta: number): void {
    const entry = config.goap.goals.find((item) => item.goal === goal);
    if (entry === undefined) {
      return;
    }

    setGoalPriority(goal, entry.priority + delta);
  }

  function addGoal(goal: GoapGoal): void {
    if (config.goap.goals.some((entry) => entry.goal === goal)) {
      return;
    }

    const lowest = config.goap.goals.reduce(
      (min, entry) => Math.min(min, entry.priority),
      100,
    );
    updateGoap({
      goals: [...config.goap.goals, { goal, priority: Math.max(1, lowest - 10) }],
    });
  }

  function removeGoal(goal: GoapGoal): void {
    updateGoap({ goals: config.goap.goals.filter((entry) => entry.goal !== goal) });
  }

  const availableGoals = $derived(GOAP_GOAL_ORDER.filter((goal) =>
    config.goap.goals.every((entry) => entry.goal !== goal),
  ));
</script>

<Card class="overflow-hidden {className}">
  <div class="flex flex-wrap items-start justify-between gap-3 border-b border-border p-5">
    <div class="space-y-1">
      <h2 class="text-base font-semibold">三階 AI 模式與參數</h2>
      <p class="text-sm text-muted-foreground">
        切換頁籤即設定 NPC 決策模式；滑桿調整後立即同步至本機設定，儲存時套用至世界。
      </p>
    </div>
    <div class="flex flex-wrap items-center gap-2">
      <Badge variant="default">{MODE_LABELS[config.mode]}</Badge>
      <Badge variant={disabled ? 'outline' : 'secondary'}>
        {disabled ? '唯讀' : '可編輯'}
      </Badge>
    </div>
  </div>

  <div class="space-y-5 p-5">
    <div class="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
      <div
        role="tablist"
        aria-label="AI 決策模式"
        class="inline-flex w-full flex-wrap gap-1 rounded-lg border border-border bg-muted p-1 sm:w-auto"
      >
        {#each MODE_ORDER as mode (mode)}
          <Button
            type="button"
            size="sm"
            variant={activeMode === mode ? 'default' : 'ghost'}
            class="flex-1 sm:flex-none"
            role="tab"
            aria-selected={activeMode === mode}
            disabled={disabled}
            onclick={() => selectMode(mode)}
          >
            {MODE_LABELS[mode]}
          </Button>
        {/each}
      </div>
      <p class="text-xs text-muted-foreground">{MODE_HINTS[activeMode]}</p>
    </div>

    {#if activeMode === 'utility_ai'}
      <div role="tabpanel" aria-label="Utility AI 參數" class="grid gap-5 sm:grid-cols-2">
        <Slider
          id="ai-utility-attack"
          label="攻擊權重"
          description="遭遇敵對目標時的攻擊傾向（0–1）。"
          min={0}
          max={1}
          step={0.05}
          digits={2}
          value={config.utility_ai.attack_weight}
          onValueChange={(value) => updateUtility({ attack_weight: value })}
          {disabled}
        />
        <Slider
          id="ai-utility-flee"
          label="逃跑權重"
          description="生命值過低或威脅過高時的撤退傾向（0–1）。"
          min={0}
          max={1}
          step={0.05}
          digits={2}
          value={config.utility_ai.flee_weight}
          onValueChange={(value) => updateUtility({ flee_weight: value })}
          {disabled}
        />
        <Slider
          id="ai-utility-heal"
          label="治療權重"
          description="受傷時優先治療自身的傾向（0–1）。"
          min={0}
          max={1}
          step={0.05}
          digits={2}
          value={config.utility_ai.heal_weight}
          onValueChange={(value) => updateUtility({ heal_weight: value })}
          {disabled}
        />
        <Slider
          id="ai-utility-patrol"
          label="巡邏權重"
          description="無明確目標時維持巡邏路線的傾向（0–1）。"
          min={0}
          max={1}
          step={0.05}
          digits={2}
          value={config.utility_ai.patrol_weight}
          onValueChange={(value) => updateUtility({ patrol_weight: value })}
          {disabled}
        />
        <Slider
          id="ai-utility-curve-coefficient"
          label="曲線係數"
          description="調整回應曲線的縮放與銳利度（0.1–8）。"
          min={0.1}
          max={8}
          step={0.1}
          digits={1}
          value={config.utility_ai.curve_coefficient}
          onValueChange={(value) => updateUtility({ curve_coefficient: value })}
          {disabled}
        />

        <div class="space-y-2">
          <div class="flex items-center justify-between gap-2">
            <label for="ai-utility-response-curve" class="text-sm font-medium">回應曲線</label>
            <Badge variant="outline">{CURVE_LABELS[curveKind]}</Badge>
          </div>
          <select
            id="ai-utility-response-curve"
            value={curveKind}
            {disabled}
            onchange={handleCurveChange}
            class="flex h-9 w-full rounded-md border border-input bg-transparent px-3 py-1 text-sm shadow-sm transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50"
          >
            {#each CURVE_OPTIONS as option (option.value)}
              <option value={option.value}>{option.label}</option>
            {/each}
          </select>
          <p class="text-xs text-muted-foreground">決定行為分數如何隨距離與威脅變化。</p>
        </div>

        {#if curveKind === 'step'}
          <div class="sm:col-span-2">
            <Slider
              id="ai-utility-step-threshold"
              label="階梯觸發門檻"
              description="分數達到此門檻才觸發行為（0–1）。"
              min={0}
              max={1}
              step={0.01}
              digits={2}
              value={stepThreshold}
              onValueChange={(threshold) =>
                updateUtility({ response_curve: { step: { threshold } } })}
              {disabled}
            />
          </div>
        {/if}
      </div>
    {:else if activeMode === 'goap'}
      <div role="tabpanel" aria-label="GOAP 參數" class="space-y-5">
        <Slider
          id="ai-goap-max-depth"
          label="最大規劃深度"
          description="單次 GOAP 規劃允許展開的動作層數（1–32）。"
          min={1}
          max={32}
          step={1}
          digits={0}
          unit=" 層"
          value={config.goap.max_plan_depth}
          onValueChange={(value) => updateGoap({ max_plan_depth: clampInteger(value, 1, 32) })}
          {disabled}
        />

        <div class="space-y-3">
          <div class="flex flex-wrap items-start justify-between gap-2">
            <div class="space-y-1">
              <h3 class="text-sm font-semibold">目標優先級</h3>
              <p class="text-xs text-muted-foreground">
                優先級越高越先規劃；可用箭頭微調，數值範圍 1–100。
              </p>
            </div>
            <Badge variant="outline">{config.goap.goals.length} / 32 個目標</Badge>
          </div>

          {#if !hasGoals}
            <Alert variant="destructive" title="GOAP 目標不足">
              至少需要一個 GOAP 目標，請從下方新增。
            </Alert>
          {:else}
            <ul class="space-y-2">
              {#each sortedGoals as goal (goal.goal)}
                <li class="rounded-lg border border-border bg-background/40 p-3">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <span class="text-sm font-medium">{GOAP_GOAL_LABELS[goal.goal]}</span>
                    <div class="flex items-center gap-1">
                      <Badge variant="secondary" class="font-mono">{goal.priority}</Badge>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon"
                        disabled={disabled || goal.priority >= 100}
                        aria-label={`提高 ${GOAP_GOAL_LABELS[goal.goal]} 優先級`}
                        onclick={() => adjustGoalPriority(goal.goal, 5)}
                      >
                        ↑
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon"
                        disabled={disabled || goal.priority <= 1}
                        aria-label={`降低 ${GOAP_GOAL_LABELS[goal.goal]} 優先級`}
                        onclick={() => adjustGoalPriority(goal.goal, -5)}
                      >
                        ↓
                      </Button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon"
                        disabled={disabled}
                        aria-label={`移除 ${GOAP_GOAL_LABELS[goal.goal]} 目標`}
                        onclick={() => removeGoal(goal.goal)}
                      >
                        ✕
                      </Button>
                    </div>
                  </div>

                  <input
                    type="range"
                    min="1"
                    max="100"
                    step="1"
                    value={goal.priority}
                    {disabled}
                    oninput={(event) =>
                      setGoalPriority(goal.goal, Number(event.currentTarget.value))}
                    aria-label={`${GOAP_GOAL_LABELS[goal.goal]}優先級`}
                    class="mt-2 h-1.5 w-full cursor-pointer appearance-none rounded-full bg-secondary accent-primary [&::-webkit-slider-thumb]:h-4 [&::-webkit-slider-thumb]:w-4 [&::-webkit-slider-thumb]:appearance-none [&::-webkit-slider-thumb]:rounded-full [&::-webkit-slider-thumb]:bg-primary [&::-webkit-slider-thumb]:shadow disabled:cursor-not-allowed disabled:opacity-50"
                  />
                </li>
              {/each}
            </ul>
          {/if}

          {#if availableGoals.length > 0}
            <div class="flex flex-wrap gap-2 border-t border-border pt-3">
              {#each availableGoals as goal (goal)}
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={disabled || config.goap.goals.length >= 32}
                  onclick={() => addGoal(goal)}
                >
                  ＋ {GOAP_GOAL_LABELS[goal]}
                </Button>
              {/each}
            </div>
          {/if}
        </div>
      </div>
    {:else}
      <div role="tabpanel" aria-label="LLM 與 LightGBM 參數" class="grid gap-5 sm:grid-cols-2">
        <Slider
          id="ai-llm-trigger-radius"
          label="LLM 觸發半徑"
          description="玩家進入此格數範圍內才觸發 LLM 推論（1–64 格）。"
          min={1}
          max={64}
          step={1}
          digits={0}
          unit=" 格"
          value={config.llm_lightgbm.trigger_radius_tiles}
          onValueChange={(value) =>
            updateLlm({ trigger_radius_tiles: clampInteger(value, 1, 64) })}
          {disabled}
        />
        <Slider
          id="ai-llm-cooldown"
          label="LLM 冷卻秒數"
          description="同一 NPC 兩次 LLM 推論的最小間隔（0–3600 秒）。"
          min={0}
          max={3_600}
          step={0.5}
          digits={1}
          unit=" 秒"
          value={config.llm_lightgbm.llm_cooldown_secs}
          onValueChange={(value) => updateLlm({ llm_cooldown_secs: value })}
          {disabled}
        />
        <div class="sm:col-span-2">
          <Slider
            id="ai-llm-confidence"
            label="LightGBM 置信度門檻"
            description="快速分類結果的信心分數低於此值時，改採較保守的降級決策（0–1）。"
            min={0}
            max={1}
            step={0.01}
            digits={2}
            value={config.llm_lightgbm.lightgbm_confidence_threshold}
            onValueChange={(value) => updateLlm({ lightgbm_confidence_threshold: value })}
            {disabled}
          />
        </div>
      </div>
    {/if}

    <p class="border-t border-border pt-3 text-xs text-muted-foreground" aria-live="polite">
      目前模式：<span class="font-medium text-foreground">{MODE_LABELS[config.mode]}</span>；
      滑桿數值已即時反映，送出前仍可切換模式或還原。
    </p>
  </div>
</Card>
