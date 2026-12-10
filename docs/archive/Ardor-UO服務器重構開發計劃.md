# Ardor-UO 服務器重構開發文檔

## 專案概述

Ardor-UO 是一個使用 Rust 語言重構 ServUO 的高性能遊戲服務器專案，旨在利用 Rust 的記憶體安全特性和異步 IO 能力，實現在輕量化環境下承載百人以上並發的遊戲服務器。專案已完成基礎網路層和資源轉換工具的開發，現需進一步完善各個模組。

## 核心技術棧

| 模塊        | 組件                     | 說明                               |
|:--------- |:---------------------- |:-------------------------------- |
| **異步運行時** | `Tokio`                | 驅動多核並發，處理大規模 Socket 連接          |
| **網絡層**   | `Bytes` + `Tokio-util` | 零拷貝記憶體管理，通過 Frame Codec 處理 UO 封包 |
| **存儲引擎**  | `Sled`                 | 純 Rust 編寫的高性能嵌入式 KV 資料庫         |
| **實體架構**  | `Bevy_ecs`             | 解決 OOP 模式下的 CPU 緩存失效問題          |
| **腳本系統**  | `Rhai`                 | 輕量化腳本語言，用於處理物品屬性與 NPC 邏輯       |
| **資源映射**  | `Memmap2`              | 將 UO 地圖文件直接映射到地址空間，按需加載        |

## 開發現狀

1. **已完成部分**：
   - 資源轉換工具 (ardor-converter)：將 MUL/UOP 格式轉換為高效的 RPX 格式
   - 網路基礎層：TCP 連接處理、封包編解碼、會話管理
   - 基礎配置系統：使用 TOML 格式的配置文件
   - 日誌系統：基於 tracing 的非阻塞日誌
   - 核心基礎設施 (階段一)：RPX 資源載入器、鏈接表、資源管理器、優雅關機機制

2. **待開發部分**：
   - 網路層完善 (階段二)
   - 世界引擎 (ECS)
   - 持久化層完善
   - 腳本系統整合
   - 遊戲邏輯實現

## 最小粒度開發計劃

### 階段一：基礎設施完善 (Infrastructure) ✅

#### 任務 1.1：RPX 資源載入器 ✅
- **說明**：實現 RPX 文件的記憶體映射與隨機訪問
- **子任務**：
  1. ✅ 實現 `RpxReader` 結構體，支持從 `memmap2::Mmap` 讀取 RPX 文件
  2. ✅ 實現 `get_chunk(index: u32) -> Result<&[u8]>` 方法，支持 O(1) 查找
  3. ✅ 實現 `decompress_chunk(chunk: &[u8]) -> Result<Vec<u8>>` 方法，支持 Zstd 解壓
  4. ✅ 為 `world-map.rpx` 實現 `get_block(block_id: u32) -> Result<MapBlock>` 方法
  5. ✅ 編寫單元測試，確保能正確讀取由 ardor-converter 生成的 RPX 文件

#### 任務 1.2：鏈接表載入器 ✅
- **說明**：實現鏈接表 (Link Table) 的載入與查詢
- **子任務**：
  1. ✅ 實現 `MapLinkTable` 結構體，支持從 `.map.idx` 文件載入映射表
  2. ✅ 實現 `get_entry(block_id: u32) -> Option<MapTranslationEntry>` 方法
  3. ✅ 實現 `IdLinkTable` 結構體，支持從 `.id_revert.bin` 文件載入映射表
  4. ✅ 實現 `get_original_id(internal_id: u32) -> Option<u16>` 方法
  5. ✅ 編寫單元測試，確保能正確查詢映射關係

#### 任務 1.3：資源管理器 ✅
- **說明**：實現統一的資源管理接口
- **子任務**：
  1. ✅ 實現 `AssetManager` 結構體，管理所有 RPX 資源
  2. ✅ 實現 `load_world_map(path: &Path) -> Result<WorldMap>` 方法
  3. ✅ 實現 `load_mob_registry(path: &Path) -> Result<MobRegistry>` 方法
  4. ✅ 實現 `load_physics_traits(path: &Path) -> Result<PhysicsTraits>` 方法
  5. ✅ 實現 `load_string_table(path: &Path) -> Result<StringTable>` 方法
  6. ✅ 實現資源緩存機制，避免重複載入

#### 任務 1.4：優雅關機機制 ✅
- **說明**：實現信號監聽與安全關閉
- **子任務**：
  1. ✅ 監聽 `SIGINT`/`SIGTERM` 信號
  2. ✅ 實現 `ShutdownManager` 結構體，管理關機流程
  3. ✅ 實現 `register_handler<F: Fn() -> Future>` 方法，註冊關機回調
  4. ✅ 確保 Sled 資料庫安全寫入磁盤
  5. ✅ 實現玩家安全下線邏輯

### 階段二：網路層完善 (Networking) ✅

#### 任務 2.1：Huffman 壓縮實現 ✅
- **說明**：實現 UO 協議的 Huffman 壓縮/解壓
- **子任務**：
  1. ✅ 實現 `HuffmanTable` 結構體，預計算 256 個字節的編碼表
  2. ✅ 實現 `compress(data: &[u8]) -> Vec<u8>` 方法
  3. ✅ 實現 `decompress(data: &[u8]) -> Result<Vec<u8>>` 方法
  4. ✅ 實現位元級操作，確保壓縮/解壓的正確性
  5. ✅ 編寫單元測試，與 ServUO 的實現進行對比

#### 任務 2.2：Twofish 加密實現 ✅
- **說明**：實現 UO 協議的 Twofish 加密/解密
- **子任務**：
  1. ✅ 實現 `TwofishCipher` 結構體，支持密鑰初始化
  2. ✅ 實現 `encrypt(data: &[u8]) -> Vec<u8>` 方法
  3. ✅ 實現 `decrypt(data: &[u8]) -> Result<Vec<u8>>` 方法
  4. ✅ 實現 `LoginCrypto` 特性，統一加密接口
  5. ✅ 編寫單元測試，與 ServUO 的實現進行對比

#### 任務 2.3：UO 協議完善 ✅
- **說明**：完善 UO 協議的封包定義與處理
- **子任務**：
  1. ✅ 實現所有客戶端封包的解析 (0x00-0xFF)
  2. ✅ 實現所有服務端封包的生成 (0x00-0xFF)
  3. ✅ 實現封包處理器的註冊與分發機制
  4. ✅ 實現封包優先級隊列，確保重要封包優先處理
  5. ✅ 實現封包統計與監控

#### 任務 2.4：會話狀態機完善 ✅
- **說明**：完善客戶端會話的狀態管理
- **子任務**：
  1. ✅ 實現完整的會話狀態機 (Handshaking -> Authenticating -> CharSelect -> InGame)
  2. ✅ 實現狀態轉換的驗證與安全檢查
  3. ✅ 實現會話超時處理
  4. ✅ 實現會話資源的安全釋放
  5. ✅ 實現會話統計與監控

### 階段三：世界引擎 (World Engine) ✅

#### 任務 3.1：ECS 核心組件 ✅
- **說明**：定義 ECS 系統的核心組件
- **子任務**：
  1. ✅ 實現 `Transform` 組件，包含位置、方向、高度
  2. ✅ 實現 `Mobile` 組件，包含生命值、魔法值、耐力
  3. ✅ 實現 `Item` 組件，包含物品屬性、堆疊數量
  4. ✅ 實現 `Player` 組件，包含玩家特有屬性
  5. ✅ 實現 `NetworkSync` 組件，標記需要同步到客戶端的實體

#### 任務 3.2：ECS 系統實現 ✅
- **說明**：實現 ECS 系統的核心邏輯
- **子任務**：
  1. ✅ 實現 `MovementSystem`，處理實體移動
  2. ✅ 實現 `CombatSystem`，處理戰鬥邏輯
  3. ✅ 實現 `SkillSystem`，處理技能使用
  4. ✅ 實現 `ItemSystem`，處理物品操作
  5. ✅ 實現 `AISystem`，處理 NPC 行為

#### 任務 3.3：空間索引實現 ✅
- **說明**：實現高效的空間查詢
- **子任務**：
  1. ✅ 實現 `SpatialHashGrid` 結構體，支持 O(1) 複雜度的空間查詢
  2. ✅ 實現 `insert(entity_id: u32, position: Vec3)` 方法
  3. ✅ 實現 `remove(entity_id: u32)` 方法
  4. ✅ 實現 `query_radius(position: Vec3, radius: f32) -> Vec<u32>` 方法
  5. ✅ 實現 `update(entity_id: u32, new_position: Vec3)` 方法

#### 任務 3.4：AOI 系統實現 ✅
- **說明**：實現區域感知 (Area of Interest) 系統
- **子任務**：
  1. ✅ 實現 `AOIManager` 結構體，管理實體的可見性
  2. ✅ 實現 `register_observer(entity_id: u32)` 方法
  3. ✅ 實現 `update_position(entity_id: u32, position: Vec3)` 方法
  4. ✅ 實現 `get_visible_entities(entity_id: u32) -> Vec<u32>` 方法
  5. ✅ 實現 `notify_visibility_change(observer_id: u32, visible_ids: Vec<u32>)` 方法

### 階段四：持久化層 (Persistence) ✅

#### 任務 4.1：Sled 資料庫封裝 ✅
- **說明**：封裝 Sled 資料庫的操作
- **子任務**：
  1. ✅ 實現 `SledDatabase` 結構體，封裝 Sled 的操作
  2. ✅ 實現 `open(path: &Path) -> Result<Self>` 方法
  3. ✅ 實現 `get_tree(name: &str) -> Result<Tree>` 方法
  4. ✅ 實現 `batch_write(operations: Vec<Operation>) -> Result<()>` 方法
  5. ✅ 實現 `subscribe(tree: &str) -> Result<Subscriber>` 方法

#### 任務 4.2：實體持久化 ✅
- **說明**：實現實體的持久化存儲
- **子任務**：
  1. ✅ 實現 `EntityRepository` 結構體，管理實體的存儲
  2. ✅ 實現 `save_entity(entity: Entity) -> Result<()>` 方法
  3. ✅ 實現 `load_entity(id: u32) -> Result<Entity>` 方法
  4. ✅ 實現 `delete_entity(id: u32) -> Result<()>` 方法
  5. ✅ 實現 `query_entities(filter: Filter) -> Result<Vec<Entity>>` 方法

#### 任務 4.3：帳號管理 ✅
- **說明**：實現帳號的管理與驗證
- **子任務**：
  1. ✅ 實現 `AccountManager` 結構體，管理帳號
  2. ✅ 實現 `create_account(username: &str, password: &str) -> Result<()>` 方法
  3. ✅ 實現 `verify_account(username: &str, password: &str) -> Result<bool>` 方法
  4. ✅ 實現 `get_characters(username: &str) -> Result<Vec<Character>>` 方法
  5. ✅ 實現 `create_character(username: &str, character: Character) -> Result<()>` 方法

#### 任務 4.4：增量存檔系統 ✅
- **說明**：實現實時增量存檔
- **子任務**：
  1. ✅ 實現 `IncrementalSaveManager` 結構體，管理增量存檔
  2. ✅ 實現 `register_entity(entity_id: u32)` 方法，註冊需要存檔的實體
  3. ✅ 實現 `mark_dirty(entity_id: u32)` 方法，標記實體已修改
  4. ✅ 實現 `flush() -> Result<()>` 方法，將修改寫入磁盤
  5. ✅ 實現定時存檔機制，確保數據安全

### 階段五：腳本系統 (Scripting) ✅

#### 任務 5.1：Rhai 引擎整合 ✅
- **說明**：整合 Rhai 腳本引擎
- **子任務**：
  1. ✅ 實現 `ScriptEngine` 結構體，封裝 Rhai 引擎
  2. ✅ 實現 `load_script(path: &Path) -> Result<Script>` 方法
  3. ✅ 實現 `register_function<F>(name: &str, func: F)` 方法
  4. ✅ 實現 `eval(script: &Script, scope: &mut Scope) -> Result<Dynamic>` 方法
  5. ✅ 實現腳本緩存機制，避免重複編譯

#### 任務 5.2：API 綁定 ✅
- **說明**：將遊戲功能暴露給腳本
- **子任務**：
  1. ✅ 實現 `WorldAPI` 模塊，暴露世界操作
  2. ✅ 實現 `EntityAPI` 模塊，暴露實體操作
  3. ✅ 實現 `ItemAPI` 模塊，暴露物品操作
  4. ✅ 實現 `PlayerAPI` 模塊，暴露玩家操作
  5. ✅ 實現 `SystemAPI` 模塊，暴露系統操作

#### 任務 5.3：腳本熱重載 ✅
- **說明**：實現腳本的熱重載
- **子任務**：
  1. ✅ 實現 `ScriptWatcher` 結構體，監視腳本文件變化
  2. ✅ 實現 `watch(directory: &Path) -> Result<()>` 方法
  3. ✅ 實現 `register_reload_handler<F>(handler: F)` 方法
  4. ✅ 實現腳本變更的安全處理
  5. ✅ 實現腳本錯誤的優雅處理

#### 任務 5.4：腳本調試工具 ✅
- **說明**：實現腳本的調試功能
- **子任務**：
  1. ✅ 實現 `ScriptDebugger` 結構體，提供調試功能
  2. ✅ 實現 `set_breakpoint(script: &str, line: u32)` 方法
  3. ✅ 實現 `inspect_variable(name: &str) -> Result<Dynamic>` 方法
  4. ✅ 實現 `continue_execution()` 方法
  5. ✅ 實現 `abort_execution()` 方法

### 階段六：遊戲邏輯 (Game Logic) ✅

#### 任務 6.1：移動系統 ✅
- **說明**：實現實體的移動邏輯
- **子任務**：
  1. ✅ 實現 `MovementManager` 結構體，管理移動請求
  2. ✅ 實現 `request_move(entity_id: u32, direction: Direction) -> Result<()>` 方法
  3. ✅ 實現 `update_position(entity_id: u32, position: Vec3) -> Result<()>` 方法
  4. ✅ 實現碰撞檢測與路徑修正
  5. ✅ 實現移動同步與客戶端預測

#### 任務 6.2：戰鬥系統 ✅
- **說明**：實現戰鬥邏輯
- **子任務**：
  1. ✅ 實現 `CombatManager` 結構體，管理戰鬥
  2. ✅ 實現 `attack(attacker_id: u32, target_id: u32) -> Result<()>` 方法
  3. ✅ 實現 `calculate_damage(attacker_id: u32, target_id: u32) -> Result<u32>` 方法
  4. ✅ 實現 `apply_damage(target_id: u32, damage: u32) -> Result<()>` 方法
  5. ✅ 實現戰鬥特效與動畫同步

#### 任務 6.3：技能系統 ✅
- **說明**：實現技能使用邏輯
- **子任務**：
  1. ✅ 實現 `SkillManager` 結構體，管理技能
  2. ✅實現 `use_skill(entity_id: u32, skill_id: u32, target_id: Option<u32>) -> Result<()>` 方法
  3. ✅ 實現 `calculate_success(entity_id: u32, skill_id: u32) -> Result<bool>` 方法
  4. ✅ 實現 `gain_skill(entity_id: u32, skill_id: u32, amount: f32) -> Result<()>` 方法
  5. ✅ 實現技能冷卻與限制

#### 任務 6.4：物品系統 ✅
- **說明**：實現物品操作邏輯
- **子任務**：
  1. ✅ 實現 `ItemManager` 結構體，管理物品
  2. ✅ 實現 `create_item(template_id: u32, amount: u32) -> Result<u32>` 方法
  3. ✅ 實現 `move_item(item_id: u32, container_id: u32, position: Vec2) -> Result<()>` 方法
  4. ✅ 實現 `use_item(entity_id: u32, item_id: u32) -> Result<()>` 方法
  5. ✅ 實現物品堆疊與分裂

## 開發優先級與時間線

1. **第一階段 (1-2 週)**：
   - 完成基礎設施 (任務 1.1-1.4)
   - 完成網路層基礎部分 (任務 2.1-2.2)

2. **第二階段 (2-3 週)**：
   - 完成網路層剩餘部分 (任務 2.3-2.4)
   - 開始 ECS 核心組件開發 (任務 3.1)

3. **第三階段 (3-4 週)**：
   - 完成 ECS 系統實現 (任務 3.2-3.4)
   - 開始持久化層開發 (任務 4.1)

4. **第四階段 (4-6 週)**：
   - 完成持久化層 (任務 4.2-4.4)
   - 開始腳本系統開發 (任務 5.1)

5. **第五階段 (6-8 週)**：
   - 完成腳本系統 (任務 5.2-5.4)
   - 開始遊戲邏輯開發 (任務 6.1)

6. **第六階段 (8-12 週)**：
   - 完成遊戲邏輯 (任務 6.2-6.4)
   - 系統整合與測試

## 開發建議

1. **模塊化開發**：每個模塊應有明確的邊界和接口，避免耦合。
2. **測試驅動開發**：為每個功能編寫單元測試，確保正確性。
3. **漸進式整合**：定期整合各個模塊，避免後期整合困難。
4. **性能優先**：在設計階段就考慮性能問題，避免後期重構。
5. **文檔同步**：及時更新文檔，確保團隊成員理解系統。

## 技術挑戰與解決方案

1. **挑戰**：UO 協議的複雜性
   - **解決方案**：參考 ServUO 和 ClassicUO 的實現，逐步完善協議支持。

2. **挑戰**：ECS 系統的設計
   - **解決方案**：使用 Bevy ECS 的最佳實踐，合理劃分組件和系統。

3. **挑戰**：資源載入的效率
   - **解決方案**：使用 memmap2 進行零拷貝載入，按需解壓。

4. **挑戰**：持久化的一致性
   - **解決方案**：使用 Sled 的事務功能，確保數據一致性。

5. **挑戰**：腳本系統的安全性
   - **解決方案**：限制腳本的權限，提供安全的 API。

## 結論

Ardor-UO 服務器重構是一個複雜但有價值的專案，通過使用 Rust 語言和現代化的技術棧，可以實現高性能、安全可靠的遊戲服務器。本文檔提供了詳細的開發計劃，將任務拆分為最小粒度，便於逐步實現。通過遵循這個計劃，可以有序地完成整個專案的開發。
