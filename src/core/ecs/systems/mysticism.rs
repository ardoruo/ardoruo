//! 神秘主義（Mysticism）法術體系設定、清單與屬性／技能雙重加成公式（`T-03-22`）
//!
//! 本模組負責：
//! 1. 定義 Mysticism 體系完整法術清單（ID `678..=693`，數值與藥材 `[待確認規格]`）。
//! 2. 提供可設定參數資源 [`MysticismConfig`] 與 `[待確認規格]` 擴充點。
//! 3. 實作 Mysticism 屬性（`Intelligence`）與雙重技能（`Mysticism` + `max(Imbuing, Focus)`）加成公式。
//! 4. 提供 [`apply_mysticism_catalog_to_registry`] 將完整消耗與門檻註冊至 [`SpellRegistry`]。

use bevy_ecs::prelude::*;

use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{SkillId, SkillSet};
use crate::core::ecs::systems::spell_engine::{
    SpellDefinition, SpellRegistry, SpellbookTypeRef, TargetMode,
};
use crate::core::ecs::systems::spell_resolution::SpellAreaOfEffect;

/// Mysticism 法術 ID 範圍起點（Nether Bolt）
pub const MYSTICISM_SPELL_ID_MIN: u16 = 678;
/// Mysticism 法術 ID 範圍終點（Rising Colossus）
pub const MYSTICISM_SPELL_ID_MAX: u16 = 693;

/// UO 標準藥材 Item ID（`[待確認規格]`：沿用 ClassicUO / ServUO 標準藥材定義）
pub const REAGENT_BLACK_PEARL: u16 = 0x0F7A;
pub const REAGENT_BLOODMOSS: u16 = 0x0F7B;
pub const REAGENT_DAEMON_BLOOD: u16 = 0x0F7D;
pub const REAGENT_BONE: u16 = 0x0F7E;
pub const REAGENT_FERTILE_DIRT: u16 = 0x0F81;
pub const REAGENT_DRAGON_BLOOD: u16 = 0x0F82;
pub const REAGENT_GARLIC: u16 = 0x0F84;
pub const REAGENT_GINSENG: u16 = 0x0F85;
pub const REAGENT_MANDRAKE_ROOT: u16 = 0x0F86;
pub const REAGENT_NIGHTSHADE: u16 = 0x0F88;
pub const REAGENT_SULFUROUS_ASH: u16 = 0x0F8C;
pub const REAGENT_SPIDERS_SILK: u16 = 0x0F8D;

/// 神秘主義（Mysticism）可設定平衡參數（`[待確認規格]`）
#[derive(Resource, Debug, Clone)]
pub struct MysticismConfig {
    /// 主技能 `Mysticism` 加成權重（`[待確認規格]`）
    pub mysticism_skill_weight: f32,
    /// 副技能 `max(Imbuing, Focus)` 加成權重（`[待確認規格]`）
    pub secondary_skill_weight: f32,
    /// 智力屬性加成除數：`Intelligence / divisor` 計為額外百分比加成（`[待確認規格]`）
    pub intelligence_bonus_divisor: f32,
    /// 雙重加成總倍率上限（`[待確認規格]`）
    pub max_power_multiplier: f32,
    /// 每點有效技能延長狀態持續時間的係數（`[待確認規格]`）
    pub duration_bonus_per_skill_point: f32,
    /// Mass Sleep 範圍半徑（格數，`[待確認規格]`）
    pub mass_sleep_radius_tiles: u16,
    /// Cleansing Winds 範圍半徑（格數，`[待確認規格]`）
    pub cleansing_winds_radius_tiles: u16,
    /// Bombard 範圍半徑（格數，`[待確認規格]`）
    pub bombard_radius_tiles: u16,
    /// Hail Storm 範圍半徑（格數，`[待確認規格]`）
    pub hail_storm_radius_tiles: u16,
    /// Nether Cyclone 範圍半徑（格數，`[待確認規格]`）
    pub nether_cyclone_radius_tiles: u16,
    /// Animated Weapon 所需跟隨者槽位（`[待確認規格]`）
    pub animated_weapon_follower_slots: u8,
    /// Rising Colossus 所需跟隨者槽位（`[待確認規格]`）
    pub rising_colossus_follower_slots: u8,
}

impl Default for MysticismConfig {
    fn default() -> Self {
        Self {
            mysticism_skill_weight: 0.5,
            secondary_skill_weight: 0.5,
            intelligence_bonus_divisor: 10.0,
            max_power_multiplier: 2.5,
            duration_bonus_per_skill_point: 0.01,
            mass_sleep_radius_tiles: 4,
            cleansing_winds_radius_tiles: 3,
            bombard_radius_tiles: 2,
            hail_storm_radius_tiles: 3,
            nether_cyclone_radius_tiles: 4,
            animated_weapon_follower_slots: 2,
            rising_colossus_follower_slots: 5,
        }
    }
}

/// 單一神秘主義法術的中繼定義（`[待確認規格]`）
#[derive(Debug, Clone, Copy)]
pub struct MysticismSpellEntry {
    pub spell_id: u16,
    pub name: &'static str,
    pub circle: u8,
    pub mana: u16,
    pub cast_ms: u32,
    pub min_skill: f32,
    pub max_skill: f32,
    pub reagents: &'static [u16],
    pub target_mode: TargetMode,
    pub is_harmful: bool,
    pub area: SpellAreaOfEffect,
    pub follower_slots: u8,
}

/// 神秘主義全 16 個法術清單（ID `678..=693`，`[待確認規格]`）
static MYSTICISM_CATALOG: [MysticismSpellEntry; 16] = [
    MysticismSpellEntry {
        spell_id: 678,
        name: "Nether Bolt",
        circle: 1,
        mana: 4,
        cast_ms: 750,
        min_skill: 0.0,
        max_skill: 37.5,
        reagents: &[REAGENT_BLACK_PEARL, REAGENT_SULFUROUS_ASH],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::SingleTarget,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 679,
        name: "Healing Stone",
        circle: 1,
        mana: 4,
        cast_ms: 1000,
        min_skill: 0.0,
        max_skill: 37.5,
        reagents: &[
            REAGENT_BONE,
            REAGENT_GARLIC,
            REAGENT_GINSENG,
            REAGENT_SPIDERS_SILK,
        ],
        target_mode: TargetMode::SelfOnly,
        is_harmful: false,
        area: SpellAreaOfEffect::SelfOnly,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 680,
        name: "Purge Magic",
        circle: 2,
        mana: 6,
        cast_ms: 1000,
        min_skill: 8.0,
        max_skill: 45.5,
        reagents: &[
            REAGENT_FERTILE_DIRT,
            REAGENT_GARLIC,
            REAGENT_MANDRAKE_ROOT,
            REAGENT_SULFUROUS_ASH,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::SingleTarget,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 681,
        name: "Enchant",
        circle: 2,
        mana: 6,
        cast_ms: 1250,
        min_skill: 8.0,
        max_skill: 45.5,
        reagents: &[
            REAGENT_SPIDERS_SILK,
            REAGENT_MANDRAKE_ROOT,
            REAGENT_SULFUROUS_ASH,
        ],
        target_mode: TargetMode::SelfOnly,
        is_harmful: false,
        area: SpellAreaOfEffect::SelfOnly,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 682,
        name: "Sleep",
        circle: 2,
        mana: 9,
        cast_ms: 1250,
        min_skill: 20.0,
        max_skill: 57.5,
        reagents: &[
            REAGENT_NIGHTSHADE,
            REAGENT_SPIDERS_SILK,
            REAGENT_BLACK_PEARL,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::SingleTarget,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 683,
        name: "Eagle Strike",
        circle: 3,
        mana: 9,
        cast_ms: 1250,
        min_skill: 20.0,
        max_skill: 57.5,
        reagents: &[
            REAGENT_BLOODMOSS,
            REAGENT_BONE,
            REAGENT_SPIDERS_SILK,
            REAGENT_MANDRAKE_ROOT,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::SingleTarget,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 684,
        name: "Animated Weapon",
        circle: 3,
        mana: 11,
        cast_ms: 1500,
        min_skill: 33.0,
        max_skill: 70.5,
        reagents: &[
            REAGENT_BONE,
            REAGENT_BLACK_PEARL,
            REAGENT_MANDRAKE_ROOT,
            REAGENT_SULFUROUS_ASH,
        ],
        target_mode: TargetMode::SelfOnly,
        is_harmful: false,
        area: SpellAreaOfEffect::SelfOnly,
        follower_slots: 2,
    },
    MysticismSpellEntry {
        spell_id: 685,
        name: "Stone Form",
        circle: 3,
        mana: 11,
        cast_ms: 1500,
        min_skill: 33.0,
        max_skill: 70.5,
        reagents: &[REAGENT_BLOODMOSS, REAGENT_FERTILE_DIRT, REAGENT_GARLIC],
        target_mode: TargetMode::SelfOnly,
        is_harmful: false,
        area: SpellAreaOfEffect::SelfOnly,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 686,
        name: "Spell Trigger",
        circle: 4,
        mana: 14,
        cast_ms: 1750,
        min_skill: 45.0,
        max_skill: 82.5,
        reagents: &[
            REAGENT_DRAGON_BLOOD,
            REAGENT_GARLIC,
            REAGENT_MANDRAKE_ROOT,
            REAGENT_SPIDERS_SILK,
        ],
        target_mode: TargetMode::SelfOnly,
        is_harmful: false,
        area: SpellAreaOfEffect::SelfOnly,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 687,
        name: "Mass Sleep",
        circle: 4,
        mana: 14,
        cast_ms: 1750,
        min_skill: 45.0,
        max_skill: 82.5,
        reagents: &[REAGENT_GINSENG, REAGENT_NIGHTSHADE, REAGENT_SPIDERS_SILK],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::Area { radius_tiles: 4 },
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 688,
        name: "Cleansing Winds",
        circle: 5,
        mana: 20,
        cast_ms: 2000,
        min_skill: 58.0,
        max_skill: 95.5,
        reagents: &[
            REAGENT_DRAGON_BLOOD,
            REAGENT_GARLIC,
            REAGENT_GINSENG,
            REAGENT_MANDRAKE_ROOT,
        ],
        target_mode: TargetMode::Beneficial,
        is_harmful: false,
        area: SpellAreaOfEffect::Area { radius_tiles: 3 },
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 689,
        name: "Bombard",
        circle: 5,
        mana: 20,
        cast_ms: 2000,
        min_skill: 58.0,
        max_skill: 95.5,
        reagents: &[
            REAGENT_BLOODMOSS,
            REAGENT_DRAGON_BLOOD,
            REAGENT_GARLIC,
            REAGENT_SULFUROUS_ASH,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::Area { radius_tiles: 2 },
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 690,
        name: "Spell Plague",
        circle: 6,
        mana: 40,
        cast_ms: 2250,
        min_skill: 70.0,
        max_skill: 107.5,
        reagents: &[
            REAGENT_DAEMON_BLOOD,
            REAGENT_DRAGON_BLOOD,
            REAGENT_NIGHTSHADE,
            REAGENT_SULFUROUS_ASH,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::SingleTarget,
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 691,
        name: "Hail Storm",
        circle: 6,
        mana: 40,
        cast_ms: 2250,
        min_skill: 70.0,
        max_skill: 107.5,
        reagents: &[
            REAGENT_BLACK_PEARL,
            REAGENT_BLOODMOSS,
            REAGENT_DRAGON_BLOOD,
            REAGENT_MANDRAKE_ROOT,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::Area { radius_tiles: 3 },
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 692,
        name: "Nether Cyclone",
        circle: 7,
        mana: 50,
        cast_ms: 2500,
        min_skill: 83.0,
        max_skill: 120.0,
        reagents: &[
            REAGENT_MANDRAKE_ROOT,
            REAGENT_NIGHTSHADE,
            REAGENT_SULFUROUS_ASH,
            REAGENT_BLOODMOSS,
        ],
        target_mode: TargetMode::Harmful,
        is_harmful: true,
        area: SpellAreaOfEffect::Area { radius_tiles: 4 },
        follower_slots: 0,
    },
    MysticismSpellEntry {
        spell_id: 693,
        name: "Rising Colossus",
        circle: 8,
        mana: 50,
        cast_ms: 2750,
        min_skill: 83.0,
        max_skill: 120.0,
        reagents: &[
            REAGENT_DAEMON_BLOOD,
            REAGENT_DRAGON_BLOOD,
            REAGENT_FERTILE_DIRT,
            REAGENT_NIGHTSHADE,
        ],
        target_mode: TargetMode::SelfOnly,
        is_harmful: false,
        area: SpellAreaOfEffect::SelfOnly,
        follower_slots: 5,
    },
];

/// 取得神秘主義全法術清單（`678..=693`）
pub fn mysticism_spell_catalog() -> &'static [MysticismSpellEntry] {
    &MYSTICISM_CATALOG
}

/// 判斷 `spell_id` 是否屬於神秘主義體系（`678..=693`）
#[inline]
pub fn is_mysticism_spell(spell_id: u16) -> bool {
    (MYSTICISM_SPELL_ID_MIN..=MYSTICISM_SPELL_ID_MAX).contains(&spell_id)
}

/// 依 `spell_id` 查詢神秘主義法術中繼定義
pub fn get_mysticism_entry(spell_id: u16) -> Option<&'static MysticismSpellEntry> {
    MYSTICISM_CATALOG
        .iter()
        .find(|entry| entry.spell_id == spell_id)
}

/// 將完整 Mysticism 資源／藥材消耗與技能門檻註冊至 [`SpellRegistry`]（`[待確認規格]`）
pub fn apply_mysticism_catalog_to_registry(registry: &mut SpellRegistry) {
    for entry in &MYSTICISM_CATALOG {
        registry.register_or_update(SpellDefinition {
            spell_id: entry.spell_id,
            book_type: SpellbookTypeRef::Mysticism,
            circle: entry.circle,
            mana: entry.mana,
            tithing: 0,
            cast_ms: entry.cast_ms,
            min_skill: entry.min_skill,
            max_skill: entry.max_skill,
            reagents: entry.reagents.to_vec(),
            target_mode: entry.target_mode,
            requires_hidden: false,
            preserve_hidden: false,
            script_handler: "on_cast".to_string(),
        });
    }
}

/// 計算副技能值：`max(Imbuing, Focus)`（範圍 `0.0..=120.0`）
pub fn compute_mysticism_secondary_skill(skill_set: Option<&SkillSet>) -> f32 {
    let Some(skills) = skill_set else {
        return 0.0;
    };
    let imbuing = skills.get_skill_value(SkillId::Imbuing).max(0.0);
    let focus = skills.get_skill_value(SkillId::Focus).max(0.0);
    imbuing.max(focus).min(120.0)
}

/// 計算神秘主義有效綜合技能值（`[待確認規格]`：`Mysticism * w1 + max(Imbuing, Focus) * w2`）
pub fn compute_mysticism_effective_skill(
    skill_set: Option<&SkillSet>,
    config: &MysticismConfig,
) -> f32 {
    let Some(skills) = skill_set else {
        return 0.0;
    };
    let mysticism = skills.get_skill_value(SkillId::Mysticism).clamp(0.0, 120.0);
    let secondary = compute_mysticism_secondary_skill(Some(skills));
    let weighted = mysticism * config.mysticism_skill_weight.max(0.0)
        + secondary * config.secondary_skill_weight.max(0.0);
    weighted.clamp(0.0, 120.0)
}

/// 計算神秘主義屬性／技能雙重加成倍率（`[待確認規格]`）
///
/// 公式：`clamp(1.0 + effective_skill / 100.0 + intelligence / (divisor * 100.0), 1.0, max_power_multiplier)`
pub fn compute_mysticism_power_multiplier(
    skill_set: Option<&SkillSet>,
    stats: Option<&CombatStats>,
    config: &MysticismConfig,
) -> f32 {
    let effective_skill = compute_mysticism_effective_skill(skill_set, config);
    let intel = stats.map(|s| f32::from(s.intelligence)).unwrap_or(0.0);
    let divisor = config.intelligence_bonus_divisor.max(1.0);
    let int_bonus = intel / (divisor * 100.0);
    let raw = 1.0 + (effective_skill / 100.0) + int_bonus;
    raw.clamp(1.0, config.max_power_multiplier.max(1.0))
}

/// 依神秘主義雙重加成公式縮放傷害或治療基礎數值（至少保留 1 點，若原值為 0 則維持 0）
pub fn scale_mysticism_amount(
    base_amount: u16,
    skill_set: Option<&SkillSet>,
    stats: Option<&CombatStats>,
    config: &MysticismConfig,
) -> u16 {
    if base_amount == 0 {
        return 0;
    }
    let mult = compute_mysticism_power_multiplier(skill_set, stats, config);
    let scaled = (f32::from(base_amount) * mult).round();
    (scaled as u32).clamp(1, u32::from(u16::MAX)) as u16
}

/// 依神秘主義綜合技能延長狀態持續時間（秒）
pub fn scale_mysticism_duration(
    base_secs: f32,
    skill_set: Option<&SkillSet>,
    config: &MysticismConfig,
) -> f32 {
    if base_secs <= 0.0 {
        return 0.0;
    }
    let effective_skill = compute_mysticism_effective_skill(skill_set, config);
    let mult = 1.0 + effective_skill * config.duration_bonus_per_skill_point.max(0.0);
    (base_secs * mult).max(base_secs)
}
