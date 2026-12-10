# ArdorUO Rhai 腳本 API 參考

本文件只列出**目前 `ScriptEngine` 實際註冊且可呼叫**的函數，來源為：

- `src/script_bridge/api/base_api.rs` → `Base`
- `src/script_bridge/api/world_api.rs` → `World`
- `src/script_bridge/api/entity_api.rs` → `Entity`
- `src/script_bridge/api/item_api.rs` → `Item`
- `src/script_bridge/api/skill_api.rs` → `Skill`
- `src/script_bridge/api/combat_api.rs` → `Combat`
- `src/script_bridge/script_event_bridge.rs` → 全域事件函數

> 舊版文件曾列出大量未實作函數（例如 `get_config`、`register_event_handler`、`create_entity`、`find_items_by_type` 等），這些函數目前不存在，請勿依賴。

---

## 1. 呼叫方式與共通語意

```rhai
Base::log_info("腳本開始");
let npc = World::spawn_npc("guard", 100, 200, 0);
Entity::set_entity_name(npc, "城門守衛");
World::broadcast_message("守衛已就位");
```

### 讀取與寫入的差異

| 類型 | 行為 |
|---|---|
| 讀取函數（`get_*`、`find_*`、`is_*`） | 從每次 ECS Tick 發布的 `WorldReadSnapshot` 讀取，不阻塞世界鎖。 |
| 寫入函數（`set_*`、`add_*`、`spawn_*`、`attack` 等） | 將 `ScriptHostCommand` 送入**有界命令通道**，由 ECS 在下一個 Tick 套用。 |
| 回傳 `true` | 命令已成功排入佇列，**不代表已立即生效**。 |
| 回傳 `()`（unit） | 宿主未初始化、參數無效、實體不存在或通道已滿；呼叫端應視為失敗。 |
| 回傳 `false` | 參數檢查失敗或命令被拒絕。 |

### 重要限制

- 實體與物品 ID 均使用 `i64`；負數視為無效。實際 ECS 內部為 `u64`，呼叫端不需要自行轉換。
- `Base::sleep(ms)` 不會阻塞執行緒，而是排入 ECS 非阻塞延遲排程；建議改用 `Base::schedule_delay(task_id, delay_ms)`。
- 腳本層沒有 `WorldManager` 寫鎖穿透；所有寫入都必須經過受控命令通道。
- `Quest` 模組目前**未註冊**到 `ScriptEngine`，請使用 `World::create_quest` / `assign_quest` / `complete_quest`。

---

## 2. Base 模組

時間、日誌、字串、陣列與數學函數為本地計算；非阻塞延遲排程需要 ECS 宿主。

### 時間與日誌

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Base::get_current_time()` | `int` | 伺服器單調遞增運行時間（毫秒），非 Unix 時間。 |
| `Base::log_info(message)` | `()` | 寫入 info 日誌。 |
| `Base::log_warn(message)` | `()` | 寫入 warn 日誌。 |
| `Base::log_error(message)` | `()` | 寫入 error 日誌。 |
| `Base::log_debug(message)` | `()` | 寫入 debug 日誌。 |

### 非阻塞延遲

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Base::sleep(ms)` | `bool` | 將延遲排入 ECS 宿主；`ms <= 0` 或無宿主時回傳 `false`。 |
| `Base::schedule_delay(task_id, delay_ms)` | `bool` | 排程具名延遲任務。 |
| `Base::cancel_delay(task_id)` | `bool` | 取消具名延遲任務。 |
| `Base::pending_delay_count()` | `int` | 目前待執行的延遲任務數。 |

### 隨機與字串

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Base::random(min, max)` | `int` | 含上下界的整數隨機數；`min > max` 會自動交換。 |
| `Base::random_float(min, max)` | `float` | 含上下界的浮點隨機數。 |
| `Base::format_string(template, args)` | `string` | 以 `{0}`、`{1}`… 取代 `args` 陣列內容。 |
| `Base::parse_int(value)` | `int` / error | 解析失敗會回傳 Rhai 錯誤。 |
| `Base::parse_float(value)` | `float` / error | 解析失敗會回傳 Rhai 錯誤。 |
| `Base::is_string_empty(value)` | `bool` | 去除空白後是否為空。 |
| `Base::string_length(value)` | `int` | 位元組長度。 |
| `Base::string_contains(haystack, needle)` | `bool` | 子字串查詢。 |
| `Base::string_replace(text, old, new)` | `string` | 全域取代。 |
| `Base::string_split(text, delimiter)` | `array` | 以分隔字串切分。 |

### 陣列與數學

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Base::array_length(array)` | `int` | 陣列長度。 |
| `Base::array_push(array, value)` | `()` | 原地附加。 |
| `Base::array_pop(array)` | `dynamic` | 移除並回傳尾端元素；空陣列回傳 `()`。 |
| `Base::array_contains(array, value)` | `bool` | 以字串形式比較元素。 |
| `Base::math_abs(value)` | `float` | 絕對值。 |
| `Base::math_sqrt(value)` | `float` | 平方根。 |
| `Base::math_pow(base, exponent)` | `float` | 次方。 |
| `Base::math_sin(angle)` / `math_cos` / `math_tan` | `float` | 三角函數（弧度）。 |
| `Base::clamp(value, min, max)` | `float` | 將值限制在範圍內；`NaN` 有防護。 |
| `Base::lerp(a, b, t)` | `float` | 線性插值，`t` 會先夾在 `[0, 1]`。 |
| `Base::distance(x1, y1, x2, y2)` | `float` | 2D 歐氏距離。 |
| `Base::distance3d(x1, y1, z1, x2, y2, z2)` | `float` | 3D 歐氏距離。 |

---

## 3. World 模組

### 已接通（讀取快照或送出 ECS 命令）

| 函數 | 回傳 | 說明 |
|---|---|---|
| `World::get_world_id()` | `int` | 世界 ID；無宿主時回傳 1。 |
| `World::get_current_time()` | `int` | 伺服器單調運行時間（毫秒）。 |
| `World::broadcast_message(message)` | `bool` | 廣播系統訊息。 |
| `World::spawn_npc(npc_type, x, y, z)` | `int` / `()` | 生成 NPC，成功回傳 alias ID。 |
| `World::despawn_entity(entity_id)` | `bool` | 移除實體。 |
| `World::find_entities_in_range(x, y, radius)` | `array` | 回傳範圍內實體 ID。 |
| `World::get_time_of_day()` | `int` | 目前小時（0–23）。 |
| `World::set_time_of_day(hour)` | `bool` | 設定小時；超出 0–23 回傳 `()`。 |
| `World::get_weather()` | `string` | 目前天氣字串。 |
| `World::set_weather(weather)` | `bool` | 設定天氣字串。 |
| `World::play_sound(sound_id, x, y, z)` | `bool` | 在座標播放音效。 |
| `World::create_item(item_type, x, y, z)` | `int` / `()` | 生成物品，成功回傳 alias ID。 |
| `World::remove_item(item_id)` | `bool` | 等價於 `despawn_entity`。 |
| `World::teleport_entity(entity_id, x, y, z)` | `bool` | 傳送實體（不帶 map_id）。 |
| `World::get_entity_count()` | `int` | 快照中的實體總數。 |
| `World::get_player_count()` | `int` | 快照中的玩家數。 |
| `World::save_world()` | `bool` | 送出存檔命令。 |
| `World::schedule_task(task_id, delay_ms)` | `bool` | 排程非阻塞任務。 |
| `World::cancel_task(task_id)` | `bool` | 取消非阻塞任務。 |
| `World::spawn_monster(monster_type, x, y, z, count)` | `array` / `()` | 生成多隻怪物，回傳 alias ID 陣列；`count <= 0` 回傳空陣列，宿主未設定或送出失敗回傳 `()`。 |
| `World::spawn_monster_group(monster_type, center_x, center_y, radius, count)` | `array` / `()` | 以中心點環狀生成怪物群；失敗條件同上。 |
| `World::despawn_monster(monster_id)` | `bool` | 移除怪物。 |
| `World::create_quest(quest_id, title, description)` | `bool` | 送出建立任務命令。 |
| `World::assign_quest(player_id, quest_id)` | `bool` | 指派任務給玩家。 |
| `World::complete_quest(player_id, quest_id)` | `bool` | 完成任務。 |
| `World::get_entity_position(entity_id)` | `array` | 回傳 `[x, y]`（World 版本不含 z）。 |
| `World::is_entity_in_combat(entity_id)` | `bool` | 實體是否在戰鬥中。 |
| `World::get_entity_health(entity_id)` | `array` | 回傳 `[current, max]`。 |
| `World::heal_entity(entity_id, amount)` | `bool` | 治療實體。 |
| `World::get_skill_level(entity_id, skill_name)` | `int` | 讀取技能等級；快照沒有資料時回傳預設值（Swordsmanship 50、Archery 40、Magery 30、Healing 60、其他 25）。 |
| `World::use_skill(entity_id, skill_name, target_id)` | `bool` | 送出使用技能命令。 |
| `World::get_entity_skills(entity_id)` | `array` | 回傳 `#{ name, level }` 陣列；無資料時回傳預設技能表。 |

### 地圖、視線與採集（唯讀）

| 函數 | 回傳 | 說明 |
|---|---|---|
| `World::has_line_of_sight(map_id, x1, y1, z1, x2, y2, z2)` | `bool` | 唯讀視線檢查；參數越界或資產未就緒時回傳 `false`。 |
| `World::get_land_tile(map_id, x, y)` | `map` / `()` | 查詢地表格點，回傳 `#{ terrain_id, z, flags }`；失敗回傳 `()`。 |
| `World::get_static_tiles(map_id, x, y)` | `array` | 查詢座標靜態物件，回傳 `#{ item_id, z, height, flags }` 陣列；失敗回傳空陣列。 |
| `World::resolve_spawn_z(map_id, x, y, fallback_z)` | `int` | 解析落地 Z；越界或資產未就緒時回傳 `fallback_z`。 |
| `World::harvest_consume_bank(map_id, x, y, kind, amount)` | `map` | 扣減 8x8 區塊採集資源池，回傳 `#{ ok, consumed, remaining, depleted, cooldown_secs, chunk_x, chunk_y, respawned, message }`。 |

### 召喚、跟隨者與介面（送出 ECS 命令）

| 函數 | 回傳 | 說明 |
|---|---|---|
| `World::spawn_summon(owner_serial, npc_type, x, y, z, control_slots, duration_seconds, is_tamed)` | `int` / `()` | 生成召喚／馴服生物並占用主人跟隨者槽位；`duration_seconds <= 0` 為永久，成功回傳 alias ID，失敗回傳 `()`。 |
| `World::release_follower(entity_id)` | `bool` | 釋放跟隨者，歸還槽位並 despawn。 |
| `World::send_gump(serial, gump_id, x, y, layout, text)` | `bool` | 發送 Gump 介面（單行文字），回傳命令是否成功排入佇列。 |
| `World::send_gump_with_callback(serial, gump_id, x, y, layout, text, callback, args)` | `bool` | 發送帶腳本回調的 Gump；`args` 陣列會傳遞給回調處理器。 |
| `World::request_target(serial, cursor_target)` | `bool` | 向玩家發送目標游標封包（`cursor_flags` 固定 0）。 |
| `World::request_target_with_callback(serial, cursor_target, callback, args)` | `bool` | 發送帶回調的目標游標。 |
| `World::send_sys_message(serial, message)` | `bool` | 發送系統訊息（固定色調 0x03B2）。 |
| `World::send_quest_arrow(player_id, active, x, y, target_serial)` | `bool` | 發送任務／追蹤指引箭頭封包 (`0xBA QuestArrow`)。 |
| `World::schedule_task_with_callback(task_id, delay_ms, callback, args)` | `bool` | 排程帶腳本回調的非阻塞延遲任務。 |

### 骨架函數（目前只記錄日誌或回傳固定值）

以下函數可呼叫，但**尚未接通實際世界狀態**，不應當作已完成功能：

- 世界載入／命令：`load_world`、`execute_command`
- 怪物 AI：`set_monster_ai`、`set_monster_aggressive`、`set_monster_respawn_time`
- 任務進度：`get_quest_progress`（固定 0）、`set_quest_objective`、`add_quest_reward`
- 傳送門：`create_portal`（固定 5001）、`remove_portal`、`set_portal_condition`、`set_portal_destination`
- 區域：`create_region`、`remove_region`、`set_region_property`、`is_in_region`（固定 `true`）、`get_entities_in_region`（固定空陣列）

---

## 4. Entity 模組

### 已接通

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Entity::get_entity_position(entity_id)` | `array` | `[x, y, z]`。 |
| `Entity::set_entity_position(entity_id, x, y, z)` | `bool` | 設定座標。 |
| `Entity::get_entity_health(entity_id)` | `int` | 目前血量；無血量組件時回傳 100。 |
| `Entity::set_entity_health(entity_id, health)` | `bool` | 設定血量。 |
| `Entity::get_entity_max_health(entity_id)` | `int` | 最大血量；無資料時回傳 100。 |
| `Entity::damage_entity(entity_id, amount, damage_type)` | `bool` | 造成傷害（attacker_id 固定 0）。 |
| `Entity::heal_entity(entity_id, amount)` | `bool` | 治療。 |
| `Entity::get_entity_name(entity_id)` | `string` | 讀取名稱。 |
| `Entity::set_entity_name(entity_id, name)` | `bool` | 設定名稱。 |
| `Entity::is_entity_alive(entity_id)` | `bool` | 是否存活。 |
| `Entity::get_entity_transform(entity_id)` | `array` | `[x, y, z, map_id, facing]`。 |
| `Entity::set_entity_transform(entity_id, x, y, z, map_id, facing)` | `bool` | 設定完整 Transform。 |
| `Entity::move_entity(entity_id, dx, dy, dz)` | `bool` | 相對位移。 |
| `Entity::teleport_entity(entity_id, x, y, z, map_id)` | `bool` | 絕對傳送。 |
| `Entity::get_entity_facing(entity_id)` | `int` | 目前朝向。 |
| `Entity::set_entity_facing(entity_id, facing)` | `bool` | 保留原座標與地圖，只改朝向。 |
| `Entity::is_player(entity_id)` | `bool` | 是否為玩家。 |
| `Entity::get_player_skills(entity_id)` | `array` | 技能名稱陣列。 |
| `Entity::get_player_skill_level(entity_id, skill_name)` | `int` | 技能等級；不存在回傳 0。 |
| `Entity::set_player_skill_level(entity_id, skill_name, level)` | `bool` | 設定技能等級。 |
| `Entity::get_entity_stats(entity_id)` | `array` | 六項屬性；無資料時回傳 `[100,50,80,100,50,80]`。 |
| `Entity::get_entity_status(entity_id)` | `string` | `"alive"` 或 `"dead"`。 |
| `Entity::add_entity_tag(entity_id, tag)` | `bool` | 加入標籤。 |
| `Entity::remove_entity_tag(entity_id, tag)` | `bool` | 移除標籤。 |
| `Entity::has_entity_tag(entity_id, tag)` | `bool` | 是否具有標籤。 |
| `Entity::get_entity_tags(entity_id)` | `array` | 目前快照只保留單一 tag 欄位，因此通常為 0 或 1 個元素。 |
| `Entity::sync_entity_to_client(entity_id)` | `bool` | 目前送出 `SaveEntity` 命令。 |
| `Entity::save_entity(entity_id)` | `bool` | 儲存實體。 |
| `Entity::delete_entity(entity_id)` | `bool` | 移除實體。 |
| `Entity::find_entities_by_tag(tag)` | `array` | 以標籤查詢實體 ID。 |
| `Entity::find_entities_near_position(x, y, radius)` | `array` | 範圍查詢實體 ID。 |

### 什一稅、名譽與 Karma（讀寫）

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Entity::get_tithing_points(entity_id)` | `int` | 讀取玩家什一稅點數（只讀快照）。 |
| `Entity::consume_tithing_points(entity_id, amount)` | `bool` | 消耗什一稅點數；點數不足時回傳 `false`，不會下溢。 |
| `Entity::add_tithing_points(entity_id, amount)` | `bool` | 增加什一稅點數，飽和於上限 `100_000`。 |
| `Entity::set_tithing_points(entity_id, points)` | `bool` | 設定什一稅點數，飽和於上限 `100_000`。 |
| `Entity::get_karma(entity_id)` | `int` | 讀取玩家 Karma 值。 |
| `Entity::set_karma(entity_id, value)` | `bool` | 設定 Karma 值（飽和於安全邊界）。 |
| `Entity::get_fame(entity_id)` | `int` | 讀取玩家 Fame 值。 |
| `Entity::set_fame(entity_id, value)` | `bool` | 設定 Fame 值（飽和於安全邊界）。 |

### 外觀、裝備與狀態查詢

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Entity::set_entity_body_mod(entity_id, body_id, hue)` | `bool` | 套用變身／外觀覆寫；`hue` 傳入負值表示沿用原始染色。 |
| `Entity::clear_entity_body_mod(entity_id)` | `bool` | 清除變身／外觀覆寫。 |
| `Entity::get_equipped_weapon(entity_id)` | `int` | 查詢實體主手裝備物品 ID；無裝備或無效實體回傳 `-1`。 |
| `Entity::is_disarmed(entity_id)` | `bool` | 檢查是否處於 Disarm 禁裝狀態（圖示 0x04C8）。 |
| `Entity::is_paralyzed(entity_id)` | `bool` | 檢查是否處於麻痺狀態（圖示 0x04CA 或 `paralyzed` 標籤）。 |
| `Entity::is_mounted(entity_id)` | `bool` | 檢查是否處於騎乘狀態（圖示 0x04D6 或 `mounted` 標籤）。 |
| `Entity::apply_stat_buff(entity_id, stat_name, amount, duration_seconds, icon, cliloc)` | `bool` | 施加帶圖示的屬性 Buff；`stat_name` 接受蛇形命名（如 `strength`、`fire_resistance`）。 |
| `Entity::get_entity_resistances(entity_id)` | `array` | 查詢五項抗性，順序為 `[物理、火、冷、毒、能量]`。 |
| `Entity::is_hidden(entity_id)` | `bool` | 查詢實體是否處於隱身狀態。 |
| `Entity::get_stealth_steps(entity_id)` | `int` | 查詢實體剩餘潛行步數。 |
| `Entity::get_armor_weight(entity_id)` | `int` | 查詢實體已裝備防具總重量。 |
| `Entity::set_hidden(entity_id, hidden, stealth_steps)` | `bool` | 設定實體隱身與潛行允許步數。 |
| `Entity::get_serial(entity_id)` | `int` | 查詢實體 UO 網路序列號；無則回傳 `0`。 |
| `Entity::tame_entity(entity_id, owner_id, control_slots)` | `bool` | 馴服野生生物並佔用／轉移主人跟隨者槽位。 |

### 骨架函數

- 等級／Buff／背包：`get_entity_level`（固定 1）、`add_buff`、`remove_buff`、`has_buff`（固定 `false`）、`get_entity_inventory`（空陣列）、`get_player_backpack`（空陣列）、`get_player_bank`（空陣列）
- 移動參數：`get_entity_speed`（固定 1.0）、`set_entity_speed`、`get_entity_acceleration`（固定 0.1）、`set_entity_acceleration`、`get_entity_path`（空陣列）、`set_entity_path`、`clear_entity_path`
- 玩家資料：`get_player_account`（固定 `player_<id>`）、`get_player_gold`（玩家存在時固定 0；非玩家或不存在回傳 `()`）、`add_player_gold`、`remove_player_gold`、`set_entity_stats`（僅記錄日誌，不寫入 ECS）、`set_entity_status`
- 同步與歸屬：`sync_entity_property`、`get_entity_owner`（固定 0）、`set_entity_owner`、`get_entity_followers`（空陣列）、`add_entity_follower`、`remove_entity_follower`、`control_entity`、`release_entity_control`、`get_entity_controller`（固定 0）
- 事件與載入：`trigger_entity_event`、`subscribe_entity_event`、`unsubscribe_entity_event`、`load_entity`
- 查詢：`find_entities_by_type`（空陣列）、`find_entities_by_property`（空陣列）

---

## 5. Item 模組

### 已接通

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Item::get_item_name(item_id)` | `string` | 物品名稱。 |
| `Item::get_item_description(item_id)` | `string` | 描述。 |
| `Item::get_item_value(item_id)` | `int` | 基礎價值。 |
| `Item::get_item_weight(item_id)` | `float` / `()` | 重量；沒有 `ItemWeight` 時回傳 `()`。 |
| `Item::is_item_stackable(item_id)` | `bool` | 是否可堆疊。 |
| `Item::get_item_max_stack(item_id)` | `int` / `()` | 最大堆疊數。 |
| `Item::get_item_durability(item_id)` | `int` / `()` | 目前耐久。 |
| `Item::repair_item(item_id)` | `bool` | 送出修理命令。 |
| `Item::get_item_owner(item_id)` | `int` | 擁有者實體 ID。 |
| `Item::transfer_item(item_id, new_owner_id)` | `bool` | 轉移所有權。 |
| `Item::is_item_equipped(item_id)` | `bool` | 是否已裝備。 |
| `Item::equip_item(item_id, entity_id)` | `bool` | 裝備到實體。 |
| `Item::unequip_item(item_id)` | `bool` | 卸下。 |
| `Item::create_item(item_type, x, y, z)` | `int` / `()` | 生成物品，成功回傳 alias ID。 |
| `Item::destroy_item(item_id)` | `bool` | 移除物品。 |
| `Item::unequip_to_backpack(item_id, owner_id)` | `bool` | 將裝備物品卸下並放入擁有者背包。 |

### 骨架函數

- 使用與消耗：`use_item`、`consume_item`（只記錄日誌並回傳 `true`）
- 堆疊：`split_item_stack`（固定回傳 2002）、`merge_item_stacks`（只記錄日誌）
- 屬性：`enchant_item`、`identify_item`、`get_item_attributes`（空陣列）
- 生成：`create_item_in_container`（固定 5002）、`create_item_for_entity`（固定 5003）、`clone_item`（固定 5004）

---

## 6. Skill 模組

### 已接通

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Skill::learn_skill(entity_id, skill_name)` | `bool` | 目前送出 `SetSkillLevel { level: 0 }`，實際效果視 ECS 端處理。 |
| `Skill::get_skill_level(entity_id, skill_name)` | `int` | 讀取技能等級；無資料時使用預設值。 |
| `Skill::set_skill_level(entity_id, skill_name, level)` | `bool` | 設定技能等級。 |
| `Skill::increase_skill_level(entity_id, skill_name, amount)` | `bool` | 增加技能等級。 |
| `Skill::decrease_skill_level(entity_id, skill_name, amount)` | `bool` | 減少技能等級。 |
| `Skill::use_skill(entity_id, skill_name, target_id)` | `bool` | 送出使用技能命令。 |
| `Skill::can_use_skill(entity_id, skill_name)` | `bool` | 目前只檢查實體是否存在於快照。 |
| `Skill::get_entity_skills(entity_id)` | `array` | `#{ name, level }` 陣列。 |

### 骨架函數

- `Skill::forget_skill(entity_id, skill_name)`：只記錄日誌並回傳 `true`。
- `Skill::add_skill_experience(entity_id, skill_name, experience)`：只記錄日誌並回傳 `true`。
- `Skill::get_skill_cooldown(entity_id, skill_name)`：固定回傳 5。

---

## 7. Combat 模組

### 已接通

| 函數 | 回傳 | 說明 |
|---|---|---|
| `Combat::start_combat(attacker_id, defender_id)` | `bool` | 送出開始戰鬥命令。 |
| `Combat::end_combat(entity_id)` | `bool` | 清除戰鬥目標。 |
| `Combat::is_in_combat(entity_id)` | `bool` | 從快照讀取。 |
| `Combat::get_combat_target(entity_id)` | `int` | 目前目標 ID；無目標回傳 0。 |
| `Combat::set_combat_target(entity_id, target_id)` | `bool` | 設定目標。 |
| `Combat::clear_combat_target(entity_id)` | `bool` | 清除目標。 |
| `Combat::attack(attacker_id, defender_id, attack_type)` | `bool` | 送出攻擊命令。 |
| `Combat::apply_damage(defender_id, damage, damage_type, attacker_id)` | `bool` | 套用傷害。 |
| `Combat::get_entity_health(entity_id)` | `map` | `#{ current, max }`。 |
| `Combat::heal_entity(entity_id, amount)` | `bool` | 治療。 |
| `Combat::apply_damage_reduction(damage, reduction)` | `int` | 純計算：`damage * (100 - reduction) / 100`。 |

### 骨架函數（固定值或只記錄日誌）

以下函數目前**沒有真實戰鬥數值模型**，回傳值為固定範例或布林值：

- 傷害：`calculate_damage`（固定 50）、`get_damage_modifier`（固定 1.2）、`set_damage_modifier`
- 命中／閃避：`calculate_hit_chance`（75）、`set_hit_chance`、`calculate_dodge_chance`（25）、`set_dodge_chance`、`check_hit`（`true`）、`check_dodge`（`false`）
- 暴擊：`calculate_critical_chance`（10）、`set_critical_chance`、`get_critical_multiplier`（2.0）、`set_critical_multiplier`、`check_critical`（`false`）、`apply_critical_damage`
- 防禦／抗性：`calculate_defense`（20）、`set_defense`、`calculate_damage_reduction`（15）、`set_damage_reduction`、`get_resistance`（30）、`set_resistance`、`has_immunity`（`false`）、`set_immunity`、`get_vulnerability`（0）、`set_vulnerability`
- 戰鬥效果：`add_combat_effect`、`remove_combat_effect`、`has_combat_effect`（`false`）、`get_combat_effects`（固定 `["bleeding", "poisoned"]`）、`apply_combat_effect_damage`（10）
- 戰鬥技能：`use_combat_skill`、`can_use_combat_skill`、`get_combat_skill_cooldown`（10）、`set_combat_skill_cooldown`、`is_combat_skill_on_cooldown`（`false`）
- AI／行為：`set_combat_ai`、`get_combat_ai`（`"aggressive"`）、`update_combat_ai`、`set_combat_behavior`、`get_combat_behavior`（`"attack_nearest"`）
- 距離：`get_combat_range`（5）、`is_in_combat_range`（`true`）、`set_combat_range`、`get_preferred_combat_distance`（3）、`set_preferred_combat_distance`
- 獎勵／戰利品：`calculate_combat_rewards`（固定 `["experience:100", "gold:50", "item:1001"]`）、`apply_combat_rewards`、`generate_combat_loot`（固定 `[2001, 2002, 2003]`）、`distribute_combat_loot`
- 統計／歷史：`get_combat_statistics`（固定 5 筆字串）、`increment_combat_statistic`、`get_combat_history`（固定 3 筆字串）、`add_combat_record`
- 事件／腳本：`trigger_combat_event`、`subscribe_combat_event`、`unsubscribe_combat_event`、`get_combat_script`（固定 `"scripts/combat/boss_fight.rhai"`）、`set_combat_script`
- 陣營：`is_same_faction`（固定 `false`）、`set_faction`、`get_faction`（固定 `"neutral"`）、`can_attack_faction`（固定 `true`）、`set_faction_relation`、`get_faction_relation`（固定 `"hostile"`）
- 持久化／查詢：`save_combat_state`、`load_combat_state`、`delete_combat_state`、`find_combats_by_participant`（固定 `[1001, 1002]`）、`find_combats_by_faction`（固定 `[2001, 2002]`）、`find_combats_in_area`（固定 `[3001, 3002]`）、`get_active_combats`（固定 `[4001, 4002, 4003]`）

---

## 8. 事件函數

`ScriptEngine::with_event_bridge` 會註冊以下**全域函數**（不是模組函數）：

| 函數 | 說明 |
|---|---|
| `send_damage_event(source, target, damage, damage_type)` | 非同步送出傷害事件。 |
| `send_skill_event(caster, skill_name, target)` | 非同步送出技能事件；`target` 為 `Option`，可傳 `()` 表示無目標。 |
| `subscribe_to_event(event_type, script_path, handler_name, priority)` | 註冊事件處理器；`priority` 會轉為 `u8`。 |

可接受的 `event_type`：

`damage`、`skill_used`、`item_equipped`、`item_picked_up`、`item_dropped`、`inventory_changed`、`combat_started`、`combat_ended`、`entity_died`、`entity_respawned`、`ai_perception`

未知事件類型只會記錄錯誤，不會拋出例外。

```rhai
subscribe_to_event("entity_died", "scripts/events/on_death.rhai", "on_death", 10);
send_damage_event(attacker, target, 25, "physical");
```

---

## 9. 完整範例

```rhai
// scripts/npcs/guard_patrol.rhai
fn spawn_guard() {
    let guard = World::spawn_npc("guard", 100, 200, 0);
    if guard < 0 {
        Base::log_error("守衛生成失敗");
        return;
    }

    Entity::set_entity_name(guard, "城門守衛");
    Entity::add_entity_tag(guard, "guard");
    Entity::set_entity_transform(guard, 100, 200, 0, 0, 4);
    World::broadcast_message("城門守衛已就位");
}

fn on_tick() {
    let guards = Entity::find_entities_by_tag("guard");
    Base::log_info(Base::format_string("目前守衛數: {0}", [guards.len()]));
}

spawn_guard();
```

---

## 10. 除錯建議

1. 先確認 `settings.toml` 的 `[server] tick_rate` 與日誌層級。
2. 若寫入函數回傳 `()`，檢查伺服器日誌是否出現「尚未設定受控腳本宿主句柄」或「命令送出失敗」。
3. 讀取函數回傳 `()` 通常代表實體不存在、缺少對應組件，或快照尚未發布。
4. 使用 `Base::log_debug` 搭配 `RUST_LOG=ardor_uo=debug,tokio=debug` 觀察腳本與網路流程。
