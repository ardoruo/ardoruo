//! 統一施法引擎（[W-16]）
//! 資料驅動的七大法系施法狀態機：扣資源 → 鎖動/詠唱動作 → 受擊打斷（fizzle）→ Target →
//! 技能漲點事件 → 呼叫 Rhai `on_cast(caster, target, spell_id)`。
//!
//! 架構邊界：本模組僅操作 ECS 世界與有界網路／腳本通道，不直接碰觸 Socket；
//! 所有錯誤透過 `Result` 向上傳遞，非測試代碼禁止 `.unwrap()`/`.expect()`。

use bevy_ecs::message::{MessageReader, Messages};
use bevy_ecs::prelude::*;
use serde::Deserialize;
use thiserror::Error;

use crate::core::ecs::components::{Item, Mobile, ParalyzeState, Player, Tag, Transform};
use crate::core::ecs::events::{
    DamageEvent, ItemUsedEvent, SkillUsedEvent, SpellCastCompletedEvent, TransformChangedEvent,
};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::healer::GhostState;
use crate::core::ecs::systems::inventory::Container;
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::skill::{ActiveBuffs, SkillId, SkillSet, uo_skill_name};
use crate::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::{ItemLocation, PlayerEquipment};
use crate::core::network_bridge::{
    ActionLock, EcsNetworkBridge, EcsToNetEvent, SkillDispatchKind, SkillDispatchQueue,
};
use crate::core::region::{MapFacet, SpellRuleKind};
use crate::core::script_host_bridge::{PendingInteractions, ScriptCallbackInvocation};
use crate::network::codec::UoPacket;

use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 施法引擎錯誤
#[derive(Debug, Error)]
pub enum SpellEngineError {
    #[error("找不到法術 ID {0}")]
    UnknownSpell(u16),
    #[error("施法者已死亡")]
    CasterDead,
    #[error("施法被行動狀態封鎖：{0}")]
    ActionBlocked(&'static str),
    #[error("施法者已在詠唱中")]
    AlreadyCasting,
    #[error("未詠唱中")]
    NotCasting,
    #[error("目前位於禁魔區域，無法施放任何法術")]
    AntiMagicZone,
    #[error("目前區域禁止施放此類法術 ({rule:?})")]
    RegionRestricted { rule: SpellRuleKind },
    #[error("缺少對應法術書 ({book_type:?})")]
    MissingSpellbook { book_type: SpellbookType },
    #[error("法術書尚未收錄法術 ID {spell_id}")]
    SpellNotUnlocked { spell_id: u16 },
    #[error("背包中缺少對應法術捲軸（法術 ID {spell_id}）")]
    MissingScroll { spell_id: u16 },
    #[error("技能 {skill_id:?} 等級 {skill_value:.1} 未達門檻 {min_skill:.1}")]
    InsufficientSkill {
        skill_id: SkillId,
        skill_value: f32,
        min_skill: f32,
    },
    #[error("法力不足：需要 {need}，當前 {have}")]
    InsufficientMana { need: u16, have: u16 },
    #[error("什一稅點數不足：需要 {need}，當前 {have}")]
    InsufficientTithing { need: u32, have: u32 },
    #[error("缺少材料：物品圖形 0x{reagent:04X}")]
    MissingReagent { reagent: u16 },
    #[error("法術 ID {spell_id} 需處於隱身或潛行狀態才可施放")]
    RequiresHidden { spell_id: u16 },
    #[error("業力限制：當前業力 {current} 高於上限 {required_max}")]
    KarmaRestriction { current: i32, required_max: i32 },
    #[error("法術登記表尚未初始化")]
    RegistryUnavailable,
}

/// 施法請求來源（決定法術書持有權與藥材／捲軸消耗規則）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastSource {
    /// 透過玩家法術書直接施法：需持有對應且已解鎖該法術之法術書，並消耗藥材
    Spellbook,
    /// 透過法術捲軸施法：無須法術書，消耗指定捲軸實體 1 張。
    ///
    /// `[待確認規格]`：捲軸施法藥材免除／減耗與 Mana 折減規則待確認，目前採免藥材並扣除法術定義 Mana。
    Scroll { scroll_entity: Entity },
    /// NPC／魔法怪原生施法：無須法術書、藥材、什一稅、Mana 與技能門檻檢定，僅檢核生存／封鎖與區域。
    NpcInnate,
}

/// Magery 法術捲軸起始圖形 ID（`0x1F2D`..=`0x1F6C` 對應法術 ID `1..=64`）。
///
/// `[待確認規格]`：Magery 第一環 1～7 捲軸與 ClassicUO 順序微調，以及其他六大法系捲軸圖形對照表待確認。
pub const MAGERY_SCROLL_BASE_ITEM_ID: u16 = 0x1F2D;
/// Magery 法術捲軸結束圖形 ID。
pub const MAGERY_SCROLL_MAX_ITEM_ID: u16 = 0x1F6C;

/// 由捲軸圖形 ID 推算對應法術 ID；非 Magery 捲軸圖形則回傳 `None`。
pub const fn scroll_item_id_to_spell_id(item_id: u16) -> Option<u16> {
    if item_id >= MAGERY_SCROLL_BASE_ITEM_ID && item_id <= MAGERY_SCROLL_MAX_ITEM_ID {
        Some((item_id - MAGERY_SCROLL_BASE_ITEM_ID) + 1)
    } else {
        None
    }
}

/// 由 Magery 法術 ID（`1..=64`）推算對應捲軸圖形 ID。
pub const fn spell_id_to_scroll_item_id(spell_id: u16) -> Option<u16> {
    if spell_id >= 1 && spell_id <= 64 {
        Some(MAGERY_SCROLL_BASE_ITEM_ID + (spell_id - 1))
    } else {
        None
    }
}

/// 對象模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TargetMode {
    #[default]
    None,
    #[serde(rename = "self")]
    SelfOnly,
    Harmful,
    Beneficial,
    Any,
}

/// 法術靜態定義，對應 `data/spells_registry.toml` 的一列 `[[spells]]`
#[derive(Debug, Clone, Deserialize)]
pub struct SpellDefinition {
    pub spell_id: u16,
    pub book_type: SpellbookTypeRef,
    pub circle: u8,
    pub mana: u16,
    #[serde(default)]
    pub tithing: u32,
    pub cast_ms: u32,
    pub min_skill: f32,
    pub max_skill: f32,
    #[serde(default)]
    pub reagents: Vec<u16>,
    pub target_mode: TargetMode,
    /// `[待確認規格]`：是否要求施法者必須處於隱身／潛行狀態方可施放（如 Backstab / Surprise Attack）
    #[serde(default)]
    pub requires_hidden: bool,
    /// `[待確認規格]`：詠唱開始時是否保留隱身狀態（避免潛行突襲或隱匿類忍術在詠唱瞬間破隱）
    #[serde(default)]
    pub preserve_hidden: bool,
    pub script_handler: String,
}

/// 與 `SpellbookType` 對應的 TOML 反序列化別名
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum SpellbookTypeRef {
    Magery,
    Necromancy,
    Chivalry,
    Bushido,
    Ninjitsu,
    Spellweaving,
    Mysticism,
}

impl SpellbookTypeRef {
    pub fn to_spellbook_type(self) -> SpellbookType {
        match self {
            SpellbookTypeRef::Magery => SpellbookType::Magery,
            SpellbookTypeRef::Necromancy => SpellbookType::Necromancy,
            SpellbookTypeRef::Chivalry => SpellbookType::Chivalry,
            SpellbookTypeRef::Bushido => SpellbookType::Bushido,
            SpellbookTypeRef::Ninjitsu => SpellbookType::Ninjitsu,
            SpellbookTypeRef::Spellweaving => SpellbookType::Spellweaving,
            SpellbookTypeRef::Mysticism => SpellbookType::Mysticism,
        }
    }

    pub fn to_skill_id(self) -> SkillId {
        match self {
            SpellbookTypeRef::Magery => SkillId::Magery,
            SpellbookTypeRef::Necromancy => SkillId::Necromancy,
            SpellbookTypeRef::Chivalry => SkillId::Chivalry,
            SpellbookTypeRef::Bushido => SkillId::Bushido,
            SpellbookTypeRef::Ninjitsu => SkillId::Ninjitsu,
            SpellbookTypeRef::Spellweaving => SkillId::Spellweaving,
            SpellbookTypeRef::Mysticism => SkillId::Mysticism,
        }
    }
}

/// 法術登記表資源：從 TOML 載入的靜態法術定義
#[derive(Resource, Debug, Clone, Default)]
pub struct SpellRegistry {
    spells: HashMap<u16, SpellDefinition>,
}

impl SpellRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 從 TOML 字串載入登記表
    pub fn from_toml(text: &str) -> Result<Self, SpellEngineError> {
        let file: SpellsTomlFile =
            toml::from_str(text).map_err(|_| SpellEngineError::RegistryUnavailable)?;
        let mut spells = HashMap::new();
        for def in file.spells {
            spells.insert(def.spell_id, def);
        }
        Ok(Self { spells })
    }

    /// 從檔案路徑載入
    pub fn load_from_path(path: &std::path::Path) -> Result<Self, SpellEngineError> {
        let text =
            std::fs::read_to_string(path).map_err(|_| SpellEngineError::RegistryUnavailable)?;
        Self::from_toml(&text)
    }

    /// 載入預設法術登記表：優先讀取磁碟 `data/spells_registry.toml`，若失敗則回退內嵌定義。
    pub fn load_default_registry() -> Self {
        let disk_path = std::path::Path::new("data/spells_registry.toml");
        if let Ok(registry) = Self::load_from_path(disk_path) {
            return registry;
        }
        Self::from_toml(include_str!("../../../../data/spells_registry.toml")).unwrap_or_else(
            |err| {
                warn!("⚠️ 無法載入內嵌 spells_registry.toml：{}", err);
                Self::new()
            },
        )
    }

    pub fn get(&self, spell_id: u16) -> Option<&SpellDefinition> {
        self.spells.get(&spell_id)
    }

    /// 註冊或覆寫單一法術定義（供特定法術體系套用完整資源／門檻表）。
    pub fn register_or_update(&mut self, def: SpellDefinition) {
        self.spells.insert(def.spell_id, def);
    }

    /// 查詢指定法術 ID 所屬環數（Magery 1～8 環，其他體系依定義檔欄位回傳）。
    pub fn circle_of(&self, spell_id: u16) -> Option<u8> {
        self.get(spell_id).map(|def| def.circle)
    }

    /// 依書別與環級查詢所有已註冊法術（依 `spell_id` 升冪排序，供 `T-03-16` 與 `T-03-34` 使用）。
    pub fn spells_in_book_and_circle(
        &self,
        book_type: SpellbookTypeRef,
        circle: u8,
    ) -> Vec<&SpellDefinition> {
        let mut matched: Vec<&SpellDefinition> = self
            .spells
            .values()
            .filter(|def| def.book_type == book_type && def.circle == circle)
            .collect();
        matched.sort_by_key(|def| def.spell_id);
        matched
    }

    /// 依書別查詢所有已註冊法術（依 `spell_id` 升冪排序）。
    pub fn spells_in_book(&self, book_type: SpellbookTypeRef) -> Vec<&SpellDefinition> {
        let mut matched: Vec<&SpellDefinition> = self
            .spells
            .values()
            .filter(|def| def.book_type == book_type)
            .collect();
        matched.sort_by_key(|def| def.spell_id);
        matched
    }

    pub fn len(&self) -> usize {
        self.spells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spells.is_empty()
    }

    pub fn iter(&self) -> std::collections::hash_map::Iter<'_, u16, SpellDefinition> {
        self.spells.iter()
    }
}

#[derive(Debug, Deserialize)]
struct SpellsTomlFile {
    spells: Vec<SpellDefinition>,
}

/// 施法狀態元件：附於正在詠唱的施法者身上
#[derive(Component, Debug, Clone)]
pub struct SpellCasting {
    pub spell_id: u16,
    pub target: Option<Entity>,
    pub elapsed_ms: u32,
    pub cast_ms: u32,
    pub source: Option<CastSource>,
}

/// NPC／魔法怪施法請求組件：由怪物 AI 寫入，並由 `spell_dispatch_system` 消費啟動詠唱。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingNpcSpellCast {
    pub spell_id: u16,
    pub target: Entity,
}

/// 施法開始結果
#[derive(Debug, Clone)]
pub struct CastStart {
    pub spell_id: u16,
    pub cast_ms: u32,
}

/// 施法完成結果
#[derive(Debug, Clone)]
pub struct CastOutcome {
    pub spell_id: u16,
    pub target: Option<Entity>,
    pub source: Option<CastSource>,
}

/// 計算套用 Faster Casting 後的實際詠唱時間（毫秒）。
///
/// `[待確認規格]`：每點 Faster Casting 縮減 250ms，最低詠唱時間下限 250ms；
/// 基礎詠唱為 0ms 時維持 0ms；負值不縮減。
pub const FASTER_CASTING_STEP_MS: u32 = 250;
pub const MIN_CAST_MS: u32 = 250;

pub fn effective_cast_ms(base_cast_ms: u32, faster_casting: i16) -> u32 {
    if base_cast_ms == 0 || faster_casting <= 0 {
        return base_cast_ms;
    }
    let reduction = (faster_casting as u32).saturating_mul(FASTER_CASTING_STEP_MS);
    base_cast_ms
        .saturating_sub(reduction)
        .max(MIN_CAST_MS.min(base_cast_ms))
}

/// 施法引擎資源：持有登記表
#[derive(Resource, Debug, Clone)]
pub struct SpellEngine {
    pub registry: SpellRegistry,
}

impl Default for SpellEngine {
    fn default() -> Self {
        Self {
            registry: SpellRegistry::load_default_registry(),
        }
    }
}

/// 檢查實體是否處於隱身或潛行狀態（同步相容 `T-03-08` `Mobile.hidden` 與 `ActiveBuffs` `0x0500` stealth 標記）。
pub fn is_entity_hidden_or_stealthed(world: &World, entity: Entity) -> bool {
    let mobile_hidden = world
        .get::<Mobile>(entity)
        .is_some_and(|mobile| mobile.hidden);
    let buff_stealth = world
        .get::<ActiveBuffs>(entity)
        .is_some_and(|buffs| buffs.buffs.iter().any(|b| b.buff_id == Some(0x0500)));
    mobile_hidden || buff_stealth
}

impl SpellEngine {
    pub fn with_registry(mut self, registry: SpellRegistry) -> Self {
        self.registry = registry;
        self
    }

    /// 取得唯讀法術註冊表（供怪物 AI 查詢法力消耗與法術定義）。
    pub fn registry(&self) -> &SpellRegistry {
        &self.registry
    }

    /// 啟動 NPC／魔法怪施法：重用 [`SpellEngine::begin_cast_inner`] 詠唱狀態機與結算管線。
    pub fn begin_npc_cast(
        &self,
        world: &mut World,
        caster: Entity,
        spell_id: u16,
        target: Entity,
    ) -> Result<CastStart, SpellEngineError> {
        self.begin_cast_inner(
            world,
            caster,
            spell_id,
            Some(target),
            Some(CastSource::NpcInnate),
        )
    }

    /// 開始詠唱（舊版相容入口：不檢查法術書持有權，但仍強制執行區域限制與原子性資源檢核）。
    pub fn begin_cast(
        &self,
        world: &mut World,
        caster: Entity,
        spell_id: u16,
        target: Option<Entity>,
    ) -> Result<CastStart, SpellEngineError> {
        self.begin_cast_inner(world, caster, spell_id, target, None)
    }

    /// 處理玩家施法請求（依 [`CastSource`] 檢核法術書或捲軸持有權、區域限制、技能門檻、Mana 與藥材）。
    ///
    /// 所有條件與資源均於唯讀階段完成檢核；任一條件不符立即拒絕且所有資源（Mana、藥材、捲軸）皆無損耗。
    ///
    /// `[待確認規格]`：施法成功率（Fizzle 機率檢定公式）、捲軸減耗／無藥材細節與咒語文字（Power Words）廣播待確認。
    pub fn begin_cast_with_source(
        &self,
        world: &mut World,
        caster: Entity,
        spell_id: u16,
        target: Option<Entity>,
        source: CastSource,
    ) -> Result<CastStart, SpellEngineError> {
        self.begin_cast_inner(world, caster, spell_id, target, Some(source))
    }

    fn begin_cast_inner(
        &self,
        world: &mut World,
        caster: Entity,
        spell_id: u16,
        target: Option<Entity>,
        source: Option<CastSource>,
    ) -> Result<CastStart, SpellEngineError> {
        let def = self
            .registry
            .get(spell_id)
            .ok_or(SpellEngineError::UnknownSpell(spell_id))?;

        // 1. 詠唱互斥檢定
        if world.get::<SpellCasting>(caster).is_some() {
            return Err(SpellEngineError::AlreadyCasting);
        }

        // 2. 生存與行動封鎖檢定（含鬼魂、死亡、麻痺 T-02-07 與凍結）
        if world.get::<GhostState>(caster).is_some() {
            return Err(SpellEngineError::ActionBlocked("ghost"));
        }
        let (is_alive, current_mana, faster_casting) = {
            let stats = world
                .get::<CombatStats>(caster)
                .ok_or(SpellEngineError::CasterDead)?;
            (stats.is_alive(), stats.mana, stats.faster_casting)
        };
        if !is_alive {
            return Err(SpellEngineError::CasterDead);
        }
        if let Some(para) = world.get::<ParalyzeState>(caster)
            && !para.is_expired(current_unix_ms())
        {
            return Err(SpellEngineError::ActionBlocked("paralyzed"));
        }
        if let Some(lock) = world.get::<ActionLock>(caster) {
            if lock.frozen {
                return Err(SpellEngineError::ActionBlocked("frozen"));
            }
            if lock.paralyzed {
                return Err(SpellEngineError::ActionBlocked("paralyzed"));
            }
        }

        // 3. 區域施法限制與禁魔區檢定（T-01-05）
        validate_region_spell_rules(world, caster, def)?;

        // 4. 法術書或捲軸持有權檢定
        match source {
            Some(CastSource::Spellbook) => validate_spellbook_ownership(world, caster, def)?,
            Some(CastSource::Scroll { scroll_entity }) => {
                validate_scroll_ownership(world, caster, scroll_entity, spell_id)?;
            }
            Some(CastSource::NpcInnate) | None => {}
        }

        // 5. 技能門檻檢定（[待確認規格]：成功率檢定公式目前採 min_skill 門檻制；NPC 原生施法豁免）
        if !matches!(source, Some(CastSource::NpcInnate)) {
            let skill_id = def.book_type.to_skill_id();
            let skill_set =
                world
                    .get::<SkillSet>(caster)
                    .ok_or(SpellEngineError::InsufficientSkill {
                        skill_id,
                        skill_value: 0.0,
                        min_skill: def.min_skill,
                    })?;
            let skill_value = skill_set.get_skill_value(skill_id);
            if skill_value < def.min_skill {
                return Err(SpellEngineError::InsufficientSkill {
                    skill_id,
                    skill_value,
                    min_skill: def.min_skill,
                });
            }

            // 5.5 死靈法術業力限制檢定（T-02-10 串接，[待確認規格]）
            if let Err((current, required_max)) =
                crate::core::ecs::systems::necromancy::check_necromancy_karma_restriction(
                    world, caster, spell_id,
                )
            {
                return Err(SpellEngineError::KarmaRestriction {
                    current,
                    required_max,
                });
            }
        }

        // 5.5 隱身／潛行前置檢定（T-03-08 整合：支援 Mobile.hidden 與 ActiveBuffs stealth 標記）
        if def.requires_hidden && !is_entity_hidden_or_stealthed(world, caster) {
            return Err(SpellEngineError::RequiresHidden { spell_id });
        }

        // 6. 法力充足檢定（唯讀，不提前扣除；NPC 原生施法豁免）
        if !matches!(source, Some(CastSource::NpcInnate)) && current_mana < def.mana {
            return Err(SpellEngineError::InsufficientMana {
                need: def.mana,
                have: current_mana,
            });
        }

        // 7. 什一稅點數充足檢定（唯讀，不提前扣除；NPC 原生施法豁免）
        if !matches!(source, Some(CastSource::NpcInnate)) && def.tithing > 0 {
            let player = world
                .get::<Player>(caster)
                .ok_or(SpellEngineError::CasterDead)?;
            if player.tithing_points() < def.tithing {
                return Err(SpellEngineError::InsufficientTithing {
                    need: def.tithing,
                    have: player.tithing_points(),
                });
            }
        }

        // 8. 藥材充足檢定（唯讀，不提前扣除；捲軸與 NPC 原生施法免藥材 [待確認規格]）
        // 注意：所有資源（Mana／什一稅／藥材／捲軸）均於詠唱正常完成時再原子扣除，
        // 確保詠唱期間被打斷（移動／受擊）時不誤扣任何資源。
        let requires_reagents = !matches!(
            source,
            Some(CastSource::Scroll { .. } | CastSource::NpcInnate)
        );
        if requires_reagents {
            validate_reagents(world, caster, &def.reagents)?;
        }

        // 寫入施法狀態
        let cast_ms = effective_cast_ms(def.cast_ms, faster_casting);
        if !def.preserve_hidden {
            crate::core::ecs::systems::skill::hiding_stealth::reveal_hidden_entity(
                world,
                caster,
                crate::core::ecs::systems::skill::hiding_stealth::RevealReason::CastSpell,
            );
        }
        world.entity_mut(caster).insert(SpellCasting {
            spell_id,
            target,
            elapsed_ms: 0,
            cast_ms,
            source,
        });

        // 下發詠唱動畫（0x6E）與播放音效（0x54）
        notify_cast_start(world, caster, def)?;

        debug!(
            "✨ 施法開始：實體 {:?} 法術 ID {} 詠唱 {}ms 目標 {:?} 來源 {:?}",
            caster, spell_id, cast_ms, target, source
        );

        Ok(CastStart { spell_id, cast_ms })
    }

    /// 推進詠唱：每幀累計時間，達到 cast_ms 則完成施法；若期間陷入死亡／鬼魂／行動封鎖則中斷。
    pub fn tick_casting(&self, world: &mut World, delta_ms: u32) -> Vec<(Entity, CastOutcome)> {
        let mut completed: Vec<(Entity, CastOutcome)> = Vec::new();

        let casters: Vec<Entity> = {
            let mut query = world.query_filtered::<Entity, With<SpellCasting>>();
            query.iter(world).collect()
        };

        for caster in casters {
            let blocked_or_dead = world.get::<GhostState>(caster).is_some()
                || !world
                    .get::<CombatStats>(caster)
                    .map(|s| s.is_alive())
                    .unwrap_or(false)
                || world
                    .get::<ParalyzeState>(caster)
                    .map(|p| !p.is_expired(current_unix_ms()))
                    .unwrap_or(false)
                || world
                    .get::<ActionLock>(caster)
                    .map(|l| l.frozen || l.paralyzed)
                    .unwrap_or(false);
            if blocked_or_dead {
                world.entity_mut(caster).remove::<SpellCasting>();
                notify_fizzle(world, caster);
                continue;
            }

            let Some(mut casting) = world.get_mut::<SpellCasting>(caster) else {
                continue;
            };
            casting.elapsed_ms = casting.elapsed_ms.saturating_add(delta_ms);
            if casting.elapsed_ms >= casting.cast_ms {
                let outcome = CastOutcome {
                    spell_id: casting.spell_id,
                    target: casting.target,
                    source: casting.source,
                };
                world.entity_mut(caster).remove::<SpellCasting>();
                completed.push((caster, outcome));
            }
        }

        completed
    }

    /// 中斷詠唱（受擊 fizzle）：移除狀態並下發打斷反饋。
    pub fn interrupt_cast(&self, world: &mut World, caster: Entity) -> bool {
        let was_casting = world.get::<SpellCasting>(caster).is_some();
        if was_casting {
            world.entity_mut(caster).remove::<SpellCasting>();
            notify_fizzle(world, caster);
            debug!("💥 施法打斷：實體 {:?} fizzle", caster);
        }
        was_casting
    }

    /// 詠唱完成時執行資源二次唯讀檢核與原子扣除（Mana、什一稅、藥材或捲軸）。
    fn validate_and_consume_cast_resources(
        &self,
        world: &mut World,
        caster: Entity,
        def: &SpellDefinition,
        source: Option<CastSource>,
    ) -> Result<(), SpellEngineError> {
        let requires_mana = !matches!(source, Some(CastSource::NpcInnate));
        if requires_mana {
            let current_mana = world
                .get::<CombatStats>(caster)
                .ok_or(SpellEngineError::CasterDead)?
                .mana;
            if current_mana < def.mana {
                return Err(SpellEngineError::InsufficientMana {
                    need: def.mana,
                    have: current_mana,
                });
            }
        }

        if !matches!(source, Some(CastSource::NpcInnate)) && def.tithing > 0 {
            let player = world
                .get::<Player>(caster)
                .ok_or(SpellEngineError::CasterDead)?;
            if player.tithing_points() < def.tithing {
                return Err(SpellEngineError::InsufficientTithing {
                    need: def.tithing,
                    have: player.tithing_points(),
                });
            }
        }

        let requires_reagents = !matches!(
            source,
            Some(CastSource::Scroll { .. } | CastSource::NpcInnate)
        );
        if requires_reagents {
            validate_reagents(world, caster, &def.reagents)?;
        } else if let Some(CastSource::Scroll { scroll_entity }) = source {
            validate_scroll_ownership(world, caster, scroll_entity, def.spell_id)?;
        }

        // --- 全部唯讀檢核通過，以下執行原子扣除 ---
        if requires_mana {
            let mut stats_mut = world
                .get_mut::<CombatStats>(caster)
                .ok_or(SpellEngineError::CasterDead)?;
            if !stats_mut.use_mana(def.mana) {
                return Err(SpellEngineError::InsufficientMana {
                    need: def.mana,
                    have: stats_mut.mana,
                });
            }
        }

        if !matches!(source, Some(CastSource::NpcInnate)) && def.tithing > 0 {
            let mut player = world
                .get_mut::<Player>(caster)
                .ok_or(SpellEngineError::CasterDead)?;
            if !player.consume_tithing_points(def.tithing) {
                return Err(SpellEngineError::InsufficientTithing {
                    need: def.tithing,
                    have: player.tithing_points(),
                });
            }
        }

        if requires_reagents {
            for &reagent_id in &def.reagents {
                if !consume_reagent(world, caster, reagent_id) {
                    return Err(SpellEngineError::MissingReagent {
                        reagent: reagent_id,
                    });
                }
            }
        } else if let Some(CastSource::Scroll { scroll_entity }) = source {
            consume_scroll_entity(world, caster, scroll_entity);
        }

        Ok(())
    }

    /// 完成施法：原子扣除法力／藥材／捲軸、下發特效封包（0xC0）、發射完成事件與技能漲點、排入 Rhai 回呼。
    pub fn complete_cast(
        &self,
        world: &mut World,
        caster: Entity,
        outcome: &CastOutcome,
    ) -> Result<(), SpellEngineError> {
        let def = self
            .registry
            .get(outcome.spell_id)
            .ok_or(SpellEngineError::UnknownSpell(outcome.spell_id))?;

        // 詠唱正常完成時執行原子資源扣除
        self.validate_and_consume_cast_resources(world, caster, def, outcome.source)?;

        // 立即同步施法者 0xA2 法力更新
        let mana_sync = match (
            world
                .get::<crate::core::network_bridge::SessionLink>(caster)
                .copied(),
            world.get::<CombatStats>(caster),
        ) {
            (Some(link), Some(stats)) => Some((link, stats.max_mana, stats.mana)),
            _ => None,
        };
        if let Some((link, max_mana, mana)) = mana_sync
            && let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        {
            let _ = bridge.send_event(
                link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMana {
                    serial: link.player_serial,
                    max_mana,
                    mana,
                }),
            );
        }

        // 下發特效封包（0xC0）於施法者與目標之間
        notify_effect(world, caster, outcome.target, def)?;

        // 技能漲點事件
        let skill_id_u16 = def.book_type.to_skill_id().as_u16();
        let gain = 0.1f32; // 每次成功詠唱固定漲點（後續可依難度調整）
        if let Some(mut skill_set) = world.get_mut::<SkillSet>(caster) {
            let _ = skill_set.gain_skill(def.book_type.to_skill_id(), gain);
        }
        if let Some(mut messages) = world.get_resource_mut::<Messages<SkillUsedEvent>>() {
            messages.write(SkillUsedEvent {
                caster,
                skill_id: skill_id_u16,
                skill_name: uo_skill_name(skill_id_u16).to_string(),
                target: outcome.target,
                timestamp: Instant::now(),
            });
        }

        // 發射詠唱完成事件供後續 T-03-14 目標游標與效果結算串接
        if let Some(mut completed_msgs) =
            world.get_resource_mut::<Messages<SpellCastCompletedEvent>>()
        {
            completed_msgs.write(SpellCastCompletedEvent {
                caster,
                spell_id: outcome.spell_id,
                target: outcome.target,
                script_handler: def.script_handler.clone(),
                timestamp: Instant::now(),
            });
        }

        // 排入 Rhai on_cast 回呼（由腳本層分派執行 on_cast(caster, target, spell_id)）
        let caster_serial = entity_serial(world, caster).unwrap_or(0);
        let target_serial = outcome
            .target
            .and_then(|t| entity_serial(world, t))
            .unwrap_or(0);
        if let Some(mut pending) = world.get_resource_mut::<PendingInteractions>() {
            pending.push_callback(ScriptCallbackInvocation {
                name: def.script_handler.clone(),
                args: vec![
                    caster_serial.to_string(),
                    target_serial.to_string(),
                    outcome.spell_id.to_string(),
                ],
            });
        }

        info!(
            "🪄 施法完成：實體 {} 法術 {} → 目標 {:?}，已排入 Rhai {}",
            caster_serial,
            outcome.spell_id,
            outcome.target.map(|t| entity_serial(world, t).unwrap_or(0)),
            def.script_handler
        );

        Ok(())
    }
}

/// ECS 系統：每幀推進所有詠唱中的法術，完成後呼叫 complete_cast。
pub fn spell_casting_system(world: &mut World) {
    // Bevy 0.18 獨佔系統：手動取得 SpellEngine 與 Time 資源
    let delta_ms = world
        .get_resource::<bevy_time::Time>()
        .map(|t| t.delta().as_millis() as u32)
        .unwrap_or(0);

    let engine = world
        .get_resource::<SpellEngine>()
        .cloned()
        .unwrap_or_default();
    let completed = engine.tick_casting(world, delta_ms);

    for (caster, outcome) in completed {
        if let Err(e) = engine.complete_cast(world, caster, &outcome) {
            warn!("施法完成處理失敗：{}", e);
            notify_fizzle(world, caster);
        }
    }
}

/// ECS 系統：受擊打斷詠唱（fizzle）。損害事件目標若正在詠唱，立即中斷。
///
/// `[待確認規格]`：Protection 抗打斷或最低傷害門檻待確認，目前任何 `DamageEvent` 皆觸發打斷。
pub fn spell_interrupt_on_damage_system(
    mut damage_events: MessageReader<DamageEvent>,
    mut commands: Commands,
    casts: Query<&SpellCasting>,
    links: Query<&crate::core::network_bridge::SessionLink>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let interrupted: Vec<Entity> = damage_events.read().map(|ev| ev.target).collect();

    for target in interrupted {
        if let Ok(casting) = casts.get(target) {
            if matches!(casting.source, Some(CastSource::NpcInnate)) {
                continue;
            }
            commands.entity(target).remove::<SpellCasting>();
            if let Some(ref mut b) = bridge {
                let serial = links.get(target).map(|l| l.player_serial).unwrap_or(0);
                let _ = b.broadcast_event(|_| {
                    Some(EcsToNetEvent::SendPacket(UoPacket::Sound {
                        serial,
                        sound_id: 0x005C, // 法術打斷音效
                        x: 0,
                        y: 0,
                        z: 0,
                    }))
                });
                if let Ok(link) = links.get(target) {
                    let _ = b.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(build_spell_system_message(
                            "你的專注被打斷，施法失敗。",
                        )),
                    );
                }
            }
            debug!("💥 受擊打斷 fizzle：實體 {:?}", target);
        }
    }
}

/// ECS 系統：移動打斷詠唱（fizzle）。詠唱中發生座標位移即中斷（純轉向不打斷）。
///
/// `[待確認規格]`：部分特殊法術（如 Ninjitsu/Bushido 或移動詠唱特權）是否豁免移動打斷待確認。
pub fn spell_interrupt_on_move_system(
    mut move_events: MessageReader<TransformChangedEvent>,
    mut commands: Commands,
    casts: Query<&SpellCasting>,
    links: Query<&crate::core::network_bridge::SessionLink>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let moved: Vec<Entity> = move_events
        .read()
        .filter(|ev| ev.old_position != ev.new_position)
        .map(|ev| ev.entity)
        .collect();

    for caster in moved {
        if let Ok(casting) = casts.get(caster) {
            if matches!(casting.source, Some(CastSource::NpcInnate)) {
                continue;
            }
            commands.entity(caster).remove::<SpellCasting>();
            if let Some(ref mut b) = bridge {
                let serial = links.get(caster).map(|l| l.player_serial).unwrap_or(0);
                let _ = b.broadcast_event(|_| {
                    Some(EcsToNetEvent::SendPacket(UoPacket::Sound {
                        serial,
                        sound_id: 0x005C, // 法術打斷音效
                        x: 0,
                        y: 0,
                        z: 0,
                    }))
                });
                if let Ok(link) = links.get(caster) {
                    let _ = b.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(build_spell_system_message(
                            "你在詠唱期間移動，施法失敗。",
                        )),
                    );
                }
            }
            debug!("🏃 移動打斷 fizzle：實體 {:?}", caster);
        }
    }
}

/// ECS 系統：受擊解除睡眠。損害事件目標若帶有 "sleeping" 標籤（Mysticism Sleep/Mass Sleep），
// 立即移除標籤並恢復清醒；若同時處於石像化則不受影響（石像免疫睡眠）。
pub fn spell_sleep_wake_on_damage_system(
    mut damage_events: MessageReader<DamageEvent>,
    mut commands: Commands,
    sleeping: Query<&Tag>,
    links: Query<&crate::core::network_bridge::SessionLink>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let woken: Vec<Entity> = damage_events
        .read()
        .filter(|ev| {
            sleeping
                .get(ev.target)
                .map(|tag| tag.0 == "sleeping")
                .unwrap_or(false)
        })
        .map(|ev| ev.target)
        .collect();

    for target in woken {
        let _ = commands.entity(target).remove::<Tag>();
        if let Some(ref mut b) = bridge {
            let serial = links.get(target).map(|l| l.player_serial).unwrap_or(0);
            let _ = b.broadcast_event(|_| {
                Some(EcsToNetEvent::SendPacket(UoPacket::Sound {
                    serial,
                    sound_id: 0x005D, // 睡眠解除音效
                    x: 0,
                    y: 0,
                    z: 0,
                }))
            });
        }
        debug!("😴 受擊解除睡眠：實體 {:?}", target);
    }
}

/// 依區域規則檢核施法限制與禁魔區（`T-01-05`）。
fn validate_region_spell_rules(
    world: &World,
    caster: Entity,
    def: &SpellDefinition,
) -> Result<(), SpellEngineError> {
    let Some(region_registry) = world.get_resource::<RegionRegistryResource>() else {
        return Ok(());
    };
    let Some(transform) = world.get::<Transform>(caster) else {
        return Ok(());
    };
    let Ok(facet) = MapFacet::try_from(transform.map_id) else {
        return Ok(());
    };
    let x = transform.position.x.max(0.0) as u16;
    let y = transform.position.y.max(0.0) as u16;
    let rules = region_registry.0.rules_at(facet, x, y);

    if rules.spell_cast.is_anti_magic() {
        return Err(SpellEngineError::AntiMagicZone);
    }

    let rule_kind = match def.spell_id {
        22 => Some(SpellRuleKind::Teleport),
        32 => Some(SpellRuleKind::Recall),
        45 => Some(SpellRuleKind::Mark),
        52 => Some(SpellRuleKind::GateTravel),
        _ => match def.target_mode {
            TargetMode::Harmful => Some(SpellRuleKind::Harmful),
            TargetMode::Beneficial | TargetMode::SelfOnly => Some(SpellRuleKind::Beneficial),
            TargetMode::None | TargetMode::Any => None,
        },
    };

    if let Some(rule) = rule_kind
        && !rules.spell_cast.can_cast(rule)
    {
        return Err(SpellEngineError::RegionRestricted { rule });
    }

    Ok(())
}

/// 檢核施法者是否持有對應法術書且已解鎖指定法術。
fn validate_spellbook_ownership(
    world: &mut World,
    caster: Entity,
    def: &SpellDefinition,
) -> Result<(), SpellEngineError> {
    let expected_book = def.book_type.to_spellbook_type();
    let mut has_matching_book = false;
    let mut query = world.query::<(Entity, &SpellbookComponent, Option<&ItemLocation>)>();

    for (ent, book, loc) in query.iter(world) {
        if book.book_type != expected_book {
            continue;
        }
        let owned = ent == caster
            || matches!(
                loc,
                Some(ItemLocation::Backpack { owner } | ItemLocation::Equipped { owner, .. })
                    if *owner == caster
            );
        if !owned {
            continue;
        }
        has_matching_book = true;
        if book.has_spell(def.spell_id) {
            return Ok(());
        }
    }

    if has_matching_book {
        Err(SpellEngineError::SpellNotUnlocked {
            spell_id: def.spell_id,
        })
    } else {
        Err(SpellEngineError::MissingSpellbook {
            book_type: expected_book,
        })
    }
}

/// 檢核施法者背包中是否持有合法的法術捲軸實體。
fn validate_scroll_ownership(
    world: &World,
    caster: Entity,
    scroll_entity: Entity,
    spell_id: u16,
) -> Result<(), SpellEngineError> {
    let Some(item) = world.get::<Item>(scroll_entity) else {
        return Err(SpellEngineError::MissingScroll { spell_id });
    };
    let Some(loc) = world.get::<ItemLocation>(scroll_entity) else {
        return Err(SpellEngineError::MissingScroll { spell_id });
    };
    let in_backpack = matches!(loc, ItemLocation::Backpack { owner } if *owner == caster);
    if !in_backpack || item.amount == 0 {
        return Err(SpellEngineError::MissingScroll { spell_id });
    }
    if scroll_item_id_to_spell_id(item.item_id) != Some(spell_id) {
        return Err(SpellEngineError::MissingScroll { spell_id });
    }
    Ok(())
}

/// 唯讀檢核施法者背包內的藥材數量是否滿足法術需求（不修改任何狀態）。
fn validate_reagents(
    world: &mut World,
    owner: Entity,
    reagents: &[u16],
) -> Result<(), SpellEngineError> {
    if reagents.is_empty() {
        return Ok(());
    }
    let has_backpack = world
        .get::<PlayerEquipment>(owner)
        .and_then(|eq| eq.backpack_entity)
        .is_some();
    if !has_backpack {
        return Err(SpellEngineError::MissingReagent {
            reagent: reagents[0],
        });
    }

    let mut needed: HashMap<u16, u32> = HashMap::new();
    for &reagent_id in reagents {
        *needed.entry(reagent_id).or_insert(0) += 1;
    }

    let mut available: HashMap<u16, u32> = HashMap::new();
    let mut query = world.query::<(&Item, &ItemLocation)>();
    for (item, loc) in query.iter(world) {
        if matches!(loc, ItemLocation::Backpack { owner: o } if *o == owner)
            && needed.contains_key(&item.item_id)
        {
            *available.entry(item.item_id).or_insert(0) += u32::from(item.amount);
        }
    }

    for &reagent_id in reagents {
        let req = needed.get(&reagent_id).copied().unwrap_or(0);
        let have = available.get(&reagent_id).copied().unwrap_or(0);
        if have < req {
            return Err(SpellEngineError::MissingReagent {
                reagent: reagent_id,
            });
        }
    }

    Ok(())
}

/// 消耗玩家背包中的 1 張法術捲軸。
fn consume_scroll_entity(world: &mut World, owner: Entity, scroll_entity: Entity) {
    if let Err(err) =
        crate::core::item_network::consume_backpack_item_entity(world, owner, scroll_entity, 1)
    {
        warn!(
            "消耗法術捲軸失敗 (owner={owner:?}, scroll={scroll_entity:?}): {err}"
        );
    }
}

/// 從背包消耗一個指定圖形的材料物品（數量遞減，歸零則移除）
fn consume_reagent(world: &mut World, owner: Entity, reagent_id: u16) -> bool {
    let backpack = match world.get::<PlayerEquipment>(owner) {
        Some(eq) => eq.backpack_entity,
        None => return false,
    };
    let Some(bp) = backpack else {
        return false;
    };

    // 查詢背包內匹配的物品
    let item_entity: Option<Entity> = {
        let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
        let mut found: Option<Entity> = None;
        for (ent, item, loc) in query.iter(world) {
            if item.item_id == reagent_id
                && matches!(loc, ItemLocation::Backpack { owner: o } if *o == owner)
            {
                found = Some(ent);
                break;
            }
        }
        found
    };

    let Some(item_ent) = item_entity else {
        return false;
    };

    let mut removed = false;
    let mut despawned = false;
    if let Some(mut item) = world.get_mut::<Item>(item_ent) {
        if item.amount > 1 {
            item.amount -= 1;
            removed = true;
        } else {
            world.entity_mut(item_ent).despawn();
            removed = true;
            despawned = true;
        }
    }

    // 僅於實體實際銷毀時從背包容器移除引用
    if despawned && let Some(mut container) = world.get_mut::<Container>(bp) {
        container.items.retain(|&e| e != item_ent);
    }

    removed
}

/// 下發詠唱開始動畫與音效（廣播至所有會話；精確單播需 AOI 會話索引，見 W-12/W-13）
fn notify_cast_start(
    world: &mut World,
    caster: Entity,
    def: &SpellDefinition,
) -> Result<(), SpellEngineError> {
    let serial = entity_serial(world, caster).unwrap_or(0);

    // 0x6E CharacterAnimation：施法動作（action=0x0011 施法）
    let anim = UoPacket::CharacterAnimation {
        serial,
        action: 0x0011,
        frame_count: 4,
        repeat_count: 1,
        forward: true,
        repeat: false,
        delay: 50,
    };
    broadcast_packet(world, anim)?;

    // 0xE2 NewCharacterAnimation：織法／秘術等新法系施法動作
    if matches!(
        def.book_type,
        SpellbookTypeRef::Spellweaving | SpellbookTypeRef::Mysticism
    ) {
        let new_anim = UoPacket::NewCharacterAnimation {
            serial,
            action: 0x000B,
            sub_action: 0x0000,
            delay: 0,
        };
        broadcast_packet(world, new_anim)?;
    }

    // 0x54 Sound：詠唱音效
    let (x, y, z, _) =
        crate::core::sound::player_sound_position(world, caster).unwrap_or((0, 0, 0, 0));
    let sound = crate::core::sound::build_sound_packet(serial, 0x0152, x, y, z);
    broadcast_packet(world, sound)?;

    // 0xAE MessageUnicode：唸出法術咒語（Mantra / Power Words）
    if let Some(mantra) = mantra_for_spell(def.spell_id) {
        let caster_name = world
            .get::<Player>(caster)
            .map(|p| p.character_name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| {
                world
                    .get::<crate::core::ecs::components::Tag>(caster)
                    .map(|t| t.0.clone())
                    .filter(|n| !n.is_empty())
            })
            .unwrap_or_else(|| "Caster".to_string());
        let body_type = world
            .get::<Mobile>(caster)
            .and_then(|m| m.body_mod)
            .unwrap_or(0x0190);
        let speech = UoPacket::MessageUnicode {
            serial,
            body_type,
            speech_type: 0x08, // Spell speech
            hue: 0x03B2,
            font: 3,
            language: "ENU".to_string(),
            name: caster_name,
            text: mantra.to_string(),
        };
        broadcast_packet(world, speech)?;
    }

    Ok(())
}

/// 下發 fizzle 打斷音效（廣播）
fn notify_fizzle(world: &mut World, caster: Entity) {
    let serial = entity_serial(world, caster).unwrap_or(0);
    let (x, y, z, _) =
        crate::core::sound::player_sound_position(world, caster).unwrap_or((0, 0, 0, 0));
    let sound = crate::core::sound::build_sound_packet(serial, 0x005C, x, y, z);
    let _ = broadcast_packet(world, sound);
}

/// 下發施法特效（0xC0）
fn notify_effect(
    world: &mut World,
    caster: Entity,
    target: Option<Entity>,
    def: &SpellDefinition,
) -> Result<(), SpellEngineError> {
    let from_serial = entity_serial(world, caster).unwrap_or(0);
    let to_serial = target
        .and_then(|t| entity_serial(world, t))
        .unwrap_or(from_serial);

    // 0xC0 HuedGraphicalEffect（36 bytes）：特效圖形由 spell_id 決定
    let raw = crate::network::packets::server::HuedGraphicalEffectPacket {
        effect_type: 0x00,
        from: from_serial,
        to: to_serial,
        item_id: def.spell_id as u16,
        from_x: 0,
        from_y: 0,
        from_z: 0,
        to_x: 0,
        to_y: 0,
        to_z: 0,
        speed: 5,
        duration: 10,
        fixed_direction: false,
        explode: false,
        hue: 0,
        render_mode: 0,
    }
    .encode();
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let _ = bridge.broadcast_event(|_| Some(EcsToNetEvent::SendRawPacket(raw.clone())));
    }

    Ok(())
}

/// 廣播封包至所有會話（`UoPacket` 需 Clone）
fn broadcast_packet(world: &mut World, packet: UoPacket) -> Result<(), SpellEngineError> {
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return Ok(()); // 無網路橋接時靜默忽略（測試環境常見）
    };
    let _ = bridge.broadcast_event(|_| Some(EcsToNetEvent::SendPacket(packet.clone())));
    Ok(())
}

/// 取得實體的 UO 序列號（透過 SessionLink 或 EntityMappingManager）
fn entity_serial(world: &World, entity: Entity) -> Option<u32> {
    // 優先透過 SessionLink
    if let Some(link) = world.get::<crate::core::network_bridge::SessionLink>(entity) {
        return Some(link.player_serial);
    }
    // 其次透過 EntityMappingManager
    let mapping = world.get_resource::<EntityMappingManager>()?;
    mapping.get_serial(entity)
}

/// 獨佔系統：消費 [`SkillDispatchQueue`] 中的 `CastSpell` 請求與 NPC [`PendingNpcSpellCast`] 請求。
pub fn spell_dispatch_system(world: &mut World) {
    let requests = world
        .get_resource_mut::<SkillDispatchQueue>()
        .map(|mut queue| queue.drain_cast_spells())
        .unwrap_or_default();

    let mut npc_requests: Vec<(Entity, PendingNpcSpellCast)> = Vec::new();
    {
        let mut query = world.query::<(Entity, &PendingNpcSpellCast)>();
        for (entity, req) in query.iter(world) {
            npc_requests.push((entity, *req));
        }
    }
    if requests.is_empty() && npc_requests.is_empty() {
        return;
    }

    let Some(engine) = world.get_resource::<SpellEngine>().cloned() else {
        return;
    };

    for req in requests {
        if let SkillDispatchKind::CastSpell { spell_id } = req.kind
            && let Err(err) = engine.begin_cast_with_source(
                world,
                req.entity,
                spell_id,
                None,
                CastSource::Spellbook,
            )
        {
            debug!(
                "🚫 施法請求被拒：實體 {:?}（serial={}）法術 {}：{}",
                req.entity, req.player_serial, spell_id, err
            );
            send_spell_system_message(world, req.entity, &format_spell_error(&err));
        }
    }

    for (caster, req) in npc_requests {
        match engine.begin_npc_cast(world, caster, req.spell_id, req.target) {
            Ok(_) => {
                if let Ok(mut entity_mut) = world.get_entity_mut(caster) {
                    entity_mut.remove::<PendingNpcSpellCast>();
                }
            }
            Err(err) => {
                debug!(
                    "🚫 NPC 施法請求被拒：實體 {:?} 法術 {} 目標 {:?}：{}",
                    caster, req.spell_id, req.target, err
                );
            }
        }
    }
}

/// 取得 Magery 等經典法術對應的吟唱咒語（Mantra / Power Words）。
pub fn mantra_for_spell(spell_id: u16) -> Option<&'static str> {
    match spell_id {
        // Circle 1
        1 => Some("Uus Jux"),
        2 => Some("In Mani Ylem"),
        3 => Some("Rel Wis"),
        4 => Some("In Mani"),
        5 => Some("In Por Ylem"),
        6 => Some("In Lor"),
        7 => Some("Des Mani"),
        8 => Some("Ex Uus"),
        // Circle 2
        9 => Some("Ex Uus"),
        10 => Some("Uus Wis"),
        11 => Some("An Nox"),
        12 => Some("An Zu"),
        13 => Some("Kal Mani"),
        14 => Some("Uus Sanct"),
        15 => Some("An Ort"),
        16 => Some("Corp Por"),
        // Circle 3
        17 => Some("Vas Ort Flam"),
        18 => Some("An Ex Por"),
        19 => Some("Vas Mani"),
        20 => Some("In Nox"),
        21 => Some("Ort Por Ylem"),
        22 => Some("Rel Por"),
        23 => Some("Ex Por"),
        24 => Some("In Sanct Ylem"),
        // Circle 4
        25 => Some("Vas An Nox"),
        26 => Some("Vas Uus Sanct"),
        27 => Some("Des Sanct"),
        28 => Some("Vas Ort Grav"),
        29 => Some("In Vas Mani"),
        30 => Some("Por Ort Grav"),
        31 => Some("Ort Rel"),
        32 => Some("Kal Ort Por"),
        // Circle 5
        33 => Some("In Jux Hur Ylem"),
        34 => Some("An Grav"),
        35 => Some("Kal In Ex"),
        36 => Some("In Jux Sanct"),
        37 => Some("Por Corp Wis"),
        38 => Some("An Ex Por"),
        39 => Some("In Nox Grav"),
        40 => Some("Kal Xen"),
        // Circle 6
        41 => Some("An Ort"),
        42 => Some("Corp Por"),
        43 => Some("Vas Ort Flam"),
        44 => Some("Kal Vas Xen Hur"),
        45 => Some("Kal Por Ylem"),
        46 => Some("Vas Rel Por"),
        47 => Some("Wis Quas"),
        48 => Some("Vas Ort Grav"),
        // Circle 7
        49 => Some("Vas Ort Flam"),
        50 => Some("In Vas Grav Corp"),
        51 => Some("Kal Vas Flam"),
        52 => Some("Vas Rel Por"),
        53 => Some("Ort Sanct"),
        54 => Some("Vas An Ort"),
        55 => Some("Flam Kal Des Ylem"),
        56 => Some("Vas Ylem Wis"),
        // Circle 8
        57 => Some("In Vas Por"),
        58 => Some("Vas Corp Por"),
        59 => Some("An Corp"),
        60 => Some("Kal Vas Xen Corp"),
        61 => Some("Kal Vas Xen Ylem"),
        62 => Some("Kal Vas Xen Flam"),
        63 => Some("Kal Vas Xen An Flam"),
        64 => Some("Kal Vas Xen"),
        _ => None,
    }
}

fn build_spell_system_message(text: &str) -> UoPacket {
    UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0x00,
        hue: 0x0022,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: text.to_string(),
    }
}

/// 向施法者會話發送系統提示訊息。
pub fn send_spell_system_message(world: &mut World, caster: Entity, text: &str) {
    let Some(link) = world
        .get::<crate::core::network_bridge::SessionLink>(caster)
        .copied()
    else {
        return;
    };
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let _ = bridge.send_event(
        link.session_id,
        EcsToNetEvent::SendPacket(build_spell_system_message(text)),
    );
}

fn format_spell_error(err: &SpellEngineError) -> String {
    match err {
        SpellEngineError::UnknownSpell(id) => format!("未知的法術（ID {id}）。"),
        SpellEngineError::CasterDead => "死亡狀態下無法施法。".to_string(),
        SpellEngineError::ActionBlocked(_) => "你目前的狀態無法施法。".to_string(),
        SpellEngineError::AlreadyCasting => "你正在詠唱其他法術。".to_string(),
        SpellEngineError::NotCasting => "目前沒有進行中的施法。".to_string(),
        SpellEngineError::AntiMagicZone => "此區域禁止施放任何法術。".to_string(),
        SpellEngineError::RegionRestricted { .. } => "此區域禁止施放這類法術。".to_string(),
        SpellEngineError::MissingSpellbook { .. } => "你身上沒有對應的法術書。".to_string(),
        SpellEngineError::SpellNotUnlocked { spell_id } => {
            format!("你的法術書尚未收錄此法術（ID {spell_id}）。")
        }
        SpellEngineError::MissingScroll { .. } => "背包中缺少對應的法術捲軸。".to_string(),
        SpellEngineError::InsufficientSkill { .. } => {
            "你的技能等級不足，無法施放此法術。".to_string()
        }
        SpellEngineError::InsufficientMana { need, have } => {
            format!("法力不足（需要 {need}，目前 {have}）。")
        }
        SpellEngineError::InsufficientTithing { need, have } => {
            format!("什一稅點數不足（需要 {need}，目前 {have}）。")
        }
        SpellEngineError::MissingReagent { .. } => "施法所需藥材不足。".to_string(),
        SpellEngineError::RequiresHidden { .. } => {
            "必須處於隱身或潛行狀態才可施放此法術。".to_string()
        }
        SpellEngineError::KarmaRestriction { .. } => "目前的業力值不符合此法術的限制。".to_string(),
        SpellEngineError::RegistryUnavailable => "法術資料尚未準備完成。".to_string(),
    }
}

#[derive(Resource, Default)]
struct ScrollUseEventCursor(bevy_ecs::message::MessageCursor<ItemUsedEvent>);

/// 系統：消費雙擊物品事件（[`ItemUsedEvent`]），若為法術捲軸則啟動捲軸施法。
pub fn spell_scroll_use_system(world: &mut World) {
    world.init_resource::<ScrollUseEventCursor>();
    let events: Vec<(Entity, Entity, u16)> =
        world.resource_scope(|world, mut cursor: Mut<ScrollUseEventCursor>| {
            let Some(msgs) = world.get_resource::<Messages<ItemUsedEvent>>() else {
                return Vec::new();
            };
            cursor
                .0
                .read(msgs)
                .filter_map(|ev| {
                    let item_id = u16::try_from(ev.item_id).ok()?;
                    let spell_id = scroll_item_id_to_spell_id(item_id)?;
                    Some((ev.entity, ev.item_entity, spell_id))
                })
                .collect()
        });
    if events.is_empty() {
        return;
    }

    let Some(engine) = world.get_resource::<SpellEngine>().cloned() else {
        return;
    };

    for (caster, scroll_entity, spell_id) in events {
        if let Err(err) = engine.begin_cast_with_source(
            world,
            caster,
            spell_id,
            None,
            CastSource::Scroll { scroll_entity },
        ) {
            debug!(
                "🚫 捲軸施法被拒：實體 {:?} 捲軸 {:?} 法術 {}：{}",
                caster, scroll_entity, spell_id, err
            );
        }
    }
}

/// 獨佔系統註冊輔助：供 GameScheduler 呼叫，將施法系統加入排程
pub fn register_spell_systems(schedule: &mut bevy_ecs::schedule::Schedule) {
    schedule.add_systems(
        (
            (
                spell_dispatch_system
                    .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
                spell_scroll_use_system,
            ),
            (
                spell_interrupt_on_damage_system,
                spell_interrupt_on_move_system,
            ),
            spell_casting_system,
            super::spell_resolution::spell_cast_resolution_dispatch_system,
        )
            .chain(),
    );
    schedule.add_systems((
        spell_sleep_wake_on_damage_system,
        super::spell_resolution::target_cursor_prune_system,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Transform;
    use crate::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
    use crate::core::script_host_bridge::PendingInteractions;
    use glam::Vec3;
    use std::collections::HashSet;

    fn test_world() -> World {
        let (_sender, bridge) = create_network_bridge(8, 8);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<SpellEngine>();
        world.init_resource::<Messages<SkillUsedEvent>>();
        world.init_resource::<Messages<SpellCastCompletedEvent>>();
        world.init_resource::<PendingInteractions>();
        world
    }

    fn spawn_caster(world: &mut World, serial: u32, mana: u16, skill_value: f32) -> Entity {
        let entity = world
            .spawn((
                CombatStats {
                    mana,
                    max_mana: mana,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Player {
                    tithing_points: 100,
                    ..Default::default()
                },
                SessionLink {
                    session_id: SessionId(serial as u64),
                    player_serial: serial,
                    persistent_entity_id: serial as u64,
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SkillSet::new(),
            ))
            .id();
        // 初始化技能
        {
            let mut skill_set = world.get_mut::<SkillSet>(entity).expect("SkillSet 應存在");
            skill_set.add_skill(crate::core::ecs::systems::skill::Skill::new(
                SkillId::Magery,
                "Magery",
            ));
            if let Some(skill) = skill_set.get_skill_mut(SkillId::Magery) {
                skill.value = skill_value;
            }
        }
        // 準備背包並置入登記表中常用材料，避免施法因缺材料失敗
        let backpack = world.spawn(Container::default()).id();
        world.entity_mut(entity).insert(PlayerEquipment {
            backpack_entity: Some(backpack),
            ..Default::default()
        });
        let reagent_ids: [u16; 9] = [
            0x0F7A, 0x0F7B, 0x0F7D, 0x0F84, 0x0F85, 0x0F86, 0x0F88, 0x0F8C, 0x0F8D,
        ];
        let mut count = 0usize;
        for &reagent_id in &reagent_ids {
            let item_ent = world
                .spawn((
                    Item {
                        item_id: reagent_id,
                        amount: 1,
                        ..Default::default()
                    },
                    ItemLocation::Backpack { owner: entity },
                ))
                .id();
            if let Some(mut container) = world.get_mut::<Container>(backpack) {
                container.items.push(item_ent);
            }
        }
        entity
    }

    fn build_registry() -> SpellRegistry {
        let toml_text = include_str!("../../../../data/spells_registry.toml");
        SpellRegistry::from_toml(toml_text).expect("測試用登記表應解析成功")
    }

    fn build_engine(world: &mut World) -> SpellEngine {
        let registry = build_registry();
        let engine = SpellEngine { registry };
        world.insert_resource(engine.clone());
        engine
    }

    #[test]
    fn test_registry_loads_all_seven_books() {
        let registry = build_registry();
        assert!(!registry.is_empty(), "登記表不應為空");
        // 檢查七大法系皆有法術
        let mut books = HashSet::new();
        for (_, def) in registry.iter() {
            books.insert(def.book_type);
        }
        assert_eq!(books.len(), 7, "應包含七大法系");
    }

    #[test]
    fn test_registry_queries_all_magery_64_and_extended_books() {
        let registry = build_registry();
        // 標準 8 環（64 個 Magery 法術）皆可查詢環數與基礎定義
        for spell_id in 1u16..=64 {
            let expected_circle = ((spell_id - 1) / 8 + 1) as u8;
            assert_eq!(
                registry.circle_of(spell_id),
                Some(expected_circle),
                "Magery 法術 {} 環數應為 {}",
                spell_id,
                expected_circle
            );
            let def = registry
                .get(spell_id)
                .expect("Magery 64 個法術皆應存在定義");
            assert_eq!(def.book_type, SpellbookTypeRef::Magery);
            assert!(def.mana > 0, "Magery 法術 {} 法力應大於 0", spell_id);
            assert!(def.cast_ms > 0, "Magery 法術 {} 詠唱時間應大於 0", spell_id);
        }

        // 死靈與聖騎士等擴充法術書亦可查詢
        let necro = registry.get(101).expect("應包含 Necromancy 起始法術 101");
        assert_eq!(necro.book_type, SpellbookTypeRef::Necromancy);
        assert!(registry.circle_of(101).is_some());

        let chiv = registry.get(201).expect("應包含 Chivalry 起始法術 201");
        assert_eq!(chiv.book_type, SpellbookTypeRef::Chivalry);
        assert!(registry.circle_of(201).is_some());

        assert!(registry.get(0).is_none());
        assert!(registry.circle_of(9999).is_none());
    }

    #[test]
    fn test_begin_cast_success() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0001, 100, 25.0);
        let engine = build_engine(&mut world);

        let result = engine.begin_cast(&mut world, caster, 1, None);
        assert!(result.is_ok(), "施法開始應成功: {:?}", result.err());

        // 詠唱期間不應提前扣除法力（避免被打斷時誤扣）
        let stats = world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在");
        assert_eq!(stats.mana, 100, "詠唱期間不應提前扣除法力");

        // 應有 SpellCasting 元件
        assert!(
            world.get::<SpellCasting>(caster).is_some(),
            "應處於施法狀態"
        );

        // 詠唱正常完成後才原子扣除法力（spell_id=1 需要 4 mana）
        let completed = engine.tick_casting(&mut world, 2000);
        assert_eq!(completed.len(), 1);
        engine
            .complete_cast(&mut world, completed[0].0, &completed[0].1)
            .expect("施法完成應成功");
        let stats_after = world
            .get::<CombatStats>(caster)
            .expect("CombatStats 應存在");
        assert_eq!(stats_after.mana, 96, "詠唱完成後法力應扣除 4 點");
    }

    #[test]
    fn test_begin_cast_insufficient_mana() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0002, 2, 25.0); // 法力不足 4
        let engine = build_engine(&mut world);

        let result = engine.begin_cast(&mut world, caster, 1, None);
        assert!(
            matches!(
                result.as_ref().err(),
                Some(SpellEngineError::InsufficientMana { .. })
            ),
            "應回傳 InsufficientMana，實際：{:?}",
            result.err()
        );
    }

    #[test]
    fn test_begin_cast_insufficient_skill() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0003, 100, 0.0); // spell 7 = Reactive Armor，第 1 環 min_skill=1.0
        let engine = build_engine(&mut world);

        let result = engine.begin_cast(&mut world, caster, 7, None);
        assert!(
            matches!(
                result.as_ref().err(),
                Some(SpellEngineError::InsufficientSkill { .. })
            ),
            "應回傳 InsufficientSkill，實際：{:?}",
            result.err()
        );
    }

    #[test]
    fn test_begin_cast_unknown_spell() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0004, 100, 100.0);
        let engine = build_engine(&mut world);

        let result = engine.begin_cast(&mut world, caster, 65535, None);
        assert!(
            matches!(
                result.as_ref().err(),
                Some(SpellEngineError::UnknownSpell(_))
            ),
            "應回傳 UnknownSpell，實際：{:?}",
            result.err()
        );
    }

    #[test]
    fn test_tick_casting_completes() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0005, 100, 25.0);
        let engine = build_engine(&mut world);

        engine.begin_cast(&mut world, caster, 1, None).unwrap();

        // 累計超過 cast_ms（1500ms）
        let completed = engine.tick_casting(&mut world, 1500);
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].0, caster);
        assert_eq!(completed[0].1.spell_id, 1);

        // 施法狀態應已移除
        assert!(
            world.get::<SpellCasting>(caster).is_none(),
            "施法完成後狀態應移除"
        );
    }

    #[test]
    fn test_interrupt_cast_fizzle() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0006, 100, 25.0);
        let engine = build_engine(&mut world);

        engine.begin_cast(&mut world, caster, 1, None).unwrap();
        assert!(world.get::<SpellCasting>(caster).is_some());

        let interrupted = engine.interrupt_cast(&mut world, caster);
        assert!(interrupted, "應回傳 true 表示曾詠唱中");
        assert!(
            world.get::<SpellCasting>(caster).is_none(),
            "打斷後狀態應移除"
        );

        // 再次打斷應回傳 false
        let again = engine.interrupt_cast(&mut world, caster);
        assert!(!again, "未詠唱時打斷應回傳 false");
    }

    #[test]
    fn test_interrupt_cast_not_casting() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0007, 100, 25.0);
        let engine = build_engine(&mut world);

        let interrupted = engine.interrupt_cast(&mut world, caster);
        assert!(!interrupted, "未詠唱時打斷應回傳 false");
    }

    #[test]
    fn test_begin_cast_already_casting() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0008, 100, 25.0);
        let engine = build_engine(&mut world);

        engine.begin_cast(&mut world, caster, 1, None).unwrap();
        let result = engine.begin_cast(&mut world, caster, 2, None);
        assert!(
            matches!(
                result.as_ref().err(),
                Some(SpellEngineError::AlreadyCasting)
            ),
            "應回傳 AlreadyCasting，實際：{:?}",
            result.err()
        );
    }

    #[test]
    fn test_complete_cast_skill_gain_and_rhai_callback() {
        let mut world = test_world();
        let caster = spawn_caster(&mut world, 0x0000_0009, 100, 25.0);
        let engine = build_engine(&mut world);

        engine.begin_cast(&mut world, caster, 1, None).unwrap();
        let completed = engine.tick_casting(&mut world, 1500);
        assert_eq!(completed.len(), 1);
        let outcome = &completed[0].1;

        engine.complete_cast(&mut world, caster, outcome).unwrap();

        // 技能應漲點
        let skill_set = world.get::<SkillSet>(caster).expect("SkillSet 應存在");
        let skill = skill_set.get_skill(SkillId::Magery).expect("Magery 應存在");
        assert!(skill.value > 25.0, "技能應漲點，實際：{}", skill.value);

        // Rhai 回呼應已排入（spell_id=1 對應 Clumsy，handler 為 on_cast_clumsy）
        let mut pending = world
            .get_resource_mut::<PendingInteractions>()
            .expect("PendingInteractions 應存在");
        let callbacks = pending.take_callbacks();
        assert_eq!(callbacks.len(), 1);
        assert_eq!(callbacks[0].name, "on_cast_clumsy");
        assert_eq!(callbacks[0].args, vec!["9", "0", "1"]);
    }

    /// 載入 `scripts/spells/` 與 `scripts/skills/magery/` 下所有法系腳本，回傳 (路徑, AST)。
    fn load_spell_scripts() -> Vec<(std::path::PathBuf, rhai::AST)> {
        let dirs = [
            std::path::Path::new("scripts/spells"),
            std::path::Path::new("scripts/skills/magery"),
            std::path::Path::new("scripts/skills/necromancy"),
            std::path::Path::new("scripts/skills/chivalry"),
            std::path::Path::new("scripts/skills/bushido"),
            std::path::Path::new("scripts/skills/ninjitsu"),
        ];
        let mut engine = rhai::Engine::new();
        engine.set_max_expr_depths(64, 32);
        let mut out = Vec::new();
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries {
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                if path.extension().map_or(true, |ext| ext != "rhai") {
                    continue;
                }
                let Ok(source) = std::fs::read_to_string(&path) else {
                    continue;
                };
                match engine.compile(&source) {
                    Ok(ast) => out.push((path, ast)),
                    Err(e) => panic!("編譯腳本 {} 失敗: {}", path.display(), e),
                }
            }
        }
        out
    }

    #[test]
    fn test_magery_c1_c2_registry_routes_to_circle_1_2() {
        // [W-27] 登記表 Magery ID 1..=16 必須全部點向 scripts/skills/magery/circle_1_2.rhai
        let registry = build_registry();
        let mut scripts = load_spell_scripts();
        let circle1_2 = scripts
            .iter()
            .find(|(path, _)| path.file_name().unwrap().to_string_lossy() == "circle_1_2.rhai")
            .expect("scripts/skills/magery/circle_1_2.rhai 應被載入");

        let handlers: std::collections::HashSet<String> = circle1_2
            .1
            .iter_functions()
            .map(|meta| meta.name.to_string())
            .collect();

        for sid in 1..=16 {
            let def = registry
                .get(sid)
                .unwrap_or_else(|| panic!("登記表缺少 Magery spell_id {sid}"));
            assert_eq!(
                def.book_type,
                SpellbookTypeRef::Magery,
                "spell_id {sid} 應為 Magery 法系"
            );
            assert!(
                (sid <= 8 && def.circle == 1) || (sid >= 9 && def.circle == 2),
                "spell_id {sid} circle 應為 1～2"
            );
            assert_eq!(
                def.mana,
                if sid <= 8 { 4 } else { 6 },
                "spell_id {sid} 耗魔應為第 {circle} 環標準值",
                circle = if sid <= 8 { "1" } else { "2" }
            );
            assert!(
                handlers.contains(&def.script_handler),
                "spell_id {sid} handler '{}' 未在 circle_1_2.rhai 中定義",
                def.script_handler
            );
        }

        // 統一入口必須存在
        assert!(
            handlers.contains("on_cast"),
            "circle_1_2.rhai 應提供 on_cast 統一入口"
        );
    }

    #[test]
    fn test_magery_c1_c2_complete_cast_dispatches_circle_1_2_handlers() {
        // 逐一完成施法 spell_id 1..=16，確認 PendingInteractions 回呼名稱與參數正確
        for sid in 1..=16 {
            let mut world = test_world();
            let caster = spawn_caster(&mut world, 0x0000_0100 + sid as u32, 100, 100.0);
            let engine = build_engine(&mut world);

            engine
                .begin_cast(&mut world, caster, sid, None)
                .unwrap_or_else(|e| panic!("spell_id {sid} begin_cast 應成功: {e:?}"));
            let completed = engine.tick_casting(&mut world, 1500);
            assert_eq!(completed.len(), 1, "spell_id {sid} 應於 tick 後完成施法");

            let outcome = &completed[0].1;
            engine
                .complete_cast(&mut world, caster, outcome)
                .unwrap_or_else(|e| panic!("spell_id {sid} complete_cast 應成功: {e:?}"));

            let mut pending = world
                .get_resource_mut::<PendingInteractions>()
                .expect("PendingInteractions 應存在");
            let callbacks = pending.take_callbacks();
            assert_eq!(callbacks.len(), 1, "spell_id {sid} 應產生一個回呼");
            let handler = match sid {
                1 => "on_cast_clumsy",
                2 => "on_cast_create_food",
                3 => "on_cast_feeblemind",
                4 => "on_cast_heal",
                5 => "on_cast_magic_arrow",
                6 => "on_cast_night_sight",
                7 => "on_cast_reactive_armor",
                8 => "on_cast_weaken",
                9 => "on_cast_agility",
                10 => "on_cast_cunning",
                11 => "on_cast_cure",
                12 => "on_cast_harm",
                13 => "on_cast_magic_trap",
                14 => "on_cast_magic_untrap",
                15 => "on_cast_protection",
                16 => "on_cast_strength",
                _ => unreachable!(),
            };
            assert_eq!(
                callbacks[0].name, handler,
                "spell_id {sid} 應派發至 {handler}"
            );
            assert_eq!(
                callbacks[0].args,
                vec![
                    (0x0000_0100 + sid as u32).to_string(),
                    "0".to_string(),
                    sid.to_string()
                ],
                "spell_id {sid} 回呼參數應為 [施法者序號, 目標序號(0), 法術 ID]"
            );
        }
    }

    #[test]
    fn test_magery_c1_c2_scripts_execute_buffs_damage_heal_cure_trap() {
        // [W-27] 驗證 circle_1_2.rhai 腳本效果：Buff／Debuff、傷害、治療、解毒、陷阱標記。
        use crate::core::ecs::components::{Mobile, Tag};
        use crate::core::ecs::systems::skill::ActiveBuffs;
        use crate::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
        use crate::core::script_host_bridge::{
            ScopedScriptHostGuard, create_script_host_bridge, process_script_commands_in_world,
        };
        use crate::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};
        use glam::Vec3;
        use rhai::Engine;

        let (handle, bridge) =
            create_script_host_bridge(crate::core::script_host_bridge::DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let (_net_tx, net_bridge) = create_network_bridge(8, 64);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let caster = world
            .spawn((
                Mobile::default(),
                crate::core::ecs::systems::combat::CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    mana: 50,
                    max_mana: 50,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                Transform::new(Vec3::new(10.0, 20.0, 0.0), 0, 0),
                SessionLink {
                    session_id: SessionId(1),
                    player_serial: 0x0000_0100,
                    persistent_entity_id: 1,
                },
            ))
            .id();

        // 目標實體（含中毒標記，供 Cure 驗證移除）
        let target = world
            .spawn((
                Mobile::default(),
                crate::core::ecs::systems::combat::CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                Transform::new(Vec3::new(12.0, 20.0, 0.0), 0, 0),
                Tag::new("poisoned"),
            ))
            .id();

        let mut mapping = world
            .get_resource_mut::<EntityMappingManager>()
            .expect("EntityMappingManager 應存在");
        mapping.register_entity_with_serial(caster, 0x0000_0100);
        mapping.register_entity_with_serial(target, 0x0000_0200);

        let mut engine = Engine::new();
        engine.set_max_expr_depths(64, 32);
        BaseAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);
        ItemAPI::new().register(&mut engine);

        let ast = engine
            .compile(include_str!(
                "../../../../scripts/skills/magery/circle_1_2.rhai"
            ))
            .expect("circle_1_2.rhai 應編譯成功");

        let c_arg = (caster.to_bits() as i64).to_string();
        let t_arg = (target.to_bits() as i64).to_string();

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 2usize;

        // 1) Clumsy (sid=1) → target 應套用 DeBuff 0x0464 (dexterity -10)
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "1".to_string()),
            )
            .expect("on_cast Clumsy 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let target_buffs = world
            .get::<ActiveBuffs>(target)
            .expect("target 應有 ActiveBuffs");
        assert!(
            target_buffs.buffs.iter().any(|b| b.buff_id == Some(0x0464)),
            "Clumsy 應於目標套用 0x0464 DeBuff"
        );

        // 5) Magic Arrow (sid=5) → target 血量下降
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "5".to_string()),
            )
            .expect("on_cast Magic Arrow 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let hp_after_arrow = world
            .get::<crate::core::ecs::systems::combat::CombatStats>(target)
            .expect("target CombatStats 應存在")
            .hit_points;
        assert!(
            hp_after_arrow < 100,
            "Magic Arrow 應造成傷害，實際血量：{hp_after_arrow}"
        );

        // 4) Heal (sid=4) → target 血量回升
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "4".to_string()),
            )
            .expect("on_cast Heal 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let hp_after_heal = world
            .get::<crate::core::ecs::systems::combat::CombatStats>(target)
            .expect("target CombatStats 應存在")
            .hit_points;
        assert!(
            hp_after_heal > hp_after_arrow,
            "Heal 應回復血量，實際血量：{hp_after_heal} > {hp_after_arrow}"
        );

        // 11) Cure (sid=11) → target 的 "poisoned" 標記應被移除
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "11".to_string()),
            )
            .expect("on_cast Cure 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let poison_removed = world
            .get::<Tag>(target)
            .map(|tag| tag.0 != "poisoned")
            .unwrap_or(true);
        assert!(poison_removed, "Cure 應移除目標的 poisoned 標記");

        // 13) Magic Trap (sid=13) → target 標記 "magic_trap"
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "13".to_string()),
            )
            .expect("on_cast Magic Trap 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert!(
            world
                .get::<Tag>(target)
                .map(|tag| tag.0 == "magic_trap")
                .unwrap_or(false),
            "Magic Trap 應將目標標記為 magic_trap"
        );

        // 14) Magic Untrap (sid=14) → 移除 magic_trap 標記
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "14".to_string()),
            )
            .expect("on_cast Magic Untrap 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert!(
            world
                .get::<Tag>(target)
                .map(|tag| tag.0 != "magic_trap")
                .unwrap_or(true),
            "Magic Untrap 應移除 magic_trap 標記"
        );

        // 7) Reactive Armor (sid=7) → caster 套用 0x045D
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "7".to_string()),
            )
            .expect("on_cast Reactive Armor 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let caster_buffs = world
            .get::<ActiveBuffs>(caster)
            .expect("caster 應有 ActiveBuffs");
        assert!(
            caster_buffs.buffs.iter().any(|b| b.buff_id == Some(0x045D)),
            "Reactive Armor 應於施法者套用 0x045D Buff"
        );

        // 2) Create Food (sid=2) → 執行不得報錯，在無宿主場景下會回傳 UNIT
        let res = engine.call_fn::<rhai::Dynamic>(
            &mut rhai::Scope::new(),
            &ast,
            "on_cast",
            (c_arg.clone(), t_arg.clone(), "2".to_string()),
        );
        assert!(
            res.is_ok(),
            "on_cast Create Food 應安全執行：{:?}",
            res.err()
        );

        // 非法參數不得 panic
        for bad_args in [
            ("bad".to_string(), "1".to_string(), "1".to_string()),
            ("-1".to_string(), "-1".to_string(), "999".to_string()),
            ("".to_string(), "".to_string(), "".to_string()),
        ] {
            assert!(
                engine
                    .call_fn::<rhai::Dynamic>(
                        &mut rhai::Scope::new(),
                        &ast,
                        "on_cast",
                        bad_args.clone()
                    )
                    .is_ok(),
                "on_cast 非法輸入 {:?} 應安全略過",
                bad_args
            );
        }
    }

    #[test]
    fn test_spell_scripts_compile_and_cover_registry_handlers() {
        let scripts = load_spell_scripts();
        assert!(!scripts.is_empty(), "scripts/spells 應至少包含一個法系腳本");

        // 收集所有腳本定義的函式名
        let mut defined: HashSet<String> = HashSet::new();
        for (_, ast) in &scripts {
            for meta in ast.iter_functions() {
                defined.insert(meta.name.to_string());
            }
        }

        // 每個腳本都必須提供 on_cast(caster, target, spell_id) 統一入口
        assert!(defined.contains("on_cast"), "各法系腳本應提供 on_cast 入口");
        assert!(
            defined.contains("on_cast_animal_form_revert"),
            "忍者腳本應提供解除變身入口"
        );

        // 登記表內每一個 script_handler 都必須有對應的 Rhai 函式
        let registry = build_registry();
        for (_, def) in registry.iter() {
            assert!(
                defined.contains(&def.script_handler),
                "法術 {} 的 script_handler '{}' 在 scripts/spells 中找不到對應函式",
                def.spell_id,
                def.script_handler
            );
        }
    }

    #[test]
    fn test_spell_script_handlers_are_string_arg_safe() {
        // 回呼佇列以字串化參數傳遞；確保處理函式能安全消化字串或非法輸入而不 panic。
        let scripts = load_spell_scripts();
        let mut engine = rhai::Engine::new();
        engine.set_max_expr_depths(64, 32);
        crate::script_bridge::api::BaseAPI::new().register(&mut engine);
        crate::script_bridge::api::EntityAPI::new().register(&mut engine);
        crate::script_bridge::api::ItemAPI::new().register(&mut engine);

        let registry = build_registry();
        for (path, ast) in &scripts {
            let mut scope = rhai::Scope::new();
            // 1) 以字串參數呼叫每個 script_handler（模擬拍賣佇列）
            for (_, def) in registry.iter() {
                let Some(meta) = ast
                    .iter_functions()
                    .find(|m| m.name == def.script_handler.as_str())
                else {
                    continue;
                };

                let arg1 = "-1".to_string();
                let arg2 = "-1".to_string();
                let arg3 = "bad".to_string();
                let param_count = meta.params.len();
                // 註冊表呼叫一律以字串化參數模擬；Bushido 舊架勢只接受兩個 i64 參數，
                // 因此兩參數處理函式傳入數值，三參數處理函式傳入字串化序號。
                let result = match param_count {
                    0 => engine.call_fn::<rhai::Dynamic>(
                        &mut scope,
                        ast,
                        def.script_handler.as_str(),
                        (),
                    ),
                    1 => engine.call_fn::<rhai::Dynamic>(
                        &mut scope,
                        ast,
                        def.script_handler.as_str(),
                        (1i64,),
                    ),
                    2 => engine.call_fn::<rhai::Dynamic>(
                        &mut scope,
                        ast,
                        def.script_handler.as_str(),
                        (1i64, 2i64),
                    ),
                    _ => engine.call_fn::<rhai::Dynamic>(
                        &mut scope,
                        ast,
                        def.script_handler.as_str(),
                        (arg1, arg2, arg3),
                    ),
                };
                assert!(
                    result.is_ok(),
                    "腳本 {} 的 {} 以字串參數呼叫失敗: {:?}",
                    path.display(),
                    def.script_handler,
                    result.err()
                );
            }
            // 2) 以非法參數（負值）呼叫 on_cast，應安全略過
            let result = engine.call_fn::<rhai::Dynamic>(
                &mut scope,
                ast,
                "on_cast",
                ("-1".to_string(), "-1".to_string(), "bad".to_string()),
            );
            assert!(
                result.is_ok(),
                "腳本 {} 的 on_cast 非法輸入應安全略過: {:?}",
                path.display(),
                result.err()
            );
        }
    }

    #[test]
    fn test_magery_c3_c4_registry_routes_to_circle_3_4() {
        // [W-28] 驗證 Magery 第 3～4 環（ID 17..=32）在登記表中的路由與欄位。
        let registry = build_registry();
        let expected: &[(&str, u8, u16, &str)] = &[
            ("Bless", 3, 9, "on_cast_bless"),
            ("Fireball", 3, 9, "on_cast_fireball"),
            ("Magic Lock", 3, 9, "on_cast_magic_lock"),
            ("Poison", 3, 9, "on_cast_poison"),
            ("Telekinesis", 3, 9, "on_cast_telekinesis"),
            ("Teleport", 3, 9, "on_cast_teleport"),
            ("Unlock", 3, 9, "on_cast_unlock"),
            ("Wall of Stone", 3, 9, "on_cast_wall_of_stone"),
            ("Arch Cure", 4, 11, "on_cast_arch_cure"),
            ("Arch Protection", 4, 11, "on_cast_arch_protection"),
            ("Curse", 4, 11, "on_cast_curse"),
            ("Fire Field", 4, 11, "on_cast_fire_field"),
            ("Greater Heal", 4, 11, "on_cast_greater_heal"),
            ("Lightning", 4, 11, "on_cast_lightning"),
            ("Mana Drain", 4, 11, "on_cast_mana_drain"),
            ("Recall", 4, 11, "on_cast_recall"),
        ];
        for (i, (name, circle, mana, handler)) in expected.iter().enumerate() {
            let sid = 17 + i as u16;
            let def = registry
                .get(sid)
                .unwrap_or_else(|| panic!("缺少法術 ID {}", sid));
            match def.book_type {
                SpellbookTypeRef::Magery => {}
                other => panic!("{} 應為 Magery 書籍，實為 {:?}", name, other),
            }
            assert_eq!(def.circle, *circle, "{} 環數", name);
            assert_eq!(def.mana, *mana, "{} 耗魔", name);
            assert_eq!(def.script_handler, *handler, "{} 腳本處理常式", name);
        }
    }

    #[test]
    fn test_magery_c3_c4_scripts_execute_buffs_damage_heal_teleport_recall() {
        // [W-28] 驗證 circle_3_4.rhai 腳本效果：Buff、傷害、治療、傳送（LOS/跨地圖）、符石回憶。
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, set_script_assets};
        use crate::core::ecs::components::{Tag, Transform};
        use crate::core::ecs::systems::combat::CombatStats;
        use crate::core::ecs::systems::skill::ActiveBuffs;
        use crate::core::network_bridge::create_network_bridge;
        use crate::core::script_host_bridge::{
            ScopedScriptHostGuard, create_script_host_bridge, process_script_commands_in_world,
        };
        use crate::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};
        use glam::Vec3;
        use rhai::Engine;

        let _assets_guard = crate::core::asset_manager::SCRIPT_ASSETS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::core::asset_manager::clear_script_assets();

        set_script_assets(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(0, 64, 64, 0),
        ));

        let (handle, bridge) =
            create_script_host_bridge(crate::core::script_host_bridge::DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let (_net_tx, net_bridge) = create_network_bridge(8, 64);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let caster = world
            .spawn((Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),))
            .id();
        let target = world
            .spawn((
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                Tag::new("poisoned"),
                Transform::new(Vec3::new(12.0, 10.0, 0.0), 0, 0),
            ))
            .id();
        let rune = world
            .spawn((
                Tag::new("recall_target:150:200:0:0"),
                Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0),
            ))
            .id();

        let mut mapping = world
            .get_resource_mut::<EntityMappingManager>()
            .expect("EntityMappingManager 應存在");
        mapping.register_entity_with_serial(caster, 0x0000_0100);
        mapping.register_entity_with_serial(target, 0x0000_0200);
        mapping.register_entity_with_serial(rune, 0x0000_0300);

        let mut engine = Engine::new();
        engine.set_max_expr_depths(64, 32);

        let ast = engine
            .compile(include_str!(
                "../../../../scripts/skills/magery/circle_3_4.rhai"
            ))
            .expect("circle_3_4.rhai 應編譯成功");

        let c_arg = (caster.to_bits() as i64).to_string();
        let t_arg = (target.to_bits() as i64).to_string();
        let r_arg = (rune.to_bits() as i64).to_string();

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 3usize;

        BaseAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);
        ItemAPI::new().register(&mut engine);
        WorldAPI::new().register(&mut engine);

        // 1) Bless (sid=17) → target 套用祝福 Buff 0x0468
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "17".to_string()),
            )
            .expect("on_cast Bless 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let target_buffs = world
            .get::<ActiveBuffs>(target)
            .expect("target 應有 ActiveBuffs");
        assert!(
            target_buffs.buffs.iter().any(|b| b.buff_id == Some(0x0468)),
            "Bless 應於目標套用 0x0468 Buff"
        );

        // 2) Fireball (sid=18) → target 扣血
        let hp_before = world
            .get::<CombatStats>(target)
            .expect("target 應有 CombatStats")
            .hit_points;
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "18".to_string()),
            )
            .expect("on_cast Fireball 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let hp_after = world
            .get::<CombatStats>(target)
            .expect("target 應有 CombatStats")
            .hit_points;
        assert!(hp_after < hp_before, "Fireball 應造成傷害");

        // 3) Greater Heal (sid=29) → 回血（不低於受傷後）
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "29".to_string()),
            )
            .expect("on_cast Greater Heal 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let hp_healed = world
            .get::<CombatStats>(target)
            .expect("target 應有 CombatStats")
            .hit_points;
        assert!(hp_healed >= hp_after, "Greater Heal 應回復或維持血量");

        // 4) Teleport 成功 (sid=22)，同地圖且 LOS 暢通
        let tpos_ok = world
            .spawn((Transform::new(Vec3::new(20.0, 10.0, 0.0), 0, 0),))
            .id();
        let tpos_ok_arg = (tpos_ok.to_bits() as i64).to_string();
        crate::core::script_host_bridge::publish_script_snapshot_from_world(
            &mut world,
            0,
            time_of_day,
            weather.as_str(),
            entity_count,
            0,
        );
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), tpos_ok_arg, "22".to_string()),
            )
            .expect("on_cast Teleport 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let caster_pos = world
            .get::<Transform>(caster)
            .expect("caster 應有 Transform")
            .position;
        assert_eq!(
            caster_pos,
            Vec3::new(20.0, 10.0, 0.0),
            "Teleport 應將施法者傳送至目標座標"
        );

        // 5) Teleport 跨地圖 (sid=22) → 拒絕，位置不變
        let caster2 = world
            .spawn((Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),))
            .id();
        let c2_arg = (caster2.to_bits() as i64).to_string();
        let tpos_map1 = world
            .spawn((Transform::new(Vec3::new(20.0, 10.0, 0.0), 1, 0),))
            .id();
        let t2_arg = (tpos_map1.to_bits() as i64).to_string();
        crate::core::script_host_bridge::publish_script_snapshot_from_world(
            &mut world,
            0,
            time_of_day,
            weather.as_str(),
            entity_count,
            0,
        );
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c2_arg.clone(), t2_arg, "22".to_string()),
            )
            .expect("on_cast Teleport 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let caster2_pos = world
            .get::<Transform>(caster2)
            .expect("caster2 應有 Transform")
            .position;
        assert_eq!(
            caster2_pos,
            Vec3::new(10.0, 10.0, 0.0),
            "Teleport 跨地圖應被拒絕"
        );

        // 6) Teleport LOS 受阻 (sid=22)，目標超出地圖範圍 → 拒絕，位置不變
        let caster3 = world
            .spawn((Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),))
            .id();
        let c3_arg = (caster3.to_bits() as i64).to_string();
        let tpos_blocked = world
            .spawn((Transform::new(Vec3::new(200.0, 200.0, 0.0), 0, 0),))
            .id();
        let t3_arg = (tpos_blocked.to_bits() as i64).to_string();
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c3_arg.clone(), t3_arg, "22".to_string()),
            )
            .expect("on_cast Teleport 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let caster3_pos = world
            .get::<Transform>(caster3)
            .expect("caster3 應有 Transform")
            .position;
        assert_eq!(
            caster3_pos,
            Vec3::new(10.0, 10.0, 0.0),
            "Teleport LOS 受阻應被拒絕"
        );

        // 7) Recall (sid=32) 讀取符石 Tag 並將施法者傳送至儲存座標
        crate::core::script_host_bridge::publish_script_snapshot_from_world(
            &mut world,
            0,
            time_of_day,
            weather.as_str(),
            entity_count,
            0,
        );
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), r_arg.clone(), "32".to_string()),
            )
            .expect("on_cast Recall 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let recall_pos = world
            .get::<Transform>(caster)
            .expect("caster 應有 Transform")
            .position;
        assert_eq!(
            recall_pos,
            Vec3::new(150.0, 200.0, 0.0),
            "Recall 應循符石儲存的座標傳送"
        );
        crate::core::asset_manager::clear_script_assets();
    }

    #[test]
    fn test_script_body_mod_api_applies_and_clears_appearance() {
        use crate::core::ecs::components::Mobile;
        use crate::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
        use crate::core::script_host_bridge::{
            ScopedScriptHostGuard, create_script_host_bridge, process_script_commands_in_world,
        };
        use crate::script_bridge::api::{BaseAPI, EntityAPI};
        use rhai::{Engine, Scope};

        // 建立帶有受控宿主通道的 ECS 世界（含 EcsScriptBridge 資源），並安裝全域受控宿主
        let (handle, bridge) =
            create_script_host_bridge(crate::core::script_host_bridge::DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let (net_tx, net_bridge) = create_network_bridge(8, 64);
        let _net_tx = net_tx;
        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let entity = world
            .spawn((
                Mobile::default(),
                Transform::new(glam::Vec3::new(10.0, 20.0, 0.0), 0, 0),
                SessionLink {
                    session_id: SessionId(1),
                    player_serial: 0x0000_0100,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        world
            .get_resource_mut::<EntityMappingManager>()
            .expect("EntityMappingManager 應存在")
            .register_entity_with_serial(entity, 0x0000_0100);

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 1usize;

        let mut engine = Engine::new();
        BaseAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);

        // 透過 Rhai 呼叫 Entity::set_entity_body_mod（hue 為 i64，負值代表沿用原始染色）
        // 注意：無別名時宿主以實體 bits 解析目標，故以 scope 變數傳入實體 bits。
        let mut scope = Scope::new();
        scope.push("target_entity", entity.to_bits() as i64);
        let applied: bool = engine
            .eval_with_scope(
                &mut scope,
                "Entity::set_entity_body_mod(target_entity, 0x02ED, 0x044E)",
            )
            .expect("set_entity_body_mod 呼叫應成功");
        assert!(applied, "命令應成功送入受控通道");

        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let mobile = world.get::<Mobile>(entity).expect("Mobile 應存在");
        assert_eq!(mobile.body_mod, Some(0x02ED), "套用巫妖變身");
        assert_eq!(mobile.effective_hue(0x0401), 0x044E, "染色覆寫應生效");

        // 以 i64 負值表示「沿用原始染色」，不得 panic
        let applied: bool = engine
            .eval_with_scope(
                &mut scope,
                "Entity::set_entity_body_mod(target_entity, 0x00D6, -1)",
            )
            .expect("負值 hue 呼叫應成功");
        assert!(applied);
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let mobile = world.get::<Mobile>(entity).expect("Mobile 應存在");
        assert_eq!(mobile.body_mod, Some(0x00D6), "切成動物變身");
        assert_eq!(
            mobile.effective_hue(0x0401),
            0x0401,
            "負值 hue 應沿用原始染色"
        );

        // 清除變身，應還原原始外觀
        let cleared: bool = engine
            .eval_with_scope(&mut scope, "Entity::clear_entity_body_mod(target_entity)")
            .expect("clear_entity_body_mod 呼叫應成功");
        assert!(cleared);
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let mobile = world.get::<Mobile>(entity).expect("Mobile 應存在");
        assert_eq!(mobile.body_mod, None, "清除後應還原原始外觀");
    }

    #[test]
    fn test_spellweaving_and_mysticism_cast_packets_and_callbacks() {
        use tokio::sync::mpsc;

        let mut world = test_world();
        let (out_tx, mut out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        {
            let mut bridge = world
                .get_resource_mut::<EcsNetworkBridge>()
                .expect("EcsNetworkBridge 應存在");
            bridge.register_session(
                SessionId(1),
                "127.0.0.1:2593".parse().expect("合法位址"),
                out_tx,
            );
        }

        let caster = spawn_caster(&mut world, 0x0000_0010, 100, 90.0);
        {
            let mut skill_set = world.get_mut::<SkillSet>(caster).expect("SkillSet 應存在");
            skill_set.add_skill(crate::core::ecs::systems::skill::Skill::new(
                SkillId::Spellweaving,
                "Spellweaving",
            ));
            if let Some(s) = skill_set.get_skill_mut(SkillId::Spellweaving) {
                s.value = 90.0;
            }
            skill_set.add_skill(crate::core::ecs::systems::skill::Skill::new(
                SkillId::Mysticism,
                "Mysticism",
            ));
            if let Some(s) = skill_set.get_skill_mut(SkillId::Mysticism) {
                s.value = 90.0;
            }
        }
        // 為 Mysticism 679 準備背包與 Nightshade (0x0F88) 材料
        let backpack = world.spawn(Container::default()).id();
        world.entity_mut(caster).insert(PlayerEquipment {
            backpack_entity: Some(backpack),
            ..Default::default()
        });
        let reagent_item = world
            .spawn((
                Item {
                    item_id: 0x0F88,
                    amount: 1,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: caster },
            ))
            .id();
        if let Some(mut container) = world.get_mut::<Container>(backpack) {
            container.items.push(reagent_item);
        }

        let engine = build_engine(&mut world);

        // 1) Spellweaving 609 (Reaper Form)
        engine
            .begin_cast(&mut world, caster, 609, Some(caster))
            .expect("Spellweaving 609 應可開始詠唱");
        let completed = engine.tick_casting(&mut world, 2500);
        assert_eq!(completed.len(), 1);
        engine
            .complete_cast(&mut world, caster, &completed[0].1)
            .expect("Spellweaving 609 應完成施法");

        // 2) Mysticism 679 (Necrotic Bolt，消耗 0x0F88)
        engine
            .begin_cast(&mut world, caster, 679, Some(caster))
            .expect("Mysticism 679 應可開始詠唱");
        let completed = engine.tick_casting(&mut world, 2000);
        assert_eq!(completed.len(), 1);
        engine
            .complete_cast(&mut world, caster, &completed[0].1)
            .expect("Mysticism 679 應完成施法");

        // 驗證 0x6E、0xE2 動畫與 0xC0 特效封包皆有下發
        let mut has_6e = false;
        let mut has_e2 = false;
        let mut effect_ids = Vec::new();
        while let Ok(ev) = out_rx.try_recv() {
            match ev {
                EcsToNetEvent::SendPacket(pkt) => match pkt {
                    UoPacket::CharacterAnimation { .. } => has_6e = true,
                    UoPacket::NewCharacterAnimation { .. } => has_e2 = true,
                    _ => {}
                },
                EcsToNetEvent::SendRawPacket(raw) if raw.len() == 36 && raw[0] == 0xC0 => {
                    effect_ids.push(u16::from_be_bytes([raw[10], raw[11]]));
                }
                _ => {}
            }
        }
        assert!(has_6e, "應下發 0x6E CharacterAnimation");
        assert!(has_e2, "應下發 0xE2 NewCharacterAnimation");
        assert!(effect_ids.contains(&609), "應下發 609 的 0xC0 特效");
        assert!(effect_ids.contains(&679), "應下發 679 的 0xC0 特效");

        // 驗證 Rhai 回呼已排入
        let mut pending = world
            .get_resource_mut::<PendingInteractions>()
            .expect("PendingInteractions 應存在");
        let callbacks = pending.take_callbacks();
        assert_eq!(callbacks.len(), 2);
        // 登記表以統一入口 on_cast 分派，腳本再依 spell_id 呼叫對應函式。
        assert_eq!(callbacks[0].name, "on_cast");
        assert_eq!(callbacks[0].args.last().map(String::as_str), Some("609"));
        assert_eq!(callbacks[1].name, "on_cast");
        assert_eq!(callbacks[1].args.last().map(String::as_str), Some("679"));
    }

    #[test]
    fn test_spellweaving_and_mysticism_scripts_execute_effects_and_body_mod() {
        use crate::core::ecs::components::Mobile;
        use crate::core::network_bridge::create_network_bridge;
        use crate::core::script_host_bridge::{
            ScopedScriptHostGuard, create_script_host_bridge, process_script_commands_in_world,
        };
        use crate::script_bridge::api::{BaseAPI, EntityAPI};
        use rhai::{Engine, Scope};

        let (handle, bridge) =
            create_script_host_bridge(crate::core::script_host_bridge::DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let (_net_tx, net_bridge) = create_network_bridge(8, 64);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        let caster = world
            .spawn((
                Mobile::default(),
                CombatStats {
                    hit_points: 60,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Transform::new(Vec3::new(10.0, 20.0, 0.0), 0, 0),
                SessionLink {
                    session_id: SessionId(2),
                    player_serial: 0x0000_0200,
                    persistent_entity_id: 2,
                },
            ))
            .id();
        let target = world
            .spawn((
                Mobile::default(),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Transform::new(Vec3::new(12.0, 20.0, 0.0), 0, 0),
            ))
            .id();

        let mut engine = Engine::new();
        engine.set_max_expr_depths(64, 32);
        BaseAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);

        let sw_ast = engine
            .compile(include_str!("../../../../scripts/spells/spellweaving.rhai"))
            .expect("spellweaving.rhai 應編譯成功");
        let my_ast = engine
            .compile(include_str!("../../../../scripts/spells/mysticism.rhai"))
            .expect("mysticism.rhai 應編譯成功");

        let c_arg = (caster.to_bits() as i64).to_string();
        let t_arg = (target.to_bits() as i64).to_string();

        let mut sw_scope = Scope::new();
        for sid in ["601", "602", "605", "607", "609", "613", "614"] {
            let res = engine.call_fn::<rhai::Dynamic>(
                &mut sw_scope,
                &sw_ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), sid.to_string()),
            );
            assert!(
                res.is_ok(),
                "spellweaving on_cast({}) 應成功: {:?}",
                sid,
                res.err()
            );
        }

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 2usize;
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );

        let mobile = world.get::<Mobile>(caster).expect("Mobile 應存在");
        assert_eq!(
            mobile.body_mod,
            Some(0x011D),
            "Reaper Form 應套用 0x011D 外觀"
        );
        assert_eq!(
            mobile.effective_hue(0x0401),
            0x0497,
            "Reaper Form 應套用 0x0497 染色"
        );

        // 解除 Reaper Form
        engine
            .call_fn::<rhai::Dynamic>(
                &mut sw_scope,
                &sw_ast,
                "on_cast_reaper_form_revert",
                (c_arg.clone(),),
            )
            .expect("on_cast_reaper_form_revert 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(
            world.get::<Mobile>(caster).expect("Mobile 應存在").body_mod,
            None,
            "解除 Reaper Form 後應還原外觀"
        );

        // 執行 Mysticism 全法術與 Stone Form 變身/解除
        let mut my_scope = Scope::new();
        for sid in ["678", "679", "680", "683", "685", "688", "693"] {
            let res = engine.call_fn::<rhai::Dynamic>(
                &mut my_scope,
                &my_ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), sid.to_string()),
            );
            assert!(
                res.is_ok(),
                "mysticism on_cast({}) 應成功: {:?}",
                sid,
                res.err()
            );
        }
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(
            world.get::<Mobile>(caster).expect("Mobile 應存在").body_mod,
            Some(0x02C1),
            "Stone Form 應套用 0x02C1 外觀"
        );

        engine
            .call_fn::<rhai::Dynamic>(
                &mut my_scope,
                &my_ast,
                "on_cast_stone_form_revert",
                (c_arg.clone(),),
            )
            .expect("on_cast_stone_form_revert 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        assert_eq!(
            world.get::<Mobile>(caster).expect("Mobile 應存在").body_mod,
            None,
            "解除 Stone Form 後應還原外觀"
        );

        // 驗證缺參／非法參數僅警告略過且不 panic
        for bad_args in [
            ("bad".to_string(), "1".to_string(), "601".to_string()),
            ("-1".to_string(), "-1".to_string(), "999".to_string()),
            ("".to_string(), "".to_string(), "".to_string()),
        ] {
            assert!(
                engine
                    .call_fn::<rhai::Dynamic>(&mut sw_scope, &sw_ast, "on_cast", bad_args.clone())
                    .is_ok()
            );
            assert!(
                engine
                    .call_fn::<rhai::Dynamic>(&mut my_scope, &my_ast, "on_cast", bad_args)
                    .is_ok()
            );
        }
    }

    #[test]
    fn test_magery_c7_c8_gate_travel_resurrection_summon() {
        // [W-30] 驗證 circle_7_8.rhai：雙向臨時月門、復活、召喚與核心傷害/治療。
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, set_script_assets};
        use crate::core::ecs::components::{Tag, Transform};
        use crate::core::ecs::systems::combat::CombatStats;
        use crate::core::ecs::systems::skill::ActiveBuffs;
        use crate::core::network_bridge::create_network_bridge;
        use crate::core::script_host_bridge::{
            ScopedScriptHostGuard, create_script_host_bridge, process_script_commands_in_world,
        };
        use crate::script_bridge::api::{BaseAPI, EntityAPI, ItemAPI, WorldAPI};
        use glam::Vec3;
        use rhai::Engine;

        let _assets_guard = crate::core::asset_manager::SCRIPT_ASSETS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::core::asset_manager::clear_script_assets();

        set_script_assets(AssetManager::from_memory_terrain(
            MemoryTerrain::new().with_flat_map(0, 64, 64, 0),
        ));

        let (handle, bridge) =
            create_script_host_bridge(crate::core::script_host_bridge::DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let (_net_tx, net_bridge) = create_network_bridge(8, 64);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(net_bridge);
        world.init_resource::<EntityMappingManager>();

        // 先置一個佔位實體，使施法者 entity bits 非零，以便 Rhai 傳入的 owner_serial
        // 能以 register_entity_with_serial 匹配對應的 Player 實體（spawn_summon 所需）。
        world
            .spawn(Transform::new(Vec3::new(0.0, 0.0, 0.0), 0, 0))
            .id();

        let caster = world
            .spawn((
                Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Player {
                    ..Default::default()
                },
                SessionLink {
                    session_id: SessionId(1),
                    player_serial: 256,
                    persistent_entity_id: 256,
                },
                SkillSet::new(),
            ))
            .id();
        let target = world
            .spawn((
                Transform::new(Vec3::new(20.0, 10.0, 0.0), 0, 0),
                CombatStats {
                    hit_points: 10,
                    max_hit_points: 100,
                    ..Default::default()
                },
                ActiveBuffs::default(),
                Tag::new("victim"),
            ))
            .id();

        let caster_serial = caster.to_bits();
        let mut mapping = world
            .get_resource_mut::<EntityMappingManager>()
            .expect("EntityMappingManager 應存在");
        mapping.register_entity_with_serial(caster, caster_serial as u32);
        mapping.register_entity_with_serial(target, 0x0000_0200);

        let mut engine = Engine::new();
        engine.set_max_expr_depths(64, 32);

        let ast = engine
            .compile(include_str!(
                "../../../../scripts/skills/magery/circle_7_8.rhai"
            ))
            .expect("circle_7_8.rhai 應編譯成功");

        let c_arg = (caster.to_bits() as i64).to_string();
        let t_arg = (target.to_bits() as i64).to_string();

        let mut time_of_day = 12;
        let mut weather = "晴朗".to_string();
        let mut entity_count = 3usize;

        BaseAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);
        ItemAPI::new().register(&mut engine);
        WorldAPI::new().register(&mut engine);

        // (a) Chain Lightning (sid=49) → target 扣血
        let hp_before = world
            .get::<CombatStats>(target)
            .expect("target 應有 CombatStats")
            .hit_points;
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "49".to_string()),
            )
            .expect("on_cast Chain Lightning 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let hp_after = world
            .get::<CombatStats>(target)
            .expect("target 應有 CombatStats")
            .hit_points;
        assert!(hp_after < hp_before, "Chain Lightning 應造成傷害");

        // (b) Resurrection (sid=59) → 目標復活並回滿血量
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "59".to_string()),
            )
            .expect("on_cast Resurrection 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let resurrected = world
            .get::<CombatStats>(target)
            .expect("target 應有 CombatStats");
        assert_eq!(
            resurrected.hit_points, resurrected.max_hit_points,
            "Resurrection 應回滿血量"
        );

        // (c) Gate Travel (sid=52) → 建立雙向臨時月門，Item 數增加 2
        // 先發布世界快照，讓 Rhai `Entity::get_entity_transform` 能取得施法者與目標位置。
        crate::core::script_host_bridge::publish_script_snapshot_from_world(
            &mut world,
            0,
            time_of_day,
            weather.as_str(),
            entity_count,
            0,
        );
        let items_before = world.query::<&Item>().iter(&world).count();
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "52".to_string()),
            )
            .expect("on_cast Gate Travel 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let items_after = world.query::<&Item>().iter(&world).count();
        assert_eq!(items_after, items_before + 2, "Gate Travel 應建立兩座月門");
        let gate_positions: Vec<Vec3> = world
            .query::<(&Transform, &Item)>()
            .iter(&world)
            .map(|(transform, _item)| transform.position)
            .collect();
        assert!(
            gate_positions.contains(&Vec3::new(10.0, 10.0, 0.0)),
            "施法者端月門位置應正確"
        );
        assert!(
            gate_positions.contains(&Vec3::new(20.0, 10.0, 0.0)),
            "目標端月門位置應正確"
        );

        // (d) Energy Vortex (sid=58) → 召喚一隻實體（實體數增加 1）
        crate::core::script_host_bridge::publish_script_snapshot_from_world(
            &mut world,
            0,
            time_of_day,
            weather.as_str(),
            entity_count,
            0,
        );
        let ents_before = world.query::<Entity>().iter(&world).count();
        engine
            .call_fn::<rhai::Dynamic>(
                &mut rhai::Scope::new(),
                &ast,
                "on_cast",
                (c_arg.clone(), t_arg.clone(), "58".to_string()),
            )
            .expect("on_cast Energy Vortex 應成功");
        process_script_commands_in_world(
            &mut world,
            &mut time_of_day,
            &mut weather,
            &mut entity_count,
        );
        let ents_after = world.query::<Entity>().iter(&world).count();
        assert_eq!(ents_after, ents_before + 1, "Energy Vortex 應召喚一隻實體");

        // (e) 缺參／無效目標不 panic
        assert!(
            engine
                .call_fn::<rhai::Dynamic>(
                    &mut rhai::Scope::new(),
                    &ast,
                    "on_cast",
                    ("-1".to_string(), "-1".to_string(), "bad".to_string()),
                )
                .is_ok(),
            "on_cast(-1,-1,bad) 應僅警告略過且不 panic"
        );
        crate::core::asset_manager::clear_script_assets();
    }

    #[test]
    fn test_pending_npc_spell_cast_retained_on_error_and_removed_on_success() {
        let mut world = test_world();
        let target = world.spawn(Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0)).id();
        let mut skill_set = SkillSet::new();
        skill_set.add_skill(crate::core::ecs::systems::skill::Skill::new(
            SkillId::Magery,
            "Magery",
        ));
        if let Some(skill) = skill_set.get_skill_mut(SkillId::Magery) {
            skill.value = 100.0;
        }
        let caster = world
            .spawn((
                CombatStats {
                    mana: 100,
                    max_mana: 100,
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                skill_set,
                PendingNpcSpellCast {
                    spell_id: 5,
                    target,
                },
                SpellCasting {
                    spell_id: 1,
                    target: None,
                    elapsed_ms: 0,
                    cast_ms: 500,
                    source: Some(CastSource::NpcInnate),
                },
            ))
            .id();

        spell_dispatch_system(&mut world);
        assert!(
            world.get::<PendingNpcSpellCast>(caster).is_some(),
            "begin_npc_cast 失敗時應保留 PendingNpcSpellCast 供下幀重試"
        );

        world.entity_mut(caster).remove::<SpellCasting>();
        spell_dispatch_system(&mut world);
        assert!(
            world.get::<PendingNpcSpellCast>(caster).is_none(),
            "begin_npc_cast 成功後應移除 PendingNpcSpellCast"
        );
        let casting = world
            .get::<SpellCasting>(caster)
            .expect("成功啟動後應建立 SpellCasting");
        assert_eq!(casting.spell_id, 5);
        assert_eq!(casting.target, Some(target));
    }

    #[test]
    fn test_npc_innate_cast_exempts_mana_check_and_consumption() {
        let mut world = test_world();
        let target = spawn_caster(&mut world, 0x101, 50, 0.0);
        let npc = spawn_caster(&mut world, 0x102, 50, 0.0);
        let engine = build_engine(&mut world);
        world.entity_mut(npc).get_mut::<CombatStats>().expect("stats").mana = 0;

        // 即使 mana = 0，NpcInnate 仍可開始並完成 Lightning (spell_id = 30, mana = 11)
        engine
            .begin_npc_cast(&mut world, npc, 30, target)
            .expect("NpcInnate 0 mana 應允許開始施法");
        let outcome = CastOutcome {
            spell_id: 30,
            target: Some(target),
            source: Some(CastSource::NpcInnate),
        };
        engine
            .complete_cast(&mut world, npc, &outcome)
            .expect("NpcInnate 0 mana 應允許完成施法");
        assert_eq!(
            world.get::<CombatStats>(npc).expect("stats").mana,
            0,
            "NpcInnate 不應扣除法力"
        );

        // 若有 50 mana，完成施法後仍維持 50 mana
        world.entity_mut(npc).get_mut::<CombatStats>().expect("stats").mana = 50;
        engine
            .complete_cast(&mut world, npc, &outcome)
            .expect("NpcInnate 應完成施法");
        assert_eq!(
            world.get::<CombatStats>(npc).expect("stats").mana,
            50,
            "NpcInnate 完成後法力應保持 50 不減"
        );
    }

    #[test]
    fn test_spell_interrupt_on_damage_exempts_npc_innate() {
        let mut world = test_world();
        world.init_resource::<Messages<DamageEvent>>();

        let npc = world
            .spawn(SpellCasting {
                spell_id: 30,
                target: None,
                elapsed_ms: 0,
                cast_ms: 1000,
                source: Some(CastSource::NpcInnate),
            })
            .id();
        let player = world
            .spawn(SpellCasting {
                spell_id: 30,
                target: None,
                elapsed_ms: 0,
                cast_ms: 1000,
                source: Some(CastSource::Spellbook),
            })
            .id();
        let scroll_caster = world
            .spawn(SpellCasting {
                spell_id: 30,
                target: None,
                elapsed_ms: 0,
                cast_ms: 1000,
                source: Some(CastSource::Scroll {
                    scroll_entity: Entity::PLACEHOLDER,
                }),
            })
            .id();

        {
            let mut events = world.resource_mut::<Messages<DamageEvent>>();
            for target in [npc, player, scroll_caster] {
                events.write(DamageEvent {
                    source: Entity::PLACEHOLDER,
                    target,
                    damage: 10,
                    damage_type: crate::core::ecs::events::DamageType::Physical,
                    timestamp: std::time::Instant::now(),
                });
            }
        }

        let mut schedule = Schedule::default();
        schedule.add_systems(spell_interrupt_on_damage_system);
        schedule.run(&mut world);

        assert!(
            world.get::<SpellCasting>(npc).is_some(),
            "NpcInnate 詠唱應豁免受擊打斷"
        );
        assert!(
            world.get::<SpellCasting>(player).is_none(),
            "玩家 Spellbook 詠唱受擊應被打斷"
        );
        assert!(
            world.get::<SpellCasting>(scroll_caster).is_none(),
            "捲軸 Scroll 詠唱受擊應被打斷"
        );
    }

    #[test]
    fn test_spell_interrupt_on_move_exempts_only_npc_innate() {
        use tokio::sync::mpsc;

        let mut world = test_world();
        world.init_resource::<Messages<TransformChangedEvent>>();
        let (out_tx, mut out_rx) = mpsc::channel::<EcsToNetEvent>(16);
        {
            let mut bridge = world
                .get_resource_mut::<EcsNetworkBridge>()
                .expect("EcsNetworkBridge 應存在");
            bridge.register_session(
                SessionId(7),
                "127.0.0.1:12345".parse().expect("合法位址"),
                out_tx,
            );
        }

        let npc_innate = world
            .spawn(SpellCasting {
                spell_id: 30,
                target: None,
                elapsed_ms: 0,
                cast_ms: 1000,
                source: Some(CastSource::NpcInnate),
            })
            .id();
        let regular_npc = world
            .spawn(SpellCasting {
                spell_id: 30,
                target: None,
                elapsed_ms: 0,
                cast_ms: 1000,
                source: None,
            })
            .id();
        let player_spellbook = world
            .spawn((
                SpellCasting {
                    spell_id: 30,
                    target: None,
                    elapsed_ms: 0,
                    cast_ms: 1000,
                    source: Some(CastSource::Spellbook),
                },
                crate::core::network_bridge::SessionLink {
                    session_id: SessionId(7),
                    player_serial: 0x0000_0007,
                    persistent_entity_id: 7,
                },
            ))
            .id();
        let player_scroll = world
            .spawn((
                SpellCasting {
                    spell_id: 30,
                    target: None,
                    elapsed_ms: 0,
                    cast_ms: 1000,
                    source: Some(CastSource::Scroll {
                        scroll_entity: Entity::PLACEHOLDER,
                    }),
                },
                crate::core::network_bridge::SessionLink {
                    session_id: SessionId(7),
                    player_serial: 0x0000_0008,
                    persistent_entity_id: 8,
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(spell_interrupt_on_move_system);

        // 1. NpcInnate 移動：不可 fizzle，且不得廣播 0x005C
        world
            .resource_mut::<Messages<TransformChangedEvent>>()
            .write(TransformChangedEvent {
                entity: npc_innate,
                old_position: (10.0, 10.0, 0),
                new_position: (11.0, 10.0, 0),
                old_rotation: 0.0,
                new_rotation: 0.0,
                timestamp: Instant::now(),
            });
        schedule.run(&mut world);

        assert!(
            world.get::<SpellCasting>(npc_innate).is_some(),
            "NpcInnate 移動不應 fizzle"
        );
        assert!(
            out_rx.try_recv().is_err(),
            "NpcInnate 移動不應廣播 0x005C"
        );

        // 2. 普通 NPC 與玩家（Spellbook / Scroll）移動：皆須 fizzle 並維持 0x005C 行為
        {
            let mut events = world.resource_mut::<Messages<TransformChangedEvent>>();
            for entity in [regular_npc, player_spellbook, player_scroll] {
                events.write(TransformChangedEvent {
                    entity,
                    old_position: (10.0, 10.0, 0),
                    new_position: (11.0, 10.0, 0),
                    old_rotation: 0.0,
                    new_rotation: 0.0,
                    timestamp: Instant::now(),
                });
            }
        }
        schedule.run(&mut world);

        assert!(
            world.get::<SpellCasting>(regular_npc).is_none(),
            "普通 NPC 移動仍應 fizzle"
        );
        assert!(
            world.get::<SpellCasting>(player_spellbook).is_none(),
            "玩家 Spellbook 移動仍應 fizzle"
        );
        assert!(
            world.get::<SpellCasting>(player_scroll).is_none(),
            "玩家 Scroll 移動仍應 fizzle"
        );

        let mut sound_005c_count = 0usize;
        let mut fizzle_msg_count = 0usize;
        while let Ok(ev) = out_rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                match pkt {
                    UoPacket::Sound { sound_id: 0x005C, .. } => sound_005c_count += 1,
                    UoPacket::MessageUnicode { text, .. }
                        if text.contains("你在詠唱期間移動，施法失敗。") =>
                    {
                        fizzle_msg_count += 1;
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(sound_005c_count, 3, "非 NpcInnate 的 3 次移動打斷應各廣播一次 0x005C");
        assert_eq!(fizzle_msg_count, 2, "兩位玩家施法者應各收到一次移動打斷系統訊息");
    }
}

#[cfg(test)]
mod necromancy_forms_tests;

#[cfg(test)]
mod necromancy_combat_tests;

#[cfg(test)]
mod chivalry_buff_tests;

#[cfg(test)]
mod chivalry_offense_tests;

#[cfg(test)]
mod bushido_tests;

#[cfg(test)]
mod ninjitsu_forms_tests;

#[cfg(test)]
mod ninjitsu_combat_tests;

#[cfg(test)]
mod spellweaving_support_tests;

#[cfg(test)]
mod spellweaving_offense_tests;

#[cfg(test)]
mod mysticism_offense_tests;

#[cfg(test)]
mod mysticism_utility_tests;
