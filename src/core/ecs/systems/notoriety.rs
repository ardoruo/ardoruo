//! 善惡名色（Notoriety）計算、犯罪懲罰／衰減與周邊視野同步系統（`T-02-09`, `T-02-10`）。
//!
//! 依據玩家 `Player::is_criminal()` 與 `Player::murder_counts()` 計算 UO 協議
//! 對應名色（藍名 Innocent / 灰名 Criminal / 紅名 Murderer），並在名色變更時
//! 透過 `0x77 UpdateMobile` 向同地圖 AOI 視野內的觀察者（含本人）同步更新；
//! 同時處理主動攻擊／偷竊／負面施法觸發犯罪標記與冷卻、擊殺無辜玩家累加
//! `MurderCounts` 與懲罰、自衛免責判定及殺人罪自然衰減排程。

use std::time::Instant;

use bevy_ecs::prelude::*;
use tracing::warn;

use crate::core::ecs::components::{Mobile, Player, Tag, Transform};
use crate::core::ecs::events::{
    EntityDiedEvent, FameKarmaChangeReason, FameKarmaChangedEvent, OffensiveActionEvent,
};
use crate::core::ecs::systems::fame_karma::settle_event_fame_karma;
use crate::core::network_bridge::guild::GuildService;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, MOBILE_FLAG_HIDDEN, SessionLink,
    UoAppearance, is_within_aoi,
};
use crate::network::codec::UoPacket;
use crate::persistence::GuildId;

/// 紅名殺人數門檻預設值（`murder_counts >= DEFAULT_MURDER_COUNT_THRESHOLD` 視為紅名）。
///
/// `[待確認規格]`：對標 ServUO 預設為 5 殺，實際數值待正式規格確認。
pub const DEFAULT_MURDER_COUNT_THRESHOLD: u32 = 5;

/// 暫時犯罪（灰名）預設持續秒數。
///
/// `[待確認規格]`：對標 ServUO 預設為 120 秒（2 分鐘），實際數值待正式規格確認。
pub const DEFAULT_CRIMINAL_DURATION_SECS: f32 = 120.0;

/// 謀殺計數（Murder Counts）自然衰減預設週期秒數。
///
/// `[待確認規格]`：對標 ServUO ShortTerm / LongTerm 衰減機制（8 小時 / 40 小時），
/// 本實作先提供單一衰減週期參數（預設 `28_800.0` 秒 = 8 小時），實際規格待確認。
pub const DEFAULT_MURDER_DECAY_INTERVAL_SECS: f32 = 28_800.0;

/// 擊殺無辜玩家預設 Karma 懲罰量（正值表示扣除量）。
///
/// `[待確認規格]`：實際數值與比例公式待正式規格確認。
pub const DEFAULT_MURDER_KARMA_PENALTY: i32 = 1_000;

/// 主動對無辜目標犯罪（攻擊／偷竊／負面施法）預設 Karma 懲罰量（正值表示扣除量）。
///
/// `[待確認規格]`：預設 `0`（僅標記罪犯），實際扣減數值待正式規格確認。
pub const DEFAULT_CRIMINAL_KARMA_PENALTY: i32 = 0;

/// ClassicUO / ServUO 協議定義之名色（Notoriety）列舉。
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Notoriety {
    /// 藍名（無辜 / Innocent）。
    Innocent = 0x01,
    /// 綠名（同盟 / Ally）。
    Ally = 0x02,
    /// 灰名（可攻擊 / Attackable）。
    Attackable = 0x03,
    /// 灰名（罪犯 / Criminal）。
    Criminal = 0x04,
    /// 橘名（敵對 / Enemy）。
    Enemy = 0x05,
    /// 紅名（謀殺犯 / Murderer）。
    Murderer = 0x06,
    /// 黃名（無敵 / Invulnerable）。
    Invulnerable = 0x07,
}

impl Notoriety {
    /// 轉換為 UO 協議位元組值（`0x01..=0x07`）。
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 由 UO 協議位元組值反解析為 `Notoriety`。
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x01 => Some(Self::Innocent),
            0x02 => Some(Self::Ally),
            0x03 => Some(Self::Attackable),
            0x04 => Some(Self::Criminal),
            0x05 => Some(Self::Enemy),
            0x06 => Some(Self::Murderer),
            0x07 => Some(Self::Invulnerable),
            _ => None,
        }
    }

    /// 是否為藍名。
    pub const fn is_blue(self) -> bool {
        matches!(self, Self::Innocent)
    }

    /// 是否為灰名（含可攻擊與罪犯）。
    pub const fn is_grey(self) -> bool {
        matches!(self, Self::Attackable | Self::Criminal)
    }

    /// 是否為紅名。
    pub const fn is_red(self) -> bool {
        matches!(self, Self::Murderer)
    }
}

/// 名色計算與善惡懲罰設定資源。
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct NotorietyConfig {
    /// 紅名殺人數門檻（`[待確認規格]`，預設 `DEFAULT_MURDER_COUNT_THRESHOLD`）。
    pub murder_count_threshold: u32,
    /// 暫時犯罪（灰名）持續秒數（`[待確認規格]`，預設 `DEFAULT_CRIMINAL_DURATION_SECS`）。
    pub criminal_duration_secs: f32,
    /// 謀殺計數自然衰減週期秒數（`[待確認規格]`，預設 `DEFAULT_MURDER_DECAY_INTERVAL_SECS`）。
    pub murder_decay_interval_secs: f32,
    /// 擊殺無辜玩家時扣除的 Karma 量（`[待確認規格]`，預設 `DEFAULT_MURDER_KARMA_PENALTY`）。
    pub murder_karma_penalty: i32,
    /// 主動對無辜目標犯罪時扣除的 Karma 量（`[待確認規格]`，預設 `DEFAULT_CRIMINAL_KARMA_PENALTY`）。
    pub criminal_karma_penalty: i32,
    /// 公會同盟／宣戰是否覆寫紅名／灰名顯示（`[待確認規格]`，預設 `false` 表示紅名／灰名優先）。
    pub guild_diplomacy_overrides_murderer: bool,
}

impl Default for NotorietyConfig {
    fn default() -> Self {
        Self {
            murder_count_threshold: DEFAULT_MURDER_COUNT_THRESHOLD,
            criminal_duration_secs: DEFAULT_CRIMINAL_DURATION_SECS,
            murder_decay_interval_secs: DEFAULT_MURDER_DECAY_INTERVAL_SECS,
            murder_karma_penalty: DEFAULT_MURDER_KARMA_PENALTY,
            criminal_karma_penalty: DEFAULT_CRIMINAL_KARMA_PENALTY,
            guild_diplomacy_overrides_murderer: false,
        }
    }
}

/// 暫時犯罪（灰名）冷卻計時器元件（`T-02-10`）。
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct CriminalTimer {
    /// 剩餘犯罪冷卻秒數（歸零後自動清除罪犯標記）。
    pub remaining_secs: f32,
}

/// 謀殺計數（Murder Counts）自然衰減計時器元件（`T-02-10`）。
#[derive(Component, Debug, Clone, Copy, PartialEq, Default)]
pub struct MurderDecayTimer {
    /// 距離下次衰減已累積的在線秒數。
    pub elapsed_secs: f32,
}

/// 侵略者記憶條目（用於自衛免責判定，`[待確認規格]`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AggressorEntry {
    pub aggressor: Entity,
    pub remaining_secs: f32,
}

/// 記錄近期對自己發起違法主動冒犯的實體清單（`[待確認規格]`）。
///
/// 若 `B` 的 `AggressorMemory` 中存在有效的 `A`，則 `B` 反擊或擊殺 `A` 視為合法自衛，
/// 不會觸發犯罪標記或累加 `MurderCounts`。
#[derive(Component, Debug, Clone, Default, PartialEq)]
pub struct AggressorMemory {
    pub entries: Vec<AggressorEntry>,
}

impl AggressorMemory {
    /// 記錄或刷新侵略者有效秒數。
    pub fn record(&mut self, aggressor: Entity, duration_secs: f32) {
        if duration_secs <= 0.0 {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.aggressor == aggressor) {
            existing.remaining_secs = existing.remaining_secs.max(duration_secs);
        } else {
            self.entries.push(AggressorEntry {
                aggressor,
                remaining_secs: duration_secs,
            });
        }
    }

    /// 檢查指定實體目前是否為有效侵略者。
    pub fn is_aggressor(&self, entity: Entity) -> bool {
        self.entries
            .iter()
            .any(|e| e.aggressor == entity && e.remaining_secs > 0.0)
    }

    /// 推進所有侵略者記錄的剩餘時間並清理過期項目。
    pub fn tick(&mut self, dt: f32) {
        for entry in &mut self.entries {
            entry.remaining_secs -= dt;
        }
        self.entries.retain(|e| e.remaining_secs > 0.0);
    }
}

/// 依罪犯狀態與謀殺計數計算名色。
///
/// 優先序：
/// 1. `murder_counts >= murder_threshold` -> `Notoriety::Murderer`（紅名）
/// 2. `is_criminal` -> `Notoriety::Criminal`（灰名）
/// 3. 其餘 -> `Notoriety::Innocent`（藍名）
pub const fn compute_notoriety(
    is_criminal: bool,
    murder_counts: u32,
    murder_threshold: u32,
) -> Notoriety {
    if murder_counts >= murder_threshold {
        Notoriety::Murderer
    } else if is_criminal {
        Notoriety::Criminal
    } else {
        Notoriety::Innocent
    }
}

/// 依 `Player` 元件計算當前名色。
pub fn compute_player_notoriety(player: &Player, murder_threshold: u32) -> Notoriety {
    compute_notoriety(
        player.is_criminal(),
        player.murder_counts(),
        murder_threshold,
    )
}

/// 觀察者與目標之間影響名色的公會外交關係
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuildNotorietyRelation {
    /// 無特殊公會外交關係
    None,
    /// 同公會或生效中的同盟公會（綠名 `Ally`）
    SameGuildOrAlly,
    /// 生效中的宣戰公會（橘名 `Enemy`）
    War,
}

/// 結合基礎善惡名色與公會外交關係計算最終對觀察者顯示的名色。
///
/// `[待確認規格]`：
/// - `Notoriety::Invulnerable` 永遠優先保留。
/// - `diplomacy_overrides_murderer == false`（預設）時，紅名（`Murderer`）與灰名（`Criminal`/`Attackable`）
///   優先於公會同盟／宣戰名色；僅藍名（`Innocent`）會依同盟／宣戰切換為綠名（`Ally`）或橘名（`Enemy`）。
/// - `diplomacy_overrides_murderer == true` 時，同盟（`Ally`）與宣戰（`Enemy`）會覆寫紅名／灰名。
pub const fn compute_notoriety_with_guild(
    base: Notoriety,
    relation: GuildNotorietyRelation,
    diplomacy_overrides_murderer: bool,
) -> Notoriety {
    if matches!(base, Notoriety::Invulnerable) {
        return Notoriety::Invulnerable;
    }
    if !diplomacy_overrides_murderer && !base.is_blue() {
        return base;
    }
    match relation {
        GuildNotorietyRelation::SameGuildOrAlly => Notoriety::Ally,
        GuildNotorietyRelation::War => Notoriety::Enemy,
        GuildNotorietyRelation::None => base,
    }
}

/// 計算指定觀察者（`observer_serial`）所見目標玩家（`target_serial`）的名色。
pub fn compute_player_notoriety_for_observer(
    target_player: &Player,
    target_serial: u32,
    observer_serial: u32,
    murder_threshold: u32,
    diplomacy_overrides_murderer: bool,
    guild_service: Option<&GuildService>,
) -> Notoriety {
    let base = compute_player_notoriety(target_player, murder_threshold);
    if observer_serial == target_serial {
        return base;
    }
    let relation = guild_service.map_or(GuildNotorietyRelation::None, |service| {
        service.player_notoriety_relation(observer_serial, target_serial)
    });
    compute_notoriety_with_guild(base, relation, diplomacy_overrides_murderer)
}

/// 處理主動冒犯／違法行為事件（主動攻擊、偷竊、負面施法），判定是否觸發暫時犯罪狀態（`T-02-10`）。
///
/// `[待確認規格]`：
/// - 僅在 `actor` 與 `target` 皆為 `Player` 且 `target` 為藍名（`Innocent`）時判定為違法。
/// - 若 `target` 存在於 `actor` 的 `AggressorMemory`（表示 `target` 先前主動侵略 `actor`），
///   則視為合法自衛，免除犯罪懲罰。
/// - 犯罪時將 `actor` 設為 `criminal = true`、建立／重設 `CriminalTimer`，並在 `target`
///   記錄 `actor` 為侵略者以便目標合法反擊。
pub fn process_offensive_actions_system(
    mut commands: Commands,
    mut offensive_events: MessageReader<OffensiveActionEvent>,
    config: Option<Res<NotorietyConfig>>,
    mut players: Query<&mut Player>,
    mut criminal_timers: Query<&mut CriminalTimer>,
    mut aggressor_memories: Query<&mut AggressorMemory>,
    mut fk_events: Option<ResMut<bevy_ecs::message::Messages<FameKarmaChangedEvent>>>,
) {
    let cfg = config.map_or_else(NotorietyConfig::default, |c| *c);

    for event in offensive_events.read() {
        let _kind = event.kind;
        if event.actor == event.target {
            continue;
        }

        let Ok(target_player) = players.get(event.target) else {
            continue;
        };
        let target_notoriety = compute_player_notoriety(target_player, cfg.murder_count_threshold);
        if !target_notoriety.is_blue() {
            continue;
        }

        let is_self_defense = aggressor_memories
            .get(event.actor)
            .is_ok_and(|mem| mem.is_aggressor(event.target));
        if is_self_defense {
            continue;
        }

        let Ok(mut actor_player) = players.get_mut(event.actor) else {
            continue;
        };

        let actor_notoriety = compute_player_notoriety(&actor_player, cfg.murder_count_threshold);
        if !actor_notoriety.is_red() {
            if !actor_player.is_criminal() {
                actor_player.set_criminal(true);
            }
            if cfg.criminal_duration_secs > 0.0 {
                if let Ok(mut timer) = criminal_timers.get_mut(event.actor) {
                    timer.remaining_secs = cfg.criminal_duration_secs;
                } else {
                    commands.entity(event.actor).insert(CriminalTimer {
                        remaining_secs: cfg.criminal_duration_secs,
                    });
                }
            }
        }

        if cfg.criminal_karma_penalty > 0 {
            let settlement =
                settle_event_fame_karma(&mut actor_player, 0, -cfg.criminal_karma_penalty);
            if settlement.karma_delta != 0
                && let Some(ref mut writer) = fk_events
            {
                writer.write(FameKarmaChangedEvent {
                    entity: event.actor,
                    fame_delta: settlement.fame_delta,
                    karma_delta: settlement.karma_delta,
                    new_fame: settlement.new_fame,
                    new_karma: settlement.new_karma,
                    reason: FameKarmaChangeReason::Crime,
                    timestamp: Instant::now(),
                });
            }
        }

        if cfg.criminal_duration_secs > 0.0 {
            if let Ok(mut target_mem) = aggressor_memories.get_mut(event.target) {
                target_mem.record(event.actor, cfg.criminal_duration_secs);
            } else {
                let mut mem = AggressorMemory::default();
                mem.record(event.actor, cfg.criminal_duration_secs);
                commands.entity(event.target).insert(mem);
            }
        }
    }
}

/// 在獨佔 `World` 中立即套用 `T-02-10` 犯罪標記（灰名、`CriminalTimer`、Karma 懲罰與 `AggressorMemory`）。
///
/// - 當 `victim` 為藍名玩家且非合法自衛時，將 `actor` 標記為罪犯並記錄侵略者。
/// - 當 `victim` 為 `None`（例如偷竊失敗、偷竊 NPC 或遭目擊觸發）時，直接對非紅名 `actor` 套用犯罪標記。
/// - 回傳 `true` 表示實際執行了犯罪懲罰；若目標為自己、合法自衛或非玩家則回傳 `false`。
pub fn flag_criminal_in_world(world: &mut World, actor: Entity, victim: Option<Entity>) -> bool {
    let cfg = world
        .get_resource::<NotorietyConfig>()
        .copied()
        .unwrap_or_default();

    if let Some(target) = victim {
        if actor == target {
            return false;
        }
        if let Some(target_player) = world.get::<Player>(target) {
            let target_notoriety =
                compute_player_notoriety(target_player, cfg.murder_count_threshold);
            if !target_notoriety.is_blue() {
                return false;
            }
            let is_self_defense = world
                .get::<AggressorMemory>(actor)
                .is_some_and(|mem| mem.is_aggressor(target));
            if is_self_defense {
                return false;
            }
        }
    }

    let Some(mut actor_player) = world.get_mut::<Player>(actor) else {
        return false;
    };
    let actor_notoriety = compute_player_notoriety(&actor_player, cfg.murder_count_threshold);
    if !actor_notoriety.is_red() && !actor_player.is_criminal() {
        actor_player.set_criminal(true);
    }
    let karma_settlement = if cfg.criminal_karma_penalty > 0 {
        Some(settle_event_fame_karma(
            &mut actor_player,
            0,
            -cfg.criminal_karma_penalty,
        ))
    } else {
        None
    };
    drop(actor_player);
    if let Some(settlement) = karma_settlement
        && settlement.karma_delta != 0
        && let Some(mut writer) =
            world.get_resource_mut::<bevy_ecs::message::Messages<FameKarmaChangedEvent>>()
    {
        writer.write(FameKarmaChangedEvent {
            entity: actor,
            fame_delta: settlement.fame_delta,
            karma_delta: settlement.karma_delta,
            new_fame: settlement.new_fame,
            new_karma: settlement.new_karma,
            reason: FameKarmaChangeReason::Crime,
            timestamp: Instant::now(),
        });
    }

    if !actor_notoriety.is_red() && cfg.criminal_duration_secs > 0.0 {
        if let Some(mut timer) = world.get_mut::<CriminalTimer>(actor) {
            timer.remaining_secs = cfg.criminal_duration_secs;
        } else {
            world.entity_mut(actor).insert(CriminalTimer {
                remaining_secs: cfg.criminal_duration_secs,
            });
        }
    }

    if let Some(target) = victim
        && world.get::<Player>(target).is_some()
        && cfg.criminal_duration_secs > 0.0
    {
        if let Some(mut target_mem) = world.get_mut::<AggressorMemory>(target) {
            target_mem.record(actor, cfg.criminal_duration_secs);
        } else {
            let mut mem = AggressorMemory::default();
            mem.record(actor, cfg.criminal_duration_secs);
            world.entity_mut(target).insert(mem);
        }
    }

    true
}

/// 處理玩家死亡事件，若擊殺無辜藍名且非合法自衛，則累加 `MurderCounts` 並執行殺人罪懲罰（`T-02-10`）。
///
/// `[待確認規格]`：
/// - 僅在受害者與擊殺者皆為 `Player` 且受害者為藍名（`Innocent`）時累計謀殺數。
/// - 若受害者存在於擊殺者的 `AggressorMemory` 中，視為自衛擊殺而免除謀殺懲罰。
pub fn process_player_kills_system(
    mut commands: Commands,
    mut died_events: MessageReader<EntityDiedEvent>,
    config: Option<Res<NotorietyConfig>>,
    mut players: Query<&mut Player>,
    decay_timers: Query<&MurderDecayTimer>,
    aggressor_memories: Query<&AggressorMemory>,
    mut fk_events: Option<ResMut<bevy_ecs::message::Messages<FameKarmaChangedEvent>>>,
) {
    let cfg = config.map_or_else(NotorietyConfig::default, |c| *c);

    for event in died_events.read() {
        let Some(killer) = event.killer else {
            continue;
        };
        if killer == event.entity {
            continue;
        }

        let Ok(victim_player) = players.get(event.entity) else {
            continue;
        };
        let victim_notoriety = compute_player_notoriety(victim_player, cfg.murder_count_threshold);
        if !victim_notoriety.is_blue() {
            continue;
        }

        let is_self_defense = aggressor_memories
            .get(killer)
            .is_ok_and(|mem| mem.is_aggressor(event.entity));
        if is_self_defense {
            continue;
        }

        let Ok(mut killer_player) = players.get_mut(killer) else {
            continue;
        };

        killer_player.add_murder_count(1);
        if cfg.murder_karma_penalty > 0 {
            let settlement =
                settle_event_fame_karma(&mut killer_player, 0, -cfg.murder_karma_penalty);
            if settlement.karma_delta != 0
                && let Some(ref mut writer) = fk_events
            {
                writer.write(FameKarmaChangedEvent {
                    entity: killer,
                    fame_delta: settlement.fame_delta,
                    karma_delta: settlement.karma_delta,
                    new_fame: settlement.new_fame,
                    new_karma: settlement.new_karma,
                    reason: FameKarmaChangeReason::Murder,
                    timestamp: Instant::now(),
                });
            }
        }

        if decay_timers.get(killer).is_err() {
            commands.entity(killer).insert(MurderDecayTimer::default());
        }
    }
}

/// 推進暫時犯罪冷卻、謀殺計數自然衰減與侵略者記憶計時器（`T-02-10`）。
pub fn update_notoriety_timers_system(
    mut commands: Commands,
    time: Option<Res<bevy_time::Time>>,
    config: Option<Res<NotorietyConfig>>,
    mut players: Query<(
        Entity,
        &mut Player,
        Option<&mut CriminalTimer>,
        Option<&mut MurderDecayTimer>,
    )>,
    mut aggressor_query: Query<(Entity, &mut AggressorMemory)>,
) {
    let Some(time) = time else {
        return;
    };
    let dt = time.delta_secs();
    if dt <= 0.0 {
        return;
    }
    let cfg = config.map_or_else(NotorietyConfig::default, |c| *c);

    for (entity, mut player, criminal_timer, murder_decay) in players.iter_mut() {
        if let Some(mut timer) = criminal_timer {
            timer.remaining_secs -= dt;
            if timer.remaining_secs <= 0.0 {
                if player.is_criminal() {
                    player.set_criminal(false);
                }
                commands.entity(entity).remove::<CriminalTimer>();
            }
        }
        if let Some(mut decay) = murder_decay {
            advance_murder_decay(&mut commands, entity, &mut player, &mut decay, dt, cfg);
        }
    }

    for (entity, mut memory) in aggressor_query.iter_mut() {
        memory.tick(dt);
        if memory.entries.is_empty() {
            commands.entity(entity).remove::<AggressorMemory>();
        }
    }
}

fn advance_murder_decay(
    commands: &mut Commands,
    entity: Entity,
    player: &mut Player,
    decay: &mut MurderDecayTimer,
    dt: f32,
    cfg: NotorietyConfig,
) {
    if player.murder_counts() == 0 {
        commands.entity(entity).remove::<MurderDecayTimer>();
        return;
    }
    if cfg.murder_decay_interval_secs <= 0.0 {
        return;
    }

    decay.elapsed_secs += dt;
    while decay.elapsed_secs >= cfg.murder_decay_interval_secs && player.murder_counts() > 0 {
        decay.elapsed_secs -= cfg.murder_decay_interval_secs;
        let next = player.murder_counts().saturating_sub(1);
        player.set_murder_counts(next);
    }

    if player.murder_counts() == 0 {
        commands.entity(entity).remove::<MurderDecayTimer>();
    }
}

/// 偵測 `Player` 名聲狀態變更並同步 `UoAppearance.notoriety` 與周邊玩家名色。
///
/// `[待確認規格]`：名色變更時以 `0x77 UpdateMobile` 同步給同地圖 AOI 視野內玩家
/// （含本人）；是否需額外補發 `0x78 DrawObject` 待正式協議規格確認。
#[allow(clippy::type_complexity)]
pub fn notoriety_sync_system(
    config: Option<Res<NotorietyConfig>>,
    guild_service: Option<Res<GuildService>>,
    mut changed_players: Query<
        (
            Entity,
            &Player,
            &Transform,
            &SessionLink,
            &mut UoAppearance,
            Option<&Mobile>,
        ),
        Changed<Player>,
    >,
    observers: Query<(Entity, &Transform, &SessionLink, Option<&Tag>), With<Player>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let threshold = config
        .as_deref()
        .map_or(DEFAULT_MURDER_COUNT_THRESHOLD, |c| c.murder_count_threshold);
    let diplomacy_overrides_murderer = config
        .as_deref()
        .is_some_and(|c| c.guild_diplomacy_overrides_murderer);
    let guild_service_ref = guild_service.as_deref();

    for (entity, player, transform, link, mut appearance, mobile_opt) in changed_players.iter_mut()
    {
        let next_notoriety = compute_player_notoriety(player, threshold).as_u8();
        if appearance.notoriety == next_notoriety {
            continue;
        }
        appearance.notoriety = next_notoriety;

        let Some(bridge) = bridge.as_deref_mut() else {
            continue;
        };

        let is_hidden = mobile_opt.is_some_and(|m| m.hidden);
        let status_flags = if is_hidden {
            appearance.status_flags | MOBILE_FLAG_HIDDEN
        } else {
            appearance.status_flags & !MOBILE_FLAG_HIDDEN
        };
        let body_type = mobile_opt.map_or(appearance.body_type, |m| {
            m.effective_body(appearance.body_type)
        });
        let hue = mobile_opt.map_or(appearance.hue, |m| m.effective_hue(appearance.hue));
        let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let z = transform
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
        let direction = transform.facing;

        for (obs_entity, obs_transform, obs_link, obs_tag) in observers.iter() {
            if obs_transform.map_id != transform.map_id {
                continue;
            }
            let obs_x = obs_transform.position.x.round() as i32;
            let obs_y = obs_transform.position.y.round() as i32;
            if !is_within_aoi(
                i32::from(x),
                i32::from(y),
                obs_x,
                obs_y,
                DEFAULT_AOI_VIEW_RADIUS,
            ) {
                continue;
            }
            if is_hidden
                && obs_entity != entity
                && !obs_tag.is_some_and(|t| t.0 == "gm" || t.0 == "can_see_hidden")
            {
                continue;
            }

            let observer_notoriety = compute_player_notoriety_for_observer(
                player,
                link.player_serial,
                obs_link.player_serial,
                threshold,
                diplomacy_overrides_murderer,
                guild_service_ref,
            )
            .as_u8();

            if let Err(err) = bridge.send_event(
                obs_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                    serial: link.player_serial,
                    body_type,
                    x,
                    y,
                    z,
                    direction,
                    hue,
                    status_flags,
                    notoriety: observer_notoriety,
                }),
            ) {
                warn!(
                    "發送名色更新 UpdateMobile (0x77) 至 {} 失敗: {}",
                    obs_link.session_id, err
                );
            }
        }
    }
}

/// 當公會外交狀態或成員歸屬變更時，立即對雙方在線且於彼此 AOI 視野內的玩家同步 `0x77 UpdateMobile` 名色。
pub fn sync_guild_diplomacy_notoriety_in_world(world: &mut World, affected_guilds: &[GuildId]) {
    if affected_guilds.is_empty() {
        return;
    }

    let (threshold, diplomacy_overrides_murderer) = world.get_resource::<NotorietyConfig>().map_or(
        (DEFAULT_MURDER_COUNT_THRESHOLD, false),
        |c| {
            (
                c.murder_count_threshold,
                c.guild_diplomacy_overrides_murderer,
            )
        },
    );

    struct OnlineSnapshot {
        entity: Entity,
        session_id: crate::core::network_bridge::SessionId,
        player_serial: u32,
        guild_id: Option<GuildId>,
        map_id: u8,
        x: u16,
        y: u16,
        z: i8,
        direction: u8,
        body_type: u16,
        hue: u16,
        status_flags: u8,
        is_hidden: bool,
        can_see_hidden: bool,
        base_notoriety: Notoriety,
    }

    let mut snapshots: Vec<OnlineSnapshot> = {
        let mut query = world.query::<(
            Entity,
            &Player,
            &Transform,
            &SessionLink,
            &UoAppearance,
            Option<&Mobile>,
            Option<&Tag>,
        )>();
        let mut list = Vec::new();
        for (entity, player, transform, link, appearance, mobile_opt, tag_opt) in query.iter(world)
        {
            let is_hidden = mobile_opt.is_some_and(|m| m.hidden);
            let status_flags = if is_hidden {
                appearance.status_flags | MOBILE_FLAG_HIDDEN
            } else {
                appearance.status_flags & !MOBILE_FLAG_HIDDEN
            };
            let body_type = mobile_opt.map_or(appearance.body_type, |m| {
                m.effective_body(appearance.body_type)
            });
            let hue = mobile_opt.map_or(appearance.hue, |m| m.effective_hue(appearance.hue));
            let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let z = transform
                .position
                .z
                .round()
                .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
            list.push(OnlineSnapshot {
                entity,
                session_id: link.session_id,
                player_serial: link.player_serial,
                guild_id: None,
                map_id: transform.map_id,
                x,
                y,
                z,
                direction: transform.facing,
                body_type,
                hue,
                status_flags,
                is_hidden,
                can_see_hidden: tag_opt.is_some_and(|t| t.0 == "gm" || t.0 == "can_see_hidden"),
                base_notoriety: compute_player_notoriety(player, threshold),
            });
        }
        list
    };

    let mut updates = Vec::new();
    {
        let Some(guild_service) = world.get_resource::<GuildService>() else {
            return;
        };
        for snap in &mut snapshots {
            snap.guild_id = guild_service.guild_id_for_player(snap.player_serial);
        }
        for target in &snapshots {
            for observer in &snapshots {
                if observer.entity == target.entity {
                    continue;
                }
                if target.guild_id.is_none() || observer.guild_id.is_none() {
                    continue;
                }
                let target_affected = target
                    .guild_id
                    .is_some_and(|gid| affected_guilds.contains(&gid));
                let observer_affected = observer
                    .guild_id
                    .is_some_and(|gid| affected_guilds.contains(&gid));
                if !target_affected && !observer_affected {
                    continue;
                }
                if observer.map_id != target.map_id {
                    continue;
                }
                if !is_within_aoi(
                    i32::from(target.x),
                    i32::from(target.y),
                    i32::from(observer.x),
                    i32::from(observer.y),
                    DEFAULT_AOI_VIEW_RADIUS,
                ) {
                    continue;
                }
                if target.is_hidden && !observer.can_see_hidden {
                    continue;
                }

                let relation = guild_service
                    .player_notoriety_relation(observer.player_serial, target.player_serial);
                let notoriety = compute_notoriety_with_guild(
                    target.base_notoriety,
                    relation,
                    diplomacy_overrides_murderer,
                )
                .as_u8();

                updates.push((
                    observer.session_id,
                    UoPacket::UpdateMobile {
                        serial: target.player_serial,
                        body_type: target.body_type,
                        x: target.x,
                        y: target.y,
                        z: target.z,
                        direction: target.direction,
                        hue: target.hue,
                        status_flags: target.status_flags,
                        notoriety,
                    },
                ));
            }
        }
    }

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    for (session_id, packet) in updates {
        if let Err(err) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet)) {
            warn!(
                "發送公會外交名色更新 UpdateMobile (0x77) 至 {} 失敗: {}",
                session_id, err
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::network_bridge::{
        NetToEcsCommand, NetToEcsSender, create_network_bridge, process_network_commands_in_world,
    };
    use std::net::SocketAddr;
    use tokio::sync::mpsc;

    fn setup_world() -> (World, NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<crate::core::entity_mapping::EntityMappingManager>();
        world.insert_resource(NotorietyConfig::default());
        (world, sender)
    }

    fn join_player(
        world: &mut World,
        sender: &NetToEcsSender,
        serial: u32,
        x: u16,
        y: u16,
        map_id: u8,
    ) -> mpsc::Receiver<EcsToNetEvent> {
        let sid = sender.allocate_session_id();
        let (out_tx, out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊連線命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: format!("acc{serial}"),
                character_name: format!("Player{serial}"),
                player_serial: serial,
                player_entity_id: u64::from(serial),
                x,
                y,
                z: 0,
                map_id,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進入世界命令應成功");
        process_network_commands_in_world(world);
        out_rx
    }

    fn drain_notoriety_updates(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<(u32, u8)> {
        let mut updates = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial, notoriety, ..
            }) = ev
            {
                updates.push((serial, notoriety));
            }
        }
        updates
    }

    fn find_player_entity(world: &mut World, serial: u32) -> Entity {
        let mut query = world.query::<(Entity, &SessionLink)>();
        query
            .iter(world)
            .find(|(_, link)| link.player_serial == serial)
            .map(|(e, _)| e)
            .expect("應找到指定 serial 的玩家實體")
    }

    fn run_notoriety_sync(world: &mut World) {
        let mut schedule = Schedule::default();
        schedule.add_systems(notoriety_sync_system);
        schedule.run(world);
    }

    #[test]
    fn compute_notoriety_handles_blue_grey_and_red_precedence() {
        assert_eq!(
            compute_notoriety(false, 0, DEFAULT_MURDER_COUNT_THRESHOLD),
            Notoriety::Innocent
        );
        assert_eq!(
            compute_notoriety(false, 4, DEFAULT_MURDER_COUNT_THRESHOLD),
            Notoriety::Innocent
        );
        assert_eq!(
            compute_notoriety(true, 0, DEFAULT_MURDER_COUNT_THRESHOLD),
            Notoriety::Criminal
        );
        assert_eq!(
            compute_notoriety(true, 4, DEFAULT_MURDER_COUNT_THRESHOLD),
            Notoriety::Criminal
        );
        // 達到或超過門檻時紅名優先於灰名
        assert_eq!(
            compute_notoriety(false, 5, DEFAULT_MURDER_COUNT_THRESHOLD),
            Notoriety::Murderer
        );
        assert_eq!(
            compute_notoriety(true, 8, DEFAULT_MURDER_COUNT_THRESHOLD),
            Notoriety::Murderer
        );
    }

    #[test]
    fn criminal_and_murder_threshold_sync_to_aoi_observers_only() {
        let (mut world, sender) = setup_world();
        let mut rx_target = join_player(&mut world, &sender, 1001, 100, 100, 0);
        let mut rx_near = join_player(&mut world, &sender, 1002, 108, 105, 0);
        let mut rx_far = join_player(&mut world, &sender, 1003, 500, 500, 0);
        let mut rx_other_map = join_player(&mut world, &sender, 1004, 100, 100, 1);

        drain_notoriety_updates(&mut rx_target);
        drain_notoriety_updates(&mut rx_near);
        drain_notoriety_updates(&mut rx_far);
        drain_notoriety_updates(&mut rx_other_map);

        let target_entity = find_player_entity(&mut world, 1001);

        // 1) 暫時犯罪 -> 轉為灰名 (0x04)
        world
            .get_mut::<Player>(target_entity)
            .expect("目標應有 Player 元件")
            .set_criminal(true);
        run_notoriety_sync(&mut world);

        assert_eq!(
            world
                .get::<UoAppearance>(target_entity)
                .expect("目標應有 UoAppearance")
                .notoriety,
            Notoriety::Criminal.as_u8()
        );
        assert_eq!(
            drain_notoriety_updates(&mut rx_target),
            vec![(1001, Notoriety::Criminal.as_u8())]
        );
        assert_eq!(
            drain_notoriety_updates(&mut rx_near),
            vec![(1001, Notoriety::Criminal.as_u8())]
        );
        assert!(drain_notoriety_updates(&mut rx_far).is_empty());
        assert!(drain_notoriety_updates(&mut rx_other_map).is_empty());

        // 2) 超過紅名門檻 -> 轉為紅名 (0x06)
        world
            .get_mut::<Player>(target_entity)
            .expect("目標應有 Player 元件")
            .set_murder_counts(DEFAULT_MURDER_COUNT_THRESHOLD);
        run_notoriety_sync(&mut world);

        assert_eq!(
            world
                .get::<UoAppearance>(target_entity)
                .expect("目標應有 UoAppearance")
                .notoriety,
            Notoriety::Murderer.as_u8()
        );
        assert_eq!(
            drain_notoriety_updates(&mut rx_near),
            vec![(1001, Notoriety::Murderer.as_u8())]
        );
        assert_eq!(
            drain_notoriety_updates(&mut rx_target),
            vec![(1001, Notoriety::Murderer.as_u8())]
        );

        // 3) 若狀態未實質變更，不應重複推送
        run_notoriety_sync(&mut world);
        assert!(drain_notoriety_updates(&mut rx_near).is_empty());

        // 4) 清除罪犯與殺人數 -> 回復藍名 (0x01)
        {
            let mut player = world
                .get_mut::<Player>(target_entity)
                .expect("目標應有 Player 元件");
            player.set_criminal(false);
            player.set_murder_counts(0);
        }
        run_notoriety_sync(&mut world);

        assert_eq!(
            drain_notoriety_updates(&mut rx_near),
            vec![(1001, Notoriety::Innocent.as_u8())]
        );
    }

    fn setup_full_notoriety_world() -> (World, NetToEcsSender, Schedule) {
        let (mut world, sender) = setup_world();
        world.init_resource::<Messages<OffensiveActionEvent>>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.insert_resource(bevy_time::Time::<()>::default());

        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                process_offensive_actions_system,
                process_player_kills_system,
                update_notoriety_timers_system,
                notoriety_sync_system,
            )
                .chain(),
        );
        (world, sender, schedule)
    }

    fn advance_world_time(world: &mut World, secs: f32) {
        world
            .resource_mut::<bevy_time::Time<()>>()
            .advance_by(std::time::Duration::from_secs_f32(secs));
    }

    #[test]
    fn offensive_actions_turn_blue_attacker_grey_and_recover_after_cooldown() {
        for kind in [
            crate::core::ecs::events::OffensiveActionKind::Attack,
            crate::core::ecs::events::OffensiveActionKind::Stealing,
            crate::core::ecs::events::OffensiveActionKind::HarmfulSpell,
        ] {
            let (mut world, sender, mut schedule) = setup_full_notoriety_world();
            world.insert_resource(NotorietyConfig {
                criminal_duration_secs: 10.0,
                ..Default::default()
            });

            let mut rx_actor = join_player(&mut world, &sender, 2001, 100, 100, 0);
            let mut rx_victim = join_player(&mut world, &sender, 2002, 104, 100, 0);
            drain_notoriety_updates(&mut rx_actor);
            drain_notoriety_updates(&mut rx_victim);

            let actor = find_player_entity(&mut world, 2001);
            let victim = find_player_entity(&mut world, 2002);

            world
                .resource_mut::<Messages<OffensiveActionEvent>>()
                .write(OffensiveActionEvent {
                    actor,
                    target: victim,
                    kind,
                    timestamp: std::time::Instant::now(),
                });

            schedule.run(&mut world);

            assert!(
                world
                    .get::<Player>(actor)
                    .expect("攻擊者應有 Player")
                    .is_criminal()
            );
            assert!(world.get::<CriminalTimer>(actor).is_some());
            assert_eq!(
                drain_notoriety_updates(&mut rx_victim),
                vec![(2001, Notoriety::Criminal.as_u8())]
            );

            // 未到期前維持灰名
            advance_world_time(&mut world, 5.0);
            schedule.run(&mut world);
            assert!(
                world
                    .get::<Player>(actor)
                    .expect("攻擊者應有 Player")
                    .is_criminal()
            );
            assert!(drain_notoriety_updates(&mut rx_victim).is_empty());

            // 冷卻到期後自動恢復藍名
            advance_world_time(&mut world, 5.0);
            schedule.run(&mut world);
            assert!(
                !world
                    .get::<Player>(actor)
                    .expect("攻擊者應有 Player")
                    .is_criminal()
            );
            assert!(world.get::<CriminalTimer>(actor).is_none());
            assert_eq!(
                drain_notoriety_updates(&mut rx_victim),
                vec![(2001, Notoriety::Innocent.as_u8())]
            );
        }
    }

    #[test]
    fn self_defense_against_aggressor_does_not_flag_criminal_or_add_murder() {
        let (mut world, sender, mut schedule) = setup_full_notoriety_world();
        let mut rx_a = join_player(&mut world, &sender, 3001, 100, 100, 0);
        let mut rx_b = join_player(&mut world, &sender, 3002, 102, 100, 0);
        drain_notoriety_updates(&mut rx_a);
        drain_notoriety_updates(&mut rx_b);

        let a = find_player_entity(&mut world, 3001);
        let b = find_player_entity(&mut world, 3002);

        // A 主動攻擊無辜藍名 B -> A 轉灰名，B 取得對 A 的自衛權
        world
            .resource_mut::<Messages<OffensiveActionEvent>>()
            .write(OffensiveActionEvent {
                actor: a,
                target: b,
                kind: crate::core::ecs::events::OffensiveActionKind::Attack,
                timestamp: std::time::Instant::now(),
            });
        schedule.run(&mut world);

        assert!(world.get::<Player>(a).expect("A 應有 Player").is_criminal());
        assert!(!world.get::<Player>(b).expect("B 應有 Player").is_criminal());

        // B 反擊並擊殺 A -> 屬於合法自衛，B 不轉灰且不加 MurderCount
        world
            .resource_mut::<Messages<OffensiveActionEvent>>()
            .write(OffensiveActionEvent {
                actor: b,
                target: a,
                kind: crate::core::ecs::events::OffensiveActionKind::Attack,
                timestamp: std::time::Instant::now(),
            });
        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: a,
                killer: Some(b),
                timestamp: std::time::Instant::now(),
            });
        schedule.run(&mut world);

        let b_player = world.get::<Player>(b).expect("B 應有 Player");
        assert!(!b_player.is_criminal());
        assert_eq!(b_player.murder_counts(), 0);
    }

    #[test]
    fn killing_innocent_accumulates_murder_counts_turns_red_and_decays() {
        let (mut world, sender, mut schedule) = setup_full_notoriety_world();
        world.insert_resource(NotorietyConfig {
            murder_count_threshold: 2,
            criminal_duration_secs: 60.0,
            murder_decay_interval_secs: 100.0,
            murder_karma_penalty: 500,
            criminal_karma_penalty: 0,
            ..NotorietyConfig::default()
        });

        let mut rx_killer = join_player(&mut world, &sender, 4001, 100, 100, 0);
        let mut rx_victim1 = join_player(&mut world, &sender, 4002, 103, 100, 0);
        let mut rx_victim2 = join_player(&mut world, &sender, 4003, 104, 100, 0);
        let mut rx_observer = join_player(&mut world, &sender, 4004, 105, 100, 0);

        drain_notoriety_updates(&mut rx_killer);
        drain_notoriety_updates(&mut rx_victim1);
        drain_notoriety_updates(&mut rx_victim2);
        drain_notoriety_updates(&mut rx_observer);

        let killer = find_player_entity(&mut world, 4001);
        let victim1 = find_player_entity(&mut world, 4002);
        let victim2 = find_player_entity(&mut world, 4003);

        // 第 1 殺：未達門檻（1 < 2），維持灰名（因同時犯罪）且扣 Karma 500
        world
            .resource_mut::<Messages<OffensiveActionEvent>>()
            .write(OffensiveActionEvent {
                actor: killer,
                target: victim1,
                kind: crate::core::ecs::events::OffensiveActionKind::Attack,
                timestamp: std::time::Instant::now(),
            });
        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: victim1,
                killer: Some(killer),
                timestamp: std::time::Instant::now(),
            });
        schedule.run(&mut world);

        {
            let kp = world.get::<Player>(killer).expect("殺手應有 Player");
            assert_eq!(kp.murder_counts(), 1);
            assert_eq!(kp.karma(), -500);
            assert!(kp.is_criminal());
        }
        assert_eq!(
            drain_notoriety_updates(&mut rx_observer),
            vec![(4001, Notoriety::Criminal.as_u8())]
        );

        // 第 2 殺：達到門檻（2 >= 2），自動轉紅名 (0x06)
        world
            .resource_mut::<Messages<OffensiveActionEvent>>()
            .write(OffensiveActionEvent {
                actor: killer,
                target: victim2,
                kind: crate::core::ecs::events::OffensiveActionKind::Attack,
                timestamp: std::time::Instant::now(),
            });
        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: victim2,
                killer: Some(killer),
                timestamp: std::time::Instant::now(),
            });
        schedule.run(&mut world);

        {
            let kp = world.get::<Player>(killer).expect("殺手應有 Player");
            assert_eq!(kp.murder_counts(), 2);
            assert_eq!(kp.karma(), -1000);
        }
        assert_eq!(
            drain_notoriety_updates(&mut rx_observer),
            vec![(4001, Notoriety::Murderer.as_u8())]
        );

        // 推進 100 秒：罪犯冷卻到期 (60s) 且衰減 1 點 MurderCount (2 -> 1)，低於門檻恢復藍名
        advance_world_time(&mut world, 100.0);
        schedule.run(&mut world);

        {
            let kp = world.get::<Player>(killer).expect("殺手應有 Player");
            assert_eq!(kp.murder_counts(), 1);
            assert!(!kp.is_criminal());
        }
        assert_eq!(
            drain_notoriety_updates(&mut rx_observer),
            vec![(4001, Notoriety::Innocent.as_u8())]
        );

        // 再推進 100 秒：MurderCount 歸零並移除衰減計時器
        advance_world_time(&mut world, 100.0);
        schedule.run(&mut world);
        assert_eq!(
            world
                .get::<Player>(killer)
                .expect("殺手應有 Player")
                .murder_counts(),
            0
        );
        assert!(world.get::<MurderDecayTimer>(killer).is_none());
    }

    #[test]
    fn combat_attack_system_emits_offensive_action_and_flags_attacker_grey() {
        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, CombatStats, Combatant, combat_attack_system,
        };

        let (mut world, sender) = setup_world();
        world.init_resource::<Messages<OffensiveActionEvent>>();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.init_resource::<Messages<crate::core::ecs::events::DamageEvent>>();
        world.init_resource::<Messages<crate::core::ecs::events::MonsterAggroEvent>>();
        world.init_resource::<Messages<crate::core::ecs::events::SkillUsedEvent>>();
        world.insert_resource(bevy_time::Time::<()>::default());

        let mut rx_attacker = join_player(&mut world, &sender, 5001, 100, 100, 0);
        let mut rx_defender = join_player(&mut world, &sender, 5002, 101, 100, 0);
        drain_notoriety_updates(&mut rx_attacker);
        drain_notoriety_updates(&mut rx_defender);

        let attacker = find_player_entity(&mut world, 5001);
        let defender = find_player_entity(&mut world, 5002);

        world.entity_mut(attacker).insert((
            Combatant,
            CombatStats::default(),
            CombatState {
                attack_cooldown: std::time::Duration::ZERO,
                ..Default::default()
            },
            AttackTarget { target: defender },
        ));
        world.entity_mut(defender).insert((
            Combatant,
            CombatStats::default(),
            CombatState::default(),
        ));

        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                combat_attack_system,
                process_offensive_actions_system,
                process_player_kills_system,
                update_notoriety_timers_system,
                notoriety_sync_system,
            )
                .chain(),
        );
        schedule.run(&mut world);

        assert!(
            world
                .get::<Player>(attacker)
                .expect("攻擊者應有 Player")
                .is_criminal()
        );
        assert_eq!(
            drain_notoriety_updates(&mut rx_defender),
            vec![(5001, Notoriety::Criminal.as_u8())]
        );
    }

    #[test]
    fn compute_notoriety_with_guild_handles_ally_enemy_and_precedence() {
        assert_eq!(
            compute_notoriety_with_guild(
                Notoriety::Innocent,
                GuildNotorietyRelation::SameGuildOrAlly,
                false
            ),
            Notoriety::Ally
        );
        assert_eq!(
            compute_notoriety_with_guild(Notoriety::Innocent, GuildNotorietyRelation::War, false),
            Notoriety::Enemy
        );
        assert_eq!(
            compute_notoriety_with_guild(
                Notoriety::Murderer,
                GuildNotorietyRelation::SameGuildOrAlly,
                false
            ),
            Notoriety::Murderer
        );
        assert_eq!(
            compute_notoriety_with_guild(Notoriety::Murderer, GuildNotorietyRelation::War, true),
            Notoriety::Enemy
        );
        assert_eq!(
            compute_notoriety_with_guild(
                Notoriety::Invulnerable,
                GuildNotorietyRelation::War,
                true
            ),
            Notoriety::Invulnerable
        );
    }
}
