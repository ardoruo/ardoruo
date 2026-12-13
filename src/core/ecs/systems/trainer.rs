//! 技能訓練師（Trainer）互動與基礎技能訓練流程（T-01-13）
//!
//! 本模組承接 `T-01-12` 的 [`NpcDispatchAction::OpenTrainer`] 分派結果，為 [`FunctionalNpcRole::Trainer`]
//! 掛載與管理 [`SkillTrainer`] 可教授技能清單與訓練上限，並處理語句／選單互動、金幣扣除與技能點數提升。
//!
//! ## `[待確認規格]` 標註項
//! - **預設訓練上限** (`[待確認規格]`)：目前採用 [`DEFAULT_TRAIN_SKILL_CAP`]（`30.0`，對標 ServUO
//!   基礎 NPC 訓練上限），實際是否依 NPC 階級或技能分類調整上限尚待確認。
//! - **訓練費用公式** (`[待確認規格]`)：目前採用線性單價 [`DEFAULT_TRAIN_COST_PER_POINT`]（每點
//!   `10` 金幣，向上取整後乘以 `training_cost_multiplier`），ServUO 階梯費用或名望折扣公式尚待確認。
//! - **互動距離限制** (`[待確認規格]`)：目前採用 [`DEFAULT_TRAINER_RANGE`]（`2` 格），實際距離限制尚待確認。
//! - **選單／Gump 封包規格** (`[待確認規格]`)：雙擊或語句查詢清單時，目前以 [`TrainerMenuOffer`]
//!   與 [`PendingTrainerMenuOffers`] 占位，對標 ClassicUO `7.0.102.3` 之 Context Menu（`0xBF`）
//!   或訓練 Gump 封包欄位尚未定案。
//! - **語句指令解析** (`[待確認規格]`)：目前支援 `train` / `teach` / `skill` 列出選單，以及
//!   `train <skill> [target_level]` 指定技能訓練；多字技能名稱或本地化詞彙對照尚待擴充。

use std::collections::VecDeque;

use bevy_ecs::prelude::*;
use thiserror::Error;

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::npc::{
    DispatchedNpcActions, FunctionalNpc, FunctionalNpcRole, NpcDispatchAction,
};
use crate::core::ecs::systems::skill::skill_learning::{
    SkillTrainer, TRAIN_COST_PER_POINT, TRAIN_RANGE, TRAIN_SKILL_CAP,
};
use crate::core::ecs::systems::skill::{
    SkillId, SkillSet, skill_id_from_name, skill_id_to_u16, uo_skill_name,
};
use crate::core::ecs::systems::vendor::{deduct_gold, deposit_carried_gold, player_carried_gold};
use crate::core::item_network::bank_box_gold;

/// `[待確認規格]` 預設訓練師技能上限（對標 ServUO 基礎 NPC 訓練上限 30.0）
pub const DEFAULT_TRAIN_SKILL_CAP: f32 = TRAIN_SKILL_CAP;
/// `[待確認規格]` 預設每點技能訓練費用（金幣）
pub const DEFAULT_TRAIN_COST_PER_POINT: u32 = TRAIN_COST_PER_POINT;
/// `[待確認規格]` 預設訓練師互動最大磚塊距離
pub const DEFAULT_TRAINER_RANGE: i32 = TRAIN_RANGE;

/// 訓練目標模式
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrainerTrainTarget {
    /// 訓練至訓練師與玩家角色允許的上限
    ToCap,
    /// 訓練至指定目標技能等級
    TargetLevel(f32),
}

/// 訓練師互動錯誤
#[derive(Debug, Error, Clone, PartialEq)]
pub enum TrainerError {
    #[error("指定的玩家實體不存在: {0:?}")]
    PlayerNotFound(Entity),
    #[error("指定的訓練師實體不存在: {0:?}")]
    NpcNotFound(Entity),
    #[error("目標實體不具備訓練師組件: {0:?}")]
    NotATrainer(Entity),
    #[error("距離訓練師過遠（dx={distance_x}, dy={distance_y}, max={max_range}）")]
    OutOfRange {
        distance_x: i32,
        distance_y: i32,
        max_range: i32,
    },
    #[error("未知的技能名稱: {0}")]
    UnknownSkill(String),
    #[error("此訓練師不教授該技能: {0:?}")]
    SkillNotOffered(SkillId),
    #[error("玩家尚未習得該技能: {0:?}")]
    SkillNotLearned(SkillId),
    #[error(
        "技能已達或超過訓練上限（目前 {current:.1}，請求 {requested_target:.1}，上限 {cap:.1}）"
    )]
    ExceedsTrainingCap {
        current: f32,
        requested_target: f32,
        cap: f32,
    },
    #[error("無效的訓練目標等級（目前 {current:.1}，目標 {target:.1}）")]
    InvalidTrainingTarget { current: f32, target: f32 },
    #[error("金幣不足：需要 {need}，可用 {have}")]
    InsufficientGold { have: u32, need: u32 },
    #[error("金幣扣除失敗")]
    GoldDeductionFailed,
}

/// `[待確認規格]` 訓練選單中的單一可訓練技能條目
#[derive(Debug, Clone, PartialEq)]
pub struct TrainerMenuEntry {
    skill_id: SkillId,
    skill_name: &'static str,
    current_level: f32,
    trainable_cap: f32,
    cost_to_cap: u32,
}

impl TrainerMenuEntry {
    pub fn skill_id(&self) -> SkillId {
        self.skill_id
    }

    pub fn skill_name(&self) -> &'static str {
        self.skill_name
    }

    pub fn current_level(&self) -> f32 {
        self.current_level
    }

    pub fn trainable_cap(&self) -> f32 {
        self.trainable_cap
    }

    pub fn cost_to_cap(&self) -> u32 {
        self.cost_to_cap
    }
}

/// `[待確認規格]` 訓練師選單回應占位結構（供網路層封裝為 Gump 或系統訊息）
#[derive(Debug, Clone, PartialEq)]
pub struct TrainerMenuOffer {
    player: Entity,
    trainer: Entity,
    entries: Vec<TrainerMenuEntry>,
}

impl TrainerMenuOffer {
    pub fn player(&self) -> Entity {
        self.player
    }

    pub fn trainer(&self) -> Entity {
        self.trainer
    }

    pub fn entries(&self) -> &[TrainerMenuEntry] {
        &self.entries
    }
}

/// 訓練師互動執行結果
#[derive(Debug, Clone, PartialEq)]
pub enum TrainerTrainOutcome {
    /// 已產生可訓練技能選單（雙擊或僅輸入 `train` 查詢）
    MenuOffered(TrainerMenuOffer),
    /// 已完成扣款與技能點數提升
    Trained {
        trainer: Entity,
        skill_id: SkillId,
        previous_value: f32,
        new_value: f32,
        cost: u32,
    },
}

/// 解析後的語句指令
#[derive(Debug, Clone, PartialEq)]
pub enum TrainerSpeechCommand {
    /// 僅查詢可訓練技能選單
    ListMenu,
    /// 請求訓練指定技能
    Train {
        skill_name: String,
        target: TrainerTrainTarget,
    },
}

/// 待下發的訓練師選單佇列（供網路橋接層消費）
#[derive(Resource, Default)]
pub struct PendingTrainerMenuOffers {
    offers: VecDeque<TrainerMenuOffer>,
}

impl PendingTrainerMenuOffers {
    pub fn push(&mut self, offer: TrainerMenuOffer) {
        self.offers.push_back(offer);
    }

    pub fn pop_front(&mut self) -> Option<TrainerMenuOffer> {
        self.offers.pop_front()
    }

    pub fn as_slices(&self) -> (&[TrainerMenuOffer], &[TrainerMenuOffer]) {
        self.offers.as_slices()
    }

    pub fn len(&self) -> usize {
        self.offers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.offers.is_empty()
    }
}

/// 本 Tick 訓練師互動結果緩衝
#[derive(Resource, Default)]
pub struct TrainerInteractionResults {
    outcomes: Vec<TrainerTrainOutcome>,
}

impl TrainerInteractionResults {
    pub fn as_slice(&self) -> &[TrainerTrainOutcome] {
        &self.outcomes
    }

    pub fn clear(&mut self) {
        self.outcomes.clear();
    }
}

/// 為指定 Trainer NPC 設定可教授技能清單、訓練上限與費用倍率
pub fn configure_trainer_skills(
    world: &mut World,
    trainer: Entity,
    skills: Vec<SkillId>,
    max_skill_level: f32,
    cost_multiplier: f32,
) -> Result<(), TrainerError> {
    let mut entity_mut = world
        .get_entity_mut(trainer)
        .map_err(|_| TrainerError::NpcNotFound(trainer))?;

    if let Some(npc) = entity_mut.get::<FunctionalNpc>() {
        if npc.role() != FunctionalNpcRole::Trainer {
            return Err(TrainerError::NotATrainer(trainer));
        }
    } else if entity_mut.get::<SkillTrainer>().is_none() {
        return Err(TrainerError::NotATrainer(trainer));
    }

    let safe_cap = max_skill_level.max(0.0);
    let safe_multiplier = cost_multiplier.max(0.0);

    if let Some(mut comp) = entity_mut.get_mut::<SkillTrainer>() {
        comp.available_skills = skills;
        comp.max_skill_level = safe_cap;
        comp.training_cost_multiplier = safe_multiplier;
    } else {
        entity_mut.insert(SkillTrainer {
            trainer_id: trainer.index_u32(),
            available_skills: skills,
            training_cost_multiplier: safe_multiplier,
            max_skill_level: safe_cap,
        });
    }

    Ok(())
}

/// `[待確認規格]` 計算從 `current` 提升至 `target` 所需之金幣費用
pub fn calculate_training_fee(current: f32, target: f32, cost_multiplier: f32) -> u32 {
    if target <= current {
        return 0;
    }
    let points = (target - current).ceil().max(0.0);
    let multiplier = if cost_multiplier.is_finite() && cost_multiplier > 0.0 {
        cost_multiplier
    } else {
        1.0
    };
    let raw_fee = points * (DEFAULT_TRAIN_COST_PER_POINT as f32) * multiplier;
    if raw_fee >= u32::MAX as f32 {
        u32::MAX
    } else {
        raw_fee.ceil().max(0.0) as u32
    }
}

/// `[待確認規格]` 解析對訓練師說出的語句指令
///
/// - `"train"` / `"teach"` / `"skill"` -> [`TrainerSpeechCommand::ListMenu`]
/// - `"train <skill>"` -> [`TrainerSpeechCommand::Train`]（`ToCap`）
/// - `"train <skill> <target>"` -> [`TrainerSpeechCommand::Train`]（`TargetLevel(target)`）
pub fn parse_trainer_speech(text: &str) -> Option<TrainerSpeechCommand> {
    let mut parts = text.split_whitespace();
    let keyword = parts.next()?;
    if !matches!(
        keyword.to_ascii_lowercase().as_str(),
        "train" | "teach" | "skill" | "skills"
    ) {
        return None;
    }

    let Some(skill_name) = parts.next() else {
        return Some(TrainerSpeechCommand::ListMenu);
    };

    let target = match parts.next() {
        Some(raw_target) => {
            let Ok(level) = raw_target.parse::<f32>() else {
                return None;
            };
            TrainerTrainTarget::TargetLevel(level)
        }
        None => TrainerTrainTarget::ToCap,
    };

    if parts.next().is_some() {
        return None;
    }

    Some(TrainerSpeechCommand::Train {
        skill_name: skill_name.to_string(),
        target,
    })
}

fn validate_trainer_and_range<'w>(
    world: &'w World,
    player: Entity,
    trainer: Entity,
) -> Result<&'w SkillTrainer, TrainerError> {
    let player_ref = world
        .get_entity(player)
        .map_err(|_| TrainerError::PlayerNotFound(player))?;
    let trainer_ref = world
        .get_entity(trainer)
        .map_err(|_| TrainerError::NpcNotFound(trainer))?;

    if let Some(npc) = trainer_ref.get::<FunctionalNpc>() {
        if npc.role() != FunctionalNpcRole::Trainer {
            return Err(TrainerError::NotATrainer(trainer));
        }
    }

    let skill_trainer = trainer_ref
        .get::<SkillTrainer>()
        .ok_or(TrainerError::NotATrainer(trainer))?;

    if let (Some(pt), Some(tt)) = (
        player_ref.get::<Transform>(),
        trainer_ref.get::<Transform>(),
    ) {
        let dx = (tt.position.x.round() as i32) - (pt.position.x.round() as i32);
        let dy = (tt.position.y.round() as i32) - (pt.position.y.round() as i32);
        if pt.map_id != tt.map_id
            || dx.abs() > DEFAULT_TRAINER_RANGE
            || dy.abs() > DEFAULT_TRAINER_RANGE
        {
            return Err(TrainerError::OutOfRange {
                distance_x: dx,
                distance_y: dy,
                max_range: DEFAULT_TRAINER_RANGE,
            });
        }
    }

    Ok(skill_trainer)
}

/// 建構指定訓練師對該玩家開放的可訓練技能選單
pub fn build_trainer_menu(
    world: &World,
    player: Entity,
    trainer: Entity,
) -> Result<TrainerMenuOffer, TrainerError> {
    let skill_trainer = validate_trainer_and_range(world, player, trainer)?;
    let skill_set = world.get::<SkillSet>(player);

    let mut entries = Vec::new();
    for &skill_id in &skill_trainer.available_skills {
        let Some(player_skill) = skill_set.and_then(|set| set.get_skill(skill_id)) else {
            continue;
        };
        let effective_cap = skill_trainer.max_skill_level.min(player_skill.cap);
        if player_skill.value >= effective_cap {
            continue;
        }
        let cost_to_cap = calculate_training_fee(
            player_skill.value,
            effective_cap,
            skill_trainer.training_cost_multiplier,
        );
        entries.push(TrainerMenuEntry {
            skill_id,
            skill_name: uo_skill_name(skill_id_to_u16(skill_id)),
            current_level: player_skill.value,
            trainable_cap: effective_cap,
            cost_to_cap,
        });
    }

    Ok(TrainerMenuOffer {
        player,
        trainer,
        entries,
    })
}

/// 執行指定訓練師的付費技能訓練：驗證上限與金幣後扣款並提升技能，失敗時保留原狀態
pub fn execute_skill_training(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    trainer: Entity,
    skill_id: SkillId,
    target: TrainerTrainTarget,
) -> Result<TrainerTrainOutcome, TrainerError> {
    let (available_skills, trainer_cap, cost_multiplier) = {
        let skill_trainer = validate_trainer_and_range(world, player, trainer)?;
        (
            skill_trainer.available_skills.clone(),
            skill_trainer.max_skill_level,
            skill_trainer.training_cost_multiplier,
        )
    };

    if !available_skills.contains(&skill_id) {
        return Err(TrainerError::SkillNotOffered(skill_id));
    }

    let (current_level, player_cap) = world
        .get::<SkillSet>(player)
        .and_then(|set| set.get_skill(skill_id))
        .map(|skill| (skill.value, skill.cap))
        .ok_or(TrainerError::SkillNotLearned(skill_id))?;

    let effective_cap = trainer_cap.min(player_cap);
    let target_level = match target {
        TrainerTrainTarget::ToCap => {
            if current_level >= effective_cap {
                return Err(TrainerError::ExceedsTrainingCap {
                    current: current_level,
                    requested_target: effective_cap,
                    cap: effective_cap,
                });
            }
            effective_cap
        }
        TrainerTrainTarget::TargetLevel(requested) => {
            if !requested.is_finite() || requested <= current_level {
                return Err(TrainerError::InvalidTrainingTarget {
                    current: current_level,
                    target: requested,
                });
            }
            if requested > effective_cap {
                return Err(TrainerError::ExceedsTrainingCap {
                    current: current_level,
                    requested_target: requested,
                    cap: effective_cap,
                });
            }
            requested
        }
    };

    let cost = calculate_training_fee(current_level, target_level, cost_multiplier);
    let available_gold =
        player_carried_gold(world, player).saturating_add(bank_box_gold(world, player));
    if available_gold < cost {
        return Err(TrainerError::InsufficientGold {
            have: available_gold,
            need: cost,
        });
    }

    if cost > 0 && deduct_gold(world, player, player_serial, cost).is_err() {
        return Err(TrainerError::GoldDeductionFailed);
    }

    let updated = world.get_mut::<SkillSet>(player).and_then(|mut set| {
        set.get_skill_mut(skill_id).map(|skill| {
            skill.value = target_level;
            skill.value
        })
    });

    let Some(new_value) = updated else {
        if cost > 0 {
            let _ = deposit_carried_gold(world, player, cost.min(u16::MAX as u32) as u16);
        }
        return Err(TrainerError::SkillNotLearned(skill_id));
    };

    Ok(TrainerTrainOutcome::Trained {
        trainer,
        skill_id,
        previous_value: current_level,
        new_value,
        cost,
    })
}

/// 處理來自 `T-01-12` 的 [`NpcDispatchAction::OpenTrainer`] 動作
pub fn handle_trainer_dispatch_action(
    world: &mut World,
    action: &NpcDispatchAction,
    player_serial: u32,
) -> Result<Option<TrainerTrainOutcome>, TrainerError> {
    let NpcDispatchAction::OpenTrainer {
        player,
        trainer,
        speech_hint,
    } = action
    else {
        return Ok(None);
    };

    match speech_hint.as_deref().and_then(parse_trainer_speech) {
        None | Some(TrainerSpeechCommand::ListMenu) => {
            let offer = build_trainer_menu(world, *player, *trainer)?;
            Ok(Some(TrainerTrainOutcome::MenuOffered(offer)))
        }
        Some(TrainerSpeechCommand::Train { skill_name, target }) => {
            let skill_id = skill_id_from_name(&skill_name)
                .ok_or_else(|| TrainerError::UnknownSkill(skill_name.clone()))?;
            let outcome =
                execute_skill_training(world, *player, player_serial, *trainer, skill_id, target)?;
            Ok(Some(outcome))
        }
    }
}

/// ECS 系統：消費 [`DispatchedNpcActions`] 中的 `OpenTrainer` 動作並記錄選單與訓練結果
pub fn trainer_interaction_system(world: &mut World) {
    let mut trainer_actions = Vec::new();
    if let Some(mut dispatched) = world.get_resource_mut::<DispatchedNpcActions>() {
        let mut remaining = Vec::new();
        for action in dispatched.as_slice().iter().cloned() {
            if matches!(action, NpcDispatchAction::OpenTrainer { .. }) {
                trainer_actions.push(action);
            } else {
                remaining.push(action);
            }
        }
        dispatched.clear();
        for action in remaining {
            dispatched.push(action);
        }
    }

    if trainer_actions.is_empty() {
        return;
    }

    let mut outcomes = Vec::with_capacity(trainer_actions.len());
    let mut offers = Vec::new();
    for action in &trainer_actions {
        let player_serial = match action {
            NpcDispatchAction::OpenTrainer { player, .. } => player.index_u32(),
            _ => 0,
        };
        match handle_trainer_dispatch_action(world, action, player_serial) {
            Ok(Some(TrainerTrainOutcome::MenuOffered(offer))) => {
                offers.push(offer.clone());
                outcomes.push(TrainerTrainOutcome::MenuOffered(offer));
            }
            Ok(Some(outcome)) => outcomes.push(outcome),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!("技能訓練師互動處理失敗，保留原狀態: {}", err);
            }
        }
    }

    if !offers.is_empty() {
        if let Some(mut pending) = world.get_resource_mut::<PendingTrainerMenuOffers>() {
            for offer in offers {
                pending.push(offer);
            }
        } else {
            let mut pending = PendingTrainerMenuOffers::default();
            for offer in offers {
                pending.push(offer);
            }
            world.insert_resource(pending);
        }
    }

    if !outcomes.is_empty() {
        if let Some(mut results) = world.get_resource_mut::<TrainerInteractionResults>() {
            results.outcomes.extend(outcomes);
        } else {
            world.insert_resource(TrainerInteractionResults { outcomes });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::{Item, Mobile};
    use crate::core::ecs::systems::inventory::Container;
    use crate::core::ecs::systems::npc::{
        NpcInteractionRequest, NpcInteractionTrigger, PendingNpcInteractions,
        npc_interaction_dispatch_system, spawn_functional_npc,
    };
    use crate::core::ecs::systems::skill::Skill;
    use crate::core::entity_mapping::EntityMappingManager;
    use crate::core::item_network::{ITEM_ID_GOLD, PlayerEquipment};
    use glam::Vec3;

    fn setup_player_and_trainer(
        gold_amount: u16,
        skill_value: f32,
        trainer_skills: Vec<SkillId>,
        trainer_cap: f32,
    ) -> (World, Entity, Entity) {
        let mut world = World::new();
        world.insert_resource(EntityMappingManager::default());

        let pos = Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0);
        let trainer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Trainer,
            "Aldric",
            pos.clone(),
        );
        configure_trainer_skills(&mut world, trainer, trainer_skills, trainer_cap, 1.0)
            .expect("應成功配置訓練師技能");

        let mut skill_set = SkillSet::new();
        skill_set.add_skill(Skill::new(SkillId::Swordsmanship, "劍術"));
        if let Some(skill) = skill_set.get_skill_mut(SkillId::Swordsmanship) {
            skill.value = skill_value;
            skill.cap = 100.0;
        }

        let player = world.spawn((pos, Mobile::default(), skill_set)).id();
        let backpack = world
            .spawn(Container {
                items: Vec::new(),
                max_items: u16::MAX,
                max_weight: u16::MAX,
                current_weight: 0,
                is_locked: false,
            })
            .id();

        if gold_amount > 0 {
            let gold = world
                .spawn(Item {
                    item_id: ITEM_ID_GOLD,
                    amount: gold_amount,
                    weight: gold_amount,
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                })
                .id();
            world
                .get_mut::<Container>(backpack)
                .expect("背包應存在")
                .items
                .push(gold);
        }

        world.entity_mut(player).insert(PlayerEquipment {
            backpack_entity: Some(backpack),
            backpack_serial: 0,
            layers: Vec::new(),
        });

        (world, player, trainer)
    }

    #[test]
    fn spawn_trainer_attaches_skill_trainer_and_configures_skills() {
        let (world, _player, trainer) =
            setup_player_and_trainer(100, 10.0, vec![SkillId::Swordsmanship], 30.0);

        let comp = world
            .get::<SkillTrainer>(trainer)
            .expect("Trainer 應自動掛載 SkillTrainer");
        assert_eq!(comp.available_skills, vec![SkillId::Swordsmanship]);
        assert_eq!(comp.max_skill_level, 30.0);
    }

    #[test]
    fn test_trainer_refund_gold_stackable() {
        let (world, player, _trainer) =
            setup_player_and_trainer(200, 10.0, vec![SkillId::Swordsmanship], 30.0);

        let bp = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包應存在");
        let gold = world
            .get::<Container>(bp)
            .and_then(|container| container.items.first().copied())
            .expect("背包應有訓練退款金幣");
        let item = world.get::<Item>(gold).expect("金幣實體應有 Item");
        assert_eq!(item.item_id, ITEM_ID_GOLD);
        assert!(item.stackable, "訓練退款金幣必須可堆疊");
    }

    #[test]
    fn train_succeeds_with_sufficient_gold_and_under_cap() {
        let (mut world, player, trainer) =
            setup_player_and_trainer(500, 10.0, vec![SkillId::Swordsmanship], 30.0);

        let outcome = execute_skill_training(
            &mut world,
            player,
            player.index_u32(),
            trainer,
            SkillId::Swordsmanship,
            TrainerTrainTarget::ToCap,
        )
        .expect("金幣充足且未達上限時應成功訓練");

        assert_eq!(
            outcome,
            TrainerTrainOutcome::Trained {
                trainer,
                skill_id: SkillId::Swordsmanship,
                previous_value: 10.0,
                new_value: 30.0,
                cost: 200,
            }
        );
        assert_eq!(
            world
                .get::<SkillSet>(player)
                .expect("SkillSet 應存在")
                .get_skill_value(SkillId::Swordsmanship),
            30.0
        );
        assert_eq!(player_carried_gold(&world, player), 300);
    }

    #[test]
    fn train_partial_target_level_deducts_exact_fee() {
        let (mut world, player, trainer) =
            setup_player_and_trainer(500, 10.0, vec![SkillId::Swordsmanship], 30.0);

        let outcome = execute_skill_training(
            &mut world,
            player,
            player.index_u32(),
            trainer,
            SkillId::Swordsmanship,
            TrainerTrainTarget::TargetLevel(22.0),
        )
        .expect("指定不超過上限的目標等級應成功");

        assert_eq!(
            outcome,
            TrainerTrainOutcome::Trained {
                trainer,
                skill_id: SkillId::Swordsmanship,
                previous_value: 10.0,
                new_value: 22.0,
                cost: 120,
            }
        );
        assert_eq!(player_carried_gold(&world, player), 380);
    }

    #[test]
    fn train_rejects_insufficient_gold_and_preserves_state() {
        let (mut world, player, trainer) =
            setup_player_and_trainer(150, 10.0, vec![SkillId::Swordsmanship], 30.0);

        let err = execute_skill_training(
            &mut world,
            player,
            player.index_u32(),
            trainer,
            SkillId::Swordsmanship,
            TrainerTrainTarget::ToCap,
        )
        .expect_err("金幣不足應拒絕訓練");

        assert_eq!(
            err,
            TrainerError::InsufficientGold {
                have: 150,
                need: 200,
            }
        );
        assert_eq!(
            world
                .get::<SkillSet>(player)
                .expect("SkillSet 應存在")
                .get_skill_value(SkillId::Swordsmanship),
            10.0
        );
        assert_eq!(player_carried_gold(&world, player), 150);
    }

    #[test]
    fn train_rejects_exceeding_cap_and_preserves_state() {
        let (mut world, player, trainer) =
            setup_player_and_trainer(500, 25.0, vec![SkillId::Swordsmanship], 30.0);

        let err = execute_skill_training(
            &mut world,
            player,
            player.index_u32(),
            trainer,
            SkillId::Swordsmanship,
            TrainerTrainTarget::TargetLevel(35.0),
        )
        .expect_err("超過訓練上限應拒絕");

        assert_eq!(
            err,
            TrainerError::ExceedsTrainingCap {
                current: 25.0,
                requested_target: 35.0,
                cap: 30.0,
            }
        );
        assert_eq!(
            world
                .get::<SkillSet>(player)
                .expect("SkillSet 應存在")
                .get_skill_value(SkillId::Swordsmanship),
            25.0
        );
        assert_eq!(player_carried_gold(&world, player), 500);
    }

    #[test]
    fn double_click_and_speech_dispatch_integrate_with_trainer_system() {
        let (mut world, player, trainer) =
            setup_player_and_trainer(500, 15.0, vec![SkillId::Swordsmanship], 30.0);

        let mut pending = PendingNpcInteractions::default();
        pending.push(NpcInteractionRequest::new(
            player,
            trainer,
            NpcInteractionTrigger::DoubleClick,
        ));
        pending.push(NpcInteractionRequest::new(
            player,
            trainer,
            NpcInteractionTrigger::Speech {
                text: "train swordsmanship".to_string(),
            },
        ));
        world.insert_resource(pending);

        npc_interaction_dispatch_system(&mut world);
        trainer_interaction_system(&mut world);

        let offers = world
            .get_resource::<PendingTrainerMenuOffers>()
            .expect("應產生選單回應");
        assert_eq!(offers.len(), 1);

        let results = world
            .get_resource::<TrainerInteractionResults>()
            .expect("應記錄訓練結果");
        assert_eq!(results.as_slice().len(), 2);
        assert_eq!(
            world
                .get::<SkillSet>(player)
                .expect("SkillSet 應存在")
                .get_skill_value(SkillId::Swordsmanship),
            30.0
        );
        assert_eq!(player_carried_gold(&world, player), 350);
    }
}
