//! Fame／Karma 增減結算與稱號（Title）對照系統（`T-02-11`）。
//!
//! 負責處理：
//! 1. 擊殺怪物／目標、完成事件與玩家死亡時的 `Fame` / `Karma` 增減結算（含防溢位飽和夾逼）。
//! 2. 依當前 `Fame` 與 `Karma` 區間查表得出對應角色稱號（Title）。
//! 3. 提供 Bevy ECS `player_death_fame_karma_system` 以在玩家死亡事件觸發時自動扣除名聲。

use std::time::Instant;

use bevy_ecs::prelude::*;

use crate::core::ecs::components::{FAME_MAX, FAME_MIN, KARMA_MAX, KARMA_MIN, Player};
use crate::core::ecs::events::{EntityDiedEvent, FameKarmaChangeReason, FameKarmaChangedEvent};

/// 預設單次擊殺獲得 Fame 上限（`[待確認規格]`）。
pub const DEFAULT_MAX_FAME_GAIN_PER_KILL: i32 = 100;

/// 預設單次擊殺增減 Karma 上限（`[待確認規格]`）。
pub const DEFAULT_MAX_KARMA_DELTA_PER_KILL: i32 = 100;

/// 預設玩家死亡扣除 Fame 比例（萬分比 `bps`，`1000` = 10%；`[待確認規格]`）。
pub const DEFAULT_FAME_DEATH_LOSS_BPS: u32 = 1_000;

/// 預設玩家死亡扣除 Karma 比例（萬分比 `bps`，`0` = 不因死亡扣除；`[待確認規格]`）。
pub const DEFAULT_KARMA_DEATH_LOSS_BPS: u32 = 0;

/// 萬分比基數（100% = 10_000）。
const BPS_DENOMINATOR: i64 = 10_000;

/// Fame / Karma 結算設定資源（`[待確認規格]`）。
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FameKarmaConfig {
    /// 單次擊殺可獲得的最大 Fame 增量（`[待確認規格]`）。
    pub max_fame_gain_per_kill: i32,
    /// 單次擊殺可增減的最大 Karma 絕對值（`[待確認規格]`）。
    pub max_karma_delta_per_kill: i32,
    /// 玩家死亡時扣除 Fame 的萬分比（例如 `1000` 代表扣除 10%；`[待確認規格]`）。
    pub fame_death_loss_bps: u32,
    /// 玩家死亡時正 Karma 向 0 衰減的萬分比（例如 `0` 代表不扣；`[待確認規格]`）。
    pub karma_death_loss_bps: u32,
}

impl Default for FameKarmaConfig {
    fn default() -> Self {
        Self {
            max_fame_gain_per_kill: DEFAULT_MAX_FAME_GAIN_PER_KILL,
            max_karma_delta_per_kill: DEFAULT_MAX_KARMA_DELTA_PER_KILL,
            fame_death_loss_bps: DEFAULT_FAME_DEATH_LOSS_BPS,
            karma_death_loss_bps: DEFAULT_KARMA_DEATH_LOSS_BPS,
        }
    }
}

/// 被擊殺目標的名聲／善惡權重描述。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KillTargetProfile {
    /// 目標 Fame 權重（大於 0 時擊殺可獲得 Fame；`[待確認規格]`）。
    pub fame: i32,
    /// 目標 Karma 傾向（負數代表邪惡，擊殺可加 Karma；正數代表善良，擊殺會扣 Karma；`[待確認規格]`）。
    pub karma: i32,
}

/// 單次 Fame / Karma 結算結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FameKarmaSettlement {
    /// 結算前 Fame。
    pub old_fame: i32,
    /// 結算後 Fame（已夾逼至 `[FAME_MIN, FAME_MAX]`）。
    pub new_fame: i32,
    /// 實際生效的 Fame 變化量（`new_fame - old_fame`）。
    pub fame_delta: i32,
    /// 結算前 Karma。
    pub old_karma: i32,
    /// 結算後 Karma（已夾逼至 `[KARMA_MIN, KARMA_MAX]`）。
    pub new_karma: i32,
    /// 實際生效的 Karma 變化量（`new_karma - old_karma`）。
    pub karma_delta: i32,
}

/// Fame 區間下限門檻（共 5 階，`[待確認規格]`：對標 ServUO `Titles` 概念）。
const FAME_TIER_THRESHOLDS: [i32; 5] = [0, 1_250, 2_500, 5_000, 10_000];

/// Karma 區間上界門檻（共 11 階由極惡到極善，`[待確認規格]`）。
/// 前 10 個值為上界（含），超過最後一個上界則落入第 11 階（極善）。
const KARMA_TIER_UPPER_BOUNDS: [i32; 10] = [
    -10_001, -5_000, -2_500, -1_250, -625, 624, 1_249, 2_499, 4_999, 9_999,
];

/// Fame × Karma 稱號對照表（男性／預設格式；`[待確認規格]`）。
/// 維度：`[karma_tier (0..11)][fame_tier (0..5)]`。
const TITLE_MATRIX_MALE: [[&str; 5]; 11] = [
    // Karma < -10_000
    ["Outcast", "Wretched", "Nefarious", "Dread", "Dread Lord"],
    // -10_000 ..= -5_000
    ["Despicable", "Dastardly", "Wicked", "Evil", "Evil Lord"],
    // -4_999 ..= -2_500
    ["Scoundrel", "Malicious", "Vile", "Villainous", "Dark Lord"],
    // -2_499 ..= -1_250
    [
        "Unsavory",
        "Dishonorable",
        "Ignoble",
        "Sinister",
        "Sinister Lord",
    ],
    // -1_249 ..= -625
    [
        "Rude",
        "Disreputable",
        "Notorious",
        "Infamous",
        "Dishonorable Lord",
    ],
    // -624 ..= 624 (中立)
    ["", "Notable", "Prominent", "Renowned", "Lord"],
    // 625 ..= 1_249
    [
        "Fair",
        "Upstanding",
        "Reputable",
        "Distinguished",
        "Eminent",
    ],
    // 1_250 ..= 2_499
    ["Kind", "Respectable", "Proper", "Eminent", "Noble"],
    // 2_500 ..= 4_999
    ["Good", "Honorable", "Admirable", "Noble", "Illustrious"],
    // 5_000 ..= 9_999
    ["Honest", "Commendable", "Famed", "Illustrious", "Glorious"],
    // >= 10_000
    [
        "Trustworthy",
        "Estimable",
        "Great",
        "Glorious",
        "Glorious Lord",
    ],
];

/// Fame × Karma 稱號對照表（女性格式；`[待確認規格]`）。
const TITLE_MATRIX_FEMALE: [[&str; 5]; 11] = [
    ["Outcast", "Wretched", "Nefarious", "Dread", "Dread Lady"],
    ["Despicable", "Dastardly", "Wicked", "Evil", "Evil Lady"],
    ["Scoundrel", "Malicious", "Vile", "Villainous", "Dark Lady"],
    [
        "Unsavory",
        "Dishonorable",
        "Ignoble",
        "Sinister",
        "Sinister Lady",
    ],
    [
        "Rude",
        "Disreputable",
        "Notorious",
        "Infamous",
        "Dishonorable Lady",
    ],
    ["", "Notable", "Prominent", "Renowned", "Lady"],
    [
        "Fair",
        "Upstanding",
        "Reputable",
        "Distinguished",
        "Eminent",
    ],
    ["Kind", "Respectable", "Proper", "Eminent", "Noble"],
    ["Good", "Honorable", "Admirable", "Noble", "Illustrious"],
    ["Honest", "Commendable", "Famed", "Illustrious", "Glorious"],
    [
        "Trustworthy",
        "Estimable",
        "Great",
        "Glorious",
        "Glorious Lady",
    ],
];

/// 取得 Fame 對應階級索引（`0..=4`）。
pub fn fame_tier_index(fame: i32) -> usize {
    let clamped = fame.clamp(FAME_MIN, FAME_MAX);
    let mut tier = 0;
    for (idx, &threshold) in FAME_TIER_THRESHOLDS.iter().enumerate() {
        if clamped >= threshold {
            tier = idx;
        }
    }
    tier
}

/// 取得 Karma 對應階級索引（`0..=10`）。
pub fn karma_tier_index(karma: i32) -> usize {
    let clamped = karma.clamp(KARMA_MIN, KARMA_MAX);
    for (idx, &upper) in KARMA_TIER_UPPER_BOUNDS.iter().enumerate() {
        if clamped <= upper {
            return idx;
        }
    }
    KARMA_TIER_UPPER_BOUNDS.len()
}

/// 依當前 Fame 與 Karma 查表得出角色稱號（預設男性／通用格式，`[待確認規格]`）。
pub fn compute_fame_karma_title(fame: i32, karma: i32) -> &'static str {
    compute_fame_karma_title_with_gender(fame, karma, false)
}

/// 依當前 Fame、Karma 與性別查表得出角色稱號（`[待確認規格]`）。
pub fn compute_fame_karma_title_with_gender(
    fame: i32,
    karma: i32,
    is_female: bool,
) -> &'static str {
    let fame_idx = fame_tier_index(fame);
    let karma_idx = karma_tier_index(karma);
    if is_female {
        TITLE_MATRIX_FEMALE[karma_idx][fame_idx]
    } else {
        TITLE_MATRIX_MALE[karma_idx][fame_idx]
    }
}

/// 將稱號與角色名稱組合為完整顯示名稱（無稱號時僅回傳角色名）。
pub fn format_character_title(
    character_name: &str,
    fame: i32,
    karma: i32,
    is_female: bool,
) -> String {
    let title = compute_fame_karma_title_with_gender(fame, karma, is_female);
    if title.is_empty() {
        character_name.to_string()
    } else {
        format!("{title} {character_name}")
    }
}

/// 計算擊殺目標時的 Fame 增量（`[待確認規格]`）。
///
/// 採遞減公式：當玩家當前 Fame 越高、越接近或超過目標權重時，獲得的 Fame 越少。
pub fn compute_kill_fame_delta(current_fame: i32, target_fame: i32, max_gain_per_kill: i32) -> i32 {
    if target_fame <= 0 || max_gain_per_kill <= 0 {
        return 0;
    }
    let current = current_fame.clamp(FAME_MIN, FAME_MAX) as i64;
    if current >= FAME_MAX as i64 {
        return 0;
    }
    let target = target_fame as i64;
    let effective_diff = target - (current / 2);
    if effective_diff <= 0 {
        return 0;
    }
    let scaled = (effective_diff / 100).max(1);
    let capped = scaled.min(max_gain_per_kill as i64);
    let headroom = (FAME_MAX as i64) - current;
    capped.min(headroom).max(0) as i32
}

/// 計算擊殺目標時的 Karma 增減量（`[待確認規格]`）。
///
/// - 擊殺邪惡目標（`target_karma < 0`）：增加正 Karma，且在玩家 Karma 已高於目標絕對值時減半遞減。
/// - 擊殺善良目標（`target_karma > 0`）：扣除 Karma（回傳負值）。
/// - 擊殺中立目標（`target_karma == 0`）：回傳 `0`。
pub fn compute_kill_karma_delta(
    current_karma: i32,
    target_karma: i32,
    max_delta_per_kill: i32,
) -> i32 {
    if target_karma == 0 || max_delta_per_kill <= 0 {
        return 0;
    }
    let current = current_karma.clamp(KARMA_MIN, KARMA_MAX) as i64;
    let max_delta = max_delta_per_kill as i64;

    if target_karma < 0 {
        // 擊殺邪惡目標 -> 增加 Karma
        let abs_target = (target_karma as i64).saturating_abs();
        let raw_gain = if current >= abs_target {
            (abs_target / 200).max(1)
        } else {
            (abs_target / 100).max(1)
        };
        let capped = raw_gain.min(max_delta);
        let headroom = (KARMA_MAX as i64) - current;
        capped.min(headroom).max(0) as i32
    } else {
        // 擊殺善良目標 -> 扣除 Karma
        let target = target_karma as i64;
        let raw_loss = (target / 50).max(1).min(max_delta);
        let headroom = current - (KARMA_MIN as i64);
        -(raw_loss.min(headroom).max(0) as i32)
    }
}

/// 安全套用指定的 Fame / Karma 增減量至 `Player`（用於完成事件、任務或直接獎懲），保證無溢位。
pub fn settle_event_fame_karma(
    player: &mut Player,
    fame_delta: i32,
    karma_delta: i32,
) -> FameKarmaSettlement {
    let old_fame = player.fame();
    let old_karma = player.karma();

    let next_fame = (old_fame as i64)
        .saturating_add(fame_delta as i64)
        .clamp(FAME_MIN as i64, FAME_MAX as i64) as i32;
    let next_karma = (old_karma as i64)
        .saturating_add(karma_delta as i64)
        .clamp(KARMA_MIN as i64, KARMA_MAX as i64) as i32;

    let new_fame = player.set_fame(next_fame);
    let new_karma = player.set_karma(next_karma);

    FameKarmaSettlement {
        old_fame,
        new_fame,
        fame_delta: new_fame - old_fame,
        old_karma,
        new_karma,
        karma_delta: new_karma - old_karma,
    }
}

/// 結算擊殺怪物／目標後的 Fame 與 Karma 增減。
pub fn settle_kill_fame_karma(
    player: &mut Player,
    target: KillTargetProfile,
    config: &FameKarmaConfig,
) -> FameKarmaSettlement {
    let fame_delta =
        compute_kill_fame_delta(player.fame(), target.fame, config.max_fame_gain_per_kill);
    let karma_delta = compute_kill_karma_delta(
        player.karma(),
        target.karma,
        config.max_karma_delta_per_kill,
    );
    settle_event_fame_karma(player, fame_delta, karma_delta)
}

/// 計算玩家死亡時的 Fame 與 Karma 扣除量並套用（`[待確認規格]`）。
///
/// - Fame：依 `fame_death_loss_bps` 比例扣除（當 `old_fame > 0` 且比例 `> 0` 時至少扣除 1）。
/// - Karma：僅在 `karma_death_loss_bps > 0` 且 `old_karma > 0` 時向 0 扣除。
pub fn settle_player_death_fame_karma(
    player: &mut Player,
    config: &FameKarmaConfig,
) -> FameKarmaSettlement {
    let old_fame = player.fame();
    let old_karma = player.karma();

    let fame_loss = if old_fame > 0 && config.fame_death_loss_bps > 0 {
        let bps = (config.fame_death_loss_bps as i64).min(BPS_DENOMINATOR);
        let computed = ((old_fame as i64) * bps) / BPS_DENOMINATOR;
        computed.max(1).min(old_fame as i64) as i32
    } else {
        0
    };

    let karma_loss = if old_karma > 0 && config.karma_death_loss_bps > 0 {
        let bps = (config.karma_death_loss_bps as i64).min(BPS_DENOMINATOR);
        let computed = ((old_karma as i64) * bps) / BPS_DENOMINATOR;
        computed.max(1).min(old_karma as i64) as i32
    } else {
        0
    };

    settle_event_fame_karma(player, -fame_loss, -karma_loss)
}

/// Bevy ECS 系統：監聽 `EntityDiedEvent`，對死亡的玩家套用 Fame／Karma 死亡扣除。
pub fn player_death_fame_karma_system(
    mut died_events: MessageReader<EntityDiedEvent>,
    config: Option<Res<FameKarmaConfig>>,
    mut players: Query<&mut Player>,
    mut fk_events: Option<ResMut<bevy_ecs::message::Messages<FameKarmaChangedEvent>>>,
) {
    let cfg = config.map_or_else(FameKarmaConfig::default, |c| *c);
    let now = Instant::now();
    for event in died_events.read() {
        if let Ok(mut player) = players.get_mut(event.entity) {
            let settlement = settle_player_death_fame_karma(&mut player, &cfg);
            if (settlement.fame_delta != 0 || settlement.karma_delta != 0)
                && let Some(ref mut writer) = fk_events
            {
                writer.write(FameKarmaChangedEvent {
                    entity: event.entity,
                    fame_delta: settlement.fame_delta,
                    karma_delta: settlement.karma_delta,
                    new_fame: settlement.new_fame,
                    new_karma: settlement.new_karma,
                    reason: FameKarmaChangeReason::Death,
                    timestamp: now,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn title_lookup_maps_all_fame_and_karma_tiers() {
        // 中立低名聲無稱號
        assert_eq!(compute_fame_karma_title(0, 0), "");
        assert_eq!(compute_fame_karma_title(1_249, 624), "");

        // 最高階善良 / 邪惡 / 中立稱號與性別差異
        assert_eq!(compute_fame_karma_title(10_000, 10_000), "Glorious Lord");
        assert_eq!(
            compute_fame_karma_title_with_gender(10_000, 10_000, true),
            "Glorious Lady"
        );
        assert_eq!(compute_fame_karma_title(10_000, -10_001), "Dread Lord");
        assert_eq!(
            compute_fame_karma_title_with_gender(10_000, -10_001, true),
            "Dread Lady"
        );
        assert_eq!(compute_fame_karma_title(10_000, 0), "Lord");
        assert_eq!(
            compute_fame_karma_title_with_gender(10_000, 0, true),
            "Lady"
        );

        // 中階交叉組合
        assert_eq!(compute_fame_karma_title(2_500, 2_500), "Admirable");
        assert_eq!(compute_fame_karma_title(5_000, -5_000), "Evil");
        assert_eq!(compute_fame_karma_title(1_250, -625), "Disreputable");

        // 角色名稱格式化
        assert_eq!(format_character_title("Ardor", 0, 0, false), "Ardor");
        assert_eq!(
            format_character_title("Ardor", 10_000, 10_000, false),
            "Glorious Lord Ardor"
        );
    }

    #[test]
    fn title_lookup_clamps_out_of_range_values() {
        assert_eq!(compute_fame_karma_title(i32::MIN, i32::MIN), "Outcast");
        assert_eq!(
            compute_fame_karma_title(i32::MAX, i32::MAX),
            "Glorious Lord"
        );
    }

    #[test]
    fn kill_settlement_updates_fame_and_karma_with_diminishing_returns() {
        let cfg = FameKarmaConfig::default();
        let mut player = Player::default();
        let evil_boss = KillTargetProfile {
            fame: 8_000,
            karma: -8_000,
        };

        let res = settle_kill_fame_karma(&mut player, evil_boss, &cfg);
        assert_eq!(res.fame_delta, 80);
        assert_eq!(res.karma_delta, 80);
        assert_eq!(player.fame(), 80);
        assert_eq!(player.karma(), 80);

        // 當玩家 Fame 已遠高於目標兩倍時不再獲得 Fame
        player.set_fame(20_000);
        let weak_mob = KillTargetProfile {
            fame: 500,
            karma: -500,
        };
        let res2 = settle_kill_fame_karma(&mut player, weak_mob, &cfg);
        assert_eq!(res2.fame_delta, 0);
        assert_eq!(res2.karma_delta, 5);
    }

    #[test]
    fn kill_good_target_reduces_karma_without_underflow() {
        let cfg = FameKarmaConfig::default();
        let mut player = Player {
            karma: KARMA_MIN + 3,
            ..Player::default()
        };
        let innocent = KillTargetProfile {
            fame: 0,
            karma: 5_000,
        };

        let res = settle_kill_fame_karma(&mut player, innocent, &cfg);
        assert_eq!(res.karma_delta, -3);
        assert_eq!(player.karma(), KARMA_MIN);
    }

    #[test]
    fn event_settlement_prevents_overflow_and_underflow() {
        let mut player = Player {
            fame: FAME_MAX - 10,
            karma: KARMA_MAX - 5,
            ..Player::default()
        };

        let gain = settle_event_fame_karma(&mut player, i32::MAX, i32::MAX);
        assert_eq!(gain.new_fame, FAME_MAX);
        assert_eq!(gain.fame_delta, 10);
        assert_eq!(gain.new_karma, KARMA_MAX);
        assert_eq!(gain.karma_delta, 5);

        let loss = settle_event_fame_karma(&mut player, i32::MIN, i32::MIN);
        assert_eq!(loss.new_fame, FAME_MIN);
        assert_eq!(loss.new_karma, KARMA_MIN);
    }

    #[test]
    fn player_death_deducts_fame_and_optional_karma_safely() {
        let cfg = FameKarmaConfig {
            fame_death_loss_bps: 1_000, // 10%
            karma_death_loss_bps: 500,  // 5%
            ..FameKarmaConfig::default()
        };
        let mut player = Player {
            fame: 1_000,
            karma: 2_000,
            ..Player::default()
        };

        let res = settle_player_death_fame_karma(&mut player, &cfg);
        assert_eq!(res.fame_delta, -100);
        assert_eq!(res.karma_delta, -100);
        assert_eq!(player.fame(), 900);
        assert_eq!(player.karma(), 1_900);

        // Fame 為 0 且 Karma 為負時不扣除
        let mut evil_zero = Player {
            fame: 0,
            karma: -500,
            ..Player::default()
        };
        let res2 = settle_player_death_fame_karma(&mut evil_zero, &cfg);
        assert_eq!(res2.fame_delta, 0);
        assert_eq!(res2.karma_delta, 0);
        assert_eq!(evil_zero.fame(), 0);
        assert_eq!(evil_zero.karma(), -500);
    }

    #[test]
    fn ecs_player_death_system_applies_death_penalty() {
        let mut world = World::new();
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.insert_resource(FameKarmaConfig::default());

        let player_entity = world
            .spawn(Player {
                fame: 5_000,
                karma: 1_000,
                ..Player::default()
            })
            .id();

        world.write_message(EntityDiedEvent {
            entity: player_entity,
            killer: None,
            timestamp: Instant::now(),
        });

        let mut schedule = Schedule::default();
        schedule.add_systems(player_death_fame_karma_system);
        schedule.run(&mut world);

        let updated = world
            .get::<Player>(player_entity)
            .expect("player entity must exist");
        assert_eq!(updated.fame(), 4_500);
        assert_eq!(updated.karma(), 1_000);
    }
}
