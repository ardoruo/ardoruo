//! 織法（Spellweaving）體系核心參數、Arcane Focus 強度縮放與狀態組件（`T-03-21`）
//!
//! 實作範圍：
//! - [`SpellweavingConfig`]：織法體系可設定參數（所有未定數值皆標註 `[待確認規格]`）。
//! - [`ArcaneFocus`] / [`SpellweavingShield`] / [`GiftOfLifeWard`]：織法強度、護盾／減傷與自動復活保護組件。
//! - Arcane Focus 等級查詢與數值／持續時間縮放計算介面。
//! - 過期織法狀態清理系統（串接 `T-02-05..07` 狀態效果生命週期）。

use bevy_ecs::prelude::*;

use crate::core::ecs::components::{Player, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::skill::{ActiveBuffs, SkillId, SkillSet};

/// Spellweaving 法術 ID 範圍起點（`Arcane Circle`）
pub const SPELLWEAVING_ID_MIN: u16 = 601;
/// Spellweaving 法術 ID 範圍終點（`Dryad Allure`）
pub const SPELLWEAVING_ID_MAX: u16 = 616;

/// 判斷 `spell_id` 是否屬於 Spellweaving 體系（ID `601..=616`）
#[inline]
pub fn is_spellweaving_spell(spell_id: u16) -> bool {
    (SPELLWEAVING_ID_MIN..=SPELLWEAVING_ID_MAX).contains(&spell_id)
}

/// 取得系統單調毫秒時間戳記（供組件過期判定）
pub fn current_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 織法（Spellweaving）體系可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone)]
pub struct SpellweavingConfig {
    /// Arcane Focus 最高等級上限（`[待確認規格]`：UO 標準為 6 級）
    pub max_focus_level: u8,
    /// `Arcane Circle` 偵測周圍施法者的半徑格數（`[待確認規格]`：預設 3 格）
    pub focus_circle_radius_tiles: u16,
    /// `Arcane Focus` 預設持續時間（秒，`[待確認規格]`：預設 300 秒）
    pub focus_default_duration_secs: f32,
    /// 每級 Arcane Focus 提供的效果數值加成百分比（`[待確認規格]`：預設每級 +15%）
    pub focus_effect_bonus_per_level_pct: u16,
    /// 每 100 點 Spellweaving 技能提供的效果數值加成百分比（`[待確認規格]`：預設 +50%）
    pub skill_effect_bonus_at_100_pct: u16,
    /// 每級 Arcane Focus 增加的持續時間（秒，`[待確認規格]`：預設 +5.0 秒）
    pub focus_duration_bonus_per_level_secs: f32,
    /// 織法召喚物預設佔用控制槽位數（`[待確認規格]`：預設 1 格）
    pub summon_control_slots: u8,
    /// 織法召喚物預設存在秒數（`[待確認規格]`：預設 120 秒）
    pub summon_duration_secs: u64,
    /// `Word of Death` 斬殺血量百分比門檻（`[待確認規格]`：目標 HP <= 25% 時觸發高倍斬殺）
    pub word_of_death_execute_threshold_pct: u8,
    /// `Word of Death` 斬殺倍率（`[待確認規格]`：預設 3.0 倍）
    pub word_of_death_execute_multiplier: f32,
}

impl Default for SpellweavingConfig {
    fn default() -> Self {
        Self {
            max_focus_level: 6,
            focus_circle_radius_tiles: 3,
            focus_default_duration_secs: 300.0,
            focus_effect_bonus_per_level_pct: 15,
            skill_effect_bonus_at_100_pct: 50,
            focus_duration_bonus_per_level_secs: 5.0,
            summon_control_slots: 1,
            summon_duration_secs: 120,
            word_of_death_execute_threshold_pct: 25,
            word_of_death_execute_multiplier: 3.0,
        }
    }
}

/// 奧術焦點（Arcane Focus）強度組件，決定施法者織法法術的縮放等級
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArcaneFocus {
    /// 焦點等級（通常為 `1..=6`）
    pub level: u8,
    /// 過期時間戳（Unix 毫秒；`None` 代表永久／測試用手動控制）
    pub expires_at_ms: Option<u64>,
}

impl ArcaneFocus {
    /// 建立不限時的測試或永久 Arcane Focus 組件
    pub fn new(level: u8) -> Self {
        Self {
            level,
            expires_at_ms: None,
        }
    }

    /// 建立具持續時間的 Arcane Focus 組件
    pub fn with_duration_secs(level: u8, duration_secs: f32, now_ms: u64) -> Self {
        let dur_ms = (duration_secs.max(0.0) * 1000.0) as u64;
        Self {
            level,
            expires_at_ms: Some(now_ms.saturating_add(dur_ms)),
        }
    }

    /// 判斷於指定時間點是否已過期
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
    }

    /// 取得於指定時間點的有效焦點等級（過期則回傳 0）
    pub fn effective_level(&self, now_ms: u64) -> u8 {
        if self.is_expired(now_ms) {
            0
        } else {
            self.level
        }
    }
}

/// 織法護盾／減傷組件（如 `Attune Weapon` 吸收傷害、`Reaper Form` 減傷）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpellweavingShield {
    /// 剩餘可吸收傷害量（`Attune Weapon`）
    pub absorption_remaining: u16,
    /// 百分比減傷（`0..=100`，`[待確認規格]`）
    pub damage_reduction_pct: u8,
    /// 過期時間戳（Unix 毫秒）
    pub expires_at_ms: u64,
}

impl SpellweavingShield {
    /// 建立護盾組件
    pub fn new(
        absorption_remaining: u16,
        damage_reduction_pct: u8,
        duration_secs: f32,
        now_ms: u64,
    ) -> Self {
        let dur_ms = (duration_secs.max(0.0) * 1000.0) as u64;
        Self {
            absorption_remaining,
            damage_reduction_pct: damage_reduction_pct.min(90),
            expires_at_ms: now_ms.saturating_add(dur_ms),
        }
    }

    /// 判斷是否已過期
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    /// 判斷護盾是否已完全失效（過期或無吸收量且無減傷）
    pub fn is_depleted(&self, now_ms: u64) -> bool {
        self.is_expired(now_ms)
            || (self.absorption_remaining == 0 && self.damage_reduction_pct == 0)
    }

    /// 套用護盾吸收與減傷，回傳 `(剩餘實際傷害, 護盾吸收或減免總量)`
    pub fn mitigate_damage(&mut self, incoming: u16, now_ms: u64) -> (u16, u16) {
        if incoming == 0 || self.is_expired(now_ms) {
            return (incoming, 0);
        }

        let after_pct = if self.damage_reduction_pct > 0 {
            let keep_pct = u32::from(100u8.saturating_sub(self.damage_reduction_pct.min(90)));
            ((u32::from(incoming) * keep_pct) / 100) as u16
        } else {
            incoming
        };

        let absorbed = after_pct.min(self.absorption_remaining);
        self.absorption_remaining = self.absorption_remaining.saturating_sub(absorbed);
        let final_dmg = after_pct.saturating_sub(absorbed);
        let total_mitigated = incoming.saturating_sub(final_dmg);
        (final_dmg, total_mitigated)
    }
}

/// 生命之禮（`Gift of Life`）自動復活保護組件（`[待確認規格]`）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct GiftOfLifeWard {
    /// 觸發自動復活時恢復的生命值
    pub heal_amount: u16,
    /// 過期時間戳（Unix 毫秒）
    pub expires_at_ms: u64,
}

impl GiftOfLifeWard {
    pub fn new(heal_amount: u16, duration_secs: f32, now_ms: u64) -> Self {
        let dur_ms = (duration_secs.max(0.0) * 1000.0) as u64;
        Self {
            heal_amount,
            expires_at_ms: now_ms.saturating_add(dur_ms),
        }
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

/// 查詢施法者目前的 Arcane Focus 等級（回傳 `0..=config.max_focus_level`）。
///
/// 查詢優先序：
/// 1. 未過期的 [`ArcaneFocus`] 組件。
/// 2. 相容 Rhai 腳本的 [`ActiveBuffs`] 中名為 `"arcane_focus"` 的增益（視為至少 1 級）。
/// 3. 皆無則回傳 `0`。
pub fn query_arcane_focus_level(world: &World, caster: Entity) -> u8 {
    let max_level = world
        .get_resource::<SpellweavingConfig>()
        .map(|c| c.max_focus_level)
        .unwrap_or(6);
    let now_ms = current_unix_ms();

    if let Some(focus) = world.get::<ArcaneFocus>(caster) {
        let eff = focus.effective_level(now_ms);
        if eff > 0 {
            return eff.min(max_level);
        }
    }

    if let Some(buffs) = world.get::<ActiveBuffs>(caster)
        && buffs.buffs.iter().any(|b| b.buff_id == Some(0x0486))
    {
        return 1.min(max_level);
    }

    0
}

/// 查詢施法者的 Spellweaving 技能值（`0.0..=120.0`）
pub fn query_spellweaving_skill(world: &World, caster: Entity) -> f32 {
    world
        .get::<SkillSet>(caster)
        .and_then(|skills| skills.get_skill(SkillId::Spellweaving))
        .map(|skill| skill.value.max(0.0))
        .unwrap_or(0.0)
}

/// 依施法者周圍半徑內存活的施法者／玩家人數計算 `Arcane Circle` 產生的 Focus 等級（`1..=max_focus_level`）。
///
/// `[待確認規格]`：目前以同地圖 `focus_circle_radius_tiles` 格內存活具 `Player` 或 `SkillSet` 之實體數量分級：
/// 1～2 人為 1 級，3～4 人為 2 級，依此類推，上限為 `config.max_focus_level`。
pub fn compute_arcane_circle_focus_level(
    world: &mut World,
    caster: Entity,
    config: &SpellweavingConfig,
) -> u8 {
    let Some(caster_tf) = world.get::<Transform>(caster).cloned() else {
        return 1.min(config.max_focus_level);
    };

    let radius = f32::from(config.focus_circle_radius_tiles);
    let mut count: u16 = 0;

    let mut query = world.query::<(
        Entity,
        &Transform,
        &CombatStats,
        Option<&Player>,
        Option<&SkillSet>,
    )>();
    for (ent, tf, stats, player, skill_set) in query.iter(world) {
        if !stats.is_alive() || tf.map_id != caster_tf.map_id {
            continue;
        }
        let is_weaver = ent == caster
            || player.is_some()
            || skill_set.is_some_and(|s| s.get_skill(SkillId::Spellweaving).is_some());
        if !is_weaver {
            continue;
        }
        let dx = (tf.position.x - caster_tf.position.x).abs();
        let dy = (tf.position.y - caster_tf.position.y).abs();
        if dx.max(dy) <= radius {
            count = count.saturating_add(1);
        }
    }

    let raw_level = count.max(1).div_ceil(2) as u8;
    raw_level.clamp(1, config.max_focus_level.max(1))
}

/// 依 Arcane Focus 等級與 Spellweaving 技能值縮放數值（治療、傷害、護盾吸收量）。
///
/// `[待確認規格]`：`scaled = base * (100 + focus_level * focus_bonus_pct + skill * skill_bonus_at_100 / 100) / 100`
pub fn scale_spellweaving_amount(
    base: u16,
    focus_level: u8,
    skill_value: f32,
    config: &SpellweavingConfig,
) -> u16 {
    if base == 0 {
        return 0;
    }
    let focus_pct = f32::from(focus_level) * f32::from(config.focus_effect_bonus_per_level_pct);
    let skill_pct =
        (skill_value.clamp(0.0, 120.0) / 100.0) * f32::from(config.skill_effect_bonus_at_100_pct);
    let multiplier = (100.0 + focus_pct + skill_pct) / 100.0;
    let scaled = (f32::from(base) * multiplier).round();
    scaled.clamp(1.0, f32::from(u16::MAX)) as u16
}

/// 依 Arcane Focus 等級與 Spellweaving 技能值縮放持續時間（秒）。
///
/// `[待確認規格]`：`scaled_secs = base_secs + focus_level * focus_duration_bonus_per_level_secs + (skill / 100) * 10.0`
pub fn scale_spellweaving_duration(
    base_secs: f32,
    focus_level: u8,
    skill_value: f32,
    config: &SpellweavingConfig,
) -> f32 {
    if base_secs <= 0.0 {
        return 0.0;
    }
    let focus_bonus = f32::from(focus_level) * config.focus_duration_bonus_per_level_secs;
    let skill_bonus = (skill_value.clamp(0.0, 120.0) / 100.0) * 10.0;
    (base_secs + focus_bonus + skill_bonus).max(1.0)
}

/// 計算 `Word of Death` 斬殺傷害（目標血量低於閾值時套用斬殺倍率，`[待確認規格]`）
pub fn compute_word_of_death_damage(
    base_damage: u16,
    focus_level: u8,
    skill_value: f32,
    target_hp: u16,
    target_max_hp: u16,
    config: &SpellweavingConfig,
) -> u16 {
    let scaled = scale_spellweaving_amount(base_damage, focus_level, skill_value, config);
    if target_max_hp == 0 {
        return scaled;
    }
    let hp_pct = (u32::from(target_hp) * 100) / u32::from(target_max_hp);
    if hp_pct <= u32::from(config.word_of_death_execute_threshold_pct) {
        let boosted = (f32::from(scaled) * config.word_of_death_execute_multiplier).round();
        boosted.clamp(1.0, f32::from(u16::MAX)) as u16
    } else {
        scaled
    }
}

/// 透過目標身上的 [`SpellweavingShield`] 吸收或減免即將承受的傷害。
///
/// 回傳 `(剩餘實際傷害, 護盾抵銷量)`；若護盾耗盡或過期會自動自實體移除。
pub fn absorb_spellweaving_shield_damage(
    world: &mut World,
    target: Entity,
    incoming_damage: u16,
) -> (u16, u16) {
    let now_ms = current_unix_ms();
    let Some(mut shield) = world.get_mut::<SpellweavingShield>(target) else {
        return (incoming_damage, 0);
    };

    let (final_damage, absorbed) = shield.mitigate_damage(incoming_damage, now_ms);
    let depleted = shield.is_depleted(now_ms);
    if depleted {
        world.entity_mut(target).remove::<SpellweavingShield>();
    }
    (final_damage, absorbed)
}

/// 若目標擁有未過期的 [`GiftOfLifeWard`] 且生命歸零，嘗試觸發自動復活並消耗該保護。
///
/// 回傳是否成功觸發自動復活。
pub fn try_trigger_gift_of_life(world: &mut World, target: Entity) -> bool {
    let now_ms = current_unix_ms();
    let Some(ward) = world.get::<GiftOfLifeWard>(target).copied() else {
        return false;
    };
    if ward.is_expired(now_ms) {
        world.entity_mut(target).remove::<GiftOfLifeWard>();
        return false;
    }

    let should_trigger = world
        .get::<CombatStats>(target)
        .is_some_and(|stats| !stats.is_alive());
    if !should_trigger {
        return false;
    }

    if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
        stats.hit_points = ward.heal_amount.clamp(1, stats.max_hit_points.max(1));
    }
    world.entity_mut(target).remove::<GiftOfLifeWard>();
    true
}

/// 定期清理過期的織法狀態組件（[`ArcaneFocus`]、[`SpellweavingShield`]、[`GiftOfLifeWard`]）
pub fn spellweaving_cleanup_system(world: &mut World) {
    let now_ms = current_unix_ms();

    let expired_focus: Vec<Entity> = world
        .query::<(Entity, &ArcaneFocus)>()
        .iter(world)
        .filter(|(_, focus)| focus.is_expired(now_ms))
        .map(|(e, _)| e)
        .collect();
    for entity in expired_focus {
        world.entity_mut(entity).remove::<ArcaneFocus>();
    }

    let expired_shields: Vec<Entity> = world
        .query::<(Entity, &SpellweavingShield)>()
        .iter(world)
        .filter(|(_, shield)| shield.is_depleted(now_ms))
        .map(|(e, _)| e)
        .collect();
    for entity in expired_shields {
        world.entity_mut(entity).remove::<SpellweavingShield>();
    }

    let expired_wards: Vec<Entity> = world
        .query::<(Entity, &GiftOfLifeWard)>()
        .iter(world)
        .filter(|(_, ward)| ward.is_expired(now_ms))
        .map(|(e, _)| e)
        .collect();
    for entity in expired_wards {
        world.entity_mut(entity).remove::<GiftOfLifeWard>();
    }
}
