//! 治療師復活費用、新手期判定與每日一次免費復活額度（T-02-17）
//!
//! 規則摘要：
//! - **新手期（Young）**：技能總和未超過 [`YOUNG_MAX_TOTAL_SKILL`] 且單項技能未超過
//!   [`YOUNG_MAX_SINGLE_SKILL`] 時視為新手期；治療師復活完全免費，且不消耗每日額度。
//! - **非新手期**：每個自然日（UTC+8 `00:00` 重置）提供 1 次免費復活；今日額度用畢後，
//!   改由角色銀行箱扣除 [`DEFAULT_RESURRECTION_FEE`] 金幣；銀行餘額不足時回傳
//!   [`ResurrectionFeeError::InsufficientBankFunds`]，並附上距離下次免費重置的秒數。
//! - 已使用之免費復活日期儲存於 [`ResurrectionQuota`] 組件，經
//!   `persistence::entity_repository` 的 `ResurrectionQuota` 序列化器持久化至 SQLite。
//!
//! ## `[待確認規格]`
//! - 復活費用金額（目前預設 100 金幣）、新手門檻（`700.0` / `80.0`）與重置時區偏移
//!   （UTC+8）皆已常數化，可依營運規則調整。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bevy_ecs::prelude::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::ecs::components::Player;
use crate::core::ecs::systems::skill::SkillSet;
use crate::core::item_network::{bank_box_gold, bank_box_spend_gold};
use crate::core::network_bridge::{EcsNetworkBridge, EcsToNetEvent, SessionLink};
use crate::network::codec::UoPacket;

/// 新手期判定：技能總和上限（超過即為非新手期）。
pub const YOUNG_MAX_TOTAL_SKILL: f32 = 700.0;

/// 新手期判定：單項技能上限（超過即為非新手期）。
pub const YOUNG_MAX_SINGLE_SKILL: f32 = 80.0;

/// 非新手期復活費用（由銀行箱扣除之金幣）。
pub const DEFAULT_RESURRECTION_FEE: u32 = 100;

/// 每日免費復活重置時區偏移（UTC+8，單位：秒）。
pub const FREE_RESURRECTION_RESET_OFFSET_SECS: i64 = 8 * 60 * 60;

/// 一日的秒數（自然日重置計算用）。
pub const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

/// 復活費用提示訊息色相（沿用系統訊息色）。
pub const RESURRECTION_SYSTEM_MESSAGE_HUE: u16 = 0x0035;

/// 銀行餘額不足後，暫時不再對同一玩家下發治療師復活 Gump 的冷卻時間。
pub const RESURRECTION_FEE_RETRY_COOLDOWN: Duration = Duration::from_secs(60);

/// 角色復活額度狀態（持久化至角色資料）。
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResurrectionQuota {
    /// 上一次使用每日免費復活的自然日編號（UTC+8 起算；`None` 代表從未使用）。
    pub last_free_day: Option<i64>,
}

/// 復活費用設定資源（供營運調整費用，未設定時採用 [`DEFAULT_RESURRECTION_FEE`]）。
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResurrectionFeeConfig {
    pub fee: u32,
}

impl Default for ResurrectionFeeConfig {
    fn default() -> Self {
        Self {
            fee: DEFAULT_RESURRECTION_FEE,
        }
    }
}

/// 復活費用暫時封鎖名單：銀行餘額不足時避免治療師每秒重複彈窗。
#[derive(Resource, Debug, Default)]
pub struct ResurrectionFeeBlocklist {
    blocked_until: HashMap<Entity, Instant>,
}

impl ResurrectionFeeBlocklist {
    /// 指定玩家目前是否仍在封鎖期內。
    pub fn is_blocked(&self, player: Entity, now: Instant) -> bool {
        self.blocked_until
            .get(&player)
            .is_some_and(|until| *until > now)
    }

    /// 將玩家加入暫時封鎖名單。
    pub fn block(&mut self, player: Entity, now: Instant, duration: Duration) {
        self.blocked_until.insert(player, now + duration);
    }

    /// 清除已過期的封鎖紀錄，避免長時間執行後累積。
    pub fn retain_active(&mut self, now: Instant) {
        self.blocked_until.retain(|_, until| *until > now);
    }

    /// 清除指定玩家的封鎖紀錄（登出／重登時避免殘留狀態阻擋首次詢問）。
    pub fn clear(&mut self, player: Entity) {
        self.blocked_until.remove(&player);
    }
}

/// 復活收費結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResurrectionCharge {
    /// 新手期：免費，且不消耗每日額度
    YoungFree,
    /// 非新手期：消耗今日免費額度
    DailyFree,
    /// 非新手期：今日額度已用，改由銀行扣費
    BankPaid { fee: u32, bank_remaining: u32 },
}

/// 復活收費失敗原因
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResurrectionFeeError {
    #[error(
        "銀行金幣不足：需要 {fee}，目前僅有 {available}，距下次免費重置尚有 {next_free_reset_secs} 秒"
    )]
    InsufficientBankFunds {
        fee: u32,
        available: u32,
        next_free_reset_secs: u64,
    },
}

/// 以技能總和與單項最高技能判定是否為新手期。
///
/// 僅當「技能總和 <= [`YOUNG_MAX_TOTAL_SKILL`]」且「單項技能 <= [`YOUNG_MAX_SINGLE_SKILL`]」
/// 時視為新手期；任一超過門檻即為非新手期。
pub fn is_young_by_skill_totals(total_skill: f32, max_single_skill: f32) -> bool {
    total_skill <= YOUNG_MAX_TOTAL_SKILL && max_single_skill <= YOUNG_MAX_SINGLE_SKILL
}

/// 由世界中的 [`SkillSet`] 或 [`Player::skills`] 取得 `(技能總和, 單項最高技能)`。
///
/// 優先採用 `SkillSet`；若不存在或為空，則退回 `Player::skills`（單位為 0.1，需除以 10）。
pub fn player_skill_totals(world: &World, player: Entity) -> (f32, f32) {
    if let Some(skill_set) = world.get::<SkillSet>(player) {
        let mut total = 0.0f32;
        let mut max_single = 0.0f32;
        for skill in skill_set.skills.values() {
            total += skill.value;
            max_single = max_single.max(skill.value);
        }
        if !skill_set.skills.is_empty() {
            return (total, max_single);
        }
    }

    if let Some(player_component) = world.get::<Player>(player) {
        let mut total = 0.0f32;
        let mut max_single = 0.0f32;
        for &(_, value) in &player_component.skills {
            let value = f32::from(value) / 10.0;
            total += value;
            max_single = max_single.max(value);
        }
        return (total, max_single);
    }

    (0.0, 0.0)
}

/// 判斷角色是否處於新手期。
pub fn is_young_player(world: &World, player: Entity) -> bool {
    let (total, max_single) = player_skill_totals(world, player);
    is_young_by_skill_totals(total, max_single)
}

/// 取得指定時間所屬的自然日編號（以 UTC+8 每日 `00:00` 為邊界）。
pub fn free_resurrection_day(now: DateTime<Utc>) -> i64 {
    (now.timestamp() + FREE_RESURRECTION_RESET_OFFSET_SECS).div_euclid(SECONDS_PER_DAY)
}

/// 距離下一次每日免費額度重置（UTC+8 `00:00`）的秒數。
pub fn seconds_until_next_daily_reset(now: DateTime<Utc>) -> u64 {
    let shifted = now.timestamp() + FREE_RESURRECTION_RESET_OFFSET_SECS;
    let elapsed_today = shifted.rem_euclid(SECONDS_PER_DAY);
    (SECONDS_PER_DAY - elapsed_today).max(0) as u64
}

/// 依現行狀態結算復活費用並套用副作用（扣除銀行金幣／消耗每日額度／寫入持久化日期）。
///
/// 呼叫端應先確認目標確實為鬼魂且符合復活前置條件；本函式僅處理費用與額度。
pub fn settle_resurrection_charge(
    world: &mut World,
    player: Entity,
    now: DateTime<Utc>,
) -> Result<ResurrectionCharge, ResurrectionFeeError> {
    if world.get_entity(player).is_err() {
        return Ok(ResurrectionCharge::YoungFree);
    }

    if is_young_player(world, player) {
        return Ok(ResurrectionCharge::YoungFree);
    }

    let today = free_resurrection_day(now);
    let last_free_day = world
        .get::<ResurrectionQuota>(player)
        .and_then(|quota| quota.last_free_day);

    if last_free_day != Some(today) {
        mark_daily_free_used(world, player, today);
        return Ok(ResurrectionCharge::DailyFree);
    }

    let fee = world
        .get_resource::<ResurrectionFeeConfig>()
        .map_or(DEFAULT_RESURRECTION_FEE, |config| config.fee);
    let available = bank_box_gold(world, player);

    if available < fee || !bank_box_spend_gold(world, player, fee) {
        return Err(ResurrectionFeeError::InsufficientBankFunds {
            fee,
            available,
            next_free_reset_secs: seconds_until_next_daily_reset(now),
        });
    }

    let bank_remaining = bank_box_gold(world, player);
    Ok(ResurrectionCharge::BankPaid {
        fee,
        bank_remaining,
    })
}

/// 將今日免費復活額度標記為已使用（不存在組件時自動補上以便持久化）。
fn mark_daily_free_used(world: &mut World, player: Entity, today: i64) {
    let mut entity_mut = world.entity_mut(player);
    match entity_mut.get_mut::<ResurrectionQuota>() {
        Some(mut quota) => quota.last_free_day = Some(today),
        None => {
            entity_mut.insert(ResurrectionQuota {
                last_free_day: Some(today),
            });
        }
    }
}

/// 向玩家下發繁體中文系統訊息（會話不存在時靜默略過）。
pub fn send_resurrection_system_message(world: &mut World, player: Entity, text: &str) {
    let Some(link) = world.get::<SessionLink>(player).copied() else {
        return;
    };
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };
    let packet = UoPacket::MessageUnicode {
        serial: 0xFFFF_FFFF,
        body_type: 0xFFFF,
        speech_type: 0,
        hue: RESURRECTION_SYSTEM_MESSAGE_HUE,
        font: 3,
        language: "ENU".to_string(),
        name: "System".to_string(),
        text: text.to_string(),
    };
    let _ = bridge.send_event(link.session_id, EcsToNetEvent::SendPacket(packet));
}

/// 將費用結算結果轉為玩家可見的提示文字（新手期與每日免費不顯示干擾訊息者回傳 `None`）。
pub fn charge_notice(charge: ResurrectionCharge) -> Option<String> {
    match charge {
        ResurrectionCharge::YoungFree => None,
        ResurrectionCharge::DailyFree => Some("本日免費復活已生效，未扣除銀行金幣。".to_string()),
        ResurrectionCharge::BankPaid {
            fee,
            bank_remaining,
        } => Some(format!(
            "已從銀行扣除 {fee} 金幣作為復活費用（銀行餘額：{bank_remaining}）。"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::inventory::Container;
    use crate::core::ecs::systems::skill::{Skill, SkillId};
    use crate::core::item_network::{BankBox, ITEM_ID_GOLD, ItemLocation};
    use chrono::TimeZone;

    fn spawn_player_with_skills(world: &mut World, values: &[(SkillId, f32)]) -> Entity {
        let player = world.spawn(Player::default()).id();
        let mut skill_set = SkillSet::default();
        for &(id, value) in values {
            let mut skill = Skill::new(id, "Test");
            skill.value = value;
            skill_set.add_skill(skill);
        }
        world.entity_mut(player).insert(skill_set);
        player
    }

    fn spawn_bank_on_player(world: &mut World, player: Entity, gold: u16) -> Entity {
        let bank_container = world.spawn(Container::default()).id();
        let gold_entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: gold,
                    weight: 1,
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::BankBox { owner: player },
            ))
            .id();
        if let Some(mut container) = world.get_mut::<Container>(bank_container) {
            container.add_item(gold_entity, 1);
        }
        world.entity_mut(player).insert(BankBox {
            container: bank_container,
            serial: 0x6000_0001,
        });
        bank_container
    }

    #[test]
    fn test_resurrection_fee_bank_gold_stackable() {
        let mut world = World::new();
        let player = world.spawn(Player::default()).id();
        let bank_container = spawn_bank_on_player(&mut world, player, 250);

        let gold_entity = world
            .get::<Container>(bank_container)
            .and_then(|container| container.items.first().copied());
        let is_stackable = gold_entity
            .and_then(|entity| world.get::<Item>(entity))
            .is_some_and(|item| item.stackable);
        assert!(is_stackable, "復活費用流程建立的銀行箱金幣應可堆疊");
    }

    fn at_utc_plus_8(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Utc> {
        let tz = chrono::FixedOffset::east_opt(8 * 3600).expect("valid UTC+8 offset");
        tz.with_ymd_and_hms(year, month, day, hour, 0, 0)
            .single()
            .expect("valid local datetime")
            .with_timezone(&Utc)
    }

    #[test]
    fn young_threshold_requires_both_total_and_single_under_limit() {
        assert!(is_young_by_skill_totals(700.0, 80.0));
        assert!(is_young_by_skill_totals(120.0, 60.0));
        assert!(!is_young_by_skill_totals(700.1, 10.0));
        assert!(!is_young_by_skill_totals(100.0, 80.1));
    }

    #[test]
    fn skill_totals_fall_back_to_player_skills_in_tenths() {
        let mut world = World::new();
        let player = world.spawn(Player::default()).id();
        if let Some(mut component) = world.get_mut::<Player>(player) {
            component.skills = vec![(1, 400), (2, 800)];
        }
        let (total, max_single) = player_skill_totals(&world, player);
        assert!((total - 120.0).abs() < f32::EPSILON);
        assert!((max_single - 80.0).abs() < f32::EPSILON);
        assert!(is_young_player(&world, player));
    }

    #[test]
    fn young_player_resurrection_is_free_and_keeps_daily_quota() {
        let mut world = World::new();
        let player = spawn_player_with_skills(&mut world, &[(SkillId::Tactics, 50.0)]);
        let now = at_utc_plus_8(2026, 12, 8, 12);

        let charge = settle_resurrection_charge(&mut world, player, now).expect("young free");
        assert_eq!(charge, ResurrectionCharge::YoungFree);
        assert!(!world.contains_resource::<ResurrectionFeeConfig>());
        assert!(world.get::<ResurrectionQuota>(player).is_none());
    }

    #[test]
    fn non_young_first_resurrection_uses_daily_free_then_charges_bank() {
        let mut world = World::new();
        let player = spawn_player_with_skills(
            &mut world,
            &[(SkillId::Tactics, 100.0), (SkillId::Magery, 90.0)],
        );
        let _bank = spawn_bank_on_player(&mut world, player, 250);
        let now = at_utc_plus_8(2026, 12, 8, 12);

        let first = settle_resurrection_charge(&mut world, player, now).expect("daily free");
        assert_eq!(first, ResurrectionCharge::DailyFree);
        let quota = world
            .get::<ResurrectionQuota>(player)
            .expect("quota inserted for persistence");
        assert_eq!(quota.last_free_day, Some(free_resurrection_day(now)));

        let second = settle_resurrection_charge(&mut world, player, now).expect("bank paid");
        assert_eq!(
            second,
            ResurrectionCharge::BankPaid {
                fee: DEFAULT_RESURRECTION_FEE,
                bank_remaining: 150,
            }
        );
        assert_eq!(bank_box_gold(&world, player), 150);
    }

    #[test]
    fn daily_free_quota_resets_on_next_natural_day_utc_plus_8() {
        let mut world = World::new();
        let player = spawn_player_with_skills(&mut world, &[(SkillId::Tactics, 100.0)]);
        let _bank = spawn_bank_on_player(&mut world, player, 100);

        let day_one = at_utc_plus_8(2026, 12, 8, 23);
        assert_eq!(
            settle_resurrection_charge(&mut world, player, day_one).expect("daily free"),
            ResurrectionCharge::DailyFree
        );
        // 同一自然日再復活 => 扣銀行
        assert_eq!(
            settle_resurrection_charge(&mut world, player, day_one).expect("bank paid"),
            ResurrectionCharge::BankPaid {
                fee: DEFAULT_RESURRECTION_FEE,
                bank_remaining: 0,
            }
        );

        // 跨日（UTC+8 隔天 00:30）=> 免費額度重置
        let day_two = at_utc_plus_8(2026, 12, 9, 0);
        assert_eq!(
            settle_resurrection_charge(&mut world, player, day_two).expect("reset free"),
            ResurrectionCharge::DailyFree
        );
    }

    #[test]
    fn insufficient_bank_funds_reports_fee_balance_and_reset_seconds() {
        let mut world = World::new();
        let player = spawn_player_with_skills(&mut world, &[(SkillId::Tactics, 100.0)]);
        let _bank = spawn_bank_on_player(&mut world, player, 40);

        let now = at_utc_plus_8(2026, 12, 8, 12);
        assert_eq!(
            settle_resurrection_charge(&mut world, player, now).expect("daily free"),
            ResurrectionCharge::DailyFree
        );

        let err = settle_resurrection_charge(&mut world, player, now).expect_err("insufficient");
        match err {
            ResurrectionFeeError::InsufficientBankFunds {
                fee,
                available,
                next_free_reset_secs,
            } => {
                assert_eq!(fee, DEFAULT_RESURRECTION_FEE);
                assert_eq!(available, 40);
                assert_eq!(next_free_reset_secs, 12 * 60 * 60);
            }
        }
        // 失敗時不得扣款
        assert_eq!(bank_box_gold(&world, player), 40);
    }

    #[test]
    fn resurrection_quota_round_trips_through_component_serializer() {
        let mut world = World::new();
        let entity = world
            .spawn(ResurrectionQuota {
                last_free_day: Some(20_700),
            })
            .id();

        let snapshot =
            crate::persistence::entity_repository::snapshot_entity_with_defaults(entity, 7, &world)
                .expect("snapshot with ResurrectionQuota");
        let data = snapshot
            .components
            .get("ResurrectionQuota")
            .expect("ResurrectionQuota serializer must be registered");
        let decoded: ResurrectionQuota = bincode::deserialize(data).expect("decode quota");
        assert_eq!(decoded.last_free_day, Some(20_700));
    }

    #[test]
    fn charge_notice_is_localized_and_optional_for_young_players() {
        assert!(charge_notice(ResurrectionCharge::YoungFree).is_none());
        assert!(
            charge_notice(ResurrectionCharge::DailyFree)
                .expect("daily notice")
                .contains("免費復活")
        );
        assert!(
            charge_notice(ResurrectionCharge::BankPaid {
                fee: 100,
                bank_remaining: 50,
            })
            .expect("paid notice")
            .contains("銀行")
        );
    }
}
