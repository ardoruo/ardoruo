

已完成「位面 → 城鎮／地下城／區域 → 動物／怪物／各類 NPC」多層級數量上限後台管理功能，並完成前後端整合與驗證。

### 一、架構與介面設計

1. **三層繼承資料模型（`SpawnerDensityConfig`）**
   
   - **繼承優先順序**：`區域覆寫 (regions["<map_id>:<region_id>"])` → `位面覆寫 (facets[map_id])` → `全域預設 (global_defaults)`，且每個欄位（`max_per_spawner`、`local_species_cap`、`local_radius`）獨立向上繼承。
   - **6 種細分類別（`SpawnLimitCategory`）**：
     - `animal`（動物）：預設單點 `10`、局部同種 `6`、半徑 `32` 格
     - `monster`（怪物）：預設單點 `12`、局部同種 `6`、半徑 `32` 格
     - `town_npc`（一般城鎮 NPC）：預設單點 `8`、局部同種 `12`、半徑 `24` 格
     - `wandering_healer`（野外流浪治療師）：預設單點 `1`、局部同種 `1`、半徑 `160` 格
     - `guard`（守衛）：預設單點 `8`、局部同種 `16`、半徑 `24` 格
     - `vendor`（商人／銀行員）：預設單點 `8`、局部同種 `12`、半徑 `24` 格
   - **安全範圍校驗（`validate()`）**：`max_per_spawner` 限 `1..=100`、`local_species_cap` 限 `0..=200`（`0` 表示停用該區該類生成）、`local_radius` 限 `0..=512`（`0` 表示僅控單點上限）、位面編號限 `0..=5`。

2. **持久化與非阻塞後端 API（SQLite WAL + Axum + `AdminBridge`）**
   
   - 沿用 SQLite WAL 資料表 `server_runtime_config`（鍵值 `spawner_density`），由 `GameConfigStore::load_spawner_density` / `save_spawner_density` 讀寫，伺服器啟動時於 `WorldManager::set_game_config_store` 自動載入至 ECS `Resource`。
   - 新增 API 路由（HTTP Handler 全程 `spawn_blocking` 讀寫 SQLite 並透過有界通道 `AdminBridge` 通知 ECS，不鎖定 `World`）：
     - `GET /api/v1/spawners/limits`：讀取持久化設定（未設定時回傳預設值）。
     - `PUT /api/v1/spawners/limits`：校驗 → 寫入 SQLite → 熱套用至 ECS；接受 `prune_excess: bool`。
     - `POST /api/v1/spawners/limits/reload`：自 SQLite 重新載入並熱套用至 ECS。

3. **刷怪、區域靜默與既有實體處理策略**
   
   - **即時套用**：`spawner::spawn_npc` 與 `zone_lifecycle::restore_dormant_entities` 皆透過 `RegionRegistryResource` 解析目標座標所屬 `region_id`，動態套用「單點上限」與「局部同種上限」，達上限時略過並延後重試。
   - **既有實體處理雙模式**：
     - **預設模式（`prune_excess = false`）**：僅約束後續新生成與休眠區塊喚醒，不中斷玩家眼前的戰鬥或互動。
     - **即時清理模式（`prune_excess = true`）**：於 ECS Tick 呼叫 `prune_excess_spawned_entities`，安全移除場上超出新上限的 `SpawnedNpc`（自動排除 `Player` 與已馴服寵物 `PetAiState`），並同步回收裝備、`EntityMappingManager`、`SpatialIndex` 與 `SpawnerComponent` 槽位。

4. **Svelte 5 後台設置介面**
   
   - 於「世界運維（`WorldOpsPage`）」新增 **「數量上限設置」** 分頁（`SpawnerLimitsPanel.svelte`）：
     - 支援切換「全域預設 / 位面覆寫 / 區域覆寫」，位面與城鎮／地下城／區域下拉選單串接 `GET /api/v1/spawners/summary` 並標註 `[已覆寫]`。
     - 子層級留空欄位以 placeholder 即時顯示繼承來源與繼承值（如 `繼承位面：4`、`繼承全域：32`），並提供各類別生效值預覽、一鍵「清除本層覆寫」、已覆寫範圍快速跳轉清單，以及「儲存後立即清理超量既有實體」勾選開關。

---

### 二、修改檔案與驗證結果

- **修改與新增檔案**：
  - [spawner.rs](../../ardor-uo-server/src/core/ecs/systems/spawner.rs)（多層級上限資料模型、三層繼承解析、6 類細分、動態單點／局部檢查、`prune_excess_spawned_entities` 與單元測試）
  - [zone_lifecycle.rs](../../ardor-uo-server/src/core/ecs/systems/zone_lifecycle.rs)（休眠還原同步套用多層級單點與局部同種上限）
  - [game_config.rs](../../ardor-uo-server/src/infra/game_config.rs)（`spawner_density` SQLite WAL 持久化與單元測試）
  - [bridge.rs](../../ardor-uo-server/src/web_admin/bridge.rs)（新增 `UpdateSpawnerDensityConfig` 指令與 `SpawnerDensityApplyOutcome`）
  - [world_manager.rs](../../ardor-uo-server/src/core/world_manager.rs)（啟動載入與 ECS Tick 熱套用／可選超量清理）
  - [world_ops.rs](../../ardor-uo-server/src/web_admin/routes/world_ops.rs)（`GET/PUT /spawners/limits`、`POST /spawners/limits/reload` 與整合測試）
  - [mod.rs](../../ardor-uo-server/src/web_admin/routes/mod.rs)（掛載新路由）
  - [world_ops.ts](../../ardor-uo-server/web-admin/src/lib/api/world_ops.ts)（前端型別與 API 封裝）
  - [SpawnerLimitsPanel.svelte](../../ardor-uo-server/web-admin/src/lib/components/world_ops/SpawnerLimitsPanel.svelte)（多層級數量上限管理面板）
  - [WorldOpsPage.svelte](../../ardor-uo-server/web-admin/src/routes/WorldOpsPage.svelte)（加入「數量上限設置」分頁）
- **驗證指令**：
  - `cargo check --tests --message-format=short`
  - `cargo test --lib spawner::tests` / `zone_lifecycle::tests` / `game_config::tests` / `world_ops::tests`
  - `cargo clippy --lib --message-format=short`（本次修改檔案零新警告）
  - `npm --prefix web-admin run check`（`svelte-check` 0 errors, 0 warnings）
  - `npm --prefix web-admin run build`（Vite production build 成功）
- **狀態**：Pass（前後端編譯、型別檢查、建置與單元／整合測試全部通過，未觸及任何唯讀保護區）
