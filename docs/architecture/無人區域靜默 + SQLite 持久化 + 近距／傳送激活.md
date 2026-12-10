# 無人區域靜默 + SQLite 持久化 + 近距／傳送激活

### 一、架構設計與狀態機

1. **分塊劃分與防抖動狀態機（Hysteresis）**
   
   - 依 `(map_id, chunk_x, chunk_y)`（`DormantChunkKey`，預設邊長 `64` 格）管理區域生命週期：
     - `Active` → `CoolingDown { empty_since }` → `Dormant { dormant_since, stored_count }` → `Activating { requested_at }` → `Active`。
   - **雙重防抖動**：
     - 空間遲滯：`activation_radius_tiles`（預設 `96` 格） `<` `deactivation_radius_tiles`（預設 `128` 格），玩家位於邊界緩衝區內不會反覆休眠／喚醒。
     - 時間遲滯：玩家離開解除半徑後需連續經過 `dormancy_grace_secs`（預設 `30` 秒）才轉為 `Dormant`；寬限期內玩家返回即復位為 `Active`。
   - **刷怪器抑制與槽位無縫還原**：
     - `spawner_tick_budgeted_at_with_deadline` 預掃階段檢查 `ZoneLifecycleManager::is_chunk_suppressed(map_id, x, y)`，區塊為 `Dormant` 或 `Activating` 時直接略過補怪與槽位清理。
     - `zone_lifecycle_tick_system` 排程於 `teleport_request_system` 之後、`spawner_tick_system` 之前；還原靜默實體時自動依 `spawn_id` 重新綁回 `SpawnerComponent.active_entities` 槽位，避免激活後重複刷怪。

2. **SQLite WAL 持久化與非阻塞背景管線**
   
   - 於共用 `SqliteDb`（WAL 模式）建立 `dormant_zone_entities` 資料表與複合索引 `idx_dormant_zone_chunk(map_id, chunk_x, chunk_y)`，保存實體識別、地圖與 `(x, y, z, facing)`、外觀（`body_type`, `hue`, `notoriety`）、生命值與 JSON 擴充狀態（`CombatStats`、`MonsterAiConfig`、`AIController`、`FunctionalNpc`、`QuestGiverComponent`、`Banker`、`Tamable`、`SpawnedNpc`）。
   - `ZonePersistenceHandle` 採用專屬背景執行緒 `ardor-zone-persistence` 與單一 FIFO 有界雙向通道：
     - ECS 主更新 Tick 僅執行非阻塞 `try_send_hibernate`、`try_send_activate` 與 `drain_events`（通道滿時保留活躍實體待下一週期重試，不遺失資料且絕不阻塞 Tick）。
     - 單一 FIFO 佇列保證同區塊「先靜默寫入 → 隨後立即激活讀取」的嚴格順序一致性。
     - 啟動載入既有靜默區塊索引（`list_dormant_chunk_counts_async`）與關機刷盤（`flush_async` / `shutdown_async`）皆走 `tokio::task::spawn_blocking`。

3. **近距離接近／傳送觸發與 Z 軸表面校正**
   
   - 玩家移動靠近時由 `zone_lifecycle_tick_system` 掃描激活半徑內 `Dormant` 區塊並派發非阻塞讀取。
   - 玩家透過月門、傳送點、法術、船板或指令呼叫 `teleport_entity` 時，即時觸發 `trigger_activation_on_teleport` 派發目標座標周邊靜默區塊背景還原（並同步監聽 `EntityTeleportedEvent` 作為雙重保險）。
   - 還原掛載時透過 `resolve_restored_position` 結合 `AssetManager::try_resolve_spawn_z`、`is_spawn_tile_clear`（排除牆體、樹冠、屋頂與身體淨空不足）以及 `DoorBlockers`／`HouseBlockers` 檢核；若原座標受阻則以螺旋搜尋（預設半徑 4 格）自動偏移至最近合法可站立表面。
