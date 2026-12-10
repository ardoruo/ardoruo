//! 獸欄（Stable）寵物寄放、領取與持久化系統（`T-03-06`）
//!
//! ## `[待確認規格]` 標註項
//! - **獸欄欄位上限**：預設 `DEFAULT_STABLE_SLOTS_BASE = 2`，`DEFAULT_STABLE_MAX_SLOTS = 5`
//!   （預留依 Animal Taming / Animal Lore / Veterinary 技能加成之擴充點）。
//! - **寄放收費**：預設 `DEFAULT_STABLE_DEPOSIT_FEE_GOLD = 30`（金幣，隨身背包優先，不足從銀行箱補足；
//!   設為 `0` 可免收費）。
//! - **互動距離**：預設 `DEFAULT_STABLE_INTERACT_RANGE = 12.0` 格。
//! - **互動入口**：支援功能性 NPC 角色 [`FunctionalNpcRole::Stablemaster`] 雙擊與語音指令
//!   （`"stable"`, `"claim"`, `"claim <name>"`, `"claimall"`, `"stable list"`），並對接 `0x6C` 目標游標。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{info, warn};

use crate::core::ecs::components::{
    Mobile, NetworkSync, Player, SummonComponent, Tag, Tamable, Transform, component_flags,
};
use crate::core::ecs::systems::combat::{CombatState, CombatStats};
use crate::core::ecs::systems::followers;
use crate::core::ecs::systems::monster_ai::{MonsterAiConfig, MonsterAiState};
use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
use crate::core::ecs::systems::vendor::{VendorError, deduct_gold};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionId, UoAppearance};
use crate::core::target_cursor::{
    TargetCursorFlag, TargetCursorResponse, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;
use crate::persistence::{PersistenceError, PersistenceResult, StableStore, StabledPetRecord};

/// `[待確認規格]` 獸欄基礎欄位上限
pub const DEFAULT_STABLE_SLOTS_BASE: usize = 2;
/// `[待確認規格]` 獸欄最大欄位上限（含技能加成後上限）
pub const DEFAULT_STABLE_MAX_SLOTS: usize = 5;
/// `[待確認規格]` 每次寄放寵物收取之金幣費用
pub const DEFAULT_STABLE_DEPOSIT_FEE_GOLD: u32 = 30;
/// `[待確認規格]` 獸欄管理員互動最大距離（格數）
pub const DEFAULT_STABLE_INTERACT_RANGE: f32 = 12.0;
/// `[待確認規格]` 領回寵物於玩家身邊生成之水平偏移量
pub const DEFAULT_CLAIM_SPAWN_OFFSET: f32 = 1.0;

/// 獸欄管理員 NPC 專屬標記組件
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StablemasterComponent;

/// 獸欄系統可設定參數資源
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct StableConfig {
    /// 基礎獸欄欄位數（`[待確認規格]`）
    pub base_slots: usize,
    /// 最大獸欄欄位數上限（`[待確認規格]`）
    pub max_slots: usize,
    /// `[待確認規格]` 是否啟用技能加成擴充欄位（預留擴充點）
    pub use_skill_bonus: bool,
    /// 每次寄放收取之金幣費用（`[待確認規格]`，`0` 表示免費）
    pub deposit_fee_gold: u32,
    /// 玩家與獸欄管理員／寵物互動最大距離（格數，`[待確認規格]`）
    pub interact_range: f32,
    /// 領回寵物於玩家身邊生成之偏移格數（`[待確認規格]`）
    pub claim_spawn_offset: f32,
}

impl Default for StableConfig {
    fn default() -> Self {
        Self {
            base_slots: DEFAULT_STABLE_SLOTS_BASE,
            max_slots: DEFAULT_STABLE_MAX_SLOTS,
            use_skill_bonus: true,
            deposit_fee_gold: DEFAULT_STABLE_DEPOSIT_FEE_GOLD,
            interact_range: DEFAULT_STABLE_INTERACT_RANGE,
            claim_spawn_offset: DEFAULT_CLAIM_SPAWN_OFFSET,
        }
    }
}

impl StableConfig {
    /// 計算玩家有效獸欄欄位上限（`[待確認規格]`：保留依馴獸/動物學/獸醫技能加成之擴充點）
    pub fn effective_max_slots(&self, world: &World, player: Entity) -> usize {
        let base = self.base_slots.min(self.max_slots);
        if !self.use_skill_bonus {
            return base;
        }
        let Some(player_comp) = world.get::<Player>(player) else {
            return base;
        };
        // `[待確認規格]`：依 ServUO 慣例可由 AnimalTaming(35)/AnimalLore(2)/Veterinary(39) 總和加成，
        // 目前於 Player.skills 檢視是否達高階門檻（每滿 1600 tenths +1 格，不超過 max_slots）
        let bonus_sum: u32 = player_comp
            .skills
            .iter()
            .filter(|(id, _)| matches!(id, 2 | 35 | 39))
            .map(|(_, val)| u32::from(*val))
            .sum();
        let bonus_slots = (bonus_sum / 1600) as usize;
        base.saturating_add(bonus_slots).min(self.max_slots)
    }
}

/// ECS 獸欄持久化服務資源（包裝純領域 [`StableStore`] Trait）
#[derive(Resource, Clone, Debug)]
pub struct StableService {
    store: Arc<dyn StableStore>,
}

impl Default for StableService {
    fn default() -> Self {
        Self {
            store: Arc::new(InMemoryStableStore::default()),
        }
    }
}

impl StableService {
    /// 以指定 [`StableStore`] 建立獸欄服務資源
    pub fn new(store: Arc<dyn StableStore>) -> Self {
        Self { store }
    }

    /// 取得底層儲存介面參考
    pub fn store(&self) -> &Arc<dyn StableStore> {
        &self.store
    }
}

/// 記憶體內建獸欄儲存實作（供無外部資料庫之單機/單元測試後備使用）
#[derive(Debug, Default)]
pub struct InMemoryStableStore {
    next_id: AtomicU64,
    records: Mutex<HashMap<u32, Vec<StabledPetRecord>>>,
}

impl StableStore for InMemoryStableStore {
    fn count_owner_pets(&self, owner_serial: u32) -> PersistenceResult<usize> {
        let guard = self
            .records
            .lock()
            .map_err(|e| PersistenceError::database("鎖定記憶體獸欄儲存", e))?;
        Ok(guard.get(&owner_serial).map_or(0, Vec::len))
    }

    fn delete_owner_pets(&self, owner_serial: u32) -> PersistenceResult<usize> {
        let mut guard = self
            .records
            .lock()
            .map_err(|e| PersistenceError::database("鎖定記憶體獸欄儲存", e))?;
        Ok(guard.remove(&owner_serial).map_or(0, |list| list.len()))
    }

    fn list_owner_pets(&self, owner_serial: u32) -> PersistenceResult<Vec<StabledPetRecord>> {
        let guard = self
            .records
            .lock()
            .map_err(|e| PersistenceError::database("鎖定記憶體獸欄儲存", e))?;
        Ok(guard.get(&owner_serial).cloned().unwrap_or_default())
    }

    fn deposit_pet(&self, record: &StabledPetRecord) -> PersistenceResult<u64> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let mut stored = record.clone();
        stored.pet_id = id;
        let mut guard = self
            .records
            .lock()
            .map_err(|e| PersistenceError::database("鎖定記憶體獸欄儲存", e))?;
        guard.entry(stored.owner_serial).or_default().push(stored);
        Ok(id)
    }

    fn claim_pet(
        &self,
        owner_serial: u32,
        pet_id: u64,
    ) -> PersistenceResult<Option<StabledPetRecord>> {
        let mut guard = self
            .records
            .lock()
            .map_err(|e| PersistenceError::database("鎖定記憶體獸欄儲存", e))?;
        let Some(list) = guard.get_mut(&owner_serial) else {
            return Ok(None);
        };
        let Some(pos) = list.iter().position(|r| r.pet_id == pet_id) else {
            return Ok(None);
        };
        Ok(Some(list.remove(pos)))
    }

    fn claim_pet_by_name(
        &self,
        owner_serial: u32,
        name: &str,
    ) -> PersistenceResult<Option<StabledPetRecord>> {
        let target = name.trim().to_ascii_lowercase();
        if target.is_empty() {
            return Ok(None);
        }
        let mut guard = self
            .records
            .lock()
            .map_err(|e| PersistenceError::database("鎖定記憶體獸欄儲存", e))?;
        let Some(list) = guard.get_mut(&owner_serial) else {
            return Ok(None);
        };
        let Some(pos) = list
            .iter()
            .position(|r| r.name.to_ascii_lowercase() == target)
        else {
            return Ok(None);
        };
        Ok(Some(list.remove(pos)))
    }
}

/// 獸欄語音指令類型
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StableSpeechCommand {
    /// 請求寄放寵物（`stable`）
    Deposit,
    /// 領回最早寄放或指定名稱的寵物（`claim` / `claim <name>`）
    Claim(Option<String>),
    /// 領回所有已寄放寵物（`claimall` / `claim all`）
    ClaimAll,
    /// 查詢已寄放寵物清單（`stable list` / `stabled`）
    List,
}

/// 解析玩家說出的獸欄相關語音指令
pub fn parse_stable_speech_command(text: &str) -> Option<StableSpeechCommand> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "stable list" || lower == "stabled" {
        return Some(StableSpeechCommand::List);
    }
    if lower == "stable" {
        return Some(StableSpeechCommand::Deposit);
    }
    if lower == "claimall" || lower == "claim all" {
        return Some(StableSpeechCommand::ClaimAll);
    }
    if lower == "claim" {
        return Some(StableSpeechCommand::Claim(None));
    }
    if let Some(rest) = lower.strip_prefix("claim ") {
        let name_len = rest.trim().len();
        if name_len > 0 {
            let orig_name = trimmed[trimmed.len() - name_len..].trim().to_string();
            return Some(StableSpeechCommand::Claim(Some(orig_name)));
        }
        return Some(StableSpeechCommand::Claim(None));
    }
    None
}

/// 獸欄操作錯誤
#[derive(Debug, Error, Clone, PartialEq)]
pub enum StableError {
    #[error("玩家實體不存在: {0:?}")]
    PlayerNotFound(Entity),
    #[error("玩家欠缺位置或狀態組件")]
    PlayerMissingState,
    #[error("死亡狀態下無法使用獸欄服務")]
    PlayerDead,
    #[error("暈眩狀態下無法使用獸欄服務")]
    PlayerStunned,
    #[error("附近沒有可用的獸欄管理員")]
    NoStablemasterNearby,
    #[error("距離過遠（{distance:.1} > {max_range:.1}）")]
    OutOfRange { distance: f32, max_range: f32 },
    #[error("目標寵物實體不存在: {0:?}")]
    PetNotFound(Entity),
    #[error("目標不是可寄放的已馴服寵物: {0:?}")]
    NotAPet(Entity),
    #[error("僅能寄放自己名下的寵物（主人 0x{actual_owner:08X} != 0x{expected_owner:08X}）")]
    NotPetOwner {
        expected_owner: u32,
        actual_owner: u32,
    },
    #[error("寵物已死亡，無法寄放至獸欄")]
    PetDead,
    #[error("獸欄欄位已滿（{current}/{max}）")]
    StableFull { current: usize, max: usize },
    #[error("金幣不足，寄放寵物需要 {required} 金幣")]
    InsufficientGold { required: u32 },
    #[error("跟隨者控制槽位不足（{used}/{max}），無法領回寵物")]
    FollowerSlotsFull { used: u8, max: u8 },
    #[error("獸欄中找不到可領回的寵物")]
    StabledPetNotFound,
    #[error("獸欄持久化失敗: {0}")]
    PersistenceFailed(String),
}

/// 寄放寵物成功結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StableDepositResult {
    pub pet_id: u64,
    pub pet_name: String,
    pub fee_paid: u32,
    pub stabled_count: usize,
    pub max_slots: usize,
}

/// 領回寵物成功結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StableClaimResult {
    pub pet_id: u64,
    pub pet_name: String,
    pub entity: Entity,
    pub entity_serial: Option<u32>,
}

/// 判斷候選 NPC 是否為活體獸欄管理員
pub fn is_living_stablemaster(world: &World, npc_entity: Entity) -> bool {
    let Ok(entity_ref) = world.get_entity(npc_entity) else {
        return false;
    };
    let is_role = entity_ref
        .get::<FunctionalNpc>()
        .is_some_and(|npc| npc.role() == FunctionalNpcRole::Stablemaster)
        || entity_ref.contains::<StablemasterComponent>();
    if !is_role {
        return false;
    }
    let alive = entity_ref
        .get::<CombatStats>()
        .is_none_or(|stats| stats.hit_points > 0);
    alive && entity_ref.contains::<Transform>()
}

/// 尋找玩家附近距離內最近的活體獸欄管理員
pub fn find_nearest_living_stablemaster(
    world: &mut World,
    player: Entity,
    max_range: f32,
) -> Option<(Entity, f32)> {
    let player_tf = world.get::<Transform>(player)?.clone();
    let mut query = world.query::<(
        Entity,
        &Transform,
        Option<&FunctionalNpc>,
        Option<&StablemasterComponent>,
        Option<&CombatStats>,
    )>();
    let mut best: Option<(Entity, f32)> = None;

    for (candidate, npc_tf, functional_npc, stable_marker, combat_stats) in query.iter(world) {
        if candidate == player || npc_tf.map_id != player_tf.map_id {
            continue;
        }
        let is_role = functional_npc
            .is_some_and(|npc| npc.role() == FunctionalNpcRole::Stablemaster)
            || stable_marker.is_some();
        if !is_role {
            continue;
        }
        let alive = combat_stats.is_none_or(|stats| stats.hit_points > 0);
        if !alive {
            continue;
        }
        let dist = player_tf.position.distance(npc_tf.position);
        if dist <= max_range && best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((candidate, dist));
        }
    }

    best
}

fn ensure_stable_service(world: &mut World) {
    if world.get_resource::<StableService>().is_none() {
        world.insert_resource(StableService::default());
    }
    if world.get_resource::<StableConfig>().is_none() {
        world.insert_resource(StableConfig::default());
    }
}

fn validate_player_and_stablemaster(
    world: &mut World,
    player: Entity,
    stablemaster: Option<Entity>,
    max_range: f32,
) -> Result<(u32, Transform, Entity), StableError> {
    let (player_hp, player_tf, player_id, is_stunned) = {
        let Ok(player_ref) = world.get_entity(player) else {
            return Err(StableError::PlayerNotFound(player));
        };
        let Some(player_comp) = player_ref.get::<Player>() else {
            return Err(StableError::PlayerMissingState);
        };
        let Some(player_tf) = player_ref.get::<Transform>() else {
            return Err(StableError::PlayerMissingState);
        };
        let is_stunned = player_ref
            .get::<Mobile>()
            .is_some_and(|mobile| mobile.is_stunned);
        (
            player_comp.hit_points,
            player_tf.clone(),
            player_comp.player_id,
            is_stunned,
        )
    };
    if player_hp == 0 {
        return Err(StableError::PlayerDead);
    }
    if is_stunned {
        return Err(StableError::PlayerStunned);
    }

    let resolved_npc = match stablemaster {
        Some(npc) => {
            if !is_living_stablemaster(world, npc) {
                return Err(StableError::NoStablemasterNearby);
            }
            let Some(npc_tf) = world.get::<Transform>(npc) else {
                return Err(StableError::NoStablemasterNearby);
            };
            if npc_tf.map_id != player_tf.map_id {
                return Err(StableError::OutOfRange {
                    distance: f32::INFINITY,
                    max_range,
                });
            }
            let distance = player_tf.position.distance(npc_tf.position);
            if distance > max_range {
                return Err(StableError::OutOfRange {
                    distance,
                    max_range,
                });
            }
            npc
        }
        None => find_nearest_living_stablemaster(world, player, max_range)
            .map(|(npc, _)| npc)
            .ok_or(StableError::NoStablemasterNearby)?,
    };

    let owner_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(player))
        .unwrap_or(player_id);

    Ok((owner_serial, player_tf, resolved_npc))
}

fn unix_timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn resolve_pet_name(world: &World, pet: Entity) -> String {
    if let Some(tag) = world.get::<Tag>(pet)
        && !tag.0.trim().is_empty()
    {
        return tag.0.clone();
    }
    if let Some(mobile) = world.get::<Mobile>(pet)
        && let Some(name) = mobile.name_mod.as_deref()
        && !name.trim().is_empty()
    {
        return name.to_string();
    }
    "pet".to_string()
}

fn build_stabled_record(world: &World, pet: Entity, owner_serial: u32) -> Option<StabledPetRecord> {
    let summon = world.get::<SummonComponent>(pet)?;
    let appearance = world.get::<UoAppearance>(pet).copied().unwrap_or_default();
    let stats = world.get::<CombatStats>(pet).cloned().unwrap_or_default();
    let tamable = world.get::<Tamable>(pet).copied();

    Some(StabledPetRecord {
        pet_id: 0,
        owner_serial,
        name: resolve_pet_name(world, pet),
        body_type: appearance.body_type,
        hue: appearance.hue,
        notoriety: appearance.notoriety,
        control_slots: summon.control_slots.max(1),
        hit_points: stats.hit_points,
        max_hit_points: stats.max_hit_points,
        mana: stats.mana,
        max_mana: stats.max_mana,
        stamina: stats.stamina,
        max_stamina: stats.max_stamina,
        strength: stats.strength,
        dexterity: stats.dexterity,
        intelligence: stats.intelligence,
        min_taming_skill: tamable.map_or(0.0, |t| t.min_taming_skill),
        tamable: tamable.is_some_and(|t| t.tamable),
        stabled_at_ms: unix_timestamp_ms(),
        extra_json: None,
    })
}

/// 查詢玩家目前已寄放的寵物清單
pub fn list_stabled_pets(
    world: &mut World,
    player: Entity,
) -> Result<Vec<StabledPetRecord>, StableError> {
    ensure_stable_service(world);
    let owner_serial = {
        let Ok(player_ref) = world.get_entity(player) else {
            return Err(StableError::PlayerNotFound(player));
        };
        let Some(player_comp) = player_ref.get::<Player>() else {
            return Err(StableError::PlayerMissingState);
        };
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(player))
            .unwrap_or(player_comp.player_id)
    };

    let store = world.resource::<StableService>().store().clone();
    store
        .list_owner_pets(owner_serial)
        .map_err(|e| StableError::PersistenceFailed(e.to_string()))
}

/// 寄放寵物至獸欄：驗證歸屬、距離與欄位上限後扣費、寫入持久化並將寵物暫時移出世界
pub fn stable_deposit_pet(
    world: &mut World,
    player: Entity,
    stablemaster: Option<Entity>,
    pet: Entity,
) -> Result<StableDepositResult, StableError> {
    ensure_stable_service(world);
    let config = *world.resource::<StableConfig>();

    let (owner_serial, player_tf, _npc) =
        validate_player_and_stablemaster(world, player, stablemaster, config.interact_range)?;

    // 驗證寵物實體、距離與歸屬
    let Ok(pet_ref) = world.get_entity(pet) else {
        return Err(StableError::PetNotFound(pet));
    };
    let Some(summon) = pet_ref.get::<SummonComponent>().cloned() else {
        return Err(StableError::NotAPet(pet));
    };
    if !summon.is_tamed || summon.expire_at.is_some() {
        return Err(StableError::NotAPet(pet));
    }
    if summon.owner != owner_serial {
        return Err(StableError::NotPetOwner {
            expected_owner: owner_serial,
            actual_owner: summon.owner,
        });
    }
    if let Some(stats) = pet_ref.get::<CombatStats>()
        && stats.hit_points == 0
    {
        return Err(StableError::PetDead);
    }
    let Some(pet_tf) = pet_ref.get::<Transform>() else {
        return Err(StableError::PetNotFound(pet));
    };
    if pet_tf.map_id != player_tf.map_id {
        return Err(StableError::OutOfRange {
            distance: f32::INFINITY,
            max_range: config.interact_range,
        });
    }
    let pet_dist = player_tf.position.distance(pet_tf.position);
    if pet_dist > config.interact_range {
        return Err(StableError::OutOfRange {
            distance: pet_dist,
            max_range: config.interact_range,
        });
    }

    // 檢查獸欄欄位上限
    let max_slots = config.effective_max_slots(world, player);
    let store = world.resource::<StableService>().store().clone();
    let current_count = store
        .count_owner_pets(owner_serial)
        .map_err(|e| StableError::PersistenceFailed(e.to_string()))?;
    if current_count >= max_slots {
        return Err(StableError::StableFull {
            current: current_count,
            max: max_slots,
        });
    }

    // 扣取寄放費用（隨身背包優先，不足從銀行箱補足）
    if config.deposit_fee_gold > 0 {
        deduct_gold(world, player, owner_serial, config.deposit_fee_gold).map_err(
            |err| match err {
                VendorError::InsufficientFunds => StableError::InsufficientGold {
                    required: config.deposit_fee_gold,
                },
                other => StableError::PersistenceFailed(format!("{other:?}")),
            },
        )?;
    }

    let Some(record) = build_stabled_record(world, pet, owner_serial) else {
        return Err(StableError::NotAPet(pet));
    };
    let pet_name = record.name.clone();
    let control_slots = record.control_slots;

    // 寫入持久化儲存
    let pet_id = store
        .deposit_pet(&record)
        .map_err(|e| StableError::PersistenceFailed(e.to_string()))?;

    // 歸還玩家跟隨者槽位
    if let Some(mut player_comp) = world.get_mut::<Player>(player) {
        player_comp.release_follower_slots(control_slots);
    }

    // 廣播移除物件並解除序列號註冊後 despawn
    let pet_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(pet));
    if let Some(serial) = pet_serial
        && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
    {
        bridge.broadcast_event(|_| {
            Some(EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }))
        });
    }
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.unregister_entity(pet);
    }
    let _ = world.despawn(pet);

    info!(
        "🐾 寵物「{}」(id={}) 已寄放至獸欄，主人=0x{:08X}，當前 {}/{}",
        pet_name,
        pet_id,
        owner_serial,
        current_count + 1,
        max_slots
    );

    Ok(StableDepositResult {
        pet_id,
        pet_name,
        fee_paid: config.deposit_fee_gold,
        stabled_count: current_count + 1,
        max_slots,
    })
}

/// 從獸欄領回單一寵物並於玩家身邊重新生成與恢復歸屬
pub fn stable_claim_pet(
    world: &mut World,
    player: Entity,
    stablemaster: Option<Entity>,
    pet_name: Option<&str>,
) -> Result<StableClaimResult, StableError> {
    ensure_stable_service(world);
    let config = *world.resource::<StableConfig>();

    let (owner_serial, player_tf, _npc) =
        validate_player_and_stablemaster(world, player, stablemaster, config.interact_range)?;

    let store = world.resource::<StableService>().store().clone();
    let candidates = store
        .list_owner_pets(owner_serial)
        .map_err(|e| StableError::PersistenceFailed(e.to_string()))?;

    let target = match pet_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            let lower = name.to_ascii_lowercase();
            candidates
                .into_iter()
                .find(|r| r.name.to_ascii_lowercase() == lower)
                .ok_or(StableError::StabledPetNotFound)?
        }
        None => candidates
            .into_iter()
            .next()
            .ok_or(StableError::StabledPetNotFound)?,
    };

    // 領回前先檢核玩家跟隨者控制槽位是否足夠，避免從資料庫刪除後無法生成
    {
        let Some(player_comp) = world.get::<Player>(player) else {
            return Err(StableError::PlayerMissingState);
        };
        if !player_comp.has_follower_capacity(target.control_slots) {
            return Err(StableError::FollowerSlotsFull {
                used: player_comp.followers(),
                max: player_comp.followers_max(),
            });
        }
    }

    let claimed = store
        .claim_pet(owner_serial, target.pet_id)
        .map_err(|e| StableError::PersistenceFailed(e.to_string()))?
        .ok_or(StableError::StabledPetNotFound)?;

    spawn_claimed_pet(
        world,
        owner_serial,
        player_tf,
        claimed,
        config.claim_spawn_offset,
    )
}

/// 領回玩家所有已寄放寵物（直到全部領完或跟隨者槽位不足為止）
pub fn stable_claim_all(
    world: &mut World,
    player: Entity,
    stablemaster: Option<Entity>,
) -> Result<Vec<StableClaimResult>, StableError> {
    let mut results = Vec::new();
    loop {
        match stable_claim_pet(world, player, stablemaster, None) {
            Ok(claimed) => results.push(claimed),
            Err(StableError::StabledPetNotFound) => break,
            Err(e) if !results.is_empty() && matches!(e, StableError::FollowerSlotsFull { .. }) => {
                break;
            }
            Err(e) => return Err(e),
        }
    }
    if results.is_empty() {
        return Err(StableError::StabledPetNotFound);
    }
    Ok(results)
}

fn spawn_claimed_pet(
    world: &mut World,
    owner_serial: u32,
    player_tf: Transform,
    record: StabledPetRecord,
    spawn_offset: f32,
) -> Result<StableClaimResult, StableError> {
    let mut spawn_tf = player_tf;
    spawn_tf.position.x = (spawn_tf.position.x + spawn_offset).min(f32::from(u16::MAX));

    let ai_config = MonsterAiConfig::new(
        spawn_tf.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
        spawn_tf.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
        spawn_tf.map_id,
        0,
        0,
        12,
        10,
        false,
    )
    .ok();

    let stats = CombatStats {
        strength: record.strength,
        dexterity: record.dexterity,
        intelligence: record.intelligence,
        hit_points: record.hit_points.max(1),
        max_hit_points: record.max_hit_points.max(1),
        mana: record.mana,
        max_mana: record.max_mana,
        stamina: record.stamina,
        max_stamina: record.max_stamina,
        ..CombatStats::default()
    };

    let appearance = UoAppearance {
        body_type: record.body_type,
        hue: record.hue,
        status_flags: 0x00,
        notoriety: record.notoriety.max(1),
    };

    let mut sync = NetworkSync::default();
    sync.mark_dirty(component_flags::MOBILE | component_flags::TRANSFORM);

    let mut entity_mut = world.spawn((
        spawn_tf,
        Mobile::default(),
        appearance,
        stats,
        CombatState::default(),
        MonsterAiState::default(),
        Tag(record.name.clone()),
        sync,
    ));
    if let Some(cfg) = ai_config {
        entity_mut.insert(cfg);
    }
    if record.tamable {
        entity_mut.insert(Tamable::new(record.min_taming_skill, record.control_slots));
    }
    let pet_entity = entity_mut.id();

    let entity_serial = world
        .get_resource_mut::<EntityMappingManager>()
        .map(|mut mapping| mapping.register_entity(pet_entity));

    if let Err(err) = followers::try_register_follower(
        world,
        pet_entity,
        owner_serial,
        record.control_slots.max(1),
        None,
        true,
    ) {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(pet_entity);
        }
        let _ = world.despawn(pet_entity);
        warn!("領回寵物登記跟隨者失敗，已安全清理: {err}");
        return Err(StableError::PersistenceFailed(err));
    }

    info!(
        "🐾 寵物「{}」(id={}) 已從獸欄領回並生成於玩家身邊，entity={:?} serial={:?}",
        record.name, record.pet_id, pet_entity, entity_serial
    );

    Ok(StableClaimResult {
        pet_id: record.pet_id,
        pet_name: record.name,
        entity: pet_entity,
        entity_serial,
    })
}

/// 透過網路會話向玩家回報獸欄系統訊息
pub fn notify_stable_message(world: &mut World, session_id: SessionId, message: &str) {
    send_sys_message(world, session_id, message);
}

/// 網路橋接層語音指令處理入口（`stable` / `claim` / `claimall` / `stable list`）
pub fn handle_stable_speech_command_in_world(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    command: StableSpeechCommand,
) {
    ensure_stable_service(world);
    let config = *world.resource::<StableConfig>();

    let Some((stablemaster, _)) =
        find_nearest_living_stablemaster(world, player, config.interact_range)
    else {
        send_sys_message(
            world,
            session_id,
            "You must be near a stablemaster to do that.",
        );
        return;
    };

    match command {
        StableSpeechCommand::Deposit => {
            send_sys_message(world, session_id, "Which animal would you like to stable?");
            let callback = Box::new(move |world: &mut World, response: TargetCursorResponse| {
                match response.selection {
                    TargetSelection::Cancelled | TargetSelection::Location { .. } => {}
                    TargetSelection::Entity { serial, .. } => {
                        let pet_entity = world
                            .get_resource::<EntityMappingManager>()
                            .and_then(|m| m.get_entity(serial));
                        let Some(pet_entity) = pet_entity else {
                            send_sys_message(world, session_id, "That is not a valid pet.");
                            return;
                        };
                        match stable_deposit_pet(world, player, Some(stablemaster), pet_entity) {
                            Ok(res) => {
                                send_sys_message(
                                    world,
                                    session_id,
                                    &format!(
                                        "Your pet {} has been stabled ({}/{}). Fee: {} gold.",
                                        res.pet_name,
                                        res.stabled_count,
                                        res.max_slots,
                                        res.fee_paid
                                    ),
                                );
                            }
                            Err(err) => {
                                send_sys_message(
                                    world,
                                    session_id,
                                    &format!("Stable failed: {err}"),
                                );
                            }
                        }
                    }
                }
            });
            if let Err(err) = send_target_cursor_in_world(
                world,
                session_id,
                player_serial,
                TargetCursorType::Object,
                TargetCursorFlag::Neutral,
                callback,
            ) {
                warn!("下發獸欄寄放目標游標失敗: {err}");
            }
        }
        StableSpeechCommand::Claim(pet_name) => {
            match stable_claim_pet(world, player, Some(stablemaster), pet_name.as_deref()) {
                Ok(res) => {
                    send_sys_message(
                        world,
                        session_id,
                        &format!("Here is your pet {}.", res.pet_name),
                    );
                }
                Err(err) => {
                    send_sys_message(world, session_id, &format!("Claim failed: {err}"));
                }
            }
        }
        StableSpeechCommand::ClaimAll => {
            match stable_claim_all(world, player, Some(stablemaster)) {
                Ok(list) => {
                    send_sys_message(
                        world,
                        session_id,
                        &format!("You claimed {} pet(s) from the stable.", list.len()),
                    );
                }
                Err(err) => {
                    send_sys_message(world, session_id, &format!("Claim failed: {err}"));
                }
            }
        }
        StableSpeechCommand::List => match list_stabled_pets(world, player) {
            Ok(list) if list.is_empty() => {
                send_sys_message(world, session_id, "You have no pets in the stable.");
            }
            Ok(list) => {
                let names: Vec<String> = list.iter().map(|p| p.name.clone()).collect();
                send_sys_message(
                    world,
                    session_id,
                    &format!("Stabled pets ({}): {}", list.len(), names.join(", ")),
                );
            }
            Err(err) => {
                send_sys_message(world, session_id, &format!("Stable query failed: {err}"));
            }
        },
    }
}
