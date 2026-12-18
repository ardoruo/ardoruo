//! 法術目標游標串接與通用法術效果結算框架（`T-03-14`）
//!
//! 職責：
//! 1. 訂閱 `T-03-13` 詠唱完成事件（[`SpellCastCompletedEvent`]），依目標模式分流：
//!    - 無目標（`None`）或自身目標（`SelfOnly`）或已帶目標：直接進入效果結算。
//!    - 需目標法術（`Harmful` / `Beneficial` / `Any` 且尚未指定目標）：透過 `T-03-02`
//!      `0x6C` 目標游標註冊中心下發游標並註冊一次性回呼。
//! 2. 提供通用法術效果結算介面（[`SpellEffectSpec`] / [`SpellEffectPrimitive`] /
//!    [`SpellEffectRegistry`]），涵蓋治療、屬性傷害、增益 Buff、負面 Debuff 與解除狀態。
//! 3. 接通跨系統連動：
//!    - `T-02-04`：目標抗性減傷、扣血（標記 `Changed<CombatStats>` 以觸發血量同步）、
//!      解除麻痺、發射 `DamageEvent` / `EntityDiedEvent` / `MonsterAggroEvent`。
//!    - `T-02-10`：依施法者與目標立場呼叫 `flag_criminal_in_world` 評估灰名／罪犯標記與 Karma 變動。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bevy_ecs::message::MessageCursor;
use bevy_ecs::prelude::*;
use glam::Vec3;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{
    Item, Mobile, ParalyzeState, Player, SummonComponent, Tag, Transform,
};
use crate::core::ecs::events::{
    DamageEvent, DamageType, EntityDiedEvent, MonsterAggroEvent, SpellCastCompletedEvent,
};
use crate::core::ecs::systems::bleed::BleedState;
use crate::core::ecs::systems::bushido::{BushidoAbility, BushidoConfig, BushidoState};
use crate::core::ecs::systems::combat::{
    ClampedResistances, CombatStats, ElementalResistances, ResistanceCaps,
    aggregate_equipment_resistances, apply_resistance_mitigation,
};
use crate::core::ecs::systems::combat_effects::{CombatEffect, EffectType, StackType};
use crate::core::ecs::systems::followers::{release_follower, try_register_follower};
use crate::core::ecs::systems::healer::GhostState;
use crate::core::ecs::systems::inventory::Equipment;
use crate::core::ecs::systems::item::ArmorStats;
use crate::core::ecs::systems::mysticism::{
    MysticismConfig, is_mysticism_spell, scale_mysticism_amount, scale_mysticism_duration,
};
use crate::core::ecs::systems::necromancy::{
    NecroFormKind, apply_necromancy_karma_settlement, clear_necro_form, summon_undead_in_world,
    toggle_or_switch_necro_form,
};
use crate::core::ecs::systems::notoriety::{
    NotorietyConfig, compute_player_notoriety, flag_criminal_in_world,
};
use crate::core::ecs::systems::region_notice::RegionRegistryResource;
use crate::core::ecs::systems::resurrection::{ResurrectionError, request_spell_resurrection};
use crate::core::ecs::systems::skill::SkillSet;
use crate::core::ecs::systems::spell_engine::{SpellEngine, TargetMode, send_spell_system_message};
use crate::core::ecs::systems::spellweaving::{
    ArcaneFocus, GiftOfLifeWard, SpellweavingConfig, SpellweavingShield,
    absorb_spellweaving_shield_damage, compute_arcane_circle_focus_level, current_unix_ms,
    is_spellweaving_spell, query_arcane_focus_level, query_spellweaving_skill,
    scale_spellweaving_amount, scale_spellweaving_duration, try_trigger_gift_of_life,
};
use crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::map::MapFacet as WorldMapFacet;
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink};
use crate::core::region::{MapFacet as RegionMapFacet, SpellRuleKind};
use crate::core::target_cursor::{
    DEFAULT_TARGET_CURSOR_TIMEOUT_SECS, TargetCursorFlag, TargetCursorRegistry, TargetCursorType,
    TargetSelection, send_target_cursor_in_world,
};
use crate::network::codec::UoPacket;

/// 通用法術結算可設定參數（`[待確認規格]`）
#[derive(Resource, Debug, Clone)]
pub struct SpellResolutionConfig {
    /// 預設最大施法距離（格數，Chebyshev 距離）。`[待確認規格]`：UO 標準多為 10～12 格。
    pub default_cast_range_tiles: u16,
    /// `0x6C` 目標游標逾時秒數。`[待確認規格]`：預設沿用 `T-03-02` 的 60 秒。
    pub cursor_timeout_secs: u64,
    /// 是否啟用視線（Line of Sight）檢核。`[待確認規格]`：目前預設為 `false`，保留擴充點。
    pub require_line_of_sight: bool,
    /// 對灰名／紅名玩家施放治療或增益法術是否標記施法者為罪犯。`[待確認規格]`
    pub beneficial_on_criminal_flags_caster: bool,
}

impl Default for SpellResolutionConfig {
    fn default() -> Self {
        Self {
            default_cast_range_tiles: 12,
            cursor_timeout_secs: DEFAULT_TARGET_CURSOR_TIMEOUT_SECS,
            require_line_of_sight: false,
            beneficial_on_criminal_flags_caster: true,
        }
    }
}

/// 法術影響範圍定義
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpellAreaOfEffect {
    /// 單體目標
    #[default]
    SingleTarget,
    /// 僅自身
    SelfOnly,
    /// 範圍法術（以目標點為中心之半徑格數，`[待確認規格]`）
    Area { radius_tiles: u16 },
}

/// 可透過法術解除的異常狀態種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispelStatusKind {
    /// 解除中毒（`Mobile.poison_state`）
    Poison,
    /// 解除麻痺（`ParalyzeState`）
    Paralyze,
    /// 解除流血（`BleedState`）
    Bleed,
    /// 解除特定 `CombatEffect`
    CombatEffect(EffectType),
    /// 解除死靈變身型態（`ActiveNecroForm`）
    NecroForm,
    /// 解除所有負面狀態（Poison / Paralyze / Bleed / 負面 CombatEffect）
    AllDebuffs,
}

/// 輔助／環境型法術原語種類（`[待確認規格]`：實際世界物件生成、開關鎖、傳送座標與場地實體留待對應系統／Rhai 擴充）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpellUtilityKind {
    CreateFood,
    NightSight,
    MagicTrap,
    MagicUntrap,
    MagicLock,
    Telekinesis,
    Teleport,
    Unlock,
    WallOfStone,
    Recall,
    SacredJourney,
    MysticismHealingStone,
    MysticismEnchant,
    MysticismSleep,
    MysticismStoneForm,
    MysticismSpellTrigger,
    DryadAllure,
    Incognito,
    Polymorph,
    Invisibility,
    Reveal,
    PoisonField,
    ParalyzeField,
    EnergyField,
    DispelField,
    Mark,
    GateTravel,
}

/// 空間傳送類法術種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeleportSpellKind {
    /// 短距閃現傳送（3 環 Teleport）
    Teleport,
    /// 標記目前座標至符石／施法者（6 環 Mark）
    Mark,
    /// 傳送至已標記座標（4 環 Recall）
    Recall,
    /// 開啟月門／跨區傳送至已標記座標（7 環 Gate Travel）
    GateTravel,
}

/// 已標記的空間傳送座標（供 Mark / Recall / Gate Travel 使用，`[待確認規格]`）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkedRuneLocation {
    pub map: WorldMapFacet,
    pub x: u16,
    pub y: u16,
    pub z: i8,
}

/// 善惡值（Karma）對法術效力的縮放設定（`[待確認規格]`：騎士道祈禱專用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KarmaScalingConfig {
    /// 基準縮放百分比（預設 100，即 1.0x）
    pub base_pct: i32,
    /// 最小縮放百分比（預設 25）
    pub min_pct: i32,
    /// 最大縮放百分比（預設 200）
    pub max_pct: i32,
    /// Karma 除以該分母後加到 base_pct（預設 32768 → 滿 Karma +100%）
    pub karma_divisor: i32,
    /// 若為 true，傷害效果僅對邪惡目標（Karma < 0 或紅／灰名）生效（如 Dispel Evil `[待確認規格]`）
    pub evil_targets_only: bool,
    /// 對邪惡目標的額外傷害加成百分比（例如 50 表示 +50%，`[待確認規格]`）
    pub evil_target_bonus_pct: i32,
}

impl KarmaScalingConfig {
    /// 騎士道預設善惡縮放（0 → 100%，+32768 → 200%，負值下限 25%，對邪惡目標額外 +50% 傷害）
    pub const fn chivalry_default() -> Self {
        Self {
            base_pct: 100,
            min_pct: 25,
            max_pct: 200,
            karma_divisor: 32768,
            evil_targets_only: false,
            evil_target_bonus_pct: 50,
        }
    }

    /// 驅邪類專用善惡縮放（僅對邪惡目標造成傷害，對中立／善良目標不造成傷害）
    pub const fn chivalry_evil_only() -> Self {
        Self {
            evil_targets_only: true,
            ..Self::chivalry_default()
        }
    }

    /// 依施法者 Karma 計算縮放百分比
    pub fn scale_pct(&self, karma: i32) -> i32 {
        let divisor = self.karma_divisor.max(1);
        let raw = self.base_pct + (karma.saturating_mul(100)) / divisor;
        raw.clamp(self.min_pct, self.max_pct)
    }
}

/// 通用法術效果原語（供七大法術體系共用組合）
#[derive(Debug, Clone, PartialEq)]
pub enum SpellEffectPrimitive {
    /// 治療目標生命值（`[待確認規格]`：後續可依施法者 Magery/EvalInt 動態縮放）
    Heal { amount: u16 },
    /// 對目標造成指定屬性傷害（經 `T-02-04` 抗性減傷與血量同步）
    Damage {
        base_damage: u16,
        damage_type: DamageType,
    },
    /// 施加增益 Buff（掛載 `CombatEffect`）
    ApplyBuff {
        effect_type: EffectType,
        intensity: u16,
        duration_secs: f32,
    },
    /// 施加負面 Debuff（掛載 `CombatEffect`）
    ApplyDebuff {
        effect_type: EffectType,
        intensity: u16,
        duration_secs: f32,
    },
    /// 解除目標身上指定負面狀態
    DispelStatus { kinds: Vec<DispelStatusKind> },
    /// 施加中毒狀態（串接 `T-02-05` `Mobile::poison`）
    InflictPoison { level: u8 },
    /// 吸取／扣減目標法力值（`[待確認規格]`：預設扣減固定法力，後續可依抗魔與 EvalInt 縮放）
    DrainMana { amount: u16 },
    /// 輔助／非直接戰鬥傷害類法術標記（食物、夜視、開關鎖、傳送、石牆等）
    Utility { kind: SpellUtilityKind },
    /// 啟動或切換武士道（Bushido）戰鬥姿態或單次攻擊招式（`T-03-19`）
    ActivateBushido { ability: BushidoAbility },
    /// 召喚隨從／生物（檢查跟隨者槽位上限，`[待確認規格]`）
    Summon {
        summon_id: &'static str,
        follower_slots: u8,
        duration_secs: f32,
    },
    /// 死靈變身切換／互斥替換（`T-03-17`）
    ToggleNecroForm { kind: NecroFormKind },
    /// 吸血轉換：對目標造成傷害（經 `T-02-04` 減傷）並依 `leech_bps` 轉換回復施法者生命（`T-03-17`）
    LifeDrain {
        base_damage: u16,
        damage_type: DamageType,
        leech_bps: u16,
    },
    /// 吸魔轉換：扣減目標法力並依 `transfer_bps` 補充施法者法力（`T-03-17`）
    ManaLeech { amount: u16, transfer_bps: u16 },
    /// 施加可疊加之負面詛咒／腐化狀態（`T-03-17`）
    ApplyStackingDebuff {
        effect_type: EffectType,
        intensity: u16,
        duration_secs: f32,
        stack_type: StackType,
        max_stacks: u8,
    },
    /// 生成死靈召喚物（受跟隨者槽位限制，`T-03-17`）
    SummonUndead {
        template_name: &'static str,
        control_slots: u8,
        duration_secs: u32,
        requires_corpse: bool,
    },
    /// 施加織法護盾／減傷組件（`T-03-21`，`[待確認規格]`）
    ApplyShield {
        base_absorption: u16,
        damage_reduction_pct: u8,
        duration_secs: f32,
    },
    /// 計算周圍施法者人數並賦予 `ArcaneFocus` 等級（`Arcane Circle`）
    GrantArcaneFocus { duration_secs: f32 },
    /// 斬殺傷害（目標血量百分比 <= 閾值時觸發高倍率爆發，`Word of Death`）
    ExecuteDamage {
        base_damage: u16,
        execute_threshold_pct: u8,
        execute_multiplier: f32,
        damage_type: DamageType,
    },
    /// 賦予死亡時自動復活保護（`Gift of Life`）
    GrantAutoResurrect { base_heal: u16, duration_secs: f32 },
    /// 空間傳送類法術（檢核 `T-01-05` 區域限制並呼叫 `T-01-09` 傳送同步）
    Teleport { kind: TeleportSpellKind },
    /// 高階復活（串接 `T-02-16` 復活確認流程）
    Resurrect { restore_hp_percent: u16 },
    /// 魔法解除（驅散召喚物、移除魔法場地或解除狀態）
    DispelMagic {
        dispel_summons: bool,
        dispel_fields: bool,
        dispel_debuffs: bool,
    },
}

/// 單一法術的通用效果規格定義
#[derive(Debug, Clone)]
pub struct SpellEffectSpec {
    pub spell_id: u16,
    pub target_mode: TargetMode,
    pub area: SpellAreaOfEffect,
    /// 範圍法術結算時是否排除施法者自身（預設 `false`；高階範圍攻擊與群體詛咒為 `true`）
    pub exclude_caster_in_area: bool,
    /// 若為 `Some`，覆蓋 [`SpellResolutionConfig::default_cast_range_tiles`]
    pub range_tiles: Option<u16>,
    /// 依序執行的標準效果原語清單
    pub effects: Vec<SpellEffectPrimitive>,
    /// 是否屬負面／冒犯性法術（決定 `0x6C` 游標旗標與 `T-02-10` 善惡判定）
    pub is_harmful: bool,
    /// 善惡值（Karma）效力縮放與對邪惡目標加成（`None` 表示不依 Karma 縮放）
    pub karma_scaling: Option<KarmaScalingConfig>,
}

impl SpellEffectSpec {
    pub fn new(spell_id: u16, target_mode: TargetMode, is_harmful: bool) -> Self {
        Self {
            spell_id,
            target_mode,
            area: match target_mode {
                TargetMode::SelfOnly => SpellAreaOfEffect::SelfOnly,
                _ => SpellAreaOfEffect::SingleTarget,
            },
            exclude_caster_in_area: false,
            range_tiles: None,
            effects: Vec::new(),
            is_harmful,
            karma_scaling: None,
        }
    }

    pub fn with_karma_scaling(mut self, scaling: KarmaScalingConfig) -> Self {
        self.karma_scaling = Some(scaling);
        self
    }

    pub fn with_area(mut self, area: SpellAreaOfEffect) -> Self {
        self.area = area;
        self
    }

    pub fn with_exclude_caster(mut self, exclude: bool) -> Self {
        self.exclude_caster_in_area = exclude;
        self
    }

    pub fn with_range_tiles(mut self, range_tiles: u16) -> Self {
        self.range_tiles = Some(range_tiles);
        self
    }

    pub fn with_effect(mut self, effect: SpellEffectPrimitive) -> Self {
        self.effects.push(effect);
        self
    }
}

/// 通用法術效果註冊表資源（供 `T-03-14` 與後續 `T-03-15..22` 七大法術體系註冊效果）
#[derive(Resource, Debug, Clone)]
pub struct SpellEffectRegistry {
    specs: HashMap<u16, SpellEffectSpec>,
}

impl Default for SpellEffectRegistry {
    fn default() -> Self {
        let mut registry = Self {
            specs: HashMap::new(),
        };
        registry.register_default_primitives();
        registry
    }
}

impl SpellEffectRegistry {
    pub fn empty() -> Self {
        Self {
            specs: HashMap::new(),
        }
    }

    pub fn register(&mut self, spec: SpellEffectSpec) {
        self.specs.insert(spec.spell_id, spec);
    }

    pub fn get(&self, spell_id: u16) -> Option<&SpellEffectSpec> {
        self.specs.get(&spell_id)
    }

    /// 註冊預設各法術體系效果原語（`[待確認規格]`：數值為基準可調參數，供測試與後續體系覆寫）
    fn register_default_primitives(&mut self) {
        self.register_magery_circles_1_to_4();
        self.register_magery_circles_5_to_8();
        self.register_necromancy_spells();
        self.register_chivalry_spells();
        self.register_bushido_spells();
        self.register_ninjitsu_spells();
        self.register_mysticism_spells();
        self.register_spellweaving_spells();
    }

    /// 註冊 Magery 第 1～4 環完整法術效果（ID 1..=32，`[待確認規格]`：數值係數、範圍半徑與持續時間採基準預設）
    pub fn register_magery_circles_1_to_4(&mut self) {
        // ===== 第 1 環（ID 1..=8）=====
        // 1: Clumsy
        self.register(
            SpellEffectSpec::new(1, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Slow,
                    intensity: 10,
                    duration_secs: 15.0,
                },
            ),
        );
        // 2: Create Food
        self.register(
            SpellEffectSpec::new(2, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::CreateFood,
                },
            ),
        );
        // 3: Feeblemind
        self.register(
            SpellEffectSpec::new(3, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Silence,
                    intensity: 10,
                    duration_secs: 30.0,
                },
            ),
        );
        // 4: Heal
        self.register(
            SpellEffectSpec::new(4, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::Heal { amount: 15 }),
        );
        // 5: Magic Arrow
        self.register(
            SpellEffectSpec::new(5, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 14,
                    damage_type: DamageType::Fire,
                },
            ),
        );
        // 6: Night Sight
        self.register(
            SpellEffectSpec::new(6, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::NightSight,
                },
            ),
        );
        // 7: Reactive Armor
        self.register(
            SpellEffectSpec::new(7, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Shield,
                    intensity: 10,
                    duration_secs: 60.0,
                },
            ),
        );
        // 8: Weaken
        self.register(
            SpellEffectSpec::new(8, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Weaken,
                    intensity: 10,
                    duration_secs: 30.0,
                },
            ),
        );

        // ===== 第 2 環（ID 9..=16）=====
        // 9: Agility
        self.register(
            SpellEffectSpec::new(9, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Haste,
                    intensity: 10,
                    duration_secs: 60.0,
                },
            ),
        );
        // 10: Cunning
        self.register(
            SpellEffectSpec::new(10, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 10,
                    duration_secs: 60.0,
                },
            ),
        );
        // 11: Cure (解除中毒)
        self.register(
            SpellEffectSpec::new(11, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::Poison],
                },
            ),
        );
        // 12: Harm (Cold 傷害)
        self.register(
            SpellEffectSpec::new(12, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 18,
                    damage_type: DamageType::Cold,
                },
            ),
        );
        // 13: Magic Trap
        self.register(
            SpellEffectSpec::new(13, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MagicTrap,
                },
            ),
        );
        // 14: Magic Untrap
        self.register(
            SpellEffectSpec::new(14, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MagicUntrap,
                },
            ),
        );
        // 15: Protection
        self.register(
            SpellEffectSpec::new(15, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Protection,
                    intensity: 15,
                    duration_secs: 60.0,
                },
            ),
        );
        // 16: Strength
        self.register(
            SpellEffectSpec::new(16, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 10,
                    duration_secs: 60.0,
                },
            ),
        );

        // ===== 第 3 環（ID 17..=24）=====
        // 17: Bless
        self.register(
            SpellEffectSpec::new(17, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 10,
                    duration_secs: 60.0,
                },
            ),
        );
        // 18: Fireball
        self.register(
            SpellEffectSpec::new(18, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 24,
                    damage_type: DamageType::Fire,
                },
            ),
        );
        // 19: Magic Lock
        self.register(
            SpellEffectSpec::new(19, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MagicLock,
                },
            ),
        );
        // 20: Poison (`[待確認規格]`：暫定等級 2 Regular Poison，後續依 Magery/Poisoning 技能縮放)
        self.register(
            SpellEffectSpec::new(20, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::InflictPoison { level: 2 }),
        );
        // 21: Telekinesis
        self.register(
            SpellEffectSpec::new(21, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Telekinesis,
                },
            ),
        );
        // 22: Teleport
        self.register(
            SpellEffectSpec::new(22, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Teleport {
                    kind: TeleportSpellKind::Teleport,
                },
            ),
        );
        // 23: Unlock
        self.register(
            SpellEffectSpec::new(23, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Unlock,
                },
            ),
        );
        // 24: Wall of Stone
        self.register(
            SpellEffectSpec::new(24, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::WallOfStone,
                },
            ),
        );

        // ===== 第 4 環（ID 25..=32）=====
        // 25: Arch Cure (範圍解毒)
        self.register(
            SpellEffectSpec::new(25, TargetMode::Beneficial, false)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::Poison],
                }),
        );
        // 26: Arch Protection (範圍保護)
        self.register(
            SpellEffectSpec::new(26, TargetMode::Beneficial, false)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Protection,
                    intensity: 15,
                    duration_secs: 60.0,
                }),
        );
        // 27: Curse
        self.register(
            SpellEffectSpec::new(27, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Weaken,
                    intensity: 15,
                    duration_secs: 30.0,
                },
            ),
        );
        // 28: Fire Field (`[待確認規格]`：暫以範圍火焰傷害結算，持續場地實體待場地系統擴充)
        self.register(
            SpellEffectSpec::new(28, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 12,
                    damage_type: DamageType::Fire,
                }),
        );
        // 29: Greater Heal
        self.register(
            SpellEffectSpec::new(29, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::Heal { amount: 40 }),
        );
        // 30: Lightning
        self.register(
            SpellEffectSpec::new(30, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 30,
                    damage_type: DamageType::Energy,
                },
            ),
        );
        // 31: Mana Drain (`[待確認規格]`：暫定吸取／扣減 20 點法力)
        self.register(
            SpellEffectSpec::new(31, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::DrainMana { amount: 20 }),
        );
        // 32: Recall
        self.register(
            SpellEffectSpec::new(32, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::Teleport {
                    kind: TeleportSpellKind::Recall,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Recall,
                }),
        );
    }

    /// 註冊 Magery 第 5～8 環完整法術效果（ID 33..=64，`[待確認規格]`：數值係數、召喚槽位與範圍半徑採可設定預設）
    pub fn register_magery_circles_5_to_8(&mut self) {
        // ===== 第 5 環（ID 33..=40）=====
        // 33: Blade Spirits
        self.register(
            SpellEffectSpec::new(33, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "blade_spirit",
                    follower_slots: 2,
                    duration_secs: 120.0,
                },
            ),
        );
        // 34: Dispel Field
        self.register(
            SpellEffectSpec::new(34, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_effect(SpellEffectPrimitive::DispelMagic {
                    dispel_summons: false,
                    dispel_fields: true,
                    dispel_debuffs: false,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::DispelField,
                }),
        );
        // 35: Incognito
        self.register(
            SpellEffectSpec::new(35, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Protection,
                    intensity: 5,
                    duration_secs: 60.0,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Incognito,
                }),
        );
        // 36: Magic Reflection
        self.register(
            SpellEffectSpec::new(36, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Shield,
                    intensity: 20,
                    duration_secs: 60.0,
                },
            ),
        );
        // 37: Mind Blast
        self.register(
            SpellEffectSpec::new(37, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 24,
                    damage_type: DamageType::Cold,
                },
            ),
        );
        // 38: Paralyze
        self.register(
            SpellEffectSpec::new(38, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Stun,
                    intensity: 1,
                    duration_secs: 8.0,
                },
            ),
        );
        // 39: Poison Field
        self.register(
            SpellEffectSpec::new(39, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::InflictPoison { level: 2 })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::PoisonField,
                }),
        );
        // 40: Summon Creature
        self.register(
            SpellEffectSpec::new(40, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "summoned_creature",
                    follower_slots: 1,
                    duration_secs: 120.0,
                },
            ),
        );

        // ===== 第 6 環（ID 41..=48）=====
        // 41: Dispel
        self.register(
            SpellEffectSpec::new(41, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::DispelMagic {
                    dispel_summons: true,
                    dispel_fields: false,
                    dispel_debuffs: true,
                },
            ),
        );
        // 42: Energy Bolt
        self.register(
            SpellEffectSpec::new(42, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 36,
                    damage_type: DamageType::Energy,
                },
            ),
        );
        // 43: Explosion
        self.register(
            SpellEffectSpec::new(43, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 34,
                    damage_type: DamageType::Fire,
                }),
        );
        // 44: Invisibility
        self.register(
            SpellEffectSpec::new(44, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Haste,
                    intensity: 1,
                    duration_secs: 60.0,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Invisibility,
                }),
        );
        // 45: Mark
        self.register(
            SpellEffectSpec::new(45, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::Teleport {
                    kind: TeleportSpellKind::Mark,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Mark,
                }),
        );
        // 46: Mass Curse
        self.register(
            SpellEffectSpec::new(46, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Weaken,
                    intensity: 15,
                    duration_secs: 30.0,
                }),
        );
        // 47: Paralyze Field
        self.register(
            SpellEffectSpec::new(47, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Stun,
                    intensity: 1,
                    duration_secs: 6.0,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::ParalyzeField,
                }),
        );
        // 48: Reveal
        self.register(
            SpellEffectSpec::new(48, TargetMode::Beneficial, false)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 4 })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Reveal,
                }),
        );

        // ===== 第 7 環（ID 49..=56）=====
        // 49: Chain Lightning
        self.register(
            SpellEffectSpec::new(49, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 42,
                    damage_type: DamageType::Energy,
                }),
        );
        // 50: Energy Field
        self.register(
            SpellEffectSpec::new(50, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::EnergyField,
                }),
        );
        // 51: Flamestrike
        self.register(
            SpellEffectSpec::new(51, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 45,
                    damage_type: DamageType::Fire,
                },
            ),
        );
        // 52: Gate Travel
        self.register(
            SpellEffectSpec::new(52, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::Teleport {
                    kind: TeleportSpellKind::GateTravel,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::GateTravel,
                }),
        );
        // 53: Mana Vampire
        self.register(
            SpellEffectSpec::new(53, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::DrainMana { amount: 40 }),
        );
        // 54: Mass Dispel
        self.register(
            SpellEffectSpec::new(54, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 4 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::DispelMagic {
                    dispel_summons: true,
                    dispel_fields: true,
                    dispel_debuffs: true,
                }),
        );
        // 55: Meteor Swarm
        self.register(
            SpellEffectSpec::new(55, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 44,
                    damage_type: DamageType::Fire,
                }),
        );
        // 56: Polymorph
        self.register(
            SpellEffectSpec::new(56, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 15,
                    duration_secs: 60.0,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::Polymorph,
                }),
        );

        // ===== 第 8 環（ID 57..=64）=====
        // 57: Earthquake
        self.register(
            SpellEffectSpec::new(57, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 6 })
                .with_exclude_caster(true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 46,
                    damage_type: DamageType::Physical,
                }),
        );
        // 58: Energy Vortex
        self.register(
            SpellEffectSpec::new(58, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "energy_vortex",
                    follower_slots: 2,
                    duration_secs: 90.0,
                },
            ),
        );
        // 59: Resurrection
        self.register(
            SpellEffectSpec::new(59, TargetMode::Beneficial, false)
                .with_range_tiles(2)
                .with_effect(SpellEffectPrimitive::Resurrect {
                    restore_hp_percent: 100,
                }),
        );
        // 60: Air Elemental
        self.register(
            SpellEffectSpec::new(60, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "air_elemental",
                    follower_slots: 2,
                    duration_secs: 180.0,
                },
            ),
        );
        // 61: Daemon
        self.register(
            SpellEffectSpec::new(61, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "daemon",
                    follower_slots: 4,
                    duration_secs: 180.0,
                },
            ),
        );
        // 62: Earth Elemental
        self.register(
            SpellEffectSpec::new(62, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "earth_elemental",
                    follower_slots: 2,
                    duration_secs: 180.0,
                },
            ),
        );
        // 63: Fire Elemental
        self.register(
            SpellEffectSpec::new(63, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "fire_elemental",
                    follower_slots: 4,
                    duration_secs: 180.0,
                },
            ),
        );
        // 64: Water Elemental
        self.register(
            SpellEffectSpec::new(64, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "water_elemental",
                    follower_slots: 3,
                    duration_secs: 180.0,
                },
            ),
        );
    }

    /// 註冊 Necromancy（死靈法術）完整法術效果（ID 101..=117，`[待確認規格]`：數值係數、範圍半徑與持續時間採基準預設）
    pub fn register_necromancy_spells(&mut self) {
        use crate::core::ecs::systems::necromancy::spell_ids;

        // 101: Animate Dead（需屍體目標，消耗 1 跟隨者槽位）
        self.register(
            SpellEffectSpec::new(spell_ids::ANIMATE_DEAD, TargetMode::Harmful, false).with_effect(
                SpellEffectPrimitive::SummonUndead {
                    template_name: "skeleton",
                    control_slots: 1,
                    duration_secs: 600,
                    requires_corpse: true,
                },
            ),
        );
        // 102: Pain Spike（能量傷害 + 詛咒疊加）
        self.register(
            SpellEffectSpec::new(spell_ids::PAIN_SPIKE, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 14,
                    damage_type: DamageType::Energy,
                })
                .with_effect(SpellEffectPrimitive::ApplyStackingDebuff {
                    effect_type: EffectType::Curse,
                    intensity: 10,
                    duration_secs: 30.0,
                    stack_type: StackType::Intensity,
                    max_stacks: 3,
                }),
        );
        // 103: Horrific Beast（變身）
        self.register(
            SpellEffectSpec::new(spell_ids::HORRIFIC_BEAST, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ToggleNecroForm {
                    kind: NecroFormKind::HorrificBeast,
                }),
        );
        // 104: Lich Form（變身）
        self.register(
            SpellEffectSpec::new(spell_ids::LICH_FORM, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ToggleNecroForm {
                    kind: NecroFormKind::LichForm,
                },
            ),
        );
        // 105: Vampiric Embrace（變身 + 吸血轉換）
        self.register(
            SpellEffectSpec::new(spell_ids::VAMPIRIC_EMBRACE, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::ToggleNecroForm {
                    kind: NecroFormKind::VampiricEmbrace,
                }),
        );
        // 106: Wraith Form（變身 + 吸魔轉換）
        self.register(
            SpellEffectSpec::new(spell_ids::WRAITH_FORM, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ToggleNecroForm {
                    kind: NecroFormKind::WraithForm,
                },
            ),
        );
        // 107: Mind Rot（詛咒疊加）
        self.register(
            SpellEffectSpec::new(spell_ids::MIND_ROT, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyStackingDebuff {
                    effect_type: EffectType::Curse,
                    intensity: 15,
                    duration_secs: 30.0,
                    stack_type: StackType::Intensity,
                    max_stacks: 3,
                },
            ),
        );
        // 108: Poison Strike（範圍毒傷 + 中毒）
        self.register(
            SpellEffectSpec::new(spell_ids::POISON_STRIKE, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 12,
                    damage_type: DamageType::Poison,
                })
                .with_effect(SpellEffectPrimitive::InflictPoison { level: 2 }),
        );
        // 109: Strangle（毒傷 + 腐化疊加）
        self.register(
            SpellEffectSpec::new(spell_ids::STRANGLE, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 8,
                    damage_type: DamageType::Poison,
                })
                .with_effect(SpellEffectPrimitive::ApplyStackingDebuff {
                    effect_type: EffectType::Corruption,
                    intensity: 8,
                    duration_secs: 20.0,
                    stack_type: StackType::Both,
                    max_stacks: 5,
                }),
        );
        // 110: Summon Familiar（召喚魔寵）
        self.register(
            SpellEffectSpec::new(spell_ids::SUMMON_FAMILIAR, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::SummonUndead {
                    template_name: "familiar_bat",
                    control_slots: 1,
                    duration_secs: 600,
                    requires_corpse: false,
                }),
        );
        // 111: Vengeful Spirit（召喚復仇幽魂）
        self.register(
            SpellEffectSpec::new(spell_ids::VENGEFUL_SPIRIT, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::SummonUndead {
                    template_name: "revenant",
                    control_slots: 3,
                    duration_secs: 60,
                    requires_corpse: false,
                }),
        );
        // 112: Wither（範圍寒冰傷害 + 腐化疊加）
        self.register(
            SpellEffectSpec::new(spell_ids::WITHER, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 4 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 18,
                    damage_type: DamageType::Cold,
                })
                .with_effect(SpellEffectPrimitive::ApplyStackingDebuff {
                    effect_type: EffectType::Corruption,
                    intensity: 10,
                    duration_secs: 15.0,
                    stack_type: StackType::Intensity,
                    max_stacks: 3,
                }),
        );
        // 113: Blood Oath（吸血轉換）
        self.register(
            SpellEffectSpec::new(spell_ids::BLOOD_OATH, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::LifeDrain {
                    base_damage: 12,
                    damage_type: DamageType::Physical,
                    leech_bps: 5000,
                },
            ),
        );
        // 114: Exorcism（能量傷害 + 吸魔 + 驅散死靈變身）
        self.register(
            SpellEffectSpec::new(spell_ids::EXORCISM, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 16,
                    damage_type: DamageType::Energy,
                })
                .with_effect(SpellEffectPrimitive::ManaLeech {
                    amount: 15,
                    transfer_bps: 5000,
                })
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::NecroForm],
                }),
        );
        // 115: Corpse Skin（腐化詛咒疊加）
        self.register(
            SpellEffectSpec::new(spell_ids::CORPSE_SKIN, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyStackingDebuff {
                    effect_type: EffectType::Corruption,
                    intensity: 20,
                    duration_secs: 30.0,
                    stack_type: StackType::Intensity,
                    max_stacks: 2,
                },
            ),
        );
        // 116: Curse Weapon（強化增益）
        self.register(
            SpellEffectSpec::new(spell_ids::CURSE_WEAPON, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 10,
                    duration_secs: 30.0,
                }),
        );
        // 117: Evil Omen（詛咒疊加）
        self.register(
            SpellEffectSpec::new(spell_ids::EVIL_OMEN, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ApplyStackingDebuff {
                    effect_type: EffectType::Curse,
                    intensity: 25,
                    duration_secs: 20.0,
                    stack_type: StackType::Both,
                    max_stacks: 3,
                },
            ),
        );
    }

    /// 註冊 Chivalry（騎士道）完整法術效果（ID 201..=210，`[待確認規格]`：數值係數、持續時間與善惡加成採基準預設）
    pub fn register_chivalry_spells(&mut self) {
        let default_karma = KarmaScalingConfig::chivalry_default();
        let evil_only_karma = KarmaScalingConfig::chivalry_evil_only();

        // 201: Cleanse by Fire（淨化中毒與負面狀態）
        self.register(
            SpellEffectSpec::new(201, TargetMode::Beneficial, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::Poison, DispelStatusKind::AllDebuffs],
                }),
        );
        // 202: Close Wounds（戰地治療，隨 Karma 縮放）
        self.register(
            SpellEffectSpec::new(202, TargetMode::Beneficial, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::Heal { amount: 25 }),
        );
        // 203: Remove Curse（解除詛咒與各類負面狀態）
        self.register(
            SpellEffectSpec::new(203, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::AllDebuffs],
                },
            ),
        );
        // 204: Consecrate Weapon（祝聖武器：戰鬥傷害／力量增益）
        self.register(
            SpellEffectSpec::new(204, TargetMode::SelfOnly, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 15,
                    duration_secs: 20.0,
                }),
        );
        // 205: Dispel Evil（驅邪聖擊：僅對邪惡目標造成神聖能量傷害，對善良／中立目標無害）
        self.register(
            SpellEffectSpec::new(205, TargetMode::Harmful, true)
                .with_karma_scaling(evil_only_karma)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 25,
                    damage_type: DamageType::Energy,
                }),
        );
        // 206: Holy Light（神聖之光：治療並淨化負面狀態）
        self.register(
            SpellEffectSpec::new(206, TargetMode::Beneficial, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::Heal { amount: 25 })
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::AllDebuffs],
                }),
        );
        // 207: Divine Fury（神聖狂怒：加速／戰鬥增益）
        self.register(
            SpellEffectSpec::new(207, TargetMode::SelfOnly, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Haste,
                    intensity: 15,
                    duration_secs: 16.0,
                }),
        );
        // 208: Noble Sacrifice（高貴犧牲：治療並解除中毒／麻痺）
        self.register(
            SpellEffectSpec::new(208, TargetMode::Beneficial, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::Heal { amount: 30 })
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::Poison, DispelStatusKind::Paralyze],
                }),
        );
        // 209: Enemy of One（宣示宿敵：戰鬥屬性強化）
        self.register(
            SpellEffectSpec::new(209, TargetMode::SelfOnly, false)
                .with_karma_scaling(default_karma)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 45,
                    duration_secs: 30.0,
                }),
        );
        // 210: Sacred Journey（神聖之旅：符石傳送）
        self.register(
            SpellEffectSpec::new(210, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::SacredJourney,
                },
            ),
        );
    }

    /// 註冊 Mysticism（神秘主義）全 16 個法術效果（ID 678..=693，`[待確認規格]`）
    pub fn register_mysticism_spells(&mut self) {
        // 678: Nether Bolt（能量傷害）
        self.register(
            SpellEffectSpec::new(678, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 20,
                    damage_type: DamageType::Energy,
                },
            ),
        );
        // 679: Healing Stone（凝結治療石並立即治療）
        self.register(
            SpellEffectSpec::new(679, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::Heal { amount: 15 })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MysticismHealingStone,
                }),
        );
        // 680: Purge Magic（驅散目標狀態並造成能量傷害）
        self.register(
            SpellEffectSpec::new(680, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![DispelStatusKind::AllDebuffs],
                })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 14,
                    damage_type: DamageType::Energy,
                }),
        );
        // 681: Enchant（武器臨時附魔與攻擊增益）
        self.register(
            SpellEffectSpec::new(681, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 10,
                    duration_secs: 60.0,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MysticismEnchant,
                }),
        );
        // 682: Sleep（單體睡眠控場，石像形態免疫）
        self.register(
            SpellEffectSpec::new(682, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MysticismSleep,
                },
            ),
        );
        // 683: Eagle Strike（召喚魔法鷹造成能量傷害）
        self.register(
            SpellEffectSpec::new(683, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Damage {
                    base_damage: 24,
                    damage_type: DamageType::Energy,
                },
            ),
        );
        // 684: Animated Weapon（召喚活化武器，需 2 跟隨者槽位）
        self.register(
            SpellEffectSpec::new(684, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "animated_weapon",
                    follower_slots: 2,
                    duration_secs: 60.0,
                },
            ),
        );
        // 685: Stone Form（石像形態：護盾防護並免疫睡眠）
        self.register(
            SpellEffectSpec::new(685, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Protection,
                    intensity: 15,
                    duration_secs: 120.0,
                })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MysticismStoneForm,
                }),
        );
        // 686: Spell Trigger（儲存下次法術於觸發石）
        self.register(
            SpellEffectSpec::new(686, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MysticismSpellTrigger,
                },
            ),
        );
        // 687: Mass Sleep（群體睡眠控場，半徑 4 格）
        self.register(
            SpellEffectSpec::new(687, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 4 })
                .with_effect(SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::MysticismSleep,
                }),
        );
        // 688: Cleansing Winds（範圍治療並解除中毒／麻痺／流血，半徑 3 格）
        self.register(
            SpellEffectSpec::new(688, TargetMode::Beneficial, false)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_effect(SpellEffectPrimitive::Heal { amount: 22 })
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![
                        DispelStatusKind::Poison,
                        DispelStatusKind::Paralyze,
                        DispelStatusKind::Bleed,
                    ],
                }),
        );
        // 689: Bombard（範圍物理震盪傷害與眩暈，半徑 2 格）
        self.register(
            SpellEffectSpec::new(689, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 28,
                    damage_type: DamageType::Physical,
                })
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Stun,
                    intensity: 10,
                    duration_secs: 3.0,
                }),
        );
        // 690: Spell Plague（秘術傷害＋虛弱減益）
        self.register(
            SpellEffectSpec::new(690, TargetMode::Harmful, true)
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 26,
                    damage_type: DamageType::Energy,
                })
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Weaken,
                    intensity: 15,
                    duration_secs: 16.0,
                }),
        );
        // 691: Hail Storm（範圍寒冰傷害，半徑 3 格）
        self.register(
            SpellEffectSpec::new(691, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 3 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 30,
                    damage_type: DamageType::Cold,
                }),
        );
        // 692: Nether Cyclone（範圍能量傷害＋吸魔＋減速，半徑 4 格）
        self.register(
            SpellEffectSpec::new(692, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 4 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 34,
                    damage_type: DamageType::Energy,
                })
                .with_effect(SpellEffectPrimitive::DrainMana { amount: 15 })
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Slow,
                    intensity: 15,
                    duration_secs: 10.0,
                }),
        );
        // 693: Rising Colossus（召喚高階巨像，需 5 跟隨者槽位）
        self.register(
            SpellEffectSpec::new(693, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "rising_colossus",
                    follower_slots: 5,
                    duration_secs: 120.0,
                },
            ),
        );
    }

    /// 註冊 Ninjitsu（忍術）體系法術規格（ID 501..=509，`[待確認規格]`：實際效果與潛行連動由 Rhai 與戰鬥鉤子協同結算）。
    pub fn register_ninjitsu_spells(&mut self) {
        // 501: Focus Attack（專注攻擊：下一次近戰命中增傷）
        self.register(SpellEffectSpec::new(501, TargetMode::SelfOnly, false));
        // 502: Death Strike（死擊：延遲爆發傷害，依移動距離與潛行加成）
        self.register(SpellEffectSpec::new(502, TargetMode::Harmful, true).with_range_tiles(10));
        // 503: Animal Form（動物形態：變身選單與速度／潛行加成）
        self.register(SpellEffectSpec::new(503, TargetMode::SelfOnly, false));
        // 504: Ki Attack（氣功攻擊：距離加成物理突刺）
        self.register(SpellEffectSpec::new(504, TargetMode::Harmful, true).with_range_tiles(10));
        // 505: Surprise Attack（突襲攻擊：需隱身／潛行前置，目標交戰中額外傷害）
        self.register(SpellEffectSpec::new(505, TargetMode::Harmful, true).with_range_tiles(2));
        // 506: Backstab（背後刺擊：需隱身／潛行前置，近距高倍率傷害並破隱）
        self.register(SpellEffectSpec::new(506, TargetMode::Harmful, true).with_range_tiles(2));
        // 507: Shadowjump（影子跳躍：保留隱身短距瞬移）
        self.register(SpellEffectSpec::new(507, TargetMode::SelfOnly, false).with_range_tiles(11));
        // 508: Mirror Image（鏡像分身：建立單次擋傷替身）
        self.register(SpellEffectSpec::new(508, TargetMode::SelfOnly, false));
        // 509: Smoke Bomb（煙霧彈：立即切換為隱藏／潛行狀態 [待確認規格]）
        self.register(SpellEffectSpec::new(509, TargetMode::SelfOnly, false));
    }

    /// 註冊 Bushido 武士道法術與戰鬥姿態／招式清單（ID 401..=406，`T-03-19`、`[待確認規格]`）
    pub fn register_bushido_spells(&mut self) {
        for ability in BushidoAbility::ALL {
            self.register(
                SpellEffectSpec::new(ability.spell_id(), TargetMode::SelfOnly, false)
                    .with_effect(SpellEffectPrimitive::ActivateBushido { ability }),
            );
        }
    }

    /// 註冊 Spellweaving（織法）完整法術效果（ID 601..=616，`[待確認規格]`：數值係數、範圍與持續時間採基準預設）
    pub fn register_spellweaving_spells(&mut self) {
        // 601: Arcane Circle（奧術環：計算周圍施法者人數並建立 ArcaneFocus 強度）
        self.register(
            SpellEffectSpec::new(601, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::GrantArcaneFocus {
                    duration_secs: 300.0,
                })
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 5,
                    duration_secs: 300.0,
                }),
        );
        // 602: Gift of Renewal（再生之禮：立即治療並施加持續再生 Buff）
        self.register(
            SpellEffectSpec::new(602, TargetMode::Beneficial, false)
                .with_effect(SpellEffectPrimitive::Heal { amount: 16 })
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Regeneration,
                    intensity: 5,
                    duration_secs: 30.0,
                }),
        );
        // 603: Immolating Weapon（燃燒武器：附加武器火焰強化）
        self.register(
            SpellEffectSpec::new(603, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Strength,
                    intensity: 10,
                    duration_secs: 60.0,
                },
            ),
        );
        // 604: Attune Weapon（武器調諧：施加吸收傷害護盾與物理減傷）
        self.register(
            SpellEffectSpec::new(604, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ApplyShield {
                    base_absorption: 40,
                    damage_reduction_pct: 15,
                    duration_secs: 60.0,
                },
            ),
        );
        // 605: Thunderstorm（雷暴：範圍能量傷害與緩速控場）
        self.register(
            SpellEffectSpec::new(605, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 5 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 20,
                    damage_type: DamageType::Energy,
                })
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Slow,
                    intensity: 25,
                    duration_secs: 12.0,
                }),
        );
        // 606: Nature's Fury（自然之怒：召喚自然精靈協戰）
        self.register(
            SpellEffectSpec::new(606, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "natures_fury",
                    follower_slots: 1,
                    duration_secs: 120.0,
                },
            ),
        );
        // 607: Summon Fey（召喚精靈）
        self.register(
            SpellEffectSpec::new(607, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "pixie",
                    follower_slots: 1,
                    duration_secs: 120.0,
                },
            ),
        );
        // 608: Summon Fiend（召喚惡魔）
        self.register(
            SpellEffectSpec::new(608, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::Summon {
                    summon_id: "imp",
                    follower_slots: 1,
                    duration_secs: 120.0,
                },
            ),
        );
        // 609: Reaper Form（收割者形態：減傷護盾與防護增益）
        self.register(
            SpellEffectSpec::new(609, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::ApplyShield {
                    base_absorption: 0,
                    damage_reduction_pct: 20,
                    duration_secs: 120.0,
                })
                .with_effect(SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Protection,
                    intensity: 20,
                    duration_secs: 120.0,
                }),
        );
        // 610: Gift of Life（生命之禮：死亡自動復活保護）
        self.register(
            SpellEffectSpec::new(610, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::GrantAutoResurrect {
                    base_heal: 50,
                    duration_secs: 120.0,
                },
            ),
        );
        // 611: Essence of Wind（風之精髓：範圍冰冷傷害與緩速）
        self.register(
            SpellEffectSpec::new(611, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 5 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 22,
                    damage_type: DamageType::Cold,
                })
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Slow,
                    intensity: 30,
                    duration_secs: 15.0,
                }),
        );
        // 612: Wildfire（野火：範圍火焰傷害與持續燃燒 DoT）
        self.register(
            SpellEffectSpec::new(612, TargetMode::Harmful, true)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 4 })
                .with_effect(SpellEffectPrimitive::Damage {
                    base_damage: 18,
                    damage_type: DamageType::Fire,
                })
                .with_effect(SpellEffectPrimitive::ApplyDebuff {
                    effect_type: EffectType::Burning,
                    intensity: 6,
                    duration_secs: 10.0,
                }),
        );
        // 613: Arcane Empowerment（奧術增幅：施法與戰鬥加速）
        self.register(
            SpellEffectSpec::new(613, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ApplyBuff {
                    effect_type: EffectType::Haste,
                    intensity: 20,
                    duration_secs: 60.0,
                },
            ),
        );
        // 614: Word of Death（死亡真言：低血量高倍率斬殺）
        self.register(
            SpellEffectSpec::new(614, TargetMode::Harmful, true).with_effect(
                SpellEffectPrimitive::ExecuteDamage {
                    base_damage: 30,
                    execute_threshold_pct: 25,
                    execute_multiplier: 3.0,
                    damage_type: DamageType::Energy,
                },
            ),
        );
        // 615: Ethereal Voyage（乙太航行：暫時護盾與減傷防護）
        self.register(
            SpellEffectSpec::new(615, TargetMode::SelfOnly, false).with_effect(
                SpellEffectPrimitive::ApplyShield {
                    base_absorption: 30,
                    damage_reduction_pct: 30,
                    duration_secs: 15.0,
                },
            ),
        );
        // 616: Dryad Allure（樹精魅惑：輔助／非直接傷害魅惑控制）
        self.register(
            SpellEffectSpec::new(616, TargetMode::Beneficial, false).with_effect(
                SpellEffectPrimitive::Utility {
                    kind: SpellUtilityKind::DryadAllure,
                },
            ),
        );
    }
}

/// 單次法術結算拒絕原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpellTargetRejectReason {
    /// 施法者或目標不存在
    EntityNotFound,
    /// 目標超出施法距離
    OutOfRange,
    /// 目標與施法者不在同一地圖
    DifferentMap,
    /// 視線受阻（`[待確認規格]`）
    NoLineOfSight,
    /// 法術無對應效果定義
    NoEffectSpec,
    /// 目標狀態不合法（例如已死亡卻非復活術，或無敵目標）
    InvalidTarget,
    /// 召喚／跟隨者控制槽位已滿
    FollowerSlotsFull,
    /// 受區域規則（`T-01-05`）限制而禁止施放或傳入
    RegionRestricted,
}

/// 單次法術效果結算結果摘要
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpellResolutionOutcome {
    pub spell_id: u16,
    pub target: Option<Entity>,
    pub applied_count: usize,
    pub total_damage: u16,
    pub total_healed: u16,
    pub target_died: bool,
    pub flagged_criminal: bool,
    pub summoned_entities: Vec<Entity>,
    pub teleported: bool,
    pub resurrected: bool,
    pub rejected_reason: Option<SpellTargetRejectReason>,
}

/// 詠唱完成事件遊標資源
#[derive(Resource, Default)]
pub struct SpellResolutionCursor(pub MessageCursor<SpellCastCompletedEvent>);

/// 訂閱 `T-03-13` 的 [`SpellCastCompletedEvent`]，執行無目標直接結算或 `0x6C` 目標游標分流。
pub fn spell_cast_resolution_dispatch_system(world: &mut World) {
    world.init_resource::<SpellResolutionCursor>();
    let events: Vec<SpellCastCompletedEvent> =
        world.resource_scope(|world, mut cursor: Mut<SpellResolutionCursor>| {
            let Some(msgs) = world.get_resource::<Messages<SpellCastCompletedEvent>>() else {
                return Vec::new();
            };
            cursor.0.read(msgs).cloned().collect()
        });

    if events.is_empty() {
        return;
    }

    for event in events {
        dispatch_cast_completed_event(world, &event);
    }
}

/// 依 [`TargetMode`] 與目標狀態將詠唱完成事件分流：
/// - `TargetMode::None` / `TargetMode::SelfOnly` 或已有明確目標：直接結算效果（若為範圍法術則以目標或施法者座標進行區域結算）。
/// - 需目標法術且尚未指定目標：下發 `0x6C` 目標游標並註冊法術回呼。
pub fn dispatch_cast_completed_event(world: &mut World, event: &SpellCastCompletedEvent) {
    let target_mode = resolve_spell_target_mode(world, event.spell_id);
    let area = world
        .get_resource::<SpellEffectRegistry>()
        .and_then(|r| r.get(event.spell_id))
        .map(|s| s.area);

    match target_mode {
        TargetMode::None => {
            if let Some(SpellAreaOfEffect::Area { radius_tiles }) = area
                && let Some(tf) = world.get::<Transform>(event.caster).cloned()
            {
                let _ = resolve_spell_at_location(
                    world,
                    event.caster,
                    event.spell_id,
                    tf.position.x.max(0.0) as u16,
                    tf.position.y.max(0.0) as u16,
                    radius_tiles,
                );
                return;
            }
            let _ = resolve_spell_on_entity(world, event.caster, event.caster, event.spell_id);
        }
        TargetMode::SelfOnly => {
            let target = event.target.unwrap_or(event.caster);
            if let Some(SpellAreaOfEffect::Area { radius_tiles }) = area
                && let Some(tf) = world.get::<Transform>(target).cloned()
            {
                let _ = resolve_spell_at_location(
                    world,
                    event.caster,
                    event.spell_id,
                    tf.position.x.max(0.0) as u16,
                    tf.position.y.max(0.0) as u16,
                    radius_tiles,
                );
                return;
            }
            let _ = resolve_spell_on_entity(world, event.caster, target, event.spell_id);
        }
        TargetMode::Harmful | TargetMode::Beneficial | TargetMode::Any => {
            if let Some(target) = event.target {
                if let Some(SpellAreaOfEffect::Area { radius_tiles }) = area
                    && let Some(tf) = world.get::<Transform>(target).cloned()
                {
                    let _ = resolve_spell_at_location(
                        world,
                        event.caster,
                        event.spell_id,
                        tf.position.x.max(0.0) as u16,
                        tf.position.y.max(0.0) as u16,
                        radius_tiles,
                    );
                    return;
                }
                let _ = resolve_spell_on_entity(world, event.caster, target, event.spell_id);
            } else {
                request_spell_target_cursor(world, event.caster, event.spell_id, target_mode);
            }
        }
    }
}

fn resolve_spell_target_mode(world: &World, spell_id: u16) -> TargetMode {
    if let Some(engine) = world.get_resource::<SpellEngine>()
        && let Some(def) = engine.registry.get(spell_id)
    {
        return def.target_mode;
    }
    if let Some(registry) = world.get_resource::<SpellEffectRegistry>()
        && let Some(spec) = registry.get(spell_id)
    {
        return spec.target_mode;
    }
    TargetMode::None
}

/// 為需目標法術透過 `T-03-02` 下發 `0x6C` 目標游標並註冊一次性結算回呼。
pub fn request_spell_target_cursor(
    world: &mut World,
    caster: Entity,
    spell_id: u16,
    target_mode: TargetMode,
) {
    let Some(link) = world.get::<SessionLink>(caster).copied() else {
        debug!(
            "🎯 施法者 {:?} 無 SessionLink，略過 0x6C 目標游標下發（spell_id={}）",
            caster, spell_id
        );
        return;
    };

    let spec_opt = world
        .get_resource::<SpellEffectRegistry>()
        .and_then(|r| r.get(spell_id).cloned());

    let is_location_target = spec_opt.as_ref().is_some_and(|s| {
        matches!(s.area, SpellAreaOfEffect::Area { .. })
            || s.effects.iter().any(|eff| {
                matches!(
                    eff,
                    SpellEffectPrimitive::Teleport {
                        kind: TeleportSpellKind::Teleport
                    } | SpellEffectPrimitive::Utility {
                        kind: SpellUtilityKind::Teleport
                    }
                )
            })
    });
    let cursor_type = if is_location_target {
        TargetCursorType::Location
    } else {
        TargetCursorType::Object
    };

    let cursor_flags = match target_mode {
        TargetMode::Harmful => TargetCursorFlag::Harmful,
        TargetMode::Beneficial => TargetCursorFlag::Beneficial,
        _ => {
            if spec_opt.as_ref().is_some_and(|s| s.is_harmful) {
                TargetCursorFlag::Harmful
            } else {
                TargetCursorFlag::Neutral
            }
        }
    };

    let timeout_secs = world
        .get_resource::<SpellResolutionConfig>()
        .map(|c| c.cursor_timeout_secs)
        .unwrap_or(DEFAULT_TARGET_CURSOR_TIMEOUT_SECS);
    if world.get_resource::<TargetCursorRegistry>().is_none() {
        world.insert_resource(TargetCursorRegistry::with_timeout(Duration::from_secs(
            timeout_secs,
        )));
    }

    let send_res = send_target_cursor_in_world(
        world,
        link.session_id,
        link.player_serial,
        cursor_type,
        cursor_flags,
        Box::new(move |world, response| {
            handle_spell_target_response(world, caster, spell_id, response.selection);
        }),
    );

    if let Err(err) = send_res {
        warn!(
            "🚫 法術 0x6C 目標游標下發失敗：caster={:?} spell_id={} err={}",
            caster, spell_id, err
        );
    }
}

fn handle_spell_target_response(
    world: &mut World,
    caster: Entity,
    spell_id: u16,
    selection: TargetSelection,
) {
    match selection {
        TargetSelection::Cancelled => {
            debug!(
                "🚫 玩家取消法術目標游標：caster={:?} spell_id={}",
                caster, spell_id
            );
            send_spell_system_message(world, caster, "已取消施法目標。");
        }
        TargetSelection::Entity { serial, .. } => {
            let Some(target) = resolve_entity_by_serial(world, serial) else {
                debug!(
                    "⚠️ 目標游標選擇的 serial=0x{:08X} 找不到對應實體（spell_id={}）",
                    serial, spell_id
                );
                send_spell_system_message(world, caster, "找不到指定的目標。");
                return;
            };
            let outcome = resolve_spell_on_entity(world, caster, target, spell_id);
            if let Some(reason) = outcome.rejected_reason {
                debug!(
                    "🚫 法術結算遭拒：caster={:?} target={:?} spell_id={} reason={:?}",
                    caster, target, spell_id, reason
                );
                send_spell_system_message(world, caster, format_target_reject_reason(reason));
            } else {
                broadcast_spell_resolution_vfx(world, caster, Some(target), None, spell_id);
            }
        }
        TargetSelection::Location { x, y, z, .. } => {
            let spec_opt = world
                .get_resource::<SpellEffectRegistry>()
                .and_then(|r| r.get(spell_id).cloned());
            let area = spec_opt
                .as_ref()
                .map(|s| s.area)
                .unwrap_or(SpellAreaOfEffect::SingleTarget);

            if let SpellAreaOfEffect::Area { radius_tiles } = area {
                resolve_spell_at_location(world, caster, spell_id, x, y, radius_tiles);
                broadcast_spell_resolution_vfx(world, caster, None, Some((x, y, z)), spell_id);
            } else if is_teleport_location_spell(spell_id, spec_opt.as_ref()) {
                resolve_teleport_at_location(world, caster, spell_id, x, y, z);
            } else {
                debug!(
                    "⚠️ 單體法術 spell_id={} 不支援純地面座標 ({}, {})",
                    spell_id, x, y
                );
                send_spell_system_message(world, caster, "此法術必須指定一個目標物件或角色。");
            }
        }
    }
}

fn is_teleport_location_spell(spell_id: u16, spec: Option<&SpellEffectSpec>) -> bool {
    spell_id == 22
        || spec.is_some_and(|s| {
            s.effects.iter().any(|eff| {
                matches!(
                    eff,
                    SpellEffectPrimitive::Teleport {
                        kind: TeleportSpellKind::Teleport
                    } | SpellEffectPrimitive::Utility {
                        kind: SpellUtilityKind::Teleport
                    }
                )
            })
        })
}

fn resolve_teleport_at_location(
    world: &mut World,
    caster: Entity,
    spell_id: u16,
    x: u16,
    y: u16,
    z: i16,
) {
    let config = world
        .get_resource::<SpellResolutionConfig>()
        .cloned()
        .unwrap_or_default();
    let Some(caster_tf) = world.get::<Transform>(caster).cloned() else {
        send_spell_system_message(world, caster, "無法取得施法者位置。");
        return;
    };
    let Ok(dest_map) = WorldMapFacet::from_index(caster_tf.map_id) else {
        send_spell_system_message(world, caster, "目前地圖不支援傳送。");
        return;
    };
    let dx = (caster_tf.position.x - f32::from(x)).abs();
    let dy = (caster_tf.position.y - f32::from(y)).abs();
    if dx.max(dy) > f32::from(config.default_cast_range_tiles) {
        send_spell_system_message(world, caster, "目標地點超出施法距離。");
        return;
    }
    let cx = caster_tf.position.x.max(0.0) as u16;
    let cy = caster_tf.position.y.max(0.0) as u16;
    if !is_region_allowing_spell_rule(world, dest_map, cx, cy, SpellRuleKind::Teleport)
        || !is_region_allowing_spell_rule(world, dest_map, x, y, SpellRuleKind::Teleport)
    {
        send_spell_system_message(world, caster, "目前區域禁止施放傳送法術。");
        return;
    }
    let dest_z = z.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8;
    if teleport_entity(world, caster, TeleportTarget::new(dest_map, x, y, dest_z)).is_ok() {
        broadcast_spell_resolution_vfx(world, caster, Some(caster), Some((x, y, z)), spell_id);
    } else {
        send_spell_system_message(world, caster, "無法傳送至該目標地點。");
    }
}

fn format_target_reject_reason(reason: SpellTargetRejectReason) -> &'static str {
    match reason {
        SpellTargetRejectReason::EntityNotFound => "找不到指定的目標。",
        SpellTargetRejectReason::DifferentMap => "目標不在同一張地圖上。",
        SpellTargetRejectReason::OutOfRange => "目標超出施法距離。",
        SpellTargetRejectReason::NoLineOfSight => "目標不在視線範圍內。",
        SpellTargetRejectReason::NoEffectSpec => "此法術尚未定義效果。",
        SpellTargetRejectReason::InvalidTarget => "無效的施法目標。",
        SpellTargetRejectReason::FollowerSlotsFull => "召喚或跟隨者數量已達上限。",
        SpellTargetRejectReason::RegionRestricted => "目前區域禁止此法術。",
    }
}

fn broadcast_spell_resolution_vfx(
    world: &mut World,
    caster: Entity,
    target: Option<Entity>,
    coords: Option<(u16, u16, i16)>,
    spell_id: u16,
) {
    let from_serial = world
        .get::<SessionLink>(caster)
        .map(|l| l.player_serial)
        .or_else(|| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(caster))
        })
        .unwrap_or(0);
    let to_serial = target
        .and_then(|t| {
            world
                .get::<SessionLink>(t)
                .map(|l| l.player_serial)
                .or_else(|| {
                    world
                        .get_resource::<EntityMappingManager>()
                        .and_then(|m| m.get_serial(t))
                })
        })
        .unwrap_or(0);

    let (tx, ty, tz) = coords
        .map(|(x, y, z)| (x, y, z.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8))
        .or_else(|| {
            target
                .and_then(|t| world.get::<Transform>(t))
                .or_else(|| world.get::<Transform>(caster))
                .map(|tf| {
                    (
                        tf.position.x.max(0.0) as u16,
                        tf.position.y.max(0.0) as u16,
                        tf.position.z.clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8,
                    )
                })
        })
        .unwrap_or((0, 0, 0));

    let raw_effect = crate::network::packets::server::HuedGraphicalEffectPacket {
        effect_type: if to_serial != 0 { 0x03 } else { 0x02 },
        from: from_serial,
        to: to_serial,
        item_id: 0x376A,
        from_x: tx,
        from_y: ty,
        from_z: tz,
        to_x: tx,
        to_y: ty,
        to_z: tz,
        speed: 9,
        duration: 32,
        fixed_direction: true,
        explode: false,
        hue: 0,
        render_mode: 0,
    }
    .encode();
    let sound = crate::core::sound::build_sound_packet(
        if to_serial != 0 {
            to_serial
        } else {
            from_serial
        },
        0x01F2u16.saturating_add(spell_id % 8),
        tx,
        ty,
        tz,
    );

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        let _ = bridge.broadcast_event(|_| Some(EcsToNetEvent::SendRawPacket(raw_effect.clone())));
        let _ = bridge.broadcast_event(|_| Some(EcsToNetEvent::SendPacket(sound.clone())));
    }
}

/// 定期清理超時的 `0x6C` 目標游標註冊紀錄，避免未關閉的準星殘留。
pub fn target_cursor_prune_system(registry: Option<ResMut<TargetCursorRegistry>>) {
    if let Some(mut reg) = registry {
        reg.prune_expired(Instant::now());
    }
}

/// 透過 `EntityMappingManager`（或各實體 `SessionLink`）將 `serial` 解析為 ECS `Entity`。
pub fn resolve_entity_by_serial(world: &mut World, serial: u32) -> Option<Entity> {
    if let Some(mapping) = world.get_resource::<EntityMappingManager>()
        && let Some(entity) = mapping.get_entity(serial)
    {
        return Some(entity);
    }
    let mut query = world.query::<(Entity, &SessionLink)>();
    query
        .iter(world)
        .find(|(_, link)| link.player_serial == serial)
        .map(|(entity, _)| entity)
}

/// 檢核施法者與目標之間的距離與視線（`[待確認規格]`）。
pub fn validate_spell_target_range_and_los(
    world: &World,
    caster: Entity,
    target: Entity,
    max_range_tiles: u16,
    require_los: bool,
) -> Result<(), SpellTargetRejectReason> {
    if world.get_entity(caster).is_err() || world.get_entity(target).is_err() {
        return Err(SpellTargetRejectReason::EntityNotFound);
    }

    if caster == target {
        return Ok(());
    }

    if let (Some(caster_tf), Some(target_tf)) = (
        world.get::<Transform>(caster),
        world.get::<Transform>(target),
    ) {
        if caster_tf.map_id != target_tf.map_id {
            return Err(SpellTargetRejectReason::DifferentMap);
        }
        let dx = (caster_tf.position.x - target_tf.position.x).abs();
        let dy = (caster_tf.position.y - target_tf.position.y).abs();
        let chebyshev = dx.max(dy);
        if chebyshev > f32::from(max_range_tiles) {
            return Err(SpellTargetRejectReason::OutOfRange);
        }
    }

    if require_los && !has_line_of_sight(world, caster, target) {
        return Err(SpellTargetRejectReason::NoLineOfSight);
    }

    Ok(())
}

/// 視線檢核擴充點（`[待確認規格]`：待串接靜態地圖阻擋與建築碰撞查詢）。
#[inline]
pub fn has_line_of_sight(_world: &World, _caster: Entity, _target: Entity) -> bool {
    true
}

/// 對單一目標實體執行法術效果結算，並串接 `T-02-04` 傷害／血量同步／仇恨與 `T-02-10` 善惡標記。
pub fn resolve_spell_on_entity(
    world: &mut World,
    caster: Entity,
    target: Entity,
    spell_id: u16,
) -> SpellResolutionOutcome {
    let mut outcome = SpellResolutionOutcome {
        spell_id,
        target: Some(target),
        ..Default::default()
    };

    let config = world
        .get_resource::<SpellResolutionConfig>()
        .cloned()
        .unwrap_or_default();

    let spec = world
        .get_resource::<SpellEffectRegistry>()
        .and_then(|r| r.get(spell_id).cloned())
        .or_else(|| {
            // 若未註冊於 SpellEffectRegistry，則建立無預設原語的空規格（交由 Rhai 回呼處理）
            world
                .get_resource::<SpellEngine>()
                .and_then(|e| e.registry.get(spell_id))
                .map(|def| {
                    SpellEffectSpec::new(
                        spell_id,
                        def.target_mode,
                        def.target_mode == TargetMode::Harmful,
                    )
                })
        });

    let Some(spec) = spec else {
        outcome.rejected_reason = Some(SpellTargetRejectReason::NoEffectSpec);
        return outcome;
    };

    let max_range = spec.range_tiles.unwrap_or(config.default_cast_range_tiles);
    if let Err(reason) = validate_spell_target_range_and_los(
        world,
        caster,
        target,
        max_range,
        config.require_line_of_sight,
    ) {
        outcome.rejected_reason = Some(reason);
        return outcome;
    }

    let mysticism_ctx = if is_mysticism_spell(spell_id) {
        let m_cfg = world
            .get_resource::<MysticismConfig>()
            .cloned()
            .unwrap_or_default();
        let caster_skills = world.get::<SkillSet>(caster).cloned();
        let caster_stats = world.get::<CombatStats>(caster).cloned();
        Some((m_cfg, caster_skills, caster_stats))
    } else {
        None
    };

    let spellweaving_ctx = if is_spellweaving_spell(spell_id) {
        let sw_cfg = world
            .get_resource::<SpellweavingConfig>()
            .cloned()
            .unwrap_or_default();
        let focus_level = query_arcane_focus_level(world, caster);
        let sw_skill = query_spellweaving_skill(world, caster);
        Some((focus_level, sw_skill, sw_cfg))
    } else {
        None
    };

    let mut has_harmful_effect = spec.is_harmful;
    for primitive in &spec.effects {
        let scaled_primitive;
        let effective_primitive =
            if let Some((ref m_cfg, ref c_skills, ref c_stats)) = mysticism_ctx {
                scaled_primitive = scale_primitive_for_mysticism(
                    primitive,
                    c_skills.as_ref(),
                    c_stats.as_ref(),
                    m_cfg,
                );
                &scaled_primitive
            } else if let Some((focus_level, sw_skill, ref sw_cfg)) = spellweaving_ctx {
                scaled_primitive =
                    scale_primitive_for_spellweaving(primitive, focus_level, sw_skill, sw_cfg);
                &scaled_primitive
            } else {
                primitive
            };

        match effective_primitive {
            SpellEffectPrimitive::Damage { .. }
            | SpellEffectPrimitive::ExecuteDamage { .. }
            | SpellEffectPrimitive::LifeDrain { .. }
            | SpellEffectPrimitive::ApplyDebuff { .. }
            | SpellEffectPrimitive::ApplyStackingDebuff { .. }
            | SpellEffectPrimitive::InflictPoison { .. }
            | SpellEffectPrimitive::DrainMana { .. }
            | SpellEffectPrimitive::ManaLeech { .. } => {
                has_harmful_effect = true;
            }
            _ => {}
        }
        apply_spell_effect_primitive(
            world,
            caster,
            target,
            effective_primitive,
            spec.karma_scaling,
            &mut outcome,
        );
    }

    // 跨系統連動 T-02-10：死靈法術業力調整
    let _ = apply_necromancy_karma_settlement(world, caster, spell_id);

    // 跨系統連動 T-02-10：善惡／罪犯標記評估
    if caster != target {
        if has_harmful_effect {
            outcome.flagged_criminal = flag_criminal_in_world(world, caster, Some(target));
        } else if config.beneficial_on_criminal_flags_caster {
            let cfg = world
                .get_resource::<NotorietyConfig>()
                .copied()
                .unwrap_or_default();
            let target_is_criminal_or_red = world.get::<Player>(target).is_some_and(|p| {
                !compute_player_notoriety(p, cfg.murder_count_threshold).is_blue()
            });
            if target_is_criminal_or_red {
                outcome.flagged_criminal = flag_criminal_in_world(world, caster, None);
            }
        }
    }

    info!(
        "✨ 法術效果結算完成：spell_id={} caster={:?} target={:?} dmg={} heal={} criminal={}",
        spell_id,
        caster,
        target,
        outcome.total_damage,
        outcome.total_healed,
        outcome.flagged_criminal
    );

    outcome
}

/// 地面範圍法術結算（`[待確認規格]`：搜尋同地圖且距離 <= radius_tiles 之合法目標）。
///
/// 過濾規則：
/// - 排除已死亡（`!stats.is_alive()`）或處於鬼魂狀態（[`GhostState`]）的目標。
/// - 排除標記 `"invulnerable"` 之無敵目標。
/// - 若為有害法術或 [`SpellEffectSpec::exclude_caster_in_area`] 為 `true`，排除施法者自身。
/// - 若為有害法術，檢查目標所在區域是否允許 `Harmful`（安全區／禁攻擊區免傷）。
pub fn resolve_spell_at_location(
    world: &mut World,
    caster: Entity,
    spell_id: u16,
    x: u16,
    y: u16,
    radius_tiles: u16,
) -> Vec<SpellResolutionOutcome> {
    let caster_map = world.get::<Transform>(caster).map(|tf| tf.map_id);
    let center_x = f32::from(x);
    let center_y = f32::from(y);
    let radius = f32::from(radius_tiles);

    let spec = world
        .get_resource::<SpellEffectRegistry>()
        .and_then(|r| r.get(spell_id).cloned());
    let is_harmful = spec.as_ref().is_some_and(|s| s.is_harmful);
    let exclude_caster = is_harmful || spec.as_ref().is_some_and(|s| s.exclude_caster_in_area);

    let mut candidates = Vec::new();
    let mut query = world.query::<(Entity, &Transform, &CombatStats)>();
    for (entity, tf, stats) in query.iter(world) {
        if exclude_caster && entity == caster {
            continue;
        }
        if let Some(map_id) = caster_map
            && tf.map_id != map_id
        {
            continue;
        }
        if !stats.is_alive() {
            continue;
        }
        let dx = (tf.position.x - center_x).abs();
        let dy = (tf.position.y - center_y).abs();
        if dx.max(dy) <= radius {
            candidates.push((entity, tf.clone()));
        }
    }

    let targets: Vec<Entity> = candidates
        .into_iter()
        .filter(|(entity, tf)| is_valid_area_target(world, *entity, tf, is_harmful))
        .map(|(entity, _)| entity)
        .collect();

    targets
        .into_iter()
        .map(|target| resolve_spell_on_entity(world, caster, target, spell_id))
        .collect()
}

fn is_valid_area_target(world: &World, target: Entity, tf: &Transform, is_harmful: bool) -> bool {
    if world.get::<GhostState>(target).is_some() {
        return false;
    }
    if world
        .get::<Tag>(target)
        .is_some_and(|tag| tag.0.eq_ignore_ascii_case("invulnerable"))
        || world
            .get::<crate::core::ecs::components::AccessControl>(target)
            .is_some_and(|access| access.is_invulnerable)
    {
        return false;
    }
    if is_harmful
        && let Some(region_registry) = world.get_resource::<RegionRegistryResource>()
        && let Ok(facet) = RegionMapFacet::try_from(tf.map_id)
    {
        let tx = tf.position.x.max(0.0) as u16;
        let ty = tf.position.y.max(0.0) as u16;
        let rules = region_registry.0.rules_at(facet, tx, ty);
        if rules.spell_cast.is_anti_magic() || !rules.spell_cast.can_cast(SpellRuleKind::Harmful) {
            return false;
        }
    }
    true
}

fn is_evil_target(world: &World, target: Entity) -> bool {
    if let Some(player) = world.get::<Player>(target) {
        return player.karma < 0 || player.murder_counts() > 0 || player.is_criminal();
    }
    false
}

fn scale_by_karma(base: u16, caster_karma: i32, scaling: Option<KarmaScalingConfig>) -> u16 {
    let Some(cfg) = scaling else {
        return base;
    };
    let pct = cfg.scale_pct(caster_karma);
    ((i32::from(base) * pct) / 100).clamp(1, i32::from(u16::MAX)) as u16
}

fn apply_spell_effect_primitive(
    world: &mut World,
    caster: Entity,
    target: Entity,
    primitive: &SpellEffectPrimitive,
    karma_scaling: Option<KarmaScalingConfig>,
    outcome: &mut SpellResolutionOutcome,
) {
    let caster_karma = world.get::<Player>(caster).map_or(0, |p| p.karma);
    match primitive {
        SpellEffectPrimitive::Heal { amount } => {
            let scaled_amount = scale_by_karma(*amount, caster_karma, karma_scaling);
            let healed = if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
                let before = stats.hit_points;
                stats.heal(scaled_amount);
                let delta = stats.hit_points.saturating_sub(before);
                outcome.total_healed = outcome.total_healed.saturating_add(delta);
                outcome.applied_count += 1;
                delta
            } else {
                0
            };
            if healed > 0
                && let Some(mut heal_events) =
                    world.get_resource_mut::<bevy_ecs::message::Messages<crate::core::ecs::events::HealEvent>>()
            {
                heal_events.write(crate::core::ecs::events::HealEvent {
                    healer: caster,
                    target,
                    amount: healed,
                    timestamp: std::time::Instant::now(),
                });
            }
        }
        SpellEffectPrimitive::Damage {
            base_damage,
            damage_type,
        } => {
            let target_is_evil = is_evil_target(world, target);
            if let Some(cfg) = karma_scaling
                && cfg.evil_targets_only
                && !target_is_evil
            {
                return;
            }
            let mut scaled_base = scale_by_karma(*base_damage, caster_karma, karma_scaling);
            if let Some(cfg) = karma_scaling
                && target_is_evil
                && cfg.evil_target_bonus_pct > 0
            {
                let boosted = (i32::from(scaled_base) * (100 + cfg.evil_target_bonus_pct)) / 100;
                scaled_base = boosted.clamp(1, i32::from(u16::MAX)) as u16;
            }
            let clamped = compute_target_clamped_resistances(world, target);
            let final_damage = apply_resistance_mitigation(scaled_base, *damage_type, &clamped);
            let is_target_player = world.get::<Player>(target).is_some();

            // Ninjitsu Mirror Image（0x04B2）單次替身擋傷檢查（[待確認規格]）
            let absorbed_by_mirror = world
                .get_mut::<crate::core::ecs::systems::skill::ActiveBuffs>(target)
                .is_some_and(|mut buffs| {
                    crate::core::ecs::systems::combat::try_consume_mirror_image(&mut buffs)
                });

            let (actual_damage, mut died) = if absorbed_by_mirror {
                (0, false)
            } else {
                let (shielded_damage, _absorbed) =
                    absorb_spellweaving_shield_damage(world, target, final_damage);
                let Some(mut stats) = world.get_mut::<CombatStats>(target) else {
                    return;
                };
                let actual = stats.take_damage(shielded_damage);
                let is_dead = !stats.is_alive();
                (actual, is_dead)
            };

            if died && try_trigger_gift_of_life(world, target) {
                died = false;
            }

            if actual_damage > 0 {
                world.entity_mut(target).remove::<ParalyzeState>();
            }

            emit_spell_damage_events(
                world,
                caster,
                target,
                actual_damage,
                *damage_type,
                died,
                is_target_player,
            );

            outcome.total_damage = outcome.total_damage.saturating_add(actual_damage);
            outcome.target_died |= died;
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::ApplyBuff {
            effect_type,
            intensity,
            duration_secs,
        } => {
            let scaled_intensity = scale_by_karma(*intensity, caster_karma, karma_scaling);
            let scaled_duration = match karma_scaling {
                Some(cfg) => *duration_secs * (cfg.scale_pct(caster_karma) as f32 / 100.0),
                None => *duration_secs,
            };
            let effect = CombatEffect {
                effect_type: *effect_type,
                intensity: scaled_intensity,
                duration: scaled_duration,
                remaining: scaled_duration,
                tick_interval: 1.0,
                next_tick: 1.0,
                stack_type: StackType::None,
                stacks: 1,
                max_stacks: 1,
                source: Some(caster),
                applied_at: Instant::now(),
            };
            if let Some(mut existing) = world.get_mut::<CombatEffect>(target)
                && existing.effect_type == effect.effect_type
            {
                let _ = existing.try_stack(&effect);
            } else {
                world.entity_mut(target).insert(effect);
            }
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::ApplyDebuff {
            effect_type,
            intensity,
            duration_secs,
        } => {
            let effect = CombatEffect {
                effect_type: *effect_type,
                intensity: *intensity,
                duration: *duration_secs,
                remaining: *duration_secs,
                tick_interval: 1.0,
                next_tick: 1.0,
                stack_type: StackType::None,
                stacks: 1,
                max_stacks: 1,
                source: Some(caster),
                applied_at: Instant::now(),
            };
            if let Some(mut existing) = world.get_mut::<CombatEffect>(target)
                && existing.effect_type == effect.effect_type
            {
                let _ = existing.try_stack(&effect);
            } else {
                world.entity_mut(target).insert(effect);
            }
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::DispelStatus { kinds } => {
            let mut removed_any = false;
            for kind in kinds {
                match kind {
                    DispelStatusKind::Poison => {
                        if let Some(mut mobile) = world.get_mut::<Mobile>(target)
                            && mobile.poison_state.take().is_some()
                        {
                            removed_any = true;
                        }
                    }
                    DispelStatusKind::Paralyze => {
                        if world.get::<ParalyzeState>(target).is_some() {
                            world.entity_mut(target).remove::<ParalyzeState>();
                            removed_any = true;
                        }
                    }
                    DispelStatusKind::Bleed => {
                        if world.get::<BleedState>(target).is_some() {
                            world.entity_mut(target).remove::<BleedState>();
                            removed_any = true;
                        }
                    }
                    DispelStatusKind::CombatEffect(eff_type) => {
                        if world
                            .get::<CombatEffect>(target)
                            .is_some_and(|e| e.effect_type == *eff_type)
                        {
                            world.entity_mut(target).remove::<CombatEffect>();
                            removed_any = true;
                        }
                    }
                    DispelStatusKind::NecroForm => {
                        if clear_necro_form(world, target) {
                            removed_any = true;
                        }
                    }
                    DispelStatusKind::AllDebuffs => {
                        if let Some(mut mobile) = world.get_mut::<Mobile>(target)
                            && mobile.poison_state.take().is_some()
                        {
                            removed_any = true;
                        }
                        if world.get::<ParalyzeState>(target).is_some() {
                            world.entity_mut(target).remove::<ParalyzeState>();
                            removed_any = true;
                        }
                        if world.get::<BleedState>(target).is_some() {
                            world.entity_mut(target).remove::<BleedState>();
                            removed_any = true;
                        }
                        if world.get::<CombatEffect>(target).is_some() {
                            world.entity_mut(target).remove::<CombatEffect>();
                            removed_any = true;
                        }
                    }
                }
            }
            if removed_any {
                outcome.applied_count += 1;
            }
        }
        SpellEffectPrimitive::InflictPoison { level } => {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            if let Some(mut mobile) = world.get_mut::<Mobile>(target) {
                mobile.poison(*level, now_ms);
                outcome.applied_count += 1;
            }
        }
        SpellEffectPrimitive::DrainMana { amount } => {
            if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
                stats.mana = stats.mana.saturating_sub(*amount);
                outcome.applied_count += 1;
            }
        }
        SpellEffectPrimitive::Utility { kind } => match kind {
            SpellUtilityKind::MysticismSleep => {
                let is_stone_form = world
                    .get::<Tag>(target)
                    .is_some_and(|tag| tag.0 == "stone_form");
                if !is_stone_form {
                    world.entity_mut(target).insert(Tag::new("sleeping"));
                    let effect = CombatEffect {
                        effect_type: EffectType::Stun,
                        intensity: 1,
                        duration: 10.0,
                        remaining: 10.0,
                        tick_interval: 1.0,
                        next_tick: 1.0,
                        stack_type: StackType::None,
                        stacks: 1,
                        max_stacks: 1,
                        source: Some(caster),
                        applied_at: Instant::now(),
                    };
                    world.entity_mut(target).insert(effect);
                    outcome.applied_count += 1;
                }
            }
            SpellUtilityKind::MysticismStoneForm => {
                world.entity_mut(target).insert(Tag::new("stone_form"));
                outcome.applied_count += 1;
            }
            SpellUtilityKind::MysticismHealingStone => {
                world
                    .entity_mut(target)
                    .insert(Tag::new("healing_stone_charges:3"));
                outcome.applied_count += 1;
            }
            SpellUtilityKind::MysticismEnchant => {
                world
                    .entity_mut(target)
                    .insert(Tag::new("mysticism_enchant"));
                outcome.applied_count += 1;
            }
            SpellUtilityKind::MysticismSpellTrigger => {
                world.entity_mut(target).insert(Tag::new("spell_trigger"));
                outcome.applied_count += 1;
            }
            _ => {
                debug!(
                    "🪄 輔助法術原語結算：kind={:?} caster={:?} target={:?}",
                    kind, caster, target
                );
                outcome.applied_count += 1;
            }
        },
        SpellEffectPrimitive::ActivateBushido { ability } => {
            let duration_secs = world.get_resource::<BushidoConfig>().map_or_else(
                || BushidoConfig::default().duration_secs(*ability),
                |c| c.duration_secs(*ability),
            );
            let now = Instant::now();
            if let Some(mut state) = world.get_mut::<BushidoState>(target) {
                state.activate(*ability, duration_secs, now);
            } else {
                let mut state = BushidoState::default();
                state.activate(*ability, duration_secs, now);
                world.entity_mut(target).insert(state);
            }
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::Summon {
            summon_id,
            follower_slots,
            duration_secs,
        } => {
            if let Some(owner_serial) = world.get::<SessionLink>(caster).map(|s| s.player_serial) {
                let spawn_tf = world
                    .get::<Transform>(caster)
                    .cloned()
                    .unwrap_or_else(|| Transform::new(glam::Vec3::ZERO, 0, 0));
                let summon_entity = world
                    .spawn((
                        Mobile::default(),
                        CombatStats {
                            hit_points: 80,
                            max_hit_points: 80,
                            ..Default::default()
                        },
                        spawn_tf,
                        Tag(format!("summon:{summon_id}")),
                    ))
                    .id();
                let expire_ms = current_unix_ms()
                    .saturating_add(((*duration_secs).max(0.0) * 1000.0) as u64)
                    as i64;
                if try_register_follower(
                    world,
                    summon_entity,
                    owner_serial,
                    *follower_slots,
                    Some(expire_ms),
                    false,
                )
                .is_ok()
                {
                    outcome.summoned_entities.push(summon_entity);
                    outcome.applied_count += 1;
                } else {
                    world.despawn(summon_entity);
                    outcome.rejected_reason = Some(SpellTargetRejectReason::FollowerSlotsFull);
                    warn!(
                        "召喚 {} 失敗：施法者 {:?} 跟隨者槽位不足（需 {} 槽）",
                        summon_id, caster, follower_slots
                    );
                }
            } else {
                let acquired = world
                    .get_mut::<Player>(caster)
                    .map(|mut p| p.acquire_follower_slots(*follower_slots))
                    .unwrap_or(true);
                if acquired {
                    world
                        .entity_mut(caster)
                        .insert(Tag(format!("summon:{summon_id}")));
                    let effect = CombatEffect {
                        effect_type: EffectType::Shield,
                        intensity: u16::from(*follower_slots),
                        duration: *duration_secs,
                        remaining: *duration_secs,
                        tick_interval: 1.0,
                        next_tick: 1.0,
                        stack_type: StackType::None,
                        stacks: 1,
                        max_stacks: 1,
                        source: Some(caster),
                        applied_at: Instant::now(),
                    };
                    world.entity_mut(caster).insert(effect);
                    outcome.applied_count += 1;
                } else {
                    outcome.rejected_reason = Some(SpellTargetRejectReason::FollowerSlotsFull);
                    warn!(
                        "召喚 {} 失敗：施法者 {:?} 跟隨者槽位不足（需 {} 槽）",
                        summon_id, caster, follower_slots
                    );
                }
            }
        }
        SpellEffectPrimitive::ToggleNecroForm { kind } => {
            let _ = toggle_or_switch_necro_form(world, target, *kind);
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::LifeDrain {
            base_damage,
            damage_type,
            leech_bps,
        } => {
            if caster == target {
                if let Some(mut stats) = world.get_mut::<CombatStats>(caster) {
                    let before = stats.hit_points;
                    let heal_amt = (*base_damage / 2).max(1);
                    stats.heal(heal_amt);
                    outcome.total_healed = outcome
                        .total_healed
                        .saturating_add(stats.hit_points.saturating_sub(before));
                    outcome.applied_count += 1;
                }
            } else {
                let actual_damage = apply_mitigated_spell_damage(
                    world,
                    caster,
                    target,
                    *base_damage,
                    *damage_type,
                    outcome,
                );
                let leeched = ((u32::from(actual_damage) * u32::from(*leech_bps)) / 10_000) as u16;
                if leeched > 0
                    && let Some(mut caster_stats) = world.get_mut::<CombatStats>(caster)
                {
                    let before = caster_stats.hit_points;
                    caster_stats.heal(leeched);
                    outcome.total_healed = outcome
                        .total_healed
                        .saturating_add(caster_stats.hit_points.saturating_sub(before));
                }
            }
        }
        SpellEffectPrimitive::ManaLeech {
            amount,
            transfer_bps,
        } => {
            let drained = if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
                let before = stats.mana;
                stats.mana = stats.mana.saturating_sub(*amount);
                before.saturating_sub(stats.mana)
            } else {
                0
            };
            if drained > 0
                && let Some(mut caster_stats) = world.get_mut::<CombatStats>(caster)
            {
                let gained = ((u32::from(drained) * u32::from(*transfer_bps)) / 10_000) as u16;
                caster_stats.mana = caster_stats
                    .mana
                    .saturating_add(gained)
                    .min(caster_stats.max_mana);
            }
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::ApplyStackingDebuff {
            effect_type,
            intensity,
            duration_secs,
            stack_type,
            max_stacks,
        } => {
            let effect = CombatEffect {
                effect_type: *effect_type,
                intensity: *intensity,
                duration: *duration_secs,
                remaining: *duration_secs,
                tick_interval: 1.0,
                next_tick: 1.0,
                stack_type: *stack_type,
                stacks: 1,
                max_stacks: *max_stacks,
                source: Some(caster),
                applied_at: Instant::now(),
            };
            if let Some(mut existing) = world.get_mut::<CombatEffect>(target)
                && existing.effect_type == effect.effect_type
            {
                let _ = existing.try_stack(&effect);
            } else {
                world.entity_mut(target).insert(effect);
            }
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::SummonUndead {
            template_name,
            control_slots,
            duration_secs,
            requires_corpse,
        } => {
            if summon_undead_in_world(
                world,
                caster,
                target,
                template_name,
                *control_slots,
                *duration_secs,
                *requires_corpse,
            )
            .is_some()
            {
                outcome.applied_count += 1;
            }
        }
        SpellEffectPrimitive::ApplyShield {
            base_absorption,
            damage_reduction_pct,
            duration_secs,
        } => {
            let now_ms = current_unix_ms();
            let shield = SpellweavingShield::new(
                *base_absorption,
                *damage_reduction_pct,
                *duration_secs,
                now_ms,
            );
            world.entity_mut(target).insert(shield);
            let effect = CombatEffect {
                effect_type: EffectType::Shield,
                intensity: (*base_absorption).max(u16::from(*damage_reduction_pct)),
                duration: *duration_secs,
                remaining: *duration_secs,
                tick_interval: 1.0,
                next_tick: 1.0,
                stack_type: StackType::None,
                stacks: 1,
                max_stacks: 1,
                source: Some(caster),
                applied_at: Instant::now(),
            };
            world.entity_mut(target).insert(effect);
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::GrantArcaneFocus { duration_secs } => {
            let cfg = world
                .get_resource::<SpellweavingConfig>()
                .cloned()
                .unwrap_or_default();
            let level = compute_arcane_circle_focus_level(world, caster, &cfg);
            let now_ms = current_unix_ms();
            let focus = ArcaneFocus::with_duration_secs(level, *duration_secs, now_ms);
            world.entity_mut(target).insert(focus);
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::ExecuteDamage {
            base_damage,
            execute_threshold_pct,
            execute_multiplier,
            damage_type,
        } => {
            let (hp, max_hp) = world
                .get::<CombatStats>(target)
                .map_or((0, 0), |s| (s.hit_points, s.max_hit_points));
            let hp_pct = if max_hp > 0 {
                (u32::from(hp) * 100) / u32::from(max_hp)
            } else {
                100
            };
            let raw = if hp_pct <= u32::from(*execute_threshold_pct) {
                (f32::from(*base_damage) * *execute_multiplier)
                    .round()
                    .clamp(1.0, f32::from(u16::MAX)) as u16
            } else {
                *base_damage
            };
            apply_mitigated_spell_damage(world, caster, target, raw, *damage_type, outcome);
        }
        SpellEffectPrimitive::GrantAutoResurrect {
            base_heal,
            duration_secs,
        } => {
            let now_ms = current_unix_ms();
            world.entity_mut(target).insert(GiftOfLifeWard::new(
                *base_heal,
                *duration_secs,
                now_ms,
            ));
            outcome.applied_count += 1;
        }
        SpellEffectPrimitive::Teleport { kind } => {
            resolve_teleport_primitive(world, caster, target, *kind, outcome);
        }
        SpellEffectPrimitive::Resurrect { restore_hp_percent } => {
            resolve_resurrect_primitive(world, caster, target, *restore_hp_percent, outcome);
        }
        SpellEffectPrimitive::DispelMagic {
            dispel_summons,
            dispel_fields,
            dispel_debuffs,
        } => {
            resolve_dispel_magic_primitive(
                world,
                target,
                *dispel_summons,
                *dispel_fields,
                *dispel_debuffs,
                outcome,
            );
        }
    }
}

fn resolve_teleport_primitive(
    world: &mut World,
    caster: Entity,
    target: Entity,
    kind: TeleportSpellKind,
    outcome: &mut SpellResolutionOutcome,
) {
    let Some(caster_tf) = world.get::<Transform>(caster).cloned() else {
        outcome.rejected_reason = Some(SpellTargetRejectReason::EntityNotFound);
        return;
    };
    let Ok(caster_map) = WorldMapFacet::from_index(caster_tf.map_id) else {
        outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
        return;
    };
    let cx = caster_tf.position.x.max(0.0) as u16;
    let cy = caster_tf.position.y.max(0.0) as u16;
    let cz = caster_tf
        .position
        .z
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;

    let rule_kind = match kind {
        TeleportSpellKind::Teleport => SpellRuleKind::Teleport,
        TeleportSpellKind::Mark => SpellRuleKind::Mark,
        TeleportSpellKind::Recall => SpellRuleKind::Recall,
        TeleportSpellKind::GateTravel => SpellRuleKind::GateTravel,
    };

    if !is_region_allowing_spell_rule(world, caster_map, cx, cy, rule_kind) {
        outcome.rejected_reason = Some(SpellTargetRejectReason::RegionRestricted);
        return;
    }

    match kind {
        TeleportSpellKind::Mark => {
            world.entity_mut(caster).insert(MarkedRuneLocation {
                map: caster_map,
                x: cx,
                y: cy,
                z: cz,
            });
            outcome.applied_count += 1;
        }
        TeleportSpellKind::Teleport => {
            let Some(target_tf) = world.get::<Transform>(target).cloned() else {
                outcome.rejected_reason = Some(SpellTargetRejectReason::EntityNotFound);
                return;
            };
            let Ok(dest_map) = WorldMapFacet::from_index(target_tf.map_id) else {
                outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
                return;
            };
            let dx = target_tf.position.x.max(0.0) as u16;
            let dy = target_tf.position.y.max(0.0) as u16;
            let dz = target_tf
                .position
                .z
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            if !is_region_allowing_spell_rule(world, dest_map, dx, dy, rule_kind) {
                outcome.rejected_reason = Some(SpellTargetRejectReason::RegionRestricted);
                return;
            }
            if teleport_entity(world, caster, TeleportTarget::new(dest_map, dx, dy, dz)).is_ok() {
                outcome.teleported = true;
                outcome.applied_count += 1;
            } else {
                outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
            }
        }
        TeleportSpellKind::Recall | TeleportSpellKind::GateTravel => {
            let dest = world
                .get::<MarkedRuneLocation>(caster)
                .copied()
                .or_else(|| {
                    if target != caster {
                        world.get::<Transform>(target).and_then(|tf| {
                            WorldMapFacet::from_index(tf.map_id).ok().map(|map| {
                                MarkedRuneLocation {
                                    map,
                                    x: tf.position.x.max(0.0) as u16,
                                    y: tf.position.y.max(0.0) as u16,
                                    z: tf.position.z.clamp(f32::from(i8::MIN), f32::from(i8::MAX))
                                        as i8,
                                }
                            })
                        })
                    } else {
                        None
                    }
                });

            let Some(dest) = dest else {
                outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
                return;
            };
            if !is_region_allowing_spell_rule(world, dest.map, dest.x, dest.y, rule_kind) {
                outcome.rejected_reason = Some(SpellTargetRejectReason::RegionRestricted);
                return;
            }
            if kind == TeleportSpellKind::GateTravel {
                let gate_a = world
                    .spawn((caster_tf, Item::default(), Tag::new("moon_gate")))
                    .id();
                let gate_b = world
                    .spawn((
                        Transform::new(
                            Vec3::new(f32::from(dest.x), f32::from(dest.y), f32::from(dest.z)),
                            dest.map.as_u8(),
                            0,
                        ),
                        Item::default(),
                        Tag::new("moon_gate"),
                    ))
                    .id();
                outcome.summoned_entities.push(gate_a);
                outcome.summoned_entities.push(gate_b);
            }
            if teleport_entity(
                world,
                caster,
                TeleportTarget::new(dest.map, dest.x, dest.y, dest.z),
            )
            .is_ok()
            {
                outcome.teleported = true;
                outcome.applied_count += 1;
            } else {
                outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
            }
        }
    }
}

fn is_region_allowing_spell_rule(
    world: &World,
    map: WorldMapFacet,
    x: u16,
    y: u16,
    rule_kind: SpellRuleKind,
) -> bool {
    let Some(region_registry) = world.get_resource::<RegionRegistryResource>() else {
        return true;
    };
    let Ok(region_facet) = RegionMapFacet::try_from(map.as_u8()) else {
        return true;
    };
    let rules = region_registry.0.rules_at(region_facet, x, y);
    !rules.spell_cast.is_anti_magic() && rules.spell_cast.can_cast(rule_kind)
}

fn resolve_resurrect_primitive(
    world: &mut World,
    caster: Entity,
    target: Entity,
    _restore_hp_percent: u16,
    outcome: &mut SpellResolutionOutcome,
) {
    match request_spell_resurrection(world, Some(caster), target, None) {
        Ok(()) => {
            outcome.resurrected = true;
            outcome.applied_count += 1;
        }
        Err(ResurrectionError::NotGhost) => {
            outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
        }
        Err(ResurrectionError::PlayerNotFound) => {
            outcome.rejected_reason = Some(SpellTargetRejectReason::EntityNotFound);
        }
        Err(ResurrectionError::OutOfRange) => {
            outcome.rejected_reason = Some(SpellTargetRejectReason::OutOfRange);
        }
        Err(ResurrectionError::NoPendingOffer) => {
            outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
        }
        Err(ResurrectionError::MissingSession) => {
            warn!(
                "Resurrection 目標 {:?} 缺少 SessionLink，無法下發復活確認 Gump",
                target
            );
            outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
        }
        // 法術復活不收費；此變體僅可能由治療師 Gump 回應路徑產生。
        Err(ResurrectionError::InsufficientBankFunds { .. }) => {
            outcome.rejected_reason = Some(SpellTargetRejectReason::InvalidTarget);
        }
    }
}

fn resolve_dispel_magic_primitive(
    world: &mut World,
    target: Entity,
    dispel_summons: bool,
    dispel_fields: bool,
    dispel_debuffs: bool,
    outcome: &mut SpellResolutionOutcome,
) {
    if dispel_summons
        && world
            .get::<SummonComponent>(target)
            .is_some_and(|s| !s.is_tamed)
        && release_follower(world, target)
    {
        outcome.applied_count += 1;
        return;
    }

    if dispel_fields
        && world.get::<Tag>(target).is_some_and(|t| {
            matches!(
                t.0.as_str(),
                "magic_field" | "poison_field" | "paralyze_field" | "energy_field" | "fire_field"
            )
        })
    {
        let _ = world.despawn(target);
        outcome.applied_count += 1;
        return;
    }

    if dispel_debuffs {
        let mut removed = false;
        if let Some(mut mobile) = world.get_mut::<Mobile>(target)
            && mobile.poison_state.take().is_some()
        {
            removed = true;
        }
        if world.get::<ParalyzeState>(target).is_some() {
            world.entity_mut(target).remove::<ParalyzeState>();
            removed = true;
        }
        if world.get::<BleedState>(target).is_some() {
            world.entity_mut(target).remove::<BleedState>();
            removed = true;
        }
        if world.get::<CombatEffect>(target).is_some() {
            world.entity_mut(target).remove::<CombatEffect>();
            removed = true;
        }
        if removed {
            outcome.applied_count += 1;
        }
    }
}

/// 套用經 `T-02-04` 抗性減傷之法術傷害、同步血量、解除麻痺並發射事件，回傳實際傷害量。
fn apply_mitigated_spell_damage(
    world: &mut World,
    caster: Entity,
    target: Entity,
    base_damage: u16,
    damage_type: DamageType,
    outcome: &mut SpellResolutionOutcome,
) -> u16 {
    let clamped = compute_target_clamped_resistances(world, target);
    let final_damage = apply_resistance_mitigation(base_damage, damage_type, &clamped);
    let is_target_player = world.get::<Player>(target).is_some();

    let (actual_damage, mut died) = {
        let (shielded_damage, _absorbed) =
            absorb_spellweaving_shield_damage(world, target, final_damage);
        let Some(mut stats) = world.get_mut::<CombatStats>(target) else {
            return 0;
        };
        let actual = stats.take_damage(shielded_damage);
        let is_dead = !stats.is_alive();
        (actual, is_dead)
    };

    if died && try_trigger_gift_of_life(world, target) {
        died = false;
    }

    if actual_damage > 0 {
        world.entity_mut(target).remove::<ParalyzeState>();
    }

    emit_spell_damage_events(
        world,
        caster,
        target,
        actual_damage,
        damage_type,
        died,
        is_target_player,
    );

    outcome.total_damage = outcome.total_damage.saturating_add(actual_damage);
    outcome.target_died |= died;
    outcome.applied_count += 1;
    actual_damage
}

/// 依織法（Spellweaving）Arcane Focus 等級與技能值縮放單一法術效果原語（`[待確認規格]`）
fn scale_primitive_for_spellweaving(
    primitive: &SpellEffectPrimitive,
    focus_level: u8,
    skill_value: f32,
    config: &SpellweavingConfig,
) -> SpellEffectPrimitive {
    match primitive {
        SpellEffectPrimitive::Heal { amount } => SpellEffectPrimitive::Heal {
            amount: scale_spellweaving_amount(*amount, focus_level, skill_value, config),
        },
        SpellEffectPrimitive::Damage {
            base_damage,
            damage_type,
        } => SpellEffectPrimitive::Damage {
            base_damage: scale_spellweaving_amount(*base_damage, focus_level, skill_value, config),
            damage_type: *damage_type,
        },
        SpellEffectPrimitive::ExecuteDamage {
            base_damage,
            execute_threshold_pct,
            execute_multiplier,
            damage_type,
        } => SpellEffectPrimitive::ExecuteDamage {
            base_damage: scale_spellweaving_amount(*base_damage, focus_level, skill_value, config),
            execute_threshold_pct: *execute_threshold_pct,
            execute_multiplier: *execute_multiplier,
            damage_type: *damage_type,
        },
        SpellEffectPrimitive::ApplyBuff {
            effect_type,
            intensity,
            duration_secs,
        } => SpellEffectPrimitive::ApplyBuff {
            effect_type: *effect_type,
            intensity: scale_spellweaving_amount(*intensity, focus_level, skill_value, config),
            duration_secs: scale_spellweaving_duration(
                *duration_secs,
                focus_level,
                skill_value,
                config,
            ),
        },
        SpellEffectPrimitive::ApplyDebuff {
            effect_type,
            intensity,
            duration_secs,
        } => SpellEffectPrimitive::ApplyDebuff {
            effect_type: *effect_type,
            intensity: scale_spellweaving_amount(*intensity, focus_level, skill_value, config),
            duration_secs: scale_spellweaving_duration(
                *duration_secs,
                focus_level,
                skill_value,
                config,
            ),
        },
        SpellEffectPrimitive::ApplyShield {
            base_absorption,
            damage_reduction_pct,
            duration_secs,
        } => SpellEffectPrimitive::ApplyShield {
            base_absorption: scale_spellweaving_amount(
                *base_absorption,
                focus_level,
                skill_value,
                config,
            ),
            damage_reduction_pct: *damage_reduction_pct,
            duration_secs: scale_spellweaving_duration(
                *duration_secs,
                focus_level,
                skill_value,
                config,
            ),
        },
        SpellEffectPrimitive::GrantAutoResurrect {
            base_heal,
            duration_secs,
        } => SpellEffectPrimitive::GrantAutoResurrect {
            base_heal: scale_spellweaving_amount(*base_heal, focus_level, skill_value, config),
            duration_secs: scale_spellweaving_duration(
                *duration_secs,
                focus_level,
                skill_value,
                config,
            ),
        },
        other => other.clone(),
    }
}

/// 依 Mysticism 屬性／技能雙重加成公式縮放單一法術效果原語（`[待確認規格]`）
fn scale_primitive_for_mysticism(
    primitive: &SpellEffectPrimitive,
    skill_set: Option<&SkillSet>,
    stats: Option<&CombatStats>,
    config: &MysticismConfig,
) -> SpellEffectPrimitive {
    match primitive {
        SpellEffectPrimitive::Heal { amount } => SpellEffectPrimitive::Heal {
            amount: scale_mysticism_amount(*amount, skill_set, stats, config),
        },
        SpellEffectPrimitive::Damage {
            base_damage,
            damage_type,
        } => SpellEffectPrimitive::Damage {
            base_damage: scale_mysticism_amount(*base_damage, skill_set, stats, config),
            damage_type: *damage_type,
        },
        SpellEffectPrimitive::ApplyBuff {
            effect_type,
            intensity,
            duration_secs,
        } => SpellEffectPrimitive::ApplyBuff {
            effect_type: *effect_type,
            intensity: scale_mysticism_amount(*intensity, skill_set, stats, config),
            duration_secs: scale_mysticism_duration(*duration_secs, skill_set, config),
        },
        SpellEffectPrimitive::ApplyDebuff {
            effect_type,
            intensity,
            duration_secs,
        } => SpellEffectPrimitive::ApplyDebuff {
            effect_type: *effect_type,
            intensity: scale_mysticism_amount(*intensity, skill_set, stats, config),
            duration_secs: scale_mysticism_duration(*duration_secs, skill_set, config),
        },
        SpellEffectPrimitive::DrainMana { amount } => SpellEffectPrimitive::DrainMana {
            amount: scale_mysticism_amount(*amount, skill_set, stats, config),
        },
        other => other.clone(),
    }
}

/// 彙總目標基礎抗性與裝備抗性（沿用 `T-02-04` 計算邏輯）
fn compute_target_clamped_resistances(world: &World, target: Entity) -> ClampedResistances {
    let mut base_resist = world
        .get::<CombatStats>(target)
        .map(ElementalResistances::from_combat_stats)
        .unwrap_or_default();

    if let Some(entity_elem) = world.get::<ElementalResistances>(target) {
        base_resist.physical = base_resist.physical.saturating_add(entity_elem.physical);
        base_resist.fire = base_resist.fire.saturating_add(entity_elem.fire);
        base_resist.cold = base_resist.cold.saturating_add(entity_elem.cold);
        base_resist.poison = base_resist.poison.saturating_add(entity_elem.poison);
        base_resist.energy = base_resist.energy.saturating_add(entity_elem.energy);
    }

    if let Some(eq) = world.get::<Equipment>(target) {
        let items: Vec<_> = eq
            .equipped_items()
            .map(|(slot, ent)| {
                (
                    *slot,
                    world.get::<ArmorStats>(*ent),
                    world.get::<ElementalResistances>(*ent),
                )
            })
            .collect();
        aggregate_equipment_resistances(items, base_resist, ResistanceCaps::default())
    } else {
        base_resist.clamp_with_caps(ResistanceCaps::default())
    }
}

/// 雙路發射 `T-02-04` 傷害、死亡與怪物仇恨事件
fn emit_spell_damage_events(
    world: &mut World,
    caster: Entity,
    target: Entity,
    actual_damage: u16,
    damage_type: DamageType,
    died: bool,
    is_target_player: bool,
) {
    let now = Instant::now();
    let damage_event = DamageEvent {
        source: caster,
        target,
        damage: actual_damage,
        damage_type,
        timestamp: now,
    };
    world.trigger(damage_event.clone());
    if let Some(mut msgs) = world.get_resource_mut::<Messages<DamageEvent>>() {
        msgs.write(damage_event);
    }

    if died {
        let death_event = EntityDiedEvent {
            entity: target,
            killer: Some(caster),
            timestamp: now,
        };
        world.trigger(death_event.clone());
        if let Some(mut msgs) = world.get_resource_mut::<Messages<EntityDiedEvent>>() {
            msgs.write(death_event);
        }
    } else if actual_damage > 0 && !is_target_player && caster != target {
        let aggro_event = MonsterAggroEvent {
            monster: target,
            attacker: caster,
            damage: actual_damage,
            timestamp: now,
        };
        world.trigger(aggro_event);
        if let Some(mut msgs) = world.get_resource_mut::<Messages<MonsterAggroEvent>>() {
            msgs.write(aggro_event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::PoisonState;
    use crate::core::ecs::systems::notoriety::{AggressorMemory, CriminalTimer};
    use crate::core::network_bridge::{EcsToNetEvent, SessionId, create_network_bridge};
    use crate::core::target_cursor::{
        RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
    };
    use crate::network::codec::UoPacket;
    use glam::Vec3;
    use tokio::sync::mpsc;

    fn setup_test_world() -> (World, mpsc::Receiver<EcsToNetEvent>) {
        let mut world = World::new();
        world.init_resource::<Messages<SpellCastCompletedEvent>>();
        world.init_resource::<Messages<DamageEvent>>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.init_resource::<Messages<MonsterAggroEvent>>();
        world.init_resource::<TargetCursorRegistry>();
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<SpellEffectRegistry>();
        world.init_resource::<SpellResolutionConfig>();
        world.init_resource::<NotorietyConfig>();

        let (_sender, mut bridge) = create_network_bridge(8, 8);
        let (tx, rx) = mpsc::channel(32);
        bridge.register_session(
            SessionId(1),
            "127.0.0.1:2593".parse().expect("valid socket addr"),
            tx,
        );
        world.insert_resource(bridge);

        (world, rx)
    }

    fn spawn_player(
        world: &mut World,
        serial: u32,
        session_id: u64,
        pos: Vec3,
        hp: u16,
        max_hp: u16,
    ) -> Entity {
        let account = format!("acc_{}", serial);
        let name = format!("player_{}", serial);
        let entity = world
            .spawn((
                Player::new(&account, &name, serial),
                CombatStats {
                    hit_points: hp,
                    max_hit_points: max_hp,
                    mana: 100,
                    max_mana: 100,
                    ..Default::default()
                },
                Transform::new(pos, 0, 0),
                SessionLink {
                    session_id: SessionId(session_id),
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);
        entity
    }

    #[test]
    fn targeted_spell_emits_0x6c_cursor_on_cast_complete() {
        let (mut world, mut rx) = setup_test_world();
        let caster = spawn_player(&mut world, 0x0001_0001, 1, Vec3::ZERO, 100, 100);

        // 註冊 spell_id=18 (Fireball, TargetMode::Harmful) 至 SpellEngine
        let mut engine = SpellEngine {
            registry: crate::core::ecs::systems::spell_engine::SpellRegistry::from_toml(
                r#"
[[spells]]
spell_id = 18
book_type = "Magery"
circle = 3
mana = 9
cast_ms = 1000
min_skill = 10.0
max_skill = 50.0
reagents = []
target_mode = "harmful"
script_handler = "on_cast_fireball"
"#,
            )
            .expect("toml"),
        };
        let _ = &mut engine;
        world.insert_resource(engine);

        world
            .resource_mut::<Messages<SpellCastCompletedEvent>>()
            .write(SpellCastCompletedEvent {
                caster,
                spell_id: 18,
                target: None,
                script_handler: "on_cast_fireball".to_string(),
                timestamp: Instant::now(),
            });

        spell_cast_resolution_dispatch_system(&mut world);

        assert_eq!(world.resource::<TargetCursorRegistry>().active_count(), 1);
        let ev = rx.try_recv().expect("應下發 0x6C 目標游標封包");
        match ev {
            EcsToNetEvent::SendPacket(UoPacket::TargetRequest {
                cursor_target,
                cursor_flags,
                ..
            }) => {
                assert_eq!(cursor_target, TargetCursorType::Object.as_u8());
                assert_eq!(cursor_flags, TargetCursorFlag::Harmful.as_u8());
            }
            other => panic!("預期 TargetRequest 封包，實際：{:?}", other),
        }
    }

    #[test]
    fn self_or_none_target_spell_resolves_immediately_without_cursor() {
        let (mut world, mut rx) = setup_test_world();
        let caster = spawn_player(&mut world, 0x0001_0002, 1, Vec3::ZERO, 40, 100);

        // 註冊一個 SelfOnly 治療法術（spell_id = 9001）
        world.resource_mut::<SpellEffectRegistry>().register(
            SpellEffectSpec::new(9001, TargetMode::SelfOnly, false)
                .with_effect(SpellEffectPrimitive::Heal { amount: 25 }),
        );

        world
            .resource_mut::<Messages<SpellCastCompletedEvent>>()
            .write(SpellCastCompletedEvent {
                caster,
                spell_id: 9001,
                target: None,
                script_handler: "on_cast_self_heal".to_string(),
                timestamp: Instant::now(),
            });

        spell_cast_resolution_dispatch_system(&mut world);

        // 不應發送 0x6C 游標
        assert_eq!(world.resource::<TargetCursorRegistry>().active_count(), 0);
        assert!(rx.try_recv().is_err());

        // 血量應直接從 40 恢復到 65
        let stats = world.get::<CombatStats>(caster).expect("stats");
        assert_eq!(stats.hit_points, 65);
    }

    #[test]
    fn target_selection_applies_mitigated_damage_and_aggro() {
        let (mut world, mut rx) = setup_test_world();
        let caster = spawn_player(
            &mut world,
            0x0001_0003,
            1,
            Vec3::new(0.0, 0.0, 0.0),
            100,
            100,
        );

        // 生成具 50% 火抗的怪物實體
        let monster_serial = 0x0002_0001;
        let monster = world
            .spawn((
                Mobile::default(),
                CombatStats {
                    hit_points: 80,
                    max_hit_points: 80,
                    fire_resistance: 50,
                    ..Default::default()
                },
                Transform::new(Vec3::new(3.0, 4.0, 0.0), 0, 0),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(monster, monster_serial);

        // 觸發 spell_id=18 (Fireball: 24 Fire 傷害) 下發 0x6C 游標
        world
            .resource_mut::<Messages<SpellCastCompletedEvent>>()
            .write(SpellCastCompletedEvent {
                caster,
                spell_id: 18,
                target: None,
                script_handler: "on_cast_fireball".to_string(),
                timestamp: Instant::now(),
            });
        spell_cast_resolution_dispatch_system(&mut world);

        let cursor_id = match rx.try_recv().expect("TargetRequest") {
            EcsToNetEvent::SendPacket(UoPacket::TargetRequest { cursor_id, .. }) => cursor_id,
            other => panic!("unexpected packet: {:?}", other),
        };

        // 模擬玩家回傳選定怪物目標
        let handled = dispatch_target_response_in_world(
            &mut world,
            SessionId(1),
            0x0001_0003,
            RawTargetResponse {
                cursor_target: TargetCursorType::Object.as_u8(),
                cursor_id,
                cursor_flags: TargetCursorFlag::Harmful.as_u8(),
                target_serial: monster_serial,
                x: 3,
                y: 4,
                z: 0,
                graphic: 0x0011,
            },
        );
        assert!(handled);

        // 24 傷害經 50% 火抗減傷後應為 12，怪物剩餘血量 80 - 12 = 68
        let m_stats = world.get::<CombatStats>(monster).expect("monster stats");
        assert_eq!(m_stats.hit_points, 68);

        // 驗證怪物仇恨事件已發射
        let aggro_msgs = world.resource::<Messages<MonsterAggroEvent>>();
        let mut reader = aggro_msgs.get_cursor();
        let aggros: Vec<_> = reader.read(aggro_msgs).collect();
        assert_eq!(aggros.len(), 1);
        assert_eq!(aggros[0].monster, monster);
        assert_eq!(aggros[0].attacker, caster);
        assert_eq!(aggros[0].damage, 12);
    }

    #[test]
    fn harmful_spell_on_innocent_flags_caster_criminal_unless_self_defense() {
        let (mut world, _rx) = setup_test_world();
        let caster = spawn_player(&mut world, 0x0001_0010, 1, Vec3::ZERO, 100, 100);
        let innocent = spawn_player(
            &mut world,
            0x0001_0011,
            2,
            Vec3::new(2.0, 0.0, 0.0),
            100,
            100,
        );

        // 施法者對無辜藍名玩家施放 spell_id=5 (Magic Arrow)
        let outcome = resolve_spell_on_entity(&mut world, caster, innocent, 5);
        assert!(outcome.flagged_criminal);
        assert_eq!(outcome.total_damage, 14);
        assert!(world.get::<Player>(caster).expect("caster").is_criminal());
        assert!(world.get::<CriminalTimer>(caster).is_some());
        assert!(
            world
                .get::<AggressorMemory>(innocent)
                .is_some_and(|m| m.is_aggressor(caster))
        );

        // 受害者合法自衛反擊施法者：不應被標記為罪犯
        let counter = resolve_spell_on_entity(&mut world, innocent, caster, 5);
        assert!(!counter.flagged_criminal);
        assert!(
            !world
                .get::<Player>(innocent)
                .expect("innocent")
                .is_criminal()
        );
    }

    #[test]
    fn heal_and_dispel_and_out_of_range_behavior() {
        let (mut world, _rx) = setup_test_world();
        let caster = spawn_player(&mut world, 0x0001_0020, 1, Vec3::ZERO, 100, 100);
        let ally = spawn_player(
            &mut world,
            0x0001_0021,
            2,
            Vec3::new(3.0, 0.0, 0.0),
            50,
            100,
        );

        // 替隊友掛上中毒與麻痺
        let mobile = Mobile {
            poison_state: Some(PoisonState::new(2, 0)),
            ..Default::default()
        };
        world
            .entity_mut(ally)
            .insert((mobile, ParalyzeState::new(5000, 0)));

        // 驗證 DispelStatus::AllDebuffs 與 Area/Range 設定 API
        let mut custom_reg = SpellEffectRegistry::empty();
        custom_reg.register(
            SpellEffectSpec::new(9002, TargetMode::Beneficial, false)
                .with_area(SpellAreaOfEffect::Area { radius_tiles: 2 })
                .with_range_tiles(10)
                .with_effect(SpellEffectPrimitive::DispelStatus {
                    kinds: vec![
                        DispelStatusKind::Paralyze,
                        DispelStatusKind::Bleed,
                        DispelStatusKind::CombatEffect(EffectType::Slow),
                        DispelStatusKind::AllDebuffs,
                    ],
                }),
        );
        assert!(custom_reg.get(9002).is_some());

        // Cure (spell_id = 11) 應解除中毒
        let cure_out = resolve_spell_on_entity(&mut world, caster, ally, 11);
        assert_eq!(cure_out.applied_count, 1);
        assert!(
            world
                .get::<Mobile>(ally)
                .expect("mobile")
                .poison_state
                .is_none()
        );

        // Heal (spell_id = 4) 應回復 15 HP (50 -> 65)
        let heal_out = resolve_spell_on_entity(&mut world, caster, ally, 4);
        assert_eq!(heal_out.total_healed, 15);
        assert_eq!(
            world.get::<CombatStats>(ally).expect("stats").hit_points,
            65
        );

        // 超出預設 12 格距離應被拒絕
        let far_target = spawn_player(
            &mut world,
            0x0001_0022,
            3,
            Vec3::new(20.0, 0.0, 0.0),
            100,
            100,
        );
        let far_out = resolve_spell_on_entity(&mut world, caster, far_target, 5);
        assert_eq!(
            far_out.rejected_reason,
            Some(SpellTargetRejectReason::OutOfRange)
        );
        assert_eq!(
            world
                .get::<CombatStats>(far_target)
                .expect("far")
                .hit_points,
            100
        );
    }
}
