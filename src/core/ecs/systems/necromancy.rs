//! 死靈法術（Necromancy）體系專屬狀態、變身與結算邏輯（`T-03-17`）
//!
//! 職責：
//! 1. 定義死靈變身型態（[`NecroFormKind`] / [`ActiveNecroForm`]）與互斥／解除規則，
//!    處理外觀 `body_mod` 與屬性修正之套用及還原。
//! 2. 提供死靈法術可設定參數資源 [`NecromancyConfig`]（業力變動、施法業力限制、
//!    變身外觀與屬性差量 `[待確認規格]`）。
//! 3. 串接 `T-02-10` 業力增減與施法限制，以及死靈召喚物生成（含跟隨者槽位檢查）。

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bevy_ecs::prelude::*;
use tracing::{debug, warn};

use crate::core::ecs::components::{
    KARMA_MAX, KARMA_MIN, Mobile, Player, SummonComponent, Tag, Transform,
};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_effects::EffectType;
use crate::core::ecs::systems::followers::try_register_follower;
use crate::core::ecs::systems::skill::{ActiveBuff, ActiveBuffs, BuffStat};
use crate::core::network_bridge::SessionLink;

/// 死靈法術 ID 常數對照（對應 `data/spells_registry.toml` ID `101..=117`）
pub mod spell_ids {
    pub const ANIMATE_DEAD: u16 = 101;
    pub const PAIN_SPIKE: u16 = 102;
    pub const HORRIFIC_BEAST: u16 = 103;
    pub const LICH_FORM: u16 = 104;
    pub const VAMPIRIC_EMBRACE: u16 = 105;
    pub const WRAITH_FORM: u16 = 106;
    pub const MIND_ROT: u16 = 107;
    pub const POISON_STRIKE: u16 = 108;
    pub const STRANGLE: u16 = 109;
    pub const SUMMON_FAMILIAR: u16 = 110;
    pub const VENGEFUL_SPIRIT: u16 = 111;
    pub const WITHER: u16 = 112;
    pub const BLOOD_OATH: u16 = 113;
    pub const EXORCISM: u16 = 114;
    pub const CORPSE_SKIN: u16 = 115;
    pub const CURSE_WEAPON: u16 = 116;
    pub const EVIL_OMEN: u16 = 117;
}

/// 死靈變身型態列舉（互斥變身）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NecroFormKind {
    HorrificBeast,
    LichForm,
    VampiricEmbrace,
    WraithForm,
}

/// 單一死靈變身的規格參數（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NecroFormSpec {
    pub body_id: u16,
    pub buff_icon: u16,
    pub duration_secs: u64,
    pub physical_resist_delta: i16,
    pub fire_resist_delta: i16,
    pub cold_resist_delta: i16,
    pub energy_resist_delta: i16,
    pub damage_bonus_delta: i16,
    pub max_mana_delta: i16,
    /// 吸血轉換比例（萬分比 `bps`，`2000` = 20%；`[待確認規格]`）
    pub life_leech_bps: u16,
    /// 吸魔轉換比例（萬分比 `bps`，`1500` = 15%；`[待確認規格]`）
    pub mana_leech_bps: u16,
}

impl NecroFormKind {
    /// 取得預設變身外觀與屬性修正規格（`[待確認規格]`）
    pub fn default_spec(self) -> NecroFormSpec {
        match self {
            Self::HorrificBeast => NecroFormSpec {
                body_id: 0x00D6,
                buff_icon: 0x046E,
                duration_secs: 1800,
                physical_resist_delta: 5,
                fire_resist_delta: 0,
                cold_resist_delta: 0,
                energy_resist_delta: 0,
                damage_bonus_delta: 25,
                max_mana_delta: 0,
                life_leech_bps: 0,
                mana_leech_bps: 0,
            },
            Self::LichForm => NecroFormSpec {
                body_id: 0x0190,
                buff_icon: 0x0470,
                duration_secs: 1800,
                physical_resist_delta: 10,
                fire_resist_delta: -10,
                cold_resist_delta: 10,
                energy_resist_delta: 0,
                damage_bonus_delta: 0,
                max_mana_delta: 0,
                life_leech_bps: 0,
                mana_leech_bps: 0,
            },
            Self::VampiricEmbrace => NecroFormSpec {
                body_id: 0x0191,
                buff_icon: 0x0472,
                duration_secs: 1800,
                physical_resist_delta: 0,
                fire_resist_delta: -25,
                cold_resist_delta: 0,
                energy_resist_delta: 0,
                damage_bonus_delta: 0,
                max_mana_delta: 5,
                life_leech_bps: 2000,
                mana_leech_bps: 0,
            },
            Self::WraithForm => NecroFormSpec {
                body_id: 0x00D7,
                buff_icon: 0x0471,
                duration_secs: 1800,
                physical_resist_delta: 15,
                fire_resist_delta: -5,
                cold_resist_delta: 10,
                energy_resist_delta: -5,
                damage_bonus_delta: 0,
                max_mana_delta: 0,
                life_leech_bps: 0,
                mana_leech_bps: 1500,
            },
        }
    }
}

/// 掛載於實體身上的當前死靈變身狀態組件（記錄已套用之差量以便精準還原）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveNecroForm {
    pub kind: NecroFormKind,
    pub body_id: u16,
    pub buff_icon: u16,
    pub physical_resist_delta: i16,
    pub fire_resist_delta: i16,
    pub cold_resist_delta: i16,
    pub energy_resist_delta: i16,
    pub damage_bonus_delta: i16,
    pub max_mana_delta: i16,
    pub life_leech_bps: u16,
    pub mana_leech_bps: u16,
}

/// 死靈法術體系可設定參數資源（`[待確認規格]`）
#[derive(Resource, Debug, Clone)]
pub struct NecromancyConfig {
    /// 是否啟用施法業力限制（`[待確認規格]`：預設 `false` 保留擴充點，啟用後檢查 `max_karma_for_evil_spells`）
    pub enforce_karma_restrictions: bool,
    /// 允許施放邪惡死靈法術之業力上限（`[待確認規格]`：預設 `0`，即 Karma <= 0）
    pub max_karma_for_evil_spells: i32,
    /// 預設每次施放死靈法術的業力變化量（`[待確認規格]`：負值代表降低業力）
    pub default_karma_delta: i32,
    /// 個別法術覆寫之業力變化量（`[待確認規格]`）
    pub spell_karma_deltas: HashMap<u16, i32>,
    /// 變身型態規格覆寫表（`[待確認規格]`）
    pub form_specs: HashMap<NecroFormKind, NecroFormSpec>,
}

impl Default for NecromancyConfig {
    fn default() -> Self {
        let mut spell_karma_deltas = HashMap::new();
        spell_karma_deltas.insert(spell_ids::ANIMATE_DEAD, -40);
        spell_karma_deltas.insert(spell_ids::PAIN_SPIKE, -20);
        spell_karma_deltas.insert(spell_ids::HORRIFIC_BEAST, -30);
        spell_karma_deltas.insert(spell_ids::LICH_FORM, -50);
        spell_karma_deltas.insert(spell_ids::VAMPIRIC_EMBRACE, -50);
        spell_karma_deltas.insert(spell_ids::WRAITH_FORM, -40);
        spell_karma_deltas.insert(spell_ids::MIND_ROT, -25);
        spell_karma_deltas.insert(spell_ids::POISON_STRIKE, -30);
        spell_karma_deltas.insert(spell_ids::STRANGLE, -35);
        spell_karma_deltas.insert(spell_ids::SUMMON_FAMILIAR, -25);
        spell_karma_deltas.insert(spell_ids::VENGEFUL_SPIRIT, -60);
        spell_karma_deltas.insert(spell_ids::WITHER, -45);
        spell_karma_deltas.insert(spell_ids::BLOOD_OATH, -30);
        spell_karma_deltas.insert(spell_ids::EXORCISM, 0);
        spell_karma_deltas.insert(spell_ids::CORPSE_SKIN, -35);
        spell_karma_deltas.insert(spell_ids::CURSE_WEAPON, -25);
        spell_karma_deltas.insert(spell_ids::EVIL_OMEN, -40);

        let mut form_specs = HashMap::new();
        for kind in [
            NecroFormKind::HorrificBeast,
            NecroFormKind::LichForm,
            NecroFormKind::VampiricEmbrace,
            NecroFormKind::WraithForm,
        ] {
            form_specs.insert(kind, kind.default_spec());
        }

        Self {
            enforce_karma_restrictions: false,
            max_karma_for_evil_spells: 0,
            default_karma_delta: -20,
            spell_karma_deltas,
            form_specs,
        }
    }
}

impl NecromancyConfig {
    /// 取得指定死靈法術之業力變化量
    pub fn karma_delta_for_spell(&self, spell_id: u16) -> i32 {
        self.spell_karma_deltas
            .get(&spell_id)
            .copied()
            .unwrap_or(self.default_karma_delta)
    }

    /// 取得指定變身型態之規格
    pub fn form_spec(&self, kind: NecroFormKind) -> NecroFormSpec {
        self.form_specs
            .get(&kind)
            .copied()
            .unwrap_or_else(|| kind.default_spec())
    }
}

/// 判斷 `spell_id` 是否屬於 Necromancy 體系（ID `101..=117`）
pub fn is_necromancy_spell(spell_id: u16) -> bool {
    (spell_ids::ANIMATE_DEAD..=spell_ids::EVIL_OMEN).contains(&spell_id)
}

/// 檢查施法者是否符合死靈法術業力限制（`T-02-10` 串接，`[待確認規格]`）
///
/// 回傳 `Ok(())` 表示通過；若不符則回傳 `Err((current_karma, required_max_karma))`。
pub fn check_necromancy_karma_restriction(
    world: &World,
    caster: Entity,
    spell_id: u16,
) -> Result<(), (i32, i32)> {
    let Some(cfg) = world.get_resource::<NecromancyConfig>() else {
        return Ok(());
    };
    if !cfg.enforce_karma_restrictions || !is_necromancy_spell(spell_id) {
        return Ok(());
    }
    // Exorcism 不受邪惡業力上限限制
    if spell_id == spell_ids::EXORCISM {
        return Ok(());
    }
    let Some(player) = world.get::<Player>(caster) else {
        return Ok(());
    };
    let current = player.karma();
    if current > cfg.max_karma_for_evil_spells {
        return Err((current, cfg.max_karma_for_evil_spells));
    }
    Ok(())
}

/// 結算施放死靈法術後的業力增減（`T-02-10` 串接，`[待確認規格]`）
pub fn apply_necromancy_karma_settlement(world: &mut World, caster: Entity, spell_id: u16) -> i32 {
    if !is_necromancy_spell(spell_id) {
        return 0;
    }
    let delta = world
        .get_resource::<NecromancyConfig>()
        .map(|cfg| cfg.karma_delta_for_spell(spell_id))
        .unwrap_or_else(|| NecromancyConfig::default().karma_delta_for_spell(spell_id));
    if delta == 0 {
        return 0;
    }
    let Some(mut player) = world.get_mut::<Player>(caster) else {
        return 0;
    };
    let old_karma = player.karma();
    let target_karma = (i64::from(old_karma) + i64::from(delta))
        .clamp(i64::from(KARMA_MIN), i64::from(KARMA_MAX)) as i32;
    let new_karma = player.set_karma(target_karma);
    new_karma - old_karma
}

fn apply_signed_u16_delta(base: u16, delta: i16) -> u16 {
    let next = i32::from(base) + i32::from(delta);
    next.clamp(0, i32::from(u16::MAX)) as u16
}

fn apply_form_stat_deltas(stats: &mut CombatStats, form: &ActiveNecroForm, sign: i16) {
    stats.physical_resistance =
        apply_signed_u16_delta(stats.physical_resistance, form.physical_resist_delta * sign);
    stats.fire_resistance =
        apply_signed_u16_delta(stats.fire_resistance, form.fire_resist_delta * sign);
    stats.cold_resistance =
        apply_signed_u16_delta(stats.cold_resistance, form.cold_resist_delta * sign);
    stats.energy_resistance =
        apply_signed_u16_delta(stats.energy_resistance, form.energy_resist_delta * sign);
    stats.damage_bonus = stats
        .damage_bonus
        .saturating_add(form.damage_bonus_delta.saturating_mul(sign));
    stats.max_mana = apply_signed_u16_delta(stats.max_mana, form.max_mana_delta * sign);
    if stats.mana > stats.max_mana {
        stats.mana = stats.max_mana;
    }
}

/// 解除實體目前的死靈變身，還原 `body_mod`、屬性差量與圖示 Buff。
pub fn clear_necro_form(world: &mut World, target: Entity) -> bool {
    let Some(active) = world.entity_mut(target).take::<ActiveNecroForm>() else {
        return false;
    };
    if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
        apply_form_stat_deltas(&mut stats, &active, -1);
    }
    if let Some(mut mobile) = world.get_mut::<Mobile>(target)
        && mobile.body_mod == Some(active.body_id)
    {
        mobile.body_mod = None;
    }
    if let Some(mut buffs) = world.get_mut::<ActiveBuffs>(target) {
        buffs.buffs.retain(|b| b.buff_id != Some(active.buff_icon));
    }
    debug!(
        "💀 已解除實體 {:?} 的死靈變身 {:?}（body=0x{:04X}）",
        target, active.kind, active.body_id
    );
    true
}

/// 切換或互斥替換實體的死靈變身型態：
/// - 若已處於相同型態，則切換取消並回傳 `false`。
/// - 若處於其他型態，先解除舊型態再套用新型態並回傳 `true`。
pub fn toggle_or_switch_necro_form(world: &mut World, target: Entity, kind: NecroFormKind) -> bool {
    if let Some(existing) = world.get::<ActiveNecroForm>(target).copied() {
        if existing.kind == kind {
            clear_necro_form(world, target);
            return false;
        }
        clear_necro_form(world, target);
    }

    let spec = world
        .get_resource::<NecromancyConfig>()
        .map(|cfg| cfg.form_spec(kind))
        .unwrap_or_else(|| kind.default_spec());

    let active = ActiveNecroForm {
        kind,
        body_id: spec.body_id,
        buff_icon: spec.buff_icon,
        physical_resist_delta: spec.physical_resist_delta,
        fire_resist_delta: spec.fire_resist_delta,
        cold_resist_delta: spec.cold_resist_delta,
        energy_resist_delta: spec.energy_resist_delta,
        damage_bonus_delta: spec.damage_bonus_delta,
        max_mana_delta: spec.max_mana_delta,
        life_leech_bps: spec.life_leech_bps,
        mana_leech_bps: spec.mana_leech_bps,
    };

    if let Some(mut stats) = world.get_mut::<CombatStats>(target) {
        apply_form_stat_deltas(&mut stats, &active, 1);
    }
    if let Some(mut mobile) = world.get_mut::<Mobile>(target) {
        mobile.body_mod = Some(spec.body_id);
    }
    if let Some(mut buffs) = world.get_mut::<ActiveBuffs>(target) {
        buffs.add_buff(ActiveBuff {
            stat: BuffStat::Strength,
            amount: 0,
            expires_at: Instant::now() + Duration::from_secs(spec.duration_secs),
            source: Some(target),
            buff_id: Some(spec.buff_icon),
        });
    }
    world.entity_mut(target).insert(active);
    debug!(
        "💀 已套用死靈變身 {:?} 至實體 {:?}（body=0x{:04X}）",
        kind, target, spec.body_id
    );
    true
}

/// 在世界中生成死靈召喚物並受隨從槽位限制（`[待確認規格]`）
///
/// 若 `requires_corpse` 為 `true`，目標實體需帶有 `"corpse"` 標籤且會於成功後轉標為 `"animated"`。
pub fn summon_undead_in_world(
    world: &mut World,
    caster: Entity,
    target: Entity,
    template_name: &'static str,
    control_slots: u8,
    duration_secs: u32,
    requires_corpse: bool,
) -> Option<Entity> {
    if requires_corpse {
        let is_corpse = world
            .get::<Tag>(target)
            .is_some_and(|tag| tag.0 == "corpse");
        if !is_corpse {
            warn!("💀 Animate Dead 目標 {:?} 非有效屍體，召喚略過", target);
            return None;
        }
    }

    let has_capacity = world
        .get::<Player>(caster)
        .is_some_and(|p| p.has_follower_capacity(control_slots));
    if !has_capacity {
        warn!(
            "💀 施法者 {:?} 跟隨者槽位不足，召喚 {} 失敗",
            caster, template_name
        );
        return None;
    }

    let spawn_tf = world
        .get::<Transform>(if requires_corpse { target } else { caster })
        .cloned()
        .unwrap_or_default();

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let expire_at = Some(now_ms.saturating_add(i64::from(duration_secs) * 1000));

    let summon_entity = world
        .spawn((
            Mobile::default(),
            CombatStats {
                hit_points: 80,
                max_hit_points: 80,
                mana: 40,
                max_mana: 40,
                ..Default::default()
            },
            spawn_tf,
            Tag::new(template_name),
        ))
        .id();

    let has_mapped_owner = world.get::<SessionLink>(caster).copied().filter(|link| {
        world
            .get_resource::<crate::core::entity_mapping::EntityMappingManager>()
            .and_then(|mgr| mgr.get_entity(link.player_serial))
            .is_some()
    });

    let registered = if let Some(link) = has_mapped_owner {
        try_register_follower(
            world,
            summon_entity,
            link.player_serial,
            control_slots,
            expire_at,
            true,
        )
        .is_ok()
    } else if let Some(mut player) = world.get_mut::<Player>(caster) {
        if player.acquire_follower_slots(control_slots) {
            world.entity_mut(summon_entity).insert(SummonComponent::new(
                caster.to_bits() as u32,
                control_slots,
                expire_at,
                true,
            ));
            true
        } else {
            false
        }
    } else {
        false
    };

    if !registered {
        world.entity_mut(summon_entity).despawn();
        return None;
    }

    if requires_corpse && let Some(mut tag) = world.get_mut::<Tag>(target) {
        tag.0 = "animated".to_string();
    }

    debug!(
        "💀 已生成死靈召喚物 {:?}（模板 {}，槽位 {}，主人 {:?}）",
        summon_entity, template_name, control_slots, caster
    );
    Some(summon_entity)
}

/// 檢查負面狀態類型是否屬於死靈詛咒／腐化類（供驅散與疊加邏輯共用）
pub fn is_necro_curse_effect(effect_type: EffectType) -> bool {
    matches!(effect_type, EffectType::Curse | EffectType::Corruption)
}
