以下是針對 **Ardor-UO**（Rust + Tokio + Bevy ECS + Rhai + Sled）量身訂做的 **LLM + LightGBM NPC 智能設計草案**。

融合了兩個開源專案的優點：

- **uo-llm-npc**：Fail-open、LLM 永不進模擬迴圈、動作白名單、per-player 記憶、冷卻機制
- **uo_agents**：Soul/Mind/Body 分層、Drive 系統、Archetype 人格、思考閘門（不是每個 tick 都問 LLM）

同時完全適配現有的架構。

---

### 一、整體分層架構（推薦）

```
┌─────────────────────────────────────────────────────────────┐
│                        LLM Worker (獨立 Tokio Task)          │
│  - 對話生成、人格調整、高層目標規劃、記憶檢索 (RAG)           │
│  - 只透過 Channel 收發結構化訊息，永不阻塞主世界 tick        │
└────────────────────────────┬────────────────────────────────┘
                             │ async channel (mpsc / broadcast)
┌────────────────────────────▼────────────────────────────────┐
│                     AISystem (Bevy ECS System)               │
│  - 每 tick / 定時執行                                        │
│  - 收集特徵 → 呼叫 LightGBM → 決定低層動作                   │
│  - 判斷是否需要問 LLM（思考閘門）                            │
│  - 寫入 AIContext / Goal / Emotion 組件                      │
└────────────────────────────┬────────────────────────────────┘
                             │
┌────────────────────────────▼────────────────────────────────┐
│              Body 層（已有系統 + Rhai）                       │
│  MovementSystem / CombatSystem / SkillSystem / ItemSystem   │
│  + Rhai 腳本處理細節行為與熱重載邏輯                         │
└─────────────────────────────────────────────────────────────┘
```

**核心原則（必須遵守）**：

1. LLM **永遠不在主模擬迴圈**裡
2. 任何 LLM 呼叫都必須有超時 + 降級路徑（fail-open）
3. LightGBM 只做快速結構化決策
4. 動作必須來自白名單，禁止自由文字直接控制遊戲狀態

---

### 二、核心 ECS 組件建議

```rust
// 新增或擴充的組件

#[derive(Component)]
pub struct AIContext {
    pub personality: PersonalityParams,      // 膽怯、好戰、貪婪、社交慾等 (0.0~1.0)
    pub current_goal: Option<Goal>,          // 高層目標
    pub emotion: EmotionState,               // 當前情緒
    pub last_llm_call: Instant,
    pub cooldown_ms: u64,
}

#[derive(Component)]
pub struct Memory {
    pub short_term: VecDeque<Interaction>,   // 最近幾輪對話
    pub player_relations: HashMap<Entity, f32>, // 對玩家好感度
}

#[derive(Component, Clone)]
pub struct Goal {
    pub kind: GoalKind,                      // Patrol, Combat, Talk, Flee, Trade, Wander...
    pub target: Option<Entity>,
    pub priority: f32,
    pub expire_at: Instant,
}

#[derive(Component)]
pub struct AIDecision {
    pub action: ActionId,                    // 白名單動作
    pub target: Option<Entity>,
    pub confidence: f32,                     // LightGBM 輸出
}
```

---

### 三、LightGBM 決策層設計

**特徵範例**（可放在 `AIContext` 或臨時計算）：

- 自身：hp%, mana%, stamina%, weapon_type, skill_cooldowns
- 環境：nearest_enemy_dist, threat_count, nearest_player_dist
- 社交：has_speech_nearby, relation_to_speaker
- 人格：aggression, caution, greed, social
- 目標：current_goal_kind (one-hot)

**輸出**：

- 多分類 或 Ranking：Attack / Approach / Flee / Heal / Talk / Wander / Trade / Guard 等

**呼叫位置**：在 `AISystem` 裡，頻率可設為每 200~500ms 或狀態變化時。

Rust 實作建議：

- 使用 `lightgbm3` crate 直接載入模型，或轉成 ONNX 用 `ort`/`tract`
- 模型可熱更新（監控檔案變化後 reload）

---

### 四、LLM Worker 設計

獨立 Tokio task，透過 channel 通訊：

```rust
enum LlmRequest {
    GenerateDialog {
        npc: Entity,
        player: Entity,
        speech: String,
        context: DialogContext,
    },
    PlanGoal {
        npc: Entity,
        situation: SituationSummary,
    },
    AdjustPersonality {
        npc: Entity,
        event: SignificantEvent,
    },
}

enum LlmResponse {
    Dialog { text: String, gesture: Option<Gesture> },
    NewGoal(Goal),
    PersonalityDelta(PersonalityParams),
    // 失敗時不回傳，或回傳 Fallback
}
```

**重要機制**：

- 超時（建議 3~8 秒）後直接丟棄，使用 fallback 行為
- 冷卻時間（每個 NPC 獨立）
- 只有進入玩家 AOI 或被說話的 NPC 才允許呼叫
- 支援 OpenAI-compatible 端點（方便切換 Ollama / vLLM / 本地）

---

### 五、思考閘門（來自 uo_agents 的精華）

不是每個 tick 都問 LLM，而是：

```rust
fn should_ask_llm(npc: &AIContext, world: &World) -> bool {
    // 1. 有人對它說話
    // 2. 重要事件發生（被攻擊、完成目標、看到玩家停留過久等）
    // 3. 距離上次呼叫已超過 cooldown
    // 4. 目前沒有有效高層目標，或目標已過期
    // 5. 隨機低機率（讓世界感覺有生命）
}
```

---

### 六、Rhai 的角色

Rhai 非常適合做：

- 可熱重載的人格模板與行為微調
- 把 LLM 回傳的結構化結果轉成實際指令
- 簡單狀態機與條件判斷（作為 LightGBM 的補充）

可暴露給腳本的 API 範例：

- `ai.ask_llm_dialog(...)`
- `ai.set_goal(...)`
- `ai.get_relation(player)`
- `ai.lightgbm_decide(features)`

---

### 七、實作優先順序（建議）

1. **第一階段**（最快出效果）
   
   - 定義 `AIContext`、`Goal`、`AIDecision` 組件
   - 實作簡單的 LightGBM 決策（先用規則生成資料訓練初始模型）
   - 接到現有 `AISystem`

2. **第二階段**
   
   - 建立獨立 LLM Worker + Channel
   - 實作對話生成 + fail-open
   - 加入 per-player 短期記憶（先用 Sled 存）

3. **第三階段**
   
   - Drive / 人格系統
   - 思考閘門完善
   - 動作白名單 + Gesture
   - 可選 RAG（Qdrant 或 Sled + embedding）

4. **後期**
   
   - 動態調整人格
   - NPC 之間互相聊天
   - 從遊戲 log 持續收集資料重新訓練 LightGBM

---

### 八、檔案結構建議

```
src/
├── ai/
│   ├── mod.rs
│   ├── components.rs          // AIContext, Goal, Memory...
│   ├── lightgbm.rs            // 模型載入與推理
│   ├── llm_worker.rs          // 獨立 Tokio task
│   ├── system.rs              // AISystem
│   ├── gate.rs                // 思考閘門
│   └── actions.rs             // 動作白名單
├── scripting/
│   └── ai_api.rs              // 暴露給 Rhai 的 AI 相關函數
```
