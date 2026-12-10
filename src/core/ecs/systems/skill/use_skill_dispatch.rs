//! `0x12`（UseSkill）主動技能分派與全域冷卻控制（T-03-01）
//!
//! 職責：
//! - 消費 [`SkillDispatchQueue`] 中的 `SkillDispatchKind::UseSkill { skill_id }` 請求。
//! - 強制檢查角色狀態（鬼魂／死亡、麻痺、凍結）與全域技能冷卻（[`GlobalSkillCooldown`]）。
//! - 依 [`SkillId`] 路由至已註冊的 [`ActiveSkillHandler`]，異常或拒絕情境一律安全回退不 Panic。
//!
//! # `[待確認規格]` 標註項目
//! - `0x12` 子命令：目前僅實作 `0x24`（`TEXT_CMD_USE_SKILL`，參數 `<skill_id> 0`）；其餘未明列子命令 `[待確認規格]`。
//! - 全域技能冷卻秒數：預設 `DEFAULT_GLOBAL_SKILL_COOLDOWN`（1 秒），對標 ServUO `NextSkillTime` 實際秒數依技能或全域設定 `[待確認規格]`。
//! - 打斷規則：施法中、移動、受擊或使用其他技能是否打斷既有技能讀條／冥想狀態 `[待確認規格]`。
//! - 技能執行失敗時是否觸發全域冷卻：目前預設僅在處理器回傳 `Ok(())` 時啟動冷卻，失敗情境 `[待確認規格]`。

use bevy_ecs::prelude::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

use crate::core::ecs::systems::skill::animal_taming::handle_animal_taming_skill;
use crate::core::ecs::systems::skill::{SkillId, UO_STANDARD_SKILL_COUNT};
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::network_bridge::{
    EcsNetworkBridge, SkillDispatchKind, SkillDispatchQueue, action_denial_reason,
};

/// 預設全域技能冷卻時間（`[待確認規格]`：對標 ServUO `NextSkillTime` 之確切秒數待確認）
pub const DEFAULT_GLOBAL_SKILL_COOLDOWN: Duration = Duration::from_secs(1);

/// 記錄實體的全域主動技能冷卻狀態（防止短時間連續觸發任意主動技能）
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GlobalSkillCooldown {
    next_allowed_at: Option<Instant>,
}

impl GlobalSkillCooldown {
    /// 建立尚未進入冷卻的狀態
    pub const fn new() -> Self {
        Self {
            next_allowed_at: None,
        }
    }

    /// 檢查於指定時間點 `now` 是否仍在全域冷卻中
    pub fn is_on_cooldown(&self, now: Instant) -> bool {
        self.next_allowed_at.is_some_and(|until| now < until)
    }

    /// 取得剩餘全域冷卻時間；未冷卻或已到期時回傳 `Duration::ZERO`
    pub fn remaining(&self, now: Instant) -> Duration {
        self.next_allowed_at
            .map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
    }

    /// 啟動或重設全域冷卻時間
    pub fn trigger(&mut self, now: Instant, duration: Duration) {
        if duration.is_zero() {
            self.next_allowed_at = None;
        } else {
            self.next_allowed_at = Some(now + duration);
        }
    }

    /// 清除全域冷卻狀態
    pub fn clear(&mut self) {
        self.next_allowed_at = None;
    }
}

/// 主動技能請求被拒絕的原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillDispatchRejectReason {
    /// 實體不存在於世界
    EntityMissing,
    /// 技能 ID 超出標準技能範圍（`0..UO_STANDARD_SKILL_COUNT`）
    InvalidSkillId { skill_id: u16 },
    /// 角色狀態禁止使用主動技能（鬼魂／死亡、麻痺、凍結）
    InvalidPlayerState(&'static str),
    /// 全域技能冷卻尚未結束
    GlobalCooldownActive { remaining: Duration },
    /// 該技能尚未註冊主動處理器
    NoHandlerRegistered { skill_id: SkillId },
    /// 技能處理器主動拒絕執行
    HandlerRejected { skill_id: SkillId, reason: String },
}

impl SkillDispatchRejectReason {
    /// 轉換為可回饋給玩家的安全系統訊息（若無須通知則回傳 `None`）
    pub fn player_message(&self) -> Option<String> {
        match self {
            Self::InvalidPlayerState(msg) => Some((*msg).to_string()),
            Self::GlobalCooldownActive { .. } => {
                Some("You must wait a few moments to use another skill.".to_string())
            }
            Self::HandlerRejected { reason, .. } if !reason.is_empty() => Some(reason.clone()),
            _ => None,
        }
    }
}

/// 主動技能處理器介面（依 [`SkillId`] 路由執行）
pub trait ActiveSkillHandler: Send + Sync {
    /// 執行主動技能邏輯；回傳 `Ok(())` 表示已受理並觸發全域冷卻
    fn handle(
        &mut self,
        world: &mut World,
        entity: Entity,
        skill_id: SkillId,
    ) -> Result<(), String>;
}

impl<F> ActiveSkillHandler for F
where
    F: FnMut(&mut World, Entity, SkillId) -> Result<(), String> + Send + Sync,
{
    fn handle(
        &mut self,
        world: &mut World,
        entity: Entity,
        skill_id: SkillId,
    ) -> Result<(), String> {
        self(world, entity, skill_id)
    }
}

/// `0x12` 主動技能路由器與全域冷卻控制器
#[derive(Resource)]
pub struct UseSkillDispatcher {
    handlers: HashMap<SkillId, Box<dyn ActiveSkillHandler>>,
    global_cooldown: Duration,
}

impl Default for UseSkillDispatcher {
    fn default() -> Self {
        let mut dispatcher = Self::new(DEFAULT_GLOBAL_SKILL_COOLDOWN);
        super::hiding_stealth::register_hiding_stealth_handlers(&mut dispatcher);
        dispatcher.register_handler(SkillId::AnimalTaming, handle_animal_taming_skill);
        super::bard::register_bard_skill_handlers(&mut dispatcher);
        dispatcher.register_handler(
            SkillId::Stealing,
            crate::core::ecs::systems::skill::stealing::handle_steal_use_skill,
        );
        dispatcher.register_handler(
            SkillId::DetectingHidden,
            crate::core::ecs::systems::skill::detecting_hidden::handle_detecting_hidden_use_skill,
        );
        dispatcher
    }
}

impl UseSkillDispatcher {
    /// 建立具備指定全域冷卻時間的技能分派器
    pub fn new(global_cooldown: Duration) -> Self {
        Self {
            handlers: HashMap::new(),
            global_cooldown,
        }
    }

    /// 取得目前設定的全域冷卻時間
    pub const fn global_cooldown(&self) -> Duration {
        self.global_cooldown
    }

    /// 設定全域冷卻時間
    pub fn set_global_cooldown(&mut self, global_cooldown: Duration) {
        self.global_cooldown = global_cooldown;
    }

    /// 註冊特定技能 ID 的主動技能處理器（重複註冊會覆寫舊處理器）
    pub fn register_handler(
        &mut self,
        skill_id: SkillId,
        handler: impl ActiveSkillHandler + 'static,
    ) {
        self.handlers.insert(skill_id, Box::new(handler));
    }

    /// 檢查指定技能是否已註冊處理器
    pub fn has_handler(&self, skill_id: SkillId) -> bool {
        self.handlers.contains_key(&skill_id)
    }

    /// 驗證狀態與全域冷卻後，將單筆 `0x12` UseSkill 請求路由至對應處理器。
    ///
    /// `[待確認規格]`：目前僅在處理器回傳 `Ok(())` 時寫入全域冷卻，打斷規則與失敗冷卻待確認。
    pub fn dispatch_one(
        &mut self,
        world: &mut World,
        entity: Entity,
        raw_skill_id: u16,
        now: Instant,
    ) -> Result<SkillId, SkillDispatchRejectReason> {
        if world.get_entity(entity).is_err() {
            return Err(SkillDispatchRejectReason::EntityMissing);
        }

        if raw_skill_id >= UO_STANDARD_SKILL_COUNT as u16 {
            return Err(SkillDispatchRejectReason::InvalidSkillId {
                skill_id: raw_skill_id,
            });
        }
        let skill_id = SkillId::from(raw_skill_id);

        // 雙重防線：即使入佇列後才陷入鬼魂／麻痺／凍結狀態，消費時仍安全拒絕
        if let Some(reason) = action_denial_reason(world, entity) {
            return Err(SkillDispatchRejectReason::InvalidPlayerState(reason));
        }

        if let Some(cooldown) = world.get::<GlobalSkillCooldown>(entity)
            && cooldown.is_on_cooldown(now)
        {
            return Err(SkillDispatchRejectReason::GlobalCooldownActive {
                remaining: cooldown.remaining(now),
            });
        }

        if !self.handlers.contains_key(&skill_id) {
            return Err(SkillDispatchRejectReason::NoHandlerRegistered { skill_id });
        }

        if !matches!(skill_id, SkillId::Hiding | SkillId::Stealth)
            && world
                .get_resource::<super::hiding_stealth::HidingStealthConfig>()
                .is_none_or(|cfg| cfg.reveal_on_other_skills)
        {
            super::hiding_stealth::reveal_hidden_entity(
                world,
                entity,
                super::hiding_stealth::RevealReason::UseSkill(skill_id),
            );
        }

        let Some(handler) = self.handlers.get_mut(&skill_id) else {
            return Err(SkillDispatchRejectReason::NoHandlerRegistered { skill_id });
        };

        if let Err(reason) = handler.handle(world, entity, skill_id) {
            return Err(SkillDispatchRejectReason::HandlerRejected { skill_id, reason });
        }

        if let Some(mut cooldown) = world.get_mut::<GlobalSkillCooldown>(entity) {
            cooldown.trigger(now, self.global_cooldown);
        } else {
            let mut cooldown = GlobalSkillCooldown::new();
            cooldown.trigger(now, self.global_cooldown);
            world.entity_mut(entity).insert(cooldown);
        }

        Ok(skill_id)
    }
}

/// 獨佔系統：消費 [`SkillDispatchQueue`] 中的 `UseSkill` 請求並執行技能路由與全域冷卻控制
pub fn use_skill_dispatch_system(world: &mut World) {
    let requests = {
        let Some(mut queue) = world.get_resource_mut::<SkillDispatchQueue>() else {
            return;
        };
        queue.drain_use_skills()
    };
    if requests.is_empty() {
        return;
    }

    world.init_resource::<UseSkillDispatcher>();
    let now = Instant::now();

    world.resource_scope::<UseSkillDispatcher, _>(|world, mut dispatcher| {
        for req in requests {
            let SkillDispatchKind::UseSkill { skill_id } = req.kind else {
                continue;
            };

            match dispatcher.dispatch_one(world, req.entity, skill_id, now) {
                Ok(resolved) => {
                    debug!(
                        "✨ 主動技能分派成功：實體 {:?}（serial=0x{:08X}）skill={:?}",
                        req.entity, req.player_serial, resolved
                    );
                }
                Err(reason) => {
                    warn!(
                        "🚫 主動技能請求被拒：實體 {:?}（serial=0x{:08X}）skill_id={}：{:?}",
                        req.entity, req.player_serial, skill_id, reason
                    );
                    if let Some(msg) = reason.player_message()
                        && let Some(session_id) = world
                            .get_resource::<EcsNetworkBridge>()
                            .and_then(|bridge| bridge.session_id_for_entity(req.entity))
                    {
                        send_sys_message(world, session_id, &msg);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{ParalyzeState, Player};
    use crate::core::network_bridge::{ActionLock, SkillDispatchRequest};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn spawn_alive_player(world: &mut World, serial: u32) -> Entity {
        world.spawn(Player::new("test_acc", "Tester", serial)).id()
    }

    #[test]
    fn valid_use_skill_routes_to_registered_handler_and_triggers_cooldown() {
        let mut world = World::new();
        let entity = spawn_alive_player(&mut world, 0x0000_1001);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        let mut dispatcher = UseSkillDispatcher::new(Duration::from_secs(2));
        dispatcher.register_handler(
            SkillId::Hiding,
            move |_world: &mut World, _ent: Entity, skill: SkillId| {
                assert_eq!(skill, SkillId::Hiding);
                calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );

        let t0 = Instant::now();
        let res = dispatcher.dispatch_one(&mut world, entity, SkillId::Hiding.as_u16(), t0);
        assert_eq!(res, Ok(SkillId::Hiding));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let cd = world
            .get::<GlobalSkillCooldown>(entity)
            .expect("成功後應掛載 GlobalSkillCooldown");
        assert!(cd.is_on_cooldown(t0));
        assert!(cd.is_on_cooldown(t0 + Duration::from_millis(1999)));
        assert!(!cd.is_on_cooldown(t0 + Duration::from_secs(2)));
    }

    #[test]
    fn global_cooldown_blocks_until_expired_then_allows_next_skill() {
        let mut world = World::new();
        let entity = spawn_alive_player(&mut world, 0x0000_1002);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_a = Arc::clone(&calls);
        let calls_b = Arc::clone(&calls);

        let mut dispatcher = UseSkillDispatcher::new(Duration::from_secs(3));
        dispatcher.register_handler(
            SkillId::Hiding,
            move |_: &mut World, _: Entity, _: SkillId| {
                calls_a.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        dispatcher.register_handler(
            SkillId::Meditation,
            move |_: &mut World, _: Entity, _: SkillId| {
                calls_b.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );

        let t0 = Instant::now();
        assert_eq!(
            dispatcher.dispatch_one(&mut world, entity, SkillId::Hiding.as_u16(), t0),
            Ok(SkillId::Hiding)
        );

        // 冷卻尚未結束（經過 1 秒），即使切換不同技能仍應拒絕
        let err = dispatcher
            .dispatch_one(
                &mut world,
                entity,
                SkillId::Meditation.as_u16(),
                t0 + Duration::from_secs(1),
            )
            .expect_err("冷卻中應拒絕技能請求");
        assert!(matches!(
            err,
            SkillDispatchRejectReason::GlobalCooldownActive { remaining }
                if remaining == Duration::from_secs(2)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // 冷卻結束後允許再次觸發
        assert_eq!(
            dispatcher.dispatch_one(
                &mut world,
                entity,
                SkillId::Meditation.as_u16(),
                t0 + Duration::from_secs(3),
            ),
            Ok(SkillId::Meditation)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn ghost_and_paralyzed_and_frozen_players_are_safely_rejected() {
        let mut world = World::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        let mut dispatcher = UseSkillDispatcher::new(Duration::from_secs(1));
        dispatcher.register_handler(
            SkillId::Tracking,
            move |_: &mut World, _: Entity, _: SkillId| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );

        // 1. 鬼魂（死亡）狀態
        let mut ghost_player = Player::new("ghost_acc", "Ghost", 0x0000_2001);
        ghost_player.hit_points = 0;
        let ghost = world.spawn(ghost_player).id();
        let t0 = Instant::now();
        let ghost_err = dispatcher
            .dispatch_one(&mut world, ghost, SkillId::Tracking.as_u16(), t0)
            .expect_err("鬼魂狀態應拒絕");
        assert!(matches!(
            ghost_err,
            SkillDispatchRejectReason::InvalidPlayerState(msg) if msg.contains("dead")
        ));
        assert!(world.get::<GlobalSkillCooldown>(ghost).is_none());

        // 2. 麻痺狀態（ParalyzeState）
        let paralyzed = spawn_alive_player(&mut world, 0x0000_2002);
        world
            .entity_mut(paralyzed)
            .insert(ParalyzeState::new(0, 5_000));
        let para_err = dispatcher
            .dispatch_one(&mut world, paralyzed, SkillId::Tracking.as_u16(), t0)
            .expect_err("麻痺狀態應拒絕");
        assert!(matches!(
            para_err,
            SkillDispatchRejectReason::InvalidPlayerState(msg) if msg.contains("paralyzed")
        ));

        // 3. 凍結狀態（ActionLock.frozen）
        let frozen = spawn_alive_player(&mut world, 0x0000_2003);
        world.entity_mut(frozen).insert(ActionLock {
            paralyzed: false,
            frozen: true,
        });
        let frozen_err = dispatcher
            .dispatch_one(&mut world, frozen, SkillId::Tracking.as_u16(), t0)
            .expect_err("凍結狀態應拒絕");
        assert!(matches!(
            frozen_err,
            SkillDispatchRejectReason::InvalidPlayerState(msg) if msg.contains("frozen")
        ));

        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn invalid_or_unregistered_skill_id_is_rejected_without_cooldown() {
        let mut world = World::new();
        let entity = spawn_alive_player(&mut world, 0x0000_3001);
        let mut dispatcher = UseSkillDispatcher::default();
        let t0 = Instant::now();

        let out_of_range = dispatcher
            .dispatch_one(&mut world, entity, UO_STANDARD_SKILL_COUNT as u16, t0)
            .expect_err("超出範圍的技能 ID 應拒絕");
        assert_eq!(
            out_of_range,
            SkillDispatchRejectReason::InvalidSkillId {
                skill_id: UO_STANDARD_SKILL_COUNT as u16
            }
        );

        let unregistered = dispatcher
            .dispatch_one(&mut world, entity, SkillId::Anatomy.as_u16(), t0)
            .expect_err("未註冊處理器的技能應拒絕");
        assert_eq!(
            unregistered,
            SkillDispatchRejectReason::NoHandlerRegistered {
                skill_id: SkillId::Anatomy
            }
        );
        assert!(world.get::<GlobalSkillCooldown>(entity).is_none());
    }

    #[test]
    fn system_drains_use_skill_requests_and_preserves_cast_spells() {
        let mut world = World::new();
        let entity = spawn_alive_player(&mut world, 0x0000_4001);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        let mut dispatcher = UseSkillDispatcher::new(Duration::from_secs(5));
        dispatcher.register_handler(
            SkillId::DetectingHidden,
            move |_: &mut World, _: Entity, _: SkillId| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        world.insert_resource(dispatcher);

        let mut queue = SkillDispatchQueue::default();
        assert!(queue.push(SkillDispatchRequest {
            entity,
            player_serial: 0x0000_4001,
            kind: SkillDispatchKind::CastSpell { spell_id: 1 },
        }));
        assert!(queue.push(SkillDispatchRequest {
            entity,
            player_serial: 0x0000_4001,
            kind: SkillDispatchKind::UseSkill {
                skill_id: SkillId::DetectingHidden.as_u16(),
            },
        }));
        // 同 Tick 內的第二筆 UseSkill 應被全域冷卻擋下
        assert!(queue.push(SkillDispatchRequest {
            entity,
            player_serial: 0x0000_4001,
            kind: SkillDispatchKind::UseSkill {
                skill_id: SkillId::DetectingHidden.as_u16(),
            },
        }));
        world.insert_resource(queue);

        use_skill_dispatch_system(&mut world);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let remaining = world
            .resource_mut::<SkillDispatchQueue>()
            .drain_cast_spells();
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            remaining[0].kind,
            SkillDispatchKind::CastSpell { spell_id: 1 }
        );
    }
}
