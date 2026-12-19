//! 生態刷怪器（Spawner）系統（對齊任務 `T-01-18`、`T-01-19`）
//!
//! [`SpawnerComponent`] 描述一個生態刷怪點：生成條目（怪物／NPC 或資源點實體）、
//! 同時存活上限（`max_count`）、隨機出生半徑（`home_range`）與重生延遲區間
//! （`min_delay_s`..`max_delay_s`）。
//! [`spawner_tick_system`]（底層 [`spawner_tick_at`]）於主排程低頻執行：
//! 1. 清理已死亡／已被刪除／資源耗盡的生成實體（`SpawnedNpc` 標記缺失、血量歸零、
//!    `SpawnedResourceNode` 對應 `Item.amount == 0` 或實體不存在），並為空出槽位啟動重生冷卻計時器；
//! 2. 嚴格追蹤當前存活實體數量（[`SpawnerComponent::live_count`]），達 `max_count` 上限時停止生成；
//!    僅於冷卻期滿（`respawn_at <= now`）後補齊缺額，並依 [`MapRegistry`] 驗證目標地圖邊界與
//!    [`AssetManager::try_resolve_spawn_z`] 解析可通行落地 Z，註冊 [`SpawnedEntityLink`] 與 [`NetworkSerial`]。
//!
//! ## `[待確認規格]` 項目清單
//! - **最小／最大重生時間（Min/Max Respawn Delay）**：目前預設 `DEFAULT_MIN_DELAY_S = 60` 秒、
//!   `DEFAULT_MAX_DELAY_S = 120` 秒，並支援設定檔 `min_delay_s`／`max_delay_s` 覆寫；
//!   各怪物群組與資源點實際應套用之標準重生時間區間尚未定案。
//! - **配置格式（Config Format）**：目前沿用 `data/world/<facet>/{npcs,monsters,animals}.toml` 之 `[[spawners]]` TOML 格式並擴充
//!   `kind = "creature" | "resource_node"`、`item_id`、`amount`、`resource_kind` 欄位；
//!   是否需支援 XML／JSON 或與 ServUO `[XmlSpawner]` 格式互通尚未定案。
//! - **可生成座標驗證（Spawnable Coordinate Validation）**：目前結合 [`MapRegistry`]（`T-01-01`）
//!   邊界檢查與 `AssetManager::try_resolve_spawn_z` + `is_spawn_tile_clear` 排除 `WALL`／`IMPASSABLE`；
//!   是否需額外排除房屋多邊形（Multi）、安全區或 `MapDefinition::playable_bounds` 尚未定案。
//! - **初始載入來源（Initial Load Source）**：目前由啟動期呼叫 [`load_spawn_definitions`] 讀取
//!   `data/world/<facet>/{npcs,monsters,animals}.toml`；熱重載策略與資源點獨立設定檔路徑尚未定案。
//!
//! 架構邊界：本模組僅操作 ECS 世界與既有資源（`SharedAssetManager`／`EntityMappingManager`／`MapRegistry`），
//! 不直接碰觸 Socket 或執行阻塞式 I/O（設定檔載入僅限啟動期呼叫）。

use bevy_ecs::prelude::*;
use glam::Vec3;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

use crate::core::asset_manager::{
    AssetManager, MAX_PREFERRED_SPAWN_Z_DRIFT, MoveBody, PLAYER_HEIGHT, SharedAssetManager,
    tile_flags,
};
use crate::core::ecs::components::{
    Item, Mobile, NetworkSync, Player, Tag, Transform,
};
use crate::core::ecs::systems::combat::{CombatState, CombatStats, Combatant};
use crate::core::ecs::systems::followers::PetAiState;
use crate::core::ecs::systems::guards::GuardEntity;
use crate::core::ecs::systems::healer::HealerComponent;
use crate::core::ecs::systems::housing::HouseBlockers;
use crate::core::ecs::systems::monster_ai::{
    MonsterAiConfig, MonsterAiState, is_magic_monster_name_fallback,
};
use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::ship::ShipBlockers;
use crate::core::ecs::systems::skill::skill_learning::{SkillTrainer, TRAIN_SKILL_CAP};
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::stable::StablemasterComponent;
use crate::core::ecs::systems::vendor::{
    VendorPreset, VendorPresetHint, can_mount_vendor_inventory, ensure_vendor_inventory_with_preset,
    ensure_vendor_shop_containers, is_guard_npc_name, is_humanoid_body_type, preset_from_alias,
};
use crate::core::ecs::systems::world_objects::DoorBlockers;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{
    Banker, ItemLocation, PlayerEquipment, despawn_player_equipment, layer,
};
use crate::core::map::{MapFacet, MapRegistry};
use crate::core::network_bridge::UoAppearance;
use crate::core::region::MapFacet as RegionMapFacet;
use crate::core::spatial::system::SpatialIndex;

/// 設定檔缺少欄位時的預設同時存活上限
const DEFAULT_MAX_COUNT: usize = 1;
/// 設定檔缺少欄位時的預設隨機出生半徑（格）
const DEFAULT_HOME_RANGE: u16 = 8;
/// 設定檔缺少欄位時的預設最短重生延遲（秒）
const DEFAULT_MIN_DELAY_S: u64 = 60;
/// 設定檔缺少欄位時的預設最長重生延遲（秒）
const DEFAULT_MAX_DELAY_S: u64 = 120;

/// 單一 NPC 生成裝備定義
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnEquipmentEntry {
    /// UO 物品圖形 ID
    pub item_id: u16,
    /// 穿戴圖層（對應 `crate::core::item_network::layer`）
    pub layer: u8,
    /// 染色（0 表示不額外染色）
    #[serde(default)]
    pub hue: u16,
}

/// 生物棲地與可通行表面類型（對應 ServUO `CanSwim` / `CantWalk` 語意）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CreatureHabitat {
    /// 僅陸地（預設：`CanSwim = false, CantWalk = false`）
    #[default]
    LandOnly,
    /// 純水生（`CanSwim = true, CantWalk = true`，如海蛇、海豚、Kraken）
    WaterOnly,
    /// 水陸兩棲（`CanSwim = true, CantWalk = false`，如水元素、海象、鱷魚）
    Amphibious,
}

impl CreatureHabitat {
    /// 是否允許於水域生成與游動
    #[inline]
    pub const fn can_swim(self) -> bool {
        matches!(self, Self::WaterOnly | Self::Amphibious)
    }

    /// 是否允許於陸地生成與行走
    #[inline]
    pub const fn can_walk(self) -> bool {
        matches!(self, Self::LandOnly | Self::Amphibious)
    }
}

/// 依真實生物資料（NPC 機能角色、`SkillSet`、UO `body_id` 模板）判定是否具備施法能力；
/// 僅在模板資料無法明確歸類（例如通用占位 `body_id` 或無角色標記的人形）時，才退回名稱啟發式 fallback。
pub(crate) fn classify_creature_spell_caster(
    world: &World,
    entity: Entity,
    body_id: u16,
    name: &str,
    spawn_id: &str,
    is_service_npc: bool,
) -> bool {
    // 1. 城鎮機能 NPC（守衛／銀行員／治療師／馴獸師／訓練師／商店）非施法怪。
    if is_service_npc
        || world.get::<GuardEntity>(entity).is_some()
        || world.get::<Banker>(entity).is_some()
        || world.get::<HealerComponent>(entity).is_some()
        || world.get::<StablemasterComponent>(entity).is_some()
        || world.get::<SkillTrainer>(entity).is_some()
        || world.get::<FunctionalNpc>(entity).is_some()
    {
        return false;
    }

    // 2. 真實技能資料優先：已掛載 Magery / Necromancy 者為施法者。
    if let Some(skills) = world.get::<SkillSet>(entity)
        && (skills.get_skill_value(SkillId::Magery) > 0.0
            || skills.get_skill_value(SkillId::Necromancy) > 0.0)
    {
        return true;
    }

    // 3. 真實 UO Body ID 生物模板對照（對齊 champion_spawn / treasure_hunt 與 ServUO BaseCreature）。
    //    9=Daemon, 12/49/59/60/61/106/172/180=Dragon/Wyrm/Drake, 13..=16=Elementals,
    //    22=Gazer/ElderGazer, 24/78/79=Lich/AncientLich/LichLord, 26=Spectre/Wraith,
    //    40=Balron, 47=Reaper, 58/128=Wisp/Pixie, 74=Imp, 75/149=Succubus, 131=Efreet
    if matches!(
        body_id,
        9 | 12..=16 | 22 | 24 | 26 | 40 | 47 | 49 | 58..=61 | 74 | 75 | 78 | 79 | 106 | 128
            | 131 | 149 | 172 | 180
    ) {
        return true;
    }

    // 4. 名稱啟發式 fallback：僅在生物資料缺失（如通用占位 body_id=50 或未帶職能標記之人形成員）時使用。
    is_magic_monster_name_fallback(name) || is_magic_monster_name_fallback(spawn_id)
}

/// 依 UO `body_id` 與顯示名稱分類生物棲地（支援純水生／水陸兩棲／陸生）
pub fn classify_creature_habitat(body_id: u16, name: &str) -> CreatureHabitat {
    // 已知純水生 UO Body ID：150=海蛇（SeaSerpent/DeepSeaSerpent）、151=海豚（Dolphin）、77=巨型章魚（Kraken）
    if matches!(body_id, 77 | 150 | 151) {
        return CreatureHabitat::WaterOnly;
    }
    // 已知水陸兩棲 UO Body ID：16=水元素（WaterElemental）、202=鱷魚（Alligator）、221=海象（Walrus）
    if matches!(body_id, 16 | 202 | 221) {
        return CreatureHabitat::Amphibious;
    }

    let trimmed = name.trim();
    if trimmed.is_empty() {
        return CreatureHabitat::LandOnly;
    }
    if matches!(trimmed, "海蛇" | "深海海蛇" | "海豚" | "巨型章魚" | "海怪") {
        return CreatureHabitat::WaterOnly;
    }
    if matches!(trimmed, "水元素" | "海象" | "鱷魚") {
        return CreatureHabitat::Amphibious;
    }

    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "seaserpent"
            | "deepseaserpent"
            | "sea serpent"
            | "deep sea serpent"
            | "dolphin"
            | "kraken"
            | "leviathan"
    ) {
        return CreatureHabitat::WaterOnly;
    }
    if matches!(
        lower.as_str(),
        "waterelemental" | "water elemental" | "walrus" | "alligator"
    ) {
        return CreatureHabitat::Amphibious;
    }

    CreatureHabitat::LandOnly
}

/// 依 UO `body_id` 與顯示名稱判定生物體型（身高與步高上限）。
///
/// 僅縮小小型動物（老鼠、鳥類、貓犬兔雞等小型獸）；未命中者維持標準人形
/// [`MoveBody::PLAYER`]，確保既有生物與玩家行為不變。
pub fn classify_creature_body(body_id: u16, name: &str) -> MoveBody {
    // 已知小型 UO Body ID：6=鳥、39=蝙蝠怪、201=貓、205=兔、208=雞、217=犬、238=鼠
    if matches!(body_id, 6 | 39 | 201 | 205 | 208 | 217 | 238) {
        return MoveBody::SMALL_ANIMAL;
    }

    let trimmed = name.trim();
    if trimmed.is_empty() {
        return MoveBody::PLAYER;
    }
    if matches!(
        trimmed,
        "老鼠" | "大鼠" | "鳥" | "小鳥" | "雞" | "兔" | "兔子" | "貓" | "狗" | "蝙蝠怪"
    ) {
        return MoveBody::SMALL_ANIMAL;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "rat"
            | "sewer rat"
            | "giant rat"
            | "bird"
            | "chicken"
            | "rabbit"
            | "hare"
            | "cat"
            | "dog"
            | "mongbat"
    ) {
        return MoveBody::SMALL_ANIMAL;
    }

    MoveBody::PLAYER
}

/// 單一生成條目類型：怪物／NPC 或資源點實體
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnEntityKind {
    /// 怪物或 NPC（使用 `body_id` 生成 `Mobile`）
    #[default]
    Creature,
    /// 資源點實體（使用 `item_id` 生成非可移動 `Item` 節點）
    ResourceNode,
}

fn default_resource_amount() -> u16 {
    1
}

/// 單一生成條目：支援怪物／NPC（`Creature`）或資源點實體（`ResourceNode`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnEntry {
    /// 生成實體類型（預設為 `Creature`，向後相容既有設定檔）
    #[serde(default)]
    pub kind: SpawnEntityKind,
    /// UO 身體圖形 ID（`Creature` 專用）
    #[serde(default)]
    pub body_id: u16,
    /// UO 物品圖形 ID（`ResourceNode` 專用）
    #[serde(default)]
    pub item_id: u16,
    /// 顯示名稱
    pub name: String,
    /// 染色（0 表示不額外染色）
    #[serde(default)]
    pub hue: u16,
    /// 資源點預設數量（`ResourceNode` 專用，預設 1）
    #[serde(default = "default_resource_amount")]
    pub amount: u16,
    /// `[待確認規格]`：資源點細分類別標籤（如 `"ore"` / `"wood"` / `"herb"`）
    #[serde(default)]
    pub resource_kind: Option<String>,
    /// 自訂裝備清單（`Creature` 專用，空時若為人類 NPC 會自動補齊預設服飾）
    #[serde(default)]
    pub equipment: Vec<SpawnEquipmentEntry>,
}

impl Default for SpawnEntry {
    fn default() -> Self {
        Self {
            kind: SpawnEntityKind::Creature,
            body_id: 0,
            item_id: 0,
            name: String::new(),
            hue: 0,
            amount: default_resource_amount(),
            resource_kind: None,
            equipment: Vec::new(),
        }
    }
}

impl SpawnEntry {
    /// 建立怪物／NPC 生成條目
    pub fn creature(body_id: u16, name: impl Into<String>) -> Self {
        Self {
            kind: SpawnEntityKind::Creature,
            body_id,
            name: name.into(),
            ..Self::default()
        }
    }

    /// 建立資源點生成條目
    pub fn resource_node(
        item_id: u16,
        name: impl Into<String>,
        amount: u16,
        resource_kind: Option<String>,
    ) -> Self {
        Self {
            kind: SpawnEntityKind::ResourceNode,
            item_id,
            name: name.into(),
            amount: amount.max(1),
            resource_kind,
            ..Self::default()
        }
    }
}

/// 刷怪器內單一存活槽位：`entity` 為 `None` 表示等待重生（`respawn_at` 期滿後補點）
#[derive(Debug, Clone)]
pub struct ActiveSpawn {
    /// 生成實體（死亡／刪除後清空並排程重生）
    pub entity: Option<Entity>,
    /// 下次允許生成的時刻
    pub respawn_at: Instant,
}

/// 生態刷怪器組件（掛在不可見的邏輯錨點實體上，僅具 `Transform`）
#[derive(Component, Debug, Clone)]
pub struct SpawnerComponent {
    /// 刷怪點唯一識別碼（對應設定檔 `spawn_id`）
    pub spawn_id: String,
    /// 生成條目清單（每次隨機挑選一條）
    pub entries: Vec<SpawnEntry>,
    /// 同時存活上限；達上限停止生成
    pub max_count: usize,
    /// 隨機出生半徑（格，以刷怪點中心為基準）
    pub home_range: u16,
    /// 最短重生延遲（秒）
    pub min_delay_s: u64,
    /// 最長重生延遲（秒）
    pub max_delay_s: u64,
    /// 目前存活／等待重生的槽位清單
    pub active_entities: Vec<ActiveSpawn>,
}

/// 生成的 NPC 標記：記錄來源刷怪點，供死亡偵測與後續 AI 系統辨識
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SpawnedNpc {
    /// 來源刷怪點識別碼
    pub spawn_id: String,
}

/// 生成的資源點標記：記錄來源刷怪點與資源類別
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SpawnedResourceNode {
    /// 來源刷怪點識別碼
    pub spawn_id: String,
    /// `[待確認規格]`：資源點類別標籤
    pub resource_kind: Option<String>,
}

/// 刷怪器與生成實體之間的通用關聯組件（怪物與資源點皆掛載）
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SpawnedEntityLink {
    /// 來源刷怪點識別碼
    pub spawn_id: String,
    /// 所屬刷怪器 ECS 實體
    pub spawner_entity: Entity,
}

impl SpawnerComponent {
    /// 建立刷怪器組件：依 `max_count` 建立初始槽位（首次 Tick 立即填滿）
    ///
    /// 邊界防禦：`entries` 為空時記錄警告（系統將不生成任何實體）；
    /// `min_delay_s > max_delay_s` 時自動互換，確保延遲區間有效。
    pub fn new(
        spawn_id: impl Into<String>,
        entries: Vec<SpawnEntry>,
        max_count: usize,
        home_range: u16,
        min_delay_s: u64,
        max_delay_s: u64,
    ) -> Self {
        let spawn_id = spawn_id.into();
        if entries.is_empty() {
            warn!("刷怪點 {} 未定義任何生成條目，系統將不生成實體", spawn_id);
        }
        let (min_delay_s, max_delay_s) = if min_delay_s <= max_delay_s {
            (min_delay_s, max_delay_s)
        } else {
            (max_delay_s, min_delay_s)
        };
        let now = Instant::now();
        let active_entities = (0..max_count)
            .map(|_| ActiveSpawn {
                entity: None,
                respawn_at: now,
            })
            .collect();
        Self {
            spawn_id,
            entries,
            max_count,
            home_range,
            min_delay_s,
            max_delay_s,
            active_entities,
        }
    }

    /// 目前存活中的生成實體數
    pub fn live_count(&self) -> usize {
        self.active_entities
            .iter()
            .filter(|slot| slot.entity.is_some())
            .count()
    }

    /// 是否已達同時存活上限（運行期以 `max_count` 為權威容量）
    pub fn at_capacity(&self) -> bool {
        self.live_count() >= self.max_count
    }

    /// 尚待補齊或冷卻中的缺額數量
    pub fn pending_respawn_count(&self) -> usize {
        self.max_count.saturating_sub(self.live_count())
    }

    /// 所有等待重生槽位中最早的冷卻期滿時刻（若無空槽位則回傳 `None`）
    pub fn next_respawn_at(&self) -> Option<Instant> {
        self.active_entities
            .iter()
            .filter(|slot| slot.entity.is_none())
            .map(|slot| slot.respawn_at)
            .min()
    }

    /// 確保槽位清單與 `max_count` 一致，避免外部調整上限後缺槽或超生
    pub(crate) fn sync_slot_capacity(&mut self, now: Instant) {
        if self.active_entities.len() < self.max_count {
            let missing = self.max_count - self.active_entities.len();
            self.active_entities
                .extend((0..missing).map(|_| ActiveSpawn {
                    entity: None,
                    respawn_at: now,
                }));
        } else if self.active_entities.len() > self.max_count {
            let mut excess = self.active_entities.len() - self.max_count;
            self.active_entities.retain(|slot| {
                if excess > 0 && slot.entity.is_none() {
                    excess -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }
}

/// 設定檔中的單一刷怪點定義
#[derive(Debug, Clone, Deserialize)]
pub struct SpawnDefinition {
    /// 刷怪點唯一識別碼
    pub spawn_id: String,
    /// 地圖編號（0 = Felucca 主地圖）
    #[serde(default = "default_map_id")]
    pub map_id: u8,
    /// 刷怪中心 X 座標
    pub x: u16,
    /// 刷怪中心 Y 座標
    pub y: u16,
    /// 基準 Z 高度（實際落地 Z 由 `resolve_spawn_z` 解析）
    #[serde(default)]
    pub z: i8,
    /// 生成條目清單（缺失時視為空，後續會記入 issues 並略過）
    #[serde(default)]
    pub entries: Vec<SpawnEntry>,
    /// 同時存活上限（預設 1）
    #[serde(default = "default_max_count")]
    pub max_count: usize,
    /// 隨機出生半徑（格，預設 8）
    #[serde(default = "default_home_range")]
    pub home_range: u16,
    /// 最短重生延遲秒數（預設 60）
    #[serde(default = "default_min_delay_s")]
    pub min_delay_s: u64,
    /// 最長重生延遲秒數（預設 120）
    #[serde(default = "default_max_delay_s")]
    pub max_delay_s: u64,
    /// 是否啟用此刷怪點（預設 `true`，設為 `false` 時安全略過）
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_max_count() -> usize {
    DEFAULT_MAX_COUNT
}

fn default_home_range() -> u16 {
    DEFAULT_HOME_RANGE
}

fn default_min_delay_s() -> u64 {
    DEFAULT_MIN_DELAY_S
}

fn default_max_delay_s() -> u64 {
    DEFAULT_MAX_DELAY_S
}

fn default_map_id() -> u8 {
    0
}

fn default_enabled() -> bool {
    true
}

/// 反序列化用內部條目（區分未填 `map_id` 與顯式跨大陸誤填）
#[derive(Debug, Clone, Deserialize)]
struct RawSpawnDefinition {
    pub spawn_id: String,
    #[serde(default)]
    pub map_id: Option<u8>,
    pub x: u16,
    pub y: u16,
    #[serde(default)]
    pub z: i8,
    #[serde(default)]
    pub entries: Vec<SpawnEntry>,
    #[serde(default = "default_max_count")]
    pub max_count: usize,
    #[serde(default = "default_home_range")]
    pub home_range: u16,
    #[serde(default = "default_min_delay_s")]
    pub min_delay_s: u64,
    #[serde(default = "default_max_delay_s")]
    pub max_delay_s: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// 設定檔根結構
#[derive(Debug, Default, Deserialize)]
struct SpawnConfigFile {
    /// 檔案層級啟用開關（預設 `true`，設為 `false` 時略過整份設定檔）
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    spawners: Vec<RawSpawnDefinition>,
}

/// 設定檔解析結果：有效的刷怪點定義與逐條問題說明（含行為序）
#[derive(Debug, Default)]
pub struct SpawnParseOutcome {
    /// 通過邊界檢定的定義
    pub definitions: Vec<SpawnDefinition>,
    /// 被略過條目的問題描述
    pub issues: Vec<String>,
    /// 是否因檔案層級 `enabled = false` 而整份停用
    pub file_disabled: bool,
    /// 因單筆 `enabled = false` 而停用的條目數
    pub disabled_entries: usize,
}

/// 解析生態刷怪點設定檔內容（TOML）
///
/// 結構性錯誤（TOML 語法）回傳 `Err`；單一刷怪點的邊界問題
/// （缺 `spawn_id`、無 `entries`、`max_count == 0`、無效 `map_id` 或座標越界、
/// 重複識別碼）記入 `issues` 並安全略過，不影響其餘條目。
pub fn parse_spawn_config(content: &str) -> Result<SpawnParseOutcome, String> {
    parse_spawn_config_for_facet(content, None)
}

/// 解析指定大陸之刷怪點設定檔內容（TOML）
///
/// 當 `expected_map_id` 為 `Some(expected)` 時：
/// - 條目未填 `map_id` 會自動套用 `expected`。
/// - 條目顯式填寫與 `expected` 不同的 `map_id` 會記入 `issues` 並安全略過，防止跨大陸誤植。
pub fn parse_spawn_config_for_facet(
    content: &str,
    expected_map_id: Option<u8>,
) -> Result<SpawnParseOutcome, String> {
    let file: SpawnConfigFile =
        toml::from_str(content).map_err(|error| format!("生態刷怪設定 TOML 解析失敗: {error}"))?;

    if !file.enabled {
        return Ok(SpawnParseOutcome {
            file_disabled: true,
            ..SpawnParseOutcome::default()
        });
    }

    let registry = MapRegistry::new();
    let mut outcome = SpawnParseOutcome::default();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for (index, raw) in file.spawners.into_iter().enumerate() {
        let trimmed_id = raw.spawn_id.trim();
        let label = if trimmed_id.is_empty() {
            format!("刷怪點 #{}", index + 1)
        } else {
            format!("刷怪點 '{trimmed_id}'")
        };
        if !raw.enabled {
            outcome.disabled_entries += 1;
            debug!("{label} 已設為 enabled = false，安全略過");
            continue;
        }
        if raw.spawn_id.trim().is_empty() {
            outcome
                .issues
                .push(format!("{label} 缺少 spawn_id，已略過"));
            continue;
        }
        let resolved_map_id = match (raw.map_id, expected_map_id) {
            (Some(actual), Some(expected)) if actual != expected => {
                outcome.issues.push(format!(
                    "{label} 地圖與所屬大陸不符（預期 map_id={expected}，實際 map_id={actual}），已略過"
                ));
                continue;
            }
            (Some(actual), _) => actual,
            (None, Some(expected)) => expected,
            (None, None) => default_map_id(),
        };
        if raw.entries.is_empty() {
            outcome
                .issues
                .push(format!("{label} 未定義任何 entries，已略過"));
            continue;
        }
        if raw.max_count == 0 {
            outcome
                .issues
                .push(format!("{label} max_count 為 0（無意義），已略過"));
            continue;
        }
        if let Err(err) =
            registry.validate_coord_by_index(resolved_map_id, i32::from(raw.x), i32::from(raw.y))
        {
            outcome
                .issues
                .push(format!("{label} 地圖或中心座標無效（{err}），已略過"));
            continue;
        }
        if !seen_ids.insert(raw.spawn_id.clone()) {
            outcome.issues.push(format!("{label} 識別碼重複，已略過"));
            continue;
        }
        outcome.definitions.push(SpawnDefinition {
            spawn_id: raw.spawn_id,
            map_id: resolved_map_id,
            x: raw.x,
            y: raw.y,
            z: raw.z,
            entries: raw.entries,
            max_count: raw.max_count,
            home_range: raw.home_range,
            min_delay_s: raw.min_delay_s,
            max_delay_s: raw.max_delay_s,
            enabled: raw.enabled,
        });
    }
    Ok(outcome)
}

/// 從檔案載入生態刷怪點定義（僅限啟動期呼叫，內含同步檔案讀取）
pub fn load_spawn_definitions(path: &Path) -> Result<SpawnParseOutcome, String> {
    load_spawn_definitions_for_facet(path, None)
}

/// 從檔案載入指定大陸之刷怪點定義（僅限啟動期呼叫，內含同步檔案讀取）
pub fn load_spawn_definitions_for_facet(
    path: &Path,
    expected_map_id: Option<u8>,
) -> Result<SpawnParseOutcome, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("讀取生態刷怪設定檔 {} 失敗: {error}", path.display()))?;
    parse_spawn_config_for_facet(&content, expected_map_id)
}

/// 依定義生成刷怪點實體（冪等：同 `spawn_id` 已存在則略過），回傳實際生成數量
pub fn apply_spawn_definitions(world: &mut World, definitions: &[SpawnDefinition]) -> usize {
    let existing: HashSet<String> = {
        let mut query = world.query::<&SpawnerComponent>();
        query
            .iter(world)
            .map(|component| component.spawn_id.clone())
            .collect()
    };

    let registry = MapRegistry::new();
    let mut applied = 0usize;
    for definition in definitions {
        if existing.contains(&definition.spawn_id) {
            debug!("刷怪點 {} 已存在，略過重複載入", definition.spawn_id);
            continue;
        }
        if definition.entries.is_empty() || definition.max_count == 0 {
            warn!(
                "刷怪點 {} 設定不完整（entries={}，max_count={}），略過",
                definition.spawn_id,
                definition.entries.len(),
                definition.max_count
            );
            continue;
        }
        if let Err(err) = registry.validate_coord_by_index(
            definition.map_id,
            i32::from(definition.x),
            i32::from(definition.y),
        ) {
            warn!(
                "刷怪點 {} 地圖或中心座標無效（{}），略過",
                definition.spawn_id, err
            );
            continue;
        }
        world.spawn((
            Transform::new(
                Vec3::new(
                    f32::from(definition.x),
                    f32::from(definition.y),
                    f32::from(definition.z),
                ),
                definition.map_id,
                0,
            ),
            SpawnerComponent::new(
                definition.spawn_id.clone(),
                definition.entries.clone(),
                definition.max_count,
                definition.home_range,
                definition.min_delay_s,
                definition.max_delay_s,
            ),
        ));
        applied += 1;
        debug!(
            "刷怪點 {} 已建立（map={}，中心 {},{}，上限 {}）",
            definition.spawn_id,
            definition.map_id,
            definition.x,
            definition.y,
            definition.max_count
        );
    }
    applied
}

/// 強制重生單一刷怪點的執行摘要（供 Web 管理後台「一鍵重生」回報）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnerRespawnReport {
    /// 本次被排程立即重生的空槽位數量
    pub scheduled: usize,
    /// 執行後仍存活中的生成實體數
    pub live_count: usize,
    /// 刷怪點同時存活上限
    pub max_count: usize,
}

/// 生態刷怪器系統：清理已死亡／被刪除的生成實體，並於延遲期滿後在半徑內隨機重生
/// 主排程單一 Tick 最多新生成的生物／資源點數量（防止開服全量 7,500+ 刷怪點於首幀同時生成阻塞網路與主迴圈）
pub const DEFAULT_MAX_SPAWNS_PER_TICK: usize = 64;
/// 主排程刷怪器大量刷怪點掃描最小間隔（刷怪延遲皆為秒級，避免 50Hz 主迴圈每 20ms 重複掃描數千個刷怪點）
const SPAWNER_TICK_INTERVAL: Duration = Duration::from_secs(1);
/// 單次主排程刷怪器執行時間上限（防止冷快取跨大陸生成拉長主更新耗時）
const SPAWNER_TICK_TIME_BUDGET: Duration = Duration::from_millis(20);

#[derive(Resource, Default, Debug)]
struct SpawnerTickThrottle {
    last_run: Option<Instant>,
    large_world: bool,
}

/// 生態刷怪器主系統（於大型世界套用每秒節流與單幀生成／時間預算，將開服大量生成平攤至多個週期）
pub fn spawner_tick_system(world: &mut World) {
    let now = Instant::now();
    // 已進入大型世界節流模式時 O(1) 檢查間隔，避免每幀掃描數千個 SpawnerComponent
    if let Some(throttle) = world.get_resource::<SpawnerTickThrottle>()
        && throttle.large_world
        && throttle
            .last_run
            .is_some_and(|prev| now.saturating_duration_since(prev) < SPAWNER_TICK_INTERVAL)
    {
        return;
    }

    let spawner_count = world.query::<&SpawnerComponent>().iter(world).count();
    let is_large_world = spawner_count > DEFAULT_MAX_SPAWNS_PER_TICK;
    if is_large_world {
        world.insert_resource(SpawnerTickThrottle {
            last_run: Some(now),
            large_world: true,
        });
        spawner_tick_budgeted_at_with_deadline(
            world,
            now,
            DEFAULT_MAX_SPAWNS_PER_TICK,
            Some(now + SPAWNER_TICK_TIME_BUDGET),
        );
    } else {
        spawner_tick_budgeted_at(world, now, DEFAULT_MAX_SPAWNS_PER_TICK);
    }
}

/// 依 `spawn_id` 強制重置重生計時並立即補點（Web 管理後台維運用）
///
/// 僅在同步 ECS Tick 內呼叫；找不到指定刷怪點時回傳 `None`。此函式不會
/// 觸碰其他刷怪點，避免管理操作意外加速無關生態的重生節奏。
pub fn force_respawn_spawner(world: &mut World, spawn_id: &str) -> Option<SpawnerRespawnReport> {
    let target = {
        let mut query = world.query::<(Entity, &SpawnerComponent)>();
        query
            .iter(world)
            .find(|(_, component)| component.spawn_id == spawn_id)
            .map(|(entity, component)| (entity, component.clone()))
    };

    let (spawner_entity, mut component) = target?;
    let now = Instant::now();
    component.sync_slot_capacity(now);
    cleanup_spawner_slots(world, &mut component, now);

    let mut scheduled = 0usize;
    for slot in component.active_entities.iter_mut() {
        if slot.entity.is_none() {
            slot.respawn_at = now;
            scheduled += 1;
        }
    }

    spawn_due_slots(world, spawner_entity, &mut component, now);
    let existing_entities: Vec<Entity> = component
        .active_entities
        .iter()
        .filter_map(|slot| slot.entity)
        .collect();
    for entity in existing_entities {
        ensure_spawner_vendor_inventory(world, Some(&component), entity);
    }
    let live_count = component.live_count();
    let max_count = component.max_count;

    if let Some(mut stored) = world.get_mut::<SpawnerComponent>(spawner_entity) {
        *stored = component;
    }

    Some(SpawnerRespawnReport {
        scheduled,
        live_count,
        max_count,
    })
}

/// 指定時刻執行生態刷怪器更新（無單幀上限，供確定性單元測試使用）
pub fn spawner_tick_at(world: &mut World, now: Instant) {
    spawner_tick_budgeted_at(world, now, usize::MAX);
}

/// 指定時刻執行生態刷怪器更新，限制單次最多新生成 `max_spawns` 個實體（平滑分攤首幀生成負載）
pub fn spawner_tick_budgeted_at(world: &mut World, now: Instant, max_spawns: usize) {
    spawner_tick_budgeted_at_with_deadline(world, now, max_spawns, None);
}

fn spawner_tick_budgeted_at_with_deadline(
    world: &mut World,
    now: Instant,
    max_spawns: usize,
    deadline: Option<Instant>,
) {
    // 先輕量掃描出需要「調整槽位容量／清理死亡實體／到期生成」的刷怪點實體，
    // 避免每 Tick 針對數千個健康刷怪點進行全量 Clone 與回寫。
    let mut work_entities: Vec<Entity> = Vec::new();
    let mut planned_spawns = 0usize;
    {
        let mut query = world.query::<(Entity, &SpawnerComponent, Option<&Transform>)>();
        for (entity, component, transform) in query.iter(world) {
            if let Some(tf) = transform
                && world
                    .get_resource::<crate::core::ecs::systems::zone_lifecycle::ZoneLifecycleManager>()
                    .is_some_and(|mgr| {
                        mgr.is_chunk_suppressed(tf.map_id, tf.position.x, tf.position.y)
                    })
            {
                continue;
            }
            let needs_shrink = component.active_entities.len() > component.max_count;
            let has_vacant_active = component
                .active_entities
                .iter()
                .filter_map(|slot| slot.entity)
                .any(|spawned_entity| {
                    spawn_slot_vacant(world, spawned_entity, &component.spawn_id)
                });
            let due_empty_slots = if planned_spawns < max_spawns && !component.at_capacity() {
                component
                    .active_entities
                    .iter()
                    .filter(|slot| slot.entity.is_none() && slot.respawn_at <= now)
                    .count()
                    .saturating_add(
                        component
                            .max_count
                            .saturating_sub(component.active_entities.len()),
                    )
            } else {
                0
            };

            if needs_shrink || has_vacant_active || due_empty_slots > 0 {
                work_entities.push(entity);
                planned_spawns = planned_spawns.saturating_add(due_empty_slots);
            }
        }
    }

    let mut remaining_budget = max_spawns;
    for spawner_entity in work_entities {
        if let Some(limit) = deadline
            && Instant::now() >= limit
        {
            break;
        }
        let Some(mut component) = world.get::<SpawnerComponent>(spawner_entity).cloned() else {
            continue;
        };
        component.sync_slot_capacity(now);
        cleanup_spawner_slots(world, &mut component, now);
        if remaining_budget > 0 {
            let spawned = spawn_due_slots_with_budget(
                world,
                spawner_entity,
                &mut component,
                now,
                remaining_budget,
            );
            remaining_budget = remaining_budget.saturating_sub(spawned);
        }

        if let Some(mut target) = world.get_mut::<SpawnerComponent>(spawner_entity) {
            *target = component;
        }
    }
}

/// 將槽位中已死亡或已被刪除的實體清空，並排定隨機重生時刻
fn cleanup_spawner_slots(world: &mut World, component: &mut SpawnerComponent, now: Instant) {
    let mut rng = rand::thread_rng();
    for index in 0..component.active_entities.len() {
        let Some(entity) = component.active_entities[index].entity else {
            continue;
        };
        if !spawn_slot_vacant(world, entity, &component.spawn_id) {
            continue;
        }
        debug!(
            "刷怪點 {} 的實體 {:?} 已死亡或移除，排程重生",
            component.spawn_id, entity
        );
        let respawn_at = now + random_spawn_delay(component, &mut rng);
        let slot = &mut component.active_entities[index];
        slot.entity = None;
        slot.respawn_at = respawn_at;
        // 清理 NPC 身上配發的裝備實體、通知視野內玩家移除生物並註銷網路序列號映射，避免實體與幽靈殘留
        if world.entities().contains(entity) {
            despawn_player_equipment(world, entity);
        }
        let removed_serial =
            world
                .get_resource_mut::<EntityMappingManager>()
                .and_then(|mut mapping| {
                    let serial = mapping.get_serial(entity);
                    if mapping.has_entity(entity) {
                        mapping.unregister_entity(entity);
                    }
                    serial
                });
        if let Some(serial) = removed_serial
            && let Some(mut bridge) =
                world.get_resource_mut::<crate::core::network_bridge::EcsNetworkBridge>()
        {
            let session_ids = bridge.in_world_session_ids();
            for sid in session_ids {
                let had_visible = bridge
                    .session_entry_mut(sid)
                    .is_some_and(|entry| entry.visible_mobiles.remove(&serial));
                if had_visible {
                    let _ = bridge.send_event(
                        sid,
                        crate::core::network_bridge::EcsToNetEvent::SendPacket(
                            crate::network::codec::UoPacket::DeleteObject { serial },
                        ),
                    );
                }
            }
        }
        // 移除屍體/殘留實體，避免 `SpawnedNpc` 標記殘留造成重複計數
        if world.entities().contains(entity) {
            let _ = world.despawn(entity);
        }
    }
}

/// 在延遲期滿的空槽位上生成 NPC；生成失敗時記錄警告並延後重試
fn spawn_due_slots(
    world: &mut World,
    spawner_entity: Entity,
    component: &mut SpawnerComponent,
    now: Instant,
) {
    let _ = spawn_due_slots_with_budget(world, spawner_entity, component, now, usize::MAX);
}

fn spawn_due_slots_with_budget(
    world: &mut World,
    spawner_entity: Entity,
    component: &mut SpawnerComponent,
    now: Instant,
    budget: usize,
) -> usize {
    // 容量防禦：即使槽位清單被外部修改，也永不超過 max_count
    if budget == 0 || component.at_capacity() {
        return 0;
    }
    let due: Vec<usize> = component
        .active_entities
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.entity.is_none() && slot.respawn_at <= now)
        .map(|(index, _)| index)
        .collect();

    let mut rng = rand::thread_rng();
    let mut spawned = 0usize;
    let mut warned_in_batch = false;
    for index in due {
        // 每次生成前再次確認未達 max_count 與單幀預算
        if spawned >= budget || component.at_capacity() {
            break;
        }
        let Some(entry) = pick_entry(&component.entries, &mut rng) else {
            // 無可用條目（未設定或全空）：保持槽位空置，不重試
            break;
        };
        let spawn_result = match entry.kind {
            SpawnEntityKind::Creature => {
                spawn_npc(world, spawner_entity, component, entry, &mut rng)
            }
            SpawnEntityKind::ResourceNode => {
                spawn_resource_node(world, spawner_entity, component, entry, &mut rng)
            }
        };
        match spawn_result {
            Ok(entity) => {
                debug!(
                    "刷怪點 {} 生成 '{}'（{:?}）於 {:?}",
                    component.spawn_id, entry.name, entry.kind, entity
                );
                if let Some(slot) = component.active_entities.get_mut(index) {
                    slot.entity = Some(entity);
                }
                spawned += 1;
            }
            Err(reason) => {
                if reason.starts_with("區域生態限制：") {
                    debug!(
                        "刷怪點 {} 生成 '{}' 略過: {}；延後重試",
                        component.spawn_id, entry.name, reason
                    );
                } else if !warned_in_batch {
                    warn!(
                        "刷怪點 {} 生成 '{}' 失敗: {}；延後重試",
                        component.spawn_id, entry.name, reason
                    );
                    warned_in_batch = true;
                } else {
                    debug!(
                        "刷怪點 {} 生成 '{}' 失敗（同批已警告）: {}；延後重試",
                        component.spawn_id, entry.name, reason
                    );
                }
                let respawn_at = now + random_spawn_delay(component, &mut rng);
                if let Some(slot) = component.active_entities.get_mut(index) {
                    slot.respawn_at = respawn_at;
                }
            }
        }
    }
    spawned
}

/// 槽位實體是否已空置：
/// - 實體不存在 -> `true`
/// - `SpawnedNpc`：標記不符、缺 `Mobile` 或血量歸零 -> `true`
/// - `SpawnedResourceNode`：標記不符、缺 `Item` 或 `amount == 0` -> `true`
fn spawn_slot_vacant(world: &World, entity: Entity, spawn_id: &str) -> bool {
    let Ok(reference) = world.get_entity(entity) else {
        return true;
    };
    if let Some(marker) = reference.get::<SpawnedNpc>() {
        if marker.spawn_id != spawn_id || reference.get::<Mobile>().is_none() {
            return true;
        }
        return match reference.get::<CombatStats>() {
            Some(stats) => stats.hit_points == 0,
            None => false,
        };
    }
    if let Some(marker) = reference.get::<SpawnedResourceNode>() {
        if marker.spawn_id != spawn_id {
            return true;
        }
        return match reference.get::<Item>() {
            Some(item) => item.amount == 0,
            None => true,
        };
    }
    true
}

/// 單一格點預設允許存活的 Mobile 上限（嚴格防止同點堆疊）
const MAX_MOBILES_PER_TILE: usize = 1;
/// 單一刷怪點無可用空曠格點時的同格備援容許上限
const FALLBACK_MAX_MOBILES_PER_TILE: usize = 2;

/// 刷怪分類（由 `spawn_id` 慣例推斷）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnCategory {
    Animal,
    Monster,
    Npc,
}

/// 多層級數量上限細分類別（明確區分動物、怪物與各類 NPC）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnLimitCategory {
    /// 動物（家畜、野生動物）
    Animal,
    /// 敵對怪物（地城與野外怪物）
    Monster,
    /// 一般城鎮 NPC（民眾、任務 NPC、醫館固定治療師等）
    TownNpc,
    /// 野外流浪治療師（WanderingHealer）
    WanderingHealer,
    /// 守衛（城鎮警衛、秩序／混沌守衛等）
    Guard,
    /// 商人與銀行員（商販、工匠、公會長、銀行員等）
    Vendor,
}

impl SpawnLimitCategory {
    /// 取得繁體中文顯示名稱（供日誌與錯誤訊息使用）
    pub const fn label(self) -> &'static str {
        match self {
            Self::Animal => "同種動物",
            Self::Monster => "同種怪物",
            Self::TownNpc => "城鎮 NPC",
            Self::WanderingHealer => "野外治療師",
            Self::Guard => "守衛",
            Self::Vendor => "商人／銀行員",
        }
    }
}

/// 單一類別數量上限規則合法範圍常數
pub const SPAWN_LIMIT_MAX_PER_SPAWNER_MIN: usize = 1;
pub const SPAWN_LIMIT_MAX_PER_SPAWNER_MAX: usize = 100;
pub const SPAWN_LIMIT_LOCAL_CAP_MAX: usize = 200;
pub const SPAWN_LIMIT_LOCAL_RADIUS_MAX: i32 = 512;
pub const SPAWN_LIMIT_HEALER_SPACING_MAX: i32 = 1_000;
/// 未命中命名區域時之預設野外區域 ID（對齊 `world_manager::WILDERNESS_REGION_ID`）
pub const SPAWNER_WILDERNESS_REGION_ID: &str = "wilderness";

/// 單一類別的完整上限規則（用於全域預設與解析後生效結果）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryLimitRule {
    /// 單一刷怪點最大同時存活上限（`1..=100`）
    pub max_per_spawner: usize,
    /// 局部範圍內同種生物存活上限（`0..=200`；`0` 表示停用該類生成）
    pub local_species_cap: usize,
    /// 局部檢查半徑（Chebyshev 格數，`0..=512`；`0` 表示不啟用局部半徑限制）
    pub local_radius: i32,
}

impl CategoryLimitRule {
    /// 校驗數值是否落在安全合法範圍內
    pub fn validate(&self, path: &str) -> Result<(), String> {
        if !(SPAWN_LIMIT_MAX_PER_SPAWNER_MIN..=SPAWN_LIMIT_MAX_PER_SPAWNER_MAX)
            .contains(&self.max_per_spawner)
        {
            return Err(format!(
                "{path}.max_per_spawner 必須介於 {SPAWN_LIMIT_MAX_PER_SPAWNER_MIN} 與 {SPAWN_LIMIT_MAX_PER_SPAWNER_MAX} 之間，實際值 {}",
                self.max_per_spawner
            ));
        }
        if self.local_species_cap > SPAWN_LIMIT_LOCAL_CAP_MAX {
            return Err(format!(
                "{path}.local_species_cap 不可超過 {SPAWN_LIMIT_LOCAL_CAP_MAX}，實際值 {}",
                self.local_species_cap
            ));
        }
        if !(0..=SPAWN_LIMIT_LOCAL_RADIUS_MAX).contains(&self.local_radius) {
            return Err(format!(
                "{path}.local_radius 必須介於 0 與 {SPAWN_LIMIT_LOCAL_RADIUS_MAX} 之間，實際值 {}",
                self.local_radius
            ));
        }
        Ok(())
    }

    /// 套用可選覆寫（`None` 欄位維持原值以實現向上繼承）
    pub fn apply_override(&self, ov: &CategoryLimitOverride) -> Self {
        Self {
            max_per_spawner: ov.max_per_spawner.unwrap_or(self.max_per_spawner),
            local_species_cap: ov.local_species_cap.unwrap_or(self.local_species_cap),
            local_radius: ov.local_radius.unwrap_or(self.local_radius),
        }
    }
}

/// 單一類別的可選覆寫規則（用於位面層與區域層，`None` 表示向上繼承）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryLimitOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_spawner: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_species_cap: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_radius: Option<i32>,
}

impl CategoryLimitOverride {
    /// 是否所有欄位皆未覆寫
    pub fn is_empty(&self) -> bool {
        self.max_per_spawner.is_none()
            && self.local_species_cap.is_none()
            && self.local_radius.is_none()
    }

    /// 校驗已填寫覆寫欄位是否合法
    pub fn validate(&self, path: &str) -> Result<(), String> {
        if let Some(v) = self.max_per_spawner
            && !(SPAWN_LIMIT_MAX_PER_SPAWNER_MIN..=SPAWN_LIMIT_MAX_PER_SPAWNER_MAX).contains(&v)
        {
            return Err(format!(
                "{path}.max_per_spawner 必須介於 {SPAWN_LIMIT_MAX_PER_SPAWNER_MIN} 與 {SPAWN_LIMIT_MAX_PER_SPAWNER_MAX} 之間，實際值 {v}"
            ));
        }
        if let Some(v) = self.local_species_cap
            && v > SPAWN_LIMIT_LOCAL_CAP_MAX
        {
            return Err(format!(
                "{path}.local_species_cap 不可超過 {SPAWN_LIMIT_LOCAL_CAP_MAX}，實際值 {v}"
            ));
        }
        if let Some(v) = self.local_radius
            && !(0..=SPAWN_LIMIT_LOCAL_RADIUS_MAX).contains(&v)
        {
            return Err(format!(
                "{path}.local_radius 必須介於 0 與 {SPAWN_LIMIT_LOCAL_RADIUS_MAX} 之間，實際值 {v}"
            ));
        }
        Ok(())
    }
}

/// 完整 6 類別上限規則集合（全域預設層）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeLimitRuleSet {
    pub animal: CategoryLimitRule,
    pub monster: CategoryLimitRule,
    pub town_npc: CategoryLimitRule,
    pub wandering_healer: CategoryLimitRule,
    pub guard: CategoryLimitRule,
    pub vendor: CategoryLimitRule,
}

impl Default for ScopeLimitRuleSet {
    fn default() -> Self {
        Self {
            animal: CategoryLimitRule {
                max_per_spawner: 10,
                local_species_cap: 6,
                local_radius: 32,
            },
            monster: CategoryLimitRule {
                max_per_spawner: 12,
                local_species_cap: 6,
                local_radius: 32,
            },
            town_npc: CategoryLimitRule {
                max_per_spawner: 8,
                local_species_cap: 12,
                local_radius: 24,
            },
            wandering_healer: CategoryLimitRule {
                max_per_spawner: 1,
                local_species_cap: 1,
                local_radius: 160,
            },
            guard: CategoryLimitRule {
                max_per_spawner: 8,
                local_species_cap: 16,
                local_radius: 24,
            },
            vendor: CategoryLimitRule {
                max_per_spawner: 8,
                local_species_cap: 12,
                local_radius: 24,
            },
        }
    }
}

impl ScopeLimitRuleSet {
    /// 依類別取得對應規則
    pub const fn rule_for(&self, category: SpawnLimitCategory) -> CategoryLimitRule {
        match category {
            SpawnLimitCategory::Animal => self.animal,
            SpawnLimitCategory::Monster => self.monster,
            SpawnLimitCategory::TownNpc => self.town_npc,
            SpawnLimitCategory::WanderingHealer => self.wandering_healer,
            SpawnLimitCategory::Guard => self.guard,
            SpawnLimitCategory::Vendor => self.vendor,
        }
    }

    /// 校驗所有類別規則
    pub fn validate(&self, prefix: &str) -> Result<(), String> {
        self.animal.validate(&format!("{prefix}.animal"))?;
        self.monster.validate(&format!("{prefix}.monster"))?;
        self.town_npc.validate(&format!("{prefix}.town_npc"))?;
        self.wandering_healer
            .validate(&format!("{prefix}.wandering_healer"))?;
        self.guard.validate(&format!("{prefix}.guard"))?;
        self.vendor.validate(&format!("{prefix}.vendor"))?;
        Ok(())
    }
}

/// 位面層／區域層可選覆寫集合（所有類別皆可留空以向上繼承）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeLimitOverrideSet {
    #[serde(default, skip_serializing_if = "CategoryLimitOverride::is_empty")]
    pub animal: CategoryLimitOverride,
    #[serde(default, skip_serializing_if = "CategoryLimitOverride::is_empty")]
    pub monster: CategoryLimitOverride,
    #[serde(default, skip_serializing_if = "CategoryLimitOverride::is_empty")]
    pub town_npc: CategoryLimitOverride,
    #[serde(default, skip_serializing_if = "CategoryLimitOverride::is_empty")]
    pub wandering_healer: CategoryLimitOverride,
    #[serde(default, skip_serializing_if = "CategoryLimitOverride::is_empty")]
    pub guard: CategoryLimitOverride,
    #[serde(default, skip_serializing_if = "CategoryLimitOverride::is_empty")]
    pub vendor: CategoryLimitOverride,
}

impl ScopeLimitOverrideSet {
    /// 是否所有類別皆無覆寫
    pub fn is_empty(&self) -> bool {
        self.animal.is_empty()
            && self.monster.is_empty()
            && self.town_npc.is_empty()
            && self.wandering_healer.is_empty()
            && self.guard.is_empty()
            && self.vendor.is_empty()
    }

    /// 依類別取得可選覆寫
    pub const fn override_for(&self, category: SpawnLimitCategory) -> &CategoryLimitOverride {
        match category {
            SpawnLimitCategory::Animal => &self.animal,
            SpawnLimitCategory::Monster => &self.monster,
            SpawnLimitCategory::TownNpc => &self.town_npc,
            SpawnLimitCategory::WanderingHealer => &self.wandering_healer,
            SpawnLimitCategory::Guard => &self.guard,
            SpawnLimitCategory::Vendor => &self.vendor,
        }
    }

    /// 校驗所有類別覆寫
    pub fn validate(&self, prefix: &str) -> Result<(), String> {
        self.animal.validate(&format!("{prefix}.animal"))?;
        self.monster.validate(&format!("{prefix}.monster"))?;
        self.town_npc.validate(&format!("{prefix}.town_npc"))?;
        self.wandering_healer
            .validate(&format!("{prefix}.wandering_healer"))?;
        self.guard.validate(&format!("{prefix}.guard"))?;
        self.vendor.validate(&format!("{prefix}.vendor"))?;
        Ok(())
    }
}

/// 組合區域層覆寫鍵值：`<map_id>:<region_id>`（例如 `"1:britain"`、`"1:wilderness"`）
pub fn format_region_limit_key(map_id: u8, region_id: &str) -> String {
    format!("{}:{}", map_id, region_id.trim())
}

fn default_animal_local_radius() -> i32 {
    32
}
fn default_animal_local_species_cap() -> usize {
    6
}
fn default_monster_local_radius() -> i32 {
    32
}
fn default_monster_local_species_cap() -> usize {
    6
}
fn default_wandering_healer_local_radius() -> i32 {
    160
}
fn default_wandering_healer_local_cap() -> usize {
    1
}
fn default_wandering_healer_min_spacing() -> i32 {
    220
}

/// 刷怪點與多層級局部同種生物密度控管設定（可作為 Bevy Resource 注入並由後台熱更新）
///
/// 支援三層繼承優先順序：**區域覆寫 (`regions`) → 位面覆寫 (`facets`) → 全域預設 (`global_defaults`)**。
#[derive(Resource, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnerDensityConfig {
    /// 局部同種動物搜尋半徑（相容頂層欄位，與 `global_defaults.animal.local_radius` 同步）
    #[serde(default = "default_animal_local_radius")]
    pub animal_local_radius: i32,
    /// 局部範圍內同種動物存活上限（相容頂層欄位，與 `global_defaults.animal.local_species_cap` 同步）
    #[serde(default = "default_animal_local_species_cap")]
    pub animal_local_species_cap: usize,
    /// 局部同種怪物搜尋半徑（相容頂層欄位，與 `global_defaults.monster.local_radius` 同步）
    #[serde(default = "default_monster_local_radius")]
    pub monster_local_radius: i32,
    /// 局部範圍內同種怪物存活上限（相容頂層欄位，與 `global_defaults.monster.local_species_cap` 同步）
    #[serde(default = "default_monster_local_species_cap")]
    pub monster_local_species_cap: usize,
    /// 野外流浪治療師局部搜尋半徑（相容頂層欄位，與 `global_defaults.wandering_healer.local_radius` 同步）
    #[serde(default = "default_wandering_healer_local_radius")]
    pub wandering_healer_local_radius: i32,
    /// 局部範圍內野外流浪治療師存活上限（相容頂層欄位，與 `global_defaults.wandering_healer.local_species_cap` 同步）
    #[serde(default = "default_wandering_healer_local_cap")]
    pub wandering_healer_local_cap: usize,
    /// 轉換／正規化階段：野外流浪治療師刷怪點最小保留間距（Chebyshev 格數）
    #[serde(default = "default_wandering_healer_min_spacing")]
    pub wandering_healer_min_spacing: i32,
    /// 全域預設 6 類別上限規則
    #[serde(default)]
    pub global_defaults: ScopeLimitRuleSet,
    /// 位面層覆寫（key 為 `map_id`：`0..=5`）
    #[serde(default)]
    pub facets: BTreeMap<u8, ScopeLimitOverrideSet>,
    /// 區域層覆寫（key 為 `"<map_id>:<region_id>"`，例如 `"1:britain"`）
    #[serde(default)]
    pub regions: BTreeMap<String, ScopeLimitOverrideSet>,
}

impl Default for SpawnerDensityConfig {
    fn default() -> Self {
        let global_defaults = ScopeLimitRuleSet::default();
        Self {
            animal_local_radius: global_defaults.animal.local_radius,
            animal_local_species_cap: global_defaults.animal.local_species_cap,
            monster_local_radius: global_defaults.monster.local_radius,
            monster_local_species_cap: global_defaults.monster.local_species_cap,
            wandering_healer_local_radius: global_defaults.wandering_healer.local_radius,
            wandering_healer_local_cap: global_defaults.wandering_healer.local_species_cap,
            wandering_healer_min_spacing: default_wandering_healer_min_spacing(),
            global_defaults,
            facets: BTreeMap::new(),
            regions: BTreeMap::new(),
        }
    }
}

impl SpawnerDensityConfig {
    /// 將 `global_defaults` 同步至頂層相容欄位，並移除完全空白的位面／區域覆寫鍵
    pub fn normalize(&mut self) {
        self.animal_local_radius = self.global_defaults.animal.local_radius;
        self.animal_local_species_cap = self.global_defaults.animal.local_species_cap;
        self.monster_local_radius = self.global_defaults.monster.local_radius;
        self.monster_local_species_cap = self.global_defaults.monster.local_species_cap;
        self.wandering_healer_local_radius = self.global_defaults.wandering_healer.local_radius;
        self.wandering_healer_local_cap = self.global_defaults.wandering_healer.local_species_cap;
        self.facets.retain(|_, ov| !ov.is_empty());
        self.regions.retain(|_, ov| !ov.is_empty());
    }

    /// 取得合併頂層相容欄位後的全域預設（確保僅調整舊頂層欄位的測試與呼叫端同樣生效）
    fn effective_global_defaults(&self) -> ScopeLimitRuleSet {
        let defaults = ScopeLimitRuleSet::default();
        let mut eff = self.global_defaults.clone();
        if eff.animal.local_radius == defaults.animal.local_radius
            && self.animal_local_radius != defaults.animal.local_radius
        {
            eff.animal.local_radius = self.animal_local_radius;
        }
        if eff.animal.local_species_cap == defaults.animal.local_species_cap
            && self.animal_local_species_cap != defaults.animal.local_species_cap
        {
            eff.animal.local_species_cap = self.animal_local_species_cap;
        }
        if eff.monster.local_radius == defaults.monster.local_radius
            && self.monster_local_radius != defaults.monster.local_radius
        {
            eff.monster.local_radius = self.monster_local_radius;
        }
        if eff.monster.local_species_cap == defaults.monster.local_species_cap
            && self.monster_local_species_cap != defaults.monster.local_species_cap
        {
            eff.monster.local_species_cap = self.monster_local_species_cap;
        }
        if eff.wandering_healer.local_radius == defaults.wandering_healer.local_radius
            && self.wandering_healer_local_radius != defaults.wandering_healer.local_radius
        {
            eff.wandering_healer.local_radius = self.wandering_healer_local_radius;
        }
        if eff.wandering_healer.local_species_cap == defaults.wandering_healer.local_species_cap
            && self.wandering_healer_local_cap != defaults.wandering_healer.local_species_cap
        {
            eff.wandering_healer.local_species_cap = self.wandering_healer_local_cap;
        }
        eff
    }

    /// 依「區域 → 位面 → 全域預設」三層繼承順序解析指定位置與類別的最終生效規則
    pub fn resolve_rule(
        &self,
        map_id: u8,
        region_id: Option<&str>,
        category: SpawnLimitCategory,
    ) -> CategoryLimitRule {
        let mut rule = self.effective_global_defaults().rule_for(category);
        if let Some(facet_override) = self.facets.get(&map_id) {
            rule = rule.apply_override(facet_override.override_for(category));
        }
        if let Some(rid) = region_id.map(str::trim).filter(|s| !s.is_empty()) {
            let key = format_region_limit_key(map_id, rid);
            if let Some(region_override) = self.regions.get(&key) {
                rule = rule.apply_override(region_override.override_for(category));
            }
        }
        rule
    }

    /// 驗證整體設定與所有位面／區域覆寫是否合法
    pub fn validate(&self) -> Result<(), String> {
        if !(0..=SPAWN_LIMIT_HEALER_SPACING_MAX).contains(&self.wandering_healer_min_spacing) {
            return Err(format!(
                "wandering_healer_min_spacing 必須介於 0 與 {SPAWN_LIMIT_HEALER_SPACING_MAX} 之間，實際值 {}",
                self.wandering_healer_min_spacing
            ));
        }
        self.global_defaults.validate("global_defaults")?;

        for (&map_id, ov) in &self.facets {
            if map_id > 5 {
                return Err(format!("facets.{map_id} 位面編號無效（僅允許 0..=5）"));
            }
            ov.validate(&format!("facets.{map_id}"))?;
        }

        for (key, ov) in &self.regions {
            let Some((map_str, region_str)) = key.split_once(':') else {
                return Err(format!(
                    "regions['{key}'] 鍵值格式錯誤，必須為 '<map_id>:<region_id>'"
                ));
            };
            let Ok(map_id) = map_str.parse::<u8>() else {
                return Err(format!("regions['{key}'] 位面編號無效（僅允許 0..=5）"));
            };
            if map_id > 5 {
                return Err(format!("regions['{key}'] 位面編號超出範圍（僅允許 0..=5）"));
            }
            let trimmed_region = region_str.trim();
            if trimmed_region.is_empty() || trimmed_region.len() > 128 {
                return Err(format!(
                    "regions['{key}'] 區域識別碼不可為空且長度不可超過 128 字元"
                ));
            }
            ov.validate(&format!("regions['{key}']"))?;
        }
        Ok(())
    }
}

/// 依 `spawn_id` 命名後綴推斷刷怪分類
pub fn infer_spawn_category(spawn_id: &str) -> SpawnCategory {
    let lower = spawn_id.to_ascii_lowercase();
    if lower.ends_with("_animal") {
        SpawnCategory::Animal
    } else if lower.ends_with("_monster") {
        SpawnCategory::Monster
    } else {
        SpawnCategory::Npc
    }
}

/// 依 `spawn_id`、`home_range` 與生物名稱細分為 6 種上限管理類別
pub fn classify_spawn_limit_category(
    spawn_id: &str,
    home_range: u16,
    entity_name: &str,
) -> SpawnLimitCategory {
    if is_wandering_healer_spawn(spawn_id, home_range, entity_name) {
        return SpawnLimitCategory::WanderingHealer;
    }
    match infer_spawn_category(spawn_id) {
        SpawnCategory::Animal => SpawnLimitCategory::Animal,
        SpawnCategory::Monster => SpawnLimitCategory::Monster,
        SpawnCategory::Npc => {
            let lower = entity_name.trim().to_ascii_lowercase();
            let sid_lower = spawn_id.to_ascii_lowercase();
            if lower.contains("guard")
                || entity_name.contains("守衛")
                || entity_name.contains("衛兵")
                || entity_name.contains("警衛")
            {
                return SpawnLimitCategory::Guard;
            }
            if is_banker_npc(spawn_id, entity_name)
                || sid_lower.contains("vendor")
                || entity_name.contains("雜貨")
                || entity_name.contains("商")
                || entity_name.contains("供應商")
                || entity_name.contains("鐵匠")
                || entity_name.contains("裁縫")
                || entity_name.contains("旅店")
                || entity_name.contains("酒館")
                || entity_name.contains("銀行")
                || lower.contains("vendor")
                || lower.contains("guildmaster")
                || lower.contains("shopkeeper")
                || lower.contains("provisioner")
                || lower.contains("blacksmith")
                || lower.contains("tailor")
                || lower.contains("alchemist")
                || lower.contains("barkeeper")
                || lower.contains("waiter")
                || lower.contains("cook")
                || lower.contains("jeweler")
                || lower.contains("tinker")
                || lower.contains("carpenter")
                || lower.contains("bowyer")
                || lower.contains("butcher")
                || lower.contains("baker")
                || lower.contains("architect")
                || lower.contains("stonecrafter")
                || lower.contains("weaver")
                || lower.contains("animaltrainer")
                || lower.contains("stablemaster")
                || lower.contains("innkeeper")
                || lower.contains("mage")
            {
                return SpawnLimitCategory::Vendor;
            }
            SpawnLimitCategory::TownNpc
        }
    }
}

/// 依世界座標查詢所屬區域識別碼（未命中命名區域時回傳 `wilderness`）
pub fn resolve_region_id_for_world(world: &World, map_id: u8, x: i32, y: i32) -> String {
    let Some(region_registry) = world.get_resource::<RegionRegistryResource>() else {
        return SPAWNER_WILDERNESS_REGION_ID.to_string();
    };
    let Ok(facet) = RegionMapFacet::try_from(map_id) else {
        return SPAWNER_WILDERNESS_REGION_ID.to_string();
    };
    let ux = x.clamp(0, i32::from(u16::MAX)) as u16;
    let uy = y.clamp(0, i32::from(u16::MAX)) as u16;
    region_registry
        .0
        .resolve_at(facet, ux, uy)
        .map(|region| region.id().as_str().to_string())
        .unwrap_or_else(|| SPAWNER_WILDERNESS_REGION_ID.to_string())
}

/// 正規化生物種類比對鍵值（去除前後空白並轉小寫）
pub fn normalize_species_key(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// 判斷條目名稱是否為治療師／野外流浪治療師（排除公會長與邪惡治療師）
pub fn is_healer_species_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed == "治療師" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "healer"
        || lower == "wanderinghealer"
        || lower == "wandering_healer"
        || (lower.contains("wandering") && lower.contains("healer") && !lower.contains("evil"))
}

/// 判斷單一條目是否屬於「野外流浪治療師」
pub fn is_wandering_healer_spawn(spawn_id: &str, home_range: u16, entry_name: &str) -> bool {
    if !is_healer_species_name(entry_name) {
        return false;
    }
    let entry_lower = entry_name.trim().to_ascii_lowercase();
    if entry_lower.contains("wandering") {
        return true;
    }
    home_range >= 20 || spawn_id.to_ascii_lowercase().contains("wilderness")
}

/// 判斷整個刷怪點是否為純野外流浪治療師刷怪點（城鎮醫館固定治療師回傳 `false`）
pub fn is_wandering_healer_spawner(
    spawn_id: &str,
    home_range: u16,
    entries: &[SpawnEntry],
) -> bool {
    !entries.is_empty()
        && entries.iter().all(|e| is_healer_species_name(&e.name))
        && (home_range >= 20
            || spawn_id.to_ascii_lowercase().contains("wilderness")
            || entries
                .iter()
                .any(|e| e.name.to_ascii_lowercase().contains("wandering")))
}

/// 依刷怪分類、種類多樣性與活動半徑收斂單點 `max_count` 上限，避免單點一次刷出數十隻生物
pub fn clamp_spawner_max_count(
    spawn_id: &str,
    home_range: u16,
    entries: &[SpawnEntry],
    raw_max_count: usize,
) -> usize {
    if is_wandering_healer_spawner(spawn_id, home_range, entries) {
        return raw_max_count.clamp(1, 1);
    }

    let distinct_species = entries
        .iter()
        .map(|e| normalize_species_key(&e.name))
        .filter(|k| !k.is_empty())
        .collect::<HashSet<_>>()
        .len()
        .max(1);

    let cap = match infer_spawn_category(spawn_id) {
        SpawnCategory::Animal => {
            if distinct_species <= 2 {
                if home_range <= 15 { 3 } else { 4 }
            } else if home_range <= 15 {
                6
            } else {
                (distinct_species.saturating_mul(2)).min(10)
            }
        }
        SpawnCategory::Monster => {
            if distinct_species <= 2 {
                if home_range <= 15 { 4 } else { 6 }
            } else if home_range <= 15 {
                6
            } else {
                (distinct_species.saturating_mul(2)).min(12)
            }
        }
        SpawnCategory::Npc => {
            if !entries.is_empty() && entries.iter().all(|e| is_healer_species_name(&e.name)) {
                2
            } else {
                8
            }
        }
    };

    raw_max_count.clamp(1, cap)
}

/// 查詢指定刷怪條目在指定位面／區域下對應的局部同種上限規則 `(半徑, 上限, 說明標籤)`
pub fn local_species_cap_for_spawn_in_region(
    config: &SpawnerDensityConfig,
    map_id: u8,
    region_id: Option<&str>,
    spawn_id: &str,
    home_range: u16,
    entity_name: &str,
) -> Option<(i32, usize, &'static str)> {
    let category = classify_spawn_limit_category(spawn_id, home_range, entity_name);
    let rule = config.resolve_rule(map_id, region_id, category);
    if rule.local_radius <= 0 && rule.local_species_cap > 0 {
        return None;
    }
    Some((
        rule.local_radius.max(0),
        rule.local_species_cap,
        category.label(),
    ))
}

/// 查詢指定刷怪條目之全域預設局部同種上限規則 `(半徑, 上限, 說明標籤)`（相容既有呼叫點）
pub fn local_species_cap_for_spawn(
    config: &SpawnerDensityConfig,
    spawn_id: &str,
    home_range: u16,
    entity_name: &str,
) -> Option<(i32, usize, &'static str)> {
    let category = classify_spawn_limit_category(spawn_id, home_range, entity_name);
    let rule = config.effective_global_defaults().rule_for(category);
    if rule.local_radius <= 0 && rule.local_species_cap > 0 {
        return None;
    }
    Some((
        rule.local_radius.max(0),
        rule.local_species_cap,
        category.label(),
    ))
}

/// 查詢指定刷怪點在指定位面／區域下之單點存活上限（套用多層級覆寫）
#[allow(clippy::too_many_arguments)]
pub fn resolve_effective_spawner_cap(
    world: &World,
    map_id: u8,
    x: i32,
    y: i32,
    spawn_id: &str,
    home_range: u16,
    entity_name: &str,
    spawner_max_count: usize,
) -> usize {
    let config = world
        .get_resource::<SpawnerDensityConfig>()
        .cloned()
        .unwrap_or_default();
    let region_id = resolve_region_id_for_world(world, map_id, x, y);
    let category = classify_spawn_limit_category(spawn_id, home_range, entity_name);
    let rule = config.resolve_rule(map_id, Some(&region_id), category);
    spawner_max_count.min(rule.max_per_spawner)
}

/// 統計指定地圖上、以 `(x, y)` 為中心之 Chebyshev 半徑內同種存活 `Mobile` 數量
pub fn count_nearby_same_species(
    world: &mut World,
    map_id: u8,
    x: i32,
    y: i32,
    radius: i32,
    species_key: &str,
) -> usize {
    if species_key.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut query =
        world.query_filtered::<(&Transform, &Tag, Option<&CombatStats>), With<Mobile>>();
    for (transform, tag, stats) in query.iter(world) {
        if transform.map_id != map_id {
            continue;
        }
        if stats.is_some_and(|s| s.hit_points == 0) {
            continue;
        }
        let tx = transform.position.x.round() as i32;
        let ty = transform.position.y.round() as i32;
        if (tx - x).abs().max((ty - y).abs()) > radius {
            continue;
        }
        if normalize_species_key(&tag.0) == species_key {
            count += 1;
        }
    }
    count
}

/// 檢查目標位置是否已達多層級局部同種生物上限；若超限則回傳以 `區域生態限制：` 開頭的錯誤說明
pub fn check_local_species_cap(
    world: &mut World,
    map_id: u8,
    x: i32,
    y: i32,
    spawn_id: &str,
    home_range: u16,
    entity_name: &str,
) -> Result<(), String> {
    let config = world
        .get_resource::<SpawnerDensityConfig>()
        .cloned()
        .unwrap_or_default();
    let region_id = resolve_region_id_for_world(world, map_id, x, y);
    let Some((radius, cap, label)) = local_species_cap_for_spawn_in_region(
        &config,
        map_id,
        Some(&region_id),
        spawn_id,
        home_range,
        entity_name,
    ) else {
        return Ok(());
    };
    if cap == 0 {
        return Err(format!(
            "區域生態限制：{} '{}' 於區域 {} ({}, {}, map={}) 上限為 0，禁止生成",
            label, entity_name, region_id, x, y, map_id
        ));
    }
    let species_key = normalize_species_key(entity_name);
    let nearby = count_nearby_same_species(world, map_id, x, y, radius, &species_key);
    if nearby >= cap {
        return Err(format!(
            "區域生態限制：{} '{}' 於區域 {} ({}, {}, map={}) 半徑 {} 格內已達上限 ({}/{})",
            label, entity_name, region_id, x, y, map_id, radius, nearby, cap
        ));
    }
    Ok(())
}

/// 依當前多層級 [`SpawnerDensityConfig`] 安全清理場上超出上限的既有刷怪實體
///
/// 僅處理掛載 [`SpawnedNpc`] 之刷怪點實體，排除玩家與已馴服寵物（[`PetAiState`]），
/// 並同步更新 [`SpawnerComponent`] 槽位、[`EntityMappingManager`]、[`SpatialIndex`] 與裝備。
pub fn prune_excess_spawned_entities(world: &mut World) -> usize {
    let config = world
        .get_resource::<SpawnerDensityConfig>()
        .cloned()
        .unwrap_or_default();

    // 收集各刷怪點設定（spawn_id -> (spawner_entity, home_range, max_count)）
    let mut spawners_by_id: HashMap<String, (Entity, u16, usize)> = HashMap::new();
    {
        let mut q = world.query::<(Entity, &SpawnerComponent)>();
        for (entity, sp) in q.iter(world) {
            spawners_by_id.insert(sp.spawn_id.clone(), (entity, sp.home_range, sp.max_count));
        }
    }

    // 收集場上存活的刷怪實體候選清單（排除玩家與玩家寵物）
    struct Candidate {
        entity: Entity,
        spawn_id: String,
        spawner_entity: Option<Entity>,
        map_id: u8,
        x: i32,
        y: i32,
        entity_name: String,
        region_id: String,
    }

    let mut candidates = Vec::new();
    {
        let mut q = world.query_filtered::<(
            Entity,
            &SpawnedNpc,
            Option<&SpawnedEntityLink>,
            &Transform,
            &Tag,
            Option<&CombatStats>,
        ), (With<Mobile>, Without<Player>, Without<PetAiState>)>();
        for (entity, spawned, link, tf, tag, stats) in q.iter(world) {
            if stats.is_some_and(|s| s.hit_points == 0) {
                continue;
            }
            let x = tf.position.x.round() as i32;
            let y = tf.position.y.round() as i32;
            let region_id = resolve_region_id_for_world(world, tf.map_id, x, y);
            candidates.push(Candidate {
                entity,
                spawn_id: spawned.spawn_id.clone(),
                spawner_entity: link.map(|l| l.spawner_entity),
                map_id: tf.map_id,
                x,
                y,
                entity_name: tag.0.clone(),
                region_id,
            });
        }
    }

    // 穩定排序確保清理結果可預測
    candidates.sort_by_key(|c| c.entity);

    let mut per_spawner_kept: HashMap<String, usize> = HashMap::new();
    let mut kept_positions: HashMap<(u8, String), Vec<(i32, i32)>> = HashMap::new();
    let mut to_prune: Vec<(Entity, Option<Entity>)> = Vec::new();

    for c in candidates {
        let (spawner_entity, home_range, spawner_max) = match spawners_by_id.get(&c.spawn_id) {
            Some(&(se, hr, mc)) => (Some(se), hr, mc),
            None => (c.spawner_entity, 8, usize::MAX),
        };
        let category = classify_spawn_limit_category(&c.spawn_id, home_range, &c.entity_name);
        let rule = config.resolve_rule(c.map_id, Some(&c.region_id), category);
        let effective_spawner_cap = spawner_max.min(rule.max_per_spawner);

        let sp_kept = per_spawner_kept.get(&c.spawn_id).copied().unwrap_or(0);
        if sp_kept >= effective_spawner_cap {
            to_prune.push((c.entity, spawner_entity));
            continue;
        }

        if rule.local_species_cap == 0 {
            to_prune.push((c.entity, spawner_entity));
            continue;
        }

        let species_key = normalize_species_key(&c.entity_name);
        if rule.local_radius > 0 && !species_key.is_empty() {
            let nearby = kept_positions
                .get(&(c.map_id, species_key.clone()))
                .map(|pts| {
                    pts.iter()
                        .filter(|&&(kx, ky)| {
                            (kx - c.x).abs().max((ky - c.y).abs()) <= rule.local_radius
                        })
                        .count()
                })
                .unwrap_or(0);
            if nearby >= rule.local_species_cap {
                to_prune.push((c.entity, spawner_entity));
                continue;
            }
        }

        *per_spawner_kept.entry(c.spawn_id).or_insert(0) += 1;
        if !species_key.is_empty() {
            kept_positions
                .entry((c.map_id, species_key))
                .or_default()
                .push((c.x, c.y));
        }
    }

    let mut pruned = 0usize;
    for (entity, spawner_entity) in to_prune {
        if let Some(se) = spawner_entity
            && let Some(mut sp) = world.get_mut::<SpawnerComponent>(se)
        {
            for slot in &mut sp.active_entities {
                if slot.entity == Some(entity) {
                    slot.entity = None;
                }
            }
        }
        despawn_player_equipment(world, entity);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(entity);
        }
        if let Some(spatial) = world.get_resource::<SpatialIndex>().cloned() {
            spatial.grid_mut().remove(entity);
        }
        if world.despawn(entity) {
            pruned += 1;
        }
    }

    pruned
}

pub(crate) fn is_humanoid_body(body_id: u16) -> bool {
    is_humanoid_body_type(body_id)
}

fn is_hostile_monster_spawn(spawn_id: &str, entry: &SpawnEntry) -> bool {
    if is_humanoid_body(entry.body_id) || is_banker_npc(spawn_id, &entry.name) {
        return false;
    }
    spawn_id.to_ascii_lowercase().ends_with("_monster")
}

/// 檢查刷怪條目是否允許於目標座標所屬區域生成（禁止敵對怪物滲入安全城鎮／銀行區）
fn is_spawn_allowed_in_region(
    world: &World,
    map_id: u8,
    x: i32,
    y: i32,
    spawn_id: &str,
    entry: &SpawnEntry,
) -> bool {
    if !is_hostile_monster_spawn(spawn_id, entry) {
        return true;
    }
    let Some(region_registry) = world.get_resource::<RegionRegistryResource>() else {
        return true;
    };
    let Ok(facet) = RegionMapFacet::try_from(map_id) else {
        return false;
    };
    let ux = x.clamp(0, i32::from(u16::MAX)) as u16;
    let uy = y.clamp(0, i32::from(u16::MAX)) as u16;
    let rules = region_registry.0.rules_at(facet, ux, uy);
    if !rules.is_guarded && !rules.is_safe {
        return true;
    }
    if let Some(region) = region_registry.0.resolve_at(facet, ux, uy) {
        let rname = region.name().to_ascii_lowercase();
        if rname.contains("graveyard")
            || rname.contains("cemetery")
            || rname.contains("sewer")
            || rname.contains("dungeon")
        {
            return true;
        }
    }
    false
}

/// 統計指定地圖上所有活體 `Mobile` 的座標分佈，供同點防堆疊與分散選點使用
fn collect_tile_occupancy(world: &mut World, map_id: u8) -> HashMap<(i32, i32), usize> {
    let mut occupancy = HashMap::new();
    let mut query = world.query_filtered::<(&Transform, Option<&CombatStats>), With<Mobile>>();
    for (transform, stats) in query.iter(world) {
        if transform.map_id != map_id {
            continue;
        }
        if stats.is_some_and(|s| s.hit_points == 0) {
            continue;
        }
        let tile = (
            transform.position.x.round() as i32,
            transform.position.y.round() as i32,
        );
        *occupancy.entry(tile).or_insert(0) += 1;
    }
    occupancy
}

/// 依 `AssetManager::resolve_spawn_z` 在刷怪半徑內隨機位置生成 NPC 並註冊網路序列號
fn spawn_npc(
    world: &mut World,
    spawner_entity: Entity,
    component: &SpawnerComponent,
    entry: &SpawnEntry,
    rng: &mut impl Rng,
) -> Result<Entity, String> {
    let spawner_transform = world
        .get::<Transform>(spawner_entity)
        .cloned()
        .ok_or_else(|| format!("刷怪點實體 {spawner_entity:?} 缺少 Transform"))?;

    if entry.body_id == 0 {
        return Err(format!("條目 '{}' 的 body_id 為 0，略過生成", entry.name));
    }

    // 隨機出生位置：優先從資產管理器取樣有合法可站立表面的座標，並避開已佔用格點
    let center_x = spawner_transform.position.x.round() as i32;
    let center_y = spawner_transform.position.y.round() as i32;
    if !is_spawn_allowed_in_region(
        world,
        spawner_transform.map_id,
        center_x,
        center_y,
        &component.spawn_id,
        entry,
    ) {
        return Err(format!(
            "區域生態限制：敵對怪物 '{}' 不允許生成於城鎮安全區 ({}, {}, map={})",
            entry.name, center_x, center_y, spawner_transform.map_id
        ));
    }

    // 依多層級數量上限規則檢查單點動態上限（支援後台即時下調無需重啟）
    let effective_spawner_cap = resolve_effective_spawner_cap(
        world,
        spawner_transform.map_id,
        center_x,
        center_y,
        &component.spawn_id,
        component.home_range,
        &entry.name,
        component.max_count,
    );
    if component.live_count() >= effective_spawner_cap {
        return Err(format!(
            "區域生態限制：刷怪點 '{}' 已達動態單點上限 ({}/{})",
            component.spawn_id,
            component.live_count(),
            effective_spawner_cap
        ));
    }

    let range = i32::from(component.home_range);
    // 小範圍刷怪點先以中心點快篩局部同種上限，避免無謂的地形取樣開銷
    if range <= 16 {
        check_local_species_cap(
            world,
            spawner_transform.map_id,
            center_x,
            center_y,
            &component.spawn_id,
            component.home_range,
            &entry.name,
        )?;
    }

    let fallback_z = spawner_transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    let is_human = is_humanoid_body(entry.body_id);
    let habitat = classify_creature_habitat(entry.body_id, &entry.name);
    let body_profile = classify_creature_body(entry.body_id, &entry.name);
    let tile_occupancy = collect_tile_occupancy(world, spawner_transform.map_id);
    let (x, y, z) = pick_spawn_position(
        world,
        &component.spawn_id,
        spawner_transform.map_id,
        center_x,
        center_y,
        range,
        fallback_z,
        is_human && component.max_count <= 1,
        habitat,
        Some(&tile_occupancy),
        rng,
    )?;

    if !is_spawn_allowed_in_region(
        world,
        spawner_transform.map_id,
        i32::from(x),
        i32::from(y),
        &component.spawn_id,
        entry,
    ) {
        return Err(format!(
            "區域生態限制：敵對怪物 '{}' 落點 ({}, {}, map={}) 位於城鎮安全區",
            entry.name, x, y, spawner_transform.map_id
        ));
    }

    // 依最終落點再次確認局部同種生物上限（涵蓋大範圍與重疊刷怪點）
    check_local_species_cap(
        world,
        spawner_transform.map_id,
        i32::from(x),
        i32::from(y),
        &component.spawn_id,
        component.home_range,
        &entry.name,
    )?;

    let facing = rng.gen_range(0..8u8);
    let notoriety = if is_human { 1 } else { 0 };
    let (effective_body_id, body_hue, equip_specs) = if !entry.equipment.is_empty() {
        let hue = if is_human && entry.hue == 0 {
            pick_race_skin_hue(race_from_body_id(entry.body_id), rng)
        } else {
            entry.hue
        };
        (entry.body_id, hue, entry.equipment.clone())
    } else if is_human {
        build_varied_humanoid_appearance(
            entry.body_id,
            entry.hue,
            &component.spawn_id,
            &entry.name,
            rng,
        )
    } else {
        (entry.body_id, entry.hue, Vec::new())
    };

    let mobile = if is_human {
        let display_name =
            generate_npc_display_name(effective_body_id, &component.spawn_id, &entry.name, rng);
        Mobile {
            name_mod: Some(display_name),
            ..Mobile::default()
        }
    } else {
        Mobile::default()
    };

    let npc = world
        .spawn((
            Transform::new(
                Vec3::new(f32::from(x), f32::from(y), f32::from(z)),
                spawner_transform.map_id,
                facing,
            ),
            mobile,
            CombatStats::default(),
            CombatState::default(),
            Combatant,
            UoAppearance {
                body_type: effective_body_id,
                hue: body_hue,
                notoriety,
                ..UoAppearance::default()
            },
            NetworkSync::default(),
            Tag::new(&entry.name),
            SpawnedNpc {
                spawn_id: component.spawn_id.clone(),
            },
            SpawnedEntityLink {
                spawn_id: component.spawn_id.clone(),
                spawner_entity,
            },
        ))
        .id();

    let display_name = world
        .get::<Mobile>(npc)
        .and_then(|mobile| mobile.name_mod.clone())
        .unwrap_or_else(|| entry.name.clone());
    let is_guard = is_guard_npc(&component.spawn_id, &entry.name);
    let is_banker = !is_guard && is_banker_npc(&component.spawn_id, &entry.name);
    let healer_comp = (!is_guard)
        .then(|| HealerComponent::from_spawn_hint(&component.spawn_id, &entry.name))
        .flatten();
    let is_stablemaster = !is_guard
        && !is_banker
        && healer_comp.is_none()
        && is_stablemaster_npc(&component.spawn_id, &entry.name);
    let is_trainer = !is_guard
        && !is_banker
        && healer_comp.is_none()
        && !is_stablemaster
        && is_trainer_npc(&component.spawn_id, &entry.name);

    if is_guard {
        world.entity_mut(npc).insert((
            GuardEntity,
            FunctionalNpc::new(FunctionalNpcRole::Guard, display_name),
        ));
    }
    if is_banker {
        world.entity_mut(npc).insert(Banker);
    }
    let is_healer = healer_comp.is_some();
    if let Some(healer) = healer_comp {
        world.entity_mut(npc).insert(healer);
    }
    if is_human && is_stablemaster {
        world.entity_mut(npc).insert(StablemasterComponent);
    } else if is_human && is_trainer {
        world.entity_mut(npc).insert(SkillTrainer {
            available_skills: vec![
                SkillId::Blacksmithy,
                SkillId::Carpentry,
                SkillId::Tailoring,
                SkillId::Alchemy,
                SkillId::Inscription,
                SkillId::Tinkering,
                SkillId::BowcraftFletching,
                SkillId::Cooking,
                SkillId::Masonry,
                SkillId::Glassblowing,
            ],
            max_skill_level: TRAIN_SKILL_CAP,
            ..SkillTrainer::default()
        });
    }

    // 城鎮商人與專業 NPC（Banker / Healer / Trainer / Stablemaster）：由單一權威
    // `ensure_spawner_vendor_inventory` 統一判定並掛載 `FunctionalNpc`、非空庫存與
    // `VendorPresetHint`；守衛／任務 NPC／排除名稱／非類人怪物與動物一律略過。
    ensure_spawner_vendor_inventory(world, Some(component), npc);

    // [T-01-20] 為 Spawner 生成的生物掛載基礎 AI 巡邏／索敵／回歸狀態機
    // `[待確認規格]`：暫以「非人類且非 Banker NPC」預設開啟主動索敵
    // 以刷怪點中心為家座標（符合 ServUO RangeHome 語意），避免出生偏移與巡邏半徑疊加成 2 倍範圍
    let aggro_enabled = !is_human && !is_banker_npc(&component.spawn_id, &entry.name);
    let is_service_npc =
        is_guard || is_banker || is_healer || is_stablemaster || is_trainer;
    let is_spell_caster = classify_creature_spell_caster(
        world,
        npc,
        entry.body_id,
        &entry.name,
        &component.spawn_id,
        is_service_npc,
    );
    let home_x = u16::try_from(center_x).unwrap_or(x);
    let home_y = u16::try_from(center_y).unwrap_or(y);
    match MonsterAiConfig::with_defaults(
        home_x,
        home_y,
        spawner_transform.map_id,
        component.home_range,
        aggro_enabled,
    ) {
        Ok(ai_config) => {
            world.entity_mut(npc).insert((
                ai_config
                    .with_habitat(habitat)
                    .with_body_profile(body_profile)
                    .with_spell_caster(is_spell_caster),
                MonsterAiState::new(npc.to_bits()),
            ));
        }
        Err(err) => {
            warn!(
                "為刷怪點 {} 生成實體 {npc:?} 掛載 MonsterAiConfig 失敗: {err}",
                component.spawn_id
            );
        }
    }

    // 註冊網路序列號（資源未初始化時僅記錄，不影響生成）
    match world.get_resource_mut::<EntityMappingManager>() {
        Some(mut mapping) => {
            let serial = mapping.register_entity(npc);
            world.entity_mut(npc).insert(NetworkSerial::new(serial));
        }
        None => {
            debug!("EntityMappingManager 未初始化，生成的 NPC {npc:?} 未取得網路序列號");
        }
    }

    // 生成 NPC 衣物與外觀裝備（已在上方依種族、膚色、性別、職業差異化組合）
    if !equip_specs.is_empty() {
        attach_npc_equipment(world, npc, &equip_specs);
    }

    Ok(npc)
}

/// 依 `MapRegistry` 邊界與 `AssetManager::try_resolve_spawn_z` 在半徑內隨機位置生成資源點實體並註冊關聯 ID
fn spawn_resource_node(
    world: &mut World,
    spawner_entity: Entity,
    component: &SpawnerComponent,
    entry: &SpawnEntry,
    rng: &mut impl Rng,
) -> Result<Entity, String> {
    let spawner_transform = world
        .get::<Transform>(spawner_entity)
        .cloned()
        .ok_or_else(|| format!("刷怪點實體 {spawner_entity:?} 缺少 Transform"))?;

    let center_x = spawner_transform.position.x.round() as i32;
    let center_y = spawner_transform.position.y.round() as i32;
    let range = i32::from(component.home_range);
    let fallback_z = spawner_transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    let (x, y, z) = pick_spawn_position(
        world,
        &component.spawn_id,
        spawner_transform.map_id,
        center_x,
        center_y,
        range,
        fallback_z,
        false,
        CreatureHabitat::LandOnly,
        None,
        rng,
    )?;

    let mut item = Item::new(entry.item_id, &entry.name);
    item.amount = entry.amount.max(1);
    item.color = entry.hue;
    item.movable = false;
    crate::core::item_network::apply_item_defaults(&mut item);

    let node = world
        .spawn((
            Transform::new(
                Vec3::new(f32::from(x), f32::from(y), f32::from(z)),
                spawner_transform.map_id,
                0,
            ),
            item,
            NetworkSync::default(),
            Tag::new(&entry.name),
            SpawnedResourceNode {
                spawn_id: component.spawn_id.clone(),
                resource_kind: entry.resource_kind.clone(),
            },
            SpawnedEntityLink {
                spawn_id: component.spawn_id.clone(),
                spawner_entity,
            },
        ))
        .id();

    match world.get_resource_mut::<EntityMappingManager>() {
        Some(mut mapping) => {
            let serial = mapping.register_item(node);
            world.entity_mut(node).insert(NetworkSerial::new(serial));
        }
        None => {
            debug!("EntityMappingManager 未初始化，生成的資源點 {node:?} 未取得網路序列號");
        }
    }

    Ok(node)
}

fn is_banker_npc(spawn_id: &str, name: &str) -> bool {
    let id_lower = spawn_id.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    id_lower.contains("banker") || name_lower.contains("banker") || name.contains("銀行員")
}

fn is_guard_npc(spawn_id: &str, name: &str) -> bool {
    spawn_id.to_ascii_lowercase().contains("guard") || is_guard_npc_name(name)
}

fn is_stablemaster_npc(spawn_id: &str, name: &str) -> bool {
    let id_lower = spawn_id.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    id_lower.contains("stablemaster")
        || id_lower.contains("animaltrainer")
        || name_lower.contains("stablemaster")
        || name_lower.contains("animaltrainer")
        || name_lower.contains("animal trainer")
        || name.contains("馴獸師")
        || name.contains("馬廄")
}

fn is_trainer_npc(spawn_id: &str, name: &str) -> bool {
    if is_stablemaster_npc(spawn_id, name) {
        return false;
    }
    let id_lower = spawn_id.to_ascii_lowercase();
    let name_lower = name.to_ascii_lowercase();
    id_lower.contains("trainer") || name_lower.contains("trainer") || name.contains("訓練師")
}

/// 冪等確保合資格 NPC（含 `Vendor`、`Banker`、`Healer`、`Trainer`、`Stablemaster` 與類人城鎮 NPC）
/// 具備對應 [`FunctionalNpc`]、非空 [`VendorInventoryComponent`] 與 [`VendorPresetHint`]。
/// 透過 [`vendor::can_mount_vendor_inventory`] 單一權威嚴格排除守衛／任務／玩家／召喚／可馴服／
/// 排除名稱與非類人怪物或動物，且絕不覆寫既有非空商店庫存。
pub(crate) fn ensure_spawner_vendor_inventory(
    world: &mut World,
    spawner: Option<&SpawnerComponent>,
    entity: Entity,
) -> bool {
    if !can_mount_vendor_inventory(world, entity) {
        return false;
    }

    let Ok(entity_ref) = world.get_entity(entity) else {
        return false;
    };

    let existing_fnpc = entity_ref.get::<FunctionalNpc>();
    let existing_role = existing_fnpc.map(FunctionalNpc::role);
    let has_banker = entity_ref.contains::<Banker>();
    let has_healer = entity_ref.contains::<HealerComponent>();
    let has_trainer = entity_ref.contains::<SkillTrainer>();
    let has_stable = entity_ref.contains::<StablemasterComponent>();

    let mobile_name = entity_ref
        .get::<Mobile>()
        .and_then(|m| m.name_mod.as_deref())
        .map(str::to_string);
    let tag_name = entity_ref.get::<Tag>().map(|t| t.0.clone());
    let fnpc_display = existing_fnpc.map(|f| f.display_name().to_string());
    let hint_preset = entity_ref
        .get::<VendorPresetHint>()
        .and_then(|h| VendorPreset::from_str_name(&h.0));
    let spawner_entry_name = spawner.and_then(|s| {
        (s.entries.len() == 1).then(|| s.entries[0].name.clone())
    });

    let target_role = existing_role.unwrap_or_else(|| {
        if has_banker {
            FunctionalNpcRole::Banker
        } else if has_healer {
            FunctionalNpcRole::Healer
        } else if has_trainer {
            FunctionalNpcRole::Trainer
        } else if has_stable {
            FunctionalNpcRole::Stablemaster
        } else {
            FunctionalNpcRole::Vendor
        }
    });

    let preset = match target_role {
        FunctionalNpcRole::Banker => hint_preset.unwrap_or(VendorPreset::Banker),
        FunctionalNpcRole::Healer => hint_preset.unwrap_or(VendorPreset::Healer),
        FunctionalNpcRole::Trainer => hint_preset.unwrap_or(VendorPreset::Trainer),
        FunctionalNpcRole::Stablemaster => hint_preset.unwrap_or(VendorPreset::Stablemaster),
        FunctionalNpcRole::Vendor => hint_preset
            .or_else(|| fnpc_display.as_deref().and_then(preset_from_alias))
            .or_else(|| tag_name.as_deref().and_then(preset_from_alias))
            .or_else(|| spawner_entry_name.as_deref().and_then(preset_from_alias))
            .or_else(|| mobile_name.as_deref().and_then(preset_from_alias))
            .unwrap_or(VendorPreset::Provisioner),
        FunctionalNpcRole::QuestGiver | FunctionalNpcRole::Guard => return false,
    };

    let needs_fnpc = existing_role.is_none();
    let mut entity_mut = world.entity_mut(entity);
    let mounted = ensure_vendor_inventory_with_preset(&mut entity_mut, preset);
    if needs_fnpc {
        let display_name = mobile_name
            .or(tag_name)
            .or(spawner_entry_name)
            .unwrap_or_else(|| preset.as_str().to_string());
        entity_mut.insert(FunctionalNpc::new(target_role, display_name));
    }
    let _ = ensure_vendor_shop_containers(world, entity);
    mounted || needs_fnpc
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NpcRace {
    Human,
    Elf,
    Gargoyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NpcGender {
    Male,
    Female,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NpcProfession {
    Banker,
    Guard,
    Mage,
    Healer,
    Blacksmith,
    Trainer,
    Fighter,
    Farmer,
    Rancher,
    Fisher,
    Waiter,
    Cook,
    Tailor,
    Carpenter,
    Tinker,
    Alchemist,
    Bard,
    TownCrier,
    Noble,
    Merchant,
    Townsfolk,
}

fn race_from_body_id(body_id: u16) -> NpcRace {
    match body_id {
        605 | 606 => NpcRace::Elf,
        666 | 667 => NpcRace::Gargoyle,
        _ => NpcRace::Human,
    }
}

fn gender_from_body_id(body_id: u16) -> NpcGender {
    match body_id {
        401 | 606 | 667 => NpcGender::Female,
        _ => NpcGender::Male,
    }
}

/// UO 固定 30-byte ASCII 名稱欄位可用最大位元組數（預留 1 byte NUL 結尾）
const MAX_UO_ASCII_NAME_LEN: usize = 29;

/// 內建純 ASCII 經典 UO 人名回退池（當 `data/reference/names.toml` 不可用時使用）
const FALLBACK_MALE_NAMES: &[&str] = &[
    "Aldric", "Arthur", "Cedric", "Dorian", "Edmund", "Garrick", "Henrik", "Julian", "Marcus",
    "Roland", "Theron", "Victor",
];
const FALLBACK_FEMALE_NAMES: &[&str] = &[
    "Abigail",
    "Beatrice",
    "Clara",
    "Elena",
    "Freya",
    "Gwendolyn",
    "Helena",
    "Isolde",
    "Lydia",
    "Miriam",
    "Rowena",
    "Valeria",
];
const FALLBACK_ELF_MALE_NAMES: &[&str] = &[
    "Arnen", "Azayn", "Coribrar", "Daegalen", "Elwing", "Laeroll", "Nemin", "Ormaen",
];
const FALLBACK_ELF_FEMALE_NAMES: &[&str] = &[
    "Besran", "Fiaro", "Fisonna", "Ilithia", "Jealian", "Nelfael", "Silivin", "Versal",
];
const FALLBACK_GARGOYLE_MALE_NAMES: &[&str] = &[
    "Bolesh",
    "Foranamo",
    "Naxatilor",
    "Teregus",
    "Valkadesh",
    "Zoterios",
];
const FALLBACK_GARGOYLE_FEMALE_NAMES: &[&str] = &[
    "Ansikart", "Betra", "Forskis", "Khalora", "Quaeven", "Silamo",
];

#[derive(Debug, Deserialize)]
struct NamesTomlFile {
    #[serde(default)]
    name_lists: Vec<NameListSection>,
}

#[derive(Debug, Deserialize)]
struct NameListSection {
    category: String,
    #[serde(default)]
    names: Vec<String>,
}

struct NpcNamePool {
    human_male: Vec<String>,
    human_female: Vec<String>,
    elf_male: Vec<String>,
    elf_female: Vec<String>,
    gargoyle_male: Vec<String>,
    gargoyle_female: Vec<String>,
}

impl NpcNamePool {
    fn fallback() -> Self {
        let to_vec = |slice: &[&str]| slice.iter().map(|s| (*s).to_string()).collect();
        Self {
            human_male: to_vec(FALLBACK_MALE_NAMES),
            human_female: to_vec(FALLBACK_FEMALE_NAMES),
            elf_male: to_vec(FALLBACK_ELF_MALE_NAMES),
            elf_female: to_vec(FALLBACK_ELF_FEMALE_NAMES),
            gargoyle_male: to_vec(FALLBACK_GARGOYLE_MALE_NAMES),
            gargoyle_female: to_vec(FALLBACK_GARGOYLE_FEMALE_NAMES),
        }
    }

    fn load_from_default_path() -> Self {
        let mut pool = Self::fallback();
        let Ok(content) = std::fs::read_to_string("data/reference/names.toml") else {
            return pool;
        };
        let Ok(parsed) = toml::from_str::<NamesTomlFile>(&content) else {
            return pool;
        };
        for section in parsed.name_lists {
            let cleaned: Vec<String> = section
                .names
                .into_iter()
                .filter_map(|raw| {
                    let s = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !s.is_empty() && s.is_ascii() && s.len() <= 16 {
                        Some(s)
                    } else {
                        None
                    }
                })
                .collect();
            if cleaned.is_empty() {
                continue;
            }
            match section.category.trim().to_ascii_lowercase().as_str() {
                "male" => pool.human_male = cleaned,
                "female" => pool.human_female = cleaned,
                "elf male" => pool.elf_male = cleaned,
                "elf female" => pool.elf_female = cleaned,
                "gargoyle male" => pool.gargoyle_male = cleaned,
                "gargoyle female" => pool.gargoyle_female = cleaned,
                _ => {}
            }
        }
        pool
    }

    fn pick(&self, race: NpcRace, gender: NpcGender, rng: &mut impl Rng) -> &str {
        let list = match (race, gender) {
            (NpcRace::Human, NpcGender::Male) => &self.human_male,
            (NpcRace::Human, NpcGender::Female) => &self.human_female,
            (NpcRace::Elf, NpcGender::Male) => &self.elf_male,
            (NpcRace::Elf, NpcGender::Female) => &self.elf_female,
            (NpcRace::Gargoyle, NpcGender::Male) => &self.gargoyle_male,
            (NpcRace::Gargoyle, NpcGender::Female) => &self.gargoyle_female,
        };
        if list.is_empty() {
            return "Aldric";
        }
        let idx = rng.gen_range(0..list.len());
        list.get(idx).map(String::as_str).unwrap_or("Aldric")
    }
}

fn npc_name_pool() -> &'static NpcNamePool {
    static POOL: OnceLock<NpcNamePool> = OnceLock::new();
    POOL.get_or_init(NpcNamePool::load_from_default_path)
}

/// 將 NPC 的「人名」與「職業」組裝為 UO 標準顯示格式（`"<人名> the <職業>"`）。
///
/// - 兩者皆具備時組合為 `"{person} the {profession}"`，超出 29 ASCII bytes 時降級為
///   `"{person}, {profession}"` 並安全截斷，確保符合 `0x98` / `0x11` 固定 30-byte 欄位。
/// - 若 `person_name` 已含職業組合或與職業重複，則直接保留不再重複疊加。
/// - 任一欄位缺失時安全回退為另一欄位；兩者皆空時回退為 `"Townsfolk"`。
pub(crate) fn format_npc_name_with_profession(person_name: &str, profession_label: &str) -> String {
    let person = sanitize_ascii_token(person_name);
    let profession = sanitize_ascii_token(profession_label);
    let combined = match (person.is_empty(), profession.is_empty()) {
        (false, false) => {
            let person_lower = person.to_ascii_lowercase();
            let prof_lower = profession.to_ascii_lowercase();
            if person_lower.contains(" the ")
                || person_lower == prof_lower
                || person_lower.ends_with(&format!(" {prof_lower}"))
                || person_lower.ends_with(&format!(", {prof_lower}"))
            {
                person
            } else {
                let full = format!("{person} the {profession}");
                if full.len() <= MAX_UO_ASCII_NAME_LEN {
                    full
                } else {
                    format!("{person}, {profession}")
                }
            }
        }
        (false, true) => person,
        (true, false) => profession,
        (true, true) => "Townsfolk".to_string(),
    };
    let truncated = truncate_ascii_name(&combined, MAX_UO_ASCII_NAME_LEN);
    let trimmed = truncated
        .trim_end_matches(|c: char| c.is_ascii_whitespace() || c == ',')
        .trim()
        .to_string();
    if trimmed.is_empty() {
        "Townsfolk".to_string()
    } else {
        trimmed
    }
}

fn sanitize_ascii_token(input: &str) -> String {
    input
        .split_whitespace()
        .map(|part| {
            part.chars()
                .filter(|ch| ch.is_ascii() && !ch.is_ascii_control())
                .collect::<String>()
        })
        .filter(|part| !part.is_empty() && part.is_ascii())
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_ascii_name(input: &str, max_len: usize) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        if !ch.is_ascii() || ch.is_ascii_control() {
            continue;
        }
        if out.len() >= max_len {
            break;
        }
        out.push(ch);
    }
    out.trim()
        .trim_end_matches(|c: char| c.is_ascii_whitespace() || c == ',')
        .trim()
        .to_string()
}

/// 將 PascalCase / CamelCase 純 ASCII 識別字拆為空白分隔詞（例如 `GabrielPiete` → `Gabriel Piete`）。
fn split_pascal_ascii(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return String::new();
    }
    if trimmed.contains(' ') {
        return sanitize_ascii_token(trimmed);
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            continue;
        }
        if i > 0
            && ch.is_ascii_uppercase()
            && let Some(&prev) = chars.get(i - 1)
            && prev.is_ascii_lowercase()
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
        if out.is_empty() || out.ends_with(' ') {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// 依 `spawn_id` 與 `raw_name` 解析類人 NPC 的職業顯示名稱，並標示 `raw_name` 本身是否已為角色專有名字。
///
/// 回傳 `(profession_label, explicit_person_name)`：
/// - 若 `raw_name` 為職業稱謂（如 `"銀行員"`、`"Blacksmith"`、`"tinkerguildmaster"`），回傳 `(職業, None)`；
/// - 若 `raw_name` 為具名角色（如 `"Emilio"`、`"GabrielPiete"`），回傳 `(推斷職業, Some("Gabriel Piete"))`。
fn resolve_npc_profession_and_person(
    spawn_id: &str,
    raw_name: &str,
) -> (&'static str, Option<String>) {
    let trimmed = raw_name.trim();
    let lower = trimmed.to_ascii_lowercase();

    // 1. 優先精準匹配明確的中文或英文職業稱謂
    let exact_profession: Option<&'static str> = match trimmed {
        "銀行員" => Some("Banker"),
        "城鎮守衛" | "警衛" | "衛兵" => Some("Guard"),
        "治療師" => Some("Healer"),
        "法師公會供應商" => Some("Mage"),
        "鐵匠" => Some("Blacksmith"),
        "雜貨商" => Some("Provisioner"),
        "商人" => Some("Merchant"),
        "馴獸師" => Some("Animal Trainer"),
        "劍術訓練師" => Some("Sword Trainer"),
        "魔法訓練師" => Some("Magery Trainer"),
        "解剖學訓練師" => Some("Anatomy Trainer"),
        _ => match lower.as_str() {
            "banker" | "bankercamp" => Some("Banker"),
            "guard" | "orderguard" | "chaosguard" | "haochisguardsman" | "divineguardian" => {
                Some("Guard")
            }
            "healer" | "healercamp" | "wanderinghealer" | "evilhealer" | "evilwanderinghealer" => {
                Some("Healer")
            }
            "blacksmith" | "weaponsmith" => Some("Blacksmith"),
            "blacksmithguildmaster" => Some("Smith Master"),
            "armorer" | "armourer" => Some("Armorer"),
            "mage" | "escortablemage" | "hiremage" => Some("Mage"),
            "mageguildmaster" => Some("Mage Master"),
            "necromancer" => Some("Necromancer"),
            "scribe" => Some("Scribe"),
            "provisioner" => Some("Provisioner"),
            "merchant" | "vendor" | "keeper" => Some("Merchant"),
            "animaltrainer" | "stablemaster" => Some("Animal Trainer"),
            "tinkerguildmaster" => Some("Tinker Master"),
            "tinker" => Some("Tinker"),
            "tailorguildmaster" => Some("Tailor Master"),
            "tailor" | "weaver" | "seamstress" => Some("Tailor"),
            "tanner" => Some("Tanner"),
            "furtrader" => Some("Furtrader"),
            "cobbler" => Some("Cobbler"),
            "fisherguildmaster" => Some("Fisher Master"),
            "fisherman" | "fisher" => Some("Fisherman"),
            "shipwright" => Some("Shipwright"),
            "harbormaster" => Some("Harbor Master"),
            "hiresailor" | "sailor" => Some("Sailor"),
            "farmer" | "peasant" => Some("Farmer"),
            "miller" => Some("Miller"),
            "rancher" | "shepherd" | "beekeeper" => Some("Rancher"),
            "cook" => Some("Cook"),
            "baker" => Some("Baker"),
            "butcher" => Some("Butcher"),
            "waiter" | "barkeep" | "innkeeper" => Some("Innkeeper"),
            "waitress" | "barmaid" => Some("Waitress"),
            "carpenter" => Some("Carpenter"),
            "bowyer" => Some("Bowyer"),
            "architect" => Some("Architect"),
            "stonecrafter" => Some("Stonecrafter"),
            "miner" => Some("Miner"),
            "alchemist" | "greengoblinalchemist" => Some("Alchemist"),
            "herbalist" => Some("Herbalist"),
            "veterinarian" => Some("Veterinarian"),
            "bard" | "hirebard" | "hirebardarcher" | "impresario" => Some("Bard"),
            "towncrier" => Some("Town Crier"),
            "mapmaker" => Some("Mapmaker"),
            "noble" | "bride" | "jeweler" | "realestatebroker" => Some("Noble"),
            "hirefighter" | "fighter" | "warrior" | "seekerofadventure" => Some("Fighter"),
            "hireranger" | "hirerangerarcher" | "ranger" => Some("Ranger"),
            "hirethief" | "thief" => Some("Thief"),
            "paladin" => Some("Paladin"),
            _ => None,
        },
    };
    if let Some(prof) = exact_profession {
        return (prof, None);
    }

    // 2. 依關鍵字判斷是否仍為職業複合名（例如包含 vendor / trainer / guildmaster / guard / mage）
    let looks_like_role_title = !trimmed.is_ascii()
        || lower.starts_with("0x")
        || [
            "banker",
            "guard",
            "healer",
            "blacksmith",
            "weaponsmith",
            "armorer",
            "trainer",
            "guildmaster",
            "vendor",
            "merchant",
            "provisioner",
            "mage",
            "fighter",
            "ranger",
            "paladin",
            "farmer",
            "peasant",
            "tailor",
            "tanner",
            "tinker",
            "carpenter",
            "alchemist",
            "herbalist",
            "cook",
            "baker",
            "butcher",
            "bard",
            "noble",
            "sailor",
            "fisher",
            "shipwright",
            "towncrier",
            "mapmaker",
            "waiter",
            "waitress",
            "barmaid",
            "barkeep",
            "innkeeper",
            "keeper",
            "hire",
            "escortable",
            "seeker",
        ]
        .iter()
        .any(|kw| lower.contains(kw));

    let prof_label = profession_display_label(infer_npc_profession(spawn_id, trimmed));
    if looks_like_role_title {
        (prof_label, None)
    } else {
        let person = split_pascal_ascii(trimmed);
        if person.is_empty() {
            (prof_label, None)
        } else {
            (prof_label, Some(person))
        }
    }
}

fn profession_display_label(profession: NpcProfession) -> &'static str {
    match profession {
        NpcProfession::Banker => "Banker",
        NpcProfession::Guard => "Guard",
        NpcProfession::Mage => "Mage",
        NpcProfession::Healer => "Healer",
        NpcProfession::Blacksmith => "Blacksmith",
        NpcProfession::Trainer => "Trainer",
        NpcProfession::Fighter => "Fighter",
        NpcProfession::Farmer => "Farmer",
        NpcProfession::Rancher => "Rancher",
        NpcProfession::Fisher => "Fisherman",
        NpcProfession::Waiter => "Innkeeper",
        NpcProfession::Cook => "Cook",
        NpcProfession::Tailor => "Tailor",
        NpcProfession::Carpenter => "Carpenter",
        NpcProfession::Tinker => "Tinker",
        NpcProfession::Alchemist => "Alchemist",
        NpcProfession::Bard => "Bard",
        NpcProfession::TownCrier => "Town Crier",
        NpcProfession::Noble => "Noble",
        NpcProfession::Merchant => "Merchant",
        NpcProfession::Townsfolk => "Townsfolk",
    }
}

/// 為類人 NPC 生成同時包含「人名」與「職業」的顯示名稱（例如 `"Aldric the Banker"`）。
pub(crate) fn generate_npc_display_name(
    body_id: u16,
    spawn_id: &str,
    raw_name: &str,
    rng: &mut impl Rng,
) -> String {
    let (profession_label, explicit_person) = resolve_npc_profession_and_person(spawn_id, raw_name);
    let person_name = explicit_person.unwrap_or_else(|| {
        let race = race_from_body_id(body_id);
        let gender = gender_from_body_id(body_id);
        npc_name_pool().pick(race, gender, rng).to_string()
    });
    format_npc_name_with_profession(&person_name, profession_label)
}

/// 依 `FunctionalNpc` 提供的原始名稱與職業稱謂，安全組裝顯示名稱（缺項時安全回退不留空白）。
pub(crate) fn format_functional_npc_display_name(raw_name: &str, profession_label: &str) -> String {
    let trimmed = raw_name.trim();
    let prof = sanitize_ascii_token(profession_label);
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return if prof.is_empty() {
            "Townsfolk".to_string()
        } else {
            truncate_ascii_name(&prof, MAX_UO_ASCII_NAME_LEN)
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.contains(" the ") || lower.contains(", ") {
        let clean = sanitize_ascii_token(trimmed);
        return if clean.is_empty() {
            if prof.is_empty() {
                "Townsfolk".to_string()
            } else {
                truncate_ascii_name(&prof, MAX_UO_ASCII_NAME_LEN)
            }
        } else {
            truncate_ascii_name(&clean, MAX_UO_ASCII_NAME_LEN)
        };
    }

    let (_, explicit_person) = resolve_npc_profession_and_person("", trimmed);
    if let Some(person) = explicit_person {
        return format_npc_name_with_profession(&person, &prof);
    }

    if !prof.is_empty() {
        truncate_ascii_name(&prof, MAX_UO_ASCII_NAME_LEN)
    } else {
        let clean = sanitize_ascii_token(trimmed);
        if clean.is_empty() {
            "Townsfolk".to_string()
        } else {
            truncate_ascii_name(&clean, MAX_UO_ASCII_NAME_LEN)
        }
    }
}

/// 補齊從休眠存檔還原之類人 NPC 顯示名稱，確保同時具備人名與職業。
pub(crate) fn ensure_restored_humanoid_name(
    existing_name_mod: Option<&str>,
    spawn_id: &str,
    entity_name: &str,
    functional_npc: Option<(&str, &str)>,
    body_id: u16,
    rng: &mut impl Rng,
) -> String {
    if let Some(existing) = existing_name_mod.map(str::trim).filter(|s| !s.is_empty())
        && existing.is_ascii()
    {
        let clean = sanitize_ascii_token(existing);
        let lower = clean.to_ascii_lowercase();
        if lower.contains(" the ") || lower.contains(", ") {
            let normalized = truncate_ascii_name(&clean, MAX_UO_ASCII_NAME_LEN);
            if !normalized.is_empty() {
                return normalized;
            }
        }

        let (_, explicit_person) = resolve_npc_profession_and_person(spawn_id, &clean);
        if let Some(person) = explicit_person {
            let prof_label = functional_npc
                .map(|(_, p)| sanitize_ascii_token(p))
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| {
                    resolve_npc_profession_and_person(spawn_id, entity_name)
                        .0
                        .to_string()
                });
            return format_npc_name_with_profession(&person, &prof_label);
        }
    }

    if let Some((fn_name, fn_prof)) = functional_npc {
        let trimmed_fn = fn_name.trim();
        if !trimmed_fn.is_empty()
            && trimmed_fn.is_ascii()
            && let (_, Some(person)) = resolve_npc_profession_and_person(spawn_id, trimmed_fn)
        {
            return format_npc_name_with_profession(&person, fn_prof);
        }
        let prof_fallback = if !fn_prof.trim().is_empty() {
            fn_prof
        } else {
            resolve_npc_profession_and_person(spawn_id, entity_name).0
        };
        let race = race_from_body_id(body_id);
        let gender = gender_from_body_id(body_id);
        let person_name = npc_name_pool().pick(race, gender, rng);
        return format_npc_name_with_profession(person_name, prof_fallback);
    }

    generate_npc_display_name(body_id, spawn_id, entity_name, rng)
}

fn infer_npc_profession(spawn_id: &str, name: &str) -> NpcProfession {
    let id_lower = spawn_id.to_ascii_lowercase();
    let n_lower = name.to_ascii_lowercase();
    if id_lower.contains("banker") || n_lower.contains("banker") || name.contains("銀行") {
        NpcProfession::Banker
    } else if id_lower.contains("guard") || n_lower.contains("guard") || name.contains("衛兵") {
        NpcProfession::Guard
    } else if id_lower.contains("mage")
        || n_lower.contains("mage")
        || n_lower.contains("necromancer")
        || n_lower.contains("scribe")
        || n_lower == "hawkwind2"
        || name.contains("法師")
        || name.contains("魔法")
    {
        NpcProfession::Mage
    } else if id_lower.contains("healer") || n_lower.contains("healer") || name.contains("治療") {
        NpcProfession::Healer
    } else if id_lower.contains("blacksmith")
        || n_lower.contains("blacksmith")
        || n_lower.contains("weaponsmith")
        || n_lower.contains("armorer")
        || name.contains("鐵匠")
    {
        NpcProfession::Blacksmith
    } else if id_lower.contains("trainer")
        || n_lower.contains("trainer")
        || n_lower.contains("guildmaster")
        || name.contains("訓練師")
        || name.contains("馴獸師")
    {
        NpcProfession::Trainer
    } else if n_lower.contains("fighter")
        || n_lower.contains("paladin")
        || n_lower.contains("ranger")
        || n_lower.contains("warrior")
        || n_lower.contains("seekerofadventure")
    {
        NpcProfession::Fighter
    } else if n_lower.contains("farmer")
        || n_lower.contains("peasant")
        || n_lower.contains("miller")
        || name.contains("農夫")
    {
        NpcProfession::Farmer
    } else if n_lower.contains("rancher")
        || n_lower.contains("shepherd")
        || n_lower.contains("beekeeper")
        || n_lower.contains("stablemaster")
    {
        NpcProfession::Rancher
    } else if n_lower.contains("fisher")
        || n_lower.contains("sailor")
        || n_lower.contains("shipwright")
    {
        NpcProfession::Fisher
    } else if n_lower.contains("waiter")
        || n_lower.contains("waitress")
        || n_lower.contains("barmaid")
        || n_lower.contains("barkeep")
    {
        NpcProfession::Waiter
    } else if n_lower.contains("cook") || n_lower.contains("baker") || n_lower.contains("butcher") {
        NpcProfession::Cook
    } else if n_lower.contains("tailor")
        || n_lower.contains("weaver")
        || n_lower.contains("seamstress")
        || n_lower.contains("tanner")
        || n_lower.contains("furtrader")
        || n_lower.contains("cobbler")
    {
        NpcProfession::Tailor
    } else if n_lower.contains("carpenter")
        || n_lower.contains("bowyer")
        || n_lower.contains("architect")
        || n_lower.contains("stonecrafter")
    {
        NpcProfession::Carpenter
    } else if n_lower.contains("tinker") || n_lower.contains("miner") {
        NpcProfession::Tinker
    } else if n_lower.contains("alchemist")
        || n_lower.contains("herbalist")
        || n_lower.contains("veterinarian")
    {
        NpcProfession::Alchemist
    } else if n_lower.contains("bard") || n_lower.contains("artist") || n_lower.contains("actor") {
        NpcProfession::Bard
    } else if n_lower.contains("towncrier") {
        NpcProfession::TownCrier
    } else if n_lower.contains("noble")
        || n_lower.contains("bride")
        || n_lower.contains("realestate")
        || n_lower.contains("realest")
        || n_lower.contains("jeweler")
    {
        NpcProfession::Noble
    } else if n_lower.contains("vendor")
        || n_lower.contains("merchant")
        || n_lower.contains("provisioner")
        || n_lower.contains("mapmaker")
        || n_lower.contains("keeper")
        || name.contains("商")
    {
        NpcProfession::Merchant
    } else {
        NpcProfession::Townsfolk
    }
}

fn pick_race_skin_hue(race: NpcRace, rng: &mut impl Rng) -> u16 {
    const HUMAN_SKINS: [u16; 10] = [
        0x83EA, 0x83EB, 0x83EC, 0x83EE, 0x83F0, 0x83F4, 0x83F8, 0x8400, 0x8408, 0x8412,
    ];
    const ELF_SKINS: [u16; 8] = [
        0x0353, 0x0354, 0x0355, 0x0356, 0x0383, 0x0384, 0x04A7, 0x04A8,
    ];
    const GARGOYLE_SKINS: [u16; 6] = [0x06DB, 0x06DC, 0x06DD, 0x06DE, 0x06DF, 0x06E0];
    match race {
        NpcRace::Human => HUMAN_SKINS[rng.gen_range(0..HUMAN_SKINS.len())],
        NpcRace::Elf => ELF_SKINS[rng.gen_range(0..ELF_SKINS.len())],
        NpcRace::Gargoyle => GARGOYLE_SKINS[rng.gen_range(0..GARGOYLE_SKINS.len())],
    }
}

fn pick_hair_hue(race: NpcRace, rng: &mut impl Rng) -> u16 {
    const HUMAN_HAIR_HUES: [u16; 10] = [
        0x044E, 0x044F, 0x0452, 0x0455, 0x0459, 0x0460, 0x0467, 0x0470, 0x047D, 0x03B2,
    ];
    const ELF_HAIR_HUES: [u16; 8] = [
        0x0034, 0x0035, 0x0386, 0x047E, 0x0482, 0x0489, 0x08FD, 0x0904,
    ];
    const GARGOYLE_HORN_HUES: [u16; 4] = [0x0709, 0x070A, 0x0711, 0x0455];
    match race {
        NpcRace::Human => HUMAN_HAIR_HUES[rng.gen_range(0..HUMAN_HAIR_HUES.len())],
        NpcRace::Elf => ELF_HAIR_HUES[rng.gen_range(0..ELF_HAIR_HUES.len())],
        NpcRace::Gargoyle => GARGOYLE_HORN_HUES[rng.gen_range(0..GARGOYLE_HORN_HUES.len())],
    }
}

fn pick_cloth_hue(rng: &mut impl Rng) -> u16 {
    const CLOTH_HUES: [u16; 16] = [
        0x0017, 0x0022, 0x0033, 0x003B, 0x0044, 0x0053, 0x0062, 0x0158, 0x01BB, 0x023D, 0x02E1,
        0x0350, 0x03B2, 0x044C, 0x0482, 0x059B,
    ];
    CLOTH_HUES[rng.gen_range(0..CLOTH_HUES.len())]
}

/// 依種族、膚色、性別與職業差異化生成類人 NPC 的 `(effective_body_id, skin_hue, equipment)`
pub(crate) fn build_varied_humanoid_appearance(
    base_body_id: u16,
    entry_hue: u16,
    spawn_id: &str,
    name: &str,
    rng: &mut impl Rng,
) -> (u16, u16, Vec<SpawnEquipmentEntry>) {
    let profession = infer_npc_profession(spawn_id, name);
    let n_lower = name.to_ascii_lowercase();

    // 1. 決定種族（保留明確的精靈／石像鬼設定；部分城鎮職業可自然出現精靈 NPC）
    let race = match base_body_id {
        605 | 606 => NpcRace::Elf,
        666 | 667 => NpcRace::Gargoyle,
        _ => {
            let allow_elf_variant = matches!(
                profession,
                NpcProfession::Mage
                    | NpcProfession::Healer
                    | NpcProfession::Tailor
                    | NpcProfession::Bard
                    | NpcProfession::Tinker
            );
            if allow_elf_variant && rng.gen_range(0..100) < 15 {
                NpcRace::Elf
            } else {
                NpcRace::Human
            }
        }
    };

    // 2. 決定性別（依明確女性／男性稱謂或隨機 50/50 分配）
    let gender = if matches!(base_body_id, 401 | 606 | 667)
        || n_lower.contains("waitress")
        || n_lower.contains("barmaid")
        || n_lower.contains("seamstress")
        || n_lower == "bride"
    {
        NpcGender::Female
    } else if n_lower == "bridegroom"
        || (matches!(profession, NpcProfession::Guard) && rng.gen_range(0..100) < 75)
        || rng.gen_bool(0.5)
    {
        NpcGender::Male
    } else {
        NpcGender::Female
    };

    let effective_body_id = match (race, gender) {
        (NpcRace::Human, NpcGender::Male) => 400,
        (NpcRace::Human, NpcGender::Female) => 401,
        (NpcRace::Elf, NpcGender::Male) => 605,
        (NpcRace::Elf, NpcGender::Female) => 606,
        (NpcRace::Gargoyle, NpcGender::Male) => 666,
        (NpcRace::Gargoyle, NpcGender::Female) => 667,
    };

    let skin_hue = if entry_hue == 0 {
        pick_race_skin_hue(race, rng)
    } else {
        entry_hue
    };
    let hair_hue = pick_hair_hue(race, rng);

    let mut items = Vec::new();

    // 3. 依種族與性別挑選多樣化髮型／鬍鬚／角飾
    match (race, gender) {
        (NpcRace::Human, NpcGender::Male) => {
            const MALE_HAIRS: [u16; 9] = [
                0x203B, 0x203C, 0x203D, 0x2044, 0x2045, 0x2047, 0x2048, 0x2049, 0x204A,
            ];
            if rng.gen_range(0..10) > 0 {
                items.push(SpawnEquipmentEntry {
                    item_id: MALE_HAIRS[rng.gen_range(0..MALE_HAIRS.len())],
                    layer: layer::HAIR,
                    hue: hair_hue,
                });
            }
            const BEARDS: [u16; 5] = [0x203E, 0x203F, 0x2040, 0x2041, 0x204D];
            if rng.gen_range(0..100) < 55 {
                items.push(SpawnEquipmentEntry {
                    item_id: BEARDS[rng.gen_range(0..BEARDS.len())],
                    layer: layer::FACIAL_HAIR,
                    hue: hair_hue,
                });
            }
        }
        (NpcRace::Human, NpcGender::Female) => {
            const FEMALE_HAIRS: [u16; 6] = [0x203C, 0x203D, 0x2045, 0x2046, 0x2047, 0x204A];
            items.push(SpawnEquipmentEntry {
                item_id: FEMALE_HAIRS[rng.gen_range(0..FEMALE_HAIRS.len())],
                layer: layer::HAIR,
                hue: hair_hue,
            });
        }
        (NpcRace::Elf, NpcGender::Male) => {
            const ELF_MALE_HAIRS: [u16; 6] = [0x2FBF, 0x2FC0, 0x2FC1, 0x2FC2, 0x2FCD, 0x2FCF];
            items.push(SpawnEquipmentEntry {
                item_id: ELF_MALE_HAIRS[rng.gen_range(0..ELF_MALE_HAIRS.len())],
                layer: layer::HAIR,
                hue: hair_hue,
            });
        }
        (NpcRace::Elf, NpcGender::Female) => {
            const ELF_FEMALE_HAIRS: [u16; 6] = [0x2FCC, 0x2FCE, 0x2FD0, 0x2FD1, 0x2FC0, 0x2FC2];
            items.push(SpawnEquipmentEntry {
                item_id: ELF_FEMALE_HAIRS[rng.gen_range(0..ELF_FEMALE_HAIRS.len())],
                layer: layer::HAIR,
                hue: hair_hue,
            });
        }
        (NpcRace::Gargoyle, NpcGender::Male) => {
            const GARG_MALE_HORNS: [u16; 4] = [0x4258, 0x4259, 0x425A, 0x425B];
            items.push(SpawnEquipmentEntry {
                item_id: GARG_MALE_HORNS[rng.gen_range(0..GARG_MALE_HORNS.len())],
                layer: layer::HAIR,
                hue: hair_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x42AD,
                layer: layer::FACIAL_HAIR,
                hue: hair_hue,
            });
        }
        (NpcRace::Gargoyle, NpcGender::Female) => {
            const GARG_FEMALE_HORNS: [u16; 2] = [0x4261, 0x4262];
            items.push(SpawnEquipmentEntry {
                item_id: GARG_FEMALE_HORNS[rng.gen_range(0..GARG_FEMALE_HORNS.len())],
                layer: layer::HAIR,
                hue: hair_hue,
            });
        }
    }

    // 4. 依職業與性別配發差異化服飾、色調與職業手持物
    let primary_hue = pick_cloth_hue(rng);
    let secondary_hue = pick_cloth_hue(rng);
    let shoe_hue = if rng.gen_bool(0.5) { 0x044C } else { 0x0386 };
    let lower_body_id = match gender {
        NpcGender::Female if rng.gen_bool(0.55) => 0x1516, // Skirt
        _ => 0x1539,                                       // LongPants
    };

    if race == NpcRace::Gargoyle {
        items.push(SpawnEquipmentEntry {
            item_id: 0x0302, // Gargish Cloth Chest
            layer: layer::INNER_TORSO,
            hue: primary_hue,
        });
        items.push(SpawnEquipmentEntry {
            item_id: 0x0306, // Gargish Cloth Kilt
            layer: layer::OUTER_LEGS,
            hue: secondary_hue,
        });
        items.push(SpawnEquipmentEntry {
            item_id: 0x170D,
            layer: layer::SHOES,
            hue: shoe_hue,
        });
        return (effective_body_id, skin_hue, items);
    }

    match profession {
        NpcProfession::Banker => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1EFD, // FancyShirt
                layer: layer::SHIRT,
                hue: 0x0481,
            });
            items.push(SpawnEquipmentEntry {
                item_id: lower_body_id,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1541, // BodySash
                layer: layer::WAIST,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170F,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Guard => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1415, // PlateChest
                layer: layer::INNER_TORSO,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1411, // PlateLegs
                layer: layer::PANTS,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1410, // PlateArms
                layer: layer::ARMS,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1414, // PlateGloves
                layer: layer::GLOVES,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x140E, // NorseHelm
                layer: layer::HELM,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x143E, // Halberd
                layer: layer::TWO_HANDED,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170B,
                layer: layer::SHOES,
                hue: 0x0386,
            });
        }
        NpcProfession::Mage => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1F03, // Robe
                layer: layer::OUTER_TORSO,
                hue: primary_hue,
            });
            if rng.gen_bool(0.6) {
                items.push(SpawnEquipmentEntry {
                    item_id: 0x1718, // WizardsHat
                    layer: layer::HELM,
                    hue: primary_hue,
                });
            }
            items.push(SpawnEquipmentEntry {
                item_id: 0x0DF0, // BlackStaff
                layer: layer::TWO_HANDED,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170D, // Sandals
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Healer => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1F03, // Robe
                layer: layer::OUTER_TORSO,
                hue: 0x0481,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1515, // Cloak
                layer: layer::CLOAK,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170D,
                layer: layer::SHOES,
                hue: 0x0000,
            });
        }
        NpcProfession::Blacksmith => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1517, // Shirt
                layer: layer::SHIRT,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1539,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x153B, // HalfApron
                layer: layer::WAIST,
                hue: 0x044C,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x13E3, // SmithHammer
                layer: layer::ONE_HANDED,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170B,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Trainer | NpcProfession::Fighter => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x13CC, // LeatherChest
                layer: layer::INNER_TORSO,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1517,
                layer: layer::SHIRT,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1539,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x0F5E, // Broadsword
                layer: layer::ONE_HANDED,
                hue: 0x0000,
            });
            if rng.gen_bool(0.5) {
                items.push(SpawnEquipmentEntry {
                    item_id: 0x1B76, // HeaterShield
                    layer: layer::TWO_HANDED,
                    hue: 0x0000,
                });
            }
            items.push(SpawnEquipmentEntry {
                item_id: 0x170B,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Farmer | NpcProfession::Rancher => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1517,
                layer: layer::SHIRT,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: lower_body_id,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1713, // FloppyHat
                layer: layer::HELM,
                hue: 0x0350,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x0E87, // Pitchfork
                layer: layer::TWO_HANDED,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170B,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Fisher => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1517,
                layer: layer::SHIRT,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x152E, // ShortPants
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x0DC0, // FishingPole
                layer: layer::TWO_HANDED,
                hue: 0x0000,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170D,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Waiter | NpcProfession::Cook => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1EFD,
                layer: layer::SHIRT,
                hue: 0x0481,
            });
            items.push(SpawnEquipmentEntry {
                item_id: lower_body_id,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x153B, // HalfApron
                layer: layer::WAIST,
                hue: 0x0481,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170F,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Noble | NpcProfession::TownCrier | NpcProfession::Bard => {
            items.push(SpawnEquipmentEntry {
                item_id: 0x1EFD, // FancyShirt
                layer: layer::SHIRT,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1F7B, // Doublet
                layer: layer::MIDDLE_TORSO,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: lower_body_id,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1515, // Cloak
                layer: layer::CLOAK,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x171A, // FeatheredHat
                layer: layer::HELM,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1711, // ThighBoots
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Tailor
        | NpcProfession::Carpenter
        | NpcProfession::Tinker
        | NpcProfession::Alchemist
        | NpcProfession::Merchant => {
            let shirt_id = if rng.gen_bool(0.5) { 0x1EFD } else { 0x1517 };
            items.push(SpawnEquipmentEntry {
                item_id: shirt_id,
                layer: layer::SHIRT,
                hue: primary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x1541, // BodySash
                layer: layer::WAIST,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: lower_body_id,
                layer: layer::PANTS,
                hue: secondary_hue,
            });
            items.push(SpawnEquipmentEntry {
                item_id: 0x170F,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
        NpcProfession::Townsfolk => {
            if gender == NpcGender::Female && rng.gen_bool(0.4) {
                items.push(SpawnEquipmentEntry {
                    item_id: 0x1F01, // PlainDress
                    layer: layer::OUTER_TORSO,
                    hue: primary_hue,
                });
            } else {
                items.push(SpawnEquipmentEntry {
                    item_id: 0x1517,
                    layer: layer::SHIRT,
                    hue: primary_hue,
                });
                items.push(SpawnEquipmentEntry {
                    item_id: lower_body_id,
                    layer: layer::PANTS,
                    hue: secondary_hue,
                });
            }
            items.push(SpawnEquipmentEntry {
                item_id: 0x170F,
                layer: layer::SHOES,
                hue: shoe_hue,
            });
        }
    }

    (effective_body_id, skin_hue, items)
}

/// 依人類 NPC 職業／名稱配發預設衣物與髮型（確定性相容介面）
#[allow(dead_code)]
fn default_human_npc_equipment(
    body_id: u16,
    spawn_id: &str,
    name: &str,
) -> Vec<SpawnEquipmentEntry> {
    if !is_humanoid_body(body_id) {
        return Vec::new();
    }
    let mut rng = rand::thread_rng();
    build_varied_humanoid_appearance(body_id, 0, spawn_id, name, &mut rng).2
}

pub(crate) fn attach_npc_equipment(world: &mut World, npc: Entity, specs: &[SpawnEquipmentEntry]) {
    let mut layers = Vec::with_capacity(specs.len());
    for spec in specs {
        let mut item = Item::new(spec.item_id, "NPC Equipment");
        item.color = spec.hue;
        let item_entity = world
            .spawn((
                item,
                ItemLocation::Equipped {
                    owner: npc,
                    layer: spec.layer,
                },
            ))
            .id();
        crate::core::item_network::sync_item_entity_defaults(
            world,
            item_entity,
            Some(spec.layer),
        );
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            let serial = mapping.register_item(item_entity);
            world
                .entity_mut(item_entity)
                .insert(NetworkSerial::new(serial));
        }
        layers.push((spec.layer, item_entity));
    }
    world.entity_mut(npc).insert(PlayerEquipment {
        backpack_entity: None,
        backpack_serial: 0,
        layers,
    });
}

/// 隨機採樣可站立出生位置的最大嘗試次數
const MAX_WALKABLE_SAMPLE_ATTEMPTS: usize = 16;
/// 隨機採樣全數失敗時，環狀備援搜尋半徑上限（避免超大 `home_range` 卡頓）
const MAX_RING_FALLBACK_RANGE: i32 = 16;

fn clamp_coord_to_map(
    map_id: u8,
    raw_x: i32,
    raw_y: i32,
    registry: &MapRegistry,
) -> Result<(u16, u16), String> {
    let facet = MapFacet::from_index(map_id).map_err(|err| err.to_string())?;
    let def = registry.get(facet);
    let max_x = i32::from(def.width().saturating_sub(1));
    let max_y = i32::from(def.height().saturating_sub(1));
    Ok((raw_x.clamp(0, max_x) as u16, raw_y.clamp(0, max_y) as u16))
}

/// 在刷怪半徑內挑選具備合法可站立（或水生生物可游動）表面的座標與落地 Z（依 `MapRegistry` 邊界限縮並避開已佔用格點）
#[allow(clippy::too_many_arguments)]
fn pick_spawn_position(
    world: &World,
    spawn_id: &str,
    map_id: u8,
    center_x: i32,
    center_y: i32,
    range: i32,
    fallback_z: i8,
    prefer_exact_center: bool,
    habitat: CreatureHabitat,
    tile_occupancy: Option<&HashMap<(i32, i32), usize>>,
    rng: &mut impl Rng,
) -> Result<(u16, u16, i8), String> {
    let registry = MapRegistry::new();
    let facet = MapFacet::from_index(map_id).map_err(|err| err.to_string())?;
    let door_blockers = world.get_resource::<DoorBlockers>();
    let house_blockers = world.get_resource::<HouseBlockers>();
    let ship_blockers = world.get_resource::<ShipBlockers>();
    if let Some(assets) = world.get_resource::<SharedAssetManager>() {
        return pick_walkable_spawn_with_assets(
            assets,
            &registry,
            facet,
            spawn_id,
            center_x,
            center_y,
            range,
            fallback_z,
            prefer_exact_center,
            habitat,
            door_blockers,
            house_blockers,
            ship_blockers,
            tile_occupancy,
            rng,
        );
    }
    if let Some(assets) = crate::core::asset_manager::script_assets() {
        return pick_walkable_spawn_with_assets(
            &assets,
            &registry,
            facet,
            spawn_id,
            center_x,
            center_y,
            range,
            fallback_z,
            prefer_exact_center,
            habitat,
            door_blockers,
            house_blockers,
            ship_blockers,
            tile_occupancy,
            rng,
        );
    }
    let tile_count = |x: u16, y: u16| -> usize {
        tile_occupancy
            .and_then(|occ| occ.get(&(i32::from(x), i32::from(y))).copied())
            .unwrap_or(0)
    };
    let effective_range = range.max(1);
    for _ in 0..MAX_WALKABLE_SAMPLE_ATTEMPTS {
        let (x, y) = clamp_coord_to_map(
            map_id,
            center_x + rng.gen_range(-effective_range..=effective_range),
            center_y + rng.gen_range(-effective_range..=effective_range),
            &registry,
        )?;
        if tile_count(x, y) < MAX_MOBILES_PER_TILE {
            return Ok((x, y, fallback_z));
        }
    }
    let (x, y) = clamp_coord_to_map(
        map_id,
        center_x + rng.gen_range(-effective_range..=effective_range),
        center_y + rng.gen_range(-effective_range..=effective_range),
        &registry,
    )?;
    Ok((x, y, fallback_z))
}

#[allow(clippy::too_many_arguments)]
fn pick_walkable_spawn_with_assets(
    assets: &AssetManager,
    registry: &MapRegistry,
    facet: MapFacet,
    spawn_id: &str,
    center_x: i32,
    center_y: i32,
    range: i32,
    fallback_z: i8,
    prefer_exact_center: bool,
    habitat: CreatureHabitat,
    door_blockers: Option<&DoorBlockers>,
    house_blockers: Option<&HouseBlockers>,
    ship_blockers: Option<&ShipBlockers>,
    tile_occupancy: Option<&HashMap<(i32, i32), usize>>,
    rng: &mut impl Rng,
) -> Result<(u16, u16, i8), String> {
    let map_id = facet.as_u8();
    let tile_count = |x: u16, y: u16| -> usize {
        tile_occupancy
            .and_then(|occ| occ.get(&(i32::from(x), i32::from(y))).copied())
            .unwrap_or(0)
    };

    if !assets.has_terrain_map(map_id) {
        let effective_range = range.max(1);
        for _ in 0..MAX_WALKABLE_SAMPLE_ATTEMPTS {
            let (x, y) = clamp_coord_to_map(
                map_id,
                center_x + rng.gen_range(-effective_range..=effective_range),
                center_y + rng.gen_range(-effective_range..=effective_range),
                registry,
            )?;
            if tile_count(x, y) < MAX_MOBILES_PER_TILE {
                return Ok((x, y, fallback_z));
            }
        }
        let (x, y) = clamp_coord_to_map(
            map_id,
            center_x + rng.gen_range(-effective_range..=effective_range),
            center_y + rng.gen_range(-effective_range..=effective_range),
            registry,
        )?;
        return Ok((x, y, fallback_z));
    }

    let tile_blocked_by_world = |x: u16, y: u16| -> bool {
        let ix = i32::from(x);
        let iy = i32::from(y);
        door_blockers.is_some_and(|db| db.is_blocked(ix, iy, map_id))
            || house_blockers.is_some_and(|hb| hb.is_blocked(ix, iy, map_id))
            || (habitat.can_swim()
                && ship_blockers.is_some_and(|sb| sb.ship_at(ix, iy, map_id).is_some()))
    };

    let try_tile = |x: u16, y: u16, enforce_z_drift: bool, max_per_tile: usize| -> Option<i8> {
        if tile_count(x, y) >= max_per_tile || tile_blocked_by_world(x, y) {
            return None;
        }
        let check_drift = |z: i8| -> bool {
            !enforce_z_drift
                || (i32::from(z) - i32::from(fallback_z)).abs() <= MAX_PREFERRED_SPAWN_Z_DRIFT
        };
        let resolve_land = || {
            let z = assets.try_resolve_spawn_z(map_id, x, y, fallback_z)?;
            (check_drift(z) && is_spawn_tile_clear(assets, map_id, x, y, z)).then_some(z)
        };
        let resolve_water = || {
            let z = assets.try_resolve_water_spawn_z(map_id, x, y, fallback_z)?;
            (check_drift(z) && is_water_spawn_tile_clear(assets, map_id, x, y, z)).then_some(z)
        };
        match habitat {
            CreatureHabitat::LandOnly => resolve_land(),
            CreatureHabitat::WaterOnly => resolve_water(),
            CreatureHabitat::Amphibious => match (resolve_land(), resolve_water()) {
                (Some(lz), Some(wz)) => {
                    let ld = (i32::from(lz) - i32::from(fallback_z)).abs();
                    let wd = (i32::from(wz) - i32::from(fallback_z)).abs();
                    if wd < ld || (wd == ld && fallback_z < 0) {
                        Some(wz)
                    } else {
                        Some(lz)
                    }
                }
                (Some(lz), None) => Some(lz),
                (None, Some(wz)) => Some(wz),
                (None, None) => None,
            },
        }
    };

    // 0. 對於單體定點人形 NPC：優先驗證精確基準座標 (center_x, center_y) 且尚未被其他生物佔據
    if prefer_exact_center {
        let (cx, cy) = clamp_coord_to_map(map_id, center_x, center_y, registry)?;
        if let Some(z) = try_tile(cx, cy, true, MAX_MOBILES_PER_TILE) {
            return Ok((cx, cy, z));
        }
        if fallback_z != 0
            && tile_count(cx, cy) < MAX_MOBILES_PER_TILE
            && !tile_blocked_by_world(cx, cy)
            && is_spawn_tile_clear(assets, map_id, cx, cy, fallback_z)
            && assets
                .query_tile(map_id, i32::from(cx), i32::from(cy))
                .is_some_and(|col| {
                    col.land.is_placeholder()
                        && (col.land.flags & (tile_flags::IMPASSABLE | tile_flags::WET)) == 0
                })
        {
            return Ok((cx, cy, fallback_z));
        }
    }

    // 1. 優先隨機取樣與基準高度相近且未被佔用的合法可站立格點
    for _ in 0..MAX_WALKABLE_SAMPLE_ATTEMPTS {
        let (x, y) = clamp_coord_to_map(
            map_id,
            center_x + rng.gen_range(-range..=range),
            center_y + rng.gen_range(-range..=range),
            registry,
        )?;
        if let Some(z) = try_tile(x, y, true, MAX_MOBILES_PER_TILE) {
            return Ok((x, y, z));
        }
    }

    // 2. 在指定 range 內環狀掃描（上限受 MAX_RING_FALLBACK_RANGE 保護，避免超大 home_range 卡頓），優先尋找完全空曠格點
    let ring_in_range = range.min(MAX_RING_FALLBACK_RANGE);
    for r in 0..=ring_in_range {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (x, y) = clamp_coord_to_map(map_id, center_x + dx, center_y + dy, registry)?;
                if let Some(z) = try_tile(x, y, true, MAX_MOBILES_PER_TILE) {
                    return Ok((x, y, z));
                }
            }
        }
    }

    // 3. 若指定 range 內所有合法格點皆已被佔用，挑選 range 內最不擁擠的可站立格點（不越界逸出 range）
    let mut best_in_range: Option<(usize, u16, u16, i8)> = None;
    for r in 0..=ring_in_range {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (x, y) = clamp_coord_to_map(map_id, center_x + dx, center_y + dy, registry)?;
                if let Some(z) = try_tile(x, y, true, usize::MAX) {
                    let cnt = tile_count(x, y);
                    if best_in_range.is_none_or(|(best_cnt, _, _, _)| cnt < best_cnt) {
                        best_in_range = Some((cnt, x, y, z));
                    }
                }
            }
        }
    }
    if let Some((_, x, y, z)) = best_in_range {
        return Ok((x, y, z));
    }

    // 4. 若 range 內完全無可站立表面（例如中心點落於牆體／樹冠），才往外環狀備援搜尋
    let search_range = range.clamp(4, MAX_RING_FALLBACK_RANGE);
    for r in (range + 1)..=search_range {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (x, y) = clamp_coord_to_map(map_id, center_x + dx, center_y + dy, registry)?;
                if let Some(z) = try_tile(x, y, true, MAX_MOBILES_PER_TILE) {
                    return Ok((x, y, z));
                }
            }
        }
    }

    for r in (range + 1)..=search_range {
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (x, y) = clamp_coord_to_map(map_id, center_x + dx, center_y + dy, registry)?;
                if let Some(z) = try_tile(x, y, true, FALLBACK_MAX_MOBILES_PER_TILE) {
                    return Ok((x, y, z));
                }
            }
        }
    }

    if fallback_z == 0 {
        for r in 0..=search_range {
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dy.abs()) != r {
                        continue;
                    }
                    let (x, y) =
                        clamp_coord_to_map(map_id, center_x + dx, center_y + dy, registry)?;
                    if let Some(z) = try_tile(x, y, false, FALLBACK_MAX_MOBILES_PER_TILE) {
                        return Ok((x, y, z));
                    }
                }
            }
        }
    } else {
        let (cx, cy) = clamp_coord_to_map(map_id, center_x, center_y, registry)?;
        if let Some(z) = try_tile(cx, cy, false, FALLBACK_MAX_MOBILES_PER_TILE) {
            return Ok((cx, cy, z));
        }
    }

    let (cx, cy) = clamp_coord_to_map(map_id, center_x, center_y, registry)?;
    let surface_desc = match habitat {
        CreatureHabitat::LandOnly => "合法可站立且未擁擠的表面",
        CreatureHabitat::WaterOnly => "合法可游動且未擁擠的水域表面",
        CreatureHabitat::Amphibious => "合法可站立／游動且未擁擠的表面",
    };
    Err(format!(
        "刷怪點 '{}' 搜尋半徑 {} 內無{}（中心 {}, {}, map={}），放棄生成",
        spawn_id, search_range, surface_desc, cx, cy, map_id
    ))
}

/// 額外檢查目標格點於 `z` 高度（含身體淨空 `[z, z + PLAYER_HEIGHT)`）是否遭到 `WALL`／`IMPASSABLE`／`ROOF`／`FOLIAGE` 阻擋或誤站牆頂
pub(crate) fn is_spawn_tile_clear(
    assets: &AssetManager,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
) -> bool {
    let Some(column) = assets.query_tile(map_id, i32::from(x), i32::from(y)) else {
        return false;
    };
    let iz = i32::from(z);
    let head_z = iz + PLAYER_HEIGHT;
    let has_explicit_surface = AssetManager::column_has_explicit_surface_at(&column, iz);
    // 腳底是否正落在該格自身地面高度。`<=` 會把懸空於牆頂／屋簷下方的較低查詢高度
    // （如 land.z=0、查詢 iz=-2）誤判成「貼齊地面接觸」而放行穿體，故必須是等式語意。
    let stands_on_own_ground = iz == i32::from(column.land.z);

    // 先做零鎖、零額外掃描的低成本檢查（R5），把裝飾障礙鎖查詢留到最後。
    // 若目標高度顯著高於真實地表（例如 z=20 二樓），必須具備明確的可站立地板靜態片，
    // 禁止在無地板的屋頂或戶外空地上以 fallback_z 懸空／站上屋頂；
    // 佔位地表（world-map.rpx 無真實 Land 層）則共用三關卡唯一判準
    // `AssetManager::placeholder_land_support_missing`（與 `can_move_step`、
    // `is_land_standable_at` 同源）：純水域上方、開放海域海面以下、碼頭／岸壁地底、
    // 陡峭崖緣與無陸側證據的海面缺口一律不可站立／生成。
    if !has_explicit_surface
        && ((!column.land.is_placeholder() && iz > i32::from(column.land.z) + 2)
            || assets.placeholder_land_support_missing(
                map_id,
                i32::from(x),
                i32::from(y),
                &column,
                z,
            ))
    {
        return false;
    }

    // 裝飾靜態物（有水木桶、纜繩等）與玩家共用阻擋，NPC 不得站上
    if assets.deco_blocks_at(map_id, i32::from(x), i32::from(y), iz) {
        return false;
    }

    // 佔位地表且無靜態地板／橋樑支撐時，若緊鄰無地板覆蓋的低處水域（落差 > 10），
    // 代表此格為陡峭岸壁或懸崖邊緣，禁止生成或 AI 在此飛檐走壁。
    // （已由 `placeholder_land_support_missing` 的缺口分類涵蓋。）
    // 三關卡一致性（與 `is_land_standable_at` 尾端同一判準）：請求高度必須落在本格
    // 可站立表面 ±2 內。缺少這段時，land.z=20 的格子會放行 z=0 的生成請求，
    // 等同 NPC 生成在地面下 20 格（沉地），且與站立端判定互相矛盾。
    if !assets
        .try_resolve_spawn_z(map_id, x, y, z)
        .is_some_and(|surface_z| (i32::from(surface_z) - iz).abs() <= 2)
    {
        return false;
    }

    !column.statics.iter().any(|item| {
        let sz = i32::from(item.z);
        let top = sz + i32::from(item.height).max(1);
        // 無橋樑或地板靜態片覆蓋的水域（WET），禁止陸地生物在水面或其上空懸浮生成／行走
        if !has_explicit_surface && (item.flags & tile_flags::WET) != 0 {
            return true;
        }
        if (item.flags & (tile_flags::WALL | tile_flags::IMPASSABLE)) != 0 {
            // 佔位地表且無地下室地板時，禁止從實心建築外牆（WALL+IMPASSABLE，高 >= 15）底部鑽入地底穿牆
            let is_solid_wall_above = column.land.is_placeholder()
                && !has_explicit_surface
                && (item.flags & tile_flags::WALL) != 0
                && (item.flags & tile_flags::IMPASSABLE) != 0
                && item.height >= 15
                && iz < sz;
            if is_solid_wall_above {
                return true;
            }
            // 頂面恰好貼齊腳底（`top == iz`）只有在腳底正落在該格自身地面高度時才算
            // 「貼齊接觸、不構成身體重疊」（如岸邊擋土牆與岸面同高）；腳底懸空於牆頂
            // （`iz` 高於地面，例如以回聲高度站在牆帽上）或沉到地面以下（如 land.z=0
            // 查詢 iz=-2 的地下穿牆）仍屬重疊，必須阻擋。
            return if has_explicit_surface || stands_on_own_ground {
                sz < head_z && top > iz
            } else {
                sz < head_z && top >= iz
            };
        }
        // 禁止出生於樹冠（FOLIAGE）或屋頂（ROOF）所在高度區間（樹下地面 sz >= head_z 仍允許）
        if (item.flags & (tile_flags::ROOF | tile_flags::FOLIAGE)) != 0 {
            return sz < head_z
                && if stands_on_own_ground {
                    top > iz
                } else {
                    top >= iz
                };
        }
        false
    })
}

/// 檢查水生生物於目標格點 `z` 高度是否具備合法可游動水面且未受非水域障礙阻擋
pub(crate) fn is_water_spawn_tile_clear(
    assets: &AssetManager,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
) -> bool {
    assets.is_valid_water_surface_at(map_id, x, y, z)
}

/// 隨機挑選一條生成條目（均勻分布）；清單為空時回傳 `None`
fn pick_entry<'a>(entries: &'a [SpawnEntry], rng: &mut impl Rng) -> Option<&'a SpawnEntry> {
    if entries.is_empty() {
        return None;
    }
    let index = rng.gen_range(0..entries.len());
    entries.get(index)
}

/// 計算隨機重生延遲（自動互換無效的 min/max 區間）
fn random_spawn_delay(component: &SpawnerComponent, rng: &mut impl Rng) -> Duration {
    let (min_delay_s, max_delay_s) = if component.min_delay_s <= component.max_delay_s {
        (component.min_delay_s, component.max_delay_s)
    } else {
        (component.max_delay_s, component.min_delay_s)
    };
    Duration::from_secs(rng.gen_range(min_delay_s..=max_delay_s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{SummonComponent, Tamable};
    use crate::core::ecs::systems::npc::QuestGiverComponent;

    #[test]
    fn test_spawn_tile_clear_boundary_contact_top_equals_iz_not_blocked() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn,
        };

        let land = LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        let touching_wall = StaticTileSample {
            item_id: 0x0001,
            z: -2,
            height: 2,
            hue: 0,
            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
        };
        let overlapping_wall = StaticTileSample {
            height: 3,
            ..touching_wall
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(2, 16, 16, 0)
            .with_tile(
                2,
                5,
                5,
                TileColumn {
                    land,
                    statics: vec![touching_wall],
                },
            )
            .with_tile(
                2,
                6,
                5,
                TileColumn {
                    land,
                    statics: vec![overlapping_wall],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        assert!(
            is_spawn_tile_clear(&assets, 2, 5, 5, 0),
            "頂面恰好貼齊腳底的牆壁不應算作身體重疊"
        );
        assert!(
            !is_spawn_tile_clear(&assets, 2, 6, 5, 0),
            "頂面高於腳底的實際穿體仍須阻擋"
        );
    }

    /// R2：地下／水下高度比較必須是等式語意。
    ///
    /// `contact_at_ground_level = iz <= land.z` 會把「懸在牆頂或屋簷下方、腳底低於該格地面」
    /// 的查詢高度（`land.z = 0`、查詢 `iz = -2`）誤判成貼齊地面接觸而放行穿體；
    /// 只有腳底正好落在該格自身地面高度時，`top == iz` 才算「貼齊、不構成身體重疊」。
    #[test]
    fn test_spawn_tile_clear_below_ground_level_query_still_blocked() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn,
        };
        let land = LandTileSample {
            terrain_id: 0,
            z: 0,
            flags: 0,
        };
        // 頂面 z = -2 的 IMPASSABLE 靜態（如岸壁擋土牆／沉入地表的石塊）
        let low_obstacle = StaticTileSample {
            item_id: 0x0002,
            z: -4,
            height: 2,
            hue: 0,
            flags: tile_flags::IMPASSABLE,
        };
        // 同座標、屋簷（ROOF）頂面 z = -2
        let low_roof = StaticTileSample {
            item_id: 0x05A3,
            z: -4,
            height: 2,
            hue: 0,
            flags: tile_flags::ROOF,
        };
        let terrain = MemoryTerrain::new()
            .with_flat_map(2, 16, 16, 0)
            .with_tile(
                2,
                5,
                5,
                TileColumn {
                    land,
                    statics: vec![low_obstacle],
                },
            )
            .with_tile(
                2,
                6,
                5,
                TileColumn {
                    land,
                    statics: vec![low_roof],
                },
            );
        let assets = AssetManager::from_memory_terrain(terrain);

        // 腳底正落在該格自身地面高度（iz == land.z == 0）、障礙頂面低於腳底 → 不阻擋
        assert!(
            is_spawn_tile_clear(&assets, 2, 5, 5, 0),
            "腳底與障礙頂面之間仍有淨空時不應阻擋"
        );
        assert!(
            is_spawn_tile_clear(&assets, 2, 6, 5, 0),
            "腳底與屋簷頂面之間仍有淨空時不應阻擋"
        );
        // 查詢高度沉到該格地面以下（land.z = 0、iz = -2）、障礙頂面正好貼齊 → 仍屬穿體
        assert!(
            !is_spawn_tile_clear(&assets, 2, 5, 5, -2),
            "iz 低於 land.z 時，頂面貼齊的 IMPASSABLE 靜態仍須阻擋（等式語意 R2）"
        );
        assert!(
            !is_spawn_tile_clear(&assets, 2, 6, 5, -2),
            "iz 低於 land.z 時，頂面貼齊的 ROOF 仍須阻擋（等式語意 R2）"
        );
    }

    fn test_world() -> World {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        world
    }

    fn test_entries() -> Vec<SpawnEntry> {
        vec![SpawnEntry {
            body_id: 9,
            name: "Dog".to_string(),
            hue: 0,
            equipment: Vec::new(),
            ..SpawnEntry::default()
        }]
    }

    fn spawn_spawner(
        world: &mut World,
        spawn_id: &str,
        max_count: usize,
        min_delay_s: u64,
        max_delay_s: u64,
    ) -> Entity {
        world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    spawn_id.to_string(),
                    test_entries(),
                    max_count,
                    3,
                    min_delay_s,
                    max_delay_s,
                ),
            ))
            .id()
    }

    /// 存活中的生成實體數（有 `SpawnedNpc` 標記且血量未歸零）
    fn alive_npc_count(world: &mut World) -> usize {
        let mut query = world.query::<(&SpawnedNpc, Option<&CombatStats>)>();
        query
            .iter(world)
            .filter(|(_, stats)| match stats {
                Some(stats) => stats.hit_points > 0,
                None => true,
            })
            .count()
    }

    fn spawned_entities(world: &mut World) -> Vec<Entity> {
        let mut query = world.query::<(Entity, &SpawnedNpc)>();
        query.iter(world).map(|(entity, _)| entity).collect()
    }

    /// 將空槽位的重生時刻快轉至過去，模擬延遲期滿
    fn force_respawn_due(world: &mut World, spawner: Entity) {
        let past = Instant::now() - Duration::from_secs(5);
        if let Some(mut component) = world.get_mut::<SpawnerComponent>(spawner) {
            for slot in component.active_entities.iter_mut() {
                if slot.entity.is_none() {
                    slot.respawn_at = past;
                }
            }
        }
    }

    #[test]
    fn test_spawner_fills_to_max_count_and_stops() {
        let mut world = test_world();
        let spawner = spawn_spawner(&mut world, "fill_test", 3, 1, 2);

        spawner_tick_system(&mut world);
        assert_eq!(
            alive_npc_count(&mut world),
            3,
            "首次 Tick 應填滿至 max_count"
        );

        // 達到 max_count 後重複 Tick 不得再生成
        spawner_tick_system(&mut world);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 3, "達上限後應停止生成");

        // 每個生成實體已註冊網路序列號
        let mut query = world.query::<(&SpawnedNpc, &NetworkSerial)>();
        assert_eq!(query.iter(&world).count(), 3);

        // 槽位全部佔用
        let component = world.get::<SpawnerComponent>(spawner).unwrap();
        assert_eq!(component.active_entities.len(), 3);
        assert!(component.active_entities.iter().all(|s| s.entity.is_some()));
    }

    #[test]
    fn test_despawned_npc_respawns_after_delay() {
        let mut world = test_world();
        let spawner = spawn_spawner(&mut world, "despawn_test", 2, 1, 1);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 2);

        // 刪除一個生成實體：清理後槽位排程重生，延遲期滿前不得立即補點
        let victim = spawned_entities(&mut world)[0];
        world.despawn(victim);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 1, "延遲期滿前不得補點");

        // 快轉重生時刻 → 補滿
        force_respawn_due(&mut world, spawner);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 2, "延遲期滿後應自動補滿");
        assert!(spawned_entities(&mut world).iter().all(|e| *e != victim));
    }

    #[test]
    fn test_dead_npc_hp_zero_respawns_after_delay() {
        let mut world = test_world();
        let spawner = spawn_spawner(&mut world, "death_test", 2, 1, 1);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 2);

        // 血量歸零視同死亡：槽位清空並排程重生
        let victim = spawned_entities(&mut world)[0];
        if let Some(mut stats) = world.get_mut::<CombatStats>(victim) {
            stats.hit_points = 0;
        }
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 1, "死亡實體應被清理");
        let component = world.get::<SpawnerComponent>(spawner).unwrap();
        assert!(
            component
                .active_entities
                .iter()
                .all(|slot| slot.entity != Some(victim))
        );

        // 延遲期滿後補點，且新實體不同於屍體
        force_respawn_due(&mut world, spawner);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 2);
        assert!(spawned_entities(&mut world).iter().all(|e| *e != victim));
    }

    #[test]
    fn test_empty_entries_never_spawns_and_extreme_bounds_are_safe() {
        let mut world = test_world();
        // 無條目 + 地圖角落 + 零延遲：不得 panic，也不得生成
        world.spawn((
            Transform::new(Vec3::new(65530.0, 65530.0, 0.0), 0, 0),
            SpawnerComponent::new("edge_test", Vec::new(), 2, u16::MAX, 0, 0),
        ));
        spawner_tick_system(&mut world);
        spawner_tick_system(&mut world);
        assert_eq!(alive_npc_count(&mut world), 0);
    }

    #[test]
    fn test_spawn_position_clamped_within_map_bounds() {
        let mut world = test_world();
        spawn_spawner_at_corner(&mut world);
        spawner_tick_system(&mut world);

        let max_coord = f32::from(u16::MAX);
        let mut query = world.query_filtered::<&Transform, With<SpawnedNpc>>();
        let transforms: Vec<Transform> = query.iter(&world).cloned().collect();
        assert!(!transforms.is_empty(), "角落刷怪點應仍能生成");
        for transform in transforms {
            let (x, y) = transform.position_2d();
            assert!((0.0..=max_coord).contains(&x));
            assert!((0.0..=max_coord).contains(&y));
        }
    }

    fn spawn_spawner_at_corner(world: &mut World) {
        world.spawn((
            Transform::new(Vec3::new(65534.0, 65534.0, 0.0), 0, 0),
            SpawnerComponent::new("corner_test", test_entries(), 1, 100, 0, 0),
        ));
    }

    #[test]
    fn test_delay_range_normalization() {
        let component = SpawnerComponent::new("swap_test", test_entries(), 1, 0, 90, 30);
        assert!(component.min_delay_s <= component.max_delay_s);
        assert_eq!((component.min_delay_s, component.max_delay_s), (30, 90));
    }

    const SAMPLE_CONFIG: &str = r#"
# 測試用設定
[[spawners]]
spawn_id = "haven_dogs"
map_id = 0
x = 3500
y = 2600
z = 5
max_count = 4
home_range = 6
min_delay_s = 30
max_delay_s = 60

[[spawners.entries]]
body_id = 9
name = "Dog"

[[spawners.entries]]
body_id = 12
name = "Cat"
hue = 1263

[[spawners]]
spawn_id = "britain_banker"
x = 1479
y = 1618

[[spawners.entries]]
body_id = 400
name = "銀行員"

[[spawners]]
spawn_id = "no_entries"
x = 1
y = 1

[[spawners]]
spawn_id = "haven_dogs"
x = 2
y = 2

[[spawners.entries]]
body_id = 9
name = "Dup"
"#;

    #[test]
    fn test_parse_spawn_config_boundaries() {
        let outcome = parse_spawn_config(SAMPLE_CONFIG).unwrap();
        assert_eq!(outcome.definitions.len(), 2, "無條目與重複識別碼應被略過");
        assert_eq!(outcome.issues.len(), 2);

        let dogs = &outcome.definitions[0];
        assert_eq!(dogs.spawn_id, "haven_dogs");
        assert_eq!(dogs.entries.len(), 2);
        assert_eq!(dogs.entries[1].hue, 1263);
        assert_eq!(dogs.max_count, 4);

        // 缺少欄位時套用預設值
        let banker = &outcome.definitions[1];
        assert_eq!(banker.map_id, 0);
        assert_eq!(banker.max_count, DEFAULT_MAX_COUNT);
        assert_eq!(banker.home_range, DEFAULT_HOME_RANGE);
        assert_eq!(banker.min_delay_s, DEFAULT_MIN_DELAY_S);
        assert_eq!(banker.max_delay_s, DEFAULT_MAX_DELAY_S);
    }

    #[test]
    fn test_parse_spawn_config_rejects_invalid_toml() {
        assert!(parse_spawn_config("not [valid toml").is_err());
    }

    #[test]
    fn test_apply_spawn_definitions_is_idempotent() {
        let mut world = test_world();
        let outcome = parse_spawn_config(SAMPLE_CONFIG).unwrap();

        let first = apply_spawn_definitions(&mut world, &outcome.definitions);
        assert_eq!(first, 2);

        // 重複載入不得生成重複刷怪點
        let second = apply_spawn_definitions(&mut world, &outcome.definitions);
        assert_eq!(second, 0);

        let mut query = world.query::<&SpawnerComponent>();
        assert_eq!(query.iter(&world).count(), 2);
    }

    #[test]
    fn test_spawner_avoids_unwalkable_tiles_and_resamples_within_range() {
        use crate::core::asset_manager::MemoryTerrain;

        // 僅保留 (12, 12) 為合法可站立表面，其餘 [8..=12] x [8..=12] 皆設為缺格
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 12);
        for y in 8..=12 {
            for x in 8..=12 {
                if (x, y) != (12, 12) {
                    terrain = terrain.with_missing_tile(0, x, y);
                }
            }
        }
        let assets = AssetManager::from_memory_terrain(terrain);

        let mut world = test_world();
        world.insert_resource(SharedAssetManager(assets));
        world.spawn((
            Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
            SpawnerComponent::new("resample_test", test_entries(), 5, 2, 0, 0),
        ));

        spawner_tick_system(&mut world);

        let mut query = world.query_filtered::<&Transform, With<SpawnedNpc>>();
        let transforms: Vec<Transform> = query.iter(&world).cloned().collect();
        assert_eq!(transforms.len(), 5);
        for transform in transforms {
            assert_eq!(transform.position.x as u16, 12);
            assert_eq!(transform.position.y as u16, 12);
            assert_eq!(transform.position.z as i8, 12);
        }
    }

    #[test]
    fn test_human_npc_spawns_with_equipment_name_and_banker() {
        let mut world = test_world();
        world.spawn((
            Transform::new(Vec3::new(1479.0, 1618.0, 20.0), 0, 0),
            SpawnerComponent::new(
                "britain_bank_east_banker",
                vec![SpawnEntry {
                    body_id: 400,
                    name: "銀行員".to_string(),
                    hue: 0,
                    equipment: Vec::new(),
                    ..SpawnEntry::default()
                }],
                1,
                0,
                0,
                0,
            ),
        ));

        spawner_tick_system(&mut world);

        let mut npc_query = world.query_filtered::<(
            Entity,
            &Tag,
            &UoAppearance,
            &PlayerEquipment,
            Option<&Banker>,
        ), With<SpawnedNpc>>();
        let (npc_entity, tag, app, eq, banker) =
            npc_query.single(&world).expect("應生成一名銀行員 NPC");
        assert_eq!(tag.0, "銀行員");
        assert!(matches!(app.body_type, 400 | 401));
        assert_eq!(app.notoriety, 1);
        assert!(banker.is_some(), "銀行員應掛載 Banker 元件");
        assert!(!eq.layers.is_empty(), "人類 NPC 應自動配發服飾裝備");

        let equipped = crate::core::item_network::equipped_items_for(&world, npc_entity);
        assert_eq!(equipped.len(), eq.layers.len());
        assert!(equipped.iter().all(|item| item.serial != 0));
    }

    #[test]
    fn test_spawner_attaches_healer_component_to_town_and_wandering_healers() {
        let mut world = test_world();
        for (spawn_id, name, x) in [
            ("britain_town_healer", "治療師", 1479.0),
            ("felucca_wanderinghealer", "EvilWanderingHealer", 1481.0),
        ] {
            world.spawn((
                Transform::new(Vec3::new(x, 1618.0, 20.0), 0, 0),
                SpawnerComponent::new(
                    spawn_id,
                    vec![SpawnEntry {
                        body_id: 400,
                        name: name.to_string(),
                        hue: 0,
                        equipment: Vec::new(),
                        ..SpawnEntry::default()
                    }],
                    1,
                    0,
                    0,
                    0,
                ),
            ));
        }

        spawner_tick_system(&mut world);

        let mut healer_query = world.query_filtered::<
            &crate::core::ecs::systems::healer::HealerComponent,
            With<SpawnedNpc>,
        >();
        let healers: Vec<crate::core::ecs::systems::healer::HealerComponent> =
            healer_query.iter(&world).cloned().collect();
        assert_eq!(healers.len(), 2, "城鎮與野外治療師都應掛載 HealerComponent");
        assert!(healers.iter().any(|h| h.can_resurrect_murderer));
        assert!(healers.iter().any(|h| !h.can_resurrect_murderer));
    }

    #[test]
    fn test_spawner_avoids_wall_top_and_impassable_tiles() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        // 中心 (10, 10) 為佔位地表且設有 z=0, h=20 的牆體（top == fallback_z=20），無可站立表面；
        // 僅 (11, 10) 為合法平坦地面（z=20）
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 20);
        for y in 9..=11 {
            for x in 9..=11 {
                if (x, y) != (11, 10) {
                    terrain = terrain.with_tile(
                        0,
                        x,
                        y,
                        TileColumn {
                            land: LandTileSample {
                                terrain_id: 0,
                                z: 0,
                                flags: 0,
                            },
                            statics: vec![StaticTileSample {
                                item_id: 0x0035,
                                z: 0,
                                height: 20,
                                flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                                hue: 0,
                            }],
                        },
                    );
                }
            }
        }
        let assets = AssetManager::from_memory_terrain(terrain);

        let mut world = test_world();
        world.insert_resource(SharedAssetManager(assets));
        world.spawn((
            Transform::new(Vec3::new(10.0, 10.0, 20.0), 0, 0),
            SpawnerComponent::new("wall_avoid_test", test_entries(), 4, 1, 0, 0),
        ));

        spawner_tick_system(&mut world);

        let mut query = world.query_filtered::<&Transform, With<SpawnedNpc>>();
        let transforms: Vec<Transform> = query.iter(&world).cloned().collect();
        assert_eq!(transforms.len(), 4);
        for transform in transforms {
            assert_eq!(transform.position.x as u16, 11);
            assert_eq!(transform.position.y as u16, 10);
            assert_eq!(transform.position.z as i8, 20);
        }
    }

    #[test]
    fn test_parse_spawn_config_rejects_invalid_map_and_out_of_bounds_coords() {
        let invalid_cfg = r#"
[[spawners]]
spawn_id = "bad_map"
map_id = 9
x = 100
y = 100

[[spawners.entries]]
body_id = 9
name = "Dog"

[[spawners]]
spawn_id = "oob_tokuno"
map_id = 4
x = 2000
y = 2000

[[spawners.entries]]
body_id = 9
name = "Dog"
"#;
        let outcome = parse_spawn_config(invalid_cfg).expect("TOML 語法應有效");
        assert!(outcome.definitions.is_empty());
        assert_eq!(outcome.issues.len(), 2);
    }

    #[test]
    fn test_spawner_respects_map_registry_bounds_on_tokuno() {
        let mut world = test_world();
        // Tokuno (map_id = 4) 尺寸為 1448x1448，中心設於邊界附近 (1445, 1445)
        let spawner = world
            .spawn((
                Transform::new(Vec3::new(1445.0, 1445.0, 0.0), 4, 0),
                SpawnerComponent::new("tokuno_edge", test_entries(), 4, 20, 0, 0),
            ))
            .id();

        spawner_tick_system(&mut world);

        let registry = MapRegistry::new();
        let mut query = world.query::<(&Transform, &SpawnedEntityLink, &NetworkSerial)>();
        let spawned: Vec<(Transform, SpawnedEntityLink, u32)> = query
            .iter(&world)
            .map(|(t, link, ns)| (t.clone(), link.clone(), ns.serial))
            .collect();
        assert_eq!(spawned.len(), 4);
        for (transform, link, serial) in spawned {
            let (x, y) = transform.position_2d();
            assert!(
                registry.is_valid_coord(MapFacet::Tokuno, x as i32, y as i32),
                "生成座標 ({x}, {y}) 超出 Tokuno 地圖邊界"
            );
            assert_eq!(link.spawn_id, "tokuno_edge");
            assert_eq!(link.spawner_entity, spawner);
            assert_ne!(serial, 0);
        }
    }

    #[test]
    fn test_resource_node_spawn_and_respawn_when_depleted() {
        let cfg = r#"
[[spawners]]
spawn_id = "britain_ore_vein"
map_id = 1
x = 2500
y = 500
max_count = 2
home_range = 3
min_delay_s = 0
max_delay_s = 0

[[spawners.entries]]
kind = "resource_node"
item_id = 0x19B9
name = "鐵礦脈"
amount = 5
resource_kind = "ore"
"#;
        let outcome = parse_spawn_config(cfg).expect("資源點 TOML 應可解析");
        assert_eq!(outcome.definitions.len(), 1);
        assert!(outcome.issues.is_empty());

        let mut world = test_world();
        assert_eq!(apply_spawn_definitions(&mut world, &outcome.definitions), 1);

        spawner_tick_system(&mut world);

        let nodes: Vec<(Entity, Item, SpawnedResourceNode, SpawnedEntityLink, u32)> = {
            let mut q = world.query::<(
                Entity,
                &Item,
                &SpawnedResourceNode,
                &SpawnedEntityLink,
                &NetworkSerial,
            )>();
            q.iter(&world)
                .map(|(e, item, node, link, ns)| {
                    (e, item.clone(), node.clone(), link.clone(), ns.serial)
                })
                .collect()
        };
        assert_eq!(nodes.len(), 2);
        for (_, item, node, link, serial) in &nodes {
            assert_eq!(item.item_id, 0x19B9);
            assert_eq!(item.amount, 5);
            assert!(!item.movable);
            assert_eq!(node.spawn_id, "britain_ore_vein");
            assert_eq!(node.resource_kind.as_deref(), Some("ore"));
            assert_eq!(link.spawn_id, "britain_ore_vein");
            assert_ne!(*serial, 0);
        }

        // 模擬第一個資源點被採集耗盡（amount = 0）
        let depleted = nodes[0].0;
        if let Some(mut item) = world.get_mut::<Item>(depleted) {
            item.amount = 0;
        }
        spawner_tick_system(&mut world);

        // 耗盡節點應被清理並重新補滿 2 個存活資源點
        assert!(!world.entities().contains(depleted));
        let mut q = world.query_filtered::<Entity, With<SpawnedResourceNode>>();
        assert_eq!(q.iter(&world).count(), 2);
    }

    #[test]
    fn test_spawn_cap_enforced_and_cooldown_prevents_early_respawn() {
        let mut world = test_world();
        let spawner = spawn_spawner(&mut world, "cooldown_cap_test", 3, 10, 20);
        let t0 = Instant::now();

        // 1. 首次 Tick 填滿至 max_count = 3，不超生
        spawner_tick_at(&mut world, t0);
        assert_eq!(alive_npc_count(&mut world), 3);
        {
            let comp = world.get::<SpawnerComponent>(spawner).unwrap();
            assert!(comp.at_capacity());
            assert_eq!(comp.live_count(), 3);
            assert_eq!(comp.pending_respawn_count(), 0);
            assert!(comp.next_respawn_at().is_none());
        }

        // 2. 消滅 2 隻實體（1 隻 HP 歸零、1 隻直接 despawn）
        let victims = spawned_entities(&mut world);
        assert_eq!(victims.len(), 3);
        if let Some(mut stats) = world.get_mut::<CombatStats>(victims[0]) {
            stats.hit_points = 0;
        }
        world.despawn(victims[1]);

        let t_kill = t0 + Duration::from_secs(5);
        spawner_tick_at(&mut world, t_kill);
        assert_eq!(alive_npc_count(&mut world), 1, "清理後應僅餘 1 隻存活");
        {
            let comp = world.get::<SpawnerComponent>(spawner).unwrap();
            assert!(!comp.at_capacity());
            assert_eq!(comp.live_count(), 1);
            assert_eq!(comp.pending_respawn_count(), 2);
            let next_at = comp.next_respawn_at().expect("應已排定重生冷卻時刻");
            assert!(next_at >= t_kill + Duration::from_secs(10));
            assert!(next_at <= t_kill + Duration::from_secs(20));
        }

        // 3. 冷卻期內（未滿 min_delay = 10s）不得提早補生
        spawner_tick_at(&mut world, t_kill + Duration::from_secs(9));
        assert_eq!(alive_npc_count(&mut world), 1, "冷卻未結束前不得補生");

        // 4. 冷卻完全期滿（>= max_delay = 20s）後應補齊缺額至 3，且不超生
        spawner_tick_at(&mut world, t_kill + Duration::from_secs(20));
        assert_eq!(alive_npc_count(&mut world), 3, "冷卻結束後應補齊至上限");
        spawner_tick_at(&mut world, t_kill + Duration::from_secs(30));
        assert_eq!(alive_npc_count(&mut world), 3, "達上限後再次 Tick 不得超生");
    }

    #[test]
    fn test_spawner_never_exceeds_max_count_when_slots_over_allocated() {
        let mut world = test_world();
        let t0 = Instant::now();
        let mut comp = SpawnerComponent::new("over_slot_cap", test_entries(), 2, 3, 5, 5);
        // 模擬外部擴增過多空槽位或調降 max_count
        comp.active_entities.push(ActiveSpawn {
            entity: None,
            respawn_at: t0,
        });
        comp.active_entities.push(ActiveSpawn {
            entity: None,
            respawn_at: t0,
        });

        let spawner = world
            .spawn((Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0), comp))
            .id();

        spawner_tick_at(&mut world, t0);
        assert_eq!(
            alive_npc_count(&mut world),
            2,
            "嚴格受限於 max_count，不可超生"
        );
        let updated = world.get::<SpawnerComponent>(spawner).unwrap();
        assert_eq!(updated.live_count(), 2);
        assert_eq!(updated.active_entities.len(), 2);
    }

    #[test]
    fn test_spawner_rejects_foliage_roof_and_all_blocked_area_instead_of_forcing_wall_spawn() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        // 建立 32x32 全牆體地圖：完全不可站立，刷怪點應放棄生成而非強行卡進牆裡
        let mut blocked_terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        for y in 0..32u16 {
            for x in 0..32u16 {
                blocked_terrain = blocked_terrain.with_tile(
                    0,
                    x,
                    y,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0,
                            z: 0,
                            flags: 0,
                        },
                        statics: vec![StaticTileSample {
                            item_id: 0x0035,
                            z: 0,
                            height: 20,
                            hue: 0,
                            flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                        }],
                    },
                );
            }
        }
        let mut world = test_world();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            blocked_terrain,
        )));
        world.spawn((
            Transform::new(Vec3::new(16.0, 16.0, 0.0), 0, 0),
            SpawnerComponent::new("all_wall_test", test_entries(), 2, 2, 0, 0),
        ));
        spawner_tick_system(&mut world);
        assert_eq!(
            alive_npc_count(&mut world),
            0,
            "搜尋範圍內全為牆體時應放棄生成，不可強行生於牆內"
        );

        // 驗證樹冠 (FOLIAGE) 與屋頂 (ROOF) 不會成為出生站立面，角色應落於地面 Z=5
        let mut tree_terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 5);
        tree_terrain = tree_terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 3,
                    z: 5,
                    flags: 0,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0CCD,
                    z: 25,
                    height: 0,
                    hue: 0,
                    flags: tile_flags::SURFACE | tile_flags::FOLIAGE,
                }],
            },
        );
        let mut tree_world = test_world();
        tree_world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            tree_terrain,
        )));
        tree_world.spawn((
            Transform::new(Vec3::new(10.0, 10.0, 25.0), 0, 0),
            SpawnerComponent::new("tree_canopy_test", test_entries(), 1, 0, 0, 0),
        ));
        spawner_tick_system(&mut tree_world);
        let mut q = tree_world.query_filtered::<&Transform, With<SpawnedNpc>>();
        let tf = q.single(&tree_world).expect("應生成 1 隻生物於樹下地面");
        assert_eq!(tf.position.z as i8, 5, "不應生成於 z=25 樹冠上");
    }

    #[test]
    fn region_blocks_hostile_monster_in_guarded_town() {
        use crate::core::region::{
            MapBounds, RegionDefinition, RegionId, RegionKind, RegionRegistry, RegionRules,
        };

        let mut world = test_world();
        let mut reg = RegionRegistry::new();
        let britain = RegionDefinition::new(
            RegionId::new("trammel_britain").expect("valid id"),
            "Britain".to_string(),
            RegionMapFacet::Trammel,
            RegionKind::GuardZone,
            50,
            vec![MapBounds::new(1400, 1600, 1500, 1750).expect("valid bounds")],
            RegionRules::default_for_kind(RegionKind::GuardZone),
        )
        .expect("valid region");
        let graveyard = RegionDefinition::new(
            RegionId::new("trammel_britain_graveyard").expect("valid id"),
            "Britain Graveyard".to_string(),
            RegionMapFacet::Trammel,
            RegionKind::GuardZone,
            60,
            vec![MapBounds::new(1360, 1440, 1400, 1500).expect("valid bounds")],
            RegionRules::default_for_kind(RegionKind::GuardZone),
        )
        .expect("valid region");
        reg.register(britain).expect("register britain");
        reg.register(graveyard).expect("register graveyard");
        world.insert_resource(RegionRegistryResource(reg));

        world.spawn((
            Transform::new(Vec3::new(1430.0, 1690.0, 0.0), 1, 0),
            SpawnerComponent::new(
                "trammel_britain_bank_monster",
                vec![SpawnEntry::creature(50, "骷髏")],
                2,
                4,
                0,
                0,
            ),
        ));
        world.spawn((
            Transform::new(Vec3::new(1432.0, 1688.0, 0.0), 1, 0),
            SpawnerComponent::new(
                "trammel_britain_bank_npc",
                vec![SpawnEntry::creature(400, "銀行員")],
                1,
                4,
                0,
                0,
            ),
        ));
        world.spawn((
            Transform::new(Vec3::new(1380.0, 1470.0, 0.0), 1, 0),
            SpawnerComponent::new(
                "trammel_britain_graveyard_monster",
                vec![SpawnEntry::creature(50, "骷髏")],
                1,
                4,
                0,
                0,
            ),
        ));

        spawner_tick_system(&mut world);

        let mut names: Vec<String> = Vec::new();
        let mut q = world.query_filtered::<&Tag, With<SpawnedNpc>>();
        for tag in q.iter(&world) {
            names.push(tag.0.clone());
        }
        assert!(
            names.contains(&"銀行員".to_string()),
            "城鎮安全區應允許銀行員生成"
        );
        assert!(
            names.iter().filter(|n| n.as_str() == "骷髏").count() == 1,
            "僅墓地應允許骷髏生成，城鎮銀行區不得生成骷髏，實際: {names:?}"
        );
    }

    #[test]
    fn spawner_spreads_multiple_entities_without_stacking() {
        let mut world = test_world();
        world.spawn((
            Transform::new(Vec3::new(1319.0, 1814.0, 0.0), 1, 0),
            SpawnerComponent::new(
                "trammel_britain_farm_animal",
                vec![SpawnEntry::creature(216, "乳牛")],
                6,
                2,
                0,
                0,
            ),
        ));
        spawner_tick_system(&mut world);

        let mut coords: HashSet<(i32, i32)> = HashSet::new();
        let mut q = world.query_filtered::<&Transform, With<SpawnedNpc>>();
        let mut total = 0usize;
        for tf in q.iter(&world) {
            total += 1;
            coords.insert((tf.position.x.round() as i32, tf.position.y.round() as i32));
        }
        assert_eq!(total, 6, "應成功生成 6 隻乳牛");
        assert!(
            coords.len() >= 4,
            "多隻動物不應全數堆疊在同一座標，實際座標集合數={}",
            coords.len()
        );
    }

    #[test]
    fn varied_humanoid_appearance_covers_races_genders_professions() {
        let mut rng = rand::thread_rng();
        for (body_id, spawn_id, name) in [
            (400u16, "trammel_britain_bank_npc", "銀行員"),
            (401u16, "trammel_britain_mage_npc", "法師"),
            (605u16, "trammel_heartwood_tailor_npc", "裁縫師"),
            (606u16, "trammel_heartwood_healer_npc", "治療師"),
            (666u16, "ter_mur_royal_guard_npc", "守衛"),
            (667u16, "ter_mur_smith_npc", "鐵匠"),
        ] {
            let (eff_body, skin_hue, eq) =
                build_varied_humanoid_appearance(body_id, 0, spawn_id, name, &mut rng);
            assert!(is_humanoid_body(eff_body));
            assert_ne!(skin_hue, 0, "應為 {name} 配發非零膚色");
            assert!(
                eq.len() >= 3,
                "{name} (body={eff_body}) 應至少具備髮型與上下衣著裝備，實際數量={}",
                eq.len()
            );
        }
    }

    #[test]
    fn placeholder_terrain_allows_nonzero_fallback_z_spawn() {
        use crate::core::asset_manager::{LandTileSample, MemoryTerrain, TileColumn};

        // 模擬 map=2 (Ilshenar) 佔位地形區塊：terrain_id=0, z=0, statics=[]
        let mut terrain = MemoryTerrain::new().with_flat_map(2, 32, 32, 0);
        for y in 0..32u16 {
            for x in 0..32u16 {
                terrain = terrain.with_tile(
                    2,
                    x,
                    y,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0,
                            z: 0,
                            flags: 0,
                        },
                        statics: Vec::new(),
                    },
                );
            }
        }
        let mut world = test_world();
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));
        world.spawn((
            Transform::new(Vec3::new(16.0, 16.0, 13.0), 2, 0),
            SpawnerComponent::new(
                "ilshenar_placeholder_z13_test",
                vec![SpawnEntry::creature(74, "小惡魔")],
                4,
                8,
                0,
                0,
            ),
        ));
        spawner_tick_system(&mut world);
        assert_eq!(
            alive_npc_count(&mut world),
            4,
            "佔位地形 (is_placeholder=true) 應允許使用 fallback_z=13 正常生成"
        );
    }

    #[test]
    fn dungeon_space_blocks_black_void_and_allows_sewer_floor() {
        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實地圖資源");

        // B 城下水道黑色虛空 (6093, 1468) 不得允許生成或行走
        assert!(
            !is_spawn_tile_clear(&assets, 0, 6093, 1468, 0),
            "B 城下水道黑色虛空 (6093, 1468) 不應允許生成"
        );
        // B 城下水道牆體 (6088, 1468) 不得允許生成或行走
        assert!(
            !is_spawn_tile_clear(&assets, 0, 6088, 1468, 0),
            "B 城下水道牆體 (6088, 1468) 不應允許生成"
        );
        // B 城下水道地板 (6090, 1468) 具備明確地板靜態片，應允許於正確高度生成
        let floor_z = assets
            .try_resolve_spawn_z(0, 6090, 1468, 0)
            .expect("下水道地板 (6090, 1468) 應可解析高度");
        assert!(
            is_spawn_tile_clear(&assets, 0, 6090, 1468, floor_z),
            "B 城下水道地板 (6090, 1468, z={floor_z}) 應允許生成"
        );

        // 以 Land 地形為地面的 Felucca 地下城（Prism of Light / Orc Cave / Wrong）
        // 在 world-map.rpx 為佔位地表且無靜態地板片時，應允許於正確基準高度生成
        for (label, x, y, fallback_z) in [
            ("Prism of Light NPC", 6579u16, 184u16, 32i8),
            ("Orc Cave NPC", 5308u16, 1372u16, 0i8),
            ("Prism of Light Monster", 6532u16, 79u16, -10i8),
            ("Wrong Monster", 5791u16, 545u16, 10i8),
        ] {
            let resolved_z = assets
                .try_resolve_spawn_z(0, x, y, fallback_z)
                .unwrap_or_else(|| panic!("{label} ({x}, {y}) 應可解析生成高度"));
            assert!(
                is_spawn_tile_clear(&assets, 0, x, y, resolved_z),
                "{label} ({x}, {y}, z={resolved_z}) 應允許於洞穴佔位地表生成"
            );
        }
    }

    #[test]
    fn classic_dungeon_placeholder_distinguishes_cave_floor_from_static_floor_void() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn,
        };

        let placeholder_col = TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: Vec::new(),
        };
        let static_floor_col = TileColumn {
            land: LandTileSample {
                terrain_id: 0,
                z: 0,
                flags: 0,
            },
            statics: vec![StaticTileSample {
                item_id: 0x07A3,
                z: 0,
                height: 0,
                hue: 0,
                flags: tile_flags::SURFACE,
            }],
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 7168, 4096, 0);
        // 區域 A（5308, 1372）：純洞穴佔位地表，周邊無靜態地板
        for dy in -5i32..=5 {
            for dx in -5i32..=5 {
                terrain = terrain.with_tile(
                    0,
                    (5308 + dx) as u16,
                    (1372 + dy) as u16,
                    placeholder_col.clone(),
                );
            }
        }
        // 區域 B（6090..6093, 1468）：鋪有靜態地板的下水道走道與牆外空白黑塊
        for dy in -5i32..=5 {
            for dx in -5i32..=5 {
                terrain = terrain.with_tile(
                    0,
                    (6093 + dx) as u16,
                    (1468 + dy) as u16,
                    placeholder_col.clone(),
                );
            }
        }
        for y in 1466u16..=1470 {
            terrain = terrain.with_tile(0, 6090, y, static_floor_col.clone());
            terrain = terrain.with_tile(0, 6091, y, static_floor_col.clone());
        }

        let assets = AssetManager::from_memory_terrain(terrain);
        assert!(
            is_spawn_tile_clear(&assets, 0, 5308, 1372, 0),
            "純洞穴佔位地表應允許生成"
        );
        assert!(
            is_spawn_tile_clear(&assets, 0, 6090, 1468, 0),
            "靜態地板格點應允許生成"
        );
        assert!(
            !is_spawn_tile_clear(&assets, 0, 6093, 1468, 0),
            "緊鄰靜態地板走道的空白佔位格應判定為黑色虛空並拒絕生成"
        );
    }

    #[test]
    fn local_species_cap_limits_overlapping_farm_cows_and_defers_excess() {
        let mut world = test_world();
        world.insert_resource(SpawnerDensityConfig {
            animal_local_radius: 32,
            animal_local_species_cap: 5,
            ..SpawnerDensityConfig::default()
        });

        let cow_entries = vec![SpawnEntry::creature(231, "乳牛")];
        // 模擬 Britain 農場 3 個相鄰刷怪點合計欲生成 12 頭乳牛
        let sp1 = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    "trammel_britain_farm_a_animal",
                    cow_entries.clone(),
                    4,
                    5,
                    60,
                    120,
                ),
            ))
            .id();
        let sp2 = world
            .spawn((
                Transform::new(Vec3::new(108.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    "trammel_britain_farm_b_animal",
                    cow_entries.clone(),
                    4,
                    5,
                    60,
                    120,
                ),
            ))
            .id();
        let sp3 = world
            .spawn((
                Transform::new(Vec3::new(100.0, 108.0, 0.0), 0, 0),
                SpawnerComponent::new("trammel_britain_farm_c_animal", cow_entries, 4, 5, 60, 120),
            ))
            .id();

        let now = Instant::now();
        spawner_tick_at(&mut world, now);

        let cow_count = count_nearby_same_species(&mut world, 0, 100, 100, 32, "乳牛");
        assert_eq!(
            cow_count, 5,
            "重疊農場刷怪點受局部同種動物上限控管，半徑 32 格內乳牛總數應固定於 5"
        );

        // 確認被略過的槽位已延後重試（respawn_at > now）
        let deferred_slots: usize = [sp1, sp2, sp3]
            .into_iter()
            .filter_map(|e| world.get::<SpawnerComponent>(e))
            .flat_map(|c| c.active_entities.iter())
            .filter(|s| s.entity.is_none() && s.respawn_at > now)
            .count();
        assert_eq!(deferred_slots, 7, "超量之 7 個乳牛槽位應略過並延後重試");
    }

    #[test]
    fn local_species_cap_limits_monsters_and_wandering_healers() {
        let mut world = test_world();
        let monster_entries = vec![SpawnEntry::creature(50, "骷髏")];
        world.spawn((
            Transform::new(Vec3::new(200.0, 200.0, 0.0), 0, 0),
            SpawnerComponent::new(
                "trammel_haven_a_monster",
                monster_entries.clone(),
                5,
                6,
                60,
                120,
            ),
        ));
        world.spawn((
            Transform::new(Vec3::new(205.0, 205.0, 0.0), 0, 0),
            SpawnerComponent::new("trammel_haven_b_monster", monster_entries, 5, 6, 60, 120),
        ));

        let healer_entries = vec![SpawnEntry::creature(401, "治療師")];
        world.spawn((
            Transform::new(Vec3::new(500.0, 500.0, 0.0), 0, 0),
            SpawnerComponent::new(
                "trammel_wilderness_healer_a_npc",
                healer_entries.clone(),
                1,
                50,
                60,
                120,
            ),
        ));
        world.spawn((
            Transform::new(Vec3::new(560.0, 520.0, 0.0), 0, 0),
            SpawnerComponent::new(
                "trammel_wilderness_healer_b_npc",
                healer_entries,
                1,
                50,
                60,
                120,
            ),
        ));

        let now = Instant::now();
        spawner_tick_at(&mut world, now);

        let skeleton_count = count_nearby_same_species(&mut world, 0, 200, 200, 32, "骷髏");
        assert_eq!(skeleton_count, 6, "局部同種怪物上限預設應為 6");

        let healer_count = count_nearby_same_species(&mut world, 0, 500, 500, 160, "治療師");
        assert_eq!(healer_count, 1, "野外治療師半徑 160 格內應僅允許 1 位");
    }

    #[test]
    fn clamp_spawner_max_count_converges_oversized_points() {
        let single_cow = vec![SpawnEntry::creature(231, "乳牛")];
        assert_eq!(
            clamp_spawner_max_count("trammel_britain_a_animal", 10, &single_cow, 25),
            3
        );
        assert_eq!(
            clamp_spawner_max_count("trammel_wilderness_a_animal", 40, &single_cow, 85),
            4
        );

        let mixed_animals = vec![
            SpawnEntry::creature(231, "乳牛"),
            SpawnEntry::creature(232, "公牛"),
            SpawnEntry::creature(203, "豬"),
            SpawnEntry::creature(207, "綿羊"),
            SpawnEntry::creature(208, "母雞"),
            SpawnEntry::creature(209, "山羊"),
        ];
        assert_eq!(
            clamp_spawner_max_count("trammel_britain_farm_animal", 15, &mixed_animals, 31),
            6
        );
        assert_eq!(
            clamp_spawner_max_count("trammel_yew_forest_animal", 100, &mixed_animals, 260),
            10
        );

        let monster_single = vec![SpawnEntry::creature(52, "毒蛇")];
        assert_eq!(
            clamp_spawner_max_count("trammel_sanctuary_a_monster", 10, &monster_single, 81),
            4
        );
        assert_eq!(
            clamp_spawner_max_count("trammel_sanctuary_b_monster", 70, &monster_single, 110),
            6
        );

        let wild_healer = vec![SpawnEntry::creature(401, "治療師")];
        assert_eq!(
            clamp_spawner_max_count("trammel_wilderness_h_npc", 50, &wild_healer, 3),
            1
        );
    }

    #[test]
    fn hierarchical_limits_inherit_region_then_facet_then_global_and_prune_excess() {
        let mut cfg = SpawnerDensityConfig::default();
        // 位面 1 (Trammel) 覆寫動物局部上限為 4，半徑維持繼承全域 32
        cfg.facets.insert(
            1,
            ScopeLimitOverrideSet {
                animal: CategoryLimitOverride {
                    local_species_cap: Some(4),
                    ..CategoryLimitOverride::default()
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        // 位面 1 的 britain 區域進一步覆寫動物單點上限為 2、局部上限為 2
        cfg.regions.insert(
            format_region_limit_key(1, "britain"),
            ScopeLimitOverrideSet {
                animal: CategoryLimitOverride {
                    max_per_spawner: Some(2),
                    local_species_cap: Some(2),
                    local_radius: None, // 應繼承位面→全域的 32
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        assert!(cfg.validate().is_ok());

        // 1. 區域層：繼承規則驗證
        let britain_animal = cfg.resolve_rule(1, Some("britain"), SpawnLimitCategory::Animal);
        assert_eq!(britain_animal.max_per_spawner, 2);
        assert_eq!(britain_animal.local_species_cap, 2);
        assert_eq!(britain_animal.local_radius, 32);

        // 2. 同位面其他區域：繼承位面層
        let yew_animal = cfg.resolve_rule(1, Some("yew"), SpawnLimitCategory::Animal);
        assert_eq!(yew_animal.max_per_spawner, 10);
        assert_eq!(yew_animal.local_species_cap, 4);
        assert_eq!(yew_animal.local_radius, 32);

        // 3. 其他位面：繼承全域預設
        let felucca_animal = cfg.resolve_rule(0, Some("britain"), SpawnLimitCategory::Animal);
        assert_eq!(felucca_animal.local_species_cap, 6);

        // 4. 分類細分驗證（動物、怪物、野外治療師、守衛、商人、一般城鎮 NPC）
        assert_eq!(
            classify_spawn_limit_category("trammel_britain_a_animal", 10, "乳牛"),
            SpawnLimitCategory::Animal
        );
        assert_eq!(
            classify_spawn_limit_category("trammel_haven_a_monster", 10, "骷髏"),
            SpawnLimitCategory::Monster
        );
        assert_eq!(
            classify_spawn_limit_category("trammel_wilderness_h_npc", 50, "治療師"),
            SpawnLimitCategory::WanderingHealer
        );
        assert_eq!(
            classify_spawn_limit_category("trammel_britain_g_npc", 5, "orderguard"),
            SpawnLimitCategory::Guard
        );
        assert_eq!(
            classify_spawn_limit_category("trammel_britain_v_npc", 5, "雜貨商"),
            SpawnLimitCategory::Vendor
        );
        assert_eq!(
            classify_spawn_limit_category("trammel_britain_c_npc", 5, "peasant"),
            SpawnLimitCategory::TownNpc
        );

        // 5. 執行期套用與既有超量清理測試
        let mut world = test_world();
        let sp = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 1, 0),
                SpawnerComponent::new(
                    "trammel_wilderness_cows_animal",
                    vec![SpawnEntry::creature(231, "乳牛")],
                    5,
                    6,
                    60,
                    120,
                ),
            ))
            .id();
        spawner_tick_at(&mut world, Instant::now());
        assert_eq!(
            count_nearby_same_species(&mut world, 1, 100, 100, 32, "乳牛"),
            5
        );

        // 透過後台下調位面 1 wilderness 區域動物局部上限至 2，並觸發既有超量清理
        cfg.regions.insert(
            format_region_limit_key(1, SPAWNER_WILDERNESS_REGION_ID),
            ScopeLimitOverrideSet {
                animal: CategoryLimitOverride {
                    local_species_cap: Some(2),
                    ..CategoryLimitOverride::default()
                },
                ..ScopeLimitOverrideSet::default()
            },
        );
        world.insert_resource(cfg);
        let pruned = prune_excess_spawned_entities(&mut world);
        assert_eq!(pruned, 3, "應安全清理 3 頭超量乳牛");
        assert_eq!(
            count_nearby_same_species(&mut world, 1, 100, 100, 32, "乳牛"),
            2
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(sp)
                .map(|s| s.live_count())
                .unwrap_or(0),
            2
        );
    }

    #[test]
    fn format_npc_name_with_profession_combines_and_falls_back_safely() {
        assert_eq!(
            format_npc_name_with_profession("Aldric", "Banker"),
            "Aldric the Banker"
        );
        assert_eq!(format_npc_name_with_profession("", "Healer"), "Healer");
        assert_eq!(format_npc_name_with_profession("Elena", ""), "Elena");
        assert_eq!(format_npc_name_with_profession("", ""), "Townsfolk");
        // 超長名稱應安全縮短並控制在 29 ASCII bytes 以內
        let long = format_npc_name_with_profession("Bartholomew", "Blacksmith Guildmaster");
        assert!(long.is_ascii());
        assert!(long.len() <= MAX_UO_ASCII_NAME_LEN);
        assert!(long.starts_with("Bartholomew"));
    }

    #[test]
    fn spawner_assigns_person_and_profession_for_npcs_and_preserves_monster_animal_tags() {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let npc_sp = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 1, 0),
                SpawnerComponent::new(
                    "trammel_britain_bank_npc",
                    vec![SpawnEntry::creature(400, "銀行員")],
                    1,
                    0,
                    60,
                    120,
                ),
            ))
            .id();
        let monster_sp = world
            .spawn((
                Transform::new(Vec3::new(110.0, 110.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_graveyard_monster",
                    vec![SpawnEntry::creature(50, "巫妖領主")],
                    1,
                    0,
                    60,
                    120,
                ),
            ))
            .id();
        let animal_sp = world
            .spawn((
                Transform::new(Vec3::new(120.0, 120.0, 0.0), 1, 0),
                SpawnerComponent::new(
                    "trammel_meadow_animal",
                    vec![SpawnEntry::creature(290, "野豬")],
                    1,
                    0,
                    60,
                    120,
                ),
            ))
            .id();

        spawner_tick_at(&mut world, Instant::now());

        let npc_ent = world
            .get::<SpawnerComponent>(npc_sp)
            .and_then(|s| s.active_entities.first().and_then(|a| a.entity))
            .expect("應生成銀行員 NPC");
        let npc_mobile = world.get::<Mobile>(npc_ent).expect("NPC 應有 Mobile");
        let npc_name = npc_mobile
            .name_mod
            .as_deref()
            .expect("類人 NPC 應具備人名＋職業顯示名稱");
        assert!(npc_name.is_ascii());
        assert!(
            npc_name.contains(" the Banker") && !npc_name.starts_with(" the "),
            "銀行員 NPC 名稱應同時含人名與職業，實際為: {npc_name}"
        );
        assert_eq!(
            world.get::<Tag>(npc_ent).map(|t| t.0.as_str()),
            Some("銀行員"),
            "Tag 應保留原始條目名以維持生態統計相容性"
        );

        let monster_ent = world
            .get::<SpawnerComponent>(monster_sp)
            .and_then(|s| s.active_entities.first().and_then(|a| a.entity))
            .expect("應生成怪物");
        assert!(
            world
                .get::<Mobile>(monster_ent)
                .and_then(|m| m.name_mod.as_deref())
                .is_none(),
            "怪物不應套用類人 NPC 人名＋職業格式"
        );
        assert_eq!(
            world.get::<Tag>(monster_ent).map(|t| t.0.as_str()),
            Some("巫妖領主")
        );

        let animal_ent = world
            .get::<SpawnerComponent>(animal_sp)
            .and_then(|s| s.active_entities.first().and_then(|a| a.entity))
            .expect("應生成動物");
        assert!(
            world
                .get::<Mobile>(animal_ent)
                .and_then(|m| m.name_mod.as_deref())
                .is_none(),
            "動物不應套用類人 NPC 人名＋職業格式"
        );
        assert_eq!(
            world.get::<Tag>(animal_ent).map(|t| t.0.as_str()),
            Some("野豬")
        );
    }

    #[test]
    fn test_classify_creature_habitat_water_amphibious_and_land() {
        assert_eq!(
            classify_creature_habitat(150, "海蛇"),
            CreatureHabitat::WaterOnly
        );
        assert_eq!(
            classify_creature_habitat(151, "海豚"),
            CreatureHabitat::WaterOnly
        );
        assert_eq!(
            classify_creature_habitat(50, "kraken"),
            CreatureHabitat::WaterOnly
        );
        assert_eq!(
            classify_creature_habitat(16, "水元素"),
            CreatureHabitat::Amphibious
        );
        assert_eq!(
            classify_creature_habitat(221, "海象"),
            CreatureHabitat::Amphibious
        );
        assert_eq!(
            classify_creature_habitat(202, "鱷魚"),
            CreatureHabitat::Amphibious
        );
        assert_eq!(
            classify_creature_habitat(50, "骷髏"),
            CreatureHabitat::LandOnly
        );
    }

    #[test]
    fn test_classify_creature_body_small_animals_vs_humans() {
        // P6：老鼠／鳥類等小型動物採較低身高與步高，人形維持標準值
        assert_eq!(classify_creature_body(238, "Rat"), MoveBody::SMALL_ANIMAL);
        assert_eq!(classify_creature_body(6, "Bird"), MoveBody::SMALL_ANIMAL);
        assert_eq!(classify_creature_body(0, "老鼠"), MoveBody::SMALL_ANIMAL);
        assert_eq!(classify_creature_body(400, "Human"), MoveBody::PLAYER);
        assert_eq!(classify_creature_body(0x0011, "Orc"), MoveBody::PLAYER);
        assert!(classify_creature_body(238, "Rat").height < PLAYER_HEIGHT);
        assert!(
            classify_creature_body(238, "Rat").max_step_up
                < classify_creature_body(400, "Human").max_step_up,
            "小型動物步高不得大於人形"
        );
    }

    #[test]
    fn test_sea_serpent_spawns_on_open_ocean_and_avoids_land_or_pier() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        // 建立 32x32 模擬海域：預設全為海面 (0x00A8, z=-5, WET|IMPASSABLE)
        // 其中 (10, 10) 為碼頭木板覆蓋、(11, 10) 為陸地
        let mut terrain = MemoryTerrain::new().with_flat_map(0, 32, 32, 0);
        for y in 0..32u16 {
            for x in 0..32u16 {
                terrain = terrain.with_tile(
                    0,
                    x,
                    y,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0x00A8,
                            z: -5,
                            flags: tile_flags::WET | tile_flags::IMPASSABLE,
                        },
                        statics: Vec::new(),
                    },
                );
            }
        }
        // (10, 10) 加上碼頭木板（水面被 SURFACE 覆蓋，水生生物不可生成於此）
        terrain = terrain.with_tile(
            0,
            10,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x00A8,
                    z: -5,
                    flags: tile_flags::WET | tile_flags::IMPASSABLE,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0495,
                    z: 0,
                    height: 1,
                    hue: 0,
                    flags: tile_flags::SURFACE,
                }],
            },
        );
        // (11, 10) 設為陸地
        terrain = terrain.with_tile(
            0,
            11,
            10,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x0003,
                    z: 0,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(assets));

        let serpent_sp = world
            .spawn((
                Transform::new(Vec3::new(10.0, 10.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_wilderness_ocean_serpent",
                    vec![SpawnEntry::creature(150, "海蛇")],
                    2,
                    3,
                    60,
                    120,
                ),
            ))
            .id();
        let elemental_sp = world
            .spawn((
                Transform::new(Vec3::new(18.0, 18.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_wilderness_ocean_elemental",
                    vec![SpawnEntry::creature(16, "水元素")],
                    1,
                    2,
                    60,
                    120,
                ),
            ))
            .id();
        let land_mob_sp = world
            .spawn((
                Transform::new(Vec3::new(24.0, 24.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_ocean_land_mob_should_fail",
                    vec![SpawnEntry::creature(50, "骷髏")],
                    1,
                    2,
                    60,
                    120,
                ),
            ))
            .id();

        spawner_tick_at(&mut world, Instant::now());

        let serpent_comp = world
            .get::<SpawnerComponent>(serpent_sp)
            .expect("應取得海蛇刷怪點");
        assert_eq!(serpent_comp.live_count(), 2, "海蛇應成功於海域生成 2 隻");
        for slot in &serpent_comp.active_entities {
            let ent = slot.entity.expect("槽位應有海蛇實體");
            let tf = world.get::<Transform>(ent).expect("海蛇應有 Transform");
            let pos = (tf.position.x as u16, tf.position.y as u16);
            assert_ne!(pos, (10, 10), "海蛇不應生成於碼頭木板格點");
            assert_ne!(pos, (11, 10), "海蛇不應生成於陸地格點");
            assert_eq!(tf.position.z as i8, -5, "海蛇應生成於海平面 z=-5");
            let ai = world
                .get::<MonsterAiConfig>(ent)
                .expect("海蛇應掛載 MonsterAiConfig");
            assert_eq!(ai.habitat(), CreatureHabitat::WaterOnly);
        }

        let elem_comp = world
            .get::<SpawnerComponent>(elemental_sp)
            .expect("應取得水元素刷怪點");
        assert_eq!(elem_comp.live_count(), 1, "水元素應成功於海域生成");
        let elem_ent = elem_comp.active_entities[0]
            .entity
            .expect("槽位應有水元素實體");
        assert_eq!(
            world.get::<Transform>(elem_ent).map(|t| t.position.z as i8),
            Some(-5)
        );
        assert_eq!(
            world.get::<MonsterAiConfig>(elem_ent).map(|c| c.habitat()),
            Some(CreatureHabitat::Amphibious)
        );

        let land_comp = world
            .get::<SpawnerComponent>(land_mob_sp)
            .expect("應取得陸地怪物刷怪點");
        assert_eq!(
            land_comp.live_count(),
            0,
            "純陸地怪物在純海域內仍應放棄生成，不得落水"
        );
    }

    #[test]
    fn test_aquatic_can_swim_step_allows_water_and_blocks_land_or_rock() {
        use crate::core::asset_manager::{
            LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 16, 16, 0);
        for y in 0..16u16 {
            for x in 0..16u16 {
                terrain = terrain.with_tile(
                    0,
                    x,
                    y,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0x00A8,
                            z: -5,
                            flags: tile_flags::WET | tile_flags::IMPASSABLE,
                        },
                        statics: Vec::new(),
                    },
                );
            }
        }
        // (6, 5) 設為陸地、(5, 6) 設為礁岩
        terrain = terrain.with_tile(
            0,
            6,
            5,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x0003,
                    z: 0,
                    flags: 0,
                },
                statics: Vec::new(),
            },
        );
        terrain = terrain.with_tile(
            0,
            5,
            6,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x00A8,
                    z: -5,
                    flags: tile_flags::WET | tile_flags::IMPASSABLE,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x1363,
                    z: -5,
                    height: 12,
                    hue: 0,
                    flags: tile_flags::IMPASSABLE,
                }],
            },
        );

        let assets = AssetManager::from_memory_terrain(terrain);
        // 海面正交與無阻擋對角線可游動
        assert_eq!(
            assets.can_swim_step(0, 5, 5, -5, 4, 5).map(|r| r.new_z),
            Some(-5)
        );
        assert_eq!(
            assets.can_swim_step(0, 5, 5, -5, 4, 4).map(|r| r.new_z),
            Some(-5)
        );
        // 不可游上陸地或穿過礁岩，也不得斜穿陸地與礁岩夾角
        assert!(assets.can_swim_step(0, 5, 5, -5, 6, 5).is_none());
        assert!(assets.can_swim_step(0, 5, 5, -5, 5, 6).is_none());
        assert!(assets.can_swim_step(0, 5, 5, -5, 6, 6).is_none());
    }

    #[test]
    fn test_real_rpx_felucca_ocean_spawners_spawn_sea_serpent() {
        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實地圖資源");
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(assets));

        let sp1 = world
            .spawn((
                Transform::new(Vec3::new(931.0, 141.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_wilderness_4pf5mxmgh5dc_monster",
                    vec![SpawnEntry::creature(150, "海蛇")],
                    2,
                    16,
                    300,
                    600,
                ),
            ))
            .id();
        let sp2 = world
            .spawn((
                Transform::new(Vec3::new(4008.0, 2767.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_wilderness_1tg4e9uxhsle_monster",
                    vec![SpawnEntry::creature(150, "海蛇")],
                    2,
                    16,
                    300,
                    600,
                ),
            ))
            .id();

        spawner_tick_at(&mut world, Instant::now());

        assert_eq!(
            world
                .get::<SpawnerComponent>(sp1)
                .map(SpawnerComponent::live_count),
            Some(2),
            "真實地圖 Felucca (931, 141) 應可成功生成海蛇"
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(sp2)
                .map(SpawnerComponent::live_count),
            Some(2),
            "真實地圖 Felucca (4008, 2767) 應可成功生成海蛇"
        );
    }

    #[test]
    fn test_real_rpx_felucca_ocean_spawners_water_elemental_and_sea_serpent() {
        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實地圖資源");
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(assets));

        let sp_water_elem = world
            .spawn((
                Transform::new(Vec3::new(4888.0, 375.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_wilderness_3rzalkmz7wou_monster",
                    vec![SpawnEntry::creature(16, "水元素")],
                    2,
                    175,
                    300,
                    600,
                ),
            ))
            .id();
        let sp_sea_serpent = world
            .spawn((
                Transform::new(Vec3::new(3888.0, 3167.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_wilderness_8208m3ba3rhm_monster",
                    vec![SpawnEntry::creature(150, "海蛇")],
                    2,
                    175,
                    300,
                    600,
                ),
            ))
            .id();

        spawner_tick_at(&mut world, Instant::now());

        assert_eq!(
            world
                .get::<SpawnerComponent>(sp_water_elem)
                .map(SpawnerComponent::live_count),
            Some(2),
            "真實地圖 Felucca (4888, 375, home_range=175) 應可成功生成水元素"
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(sp_sea_serpent)
                .map(SpawnerComponent::live_count),
            Some(2),
            "真實地圖 Felucca (3888, 3167, home_range=175) 應可成功生成海蛇"
        );
    }

    #[test]
    fn test_real_rpx_papua_and_compassion_shallow_negative_z_spawners_succeed() {
        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實地圖資源");
        let mut world = World::new();
        world.insert_resource(SharedAssetManager(assets));

        let papua_monster = world
            .spawn((
                Transform::new(Vec3::new(5756.0, 3453.0, -2.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_papua_xc0qh6xqhc8n_monster",
                    vec![SpawnEntry::creature(92, "銀蛇")],
                    2,
                    130,
                    300,
                    600,
                ),
            ))
            .id();
        let papua_animal = world
            .spawn((
                Transform::new(Vec3::new(5756.0, 3453.0, -2.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_papua_q73chn3mlqwg_animal",
                    vec![SpawnEntry::creature(29, "大猩猩")],
                    2,
                    130,
                    300,
                    600,
                ),
            ))
            .id();
        let compassion_wide = world
            .spawn((
                Transform::new(Vec3::new(1883.0, 827.0, -1.0), 0, 1),
                SpawnerComponent::new(
                    "trammel_compassion_iqguxiay2m71_monster",
                    vec![SpawnEntry::creature(28, "巨型蜘蛛")],
                    2,
                    30,
                    1200,
                    1200,
                ),
            ))
            .id();
        let compassion_narrow = world
            .spawn((
                Transform::new(Vec3::new(2014.0, 839.0, -1.0), 0, 1),
                SpawnerComponent::new(
                    "trammel_compassion_c7wdl74oiyo0_monster",
                    vec![SpawnEntry::creature(28, "巨型蜘蛛")],
                    3,
                    5,
                    300,
                    600,
                ),
            ))
            .id();
        // 驗證開放海域 z=-5 的純陸地刷怪點仍被阻擋，不會落水
        let ocean_land_mob = world
            .spawn((
                Transform::new(Vec3::new(931.0, 141.0, -5.0), 0, 0),
                SpawnerComponent::new(
                    "felucca_ocean_land_mob_blocked",
                    vec![SpawnEntry::creature(92, "銀蛇")],
                    1,
                    16,
                    300,
                    600,
                ),
            ))
            .id();

        spawner_tick_at(&mut world, Instant::now());

        assert_eq!(
            world
                .get::<SpawnerComponent>(papua_monster)
                .map(SpawnerComponent::live_count),
            Some(2),
            "Papua (5756, 3453, z=-2, map=0) 應成功生成銀蛇"
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(papua_animal)
                .map(SpawnerComponent::live_count),
            Some(2),
            "Papua (5756, 3453, z=-2, map=0) 應成功生成大猩猩"
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(compassion_wide)
                .map(SpawnerComponent::live_count),
            Some(2),
            "Compassion (1883, 827, z=-1, map=1) 應成功生成巨型蜘蛛"
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(compassion_narrow)
                .map(SpawnerComponent::live_count),
            Some(3),
            "Compassion (2014, 839, z=-1, map=1) 應成功生成巨型蜘蛛"
        );
        assert_eq!(
            world
                .get::<SpawnerComponent>(ocean_land_mob)
                .map(SpawnerComponent::live_count),
            Some(0),
            "開放海域 (931, 141, z=-5, map=0) 仍不得生成純陸地怪物"
        );
    }

    #[test]
    fn test_real_rpx_ilshenar_negative_z_spawners_succeed() {
        let world_map_path = Path::new("data/world-map.rpx");
        let physics_traits_path = Path::new("data/physics-traits.rpx");
        if !world_map_path.exists() || !physics_traits_path.exists() {
            return;
        }
        let assets = AssetManager::load_world_assets(world_map_path, Some(physics_traits_path))
            .expect("應成功載入真實地圖資源");

        let cases = [
            (
                "ilshenar_shrine_of_valor_npc",
                529u16,
                204u16,
                -46i8,
                5u16,
                401u16,
                "治療師",
            ),
            (
                "ilshenar_kirin_passage_i1ffgamwdfdw_npc",
                23,
                1186,
                -26,
                5,
                401,
                "治療師",
            ),
            (
                "ilshenar_sacrifice_npc",
                1186,
                1223,
                -20,
                0,
                400,
                "Bankercamp",
            ),
            (
                "ilshenar_spider_cave_2n3h922w8269_monster",
                1436,
                960,
                -22,
                40,
                47,
                "收割樹人",
            ),
            (
                "ilshenar_lord_blackthorns_ilshenar_castle_j484aoqlog0r_monster",
                1075,
                628,
                -80,
                7,
                765,
                "Jukamage",
            ),
        ];

        for (id, x, y, z, range, body_id, name) in cases {
            let mut world = World::new();
            world.insert_resource(SharedAssetManager(assets.clone()));
            let sp = world
                .spawn((
                    Transform::new(Vec3::new(f32::from(x), f32::from(y), f32::from(z)), 2, 0),
                    SpawnerComponent::new(
                        id,
                        vec![SpawnEntry::creature(body_id, name)],
                        1,
                        range,
                        300,
                        600,
                    ),
                ))
                .id();
            spawner_tick_at(&mut world, Instant::now());
            assert_eq!(
                world
                    .get::<SpawnerComponent>(sp)
                    .map(SpawnerComponent::live_count),
                Some(1),
                "Ilshenar 負海拔刷怪點 {id} ({x}, {y}, z={z}, map=2) 應成功生成 '{name}'"
            );
        }
    }

    #[test]
    fn format_npc_name_with_profession_deduplicates_and_cleans_comma() {
        assert_eq!(
            format_npc_name_with_profession("Aldric the Banker", "Banker"),
            "Aldric the Banker"
        );
        assert_eq!(
            format_npc_name_with_profession("Banker", "Banker"),
            "Banker"
        );
        // "Bartholomew" (11) + ", " (2) + "Weapon Trainer" (14) = 27；改用更長職業測截斷無殘留逗號
        let truncated =
            format_npc_name_with_profession("Bartholomew Alexander", "Blacksmith Guildmaster");
        assert!(truncated.is_ascii());
        assert!(truncated.len() <= MAX_UO_ASCII_NAME_LEN);
        assert!(!truncated.ends_with(','));
        assert!(!truncated.is_empty());

        assert_eq!(
            format_functional_npc_display_name("Aldric", "Banker"),
            "Aldric the Banker"
        );
        assert_eq!(
            format_functional_npc_display_name("銀行員", "Banker"),
            "Banker"
        );
        assert_eq!(format_functional_npc_display_name("", "Healer"), "Healer");
        assert_eq!(format_functional_npc_display_name("", ""), "Townsfolk");
    }

    #[test]
    fn spawner_merchants_get_vendor_inventory_and_functional_role() {
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, is_vendor_tradeable};

        let mut world = test_world();
        world.spawn((
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            SpawnerComponent::new(
                "britain_provisioner_test",
                vec![SpawnEntry::creature(400, "雜貨商")],
                1,
                3,
                0,
                0,
            ),
        ));
        spawner_tick_system(&mut world);

        let npc = *spawned_entities(&mut world)
            .first()
            .expect("刷怪點應生成商人 NPC");
        let inventory = world
            .get::<VendorInventoryComponent>(npc)
            .expect("刷怪點生成的商人必須掛 VendorInventoryComponent");
        assert!(
            !inventory.for_sale.is_empty(),
            "商人預設價目表不得為空，否則買賣視窗會是空的"
        );
        assert!(
            is_vendor_tradeable(&world, npc),
            "刷怪點生成的商人必須通過可交易判定"
        );
        assert_eq!(
            world
                .get::<FunctionalNpc>(npc)
                .expect("商人須掛 FunctionalNpc 以便休眠還原")
                .role(),
            FunctionalNpcRole::Vendor
        );
    }

    #[test]
    fn spawner_trade_npcs_are_vendors() {
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;

        let mut world = test_world();
        world.spawn((
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            SpawnerComponent::new(
                "britain_furtrader_test",
                vec![SpawnEntry::creature(400, "furtrader")],
                1,
                3,
                0,
                0,
            ),
        ));
        spawner_tick_system(&mut world);

        let npc = *spawned_entities(&mut world)
            .first()
            .expect("刷怪點應生成 furtrader NPC");
        assert!(
            world.get::<VendorInventoryComponent>(npc).is_some(),
            "trader 類 NPC 應視為可交易商人並掛載庫存元件"
        );
    }

    #[test]
    fn spawner_professional_npcs_and_unknown_humans_mount_vendor_inventory() {
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorPreset, VendorPresetHint, is_eligible_vendor_entity,
            is_vendor_tradeable,
        };
        use crate::core::item_network::{ITEM_ID_BANK_BOX, ITEM_ID_BANK_CHECK};

        let mut world = test_world();
        for (spawn_id, name) in [
            ("britain_banker_test", "銀行員"),
            ("britain_healer_test", "治療師"),
            ("britain_trainer_test", "trainer"),
            ("britain_stablemaster_test", "stablemaster"),
            ("britain_unknown_human_test", "Aldric"),
        ] {
            world.spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(spawn_id, vec![SpawnEntry::creature(400, name)], 1, 3, 0, 0),
            ));
        }
        spawner_tick_system(&mut world);

        let npcs = spawned_entities(&mut world);
        assert_eq!(npcs.len(), 5, "五個刷怪點各應生成 1 名合格人類 NPC");

        for npc in npcs {
            let tag = world.get::<Tag>(npc).expect("NPC 應有 Tag").0.clone();
            let fnpc = world
                .get::<FunctionalNpc>(npc)
                .expect("合格人類 NPC 應掛載 FunctionalNpc");
            let inv = world
                .get::<VendorInventoryComponent>(npc)
                .unwrap_or_else(|| panic!("NPC「{tag}」應掛載 VendorInventoryComponent"));
            let hint = world
                .get::<VendorPresetHint>(npc)
                .unwrap_or_else(|| panic!("NPC「{tag}」應掛載 VendorPresetHint"));
            assert!(!inv.for_sale.is_empty(), "NPC「{tag}」商店庫存不可為空");
            assert!(
                is_eligible_vendor_entity(&world, npc),
                "NPC「{tag}」應通過 is_eligible_vendor_entity"
            );
            assert!(
                is_vendor_tradeable(&world, npc),
                "NPC「{tag}」應通過 is_vendor_tradeable"
            );

            match tag.as_str() {
                "銀行員" => {
                    assert_eq!(fnpc.role(), FunctionalNpcRole::Banker);
                    assert!(world.get::<Banker>(npc).is_some());
                    assert_eq!(hint.0, VendorPreset::Banker.as_str());
                    assert!(inv.for_sale.iter().any(|e| e.item_id == ITEM_ID_BANK_CHECK));
                    assert!(inv.for_sale.iter().any(|e| e.item_id == ITEM_ID_BANK_BOX));
                }
                "治療師" => {
                    assert_eq!(fnpc.role(), FunctionalNpcRole::Healer);
                    assert!(world.get::<HealerComponent>(npc).is_some());
                    assert_eq!(hint.0, VendorPreset::Healer.as_str());
                    assert!(inv.for_sale.iter().any(|e| e.item_id == 0x0E21));
                    assert!(inv.for_sale.iter().any(|e| e.item_id == 0x0F0C));
                }
                "trainer" => {
                    assert_eq!(fnpc.role(), FunctionalNpcRole::Trainer);
                    assert!(world.get::<SkillTrainer>(npc).is_some());
                    assert_eq!(hint.0, VendorPreset::Trainer.as_str());
                }
                "stablemaster" => {
                    assert_eq!(fnpc.role(), FunctionalNpcRole::Stablemaster);
                    assert!(world.get::<StablemasterComponent>(npc).is_some());
                    assert_eq!(hint.0, VendorPreset::Stablemaster.as_str());
                }
                "Aldric" => {
                    assert_eq!(fnpc.role(), FunctionalNpcRole::Vendor);
                    assert_eq!(hint.0, VendorPreset::Provisioner.as_str());
                }
                other => unreachable!("未預期的測試標籤: {other}"),
            }
        }
    }

    #[test]
    fn spawner_craftsman_vendors_get_dedicated_presets_and_are_tradeable() {
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorPreset, is_vendor_tradeable,
        };

        for (spawn_id, name, preset) in [
            (
                "britain_realestatebroker_test",
                "realestatebroker",
                VendorPreset::RealEstateBroker,
            ),
            (
                "tokuno_shipwright_test",
                "shipwright",
                VendorPreset::Shipwright,
            ),
            ("britain_tailor_test", "tailor", VendorPreset::Tailor),
            ("britain_cobbler_test", "cobbler", VendorPreset::Cobbler),
            (
                "britain_fisherman_test",
                "fisherman",
                VendorPreset::Fisherman,
            ),
            ("britain_cook_test", "cook", VendorPreset::Cook),
            (
                "britain_barkeeper_test",
                "barkeeper",
                VendorPreset::Barkeeper,
            ),
            ("britain_waiter_test", "waiter", VendorPreset::Waiter),
            ("taiwan_cobbler_zh_test", "鞋匠", VendorPreset::Cobbler),
            ("taiwan_fisherman_zh_test", "漁夫", VendorPreset::Fisherman),
            ("taiwan_cook_zh_test", "廚師", VendorPreset::Cook),
            ("taiwan_barkeeper_zh_test", "酒保", VendorPreset::Barkeeper),
            ("taiwan_waiter_zh_test", "侍者", VendorPreset::Waiter),
            ("britain_alchemist_test", "alchemist", VendorPreset::Alchemist),
            ("taiwan_alchemist_zh_test", "煉金術師", VendorPreset::Alchemist),
            ("britain_carpenter_test", "carpenter", VendorPreset::Carpenter),
            ("taiwan_carpenter_zh_test", "木匠", VendorPreset::Carpenter),
            ("britain_jeweler_test", "jeweler", VendorPreset::Jeweler),
            ("taiwan_jeweler_zh_test", "珠寶商", VendorPreset::Jeweler),
            ("britain_innkeeper_test", "innkeeper", VendorPreset::Innkeeper),
            ("taiwan_innkeeper_zh_test", "旅店老闆", VendorPreset::Innkeeper),
            ("britain_baker_test", "baker", VendorPreset::Baker),
            ("taiwan_baker_zh_test", "麵包師", VendorPreset::Baker),
            ("britain_butcher_test", "butcher", VendorPreset::Butcher),
            ("taiwan_butcher_zh_test", "屠夫", VendorPreset::Butcher),
            ("britain_herbalist_test", "herbalist", VendorPreset::Herbalist),
            ("taiwan_herbalist_zh_test", "草藥商", VendorPreset::Herbalist),
            ("britain_scribe_test", "scribe", VendorPreset::Scribe),
            ("taiwan_scribe_zh_test", "抄寫員", VendorPreset::Scribe),
            ("britain_mapmaker_test", "mapmaker", VendorPreset::Cartographer),
            ("taiwan_cartographer_zh_test", "製圖師", VendorPreset::Cartographer),
            ("britain_stablemaster_test", "stablemaster", VendorPreset::Stablemaster),
            ("taiwan_stablemaster_zh_test", "馴獸師", VendorPreset::Stablemaster),
        ] {
            let mut world = test_world();
            world.spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(spawn_id, vec![SpawnEntry::creature(400, name)], 1, 3, 0, 0),
            ));
            spawner_tick_system(&mut world);

            let npc = *spawned_entities(&mut world)
                .first()
                .expect("刷怪點應生成工匠 NPC");
            let inv = world
                .get::<VendorInventoryComponent>(npc)
                .unwrap_or_else(|| {
                    panic!(
                        "工匠商人應掛載 VendorInventoryComponent: spawn_id={spawn_id}, name={name}"
                    )
                });
            let expected = VendorInventoryComponent::load_preset(preset).expect("預設應可載入");

            assert!(!inv.for_sale.is_empty());
            assert_eq!(inv.for_sale, expected.for_sale);
            assert_eq!(inv.buy_prices, expected.buy_prices);
            assert!(
                is_vendor_tradeable(&world, npc),
                "存活且具庫存的工匠商人應通過 is_vendor_tradeable"
            );
        }
    }

    #[test]
    fn spawner_excluded_merchant_variants_do_not_get_vendor_inventory() {
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, is_eligible_vendor_entity, is_vendor_tradeable,
        };

        for (spawn_id, body_id, name) in [
            ("test_goblin_alch", 400, "greengoblinalchemist"),
            ("test_goblin_alch_title", 400, "Greengoblinalchemist"),
            ("test_goblin_alch_spaced", 400, "greengoblin alchemist"),
            (
                "test_goblin_alch_spaced_title",
                400,
                "Green Goblin Alchemist",
            ),
            ("test_evil_mage", 400, "evilmage"),
            ("test_gypsy_camp", 400, "gypsycamp"),
            ("test_escortable_mage", 400, "escortablemage"),
            ("test_wandering_healer", 400, "wanderinghealer"),
            ("test_blacksmith_guildmaster", 400, "blacksmithguildmaster"),
            ("test_guildmaster_zh", 400, "公會長"),
            ("test_guard_en", 400, "guard"),
            ("test_guard_zh", 400, "城鎮守衛"),
            ("test_monster_orc", 17, "orc"),
            ("test_animal_horse", 200, "horse"),
        ] {
            let mut world = test_world();
            world.spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    spawn_id,
                    vec![SpawnEntry::creature(body_id, name)],
                    1,
                    3,
                    0,
                    0,
                ),
            ));
            spawner_tick_system(&mut world);

            let npc = *spawned_entities(&mut world)
                .first()
                .expect("刷怪點應生成 NPC");
            assert!(
                world.get::<VendorInventoryComponent>(npc).is_none(),
                "排除詞綴／守衛／怪物／動物「{name}」不應掛載 VendorInventoryComponent"
            );
            assert!(
                !is_eligible_vendor_entity(&world, npc),
                "排除詞綴／守衛／怪物／動物「{name}」不應通過 is_eligible_vendor_entity"
            );
            assert!(
                !is_vendor_tradeable(&world, npc),
                "排除詞綴／守衛／怪物／動物「{name}」不應通過 is_vendor_tradeable"
            );
        }

        // Player / Summon / Tamable / QuestGiver / GuardEntity 經 ensure_spawner_vendor_inventory 亦不得掛載
        let mut world = test_world();
        let owner = world.spawn((Player::default(), UoAppearance { body_type: 400, ..UoAppearance::default() })).id();
        let summon = world.spawn((SummonComponent::new(1, 1, None, false), UoAppearance { body_type: 400, ..UoAppearance::default() })).id();
        let tamable = world.spawn((
            Tamable { tamable: true, min_taming_skill: 50.0, control_slots: 1 },
            UoAppearance { body_type: 400, ..UoAppearance::default() },
        )).id();
        let quest_npc = world.spawn((
            QuestGiverComponent::new(1),
            FunctionalNpc::new(FunctionalNpcRole::QuestGiver, "Questor"),
            UoAppearance { body_type: 400, ..UoAppearance::default() },
        )).id();
        let guard = world.spawn((
            GuardEntity,
            UoAppearance { body_type: 400, ..UoAppearance::default() },
        )).id();
        for blocked in [owner, summon, tamable, quest_npc, guard] {
            assert!(!ensure_spawner_vendor_inventory(&mut world, None, blocked));
            assert!(world.get::<VendorInventoryComponent>(blocked).is_none());
        }

        // 正常煉金術師與鐵匠（不含 guildmaster）仍應掛載 VendorInventoryComponent 並可開店交易
        for (spawn_id, name) in [
            ("test_normal_alchemist", "alchemist"),
            ("test_normal_blacksmith", "blacksmith"),
        ] {
            let mut world = test_world();
            world.spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    spawn_id,
                    vec![SpawnEntry::creature(400, name)],
                    1,
                    3,
                    0,
                    0,
                ),
            ));
            spawner_tick_system(&mut world);
            let normal_npc = *spawned_entities(&mut world)
                .first()
                .unwrap_or_else(|| panic!("刷怪點應生成正常商人 NPC「{name}」"));
            assert!(
                world.get::<VendorInventoryComponent>(normal_npc).is_some(),
                "正常商人「{name}」應掛載 VendorInventoryComponent"
            );
            assert!(
                is_eligible_vendor_entity(&world, normal_npc),
                "正常商人「{name}」應通過 is_eligible_vendor_entity"
            );
            assert!(
                is_vendor_tradeable(&world, normal_npc),
                "正常商人「{name}」應通過 is_vendor_tradeable"
            );
        }
    }

    #[test]
    fn spawner_stablemaster_label_matches_npc_role_and_keeps_preset() {
        use crate::core::ecs::systems::npc::FunctionalNpcRole;
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorPreset, is_vendor_tradeable,
        };

        assert_eq!(
            FunctionalNpcRole::Stablemaster.profession_label(),
            "Animal Trainer"
        );

        for (spawn_id, raw_name) in [
            ("test_stablemaster_en", "stablemaster"),
            ("test_animaltrainer_en", "animaltrainer"),
            ("test_stablemaster_zh", "馴獸師"),
        ] {
            let (prof_label, _) = resolve_npc_profession_and_person(spawn_id, raw_name);
            assert_eq!(
                prof_label,
                FunctionalNpcRole::Stablemaster.profession_label(),
                "spawner 職業標籤應與 FunctionalNpcRole::Stablemaster 一致: {raw_name}"
            );
        }

        for (spawn_id, raw_name) in [
            ("test_stablemaster_spawn", "stablemaster"),
            ("test_stablemaster_zh_spawn", "馴獸師"),
        ] {
            let mut world = test_world();
            world.spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    spawn_id,
                    vec![SpawnEntry::creature(400, raw_name)],
                    1,
                    3,
                    0,
                    0,
                ),
            ));
            spawner_tick_system(&mut world);

            let npc = *spawned_entities(&mut world)
                .first()
                .expect("刷怪點應生成馴獸師 NPC");
            let mobile = world.get::<Mobile>(npc).expect("NPC 應有 Mobile 組件");
            let display_name = mobile
                .name_mod
                .as_deref()
                .expect("NPC 應有 Mobile.name_mod");
            assert!(
                display_name.ends_with("the Animal Trainer"),
                "NPC 顯示名稱應統一為 Animal Trainer，實際: {display_name}",
            );
            let inv = world
                .get::<VendorInventoryComponent>(npc)
                .expect("馴獸師應掛載 VendorInventoryComponent");
            let expected = VendorInventoryComponent::load_preset(VendorPreset::Stablemaster)
                .expect("Stablemaster 預設應可載入");
            assert_eq!(inv.for_sale, expected.for_sale);
            assert!(is_vendor_tradeable(&world, npc));
        }
    }

    #[test]
    fn test_force_respawn_mounts_missing_vendor_inventory_without_resetting_state() {
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;
        let mut world = World::new();
        let vendor_spawn_id = "britain_blacksmith_rebuild".to_string();
        let old_vendor = world
            .spawn((
                Transform::new(Vec3::new(1420.0, 1620.0, 0.0), 0, 0),
                Mobile {
                    name_mod: Some("Aldric the Blacksmith".to_string()),
                    ..Mobile::default()
                },
                CombatStats {
                    hit_points: 77,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("blacksmith"),
                SpawnedNpc {
                    spawn_id: vendor_spawn_id.clone(),
                },
            ))
            .id();

        let mut vendor_spawner = SpawnerComponent::new(
            vendor_spawn_id.clone(),
            vec![SpawnEntry::creature(400, "blacksmith")],
            1,
            4,
            10,
            20,
        );
        vendor_spawner.active_entities.push(ActiveSpawn {
            entity: Some(old_vendor),
            respawn_at: Instant::now(),
        });
        world.spawn((
            Transform::new(Vec3::new(1420.0, 1620.0, 0.0), 0, 0),
            vendor_spawner,
        ));

        let guard_spawn_id = "britain_guard_rebuild".to_string();
        let guard = world
            .spawn((
                Transform::new(Vec3::new(1430.0, 1620.0, 0.0), 0, 0),
                Mobile {
                    name_mod: Some("Britain Guard".to_string()),
                    ..Mobile::default()
                },
                CombatStats::default(),
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("guard"),
                GuardEntity,
                SpawnedNpc {
                    spawn_id: guard_spawn_id.clone(),
                },
            ))
            .id();
        let mut guard_spawner = SpawnerComponent::new(
            guard_spawn_id.clone(),
            vec![SpawnEntry::creature(400, "guard")],
            1,
            4,
            10,
            20,
        );
        guard_spawner.active_entities.push(ActiveSpawn {
            entity: Some(guard),
            respawn_at: Instant::now(),
        });
        world.spawn((
            Transform::new(Vec3::new(1430.0, 1620.0, 0.0), 0, 0),
            guard_spawner,
        ));

        let report = force_respawn_spawner(&mut world, &vendor_spawn_id)
            .expect("應找到對應商人刷怪點");
        assert_eq!(report.live_count, 1);

        let inv = world
            .get::<VendorInventoryComponent>(old_vendor)
            .expect("既有舊存檔商人經重建後應掛載 VendorInventoryComponent");
        let blacksmith = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith 預設應可載入");
        assert_eq!(inv.for_sale, blacksmith.for_sale);
        assert!(!inv.for_sale.is_empty());
        assert_eq!(
            world
                .get::<FunctionalNpc>(old_vendor)
                .map(FunctionalNpc::role),
            Some(FunctionalNpcRole::Vendor)
        );
        assert_eq!(
            world.get::<CombatStats>(old_vendor).map(|s| s.hit_points),
            Some(77),
            "補掛商店庫存不得重設 NPC 既有生命值"
        );
        assert_eq!(
            world
                .get::<Mobile>(old_vendor)
                .and_then(|m| m.name_mod.as_deref()),
            Some("Aldric the Blacksmith"),
            "補掛商店庫存不得覆寫既有顯示名稱"
        );

        // 冪等驗證：修改庫存數量後再次重建，不應覆寫既有非空庫存
        world
            .get_mut::<VendorInventoryComponent>(old_vendor)
            .expect("應有庫存")
            .for_sale[0]
            .amount = 1;
        let _ = force_respawn_spawner(&mut world, &vendor_spawn_id);
        assert_eq!(
            world
                .get::<VendorInventoryComponent>(old_vendor)
                .expect("應有庫存")
                .for_sale[0]
                .amount,
            1
        );

        // 非商人守衛不應被轉換為商人
        let _ = force_respawn_spawner(&mut world, &guard_spawn_id);
        assert!(world.get::<VendorInventoryComponent>(guard).is_none());
        assert!(world.get::<FunctionalNpc>(guard).is_none());
    }

    #[test]
    fn spawner_creates_shop_containers_idempotently_and_cleans_on_despawn() {
        use crate::core::ecs::components::{VendorBuyItem, VendorShopContainers};
        use crate::core::ecs::systems::vendor::{
            collect_active_shop_layer_items, is_vendor_shop_layers_complete,
        };
        use crate::core::item_network::layer;

        let mut world = test_world();
        let spawn_id = "spawner_shop_containers_roundtrip";
        world.spawn((
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            SpawnerComponent::new(spawn_id, vec![SpawnEntry::creature(400, "blacksmith")], 1, 3, 0, 0),
        ));
        spawner_tick_system(&mut world);

        let npc = *spawned_entities(&mut world)
            .first()
            .expect("刷怪點應生成商人 NPC");
        let links = world
            .get::<VendorShopContainers>(npc)
            .copied()
            .expect("刷怪點生成的商人應立即建立 VendorShopContainers");
        assert!(is_vendor_shop_layers_complete(&world, npc));
        let buy_count_before = collect_active_shop_layer_items(&world, npc, layer::SHOP_BUY).len();
        assert!(buy_count_before > 0);

        // 重複激活/修復刷怪點應維持完全冪等，保留同組容器序列號
        let _ = force_respawn_spawner(&mut world, spawn_id);
        let links_after = world
            .get::<VendorShopContainers>(npc)
            .copied()
            .expect("冪等修復後應保留 VendorShopContainers");
        assert_eq!(links_after, links);
        assert_eq!(
            collect_active_shop_layer_items(&world, npc, layer::SHOP_BUY).len(),
            buy_count_before
        );

        // 銷毀商人並由刷怪器清理槽位後，容器、子商品與序號皆應安全釋放不洩漏
        despawn_player_equipment(&mut world, npc);
        let _ = world.despawn(npc);
        let mapping = world.resource::<EntityMappingManager>();
        assert!(mapping.get_entity(links.shop_buy_serial).is_none());
        assert!(mapping.get_entity(links.shop_buy_restock_serial).is_none());
        let remaining_buy_items = world.query::<&VendorBuyItem>().iter(&world).count();
        assert_eq!(remaining_buy_items, 0);
    }

    #[test]
    fn spawn_resource_node_backfills_item_durability_without_breaking_non_equipment() {
        let mut world = test_world();
        let component = SpawnerComponent::new("res_dur_test", Vec::new(), 3, 1, 0, 0);
        let spawner_entity = world
            .spawn((
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                component.clone(),
            ))
            .id();
        let mut rng = rand::thread_rng();

        let sword_entry = SpawnEntry {
            kind: SpawnEntityKind::ResourceNode,
            item_id: 0x0F61,
            name: "Longsword".to_string(),
            ..SpawnEntry::default()
        };
        let sword_entity =
            spawn_resource_node(&mut world, spawner_entity, &component, &sword_entry, &mut rng)
                .expect("穿戴類資源節點應成功生成");
        let sword_item = world.get::<Item>(sword_entity).expect("應有 Item 元件");
        assert!(sword_item.max_durability > 0);
        assert_eq!(sword_item.durability, sword_item.max_durability);
        assert!(!sword_item.movable);

        let tool_entry = SpawnEntry {
            kind: SpawnEntityKind::ResourceNode,
            item_id: 0x1EB8,
            name: "Tinker's Tools".to_string(),
            ..SpawnEntry::default()
        };
        let tool_entity =
            spawn_resource_node(&mut world, spawner_entity, &component, &tool_entry, &mut rng)
                .expect("工具類資源節點應成功生成");
        let tool_item = world.get::<Item>(tool_entity).expect("應有 Item 元件");
        assert!(tool_item.max_durability > 0);
        assert_eq!(tool_item.durability, tool_item.max_durability);
        assert!(!tool_item.movable);

        let gold_baseline = Item::new(0x0EED, "Gold");
        let gold_entry = SpawnEntry {
            kind: SpawnEntityKind::ResourceNode,
            item_id: 0x0EED,
            name: "Gold".to_string(),
            ..SpawnEntry::default()
        };
        let gold_entity =
            spawn_resource_node(&mut world, spawner_entity, &component, &gold_entry, &mut rng)
                .expect("非裝備類資源節點應成功生成");
        let gold_item = world.get::<Item>(gold_entity).expect("應有 Item 元件");
        assert_eq!(gold_item.max_durability, 0);
        assert_eq!(gold_item.durability, 0);
        assert_eq!(gold_item.stackable, gold_baseline.stackable);
        assert!(!gold_item.movable);
    }

    #[test]
    fn test_spawn_npc_sets_spell_caster_from_creature_data() {
        let mut world = test_world();
        let terrain = crate::core::asset_manager::MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));

        let spawn_one = |world: &mut World, spawn_id: &str, body_id: u16, name: &str, x: f32| {
            let sp = world
                .spawn((
                    Transform::new(Vec3::new(x, 20.0, 0.0), 0, 0),
                    SpawnerComponent::new(
                        spawn_id,
                        vec![SpawnEntry::creature(body_id, name)],
                        1,
                        0,
                        1,
                        2,
                    ),
                ))
                .id();
            spawner_tick_at(world, Instant::now());
            let comp = world
                .get::<SpawnerComponent>(sp)
                .expect("應取得 SpawnerComponent");
            let ent = comp.active_entities[0]
                .entity
                .expect("生產路徑應生成實體");
            world
                .get::<MonsterAiConfig>(ent)
                .expect("生成實體應掛載 MonsterAiConfig")
                .spell_caster()
        };

        // 1. 典型魔法怪（依真實 UO body_id 模板設定，即使名稱不含法師關鍵字亦應為 true）
        assert!(spawn_one(&mut world, "lich_sp", 24, "Lich", 10.0));
        assert!(spawn_one(&mut world, "daemon_sp", 9, "Abyssal Fiend", 15.0));
        // 2. 占位 body_id=50 時透過名稱啟發式 fallback 識別
        assert!(spawn_one(&mut world, "efreet_sp", 50, "Efreet", 20.0));
        // 3. 非施法生物（動物／守衛／魔法訓練師）皆應為 false
        assert!(!spawn_one(&mut world, "rat_sp", 238, "Rat", 25.0));
        assert!(!spawn_one(&mut world, "britain_guard", 400, "Guard", 30.0));
        assert!(!spawn_one(
            &mut world,
            "mage_trainer_sp",
            400,
            "Magery Trainer",
            35.0
        ));
    }

    #[test]
    fn spawner_trainer_npc_includes_masonry_and_glassblowing() {
        let mut world = test_world();
        world.spawn((
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            SpawnerComponent::new(
                "britain_trainer_masonry_glass_test",
                vec![SpawnEntry::creature(400, "trainer")],
                1,
                3,
                0,
                0,
            ),
        ));
        spawner_tick_system(&mut world);

        let npc = *spawned_entities(&mut world)
            .first()
            .expect("刷怪點應生成 trainer NPC");
        let trainer = world
            .get::<SkillTrainer>(npc)
            .expect("data-driven trainer 應掛載 SkillTrainer");
        assert!(!trainer.available_skills.is_empty());
        assert!(trainer.available_skills.contains(&SkillId::Masonry));
        assert!(trainer.available_skills.contains(&SkillId::Glassblowing));
    }
}
