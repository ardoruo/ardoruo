use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::core::ecs::events::{DamageType, SkillUsedEvent};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::inventory::Equipment;
use crate::core::ecs::systems::item::{ArmorStats, ArmorType};
use crate::core::ecs::systems::skill::implementations::magic_skills::MeditationSkill;
use bevy_time::Time;

pub mod animal_taming;
pub mod bard;
pub mod detecting_hidden;
pub mod fishing;
pub mod healing;
pub mod hiding_stealth;
pub mod implementations;
pub mod lockpicking;
pub mod lumberjacking;
pub mod skill_executor;
pub mod skill_learning;
pub mod stealing;
pub mod use_skill_dispatch;

#[cfg(test)]
mod bard_tests;
#[cfg(test)]
mod healing_spirit_tests;
#[cfg(test)]
mod lockpicking_tests;
#[cfg(test)]
mod lore_tests;
#[cfg(test)]
mod stealth_tracking_tests;
#[cfg(test)]
mod taming_tests;

/// ClassicUO 7.0.102.3 標準技能總數（0..=57）與專案追加技能（58..=59）
/// `[待確認規格]` Masonry(58) / Glassblowing(59) 為專案尾部追加索引（真 UO 參考索引：Glassblowing=8 / Masonry=31，與本專案 0..57 順序不同）
pub const UO_STANDARD_SKILL_COUNT: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillId {
    Alchemy,
    Anatomy,
    AnimalLore,
    ItemIdentification,
    ArmsLore,
    Parrying,
    Begging,
    Blacksmithy,
    BowcraftFletching,
    Peacemaking,
    Camping,
    Carpentry,
    Cartography,
    Cooking,
    DetectingHidden,
    Discordance,
    EvaluatingIntelligence,
    Healing,
    Fishing,
    ForensicEvaluation,
    Herding,
    Hiding,
    Provocation,
    Inscription,
    Lockpicking,
    Magery,
    ResistingSpells,
    Tactics,
    Snooping,
    Musicianship,
    Poisoning,
    Archery,
    SpiritSpeak,
    Stealing,
    Tailoring,
    AnimalTaming,
    TasteIdentification,
    Tinkering,
    Tracking,
    Veterinary,
    Swordsmanship,
    MaceFighting,
    Fencing,
    Wrestling,
    Lumberjacking,
    Mining,
    Meditation,
    Stealth,
    RemoveTrap,
    Necromancy,
    Focus,
    Chivalry,
    Bushido,
    Ninjitsu,
    Spellweaving,
    Mysticism,
    Imbuing,
    Throwing,
    Masonry,
    Glassblowing,
    Custom(u16),
}

impl SkillId {
    /// 向後相容別名：舊版命名 `Blacksmithing` 對應標準 `Blacksmithy`（ID 7）
    #[allow(non_upper_case_globals)]
    pub const Blacksmithing: Self = Self::Blacksmithy;

    /// 取得 ClassicUO 技能索引值
    pub const fn as_u16(self) -> u16 {
        skill_id_to_u16(self)
    }

    /// 取得技能標準英文名稱
    pub fn name(self) -> &'static str {
        match self {
            Self::Custom(_) => "Custom",
            _ => uo_skill_name(self.as_u16()),
        }
    }

    /// 依英文名稱或代號查找標準 `SkillId`（大小寫不敏感）
    pub fn from_name(name: &str) -> Option<Self> {
        skill_id_from_name(name)
    }
}

/// ClassicUO 7.0.102.3 標準技能 ID 陣列（索引 0..=59；其中 58 Masonry / 59 Glassblowing 為專案追加索引 [待確認規格]）
pub const ALL_SKILL_IDS: [SkillId; UO_STANDARD_SKILL_COUNT] = [
    SkillId::Alchemy,
    SkillId::Anatomy,
    SkillId::AnimalLore,
    SkillId::ItemIdentification,
    SkillId::ArmsLore,
    SkillId::Parrying,
    SkillId::Begging,
    SkillId::Blacksmithy,
    SkillId::BowcraftFletching,
    SkillId::Peacemaking,
    SkillId::Camping,
    SkillId::Carpentry,
    SkillId::Cartography,
    SkillId::Cooking,
    SkillId::DetectingHidden,
    SkillId::Discordance,
    SkillId::EvaluatingIntelligence,
    SkillId::Healing,
    SkillId::Fishing,
    SkillId::ForensicEvaluation,
    SkillId::Herding,
    SkillId::Hiding,
    SkillId::Provocation,
    SkillId::Inscription,
    SkillId::Lockpicking,
    SkillId::Magery,
    SkillId::ResistingSpells,
    SkillId::Tactics,
    SkillId::Snooping,
    SkillId::Musicianship,
    SkillId::Poisoning,
    SkillId::Archery,
    SkillId::SpiritSpeak,
    SkillId::Stealing,
    SkillId::Tailoring,
    SkillId::AnimalTaming,
    SkillId::TasteIdentification,
    SkillId::Tinkering,
    SkillId::Tracking,
    SkillId::Veterinary,
    SkillId::Swordsmanship,
    SkillId::MaceFighting,
    SkillId::Fencing,
    SkillId::Wrestling,
    SkillId::Lumberjacking,
    SkillId::Mining,
    SkillId::Meditation,
    SkillId::Stealth,
    SkillId::RemoveTrap,
    SkillId::Necromancy,
    SkillId::Focus,
    SkillId::Chivalry,
    SkillId::Bushido,
    SkillId::Ninjitsu,
    SkillId::Spellweaving,
    SkillId::Mysticism,
    SkillId::Imbuing,
    SkillId::Throwing,
    SkillId::Masonry,
    SkillId::Glassblowing,
];

/// ClassicUO 7.0.102.3 標準技能英文名稱查詢表（索引 0..=59；其中 58 Masonry / 59 Glassblowing 為專案追加索引 [待確認規格]）
pub const UO_SKILL_NAMES: [&str; UO_STANDARD_SKILL_COUNT] = [
    "Alchemy",
    "Anatomy",
    "Animal Lore",
    "Item Identification",
    "Arms Lore",
    "Parrying",
    "Begging",
    "Blacksmithy",
    "Bowcraft/Fletching",
    "Peacemaking",
    "Camping",
    "Carpentry",
    "Cartography",
    "Cooking",
    "Detecting Hidden",
    "Discordance",
    "Evaluating Intelligence",
    "Healing",
    "Fishing",
    "Forensic Evaluation",
    "Herding",
    "Hiding",
    "Provocation",
    "Inscription",
    "Lockpicking",
    "Magery",
    "Resisting Spells",
    "Tactics",
    "Snooping",
    "Musicianship",
    "Poisoning",
    "Archery",
    "Spirit Speak",
    "Stealing",
    "Tailoring",
    "Animal Taming",
    "Taste Identification",
    "Tinkering",
    "Tracking",
    "Veterinary",
    "Swordsmanship",
    "Mace Fighting",
    "Fencing",
    "Wrestling",
    "Lumberjacking",
    "Mining",
    "Meditation",
    "Stealth",
    "Remove Trap",
    "Necromancy",
    "Focus",
    "Chivalry",
    "Bushido",
    "Ninjitsu",
    "Spellweaving",
    "Mysticism",
    "Imbuing",
    "Throwing",
    "Masonry",
    "Glassblowing",
];

impl From<u16> for SkillId {
    fn from(id: u16) -> Self {
        ALL_SKILL_IDS
            .get(usize::from(id))
            .copied()
            .unwrap_or(SkillId::Custom(id))
    }
}

pub const fn skill_id_to_u16(id: SkillId) -> u16 {
    match id {
        SkillId::Alchemy => 0,
        SkillId::Anatomy => 1,
        SkillId::AnimalLore => 2,
        SkillId::ItemIdentification => 3,
        SkillId::ArmsLore => 4,
        SkillId::Parrying => 5,
        SkillId::Begging => 6,
        SkillId::Blacksmithy => 7,
        SkillId::BowcraftFletching => 8,
        SkillId::Peacemaking => 9,
        SkillId::Camping => 10,
        SkillId::Carpentry => 11,
        SkillId::Cartography => 12,
        SkillId::Cooking => 13,
        SkillId::DetectingHidden => 14,
        SkillId::Discordance => 15,
        SkillId::EvaluatingIntelligence => 16,
        SkillId::Healing => 17,
        SkillId::Fishing => 18,
        SkillId::ForensicEvaluation => 19,
        SkillId::Herding => 20,
        SkillId::Hiding => 21,
        SkillId::Provocation => 22,
        SkillId::Inscription => 23,
        SkillId::Lockpicking => 24,
        SkillId::Magery => 25,
        SkillId::ResistingSpells => 26,
        SkillId::Tactics => 27,
        SkillId::Snooping => 28,
        SkillId::Musicianship => 29,
        SkillId::Poisoning => 30,
        SkillId::Archery => 31,
        SkillId::SpiritSpeak => 32,
        SkillId::Stealing => 33,
        SkillId::Tailoring => 34,
        SkillId::AnimalTaming => 35,
        SkillId::TasteIdentification => 36,
        SkillId::Tinkering => 37,
        SkillId::Tracking => 38,
        SkillId::Veterinary => 39,
        SkillId::Swordsmanship => 40,
        SkillId::MaceFighting => 41,
        SkillId::Fencing => 42,
        SkillId::Wrestling => 43,
        SkillId::Lumberjacking => 44,
        SkillId::Mining => 45,
        SkillId::Meditation => 46,
        SkillId::Stealth => 47,
        SkillId::RemoveTrap => 48,
        SkillId::Necromancy => 49,
        SkillId::Focus => 50,
        SkillId::Chivalry => 51,
        SkillId::Bushido => 52,
        SkillId::Ninjitsu => 53,
        SkillId::Spellweaving => 54,
        SkillId::Mysticism => 55,
        SkillId::Imbuing => 56,
        SkillId::Throwing => 57,
        SkillId::Masonry => 58,
        SkillId::Glassblowing => 59,
        SkillId::Custom(id) => id,
    }
}

/// 依 UO 技能索引取得標準英文名稱
pub fn uo_skill_name(id: u16) -> &'static str {
    UO_SKILL_NAMES
        .get(usize::from(id))
        .copied()
        .unwrap_or("Unknown")
}

/// 依英文名稱或代號查找標準 `SkillId`（大小寫不敏感，支援空白、底線與斜線正規化）
pub fn skill_id_from_name(name: &str) -> Option<SkillId> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some((idx, _)) = UO_SKILL_NAMES
        .iter()
        .enumerate()
        .find(|(_, n)| n.eq_ignore_ascii_case(trimmed))
    {
        return ALL_SKILL_IDS.get(idx).copied();
    }

    let normalized: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();

    match normalized.as_str() {
        "blacksmithing" => return Some(SkillId::Blacksmithy),
        "bowcraft" | "fletching" => return Some(SkillId::BowcraftFletching),
        _ => {}
    }

    for (idx, std_name) in UO_SKILL_NAMES.iter().enumerate() {
        let mut std_chars = std_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase());
        let mut input_chars = normalized.chars();
        if std_chars.by_ref().eq(input_chars.by_ref()) {
            return ALL_SKILL_IDS.get(idx).copied();
        }
    }

    None
}

#[derive(Debug, Clone)]
pub struct Skill {
    pub id: SkillId,
    pub name: String,
    pub value: f32,
    pub cap: f32,
    pub lock_state: SkillLockState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillLockState {
    #[default]
    Up,
    Down,
    Locked,
}

impl Skill {
    pub fn new(id: SkillId, name: &str) -> Self {
        Self {
            id,
            name: name.to_string(),
            value: 0.0,
            cap: 100.0,
            lock_state: SkillLockState::Up,
        }
    }

    pub fn can_gain(&self) -> bool {
        self.lock_state == SkillLockState::Up && self.value < self.cap
    }

    pub fn gain(&mut self, amount: f32) -> bool {
        if !self.can_gain() {
            return false;
        }
        self.value = (self.value + amount).min(self.cap);
        true
    }

    pub fn lose(&mut self, amount: f32) {
        if self.lock_state == SkillLockState::Down {
            self.value = (self.value - amount).max(0.0);
        }
    }
}

#[derive(Component, Debug, Clone)]
pub struct SkillSet {
    pub skills: HashMap<SkillId, Skill>,
    pub total_cap: f32,
    pub max_total_cap: f32,
}

impl Default for SkillSet {
    fn default() -> Self {
        Self {
            skills: HashMap::new(),
            total_cap: 0.0,
            max_total_cap: 700.0,
        }
    }
}

impl SkillSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_skill(&mut self, skill: Skill) {
        self.skills.insert(skill.id, skill);
    }

    pub fn get_skill(&self, id: SkillId) -> Option<&Skill> {
        self.skills.get(&id)
    }

    pub fn get_skill_mut(&mut self, id: SkillId) -> Option<&mut Skill> {
        self.skills.get_mut(&id)
    }

    pub fn get_skill_value(&self, id: SkillId) -> f32 {
        self.skills.get(&id).map(|s| s.value).unwrap_or(0.0)
    }

    pub fn total_skill_points(&self) -> f32 {
        self.skills.values().map(|s| s.value).sum()
    }

    pub fn can_gain_skill(&self, id: SkillId, amount: f32) -> bool {
        if let Some(skill) = self.skills.get(&id) {
            if !skill.can_gain() {
                return false;
            }
            let new_total = self.total_skill_points() + amount;
            return new_total <= self.max_total_cap;
        }
        false
    }

    pub fn gain_skill(&mut self, id: SkillId, amount: f32) -> bool {
        if !self.can_gain_skill(id, amount) {
            return false;
        }

        if let Some(skill) = self.skills.get_mut(&id) {
            return skill.gain(amount);
        }
        false
    }
}

#[derive(Debug, Clone)]
pub struct ActiveSkill {
    pub id: SkillId,
    pub name: String,
    pub mana_cost: u16,
    pub stamina_cost: u16,
    pub cooldown: Duration,
    pub cast_time: Duration,
    pub range: f32,
    pub effect: SkillEffect,
}

#[derive(Debug, Clone)]
pub enum SkillEffect {
    Damage {
        base_damage: u16,
        damage_type: DamageType,
    },
    Heal {
        base_heal: u16,
    },
    Buff {
        stat: BuffStat,
        amount: i16,
        duration: Duration,
    },
    Debuff {
        stat: BuffStat,
        amount: i16,
        duration: Duration,
    },
    Summon {
        creature_id: u16,
    },
    Teleport {
        max_range: f32,
    },
    Custom {
        effect_id: u16,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuffStat {
    Strength,
    Dexterity,
    Intelligence,
    HitPoints,
    Mana,
    Stamina,
    PhysicalResistance,
    MagicalResistance,
    FireResistance,
    ColdResistance,
    PoisonResistance,
    EnergyResistance,
    Damage,
    DamageReflection,
    SwingSpeedIncrease,
    FasterCasting,
    FasterCastRecovery,
    Defense,
    Speed,
}

#[derive(Component, Debug, Clone, Default)]
pub struct SkillCooldowns {
    pub cooldowns: HashMap<SkillId, Instant>,
}

impl SkillCooldowns {
    pub fn is_on_cooldown(&self, id: SkillId, cooldown_duration: Duration) -> bool {
        if let Some(last_use) = self.cooldowns.get(&id) {
            return last_use.elapsed() < cooldown_duration;
        }
        false
    }

    pub fn start_cooldown(&mut self, id: SkillId) {
        self.cooldowns.insert(id, Instant::now());
    }

    pub fn remaining_cooldown(&self, id: SkillId, cooldown_duration: Duration) -> Duration {
        if let Some(last_use) = self.cooldowns.get(&id) {
            let elapsed = last_use.elapsed();
            if elapsed < cooldown_duration {
                return cooldown_duration - elapsed;
            }
        }
        Duration::ZERO
    }

    pub fn update_cooldowns(&mut self, _delta: Duration) {
        let now = Instant::now();
        self.cooldowns
            .retain(|_, last_use| now.duration_since(*last_use) < Duration::from_secs(300));
    }
}

#[derive(Component, Debug, Clone, Default)]
pub struct ActiveBuffs {
    pub buffs: Vec<ActiveBuff>,
    /// 上一輪 `update_buffs` 已套用到 `CombatStats` 的加成快照，
    /// 用於下一輪先還原再套用，避免重複累加並支援過期自動復原。
    pub applied: HashMap<BuffStat, i16>,
}

#[derive(Debug, Clone)]
pub struct ActiveBuff {
    pub stat: BuffStat,
    pub amount: i16,
    pub expires_at: Instant,
    pub source: Option<Entity>,
    /// 對應 `0xDF` 狀態圖示 ID；`None` 表示未綁定圖示（純屬性加成）
    pub buff_id: Option<u16>,
}

impl ActiveBuffs {
    pub fn add_buff(&mut self, buff: ActiveBuff) {
        self.buffs.push(buff);
    }

    pub fn remove_expired(&mut self) {
        let now = Instant::now();
        self.buffs.retain(|b| b.expires_at > now);
    }

    pub fn get_total_bonus(&self, stat: BuffStat) -> i16 {
        self.buffs
            .iter()
            .filter(|b| b.stat == stat)
            .map(|b| b.amount)
            .sum()
    }

    /// 將目前生效中的 Buff 總量以「差量」方式套用到 `CombatStats`：
    /// 先還原上一輪已套用的加成，再套用本輪總量，確保過期 Buff 自動復原。
    pub fn update_buffs(&mut self, _delta: Duration, stats: &mut CombatStats) {
        let now = Instant::now();
        let mut total_bonus: HashMap<BuffStat, i16> = HashMap::new();

        for buff in &self.buffs {
            if buff.expires_at > now {
                *total_bonus.entry(buff.stat).or_insert(0) += buff.amount;
            }
        }

        // 收集上一輪與本輪出現過的所有狀態，逐一套用差量（current - previous）
        let mut touched: std::collections::HashSet<BuffStat> =
            self.applied.keys().copied().collect();
        touched.extend(total_bonus.keys().copied());

        for stat in touched {
            let previous = self.applied.get(&stat).copied().unwrap_or(0);
            let current = total_bonus.get(&stat).copied().unwrap_or(0);
            let delta = current - previous;
            if delta != 0 {
                apply_stat_delta(stats, stat, delta);
            }
        }

        self.applied = total_bonus;
        self.remove_expired();
    }
}

/// 將差量套用到 u16 屬性（夾在 0..=u16::MAX 之間）
fn apply_u16_delta(current: u16, delta: i16) -> u16 {
    (current as i32 + delta as i32).clamp(0, u16::MAX as i32) as u16
}

/// 將差量套用到 i16 屬性（飽和運算）
fn apply_i16_delta(current: i16, delta: i16) -> i16 {
    current.saturating_add(delta)
}

/// 將單一狀態的加成差量寫入 `CombatStats` 對應欄位
fn apply_stat_delta(stats: &mut CombatStats, stat: BuffStat, delta: i16) {
    match stat {
        BuffStat::Strength => stats.strength = apply_u16_delta(stats.strength, delta),
        BuffStat::Dexterity => stats.dexterity = apply_u16_delta(stats.dexterity, delta),
        BuffStat::Intelligence => stats.intelligence = apply_u16_delta(stats.intelligence, delta),
        BuffStat::HitPoints => stats.hit_points = apply_u16_delta(stats.hit_points, delta),
        BuffStat::Mana => stats.mana = apply_u16_delta(stats.mana, delta),
        BuffStat::Stamina => stats.stamina = apply_u16_delta(stats.stamina, delta),
        BuffStat::PhysicalResistance => {
            stats.physical_resistance = apply_u16_delta(stats.physical_resistance, delta)
        }
        BuffStat::FireResistance => {
            stats.fire_resistance = apply_u16_delta(stats.fire_resistance, delta)
        }
        BuffStat::ColdResistance => {
            stats.cold_resistance = apply_u16_delta(stats.cold_resistance, delta)
        }
        BuffStat::PoisonResistance => {
            stats.poison_resistance = apply_u16_delta(stats.poison_resistance, delta)
        }
        BuffStat::EnergyResistance => {
            stats.energy_resistance = apply_u16_delta(stats.energy_resistance, delta)
        }
        BuffStat::Damage => stats.damage_bonus = apply_i16_delta(stats.damage_bonus, delta),
        BuffStat::DamageReflection => {
            stats.damage_reflection = apply_u16_delta(stats.damage_reflection, delta)
        }
        BuffStat::SwingSpeedIncrease => {
            stats.swing_speed_increase = apply_i16_delta(stats.swing_speed_increase, delta)
        }
        BuffStat::FasterCasting => {
            stats.faster_casting = apply_i16_delta(stats.faster_casting, delta)
        }
        BuffStat::FasterCastRecovery => {
            stats.faster_cast_recovery = apply_i16_delta(stats.faster_cast_recovery, delta)
        }
        // 防禦加成由戰鬥系統計算護甲時處理
        BuffStat::Defense => {}
        // 速度加成由移動系統處理
        BuffStat::Speed => {}
        // 魔法抗性由 `MagicResistance` 元件在魔法傷害系統中處理
        BuffStat::MagicalResistance => {}
    }
}

#[derive(Component, Debug, Clone)]
pub struct CastingSkill {
    pub skill_id: SkillId,
    pub target: Option<Entity>,
    pub started_at: Instant,
    pub cast_time: Duration,
}

impl CastingSkill {
    pub fn is_complete(&self) -> bool {
        self.started_at.elapsed() >= self.cast_time
    }

    pub fn progress(&self) -> f32 {
        let elapsed = self.started_at.elapsed().as_secs_f32();
        let total = self.cast_time.as_secs_f32();
        if total == 0.0 {
            return 1.0;
        }
        (elapsed / total).min(1.0)
    }
}

pub fn skill_gain_check_system(mut skill_users: Query<&mut SkillSet>) {
    for mut skill_set in skill_users.iter_mut() {
        let total = skill_set.total_skill_points();
        skill_set.total_cap = total;
    }
}

pub fn buff_expiration_system(mut buffed_entities: Query<&mut ActiveBuffs>) {
    for mut buffs in buffed_entities.iter_mut() {
        buffs.remove_expired();
    }
}

pub fn casting_completion_system(
    mut casters: Query<(Entity, &CastingSkill, &mut SkillCooldowns)>,
    mut commands: Commands,
) {
    for (entity, casting, mut cooldowns) in casters.iter_mut() {
        if casting.is_complete() {
            cooldowns.start_cooldown(casting.skill_id);
            commands.entity(entity).remove::<CastingSkill>();

            commands.trigger(SkillUsedEvent {
                caster: entity,
                skill_id: skill_id_to_u16(casting.skill_id),
                skill_name: format!("{:?}", casting.skill_id),
                target: casting.target,
                timestamp: Instant::now(),
            });
        }
    }
}

pub fn skill_cooldown_system(mut cooldowns: Query<&mut SkillCooldowns>, time: Res<Time>) {
    for mut cooldown in cooldowns.iter_mut() {
        cooldown.update_cooldowns(time.delta());
    }
}

pub fn skill_buff_system(
    mut buffed_entities: Query<(&mut ActiveBuffs, &mut CombatStats)>,
    time: Res<Time>,
) {
    for (mut buffs, mut stats) in buffed_entities.iter_mut() {
        buffs.update_buffs(time.delta(), &mut stats);
    }
}

#[derive(Resource, Default)]
pub struct SkillConfig {
    pub base_gain_chance: f32,
    pub gain_difficulty_modifier: f32,
    pub max_skill_cap: f32,
    pub max_total_cap: f32,
}

impl SkillConfig {
    pub fn new() -> Self {
        Self {
            base_gain_chance: 0.1,
            gain_difficulty_modifier: 1.0,
            max_skill_cap: 100.0,
            max_total_cap: 700.0,
        }
    }
}

pub struct SkillFactory;

impl SkillFactory {
    pub fn create_combat_skills() -> Vec<Skill> {
        vec![
            Skill::new(SkillId::Swordsmanship, "Swordsmanship"),
            Skill::new(SkillId::Archery, "Archery"),
            Skill::new(SkillId::Tactics, "Tactics"),
            Skill::new(SkillId::Anatomy, "Anatomy"),
            Skill::new(SkillId::Parrying, "Parrying"),
        ]
    }

    pub fn create_magic_skills() -> Vec<Skill> {
        vec![
            Skill::new(SkillId::Magery, "Magery"),
            Skill::new(SkillId::Meditation, "Meditation"),
            Skill::new(SkillId::Healing, "Healing"),
        ]
    }

    pub fn create_stealth_skills() -> Vec<Skill> {
        vec![
            Skill::new(SkillId::Stealth, "Stealth"),
            Skill::new(SkillId::Hiding, "Hiding"),
            Skill::new(SkillId::Tracking, "Tracking"),
        ]
    }

    pub fn create_crafting_skills() -> Vec<Skill> {
        vec![
            Skill::new(SkillId::Mining, "Mining"),
            Skill::new(SkillId::Lumberjacking, "Lumberjacking"),
            Skill::new(SkillId::Fishing, "Fishing"),
            Skill::new(SkillId::Blacksmithing, "Blacksmithing"),
            Skill::new(SkillId::Tailoring, "Tailoring"),
            Skill::new(SkillId::Alchemy, "Alchemy"),
            Skill::new(SkillId::Cooking, "Cooking"),
            Skill::new(SkillId::Tinkering, "Tinkering"),
            Skill::new(SkillId::Carpentry, "Carpentry"),
        ]
    }

    pub fn create_all_skills() -> SkillSet {
        let mut skill_set = SkillSet::new();

        for skill in Self::create_combat_skills() {
            skill_set.add_skill(skill);
        }
        for skill in Self::create_magic_skills() {
            skill_set.add_skill(skill);
        }
        for skill in Self::create_stealth_skills() {
            skill_set.add_skill(skill);
        }
        for skill in Self::create_crafting_skills() {
            skill_set.add_skill(skill);
        }

        skill_set
    }
}

/// 冥想狀態元件（記錄主動冥想開關與重甲阻礙回饋）
#[derive(Component, Debug, Clone, Default)]
pub struct MeditationState {
    pub active: bool,
    pub blocked_by_armor: bool,
    pub last_feedback: Option<String>,
}

/// 主動切換冥想的執行結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeditationOutcome {
    Started { regen_bonus: u16 },
    Stopped,
    BlockedByHeavyArmor { message: String },
}

/// 判斷護甲類型是否屬於阻礙冥想的鐵甲／重甲（Chain / Plate）
pub fn is_heavy_armor_type(armor_type: ArmorType) -> bool {
    matches!(armor_type, ArmorType::Chain | ArmorType::Plate)
}

/// 檢查實體裝備槽中是否穿戴任何鐵甲或重甲
pub fn has_heavy_armor_equipped(
    equipment: Option<&Equipment>,
    armor_query: &Query<&ArmorStats>,
) -> bool {
    let Some(equip) = equipment else {
        return false;
    };
    equip.equipped_items().any(|(_, &item_entity)| {
        armor_query
            .get(item_entity)
            .is_ok_and(|armor| is_heavy_armor_type(armor.armor_type))
    })
}

/// 計算 Focus（50）被動每次回復的法力點數
pub fn calculate_focus_mana_regen(focus_value: f32) -> u16 {
    if focus_value <= 0.0 {
        return 0;
    }
    (focus_value / 20.0).floor().clamp(0.0, 10.0) as u16
}

/// 計算 Focus（50）被動每次回復的耐力點數
pub fn calculate_focus_stamina_regen(focus_value: f32) -> u16 {
    if focus_value <= 0.0 {
        return 0;
    }
    (focus_value / 10.0).floor().clamp(0.0, 20.0) as u16
}

/// 計算 Meditation（46）主動冥想時額外提供的法力回復量
pub fn calculate_meditation_mana_bonus(meditation_value: f32) -> u16 {
    let rate = MeditationSkill::calculate_mana_regen_rate(meditation_value.max(0.0));
    (rate * 2.0).round().clamp(1.0, 12.0) as u16
}

/// 主動切換冥想狀態：若穿戴鐵甲／重甲則阻礙並寫入提示；成功開啟時發出 `SkillUsedEvent`
pub fn toggle_meditation(
    entity: Entity,
    skill_set: &SkillSet,
    state: &mut MeditationState,
    heavy_armor: bool,
    skill_events: &mut Messages<SkillUsedEvent>,
) -> MeditationOutcome {
    if state.active {
        state.active = false;
        state.blocked_by_armor = false;
        state.last_feedback = Some("你停止了冥想。".to_string());
        return MeditationOutcome::Stopped;
    }

    if heavy_armor {
        let msg = "穿著鐵甲或重甲時無法集中精神冥想。".to_string();
        state.active = false;
        state.blocked_by_armor = true;
        state.last_feedback = Some(msg.clone());
        return MeditationOutcome::BlockedByHeavyArmor { message: msg };
    }

    let med_val = skill_set.get_skill_value(SkillId::Meditation);
    let regen_bonus = calculate_meditation_mana_bonus(med_val);
    state.active = true;
    state.blocked_by_armor = false;
    state.last_feedback = Some("你進入冥想狀態，加速回復法力。".to_string());

    skill_events.write(SkillUsedEvent {
        caster: entity,
        skill_id: skill_id_to_u16(SkillId::Meditation),
        skill_name: "Meditation".to_string(),
        target: None,
        timestamp: Instant::now(),
    });

    MeditationOutcome::Started { regen_bonus }
}

/// Focus（50）被動回魔／回耐與 Meditation（46）主動冥想加速系統
pub fn focus_meditation_regen_system(
    mut actors: Query<(
        &mut CombatStats,
        &SkillSet,
        Option<&mut MeditationState>,
        Option<&Equipment>,
    )>,
    armor_query: Query<&ArmorStats>,
) {
    for (mut stats, skill_set, med_state, equipment) in actors.iter_mut() {
        if !stats.is_alive() {
            continue;
        }

        let focus_val = skill_set.get_skill_value(SkillId::Focus);
        let focus_mana = calculate_focus_mana_regen(focus_val);
        let focus_stamina = calculate_focus_stamina_regen(focus_val);

        if focus_mana > 0 && stats.mana < stats.max_mana {
            stats.mana = stats.mana.saturating_add(focus_mana).min(stats.max_mana);
        }
        if focus_stamina > 0 && stats.stamina < stats.max_stamina {
            stats.stamina = stats
                .stamina
                .saturating_add(focus_stamina)
                .min(stats.max_stamina);
        }

        if let Some(mut state) = med_state
            && state.active
        {
            if has_heavy_armor_equipped(equipment, &armor_query) {
                state.active = false;
                state.blocked_by_armor = true;
                state.last_feedback = Some("穿戴重甲阻礙了你的精神集中，冥想已中斷。".to_string());
                continue;
            }

            let med_val = skill_set.get_skill_value(SkillId::Meditation);
            let med_bonus = calculate_meditation_mana_bonus(med_val);
            if stats.mana < stats.max_mana {
                stats.mana = stats.mana.saturating_add(med_bonus).min(stats.max_mana);
            }
        }
    }
}

/// 計算 Resisting Spells（26）對法術傷害的抵抗機率（0.0..=0.75）
pub fn calculate_spell_resist_chance(resist_skill: f32, attacker_skill: f32) -> f32 {
    if resist_skill <= 0.0 {
        return 0.0;
    }
    ((resist_skill - attacker_skill * 0.25) / 150.0).clamp(0.05, 0.75)
}

/// 計算 Resisting Spells（26）抵抗成功後的法術減傷結果（減免 25%..=50%，最低保留 1 點）
pub fn apply_resisting_spells_mitigation(
    raw_damage: u16,
    resist_skill: f32,
    resisted: bool,
) -> u16 {
    if !resisted || raw_damage == 0 {
        return raw_damage;
    }
    let reduction = (0.25 + (resist_skill.max(0.0) / 400.0)).min(0.50);
    let reduced = (raw_damage as f32 * (1.0 - reduction)).floor() as u16;
    reduced.max(1)
}

/// 計算 Resisting Spells（26）抵抗 Debuff 的機率判定
pub fn check_debuff_resisted(resist_skill: f32, roll: f32) -> bool {
    if resist_skill <= 0.0 {
        return false;
    }
    let chance = (resist_skill / 160.0).clamp(0.0, 0.65);
    roll < chance
}

/// 結算 Resisting Spells（26）法術減傷並發出 `SkillUsedEvent` 觸發漲點
pub fn resolve_resisting_spells(
    caster_skill: f32,
    defender: Entity,
    defender_skills: &SkillSet,
    raw_damage: u16,
    roll: f32,
    skill_events: &mut Messages<SkillUsedEvent>,
) -> (u16, bool) {
    let resist_val = defender_skills.get_skill_value(SkillId::ResistingSpells);
    let chance = calculate_spell_resist_chance(resist_val, caster_skill);
    let resisted = roll < chance;

    if resist_val > 0.0 {
        skill_events.write(SkillUsedEvent {
            caster: defender,
            skill_id: skill_id_to_u16(SkillId::ResistingSpells),
            skill_name: "Resisting Spells".to_string(),
            target: None,
            timestamp: Instant::now(),
        });
    }

    (
        apply_resisting_spells_mitigation(raw_damage, resist_val, resisted),
        resisted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn test_standard_skills_bijection_and_no_collisions() {
        assert_eq!(ALL_SKILL_IDS.len(), UO_STANDARD_SKILL_COUNT);
        assert_eq!(UO_SKILL_NAMES.len(), UO_STANDARD_SKILL_COUNT);
        assert_eq!(UO_STANDARD_SKILL_COUNT, 60);

        let mut seen_ids = HashSet::with_capacity(UO_STANDARD_SKILL_COUNT);
        let mut seen_names = HashSet::with_capacity(UO_STANDARD_SKILL_COUNT);

        for idx in 0..UO_STANDARD_SKILL_COUNT {
            let raw = idx as u16;
            let skill_id = SkillId::from(raw);
            assert_eq!(skill_id, ALL_SKILL_IDS[idx]);
            assert_eq!(skill_id_to_u16(skill_id), raw);
            assert_eq!(skill_id.as_u16(), raw);
            assert!(
                !matches!(skill_id, SkillId::Custom(_)),
                "索引 {raw} 不應對應到 SkillId::Custom"
            );
            assert!(
                seen_ids.insert(skill_id),
                "發現重複的 SkillId: {skill_id:?}"
            );

            let name = uo_skill_name(raw);
            assert_ne!(name, "Unknown", "索引 {raw} 名稱不應為 Unknown");
            assert_eq!(skill_id.name(), name);
            assert!(seen_names.insert(name), "發現重複的技能名稱: {name}");
            assert_eq!(skill_id_from_name(name), Some(skill_id));
        }

        // 驗證擴充職業與高階技能關鍵索引
        assert_eq!(SkillId::from(0), SkillId::Alchemy);
        assert_eq!(SkillId::from(25), SkillId::Magery);
        assert_eq!(SkillId::from(40), SkillId::Swordsmanship);
        assert_eq!(SkillId::from(49), SkillId::Necromancy);
        assert_eq!(SkillId::from(51), SkillId::Chivalry);
        assert_eq!(SkillId::from(52), SkillId::Bushido);
        assert_eq!(SkillId::from(53), SkillId::Ninjitsu);
        assert_eq!(SkillId::from(54), SkillId::Spellweaving);
        assert_eq!(SkillId::from(55), SkillId::Mysticism);
        assert_eq!(SkillId::from(56), SkillId::Imbuing);
        assert_eq!(SkillId::from(57), SkillId::Throwing);

        assert_eq!(skill_id_to_u16(SkillId::Alchemy), 0);
        assert_eq!(skill_id_to_u16(SkillId::Necromancy), 49);
        assert_eq!(skill_id_to_u16(SkillId::Chivalry), 51);
        assert_eq!(skill_id_to_u16(SkillId::Bushido), 52);
        assert_eq!(skill_id_to_u16(SkillId::Ninjitsu), 53);
        assert_eq!(skill_id_to_u16(SkillId::Spellweaving), 54);
        assert_eq!(skill_id_to_u16(SkillId::Mysticism), 55);
        assert_eq!(skill_id_to_u16(SkillId::Imbuing), 56);
        assert_eq!(skill_id_to_u16(SkillId::Throwing), 57);

        // 驗證超過標準範圍回退至 Custom
        assert_eq!(SkillId::from(60), SkillId::Custom(60));
        assert_eq!(skill_id_to_u16(SkillId::Custom(60)), 60);
        assert_eq!(uo_skill_name(60), "Unknown");
    }

    #[test]
    fn test_skill_name_lookup_and_backward_compat_aliases() {
        assert_eq!(SkillId::Blacksmithing, SkillId::Blacksmithy);
        assert_eq!(skill_id_to_u16(SkillId::Blacksmithing), 7);

        assert_eq!(skill_id_from_name("necromancy"), Some(SkillId::Necromancy));
        assert_eq!(skill_id_from_name("AnimalLore"), Some(SkillId::AnimalLore));
        assert_eq!(
            skill_id_from_name("Blacksmithing"),
            Some(SkillId::Blacksmithy)
        );
        assert_eq!(
            skill_id_from_name("Bowcraft/Fletching"),
            Some(SkillId::BowcraftFletching)
        );
        assert_eq!(skill_id_from_name("Throwing"), Some(SkillId::Throwing));
        assert_eq!(skill_id_from_name(""), None);
        assert_eq!(skill_id_from_name("NonExistentSkill"), None);
    }

    fn buff(stat: BuffStat, amount: i16, ttl_secs: u64) -> ActiveBuff {
        ActiveBuff {
            stat,
            amount,
            expires_at: Instant::now() + Duration::from_secs(ttl_secs),
            source: None,
            buff_id: None,
        }
    }

    #[test]
    fn test_active_buffs_apply_three_stats_and_resistances() {
        let mut buffs = ActiveBuffs::default();
        buffs.add_buff(buff(BuffStat::Strength, 5, 60));
        buffs.add_buff(buff(BuffStat::PhysicalResistance, 15, 60));
        buffs.add_buff(buff(BuffStat::FireResistance, 10, 60));
        buffs.add_buff(buff(BuffStat::ColdResistance, -5, 60));
        buffs.add_buff(buff(BuffStat::PoisonResistance, 20, 60));
        buffs.add_buff(buff(BuffStat::EnergyResistance, 8, 60));
        buffs.add_buff(buff(BuffStat::Damage, 25, 60));
        buffs.add_buff(buff(BuffStat::SwingSpeedIncrease, 30, 60));
        buffs.add_buff(buff(BuffStat::FasterCasting, 1, 60));
        buffs.add_buff(buff(BuffStat::FasterCastRecovery, 3, 60));
        buffs.add_buff(buff(BuffStat::DamageReflection, 10, 60));

        let mut stats = CombatStats::default();
        let base = stats.clone();

        buffs.update_buffs(Duration::ZERO, &mut stats);

        assert_eq!(stats.strength, base.strength + 5);
        assert_eq!(stats.physical_resistance, 15);
        assert_eq!(stats.fire_resistance, 10);
        assert_eq!(stats.cold_resistance, 0, "負加成不得低於 0");
        assert_eq!(stats.poison_resistance, 20);
        assert_eq!(stats.energy_resistance, 8);
        assert_eq!(stats.damage_bonus, 25);
        assert_eq!(stats.swing_speed_increase, 30);
        assert_eq!(stats.faster_casting, 1);
        assert_eq!(stats.faster_cast_recovery, 3);
        assert_eq!(stats.damage_reflection, 10);

        // 每個 Tick 重複呼叫不應重複累加
        buffs.update_buffs(Duration::ZERO, &mut stats);
        assert_eq!(stats.strength, base.strength + 5);
        assert_eq!(stats.physical_resistance, 15);
        assert_eq!(stats.damage_bonus, 25);
    }

    #[test]
    fn test_active_buffs_expire_and_recover() {
        let mut buffs = ActiveBuffs::default();
        buffs.add_buff(buff(BuffStat::Strength, 5, 60));
        let mut stats = CombatStats::default();
        let base = stats.strength;

        buffs.update_buffs(Duration::ZERO, &mut stats);
        assert_eq!(stats.strength, base + 5);

        // 讓所有 Buff 過期後，數值應自動復原
        for b in &mut buffs.buffs {
            b.expires_at = Instant::now() - Duration::from_secs(1);
        }
        buffs.update_buffs(Duration::ZERO, &mut stats);
        assert_eq!(stats.strength, base, "過期後應自動復原");
        assert!(buffs.buffs.is_empty());
        assert!(buffs.applied.is_empty());
    }

    #[test]
    fn test_active_buffs_remove_midway_reverts_bonus() {
        let mut buffs = ActiveBuffs::default();
        buffs.add_buff(buff(BuffStat::Mana, 10, 60));
        let mut stats = CombatStats::default();
        let base = stats.mana;

        buffs.update_buffs(Duration::ZERO, &mut stats);
        assert_eq!(stats.mana, base + 10);

        // 直接移除 Buff（等同 RemoveBuff 命令效果）
        buffs.buffs.clear();
        buffs.update_buffs(Duration::ZERO, &mut stats);
        assert_eq!(stats.mana, base, "移除後應還原");
    }
}
