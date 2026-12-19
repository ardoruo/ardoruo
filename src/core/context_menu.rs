//! `0xBF` 上下文選單鏈（`0x13` 請求 → `0x14` 下發 → `0x15` 點選）
//!
//! 實作無狀態的 NPC 右鍵選單組裝與索引還原，並將各選單項目分派至既有功能入口。

use bevy_ecs::prelude::{Entity, World};

use crate::core::ecs::components::{Mobile, Player, Transform};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_pvp::PvPStats;
use crate::core::ecs::systems::healer::{
    GhostState, HealerComponent, HealerResurrectHookEvent, HealerTriggerSource,
    PendingHealerResurrections, ResurrectRejectReason, check_resurrect_eligibility,
    is_target_ghost,
};
use crate::core::ecs::systems::npc::{
    FunctionalNpc, FunctionalNpcRole, NpcDispatchAction, QuestGiverComponent,
};
use crate::core::ecs::systems::skill::SkillId;
use crate::core::ecs::systems::skill::skill_learning::SkillTrainer;
use crate::core::ecs::systems::trainer::{TrainerTrainOutcome, handle_trainer_dispatch_action};
use crate::core::ecs::systems::vendor::VendorInventoryComponent;
use crate::core::ecs::systems::world_objects::send_sys_message;
use crate::core::item_network::{
    BANKER_RANGE, Banker, VENDOR_RANGE, is_humanoid_paperdoll_body,
};
use crate::core::network_bridge::{SessionId, UoAppearance, is_within_aoi};
use crate::network::codec::UoPacket;

/// `0xBF` 子命令：客戶端請求上下文選單（`PopupMenuRequest`）
pub const EXTENDED_CMD_CONTEXT_MENU_REQUEST: u16 = 0x0013;
/// `0xBF` 子命令：伺服器下發上下文選單（`PopupMenu`）
pub const EXTENDED_CMD_CONTEXT_MENU_RESPONSE: u16 = 0x0014;
/// `0xBF` 子命令：客戶端回傳選單點選索引（`PopupMenuSelection`）
pub const EXTENDED_CMD_CONTEXT_MENU_SELECT: u16 = 0x0015;

/// 新版 Cliloc 上下文選單模式（`mode = 2`）
const CONTEXT_MENU_MODE_NEW_CLILOC: u16 = 2;
/// 預設人型外觀代號（與雙擊人型 NPC 判定一致）
const DEFAULT_HUMANOID_BODY: u16 = 400;
/// 預設上下文選單互動距離（Chebyshev 格數，Talk/Quest/Train/Heal）
pub const CONTEXT_MENU_DEFAULT_RANGE: i32 = 18;
/// 上下文選單停用旗標（ClassicUO `PopupMenuData.Parse`: `(flags & 0x01) != 0` 時灰字顯示）
pub const CONTEXT_MENU_FLAG_DISABLED: u16 = 0x0001;

// 以下 Cliloc ID 均由 Classic Cliloc.enu（BWT 解壓後）核實：
/// `Buy`（Cliloc.enu 3006103）
pub const CLILOC_BUY: u32 = 3006103;
/// `Sell`（Cliloc.enu 3006104）
pub const CLILOC_SELL: u32 = 3006104;
/// `Open Bankbox`（Cliloc.enu 3006105）
pub const CLILOC_OPEN_BANKBOX: u32 = 3006105;
/// `Talk`（Cliloc.enu 3006146）
pub const CLILOC_TALK: u32 = 3006146;
/// `Quest Conversation`（Cliloc.enu 3006156）
pub const CLILOC_QUEST: u32 = 3006156;
/// `Resurrect`（Cliloc.enu 3006195）
pub const CLILOC_RESURRECT: u32 = 3006195;
/// Cliloc.enu `3006000..=3006057` 僅有分技能 `Train <Skill>`（3006054 為 `Recharge Armor Engraving Tool`），
/// 無通用 `Train`；多技能或未指定技能訓練師暫以 `3006000` 代表訓練
// TODO(trainer-gump): 待日後實作訓練師 Gump 或展開多技能選單時，對多技能訓練師改為展開各技能或專用 gump
pub const CLILOC_TRAIN: u32 = 3006000;

/// 依標準技能取得對應的 `Cliloc.enu`（`3006000..=3006057`）訓練字串編號
///
/// 對應關係已由 `Cliloc.enu` BWT 解壓核實；`Spellweaving` 對應順位 `3006054` 在
/// `Cliloc.enu` 為 `Recharge Armor Engraving Tool`，故回傳 `None` 以免誤用。
pub const fn train_cliloc_for_skill(skill: SkillId) -> Option<u32> {
    match skill {
        SkillId::Alchemy => Some(3006000),
        SkillId::Anatomy => Some(3006001),
        SkillId::AnimalLore => Some(3006002),
        SkillId::ItemIdentification => Some(3006003),
        SkillId::ArmsLore => Some(3006004),
        SkillId::Parrying => Some(3006005),
        SkillId::Begging => Some(3006006),
        SkillId::Blacksmithy => Some(3006007),
        SkillId::BowcraftFletching => Some(3006008),
        SkillId::Peacemaking => Some(3006009),
        SkillId::Camping => Some(3006010),
        SkillId::Carpentry => Some(3006011),
        SkillId::Cartography => Some(3006012),
        SkillId::Cooking => Some(3006013),
        SkillId::DetectingHidden => Some(3006014),
        SkillId::Discordance => Some(3006015),
        SkillId::EvaluatingIntelligence => Some(3006016),
        SkillId::Healing => Some(3006017),
        SkillId::Fishing => Some(3006018),
        SkillId::ForensicEvaluation => Some(3006019),
        SkillId::Herding => Some(3006020),
        SkillId::Hiding => Some(3006021),
        SkillId::Provocation => Some(3006022),
        SkillId::Inscription => Some(3006023),
        SkillId::Lockpicking => Some(3006024),
        SkillId::Magery => Some(3006025),
        SkillId::ResistingSpells => Some(3006026),
        SkillId::Tactics => Some(3006027),
        SkillId::Snooping => Some(3006028),
        SkillId::Musicianship => Some(3006029),
        SkillId::Poisoning => Some(3006030),
        SkillId::Archery => Some(3006031),
        SkillId::SpiritSpeak => Some(3006032),
        SkillId::Stealing => Some(3006033),
        SkillId::Tailoring => Some(3006034),
        SkillId::AnimalTaming => Some(3006035),
        SkillId::TasteIdentification => Some(3006036),
        SkillId::Tinkering => Some(3006037),
        SkillId::Tracking => Some(3006038),
        SkillId::Veterinary => Some(3006039),
        SkillId::Swordsmanship => Some(3006040),
        SkillId::MaceFighting => Some(3006041),
        SkillId::Fencing => Some(3006042),
        SkillId::Wrestling => Some(3006043),
        SkillId::Lumberjacking => Some(3006044),
        SkillId::Mining => Some(3006045),
        SkillId::Meditation => Some(3006046),
        SkillId::Stealth => Some(3006047),
        SkillId::RemoveTrap => Some(3006048),
        SkillId::Necromancy => Some(3006049),
        SkillId::Focus => Some(3006050),
        SkillId::Chivalry => Some(3006051),
        SkillId::Bushido => Some(3006052),
        SkillId::Ninjitsu => Some(3006053),
        // 3006054 在 Cliloc.enu 為 "Recharge Armor Engraving Tool"，非 Train Spellweaving
        SkillId::Spellweaving => None,
        SkillId::Mysticism => Some(3006055),
        SkillId::Imbuing => Some(3006056),
        SkillId::Throwing => Some(3006057),
        // 專案追加索引（58/59）無 Cliloc 訓練字串，回 None 與 Spellweaving 一致
        SkillId::Masonry => None,
        SkillId::Glassblowing => None,
        SkillId::Custom(id) => None,
    }
}

/// 上下文選單支援的功能動作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuAction {
    /// 交談（沿用 NPC 雙擊入口）
    Talk,
    /// 購買（開啟商人買窗）
    Buy,
    /// 售賣（開啟商人賣清單）
    Sell,
    /// 開啟銀行箱
    OpenBank,
    /// 檢視／接取任務
    Quest,
    /// 技能訓練
    Train,
    /// 治療／復活
    Heal,
}

impl ContextMenuAction {
    /// 取得對應的 Cliloc 編號
    pub const fn cliloc(self) -> u32 {
        match self {
            Self::Talk => CLILOC_TALK,
            Self::Buy => CLILOC_BUY,
            Self::Sell => CLILOC_SELL,
            Self::OpenBank => CLILOC_OPEN_BANKBOX,
            Self::Quest => CLILOC_QUEST,
            Self::Train => CLILOC_TRAIN,
            Self::Heal => CLILOC_RESURRECT,
        }
    }
}

/// 單一上下文選單項目
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextMenuEntry {
    action: ContextMenuAction,
    cliloc: u32,
    range: i32,
    enabled: bool,
    in_range: bool,
}

impl ContextMenuEntry {
    /// 建立選單項目（依 `action.cliloc()` 取得預設 Cliloc）
    pub const fn new(
        action: ContextMenuAction,
        range: i32,
        enabled: bool,
        in_range: bool,
    ) -> Self {
        Self::with_cliloc(action, action.cliloc(), range, enabled, in_range)
    }

    /// 建立指定 Cliloc 編號的選單項目
    pub const fn with_cliloc(
        action: ContextMenuAction,
        cliloc: u32,
        range: i32,
        enabled: bool,
        in_range: bool,
    ) -> Self {
        Self {
            action,
            cliloc,
            range,
            enabled,
            in_range,
        }
    }

    pub const fn action(self) -> ContextMenuAction {
        self.action
    }

    pub const fn cliloc(self) -> u32 {
        self.cliloc
    }

    pub const fn range(self) -> i32 {
        self.range
    }

    pub const fn is_enabled(self) -> bool {
        self.enabled
    }

    pub const fn is_in_range(self) -> bool {
        self.in_range
    }

    pub const fn flags(self) -> u16 {
        if !(self.enabled && self.in_range) {
            CONTEXT_MENU_FLAG_DISABLED
        } else {
            0
        }
    }
}

/// 取得動作對應的允許互動距離（Chebyshev 格數）
pub const fn action_range(action: ContextMenuAction) -> i32 {
    match action {
        ContextMenuAction::Buy | ContextMenuAction::Sell => VENDOR_RANGE,
        ContextMenuAction::OpenBank => BANKER_RANGE,
        ContextMenuAction::Talk
        | ContextMenuAction::Quest
        | ContextMenuAction::Train
        | ContextMenuAction::Heal => CONTEXT_MENU_DEFAULT_RANGE,
    }
}

/// 檢查玩家與目標實體是否位於同一地圖且在指定 Chebyshev 距離內（缺 `Transform` 時視為不在距離內）
pub fn is_entity_in_range(
    world: &World,
    player_entity: Entity,
    target_entity: Entity,
    range: i32,
) -> bool {
    let (Some(player_tf), Some(target_tf)) = (
        world.get::<Transform>(player_entity),
        world.get::<Transform>(target_entity),
    ) else {
        return false;
    };
    if player_tf.map_id != target_tf.map_id {
        return false;
    }
    is_within_aoi(
        player_tf.position.x.round() as i32,
        player_tf.position.y.round() as i32,
        target_tf.position.x.round() as i32,
        target_tf.position.y.round() as i32,
        range,
    )
}

/// 解析 `0xBF 0x0013` payload（4 bytes BE `serial`）
pub fn parse_context_menu_request_payload(payload: &[u8]) -> Option<u32> {
    let bytes: [u8; 4] = payload.get(..4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// 解析 `0xBF 0x0015` payload（4 bytes BE `serial` + 2 bytes BE `index`）
pub fn parse_context_menu_select_payload(payload: &[u8]) -> Option<(u32, u16)> {
    let serial_bytes: [u8; 4] = payload.get(..4)?.try_into().ok()?;
    let index_bytes: [u8; 2] = payload.get(4..6)?.try_into().ok()?;
    Some((
        u32::from_be_bytes(serial_bytes),
        u16::from_be_bytes(index_bytes),
    ))
}

/// 組裝 `0xBF 0x0014` payload：
/// `mode(u16 BE = 2)` + `serial(u32 BE)` + `count(u8)` + `count * (cliloc u32 BE, index u16 BE, flags u16 BE)`
pub fn build_context_menu_payload(serial: u32, entries: &[ContextMenuEntry]) -> Vec<u8> {
    let count = entries.len().min(usize::from(u8::MAX));
    let mut payload = Vec::with_capacity(7 + count * 8);
    payload.extend_from_slice(&CONTEXT_MENU_MODE_NEW_CLILOC.to_be_bytes());
    payload.extend_from_slice(&serial.to_be_bytes());
    payload.push(count as u8);

    for (idx, entry) in entries.iter().take(count).enumerate() {
        payload.extend_from_slice(&entry.cliloc().to_be_bytes());
        payload.extend_from_slice(&(idx as u16).to_be_bytes());
        payload.extend_from_slice(&entry.flags().to_be_bytes());
    }
    payload
}

/// 建構 `UoPacket::ExtendedCommand`（subcommand `0x0014`）
pub fn build_context_menu_packet(serial: u32, entries: &[ContextMenuEntry]) -> UoPacket {
    UoPacket::ExtendedCommand {
        subcommand: EXTENDED_CMD_CONTEXT_MENU_RESPONSE,
        payload: build_context_menu_payload(serial, entries),
    }
}

/// 檢查目標是否為可開啟上下文選單的人型 NPC（不可為玩家自己或非人型生物）
pub fn is_eligible_context_menu_npc(
    world: &World,
    player_entity: Entity,
    target_entity: Entity,
) -> bool {
    if target_entity == player_entity {
        return false;
    }
    if world.get::<Mobile>(target_entity).is_none() || world.get::<Player>(target_entity).is_some()
    {
        return false;
    }
    let body_id = world
        .get::<UoAppearance>(target_entity)
        .map_or(DEFAULT_HUMANOID_BODY, |app| app.body_type);
    is_humanoid_paperdoll_body(body_id)
}

fn build_entry_for_player(
    world: &World,
    player_entity: Entity,
    target_entity: Entity,
    action: ContextMenuAction,
    cliloc_override: Option<u32>,
) -> ContextMenuEntry {
    let range = action_range(action);
    let in_range = is_entity_in_range(world, player_entity, target_entity, range);
    let cliloc = cliloc_override.unwrap_or_else(|| action.cliloc());
    ContextMenuEntry::with_cliloc(action, cliloc, range, true, in_range)
}

fn resolve_train_cliloc(world: &World, target_entity: Entity) -> Option<u32> {
    let trainer = world.get::<SkillTrainer>(target_entity)?;
    if trainer.available_skills.len() == 1 {
        train_cliloc_for_skill(trainer.available_skills[0])
    } else {
        None
    }
}

/// 依目標 NPC 的 [`FunctionalNpcRole`] 或掛載元件組裝選單項目（無狀態、固定順序）
pub fn build_context_menu_entries(
    world: &World,
    player_entity: Entity,
    target_entity: Entity,
) -> Vec<ContextMenuEntry> {
    let mut entries = Vec::new();
    let train_cliloc = resolve_train_cliloc(world, target_entity);
    if let Some(npc) = world.get::<FunctionalNpc>(target_entity) {
        match npc.role() {
            FunctionalNpcRole::Vendor => {
                entries.push(build_entry_for_player(
                    world,
                    player_entity,
                    target_entity,
                    ContextMenuAction::Buy,
                    None,
                ));
                entries.push(build_entry_for_player(
                    world,
                    player_entity,
                    target_entity,
                    ContextMenuAction::Sell,
                    None,
                ));
            }
            FunctionalNpcRole::Banker => {
                entries.push(build_entry_for_player(
                    world,
                    player_entity,
                    target_entity,
                    ContextMenuAction::OpenBank,
                    None,
                ));
            }
            FunctionalNpcRole::QuestGiver => {
                entries.push(build_entry_for_player(
                    world,
                    player_entity,
                    target_entity,
                    ContextMenuAction::Quest,
                    None,
                ));
            }
            FunctionalNpcRole::Trainer => {
                entries.push(build_entry_for_player(
                    world,
                    player_entity,
                    target_entity,
                    ContextMenuAction::Train,
                    train_cliloc,
                ));
            }
            FunctionalNpcRole::Healer => {
                entries.push(build_entry_for_player(
                    world,
                    player_entity,
                    target_entity,
                    ContextMenuAction::Heal,
                    None,
                ));
            }
            FunctionalNpcRole::Stablemaster | FunctionalNpcRole::Guard => {}
        }
    } else {
        if world.get::<Banker>(target_entity).is_some() {
            entries.push(build_entry_for_player(
                world,
                player_entity,
                target_entity,
                ContextMenuAction::OpenBank,
                None,
            ));
        }
        if world.get::<VendorInventoryComponent>(target_entity).is_some() {
            entries.push(build_entry_for_player(
                world,
                player_entity,
                target_entity,
                ContextMenuAction::Buy,
                None,
            ));
            entries.push(build_entry_for_player(
                world,
                player_entity,
                target_entity,
                ContextMenuAction::Sell,
                None,
            ));
        }
        if world.get::<QuestGiverComponent>(target_entity).is_some() {
            entries.push(build_entry_for_player(
                world,
                player_entity,
                target_entity,
                ContextMenuAction::Quest,
                None,
            ));
        }
        if world.get::<SkillTrainer>(target_entity).is_some() {
            entries.push(build_entry_for_player(
                world,
                player_entity,
                target_entity,
                ContextMenuAction::Train,
                train_cliloc,
            ));
        }
        if world.get::<HealerComponent>(target_entity).is_some() {
            entries.push(build_entry_for_player(
                world,
                player_entity,
                target_entity,
                ContextMenuAction::Heal,
                None,
            ));
        }
    }

    entries.push(build_entry_for_player(
        world,
        player_entity,
        target_entity,
        ContextMenuAction::Talk,
        None,
    ));
    entries
}

/// 觸發訓練師既有選單入口並回報結果至客戶端
pub fn trigger_trainer_context_action(
    world: &mut World,
    session_id: SessionId,
    player_entity: Entity,
    player_serial: u32,
    trainer_entity: Entity,
) {
    let action = NpcDispatchAction::OpenTrainer {
        player: player_entity,
        trainer: trainer_entity,
        speech_hint: None,
    };
    match handle_trainer_dispatch_action(world, &action, player_serial) {
        Ok(Some(TrainerTrainOutcome::MenuOffered(offer))) => {
            if offer.entries().is_empty() {
                send_sys_message(world, session_id, "目前沒有可訓練的技能。");
                return;
            }
            let summary = offer
                .entries()
                .iter()
                .take(5)
                .map(|e| format!("{} ({}gp)", e.skill_name(), e.cost_to_cap()))
                .collect::<Vec<_>>()
                .join(", ");
            send_sys_message(
                world,
                session_id,
                &format!("可訓練技能：{}（請說 train <技能名稱>）", summary),
            );
        }
        Ok(_) => {}
        Err(err) => {
            send_sys_message(world, session_id, &format!("無法進行訓練：{}", err));
        }
    }
}

/// 觸發治療師既有復活檢核入口，符合資格時推入 [`PendingHealerResurrections`]
pub fn trigger_healer_context_action(
    world: &mut World,
    session_id: SessionId,
    player_entity: Entity,
    healer_entity: Entity,
) {
    let healer_comp = world
        .get::<HealerComponent>(healer_entity)
        .cloned()
        .unwrap_or_default();
    let Some(healer_transform) = world.get::<Transform>(healer_entity).cloned() else {
        send_sys_message(world, session_id, "治療師狀態異常，暫時無法提供治療。");
        return;
    };
    let Some(player_transform) = world.get::<Transform>(player_entity).cloned() else {
        send_sys_message(world, session_id, "無法取得角色位置。");
        return;
    };

    let is_ghost = is_target_ghost(
        world.get::<Player>(player_entity),
        world.get::<CombatStats>(player_entity),
        world.get::<GhostState>(player_entity),
    );
    let pvp_flag = world.get::<PvPStats>(player_entity).map(|stats| stats.pvp_flag);

    match check_resurrect_eligibility(
        &healer_comp,
        &healer_transform,
        &player_transform,
        is_ghost,
        pvp_flag,
        false,
    ) {
        Ok(()) => {
            world.init_resource::<PendingHealerResurrections>();
            if let Some(mut queue) = world.get_resource_mut::<PendingHealerResurrections>() {
                queue.push(HealerResurrectHookEvent {
                    healer: healer_entity,
                    target: player_entity,
                    healer_position: healer_transform,
                    target_position: player_transform,
                    source: HealerTriggerSource::Interaction,
                });
            }
            send_sys_message(world, session_id, "治療師正在為你準備復活儀式。");
        }
        Err(ResurrectRejectReason::NotGhost) => {
            send_sys_message(world, session_id, "你目前處於存活狀態，無須復活。");
        }
        Err(ResurrectRejectReason::OutOfRange) => {
            send_sys_message(world, session_id, "你必須靠近治療師才能接受治療。");
        }
        Err(ResurrectRejectReason::MurdererNotAllowed | ResurrectRejectReason::CriminalNotAllowed) => {
            send_sys_message(world, session_id, "治療師拒絕為你的身分提供復活。");
        }
        Err(ResurrectRejectReason::OnCooldown) => {
            send_sys_message(world, session_id, "治療師正在準備中，請稍候再試。");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::npc::FunctionalNpc;

    fn tf(x: f32, y: f32, map_id: u8) -> Transform {
        Transform::new(glam::Vec3::new(x, y, 0.0), map_id, 0)
    }

    #[test]
    fn parse_0x13_payload_serial() {
        let payload = [0x12, 0x34, 0x56, 0x78];
        assert_eq!(parse_context_menu_request_payload(&payload), Some(0x1234_5678));
        assert_eq!(parse_context_menu_request_payload(&[0x12, 0x34, 0x56]), None);
    }

    #[test]
    fn build_0x14_payload_format_and_sequential_indices() {
        let entries = [
            ContextMenuEntry::new(ContextMenuAction::Buy, VENDOR_RANGE, true, true),
            ContextMenuEntry::new(ContextMenuAction::Sell, VENDOR_RANGE, true, false),
            ContextMenuEntry::new(ContextMenuAction::Talk, CONTEXT_MENU_DEFAULT_RANGE, false, true),
        ];
        let serial = 0x0000_BEEFu32;
        let payload = build_context_menu_payload(serial, &entries);

        assert_eq!(payload.len(), 7 + 3 * 8);
        assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 2);
        assert_eq!(
            u32::from_be_bytes([payload[2], payload[3], payload[4], payload[5]]),
            serial
        );
        assert_eq!(payload[6], 3);

        for (i, entry) in entries.iter().enumerate() {
            let base = 7 + i * 8;
            let cliloc = u32::from_be_bytes([
                payload[base],
                payload[base + 1],
                payload[base + 2],
                payload[base + 3],
            ]);
            let index = u16::from_be_bytes([payload[base + 4], payload[base + 5]]);
            let flags = u16::from_be_bytes([payload[base + 6], payload[base + 7]]);
            assert_eq!(cliloc, entry.cliloc());
            assert_eq!(index, i as u16);
            assert_eq!(flags, entry.flags());
        }
        assert_eq!(u16::from_be_bytes([payload[13], payload[14]]), 0);
        assert_eq!(
            u16::from_be_bytes([payload[21], payload[22]]),
            CONTEXT_MENU_FLAG_DISABLED
        );
        assert_eq!(
            u16::from_be_bytes([payload[29], payload[30]]),
            CONTEXT_MENU_FLAG_DISABLED
        );
    }

    #[test]
    fn parse_0x15_payload_serial_and_index() {
        let payload = [0x00, 0x01, 0x02, 0x03, 0x00, 0x02];
        assert_eq!(
            parse_context_menu_select_payload(&payload),
            Some((0x0001_0203, 2))
        );
        assert_eq!(parse_context_menu_select_payload(&[0x00, 0x01, 0x02, 0x03, 0x00]), None);
    }

    #[test]
    fn entries_by_npc_role_and_index_mapping() {
        let mut world = World::new();
        let player = world
            .spawn((Player::default(), tf(100.0, 100.0, 0)))
            .id();

        let vendor = world
            .spawn((
                Mobile::default(),
                tf(102.0, 102.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Bob"),
            ))
            .id();
        let vendor_entries = build_context_menu_entries(&world, player, vendor);
        assert_eq!(
            vendor_entries.iter().map(|e| e.action()).collect::<Vec<_>>(),
            vec![
                ContextMenuAction::Buy,
                ContextMenuAction::Sell,
                ContextMenuAction::Talk
            ]
        );
        assert_eq!(vendor_entries[0].action(), ContextMenuAction::Buy);
        assert_eq!(vendor_entries[1].action(), ContextMenuAction::Sell);
        assert_eq!(vendor_entries[2].action(), ContextMenuAction::Talk);

        let banker = world
            .spawn((
                Mobile::default(),
                tf(102.0, 102.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Banker, "Alice"),
            ))
            .id();
        let banker_entries = build_context_menu_entries(&world, player, banker);
        assert_eq!(
            banker_entries.iter().map(|e| e.action()).collect::<Vec<_>>(),
            vec![ContextMenuAction::OpenBank, ContextMenuAction::Talk]
        );

        let quest_giver = world
            .spawn((
                Mobile::default(),
                tf(102.0, 102.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::QuestGiver, "Sage"),
            ))
            .id();
        let quest_entries = build_context_menu_entries(&world, player, quest_giver);
        assert_eq!(
            quest_entries.iter().map(|e| e.action()).collect::<Vec<_>>(),
            vec![ContextMenuAction::Quest, ContextMenuAction::Talk]
        );

        let plain_npc = world
            .spawn((Mobile::default(), tf(102.0, 102.0, 0)))
            .id();
        let plain_entries = build_context_menu_entries(&world, player, plain_npc);
        assert_eq!(
            plain_entries.iter().map(|e| e.action()).collect::<Vec<_>>(),
            vec![ContextMenuAction::Talk]
        );
    }

    #[test]
    fn entry_flags_reflect_enabled_and_in_range() {
        let enabled_in = ContextMenuEntry::new(ContextMenuAction::Buy, VENDOR_RANGE, true, true);
        assert_eq!(enabled_in.flags(), 0);

        let out_of_range = ContextMenuEntry::new(ContextMenuAction::Buy, VENDOR_RANGE, true, false);
        assert_eq!(out_of_range.flags(), CONTEXT_MENU_FLAG_DISABLED);

        let disabled_in = ContextMenuEntry::new(ContextMenuAction::Buy, VENDOR_RANGE, false, true);
        assert_eq!(disabled_in.flags(), CONTEXT_MENU_FLAG_DISABLED);

        let disabled_out =
            ContextMenuEntry::new(ContextMenuAction::Buy, VENDOR_RANGE, false, false);
        assert_eq!(disabled_out.flags(), CONTEXT_MENU_FLAG_DISABLED);
    }

    #[test]
    fn per_entry_in_range_boundaries_and_map_check() {
        let mut world = World::new();
        let player = world
            .spawn((Player::default(), tf(100.0, 100.0, 0)))
            .id();

        // 剛好在 VENDOR_RANGE (8) 邊界內：Buy/Sell 與 Talk 皆可用
        let vendor_at_edge = world
            .spawn((
                Mobile::default(),
                tf(108.0, 108.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "EdgeVendor"),
            ))
            .id();
        let edge_entries = build_context_menu_entries(&world, player, vendor_at_edge);
        assert!(edge_entries[0].is_in_range());
        assert_eq!(edge_entries[0].flags(), 0);
        assert!(edge_entries[2].is_in_range());
        assert_eq!(edge_entries[2].flags(), 0);

        // VENDOR_RANGE + 1 (9 格)：Buy/Sell 停用，Talk (18 格) 仍可用
        let vendor_just_outside = world
            .spawn((
                Mobile::default(),
                tf(109.0, 100.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "OutsideVendor"),
            ))
            .id();
        let outside_entries = build_context_menu_entries(&world, player, vendor_just_outside);
        assert!(!outside_entries[0].is_in_range());
        assert_eq!(outside_entries[0].flags(), CONTEXT_MENU_FLAG_DISABLED);
        assert!(!outside_entries[1].is_in_range());
        assert_eq!(outside_entries[1].flags(), CONTEXT_MENU_FLAG_DISABLED);
        assert!(outside_entries[2].is_in_range());
        assert_eq!(outside_entries[2].flags(), 0);

        // CONTEXT_MENU_DEFAULT_RANGE + 1 (19 格)：Talk 亦停用
        let vendor_far = world
            .spawn((
                Mobile::default(),
                tf(119.0, 100.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "FarVendor"),
            ))
            .id();
        let far_entries = build_context_menu_entries(&world, player, vendor_far);
        assert!(!far_entries[2].is_in_range());
        assert_eq!(far_entries[2].flags(), CONTEXT_MENU_FLAG_DISABLED);

        // 不同 map_id：即使同座標亦視為 out of range
        let other_map_banker = world
            .spawn((
                Mobile::default(),
                tf(100.0, 100.0, 1),
                FunctionalNpc::new(FunctionalNpcRole::Banker, "OtherMapBanker"),
            ))
            .id();
        let other_map_entries = build_context_menu_entries(&world, player, other_map_banker);
        assert!(!other_map_entries[0].is_in_range());
        assert_eq!(other_map_entries[0].flags(), CONTEXT_MENU_FLAG_DISABLED);
        assert!(!other_map_entries[1].is_in_range());
        assert_eq!(other_map_entries[1].flags(), CONTEXT_MENU_FLAG_DISABLED);

        // 缺 Transform：視為 out of range
        let no_tf_npc = world
            .spawn((
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::QuestGiver, "NoTf"),
            ))
            .id();
        let no_tf_entries = build_context_menu_entries(&world, player, no_tf_npc);
        assert!(!no_tf_entries[0].is_in_range());
        assert_eq!(no_tf_entries[0].flags(), CONTEXT_MENU_FLAG_DISABLED);
    }

    #[test]
    fn train_skill_cliloc_mapping_and_trainer_entry() {
        assert_eq!(train_cliloc_for_skill(SkillId::Alchemy), Some(3006000));
        assert_eq!(train_cliloc_for_skill(SkillId::Magery), Some(3006025));
        assert_eq!(train_cliloc_for_skill(SkillId::Ninjitsu), Some(3006053));
        assert_eq!(train_cliloc_for_skill(SkillId::Spellweaving), None);
        assert_eq!(train_cliloc_for_skill(SkillId::Throwing), Some(3006057));

        let mut world = World::new();
        let player = world
            .spawn((Player::default(), tf(50.0, 50.0, 0)))
            .id();
        let mut trainer_comp = SkillTrainer::new(1);
        trainer_comp.available_skills = vec![SkillId::Magery];
        let trainer = world
            .spawn((
                Mobile::default(),
                tf(51.0, 50.0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Trainer, "Mage"),
                trainer_comp,
            ))
            .id();
        let entries = build_context_menu_entries(&world, player, trainer);
        assert_eq!(entries[0].action(), ContextMenuAction::Train);
        assert_eq!(entries[0].cliloc(), 3006025);
    }
}
