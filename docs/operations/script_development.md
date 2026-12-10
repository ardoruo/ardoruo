# ArdorUO 腳本開發指南

ArdorUO 使用 [Rhai](https://rhai.rs/) 作為腳本引擎，用於 NPC 行為、物品效果、任務觸發與事件處理。腳本在伺服器啟動時遞迴載入 `scripts/`，執行期間由檔案監視器熱重載。

> 實際可呼叫的函數以 [`api_reference.md`](api_reference.md) 為準。本指南只說明開發流程與常用範例。

---

## 1. 快速開始

### 1.1 建立腳本

```rhai
// scripts/tutorials/hello.rhai
fn say_hello(name) {
    Base::log_info("你好, " + name + "!");
}

say_hello("玩家");
```

### 1.2 目錄結構

```text
scripts/
├── api_reference.rhai  # API 範例腳本
├── combat/             # 戰鬥與技能效果示例
├── events/             # 事件處理器
├── items/              # 物品效果
├── npcs/               # NPC 行為
├── quests/             # 任務
├── skills/             # 技能相關示例
├── systems/            # 系統邏輯
└── tutorials/          # 教學腳本
```

`ScriptWatcher` 會遞迴掃描子目錄，支援 `.rhai` 與 `.rh` 副檔名。

### 1.3 載入與熱重載

- 啟動時：`ScriptWatcher::load_initial_scripts()` 遞迴載入所有腳本；若監視器初始化或初始載入失敗，`main.rs` 會退回單層 `load_scripts_simple()`（僅掃描 `.rhai`）。
- 執行期間：檔案新增、修改、刪除會觸發 `reload_script()` / `unload_script()`。
- 載入或編譯失敗只會記錄警告／錯誤，不會中止伺服器。
- 熱重載監視器目前在 Tokio `LocalSet` 中執行，以支援 `!Send` 的 Rhai `Engine`。

---

## 2. Rhai 語法速覽

```rhai
// 變數
let name = "玩家";
let health = 100;
let alive = true;

// 陣列與 Map
let items = ["劍", "盾牌", "藥水"];
let player = #{
    name: "玩家",
    level: 10,
    health: 100
};

// 函數
fn heal(target, amount) {
    let current = Entity::get_entity_health(target);
    Entity::set_entity_health(target, current + amount);
}

// 條件與迴圈
if health < 30 {
    Base::log_warn("血量過低");
}

for item in items {
    Base::log_info(item);
}

// 錯誤處理
fn validate(value) {
    if value < 0 {
        throw "數值不能為負數";
    }
    value
}
```

---

## 3. API 模組

除事件全域函數外，所有呼叫都使用「模組::函數」形式：

| 模組 | 用途 | 範例 |
|---|---|---|
| `Base` | 日誌、時間、字串、陣列、數學、非阻塞延遲 | `Base::log_info("hi")` |
| `World` | 世界資訊、生怪、傳送、天氣、任務命令 | `World::spawn_npc("guard", 10, 20, 0)` |
| `Entity` | 實體位置、血量、名稱、Transform、標籤、技能 | `Entity::set_entity_name(id, "守衛")` |
| `Item` | 物品查詢、修理、裝備、轉移、生成 | `Item::repair_item(item_id)` |
| `Skill` | 技能等級、使用技能、技能清單 | `Skill::get_skill_level(id, "Magery")` |
| `Combat` | 戰鬥目標、攻擊、傷害、血量 | `Combat::attack(a, b, "melee")` |

完整函數、參數與「已接通／骨架」分類請見 [`api_reference.md`](api_reference.md)。`Quest` 目前尚未註冊為 Rhai 模組，任務操作請使用 `World::create_quest` / `assign_quest` / `complete_quest`。

### 讀寫語意

- `get_*` / `find_*` / `is_*`：從 ECS Tick 發布的唯讀快照讀取。
- `set_*` / `add_*` / `spawn_*` / `attack`：送入有界命令通道，下一個 Tick 套用。
- 寫入函數回傳 `true` 只代表**命令已排入佇列**，不是立即生效。
- 回傳 `()` 通常代表宿主未初始化、參數無效、實體不存在或通道已滿。

---

## 4. 常用範例

### 4.1 生成 NPC 並設定標籤

```rhai
let guard = World::spawn_npc("guard", 100, 200, 0);
Entity::set_entity_name(guard, "城門守衛");
Entity::add_entity_tag(guard, "guard");
Entity::set_entity_transform(guard, 100, 200, 0, 0, 4);

let guards = Entity::find_entities_by_tag("guard");
Base::log_info("守衛數量: " + guards.len());
```

### 4.2 治療與傷害

```rhai
let hp = Entity::get_entity_health(target);
if hp < 50 {
    Entity::heal_entity(target, 25);
}

Entity::damage_entity(target, 10, "physical");
```

### 4.3 非阻塞延遲

```rhai
// 不要使用 sleep 阻塞伺服器執行緒；兩者都會轉入 ECS 排程。
Base::schedule_delay("respawn_guard", 5000);

// 查詢待執行任務數
let pending = Base::pending_delay_count();
```

### 4.4 戰鬥

```rhai
Combat::start_combat(attacker, defender);
Combat::attack(attacker, defender, "melee");
Combat::apply_damage(defender, 20, "physical", attacker);

let hp = Combat::get_entity_health(defender);
Base::log_info("目標血量: " + hp.current + "/" + hp.max);
```

---

## 5. 事件系統

事件函數是**全域函數**，不是模組函數。目前只實作以下三個：

```rhai
// 註冊處理器
subscribe_to_event("entity_died", "scripts/events/on_death.rhai", "on_death", 10);

// 發送事件
send_damage_event(attacker, target, 25, "physical");
send_skill_event(caster, "Magery", target);
```

可接受的 `event_type`：

- `damage`
- `skill_used`
- `item_equipped`
- `item_picked_up`
- `item_dropped`
- `inventory_changed`
- `combat_started`
- `combat_ended`
- `entity_died`
- `entity_respawned`
- `ai_perception`

> 舊文件提到的 `register_event_handler`、`trigger_event`、`subscribe_world_event` 等函數目前不存在。

---

## 6. 效能建議

1. **避免在迴圈中重複查詢**：先取一次快照值，再進行計算。
2. **批次處理**：大量生怪使用 `World::spawn_monster` / `spawn_monster_group`。
3. **避免深度遞迴**：Rhai 有最大呼叫深度限制。
4. **使用非阻塞延遲**：以 `Base::schedule_delay` 取代長時間等待。
5. **減少字串拼接**：大量日誌會影響效能，必要時使用 `Base::log_debug`。

```rhai
// 不好：每次迴圈都查詢
for id in ids {
    let pos = Entity::get_entity_position(id);
    // ...
}

// 較好：先篩選，再處理
let nearby = Entity::find_entities_near_position(x, y, 10);
for id in nearby {
    // ...
}
```

---

## 7. 除錯

```bash
# 啟動時顯示 debug 日誌
RUST_LOG=ardor_uo=debug,tokio=debug cargo run --bin ardor-uo

# 只跑腳本相關測試
cargo test --lib script_bridge::

# 只跑 API 模組測試
cargo test --lib script_bridge::api::
```

常見問題：

| 現象 | 可能原因 |
|---|---|
| 寫入函數回傳 `()` | 腳本宿主未初始化、命令通道已滿、實體 ID 無效 |
| 讀取函數回傳 `()` | 實體不存在、缺少對應組件、快照尚未發布 |
| 熱重載沒有反應 | 檔案副檔名不是 `.rhai` / `.rh`，或監視器初始化失敗（查看日誌） |
| 編譯失敗但伺服器仍運行 | 載入失敗只記錄日誌，請查看 `❌ 腳本熱重載失敗` 訊息 |

---

## 8. 相關文件

- [`api_reference.md`](api_reference.md)：完整函數清單與骨架標記
- [`OPERATIONS.md`](OPERATIONS.md)：備份、審計與回檔
- [`PERSISTENCE_SQLITE_MIGRATION.md`](../architecture/PERSISTENCE_SQLITE_MIGRATION.md)：SQLite WAL 與舊資料處理
