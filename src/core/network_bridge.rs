//! Tokio 網路層與 Bevy ECS 世界之間的有界非同步通道橋接器。
//!
//! 職責與架構邊界：
//! - 網路層僅持有 [`NetToEcsSender`]（以及每個連線私有的出站 [`mpsc::Receiver<EcsToNetEvent>`]），
//!   嚴禁直接鎖定或存取 [`crate::core::world_manager::WorldManager`] / Bevy [`World`]。
//! - ECS 層透過 [`EcsNetworkBridge`]（作為 Bevy [`Resource`]）在主迴圈 Tick 中
//!   以非阻塞 `try_recv` / `try_send` 方式收發命令與事件，避免跨執行緒持鎖或無界記憶體成長。

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bevy_ecs::prelude::{
    Added, Changed, Commands, Component, DetectChanges, Entity, Local, Query, Ref,
    RemovedComponents, Res, ResMut, Resource, With, Without, World,
};
use glam::Vec3;
use thiserror::Error;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::{TryRecvError, TrySendError};
use tracing::{debug, error, info, warn};

use crate::core::asset_manager::SharedAssetManager;
use crate::core::ecs::components::{
    AccessControl, AccessLevel, CharacterAppearance, Item, Mobile, NetworkSync, ParalyzeState,
    PersistedPlayerItems, Player, StatLockState, Tag, Transform, calculate_max_hp,
    calculate_max_mana, calculate_max_stamina, calculate_max_weight, profession, world_item_light,
};
use crate::core::ecs::systems::bank::{
    BankAccessDenial, BankCommandDispatch, BankSpeechCommand, BankSpeechConfig,
    evaluate_bank_speech_command, parse_bank_speech_command,
};
use crate::core::ecs::systems::combat::{
    AttackTarget, CombatState, CombatStats, Combatant, CombatantBundle,
};
use crate::core::ecs::systems::combat_abilities::{
    AbilityActivation, AbilityClearReason, AbilityRejection, AbilitySlot, CombatAbilityManager,
    CombatAbilityState, WeaponAbilityConfig, WeaponAbilityContext, WeaponAbilitySlot,
    ability_definition, weapon_ability_definition,
};
use crate::core::ecs::systems::guards::{GuardCall, PendingGuardCall};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::WeaponStats;
use crate::core::ecs::systems::movement::{Direction, Movement};
use crate::core::ecs::systems::npc::FunctionalNpc;
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::ecs::systems::resurrection_fee::ResurrectionQuota;
use crate::core::context_menu::{
    self, ContextMenuAction, EXTENDED_CMD_CONTEXT_MENU_REQUEST, EXTENDED_CMD_CONTEXT_MENU_SELECT,
};
use crate::core::ecs::systems::skill::skill_learning::{
    PendingTrainRequest, TrainRequest, parse_train_command,
};
use crate::core::ecs::systems::skill::{
    ALL_SKILL_IDS, Skill, SkillId, SkillLockState, SkillSet, skill_id_to_u16,
};
pub use crate::core::ecs::systems::skill::{UO_STANDARD_SKILL_COUNT, uo_skill_name};
use crate::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use crate::core::ecs::systems::vendor::{
    VendorError, VendorInventoryComponent, VendorOutcome, is_eligible_vendor_entity,
    is_vendor_tradeable, settle_sale_to_vendor,
};
use crate::core::ecs::systems::world_objects::{
    MOONGATE_GUMP_ID, MoongateDestination, handle_moongate_gump_response, send_sys_message,
};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{
    BankCheckError, Banker, ItemLocation, PlayerEquipment, VENDOR_RANGE, bank_box_gold,
    bank_box_withdraw_gold, build_vendor_sell_packet_with_status, issue_bank_check,
    open_bank_box_for_session, send_player_backpack, try_open_vendor_buy_window_with,
};
use crate::core::map::MapFacet;
use crate::core::script_host_bridge::{PendingInteractions, ScriptCallbackInvocation};
use crate::network::codec::{
    BuyItemEntry, ENCODED_CMD_GUILD, ENCODED_CMD_QUEST, ENCODED_CMD_SET_WEAPON_ABILITY,
    ENCODED_CMD_TOGGLE_SPECIAL_MOVE, EXTENDED_CMD_CAST_SPELL, EXTENDED_CMD_CLEAR_ABILITY,
    EXTENDED_CMD_PARTY, EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY, EXTENDED_CMD_VIRTUE, EquippedItemInfo,
    GumpTextEntry, MAX_PROFILE_CHARS, MAX_SPELL_ID, OPL_CLILOC_MOBILE_NAME, OPL_CLILOC_PLAIN_TEXT,
    OplProperty, STATUS_REQUEST_BASIC, STATUS_REQUEST_SKILLS, SellItemEntry, SkillEntryInfo,
    SkillLockUpdateKind, UoPacket,
};
use crate::network::movement_handler::{MoveCommand, MoveCommandQueue};
use crate::persistence::PersistenceResult;
use crate::persistence::entity_repository::{EntityData, snapshot_entity_with_defaults};

/// 預設網路層 → ECS 入站有界通道容量
pub const DEFAULT_NET_TO_ECS_CAPACITY: usize = 4096;

/// 預設 ECS → 單一會話出站有界通道容量（容納主城跨圖傳送／區塊激活瞬間視野封包洪峰，避免 `0x78` 遭背壓丟棄）
pub const DEFAULT_ECS_TO_NET_CAPACITY: usize = 2048;

/// 單次 ECS Tick 最多排空的入站命令上限（防止單幀處理爆量造成卡頓）
pub const DEFAULT_MAX_COMMANDS_PER_TICK: usize = 1024;

/// 預設玩家興趣區域（AOI）視野半徑（以 UO 格點 Chebyshev 距離計算）
pub const DEFAULT_AOI_VIEW_RADIUS: i32 = 24;

/// 生物狀態旗標：戰鬥模式 (`0x40`)
pub const MOBILE_FLAG_WAR_MODE: u8 = 0x40;

/// 生物狀態旗標：隱身／半透明 (`0x80`)
pub const MOBILE_FLAG_HIDDEN: u8 = 0x80;

/// 依創角封包之職業代碼與 3/4 組技能解析初始技能表（數值精度為 `value * 10`）
pub fn resolve_initial_skills(prof: u8, raw_skills: &[(u8, u8)]) -> Vec<(u16, u16)> {
    let mut resolved: Vec<(u16, u16)> = Vec::new();
    for &(id, val) in raw_skills {
        if val == 0 || usize::from(id) >= UO_STANDARD_SKILL_COUNT {
            continue;
        }
        let skill_id = u16::from(id);
        let scaled = u16::from(val.min(100)).saturating_mul(10);
        if let Some(existing) = resolved.iter_mut().find(|(eid, _)| *eid == skill_id) {
            existing.1 = scaled;
        } else {
            resolved.push((skill_id, scaled));
        }
    }

    if !resolved.is_empty() {
        return resolved;
    }

    match prof {
        profession::WARRIOR => vec![(40, 400), (27, 300), (17, 300)],
        profession::MAGE => vec![(25, 400), (16, 300), (46, 300)],
        profession::BLACKSMITH => vec![(7, 500), (45, 500), (58, 400), (59, 400)],
        profession::NECROMANCER => vec![(49, 400), (32, 300), (40, 300)],
        profession::PALADIN => vec![(51, 400), (40, 300), (27, 300)],
        profession::SAMURAI => vec![(52, 400), (40, 300), (5, 300)],
        profession::NINJA => vec![(53, 400), (21, 300), (47, 300)],
        _ => Vec::new(),
    }
}

/// 由 `(skill_id, value_x10)` 列表建立玩家 `SkillSet` 組件
pub fn build_skill_set(entries: &[(u16, u16)]) -> SkillSet {
    let mut set = SkillSet::new();
    for &(id, scaled) in entries {
        let skill_id = SkillId::from(id);
        let mut skill = Skill::new(skill_id, uo_skill_name(id));
        skill.value = f32::from(scaled) / 10.0;
        skill.cap = 100.0;
        skill.lock_state = SkillLockState::Up;
        set.add_skill(skill);
    }
    set
}

/// 玩家進世界時攜帶的完整角色屬性、技能與外觀設定
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInitProfile {
    pub strength: u16,
    pub dexterity: u16,
    pub intelligence: u16,
    pub hit_points: u16,
    pub max_hit_points: u16,
    pub stamina: u16,
    pub max_stamina: u16,
    pub mana: u16,
    pub max_mana: u16,
    pub max_weight: u16,
    pub skills: Vec<(u16, u16)>,
    pub appearance: CharacterAppearance,
    pub items: Option<PersistedPlayerItems>,
    pub profile_body: Option<String>,
    pub tithing_points: u32,
    pub karma: i32,
    pub fame: i32,
    /// 登入帳號的權限等級（`GM-01`；由 `accounts.access_level` 映射，預設 `Player`）
    pub access_level: AccessLevel,
    /// GM 無敵旗標（持久化於角色實體組件）
    pub is_invulnerable: bool,
    /// GM 隱身旗標（持久化於角色實體組件）
    pub is_hidden: bool,
}

impl Default for PlayerInitProfile {
    fn default() -> Self {
        Self::from_creation(10, 10, 10, Vec::new(), CharacterAppearance::default())
    }
}

impl PlayerInitProfile {
    /// 依創角三圍、技能（×10 精度）與外觀建立完整初始化設定並動態計算衍生上限
    pub fn from_creation(
        strength: u16,
        dexterity: u16,
        intelligence: u16,
        skills: Vec<(u16, u16)>,
        appearance: CharacterAppearance,
    ) -> Self {
        let max_hp = calculate_max_hp(strength);
        let max_stam = calculate_max_stamina(dexterity);
        let max_mana = calculate_max_mana(intelligence);
        let max_weight = calculate_max_weight(strength);

        Self {
            strength,
            dexterity,
            intelligence,
            hit_points: max_hp,
            max_hit_points: max_hp,
            stamina: max_stam,
            max_stamina: max_stam,
            mana: max_mana,
            max_mana,
            max_weight,
            skills,
            appearance,
            items: None,
            profile_body: None,
            tithing_points: 0,
            karma: 0,
            fame: 0,
            access_level: AccessLevel::Player,
            is_invulnerable: false,
            is_hidden: false,
        }
    }
}

/// 任務日誌 Gump ID (`"QUES"`)
pub const GUMP_ID_QUEST: u32 = 0x5155_4553;
/// 公會面板 Gump ID (`"GUIL"`)
pub const GUMP_ID_GUILD: u32 = 0x4755_494C;
/// 美德面板 Gump ID (`"VIRT"`)
pub use crate::core::ecs::systems::virtues::VIRTUE_GUMP_ID as GUMP_ID_VIRTUE;
/// 幫助選單 Gump ID (`"HELP"`)
pub const GUMP_ID_HELP: u32 = 0x4845_4C50;

/// 玩家個人簡介文字元件（對應 `0xB8` CharProfile）
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PlayerProfile {
    pub body: String,
}

impl Default for PlayerProfile {
    fn default() -> Self {
        Self {
            body: "Adventurer of ArdorUO".to_string(),
        }
    }
}

/// 支援的標準 UO 地圖尺寸表 `(width, height)`（Map 0 ~ Map 5）
const UO_MAP_DIMENSIONS: [(u16, u16); 6] = [
    (7168, 4096),
    (7168, 4096),
    (2304, 1600),
    (2560, 2048),
    (1448, 1448),
    (1280, 4096),
];

/// 安全解析地圖維度（若 `map_id` 越界則記錄警告並回退至 Map 0）
pub fn resolve_map_dimensions(map_id: u8) -> (u8, u16, u16) {
    if let Some(&(width, height)) = UO_MAP_DIMENSIONS.get(map_id as usize) {
        (map_id, width, height)
    } else {
        warn!("⚠️ 未知地圖編號 {}，回退至 Map 0 維度設定", map_id);
        (0, UO_MAP_DIMENSIONS[0].0, UO_MAP_DIMENSIONS[0].1)
    }
}

/// 檢查兩個格點座標是否在指定 AOI 視野半徑內（Chebyshev 距離）
pub fn is_within_aoi(ax: i32, ay: i32, bx: i32, by: i32, radius: i32) -> bool {
    (ax - bx).abs().max((ay - by).abs()) <= radius
}

/// 將玩家 ECS 實體綁定至網路會話的元件
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLink {
    pub session_id: SessionId,
    pub player_serial: u32,
    pub persistent_entity_id: u64,
}

/// 玩家在 UO 客戶端顯示用的外觀與陣營屬性元件
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct UoAppearance {
    pub body_type: u16,
    pub hue: u16,
    pub status_flags: u8,
    pub notoriety: u8,
}

impl Default for UoAppearance {
    fn default() -> Self {
        Self {
            body_type: 400,
            hue: 0x83EA,
            status_flags: 0x00,
            notoriety: 0x01,
        }
    }
}

/// 追蹤 UO 客戶端移動封包 (`0x02`) 序號狀態的元件
///
/// ClassicUO 初始從 `0` 開始，每次確認後依 `0 -> 1 -> ... -> 255 -> 1` 循環；
/// 當伺服器送出 `0x21 MovementReject` 時，客戶端會將序號重設為 `0`。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UoMoveSequence {
    pub expected_sequence: u8,
    pub last_ack_sequence: Option<u8>,
}

impl UoMoveSequence {
    /// 檢查客戶端傳入序號是否符合預期
    pub fn matches(&self, sequence: u8) -> bool {
        self.expected_sequence == sequence
    }

    /// 移動確認成功後推進下一個預期序號（跳過 `0`，以 `1..=255` 循環）
    pub fn advance(&mut self, sequence: u8) {
        self.last_ack_sequence = Some(sequence);
        self.expected_sequence = if sequence == u8::MAX { 1 } else { sequence + 1 };
    }

    /// 移動拒絕後重設預期序號為 `0`
    pub fn reset(&mut self) {
        self.expected_sequence = 0;
    }
}

/// 網路會話識別碼（由 [`NetToEcsSender`] 單調遞增核發）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session({})", self.0)
    }
}

/// 網路 ↔ ECS 有界通道操作錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BridgeError {
    #[error("網路至 ECS 入站通道已滿（觸發背壓）")]
    QueueFull,

    #[error("網路至 ECS 入站通道已關閉")]
    ChannelClosed,

    #[error("找不到目標會話: {0}")]
    SessionNotFound(SessionId),

    #[error("會話 {0} 出站事件通道已滿（觸發背壓）")]
    OutboundFull(SessionId),

    #[error("會話 {0} 出站事件通道已關閉")]
    OutboundClosed(SessionId),
}

/// 登出／斷線時 ECS 回報給網路層的持久化結果
#[derive(Debug)]
pub enum DisconnectPersistResult {
    /// 已排入背景快照寫入管線，等待該 `oneshot` 完成即表示最新快照已落盤
    PendingWorkerAck(tokio::sync::oneshot::Receiver<PersistenceResult<()>>),
    /// 未配置背景管線或管線暫滿，退回由網路層於 `spawn_blocking` 直接落盤
    FallbackSnapshot(EntityData),
    /// ECS 中無對應在世界玩家實體
    NoPlayerEntity,
}

/// 網路層送往 ECS 世界的命令
#[derive(Debug)]
pub enum NetToEcsCommand {
    /// 客戶端 TCP 連線已建立並註冊出站事件發送端
    SessionConnected {
        session_id: SessionId,
        addr: SocketAddr,
        outbound_tx: mpsc::Sender<EcsToNetEvent>,
    },
    /// 客戶端會話結束或斷線
    SessionDisconnected {
        session_id: SessionId,
        account: Option<String>,
        player_serial: Option<u32>,
        player_entity_id: Option<u64>,
        persist_reply: Option<tokio::sync::oneshot::Sender<DisconnectPersistResult>>,
    },
    /// 角色選角／創角完成並請求進入 ECS 世界
    PlayerEnterWorld {
        session_id: SessionId,
        account: String,
        character_name: String,
        player_serial: u32,
        player_entity_id: u64,
        x: u16,
        y: u16,
        z: i8,
        map_id: u8,
        facing: u8,
        profile: Box<PlayerInitProfile>,
    },
    /// 玩家移動請求（0x02）
    PlayerMoveRequest {
        session_id: SessionId,
        player_serial: u32,
        direction: u8,
        sequence: u8,
    },
    /// 玩家攻擊請求（0x05）
    PlayerAttackRequest {
        session_id: SessionId,
        attacker_serial: u32,
        target_serial: u32,
    },
    /// 玩家語音請求（0x03 / 0xAD）
    PlayerSpeech {
        session_id: SessionId,
        speaker_serial: u32,
        speech_type: u8,
        hue: u16,
        font: u16,
        language: String,
        text: String,
        /// `0xAD` keyword 變體解析出的 speech.mul 索引
        keywords: Vec<u16>,
        unicode: bool,
    },
    /// 心跳 Ping（0x73）
    Ping { session_id: SessionId, seed: u8 },
    /// 玩家雙擊／使用物件（0x06）
    PlayerUseItem {
        session_id: SessionId,
        player_serial: u32,
        item_serial: u32,
    },
    /// 玩家拾取物品（0x07）
    PlayerLiftItem {
        session_id: SessionId,
        player_serial: u32,
        item_serial: u32,
        amount: u16,
    },
    /// 玩家放下物品（0x08；`container == 0xFFFF_FFFF` 為地面）
    PlayerDropItem {
        session_id: SessionId,
        player_serial: u32,
        item_serial: u32,
        x: u16,
        y: u16,
        z: i8,
        container: u32,
    },
    /// 玩家穿戴物品（0x13）
    PlayerEquipItem {
        session_id: SessionId,
        player_serial: u32,
        item_serial: u32,
        layer: u8,
        target_serial: u32,
    },
    /// 玩家查詢狀態／技能（0x34）
    PlayerStatusQuery {
        session_id: SessionId,
        player_serial: u32,
        request_type: u8,
        target_serial: u32,
    },
    /// 玩家查詢生物名稱（0x98）
    PlayerNameQuery {
        session_id: SessionId,
        player_serial: u32,
        target_serial: u32,
    },
    /// 玩家單擊目標物件或生物請求名稱（0x09）
    PlayerSingleClick {
        session_id: SessionId,
        player_serial: u32,
        target_serial: u32,
    },
    /// 玩家批次查詢 MegaCliloc 物件屬性列表（0xD6）
    PlayerMegaClilocQuery {
        session_id: SessionId,
        player_serial: u32,
        target_serials: Vec<u32>,
    },
    /// 玩家切換和平／戰鬥模式（0x72）
    PlayerSetWarMode {
        session_id: SessionId,
        player_serial: u32,
        war: bool,
    },
    /// 玩家讀取或更新個人簡介（0xB8）
    PlayerProfileRequest {
        session_id: SessionId,
        player_serial: u32,
        target_serial: u32,
        update: bool,
        text: String,
    },
    /// 玩家送出擴充指令（0xBF）
    PlayerExtendedCommand {
        session_id: SessionId,
        player_serial: u32,
        subcommand: u16,
        payload: Vec<u8>,
    },
    /// 玩家請求開啟八大美德面板（來自 `0x12/0xF4`、`0xBF/0x001F` 或紙娃娃美德徽章 `0xB1/0x01CD` `[待確認規格]`）
    OpenVirtueGump {
        session_id: SessionId,
        player_serial: u32,
    },
    /// 玩家請求開啟法術書（來自 `0x12/0x43`）
    OpenSpellbook {
        session_id: SessionId,
        player_serial: u32,
    },
    /// 玩家送出編碼擴充指令（0xD7）
    PlayerEncodedCommand {
        session_id: SessionId,
        player_serial: u32,
        serial: u32,
        subcommand: u16,
        payload: Vec<u8>,
    },
    /// 玩家送出聊天室指令（0xB3）
    PlayerChatCommand {
        session_id: SessionId,
        player_serial: u32,
        /// 客戶端語系代碼（如 `ENU\0`），原樣透傳至 0x0025 廣播
        language: [u8; 4],
        /// 0xB3 指令類型（0x58 離開、0x61 訊息、0x62 加入、0x63 建立頻道）
        command: u16,
        body: Vec<u8>,
    },
    /// 玩家請求幫助選單（0x9B）
    PlayerHelpRequest {
        session_id: SessionId,
        player_serial: u32,
    },
    /// 玩家回覆目標光標（0x6C）：轉發至 ECS 供目標互動系統消費
    PlayerTargetResponse {
        session_id: SessionId,
        player_serial: u32,
        cursor_target: u8,
        cursor_id: u32,
        cursor_flags: u8,
        target_serial: u32,
        x: u16,
        y: u16,
        z: i16,
        graphic: u16,
    },
    /// 玩家回覆 Gump 選單（0xB1）：轉發至 ECS / 腳本層消費按鈕與欄位
    PlayerGumpResponse {
        session_id: SessionId,
        player_serial: u32,
        serial: u32,
        gump_id: u32,
        button_id: u32,
        switches: Vec<u32>,
        text_entries: Vec<GumpTextEntry>,
    },
    /// 玩家變更技能鎖定（0x3A）：更新 SkillSet 並即時回寫 0x3A 單項更新確認
    PlayerSkillLockUpdate {
        session_id: SessionId,
        player_serial: u32,
        kind: SkillLockUpdateKind,
        skill_id: u16,
        lock: u8,
    },
    /// 玩家主動技能請求（0x12 cmd_type 0x24，藍色技能按鈕）：放入主動技能／法術派發佇列，由 ECS 系統於 Tick 中消費
    UseActiveSkill {
        session_id: SessionId,
        player_serial: u32,
        skill_id: u16,
    },
    /// 玩家巨集施法請求（0x12 cmd_type 0x56）：放入主動技能／法術派發佇列，由 ECS 系統於 Tick 中消費
    CastSpellReq {
        session_id: SessionId,
        player_serial: u32,
        spell_id: u16,
    },
    /// 玩家向商人購買物品（0x3B BuyItems）
    PlayerBuyItems {
        session_id: SessionId,
        player_serial: u32,
        vendor_serial: u32,
        items: Vec<BuyItemEntry>,
    },
    /// 玩家向商人出售物品（0x9F SellItems）
    PlayerSellItems {
        session_id: SessionId,
        player_serial: u32,
        vendor_serial: u32,
        items: Vec<SellItemEntry>,
    },
    /// 玩家安全交易視窗控制回應（0x6F SecureTrade）
    PlayerSecureTrade {
        session_id: SessionId,
        player_serial: u32,
        action: u8,
        serial: u32,
        first_container: u32,
        second_container: u32,
    },
}

/// 單一 Tick 主動技能／法術派發佇列容量上限（有界，滿載即安全丟棄並記錄警告）
pub const DEFAULT_SKILL_DISPATCH_CAPACITY: usize = 256;

/// 主動技能／法術派發請求類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillDispatchKind {
    /// 使用主動技能（`0x12/0x24`，技能索引 0-based）
    UseSkill { skill_id: u16 },
    /// 施放法術（`0x12/0x56`，法術 ID 1-based）
    CastSpell { spell_id: u16 },
}

/// 已通過會話／權限檢查的主動技能或法術派發請求
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillDispatchRequest {
    /// 施法者／技能使用者 ECS 實體
    pub entity: Entity,
    /// 玩家網路序列號（日誌與回饋用）
    pub player_serial: u32,
    /// 請求類型與目標技能／法術 ID
    pub kind: SkillDispatchKind,
}

/// 主動技能／法術派發佇列（有界；由技能與法術系統於 Tick 中 `drain` 消費）
#[derive(Resource, Debug)]
pub struct SkillDispatchQueue {
    capacity: usize,
    pending: Vec<SkillDispatchRequest>,
}

impl Default for SkillDispatchQueue {
    fn default() -> Self {
        Self::new(DEFAULT_SKILL_DISPATCH_CAPACITY)
    }
}

impl SkillDispatchQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            pending: Vec::new(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// 推入派發請求；佇列已滿時回傳 `false`，由呼叫端記錄警告並安全丟棄
    pub fn push(&mut self, request: SkillDispatchRequest) -> bool {
        if self.pending.len() >= self.capacity {
            return false;
        }
        self.pending.push(request);
        true
    }

    /// 取出目前所有待處理請求（供技能／法術系統於 Tick 內消費）
    pub fn drain(&mut self) -> Vec<SkillDispatchRequest> {
        std::mem::take(&mut self.pending)
    }

    /// 僅取出符合指定條件的請求，其餘保留於佇列中。
    fn drain_matching<F>(&mut self, mut predicate: F) -> Vec<SkillDispatchRequest>
    where
        F: FnMut(&SkillDispatchKind) -> bool,
    {
        let mut matched = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());
        for req in self.pending.drain(..) {
            if predicate(&req.kind) {
                matched.push(req);
            } else {
                remaining.push(req);
            }
        }
        self.pending = remaining;
        matched
    }

    /// 僅取出 `CastSpell` 請求，保留 `UseSkill` 等其餘請求於佇列中。
    pub fn drain_cast_spells(&mut self) -> Vec<SkillDispatchRequest> {
        self.drain_matching(|kind| matches!(kind, SkillDispatchKind::CastSpell { .. }))
    }

    /// 僅取出 `UseSkill` 請求，保留 `CastSpell` 等其餘請求於佇列中。
    pub fn drain_use_skills(&mut self) -> Vec<SkillDispatchRequest> {
        self.drain_matching(|kind| matches!(kind, SkillDispatchKind::UseSkill { .. }))
    }
}

/// 主動技能／施法行動封鎖狀態（死亡以外的麻痺與凍結由伺服器系統掛載）
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActionLock {
    /// 麻痺：禁止施法與使用主動技能
    pub paralyzed: bool,
    /// 凍結：禁止施法與使用主動技能
    pub frozen: bool,
}

/// 判定實體是否可執行主動技能／施法；不可時回傳原因訊息（供 `send_sys_message` 回饋玩家）
pub fn action_denial_reason(world: &World, entity: Entity) -> Option<&'static str> {
    if world.get::<ParalyzeState>(entity).is_some() {
        return Some("You are paralyzed and cannot do that.");
    }
    if let Some(lock) = world.get::<ActionLock>(entity) {
        if lock.frozen {
            return Some("You are frozen and cannot do that.");
        }
        if lock.paralyzed {
            return Some("You are paralyzed and cannot do that.");
        }
    }
    match world.get::<Player>(entity) {
        Some(player) if !player.is_alive() => Some("You are dead and cannot do that."),
        Some(_) => None,
        None => Some("You cannot do that right now."),
    }
}

/// ECS 世界回傳給單一或廣播客戶端會話的事件
#[derive(Debug)]
#[allow(dead_code)]
pub enum EcsToNetEvent {
    /// 會話已在 ECS 橋接表完成註冊
    SessionRegistered { session_id: SessionId },
    /// 玩家進入世界已在 ECS 端完成登記
    PlayerEnteredWorld {
        session_id: SessionId,
        player_serial: u32,
        player_entity_id: u64,
    },
    /// 回應客戶端 Ping
    Pong { seed: u8 },
    /// 直接指示會話寫出指定 UO 封包
    SendPacket(UoPacket),
    /// 直接指示會話寫出已依協議編碼之原始封包位元組（例如擴充 `0x11` 與 `0x0B` 傷害飄字）
    SendRawPacket(Vec<u8>),
    /// 伺服器通知訊息（保留供後續系統訊息封包整合）
    ServerNotice { message: String },
    /// 由 ECS 主動要求會話安全斷線（例如關機或踢除）
    Disconnect { reason: String },
}

/// 網路端持有的有界通道發送端（可安全跨 Tokio 任務克隆共享）
#[derive(Clone, Debug)]
pub struct NetToEcsSender {
    tx: mpsc::Sender<NetToEcsCommand>,
    next_session_id: Arc<AtomicU64>,
    outbound_capacity: usize,
}

#[allow(dead_code)]
impl NetToEcsSender {
    /// 分配下一個唯一 [`SessionId`]
    pub fn allocate_session_id(&self) -> SessionId {
        SessionId(self.next_session_id.fetch_add(1, Ordering::Relaxed))
    }

    /// 建立該會話專用的有界出站通道 `(Sender, Receiver)`
    pub fn create_outbound_channel(
        &self,
    ) -> (mpsc::Sender<EcsToNetEvent>, mpsc::Receiver<EcsToNetEvent>) {
        mpsc::channel(self.outbound_capacity)
    }

    /// 取得設定的出站有界通道容量
    pub fn outbound_capacity(&self) -> usize {
        self.outbound_capacity
    }

    /// 取得入站通道最大容量
    pub fn max_capacity(&self) -> usize {
        self.tx.max_capacity()
    }

    /// 入站通道是否已關閉（ECS 接收端已釋放）
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// 非阻塞嘗試送出命令至 ECS（通道滿時立即回傳 [`BridgeError::QueueFull`]）
    pub fn try_send(&self, cmd: NetToEcsCommand) -> Result<(), BridgeError> {
        match self.tx.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(BridgeError::QueueFull),
            Err(TrySendError::Closed(_)) => Err(BridgeError::ChannelClosed),
        }
    }

    /// 非同步等待並送出命令至 ECS（受有界容量背壓控制）
    pub async fn send(&self, cmd: NetToEcsCommand) -> Result<(), BridgeError> {
        self.tx
            .send(cmd)
            .await
            .map_err(|_| BridgeError::ChannelClosed)
    }

    /// 在指定超時內非同步送出命令至 ECS（超時回傳 [`BridgeError::QueueFull`]）
    pub async fn send_timeout(
        &self,
        cmd: NetToEcsCommand,
        timeout: Duration,
    ) -> Result<(), BridgeError> {
        match tokio::time::timeout(timeout, self.tx.send(cmd)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(BridgeError::ChannelClosed),
            Err(_) => Err(BridgeError::QueueFull),
        }
    }
}

/// ECS 端登記的單一活動會話出站資訊
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SessionChannelEntry {
    pub session_id: SessionId,
    pub addr: SocketAddr,
    pub outbound_tx: mpsc::Sender<EcsToNetEvent>,
    pub account: Option<String>,
    pub character_name: Option<String>,
    pub player_serial: Option<u32>,
    pub player_entity_id: Option<u64>,
    pub ecs_entity: Option<Entity>,
    pub visible_players: HashSet<u32>,
    pub visible_mobiles: HashSet<u32>,
    pub visible_items: HashSet<u32>,
    /// 因出站通道暫時背壓而尚未送出 `0x78 DrawObject` 的非玩家生物實體，待後續 Tick 自動重試補發
    pub pending_mobile_sync: HashSet<Entity>,
    pub in_world: bool,
}

/// 網路 ↔ ECS 橋接統計指標
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NetworkBridgeStats {
    pub commands_received: u64,
    pub events_sent: u64,
    pub events_dropped_backpressure: u64,
    pub events_dropped_closed: u64,
    pub sessions_connected_total: u64,
    pub sessions_disconnected_total: u64,
}

/// ECS 世界持有的網路通道資源（滿足 Bevy `Resource` 的 `Send + Sync + 'static` 邊界）
#[derive(Resource)]
pub struct EcsNetworkBridge {
    /// 以 `std::sync::Mutex` 包裝 `mpsc::Receiver` 以符合 `Sync`；
    /// 僅在純同步 ECS Tick 的 `drain_commands` 內短暫持鎖，絕不跨越 `.await`。
    inbound_rx: Mutex<mpsc::Receiver<NetToEcsCommand>>,
    sessions: HashMap<SessionId, SessionChannelEntry>,
    entity_to_session: HashMap<Entity, SessionId>,
    stale_entities: Vec<(Entity, Option<u32>)>,
    stats: NetworkBridgeStats,
    max_commands_per_tick: usize,
}

#[allow(dead_code)]
impl EcsNetworkBridge {
    /// 建立具備指定每幀處理上限的橋接資源
    pub fn new(inbound_rx: mpsc::Receiver<NetToEcsCommand>, max_commands_per_tick: usize) -> Self {
        Self {
            inbound_rx: Mutex::new(inbound_rx),
            sessions: HashMap::new(),
            entity_to_session: HashMap::new(),
            stale_entities: Vec::new(),
            stats: NetworkBridgeStats::default(),
            max_commands_per_tick: max_commands_per_tick.max(1),
        }
    }

    /// 累計本幀處理的命令數
    pub fn record_commands_received(&mut self, count: usize) {
        self.stats.commands_received += count as u64;
    }

    /// 取出因出站通道關閉而等待清理的失效玩家實體清單
    pub fn take_stale_entities(&mut self) -> Vec<(Entity, Option<u32>)> {
        std::mem::take(&mut self.stale_entities)
    }

    /// 非阻塞排空本幀入站命令（最多 `max_commands_per_tick` 筆）
    pub fn drain_commands(&mut self) -> Vec<NetToEcsCommand> {
        let mut drained = Vec::new();
        let Ok(mut rx) = self.inbound_rx.lock() else {
            error!("❌ EcsNetworkBridge 入站鎖異常中毒，略過本幀命令讀取");
            return drained;
        };

        for _ in 0..self.max_commands_per_tick {
            match rx.try_recv() {
                Ok(cmd) => drained.push(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    debug!("🔌 網路層入站發送端已全部關閉");
                    break;
                }
            }
        }

        drained
    }

    /// 排空並處理本幀所有待處理網路命令，回傳處理筆數
    pub fn process_incoming_commands(&mut self) -> usize {
        let commands = self.drain_commands();
        let count = commands.len();
        self.stats.commands_received += count as u64;

        for cmd in commands {
            match cmd {
                NetToEcsCommand::SessionConnected {
                    session_id,
                    addr,
                    outbound_tx,
                } => {
                    self.register_session(session_id, addr, outbound_tx);
                    if let Err(e) =
                        self.send_event(session_id, EcsToNetEvent::SessionRegistered { session_id })
                    {
                        warn!("⚠️ 回覆會話註冊事件失敗 ({}): {}", session_id, e);
                    }
                }
                NetToEcsCommand::SessionDisconnected {
                    session_id,
                    account,
                    player_serial,
                    player_entity_id,
                    persist_reply,
                } => {
                    let removed = self.unregister_session(session_id);
                    if let Some(reply_tx) = persist_reply {
                        let _ = reply_tx.send(DisconnectPersistResult::NoPlayerEntity);
                    }
                    debug!(
                        "🔌 ECS 橋接器處理會話斷線: {} (existed={}, account={:?}, serial={:?}, entity_id={:?})",
                        session_id, removed, account, player_serial, player_entity_id
                    );
                }
                NetToEcsCommand::PlayerEnterWorld {
                    session_id,
                    account,
                    character_name,
                    player_serial,
                    player_entity_id,
                    x,
                    y,
                    z,
                    map_id,
                    facing,
                    profile: _,
                } => {
                    if let Some(entry) = self.sessions.get_mut(&session_id) {
                        entry.account = Some(account.clone());
                        entry.character_name = Some(character_name.clone());
                        entry.player_serial = Some(player_serial);
                        entry.player_entity_id = Some(player_entity_id);
                        entry.in_world = true;
                    } else {
                        warn!(
                            "⚠️ 收到尚未註冊的 {} PlayerEnterWorld 命令 ({})",
                            session_id, character_name
                        );
                    }

                    info!(
                        "🌍 ECS 收到玩家進入世界請求: {} character={} (account={}, serial=0x{:08X}, entity_id={}, pos=({}, {}, {}), map={}, facing={})",
                        session_id,
                        character_name,
                        account,
                        player_serial,
                        player_entity_id,
                        x,
                        y,
                        z,
                        map_id,
                        facing
                    );

                    if let Err(e) = self.send_event(
                        session_id,
                        EcsToNetEvent::PlayerEnteredWorld {
                            session_id,
                            player_serial,
                            player_entity_id,
                        },
                    ) {
                        warn!(
                            "⚠️ 回覆 PlayerEnteredWorld 事件失敗 ({}): {}",
                            session_id, e
                        );
                    }
                }
                NetToEcsCommand::PlayerMoveRequest {
                    session_id,
                    player_serial,
                    direction,
                    sequence,
                } => {
                    debug!(
                        "🏃 ECS 橋接器收到移動請求: {} serial=0x{:08X} dir={} seq={}（移動模擬將於 P0-3 接線）",
                        session_id, player_serial, direction, sequence
                    );
                }
                NetToEcsCommand::PlayerAttackRequest {
                    session_id,
                    attacker_serial,
                    target_serial,
                } => {
                    debug!(
                        "⚔️ ECS 橋接器收到攻擊請求: {} attacker=0x{:08X} target=0x{:08X}",
                        session_id, attacker_serial, target_serial
                    );
                }
                NetToEcsCommand::PlayerSpeech {
                    session_id,
                    speaker_serial,
                    ..
                } => {
                    debug!(
                        "💬 舊版橋接路徑收到語音: {} serial=0x{:08X}（廣播由 world 路徑處理）",
                        session_id, speaker_serial
                    );
                }
                NetToEcsCommand::Ping { session_id, seed } => {
                    if let Err(e) = self.send_event(session_id, EcsToNetEvent::Pong { seed }) {
                        debug!("⚠️ 回覆 Pong 失敗 ({}): {}", session_id, e);
                    }
                }
                NetToEcsCommand::PlayerUseItem { .. }
                | NetToEcsCommand::PlayerLiftItem { .. }
                | NetToEcsCommand::PlayerDropItem { .. }
                | NetToEcsCommand::PlayerEquipItem { .. } => {
                    debug!("🎒 舊版橋接路徑收到物品命令（由 world 路徑處理）");
                }
                NetToEcsCommand::PlayerStatusQuery { .. }
                | NetToEcsCommand::PlayerNameQuery { .. }
                | NetToEcsCommand::PlayerSingleClick { .. }
                | NetToEcsCommand::PlayerMegaClilocQuery { .. }
                | NetToEcsCommand::PlayerSetWarMode { .. }
                | NetToEcsCommand::PlayerProfileRequest { .. }
                | NetToEcsCommand::PlayerExtendedCommand { .. }
                | NetToEcsCommand::OpenVirtueGump { .. }
                | NetToEcsCommand::OpenSpellbook { .. }
                | NetToEcsCommand::PlayerEncodedCommand { .. }
                | NetToEcsCommand::PlayerHelpRequest { .. }
                | NetToEcsCommand::PlayerTargetResponse { .. }
                | NetToEcsCommand::PlayerGumpResponse { .. }
                | NetToEcsCommand::PlayerSkillLockUpdate { .. }
                | NetToEcsCommand::UseActiveSkill { .. }
                | NetToEcsCommand::CastSpellReq { .. }
                | NetToEcsCommand::PlayerBuyItems { .. }
                | NetToEcsCommand::PlayerSellItems { .. }
                | NetToEcsCommand::PlayerSecureTrade { .. }
                | NetToEcsCommand::PlayerChatCommand { .. } => {
                    debug!(
                        "📜 舊版橋接路徑收到紙娃娃／技能／擴展／商人買賣指令（由 world 路徑處理）"
                    );
                }
            }
        }

        count
    }

    /// 登記活動會話及其有界出站發送端
    pub fn register_session(
        &mut self,
        session_id: SessionId,
        addr: SocketAddr,
        outbound_tx: mpsc::Sender<EcsToNetEvent>,
    ) {
        if let Some(old_entry) = self.sessions.get(&session_id)
            && let Some(old_entity) = old_entry.ecs_entity
        {
            self.entity_to_session.remove(&old_entity);
        }

        let entry = SessionChannelEntry {
            session_id,
            addr,
            outbound_tx,
            account: None,
            character_name: None,
            player_serial: None,
            player_entity_id: None,
            ecs_entity: None,
            visible_players: HashSet::new(),
            visible_mobiles: HashSet::new(),
            visible_items: HashSet::new(),
            pending_mobile_sync: HashSet::new(),
            in_world: false,
        };
        if self.sessions.insert(session_id, entry).is_none() {
            self.stats.sessions_connected_total += 1;
        }
        info!("🔗 ECS 橋接器已註冊會話 {} ({})", session_id, addr);
    }

    /// 綁定已生成於 ECS World 的玩家實體並更新會話進世界狀態；若原會話曾綁定舊實體則回傳舊實體
    pub fn bind_player_entity(
        &mut self,
        session_id: SessionId,
        ecs_entity: Entity,
        account: String,
        character_name: String,
        player_serial: u32,
        player_entity_id: u64,
    ) -> Option<Entity> {
        let entry = self.sessions.get_mut(&session_id)?;
        let previous = entry.ecs_entity.replace(ecs_entity);
        if let Some(old_entity) = previous
            && old_entity != ecs_entity
        {
            self.entity_to_session.remove(&old_entity);
        }
        entry.account = Some(account);
        entry.character_name = Some(character_name);
        entry.player_serial = Some(player_serial);
        entry.player_entity_id = Some(player_entity_id);
        entry.visible_players.clear();
        entry.visible_mobiles.clear();
        entry.visible_items.clear();
        entry.pending_mobile_sync.clear();
        entry.in_world = true;
        self.entity_to_session.insert(ecs_entity, session_id);
        previous
    }

    /// 依 ECS 實體反查所屬會話識別碼
    pub fn session_id_for_entity(&self, entity: Entity) -> Option<SessionId> {
        self.entity_to_session.get(&entity).copied()
    }

    /// 清除指定 ECS 實體在橋接器中的反向映射
    pub fn remove_entity_mapping(&mut self, entity: Entity) {
        if let Some(session_id) = self.entity_to_session.remove(&entity)
            && let Some(entry) = self.sessions.get_mut(&session_id)
            && entry.ecs_entity == Some(entity)
        {
            entry.ecs_entity = None;
            entry.in_world = false;
        }
    }

    /// 實體刪除後清除所有會話對其序列號／實體的可見性快取，避免殘留造成誤判或漏發。
    pub fn forget_entity_visibility(&mut self, entity: Entity, serial: u32) {
        for entry in self.sessions.values_mut() {
            entry.visible_players.remove(&serial);
            entry.visible_mobiles.remove(&serial);
            entry.visible_items.remove(&serial);
            entry.pending_mobile_sync.remove(&entity);
        }
    }

    /// 移除已斷線會話並回傳原登記資料
    pub fn unregister_session_entry(
        &mut self,
        session_id: SessionId,
    ) -> Option<SessionChannelEntry> {
        let removed = self.sessions.remove(&session_id)?;
        self.stats.sessions_disconnected_total += 1;
        if let Some(entity) = removed.ecs_entity {
            self.entity_to_session.remove(&entity);
        }
        Some(removed)
    }

    /// 移除已斷線會話
    pub fn unregister_session(&mut self, session_id: SessionId) -> bool {
        self.unregister_session_entry(session_id).is_some()
    }

    /// 依 ECS 實體反查綁定會話 ID
    pub fn session_for_entity(&self, entity: Entity) -> Option<SessionId> {
        self.entity_to_session.get(&entity).copied()
    }

    /// 非阻塞發送事件給指定會話；若出站接收端已關閉則自動清理失效會話
    pub fn send_event(
        &mut self,
        session_id: SessionId,
        event: EcsToNetEvent,
    ) -> Result<(), BridgeError> {
        let Some(entry) = self.sessions.get(&session_id) else {
            return Err(BridgeError::SessionNotFound(session_id));
        };

        match entry.outbound_tx.try_send(event) {
            Ok(()) => {
                self.stats.events_sent += 1;
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                self.stats.events_dropped_backpressure += 1;
                warn!(
                    "⚠️ 出站通道背壓：會話 {} 封包事件遭丟棄（累計 {} 次）",
                    session_id, self.stats.events_dropped_backpressure
                );
                Err(BridgeError::OutboundFull(session_id))
            }
            Err(TrySendError::Closed(_)) => {
                self.stats.events_dropped_closed += 1;
                warn!(
                    "⚠️ 出站通道關閉：會話 {} 封包事件遭丟棄（累計 {} 次）",
                    session_id, self.stats.events_dropped_closed
                );
                if let Some(removed) = self.unregister_session_entry(session_id)
                    && let Some(entity) = removed.ecs_entity
                {
                    self.stale_entities.push((entity, removed.player_serial));
                }
                Err(BridgeError::OutboundClosed(session_id))
            }
        }
    }

    /// 廣播事件給符合條件的會話，回傳成功送出數量（不因單一慢連線阻塞其餘玩家）
    pub fn broadcast_event<F>(&mut self, mut factory: F) -> usize
    where
        F: FnMut(&SessionChannelEntry) -> Option<EcsToNetEvent>,
    {
        let targets: Vec<SessionId> = self.sessions.keys().copied().collect();
        let mut sent = 0usize;

        for session_id in targets {
            let maybe_event = self.sessions.get(&session_id).and_then(&mut factory);
            let Some(event) = maybe_event else {
                continue;
            };
            match self.send_event(session_id, event) {
                Ok(()) => sent += 1,
                Err(e) => debug!("⚠️ 廣播事件至 {} 略過: {}", session_id, e),
            }
        }

        sent
    }

    /// 通知所有現存會話安全斷線（通常於伺服器關機時呼叫）
    pub fn disconnect_all(&mut self, reason: &str) -> usize {
        let reason_owned = reason.to_string();
        self.broadcast_event(|_| {
            Some(EcsToNetEvent::Disconnect {
                reason: reason_owned.clone(),
            })
        })
    }

    /// 取得目前活動會話數
    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// 取得目前已在世界中登記的玩家數
    pub fn in_world_player_count(&self) -> usize {
        self.sessions.values().filter(|s| s.in_world).count()
    }

    /// 查詢指定會話登記資訊
    pub fn session_entry(&self, session_id: SessionId) -> Option<&SessionChannelEntry> {
        self.sessions.get(&session_id)
    }

    /// 取得指定會話的可變登記資訊
    pub fn session_entry_mut(&mut self, session_id: SessionId) -> Option<&mut SessionChannelEntry> {
        self.sessions.get_mut(&session_id)
    }

    /// 取得目前所有已在世界中的會話識別碼
    pub fn in_world_session_ids(&self) -> Vec<SessionId> {
        self.sessions
            .values()
            .filter(|s| s.in_world)
            .map(|s| s.session_id)
            .collect()
    }

    /// 取得橋接統計指標
    pub fn stats(&self) -> NetworkBridgeStats {
        self.stats
    }
}

/// 擷取玩家實體最新持久化快照（同步負重、物品快照、`CombatStats` 與 `SkillSet` 至 `Player`，純記憶體無 I/O）
pub fn snapshot_player_entity_data(world: &mut World, entity: Entity) -> Option<EntityData> {
    let persistent_entity_id = world
        .get::<SessionLink>(entity)
        .map(|link| link.persistent_entity_id)?;

    crate::core::item_network::sync_player_items_snapshot(world, entity);

    let stats = world.get::<CombatStats>(entity).cloned();
    let skill_entries = world.get::<SkillSet>(entity).map(|skill_set| {
        let mut list: Vec<(u16, u16)> = skill_set
            .skills
            .values()
            .map(|s| {
                let id = skill_id_to_u16(s.id);
                let val = (s.value.clamp(0.0, 6553.5) * 10.0).round() as u16;
                (id, val)
            })
            .collect();
        list.sort_by_key(|(id, _)| *id);
        list
    });

    let needs_player_sync = world.get::<Player>(entity).is_some_and(|p| {
        let stats_diff = stats.as_ref().is_some_and(|s| {
            p.strength != s.strength
                || p.dexterity != s.dexterity
                || p.intelligence != s.intelligence
                || p.hit_points != s.hit_points
                || p.max_hit_points != s.max_hit_points
                || p.mana != s.mana
                || p.max_mana != s.max_mana
                || p.stamina != s.stamina
                || p.max_stamina != s.max_stamina
        });
        let skills_diff = skill_entries
            .as_ref()
            .is_some_and(|entries| !entries.is_empty() && p.skills != *entries);
        stats_diff || skills_diff
    });

    if needs_player_sync && let Some(mut player) = world.get_mut::<Player>(entity) {
        if let Some(s) = stats {
            player.strength = s.strength;
            player.dexterity = s.dexterity;
            player.intelligence = s.intelligence;
            player.hit_points = s.hit_points;
            player.max_hit_points = s.max_hit_points;
            player.mana = s.mana;
            player.max_mana = s.max_mana;
            player.stamina = s.stamina;
            player.max_stamina = s.max_stamina;
        }
        if let Some(entries) = skill_entries
            && !entries.is_empty()
        {
            player.skills = entries;
        }
    }

    let repo = world
        .get_resource::<PersistenceSystem>()
        .and_then(|ps| ps.entity_repository.clone());

    let mut snapshot = match repo {
        Some(repo) => repo.snapshot_entity(entity, world)?,
        None => snapshot_entity_with_defaults(entity, persistent_entity_id, world)?,
    };
    snapshot.entity_id = persistent_entity_id;
    Some(snapshot)
}

/// 線上玩家狀態自動持久化的預設最小間隔（避免戰鬥／移動每 Tick 重複寫盤）
pub const DEFAULT_PLAYER_PERSIST_INTERVAL: Duration = Duration::from_secs(5);

/// 線上玩家持久化節流與變更追蹤資源
///
/// 同時解決兩個問題：
/// 1. 記錄上一次掃描時的 Bevy Change Tick，避免獨佔系統內臨時 `QueryState`
///    永遠將所有曾修改過的組件判定為 `Changed` 而每 Tick 重存。
/// 2. 以實體為粒度套用最小寫入間隔，將戰鬥／移動／連續操作期間的高頻變更
///    合併為週期性批次快照寫入，關鍵生命週期（登出、關機）仍可立即落盤。
#[derive(Resource, Debug, Clone)]
pub struct PlayerPersistenceThrottle {
    min_save_interval: Duration,
    last_run_tick: bevy_ecs::change_detection::Tick,
    last_global_flush: Option<Instant>,
    last_dispatched: HashMap<Entity, Instant>,
    dirty_players: HashSet<Entity>,
    last_saved_components: HashMap<Entity, HashMap<String, Vec<u8>>>,
}

impl Default for PlayerPersistenceThrottle {
    fn default() -> Self {
        Self::with_interval(DEFAULT_PLAYER_PERSIST_INTERVAL)
    }
}

impl PlayerPersistenceThrottle {
    /// 以指定最小持久化間隔建立節流資源
    pub fn with_interval(min_save_interval: Duration) -> Self {
        Self {
            min_save_interval,
            last_run_tick: bevy_ecs::change_detection::Tick::new(0),
            last_global_flush: None,
            last_dispatched: HashMap::new(),
            dirty_players: HashSet::new(),
            last_saved_components: HashMap::new(),
        }
    }

    /// 取得最小持久化間隔
    pub fn min_save_interval(&self) -> Duration {
        self.min_save_interval
    }

    /// 調整最小持久化間隔
    pub fn set_min_save_interval(&mut self, interval: Duration) {
        self.min_save_interval = interval;
    }

    /// 標記指定玩家有待落盤的狀態變更
    pub fn mark_dirty(&mut self, entity: Entity) {
        self.dirty_players.insert(entity);
    }

    /// 移除已離線或銷毀的玩家追蹤紀錄
    pub fn remove_entity(&mut self, entity: Entity) {
        self.dirty_players.remove(&entity);
        self.last_dispatched.remove(&entity);
        self.last_saved_components.remove(&entity);
    }

    /// 查詢指定玩家目前是否待保存
    pub fn is_dirty(&self, entity: Entity) -> bool {
        self.dirty_players.contains(&entity)
    }

    fn is_global_due(&self, now: Instant) -> bool {
        self.last_global_flush
            .is_none_or(|last| now.duration_since(last) >= self.min_save_interval)
    }
}

/// 擷取非玩家附屬實體快照（供跨實體原子寫入使用，無任何磁碟 I/O）
fn snapshot_extra_entity_data(world: &World, entity: Entity) -> Option<EntityData> {
    if !world.entities().contains(entity) {
        return None;
    }
    let repo = world
        .get_resource::<PersistenceSystem>()
        .and_then(|ps| ps.entity_repository.clone());
    match repo {
        Some(repo) => repo.snapshot_entity(entity, world),
        None => snapshot_entity_with_defaults(entity, entity.to_bits(), world),
    }
}

/// 將玩家與關聯實體（例如丟棄至地面的物品）合併為單一 `SaveEntities` 批次，
/// 確保背景 `SqliteEntityStore::save_entities_data` 在同一個 SQLite `TRANSACTION` 中原子提交。
pub fn persist_player_and_entities_atomic(
    world: &mut World,
    player: Entity,
    extra_entities: &[Entity],
) -> usize {
    let mut snapshots = Vec::with_capacity(1 + extra_entities.len());
    let mut player_components: Option<HashMap<String, Vec<u8>>> = None;
    if let Some(player_snap) = snapshot_player_entity_data(world, player) {
        player_components = Some(player_snap.components.clone());
        snapshots.push(player_snap);
    }
    for &extra in extra_entities {
        if let Some(extra_snap) = snapshot_extra_entity_data(world, extra) {
            snapshots.push(extra_snap);
        }
    }
    let count = snapshots.len();
    if count == 0 {
        return 0;
    }

    let (worker, store) = {
        let persistence = world.get_resource::<PersistenceSystem>();
        (
            persistence.and_then(|ps| ps.snapshot_worker.clone()),
            persistence.and_then(|ps| ps.entity_repository.clone()),
        )
    };
    let persisted = match worker {
        Some(worker) => worker.try_send_entities(snapshots),
        None => match store {
            Some(store) => store.save_entities_data(&snapshots),
            None => {
                warn!(
                    "⚠️ 跨實體原子快照無法落盤 (count={}): 背景佇列與實體倉庫皆不可用",
                    count
                );
                return 0;
            }
        },
    };
    if let Err(e) = persisted {
        warn!(
            "⚠️ 跨實體原子快照派發至背景持久化失敗 (count={}): {}",
            count, e
        );
        if let Some(mut throttle) = world.get_resource_mut::<PlayerPersistenceThrottle>() {
            throttle.dirty_players.insert(player);
        }
        return 0;
    }

    if !world.contains_resource::<PlayerPersistenceThrottle>() {
        world.init_resource::<PlayerPersistenceThrottle>();
    }
    let now = Instant::now();
    let mut throttle = world.resource_mut::<PlayerPersistenceThrottle>();
    throttle.dirty_players.remove(&player);
    throttle.last_dispatched.insert(player, now);
    if let Some(components) = player_components {
        throttle.last_saved_components.insert(player, components);
    }
    count
}

/// 立即擷取玩家快照並以非阻塞方式送往背景持久化執行緒（繞過節流，供關機／強制存檔使用）；
/// 佇列背壓時先排空既有快照再重試，無背景管線時則以同步 SQLite 事務直寫，
/// 確保關機／登出不會遺失最新技能與三圍狀態。
pub fn persist_player_entity_immediate(world: &mut World, entity: Entity) -> Option<EntityData> {
    let snapshot = snapshot_player_entity_data(world, entity)?;
    let (worker, store) = {
        let persistence = world.get_resource::<PersistenceSystem>();
        (
            persistence.and_then(|ps| ps.snapshot_worker.clone()),
            persistence.and_then(|ps| ps.entity_repository.clone()),
        )
    };

    let persisted = match &worker {
        Some(worker) => match worker.try_send_entity(snapshot.clone()) {
            Ok(()) => true,
            Err(e) => {
                warn!(
                    "⚠️ 派發玩家實體 {} 快照失敗（{}），排空既有佇列後重試以維持 Last-Write-Wins",
                    snapshot.entity_id, e
                );
                // 先確保較舊的排隊快照完成落盤，再重試本次最新快照，避免舊資料覆蓋新資料
                if worker.flush_blocking(Duration::from_secs(2)).is_ok() {
                    match worker.try_send_entity(snapshot.clone()) {
                        Ok(()) => true,
                        Err(retry_err) => {
                            error!(
                                "❌ 玩家實體 {} 快照重試派發失敗: {}",
                                snapshot.entity_id, retry_err
                            );
                            false
                        }
                    }
                } else {
                    error!(
                        "❌ 玩家實體 {} 快照無法派發：背景持久化佇列排空失敗",
                        snapshot.entity_id
                    );
                    false
                }
            }
        },
        None => match store.as_ref() {
            Some(store) => match store.save_entity_data(&snapshot) {
                Ok(()) => {
                    debug!("✅ 玩家實體 {} 已同步寫入 SQLite", snapshot.entity_id);
                    true
                }
                Err(e) => {
                    error!(
                        "❌ 玩家實體 {} 同步寫入 SQLite 失敗: {}",
                        snapshot.entity_id, e
                    );
                    false
                }
            },
            None => {
                error!(
                    "❌ 玩家實體 {} 無法落盤：背景佇列與實體倉庫皆不可用",
                    snapshot.entity_id
                );
                false
            }
        },
    };

    if !world.contains_resource::<PlayerPersistenceThrottle>() {
        world.init_resource::<PlayerPersistenceThrottle>();
    }
    let now = Instant::now();
    let mut throttle = world.resource_mut::<PlayerPersistenceThrottle>();
    if persisted {
        throttle.dirty_players.remove(&entity);
        throttle.last_dispatched.insert(entity, now);
        throttle.last_global_flush = Some(now);
        throttle
            .last_saved_components
            .insert(entity, snapshot.components.clone());
    } else {
        throttle.dirty_players.insert(entity);
    }

    Some(snapshot)
}

/// 擷取玩家快照並以非阻塞方式送往背景持久化執行緒（受 [`PlayerPersistenceThrottle`] 全域視窗節流保護）
///
/// 若全域落盤視窗尚未到期，僅標記為髒並交由 [`player_state_persistence_system`]
/// 於視窗期滿後將所有變更玩家合併為單一 SQLite 批次事務寫盤，避免多人操作各自觸發獨立交易。
pub fn persist_player_entity_non_blocking(world: &mut World, entity: Entity) -> Option<EntityData> {
    let has_worker = world
        .get_resource::<PersistenceSystem>()
        .is_some_and(|ps| ps.snapshot_worker.is_some());
    if !has_worker {
        // 無背景管線時退回同步直寫，避免物品／技能操作只產生快照卻未落盤
        return persist_player_entity_immediate(world, entity);
    }

    if !world.contains_resource::<PlayerPersistenceThrottle>() {
        world.init_resource::<PlayerPersistenceThrottle>();
    }
    let now = Instant::now();
    let is_due = {
        let mut throttle = world.resource_mut::<PlayerPersistenceThrottle>();
        if throttle.is_global_due(now) {
            true
        } else {
            throttle.dirty_players.insert(entity);
            false
        }
    };

    if !is_due {
        return None;
    }

    persist_player_entity_immediate(world, entity)
}

/// 監聽在線玩家位置、戰鬥屬性、三圍屬性／鎖定、技能、個人簡介與物品快照變更，
/// 經節流與去重合併後以非阻塞批次方式派發背景持久化
pub fn player_state_persistence_system(world: &mut World) {
    let Some(worker) = world
        .get_resource::<PersistenceSystem>()
        .and_then(|ps| ps.snapshot_worker.clone())
    else {
        return;
    };

    if !world.contains_resource::<PlayerPersistenceThrottle>() {
        world.init_resource::<PlayerPersistenceThrottle>();
    }

    let this_tick = world.read_change_tick();
    let last_run_tick = world.resource::<PlayerPersistenceThrottle>().last_run_tick;

    let newly_changed: Vec<Entity> =
        {
            let mut query = world.query_filtered::<(
                Entity,
                Option<Ref<Transform>>,
                Option<Ref<CombatStats>>,
                Option<Ref<Player>>,
                Option<Ref<SkillSet>>,
                Option<Ref<PlayerProfile>>,
                Option<Ref<PersistedPlayerItems>>,
                Option<Ref<ResurrectionQuota>>,
            ), (With<SessionLink>, With<Player>)>();

            query
                .iter(world)
                .filter_map(|(entity, t, cs, p, ss, pp, pi, rq)| {
                    let changed =
                        t.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        }) || cs.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        }) || p.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        }) || ss.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        }) || pp.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        }) || pi.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        }) || rq.as_ref().is_some_and(|c| {
                            c.last_changed().is_newer_than(last_run_tick, this_tick)
                        });
                    changed.then_some(entity)
                })
                .collect()
        };

    let now = Instant::now();
    let due_players: Vec<Entity> =
        world.resource_scope::<PlayerPersistenceThrottle, _>(|world, mut throttle| {
            for entity in newly_changed {
                throttle.dirty_players.insert(entity);
            }

            // 清理已不在 World 中的過期追蹤實體
            throttle
                .dirty_players
                .retain(|&e| world.entities().contains(e));
            throttle
                .last_dispatched
                .retain(|&e, _| world.entities().contains(e));
            throttle
                .last_saved_components
                .retain(|&e, _| world.entities().contains(e));

            if !throttle.dirty_players.is_empty() && throttle.is_global_due(now) {
                throttle.dirty_players.drain().collect()
            } else {
                Vec::new()
            }
        });

    if !due_players.is_empty() {
        let mut snapshots = Vec::with_capacity(due_players.len());
        let mut changed_entries = Vec::with_capacity(due_players.len());
        for entity in due_players {
            if let Some(snapshot) = snapshot_player_entity_data(world, entity) {
                let unchanged = world
                    .resource::<PlayerPersistenceThrottle>()
                    .last_saved_components
                    .get(&entity)
                    .is_some_and(|prev| *prev == snapshot.components);
                if unchanged {
                    continue;
                }
                changed_entries.push((entity, snapshot.components.clone()));
                snapshots.push(snapshot);
            }
        }
        if !snapshots.is_empty() {
            match worker.try_send_entities(snapshots) {
                Ok(()) => {
                    let mut throttle = world.resource_mut::<PlayerPersistenceThrottle>();
                    throttle.last_global_flush = Some(now);
                    for (entity, components) in changed_entries {
                        throttle.last_dispatched.insert(entity, now);
                        throttle.last_saved_components.insert(entity, components);
                    }
                }
                Err(e) => {
                    // 派發失敗（佇列已滿／管線關閉）：保留 dirty 旗標，下一輪節流視窗重新嘗試
                    let mut throttle = world.resource_mut::<PlayerPersistenceThrottle>();
                    for (entity, _) in changed_entries {
                        throttle.dirty_players.insert(entity);
                    }
                    warn!(
                        "⚠️ 在線玩家快照派發至背景持久化失敗，已保留待存檔標記: {}",
                        e
                    );
                }
            }
        }
    }

    // 記錄本次執行完成的 tick 並將 world change tick 推進一格，
    // 確保本系統內部同步 Player/PersistedPlayerItems 的寫入不會在下一幀被誤判，
    // 且後續外部對組件的任何修改都會落在 completed_tick + 1 而被精準偵測。
    let completed_tick = world.read_change_tick();
    world.increment_change_tick();
    world
        .resource_mut::<PlayerPersistenceThrottle>()
        .last_run_tick = completed_tick;
}

/// 銷毀已離線或被替換的玩家 ECS 實體，於銷毀前先寫入／回傳最新快照，並通知視野內其餘在線玩家移除該物件 (`0x1D`)
pub fn despawn_player_entity_and_notify(
    world: &mut World,
    entity: Entity,
    serial_hint: Option<u32>,
) {
    despawn_player_entity_and_notify_with_reply(world, entity, serial_hint, None);
}

fn despawn_player_entity_and_notify_with_reply(
    world: &mut World,
    entity: Entity,
    serial_hint: Option<u32>,
    persist_reply: Option<tokio::sync::oneshot::Sender<DisconnectPersistResult>>,
) {
    let entity_alive = world.entities().contains(entity);
    if entity_alive {
        crate::core::item_network::release_carried_item(world, entity);
    }
    // 登出／反生成時同步清掉戰技與架勢狀態，避免殘留圖示。
    if let Some(mut manager) = world.get_resource_mut::<CombatAbilityManager>() {
        manager.remove(entity);
    }
    if let Some(mut throttle) = world.get_resource_mut::<PlayerPersistenceThrottle>() {
        throttle.remove_entity(entity);
    }

    let snapshot = if entity_alive {
        snapshot_player_entity_data(world, entity)
    } else {
        None
    };
    let worker = world
        .get_resource::<PersistenceSystem>()
        .and_then(|ps| ps.snapshot_worker.clone());

    match (snapshot, persist_reply) {
        (Some(data), Some(reply_tx)) => {
            if let Some(worker) = worker {
                match worker.try_send_entity_and_ack(data) {
                    Ok(ack_rx) => {
                        if let Err(DisconnectPersistResult::PendingWorkerAck(_)) =
                            reply_tx.send(DisconnectPersistResult::PendingWorkerAck(ack_rx))
                        {
                            debug!("🔌 登出持久化回覆通道已提前關閉（已交由背景佇列落盤）");
                        }
                    }
                    Err((returned_data, err)) => {
                        warn!(
                            "⚠️ 離線快照改由網路層同步回退落盤 (entity_id={}): {}",
                            returned_data.entity_id, err
                        );
                        let _ =
                            reply_tx.send(DisconnectPersistResult::FallbackSnapshot(returned_data));
                    }
                }
            } else {
                let _ = reply_tx.send(DisconnectPersistResult::FallbackSnapshot(data));
            }
        }
        (Some(data), None) => {
            if let Some(worker) = worker
                && let Err(e) = worker.try_send_entity(data)
            {
                warn!("⚠️ 離線快照送往背景持久化失敗: {}", e);
            }
        }
        (None, Some(reply_tx)) => {
            let _ = reply_tx.send(DisconnectPersistResult::NoPlayerEntity);
        }
        (None, None) => {}
    }

    if world.entities().contains(entity) {
        crate::core::item_network::despawn_player_equipment(world, entity);
    }
    let mut resolved_serial = serial_hint
        .or_else(|| {
            world
                .get::<SessionLink>(entity)
                .map(|link| link.player_serial)
        })
        .or_else(|| world.get::<NetworkSerial>(entity).map(|ns| ns.serial));

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
        && let Some(unregistered) = mapping.unregister_entity(entity)
        && resolved_serial.is_none()
    {
        resolved_serial = Some(unregistered);
    }

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        bridge.remove_entity_mapping(entity);
        if let Some(serial) = resolved_serial {
            let watchers: Vec<SessionId> = bridge
                .sessions
                .values_mut()
                .filter_map(|entry| {
                    if entry.in_world && entry.visible_players.remove(&serial) {
                        Some(entry.session_id)
                    } else {
                        None
                    }
                })
                .collect();

            for watcher_sid in watchers {
                if let Err(e) = bridge.send_event(
                    watcher_sid,
                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                ) {
                    debug!(
                        "⚠️ 通知 {} 刪除離開視野玩家 0x{:08X} 失敗: {}",
                        watcher_sid, serial, e
                    );
                }
            }
        }
    }

    if world.entities().contains(entity) {
        world.despawn(entity);
        info!(
            "🧹 已清理離線玩家 ECS 實體 {:?} (serial={:?})",
            entity, resolved_serial
        );
    }
}

/// 清理橋接器累積的失效玩家實體
fn drain_and_despawn_stale_entities(world: &mut World) {
    let stale = {
        let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
            return;
        };
        bridge.take_stale_entities()
    };

    for (entity, serial_hint) in stale {
        despawn_player_entity_and_notify(world, entity, serial_hint);
    }
}

/// 在完整 Bevy [`World`] 上下文內排空並處理本幀網路層命令：
/// - `SessionConnected`：登記會話並回覆 `SessionRegistered`
/// - `PlayerEnterWorld`：生成玩家 ECS 實體、登記 [`EntityMappingManager`]、發送進遊戲初始化封包序列並同步周圍玩家
/// - `PlayerMoveRequest`：驗證後寫入 [`MoveCommandQueue`] 交由 ECS 移動系統處理
/// - `SessionDisconnected`：同步銷毀對應玩家 ECS 實體、解除映射並通知周圍玩家 (`0x1D`)
pub fn process_network_commands_in_world(world: &mut World) -> usize {
    let commands = {
        let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
            return 0;
        };
        let cmds = bridge.drain_commands();
        bridge.record_commands_received(cmds.len());
        cmds
    };
    let count = commands.len();

    drain_and_despawn_stale_entities(world);

    for cmd in commands {
        match cmd {
            NetToEcsCommand::SessionConnected {
                session_id,
                addr,
                outbound_tx,
            } => {
                if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
                    bridge.register_session(session_id, addr, outbound_tx);
                    if let Err(e) = bridge
                        .send_event(session_id, EcsToNetEvent::SessionRegistered { session_id })
                    {
                        warn!("⚠️ 回覆會話註冊事件失敗 ({}): {}", session_id, e);
                    }
                }
            }
            NetToEcsCommand::SessionDisconnected {
                session_id,
                account,
                player_serial,
                player_entity_id,
                persist_reply,
            } => {
                let removed = world
                    .get_resource_mut::<EcsNetworkBridge>()
                    .and_then(|mut bridge| bridge.unregister_session_entry(session_id));

                // Help Gump 防偽狀態隨會話結束清理，避免殘留或會話重用誤判。
                if let Some(mut pending) =
                    world.get_resource_mut::<crate::core::help_gump::PendingHelpGumpRegistry>()
                {
                    pending.clear_session(session_id.0);
                }

                let serial_hint = removed
                    .as_ref()
                    .and_then(|entry| entry.player_serial)
                    .or(player_serial);

                // 月門選單與區域駐留狀態清理：避免斷線殘留或會話重用誤判。
                crate::core::ecs::systems::world_objects::handle_moongate_disconnect(
                    world, session_id,
                );

                // 組隊清理必須在玩家 despawn 前完成：leader 離線＝解散，成員離線＝即時移除。
                if let Some(serial) = serial_hint {
                    party::handle_party_disconnect(world, serial);
                    // 聊天頻道清理：斷線自動退頻。
                    chat::handle_chat_disconnect(world, serial);
                }

                // `GM-07`：清理該會話尚未回應的 `0x6C` 準星上下文，避免殘留到下一會話。
                if let Some(mut registry) =
                    world.get_resource_mut::<crate::core::target_cursor::TargetCursorRegistry>()
                {
                    registry
                        .invalidate_player_cursors(session_id.0, serial_hint.unwrap_or_default());
                }

                let target_entity = removed
                    .as_ref()
                    .and_then(|entry| entry.ecs_entity)
                    .or_else(|| {
                        serial_hint.and_then(|serial| {
                            world
                                .get_resource::<EntityMappingManager>()
                                .and_then(|mapping| mapping.get_entity(serial))
                        })
                    })
                    .or_else(|| {
                        player_entity_id.and_then(|bits| {
                            let candidate = Entity::from_bits(bits);
                            world
                                .get::<SessionLink>(candidate)
                                .filter(|link| link.session_id == session_id)
                                .map(|_| candidate)
                        })
                    });

                if let Some(serial) = serial_hint {
                    // 斷線／舊連線被替換時同步釋放該角色的抓取狀態，避免新舊連線交錯污染。
                    crate::core::item_network::cleanup_holding_state_on_disconnect(
                        world,
                        serial,
                        target_entity,
                    );
                    crate::core::ecs::systems::resurrection::clear_resurrection_state_for_player(
                        world,
                        serial,
                        target_entity,
                    );
                }

                if let Some(entity) = target_entity {
                    crate::core::secure_trade::cancel_trade_for_player(
                        world,
                        entity,
                        crate::core::secure_trade::TradeCancelReason::Disconnect,
                    );
                    despawn_player_entity_and_notify_with_reply(
                        world,
                        entity,
                        serial_hint,
                        persist_reply,
                    );
                } else if let Some(reply_tx) = persist_reply {
                    let _ = reply_tx.send(DisconnectPersistResult::NoPlayerEntity);
                }

                debug!(
                    "🔌 ECS 橋接器處理會話斷線: {} (existed={}, account={:?}, serial={:?}, entity={:?})",
                    session_id,
                    removed.is_some(),
                    account,
                    serial_hint,
                    target_entity
                );
            }
            NetToEcsCommand::PlayerEnterWorld {
                session_id,
                account,
                character_name,
                player_serial,
                player_entity_id,
                x,
                y,
                z,
                map_id,
                facing,
                profile,
            } => {
                handle_player_enter_world_in_world(
                    world,
                    session_id,
                    account,
                    character_name,
                    player_serial,
                    player_entity_id,
                    x,
                    y,
                    z,
                    map_id,
                    facing,
                    *profile,
                );
            }
            NetToEcsCommand::PlayerMoveRequest {
                session_id,
                player_serial,
                direction,
                sequence,
            } => {
                let target_entity = world
                    .get_resource::<EcsNetworkBridge>()
                    .and_then(|bridge| bridge.session_entry(session_id))
                    .filter(|entry| entry.in_world && entry.player_serial == Some(player_serial))
                    .and_then(|entry| entry.ecs_entity);

                let Some(ecs_entity) = target_entity else {
                    warn!(
                        "⚠️ 忽略未就緒或序列號不符的移動請求: {} serial=0x{:08X} dir=0x{:02X} seq={}",
                        session_id, player_serial, direction, sequence
                    );
                    continue;
                };

                // HP-09：自助回城倒數期間禁止移動，任何移動請求即視為主動中斷。
                if crate::core::ecs::systems::return_to_town::is_return_to_town_immobilized(
                    world, ecs_entity,
                ) {
                    crate::core::ecs::systems::return_to_town::interrupt_return_to_town(
                        world,
                        ecs_entity,
                        crate::core::ecs::systems::return_to_town::ReturnToTownInterruptReason::Moved,
                    );
                    continue;
                }

                if let Some(mut queue) = world.get_resource_mut::<MoveCommandQueue>() {
                    queue.add_command(MoveCommand::from_network(
                        ecs_entity,
                        session_id,
                        player_serial,
                        direction,
                        sequence,
                    ));
                } else {
                    warn!("⚠️ ECS World 缺少 MoveCommandQueue，無法派發移動請求");
                }
            }
            NetToEcsCommand::PlayerAttackRequest {
                session_id,
                attacker_serial,
                target_serial,
            } => {
                handle_player_attack_in_world(world, session_id, attacker_serial, target_serial);
            }
            NetToEcsCommand::PlayerSpeech {
                session_id,
                speaker_serial,
                speech_type,
                hue,
                font,
                language,
                text,
                keywords,
                unicode,
            } => {
                handle_player_speech_in_world(
                    world,
                    session_id,
                    speaker_serial,
                    speech_type,
                    hue,
                    font,
                    language,
                    text,
                    keywords,
                    unicode,
                );
            }
            NetToEcsCommand::Ping { session_id, seed } => {
                if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
                    && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::Pong { seed })
                {
                    debug!("⚠️ 回覆 Pong 失敗 ({}): {}", session_id, e);
                }
            }
            NetToEcsCommand::PlayerUseItem {
                session_id,
                player_serial,
                item_serial,
            } => {
                crate::core::item_network::handle_use_item(
                    world,
                    session_id,
                    player_serial,
                    item_serial,
                );
            }
            NetToEcsCommand::PlayerLiftItem {
                session_id,
                player_serial,
                item_serial,
                amount,
            } => {
                crate::core::item_network::handle_lift_item(
                    world,
                    session_id,
                    player_serial,
                    item_serial,
                    amount,
                );
            }
            NetToEcsCommand::PlayerDropItem {
                session_id,
                player_serial,
                item_serial,
                x,
                y,
                z,
                container,
            } => {
                crate::core::item_network::handle_drop_item(
                    world,
                    session_id,
                    player_serial,
                    item_serial,
                    x,
                    y,
                    z,
                    container,
                );
            }
            NetToEcsCommand::PlayerEquipItem {
                session_id,
                player_serial,
                item_serial,
                layer,
                target_serial,
            } => {
                crate::core::item_network::handle_equip_item(
                    world,
                    session_id,
                    player_serial,
                    item_serial,
                    layer,
                    target_serial,
                );
            }
            NetToEcsCommand::PlayerStatusQuery {
                session_id,
                player_serial,
                request_type,
                target_serial,
            } => {
                handle_player_status_query_in_world(
                    world,
                    session_id,
                    player_serial,
                    request_type,
                    target_serial,
                );
            }
            NetToEcsCommand::PlayerNameQuery {
                session_id,
                player_serial,
                target_serial,
            } => {
                handle_player_name_query_in_world(world, session_id, player_serial, target_serial);
            }
            NetToEcsCommand::PlayerSingleClick {
                session_id,
                player_serial,
                target_serial,
            } => {
                handle_player_single_click_in_world(
                    world,
                    session_id,
                    player_serial,
                    target_serial,
                );
            }
            NetToEcsCommand::PlayerMegaClilocQuery {
                session_id,
                player_serial,
                target_serials,
            } => {
                handle_player_mega_cliloc_query_in_world(
                    world,
                    session_id,
                    player_serial,
                    &target_serials,
                );
            }
            NetToEcsCommand::PlayerSetWarMode {
                session_id,
                player_serial,
                war,
            } => {
                handle_player_set_war_mode_in_world(world, session_id, player_serial, war);
            }
            NetToEcsCommand::PlayerProfileRequest {
                session_id,
                player_serial,
                target_serial,
                update,
                text,
            } => {
                handle_player_profile_request_in_world(
                    world,
                    session_id,
                    player_serial,
                    target_serial,
                    update,
                    text,
                );
            }
            NetToEcsCommand::PlayerExtendedCommand {
                session_id,
                player_serial,
                subcommand,
                payload,
            } => {
                handle_player_extended_command_in_world(
                    world,
                    session_id,
                    player_serial,
                    subcommand,
                    &payload,
                );
            }
            NetToEcsCommand::OpenVirtueGump {
                session_id,
                player_serial,
            } => {
                handle_open_virtue_gump_in_world(world, session_id, player_serial);
            }
            NetToEcsCommand::OpenSpellbook {
                session_id,
                player_serial,
            } => {
                crate::core::item_network::handle_open_player_spellbook(
                    world,
                    session_id,
                    player_serial,
                );
            }
            NetToEcsCommand::PlayerEncodedCommand {
                session_id,
                player_serial,
                serial,
                subcommand,
                payload,
            } => {
                handle_player_encoded_command_in_world(
                    world,
                    session_id,
                    player_serial,
                    serial,
                    subcommand,
                    &payload,
                );
            }
            NetToEcsCommand::PlayerChatCommand {
                session_id,
                player_serial,
                language,
                command,
                body,
            } => {
                chat::handle_chat_command(
                    world,
                    session_id,
                    player_serial,
                    language,
                    command,
                    &body,
                );
            }
            NetToEcsCommand::PlayerHelpRequest {
                session_id,
                player_serial,
            } => {
                handle_player_help_request_in_world(world, session_id, player_serial);
            }
            NetToEcsCommand::PlayerTargetResponse {
                session_id,
                player_serial,
                cursor_target,
                cursor_id,
                cursor_flags,
                target_serial,
                x,
                y,
                z,
                graphic,
            } => {
                handle_player_target_response_in_world(
                    world,
                    session_id,
                    player_serial,
                    cursor_target,
                    cursor_id,
                    cursor_flags,
                    target_serial,
                    x,
                    y,
                    z,
                    graphic,
                );
            }
            NetToEcsCommand::PlayerGumpResponse {
                session_id,
                player_serial,
                serial,
                gump_id,
                button_id,
                switches,
                text_entries,
            } => {
                handle_player_gump_response_in_world(
                    world,
                    session_id,
                    player_serial,
                    serial,
                    gump_id,
                    button_id,
                    &switches,
                    &text_entries,
                );
            }
            NetToEcsCommand::PlayerSkillLockUpdate {
                session_id,
                player_serial,
                kind,
                skill_id,
                lock,
            } => {
                handle_player_skill_lock_update_in_world(
                    world,
                    session_id,
                    player_serial,
                    kind,
                    skill_id,
                    lock,
                );
            }
            NetToEcsCommand::UseActiveSkill {
                session_id,
                player_serial,
                skill_id,
            } => {
                dispatch_skill_request_in_world(
                    world,
                    session_id,
                    player_serial,
                    SkillDispatchKind::UseSkill { skill_id },
                );
            }
            NetToEcsCommand::CastSpellReq {
                session_id,
                player_serial,
                spell_id,
            } => {
                dispatch_skill_request_in_world(
                    world,
                    session_id,
                    player_serial,
                    SkillDispatchKind::CastSpell { spell_id },
                );
            }
            NetToEcsCommand::PlayerBuyItems {
                session_id,
                player_serial,
                vendor_serial,
                items,
            } => {
                handle_player_buy_in_world(world, session_id, player_serial, vendor_serial, items);
            }
            NetToEcsCommand::PlayerSellItems {
                session_id,
                player_serial,
                vendor_serial,
                items,
            } => {
                handle_player_sell_in_world(world, session_id, player_serial, vendor_serial, items);
            }
            NetToEcsCommand::PlayerSecureTrade {
                session_id,
                player_serial,
                action,
                serial,
                first_container,
                second_container,
            } => {
                handle_player_secure_trade_in_world(
                    world,
                    session_id,
                    player_serial,
                    action,
                    serial,
                    first_container,
                    second_container,
                );
            }
        }
    }

    // 戰技／架勢超時清理與 `0xBF 0x21` 圖示下發（每 tick 一次）。
    process_combat_ability_lifecycle_in_world(world);

    // 安全交易距離／狀態檢查：超距或失效時自動回滾並關閉雙方 0x6F 視窗。
    crate::core::secure_trade::check_active_trades_range(world);

    // 組隊邀請逾期清理（以 `Instant::now()` 驅動，無背景阻塞 I/O）。
    party::tick_party_invitations(world, Instant::now());

    drain_and_despawn_stale_entities(world);
    count
}

/// 各語音類型的聽見範圍（格）：Whisper=2、Yell=18，其餘（Say/Emote 等）=14
pub fn speech_range_for(speech_type: u8) -> i32 {
    match speech_type & 0x3F {
        0x08 => 2,
        0x09 => 18,
        _ => 14,
    }
}

/// 處理玩家語音：依說話者座標與範圍查詢同地圖在線玩家，並回送 `0x1C` / `0xAE`
#[allow(clippy::too_many_arguments)]
fn handle_player_speech_in_world(
    world: &mut World,
    session_id: SessionId,
    speaker_serial: u32,
    speech_type: u8,
    hue: u16,
    font: u16,
    language: String,
    text: String,
    keywords: Vec<u16>,
    unicode: bool,
) {
    let (speaker_entity, entry_present, in_world, expected_serial, ecs_entity) =
        match world
            .get_resource::<EcsNetworkBridge>()
            .and_then(|bridge| bridge.session_entry(session_id))
        {
            Some(entry) => {
                let matched = if entry.in_world && entry.player_serial == Some(speaker_serial) {
                    entry.ecs_entity
                } else {
                    None
                };
                (
                    matched,
                    true,
                    Some(entry.in_world),
                    entry.player_serial,
                    entry.ecs_entity,
                )
            }
            None => (None, false, None, None, None),
        };
    let Some(speaker_entity) = speaker_entity else {
        warn!(
            session_id = %session_id,
            speaker_serial = %format_args!("0x{speaker_serial:08X}"),
            entry_present,
            in_world = ?in_world,
            expected_serial = expected_serial.map(|s| format!("0x{s:08X}")).as_deref().unwrap_or("None"),
            actual_serial = %format_args!("0x{speaker_serial:08X}"),
            ecs_entity = ?ecs_entity,
            text = ?text,
            "⚠️ 語音入口閘門驗證失敗（未就緒、序列號不符或缺少實體），拒絕廣播/指令"
        );
        // 不可歸屬的語音缺乏可靠的說話者位置與身份，不得 fall through 至一般聊天廣播
        // （避免 AOI 位置錯誤或跨玩家冒名洩漏）；若會話仍可定址，回送中性系統提示以免靜默吞訊。
        if entry_present {
            send_sys_message(world, session_id, "目前無法處理你的語音，請稍後重試。");
        }
        return;
    };

    let (sx, sy, map_id, name, body_type) = {
        let Some(transform) = world.get::<Transform>(speaker_entity) else {
            let bank_match_mode = world
                .get_resource::<BankSpeechConfig>()
                .map(|cfg| cfg.match_mode)
                .unwrap_or_default();
            if let Some(command) = parse_bank_speech_command(&keywords, &text, bank_match_mode) {
                handle_bank_command_in_world(
                    world,
                    session_id,
                    speaker_entity,
                    speaker_serial,
                    command,
                );
            } else {
                warn!(
                    "⚠️ 忽略缺少 Transform 的玩家語音: entity={:?} serial=0x{:08X} session={:?}",
                    speaker_entity, speaker_serial, session_id
                );
            }
            return;
        };
        let name = world
            .get::<Player>(speaker_entity)
            .map(|p| p.character_name.clone())
            .unwrap_or_default();
        let body_type = world
            .get::<UoAppearance>(speaker_entity)
            .map(|a| a.body_type)
            .unwrap_or(400);
        (
            transform.position.x.round() as i32,
            transform.position.y.round() as i32,
            transform.map_id,
            name,
            body_type,
        )
    };

    // GM 天氣管理指令（[weather ...）：非 GM 或非指令時不攔截，回歸一般聊天流程
    if crate::core::ecs::systems::weather::handle_weather_gm_command_in_world(
        world,
        session_id,
        speaker_serial,
        &text,
    ) {
        return;
    }

    // [GM-02 / GM-03] `[` 或 `.` 前綴語音視為 GM 指令：不廣播給周邊玩家，改由指令分發器處理。
    if crate::core::ecs::systems::gm::is_gm_command_text(&text)
        && crate::core::ecs::systems::gm::dispatch_gm_command_in_world(
            world,
            session_id,
            speaker_serial,
            &text,
        )
    {
        return;
    }

    // 非 GM Help 指令入口：與 GM `[help` 不衝突，開啟同一五分頁 Gump。
    if crate::core::help_gump::is_player_help_command(&text) {
        open_help_gump_in_world(
            world,
            session_id,
            speaker_serial,
            speaker_entity,
            crate::core::help_gump::HelpGumpTab::Page,
        );
        return;
    }

    let bank_match_mode = world
        .get_resource::<BankSpeechConfig>()
        .map(|cfg| cfg.match_mode)
        .unwrap_or_default();
    if let Some(command) = parse_bank_speech_command(&keywords, &text, bank_match_mode) {
        handle_bank_command_in_world(world, session_id, speaker_entity, speaker_serial, command);
        return;
    }

    // [T-04-04] 房屋物品 Lockdown／Secure 語音指令（`house lock|unlock|secure|unsecure`）。
    if crate::core::ecs::systems::housing_items::is_house_item_speech_command(&text) {
        crate::core::ecs::systems::housing_items::handle_house_item_speech_command(
            world,
            session_id,
            speaker_entity,
            speaker_serial,
            &text,
        );
        return;
    }

    // [T-04-03] 房屋授權名單語音指令：僅攔截 `house`／`home` 前綴。
    if crate::core::ecs::systems::housing_access::is_house_access_speech_command(&text) {
        crate::core::ecs::systems::housing_access::handle_house_access_speech_command(
            world,
            session_id,
            speaker_entity,
            speaker_serial,
            &text,
        );
        return;
    }

    if let Some(cmd) = parse_vendor_command(&text) {
        handle_vendor_command_in_world(
            world,
            session_id,
            speaker_entity,
            speaker_serial,
            (sx, sy, map_id),
            cmd,
        );
        return;
    }

    if let Some(cmd) = crate::core::ecs::systems::stable::parse_stable_speech_command(&text) {
        crate::core::ecs::systems::stable::handle_stable_speech_command_in_world(
            world,
            session_id,
            speaker_entity,
            speaker_serial,
            cmd,
        );
        return;
    }

    // [W-24] 職業訓練師：`train` 列出附近可教授技能；`train <技能名稱>` 付費訓練。
    if let Some((skill_name, _is_list)) = parse_train_command(&text) {
        if world.get_resource::<PendingTrainRequest>().is_none() {
            world.insert_resource(PendingTrainRequest::default());
        }
        if let Some(mut queue) = world.get_resource_mut::<PendingTrainRequest>() {
            queue.requests.push_back(TrainRequest {
                player_entity: speaker_entity,
                session_id,
                player_serial: speaker_serial,
                skill_name,
            });
        }
        return;
    }

    // [W-24 / T-01-16] 城區守衛：守護區域內喊叫 `guards`，守衛會前往制伏附近的紅名／灰名犯罪者。
    if crate::core::ecs::systems::guards::is_guards_speech_command(&text) {
        if world.get_resource::<PendingGuardCall>().is_none() {
            world.insert_resource(PendingGuardCall::default());
        }
        if let Some(mut queue) = world.get_resource_mut::<PendingGuardCall>() {
            queue.calls.push_back(GuardCall {
                session_id,
                player_entity: speaker_entity,
                player_x: sx,
                player_y: sy,
                map_id,
            });
        }
        return;
    }

    // [T-03-05] 寵物／跟隨者指令解析：僅對名下擁有寵物的發話者生效並攔截，非主人語句不影響他人寵物。
    if crate::core::ecs::systems::followers::handle_pet_speech_command(
        world,
        speaker_entity,
        speaker_serial,
        &text,
    ) {
        return;
    }

    // [T-04-06] 船隻舵手（Tillerman）指令解析與航向控制：僅對甲板／控制範圍內授權玩家生效。
    if crate::core::ecs::systems::ship::handle_tillerman_speech_command(
        world,
        session_id,
        speaker_entity,
        speaker_serial,
        &text,
    ) {
        return;
    }

    // [T-04-10] 任務派發 NPC 語音互動：附近有 QuestGiver 且說出 quest 關鍵字時下發 Quest Gump。
    if handle_quest_giver_speech_in_world(
        world,
        session_id,
        speaker_entity,
        (sx, sy, map_id),
        &text,
    ) {
        return;
    }

    let range = speech_range_for(speech_type);
    let recipients: Vec<SessionId> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .filter(|(t, _)| {
                t.map_id == map_id
                    && is_within_aoi(
                        sx,
                        sy,
                        t.position.x.round() as i32,
                        t.position.y.round() as i32,
                        range,
                    )
            })
            .map(|(_, link)| link.session_id)
            .collect()
    };

    // 廣播一律使用「一般說話」類型（0x00），避免客戶端將 Whisper/Yell 誤判為系統訊息
    let out_type = if speech_type & 0x3F == 0x02 {
        0x02
    } else {
        0x00
    };
    let packet = if unicode {
        UoPacket::MessageUnicode {
            serial: speaker_serial,
            body_type,
            speech_type: out_type,
            hue,
            font,
            language: if language.is_empty() {
                "ENU".to_string()
            } else {
                language
            },
            name,
            text,
        }
    } else {
        UoPacket::MessageAscii {
            serial: speaker_serial,
            body_type,
            speech_type: out_type,
            hue,
            font,
            name,
            text,
        }
    };

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        for sid in recipients {
            if let Err(e) = bridge.send_event(sid, EcsToNetEvent::SendPacket(packet.clone())) {
                debug!("⚠️ 語音廣播至 {} 失敗: {}", sid, e);
            }
        }
    }
}

/// 商人語音指令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VendorCommand {
    Buy,
    Sell,
}

/// 解析 `vendor buy` / `vendor sell` / `buy` / `sell`
fn parse_vendor_command(text: &str) -> Option<VendorCommand> {
    let mut words = text.split_whitespace();
    let first = words
        .next()
        .map(|word| word.trim_start_matches('[').to_ascii_lowercase());
    match first.as_deref() {
        Some("vendor") => match words.next().map(|w| w.to_ascii_lowercase()).as_deref() {
            Some("buy") => Some(VendorCommand::Buy),
            Some("sell") => Some(VendorCommand::Sell),
            _ => None,
        },
        Some("buy") => Some(VendorCommand::Buy),
        Some("sell") => Some(VendorCommand::Sell),
        _ => None,
    }
}

fn handle_quest_giver_speech_in_world(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    (x, y, map_id): (i32, i32, u8),
    text: &str,
) -> bool {
    let max_range = world
        .get_resource::<crate::core::ecs::systems::quest_gump::QuestGumpConfig>()
        .map(|cfg| cfg.interact_range)
        .unwrap_or(crate::core::ecs::systems::quest_gump::DEFAULT_QUEST_INTERACT_RANGE);

    let candidate: Option<(Entity, i32)> = {
        let mut query = world.query::<(
            Entity,
            Option<&crate::core::ecs::systems::npc::FunctionalNpc>,
            Option<&crate::core::ecs::systems::npc::QuestGiverComponent>,
            &Transform,
        )>();
        let mut best: Option<(Entity, i32)> = None;
        for (npc_entity, func_npc, quest_comp, transform) in query.iter(world) {
            let is_quest_giver = quest_comp.is_some()
                || func_npc.is_some_and(|f| {
                    f.role() == crate::core::ecs::systems::npc::FunctionalNpcRole::QuestGiver
                });
            if !is_quest_giver || transform.map_id != map_id {
                continue;
            }
            let nx = transform.position.x.round() as i32;
            let ny = transform.position.y.round() as i32;
            let dist = (x - nx).abs().max((y - ny).abs());
            if dist <= max_range && best.is_none_or(|(_, d)| dist < d) {
                best = Some((npc_entity, dist));
            }
        }
        best
    };

    let Some((npc_entity, _)) = candidate else {
        return false;
    };

    let request = crate::core::ecs::systems::npc::NpcInteractionRequest::new(
        player,
        npc_entity,
        crate::core::ecs::systems::npc::NpcInteractionTrigger::Speech {
            text: text.to_string(),
        },
    );
    let dispatched = crate::core::ecs::systems::npc::dispatch_npc_interaction(
        world,
        &request,
        &crate::core::ecs::systems::npc::DefaultNpcRouter,
    );
    match dispatched {
        Ok(crate::core::ecs::systems::npc::NpcDispatchAction::OpenQuestGiver {
            player,
            quest_giver,
        }) => crate::core::ecs::systems::quest_gump::open_quest_giver_gump(
            world,
            session_id,
            player,
            quest_giver,
        ),
        _ => false,
    }
}

/// 執行商人語音指令：附近必須有擁有 VendorInventoryComponent 的 NPC，
/// 否則提示；找到後組裝並下發 0x74 OpenBuyWindow 或 0x9E VendorSellList。
fn handle_vendor_command_in_world(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    _player_serial: u32,
    pos: (i32, i32, u8),
    command: VendorCommand,
) {
    handle_vendor_command_in_world_with(
        world,
        session_id,
        player,
        pos,
        command,
        |world, sid, packet| {
            let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
                return Ok(());
            };
            bridge.send_event(sid, EcsToNetEvent::SendPacket(packet))
        },
    );
}

/// 執行商人語音指令的可注入測試版本，允許替換視窗封包下發邏輯以驗證失敗提示。
fn handle_vendor_command_in_world_with<F>(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    (x, y, map_id): (i32, i32, u8),
    command: VendorCommand,
    mut send_window: F,
) where
    F: FnMut(&mut World, SessionId, UoPacket) -> Result<(), BridgeError>,
{
    if world.get_resource::<EntityMappingManager>().is_none() {
        warn!(
            "⚠️ 無法處理商人語音指令（缺少 EntityMappingManager 資源）: session={} player={:?} cmd={:?}",
            session_id, player, command
        );
        send_sys_message(world, session_id, "目前無法處理交易，請稍後重試。");
        return;
    }
    let best: Option<(Entity, u32)> = {
        let mut vendor_query = world.query::<(Entity, &VendorInventoryComponent, &Transform)>();
        let Some(mapping) = world.get_resource::<EntityMappingManager>() else {
            return;
        };
        let mut best: Option<(Entity, u32)> = None;
        let mut best_dist: u32 = u32::MAX;
        for (entity, _inventory, transform) in vendor_query.iter(world) {
            if !is_eligible_vendor_entity(world, entity) || !is_vendor_tradeable(world, entity) {
                continue;
            }
            if transform.map_id != map_id {
                continue;
            }
            if !is_within_aoi(
                x,
                y,
                transform.position.x.round() as i32,
                transform.position.y.round() as i32,
                VENDOR_RANGE,
            ) {
                continue;
            }
            let serial = mapping.get_serial(entity).unwrap_or(0);
            let dx = (x - transform.position.x.round() as i32).abs() as u32;
            let dy = (y - transform.position.y.round() as i32).abs() as u32;
            let dist = dx.max(dy);
            if dist < best_dist {
                best_dist = dist;
                best = Some((entity, serial));
            }
        }
        best
    };
    let Some((vendor_entity, vendor_serial)) = best else {
        send_sys_message(world, session_id, "附近沒有可交易的商人。");
        return;
    };
    match command {
        VendorCommand::Buy => {
            try_open_vendor_buy_window_with(
                world,
                session_id,
                player,
                vendor_entity,
                vendor_serial,
                &mut send_window,
            );
        }
        VendorCommand::Sell => {
            let Some(inventory) = world.get::<VendorInventoryComponent>(vendor_entity) else {
                return;
            };
            let (packet, is_empty) =
                build_vendor_sell_packet_with_status(world, player, vendor_serial, inventory);
            let empty_prompt = is_empty.then_some("你沒有可販售物品。");
            if let Err(e) = send_window(world, session_id, packet) {
                warn!("⚠️ 下發商人視窗失敗 ({}): {}", session_id, e);
                send_sys_message(world, session_id, "目前無法開啟商人視窗，請稍後重試。");
            }
            if let Some(msg) = empty_prompt {
                send_sys_message(world, session_id, msg);
            }
        }
    }
}

/// 執行銀行語音指令：委派 `T-01-21` 驗證施放者安全檢查與活體 Banker 距離後，開啟銀行箱／查詢餘額／提領黃金
fn handle_bank_command_in_world(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    command: BankSpeechCommand,
) {
    let config = world
        .get_resource::<BankSpeechConfig>()
        .copied()
        .unwrap_or_default();
    match evaluate_bank_speech_command(world, player, command, &config) {
        BankCommandDispatch::Denied(BankAccessDenial::NoBankerNearby) => {
            warn!(
                "⚠️ 銀行指令拒絕（附近無銀行員）: player={:?} serial=0x{:08X} session={:?}",
                player, player_serial, session_id
            );
            send_sys_message(world, session_id, "You must be near a banker to do that.");
        }
        BankCommandDispatch::Denied(BankAccessDenial::PlayerDead) => {
            warn!(
                "⚠️ 銀行指令拒絕（角色已死亡）: player={:?} serial=0x{:08X} session={:?}",
                player, player_serial, session_id
            );
            send_sys_message(
                world,
                session_id,
                "You cannot access your bank box while dead.",
            );
        }
        BankCommandDispatch::Denied(BankAccessDenial::PlayerStunned) => {
            warn!(
                "⚠️ 銀行指令拒絕（角色暈眩中）: player={:?} serial=0x{:08X} session={:?}",
                player, player_serial, session_id
            );
            send_sys_message(world, session_id, "You cannot do that while stunned.");
        }
        BankCommandDispatch::Denied(BankAccessDenial::PlayerNotFound) => {
            error!(
                "❌ 銀行指令失敗（角色實體不存在）: player={:?} serial=0x{:08X} session={:?}",
                player, player_serial, session_id
            );
            send_sys_message(
                world,
                session_id,
                "銀行箱目前無法開啟，角色狀態異常，請重新登入後再試。",
            );
        }
        BankCommandDispatch::Denied(BankAccessDenial::PlayerMissingTransform) => {
            warn!(
                "⚠️ 銀行指令失敗（角色缺少座標）: player={:?} serial=0x{:08X} session={:?}",
                player, player_serial, session_id
            );
            send_sys_message(world, session_id, "銀行箱目前無法開啟，無法取得角色位置。");
        }
        BankCommandDispatch::OpenBox(_) => {
            open_bank_box_for_session(world, session_id, player, player_serial);
        }
        BankCommandDispatch::Balance { .. } => {
            let total = bank_box_gold(world, player);
            send_sys_message(
                world,
                session_id,
                &format!("Your bank box contains {} gold.", total),
            );
        }
        BankCommandDispatch::Withdraw { amount, .. } => {
            let withdrawn = bank_box_withdraw_gold(world, player, player_serial, amount);
            if withdrawn == 0 {
                warn!(
                    "⚠️ 銀行提領失敗（銀行箱無金幣）: player={:?} serial=0x{:08X} session={:?} amount={:?}",
                    player, player_serial, session_id, amount
                );
                send_sys_message(world, session_id, "You have no gold in your bank box.");
            } else {
                send_sys_message(
                    world,
                    session_id,
                    &format!("You withdraw {} gold from your bank box.", withdrawn),
                );
                send_player_backpack(world, session_id, player, player_serial);
            }
        }
        BankCommandDispatch::Check { amount, .. } => {
            let Some(amount) = amount else {
                warn!(
                    "⚠️ 銀行支票開立失敗（缺少或無效金額）: player={:?} serial=0x{:08X} session={:?}",
                    player, player_serial, session_id
                );
                send_sys_message(world, session_id, "用法：check <金額>（正整數）。");
                return;
            };
            match issue_bank_check(world, player, player_serial, amount) {
                Ok(_) => send_sys_message(
                    world,
                    session_id,
                    &format!("你開立了一張 {amount} 金幣的支票，已放入銀行箱。"),
                ),
                Err(BankCheckError::InvalidAmount) => {
                    warn!(
                        "⚠️ 銀行支票開立失敗（金額無效）: player={:?} serial=0x{:08X} session={:?} amount={}",
                        player, player_serial, session_id, amount
                    );
                    send_sys_message(world, session_id, "支票金額必須是正整數。");
                }
                Err(BankCheckError::AmountTooLarge) => {
                    warn!(
                        "⚠️ 銀行支票開立失敗（金額超出上限）: player={:?} serial=0x{:08X} session={:?} amount={}",
                        player, player_serial, session_id, amount
                    );
                    send_sys_message(world, session_id, "單張支票金額超出上限（1,000,000 金幣）。");
                }
                Err(BankCheckError::InsufficientGold) => {
                    warn!(
                        "⚠️ 銀行支票開立失敗（餘額不足）: player={:?} serial=0x{:08X} session={:?} amount={}",
                        player, player_serial, session_id, amount
                    );
                    send_sys_message(world, session_id, "銀行箱餘額不足，無法開立此支票。");
                }
                Err(BankCheckError::BankBoxFull) => {
                    warn!(
                        "⚠️ 銀行支票開立失敗（銀行箱空間不足）: player={:?} serial=0x{:08X} session={:?} amount={}",
                        player, player_serial, session_id, amount
                    );
                    send_sys_message(world, session_id, "銀行箱空間不足，無法放入支票。");
                }
                Err(
                    err @ (BankCheckError::BankBoxUnavailable
                    | BankCheckError::NotACheck
                    | BankCheckError::NotOwned),
                ) => {
                    warn!(
                        "⚠️ 銀行支票開立失敗（{:?}）: player={:?} serial=0x{:08X} session={:?} amount={}",
                        err, player, player_serial, session_id, amount
                    );
                    send_sys_message(world, session_id, "銀行箱目前無法使用。");
                }
            }
        }
    }
}

/// 處理玩家攻擊請求：驗證後為攻擊者設定 [`AttackTarget`] 並進入戰鬥狀態
fn handle_player_attack_in_world(
    world: &mut World,
    session_id: SessionId,
    attacker_serial: u32,
    target_serial: u32,
) {
    let attacker = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| entry.in_world && entry.player_serial == Some(attacker_serial))
        .and_then(|entry| entry.ecs_entity);
    let Some(attacker) = attacker else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的攻擊請求: {} attacker=0x{:08X}",
            session_id, attacker_serial
        );
        return;
    };

    if world.get::<ParalyzeState>(attacker).is_some()
        || world
            .get::<ActionLock>(attacker)
            .is_some_and(|lock| lock.paralyzed || lock.frozen)
    {
        debug!(
            "⚠️ 玩家 0x{:08X} 處於麻痺／凍結狀態，拒絕攻擊請求",
            attacker_serial
        );
        send_sys_message(world, session_id, "You are paralyzed and cannot do that.");
        return;
    }

    if world
        .get::<crate::core::ecs::systems::healer::GhostState>(attacker)
        .is_some()
        || !world
            .get::<CombatStats>(attacker)
            .is_some_and(CombatStats::is_alive)
    {
        debug!("⚠️ 鬼魂或已死亡玩家 0x{:08X} 不可發起攻擊", attacker_serial);
        return;
    }

    let target = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(target_serial));
    let Some(target) = target else {
        debug!("⚠️ 攻擊目標 0x{:08X} 不存在", target_serial);
        return;
    };
    if target == attacker {
        return;
    }

    let (at, tt) = match (
        world.get::<Transform>(attacker),
        world.get::<Transform>(target),
    ) {
        (Some(at), Some(tt)) => (at.clone(), tt.clone()),
        _ => return,
    };
    if at.map_id != tt.map_id
        || !is_within_aoi(
            at.position.x.round() as i32,
            at.position.y.round() as i32,
            tt.position.x.round() as i32,
            tt.position.y.round() as i32,
            DEFAULT_AOI_VIEW_RADIUS,
        )
    {
        debug!("⚠️ 攻擊目標 0x{:08X} 不在視野範圍內", target_serial);
        return;
    }
    if world.get::<Mobile>(target).is_some_and(Mobile::is_hidden) {
        debug!("⚠️ 攻擊目標 0x{:08X} 處於隱身狀態，拒絕攻擊", target_serial);
        return;
    }
    if world
        .get::<crate::core::item_network::Banker>(target)
        .is_some()
    {
        debug!("⚠️ 拒絕攻擊無敵功能 NPC (Banker) 0x{:08X}", target_serial);
        send_sys_message(world, session_id, "You cannot attack that target.");
        return;
    }
    if !world
        .get::<CombatStats>(target)
        .is_some_and(CombatStats::is_alive)
    {
        debug!("⚠️ 攻擊目標 0x{:08X} 無戰鬥屬性或已死亡", target_serial);
        return;
    }

    // 區域安全保護檢核：絕對安全區（is_safe）禁止所有攻擊；非 PvP 區（!allow_pvp）僅阻擋 PvP，絕不誤擋打怪
    if let Some(regions) =
        world.get_resource::<crate::core::ecs::systems::region_notice::RegionRegistryResource>()
        && let Ok(facet) = crate::core::region::MapFacet::try_from(tt.map_id)
    {
        let tx = tt.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let ty = tt.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let ax = at.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let ay = at.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let target_rules = regions.0.rules_at(facet, tx, ty);
        let attacker_rules = regions.0.rules_at(facet, ax, ay);
        let is_pvp = world.get::<Player>(target).is_some();
        if target_rules.is_safe || attacker_rules.is_safe {
            debug!(
                "⚠️ 安全區內禁止發起攻擊: attacker=0x{:08X}",
                attacker_serial
            );
            send_sys_message(world, session_id, "You cannot attack in a safe zone.");
            return;
        }
        if is_pvp && (!target_rules.allow_pvp || !attacker_rules.allow_pvp) {
            debug!("⚠️ 非 PvP 區域禁止攻擊玩家: target=0x{:08X}", target_serial);
            send_sys_message(
                world,
                session_id,
                "You cannot attack another player in this area.",
            );
            return;
        }
    }

    if let Some(mut state) = world.get_mut::<CombatState>(attacker) {
        state.start_combat(target);
    }
    world.entity_mut(attacker).insert(AttackTarget { target });
    crate::core::ecs::systems::skill::hiding_stealth::reveal_hidden_entity(
        world,
        attacker,
        crate::core::ecs::systems::skill::hiding_stealth::RevealReason::Attack,
    );
    // 進入戰鬥時自動刷新玩家狀態面板（0x11），同步武器攻擊與抗性數值
    send_player_status_bar_refresh(world, session_id, attacker, attacker_serial);
    debug!(
        "⚔️ 玩家 0x{:08X} 開始攻擊 0x{:08X}",
        attacker_serial, target_serial
    );
}

/// 處理入站 0x6F SecureTrade：更新玩家確認勾選狀態並同步對端（取消／金幣更新留待後續任務處理）。
fn handle_player_secure_trade_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    action: u8,
    serial: u32,
    first_container: u32,
    _second_container: u32,
) {
    let Some(player) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 安全交易：找不到遊戲內玩家 serial=0x{:08X}",
            player_serial
        );
        return;
    };

    match action {
        2 => {
            let accepted = first_container != 0;
            if !crate::core::secure_trade::update_trade_confirmation(
                world, player, serial, accepted,
            ) {
                debug!(
                    "⚠️ 忽略無效的安全交易確認狀態封包: player=0x{:08X} serial=0x{:08X} accepted={}",
                    player_serial, serial, accepted
                );
            }
        }
        1 => {
            if !crate::core::secure_trade::cancel_trade_by_player(world, player, serial) {
                debug!(
                    "⚠️ 忽略無效的安全交易取消封包: player=0x{:08X} serial=0x{:08X}",
                    player_serial, serial
                );
            }
        }
        3 => {
            debug!(
                "🤝 收到尚未啟用處理的 0x6F 子動作 action={} player=0x{:08X} serial=0x{:08X}",
                action, player_serial, serial
            );
        }
        other => {
            debug!(
                "⚠️ 忽略未知的 0x6F SecureTrade action={} player=0x{:08X}",
                other, player_serial
            );
        }
    }
}

/// 處理入站 0x3B BuyItems：從商人原子性購買並結算，任一筆失敗時全部回滾並回傳提示。
fn handle_player_buy_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    vendor_serial: u32,
    items: Vec<BuyItemEntry>,
) {
    let player = match resolve_in_world_player(world, session_id, player_serial) {
        Some(p) => p,
        None => {
            warn!(
                "⚠️ 商人購買：找不到遊戲內玩家 serial=0x{:08X}",
                player_serial
            );
            return;
        }
    };
    let vendor_entity = match world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(vendor_serial))
    {
        Some(e) => e,
        None => {
            send_sys_message(world, session_id, "找不到該商人。");
            return;
        }
    };
    let Some(mut vendor_inv) = world
        .entity_mut(vendor_entity)
        .take::<VendorInventoryComponent>()
    else {
        send_sys_message(world, session_id, "該目標不是商人。");
        return;
    };

    let requests: Vec<(u32, u16)> = items
        .iter()
        .map(|e| {
            (
                crate::core::ecs::systems::vendor::catalog_serial_for_shop_item(
                    world,
                    vendor_entity,
                    e.item_serial,
                )
                .unwrap_or(e.item_serial),
                e.amount,
            )
        })
        .collect();
    let result = crate::core::ecs::systems::vendor::settle_purchase_batch(
        world,
        player,
        player_serial,
        &mut vendor_inv,
        &requests,
    );
    world.entity_mut(vendor_entity).insert(vendor_inv);

    match result {
        Ok(outcomes) => {
            // 購買後庫存已變動：重建商店層商品數量，避免下次開啟視窗時
            // is_vendor_shop_layers_complete 因 amount 不一致而回退。
            if crate::core::ecs::systems::vendor::ensure_vendor_shop_containers(
                world,
                vendor_entity,
            )
            .is_none()
            {
                warn!("⚠️ 購買後重建商店層失敗：供應商條件不符或資源缺失");
            }
            // 同步持久化背包快照，否則重登會依舊快照還原而遺失新購物品。
            crate::core::item_network::sync_player_items_snapshot(world, player);
            persist_player_entity_non_blocking(world, player);
            let total: u32 = outcomes
                .iter()
                .filter_map(|o| match o {
                    crate::core::ecs::systems::vendor::VendorOutcome::Purchased {
                        total_price,
                        ..
                    } => Some(*total_price),
                    _ => None,
                })
                .fold(0u32, u32::saturating_add);
            let _ = send_player_backpack(world, session_id, player, player_serial);
            if total > 0 {
                let _ = send_sys_message(
                    world,
                    session_id,
                    &format!("購買完成，共付 {} 金幣。", total),
                );
                let sound_id = crate::core::sound::item_container_drop_sound(
                    crate::core::item_network::ITEM_ID_GOLD,
                    total,
                );
                crate::core::sound::send_player_action_sound(
                    world, session_id, player, sound_id, false,
                );
            }
        }
        Err(err) => {
            let msg = match err {
                crate::core::ecs::systems::vendor::VendorError::InvalidAmount => {
                    "購買數量必須大於 0。"
                }
                crate::core::ecs::systems::vendor::VendorError::ItemNotForSale => {
                    "商人未販售指定物品，交易已取消。"
                }
                crate::core::ecs::systems::vendor::VendorError::InsufficientStock => {
                    "商人庫存不足，交易已取消。"
                }
                crate::core::ecs::systems::vendor::VendorError::InsufficientFunds => {
                    "金幣不足，交易已取消。"
                }
                crate::core::ecs::systems::vendor::VendorError::PlayerOverweight => {
                    "背包空間或負重不足，交易已取消。"
                }
                crate::core::ecs::systems::vendor::VendorError::BackpackNotFound => {
                    "找不到玩家背包，交易已取消。"
                }
                crate::core::ecs::systems::vendor::VendorError::AmountOverflow => {
                    "購買金額或重量溢位，交易已取消。"
                }
                _ => "購買失敗，交易已取消。",
            };
            let _ = send_sys_message(world, session_id, msg);
        }
    }
}

fn handle_player_sell_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    vendor_serial: u32,
    items: Vec<SellItemEntry>,
) {
    let player = match resolve_in_world_player(world, session_id, player_serial) {
        Some(p) => p,
        None => {
            warn!(
                "⚠️ 商人出售：找不到遊戲內玩家 serial=0x{:08X}",
                player_serial
            );
            return;
        }
    };
    let vendor_entity = {
        let mapping = match world.get_resource::<EntityMappingManager>() {
            Some(m) => m,
            None => return,
        };
        match mapping.get_entity(vendor_serial) {
            Some(e) => e,
            None => {
                send_sys_message(world, session_id, "找不到該商人。");
                return;
            }
        }
    };

    if let (Some(pt), Some(vt)) = (
        world.get::<Transform>(player),
        world.get::<Transform>(vendor_entity),
    ) {
        if pt.map_id != vt.map_id
            || !is_within_aoi(
                pt.position.x.round() as i32,
                pt.position.y.round() as i32,
                vt.position.x.round() as i32,
                vt.position.y.round() as i32,
                VENDOR_RANGE,
            )
        {
            send_sys_message(world, session_id, "距離商人太遠，無法交易。");
            return;
        }
    }

    let Some(mut vendor_inv) = world
        .entity_mut(vendor_entity)
        .take::<VendorInventoryComponent>()
    else {
        send_sys_message(world, session_id, "目標不是可交易的商人。");
        return;
    };

    let mut total_paid: u32 = 0;
    let mut sold_any = false;
    let mut failures: Vec<String> = Vec::new();

    for entry in items {
        if entry.amount == 0 {
            failures.push(format!(
                "item 0x{:08X} 出售數量必須大於 0",
                entry.item_serial
            ));
            continue;
        }
        let item_entity = match world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_entity(entry.item_serial))
        {
            Some(e) => e,
            None => {
                failures.push(format!("item 0x{:08X} 不存在", entry.item_serial));
                continue;
            }
        };

        match settle_sale_to_vendor(
            world,
            player,
            player_serial,
            &mut vendor_inv,
            item_entity,
            entry.amount,
        ) {
            Ok(VendorOutcome::Sold { total_price, .. }) => {
                total_paid = total_paid.saturating_add(total_price);
                sold_any = true;
            }
            Ok(VendorOutcome::Purchased { .. }) => {}
            Err(VendorError::ItemNotOwned) => {
                failures.push(format!("item 0x{:08X} 不屬於你", entry.item_serial));
            }
            Err(VendorError::ItemNotForSale) => {
                failures.push(format!("item 0x{:08X} 商人不收購", entry.item_serial));
            }
            Err(VendorError::InsufficientStock) => {
                failures.push(format!("item 0x{:08X} 數量不足", entry.item_serial));
            }
            Err(VendorError::InvalidAmount) => {
                failures.push(format!(
                    "item 0x{:08X} 出售數量必須大於 0",
                    entry.item_serial
                ));
            }
            Err(VendorError::AmountOverflow) => {
                failures.push(format!("item 0x{:08X} 金額溢位", entry.item_serial));
            }
            Err(_) => {
                failures.push(format!("item 0x{:08X} 出售失敗", entry.item_serial));
            }
        }
    }

    world.entity_mut(vendor_entity).insert(vendor_inv);

    if sold_any {
        // 同步持久化背包快照，否則重登會依舊快照還原已售出的物品（複製）。
        crate::core::item_network::sync_player_items_snapshot(world, player);
        persist_player_entity_non_blocking(world, player);
        let _ = send_player_backpack(world, session_id, player, player_serial);
    }
    if total_paid > 0 {
        let _ = send_sys_message(
            world,
            session_id,
            &format!("出售完成，共得 {} 金幣。", total_paid),
        );
        let sound_id = crate::core::sound::item_container_drop_sound(
            crate::core::item_network::ITEM_ID_GOLD,
            total_paid,
        );
        crate::core::sound::send_player_action_sound(world, session_id, player, sound_id, false);
    }
    for msg in failures {
        let _ = send_sys_message(world, session_id, &msg);
    }
}

fn resolve_in_world_player(
    world: &World,
    session_id: SessionId,
    player_serial: u32,
) -> Option<Entity> {
    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| entry.in_world && entry.player_serial == Some(player_serial))
        .and_then(|entry| entry.ecs_entity)
}

/// 套用 `Mobile` 的變身／外觀覆蓋後，回傳實際下發給客戶端的 `(body, hue)`。
///
/// 實體沒有 `Mobile` 元件時直接回退為外觀元件的原始值。
fn effective_appearance(world: &World, entity: Entity, app: &UoAppearance) -> (u16, u16) {
    world
        .get::<Mobile>(entity)
        .map_or((app.body_type, app.hue), |mobile| {
            (
                mobile.effective_body(app.body_type),
                mobile.effective_hue(app.hue),
            )
        })
}

/// 變身／外觀覆蓋變更後，向所有在線（`in_world`）會話重新廣播
/// `0x77 UpdateMobile` 與 `0x78 DrawObject`，讓客戶端立即更新該實體外觀。
///
/// 實體缺少 `Transform` 或網路序列號時記錄警告並安全略過。
pub fn broadcast_body_mod(world: &mut World, entity: Entity) {
    let Some(transform) = world.get::<Transform>(entity) else {
        warn!("broadcast_body_mod 略過：實體 {:?} 缺少 Transform", entity);
        return;
    };
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
    else {
        warn!("broadcast_body_mod 略過：實體 {:?} 無網路序列號", entity);
        return;
    };
    let is_hidden = world.get::<Mobile>(entity).is_some_and(|m| m.hidden);
    let mut appearance = world
        .get::<UoAppearance>(entity)
        .copied()
        .unwrap_or_default();
    if is_hidden {
        appearance.status_flags |= MOBILE_FLAG_HIDDEN;
    } else {
        appearance.status_flags &= !MOBILE_FLAG_HIDDEN;
    }
    let (body_type, hue) = effective_appearance(world, entity, &appearance);
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    let direction = transform.facing;
    let items = crate::core::item_network::equipped_items_for(world, entity);

    let privileged_sessions: std::collections::HashSet<SessionId> = world
        .get_resource::<EcsNetworkBridge>()
        .map(|bridge| {
            bridge
                .in_world_session_ids()
                .into_iter()
                .filter(|&sid| {
                    let observer = bridge.session_entry(sid).and_then(|e| e.ecs_entity);
                    !is_hidden || session_can_see_hidden(world, observer, entity)
                })
                .collect()
        })
        .unwrap_or_default();

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        warn!("broadcast_body_mod 略過：缺少 EcsNetworkBridge 資源");
        return;
    };
    bridge.broadcast_event(|entry| {
        if !entry.in_world || !privileged_sessions.contains(&entry.session_id) {
            return None;
        }
        Some(EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
            serial,
            body_type,
            x,
            y,
            z,
            direction,
            hue,
            status_flags: appearance.status_flags,
            notoriety: appearance.notoriety,
        }))
    });
    let items_for_draw = items;
    bridge.broadcast_event(|entry| {
        if !entry.in_world || !privileged_sessions.contains(&entry.session_id) {
            return None;
        }
        Some(EcsToNetEvent::SendPacket(UoPacket::DrawObject {
            serial,
            body_type,
            x,
            y,
            z,
            direction,
            hue,
            status_flags: appearance.status_flags,
            notoriety: appearance.notoriety,
            items: items_for_draw.clone(),
        }))
    });
}

/// 判斷觀察者實體是否有權看見目標實體的隱身半透明狀態（僅自己與具備 `gm` / `can_see_hidden` 標籤者）。
///
/// `GM-05`：GM 隱身（`AccessControl::is_hidden`）另依權限等級分流——
/// 僅 `AccessLevel` 不低於目標的觀察者（含自己）可見，普通玩家不可見。
pub fn session_can_see_hidden(
    world: &World,
    observer_entity: Option<Entity>,
    target_entity: Entity,
) -> bool {
    let Some(obs) = observer_entity else {
        return false;
    };
    if obs == target_entity {
        return true;
    }
    if let Some(target_access) = world
        .get::<crate::core::ecs::components::AccessControl>(target_entity)
        .filter(|access| access.is_hidden)
    {
        return world
            .get::<crate::core::ecs::components::AccessControl>(obs)
            .is_some_and(|observer| observer.access_level >= target_access.access_level);
    }
    world
        .get::<crate::core::ecs::components::Tag>(obs)
        .is_some_and(|tag| tag.0 == "gm" || tag.0 == "can_see_hidden")
}

/// 實體是否處於不可見狀態（一般潛行 `Mobile::hidden` 或 GM 隱身 `AccessControl::is_hidden`）。
pub(crate) fn is_hidden_from_aoi(world: &World, entity: Entity) -> bool {
    world.get::<Mobile>(entity).is_some_and(Mobile::is_hidden)
        || world
            .get::<crate::core::ecs::components::AccessControl>(entity)
            .is_some_and(|access| access.is_hidden)
}

/// 同步生物隱身（Hidden）或現身狀態至相關會話：
/// - 自己與有權者：下發含 `0x80`（或清除 `0x80`）的 `0x77 UpdateMobile` 與 `0x78 DrawObject`；
/// - 周圍無權限玩家：隱身時下發 `0x1D DeleteObject` 並移出可見清單；現身時下發 `0x77` + `0x78`。
pub fn sync_mobile_hidden_state(world: &mut World, entity: Entity) {
    let Some(transform) = world.get::<Transform>(entity).cloned() else {
        warn!(
            "sync_mobile_hidden_state 略過：實體 {:?} 缺少 Transform",
            entity
        );
        return;
    };
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
    else {
        warn!(
            "sync_mobile_hidden_state 略過：實體 {:?} 無網路序列號",
            entity
        );
        return;
    };
    let is_hidden = is_hidden_from_aoi(world, entity);
    let is_player = world.get::<Player>(entity).is_some();

    if let Some(mut app) = world.get_mut::<UoAppearance>(entity) {
        if is_hidden {
            app.status_flags |= MOBILE_FLAG_HIDDEN;
        } else {
            app.status_flags &= !MOBILE_FLAG_HIDDEN;
        }
    }

    let mut appearance = world
        .get::<UoAppearance>(entity)
        .copied()
        .unwrap_or_default();
    if is_hidden {
        appearance.status_flags |= MOBILE_FLAG_HIDDEN;
    } else {
        appearance.status_flags &= !MOBILE_FLAG_HIDDEN;
    }

    let (body_type, hue) = effective_appearance(world, entity, &appearance);
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    let direction = transform.facing;
    let items = crate::core::item_network::equipped_items_for(world, entity);
    let mobile_name = resolve_mobile_protocol_name(world, entity);

    struct ObserverInfo {
        session_id: SessionId,
        can_see_hidden: bool,
        in_aoi: bool,
    }

    let observers: Vec<ObserverInfo> = {
        let Some(bridge) = world.get_resource::<EcsNetworkBridge>() else {
            warn!("sync_mobile_hidden_state 略過：缺少 EcsNetworkBridge 資源");
            return;
        };
        bridge
            .in_world_session_ids()
            .into_iter()
            .filter_map(|sid| {
                let entry = bridge.session_entry(sid)?;
                let obs_entity = entry.ecs_entity;
                let can_see = session_can_see_hidden(world, obs_entity, entity);
                let in_aoi = obs_entity
                    .and_then(|e| world.get::<Transform>(e))
                    .is_some_and(|t| {
                        t.map_id == transform.map_id
                            && is_within_aoi(
                                i32::from(x),
                                i32::from(y),
                                t.position.x.round() as i32,
                                t.position.y.round() as i32,
                                DEFAULT_AOI_VIEW_RADIUS,
                            )
                    });
                Some(ObserverInfo {
                    session_id: sid,
                    can_see_hidden: can_see,
                    in_aoi,
                })
            })
            .collect()
    };

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };

    for obs in observers {
        if obs.can_see_hidden {
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                    serial,
                    body_type,
                    x,
                    y,
                    z,
                    direction,
                    hue,
                    status_flags: appearance.status_flags,
                    notoriety: appearance.notoriety,
                }),
            );
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                    serial,
                    body_type,
                    x,
                    y,
                    z,
                    direction,
                    hue,
                    status_flags: appearance.status_flags,
                    notoriety: appearance.notoriety,
                    items: items.clone(),
                }),
            );
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                    serial,
                    name: mobile_name.clone(),
                }),
            );
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(mobile_opl_info_packet(serial, &mobile_name)),
            );
        } else if is_hidden {
            let was_visible = bridge
                .session_entry_mut(obs.session_id)
                .is_some_and(|entry| {
                    let removed_p = entry.visible_players.remove(&serial);
                    let removed_m = entry.visible_mobiles.remove(&serial);
                    removed_p || removed_m
                });
            if was_visible || obs.in_aoi {
                let _ = bridge.send_event(
                    obs.session_id,
                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                );
            }
        } else if obs.in_aoi {
            if bridge
                .send_event(
                    obs.session_id,
                    EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                        serial,
                        body_type,
                        x,
                        y,
                        z,
                        direction,
                        hue,
                        status_flags: appearance.status_flags,
                        notoriety: appearance.notoriety,
                    }),
                )
                .is_ok()
                && let Some(entry) = bridge.session_entry_mut(obs.session_id)
            {
                if is_player {
                    entry.visible_players.insert(serial);
                } else {
                    entry.visible_mobiles.insert(serial);
                }
            }
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                    serial,
                    body_type,
                    x,
                    y,
                    z,
                    direction,
                    hue,
                    status_flags: appearance.status_flags,
                    notoriety: appearance.notoriety,
                    items: items.clone(),
                }),
            );
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                    serial,
                    name: mobile_name.clone(),
                }),
            );
            let _ = bridge.send_event(
                obs.session_id,
                EcsToNetEvent::SendPacket(mobile_opl_info_packet(serial, &mobile_name)),
            );
        }
    }
}

/// 潛行移動消耗步數；若步數歸零自動現身並同步至周圍玩家，回傳是否仍維持隱身。
pub fn step_mobile_stealth(world: &mut World, entity: Entity) -> bool {
    let (was_hidden, still_hidden) = match world.get_mut::<Mobile>(entity) {
        Some(mut mobile) => {
            if !mobile.hidden {
                return false;
            }
            let still = mobile.consume_stealth_step();
            (true, still)
        }
        None => return false,
    };
    if was_hidden && !still_hidden {
        sync_mobile_hidden_state(world, entity);
    }
    still_hidden
}

/// 向指定玩家發送任務／追蹤指引箭頭封包 (`0xBA QuestArrow`)。
pub fn send_quest_arrow(
    world: &mut World,
    player_entity: Entity,
    active: bool,
    x: u16,
    y: u16,
    serial: u32,
) -> bool {
    let session_id = world
        .get::<SessionLink>(player_entity)
        .map(|link| link.session_id)
        .or_else(|| {
            world
                .get_resource::<EcsNetworkBridge>()
                .and_then(|b| b.session_for_entity(player_entity))
        });
    let Some(session_id) = session_id else {
        warn!(
            "send_quest_arrow 略過：玩家實體 {:?} 尚未綁定會話",
            player_entity
        );
        return false;
    };
    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        warn!("send_quest_arrow 略過：缺少 EcsNetworkBridge 資源");
        return false;
    };
    if let Err(e) = bridge.send_event(
        session_id,
        EcsToNetEvent::SendPacket(UoPacket::QuestArrow {
            active,
            x,
            y,
            serial,
        }),
    ) {
        warn!("發送 QuestArrow (0xBA) 至 {} 失敗: {}", session_id, e);
        return false;
    }
    true
}

/// 收集同地圖且位於指定格點 AOI 視野內的在線會話（Chebyshev 距離）。
fn sessions_within_aoi(world: &mut World, x: i32, y: i32, map_id: u8) -> Vec<SessionId> {
    let mut query = world.query::<(&SessionLink, &Transform)>();
    query
        .iter(world)
        .filter(|(_, transform)| {
            transform.map_id == map_id
                && is_within_aoi(
                    x,
                    y,
                    transform.position.x.round() as i32,
                    transform.position.y.round() as i32,
                    DEFAULT_AOI_VIEW_RADIUS,
                )
        })
        .map(|(link, _)| link.session_id)
        .collect()
}

/// 將單一生物以 `0x77 UpdateMobile` 與 `0x78 DrawObject` 同步給指定會話。
///
/// 缺少 `Transform`、網路序列號或 `EcsNetworkBridge` 資源時記錄警告並安全略過，
/// 不影響生成本身。
fn send_mobile_to_sessions(world: &mut World, entity: Entity, sessions: &[SessionId], label: &str) {
    if sessions.is_empty() {
        return;
    }
    let Some(transform) = world.get::<Transform>(entity).cloned() else {
        warn!("{label} 同步略過：實體 {entity:?} 缺少 Transform");
        return;
    };
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
    else {
        warn!("{label} 同步略過：實體 {entity:?} 無網路序列號");
        return;
    };
    let appearance = world
        .get::<UoAppearance>(entity)
        .copied()
        .unwrap_or_default();
    let (body_type, hue) = effective_appearance(world, entity, &appearance);
    if body_type == 0 {
        warn!("{label} 同步略過：實體 {entity:?} (serial=0x{serial:08X}) 的 body_type 為 0");
        return;
    }
    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
    let direction = transform.facing & 0x07;
    let items = crate::core::item_network::equipped_items_for(world, entity);
    let mobile_name = resolve_mobile_protocol_name(world, entity);

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        warn!("{label} 同步略過：缺少 EcsNetworkBridge 資源");
        return;
    };
    for &session_id in sessions {
        // 依 UO / ClassicUO 協議：首次進入視野必須先下發 `0x78 DrawObject` 建立模型與裝備，
        // 唯有 `0x78` 成功送入出站通道時才寫入 `visible_mobiles`，避免通道背壓丟棄 `0x78`
        // 卻誤記為已可見，導致後續僅發 `0x77` 而出現「聽見腳步聲卻無模型」的隱形狀態。
        let draw_result = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial,
                body_type,
                x,
                y,
                z,
                direction,
                hue,
                status_flags: appearance.status_flags,
                notoriety: appearance.notoriety,
                items: items.clone(),
            }),
        );
        match draw_result {
            Ok(()) => {
                if let Some(entry) = bridge.session_entry_mut(session_id) {
                    entry.pending_mobile_sync.remove(&entity);
                    if entry.player_serial != Some(serial) {
                        entry.visible_mobiles.insert(serial);
                    }
                }
                let _ = bridge.send_event(
                    session_id,
                    EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                        serial,
                        body_type,
                        x,
                        y,
                        z,
                        direction,
                        hue,
                        status_flags: appearance.status_flags,
                        notoriety: appearance.notoriety,
                    }),
                );
                let _ = bridge.send_event(
                    session_id,
                    EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                        serial,
                        name: mobile_name.clone(),
                    }),
                );
                let _ = bridge.send_event(
                    session_id,
                    EcsToNetEvent::SendPacket(mobile_opl_info_packet(serial, &mobile_name)),
                );
            }
            Err(BridgeError::OutboundFull(_)) => {
                if let Some(entry) = bridge.session_entry_mut(session_id)
                    && entry.in_world
                    && entry.player_serial != Some(serial)
                {
                    entry.pending_mobile_sync.insert(entity);
                }
                debug!(
                    "{label} 同步延後：會話 {} 出站通道已滿，已排入重試佇列等待補發 0x78 DrawObject (serial=0x{:08X})",
                    session_id, serial
                );
            }
            Err(err) => {
                debug!(
                    "{label} 同步略過：會話 {} 無法送出 0x78 DrawObject (serial=0x{:08X}): {}",
                    session_id, serial, err
                );
            }
        }
    }
}

/// 僅將尚未標記於 `visible_mobiles` 的單一生物同步給同圖 AOI 內在線玩家（避免同幀重複發包）。
pub(crate) fn sync_unseen_mobile_to_aoi(world: &mut World, entity: Entity, label: &str) {
    let Some(transform) = world.get::<Transform>(entity).cloned() else {
        warn!("{label} 同步略過：實體 {entity:?} 缺少 Transform");
        return;
    };
    if is_hidden_from_aoi(world, entity) {
        return;
    }
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
    else {
        return;
    };
    let x = transform.position.x.round() as i32;
    let y = transform.position.y.round() as i32;
    let candidate_sessions = sessions_within_aoi(world, x, y, transform.map_id);
    if candidate_sessions.is_empty() {
        return;
    }
    let unseen_sessions: Vec<SessionId> = match world.get_resource::<EcsNetworkBridge>() {
        Some(bridge) => candidate_sessions
            .into_iter()
            .filter(|sid| {
                bridge
                    .session_entry(*sid)
                    .is_some_and(|entry| entry.in_world && !entry.visible_mobiles.contains(&serial))
            })
            .collect(),
        None => return,
    };
    send_mobile_to_sessions(world, entity, &unseen_sessions, label);
}

/// 區域靜默區塊激活還原後，立即將剛還原的生物（含無 `spawn_id` 之 NPC／動物）
/// 以 `0x78 DrawObject` 同步給同地圖 AOI 內尚未看見它們的在線玩家。
pub(crate) fn sync_restored_mobiles_to_aoi(world: &mut World, entities: &[Entity]) {
    for &entity in entities {
        sync_unseen_mobile_to_aoi(world, entity, "區塊激活還原");
    }
}

/// 補發先前因出站通道背壓未能送出 `0x78 DrawObject` 的視野內非玩家生物。
///
/// 僅在存在待重試條目時才執行查詢與發包，平時為零額外開銷；
/// 解決靜止 NPC（如城鎮商人、銀行員）或 Idle 怪物在登入／區塊激活瞬間遇背壓後，
/// 因未觸發 `Changed<Transform>` 而永遠不會再補發 `0x78` 的問題。
pub fn retry_pending_mobile_visibility_system(world: &mut World) {
    let pending_by_session: Vec<(SessionId, Vec<Entity>)> = {
        let Some(bridge) = world.get_resource::<EcsNetworkBridge>() else {
            return;
        };
        bridge
            .sessions
            .iter()
            .filter(|(_, entry)| entry.in_world && !entry.pending_mobile_sync.is_empty())
            .map(|(&sid, entry)| (sid, entry.pending_mobile_sync.iter().copied().collect()))
            .collect()
    };

    if pending_by_session.is_empty() {
        return;
    }

    for (session_id, entities) in pending_by_session {
        let Some(player_pos) = world
            .get_resource::<EcsNetworkBridge>()
            .and_then(|bridge| bridge.session_entry(session_id))
            .filter(|entry| entry.in_world)
            .and_then(|entry| entry.ecs_entity)
            .and_then(|player_entity| world.get::<Transform>(player_entity))
            .map(|tf| {
                (
                    tf.position.x.round() as i32,
                    tf.position.y.round() as i32,
                    tf.map_id,
                )
            })
        else {
            continue;
        };

        let (px, py, pmap) = player_pos;
        for entity in entities {
            let should_retry = (|| {
                let transform = world.get::<Transform>(entity)?;
                let _mobile = world.get::<Mobile>(entity)?;
                if is_hidden_from_aoi(world, entity) || transform.map_id != pmap {
                    return None;
                }
                let ex = transform.position.x.round() as i32;
                let ey = transform.position.y.round() as i32;
                if !is_within_aoi(ex, ey, px, py, DEFAULT_AOI_VIEW_RADIUS) {
                    return None;
                }
                let serial = world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|mapping| mapping.get_serial(entity))?;
                let already_visible = world
                    .get_resource::<EcsNetworkBridge>()
                    .and_then(|bridge| bridge.session_entry(session_id))
                    .is_some_and(|entry| entry.visible_mobiles.contains(&serial));
                if already_visible {
                    return None;
                }
                Some(())
            })();

            if should_retry.is_some() {
                send_mobile_to_sessions(world, entity, &[session_id], "背壓重試補發");
            } else if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
                && let Some(entry) = bridge.session_entry_mut(session_id)
            {
                entry.pending_mobile_sync.remove(&entity);
            }
        }
    }
}

/// 生態刷怪視野同步系統：將本幀新生成的 `SpawnedNpc` 廣播給同地圖 AOI 內的在線玩家。
///
/// 必須排在 `spawner_tick_system` 之後；無玩家在線時不發送，待登入時由
/// [`sync_visible_spawned_npcs_on_enter`] 補送。
pub fn spawned_npc_visibility_system(world: &mut World) {
    let spawned: Vec<Entity> = {
        let mut query =
            world.query_filtered::<Entity, Added<crate::core::ecs::systems::spawner::SpawnedNpc>>();
        query.iter(world).collect()
    };
    for entity in spawned {
        sync_unseen_mobile_to_aoi(world, entity, "生態刷怪");
    }
}

/// 非玩家生物移動同步系統：將移動或轉向後的 NPC、怪物、動物、守衛與寵物
/// 即時同步給附近在線玩家（視野內發送 `0x77 UpdateMobile`，新進入視野補發 `0x78 DrawObject`，
/// 移出視野或換地圖發送 `0x1D DeleteObject`）。
///
/// 必須排在 `monster_ai_system`、`guard_patrol_system`、`pet_ai_system`、
/// `MovementSystem::update_movement` 與 `spawned_npc_visibility_system` 之後。
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn npc_movement_sync_system(
    mut last_synced: Local<HashMap<Entity, (i32, i32, i8, u8, u8)>>,
    mut removed_transforms: RemovedComponents<Transform>,
    changed_mobiles: Query<
        (
            Entity,
            &Transform,
            &Mobile,
            Option<&UoAppearance>,
            Option<&PlayerEquipment>,
            Option<&Tag>,
            Option<&FunctionalNpc>,
            Option<Ref<crate::core::ecs::systems::spawner::SpawnedNpc>>,
        ),
        (With<Mobile>, Without<Player>, Changed<Transform>),
    >,
    items_query: Query<&crate::core::ecs::components::Item>,
    players: Query<(&SessionLink, &Transform)>,
    mapping: Option<Res<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    // 清理已移除實體的快取紀錄，避免長期運行累積無效條目
    for removed_entity in removed_transforms.read() {
        last_synced.remove(&removed_entity);
    }

    let (Some(mapping), Some(bridge)) = (mapping.as_deref(), bridge.as_deref_mut()) else {
        return;
    };

    // 無玩家在線時直接略過封包構建與距離掃描
    let player_sessions: Vec<(SessionId, i32, i32, u8)> = players
        .iter()
        .map(|(link, tf)| {
            (
                link.session_id,
                tf.position.x.round() as i32,
                tf.position.y.round() as i32,
                tf.map_id,
            )
        })
        .collect();
    if player_sessions.is_empty() {
        return;
    }

    for (
        entity,
        transform,
        mobile,
        appearance_opt,
        equipment_opt,
        tag_opt,
        fnpc_opt,
        spawned_opt,
    ) in changed_mobiles.iter()
    {
        let ix = transform.position.x.round() as i32;
        let iy = transform.position.y.round() as i32;
        let iz = transform
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
        let map_id = transform.map_id;
        let direction = transform.facing & 0x07;
        let snapshot = (ix, iy, iz, map_id, direction);

        // 若實際格點、地圖與朝向未變化（例如 AI 閒置倒數時僅借用 &mut Transform），直接略過
        if last_synced.get(&entity) == Some(&snapshot) {
            continue;
        }
        let is_newly_spawned_this_tick = spawned_opt.as_ref().is_some_and(|s| s.is_added());
        last_synced.insert(entity, snapshot);

        // 同幀剛由 spawned_npc_visibility_system 廣播過初始快照的 SpawnedNpc 不重複發包
        if is_newly_spawned_this_tick {
            continue;
        }

        // 隱身中的生物不向周邊廣播移動位置
        if mobile.is_hidden() {
            continue;
        }

        let Some(serial) = mapping.get_serial(entity) else {
            continue;
        };

        let appearance = appearance_opt.copied().unwrap_or_default();
        let body_type = mobile.effective_body(appearance.body_type);
        let hue = mobile.effective_hue(appearance.hue);
        let x = ix.clamp(0, i32::from(u16::MAX)) as u16;
        let y = iy.clamp(0, i32::from(u16::MAX)) as u16;

        // 僅在真的有玩家新看到此生物時才延遲組裝裝備清單與顯示名稱
        let mut cached_items: Option<Vec<EquippedItemInfo>> = None;
        let mut cached_name: Option<String> = None;

        let mut any_draw_pending = false;
        for &(session_id, px, py, pmap) in &player_sessions {
            let in_view = pmap == map_id && is_within_aoi(ix, iy, px, py, DEFAULT_AOI_VIEW_RADIUS);
            let already_visible = bridge
                .session_entry(session_id)
                .is_some_and(|entry| entry.visible_mobiles.contains(&serial));

            if in_view {
                if !already_visible {
                    if body_type == 0 {
                        continue;
                    }
                    let items = cached_items.get_or_insert_with(|| {
                        equipment_opt.map_or_else(Vec::new, |eq| {
                            eq.layers
                                .iter()
                                .filter_map(|&(equip_layer, item_entity)| {
                                    let item_serial = mapping.get_serial(item_entity)?;
                                    let item = items_query.get(item_entity).ok()?;
                                    Some(EquippedItemInfo {
                                        serial: item_serial,
                                        item_id: item.item_id,
                                        layer: equip_layer,
                                        hue: item.color,
                                    })
                                })
                                .collect()
                        })
                    });
                    // 首次進入視野必須先下發 0x78 DrawObject，成功後才記錄 visible_mobiles 並補發 0x77 / 0x98
                    let draw_ok = bridge
                        .send_event(
                            session_id,
                            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                                serial,
                                body_type,
                                x,
                                y,
                                z: iz,
                                direction,
                                hue,
                                status_flags: appearance.status_flags,
                                notoriety: appearance.notoriety,
                                items: items.clone(),
                            }),
                        )
                        .is_ok();
                    if draw_ok {
                        if let Some(entry) = bridge.session_entry_mut(session_id) {
                            entry.pending_mobile_sync.remove(&entity);
                            if entry.player_serial != Some(serial) {
                                entry.visible_mobiles.insert(serial);
                            }
                        }
                        let _ = bridge.send_event(
                            session_id,
                            EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                                serial,
                                body_type,
                                x,
                                y,
                                z: iz,
                                direction,
                                hue,
                                status_flags: appearance.status_flags,
                                notoriety: appearance.notoriety,
                            }),
                        );
                        let mobile_name = cached_name.get_or_insert_with(|| {
                            resolve_mobile_protocol_name_with_npc(
                                mobile.name_mod.as_deref(),
                                None,
                                tag_opt.map(|t| t.0.as_str()),
                                spawned_opt.as_ref().map(|s| s.spawn_id.as_str()),
                                fnpc_opt.map(|f| (f.display_name(), f.role().profession_label())),
                                false,
                            )
                        });
                        let _ = bridge.send_event(
                            session_id,
                            EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                                serial,
                                name: mobile_name.clone(),
                            }),
                        );
                        let _ = bridge.send_event(
                            session_id,
                            EcsToNetEvent::SendPacket(mobile_opl_info_packet(serial, mobile_name)),
                        );
                    } else {
                        if let Some(entry) = bridge.session_entry_mut(session_id)
                            && entry.in_world
                            && entry.player_serial != Some(serial)
                        {
                            entry.pending_mobile_sync.insert(entity);
                        }
                        any_draw_pending = true;
                    }
                } else {
                    let _ = bridge.send_event(
                        session_id,
                        EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                            serial,
                            body_type,
                            x,
                            y,
                            z: iz,
                            direction,
                            hue,
                            status_flags: appearance.status_flags,
                            notoriety: appearance.notoriety,
                        }),
                    );
                }
            } else if already_visible {
                if let Some(entry) = bridge.session_entry_mut(session_id) {
                    entry.visible_mobiles.remove(&serial);
                }
                let _ = bridge.send_event(
                    session_id,
                    EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }),
                );
            }
        }
        if any_draw_pending {
            last_synced.remove(&entity);
        }
    }
}

/// 玩家進入世界時補送視野內既有非玩家生物／NPC（`0x78` + `0x77` + `0x98`），
/// 避免登入後看不到已生成的怪物／NPC。
fn sync_visible_spawned_npcs_on_enter(
    world: &mut World,
    session_id: SessionId,
    x: u16,
    y: u16,
    map_id: u8,
) {
    let entities: Vec<Entity> = {
        let mut query = world
            .query_filtered::<(Entity, &Transform, &Mobile), (With<Mobile>, Without<Player>)>();
        query
            .iter(world)
            .filter(|(_, transform, mobile)| {
                !mobile.is_hidden()
                    && transform.map_id == map_id
                    && is_within_aoi(
                        i32::from(x),
                        i32::from(y),
                        transform.position.x.round() as i32,
                        transform.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
            })
            .map(|(entity, _, _)| entity)
            .collect()
    };
    for entity in entities {
        send_mobile_to_sessions(world, entity, &[session_id], "生態刷怪");
    }
}

fn send_packet_to_session(world: &mut World, session_id: SessionId, packet: UoPacket) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        debug!("⚠️ 發送封包至 {} 失敗: {}", session_id, e);
    }
}

/// 月門跨圖傳送封包序列：`0xBF 0x08`（切換地圖）→ `0xBC`（季節）→ `0x20`（玩家定位）→ 重同步視野實體（`0x78` 玩家、地面物品 `0x1A`）。
/// 避免跨圖後客戶端出現黑畫面。成功回傳 true，找不到會話或玩家實體則回傳 false。
pub fn moongate_map_transfer(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    destination: &MoongateDestination,
) -> bool {
    let player_entity = match resolve_in_world_player(world, session_id, player_serial) {
        Some(e) => e,
        None => {
            warn!(
                "⚠️ 月門傳送找不到本玩家實體：{} serial=0x{:08X}",
                session_id, player_serial
            );
            return false;
        }
    };

    // 1) 切換地圖：0xBF 0x08（map_id 作為子命令參數）
    send_packet_to_session(
        world,
        session_id,
        UoPacket::MapIndex {
            index: destination.map_id as u16,
        },
    );

    // 2) 同步季節與玩家定位：0xBC Season + 0x20 DrawPlayer（不重發 0x1B LoginConfirm）
    let appearance = world
        .get::<UoAppearance>(player_entity)
        .cloned()
        .unwrap_or_default();
    let facing = world
        .get::<Transform>(player_entity)
        .map_or(0, |t| t.facing);
    send_packet_to_session(
        world,
        session_id,
        UoPacket::Season {
            season: MapFacet::default_season_for_map_id(destination.map_id),
        },
    );
    send_packet_to_session(
        world,
        session_id,
        UoPacket::DrawPlayer {
            serial: player_serial,
            body_type: appearance.body_type,
            hue: appearance.hue,
            status_flags: appearance.status_flags,
            x: destination.x,
            y: destination.y,
            direction: facing,
            z: destination.z,
        },
    );

    // 3) 重同步視野：清舊後下發目標地圖 AOI 內的玩家與地面物品
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        if let Some(entry) = bridge.session_entry_mut(session_id) {
            entry.visible_players.clear();
            entry.visible_mobiles.clear();
            entry.visible_items.clear();
        }
    }

    let (px, py) = world
        .get::<Transform>(player_entity)
        .map(|t| (t.position.x.round() as i32, t.position.y.round() as i32))
        .unwrap_or_default();
    let radius = DEFAULT_AOI_VIEW_RADIUS as i32;

    // 先快取 AOI 內的同圖玩家與地面物品（避免在迭代中持有不可變借用）
    let nearby_players: Vec<(Entity, Transform, UoAppearance)> = {
        let mut query = world.query_filtered::<(Entity, &Transform, &UoAppearance), With<Player>>();
        query
            .iter(world)
            .filter(|(other, t, _)| *other != player_entity && t.map_id == destination.map_id)
            .filter(|(_, t, _)| {
                is_within_aoi(
                    px,
                    py,
                    t.position.x.round() as i32,
                    t.position.y.round() as i32,
                    radius,
                )
            })
            .map(|(e, t, a)| (e, t.clone(), a.clone()))
            .collect()
    };

    let nearby_items: Vec<(u32, Transform, Item)> = {
        let mut query = world.query::<(Entity, &Transform, &Item)>();
        query
            .iter(world)
            .filter(|(_, t, _)| t.map_id == destination.map_id)
            .filter(|(_, t, _)| {
                is_within_aoi(
                    px,
                    py,
                    t.position.x.round() as i32,
                    t.position.y.round() as i32,
                    radius,
                )
            })
            .map(|(e, t, i)| {
                (
                    world
                        .get_resource::<EntityMappingManager>()
                        .and_then(|m| m.get_serial(e))
                        .unwrap_or(0),
                    t.clone(),
                    i.clone(),
                )
            })
            .collect()
    };

    let self_appearance = world
        .get::<UoAppearance>(player_entity)
        .cloned()
        .unwrap_or_default();
    let (self_body, self_hue) = effective_appearance(world, player_entity, &self_appearance);
    let self_items = crate::core::item_network::equipped_items_for(world, player_entity);

    let self_name = resolve_mobile_protocol_name(world, player_entity);

    // 對本會話下發附近玩家 DrawObject(0x78)
    for (other, t, app) in &nearby_players {
        let items = crate::core::item_network::equipped_items_for(world, *other);
        let (other_body, other_hue) = effective_appearance(world, *other, app);
        let other_serial = world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(*other))
            .unwrap_or(0);
        let other_name = resolve_mobile_protocol_name(world, *other);
        send_packet_to_session(
            world,
            session_id,
            UoPacket::DrawObject {
                serial: other_serial,
                body_type: other_body,
                x: t.position.x.round() as u16,
                y: t.position.y.round() as u16,
                z: t.position.z.round() as i8,
                direction: t.facing,
                hue: other_hue,
                status_flags: app.status_flags,
                notoriety: app.notoriety,
                items,
            },
        );
        send_packet_to_session(
            world,
            session_id,
            UoPacket::MobileNameResponse {
                serial: other_serial,
                name: other_name.clone(),
            },
        );
        send_packet_to_session(
            world,
            session_id,
            mobile_opl_info_packet(other_serial, &other_name),
        );
    }

    // 對附近每位玩家下發本人 DrawObject(0x78)（使其在新地圖看到傳送者）
    let target_sessions: Vec<(SessionId, u32)> = nearby_players
        .iter()
        .filter_map(|(other, _, _)| {
            let link = world.get::<SessionLink>(*other)?;
            let serial = world.get_resource::<EcsNetworkBridge>().and_then(|b| {
                b.session_entry(link.session_id)
                    .and_then(|e| e.player_serial)
            })?;
            Some((link.session_id, serial))
        })
        .collect();
    for (target_session, _target_serial) in target_sessions {
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
            bridge
                .send_event(
                    target_session,
                    EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                        serial: player_serial,
                        body_type: self_body,
                        x: destination.x,
                        y: destination.y,
                        z: destination.z as i8,
                        direction: facing,
                        hue: self_hue,
                        status_flags: self_appearance.status_flags,
                        notoriety: self_appearance.notoriety,
                        items: self_items.clone(),
                    }),
                )
                .ok();
            bridge
                .send_event(
                    target_session,
                    EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                        serial: player_serial,
                        name: self_name.clone(),
                    }),
                )
                .ok();
            bridge
                .send_event(
                    target_session,
                    EcsToNetEvent::SendPacket(mobile_opl_info_packet(player_serial, &self_name)),
                )
                .ok();
        }
    }

    // 對本會話下發同圖地面物品 WorldItem(0x1A)
    for (serial, t, item) in &nearby_items {
        send_packet_to_session(
            world,
            session_id,
            UoPacket::WorldItem {
                serial: *serial,
                item_id: item.item_id,
                amount: item.amount,
                x: t.position.x.round() as u16,
                y: t.position.y.round() as u16,
                z: t.position.z.round() as i8,
                hue: item.color,
                light: world_item_light(item.item_id),
            },
        );
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
            && let Some(entry) = bridge.session_entry_mut(session_id)
        {
            entry.visible_items.insert(*serial);
        }
    }

    // 對本會話下發同圖 AOI 靜態世界裝飾 WorldItem(0x1A)（來自 WorldStaticsIndex）
    let nearby_statics = world
        .get_resource::<crate::core::world_deco_loader::WorldStaticsIndex>()
        .map(|index| index.query_aoi(destination.map_id, px, py, radius))
        .unwrap_or_default();
    for deco in nearby_statics {
        send_packet_to_session(
            world,
            session_id,
            UoPacket::WorldItem {
                serial: deco.serial,
                item_id: deco.item_id,
                amount: 1,
                x: deco.x,
                y: deco.y,
                z: deco.z,
                hue: deco.hue,
                light: world_item_light(deco.item_id),
            },
        );
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
            && let Some(entry) = bridge.session_entry_mut(session_id)
        {
            entry.visible_items.insert(deco.serial);
        }
    }

    // 本人 DrawObject(0x78) 確認自身於新地圖顯示
    send_packet_to_session(
        world,
        session_id,
        UoPacket::DrawObject {
            serial: player_serial,
            body_type: self_body,
            x: destination.x,
            y: destination.y,
            z: destination.z as i8,
            direction: facing,
            hue: self_hue,
            status_flags: self_appearance.status_flags,
            notoriety: self_appearance.notoriety,
            items: self_items,
        },
    );
    send_packet_to_session(
        world,
        session_id,
        mobile_opl_info_packet(player_serial, &self_name),
    );

    // 記錄可見玩家序號
    let visible: Vec<u32> = nearby_players
        .iter()
        .filter_map(|(other, _, _)| {
            let link = world.get::<SessionLink>(*other)?;
            world.get_resource::<EcsNetworkBridge>().and_then(|b| {
                b.session_entry(link.session_id)
                    .and_then(|e| e.player_serial)
            })
        })
        .collect();
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        if let Some(entry) = bridge.session_entry_mut(session_id) {
            for serial in visible {
                entry.visible_players.insert(serial);
            }
        }
    }

    sync_visible_spawned_npcs_on_enter(
        world,
        session_id,
        px.clamp(0, i32::from(u16::MAX)) as u16,
        py.clamp(0, i32::from(u16::MAX)) as u16,
        destination.map_id,
    );

    true
}

/// 統一解析生物顯示名稱：`Mobile.name_mod` → `Player.character_name` → `FunctionalNpc` → `Tag.name`
pub(crate) fn resolve_mobile_name(world: &World, entity: Entity) -> String {
    if let Some(mobile) = world.get::<Mobile>(entity)
        && let Some(ref mod_name) = mobile.name_mod
        && !mod_name.trim().is_empty()
    {
        return mod_name.clone();
    }
    if let Some(player) = world.get::<Player>(entity)
        && !player.character_name.trim().is_empty()
    {
        return player.character_name.clone();
    }
    if let Some(fnpc) = world.get::<FunctionalNpc>(entity) {
        return crate::core::ecs::systems::spawner::format_functional_npc_display_name(
            fnpc.display_name(),
            fnpc.role().profession_label(),
        );
    }
    if let Some(tag) = world.get::<Tag>(entity)
        && !tag.0.trim().is_empty()
    {
        return tag.0.clone();
    }
    "NPC".to_string()
}

fn resolve_known_profession_tag(tag_raw: &str) -> Option<&'static str> {
    let trimmed = tag_raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed {
        "銀行員" => Some("Banker"),
        "城鎮守衛" | "警衛" | "衛兵" => Some("Guard"),
        "治療師" => Some("Healer"),
        "法師公會供應商" => Some("Mage Vendor"),
        "鐵匠" => Some("Blacksmith"),
        "雜貨商" => Some("Provisioner"),
        "商人" => Some("Merchant"),
        "馴獸師" => Some("Animal Trainer"),
        "劍術訓練師" => Some("Sword Trainer"),
        "魔法訓練師" => Some("Magery Trainer"),
        "解剖學訓練師" => Some("Anatomy Trainer"),
        "任務派發者" => Some("Quest Giver"),
        _ => match trimmed.to_ascii_lowercase().as_str() {
            "banker" => Some("Banker"),
            "guard" => Some("Guard"),
            "healer" => Some("Healer"),
            "blacksmith" => Some("Blacksmith"),
            "vendor" => Some("Vendor"),
            "merchant" => Some("Merchant"),
            "provisioner" => Some("Provisioner"),
            "trainer" => Some("Trainer"),
            "stablemaster" | "animal trainer" | "animaltrainer" => Some("Animal Trainer"),
            "mage" => Some("Mage"),
            "quest giver" | "questgiver" | "quest_giver" => Some("Quest Giver"),
            _ => None,
        },
    }
}

fn finalize_protocol_ascii_name(raw: &str, fallback: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii() && !ch.is_ascii_control())
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    cleaned = normalized;
    if cleaned.len() > 29 {
        cleaned.truncate(29);
        cleaned = cleaned
            .trim_end_matches(|c: char| c.is_ascii_whitespace() || c == ',')
            .trim()
            .to_string();
    }
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// 依元件欄位與可選 [`FunctionalNpc`] 資訊解析適用於 UO 固定 30-byte ASCII 名稱欄位的名稱。
pub(crate) fn resolve_mobile_protocol_name_with_npc(
    name_mod: Option<&str>,
    player_name: Option<&str>,
    tag: Option<&str>,
    spawn_id: Option<&str>,
    functional_npc: Option<(&str, &str)>,
    is_player: bool,
) -> String {
    let fallback = if is_player { "Adventurer" } else { "NPC" };

    if !is_player {
        if let Some((fn_name, fn_prof)) = functional_npc {
            let candidate = name_mod
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_hex_serial_token(s))
                .unwrap_or_else(|| fn_name.trim());
            let formatted = crate::core::ecs::systems::spawner::format_functional_npc_display_name(
                candidate, fn_prof,
            );
            return finalize_protocol_ascii_name(&formatted, fallback);
        }

        if let Some(mod_trimmed) = name_mod.map(str::trim).filter(|s| !s.is_empty())
            && mod_trimmed.is_ascii()
            && !is_hex_serial_token(mod_trimmed)
            && !mod_trimmed.to_ascii_lowercase().contains(" the ")
            && !mod_trimmed.contains(", ")
            && let Some(tag_trimmed) = tag.map(str::trim).filter(|s| !s.is_empty())
            && let Some(prof_label) = resolve_known_profession_tag(tag_trimmed)
        {
            let formatted = crate::core::ecs::systems::spawner::format_npc_name_with_profession(
                mod_trimmed,
                prof_label,
            );
            return finalize_protocol_ascii_name(&formatted, fallback);
        }
    }

    let raw = name_mod
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| player_name.map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| tag.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("");

    if !raw.is_empty()
        && raw.is_ascii()
        && let Some(formatted) = format_ascii_mobile_name(raw)
    {
        return finalize_protocol_ascii_name(&formatted, fallback);
    }

    if let Some(mapped) = map_known_npc_ascii_name(raw) {
        return finalize_protocol_ascii_name(mapped, fallback);
    }

    if let Some(sid) = spawn_id {
        let ascii_id = format_spawn_id_ascii(sid);
        if !ascii_id.is_empty() {
            return finalize_protocol_ascii_name(&ascii_id, fallback);
        }
    }

    fallback.to_string()
}

fn is_hex_serial_token(trimmed: &str) -> bool {
    (trimmed.starts_with("0x") || trimmed.starts_with("0X"))
        && trimmed.len() >= 4
        && trimmed[2..].chars().all(|c| c.is_ascii_hexdigit())
}

/// 依元件欄位解析適用於 UO 固定 30-byte ASCII 名稱欄位（`0x98` MobileName / `0x11` StatusInfo）的名稱。
///
/// ClassicUO 對 `0x98` 與 `0x11` 皆以 `Encoding.ASCII` 解析，若直接寫入 UTF-8 中文會顯示為 `???`。
/// 因此含非 ASCII 字元時優先映射為對應英文名稱或可讀 `spawn_id`，避免客戶端出現問號亂碼；
/// 純 ASCII 駝峰式／連字生物名稱則自動補齊空白使其自然可讀。
#[cfg(test)]
pub(crate) fn resolve_mobile_protocol_name_from_parts(
    name_mod: Option<&str>,
    player_name: Option<&str>,
    tag: Option<&str>,
    spawn_id: Option<&str>,
    is_player: bool,
) -> String {
    resolve_mobile_protocol_name_with_npc(name_mod, player_name, tag, spawn_id, None, is_player)
}

/// 解析適用於 UO 固定 30-byte ASCII 名稱欄位（`0x98` MobileName / `0x11` StatusInfo）的名稱。
pub(crate) fn resolve_mobile_protocol_name(world: &World, entity: Entity) -> String {
    let name_mod = world
        .get::<Mobile>(entity)
        .and_then(|m| m.name_mod.as_deref());
    let player_name = world
        .get::<Player>(entity)
        .map(|p| p.character_name.as_str());
    let tag = world.get::<Tag>(entity).map(|t| t.0.as_str());
    let spawn_id = world
        .get::<crate::core::ecs::systems::spawner::SpawnedNpc>(entity)
        .map(|s| s.spawn_id.as_str());
    let fnpc = world
        .get::<FunctionalNpc>(entity)
        .map(|f| (f.display_name(), f.role().profession_label()));
    let is_player = world.get::<Player>(entity).is_some();
    resolve_mobile_protocol_name_with_npc(name_mod, player_name, tag, spawn_id, fnpc, is_player)
}

fn format_ascii_mobile_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.is_ascii() {
        return None;
    }
    // 略過異常的十六進位序號字串（例如誤匯入之 "0x400029C7"），改由下方回退處理
    if (trimmed.starts_with("0x") || trimmed.starts_with("0X"))
        && trimmed.len() >= 4
        && trimmed[2..].chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    // 已含空白（例如 "Aldric the Banker"、"Giant Spider"）直接正規化空白並截斷至 29 bytes
    if trimmed.contains(' ') {
        let mut normalized = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.len() > 29 {
            normalized.truncate(29);
        }
        return Some(normalized);
    }
    // 常見全小寫連字動物／生物名稱對照
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pretty) = match lower.as_str() {
        "ridablellama" => Some("Ridable Llama"),
        "silverbackgorilla" => Some("Silverback Gorilla"),
        "tropicalbird" => Some("Tropical Bird"),
        "tsukiwolf" => Some("Tsuki Wolf"),
        "wolfspider" => Some("Wolf Spider"),
        "maulbear" => Some("Maul Bear"),
        "firesteed" => Some("Fire Steed"),
        "chickenlizard" => Some("Chicken Lizard"),
        "bulbousputrification" => Some("Bulbous Putrification"),
        "tinkerguildmaster" => Some("Tinker Guildmaster"),
        "fisherguildmaster" => Some("Fisher Guildmaster"),
        "blacksmithguildmaster" => Some("Blacksmith Guildmaster"),
        "tailorguildmaster" => Some("Tailor Guildmaster"),
        "orderguard" => Some("Order Guard"),
        "chaosguard" => Some("Chaos Guard"),
        "seekerofadventure" => Some("Seeker of Adventure"),
        "escortablemage" => Some("Mage"),
        "greengoblinalchemist" => Some("Green Goblin Alchemist"),
        _ => None,
    } {
        return Some(pretty.to_string());
    }

    // PascalCase / CamelCase 拆詞（例如 "DiabolicalSeaweed" → "Diabolical Seaweed"）
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
            continue;
        }
        if i > 0
            && ch.is_ascii_uppercase()
            && let Some(&prev) = chars.get(i - 1)
            && prev.is_ascii_lowercase()
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
        if out.is_empty() || out.ends_with(' ') {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch);
        }
    }
    if out.len() > 29 {
        out.truncate(29);
    }
    let out = out.trim().to_string();
    if out.is_empty() { None } else { Some(out) }
}

fn map_known_npc_ascii_name(name: &str) -> Option<&'static str> {
    match name {
        // NPC 職業與角色
        "銀行員" => Some("Banker"),
        "鐵匠" => Some("Blacksmith"),
        "法師公會供應商" => Some("Mage Vendor"),
        "雜貨商" => Some("Provisioner"),
        "商人" => Some("Merchant"),
        "警衛" | "城鎮守衛" | "衛兵" => Some("Guard"),
        "治療師" => Some("Healer"),
        "馴獸師" => Some("Animal Trainer"),
        "劍術訓練師" => Some("Swordsmanship Trainer"),
        "魔法訓練師" => Some("Magery Trainer"),
        "解剖學訓練師" => Some("Anatomy Trainer"),

        // 動物（涵蓋 data/world/*/animals.toml 全量中文條目）
        "下水道老鼠" => Some("Sewer Rat"),
        "乳牛" => Some("Cow"),
        "兔子" => Some("Rabbit"),
        "公牛" => Some("Bull"),
        "北極熊" => Some("Polar Bear"),
        "大猩猩" => Some("Gorilla"),
        "小鳥" => Some("Bird"),
        "山羊" => Some("Goat"),
        "巨型蟾蜍" => Some("Giant Toad"),
        "恐狼" => Some("Dire Wolf"),
        "棕熊" => Some("Brown Bear"),
        "森林狼" => Some("Timber Wolf"),
        "森林陸行鳥" => Some("Forest Ostard"),
        "母雞" => Some("Chicken"),
        "水牛" => Some("Water Buffalo"),
        "沙漠陸行鳥" => Some("Desert Ostard"),
        "海豚" => Some("Dolphin"),
        "海象" => Some("Walrus"),
        "灰熊" => Some("Grizzly Bear"),
        "灰狼" => Some("Grey Wolf"),
        "牛蛙" => Some("Bullfrog"),
        "狂暴陸行鳥" => Some("Frenzied Ostard"),
        "綿羊" => Some("Sheep"),
        "美洲獅" => Some("Cougar"),
        "老鷹" => Some("Eagle"),
        "老鼠" => Some("Rat"),
        "豬" => Some("Pig"),
        "野狗" => Some("Dog"),
        "野豬" => Some("Boar"),
        "野貓" => Some("Cat"),
        "雄鹿" => Some("Great Hart"),
        "雌鹿" => Some("Hind"),
        "雪狼" => Some("White Wolf"),
        "雪豹" => Some("Snow Leopard"),
        "馬匹" => Some("Horse"),
        "駱馬" => Some("Llama"),
        "鱷魚" => Some("Alligator"),
        "鶴" => Some("Crane"),
        "黑熊" => Some("Black Bear"),
        "黑豹" => Some("Panther"),
        "貓" => Some("Cat"),
        "鳥" => Some("Bird"),
        "狗" => Some("Dog"),
        "狼" => Some("Wolf"),
        "熊" => Some("Bear"),
        "馬" => Some("Horse"),
        "鹿" => Some("Deer"),
        "蛇" => Some("Snake"),
        "鼠" => Some("Rat"),
        "羊" => Some("Sheep"),
        "牛" => Some("Cow"),
        "雞" => Some("Chicken"),

        // 怪物（涵蓋 data/world/*/monsters.toml 全量中文條目）
        "亞龍" => Some("Drake"),
        "冰蛇" => Some("Ice Snake"),
        "凝視者" => Some("Gazer"),
        "劇毒元素" => Some("Toxic Elemental"),
        "史萊姆" => Some("Slime"),
        "土元素" => Some("Earth Elemental"),
        "地獄犬" => Some("Hell Hound"),
        "地獄貓" => Some("Hell Cat"),
        "小惡魔" => Some("Imp"),
        "山巨魔" => Some("Troll"),
        "巨型蜘蛛" => Some("Giant Spider"),
        "巨蟒" => Some("Giant Serpent"),
        "巨蠍" => Some("Scorpion"),
        "巨鼠" => Some("Giant Rat"),
        "巨龍" => Some("Dragon"),
        "巫妖" => Some("Lich"),
        "巫妖領主" => Some("Lich Lord"),
        "幽靈" => Some("Spectre"),
        "恐懼蜘蛛" => Some("Dread Spider"),
        "惡魔" => Some("Daemon"),
        "收割樹人" => Some("Reaper"),
        "木乃伊" => Some("Mummy"),
        "死鐘甲蟲" => Some("Deathwatch Beetle"),
        "殭屍" => Some("Zombie"),
        "毒元素" => Some("Poison Elemental"),
        "毒蛇" => Some("Snake"),
        "氣元素" => Some("Air Elemental"),
        "水元素" => Some("Water Elemental"),
        "沼澤小鬼" => Some("Bogling"),
        "沼澤巨怪" => Some("Bog Thing"),
        "泰坦" => Some("Titan"),
        "泰拉森女皇" => Some("Terathan Matriarch"),
        "泰拉森工蜂" => Some("Terathan Drone"),
        "泰拉森復仇者" => Some("Terathan Avenger"),
        "泰拉森戰士" => Some("Terathan Warrior"),
        "海蛇" => Some("Sea Serpent"),
        "火元素" => Some("Fire Elemental"),
        "炎魔" => Some("Balron"),
        "無頭怪" => Some("Headless One"),
        "熔岩蛇" => Some("Lava Snake"),
        "熔岩蜥蜴" => Some("Lava Lizard"),
        "獨眼巨人" => Some("Cyclops"),
        "獸人" => Some("Orc"),
        "獸人法師" => Some("Orcish Mage"),
        "獸人領主" => Some("Orcish Lord"),
        "瘟疫巨獸" => Some("Plague Beast"),
        "瘟疫魔物" => Some("Plague Spawn"),
        "白骨法師" => Some("Bone Magi"),
        "石像鬼" => Some("Gargoyle"),
        "精靈光球" => Some("Wisp"),
        "翼蝠怪" => Some("Mongbat"),
        "蛇人女族長" => Some("Ophidian Matriarch"),
        "蛇人戰士" => Some("Ophidian Warrior"),
        "蛇人法師" => Some("Ophidian Mage"),
        "蜥蜴人" => Some("Lizardman"),
        "血元素" => Some("Blood Elemental"),
        "邪惡法師" => Some("Evil Mage"),
        "銀蛇" => Some("Silver Serpent"),
        "雙足飛龍" => Some("Wyvern"),
        "雙頭巨人" => Some("Ettin"),
        "雪元素" => Some("Snow Elemental"),
        "食人魔" => Some("Ogre"),
        "食人魔領主" => Some("Ogre Lord"),
        "食屍鬼" => Some("Ghoul"),
        "哥布林戰士" => Some("Goblin Warrior"),
        "哥布林斥候" => Some("Goblin Scout"),
        "哥布林" => Some("Goblin"),
        "骷髏戰士" => Some("Skeleton Warrior"),
        "骷髏" => Some("Skeleton"),
        "骷髏騎士" => Some("Skeletal Knight"),
        "野狼" => Some("Wolf"),
        "鷹身女妖" => Some("Harpy"),
        "鼠人" => Some("Ratman"),
        "鼠人弓箭手" => Some("Ratman Archer"),
        "鼠人法師" => Some("Ratman Mage"),
        _ => None,
    }
}

fn format_spawn_id_ascii(spawn_id: &str) -> String {
    let mut out = String::new();
    for part in spawn_id
        .split('_')
        .filter(|p| !p.is_empty() && p.is_ascii())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.len() > 29 {
        out.truncate(29);
    }
    out
}

/// 計算物件屬性列表（OPL）穩定 32-bit FNV-1a 雜湊值（保證非零，供 `0xDC` 與 `0xD6` 對齊）。
pub(crate) fn compute_opl_hash(serial: u32, properties: &[OplProperty]) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for byte in serial.to_be_bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    for prop in properties {
        for byte in prop.cliloc_id.to_be_bytes() {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        for byte in prop.arguments.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(0x0100_0193);
        }
        hash ^= 0xFF;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

fn sanitize_opl_label(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|&c| !c.is_control() && c != '\t' && c != '\r' && c != '\n' && c != '\0')
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 建構生物 MegaCliloc (`0xD6`) 回應封包與對應雜湊值。
pub(crate) fn build_mobile_opl_packet(serial: u32, display_name: &str) -> (u32, UoPacket) {
    let sanitized = crate::core::item_network::sanitize_item_display_name(display_name);
    let clean_name = sanitize_opl_label(&sanitized, "NPC");
    let properties = vec![OplProperty {
        cliloc_id: OPL_CLILOC_MOBILE_NAME,
        arguments: format!("\t{clean_name}\t"),
    }];
    let hash = compute_opl_hash(serial, &properties);
    (
        hash,
        UoPacket::MegaClilocResponse {
            serial,
            hash,
            properties,
        },
    )
}

/// 建構生物 `0xDC` OPLInfo 封包（雜湊與 [`build_mobile_opl_packet`] 完全一致）。
pub(crate) fn mobile_opl_info_packet(serial: u32, display_name: &str) -> UoPacket {
    let (hash, _) = build_mobile_opl_packet(serial, display_name);
    UoPacket::OplInfo { serial, hash }
}

/// 建構物品 MegaCliloc (`0xD6`) 回應封包與對應雜湊值。
pub(crate) fn build_item_opl_packet(serial: u32, item_name: &str) -> (u32, UoPacket) {
    build_item_opl_packet_with_worth(serial, item_name, 0, None)
}

/// 建構物品 MegaCliloc (`0xD6`) 回應封包；支票等有價物品追加 `Value: <worth> gold`。
pub(crate) fn build_item_opl_packet_with_worth(
    serial: u32,
    item_name: &str,
    worth: u64,
    durability: Option<(u16, u16)>,
) -> (u32, UoPacket) {
    build_item_opl_packet_with_props(serial, item_name, &[], worth, durability)
}

/// 建構物品 MegaCliloc (`0xD6`) 完整版回應封包；將額外屬性行插在名稱之後、Durability 之前。
fn build_item_opl_packet_with_props(
    serial: u32,
    item_name: &str,
    extra_props: &[String],
    worth: u64,
    durability: Option<(u16, u16)>,
) -> (u32, UoPacket) {
    let sanitized = crate::core::item_network::sanitize_item_display_name(item_name);
    let clean_name = sanitize_opl_label(&sanitized, "Item");
    let mut properties = vec![OplProperty {
        cliloc_id: OPL_CLILOC_PLAIN_TEXT,
        arguments: clean_name,
    }];
    for prop in extra_props {
        properties.push(OplProperty {
            cliloc_id: OPL_CLILOC_PLAIN_TEXT,
            arguments: prop.clone(),
        });
    }
    if let Some((cur, max)) = durability
        && max > 0
    {
        properties.push(OplProperty {
            cliloc_id: OPL_CLILOC_PLAIN_TEXT,
            arguments: format!("Durability: {cur}/{max}"),
        });
    }
    if worth > 0 {
        properties.push(OplProperty {
            cliloc_id: OPL_CLILOC_PLAIN_TEXT,
            arguments: format!("Value: {worth} gold"),
        });
    }
    let hash = compute_opl_hash(serial, &properties);
    (
        hash,
        UoPacket::MegaClilocResponse {
            serial,
            hash,
            properties,
        },
    )
}

/// 判斷物品圖形編號是否屬於未掛載 `WeaponStats`/`ArmorStats` 時仍應顯示耐久的穿戴類裝備正列表。
fn is_wearable_equipment_item_id(item_id: u16) -> bool {
    if crate::core::item_network::infer_equip_layer(item_id).is_some()
        && item_id != crate::core::item_network::ITEM_ID_SPELLBOOK
    {
        return true;
    }
    matches!(
        item_id,
        // 匕首／短劍／長矛（Fencing）
        0x0F51 | 0x0F52 | 0x1400..=0x1403 | 0x0F62 | 0x0F63
        // 錘／戰鎚／法杖（MaceFighting）
        | 0x0F5C | 0x0F5D | 0x13B4 | 0x1406 | 0x1407 | 0x1438..=0x143D
        | 0x0DF0 | 0x0DF1 | 0x0E89 | 0x0E8A | 0x13F8 | 0x13F9
        // 弓／弩（Archery）
        | 0x13B1 | 0x13B2 | 0x0F4F | 0x0F50 | 0x13FC | 0x13FD | 0x26C2 | 0x26C3
        // 投擲武器（Throwing）
        | 0x27AE
        // 盾牌
        | 0x1B72..=0x1B7B | 0x1BC3..=0x1BC5
        // 劍／斧／戟（Swordsmanship）
        | 0x0F43..=0x0F4E | 0x0F5E..=0x0F61 | 0x13AF..=0x13B0
        | 0x13B5..=0x13BA | 0x13FE..=0x13FF | 0x143E..=0x1443
        | 0x26BA..=0x26C1 | 0x26CE..=0x26D0
        // SE 武士／忍者兵器（Swordsmanship／Two-Handed Fencing，Cliloc 來源）
        | 0x27A2 | 0x27A3 | 0x27A4 | 0x27A5 | 0x27A7 | 0x27A8 | 0x27A9 | 0x27AB | 0x27AD | 0x27AF
        // 護甲／頭盔
        | 0x13BB..=0x13EB | 0x1408..=0x141A | 0x144E..=0x1452
    )
}

/// 檢查物品實體是否被任一 `Equipment` 槽位引用（restore／舊存檔未重掛 stats 元件的兜底判定）。
fn is_entity_equipped(world: &World, item_entity: Entity) -> bool {
    let Some(eq_id) = world.component_id::<crate::core::ecs::systems::inventory::Equipment>()
    else {
        return false;
    };
    world
        .archetypes()
        .iter()
        .filter(|arch| arch.contains(eq_id))
        .flat_map(|arch| arch.entities())
        .any(|meta| {
            world
                .entity(meta.id())
                .get::<crate::core::ecs::systems::inventory::Equipment>()
                .is_some_and(|eq| eq.slots.values().any(|&equipped| equipped == item_entity))
        })
}

fn collect_item_opl_extra_props(world: &World, entity: Entity, item: &Item) -> Vec<String> {
    let mut props = Vec::new();
    if let Some(weapon) = world.get::<WeaponStats>(entity) {
        props.push(format!("Damage: {}-{}", weapon.min_damage, weapon.max_damage));
        if weapon.damage_bonus != 0 {
            props.push(format!("Damage Increase {:+}%", weapon.damage_bonus));
        }
        if weapon.hit_chance_bonus != 0 {
            props.push(format!("Hit Chance Increase {:+}%", weapon.hit_chance_bonus));
        }
    }
    if let Some(armor) = world.get::<crate::core::ecs::systems::item::ArmorStats>(entity) {
        if armor.physical_resistance > 0 {
            props.push(format!("Physical Resistance: {}", armor.physical_resistance));
        }
        if armor.magical_resistance > 0 {
            props.push(format!("Magical Resistance: {}", armor.magical_resistance));
        }
    }
    if let Some(elem) = world.get::<crate::core::ecs::systems::combat::ElementalResistances>(entity)
    {
        if elem.fire > 0 {
            props.push(format!("Fire Resistance: {}", elem.fire));
        }
        if elem.cold > 0 {
            props.push(format!("Cold Resistance: {}", elem.cold));
        }
        if elem.poison > 0 {
            props.push(format!("Poison Resistance: {}", elem.poison));
        }
        if elem.energy > 0 {
            props.push(format!("Energy Resistance: {}", elem.energy));
        }
    }
    if item.poison_level > 0 {
        props.push(format!("Poison: {}", item.poison_level));
    }
    props
}

fn gate_item_opl_durability_inner(
    world: &World,
    entity: Entity,
    item: &Item,
    equipped_set: Option<&HashSet<Entity>>,
) -> Option<(u16, u16)> {
    let is_equipment = world.get::<WeaponStats>(entity).is_some()
        || world
            .get::<crate::core::ecs::systems::item::ArmorStats>(entity)
            .is_some()
        || is_wearable_equipment_item_id(item.item_id)
        || equipped_set.map_or_else(
            || is_entity_equipped(world, entity),
            |set| set.contains(&entity),
        );
    if !is_equipment {
        return None;
    }
    if let Some(d) = world.get::<crate::core::ecs::systems::item::Durability>(entity) {
        return (d.max > 0).then_some((d.current, d.max));
    }
    (item.max_durability > 0).then_some((item.durability, item.max_durability))
}

/// 穿戴類裝備耐久顯示判定閘：裝備實體優先取 `Durability` 元件（`max > 0`），否則取 `Item` 欄位（`max_durability > 0`）；非裝備或無有效耐久來源回傳 `None`。
pub(crate) fn gate_item_opl_durability(
    world: &World,
    entity: Entity,
    item: &Item,
) -> Option<(u16, u16)> {
    gate_item_opl_durability_inner(world, entity, item, None)
}

fn build_item_opl_packet_for_entity_with_equipped(
    world: &World,
    entity: Entity,
    serial: u32,
    item: &Item,
    equipped_set: Option<&HashSet<Entity>>,
) -> (u32, UoPacket) {
    let item_name = resolve_item_opl_name(world, entity, item.item_id);
    let extra_props = collect_item_opl_extra_props(world, entity, item);
    let durability = gate_item_opl_durability_inner(world, entity, item, equipped_set);
    build_item_opl_packet_with_props(serial, &item_name, &extra_props, item.worth, durability)
}

/// 依世界實體解析名稱、耐久閘與價值，統一建構 `0xD6` 封包與 `0xDC` 雜湊。
pub(crate) fn build_item_opl_packet_for_entity(
    world: &World,
    entity: Entity,
    serial: u32,
    item: &Item,
) -> (u32, UoPacket) {
    build_item_opl_packet_for_entity_with_equipped(world, entity, serial, item, None)
}

fn notoriety_label_hue(notoriety: u8) -> u16 {
    match notoriety {
        1 => 0x0059, // Innocent（藍）
        2 => 0x003F, // Ally（綠）
        3 => 0x03B2, // Can be attacked / Gray（灰）
        4 => 0x03B2, // Criminal（灰）
        5 => 0x0090, // Enemy（橘）
        6 => 0x0022, // Murderer（紅）
        7 => 0x0035, // Invulnerable（黃）
        _ => 0x03B2,
    }
}

/// 向指定會話送出已編碼之原始 UO 封包位元組
pub(crate) fn send_raw_packet_to_session(world: &mut World, session_id: SessionId, bytes: Vec<u8>) {
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::SendRawPacket(bytes))
    {
        debug!("⚠️ 發送原始封包失敗 ({}): {}", session_id, e);
    }
}

/// 統計玩家背包（與直屬背包物品）中的金幣總數，供 `0x11` 狀態面板顯示
fn count_player_backpack_gold(world: &World, player: Entity) -> u32 {
    if let Some(bp_entity) = world
        .get::<crate::core::item_network::PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        && let Some(container) =
            world.get::<crate::core::ecs::systems::inventory::Container>(bp_entity)
    {
        return container
            .items
            .iter()
            .filter_map(|&item_ent| world.get::<crate::core::ecs::components::Item>(item_ent))
            .filter(|item| item.item_id == crate::core::item_network::ITEM_ID_GOLD)
            .map(|item| u32::from(item.amount))
            .sum();
    }
    0
}

/// 讀取指定技能等級（優先從 `SkillSet`，其次從 `Player.skills`）
fn read_combat_skill_level(world: &World, entity: Entity, skill_id: SkillId) -> f32 {
    if let Some(skill_set) = world.get::<SkillSet>(entity)
        && let Some(skill) = skill_set.get_skill(skill_id)
    {
        return skill.value;
    }
    if let Some(player) = world.get::<Player>(entity) {
        let raw_id = skill_id_to_u16(skill_id);
        if let Some(&(_, val)) = player.skills.iter().find(|&&(id, _)| id == raw_id) {
            return f32::from(val) / 10.0;
        }
    }
    0.0
}

/// 累加單件裝備的五系抗性至狀態面板總抗性（與 `aggregate_equipment_resistances` 同源：
/// 優先採用 `ElementalResistances`；僅有 `ArmorStats` 時只計入 `physical_resistance`，
/// 不再從衣物 `Item` 欄位推導回退抗性）。
fn accumulate_status_item_resistance(
    total: &mut crate::core::ecs::systems::combat::ElementalResistances,
    armor: Option<&crate::core::ecs::systems::item::ArmorStats>,
    elem: Option<&crate::core::ecs::systems::combat::ElementalResistances>,
) {
    if let Some(elem) = elem {
        total.add_assign_weighted(elem, 1.0);
    } else if let Some(armor) = armor {
        let physical_only = crate::core::ecs::systems::combat::ElementalResistances::new(
            i32::from(armor.physical_resistance),
            0,
            0,
            0,
            0,
        );
        total.add_assign_weighted(&physical_only, 1.0);
    }
}

/// 計算角色於 `0x11`（`flag = 0x06`）狀態面板顯示之武器攻擊力區間、五系抗性／上限與完整戰鬥／法術加成
pub(crate) fn compute_entity_status_combat_metrics(
    world: &World,
    entity: Entity,
) -> crate::core::ecs::systems::combat::StatusCombatMetrics {
    use crate::core::ecs::components::Item;
    use crate::core::ecs::systems::combat::{
        ElementalResistances, EquipmentCombatBonuses, StatusCombatMetricsInput,
        calculate_status_combat_metrics, infer_weapon_damage_range_from_item_id,
        infer_weapon_skill_from_item_id, is_shield_item_id,
    };
    use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
    use crate::core::ecs::systems::item::{ArmorStats, WeaponStats};
    use crate::core::ecs::systems::skill::implementations::combat_skills::weapon_skill_for_type;
    use crate::core::item_network::{PlayerEquipment, layer};

    let stats = world.get::<CombatStats>(entity);
    let player = world.get::<Player>(entity);
    let app = world.get::<CharacterAppearance>(entity);
    let strength = stats.map_or_else(|| player.map_or(10, |p| p.strength), |s| s.strength);
    let stamina = stats.map_or_else(|| player.map_or(10, |p| p.stamina), |s| s.stamina);
    let race = app.map_or(0, |a| a.race);

    // 1. 解析當前武器基礎攻擊區間、武器技能與是否持盾
    let mut weapon_info: Option<(u16, u16, SkillId)> = None;
    let mut has_shield = false;
    if let Some(peq) = world.get::<PlayerEquipment>(entity) {
        for &(eq_layer, item_ent) in &peq.layers {
            if let Some(item) = world.get::<Item>(item_ent)
                && is_shield_item_id(item.item_id)
            {
                has_shield = true;
            }
            if weapon_info.is_some()
                || (eq_layer != layer::ONE_HANDED && eq_layer != layer::TWO_HANDED)
            {
                continue;
            }
            if let Some(ws) = world.get::<WeaponStats>(item_ent) {
                weapon_info = Some((
                    ws.min_damage,
                    ws.max_damage,
                    weapon_skill_for_type(Some(ws.weapon_type)),
                ));
                continue;
            }
            if let Some(item) = world.get::<Item>(item_ent)
                && !is_shield_item_id(item.item_id)
            {
                let (min_d, max_d) = infer_weapon_damage_range_from_item_id(item.item_id, eq_layer);
                let skill_id = infer_weapon_skill_from_item_id(item.item_id, eq_layer);
                weapon_info = Some((min_d, max_d, skill_id));
            }
        }
    }
    if weapon_info.is_none()
        && let Some(eq) = world.get::<Equipment>(entity)
    {
        for slot in [EquipSlot::MainHand, EquipSlot::OffHand] {
            if let Some(&item_ent) = eq.slots.get(&slot)
                && let Some(ws) = world.get::<WeaponStats>(item_ent)
            {
                weapon_info = Some((
                    ws.min_damage,
                    ws.max_damage,
                    weapon_skill_for_type(Some(ws.weapon_type)),
                ));
                break;
            }
        }
    }
    if weapon_info.is_none()
        && let Some(ws) = world.get::<WeaponStats>(entity)
    {
        weapon_info = Some((
            ws.min_damage,
            ws.max_damage,
            weapon_skill_for_type(Some(ws.weapon_type)),
        ));
    }

    let (base_min, base_max, is_unarmed, weapon_skill_id) = match weapon_info {
        Some((min_d, max_d, skill_id)) => (min_d, max_d, false, skill_id),
        None => (1, 4, true, SkillId::Wrestling),
    };

    // 2. 彙總基礎抗性、裝備五系抗性與裝備詞綴加成
    let mut total_resistances = stats.map_or_else(
        ElementalResistances::default,
        ElementalResistances::from_combat_stats,
    );
    let mut equip_bonuses = EquipmentCombatBonuses::default();

    let mut accumulate_item = |item_ent: Entity| {
        accumulate_status_item_resistance(
            &mut total_resistances,
            world.get::<ArmorStats>(item_ent),
            world.get::<ElementalResistances>(item_ent),
        );
        if let Some(bonus) = world.get::<EquipmentCombatBonuses>(item_ent) {
            equip_bonuses.add_assign(bonus);
        }
    };

    if let Some(peq) = world.get::<PlayerEquipment>(entity) {
        for &(_, item_ent) in &peq.layers {
            accumulate_item(item_ent);
        }
        if let Some(eq) = world.get::<Equipment>(entity) {
            for (_, &item_ent) in eq.equipped_items() {
                if peq.layers.iter().any(|&(_, e)| e == item_ent) {
                    continue;
                }
                accumulate_item(item_ent);
            }
        }
    } else if let Some(eq) = world.get::<Equipment>(entity) {
        for (_, &item_ent) in eq.equipped_items() {
            accumulate_item(item_ent);
        }
    }

    let tactics = read_combat_skill_level(world, entity, SkillId::Tactics);
    let anatomy = read_combat_skill_level(world, entity, SkillId::Anatomy);
    let wrestling = read_combat_skill_level(world, entity, SkillId::Wrestling);
    let parrying = read_combat_skill_level(world, entity, SkillId::Parrying);
    let inscription = read_combat_skill_level(world, entity, SkillId::Inscription);
    let weapon_skill = read_combat_skill_level(world, entity, weapon_skill_id);

    calculate_status_combat_metrics(&StatusCombatMetricsInput {
        base_min,
        base_max,
        is_unarmed,
        has_shield,
        strength,
        stamina,
        race,
        weapon_skill,
        tactics,
        anatomy,
        wrestling,
        parrying,
        inscription,
        stats_damage_bonus: stats.map_or(0, |s| s.damage_bonus),
        stats_swing_speed_increase: stats.map_or(0, |s| s.swing_speed_increase),
        stats_faster_casting: stats.map_or(0, |s| s.faster_casting),
        stats_faster_cast_recovery: stats.map_or(0, |s| s.faster_cast_recovery),
        total_resistances,
        equip_bonuses,
    })
}

fn is_entity_dead(world: &World, entity: Entity) -> bool {
    world
        .get::<crate::core::ecs::systems::healer::GhostState>(entity)
        .is_some()
        || world
            .get::<CombatStats>(entity)
            .is_some_and(|s| !s.is_alive())
        || world.get::<Player>(entity).is_some_and(|p| !p.is_alive())
        || world
            .get::<crate::core::item_network::Corpse>(entity)
            .is_some()
}

fn find_corpse_entity_by_owner_serial(world: &World, owner_serial: u32) -> Option<Entity> {
    let idx = world
        .components()
        .component_id::<crate::core::item_network::Corpse>()?;
    let mut best: Option<(Entity, std::time::Instant)> = None;
    for archetype in world.archetypes().iter() {
        if !archetype.contains(idx) {
            continue;
        }
        for arch_entity in archetype.entities() {
            let e = arch_entity.id();
            if let Some(corpse) = world.get::<crate::core::item_network::Corpse>(e)
                && corpse.owner_serial == Some(owner_serial)
                && best.is_none_or(|(_, t)| corpse.created_at > t)
            {
                best = Some((e, corpse.created_at));
            }
        }
    }
    best.map(|(e, _)| e)
}

/// 建立 `0x11` Status Bar Info 封包：
/// - `for_self == true`（玩家本人面板）：完整 KR/SA 擴充封包（`flag = 0x06`, 121 bytes），含武器傷害、五系抗性／上限與完整戰鬥／法術加成。
/// - `for_self == false`（怪物／NPC／其他玩家血條）：精簡血條封包（`flag = 0x00`, 43 bytes），對齊 ClassicUO 拉出血條協議。
pub(crate) fn build_status_bar_packet(
    world: &World,
    entity: Entity,
    serial: u32,
    for_self: bool,
) -> Option<crate::network::packets::server::StatusBarInfoPacket> {
    use crate::network::packets::server::{StatusBarFlag, StatusBarInfoPacket};

    let is_dead = is_entity_dead(world, entity);

    if let Some(player) = world.get::<Player>(entity) {
        let stats = world.get::<CombatStats>(entity);
        let hp = if is_dead {
            0
        } else {
            stats.map_or(player.hit_points, |s| s.hit_points)
        };
        let max_hp = stats
            .map_or(player.max_hit_points, |s| s.max_hit_points)
            .max(1);
        if !for_self {
            return Some(StatusBarInfoPacket::compact_health_bar(
                serial,
                player.character_name.clone(),
                hp,
                max_hp,
            ));
        }

        let inv = world.get::<Inventory>(entity);
        let app = world.get::<CharacterAppearance>(entity);
        let strength = stats.map_or(player.strength, |s| s.strength);
        let fallback_max_weight = calculate_max_weight(strength);
        let metrics = compute_entity_status_combat_metrics(world, entity);
        let gold = count_player_backpack_gold(world, entity);

        return Some(StatusBarInfoPacket {
            serial,
            name: player.character_name.clone(),
            hp: hp.min(max_hp),
            max_hp,
            allow_name_change: false,
            flag: StatusBarFlag::KrSa,
            female: app.is_some_and(|a| a.female),
            strength,
            dexterity: stats.map_or(player.dexterity, |s| s.dexterity),
            intelligence: stats.map_or(player.intelligence, |s| s.intelligence),
            stamina: stats.map_or(player.stamina, |s| s.stamina),
            max_stamina: stats.map_or(player.max_stamina, |s| s.max_stamina),
            mana: stats.map_or(player.mana, |s| s.mana),
            max_mana: stats.map_or(player.max_mana, |s| s.max_mana),
            gold,
            physical_resist: metrics.physical_resist,
            weight: inv.map_or(player.current_weight, |i| i.current_weight),
            max_weight: inv.map_or(fallback_max_weight, |i| i.max_weight),
            race: app.map_or(0, |a| a.race),
            stat_cap: player.stat_cap.max(1),
            followers: 0,
            max_followers: 5,
            fire_resist: metrics.fire_resist,
            cold_resist: metrics.cold_resist,
            poison_resist: metrics.poison_resist,
            energy_resist: metrics.energy_resist,
            luck: metrics.luck,
            damage_min: metrics.damage_min,
            damage_max: metrics.damage_max,
            tithing_points: player.tithing_points(),
            max_physical_resist: metrics.max_physical_resist,
            max_fire_resist: metrics.max_fire_resist,
            max_cold_resist: metrics.max_cold_resist,
            max_poison_resist: metrics.max_poison_resist,
            max_energy_resist: metrics.max_energy_resist,
            defense_chance_increase: metrics.defense_chance_increase,
            max_defense_chance_increase: metrics.max_defense_chance_increase,
            hit_chance_increase: metrics.hit_chance_increase,
            swing_speed_increase: metrics.swing_speed_increase,
            damage_increase: metrics.damage_increase,
            lower_reagent_cost: metrics.lower_reagent_cost,
            spell_damage_increase: metrics.spell_damage_increase,
            faster_cast_recovery: metrics.faster_cast_recovery,
            faster_casting: metrics.faster_casting,
            lower_mana_cost: metrics.lower_mana_cost,
        });
    }

    if world.get::<Mobile>(entity).is_none() && world.get::<CombatStats>(entity).is_none() {
        if let Some(corpse) = world.get::<crate::core::item_network::Corpse>(entity) {
            return Some(StatusBarInfoPacket::compact_health_bar(
                serial,
                corpse.monster_type.clone(),
                0,
                1,
            ));
        }
        return None;
    }
    let stats = world.get::<CombatStats>(entity);
    let max_hp = stats.map_or(100, |s| s.max_hit_points.max(1));
    let hp = if is_dead {
        0
    } else {
        stats.map_or(max_hp, |s| s.hit_points.min(max_hp))
    };
    Some(StatusBarInfoPacket::compact_health_bar(
        serial,
        resolve_mobile_protocol_name(world, entity),
        hp,
        max_hp,
    ))
}

/// 主動重新計算並向玩家本人下發完整 `0x11` 狀態面板（穿脫裝備、進入戰鬥等時機呼叫）
///
/// 僅在面板欄位（金幣／負重／屬性／抗性／戰鬥詞綴等，不含生命／耐力／魔力）與
/// [`LastSentStatusPanel`] 完全一致時略過，避免 ClassicUO 因重複整包 `0x11` 重建狀態 Gump。
pub fn send_player_status_bar_refresh(
    world: &mut World,
    session_id: SessionId,
    player_entity: Entity,
    player_serial: u32,
) {
    let Some(pkt) = build_status_bar_packet(world, player_entity, player_serial, true) else {
        return;
    };
    let fingerprint = status_panel_fingerprint(&pkt);
    let unchanged = world
        .get::<LastSentStatusPanel>(player_entity)
        .is_some_and(|last| last.fingerprint == fingerprint);
    if unchanged {
        return;
    }
    if let Ok(mut entity_mut) = world.get_entity_mut(player_entity) {
        entity_mut.insert(LastSentStatusPanel {
            fingerprint: fingerprint.clone(),
        });
    }
    send_raw_packet_to_session(world, session_id, pkt.encode());
}

#[allow(dead_code)]
pub(crate) fn build_status_info_packet(
    world: &World,
    entity: Entity,
    serial: u32,
) -> Option<UoPacket> {
    if let Some(player) = world.get::<Player>(entity) {
        let stats = world.get::<CombatStats>(entity);
        let inv = world.get::<Inventory>(entity);
        let app = world.get::<CharacterAppearance>(entity);
        let strength = stats.map_or(player.strength, |s| s.strength);
        let fallback_max_weight = calculate_max_weight(strength);
        return Some(UoPacket::StatusInfo {
            serial,
            name: player.character_name.clone(),
            hp: stats.map_or(player.hit_points, |s| s.hit_points),
            max_hp: stats.map_or(player.max_hit_points, |s| s.max_hit_points),
            female: app.is_some_and(|a| a.female),
            stamina: stats.map_or(player.stamina, |s| s.stamina),
            max_stamina: stats.map_or(player.max_stamina, |s| s.max_stamina),
            mana: stats.map_or(player.mana, |s| s.mana),
            max_mana: stats.map_or(player.max_mana, |s| s.max_mana),
            strength,
            dexterity: stats.map_or(player.dexterity, |s| s.dexterity),
            intelligence: stats.map_or(player.intelligence, |s| s.intelligence),
            weight: inv.map_or(player.current_weight, |i| i.current_weight),
            max_weight: inv.map_or(fallback_max_weight, |i| i.max_weight),
            race: app.map_or(0, |a| a.race),
            tithing_points: player.tithing_points(),
        });
    }
    let _mobile = world.get::<Mobile>(entity)?;
    let stats = world.get::<CombatStats>(entity);
    let app = world.get::<UoAppearance>(entity);
    let strength = stats.map_or(50, |s| s.strength);
    let max_hp = stats.map_or(100, |s| s.max_hit_points.max(1));
    let hp = stats.map_or(max_hp, |s| s.hit_points.min(max_hp));
    let max_stamina = stats.map_or(100, |s| s.max_stamina);
    let stamina = stats.map_or(max_stamina, |s| s.stamina);
    let max_mana = stats.map_or(50, |s| s.max_mana);
    let mana = stats.map_or(max_mana, |s| s.mana);
    Some(UoPacket::StatusInfo {
        serial,
        name: resolve_mobile_protocol_name(world, entity),
        hp,
        max_hp,
        female: app.is_some_and(|a| a.body_type == 401),
        stamina,
        max_stamina,
        mana,
        max_mana,
        strength,
        dexterity: stats.map_or(50, |s| s.dexterity),
        intelligence: stats.map_or(50, |s| s.intelligence),
        weight: 0,
        max_weight: calculate_max_weight(strength),
        race: 0,
        tithing_points: 0,
    })
}

fn build_info_gump(
    serial: u32,
    gump_id: u32,
    x: u32,
    y: u32,
    title: &str,
    body: String,
) -> UoPacket {
    UoPacket::GenericGump {
        serial,
        gump_id,
        x,
        y,
        layout: "{ page 0 }{ resizepic 0 0 9200 380 260 }{ htmlgump 20 18 340 28 0 0 0 }{ htmlgump 20 52 340 160 1 1 1 }{ button 160 222 247 248 1 0 0 }".to_string(),
        text_lines: vec![format!("<CENTER>{title}</CENTER>"), body],
    }
}

/// 處理 `0x34` GetPlayerStatus：依 `request_type` 回傳 `0x11` StatusInfo 或 `0x3A` SendSkills
fn handle_player_status_query_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    request_type: u8,
    target_serial: u32,
) {
    let Some(requester) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的狀態／技能查詢: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    match request_type {
        STATUS_REQUEST_BASIC => {
            let is_self = target_serial == player_serial;
            let target_entity = if is_self {
                Some(requester)
            } else {
                let is_teammate = world
                    .get_resource::<party::PartyRegistry>()
                    .and_then(|reg| reg.members_of(player_serial))
                    .is_some_and(|members| members.contains(&target_serial));
                let candidate = world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|m| m.get_entity(target_serial))
                    .filter(|&e| {
                        world.get::<Player>(e).is_some()
                            || world.get::<Mobile>(e).is_some()
                            || world.get::<CombatStats>(e).is_some()
                            || world
                                .get::<crate::core::item_network::Corpse>(e)
                                .is_some()
                    })
                    .or_else(|| find_corpse_entity_by_owner_serial(world, target_serial));
                candidate.filter(|&target| {
                    if is_teammate {
                        return true;
                    }
                    match (
                        world.get::<Transform>(requester),
                        world.get::<Transform>(target),
                    ) {
                        (Some(rt), Some(tt)) => {
                            rt.map_id == tt.map_id
                                && is_within_aoi(
                                    rt.position.x.round() as i32,
                                    rt.position.y.round() as i32,
                                    tt.position.x.round() as i32,
                                    tt.position.y.round() as i32,
                                    DEFAULT_AOI_VIEW_RADIUS,
                                )
                        }
                        _ => false,
                    }
                })
            };

            if let Some(entity) = target_entity
                && let Some(pkt) = build_status_bar_packet(world, entity, target_serial, is_self)
            {
                let hp = pkt.hp;
                let max_hp = pkt.max_hp;
                send_raw_packet_to_session(world, session_id, pkt.encode());
                if !is_self {
                    // 拉出目標血條時同步補發 0xA1 UpdateHealth，確保客戶端血條即時顯示正確比例
                    send_packet_to_session(
                        world,
                        session_id,
                        UoPacket::UpdateHealth {
                            serial: target_serial,
                            max_hp,
                            hp,
                        },
                    );
                }
            }
        }
        STATUS_REQUEST_SKILLS => {
            if target_serial != player_serial {
                debug!(
                    "🔇 略過非本人技能查詢: requester=0x{:08X}, target=0x{:08X}",
                    player_serial, target_serial
                );
                return;
            }

            let mut skills: Vec<SkillEntryInfo> = ALL_SKILL_IDS
                .iter()
                .map(|&skill_id| SkillEntryInfo {
                    skill_id: skill_id_to_u16(skill_id),
                    value: 0,
                    base_value: 0,
                    lock: 0,
                    cap: 1000,
                })
                .collect();

            if let Some(player) = world.get::<Player>(requester) {
                for &(id, val) in &player.skills {
                    if let Some(entry) = skills.get_mut(usize::from(id)) {
                        entry.value = val;
                        entry.base_value = val;
                    }
                }
            }

            if let Some(skill_set) = world.get::<SkillSet>(requester) {
                for skill in skill_set.skills.values() {
                    let id = skill_id_to_u16(skill.id);
                    if let Some(entry) = skills.get_mut(usize::from(id)) {
                        let scaled = (skill.value.clamp(0.0, 6553.5) * 10.0).round() as u16;
                        let cap_scaled = (skill.cap.clamp(0.0, 6553.5) * 10.0).round() as u16;
                        entry.value = scaled;
                        entry.base_value = scaled;
                        entry.cap = cap_scaled;
                        entry.lock = match skill.lock_state {
                            SkillLockState::Up => 0,
                            SkillLockState::Down => 1,
                            SkillLockState::Locked => 2,
                        };
                    }
                }
            }

            send_packet_to_session(world, session_id, UoPacket::SendSkills { skills });
        }
        other => {
            debug!(
                "🔇 忽略未支援的 0x34 StatusRequest type=0x{:02X} (target=0x{:08X})",
                other, target_serial
            );
        }
    }
}

/// 處理 `0x98` MobileNameRequest：回傳同地圖 AOI 內玩家或 NPC 名稱 (`0x98` MobileNameResponse)
fn handle_player_name_query_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    target_serial: u32,
) {
    let Some(requester) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的名稱查詢 (0x98): {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    let Some(target) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(target_serial))
    else {
        debug!("🔇 0x98 名稱查詢目標不存在: 0x{:08X}", target_serial);
        return;
    };
    if world.get::<Player>(target).is_none() && world.get::<Mobile>(target).is_none() {
        return;
    }
    let in_view = if target == requester {
        true
    } else {
        match (
            world.get::<Transform>(requester),
            world.get::<Transform>(target),
        ) {
            (Some(rt), Some(tt)) => {
                rt.map_id == tt.map_id
                    && is_within_aoi(
                        rt.position.x.round() as i32,
                        rt.position.y.round() as i32,
                        tt.position.x.round() as i32,
                        tt.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
            }
            _ => false,
        }
    };
    if !in_view {
        return;
    }
    let name = resolve_mobile_protocol_name(world, target);
    send_packet_to_session(
        world,
        session_id,
        UoPacket::MobileNameResponse {
            serial: target_serial,
            name,
        },
    );
}

fn is_entity_visible_to_player(world: &World, requester: Entity, target: Entity) -> bool {
    if target == requester {
        return true;
    }
    if world.get::<Player>(target).is_some() || world.get::<Mobile>(target).is_some() {
        return match (
            world.get::<Transform>(requester),
            world.get::<Transform>(target),
        ) {
            (Some(rt), Some(tt)) => {
                rt.map_id == tt.map_id
                    && is_within_aoi(
                        rt.position.x.round() as i32,
                        rt.position.y.round() as i32,
                        tt.position.x.round() as i32,
                        tt.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
            }
            _ => false,
        };
    }
    if let Some(loc) = world.get::<ItemLocation>(target) {
        return match *loc {
            ItemLocation::Ground => match (
                world.get::<Transform>(requester),
                world.get::<Transform>(target),
            ) {
                (Some(rt), Some(tt)) => {
                    rt.map_id == tt.map_id
                        && is_within_aoi(
                            rt.position.x.round() as i32,
                            rt.position.y.round() as i32,
                            tt.position.x.round() as i32,
                            tt.position.y.round() as i32,
                            DEFAULT_AOI_VIEW_RADIUS,
                        )
                }
                _ => false,
            },
            ItemLocation::Backpack { owner }
            | ItemLocation::BankBox { owner }
            | ItemLocation::Carried { by: owner }
            | ItemLocation::TradeContainer { owner, .. } => owner == requester,
            ItemLocation::Equipped { owner, .. } => {
                owner == requester || is_entity_visible_to_player(world, requester, owner)
            }
            ItemLocation::Corpse { corpse } => {
                match (
                    world.get::<Transform>(requester),
                    world.get::<Transform>(corpse),
                ) {
                    (Some(rt), Some(tt)) => {
                        rt.map_id == tt.map_id
                            && is_within_aoi(
                                rt.position.x.round() as i32,
                                rt.position.y.round() as i32,
                                tt.position.x.round() as i32,
                                tt.position.y.round() as i32,
                                DEFAULT_AOI_VIEW_RADIUS,
                            )
                    }
                    _ => false,
                }
            }
        };
    }
    false
}

/// 判定物品是否屬於「書本類」（七大職業法術書或一般文字書 `0x0FEF`–`0x0FF3`）。
///
/// ClassicUO 收到書本序列號的 `0xD6` MegaCliloc 後會執行
/// `UIManager.GetGump<SpellbookGump>(serial)?.RequestUpdateContents()`，
/// 進而 `UpdateContents()` → `CreateBook()` → `SetActivePage(1)`，把玩家已翻到的頁碼
/// 強制重置回第 1 頁；滑鼠離開書本 Gump 懸停世界中的書本時就會觸發，造成「翻頁偶爾可、
/// 移開滑鼠即失效」。因此書本一律不下發 `0xDC`／`0xD6` OPL，名稱仍由 `0x09` 的
/// `0xAE` 標籤（`MessageUnicode`）提供。
fn is_book_item_entity(world: &World, entity: Entity) -> bool {
    if world.get::<SpellbookComponent>(entity).is_some() {
        return true;
    }
    let Some(item) = world.get::<Item>(entity) else {
        return false;
    };
    SpellbookType::from_item_id(item.item_id).is_some() || matches!(item.item_id, 0x0FEF..=0x0FF3)
}

/// 統一解析物品 OPL / 單擊顯示名稱（與 `0x74` 共用 `vendor_item_display_name_for_entity`，無名時回退 `"Item"`）。
fn resolve_item_opl_name(world: &World, target: Entity, item_id: u16) -> String {
    let resolved =
        crate::core::item_network::vendor_item_display_name_for_entity(world, target, item_id);
    if resolved.is_empty() {
        "Item".to_string()
    } else {
        sanitize_opl_label(&resolved, "Item")
    }
}

/// 處理 `0x09` SingleClick：回傳生物／物品顯示標籤（`0xAE` Label）、`0x98` 名稱與 `0xDC` OPL 雜湊。
fn handle_player_single_click_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    target_serial: u32,
) {
    let Some(requester) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的單擊查詢 (0x09): {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    let Some(target) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(target_serial))
    else {
        debug!("🔇 0x09 單擊查詢目標不存在: 0x{:08X}", target_serial);
        return;
    };
    if !is_entity_visible_to_player(world, requester, target) {
        return;
    }

    if world.get::<Player>(target).is_some() || world.get::<Mobile>(target).is_some() {
        let name = resolve_mobile_protocol_name(world, target);
        let appearance = world
            .get::<UoAppearance>(target)
            .copied()
            .unwrap_or_default();
        let (body_type, _) = effective_appearance(world, target, &appearance);
        let hue = notoriety_label_hue(appearance.notoriety);

        send_packet_to_session(
            world,
            session_id,
            UoPacket::MessageUnicode {
                serial: target_serial,
                body_type,
                speech_type: 0x06,
                hue,
                font: 3,
                language: "ENU".to_string(),
                name: name.clone(),
                text: name.clone(),
            },
        );
        send_packet_to_session(
            world,
            session_id,
            UoPacket::MobileNameResponse {
                serial: target_serial,
                name: name.clone(),
            },
        );
        send_packet_to_session(
            world,
            session_id,
            mobile_opl_info_packet(target_serial, &name),
        );
        return;
    }

    if let Some(item) = world.get::<Item>(target) {
        let item_name = resolve_item_opl_name(world, target, item.item_id);
        let item_id = item.item_id;
        let is_book = is_book_item_entity(world, target);
        // 書本不送 0xDC，避免客戶端向伺服器索取 0xD6 後重置書本 Gump 頁碼。
        let opl_hash = if is_book {
            None
        } else {
            Some(build_item_opl_packet_for_entity(world, target, target_serial, item).0)
        };
        send_packet_to_session(
            world,
            session_id,
            UoPacket::MessageUnicode {
                serial: target_serial,
                body_type: item_id,
                speech_type: 0x06,
                hue: 0x03B2,
                font: 3,
                language: "ENU".to_string(),
                name: item_name.clone(),
                text: item_name,
            },
        );
        if let Some(hash) = opl_hash {
            send_packet_to_session(
                world,
                session_id,
                UoPacket::OplInfo {
                    serial: target_serial,
                    hash,
                },
            );
        }
    }
}

/// 處理 `0xD6` MegaClilocRequest：批次對視野內生物與物品回傳 `0xD6` MegaClilocResponse。
fn handle_player_mega_cliloc_query_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    target_serials: &[u32],
) {
    let Some(requester) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的 MegaCliloc 查詢 (0xD6): {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    const MAX_MEGA_CLILOC_BATCH: usize = 64;
    let equipped_entities: HashSet<Entity> = world
        .query::<&crate::core::ecs::systems::inventory::Equipment>()
        .iter(world)
        .flat_map(|eq| eq.slots.values().copied())
        .collect();
    for &target_serial in target_serials.iter().take(MAX_MEGA_CLILOC_BATCH) {
        let Some(target) = world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_entity(target_serial))
        else {
            continue;
        };
        if !is_entity_visible_to_player(world, requester, target) {
            continue;
        }
        if world.get::<Player>(target).is_some() || world.get::<Mobile>(target).is_some() {
            let name = resolve_mobile_protocol_name(world, target);
            let (_, pkt) = build_mobile_opl_packet(target_serial, &name);
            send_packet_to_session(world, session_id, pkt);
        } else if is_book_item_entity(world, target) {
            // 書本不回 0xD6：ClassicUO 收到後會重建書本 Gump 並把頁碼重置回第 1 頁。
            continue;
        } else if let Some(item) = world.get::<Item>(target) {
            let (_, pkt) = build_item_opl_packet_for_entity_with_equipped(
                world,
                target,
                target_serial,
                item,
                Some(&equipped_entities),
            );
            send_packet_to_session(world, session_id, pkt);
        }
    }
}

/// 處理 `0x3A` 技能鎖定變更：更新 `SkillSet` 並即時回寫 `0x3A` 單項更新確認
fn handle_player_skill_lock_update_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    kind: SkillLockUpdateKind,
    skill_id: u16,
    lock: u8,
) {
    // 只有入站改鎖需要套用；出站形狀不應由世界路徑進來
    if kind != SkillLockUpdateKind::LockChange {
        debug!(
            "🔇 略過非入站的 0x3A 技能封包: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    }

    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的技能鎖定變更: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    let lock_state = match lock {
        0 => SkillLockState::Up,
        1 => SkillLockState::Down,
        2 => SkillLockState::Locked,
        other => {
            warn!("⚠️ 丟棄無效技能鎖定狀態 {}（skill id={}）", other, skill_id);
            return;
        }
    };

    // 存取 SkillSet 與套用變更，再於鎖定歸還後回寫確認封包（避免跨 .await 持鎖）
    let response = {
        let Some(mut skill_set) = world.get_mut::<SkillSet>(player_entity) else {
            warn!("⚠️ 玩家 {} 缺少 SkillSet，忽略技能鎖定變更", session_id);
            return;
        };
        let Some(skill) = skill_set.get_skill_mut(SkillId::from(skill_id)) else {
            warn!("⚠️ 找不到技能 id={}，忽略鎖定變更", skill_id);
            return;
        };
        skill.lock_state = lock_state;
        let value = (skill.value.clamp(0.0, 6553.5) * 10.0).round() as u16;
        let cap = (skill.cap.clamp(0.0, 6553.5) * 10.0).round() as u16;
        UoPacket::SkillLockUpdate {
            kind: SkillLockUpdateKind::SingleUpdate,
            skill_id,
            lock,
            value,
            base_value: value,
            cap,
        }
    };

    send_packet_to_session(world, session_id, response);
}

/// 解析 `0x12` 主動技能／法術請求：驗證會話、序列號與死亡／麻痺／凍結權限，合格者
/// 放入 [`SkillDispatchQueue`] 併發佈；畸形與無權限者記錄日誌並安全丟棄，不 Panic。
fn dispatch_skill_request_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    kind: SkillDispatchKind,
) {
    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的主動技能／施法請求: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    // 安全權限檢查：死亡、麻痺、凍結皆禁止施法與使用主動技能
    if let Some(reason) = action_denial_reason(world, player_entity) {
        warn!(
            "⚠️ 禁止主動技能／施法（{}）: {} serial=0x{:08X} kind={:?}",
            reason, session_id, player_serial, kind
        );
        send_sys_message(world, session_id, reason);
        return;
    }

    // HP-09：自助回城倒數期間施法即中斷倒數，避免同時完成傳送與法術結算。
    if matches!(kind, SkillDispatchKind::CastSpell { .. })
        && world
            .get::<crate::core::ecs::systems::return_to_town::ReturnToTownPending>(player_entity)
            .is_some()
    {
        crate::core::ecs::systems::return_to_town::interrupt_return_to_town(
            world,
            player_entity,
            crate::core::ecs::systems::return_to_town::ReturnToTownInterruptReason::Casting,
        );
        return;
    }

    // 協議級範圍保護（呼叫端已初步檢查，這裡再防禦性驗證一次）
    match kind {
        SkillDispatchKind::UseSkill { skill_id } if skill_id >= UO_STANDARD_SKILL_COUNT as u16 => {
            warn!(
                "⚠️ 丟棄超出範圍的技能 ID {}(可用 0..={})，會話 {}",
                skill_id, UO_STANDARD_SKILL_COUNT as u16, session_id
            );
            return;
        }
        SkillDispatchKind::CastSpell { spell_id } if spell_id == 0 || spell_id > MAX_SPELL_ID => {
            warn!(
                "⚠️ 丟棄超出範圍的法術 ID {}(範圍 1..={})，會話 {}",
                spell_id, MAX_SPELL_ID, session_id
            );
            return;
        }
        _ => {}
    }

    world.init_resource::<SkillDispatchQueue>();
    let accepted = world
        .get_resource_mut::<SkillDispatchQueue>()
        .is_some_and(|mut queue| {
            queue.push(SkillDispatchRequest {
                entity: player_entity,
                player_serial,
                kind,
            })
        });
    if !accepted {
        warn!(
            "⚠️ 主動技能／法術派發佇列已滿（容量 {}），丟棄請求：會話 {} kind={:?}",
            DEFAULT_SKILL_DISPATCH_CAPACITY, session_id, kind
        );
    } else {
        debug!(
            "📥 主動技能／法術請求已入佇列：會話 {} serial=0x{:08X} kind={:?}",
            session_id, player_serial, kind
        );
    }
}

/// 取回持有該會話的玩家序列號（用於防偽比對）；找不到則回傳 `0`（不與任何正數序列號衝突）。
fn session_player_serial(world: &World, session_id: SessionId) -> u32 {
    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|b| b.session_entry(session_id))
        .and_then(|e| e.player_serial)
        .unwrap_or(0)
}

/// 驗證並消耗待處理 Gump 會話，成功則排入 Rhai 回呼佇列；偽造或過期者一律安全忽略。
fn handle_player_gump_response_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    serial: u32,
    gump_id: u32,
    button_id: u32,
    switches: &[u32],
    text_entries: &[GumpTextEntry],
) {
    let effective_player_serial = if player_serial != 0 {
        player_serial
    } else {
        session_player_serial(world, session_id)
    };
    // 打鐵共用製作選單 Gump 回應閉環
    if gump_id == crate::core::ecs::systems::blacksmithy::BLACKSMITHY_GUMP_ID {
        debug!(
            "🔨 攔截打鐵 Craft Gump 回應：{} gump_id=0x{:08X} button_id=0x{:08X}",
            session_id, gump_id, button_id
        );
        let player = resolve_in_world_player(world, session_id, effective_player_serial);
        if let Some(player_entity) = player {
            if let Err(err) =
                crate::core::ecs::systems::blacksmithy::handle_blacksmithy_gump_response(
                    world,
                    player_entity,
                    button_id,
                )
            {
                debug!(
                    "🔨 打鐵回應未執行製作：{} serial=0x{:08X} error={:?}",
                    session_id, serial, err
                );
            }
        } else {
            warn!(
                "⚠️ 打鐵回應找不到本玩家實體：{} serial=0x{:08X}",
                session_id, effective_player_serial
            );
        }
        return;
    }
    if gump_id == crate::core::ecs::systems::carpentry::CARPENTRY_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) = crate::core::ecs::systems::carpentry::handle_carpentry_gump_response(
                world,
                player_entity,
                button_id,
            )
        {
            debug!(
                "🪚 木工回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    if gump_id == crate::core::ecs::systems::tailoring::TAILORING_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) = crate::core::ecs::systems::tailoring::handle_tailoring_gump_response(
                world,
                player_entity,
                button_id,
            )
        {
            debug!(
                "🧵 裁縫回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    if gump_id == crate::core::ecs::systems::alchemy::ALCHEMY_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) = crate::core::ecs::systems::alchemy::handle_alchemy_gump_response(
                world,
                player_entity,
                button_id,
            )
        {
            debug!(
                "⚗️ 煉金回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    if gump_id == crate::core::ecs::systems::cooking::COOKING_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) = crate::core::ecs::systems::cooking::handle_cooking_gump_response(
                world,
                player_entity,
                button_id,
            )
        {
            debug!(
                "🍳 烹飪回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    if gump_id == crate::core::ecs::systems::stone_glass::MASONRY_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) =
                crate::core::ecs::systems::stone_glass::handle_masonry_gump_response(
                    world,
                    player_entity,
                    button_id,
                )
        {
            debug!(
                "🪨 石工回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    if gump_id == crate::core::ecs::systems::stone_glass::GLASSBLOWING_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) =
                crate::core::ecs::systems::stone_glass::handle_glassblowing_gump_response(
                    world,
                    player_entity,
                    button_id,
                )
        {
            debug!(
                "🫧 玻璃工回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    if gump_id == crate::core::item_network::inscription::INSCRIPTION_GUMP_ID {
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
            && let Err(err) =
                crate::core::item_network::inscription::handle_inscription_gump_response(
                    world,
                    player_entity,
                    button_id,
                )
        {
            debug!(
                "📜 抄寫回應未執行製作：{} serial=0x{:08X} error={:?}",
                session_id, serial, err
            );
        }
        return;
    }
    // 月門選單 Gump 回應閉環：由 world_objects 處理跨圖傳送，取消後續 PendingInteractions 流程
    if gump_id == MOONGATE_GUMP_ID {
        debug!(
            "🪟 攔截月門 Gump 回應：{} gump_id=0x{:08X} button_id=0x{:08X}",
            session_id, gump_id, button_id
        );
        let player = resolve_in_world_player(world, session_id, effective_player_serial);
        if let Some(player_entity) = player {
            if let Err(e) = handle_moongate_gump_response(world, player_entity, serial, button_id) {
                warn!(
                    "⚠️ 月門傳送失敗：{} serial=0x{:08X} error={:?}",
                    session_id, serial, e
                );
            }
        } else {
            warn!(
                "⚠️ 月門回應找不到本玩家實體：{} serial=0x{:08X}",
                session_id, effective_player_serial
            );
        }
        return;
    }
    // 復活確認 Gump 回應閉環：由 resurrection 系統驗證距離並恢復生者狀態
    if gump_id == crate::core::ecs::systems::resurrection::RESURRECTION_GUMP_ID {
        debug!(
            "🕊️ 攔截復活確認 Gump 回應：{} gump_id=0x{:08X} button_id=0x{:08X}",
            session_id, gump_id, button_id
        );
        let player = resolve_in_world_player(world, session_id, effective_player_serial);
        if let Some(player_entity) = player {
            if let Err(e) =
                crate::core::ecs::systems::resurrection::handle_resurrection_gump_response(
                    world,
                    player_entity,
                    serial,
                    button_id,
                )
            {
                warn!(
                    "⚠️ 復活回應處理失敗：{} serial=0x{:08X} error={:?}",
                    session_id, serial, e
                );
            }
        } else {
            warn!(
                "⚠️ 復活回應找不到本玩家實體：{} serial=0x{:08X}",
                session_id, effective_player_serial
            );
        }
        return;
    }
    // ClassicUO 紙娃娃美德圖標（`0xB1 gump_id = 0x01CD`）請求開啟美德面板
    if gump_id == crate::core::ecs::systems::virtues::CLASSICUO_VIRTUE_REQUEST_GUMP_ID {
        handle_open_virtue_gump_in_world(world, session_id, effective_player_serial);
        return;
    }
    // 八大美德介面 Gump 回應閉環（T-03-38：防偽驗證、檢核與主動效果分派）
    if gump_id == GUMP_ID_VIRTUE {
        debug!(
            "🕊️ 攔截 Virtue Gump 回應：{} gump_id=0x{:08X} button_id=0x{:08X}",
            session_id, gump_id, button_id
        );
        if let Some(player_entity) =
            resolve_in_world_player(world, session_id, effective_player_serial)
        {
            let outcome = crate::core::ecs::systems::virtues::dispatch_virtue_gump_response(
                world,
                session_id,
                player_entity,
                effective_player_serial,
                button_id,
            );
            debug!(
                "🕊️ Virtue Gump 回應處理結果：{} serial=0x{:08X} outcome={:?}",
                session_id, effective_player_serial, outcome
            );
        } else {
            warn!(
                "⚠️ Virtue Gump 回應找不到本玩家實體或會話不符：{} serial=0x{:08X}",
                session_id, effective_player_serial
            );
        }
        return;
    }
    // Help 五分頁 Gump 回應閉環：分頁切換、送出求助單、自助回城與玩家功能入口
    if gump_id == GUMP_ID_HELP {
        handle_help_gump_response_in_world(
            world,
            session_id,
            effective_player_serial,
            button_id,
            text_entries,
        );
        return;
    }
    // 公會管理／邀請 Gump 回應閉環（T-03-43-C：驗證 serial、按鈕範圍與開啟選單快照）
    if guild::matches_guild_gump(world, gump_id)
        && guild::handle_guild_gump_response_in_world(
            world,
            session_id,
            effective_player_serial,
            serial,
            gump_id,
            button_id,
            text_entries,
        )
    {
        return;
    }
    // 任務介面 Quest Gump 回應閉環（T-04-10：接取／放棄任務與防偽驗證）
    if crate::core::ecs::systems::quest_gump::handle_quest_gump_response_in_world(
        world,
        session_id,
        effective_player_serial,
        serial,
        gump_id,
        button_id,
    ) {
        return;
    }
    let now = Instant::now();
    world
        .get_resource_mut::<PendingInteractions>()
        .map(|mut pending| pending.prune_expired(now));
    let Some(pending) = world
        .get_resource_mut::<PendingInteractions>()
        .and_then(|mut pending| {
            pending.take_gump(session_id.0, effective_player_serial, gump_id, now)
        })
    else {
        warn!(
            "⚠️ 忽略偽造、過期或不存在的 Gump 回應：{} gump_id=0x{:08X} serial=0x{:08X} button_id=0x{:08X}",
            session_id, gump_id, serial, button_id
        );
        return;
    };
    let switches_arg: Vec<String> = switches.iter().map(|v| v.to_string()).collect();
    let text_arg: Vec<String> = text_entries
        .iter()
        .map(|e| format!("{}:{}", e.text_id, e.text))
        .collect();
    let mut args: Vec<String> = vec![
        effective_player_serial.to_string(),
        gump_id.to_string(),
        button_id.to_string(),
        switches_arg.join(","),
        text_arg.join("|"),
    ];
    if pending.callback_args.iter().any(|a| !a.is_empty()) {
        args.extend(pending.callback_args.clone());
    }
    if let Some(name) = pending.callback {
        let callback_name = name.clone();
        world
            .get_resource_mut::<PendingInteractions>()
            .map(|mut pending| pending.push_callback(ScriptCallbackInvocation { name, args }));
        info!(
            "✅ 驗證通過 Gump 回應：{} gump_id=0x{:08X} button_id=0x{:08X} 喚醒回呼 {}",
            session_id, gump_id, button_id, callback_name
        );
    } else {
        debug!(
            "🪟 Gump 回應已驗證但未綁定回呼：{} gump_id=0x{:08X} button_id=0x{:08X}",
            session_id, gump_id, button_id
        );
    }
}

/// 驗證並消耗待處理 Target 會話，成功則排入 Rhai 回呼佇列；偽造或過期者一律安全忽略。
fn handle_player_target_response_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    cursor_target: u8,
    cursor_id: u32,
    cursor_flags: u8,
    target_serial: u32,
    x: u16,
    y: u16,
    z: i16,
    graphic: u16,
) {
    let effective_player_serial = if player_serial != 0 {
        player_serial
    } else {
        session_player_serial(world, session_id)
    };
    if crate::core::target_cursor::dispatch_target_response_in_world(
        world,
        session_id,
        effective_player_serial,
        crate::core::target_cursor::RawTargetResponse {
            cursor_target,
            cursor_id,
            cursor_flags,
            target_serial,
            x,
            y,
            z,
            graphic,
        },
    ) {
        return;
    }
    let now = Instant::now();
    world
        .get_resource_mut::<PendingInteractions>()
        .map(|mut pending| pending.prune_expired(now));
    let Some(pending) = world
        .get_resource_mut::<PendingInteractions>()
        .and_then(|mut pending| {
            pending.take_target(
                session_id.0,
                effective_player_serial,
                cursor_id,
                Some(cursor_target),
                now,
            )
        })
    else {
        warn!(
            "⚠️ 忽略偽造、過期或不存在的 Target 回應：{} cursor_id=0x{:08X} target_serial=0x{:08X}",
            session_id, cursor_id, target_serial
        );
        return;
    };
    let mut args: Vec<String> = vec![
        effective_player_serial.to_string(),
        cursor_id.to_string(),
        cursor_target.to_string(),
        target_serial.to_string(),
        x.to_string(),
        y.to_string(),
        z.to_string(),
        graphic.to_string(),
    ];
    if pending.callback_args.iter().any(|a| !a.is_empty()) {
        args.extend(pending.callback_args.clone());
    }
    if let Some(name) = pending.callback {
        let callback_name = name.clone();
        world
            .get_resource_mut::<PendingInteractions>()
            .map(|mut pending| pending.push_callback(ScriptCallbackInvocation { name, args }));
        info!(
            "✅ 驗證通過 Target 回應：{} cursor_id=0x{:08X} target_serial=0x{:08X} 喚醒回呼 {}",
            session_id, cursor_id, target_serial, callback_name
        );
    } else {
        debug!(
            "🎯 Target 回應已驗證但未綁定回呼：{} cursor_id=0x{:08X} target_serial=0x{:08X}",
            session_id, cursor_id, target_serial
        );
    }
}

/// 處理 `0x72` WarMode：更新戰鬥模式旗標／狀態並回傳 `0x72`
fn handle_player_set_war_mode_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    war: bool,
) {
    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的戰鬥模式切換: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    if let Some(mut player) = world.get_mut::<Player>(player_entity) {
        player.in_combat = war;
    }
    if let Some(mut appearance) = world.get_mut::<UoAppearance>(player_entity) {
        if war {
            appearance.status_flags |= MOBILE_FLAG_WAR_MODE;
        } else {
            appearance.status_flags &= !MOBILE_FLAG_WAR_MODE;
        }
    }
    if let Some(mut combat_state) = world.get_mut::<CombatState>(player_entity) {
        if war {
            combat_state.in_combat = true;
        } else {
            combat_state.end_combat();
        }
    }
    if !war {
        world.entity_mut(player_entity).remove::<AttackTarget>();
    }

    persist_player_entity_non_blocking(world, player_entity);
    send_packet_to_session(world, session_id, UoPacket::WarMode { war });
    // 切換戰鬥／和平模式時自動刷新 0x11 狀態面板
    send_player_status_bar_refresh(world, session_id, player_entity, player_serial);

    // 向同地圖 AOI 內在線玩家廣播 0x77 UpdateMobile，即時同步 WarMode 旗標（0x40）
    if let Some(transform) = world.get::<Transform>(player_entity).cloned() {
        let appearance = world
            .get::<UoAppearance>(player_entity)
            .copied()
            .unwrap_or_default();
        let (body_type, hue) = effective_appearance(world, player_entity, &appearance);
        let px = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let py = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let pz = transform
            .position
            .z
            .round()
            .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
        let packet = UoPacket::UpdateMobile {
            serial: player_serial,
            body_type,
            x: px,
            y: py,
            z: pz,
            direction: transform.facing,
            hue,
            status_flags: appearance.status_flags,
            notoriety: appearance.notoriety,
        };
        let observer_sids: Vec<SessionId> = world
            .query_filtered::<(&Transform, &SessionLink), With<Player>>()
            .iter(world)
            .filter(|(ot, _)| in_shared_view(&transform, ot))
            .map(|(_, link)| link.session_id)
            .collect();
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
            for sid in observer_sids {
                let _ = bridge.send_event(sid, EcsToNetEvent::SendPacket(packet.clone()));
            }
        }
    }
}

/// 處理 `0xB8` CharProfile：更新或讀取玩家個人簡介並回傳 `0xB8`
fn handle_player_profile_request_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    target_serial: u32,
    update: bool,
    text: String,
) {
    let Some(requester) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的個人簡介請求: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    if update {
        if target_serial != player_serial {
            debug!(
                "🔇 拒絕修改他人個人簡介: requester=0x{:08X}, target=0x{:08X}",
                player_serial, target_serial
            );
            return;
        }
        let clean_text: String = text
            .chars()
            .filter(|&c| c != '\0')
            .take(MAX_PROFILE_CHARS)
            .collect();
        if let Some(mut profile) = world.get_mut::<PlayerProfile>(requester) {
            profile.body = clean_text;
        } else {
            world
                .entity_mut(requester)
                .insert(PlayerProfile { body: clean_text });
        }
        persist_player_entity_non_blocking(world, requester);
        return;
    }

    let target_entity = if target_serial == player_serial {
        Some(requester)
    } else {
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_entity(target_serial))
            .filter(|&e| world.get::<Player>(e).is_some())
    };
    let Some(target_entity) = target_entity else {
        debug!("⚠️ 查無個人簡介目標實體 0x{:08X}", target_serial);
        return;
    };
    let Some(player) = world.get::<Player>(target_entity) else {
        return;
    };
    let name = player.character_name.clone();
    let body = world
        .get::<PlayerProfile>(target_entity)
        .map(|p| p.body.clone())
        .unwrap_or_else(|| PlayerProfile::default().body);

    send_packet_to_session(
        world,
        session_id,
        UoPacket::CharProfileResponse {
            serial: target_serial,
            header: name.clone(),
            footer: format!("ArdorUO - {name}"),
            body,
        },
    );
}

/// 解析 `0xBF 0x001C` CastSpell payload 的法術 ID。
///
/// ClassicUO `Send_CastSpell` 的 payload 為 `u16 類型(=0x0002) + u16 法術索引`（共 4 bytes）；
/// 舊版／測試的精簡格式僅含 2 bytes 法術 ID。若直接取前 2 bytes，會把類型欄位 `2`
/// 誤當法術 ID，導致點擊圖標必定提示「法術書尚未收錄此法術」。
fn parse_cast_spell_payload(payload: &[u8]) -> Option<u16> {
    match payload {
        [0x00, 0x02, hi, lo, ..] => Some(u16::from_be_bytes([*hi, *lo])),
        _ => parse_ability_u16(payload),
    }
}

/// 解析 `0xBF` 戰技類封包的 u16 戰技／架勢 ID（最小 1 byte，缺長度則回傳 `None`）。
fn parse_ability_u16(payload: &[u8]) -> Option<u16> {
    match payload.len() {
        0 => None,
        1 => Some(payload[0] as u16),
        _ => Some(u16::from_be_bytes([payload[0], payload[1]])),
    }
}

/// 解析 `0xD7` 戰技類封包的 u32 戰技 ID（最小 4 byte，缺長度則回傳 `None`）。
fn parse_ability_u32(payload: &[u8]) -> Option<u32> {
    if payload.len() < 4 {
        return None;
    }
    Some(u32::from_be_bytes([
        payload[0], payload[1], payload[2], payload[3],
    ]))
}

/// 解析玩家目前裝備的主武器屬性與圖形編號（優先檢查 `ONE_HANDED`／`TWO_HANDED` 層位）。
fn resolve_equipped_weapon_for_ability(
    world: &World,
    player_entity: Entity,
) -> (Option<WeaponStats>, Option<u16>) {
    use crate::core::item_network::layer;

    if let Some(eq) = world.get::<PlayerEquipment>(player_entity) {
        for target_layer in [layer::ONE_HANDED, layer::TWO_HANDED] {
            if let Some((_, item_entity)) = eq.layers.iter().find(|&&(l, _)| l == target_layer)
                && let Some(weapon) = world.get::<WeaponStats>(*item_entity)
            {
                let item_id = world.get::<Item>(*item_entity).map(|item| item.item_id);
                return (Some(weapon.clone()), item_id);
            }
        }
    }
    (world.get::<WeaponStats>(player_entity).cloned(), None)
}

/// 通知武器卸下或更換，自動清除預備中的武器特殊技並下發清除圖示。
pub fn notify_weapon_changed_in_world(world: &mut World, player_entity: Entity) {
    let cleared = world
        .get_resource_mut::<CombatAbilityManager>()
        .and_then(|mut manager| manager.on_weapon_changed(player_entity));
    if cleared.is_some() {
        flush_ability_clears_in_world(world);
    }
}

/// 套用戰技／架勢啟用請求（含法力／體力檢定），並下發對應的回饋訊息與 `0xBF 0x21` 圖示清除。
fn apply_combat_ability_request_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    player_entity: Entity,
    slot: AbilitySlot,
    requested: Option<u16>,
) {
    world.init_resource::<CombatAbilityManager>();
    world.init_resource::<WeaponAbilityConfig>();

    let now = std::time::Instant::now();
    let is_weapon_ability_request = requested.and_then(weapon_ability_definition).is_some()
        || (requested.is_none()
            && WeaponAbilitySlot::from_ability_slot(slot).is_some()
            && world
                .get_resource::<CombatAbilityManager>()
                .and_then(|mgr| mgr.prepared_weapon_ability(player_entity))
                .is_some());

    let outcome = if is_weapon_ability_request {
        let Some(weapon_slot) = WeaponAbilitySlot::from_ability_slot(slot) else {
            send_sys_message(world, session_id, "You cannot use that ability.");
            return;
        };
        let (equipped_weapon, weapon_item_id) =
            resolve_equipped_weapon_for_ability(world, player_entity);
        let skills_snapshot = world.get::<SkillSet>(player_entity).cloned();
        let config = world
            .get_resource::<WeaponAbilityConfig>()
            .cloned()
            .unwrap_or_default();
        let stats_snapshot = world.get::<CombatStats>(player_entity).cloned();

        stats_snapshot.map(|stats| {
            let ctx = WeaponAbilityContext {
                weapon: equipped_weapon.as_ref(),
                item_id: weapon_item_id,
                skills: skills_snapshot.as_ref(),
            };
            world.resource_scope(
                |_world: &mut World, mut manager: bevy_ecs::prelude::Mut<CombatAbilityManager>| {
                    manager.request_weapon_ability(
                        player_entity,
                        weapon_slot,
                        requested,
                        ctx,
                        &stats,
                        &config,
                        now,
                    )
                },
            )
        })
    } else {
        world.resource_scope(
            |world: &mut World, mut manager: bevy_ecs::prelude::Mut<CombatAbilityManager>| {
                world
                    .get_mut::<CombatStats>(player_entity)
                    .map(|mut stats| {
                        manager.request(player_entity, slot, requested, &mut stats, now)
                    })
            },
        )
    };

    let Some(outcome) = outcome else {
        warn!(
            "⚠️ 戰技請求被丟棄：實體 0x{:08X} 缺少 CombatStats 或 CombatAbilityManager",
            player_serial
        );
        send_sys_message(world, session_id, "You cannot use that ability.");
        return;
    };

    match outcome {
        AbilityActivation::Activated { replaced: _ } => {
            let name = requested
                .and_then(|id| {
                    weapon_ability_definition(id)
                        .map(|def| def.name)
                        .or_else(|| ability_definition(id).map(|def| def.name))
                })
                .unwrap_or("that ability");
            send_sys_message(world, session_id, &format!("You prepare {name}."));
            debug!("⚔️ 戰技啟用 serial=0x{player_serial:08X} slot={slot:?} ability={requested:?}");
        }
        AbilityActivation::Cancelled { ability } => {
            send_sys_message(
                world,
                session_id,
                "You stop concentrating on your special ability.",
            );
            debug!("⚔️ 戰技取消 serial=0x{player_serial:08X} slot={slot:?} ability={ability}");
        }
        AbilityActivation::Rejected(reason) => {
            let message = match reason {
                AbilityRejection::UnknownAbility => "You cannot use that ability.",
                AbilityRejection::InsufficientMana => "You lack the mana to use that ability.",
                AbilityRejection::InsufficientStamina => {
                    "You are too fatigued to use that ability."
                }
                AbilityRejection::NoWeaponEquipped => {
                    "You must equip a weapon to use a special ability."
                }
                AbilityRejection::WeaponDoesNotSupportAbility => {
                    "Your equipped weapon does not support that special ability."
                }
                AbilityRejection::InsufficientSkill { .. } => {
                    "You lack the weapon skill required to use that ability."
                }
            };
            send_sys_message(world, session_id, message);
            debug!("🚫 戰技拒絕 serial=0x{player_serial:08X} slot={slot:?} reason={reason:?}");
        }
    }

    // 立即下發因切換／取消而產生的清除圖示封包（消耗／超時由 tick 末的 lifecycle 處理）。
    flush_ability_clears_in_world(world);
}

/// 將待清除的戰技圖示（`0xBF 0x21`）下發給對應玩家，並附上消耗／超時回饋訊息。
fn flush_ability_clears_in_world(world: &mut World) {
    if world.get_resource::<CombatAbilityManager>().is_none() {
        return;
    }
    let pending = world
        .get_resource_mut::<CombatAbilityManager>()
        .map(|mut manager| manager.take_pending_clears())
        .unwrap_or_default();

    for clear in pending {
        let Some(session_id) = world
            .get_resource::<EcsNetworkBridge>()
            .and_then(|bridge| bridge.session_id_for_entity(clear.entity))
        else {
            continue;
        };
        let Some(player_serial) = world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_serial(clear.entity))
        else {
            continue;
        };
        send_packet_to_session(
            world,
            session_id,
            CombatAbilityManager::clear_icon_packet(player_serial),
        );
        match clear.reason {
            AbilityClearReason::Expired => {
                send_sys_message(world, session_id, "Your special ability has expired.");
            }
            AbilityClearReason::Consumed => {
                send_sys_message(world, session_id, "Your special ability is spent.");
            }
            AbilityClearReason::WeaponChanged => {
                send_sys_message(
                    world,
                    session_id,
                    "Your prepared weapon ability was cleared because your weapon changed.",
                );
            }
            AbilityClearReason::InsufficientMana => {
                send_sys_message(
                    world,
                    session_id,
                    "Your prepared weapon ability was cleared due to insufficient mana.",
                );
            }
            AbilityClearReason::Switched | AbilityClearReason::Cancelled => {}
        }
    }
}

/// 每幀處理戰技／架勢狀態超時與武器特殊技法力檢核，並下發對應的 `0xBF 0x21` 清除圖示與回饋訊息。
pub fn process_combat_ability_lifecycle_in_world(world: &mut World) {
    if world.get_resource::<CombatAbilityManager>().is_none() {
        return;
    }
    let now = std::time::Instant::now();
    let config = world
        .get_resource::<WeaponAbilityConfig>()
        .cloned()
        .unwrap_or_default();
    let weapon_entities = world
        .get_resource::<CombatAbilityManager>()
        .map(CombatAbilityManager::prepared_weapon_entities)
        .unwrap_or_default();
    for entity in weapon_entities {
        if let Some(stats) = world.get::<CombatStats>(entity).cloned()
            && let Some(mut manager) = world.get_resource_mut::<CombatAbilityManager>()
        {
            manager.revalidate_weapon_ability_mana(entity, &stats, &config, now);
        }
    }
    if let Some(mut manager) = world.get_resource_mut::<CombatAbilityManager>() {
        let expired = manager.expire(now);
        for (entity, ability_id) in expired {
            debug!("⏳ 戰技超時清除 entity={entity:?} ability={ability_id}");
        }
    }
    flush_ability_clears_in_world(world);
}

/// 查詢玩家當前八大美德階級與點數狀態，組裝並下發 Virtue Gump。
fn handle_open_virtue_gump_in_world(world: &mut World, session_id: SessionId, player_serial: u32) {
    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略無效會話或序列號不符的 Virtue Gump 請求：{} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    let virtue_config = world
        .get_resource::<crate::core::ecs::systems::virtues::VirtueConfig>()
        .cloned()
        .unwrap_or_default();
    let gump_config = world
        .get_resource::<crate::core::ecs::systems::virtues::VirtueGumpConfig>()
        .cloned()
        .unwrap_or_default();
    let player_virtues = world
        .get::<crate::core::ecs::systems::virtues::PlayerVirtues>(player_entity)
        .cloned()
        .unwrap_or_default();

    let gump_data = crate::core::ecs::systems::virtues::build_virtue_gump_data(
        &player_virtues,
        &virtue_config,
        &gump_config,
    );

    crate::core::ecs::systems::virtues::record_virtue_gump_open(world, session_id, player_serial);

    send_packet_to_session(
        world,
        session_id,
        UoPacket::GenericGump {
            serial: player_serial,
            gump_id: gump_data.gump_id,
            x: gump_data.x,
            y: gump_data.y,
            layout: gump_data.layout,
            text_lines: gump_data.text_lines,
        },
    );
}

/// 處理 `0xBF` ExtendedCommand：美德按鈕 (`0x001F`)、點擊法術書圖示施法
/// (`0x001C`)、武器戰技切換 (`0x0019`) 與清除戰技圖示 (`0x0021`)。
/// `0xBF` 子命令：客戶端調整三圍鎖定（ClassicUO `StatLockChange`）。
const EXTENDED_CMD_STAT_LOCK_CHANGE: u16 = 0x001A;

fn handle_player_extended_command_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    subcommand: u16,
    payload: &[u8],
) {
    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        return;
    };

    match subcommand {
        EXTENDED_CMD_VIRTUE => {
            handle_open_virtue_gump_in_world(world, session_id, player_serial);
        }
        EXTENDED_CMD_CAST_SPELL => {
            let Some(spell_id) = parse_cast_spell_payload(payload).filter(|id| *id != 0) else {
                warn!(
                    "⚠️ 丟棄異常的 0xBF 0x001C CastSpell payload（會話 {} serial=0x{:08X}）",
                    session_id, player_serial
                );
                return;
            };
            dispatch_skill_request_in_world(
                world,
                session_id,
                player_serial,
                SkillDispatchKind::CastSpell { spell_id },
            );
        }
        EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY => {
            // 0xBF 0x0019：payload 慣例為 u16 戰技 ID（`0` 代表關閉該插槽）；
            // 客戶端以本封包切換副手（Secondary）戰技。
            let ability = parse_ability_u16(payload).filter(|id| *id != 0);
            apply_combat_ability_request_in_world(
                world,
                session_id,
                player_serial,
                player_entity,
                AbilitySlot::Secondary,
                ability,
            );
            debug!(
                "⚔️ 0xBF 0x0019 ToggleSpecialAbility serial=0x{:08X} ability={:?}",
                player_serial, ability
            );
        }
        EXTENDED_CMD_CLEAR_ABILITY => {
            // 0xBF 0x0021 Disarm / ClearAbility：清除該玩家全部啟用的戰技，並回傳清除圖示。
            world.init_resource::<CombatAbilityManager>();
            if let Some(mut mgr) = world.get_resource_mut::<CombatAbilityManager>() {
                if mgr.clear(player_entity) {
                    send_packet_to_session(
                        world,
                        session_id,
                        CombatAbilityManager::clear_icon_packet(player_serial),
                    );
                }
            }
            debug!("🧹 0xBF 0x0021 ClearAbility serial=0x{:08X}", player_serial);
        }
        EXTENDED_CMD_PARTY => {
            // 0xBF 0x0006：組隊邀請、接受／拒絕、退出／踢除與成員表同步。
            party::handle_party_command(world, session_id, player_serial, payload);
        }
        EXTENDED_CMD_CONTEXT_MENU_REQUEST => {
            handle_context_menu_request_in_world(
                world,
                session_id,
                player_serial,
                player_entity,
                payload,
            );
        }
        EXTENDED_CMD_CONTEXT_MENU_SELECT => {
            handle_context_menu_select_in_world(
                world,
                session_id,
                player_serial,
                player_entity,
                payload,
            );
        }
        EXTENDED_CMD_STAT_LOCK_CHANGE => {
            // 0xBF 0x001A：客戶端調整三圍鎖定（stat: 0=Str, 1=Dex, 2=Int；lock: 0=Up, 1=Down, 2=Locked）。
            if payload.len() < 2 {
                warn!(
                    "⚠️ 丟棄過短的 0xBF 0x001A StatLockChange（會話 {} serial=0x{:08X}）",
                    session_id, player_serial
                );
                return;
            }
            let lock = match payload[1] {
                0 => Some(StatLockState::Up),
                1 => Some(StatLockState::Down),
                2 => Some(StatLockState::Locked),
                _ => None,
            };
            let Some(lock) = lock else {
                warn!(
                    "⚠️ 丟棄非法三圍鎖定值 {}（會話 {} serial=0x{:08X}）",
                    payload[1], session_id, player_serial
                );
                return;
            };
            let Some(mut player) = world.get_mut::<Player>(player_entity) else {
                return;
            };
            match payload[0] {
                0 => player.strength_lock = lock,
                1 => player.dexterity_lock = lock,
                2 => player.intelligence_lock = lock,
                other => {
                    warn!(
                        "⚠️ 丟棄非法三圍索引 {}（會話 {} serial=0x{:08X}）",
                        other, session_id, player_serial
                    );
                    return;
                }
            }
            debug!(
                "🔒 0xBF 0x001A StatLockChange serial=0x{:08X} stat={} lock={:?}",
                player_serial, payload[0], lock
            );
        }
        other => {
            debug!(
                "🔇 忽略未處理的 0xBF ExtendedCommand subcommand=0x{:04X}",
                other
            );
        }
    }
}

fn resolve_context_menu_target(
    world: &World,
    player_entity: Entity,
    target_serial: u32,
) -> Option<Entity> {
    let target_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(target_serial))?;
    if !context_menu::is_eligible_context_menu_npc(world, player_entity, target_entity) {
        return None;
    }
    if !is_entity_visible_to_player(world, player_entity, target_entity) {
        return None;
    }
    Some(target_entity)
}

fn handle_context_menu_request_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    player_entity: Entity,
    payload: &[u8],
) {
    let Some(target_serial) = context_menu::parse_context_menu_request_payload(payload) else {
        warn!(
            "⚠️ 丟棄過短的 0xBF 0x0013 ContextMenuRequest（會話 {} serial=0x{:08X}）",
            session_id, player_serial
        );
        return;
    };
    let Some(target_entity) = resolve_context_menu_target(world, player_entity, target_serial)
    else {
        return;
    };
    let entries = context_menu::build_context_menu_entries(world, player_entity, target_entity);
    let packet = context_menu::build_context_menu_packet(target_serial, &entries);
    send_packet_to_session(world, session_id, packet);
}

fn handle_context_menu_select_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    player_entity: Entity,
    payload: &[u8],
) {
    let Some((target_serial, index)) = context_menu::parse_context_menu_select_payload(payload)
    else {
        warn!(
            "⚠️ 丟棄過短的 0xBF 0x0015 ContextMenuSelect（會話 {} serial=0x{:08X}）",
            session_id, player_serial
        );
        return;
    };
    let Some(target_entity) = resolve_context_menu_target(world, player_entity, target_serial)
    else {
        return;
    };
    let entries = context_menu::build_context_menu_entries(world, player_entity, target_entity);
    let Some(entry) = entries.get(usize::from(index)) else {
        debug!(
            "⚠️ 忽略越界的 0xBF 0x0015 選單索引 {}（target=0x{:08X}）",
            index, target_serial
        );
        return;
    };
    if !entry.is_enabled() {
        send_sys_message(world, session_id, "目前無法使用該選項。");
        return;
    }
    if !entry.is_in_range() {
        send_sys_message(world, session_id, "距離太遠，無法使用該選項。");
        return;
    }

    match entry.action() {
        ContextMenuAction::Talk => {
            crate::core::item_network::handle_use_item(
                world,
                session_id,
                player_serial,
                target_serial,
            );
        }
        ContextMenuAction::Buy | ContextMenuAction::Sell => {
            let Some(pos) = world.get::<Transform>(player_entity).map(|t| {
                (
                    t.position.x.round() as i32,
                    t.position.y.round() as i32,
                    t.map_id,
                )
            }) else {
                send_sys_message(world, session_id, "無法取得角色位置。");
                return;
            };
            let cmd = if entry.action() == ContextMenuAction::Buy {
                VendorCommand::Buy
            } else {
                VendorCommand::Sell
            };
            handle_vendor_command_in_world(world, session_id, player_entity, player_serial, pos, cmd);
        }
        ContextMenuAction::OpenBank => {
            open_bank_box_for_session(world, session_id, player_entity, player_serial);
        }
        ContextMenuAction::Quest => {
            let _ = crate::core::ecs::systems::quest_gump::open_quest_giver_gump(
                world,
                session_id,
                player_entity,
                target_entity,
            );
        }
        ContextMenuAction::Train => {
            context_menu::trigger_trainer_context_action(
                world,
                session_id,
                player_entity,
                player_serial,
                target_entity,
            );
        }
        ContextMenuAction::Heal => {
            context_menu::trigger_healer_context_action(
                world,
                session_id,
                player_entity,
                target_entity,
            );
        }
    }
}

/// 處理 `0xD7` EncodedCommand：任務 (`0x0032`)、公會 (`0x0028`)、設定武器戰技
/// (`0x0019`) 與切換特殊架勢 (`0x000A`)。
fn handle_player_encoded_command_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    serial: u32,
    subcommand: u16,
    payload: &[u8],
) {
    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        return;
    };
    if serial != 0 && serial != player_serial {
        debug!(
            "🔇 忽略目標序列號不符的 0xD7 EncodedCommand: serial=0x{:08X}, player=0x{:08X}",
            serial, player_serial
        );
        return;
    }

    match subcommand {
        ENCODED_CMD_QUEST => {
            crate::core::ecs::systems::quest_gump::open_quest_log_gump(
                world,
                session_id,
                player_entity,
            );
        }
        ENCODED_CMD_GUILD => {
            if !guild::handle_guild_encoded_command(world, session_id, player_serial) {
                let name = world
                    .get::<Player>(player_entity)
                    .map(|p| p.character_name.clone())
                    .unwrap_or_default();
                let body = format!("Character: {name}<BR>Guild Status: Not currently in a guild.");
                send_packet_to_session(
                    world,
                    session_id,
                    build_info_gump(player_serial, GUMP_ID_GUILD, 140, 120, "Guild", body),
                );
            }
        }
        ENCODED_CMD_SET_WEAPON_ABILITY => {
            let Some(raw) = parse_ability_u32(payload) else {
                warn!(
                    "⚠️ 丟棄異常的 0xD7 0x0019 SetWeaponAbility payload（會話 {} serial=0x{:08X}）",
                    session_id, player_serial
                );
                return;
            };
            let ability = (raw != 0).then_some(raw as u16);
            // 0xD7 0x0019：客戶端以本封包設定主手（Primary）武器戰技。
            apply_combat_ability_request_in_world(
                world,
                session_id,
                player_serial,
                player_entity,
                AbilitySlot::Primary,
                ability,
            );
            debug!(
                "⚔️ 0xD7 0x0019 SetWeaponAbility serial=0x{:08X} ability={:?}",
                player_serial, ability
            );
        }
        ENCODED_CMD_TOGGLE_SPECIAL_MOVE => {
            let stance = parse_ability_u16(payload).filter(|id| *id != 0);
            // 0xD7 0x000A：客戶端以本封包切換武士道／忍術架勢（Stance 插槽）。
            apply_combat_ability_request_in_world(
                world,
                session_id,
                player_serial,
                player_entity,
                AbilitySlot::Stance,
                stance,
            );
            debug!(
                "🥋 0xD7 0x000A ToggleSpecialMove serial=0x{:08X} stance={:?}",
                player_serial, stance
            );
        }
        other => {
            debug!(
                "🔇 忽略未處理的 0xD7 EncodedCommand subcommand=0x{:04X}",
                other
            );
        }
    }
}

/// 處理 `0x9B` HelpRequest：下發五分頁 Help Gump (`0xB0`)
fn handle_player_help_request_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
) {
    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        return;
    };
    open_help_gump_in_world(
        world,
        session_id,
        player_serial,
        player_entity,
        crate::core::help_gump::HelpGumpTab::Page,
    );
}

/// 建立並下發 Help Gump，同時綁定目前會話防偽狀態
fn open_help_gump_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    player_entity: Entity,
    tab: crate::core::help_gump::HelpGumpTab,
) {
    use crate::core::help_gump::{
        HelpContentRuntime, HelpContentSnapshot, HelpGumpConfig, PendingHelpGumpRegistry,
        PlayerMenuRegistry, build_help_gump_packet,
    };

    let name = world
        .get::<Player>(player_entity)
        .map(|p| p.character_name.clone())
        .unwrap_or_else(|| "Adventurer".to_string());
    let config = world
        .get_resource::<HelpGumpConfig>()
        .cloned()
        .unwrap_or_default();
    let empty_content = HelpContentSnapshot::default();
    let content = world
        .get_resource::<HelpContentRuntime>()
        .map(|runtime| runtime.snapshot.clone())
        .unwrap_or(empty_content);
    let empty_registry = PlayerMenuRegistry::default();
    let packet = {
        let registry = world
            .get_resource::<PlayerMenuRegistry>()
            .unwrap_or(&empty_registry);
        build_help_gump_packet(&config, player_serial, &name, tab, &content, registry)
    };

    if !world.contains_resource::<PendingHelpGumpRegistry>() {
        world.init_resource::<PendingHelpGumpRegistry>();
    }
    if let Some(mut pending) = world.get_resource_mut::<PendingHelpGumpRegistry>() {
        pending.bind(session_id.0, player_serial, tab, Instant::now());
    }
    send_packet_to_session(world, session_id, packet);
}

/// `0xB1` Help Gump 回應：驗證會話防偽後分派分頁、送單、回城與功能入口
fn handle_help_gump_response_in_world(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    button_id: u32,
    text_entries: &[GumpTextEntry],
) {
    use crate::core::help_gump::{
        HelpGumpAction, HelpGumpConfig, PendingHelpGumpRegistry, PlayerMenuContext,
        PlayerMenuRegistry, extract_help_page_submission, parse_help_gump_response,
    };

    let Some(player_entity) = resolve_in_world_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ Help Gump 回應找不到本玩家實體：{} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    let config = world
        .get_resource::<HelpGumpConfig>()
        .cloned()
        .unwrap_or_default();

    if !world.contains_resource::<PendingHelpGumpRegistry>() {
        world.init_resource::<PendingHelpGumpRegistry>();
    }
    let Some(_tab) = world
        .get_resource_mut::<PendingHelpGumpRegistry>()
        .and_then(|mut pending| pending.validate(session_id.0, player_serial, Instant::now()))
    else {
        warn!(
            "⚠️ 忽略未登記或逾期的 Help Gump 回應：{} serial=0x{:08X} button={}",
            session_id, player_serial, button_id
        );
        return;
    };

    let Some(action) = parse_help_gump_response(button_id, &config) else {
        warn!(
            "⚠️ 忽略超出範圍的 Help Gump 按鈕：{} serial=0x{:08X} button={}",
            session_id, player_serial, button_id
        );
        return;
    };

    match action {
        HelpGumpAction::Close => {
            if let Some(mut pending) = world.get_resource_mut::<PendingHelpGumpRegistry>() {
                pending.clear_session(session_id.0);
            }
        }
        HelpGumpAction::SwitchTab(tab) => {
            if let Some(mut pending) = world.get_resource_mut::<PendingHelpGumpRegistry>() {
                pending.update_tab(session_id.0, tab);
            }
            open_help_gump_in_world(world, session_id, player_serial, player_entity, tab);
        }
        HelpGumpAction::SubmitPage => {
            let entries: Vec<(u32, String)> = text_entries
                .iter()
                .map(|entry| (u32::from(entry.text_id), entry.text.clone()))
                .collect();
            let Some(submission) = extract_help_page_submission(&config, &entries) else {
                crate::core::ecs::systems::gm::send_gm_system_message(
                    world,
                    session_id,
                    "求助內容不可為空，請輸入描述後再送出。".to_string(),
                );
                return;
            };
            let Some(runtime) = world
                .get_resource::<crate::core::gm::help_page::HelpPageRuntime>()
                .cloned()
            else {
                crate::core::ecs::systems::gm::send_gm_system_message(
                    world,
                    session_id,
                    "求助單服務尚未啟動，請稍後再試。".to_string(),
                );
                return;
            };
            let (account_name, character_name) = world
                .get::<Player>(player_entity)
                .map(|player| (player.account_name.clone(), player.character_name.clone()))
                .unwrap_or_else(|| (String::new(), "Adventurer".to_string()));
            let (map_id, x, y, z) = world
                .get::<Transform>(player_entity)
                .map(|transform| {
                    (
                        transform.map_id,
                        transform.position.x.round() as i32,
                        transform.position.y.round() as i32,
                        transform.position.z.round() as i32,
                    )
                })
                .unwrap_or((0, 0, 0, 0));
            let accepted = runtime.0.create(crate::persistence::HelpPageDraft {
                account_name,
                character_name,
                category: "other".to_string(),
                message: submission.message,
                map_id,
                x,
                y,
                z,
            });
            let notice = if accepted {
                "已收到您的求助單，GM 上線後會盡快處理（可用 [pages 查詢佇列狀態）。"
            } else {
                "求助單佇列目前繁忙，請稍後再送出。"
            };
            crate::core::ecs::systems::gm::send_gm_system_message(
                world,
                session_id,
                notice.to_string(),
            );
        }
        HelpGumpAction::StartReturnToTown => {
            let outcome = crate::core::ecs::systems::return_to_town::begin_return_to_town(
                world,
                player_entity,
            );
            let text = match outcome {
                Ok(_) => "自助回城倒數開始，移動或受擊將中斷傳送。".to_string(),
                Err(error) => format!("無法自助回城：{error}"),
            };
            crate::core::ecs::systems::gm::send_gm_system_message(world, session_id, text);
        }
        HelpGumpAction::CancelReturn => {
            let cancelled = crate::core::ecs::systems::return_to_town::cancel_return_to_town(
                world,
                player_entity,
            );
            let text = if cancelled {
                "已取消自助回城倒數。"
            } else {
                "目前沒有進行中的自助回城倒數。"
            };
            crate::core::ecs::systems::gm::send_gm_system_message(
                world,
                session_id,
                text.to_string(),
            );
        }
        HelpGumpAction::MenuEntry(id) => {
            let handler = world
                .get_resource::<PlayerMenuRegistry>()
                .and_then(|registry| registry.find_by_reply_id(&config, button_id))
                .map(|entry| entry.handler);
            match handler {
                Some(handler) => handler(
                    world,
                    PlayerMenuContext {
                        session_id: session_id.0,
                        player_serial,
                        player: player_entity,
                    },
                ),
                None => warn!(
                    "⚠️ Help 功能入口 id={} 未註冊或未啟用：{} serial=0x{:08X}",
                    id, session_id, player_serial
                ),
            }
        }
    }
}

/// 最近一次已同步給客戶端的生命值（避免未變化時重複發送）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastSyncedHealth {
    pub hp: u16,
    pub max_hp: u16,
}

/// 最近一次已同步給客戶端的耐力／魔力（各自獨立追蹤，確保輕量封包只在數值實際變動時下發）
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastSyncedVitals {
    pub stamina: u16,
    pub max_stamina: u16,
    pub mana: u16,
    pub max_mana: u16,
}

/// 最近一次已下發的完整 `0x11` 狀態面板（去除生命／耐力／魔力波動後的面板指紋）。
///
/// ClassicUO 的 `0x11` 狀態面板於玩家本人收到封包時會整包覆寫 `World.Player` 的金幣、負重、
/// 抗性與戰鬥詞綴並重建顯示；只把「面板欄位」計入指紋，生命／耐力／魔力本身走
/// `0xA1` / `0xA3` 輕量更新。面板完全未變動時不再重送整包 `0x11`，避免打斷 Gump 互動。
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct LastSentStatusPanel {
    pub fingerprint: Vec<u8>,
}
type HealthQueryItem<'w> = (
    Entity,
    &'w CombatStats,
    &'w Transform,
    Option<&'w SessionLink>,
    Option<&'w Player>,
    Option<&'w Inventory>,
    Option<&'w CharacterAppearance>,
    Option<&'w crate::core::item_network::PlayerEquipment>,
    Option<&'w crate::core::ecs::systems::inventory::Equipment>,
    Option<&'w SkillSet>,
    Option<&'w crate::core::ecs::systems::item::WeaponStats>,
    Option<&'w mut LastSyncedHealth>,
    Option<&'w mut LastSyncedVitals>,
    Option<&'w mut LastSentStatusPanel>,
);

/// 兩個實體是否同地圖且彼此位於 AOI 視野內（Chebyshev 距離）
fn in_shared_view(a: &Transform, b: &Transform) -> bool {
    a.map_id == b.map_id
        && is_within_aoi(
            a.position.x.round() as i32,
            a.position.y.round() as i32,
            b.position.x.round() as i32,
            b.position.y.round() as i32,
            DEFAULT_AOI_VIEW_RADIUS,
        )
}

/// 戰鬥結算後同步血量：`0xA1` 廣播給範圍內玩家（涵蓋玩家與怪物／NPC），`0x11` 回傳給玩家本人
///
/// 兩個 Query 對 `Transform` / `SessionLink` 皆為唯讀，不與 `CombatStats` 寫入系統衝突。
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn combat_health_sync_system(
    mut changed: Query<HealthQueryItem<'_>, Changed<CombatStats>>,
    observers: Query<(&Transform, &SessionLink), With<Player>>,
    item_queries: Query<
        (
            Option<&crate::core::ecs::components::Item>,
            Option<&crate::core::ecs::systems::item::WeaponStats>,
            Option<&crate::core::ecs::systems::item::ArmorStats>,
            Option<&crate::core::ecs::systems::combat::ElementalResistances>,
            Option<&crate::core::ecs::systems::combat::EquipmentCombatBonuses>,
        ),
        Without<CombatStats>,
    >,
    containers: Query<&crate::core::ecs::systems::inventory::Container, Without<CombatStats>>,
    parties: Option<bevy_ecs::prelude::Res<party::PartyRegistry>>,
    entity_mapping: Option<bevy_ecs::prelude::Res<EntityMappingManager>>,
    bridge: Option<ResMut<EcsNetworkBridge>>,
    mut commands: Commands,
) {
    use crate::core::ecs::systems::combat::{
        ElementalResistances, EquipmentCombatBonuses, StatusCombatMetricsInput,
        calculate_status_combat_metrics, infer_weapon_damage_range_from_item_id,
        infer_weapon_skill_from_item_id, is_shield_item_id,
    };
    use crate::core::ecs::systems::inventory::EquipSlot;
    use crate::core::ecs::systems::skill::implementations::combat_skills::weapon_skill_for_type;
    use crate::core::item_network::{ITEM_ID_GOLD, layer};
    use crate::network::packets::server::{StatusBarFlag, StatusBarInfoPacket};

    let Some(mut bridge) = bridge else {
        return;
    };
    for (
        entity,
        stats,
        transform,
        link,
        player,
        inv,
        app,
        peq,
        ecs_eq,
        skill_set,
        inline_weapon,
        last,
        last_vitals,
        last_status_panel,
    ) in changed.iter_mut()
    {
        let Some(serial) = link
            .map(|l| l.player_serial)
            .or_else(|| entity_mapping.as_deref().and_then(|m| m.get_serial(entity)))
        else {
            continue;
        };

        let current = LastSyncedHealth {
            hp: stats.hit_points,
            max_hp: stats.max_hit_points,
        };
        // 血／耐／魔同屬 `CombatStats`，自然回復只會改動其中一項；
        // 因此不可在血量未變時直接跳過整個實體，否則耐力／魔力輕量同步會遺失。
        let health_changed = match last {
            Some(mut prev) => {
                if *prev == current {
                    false
                } else {
                    *prev = current;
                    true
                }
            }
            None => {
                commands.entity(entity).insert(current);
                true
            }
        };

        // 耐力／魔力輕量更新（0xA3 / 0xA2）：只在數值實際變動時下發，
        // 絕不觸發整包 0x11 重繪（ClassicUO 每次處理 0x11 都會整包覆寫狀態面板）。
        if let Some(link) = link {
            let vitals = LastSyncedVitals {
                stamina: stats.stamina,
                max_stamina: stats.max_stamina,
                mana: stats.mana,
                max_mana: stats.max_mana,
            };
            let previous_vitals = last_vitals.as_deref().copied();
            if previous_vitals != Some(vitals) {
                if let Some(mut slot) = last_vitals {
                    *slot = vitals;
                } else {
                    commands.entity(entity).insert(vitals);
                }
                let stamina_changed = previous_vitals.is_none_or(|prev| {
                    prev.stamina != vitals.stamina || prev.max_stamina != vitals.max_stamina
                });
                let mana_changed = previous_vitals.is_none_or(|prev| {
                    prev.mana != vitals.mana || prev.max_mana != vitals.max_mana
                });
                if stamina_changed {
                    let _ = bridge.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::UpdateStamina {
                            serial,
                            max_stamina: vitals.max_stamina,
                            stamina: vitals.stamina,
                        }),
                    );
                }
                if mana_changed {
                    let _ = bridge.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(UoPacket::UpdateMana {
                            serial,
                            max_mana: vitals.max_mana,
                            mana: vitals.mana,
                        }),
                    );
                }
            }
        }

        // 同隊線上成員：即使不在 AOI 視野內也需收到血量（對齊 ServUO `Party.OnStatsQuery`）。
        // 無隊伍時 `members_of` 回傳 `None`，不掃描、不配置。
        // 僅血量實際變動時才廣播 `0xA1`，避免耐力／魔力回復時重送同值血量。
        let party_members = if health_changed && link.is_some() {
            parties
                .as_deref()
                .and_then(|registry| registry.members_of(serial))
        } else {
            None
        };

        for (other_t, other_link) in observers.iter() {
            if !health_changed {
                break;
            }
            let visible = in_shared_view(transform, other_t);
            let is_online_teammate =
                party_members.is_some_and(|members| members.contains(&other_link.player_serial));
            // AOI 內的對象由上方廣播涵蓋一次；AOI 外的同隊線上成員（不含自己）另行補送
            let needs_send = visible || (is_online_teammate && other_link.player_serial != serial);
            if !needs_send {
                continue;
            }
            let _ = bridge.send_event(
                other_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial,
                    max_hp: current.max_hp,
                    hp: current.hp,
                }),
            );
        }
        if let (Some(link), Some(player)) = (link, player) {
            let fallback_max_weight = calculate_max_weight(stats.strength);
            let race = app.map_or(0, |a| a.race);

            // 武器基礎攻擊區間、武器技能與持盾偵測
            let mut weapon_info: Option<(u16, u16, SkillId)> = None;
            let mut has_shield = false;
            if let Some(peq) = peq {
                for &(eq_layer, item_ent) in &peq.layers {
                    if let Ok((item_opt, ws_opt, _, _, _)) = item_queries.get(item_ent) {
                        if let Some(item) = item_opt
                            && is_shield_item_id(item.item_id)
                        {
                            has_shield = true;
                        }
                        if weapon_info.is_some()
                            || (eq_layer != layer::ONE_HANDED && eq_layer != layer::TWO_HANDED)
                        {
                            continue;
                        }
                        if let Some(ws) = ws_opt {
                            weapon_info = Some((
                                ws.min_damage,
                                ws.max_damage,
                                weapon_skill_for_type(Some(ws.weapon_type)),
                            ));
                            continue;
                        }
                        if let Some(item) = item_opt
                            && !is_shield_item_id(item.item_id)
                        {
                            let (min_d, max_d) =
                                infer_weapon_damage_range_from_item_id(item.item_id, eq_layer);
                            let skill_id = infer_weapon_skill_from_item_id(item.item_id, eq_layer);
                            weapon_info = Some((min_d, max_d, skill_id));
                        }
                    }
                }
            }
            if weapon_info.is_none()
                && let Some(eq) = ecs_eq
            {
                for slot in [EquipSlot::MainHand, EquipSlot::OffHand] {
                    if let Some(&item_ent) = eq.slots.get(&slot)
                        && let Ok((_, Some(ws), _, _, _)) = item_queries.get(item_ent)
                    {
                        weapon_info = Some((
                            ws.min_damage,
                            ws.max_damage,
                            weapon_skill_for_type(Some(ws.weapon_type)),
                        ));
                        break;
                    }
                }
            }
            if weapon_info.is_none()
                && let Some(ws) = inline_weapon
            {
                weapon_info = Some((
                    ws.min_damage,
                    ws.max_damage,
                    weapon_skill_for_type(Some(ws.weapon_type)),
                ));
            }
            let (base_min, base_max, is_unarmed, weapon_skill_id) = match weapon_info {
                Some((min_d, max_d, skill_id)) => (min_d, max_d, false, skill_id),
                None => (1, 4, true, SkillId::Wrestling),
            };
            let read_skill = |sid: SkillId| -> f32 {
                if let Some(ss) = skill_set
                    && let Some(sk) = ss.get_skill(sid)
                {
                    return sk.value;
                }
                let raw_id = skill_id_to_u16(sid);
                player
                    .skills
                    .iter()
                    .find(|&&(id, _)| id == raw_id)
                    .map_or(0.0, |&(_, v)| f32::from(v) / 10.0)
            };

            // 五系防禦抗性與裝備詞綴加成
            let mut total_resistances = ElementalResistances::from_combat_stats(stats);
            let mut equip_bonuses = EquipmentCombatBonuses::default();
            if let Some(peq) = peq {
                for &(_, item_ent) in &peq.layers {
                    if let Ok((_, _, armor_opt, elem_opt, bonus_opt)) = item_queries.get(item_ent) {
                        accumulate_status_item_resistance(
                            &mut total_resistances,
                            armor_opt,
                            elem_opt,
                        );
                        if let Some(bonus) = bonus_opt {
                            equip_bonuses.add_assign(bonus);
                        }
                    }
                }
            }
            if let Some(eq) = ecs_eq {
                for (_, &item_ent) in eq.equipped_items() {
                    if peq.is_some_and(|p| p.layers.iter().any(|&(_, e)| e == item_ent)) {
                        continue;
                    }
                    if let Ok((_, _, armor_opt, elem_opt, bonus_opt)) = item_queries.get(item_ent) {
                        accumulate_status_item_resistance(
                            &mut total_resistances,
                            armor_opt,
                            elem_opt,
                        );
                        if let Some(bonus) = bonus_opt {
                            equip_bonuses.add_assign(bonus);
                        }
                    }
                }
            }

            let metrics = calculate_status_combat_metrics(&StatusCombatMetricsInput {
                base_min,
                base_max,
                is_unarmed,
                has_shield,
                strength: stats.strength,
                // 耐力只影響揮武器速度，會讓面板指紋隨每次耐力回復抖動；
                // 耐力本身已走 0xA3 輕量更新，面板計算固定使用滿耐力值。
                stamina: stats.max_stamina,
                race,
                weapon_skill: read_skill(weapon_skill_id),
                tactics: read_skill(SkillId::Tactics),
                anatomy: read_skill(SkillId::Anatomy),
                wrestling: read_skill(SkillId::Wrestling),
                parrying: read_skill(SkillId::Parrying),
                inscription: read_skill(SkillId::Inscription),
                stats_damage_bonus: stats.damage_bonus,
                stats_swing_speed_increase: stats.swing_speed_increase,
                stats_faster_casting: stats.faster_casting,
                stats_faster_cast_recovery: stats.faster_cast_recovery,
                total_resistances,
                equip_bonuses,
            });

            // 背包金幣統計
            let gold = peq
                .and_then(|p| p.backpack_entity)
                .and_then(|bp| containers.get(bp).ok())
                .map_or(0u32, |cont| {
                    cont.items
                        .iter()
                        .filter_map(|&ie| item_queries.get(ie).ok().and_then(|(i, _, _, _, _)| i))
                        .filter(|item| item.item_id == ITEM_ID_GOLD)
                        .map(|item| u32::from(item.amount))
                        .sum()
                });

            let status_pkt = StatusBarInfoPacket {
                serial: link.player_serial,
                name: player.character_name.clone(),
                hp: current.hp,
                max_hp: current.max_hp,
                allow_name_change: false,
                flag: StatusBarFlag::KrSa,
                female: app.is_some_and(|a| a.female),
                strength: stats.strength,
                dexterity: stats.dexterity,
                intelligence: stats.intelligence,
                stamina: stats.stamina,
                max_stamina: stats.max_stamina,
                mana: stats.mana,
                max_mana: stats.max_mana,
                gold,
                physical_resist: metrics.physical_resist,
                weight: inv.map_or(player.current_weight, |i| i.current_weight),
                max_weight: inv.map_or(fallback_max_weight, |i| i.max_weight),
                race,
                stat_cap: 225,
                followers: 0,
                max_followers: 5,
                fire_resist: metrics.fire_resist,
                cold_resist: metrics.cold_resist,
                poison_resist: metrics.poison_resist,
                energy_resist: metrics.energy_resist,
                luck: metrics.luck,
                damage_min: metrics.damage_min,
                damage_max: metrics.damage_max,
                tithing_points: player.tithing_points(),
                max_physical_resist: metrics.max_physical_resist,
                max_fire_resist: metrics.max_fire_resist,
                max_cold_resist: metrics.max_cold_resist,
                max_poison_resist: metrics.max_poison_resist,
                max_energy_resist: metrics.max_energy_resist,
                defense_chance_increase: metrics.defense_chance_increase,
                max_defense_chance_increase: metrics.max_defense_chance_increase,
                hit_chance_increase: metrics.hit_chance_increase,
                swing_speed_increase: metrics.swing_speed_increase,
                damage_increase: metrics.damage_increase,
                lower_reagent_cost: metrics.lower_reagent_cost,
                spell_damage_increase: metrics.spell_damage_increase,
                faster_cast_recovery: metrics.faster_cast_recovery,
                faster_casting: metrics.faster_casting,
                lower_mana_cost: metrics.lower_mana_cost,
            };
            // 面板去重：血／耐／魔以外欄位完全未變動時不重送整包 0x11（僅 0xA1 / 0xA3 輕量更新），
            // 避免 ClassicUO 每次收到 0x11 都整包覆寫狀態面板而打斷 Gump 點擊／雙擊。
            let panel_fingerprint = status_panel_fingerprint(&status_pkt);
            let panel_unchanged = last_status_panel
                .as_deref()
                .is_some_and(|last_panel| last_panel.fingerprint == panel_fingerprint);
            if panel_unchanged {
                continue;
            }
            match last_status_panel {
                Some(mut slot) => slot.fingerprint = panel_fingerprint,
                None => {
                    commands.entity(entity).insert(LastSentStatusPanel {
                        fingerprint: panel_fingerprint,
                    });
                }
            }
            let _ = bridge.send_event(
                link.session_id,
                EcsToNetEvent::SendRawPacket(status_pkt.encode()),
            );
        }
    }
}

/// 計算 `0x11` 完整狀態面板的欄位指紋（刻意排除生命／耐力／魔力現值與上限）
pub(crate) fn status_panel_fingerprint(
    pkt: &crate::network::packets::server::StatusBarInfoPacket,
) -> Vec<u8> {
    let mut clone = pkt.clone();
    clone.hp = 0;
    clone.max_hp = 1;
    clone.stamina = 0;
    clone.max_stamina = 0;
    clone.mana = 0;
    clone.max_mana = 0;
    clone.encode()
}

#[allow(clippy::too_many_arguments)]
fn handle_player_enter_world_in_world(
    world: &mut World,
    session_id: SessionId,
    account: String,
    character_name: String,
    player_serial: u32,
    player_entity_id: u64,
    x: u16,
    y: u16,
    z: i8,
    map_id: u8,
    facing: u8,
    profile: PlayerInitProfile,
) {
    let (session_exists, prev_session_entity) = match world.get_resource::<EcsNetworkBridge>() {
        Some(bridge) => match bridge.session_entry(session_id) {
            Some(entry) => (true, entry.ecs_entity),
            None => (false, None),
        },
        None => return,
    };

    if !session_exists {
        warn!(
            "⚠️ 收到尚未註冊或已離線會話 {} 的 PlayerEnterWorld 命令 ({})",
            session_id, character_name
        );
        return;
    }

    if let Some(old_entity) = prev_session_entity {
        despawn_player_entity_and_notify(world, old_entity, Some(player_serial));
    }

    // 清除該會話尚未處理的殘留移動命令，避免重登進場時觸發序號錯亂或回彈
    if let Some(mut move_queue) = world.get_resource_mut::<MoveCommandQueue>() {
        move_queue.clear_session(session_id);
    }

    // 新會話進世界時清除殘留的復活邀請／收費封鎖，確保首次治療師詢問不被舊狀態阻擋。
    crate::core::ecs::systems::resurrection::clear_resurrection_state_for_player(
        world,
        player_serial,
        None,
    );

    let existing_serial_entity = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(player_serial));
    if let Some(old_entity) = existing_serial_entity {
        // 僅銷毀先前的「玩家」實體（重複登入等情況）；絕不誤殺已生成的 NPC／其他實體，
        // 否則刷怪點生成的怪物會因序列號碰撞（自 1 起配給）被登入流程銷毀。
        if world.get::<Player>(old_entity).is_some() {
            despawn_player_entity_and_notify(world, old_entity, Some(player_serial));
        } else {
            warn!(
                "⚠️ 序列號 {} 已被非玩家實體 {:?} 佔用，跳過銷毀（避免誤殺 NPC）",
                player_serial, old_entity
            );
        }
    }

    let (valid_map_id, default_width, default_height) = resolve_map_dimensions(map_id);
    let (map_width, map_height) = world
        .get_resource::<SharedAssetManager>()
        .and_then(|assets| assets.terrain_map_dimensions(valid_map_id))
        .unwrap_or((default_width, default_height));
    let clamped_x = x.min(map_width.saturating_sub(1));
    let clamped_y = y.min(map_height.saturating_sub(1));
    // 登入落腳點校準：z 埋地／阻擋格時自動修正，必要時改用 1～2 格內的可站立格
    let (clamped_x, clamped_y, resolved_z) = world
        .get_resource::<SharedAssetManager>()
        .filter(|assets| assets.has_terrain_map(valid_map_id))
        .map(|assets| assets.resolve_login_position(valid_map_id, clamped_x, clamped_y, z))
        .unwrap_or((clamped_x, clamped_y, z));
    if resolved_z != z {
        debug!(
            "🧭 玩家 {} 出生高度已依真實地形校正: ({}, {}, map={}) z={} -> {}",
            character_name, clamped_x, clamped_y, valid_map_id, z, resolved_z
        );
    }
    let clean_facing = facing & 0x07;
    let char_appearance = profile.appearance;

    let mut movement = Movement::new(i32::from(clamped_x), i32::from(clamped_y), 2.0);
    movement.map_id = u16::from(valid_map_id);
    movement.direction = Some(Direction::from_angle(clean_facing));

    let mut player_comp = Player::with_creation_stats(
        &account,
        &character_name,
        player_serial,
        profile.strength,
        profile.dexterity,
        profile.intelligence,
        profile.skills.clone(),
    );
    player_comp.hit_points = profile.hit_points;
    player_comp.max_hit_points = profile.max_hit_points;
    player_comp.stamina = profile.stamina;
    player_comp.max_stamina = profile.max_stamina;
    player_comp.mana = profile.mana;
    player_comp.max_mana = profile.max_mana;
    player_comp.backpack_capacity = profile.max_weight;
    player_comp.set_tithing_points(profile.tithing_points);
    player_comp.set_karma(profile.karma);
    player_comp.set_fame(profile.fame);

    let initial_notoriety = crate::core::ecs::systems::notoriety::compute_player_notoriety(
        &player_comp,
        crate::core::ecs::systems::notoriety::DEFAULT_MURDER_COUNT_THRESHOLD,
    )
    .as_u8();
    let appearance = UoAppearance {
        body_type: char_appearance.body_type,
        hue: char_appearance.resolved_skin_hue(),
        status_flags: 0x00,
        notoriety: initial_notoriety,
    };

    let combat_bundle = CombatantBundle {
        combat_stats: CombatStats {
            strength: profile.strength,
            dexterity: profile.dexterity,
            intelligence: profile.intelligence,
            hit_points: profile.hit_points,
            max_hit_points: profile.max_hit_points,
            mana: profile.mana,
            max_mana: profile.max_mana,
            stamina: profile.stamina,
            max_stamina: profile.max_stamina,
            ..Default::default()
        },
        combat_state: CombatState::default(),
        combatant: Combatant,
    };
    let inventory_comp = Inventory::new(125, profile.max_weight);
    let skill_set = build_skill_set(&profile.skills);
    let player_profile = match profile.profile_body {
        Some(body) => PlayerProfile { body },
        None => PlayerProfile::default(),
    };
    let persisted_items = profile.items;
    let restored_dead = profile.hit_points == 0;

    let (
        init_hp,
        init_max_hp,
        init_stamina,
        init_max_stamina,
        init_mana,
        init_max_mana,
        init_str,
        init_dex,
        init_int,
    ) = (
        player_comp.hit_points,
        player_comp.max_hit_points,
        player_comp.stamina,
        player_comp.max_stamina,
        player_comp.mana,
        player_comp.max_mana,
        player_comp.strength,
        player_comp.dexterity,
        player_comp.intelligence,
    );

    let init_tithing_points = player_comp.tithing_points();

    let ecs_entity = world
        .spawn((
            Transform::new(
                Vec3::new(
                    f32::from(clamped_x),
                    f32::from(clamped_y),
                    f32::from(resolved_z),
                ),
                valid_map_id,
                clean_facing,
            ),
            player_comp,
            Mobile::default(),
            movement,
            NetworkSync::default(),
            NetworkSerial::persistent(player_serial),
            SessionLink {
                session_id,
                player_serial,
                persistent_entity_id: player_entity_id,
            },
            appearance,
            char_appearance,
            // 登入時移動序號嚴格從 0 開始
            UoMoveSequence {
                expected_sequence: 0,
                last_ack_sequence: None,
            },
            combat_bundle,
            inventory_comp,
            skill_set,
            player_profile,
            crate::core::ecs::systems::virtues::PlayerVirtues::default(),
        ))
        .id();

    // `GM-01`：權限與 GM 旗標獨立插入，避免 spawn bundle 超過 15 個組件上限
    world.entity_mut(ecs_entity).insert(AccessControl {
        access_level: profile.access_level,
        is_invulnerable: profile.is_invulnerable,
        is_hidden: profile.is_hidden,
        is_noclip: false,
    });

    // 以 0 生命值還原的角色在死亡當下已生成過屍體（`CorpseSpawnedOnDeath` 僅存在於
    // 該次連線的實體上）。重登時補回標記，避免 `player_corpse_death_system` 再次生成屍體。
    if restored_dead {
        world
            .entity_mut(ecs_entity)
            .insert(crate::core::item_network::CorpseSpawnedOnDeath);
    }

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
        && !mapping.register_entity_with_serial(ecs_entity, player_serial)
    {
        warn!(
            "⚠️ 登記玩家實體 {:?} 序列號 0x{:08X} 至 EntityMappingManager 失敗",
            ecs_entity, player_serial
        );
    }

    let starter_equipment = match persisted_items {
        Some(saved_items) => crate::core::item_network::restore_player_equipment(
            world,
            ecs_entity,
            player_serial,
            &saved_items,
        ),
        None => {
            let equipped = crate::core::item_network::spawn_starter_equipment(
                world,
                ecs_entity,
                player_serial,
                &char_appearance,
            );
            persist_player_entity_non_blocking(world, ecs_entity);
            equipped
        }
    };
    // 登入／重連時清除殘留 Holding：舊連線中斷留下的游標抓取物品先歸位，
    // 避免殘留 `ItemLocation::Carried` 讓後續 `0x07` 全被 ALREADY_HOLDING 拒絕。
    crate::core::item_network::reset_holding_state_on_login(world, ecs_entity, player_serial);
    let (init_weight, init_max_weight) = world
        .get::<Inventory>(ecs_entity)
        .map_or((0, profile.max_weight), |inv| {
            (inv.current_weight, inv.max_weight)
        });
    // 套用變身／外覆蓋後的有效身體與染色，供下發 0x20 DrawPlayer / 0x78 DrawObject 使用
    let (self_body, self_hue) = effective_appearance(world, ecs_entity, &appearance);

    info!(
        "🌍 ECS 已生成玩家實體: {} character={} (account={}, serial=0x{:08X}, ecs={:?}, persistent_id={}, pos=({}, {}, {}), map={}, facing={})",
        session_id,
        character_name,
        account,
        player_serial,
        ecs_entity,
        player_entity_id,
        clamped_x,
        clamped_y,
        resolved_z,
        valid_map_id,
        clean_facing
    );

    // 收集同地圖視野內的其他在線玩家快照，以便發送雙向可見性同步封包
    let mut nearby_players = Vec::new();
    {
        let mut query = world
            .query_filtered::<(Entity, &Transform, &SessionLink, &UoAppearance), With<Player>>();
        for (other_entity, other_transform, other_link, other_appearance) in query.iter(world) {
            if other_entity == ecs_entity || other_transform.map_id != valid_map_id {
                continue;
            }
            let other_x = other_transform.position.x.round() as i32;
            let other_y = other_transform.position.y.round() as i32;
            if is_within_aoi(
                i32::from(clamped_x),
                i32::from(clamped_y),
                other_x,
                other_y,
                DEFAULT_AOI_VIEW_RADIUS,
            ) {
                let other_z = other_transform
                    .position
                    .z
                    .round()
                    .clamp(f32::from(i8::MIN), f32::from(i8::MAX))
                    as i8;
                nearby_players.push((
                    other_entity,
                    other_link.session_id,
                    other_link.player_serial,
                    other_x.clamp(0, i32::from(u16::MAX)) as u16,
                    other_y.clamp(0, i32::from(u16::MAX)) as u16,
                    other_z,
                    other_transform.facing & 0x07,
                    *other_appearance,
                ));
            }
        }
    }
    let diplomacy_overrides_murderer = world
        .get_resource::<crate::core::ecs::systems::notoriety::NotorietyConfig>()
        .is_some_and(|c| c.guild_diplomacy_overrides_murderer);
    let nearby_players_with_items: Vec<_> = nearby_players
        .into_iter()
        .map(|(e, sid, serial, ox, oy, oz, ofacing, app)| {
            let items = crate::core::item_network::equipped_items_for(world, e);
            let (body, hue) = effective_appearance(world, e, &app);
            let other_name = resolve_mobile_protocol_name(world, e);
            let relation_new_to_other = world.get_resource::<guild::GuildService>().map_or(
                crate::core::ecs::systems::notoriety::GuildNotorietyRelation::None,
                |service| service.player_notoriety_relation(player_serial, serial),
            );
            let other_notoriety_for_new =
                crate::core::ecs::systems::notoriety::Notoriety::from_u8(app.notoriety)
                    .map(|base| {
                        crate::core::ecs::systems::notoriety::compute_notoriety_with_guild(
                            base,
                            relation_new_to_other,
                            diplomacy_overrides_murderer,
                        )
                        .as_u8()
                    })
                    .unwrap_or(app.notoriety);
            let new_notoriety_for_other =
                crate::core::ecs::systems::notoriety::Notoriety::from_u8(appearance.notoriety)
                    .map(|base| {
                        crate::core::ecs::systems::notoriety::compute_notoriety_with_guild(
                            base,
                            relation_new_to_other,
                            diplomacy_overrides_murderer,
                        )
                        .as_u8()
                    })
                    .unwrap_or(appearance.notoriety);
            (
                sid,
                serial,
                ox,
                oy,
                oz,
                ofacing,
                app,
                body,
                hue,
                items,
                other_name,
                other_notoriety_for_new,
                new_notoriety_for_other,
            )
        })
        .collect();

    let init_status_packet = build_status_bar_packet(world, ecs_entity, player_serial, true);
    let init_stats = world.get::<CombatStats>(ecs_entity).cloned();
    let bank_info = world
        .get::<crate::core::item_network::BankBox>(ecs_entity)
        .copied();
    if let Ok(mut entity_mut) = world.get_entity_mut(ecs_entity) {
        // 登入下發完整 0x11 後即記錄面板指紋，後續同值刷新不再重送
        if let Some(pkt) = init_status_packet.as_ref() {
            entity_mut.insert(LastSentStatusPanel {
                fingerprint: status_panel_fingerprint(pkt),
            });
        }
        // 以本次登入狀態作為輕量同步基準，避免同一 Tick 重複下發 0xA1 / 0xA3
        if let Some(stats) = init_stats {
            entity_mut.insert(LastSyncedHealth {
                hp: stats.hit_points,
                max_hp: stats.max_hit_points,
            });
            entity_mut.insert(LastSyncedVitals {
                stamina: stats.stamina,
                max_stamina: stats.max_stamina,
                mana: stats.mana,
                max_mana: stats.max_mana,
            });
        }
        if bank_info.is_some() {
            entity_mut.insert(crate::core::item_network::BankBoxEquipSynced);
        }
    }
    let init_status_raw = init_status_packet.map(|pkt| pkt.encode());

    let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() else {
        return;
    };

    let display_name = character_name.clone();
    let self_protocol_name = resolve_mobile_protocol_name_with_npc(
        None,
        Some(display_name.as_str()),
        None,
        None,
        None,
        true,
    );
    if let Some(unexpected_old) = bridge.bind_player_entity(
        session_id,
        ecs_entity,
        account,
        character_name,
        player_serial,
        player_entity_id,
    ) {
        debug!(
            "🔄 會話 {} 重新綁定玩家實體 {:?}（先前 {:?}）",
            session_id, ecs_entity, unexpected_old
        );
    }

    // 依 UO 協議標準順序送出進遊戲初始化封包給玩家連線
    let mut init_events = vec![
        EcsToNetEvent::SendPacket(UoPacket::VersionOk),
        EcsToNetEvent::SendPacket(UoPacket::Features),
        EcsToNetEvent::SendPacket(UoPacket::MapLocation {
            serial: player_serial,
            x: clamped_x,
            y: clamped_y,
            z: i16::from(resolved_z) as u16,
            body_type: self_body,
            direction: clean_facing,
            map_width,
            map_height,
        }),
        EcsToNetEvent::SendPacket(UoPacket::MapIndexes {
            indexes: vec![0, 1, 2, 3, 4, 5],
            current_map: valid_map_id,
        }),
        EcsToNetEvent::SendPacket(UoPacket::Season {
            season: MapFacet::default_season_for_map_id(valid_map_id),
        }),
        EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
            serial: player_serial,
            body_type: self_body,
            hue: self_hue,
            status_flags: appearance.status_flags,
            x: clamped_x,
            y: clamped_y,
            direction: clean_facing,
            z: resolved_z,
        }),
        EcsToNetEvent::SendPacket(UoPacket::DrawObject {
            serial: player_serial,
            body_type: self_body,
            x: clamped_x,
            y: clamped_y,
            z: resolved_z,
            direction: clean_facing,
            hue: self_hue,
            status_flags: appearance.status_flags,
            notoriety: appearance.notoriety,
            items: starter_equipment.clone(),
        }),
        EcsToNetEvent::SendPacket(mobile_opl_info_packet(player_serial, &self_protocol_name)),
    ];
    let status_event = match init_status_raw {
        Some(raw) => EcsToNetEvent::SendRawPacket(raw),
        None => EcsToNetEvent::SendRawPacket(
            crate::network::packets::server::StatusBarInfoPacket {
                serial: player_serial,
                name: display_name,
                hp: init_hp,
                max_hp: init_max_hp,
                flag: crate::network::packets::server::StatusBarFlag::KrSa,
                female: char_appearance.female,
                stamina: init_stamina,
                max_stamina: init_max_stamina,
                mana: init_mana,
                max_mana: init_max_mana,
                strength: init_str,
                dexterity: init_dex,
                intelligence: init_int,
                weight: init_weight,
                max_weight: init_max_weight,
                race: char_appearance.race,
                tithing_points: init_tithing_points,
                ..crate::network::packets::server::StatusBarInfoPacket::default()
            }
            .encode(),
        ),
    };
    init_events.extend([
        status_event,
        EcsToNetEvent::SendPacket(UoPacket::UpdateStamina {
            serial: player_serial,
            max_stamina: init_max_stamina,
            stamina: init_stamina,
        }),
        EcsToNetEvent::SendPacket(UoPacket::LoginComplete),
    ]);

    // ClassicUO 的 0x2E EquipItem 處理開頭為 `if (!world.InGame) return;`，
    // 因此背包綁定（Layer 0x15）必須排在 0x55 LoginComplete 之後，否則會被客戶端靜默丟棄，
    // 導致 `World.Player.FindItemByLayer(Layer.Backpack)` 為 null 而 Inventory 按鈕無反應。
    if let Some(bp) = starter_equipment
        .iter()
        .find(|equip| equip.layer == crate::core::item_network::layer::BACKPACK)
    {
        init_events.push(EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
            item_serial: bp.serial,
            item_id: bp.item_id,
            layer: bp.layer,
            parent_serial: player_serial,
            hue: bp.hue,
        }));
    }

    if let Some(bank) = bank_info {
        init_events.push(EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
            item_serial: bank.serial,
            item_id: crate::core::item_network::ITEM_ID_BANK_BOX,
            layer: crate::core::item_network::layer::BANK_BOX,
            parent_serial: player_serial,
            hue: 0,
        }));
    }

    init_events.push(EcsToNetEvent::PlayerEnteredWorld {
        session_id,
        player_serial,
        player_entity_id,
    });

    for event in init_events {
        if let Err(e) = bridge.send_event(session_id, event) {
            warn!("⚠️ 發送進遊戲初始化事件給 {} 失敗: {}", session_id, e);
            break;
        }
    }

    // 與視野內其他在線玩家交換 UpdateMobile (0x77) 與 DrawObject (0x78)
    for (
        other_sid,
        other_serial,
        ox,
        oy,
        oz,
        ofacing,
        other_app,
        other_body,
        other_hue,
        other_items,
        other_name,
        other_notoriety_for_new,
        new_notoriety_for_other,
    ) in nearby_players_with_items
    {
        let send_other_to_new = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial: other_serial,
                body_type: other_body,
                x: ox,
                y: oy,
                z: oz,
                direction: ofacing,
                hue: other_hue,
                status_flags: other_app.status_flags,
                notoriety: other_notoriety_for_new,
            }),
        );
        if send_other_to_new.is_ok()
            && let Some(entry) = bridge.session_entry_mut(session_id)
        {
            entry.visible_players.insert(other_serial);
        }
        let _ = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial: other_serial,
                body_type: other_body,
                x: ox,
                y: oy,
                z: oz,
                direction: ofacing,
                hue: other_hue,
                status_flags: other_app.status_flags,
                notoriety: other_notoriety_for_new,
                items: other_items,
            }),
        );
        let _ = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                serial: other_serial,
                name: other_name.clone(),
            }),
        );
        let _ = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(mobile_opl_info_packet(other_serial, &other_name)),
        );

        let send_new_to_other = bridge.send_event(
            other_sid,
            EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial: player_serial,
                body_type: self_body,
                x: clamped_x,
                y: clamped_y,
                z: resolved_z,
                direction: clean_facing,
                hue: self_hue,
                status_flags: appearance.status_flags,
                notoriety: new_notoriety_for_other,
            }),
        );
        if send_new_to_other.is_ok()
            && let Some(other_entry) = bridge.session_entry_mut(other_sid)
        {
            other_entry.visible_players.insert(player_serial);
        }
        let _ = bridge.send_event(
            other_sid,
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial: player_serial,
                body_type: self_body,
                x: clamped_x,
                y: clamped_y,
                z: resolved_z,
                direction: clean_facing,
                hue: self_hue,
                status_flags: appearance.status_flags,
                notoriety: new_notoriety_for_other,
                items: starter_equipment.clone(),
            }),
        );
        let _ = bridge.send_event(
            other_sid,
            EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse {
                serial: player_serial,
                name: self_protocol_name.clone(),
            }),
        );
        let _ = bridge.send_event(
            other_sid,
            EcsToNetEvent::SendPacket(mobile_opl_info_packet(player_serial, &self_protocol_name)),
        );
    }

    // 若登入點周邊區塊處於休眠狀態，立即觸發背景激活（避免須等待下一次低頻輪詢）
    crate::core::ecs::systems::zone_lifecycle::trigger_activation_on_teleport(
        world,
        valid_map_id,
        clamped_x,
        clamped_y,
    );

    // 補送視野內既有生態刷怪實體（0x78 + 0x77），避免登入後看不到已生成的怪物／NPC
    sync_visible_spawned_npcs_on_enter(world, session_id, clamped_x, clamped_y, valid_map_id);

    // 在 LoginComplete 切換 GameScene 後下發背包容器 (`0x24` + `0x3C`)，確保客戶端載入背包與其內容
    crate::core::item_network::send_player_backpack(world, session_id, ecs_entity, player_serial);

    // 補送視野內既有地面物品 (0x1A)
    crate::core::item_network::send_visible_ground_items(
        world,
        session_id,
        clamped_x,
        clamped_y,
        valid_map_id,
    );

    // 補送線上同隊成員的目前血量快照（0x2A），涵蓋跨視野隊友
    party::sync_party_health_snapshot(world, player_serial);

    // 登入進場同步完成後，依所在位面與區域下發當前天氣（地下城自動抑制）
    crate::core::ecs::systems::weather::send_weather_to_player(
        world,
        session_id,
        player_serial,
        valid_map_id,
        clamped_x,
        clamped_y,
    );
}

/// 建立 Tokio 網路層與 Bevy ECS 之間的有界非同步通道組
///
/// 若傳入容量為 0，將自動夾限為 1 以維持有界語意。
pub fn create_network_bridge(
    inbound_capacity: usize,
    outbound_capacity: usize,
) -> (NetToEcsSender, EcsNetworkBridge) {
    let bounded_inbound = inbound_capacity.max(1);
    let bounded_outbound = outbound_capacity.max(1);
    let (tx, rx) = mpsc::channel(bounded_inbound);

    let sender = NetToEcsSender {
        tx,
        next_session_id: Arc::new(AtomicU64::new(1)),
        outbound_capacity: bounded_outbound,
    };
    let bridge = EcsNetworkBridge::new(rx, DEFAULT_MAX_COMMANDS_PER_TICK);

    (sender, bridge)
}

/// 組隊系統（`0xBF` subcommand `0x0006`）：邀請、接受／拒絕、退出／踢除與成員表同步。
pub mod party;

/// 公會管理系統（`0xD7 0x0028` 與 `0xB1` Gump 回應）：成員／職位權限管理。
pub mod guild;

/// 聊天頻道系統（`0xB3` 指令 / `0xB2` 訊息）：頻道建立、加入／離開、廣播與斷線退頻。
pub mod chat;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::inventory::Container;

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    #[test]
    fn test_bridge_types_satisfy_send_sync_static() {
        assert_send_sync_static::<SessionId>();
        assert_send_sync_static::<SessionLink>();
        assert_send_sync_static::<UoAppearance>();
        assert_send_sync_static::<UoMoveSequence>();
        assert_send_sync_static::<NetToEcsCommand>();
        assert_send_sync_static::<EcsToNetEvent>();
        assert_send_sync_static::<NetToEcsSender>();
        assert_send_sync_static::<EcsNetworkBridge>();
    }

    #[test]
    fn test_inbound_backpressure_enforces_capacity_limit() {
        let (sender, mut bridge) = create_network_bridge(2, 4);
        assert_eq!(sender.max_capacity(), 2);

        let sid1 = sender.allocate_session_id();
        let sid2 = sender.allocate_session_id();
        let sid3 = sender.allocate_session_id();
        let (out1, _rx1) = sender.create_outbound_channel();
        let (out2, _rx2) = sender.create_outbound_channel();
        let (out3, _rx3) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");

        assert!(
            sender
                .try_send(NetToEcsCommand::SessionConnected {
                    session_id: sid1,
                    addr,
                    outbound_tx: out1,
                })
                .is_ok()
        );
        assert!(
            sender
                .try_send(NetToEcsCommand::SessionConnected {
                    session_id: sid2,
                    addr,
                    outbound_tx: out2,
                })
                .is_ok()
        );
        assert_eq!(
            sender.try_send(NetToEcsCommand::SessionConnected {
                session_id: sid3,
                addr,
                outbound_tx: out3,
            }),
            Err(BridgeError::QueueFull)
        );

        let processed = bridge.process_incoming_commands();
        assert_eq!(processed, 2);
        assert_eq!(bridge.active_session_count(), 2);
    }

    #[tokio::test]
    async fn test_outbound_backpressure_and_dead_session_cleanup() {
        let (sender, mut bridge) = create_network_bridge(8, 2);
        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("送出註冊命令應成功");
        assert_eq!(bridge.process_incoming_commands(), 1);
        assert_eq!(bridge.active_session_count(), 1);

        // SessionRegistered 已佔用 1 格出站容量，再送 1 筆即滿
        assert!(
            bridge
                .send_event(sid, EcsToNetEvent::Pong { seed: 1 })
                .is_ok()
        );
        assert_eq!(
            bridge.send_event(sid, EcsToNetEvent::Pong { seed: 2 }),
            Err(BridgeError::OutboundFull(sid))
        );
        assert_eq!(bridge.stats().events_dropped_backpressure, 1);

        // 讀出既有的兩筆事件
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SessionRegistered { .. })
        ));
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::Pong { seed: 1 })
        ));

        // 關閉接收端後再次發送應回傳 OutboundClosed 並自動移除死會話
        drop(out_rx);
        assert_eq!(
            bridge.send_event(sid, EcsToNetEvent::Pong { seed: 3 }),
            Err(BridgeError::OutboundClosed(sid))
        );
        assert_eq!(bridge.active_session_count(), 0);
        assert_eq!(bridge.stats().events_dropped_closed, 1);
    }

    #[tokio::test]
    async fn test_player_enter_world_and_ping_roundtrip() {
        let (sender, mut bridge) = create_network_bridge(16, 16);
        let sid = sender.allocate_session_id();
        let (out_tx, mut out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");

        sender
            .send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .await
            .expect("註冊命令應成功");
        sender
            .send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc".to_string(),
                character_name: "Arthur".to_string(),
                player_serial: 42,
                player_entity_id: 42,
                x: 1496,
                y: 1628,
                z: 10,
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .await
            .expect("進世界命令應成功");
        sender
            .send(NetToEcsCommand::Ping {
                session_id: sid,
                seed: 7,
            })
            .await
            .expect("Ping 命令應成功");

        assert_eq!(bridge.process_incoming_commands(), 3);
        assert_eq!(bridge.in_world_player_count(), 1);
        let entry = bridge.session_entry(sid).expect("應有會話紀錄");
        assert_eq!(entry.character_name.as_deref(), Some("Arthur"));
        assert_eq!(entry.player_serial, Some(42));

        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::SessionRegistered { session_id }) if session_id == sid
        ));
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::PlayerEnteredWorld {
                player_serial: 42,
                player_entity_id: 42,
                ..
            })
        ));
        assert!(matches!(
            out_rx.recv().await,
            Some(EcsToNetEvent::Pong { seed: 7 })
        ));
    }

    fn setup_world() -> (World, NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        (world, sender)
    }

    fn join(
        world: &mut World,
        sender: &NetToEcsSender,
        serial: u32,
        x: u16,
        y: u16,
    ) -> (SessionId, mpsc::Receiver<EcsToNetEvent>) {
        let sid = sender.allocate_session_id();
        let (out_tx, out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: format!("acc{serial}"),
                character_name: format!("P{serial}"),
                player_serial: serial,
                player_entity_id: u64::from(serial),
                x,
                y,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(world);
        (sid, out_rx)
    }

    fn drain(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<EcsToNetEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// 觸發玩家實體的 `CombatStats` 變更（登入流程未必會寫入該元件，
    /// 因此測試以寫回同一數值的方式確保 Bevy 將實體標記為 `Changed<CombatStats>`）。
    fn mark_player_stats_changed(world: &mut World, serial: u32) {
        let Some(entity) = world.resource::<EntityMappingManager>().get_entity(serial) else {
            return;
        };
        // 先補上同步基準，再改動血量，模擬「登入後才發生變更」的真實時序；
        // 否則新插入的 `LastSyncedHealth` 會讓同步系統認為數值僅為初始狀態。
        if world.get::<LastSyncedHealth>(entity).is_none()
            && let Some(stats) = world.get::<CombatStats>(entity)
        {
            let baseline = LastSyncedHealth {
                hp: stats.hit_points,
                max_hp: stats.max_hit_points,
            };
            world.entity_mut(entity).insert(baseline);
        }
        if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
            stats.hit_points = stats.hit_points.saturating_sub(1);
        }
    }

    fn status_0x11_events(events: &[EcsToNetEvent]) -> Vec<Vec<u8>> {
        events
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendRawPacket(raw) if raw.len() == 121 && raw[0] == 0x11 => {
                    Some(raw.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// 狀態面板去重：角色僅自然回血（HP／耐力變動、面板欄位不變）時，
    /// 只允許 `0xA1` / `0xA3` 輕量更新，不得重送整包 `0x11`（避免 ClassicUO 狀態 Gump 被重建）。
    #[test]
    fn test_status_panel_dedup_skips_repeated_0x11_when_only_vitals_change() {
        use crate::core::ecs::systems::inventory::{Container, Equipment};
        use crate::core::item_network::{ITEM_ID_GOLD, PlayerEquipment};
        use bevy_ecs::schedule::Schedule;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x0303, 100, 100);
        drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x0303)
            .expect("應有玩家實體");

        // 掛上背包與金幣，確保面板金幣欄位固定為 100（不因背包重建而抖動）
        let bp = world
            .spawn((
                crate::core::ecs::components::Item {
                    item_id: 0x0E75,
                    ..crate::core::ecs::components::Item::default()
                },
                Container::default(),
            ))
            .id();
        let gold_item = world
            .spawn(crate::core::ecs::components::Item {
                item_id: ITEM_ID_GOLD,
                amount: 100,
                ..crate::core::ecs::components::Item::default()
            })
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(gold_item);
        if let Some(mut container) = world.get_mut::<Container>(bp) {
            container.items.push(gold_item);
        }
        if let Some(mut peq) = world.get_mut::<PlayerEquipment>(player) {
            peq.backpack_entity = Some(bp);
        }
        world.entity_mut(player).insert(Equipment::default());

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_health_sync_system);

        // 第一次：血量下降 → 0xA1，且面板欄位（無 HP）不變，仍不應重送 0x11
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.hit_points = stats.max_hit_points.saturating_sub(5);
        }
        schedule.run(&mut world);
        let events = drain(&mut rx);
        assert!(
            events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial, .. }) if *serial == 0x0303
            )),
            "血量變動應下發 0xA1 輕量更新"
        );
        assert_eq!(
            status_0x11_events(&events).len(),
            0,
            "僅血量變動不得重送整包 0x11 狀態面板"
        );

        // 第二次：自然回復耐力 → 0xA3，仍不得重送 0x11
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.stamina = stats.stamina.saturating_add(3);
            stats.hit_points = stats.hit_points.saturating_add(1);
        }
        schedule.run(&mut world);
        let events = drain(&mut rx);
        assert!(
            events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateStamina { serial, .. }) if *serial == 0x0303
            )),
            "耐力變動應下發 0xA3 輕量更新"
        );
        assert_eq!(
            status_0x11_events(&events).len(),
            0,
            "耐力／回血變動不得重送整包 0x11 狀態面板"
        );

        // 第三次：一般 Tick 推進但數值未變 → 兩種輕量封包都不應重送
        schedule.run(&mut world);
        let idle = drain(&mut rx);
        assert!(
            idle.is_empty(),
            "數值未變化時不得再下發任何血量／耐力封包，實際 {:?}",
            idle.len()
        );

        // 第四次：法力變動 → 只走 0xA2，仍不得重送 0x11
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            // 以位元翻轉確保數值必定改變（登入初始法力可能為 0，saturating_sub 會維持 0）
            stats.mana ^= 1;
        }
        schedule.run(&mut world);
        let mana_events = drain(&mut rx);
        assert!(
            mana_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMana { serial, .. }) if *serial == 0x0303
            )),
            "法力變動應下發 0xA2 輕量更新"
        );
        assert!(
            !mana_events
                .iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::UpdateStamina { .. }))),
            "僅法力變動時不得改送 0xA3 耐力封包"
        );
        assert_eq!(
            status_0x11_events(&mana_events).len(),
            0,
            "法力變動不得重送整包 0x11 狀態面板"
        );

        // 第五次：金幣實際變動 → 允許（且僅允許）一次含新金幣值的 0x11
        if let Some(mut item) = world.get_mut::<crate::core::ecs::components::Item>(gold_item) {
            item.amount = 250;
        }
        // 金幣數量變動但背包容器未改動時，Be-ECS 不會把背包實體標記為 Changed；
        // 主動刷新（穿脫裝備等）會直接重建面板，因此此處以抬手動刷新模擬真實變動時機。
        send_player_status_bar_refresh(&mut world, sid, player, 0x0303);
        let changed = drain(&mut rx);
        let panels = status_0x11_events(&changed);
        assert_eq!(panels.len(), 1, "金幣實際變動應恰好重發一次 0x11");
        assert_eq!(
            u32::from_be_bytes([panels[0][58], panels[0][59], panels[0][60], panels[0][61]]),
            250,
            "重發的 0x11 應帶出最新金幣值"
        );
    }

    /// 主動刷新（穿脫裝備、進入戰鬥等）在面板欄位完全一致時不得重複下發 0x11
    #[test]
    fn test_status_bar_refresh_is_deduplicated_when_panel_unchanged() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x0404, 100, 100);
        drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x0404)
            .expect("應有玩家實體");

        // 清除登入時記錄的面板指紋，模擬穿脫裝備後的主動刷新
        world.entity_mut(player).remove::<LastSentStatusPanel>();

        send_player_status_bar_refresh(&mut world, sid, player, 0x0404);
        assert_eq!(
            status_0x11_events(&drain(&mut rx)).len(),
            1,
            "首次刷新應下發一次完整 0x11"
        );

        // 同值狀態下再次刷新：必須被去重
        send_player_status_bar_refresh(&mut world, sid, player, 0x0404);
        assert_eq!(
            status_0x11_events(&drain(&mut rx)).len(),
            0,
            "面板欄位未變動時不得重複下發 0x11"
        );

        // 真實變動（金幣）才允許再送
        let gold_item = world
            .spawn(crate::core::ecs::components::Item {
                item_id: crate::core::item_network::ITEM_ID_GOLD,
                amount: 7,
                ..crate::core::ecs::components::Item::default()
            })
            .id();
        let bp = world
            .get::<crate::core::item_network::PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity);
        if let Some(bp) = bp
            && let Some(mut container) =
                world.get_mut::<crate::core::ecs::systems::inventory::Container>(bp)
        {
            container.items.push(gold_item);
        }
        send_player_status_bar_refresh(&mut world, sid, player, 0x0404);
        assert_eq!(
            status_0x11_events(&drain(&mut rx)).len(),
            1,
            "金幣實際變動後刷新應重新下發 0x11"
        );
    }

    #[test]
    fn test_speech_broadcast_only_reaches_nearby_players() {
        let (mut world, sender) = setup_world();
        let (a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, mut rx_b) = join(&mut world, &sender, 2, 105, 100);
        let (_c, mut rx_c) = join(&mut world, &sender, 3, 500, 500);
        drain(&mut rx_a);
        drain(&mut rx_b);
        drain(&mut rx_c);

        sender
            .try_send(NetToEcsCommand::PlayerSpeech {
                session_id: a,
                speaker_serial: 1,
                speech_type: 0,
                hue: 0x34,
                font: 3,
                language: String::new(),
                text: "hello".to_string(),
                keywords: Vec::new(),
                unicode: false,
            })
            .expect("語音命令應成功");
        process_network_commands_in_world(&mut world);

        let has_ascii = |evs: &[EcsToNetEvent]| {
            evs.iter().any(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MessageAscii { serial: 1, text, .. })
                        if text == "hello"
                )
            })
        };
        assert!(has_ascii(&drain(&mut rx_a)), "說話者本人應收到回音");
        assert!(has_ascii(&drain(&mut rx_b)), "範圍內玩家應收到語音");
        assert!(!has_ascii(&drain(&mut rx_c)), "範圍外玩家不應收到語音");
    }

    #[test]
    fn test_unicode_speech_and_whisper_range() {
        let (mut world, sender) = setup_world();
        let (a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, mut rx_b) = join(&mut world, &sender, 2, 105, 100);
        drain(&mut rx_a);
        drain(&mut rx_b);

        sender
            .try_send(NetToEcsCommand::PlayerSpeech {
                session_id: a,
                speaker_serial: 1,
                speech_type: 0x08, // Whisper：範圍 2 格，5 格外聽不到
                hue: 0,
                font: 3,
                language: "ENU".to_string(),
                text: "psst".to_string(),
                keywords: Vec::new(),
                unicode: true,
            })
            .expect("語音命令應成功");
        process_network_commands_in_world(&mut world);

        assert!(drain(&mut rx_a).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { .. })
        )));
        assert!(drain(&mut rx_b).is_empty());
    }

    #[test]
    fn test_attack_resolves_damage_and_syncs_health() {
        use crate::core::ecs::systems::combat::combat_attack_system;
        use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule};

        let (mut world, sender) = setup_world();
        let (a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, mut rx_b) = join(&mut world, &sender, 2, 101, 100);
        drain(&mut rx_a);
        drain(&mut rx_b);

        sender
            .try_send(NetToEcsCommand::PlayerAttackRequest {
                session_id: a,
                attacker_serial: 1,
                target_serial: 2,
            })
            .expect("攻擊命令應成功");
        process_network_commands_in_world(&mut world);

        let attacker = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有攻擊者");
        let target = world
            .resource::<EntityMappingManager>()
            .get_entity(2)
            .expect("應有目標");
        assert_eq!(
            world.get::<AttackTarget>(attacker).map(|t| t.target),
            Some(target)
        );

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_health_sync_system.after(combat_attack_system));
        schedule.add_systems(combat_attack_system);

        for _ in 0..200 {
            if let Some(mut st) = world.get_mut::<CombatState>(attacker) {
                st.last_attack_time = std::time::Instant::now() - Duration::from_secs(5);
            }
            schedule.run(&mut world);
            if world
                .get::<CombatStats>(target)
                .is_some_and(|s| s.hit_points < s.max_hit_points)
            {
                break;
            }
        }
        schedule.run(&mut world);

        let hp = world.get::<CombatStats>(target).map(|s| s.hit_points);
        let max_hp = world.get::<CombatStats>(target).map(|s| s.max_hit_points);
        assert!(
            matches!((hp, max_hp), (Some(h), Some(m)) if h < m),
            "目標應已受傷"
        );

        let evs_b = drain(&mut rx_b);
        assert!(evs_b.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial: 2, .. })
        )));
        // 狀態面板去重：若登入已下發完整 0x11，受擊只允許 0xA1 輕量更新，
        // 不得重送整包 0x11（ClassicUO 會覆寫狀態面板並打斷 Gump 互動）。
        let panel_resends = evs_b
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendRawPacket(raw)
                        if raw.len() == 121
                            && raw[0] == 0x11
                            && raw[42] == 0x06
                            && u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]) == 2
                )
            })
            .count();
        let had_initial_panel = world.get::<LastSentStatusPanel>(target).is_some();
        assert!(
            had_initial_panel == (panel_resends == 0),
            "未登入下發 0x11 前才可補送一次面板；已下發後不得重送，實際重送次數 {panel_resends}"
        );
        let evs_a = drain(&mut rx_a);
        assert!(evs_a.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial: 2, .. })
        )));
    }

    #[test]
    fn test_monster_health_sync_broadcasts_0xa1_to_aoi_players() {
        let (mut world, sender) = setup_world();
        let (_sess_near, mut rx_near) = join(&mut world, &sender, 1, 105, 105);
        let (_sess_far, mut rx_far) = join(&mut world, &sender, 2, 500, 500);
        let _ = drain(&mut rx_near);
        let _ = drain(&mut rx_far);

        let monster_serial = 0x0000_9999u32;
        let monster = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
                Transform {
                    position: Vec3::new(100.0, 100.0, 0.0),
                    map_id: 0,
                    ..Default::default()
                },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(monster, monster_serial);

        let mut schedule = bevy_ecs::schedule::Schedule::default();
        schedule.add_systems(combat_health_sync_system);

        // 模擬怪物受擊扣血 40
        if let Some(mut stats) = world.get_mut::<CombatStats>(monster) {
            stats.take_damage(40);
        }
        schedule.run(&mut world);

        let evs_near = drain(&mut rx_near);
        assert!(evs_near.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                serial: 0x0000_9999,
                max_hp: 100,
                hp: 60,
            })
        )));
        let evs_far = drain(&mut rx_far);
        assert!(
            !evs_far.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial: 0x0000_9999,
                    ..
                })
            )),
            "視野外玩家不應收到怪物血條更新"
        );
    }

    #[test]
    fn test_attack_rejected_when_out_of_range_or_self() {
        let (mut world, sender) = setup_world();
        let (a, _rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, _rx_b) = join(&mut world, &sender, 2, 900, 900);
        for target in [1u32, 2u32] {
            sender
                .try_send(NetToEcsCommand::PlayerAttackRequest {
                    session_id: a,
                    attacker_serial: 1,
                    target_serial: target,
                })
                .expect("攻擊命令應成功");
        }
        process_network_commands_in_world(&mut world);
        let attacker = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有攻擊者");
        assert!(world.get::<AttackTarget>(attacker).is_none());
    }

    fn spawn_test_spawner(world: &mut World, x: f32, y: f32) -> Entity {
        use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent};

        world
            .spawn((
                Transform::new(Vec3::new(x, y, 0.0), 0, 0),
                SpawnerComponent::new(
                    "test_spawn",
                    vec![SpawnEntry {
                        body_id: 9,
                        name: "Dog".to_string(),
                        hue: 0,
                        equipment: Vec::new(),
                        ..SpawnEntry::default()
                    }],
                    1,
                    0,
                    0,
                    0,
                ),
            ))
            .id()
    }

    /// 於測試世界補上世界級平坦資產，隔離全域 `script_assets()` 對刷怪落點取樣的汙染。
    ///
    /// `pick_spawn_position` 在缺少 `SharedAssetManager` 資源時會退回全域
    /// 資產（其他法術／腳本測試常設為 64x64 小地圖），導致 (100,100) 等測試
    /// 座標取樣失敗而完全不生成 NPC。補上本地資產後，落點解析與生產環境
    /// 「進世界必有資產」一致。
    fn install_flat_test_assets(world: &mut World) {
        use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
        let terrain = MemoryTerrain::new().with_flat_map(0, 256, 256, 0);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(terrain)));
    }

    #[test]
    fn test_spawner_npc_broadcasts_draw_object_to_nearby_players() {
        let (mut world, sender) = setup_world();
        install_flat_test_assets(&mut world);
        let (_near, mut rx_near) = join(&mut world, &sender, 1, 100, 100);
        let (_far, mut rx_far) = join(&mut world, &sender, 2, 500, 500);
        drain(&mut rx_near);
        drain(&mut rx_far);

        spawn_test_spawner(&mut world, 100.0, 100.0);
        crate::core::ecs::systems::spawner::spawner_tick_system(&mut world);
        // 登入流程不一定會寫入 `CombatStats`；`CombatStats` 一旦變更便會覆蓋登入已下發的
        // 面板指紋，因此先建立同步基準再改動數值，模擬「進入世界後菜單才發生變更」。
        mark_player_stats_changed(&mut world, 1);
        mark_player_stats_changed(&mut world, 2);
        spawned_npc_visibility_system(&mut world);

        let has_draw_object = |events: &[EcsToNetEvent]| {
            events.iter().any(|event| {
                matches!(
                    event,
                    EcsToNetEvent::SendPacket(UoPacket::DrawObject { body_type: 9, .. })
                )
            })
        };
        assert!(
            has_draw_object(&drain(&mut rx_near)),
            "視野內玩家應收到新生成 NPC 的 0x78 DrawObject"
        );
        assert!(
            drain(&mut rx_far).iter().all(|event| !matches!(
                event,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject { .. })
            )),
            "視野外玩家不應收到 NPC DrawObject"
        );
    }

    #[test]
    fn test_enter_world_syncs_preexisting_spawned_npcs() {
        let (mut world, sender) = setup_world();
        install_flat_test_assets(&mut world);
        spawn_test_spawner(&mut world, 100.0, 100.0);
        crate::core::ecs::systems::spawner::spawner_tick_system(&mut world);
        // 無會話在線時只生成、不廣播
        spawned_npc_visibility_system(&mut world);

        let (_sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        // 登入流程未必寫入 `CombatStats`；以同步基準＋微小變動模擬變更，確保
        // `combat_health_sync_system` 不會因面板指紋被覆蓋而漏送狀態；
        // 同時任何玩家變更都不得在登入階段重送整包 0x11。
        mark_player_stats_changed(&mut world, 1);
        let events = drain(&mut rx);
        assert!(
            events.iter().any(|event| matches!(
                event,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject { body_type: 9, .. })
            )),
            "登入後應補送視野內既有生態刷怪 NPC 的 0x78 DrawObject"
        );
    }

    #[test]
    fn test_npc_movement_sync_broadcasts_update_mobile_on_ai_step() {
        use crate::core::ecs::systems::movement::terrain::TerrainManager;
        use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule};

        let (mut world, sender) = setup_world();
        install_flat_test_assets(&mut world);
        // 純邏輯世界仍需至少一種 2D 驗證資料來源（地形旗標）才允許 AI 步進；
        // 與 `monster_ai` / `followers` / `guard_patrol` 測試一致補上 TerrainManager。
        world.insert_resource(TerrainManager::new());
        let (_near, mut rx_near) = join(&mut world, &sender, 1, 100, 100);
        let (_far, mut rx_far) = join(&mut world, &sender, 2, 500, 500);
        drain(&mut rx_near);
        drain(&mut rx_far);

        // 217=犬（非施法生物）；`spawn_test_spawner` 的 body_id=9 為 Daemon，會被分類為施法怪而在追擊首步後原地施法。
        {
            use crate::core::ecs::systems::spawner::{SpawnEntry, SpawnerComponent};
            world.spawn((
                Transform::new(Vec3::new(105.0, 100.0, 0.0), 0, 0),
                SpawnerComponent::new(
                    "test_spawn",
                    vec![SpawnEntry {
                        body_id: 217,
                        name: "Dog".to_string(),
                        hue: 0,
                        equipment: Vec::new(),
                        ..SpawnEntry::default()
                    }],
                    1,
                    0,
                    0,
                    0,
                ),
            ));
        }

        // 登入流程未必寫入 `CombatStats`；建立同步基準後再變更，避免面板指紋被覆蓋
        // 而讓 `combat_health_sync_system` 在首幀錯誤地補送整包 0x11。
        mark_player_stats_changed(&mut world, 1);
        mark_player_stats_changed(&mut world, 2);

        let mut schedule = Schedule::default();
        schedule.add_systems((
            crate::core::ecs::systems::spawner::spawner_tick_system,
            crate::core::ecs::systems::monster_ai::monster_ai_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system),
            spawned_npc_visibility_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system)
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
            npc_movement_sync_system
                .after(spawned_npc_visibility_system)
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
        ));

        // 首幀生成並廣播初始位置
        schedule.run(&mut world);
        let initial_events = drain(&mut rx_near);
        assert!(
            initial_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject { body_type: 217, .. })
            )),
            "首幀應收到新生成生物的 0x78 DrawObject"
        );
        drain(&mut rx_far);

        let npc_entity = world
            .query_filtered::<Entity, With<crate::core::ecs::systems::spawner::SpawnedNpc>>()
            .iter(&world)
            .next()
            .expect("應已生成生物實體");
        let npc_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(npc_entity)
            .expect("生成生物應具網路序列號");
        let start_pos = {
            let tf = world.get::<Transform>(npc_entity).expect("transform");
            (tf.position.x.round() as u16, tf.position.y.round() as u16)
        };

        // 推進多個 tick，直到 AI 步進移動至新座標
        let mut saw_moved_update = false;
        let mut moved_to = start_pos;
        for _ in 0..32 {
            schedule.run(&mut world);
            for ev in drain(&mut rx_near) {
                if let EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial, x, y, .. }) = ev
                    && serial == npc_serial
                    && (x, y) != start_pos
                {
                    saw_moved_update = true;
                    moved_to = (x, y);
                }
            }
            assert!(
                drain(&mut rx_far).is_empty(),
                "視野外玩家不應收到遠處生物移動封包"
            );
            if saw_moved_update {
                break;
            }
        }

        assert!(
            saw_moved_update,
            "生物由 AI 移動後應向視野內玩家發送新座標的 0x77 UpdateMobile"
        );
        let final_tf = world.get::<Transform>(npc_entity).expect("transform");
        assert_eq!(
            (
                final_tf.position.x.round() as u16,
                final_tf.position.y.round() as u16
            ),
            moved_to,
            "客戶端收到的 0x77 座標應與伺服器端 Transform 一致"
        );
    }

    #[test]
    fn test_spellcaster_npc_holds_position_while_casting_then_resumes_chase_with_update_mobile() {
        use crate::core::ecs::events::{DamageEvent, SpellCastCompletedEvent};
        use crate::core::ecs::systems::movement::terrain::TerrainManager;
        use crate::core::ecs::systems::spell_engine::{
            SpellCasting, SpellEngine, spell_casting_system, spell_dispatch_system,
        };
        use crate::core::ecs::systems::spell_resolution::{
            SpellEffectRegistry, spell_cast_resolution_dispatch_system,
        };
        use bevy_ecs::message::Messages;
        use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule};
        use std::time::Duration;

        let (mut world, sender) = setup_world();
        install_flat_test_assets(&mut world);
        world.insert_resource(TerrainManager::new());
        world.insert_resource(SpellEngine::default());
        world.init_resource::<SpellEffectRegistry>();
        world.init_resource::<bevy_time::Time<()>>();
        world.init_resource::<Messages<SpellCastCompletedEvent>>();
        world.init_resource::<Messages<DamageEvent>>();

        let (_near, mut rx_near) = join(&mut world, &sender, 1, 100, 100);
        let (_far, mut rx_far) = join(&mut world, &sender, 2, 500, 500);
        drain(&mut rx_near);
        drain(&mut rx_far);

        // body_id=9 為 Daemon（施法怪），距離玩家 5 格（射程內），進入 Chase 後會原地詠唱
        spawn_test_spawner(&mut world, 105.0, 100.0);
        mark_player_stats_changed(&mut world, 1);
        mark_player_stats_changed(&mut world, 2);

        let mut schedule = Schedule::default();
        schedule.add_systems((
            crate::core::ecs::systems::spawner::spawner_tick_system,
            crate::core::ecs::systems::monster_ai::monster_ai_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system),
            spell_dispatch_system
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
            spell_casting_system.after(spell_dispatch_system),
            spell_cast_resolution_dispatch_system.after(spell_casting_system),
            spawned_npc_visibility_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system)
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
            npc_movement_sync_system
                .after(spawned_npc_visibility_system)
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
        ));

        // 首幀生成並廣播初始 0x78 DrawObject
        schedule.run(&mut world);
        let initial_events = drain(&mut rx_near);
        assert!(
            initial_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject { body_type: 9, .. })
            )),
            "首幀應收到新生成施法怪的 0x78 DrawObject"
        );
        drain(&mut rx_far);

        let npc_entity = world
            .query_filtered::<Entity, With<crate::core::ecs::systems::spawner::SpawnedNpc>>()
            .iter(&world)
            .next()
            .expect("應已生成施法怪實體");
        let npc_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(npc_entity)
            .expect("施法怪應具網路序列號");

        // 推進直到施法怪進入詠唱（SpellCasting）
        for _ in 0..32 {
            if world.get::<SpellCasting>(npc_entity).is_some() {
                break;
            }
            schedule.run(&mut world);
            drain(&mut rx_near);
            drain(&mut rx_far);
        }
        let cast_ms = world
            .get::<SpellCasting>(npc_entity)
            .expect("施法怪進入射程後應啟動 SpellCasting")
            .cast_ms;
        let cast_pos = {
            let tf = world.get::<Transform>(npc_entity).expect("transform");
            (tf.position.x.round() as u16, tf.position.y.round() as u16)
        };

        // 1. 詠唱期間（未推進 Time）跨越完整步頻週期，NPC 應原地不動且不下發新座標 0x77
        for _ in 0..30 {
            schedule.run(&mut world);
            assert!(
                world.get::<SpellCasting>(npc_entity).is_some(),
                "未推進遊戲時鐘前應維持在詠唱狀態"
            );
            let tf = world.get::<Transform>(npc_entity).expect("transform");
            let cur_pos = (tf.position.x.round() as u16, tf.position.y.round() as u16);
            assert_eq!(cur_pos, cast_pos, "施法怪在詠唱期間應原地停留");
            for ev in drain(&mut rx_near) {
                if let EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial, x, y, .. }) = ev
                    && serial == npc_serial
                {
                    assert_eq!(
                        (x, y),
                        cast_pos,
                        "詠唱期間不應向玩家發送移動後的新座標 0x77 UpdateMobile"
                    );
                }
            }
            assert!(
                drain(&mut rx_far).iter().all(|ev| !matches!(
                    ev,
                    EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial, .. })
                        if *serial == npc_serial
                )),
                "視野外玩家不應收到施法怪 0x77 UpdateMobile"
            );
        }

        // 2. 推進 Time 資源使詠唱完成
        world
            .resource_mut::<bevy_time::Time<()>>()
            .advance_by(Duration::from_millis(u64::from(cast_ms) + 100));
        schedule.run(&mut world);
        assert!(
            world.get::<SpellCasting>(npc_entity).is_none(),
            "推進遊戲時鐘後詠唱應完成並移除 SpellCasting"
        );
        drain(&mut rx_near);
        drain(&mut rx_far);

        // 3. 詠唱完成後應恢復追擊移動，並向視野內玩家下發新座標 0x77 UpdateMobile（視野外不發）
        let mut saw_moved_update = false;
        let mut moved_to = cast_pos;
        for _ in 0..48 {
            schedule.run(&mut world);
            for ev in drain(&mut rx_near) {
                if let EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial, x, y, .. }) = ev
                    && serial == npc_serial
                    && (x, y) != cast_pos
                {
                    saw_moved_update = true;
                    moved_to = (x, y);
                }
            }
            assert!(
                drain(&mut rx_far).iter().all(|ev| !matches!(
                    ev,
                    EcsToNetEvent::SendPacket(UoPacket::UpdateMobile { serial, .. })
                        if *serial == npc_serial
                )),
                "視野外玩家不應收到遠處施法怪移動封包"
            );
            if saw_moved_update {
                break;
            }
        }

        assert!(
            saw_moved_update,
            "施法怪詠唱完成後應繼續追擊並向視野內玩家發送新座標的 0x77 UpdateMobile"
        );
        let final_tf = world.get::<Transform>(npc_entity).expect("transform");
        assert_eq!(
            (
                final_tf.position.x.round() as u16,
                final_tf.position.y.round() as u16
            ),
            moved_to,
            "客戶端收到的 0x77 座標應與伺服器端 Transform 一致"
        );
    }

    #[test]
    fn test_npc_movement_sync_handles_enter_and_leave_aoi() {
        use bevy_ecs::schedule::Schedule;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        drain(&mut rx);

        // 在玩家視野外（距離 25 格 > DEFAULT_AOI_VIEW_RADIUS）建立一隻非玩家生物
        let npc = world
            .spawn((
                Transform::new(Vec3::new(125.0, 100.0, 0.0), 0, 6),
                Mobile::default(),
                UoAppearance {
                    body_type: 0x00D9,
                    hue: 0,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
            ))
            .id();
        let npc_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(npc);
        world.entity_mut(npc).insert(NetworkSerial::new(npc_serial));

        let mut schedule = Schedule::default();
        schedule.add_systems(npc_movement_sync_system);

        // 仍在視野外：不應收到封包
        schedule.run(&mut world);
        assert!(drain(&mut rx).is_empty(), "視野外生物不應推播封包");

        // 走進玩家視野（距離 10 格）：應補發 0x77 + 0x78 並寫入 visible_mobiles
        if let Some(mut tf) = world.get_mut::<Transform>(npc) {
            tf.position.x = 110.0;
        }
        schedule.run(&mut world);
        let enter_events = drain(&mut rx);
        assert!(
            enter_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                    serial,
                    x: 110,
                    y: 100,
                    ..
                }) if *serial == npc_serial
            )),
            "步入視野時應發送 0x77 UpdateMobile"
        );
        assert!(
            enter_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                    serial,
                    x: 110,
                    y: 100,
                    ..
                }) if *serial == npc_serial
            )),
            "步入視野時應補發 0x78 DrawObject"
        );
        assert!(
            world
                .resource::<EcsNetworkBridge>()
                .session_entry(sid)
                .is_some_and(|e| e.visible_mobiles.contains(&npc_serial)),
            "步入視野後應記錄於 visible_mobiles"
        );

        // 視野內原地未變（僅觸發 Changed<Transform> 但座標未變）：不應重複發包
        let _ = world.get_mut::<Transform>(npc);
        schedule.run(&mut world);
        assert!(
            drain(&mut rx).is_empty(),
            "座標與朝向未變化時不應重複發送 0x77"
        );

        // 走出玩家視野（距離 30 格）：應發送 0x1D DeleteObject 並移除 visible_mobiles
        if let Some(mut tf) = world.get_mut::<Transform>(npc) {
            tf.position.x = 130.0;
        }
        schedule.run(&mut world);
        let leave_events = drain(&mut rx);
        assert!(
            leave_events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial }) if *serial == npc_serial
            )),
            "走出視野時應發送 0x1D DeleteObject"
        );
        assert!(
            world
                .resource::<EcsNetworkBridge>()
                .session_entry(sid)
                .is_some_and(|e| !e.visible_mobiles.contains(&npc_serial)),
            "走出視野後應從 visible_mobiles 移除"
        );
    }

    #[test]
    fn test_enter_world_emits_draw_object_status_and_stamina_with_backpack_after_login_complete() {
        let (mut world, sender) = setup_world();
        let (_sid, mut rx) = join(&mut world, &sender, 0x77, 1496, 1628);
        let events = drain(&mut rx);

        let login_complete_pos = events
            .iter()
            .position(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LoginComplete)))
            .expect("應收到 LoginComplete (0x55)");
        let draw_obj_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::DrawObject { serial: 0x77, items, .. })
                        if items.iter().any(|i| i.layer == 0x15)
                )
            })
            .expect("應收到含 Layer 0x15 背包的 DrawObject (0x78)");
        let status_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendRawPacket(raw)
                        if raw.len() == 121
                            && raw[0] == 0x11
                            && raw[42] == 0x06
                            && u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]) == 0x77
                            && u16::from_be_bytes([raw[37], raw[38]]) == 55
                            && u16::from_be_bytes([raw[39], raw[40]]) == 55
                            && u16::from_be_bytes([raw[44], raw[45]]) == 10
                            && u16::from_be_bytes([raw[46], raw[47]]) == 10
                            && u16::from_be_bytes([raw[48], raw[49]]) == 10
                            && u16::from_be_bytes([raw[50], raw[51]]) == 10
                            && u16::from_be_bytes([raw[52], raw[53]]) == 10
                            && u16::from_be_bytes([raw[54], raw[55]]) == 10
                            && u16::from_be_bytes([raw[56], raw[57]]) == 10
                            && u16::from_be_bytes([raw[64], raw[65]]) == 3
                            && u16::from_be_bytes([raw[66], raw[67]]) == 75
                )
            })
            .expect("應收到依預設三圍動態計算的 StatusInfo (0x11)");
        let stamina_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::UpdateStamina {
                        serial: 0x77,
                        stamina: 10,
                        max_stamina: 10,
                    })
                )
            })
            .expect("應收到初始耐力 10/10 的 UpdateStamina (0xA3)");

        let equip_bp_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                        layer: 0x15,
                        parent_serial: 0x77,
                        ..
                    })
                )
            })
            .expect("應收到背包 EquipUpdate (0x2E)");
        let container_open_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, .. })
                        if *serial == crate::core::item_network::backpack_serial(0x77)
                )
            })
            .expect("應收到背包 ContainerOpen (0x24)");
        let container_content_pos = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items })
                        if !items.is_empty()
                )
            })
            .expect("應收到含初始道具的背包 ContainerContent (0x3C)");

        assert!(draw_obj_pos < login_complete_pos);
        // 0x2E EquipUpdate 於 ClassicUO 需 world.InGame，故背包綁定必須排在 0x55 LoginComplete 之後。
        assert!(login_complete_pos < equip_bp_pos);
        assert!(status_pos < login_complete_pos);
        assert!(stamina_pos < login_complete_pos);
        assert!(equip_bp_pos < container_open_pos);
        assert!(container_open_pos < container_content_pos);
    }

    #[test]
    fn test_status_query_sends_skills_from_ecs_and_status_info() {
        use crate::core::ecs::systems::skill::{Skill, SkillId, SkillLockState};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x77, 100, 100);
        drain(&mut rx);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0x77)
            .expect("應有玩家實體");
        {
            let mut skill_set = world
                .get_mut::<SkillSet>(entity)
                .expect("進世界後應有 SkillSet");
            let mut magery = Skill::new(SkillId::Magery, "Magery");
            magery.value = 65.5;
            magery.cap = 100.0;
            magery.lock_state = SkillLockState::Locked;
            skill_set.add_skill(magery);
        }

        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: sid,
                player_serial: 0x77,
                request_type: STATUS_REQUEST_SKILLS,
                target_serial: 0x77,
            })
            .expect("技能查詢命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: sid,
                player_serial: 0x77,
                request_type: STATUS_REQUEST_BASIC,
                target_serial: 0x77,
            })
            .expect("基本狀態查詢命令應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        let skills_pkt = evs.iter().find_map(|e| match e {
            EcsToNetEvent::SendPacket(UoPacket::SendSkills { skills }) => Some(skills),
            _ => None,
        });
        let skills = skills_pkt.expect("應收到 0x3A SendSkills");
        assert_eq!(skills.len(), UO_STANDARD_SKILL_COUNT);
        let magery_entry = skills
            .iter()
            .find(|s| s.skill_id == 25)
            .expect("應包含 Magery (id=25)");
        assert_eq!(magery_entry.value, 655);
        assert_eq!(magery_entry.cap, 1000);
        assert_eq!(magery_entry.lock, 2);

        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendRawPacket(raw)
                if raw.len() == 121
                    && raw[0] == 0x11
                    && raw[42] == 0x06
                    && u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]) == 0x77
        )));
    }

    #[test]
    fn test_war_mode_toggle_updates_state_and_replies_0x72() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x88, 100, 100);
        let (_sid_b, _rx_b) = join(&mut world, &sender, 0x89, 101, 100);
        drain(&mut rx);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0x88)
            .expect("應有玩家實體");
        let target = world
            .resource::<EntityMappingManager>()
            .get_entity(0x89)
            .expect("應有目標實體");
        world.entity_mut(entity).insert(AttackTarget { target });

        // 開啟戰鬥模式
        sender
            .try_send(NetToEcsCommand::PlayerSetWarMode {
                session_id: sid,
                player_serial: 0x88,
                war: true,
            })
            .expect("切換戰鬥模式命令應成功");
        process_network_commands_in_world(&mut world);

        assert!(world.get::<Player>(entity).is_some_and(|p| p.in_combat));
        assert_eq!(
            world
                .get::<UoAppearance>(entity)
                .map(|a| a.status_flags & MOBILE_FLAG_WAR_MODE),
            Some(MOBILE_FLAG_WAR_MODE)
        );
        assert!(
            world
                .get::<CombatState>(entity)
                .is_some_and(|s| s.in_combat)
        );
        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::WarMode { war: true })
        )));

        // 切回和平模式並清除 AttackTarget
        sender
            .try_send(NetToEcsCommand::PlayerSetWarMode {
                session_id: sid,
                player_serial: 0x88,
                war: false,
            })
            .expect("切換和平模式命令應成功");
        process_network_commands_in_world(&mut world);

        assert!(world.get::<Player>(entity).is_some_and(|p| !p.in_combat));
        assert_eq!(
            world
                .get::<UoAppearance>(entity)
                .map(|a| a.status_flags & MOBILE_FLAG_WAR_MODE),
            Some(0)
        );
        assert!(world.get::<AttackTarget>(entity).is_none());
        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::WarMode { war: false })
        )));
    }

    #[test]
    fn test_char_profile_read_and_update() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x99, 100, 100);
        drain(&mut rx);

        // 先讀取預設個人簡介
        sender
            .try_send(NetToEcsCommand::PlayerProfileRequest {
                session_id: sid,
                player_serial: 0x99,
                target_serial: 0x99,
                update: false,
                text: String::new(),
            })
            .expect("讀取簡介命令應成功");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::CharProfileResponse {
                serial: 0x99,
                body,
                ..
            }) if body == "Adventurer of ArdorUO"
        )));

        // 更新後再讀取
        sender
            .try_send(NetToEcsCommand::PlayerProfileRequest {
                session_id: sid,
                player_serial: 0x99,
                target_serial: 0x99,
                update: true,
                text: "Master Swordsman".to_string(),
            })
            .expect("更新簡介命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerProfileRequest {
                session_id: sid,
                player_serial: 0x99,
                target_serial: 0x99,
                update: false,
                text: String::new(),
            })
            .expect("再讀取簡介命令應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::CharProfileResponse {
                serial: 0x99,
                header,
                body,
                ..
            }) if header == "P153" && body == "Master Swordsman"
        )));
    }

    #[test]
    fn test_encoded_quest_guild_and_extended_virtue_return_gumps() {
        use crate::core::ecs::systems::quest_system::{
            QuestData, QuestManager, QuestProgress, QuestStatus, QuestType,
        };

        let (mut world, sender) = setup_world();
        let mut qm = QuestManager::default();
        qm.register_quest(QuestData::new(
            "q_slay_rats".to_string(),
            "Rat Problem".to_string(),
            "Clear cellar rats".to_string(),
            QuestType::KillQuest,
        ))
        .expect("註冊測試任務失敗");
        world.insert_resource(qm);

        let (sid, mut rx) = join(&mut world, &sender, 0xAA, 100, 100);
        drain(&mut rx);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0xAA)
            .expect("應有玩家實體");
        let mut qp = QuestProgress::new("q_slay_rats".to_string(), 1);
        qp.status = QuestStatus::InProgress;
        world.entity_mut(entity).insert(qp);

        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 0xAA,
                serial: 0xAA,
                subcommand: ENCODED_CMD_QUEST,
                payload: Vec::new(),
            })
            .expect("任務查詢命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 0xAA,
                serial: 0xAA,
                subcommand: ENCODED_CMD_GUILD,
                payload: Vec::new(),
            })
            .expect("公會查詢命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 0xAA,
                subcommand: EXTENDED_CMD_VIRTUE,
                payload: Vec::new(),
            })
            .expect("美德查詢命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerHelpRequest {
                session_id: sid,
                player_serial: 0xAA,
            })
            .expect("Help 請求命令應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: 0xAA,
                gump_id: GUMP_ID_QUEST,
                text_lines,
                ..
            }) if text_lines.iter().any(|l| l.contains("Rat Problem"))
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: 0xAA,
                gump_id: GUMP_ID_GUILD,
                text_lines,
                ..
            }) if text_lines.iter().any(|l| l.contains("Not currently in a guild"))
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: 0xAA,
                gump_id: GUMP_ID_VIRTUE,
                layout,
                ..
            }) if layout.contains("gumppic 30 40 104 0")
                && layout.contains("{ button 61 71 108 108 1 0 8 hue=2402 }")
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: 0xAA,
                gump_id: GUMP_ID_HELP,
                text_lines,
                ..
            }) if text_lines.iter().any(|l| l.contains("求助單"))
                && text_lines.iter().any(|l| l.contains("請描述遇到的問題"))
        )));
    }

    #[test]
    fn test_virtue_gump_reflects_player_virtues_and_rejects_invalid_session() {
        use crate::core::ecs::systems::virtues::{PlayerVirtues, Virtue, VirtueConfig};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xAA, 100, 100);
        drain(&mut rx);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0xAA)
            .expect("應有玩家實體");
        let virtue_config = VirtueConfig::default();
        let mut virtues = PlayerVirtues::with_config(&virtue_config);
        virtues.set_points(Virtue::Honesty, 12_345, &virtue_config);
        virtues.set_points(Virtue::Sacrifice, 22_000, &virtue_config);
        world.entity_mut(entity).insert(virtues);

        // 1. 透過 0x12/0xF4 (OpenVirtueGump) 觸發，應含最新階級與點數
        sender
            .try_send(NetToEcsCommand::OpenVirtueGump {
                session_id: sid,
                player_serial: 0xAA,
            })
            .expect("OpenVirtueGump 應成功送出");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: 0xAA,
                gump_id: GUMP_ID_VIRTUE,
                layout,
                text_lines,
                ..
            }) if layout.contains("{ button 61 71 108 108 1 0 8 hue=2402 }")
                && layout.contains("{ button 121 221 106 106 1 0 1 hue=1351 }")
                && layout.contains("{ button 35 135 110 110 1 0 5 hue=42 }")
                && text_lines.is_empty()
        )));

        // 2. 無效會話／錯誤 player_serial 安全拒絕，不下發 Gump
        sender
            .try_send(NetToEcsCommand::OpenVirtueGump {
                session_id: sid,
                player_serial: 0xDEAD,
            })
            .expect("非法測試命令送出");
        process_network_commands_in_world(&mut world);
        assert!(
            drain(&mut rx).is_empty(),
            "無效角色序列號不應下發 Virtue Gump"
        );

        // 3. 收到 0xB1 Virtue Gump 回應時安全攔截處理（無效按鈕不應回任何封包）
        sender
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: sid,
                player_serial: 0xAA,
                serial: 0xAA,
                gump_id: GUMP_ID_VIRTUE,
                button_id: 99,
                switches: Vec::new(),
                text_entries: Vec::new(),
            })
            .expect("Virtue Gump 回應送出");
        process_network_commands_in_world(&mut world);
        assert!(drain(&mut rx).is_empty());
    }

    #[test]
    fn test_custom_character_enter_world_syncs_appearance_stats_weight_and_skills() {
        use crate::core::item_network::{ITEM_ID_SHIRT, ITEM_ID_SKIRT, layer};

        let (mut world, sender) = setup_world();
        let sid = sender.allocate_session_id();
        let (out_tx, mut rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");

        let skills = resolve_initial_skills(profession::MAGE, &[(25, 50), (16, 30), (46, 20)]);
        assert_eq!(skills, vec![(25, 500), (16, 300), (46, 200)]);

        let appearance = CharacterAppearance {
            female: true,
            race: 0,
            body_type: 0x0191,
            skin_hue: 0x0401,
            hair_style: 0x203C,
            hair_hue: 0x0455,
            facial_hair_style: 0,
            facial_hair_hue: 0,
            profession: profession::MAGE,
            shirt_hue: 0x0150,
            pants_hue: 0x0260,
        };
        let profile = PlayerInitProfile::from_creation(20, 15, 45, skills, appearance);

        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "mage_acct".to_string(),
                character_name: "Jaina".to_string(),
                player_serial: 0xBB,
                player_entity_id: 0xBB,
                x: 1496,
                y: 1628,
                z: 10,
                map_id: 0,
                facing: 0,
                profile: Box::new(profile),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        // 0x20 DrawPlayer 應為女性 Body 0x0191 與自訂膚色 0x0401
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                serial: 0xBB,
                body_type: 0x0191,
                hue: 0x0401,
                ..
            })
        )));
        // 0x78 DrawObject 應含髮型、上衣、女性長裙與對應配色（不得被長袍覆寫）
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial: 0xBB,
                body_type: 0x0191,
                hue: 0x0401,
                items,
                ..
            }) if items.iter().any(|i| i.layer == layer::HAIR && i.item_id == 0x203C && i.hue == 0x0455)
                && items.iter().any(|i| i.layer == layer::SHIRT && i.item_id == ITEM_ID_SHIRT && i.hue == 0x0150)
                && items.iter().any(|i| i.layer == layer::OUTER_LEGS && i.item_id == ITEM_ID_SKIRT && i.hue == 0x0260)
                && !items.iter().any(|i| i.layer == layer::OUTER_TORSO)
                && items.iter().any(|i| i.layer == layer::BACKPACK)
        )));
        // 0x11 StatusInfo 應依 STR=20, DEX=15, INT=45 動態算出 HP=60, Stam=15, Mana=45, MaxWeight=110 (40 + 20*3.5)
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendRawPacket(raw)
                if raw.len() == 121
                    && raw[0] == 0x11
                    && raw[42] == 0x06
                    && u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]) == 0xBB
                    && u16::from_be_bytes([raw[37], raw[38]]) == 60
                    && u16::from_be_bytes([raw[39], raw[40]]) == 60
                    && raw[43] == 1
                    && u16::from_be_bytes([raw[44], raw[45]]) == 20
                    && u16::from_be_bytes([raw[46], raw[47]]) == 15
                    && u16::from_be_bytes([raw[48], raw[49]]) == 45
                    && u16::from_be_bytes([raw[50], raw[51]]) == 15
                    && u16::from_be_bytes([raw[52], raw[53]]) == 15
                    && u16::from_be_bytes([raw[54], raw[55]]) == 45
                    && u16::from_be_bytes([raw[56], raw[57]]) == 45
                    && u16::from_be_bytes([raw[64], raw[65]]) == 9
                    && u16::from_be_bytes([raw[66], raw[67]]) == 110
                    && raw[68] == 1
        )));

        // 查詢技能表 (0x34 -> 0x3A) 應顯示創角 3 組技能（×10 精度）
        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: sid,
                player_serial: 0xBB,
                request_type: STATUS_REQUEST_SKILLS,
                target_serial: 0xBB,
            })
            .expect("技能查詢命令應成功");
        process_network_commands_in_world(&mut world);

        let skill_evs = drain(&mut rx);
        let skills_pkt = skill_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::SendSkills { skills }) => Some(skills),
                _ => None,
            })
            .expect("應收到 0x3A SendSkills");
        assert_eq!(
            skills_pkt
                .iter()
                .find(|s| s.skill_id == 25)
                .map(|s| s.value),
            Some(500)
        );
        assert_eq!(
            skills_pkt
                .iter()
                .find(|s| s.skill_id == 16)
                .map(|s| s.value),
            Some(300)
        );
        assert_eq!(
            skills_pkt
                .iter()
                .find(|s| s.skill_id == 46)
                .map(|s| s.value),
            Some(200)
        );

        // 職業預設技能（無自訂技能點時）應依職業補齊
        let warrior_skills = resolve_initial_skills(profession::WARRIOR, &[(0, 0), (1, 0), (2, 0)]);
        assert_eq!(warrior_skills, vec![(40, 400), (27, 300), (17, 300)]);
    }

    #[test]
    fn test_britain_spawn_z_movement_and_paperdoll_with_placeholder_land() {
        use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule};

        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, StaticTileSample, TileColumn, tile_flags,
        };
        use crate::core::ecs::systems::movement::manager::{MovementManager, MovementManagerState};

        let (mut world, sender) = setup_world();
        world.init_resource::<MoveCommandQueue>();
        world.init_resource::<MovementManagerState>();

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 7168, 4096, 0);
        for x in 1495..=1497u16 {
            for y in 1627..=1629u16 {
                let statics = if y == 1627 && x == 1496 {
                    vec![StaticTileSample {
                        item_id: 0x0739,
                        z: 10,
                        height: 5,
                        hue: 0,
                        flags: tile_flags::BRIDGE | tile_flags::SURFACE,
                    }]
                } else {
                    Vec::new()
                };
                terrain = terrain.with_tile(
                    0,
                    x,
                    y,
                    TileColumn {
                        land: LandTileSample {
                            terrain_id: 0,
                            z: 0,
                            flags: 0,
                        },
                        statics,
                    },
                );
            }
        }
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(
            terrain,
        )));

        let sid = sender.allocate_session_id();
        let (out_tx, mut rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "brit_acct".to_string(),
                character_name: "BritHero".to_string(),
                player_serial: 0xBC,
                player_entity_id: 0xBC,
                x: 1496,
                y: 1628,
                z: 10,
                map_id: 0,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let events = drain(&mut rx);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0xBC)
            .expect("應已生成 Britain 玩家實體");
        let transform = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!(transform.map_id, 0);
        assert_eq!(
            (
                transform.position.x as i32,
                transform.position.y as i32,
                transform.position.z as i8
            ),
            (1496, 1628, 10)
        );

        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MapLocation {
                serial: 0xBC,
                x: 1496,
                y: 1628,
                z: 10,
                ..
            })
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                serial: 0xBC,
                x: 1496,
                y: 1628,
                z: 10,
                ..
            })
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial: 0xBC,
                x: 1496,
                y: 1628,
                z: 10,
                ..
            })
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LoginComplete)))
        );

        // 雙擊自己應收到 0x88 OpenPaperdoll (含可編輯旗標 0x02)
        sender
            .try_send(NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0xBC,
                item_serial: 0xBC,
            })
            .expect("雙擊命令應成功");
        process_network_commands_in_world(&mut world);
        let paperdoll_evs = drain(&mut rx);
        assert!(paperdoll_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::OpenPaperdoll {
                serial: 0xBC,
                flags,
                ..
            }) if (flags & 0x02) != 0
        )));

        // 朝東 (dir=2) 首筆原地轉向 (seq=0)，第二筆步進一格 (seq=1) 應維持 z=10 並回傳 MovementAck (0x22)
        for sequence in [0u8, 1u8] {
            sender
                .try_send(NetToEcsCommand::PlayerMoveRequest {
                    session_id: sid,
                    player_serial: 0xBC,
                    direction: 2,
                    sequence,
                })
                .expect("移動命令應成功");
        }
        process_network_commands_in_world(&mut world);
        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                MovementManager::process_movement_commands,
                MovementManager::send_move_confirmations,
            )
                .chain(),
        );
        schedule.run(&mut world);

        let moved_t = world.get::<Transform>(entity).expect("應有 Transform");
        assert_eq!(
            (
                moved_t.position.x as i32,
                moved_t.position.y as i32,
                moved_t.position.z as i8
            ),
            (1497, 1628, 10)
        );
        let move_evs = drain(&mut rx);
        assert!(move_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MovementAck { sequence: 1, .. })
        )));
    }

    #[test]
    fn test_login_calibrates_blocked_position_resets_sequence_and_orders_packets() {
        use crate::core::asset_manager::{
            AssetManager, LandTileSample, MemoryTerrain, SharedAssetManager, StaticTileSample,
            TileColumn, tile_flags,
        };
        use crate::core::ecs::systems::movement::manager::{MovementManager, MovementManagerState};
        use crate::network::movement_handler::MoveCommand;
        use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule};

        let mut terrain = MemoryTerrain::new().with_flat_map(0, 200, 200, 10);
        terrain = terrain.with_tile(
            0,
            100,
            100,
            TileColumn {
                land: LandTileSample {
                    terrain_id: 0x3,
                    z: 10,
                    flags: tile_flags::IMPASSABLE,
                },
                statics: vec![StaticTileSample {
                    item_id: 0x0136,
                    z: 10,
                    height: 40,
                    hue: 0,
                    flags: tile_flags::WALL | tile_flags::IMPASSABLE,
                }],
            },
        );
        let assets = AssetManager::from_memory_terrain(terrain);

        let (mut world, sender) = setup_world();
        world.insert_resource(SharedAssetManager(assets));
        world.init_resource::<MoveCommandQueue>();
        world.init_resource::<MovementManagerState>();

        let sid = sender.allocate_session_id();
        let (out_tx, mut rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("register session");
        process_network_commands_in_world(&mut world);
        let _ = drain(&mut rx);

        // 模擬進場前殘留的舊移動命令（應於 PlayerEnterWorld 時被清除）
        world
            .resource_mut::<MoveCommandQueue>()
            .add_command(MoveCommand::from_network(
                Entity::PLACEHOLDER,
                sid,
                0xDD,
                2,
                99,
            ));

        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "login_fix_acct".to_string(),
                character_name: "SafeSpawn".to_string(),
                player_serial: 0xDD,
                player_entity_id: 0xDD,
                x: 100,
                y: 100,
                z: -15, // 埋入地表且該格完全阻擋
                map_id: 0,
                facing: 2,
                profile: Box::default(),
            })
            .expect("enter world");
        process_network_commands_in_world(&mut world);
        assert!(
            world.resource::<MoveCommandQueue>().is_empty(),
            "登入進場應清除會話殘留的移動命令"
        );

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0xDD)
            .expect("應生成玩家實體");
        let tf = world.get::<Transform>(entity).expect("應有 Transform");
        let spawn_x = tf.position.x.round() as u16;
        let spawn_y = tf.position.y.round() as u16;
        let spawn_z = tf.position.z.round() as i8;
        assert_ne!((spawn_x, spawn_y), (100, 100), "應自動脫離阻擋格");
        assert!(spawn_x.abs_diff(100) <= 2 && spawn_y.abs_diff(100) <= 2);
        assert_eq!(spawn_z, 10, "應校準至合法地表高度");

        let seq = world
            .get::<UoMoveSequence>(entity)
            .expect("應有 UoMoveSequence");
        assert_eq!(seq.expected_sequence, 0, "登入後移動序號應嚴格重置為 0");
        assert_eq!(seq.last_ack_sequence, None);
        assert!(world.get::<ParalyzeState>(entity).is_none());
        assert!(world.get::<ActionLock>(entity).is_none());
        assert!(!world.get::<Mobile>(entity).expect("應有 Mobile").is_stunned);

        let events = drain(&mut rx);
        let pos_0x1b = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MapLocation {
                        serial: 0xDD,
                        x,
                        y,
                        z,
                        ..
                    }) if *x == spawn_x && *y == spawn_y && *z == i16::from(spawn_z) as u16
                )
            })
            .expect("應發送校準後座標的 0x1B MapLocation");
        let pos_0x20 = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                        serial: 0xDD,
                        x,
                        y,
                        z,
                        ..
                    }) if *x == spawn_x && *y == spawn_y && *z == spawn_z
                )
            })
            .expect("應發送校準後座標的 0x20 DrawPlayer");
        let pos_0x55 = events
            .iter()
            .position(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LoginComplete)))
            .expect("應發送 0x55 LoginComplete");
        assert!(
            pos_0x1b < pos_0x20 && pos_0x20 < pos_0x55,
            "封包順序須為 0x1B -> 0x20 -> 0x55"
        );

        // 驗證登入後首筆 seq=0 移動請求可正常確認（不會卡死）
        sender
            .try_send(NetToEcsCommand::PlayerMoveRequest {
                session_id: sid,
                player_serial: 0xDD,
                direction: 2,
                sequence: 0,
            })
            .expect("移動命令應成功");
        process_network_commands_in_world(&mut world);
        let mut schedule = Schedule::default();
        schedule.add_systems(
            (
                MovementManager::process_movement_commands,
                MovementManager::send_move_confirmations,
            )
                .chain(),
        );
        schedule.run(&mut world);
        let move_evs = drain(&mut rx);
        assert!(move_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MovementAck { sequence: 0, .. })
        )));
    }

    fn speak(
        sender: &NetToEcsSender,
        world: &mut World,
        sid: SessionId,
        player_serial: u32,
        text: &str,
        keywords: Vec<u16>,
    ) {
        sender
            .try_send(NetToEcsCommand::PlayerSpeech {
                session_id: sid,
                speaker_serial: player_serial,
                speech_type: 0,
                hue: 0,
                font: 3,
                language: "ENU".to_string(),
                text: text.to_string(),
                keywords,
                unicode: false,
            })
            .expect("語音命令應成功");
        process_network_commands_in_world(world);
    }

    #[test]
    fn body_mod_apply_clear_restores_sent_appearance() {
        use crate::core::ecs::components::BODY_LICH;
        // Lich 0x02ED 與 Vampire 0x02E9 應正確切換下發封包 body，清除後無損還原。
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xBB, 100, 100);
        let evs = drain(&mut rx);
        let (base_body, base_hue) = evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                    serial: 0xBB,
                    body_type,
                    hue,
                    ..
                }) => Some((*body_type, *hue)),
                _ => None,
            })
            .expect("進世界應下發 0x20 DrawPlayer");
        let entity = world
            .get_resource::<EcsNetworkBridge>()
            .and_then(|b| b.session_entry(sid))
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家 ECS 實體");

        world
            .get_mut::<Mobile>(entity)
            .expect("應有 Mobile")
            .apply_appearance_mod(BODY_LICH, Some(0x044E), None);
        broadcast_body_mod(&mut world, entity);
        let evs = drain(&mut rx);
        let lich = evs.iter().find_map(|e| match e {
            EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial: 0xBB,
                body_type,
                hue,
                ..
            }) => Some((*body_type, *hue)),
            _ => None,
        });
        assert_eq!(lich, Some((BODY_LICH, 0x044E)), "0x77 應切換為巫妖外觀");
        let lich = evs.iter().find_map(|e| match e {
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial: 0xBB,
                body_type,
                hue,
                ..
            }) => Some((*body_type, *hue)),
            _ => None,
        });
        assert_eq!(lich, Some((BODY_LICH, 0x044E)), "0x78 應切換為巫妖外觀");

        world
            .get_mut::<Mobile>(entity)
            .expect("應有 Mobile")
            .clear_appearance_mod();
        broadcast_body_mod(&mut world, entity);
        let evs = drain(&mut rx);
        let restored = evs.iter().find_map(|e| match e {
            EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                serial: 0xBB,
                body_type,
                hue,
                ..
            }) => Some((*body_type, *hue)),
            _ => None,
        });
        assert_eq!(
            restored,
            Some((base_body, base_hue)),
            "清除後 0x77 應還原原始外觀"
        );
        let restored = evs.iter().find_map(|e| match e {
            EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                serial: 0xBB,
                body_type,
                hue,
                ..
            }) => Some((*body_type, *hue)),
            _ => None,
        });
        assert_eq!(
            restored,
            Some((base_body, base_hue)),
            "清除後 0x78 應還原原始外觀"
        );
    }

    fn spawn_banker(world: &mut World, x: f32, y: f32) {
        world.spawn((Transform::new(Vec3::new(x, y, 0.0), 0, 0), Banker));
    }

    #[test]
    fn test_bank_speech_without_banker_warns_only() {
        let (mut world, sender) = setup_world();
        let (a, mut rx) = join(&mut world, &sender, 1, 100, 100);
        drain(&mut rx);

        speak(&sender, &mut world, a, 1, "bank", Vec::new());
        let evs = drain(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { .. }))),
            "無銀行員不應開啟銀行箱"
        );
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("near a banker")
        )));
    }

    #[test]
    fn test_bank_speech_within_range_opens_bank_box() {
        let (mut world, sender) = setup_world();
        let (a, mut rx) = join(&mut world, &sender, 1, 100, 100);
        spawn_banker(&mut world, 105.0, 100.0);
        drain(&mut rx);

        speak(&sender, &mut world, a, 1, "bank", Vec::new());
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { gump_id, .. })
                    if *gump_id == crate::core::item_network::BANK_BOX_GUMP_ID
            )),
            "8 格內有銀行員應開啟銀行箱，實際={evs:?}"
        );

        let (b, mut rx_b) = join(&mut world, &sender, 2, 101, 100);
        drain(&mut rx_b);
        speak(&sender, &mut world, b, 2, "", vec![0x0002]);
        assert!(
            drain(&mut rx_b)
                .iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { .. }))),
            "keyword 0x0002 應等同 bank 指令"
        );
    }

    #[test]
    fn test_bank_speech_with_functional_npc_banker_opens_bank_box() {
        let (mut world, sender) = setup_world();
        let (a, mut rx) = join(&mut world, &sender, 1, 100, 100);
        crate::core::ecs::systems::npc::spawn_functional_npc(
            &mut world,
            crate::core::ecs::systems::npc::FunctionalNpcRole::Banker,
            "Garrick",
            Transform::new(Vec3::new(104.0, 100.0, 0.0), 0, 0),
        );
        drain(&mut rx);

        speak(&sender, &mut world, a, 1, "Bank", Vec::new());
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { gump_id, .. })
                    if *gump_id == crate::core::item_network::BANK_BOX_GUMP_ID
            )),
            "T-01-12 FunctionalNpcRole::Banker 在有效距離內應觸發開啟銀行箱，實際={evs:?}"
        );
    }

    #[test]
    fn test_bank_speech_out_of_range_is_ignored() {
        let (mut world, sender) = setup_world();
        let (a, mut rx) = join(&mut world, &sender, 1, 100, 100);
        spawn_banker(&mut world, 112.0, 100.0);
        drain(&mut rx);

        speak(&sender, &mut world, a, 1, "bank", Vec::new());
        let evs = drain(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { .. })))
        );
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("near a banker")
        )));
    }

    #[test]
    fn test_bank_speech_creates_once_and_reopens_same_container_with_items() {
        let (mut world, sender) = setup_world();
        let (a, mut rx) = join(&mut world, &sender, 1, 100, 100);
        spawn_banker(&mut world, 104.0, 100.0);
        drain(&mut rx);

        // 首次呼叫 "bank" 自動建立個人銀行箱，並下發 0x2E + 0x24 + 0x3C
        speak(&sender, &mut world, a, 1, "bank", Vec::new());
        let first_evs = drain(&mut rx);
        let expected_serial = crate::core::item_network::bank_box_serial(1);
        assert!(first_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                item_serial,
                item_id,
                layer,
                parent_serial,
                ..
            }) if *item_serial == expected_serial
                && *item_id == crate::core::item_network::ITEM_ID_BANK_BOX
                && *layer == crate::core::item_network::layer::BANK_BOX
                && *parent_serial == 1
        )));
        assert!(first_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ContainerOpen {
                serial,
                gump_id,
            }) if *serial == expected_serial
                && *gump_id == crate::core::item_network::BANK_BOX_GUMP_ID
        )));
        assert!(first_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items }) if items.is_empty()
        )));

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家");
        let first_bank = world
            .get::<crate::core::item_network::BankBox>(player)
            .copied()
            .expect("首次呼叫 bank 後應已綁定 BankBox");
        assert_eq!(first_bank.serial, expected_serial);

        // 放入物品至該銀行箱容器
        let item_entity = world
            .spawn((
                crate::core::ecs::components::Item {
                    item_id: crate::core::item_network::ITEM_ID_GOLD,
                    amount: 250,
                    weight: 250,
                    name: "Gold".to_string(),
                    ..crate::core::ecs::components::Item::default()
                },
                crate::core::item_network::ItemLocation::Backpack { owner: player },
                crate::core::item_network::ContainerPosition { x: 10, y: 12 },
            ))
            .id();
        let item_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut mapping| mapping.register_entity(item_entity))
            .expect("應有 EntityMappingManager");
        assert!(
            world
                .get_mut::<crate::core::ecs::systems::inventory::Container>(first_bank.container)
                .is_some_and(|mut c| c.add_item(item_entity, 250))
        );

        // 重複呼叫 "bank" 取得同一容器並下發內含物品清單
        speak(&sender, &mut world, a, 1, "bank", Vec::new());
        let reopen_evs = drain(&mut rx);
        let second_bank = world
            .get::<crate::core::item_network::BankBox>(player)
            .copied()
            .expect("重開後應保有 BankBox");
        assert_eq!(second_bank.container, first_bank.container);
        assert_eq!(second_bank.serial, first_bank.serial);
        assert!(
            !reopen_evs
                .iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::EquipUpdate { .. })))
        );
        assert!(reopen_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ContainerOpen {
                serial,
                gump_id,
            }) if *serial == expected_serial
                && *gump_id == crate::core::item_network::BANK_BOX_GUMP_ID
        )));
        assert!(reopen_evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items })
                if items.len() == 1 && items[0].serial == item_serial && items[0].amount == 250
        )));
    }

    #[test]
    fn test_bank_balance_and_withdraw_speech() {
        let (mut world, sender) = setup_world();
        let (a, mut rx) = join(&mut world, &sender, 1, 100, 100);
        spawn_banker(&mut world, 103.0, 100.0);
        drain(&mut rx);

        speak(&sender, &mut world, a, 1, "bank", Vec::new());
        drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家");
        let bank_entity = world
            .get::<crate::core::item_network::BankBox>(player)
            .expect("應有 BankBox")
            .container;
        let gold = world
            .spawn((
                Item {
                    item_id: crate::core::item_network::ITEM_ID_GOLD,
                    amount: 50,
                    weight: 50,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                crate::core::item_network::ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_resource_mut::<EntityMappingManager>()
            .expect("應有 EntityMappingManager")
            .register_entity(gold);
        assert!(
            world
                .get_mut::<Container>(bank_entity)
                .is_some_and(|mut container| container.add_item(gold, 50))
        );

        speak(&sender, &mut world, a, 1, "balance", Vec::new());
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("50 gold")
        )));

        let gold_before: u32 = world
            .get::<Inventory>(player)
            .map(|inventory| {
                inventory
                    .items
                    .iter()
                    .filter_map(|&entity| world.get::<Item>(entity))
                    .filter(|item| item.item_id == crate::core::item_network::ITEM_ID_GOLD)
                    .map(|item| u32::from(item.amount))
                    .sum()
            })
            .unwrap_or_default();

        speak(&sender, &mut world, a, 1, "withdraw 20", Vec::new());
        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("withdraw 20")
        )));
        assert_eq!(crate::core::item_network::bank_box_gold(&world, player), 30);
        let backpack_gold: u32 = world
            .get::<Inventory>(player)
            .map(|inventory| {
                inventory
                    .items
                    .iter()
                    .filter_map(|&entity| world.get::<Item>(entity))
                    .filter(|item| item.item_id == crate::core::item_network::ITEM_ID_GOLD)
                    .map(|item| u32::from(item.amount))
                    .sum()
            })
            .unwrap_or_default();
        assert_eq!(backpack_gold, gold_before + 20);
        assert!(
            evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { .. })))
        );
    }

    #[test]
    fn test_use_active_skill_enqueues_dispatch_request() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");

        sender
            .try_send(NetToEcsCommand::UseActiveSkill {
                session_id: sid,
                player_serial: 1,
                skill_id: 36,
            })
            .expect("使用主動技能命令應成功");
        process_network_commands_in_world(&mut world);

        let mut queue = world
            .get_resource_mut::<SkillDispatchQueue>()
            .expect("應有技能派發佇列");
        let requests: Vec<SkillDispatchRequest> = queue.drain();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].entity, entity);
        assert_eq!(requests[0].player_serial, 1);
        assert!(matches!(
            requests[0].kind,
            SkillDispatchKind::UseSkill { skill_id } if skill_id == 36
        ));
    }

    #[test]
    fn test_cast_spell_enqueues_dispatch_request() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");

        sender
            .try_send(NetToEcsCommand::CastSpellReq {
                session_id: sid,
                player_serial: 1,
                spell_id: 11,
            })
            .expect("施法請求命令應成功");
        process_network_commands_in_world(&mut world);

        let mut queue = world
            .get_resource_mut::<SkillDispatchQueue>()
            .expect("應有技能派發佇列");
        let requests: Vec<SkillDispatchRequest> = queue.drain();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].entity, entity);
        assert_eq!(requests[0].player_serial, 1);
        assert!(matches!(
            requests[0].kind,
            SkillDispatchKind::CastSpell { spell_id } if spell_id == 11
        ));
    }

    #[test]
    fn test_parse_cast_spell_payload_handles_classicuo_layout() {
        // ClassicUO：type=0x0002 + 法術索引（Lightning=30）
        assert_eq!(
            parse_cast_spell_payload(&[0x00, 0x02, 0x00, 0x1E]),
            Some(30)
        );
        // 精簡格式：僅 2 bytes 法術 ID
        assert_eq!(parse_cast_spell_payload(&[0x00, 0x0B]), Some(11));
        // 法術 2 的精簡格式不得被誤判
        assert_eq!(parse_cast_spell_payload(&[0x00, 0x02]), Some(2));
        assert_eq!(parse_cast_spell_payload(&[]), None);
    }

    #[test]
    fn test_bf_cast_spell_classicuo_layout_routes_lightning() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_CAST_SPELL,
                payload: vec![0x00, 0x02, 0x00, 0x1E],
            })
            .expect("0xBF 施法命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let mut queue = world
            .get_resource_mut::<SkillDispatchQueue>()
            .expect("應有技能派發佇列");
        let requests: Vec<SkillDispatchRequest> = queue.drain();
        assert_eq!(requests.len(), 1);
        assert!(matches!(
            requests[0].kind,
            SkillDispatchKind::CastSpell { spell_id } if spell_id == 30
        ));
    }

    #[test]
    fn test_bf_cast_spell_routes_to_dispatch_queue() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");

        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_CAST_SPELL,
                payload: vec![0x00, 0x0B],
            })
            .expect("0xBF 施法命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let mut queue = world
            .get_resource_mut::<SkillDispatchQueue>()
            .expect("應有技能派發佇列");
        let requests: Vec<SkillDispatchRequest> = queue.drain();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].entity, entity);
        assert!(matches!(
            requests[0].kind,
            SkillDispatchKind::CastSpell { spell_id } if spell_id == 11
        ));
    }

    #[test]
    fn test_bf_d7_weapon_ability_updates_manager() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
            stats.mana = 100;
            stats.stamina = 100;
        }

        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                payload: vec![0x00, 0x03],
            })
            .expect("0xBF 0x19 命令應成功送入佇列");
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: vec![0x00, 0x00, 0x00, 0x05],
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_TOGGLE_SPECIAL_MOVE,
                payload: vec![0x00, 0x02],
            })
            .expect("0xD7 0x0A 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let state = world
            .get_resource::<CombatAbilityManager>()
            .and_then(|mgr| mgr.state(entity).copied())
            .expect("應有戰技狀態");
        assert_eq!(state.primary(), Some(5));
        assert_eq!(state.stance(), Some(2));
    }

    #[test]
    fn test_bf_clear_ability_emits_clear_icon() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);

        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                payload: vec![0x00, 0x03],
            })
            .expect("0xBF 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        let _ = drain(&mut rx);

        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_CLEAR_ABILITY,
                payload: vec![0x00, 0x00, 0x00, 0x00],
            })
            .expect("0xBF 0x21 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        assert!(
            world
                .get_resource::<CombatAbilityManager>()
                .and_then(|mgr| mgr.state(entity))
                .is_some_and(CombatAbilityState::is_empty),
            "0xBF 0x21 應清除全部戰技狀態"
        );
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
        )));
    }

    #[test]
    fn test_primary_and_secondary_ability_slots_route_independently() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        let _ = sid;
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
            stats.mana = 100;
            stats.stamina = 100;
        }

        // 0xD7 0x19 → 主手（Primary）；0xBF 0x19 → 副手（Secondary）
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: vec![0x00, 0x00, 0x00, 0x05],
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                payload: vec![0x00, 0x03],
            })
            .expect("0xBF 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let state = world
            .get_resource::<CombatAbilityManager>()
            .and_then(|mgr| mgr.state(entity).copied())
            .expect("應有戰技狀態");
        assert_eq!(state.primary(), Some(5), "0xD7 0x19 應設定主手戰技");
        assert_eq!(state.secondary(), Some(3), "0xBF 0x19 應設定副手戰技");

        // 副手切換：舊戰技應被取消並下發清除圖示
        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                payload: vec![0x00, 0x06],
            })
            .expect("0xBF 0x19 切換命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let state = world
            .get_resource::<CombatAbilityManager>()
            .and_then(|mgr| mgr.state(entity).copied())
            .expect("應有戰技狀態");
        assert_eq!(state.secondary(), Some(6));
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
        )));
    }

    #[test]
    fn test_ability_request_insufficient_mana_rejects_safely() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");

        if let Some(mut stats) = world.get_mut::<CombatStats>(entity) {
            stats.mana = 0;
        }

        // Death Strike（ID 6）需 10 法力，應被安全拒絕且狀態不變
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: vec![0x00, 0x00, 0x00, 0x06],
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let manager = world.resource::<CombatAbilityManager>();
        assert_eq!(manager.active_id(entity, AbilitySlot::Primary), None);
        assert!(
            manager
                .state(entity)
                .is_none_or(CombatAbilityState::is_empty),
            "法力不足時不應留下任何戰技狀態"
        );
        assert_eq!(world.get::<CombatStats>(entity).map(|s| s.mana), Some(0));
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("lack the mana")
        )));
    }

    #[test]
    fn test_combat_hit_consumes_ability_and_clears_icon() {
        use crate::core::ecs::systems::combat::combat_attack_system;
        use bevy_ecs::schedule::{IntoScheduleConfigs, Schedule};

        let (mut world, sender) = setup_world();
        let (a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, _rx_b) = join(&mut world, &sender, 2, 101, 100);
        drain(&mut rx_a);

        sender
            .try_send(NetToEcsCommand::PlayerAttackRequest {
                session_id: a,
                attacker_serial: 1,
                target_serial: 2,
            })
            .expect("攻擊命令應成功");
        process_network_commands_in_world(&mut world);

        let attacker = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有攻擊者");
        let target = world
            .resource::<EntityMappingManager>()
            .get_entity(2)
            .expect("應有目標");

        // 啟用 Focus Attack（命中後消耗：命中 +0.20、傷害 x1.25）
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: a,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: vec![0x00, 0x00, 0x00, 0x05],
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        assert_eq!(
            world
                .resource::<CombatAbilityManager>()
                .active_id(attacker, AbilitySlot::Primary),
            Some(5)
        );
        drain(&mut rx_a);

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);

        let mut hit_landed = false;
        for _ in 0..400 {
            if let Some(mut st) = world.get_mut::<CombatState>(attacker) {
                st.last_attack_time = std::time::Instant::now() - Duration::from_secs(5);
            }
            schedule.run(&mut world);
            if world
                .get::<CombatStats>(target)
                .is_some_and(|s| s.hit_points < s.max_hit_points)
            {
                hit_landed = true;
                break;
            }
        }
        assert!(hit_landed, "400 次攻擊內應至少命中一次");

        // 命中後：一次性戰技應被消耗並排入 0xBF 0x21 清除佇列
        assert_eq!(
            world
                .resource::<CombatAbilityManager>()
                .active_id(attacker, AbilitySlot::Primary),
            None,
            "命中後 Focus Attack 應被消耗"
        );

        process_combat_ability_lifecycle_in_world(&mut world);
        let events = drain(&mut rx_a);
        assert!(
            events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
            )),
            "命中消耗後應下發 0xBF 0x21 清除圖示"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                if text.contains("spent")
        )));
    }

    #[test]
    fn test_use_active_skill_out_of_range_dropped() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);

        sender
            .try_send(NetToEcsCommand::UseActiveSkill {
                session_id: sid,
                player_serial: 1,
                skill_id: UO_STANDARD_SKILL_COUNT as u16,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "超出範圍的技能 ID 應被丟棄，不入隊");
    }

    #[test]
    fn test_cast_spell_zero_spell_id_dropped() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);

        sender
            .try_send(NetToEcsCommand::CastSpellReq {
                session_id: sid,
                player_serial: 1,
                spell_id: 0,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "法術 ID 0 應被丟棄，不入隊");
    }

    #[test]
    fn test_cast_spell_above_max_spell_id_dropped() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);

        sender
            .try_send(NetToEcsCommand::CastSpellReq {
                session_id: sid,
                player_serial: 1,
                spell_id: MAX_SPELL_ID + 1,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "超過 MAX_SPELL_ID 的法術 ID 應被丟棄，不入隊");
    }

    #[test]
    fn test_dead_player_use_active_skill_rejected() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        world
            .get_mut::<Player>(entity)
            .expect("應有 Player 元件")
            .hit_points = 0;

        sender
            .try_send(NetToEcsCommand::UseActiveSkill {
                session_id: sid,
                player_serial: 1,
                skill_id: 5,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "死亡玩家的主動技能請求應被拒絕，不入隊");
    }

    #[test]
    fn test_frozen_player_use_active_skill_rejected() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        world.entity_mut(entity).insert(ActionLock {
            paralyzed: false,
            frozen: true,
        });

        sender
            .try_send(NetToEcsCommand::UseActiveSkill {
                session_id: sid,
                player_serial: 1,
                skill_id: 5,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "凍結玩家的主動技能請求應被拒絕，不入隊");
    }

    #[test]
    fn test_paralyzed_player_cast_spell_rejected() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let entity = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        world.entity_mut(entity).insert(ActionLock {
            paralyzed: true,
            frozen: false,
        });

        sender
            .try_send(NetToEcsCommand::CastSpellReq {
                session_id: sid,
                player_serial: 1,
                spell_id: 7,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);

        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "麻痺玩家的施法請求應被拒絕，不入隊");
    }

    #[test]
    fn test_paralyze_state_rejects_attack_and_cast_spell() {
        let (mut world, sender) = setup_world();
        let (sid, _rx) = join(&mut world, &sender, 1, 100, 100);
        let (_sid2, _rx2) = join(&mut world, &sender, 2, 101, 100);
        let attacker = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有攻擊者實體");
        world
            .entity_mut(attacker)
            .insert(ParalyzeState::new(1_000, 5_000));

        // 1. 麻痺期間攻擊請求應被拒絕（不設定 AttackTarget）
        sender
            .try_send(NetToEcsCommand::PlayerAttackRequest {
                session_id: sid,
                attacker_serial: 1,
                target_serial: 2,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        assert!(
            world.get::<AttackTarget>(attacker).is_none(),
            "麻痺期間攻擊請求應被拒絕，不得設定 AttackTarget"
        );

        // 2. 麻痺期間施法請求應被拒絕
        sender
            .try_send(NetToEcsCommand::CastSpellReq {
                session_id: sid,
                player_serial: 1,
                spell_id: 7,
            })
            .expect("命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        let empty = world
            .get_resource::<SkillDispatchQueue>()
            .map_or(true, |q| q.is_empty());
        assert!(empty, "ParalyzeState 期間施法請求應被拒絕");
    }

    #[test]
    fn enter_world_status_info_syncs_tithing_points() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x77, 1496, 1628);
        drain(&mut rx);

        let skills = vec![(25u16, 500u16)];
        let mut profile =
            PlayerInitProfile::from_creation(20, 15, 45, skills, CharacterAppearance::default());
        profile.tithing_points = 4321;

        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "tithing_acct".to_string(),
                character_name: "Paladin".to_string(),
                player_serial: 0xCC,
                player_entity_id: 0xCC,
                x: 1496,
                y: 1628,
                z: 10,
                map_id: 0,
                facing: 0,
                profile: Box::new(profile),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw)
                    if raw.len() == 121
                        && raw[0] == 0x11
                        && raw[42] == 0x06
                        && u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]) == 0xCC
                        && u32::from_be_bytes([raw[87], raw[88], raw[89], raw[90]]) == 4321
            )),
            "0x11 StatusInfo 應同步玩家什一稅點數"
        );
    }

    #[test]
    fn test_npc_name_0x98_and_status_0x34_queries() {
        let (mut world, sender) = setup_world();
        let (_sid, mut rx) = join(&mut world, &sender, 0xD1, 1479, 1618);
        let _ = drain(&mut rx);

        let npc = world
            .spawn((
                Transform::new(Vec3::new(1480.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                CombatStats::default(),
                UoAppearance {
                    body_type: 400,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
                Tag::new("銀行員"),
            ))
            .id();
        let npc_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(npc);
        world.entity_mut(npc).insert(NetworkSerial::new(npc_serial));

        sender
            .try_send(NetToEcsCommand::PlayerNameQuery {
                session_id: SessionId(1),
                player_serial: 0xD1,
                target_serial: npc_serial,
            })
            .expect("發送 0x98 查詢失敗");
        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: SessionId(1),
                player_serial: 0xD1,
                request_type: STATUS_REQUEST_BASIC,
                target_serial: npc_serial,
            })
            .expect("發送 0x34 查詢失敗");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse { serial, name })
                    if *serial == npc_serial && name == "Banker"
            )),
            "0x98 查詢應回傳純 ASCII NPC 名稱以避免客戶端顯示問號"
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw)
                    if raw.len() == 43
                        && raw[0] == 0x11
                        && u32::from_be_bytes([raw[3], raw[4], raw[5], raw[6]]) == npc_serial
                        && raw[42] == 0x00
                        && std::str::from_utf8(&raw[7..37])
                            .unwrap_or("")
                            .trim_end_matches('\0')
                            == "Banker"
            )),
            "0x34 查詢應回傳純 ASCII NPC 精簡 0x11 血條名稱"
        );

        // 未列於對照表的中文 NPC 名稱應依 SpawnedNpc.spawn_id 或安全回退為純 ASCII，不可含 '?'
        let unmapped_npc = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                CombatStats::default(),
                UoAppearance {
                    body_type: 400,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
                Tag::new("未知商販"),
                crate::core::ecs::systems::spawner::SpawnedNpc {
                    spawn_id: "britain_provisioner".to_string(),
                },
            ))
            .id();
        let unmapped_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(unmapped_npc);
        world
            .entity_mut(unmapped_npc)
            .insert(NetworkSerial::new(unmapped_serial));

        sender
            .try_send(NetToEcsCommand::PlayerNameQuery {
                session_id: SessionId(1),
                player_serial: 0xD1,
                target_serial: unmapped_serial,
            })
            .expect("發送未映射 NPC 0x98 查詢失敗");
        process_network_commands_in_world(&mut world);

        let evs2 = drain(&mut rx);
        assert!(
            evs2.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse { serial, name })
                    if *serial == unmapped_serial
                        && name == "Britain Provisioner"
                        && name.is_ascii()
                        && !name.contains('?')
            )),
            "未映射中文 NPC 名稱應回退為純 ASCII 且不得含 '?'"
        );
    }

    #[test]
    fn test_vendor_buy_sell_sound_and_failure_guard() {
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};
        use crate::core::item_network::{ITEM_ID_DAGGER, PlayerEquipment};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD2, 1496, 1628);
        drain(&mut rx);

        // 生產端以標準 12-byte `0x54` raw 封包送出音效
        // （`UoPacket::Sound` 的 `serial` 欄位會造成欄位偏移，故不再使用）。
        // 格式：0x54 | mode(1) | sound_id(2) | unknown(2) | x(2) | y(2) | z(2)
        fn is_gold_sound_at_player_pos(raw: &[u8]) -> bool {
            raw.len() == 12
                && raw[0] == 0x54
                && u16::from_be_bytes([raw[2], raw[3]]) == crate::core::sound::SOUND_GOLD_DROP_LARGE
                && u16::from_be_bytes([raw[6], raw[7]]) == 1496
                && u16::from_be_bytes([raw[8], raw[9]]) == 1628
                && i16::from_be_bytes([raw[10], raw[11]]) == 0
        }

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD2)
            .expect("應有玩家實體");
        let bp = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("應有玩家背包");

        // 放入一個玩家可出售的匕首到背包
        let dagger = world
            .spawn((
                Item {
                    item_id: ITEM_ID_DAGGER,
                    amount: 1,
                    weight: 1,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                crate::core::item_network::ItemLocation::Backpack { owner: player },
            ))
            .id();
        let dagger_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(dagger);
        if let Some(mut container) = world.get_mut::<Container>(bp) {
            container.add_item(dagger, 1);
        }

        // 建立商人與庫存
        let mut vendor_inv = VendorInventoryComponent::default();
        vendor_inv.for_sale.push(VendorListEntry {
            item_serial: 0x5001,
            item_id: 0x0E21,
            price: 10,
            amount: 5,
            weight: 1,
        });
        vendor_inv.for_sale.push(VendorListEntry {
            item_serial: 0x5002,
            item_id: 0x0F51,
            price: 99_999,
            amount: 1,
            weight: 1,
        });
        vendor_inv.buy_prices.push((ITEM_ID_DAGGER, 10));

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);

        // 1. 購買成功（20 金幣）應觸發 SOUND_GOLD_DROP_LARGE
        sender
            .try_send(NetToEcsCommand::PlayerBuyItems {
                session_id: sid,
                player_serial: 0xD2,
                vendor_serial,
                items: vec![BuyItemEntry {
                    item_serial: 0x5001,
                    amount: 2,
                }],
            })
            .expect("發送購買命令失敗");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw) if is_gold_sound_at_player_pos(raw)
            )),
            "購買成功應送出 0x54 金幣音效，實際={evs:?}"
        );

        // 2. 餘額不足購買失敗時不可送出音效
        sender
            .try_send(NetToEcsCommand::PlayerBuyItems {
                session_id: sid,
                player_serial: 0xD2,
                vendor_serial,
                items: vec![BuyItemEntry {
                    item_serial: 0x5002,
                    amount: 1,
                }],
            })
            .expect("發送超額購買命令失敗");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw) if is_gold_sound_at_player_pos(raw)
            )),
            "購買失敗不可送出 0x54 音效，實際={evs:?}"
        );

        // 3. 出售成功（獲得 10 金幣）應觸發 SOUND_GOLD_DROP_LARGE
        sender
            .try_send(NetToEcsCommand::PlayerSellItems {
                session_id: sid,
                player_serial: 0xD2,
                vendor_serial,
                items: vec![SellItemEntry {
                    item_serial: dagger_serial,
                    amount: 1,
                }],
            })
            .expect("發送出售命令失敗");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendRawPacket(raw) if is_gold_sound_at_player_pos(raw)
            )),
            "出售成功應送出 0x54 金幣音效，實際={evs:?}"
        );
    }

    #[test]
    fn test_vendor_buy_batch_rollback_and_zero_amount() {
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, player_carried_gold,
        };
        use crate::core::item_network::PlayerEquipment;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1496, 1628);
        drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD3)
            .expect("應有玩家實體");
        let bp = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("應有玩家背包");
        let initial_gold = player_carried_gold(&world, player);
        let initial_items = world.get::<Container>(bp).unwrap().items.len();

        let mut vendor_inv = VendorInventoryComponent::default();
        vendor_inv.for_sale.push(VendorListEntry {
            item_serial: 0x6001,
            item_id: 0x0E21,
            price: 10,
            amount: 5,
            weight: 1,
        });
        vendor_inv.for_sale.push(VendorListEntry {
            item_serial: 0x6002,
            item_id: 0x0F51,
            price: 99_999,
            amount: 1,
            weight: 1,
        });
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);

        // 1. 數量為 0 應拒絕且無音效
        sender
            .try_send(NetToEcsCommand::PlayerBuyItems {
                session_id: sid,
                player_serial: 0xD3,
                vendor_serial,
                items: vec![BuyItemEntry {
                    item_serial: 0x6001,
                    amount: 0,
                }],
            })
            .expect("發送零數量購買命令失敗");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::Sound { .. })))
        );
        assert_eq!(player_carried_gold(&world, player), initial_gold);
        assert_eq!(
            world
                .get::<VendorInventoryComponent>(vendor)
                .unwrap()
                .for_sale[0]
                .amount,
            5
        );

        // 2. 批次購買中第二筆餘額不足：第一筆也必須全部回滾
        sender
            .try_send(NetToEcsCommand::PlayerBuyItems {
                session_id: sid,
                player_serial: 0xD3,
                vendor_serial,
                items: vec![
                    BuyItemEntry {
                        item_serial: 0x6001,
                        amount: 2,
                    },
                    BuyItemEntry {
                        item_serial: 0x6002,
                        amount: 1,
                    },
                ],
            })
            .expect("發送批次購買命令失敗");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::Sound { .. })))
        );
        assert_eq!(player_carried_gold(&world, player), initial_gold);
        assert_eq!(
            world.get::<Container>(bp).unwrap().items.len(),
            initial_items
        );
        assert_eq!(
            world
                .get::<VendorInventoryComponent>(vendor)
                .unwrap()
                .for_sale[0]
                .amount,
            5
        );
    }

    #[test]
    fn test_handle_vendor_command_buy_and_sell_packets() {
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorPreset, build_buy_list, ensure_vendor_shop_containers,
        };
        use crate::core::item_network::{
            ITEM_ID_VENDOR_SHOP_CONTAINER, ItemLocation, PlayerEquipment, VENDOR_BUY_GUMP_ID, layer,
        };

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD3)
            .expect("應有玩家實體");
        let bp = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("應有玩家背包");

        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        // 讓第二筆商品售罄，驗證購買清單不會包含庫存為 0 的品項
        let sold_out_serial = inv.for_sale[1].item_serial;
        inv.for_sale[1].amount = 0;
        let expected_buy = build_buy_list(&inv);

        let buyable_id = inv.buy_prices[0].0;
        let buyable_price = inv.buy_prices[0].1;
        let sell_item = world
            .spawn((
                Item {
                    item_id: buyable_id,
                    amount: 2,
                    weight: 4,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let sell_item_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(sell_item);
        let trash_item = world
            .spawn((
                Item {
                    item_id: 0x9999,
                    amount: 1,
                    weight: 1,
                    name: "Junk".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(trash_item);
        world
            .get_mut::<Container>(bp)
            .unwrap()
            .items
            .extend([sell_item, trash_item]);

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
                crate::core::network_bridge::UoAppearance {
                    body_type: 400,
                    ..Default::default()
                },
                inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        let vendor_links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("應建立商人購買層容器");

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD3,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );
        let buy_evs = drain(&mut rx);
        let equip_pos = buy_evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                        item_serial,
                        item_id,
                        layer: layer::SHOP_BUY,
                        parent_serial,
                        ..
                    }) if *item_serial == vendor_links.shop_buy_serial
                        && *item_id == ITEM_ID_VENDOR_SHOP_CONTAINER
                        && *parent_serial == vendor_serial
                )
            })
            .expect("應下發 0x2E 購買容器");
        let add_items: Vec<(usize, u16)> = buy_evs
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info))
                    if info.container == vendor_links.shop_buy_serial =>
                {
                    Some((i, info.item_id))
                }
                _ => None,
            })
            .collect();
        assert_eq!(add_items.len(), expected_buy.len());
        assert!(add_items.iter().all(|(i, _)| *i > equip_pos));
        let expected_rev_ids: Vec<u16> = expected_buy.iter().rev().map(|e| e.item_id).collect();
        let actual_add_ids: Vec<u16> = add_items.iter().map(|(_, id)| *id).collect();
        assert_eq!(actual_add_ids, expected_rev_ids, "0x25 須以逆序鏡像 0x74");

        let buy_pos = buy_evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow {
                        container_serial,
                        ..
                    }) if *container_serial == vendor_links.shop_buy_serial
                )
            })
            .expect("應下發 0x74 OpenBuyWindow");
        let display_pos = buy_evs
            .iter()
            .position(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, gump_id })
                        if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
                )
            })
            .expect("R1: 語音 buy 預設應發 0x24");
        assert!(buy_pos < display_pos, "0x24 應在 0x74 之後");

        let buy_items = match &buy_evs[buy_pos] {
            EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { items, .. }) => items,
            _ => unreachable!(),
        };
        assert_eq!(buy_items.len(), expected_buy.len());
        assert!(expected_buy.iter().all(|e| e.item_serial != sold_out_serial));
        // 0x74 亦為 0x3C 容器序（expected_buy 順）的反序
        for (pkt_entry, exp_entry) in buy_items.iter().zip(expected_buy.iter().rev()) {
            assert_eq!(
                pkt_entry.price,
                i32::try_from(exp_entry.price).unwrap_or(i32::MAX)
            );
            assert_eq!(pkt_entry.desc, "");
        }

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD3,
            (1495, 1628, 0),
            VendorCommand::Sell,
        );
        let sell_evs = drain(&mut rx);
        let sell_items = sell_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::VendorSellList {
                    vendor_serial: vs,
                    items,
                }) if *vs == vendor_serial => Some(items),
                _ => None,
            })
            .expect("應下發 0x9E VendorSellList");
        assert_eq!(sell_items.len(), 1);
        assert_eq!(sell_items[0].item_serial, sell_item_serial);
        assert_eq!(sell_items[0].item_id, buyable_id);
        assert_eq!(sell_items[0].amount, 2);
        assert_eq!(sell_items[0].weight, 4);
        assert_eq!(sell_items[0].price, buyable_price);
    }

    #[test]
    fn test_spawn_functional_npc_vendor_has_catalog_and_responds_to_buy_sell() {
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;
        use crate::core::item_network::{ItemLocation, PlayerEquipment};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD3)
            .expect("應有玩家實體");
        let bp = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("應有玩家背包");

        let vendor = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Vendor,
            "Blacksmith",
            Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
        );
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);

        let (buyable_id, buyable_price) = {
            let inv = world
                .get::<VendorInventoryComponent>(vendor)
                .expect("spawn_functional_npc(Vendor) 應掛載 VendorInventoryComponent");
            assert!(!inv.for_sale.is_empty(), "商人販售清單不應為空");
            assert!(!inv.buy_prices.is_empty(), "商人收購清單不應為空");
            inv.buy_prices[0]
        };

        let sell_item = world
            .spawn((
                Item {
                    item_id: buyable_id,
                    amount: 1,
                    weight: 2,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let sell_item_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(sell_item);
        world
            .get_mut::<Container>(bp)
            .expect("應有背包容器")
            .items
            .push(sell_item);

        let vendor_links = world
            .get::<crate::core::ecs::components::VendorShopContainers>(vendor)
            .copied()
            .expect("spawn_functional_npc(Vendor) 應自動建立層級容器");
        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD3,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );
        let buy_evs = drain(&mut rx);
        let buy_items = buy_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow {
                    container_serial,
                    items,
                }) if *container_serial == vendor_links.shop_buy_serial => Some(items),
                _ => None,
            })
            .expect("應下發 0x74 OpenBuyWindow 而非找不到商人");
        assert!(!buy_items.is_empty());

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD3,
            (1495, 1628, 0),
            VendorCommand::Sell,
        );
        let sell_evs = drain(&mut rx);
        let sell_items = sell_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::VendorSellList {
                    vendor_serial: vs,
                    items,
                }) if *vs == vendor_serial => Some(items),
                _ => None,
            })
            .expect("應下發 0x9E VendorSellList");
        assert_eq!(sell_items.len(), 1);
        assert_eq!(sell_items[0].item_serial, sell_item_serial);
        assert_eq!(sell_items[0].price, buyable_price);
    }

    #[test]
    fn test_vendor_voice_buy_rejects_dead_vendor_only() {
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorPreset};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        drain(&mut rx);

        let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        let dead_vendor = world
            .spawn((
                Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
                inv,
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();
        let _dead_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(dead_vendor);

        handle_player_speech_in_world(
            &mut world,
            sid,
            0xD3,
            0,
            0,
            3,
            "ENU".to_string(),
            "buy".to_string(),
            Vec::new(),
            true,
        );

        let evs = drain(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { .. }))),
            "死亡商人不得觸發 OpenBuyWindow"
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == "附近沒有可交易的商人。"
            )),
            "僅有死亡商人時應回覆找不到商人訊息"
        );
    }

    #[test]
    fn test_vendor_voice_command_picks_vendor_role_only_and_ignores_other_roles() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorPreset};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD4, 1495, 1628);
        drain(&mut rx);

        let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");

        // 在玩家旁放更近的非商人功能 NPC（誤掛 VendorInventoryComponent）
        for (dx, role, name) in [
            (0.0, FunctionalNpcRole::Banker, "銀行員"),
            (1.0, FunctionalNpcRole::Healer, "治療師"),
            (1.0, FunctionalNpcRole::Trainer, "訓練師"),
            (1.0, FunctionalNpcRole::Stablemaster, "馴獸師"),
        ] {
            let npc = world
                .spawn((
                    Transform::new(Vec3::new(1495.0 + dx, 1628.0, 0.0), 0, 0),
                    FunctionalNpc::new(role, name),
                    inv.clone(),
                ))
                .id();
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity(npc);
        }

        // 無 Vendor 時語音 buy 不得對 Banker/Healer/Trainer/Stablemaster 開商店
        handle_player_speech_in_world(
            &mut world,
            sid,
            0xD4,
            0,
            0,
            3,
            "ENU".to_string(),
            "buy".to_string(),
            Vec::new(),
            true,
        );
        let evs = drain(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { .. }))),
            "僅有非 Vendor 角色時不得開啟商店"
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == "附近沒有可交易的商人。"
            )),
            "僅有非 Vendor 角色時應回覆找不到商人"
        );

        // 加入稍遠但在範圍內的實際 FunctionalNpcRole::Vendor
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let _vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        let vendor_links = crate::core::ecs::systems::vendor::ensure_vendor_shop_containers(
            &mut world,
            vendor,
        )
        .expect("應建立商人購買層容器");

        handle_player_speech_in_world(
            &mut world,
            sid,
            0xD4,
            0,
            0,
            3,
            "ENU".to_string(),
            "buy".to_string(),
            Vec::new(),
            true,
        );
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { container_serial, .. })
                    if *container_serial == vendor_links.shop_buy_serial
            )),
            "語音 buy 應跳過更近的非 Vendor 並選擇實際 Vendor，實際={evs:?}"
        );
    }

    #[test]
    fn test_vendor_voice_buy_skips_dead_nearest_picks_alive_farther() {
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorPreset};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        drain(&mut rx);

        let dead_inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        let dead_vendor = world
            .spawn((
                Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
                dead_inv,
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();
        let _dead_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(dead_vendor);

        let alive_inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        let alive_vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                crate::core::network_bridge::UoAppearance {
                    body_type: 400,
                    ..Default::default()
                },
                alive_inv,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();
        let _alive_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(alive_vendor);
        let alive_links = crate::core::ecs::systems::vendor::ensure_vendor_shop_containers(
            &mut world,
            alive_vendor,
        )
        .expect("應建立存活商人購買層容器");

        handle_player_speech_in_world(
            &mut world,
            sid,
            0xD3,
            0,
            0,
            3,
            "ENU".to_string(),
            "buy".to_string(),
            Vec::new(),
            true,
        );

        let evs = drain(&mut rx);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { container_serial, .. })
                    if *container_serial != alive_links.shop_buy_serial
            )),
            "不應選擇較近的死亡商人"
        );
        let items = evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow {
                    container_serial,
                    items,
                }) if *container_serial == alive_links.shop_buy_serial => Some(items),
                _ => None,
            })
            .expect("應改為下發較遠存活商人的 0x74 OpenBuyWindow");
        assert!(!items.is_empty(), "存活商人的商品清單不應為空");
    }

    #[test]
    fn test_parse_vendor_command_whitespace_and_case_variants() {
        assert_eq!(parse_vendor_command("buy"), Some(VendorCommand::Buy));
        assert_eq!(parse_vendor_command("  BUY  "), Some(VendorCommand::Buy));
        assert_eq!(parse_vendor_command("\tSell\n"), Some(VendorCommand::Sell));
        assert_eq!(
            parse_vendor_command("  VeNdOr   BuY "),
            Some(VendorCommand::Buy)
        );
        assert_eq!(
            parse_vendor_command("vendor\tsell"),
            Some(VendorCommand::Sell)
        );
        assert_eq!(parse_vendor_command("[Buy"), Some(VendorCommand::Buy));
        assert_eq!(parse_vendor_command("vendor"), None);
        assert_eq!(parse_vendor_command("hello world"), None);
    }

    #[test]
    fn test_vendor_voice_command_missing_entity_mapping_manager_notifies_without_duplicate() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD3)
            .expect("應有玩家實體");
        drain(&mut rx);

        world.remove_resource::<EntityMappingManager>();

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD3,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );

        let evs = drain(&mut rx);
        let sys_msgs: Vec<&str> = evs
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(sys_msgs, vec!["目前無法處理交易，請稍後重試。"]);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(
                    UoPacket::OpenBuyWindow { .. } | UoPacket::VendorSellList { .. }
                )
            )),
            "缺少 EntityMappingManager 時不應下發買賣視窗"
        );
    }

    #[test]
    fn test_vendor_voice_buy_and_sell_empty_lists_still_open_window_with_prompts() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::VendorInventoryComponent;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD5, 1495, 1628);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD5)
            .expect("應有玩家實體");
        drain(&mut rx);

        // 移除玩家背包（0 金幣且無背包）也不得阻止買賣視窗開啟
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.backpack_entity = None;
        }

        // 超出 VENDOR_RANGE 1 格的商人不得被語音命中的同時驗證提示訊息
        let far_vendor = world
            .spawn((
                Transform::new(
                    Vec3::new((1495 + VENDOR_RANGE + 1) as f32, 1628.0, 0.0),
                    0,
                    0,
                ),
                Mobile::default(),
                Tag::new("遠處商人"),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "遠處商人"),
                VendorInventoryComponent::new(),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(far_vendor);

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD5,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );
        let far_evs = drain(&mut rx);
        assert!(
            far_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == "附近沒有可交易的商人。"
            )),
            "超出 VENDOR_RANGE 時應提示附近沒有可交易的商人，實際={far_evs:?}"
        );

        // VENDOR_RANGE 邊界內的空庫存商人：Buy 與 Sell 均應開啟視窗並附帶明確提示
        let mut empty_inv = VendorInventoryComponent::new();
        empty_inv
            .for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_3001,
                item_id: 0x0F51,
                amount: 0,
                weight: 1,
                price: 20,
            });
        empty_inv.buy_prices.push((0x0F51, 10));

        let vendor = world
            .spawn((
                Transform::new(Vec3::new((1495 + VENDOR_RANGE) as f32, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                Tag::new("鐵匠"),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "鐵匠"),
                empty_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        crate::core::ecs::systems::vendor::ensure_vendor_shop_containers(&mut world, vendor)
            .expect("應建立空庫存商人購買層容器");

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD5,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );
        let buy_evs = drain(&mut rx);
        assert!(
            !buy_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(
                    UoPacket::OpenBuyWindow { .. } | UoPacket::ContainerOpen { .. }
                )
            )),
            "空庫存商人語音 buy 不應下發 0x24/0x74 破窗，實際={buy_evs:?}"
        );
        assert!(
            buy_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == "本店暫無商品，無法購買。"
            )),
            "空庫存商人語音 buy 應提示暫無商品，實際={buy_evs:?}"
        );

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD5,
            (1495, 1628, 0),
            VendorCommand::Sell,
        );
        let sell_evs = drain(&mut rx);
        assert!(
            sell_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::VendorSellList { vendor_serial: vs, items })
                    if *vs == vendor_serial && items.is_empty()
            )),
            "無可販售物品時語音 sell 應仍下發 0x9E VendorSellList，實際={sell_evs:?}"
        );
        assert!(
            sell_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == "你沒有可販售物品。"
            )),
            "無可販售物品時語音 sell 應提示沒有可販售物品，實際={sell_evs:?}"
        );
    }

    #[test]
    fn test_vendor_voice_buy_includes_merchant_capable_banker_only_with_gate() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorPresetHint};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD6, 1495, 1628);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD6)
            .expect("應有玩家實體");
        drain(&mut rx);

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_3002,
                item_id: 0x0F51,
                amount: 4,
                weight: 1,
                price: 25,
            });

        // 1. 不具商人資格的銀行員（缺少 VendorPresetHint）不得被語音 buy 視為可交易商人
        let bank_only = world
            .spawn((
                Transform::new(Vec3::new(1496.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                Tag::new("銀行員"),
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                Banker,
                inv.clone(),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(bank_only);

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD6,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );
        let bank_only_evs = drain(&mut rx);
        assert!(
            !bank_only_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { .. })
            )),
            "不具商人資格的銀行員不得開啟購買視窗，實際={bank_only_evs:?}"
        );
        assert!(
            bank_only_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == "附近沒有可交易的商人。"
            )),
            "不具商人資格的銀行員語音 buy 應提示找不到可交易商人，實際={bank_only_evs:?}"
        );

        // 2. 具備商人資格的銀行員（Banker + VendorPresetHint + VendorInventoryComponent）應開啟購買視窗
        let merchant_banker = world
            .spawn((
                Transform::new(Vec3::new(1497.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                Tag::new("銀行員"),
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                Banker,
                VendorPresetHint("Banker".to_string()),
                inv,
            ))
            .id();
        let _merchant_banker_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(merchant_banker);
        let banker_links = crate::core::ecs::systems::vendor::ensure_vendor_shop_containers(
            &mut world,
            merchant_banker,
        )
        .expect("應建立具備商人資格銀行員之購買層容器");

        handle_vendor_command_in_world(
            &mut world,
            sid,
            player,
            0xD6,
            (1495, 1628, 0),
            VendorCommand::Buy,
        );
        let merchant_evs = drain(&mut rx);
        assert!(
            merchant_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { container_serial, items })
                    if *container_serial == banker_links.shop_buy_serial && items.len() == 1
            )),
            "具備商人資格的銀行員語音 buy 應下發 0x74 OpenBuyWindow，實際={merchant_evs:?}"
        );
    }

    #[test]
    fn test_vendor_voice_send_event_failure_sends_system_message() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD7, 1495, 1628);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD7)
            .expect("應有玩家實體");
        drain(&mut rx);

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_3101,
            item_id: 0x0F51,
            amount: 5,
            weight: 1,
            price: 20,
        });
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1497.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                Tag::new("武器商"),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "武器商"),
                inv,
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        crate::core::ecs::systems::vendor::ensure_vendor_shop_containers(&mut world, vendor)
            .expect("應建立商人購買層容器");

        handle_vendor_command_in_world_with(
            &mut world,
            sid,
            player,
            (1495, 1628, 0),
            VendorCommand::Buy,
            |_world, target_sid, _packet| Err(BridgeError::OutboundFull(target_sid)),
        );

        let buy_evs = drain(&mut rx);
        let buy_sys_msgs: Vec<&str> = buy_evs
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(buy_sys_msgs, vec!["目前無法開啟商人視窗，請稍後重試。"]);
        assert!(
            !buy_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(
                    UoPacket::OpenBuyWindow { .. } | UoPacket::VendorSellList { .. }
                )
            )),
            "模擬 send_event 失敗時不應出現視窗封包，實際={buy_evs:?}"
        );

        // 玩家沒有可販售物品時，send_event 失敗提示仍不得被空清單提示抑制，且不應重複
        handle_vendor_command_in_world_with(
            &mut world,
            sid,
            player,
            (1495, 1628, 0),
            VendorCommand::Sell,
            |_world, target_sid, _packet| Err(BridgeError::OutboundClosed(target_sid)),
        );

        let sell_evs = drain(&mut rx);
        let sell_sys_msgs: Vec<&str> = sell_evs
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            sell_sys_msgs,
            vec![
                "目前無法開啟商人視窗，請稍後重試。",
                "你沒有可販售物品。",
            ]
        );
    }

    #[test]
    fn test_speech_gate_serial_mismatch_notifies_player_and_does_not_broadcast() {
        let (mut world, sender) = setup_world();
        let (sid_a, mut rx_a) = join(&mut world, &sender, 0xD3, 1495, 1628);
        let (_sid_b, mut rx_b) = join(&mut world, &sender, 0xD4, 1496, 1628);
        drain(&mut rx_a);
        drain(&mut rx_b);

        handle_player_speech_in_world(
            &mut world,
            sid_a,
            0xD4,
            0,
            0,
            3,
            "ENU".to_string(),
            "hello".to_string(),
            Vec::new(),
            true,
        );

        let evs_a = drain(&mut rx_a);
        let evs_b = drain(&mut rx_b);
        let sys_msgs: Vec<(u32, &str)> = evs_a
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { serial, text, .. }) => {
                    Some((*serial, text.as_str()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            sys_msgs,
            vec![(0xFFFF_FFFF, "目前無法處理你的語音，請稍後重試。")]
        );
        assert!(
            evs_b.is_empty(),
            "序列號不符的語音不得廣播給其他玩家（避免跨玩家冒名或洩漏）"
        );
    }

    #[test]
    fn test_speech_gate_not_in_world_notifies_player_without_duplicate() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        drain(&mut rx);

        world
            .resource_mut::<EcsNetworkBridge>()
            .session_entry_mut(sid)
            .expect("應存在 session_entry")
            .in_world = false;

        handle_player_speech_in_world(
            &mut world,
            sid,
            0xD3,
            0,
            0,
            3,
            "ENU".to_string(),
            "buy".to_string(),
            Vec::new(),
            true,
        );

        let evs = drain(&mut rx);
        let sys_msgs: Vec<&str> = evs
            .iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. }) => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(sys_msgs, vec!["目前無法處理你的語音，請稍後重試。"]);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(
                    UoPacket::OpenBuyWindow { .. } | UoPacket::VendorSellList { .. }
                )
            )),
            "in_world=false 時不應進入商人指令"
        );
    }

    #[test]
    fn test_speech_gate_unaddressable_session_does_not_panic_or_send() {
        let (mut world, sender) = setup_world();
        let (_sid, mut rx) = join(&mut world, &sender, 0xD3, 1495, 1628);
        drain(&mut rx);

        let missing_sid = sender.allocate_session_id();
        handle_player_speech_in_world(
            &mut world,
            missing_sid,
            0xD3,
            0,
            0,
            3,
            "ENU".to_string(),
            "hello".to_string(),
            Vec::new(),
            true,
        );

        let evs = drain(&mut rx);
        assert!(evs.is_empty(), "無效會話不應向其他會話發送任何封包");
    }

    #[test]
    fn test_weapon_special_ability_toggle_unequip_and_mana_auto_clear() {
        use crate::core::ecs::systems::combat_abilities::{
            WEAPON_ABILITY_CRUSHING_BLOW, WEAPON_ABILITY_PARALYZING_BLOW, WeaponAbilitySlot,
        };
        use crate::core::ecs::systems::item::WeaponType;
        use crate::core::item_network::{ItemLocation, PlayerEquipment, handle_lift_item, layer};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 1, 100, 100);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");

        // 設定玩家劍術技能 100、法力 100，並於 ONE_HANDED 裝備長劍
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.mana = 100;
            stats.max_mana = 100;
        }
        let mut skills = SkillSet::new();
        let mut sword_skill = Skill::new(SkillId::Swordsmanship, SkillId::Swordsmanship.name());
        sword_skill.value = 100.0;
        skills.add_skill(sword_skill);
        world.entity_mut(player).insert(skills);

        let sword_entity = world
            .spawn((
                Item {
                    name: "Longsword".to_string(),
                    item_id: 0x0F61,
                    amount: 1,
                    color: 0,
                    weight: 7,
                    stackable: false,
                    movable: true,
                    quest_item: false,
                    ..Item::default()
                },
                WeaponStats {
                    weapon_type: WeaponType::Sword,
                    ..Default::default()
                },
                ItemLocation::Equipped {
                    owner: player,
                    layer: layer::ONE_HANDED,
                },
            ))
            .id();
        let sword_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(sword_entity);
        world
            .entity_mut(sword_entity)
            .insert(crate::core::entity_mapping::NetworkSerial::new(
                sword_serial,
            ));
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.layers.push((layer::ONE_HANDED, sword_entity));
        } else {
            world.entity_mut(player).insert(PlayerEquipment {
                backpack_entity: None,
                backpack_serial: 0,
                layers: vec![(layer::ONE_HANDED, sword_entity)],
            });
        }
        drain(&mut rx);

        // 1. 0xD7 0x19 請求主手 Crushing Blow (104)
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: u32::from(WEAPON_ABILITY_CRUSHING_BLOW)
                    .to_be_bytes()
                    .to_vec(),
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        let prepared = world
            .resource::<CombatAbilityManager>()
            .prepared_weapon_ability(player)
            .expect("應成功進入主手預備狀態");
        assert_eq!(prepared.slot(), WeaponAbilitySlot::Primary);
        assert_eq!(prepared.ability_id(), WEAPON_ABILITY_CRUSHING_BLOW);
        drain(&mut rx);

        // 2. 0xBF 0x19 切換副手 Paralyzing Blow (111) -> 取代主手並清除舊圖示
        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                payload: WEAPON_ABILITY_PARALYZING_BLOW.to_be_bytes().to_vec(),
            })
            .expect("0xBF 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        let prepared = world
            .resource::<CombatAbilityManager>()
            .prepared_weapon_ability(player)
            .expect("應成功切換為副手預備狀態");
        assert_eq!(prepared.slot(), WeaponAbilitySlot::Secondary);
        assert_eq!(prepared.ability_id(), WEAPON_ABILITY_PARALYZING_BLOW);
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
        )));

        // 3. 再次切換副手 Paralyzing Blow -> 取消預備狀態
        sender
            .try_send(NetToEcsCommand::PlayerExtendedCommand {
                session_id: sid,
                player_serial: 1,
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                payload: WEAPON_ABILITY_PARALYZING_BLOW.to_be_bytes().to_vec(),
            })
            .expect("0xBF 0x19 取消命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(player)
                .is_none()
        );
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
        )));

        // 4. 重新預備主手後卸下武器 -> 自動清除並下發 0xBF 0x21
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: u32::from(WEAPON_ABILITY_CRUSHING_BLOW)
                    .to_be_bytes()
                    .to_vec(),
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(player)
                .is_some()
        );
        drain(&mut rx);

        handle_lift_item(&mut world, sid, 1, sword_serial, 1);
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(player)
                .is_none(),
            "卸下武器應自動解除武器特殊技預備狀態"
        );
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
        )));

        // 5. 重新掛回武器並預備後，法力降至不足 -> lifecycle 自動清除並下發 0xBF 0x21
        world
            .entity_mut(player)
            .remove::<crate::core::item_network::CarriedItem>();
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.layers.push((layer::ONE_HANDED, sword_entity));
        }
        world
            .entity_mut(sword_entity)
            .insert(ItemLocation::Equipped {
                owner: player,
                layer: layer::ONE_HANDED,
            });
        sender
            .try_send(NetToEcsCommand::PlayerEncodedCommand {
                session_id: sid,
                player_serial: 1,
                serial: 1,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                payload: u32::from(WEAPON_ABILITY_CRUSHING_BLOW)
                    .to_be_bytes()
                    .to_vec(),
            })
            .expect("0xD7 0x19 命令應成功送入佇列");
        process_network_commands_in_world(&mut world);
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(player)
                .is_some()
        );
        drain(&mut rx);

        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.mana = 5;
        }
        process_combat_ability_lifecycle_in_world(&mut world);
        assert!(
            world
                .resource::<CombatAbilityManager>()
                .prepared_weapon_ability(player)
                .is_none(),
            "法力不足時應自動解除武器特殊技預備狀態"
        );
        assert!(drain(&mut rx).iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::ClearAbilityIcon { serial: 1 })
        )));
    }

    /// 只保留 `UpdateHealth` 事件為 `(serial, hp, max_hp)`，方便斷言組隊血量同步
    fn update_health_events(events: Vec<EcsToNetEvent>) -> Vec<(u32, u16, u16)> {
        events
            .into_iter()
            .filter_map(|event| match event {
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth { serial, hp, max_hp }) => {
                    Some((serial, hp, max_hp))
                }
                _ => None,
            })
            .collect()
    }

    fn player_health(world: &World, serial: u32) -> (u16, u16) {
        world
            .resource::<EntityMappingManager>()
            .get_entity(serial)
            .and_then(|entity| world.get::<CombatStats>(entity))
            .map_or((0, 0), |stats| (stats.hit_points, stats.max_hit_points))
    }

    #[test]
    fn party_health_sync_notifies_non_aoi_teammates() {
        use bevy_ecs::schedule::Schedule;

        let (mut world, sender) = setup_world();
        let (_a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, mut rx_b) = join(&mut world, &sender, 2, 500, 500);
        drain(&mut rx_a);
        drain(&mut rx_b);

        party::insert_test_party(&mut world, 1, &[2]);
        let mut schedule = Schedule::default();
        schedule.add_systems(combat_health_sync_system);
        schedule.run(&mut world);
        drain(&mut rx_a);
        drain(&mut rx_b);

        let (_, max_hp) = player_health(&world, 1);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.hit_points = 40;
        }
        schedule.run(&mut world);
        assert_eq!(
            update_health_events(drain(&mut rx_b)),
            vec![(1, 40, max_hp)],
            "非 AOI 隊友應收到扣血同步"
        );

        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.hit_points = max_hp;
        }
        schedule.run(&mut world);
        assert_eq!(
            update_health_events(drain(&mut rx_b)),
            vec![(1, max_hp, max_hp)],
            "非 AOI 隊友應收到恢復同步"
        );
    }

    #[test]
    fn party_health_sync_does_not_duplicate_aoi_recipients() {
        use bevy_ecs::schedule::Schedule;

        let (mut world, sender) = setup_world();
        let (_a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, mut rx_b) = join(&mut world, &sender, 2, 105, 100);
        drain(&mut rx_a);
        drain(&mut rx_b);

        party::insert_test_party(&mut world, 1, &[2]);
        let mut schedule = Schedule::default();
        schedule.add_systems(combat_health_sync_system);
        schedule.run(&mut world);
        drain(&mut rx_a);
        drain(&mut rx_b);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(1)
            .expect("應有玩家實體");
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.hit_points = 30;
        }
        schedule.run(&mut world);

        let hp_updates = update_health_events(drain(&mut rx_b))
            .into_iter()
            .filter(|(serial, _, _)| *serial == 1)
            .count();
        assert_eq!(hp_updates, 1, "AOI 與隊伍同步不得重複下發同一血量封包");
    }

    #[test]
    fn party_health_snapshot_covers_reentry_for_teammates() {
        let (mut world, sender) = setup_world();
        let (_a, mut rx_a) = join(&mut world, &sender, 1, 100, 100);
        let (_b, mut rx_b) = join(&mut world, &sender, 2, 500, 500);
        drain(&mut rx_a);
        drain(&mut rx_b);

        party::insert_test_party(&mut world, 1, &[2]);
        party::sync_party_health_snapshot(&mut world, 1);

        let (hp_1, max_1) = player_health(&world, 1);
        let (hp_2, max_2) = player_health(&world, 2);
        assert_eq!(
            update_health_events(drain(&mut rx_b)),
            vec![(1, hp_1, max_1)],
            "重新進入世界時應補發隊友血量快照"
        );
        assert_eq!(
            update_health_events(drain(&mut rx_a)),
            vec![(2, hp_2, max_2)],
            "重新進入世界時應補發隊友血量快照（雙向）"
        );
    }

    #[test]
    fn test_entities_entering_view_send_mobile_name_packets_for_npc_monster_and_animal() {
        let (mut world, sender) = setup_world();

        // 1) 在 (1500, 1620) 周圍先建立 NPC（人名＋職業）、怪物（中文名）與動物（中文名）
        let npc_entity = world
            .spawn((
                Transform::new(Vec3::new(1502.0, 1620.0, 0.0), 0, 0),
                Mobile {
                    name_mod: Some("Aldric the Banker".to_string()),
                    ..Mobile::default()
                },
                UoAppearance {
                    body_type: 400,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
                Tag::new("銀行員"),
            ))
            .id();
        let npc_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(npc_entity);
        world
            .entity_mut(npc_entity)
            .insert(NetworkSerial::new(npc_serial));

        let monster_entity = world
            .spawn((
                Transform::new(Vec3::new(1504.0, 1620.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 79,
                    notoriety: 6,
                    ..UoAppearance::default()
                },
                Tag::new("巫妖領主"),
            ))
            .id();
        let monster_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(monster_entity);
        world
            .entity_mut(monster_entity)
            .insert(NetworkSerial::new(monster_serial));

        let animal_entity = world
            .spawn((
                Transform::new(Vec3::new(1506.0, 1620.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 290,
                    notoriety: 3,
                    ..UoAppearance::default()
                },
                Tag::new("野豬"),
            ))
            .id();
        let animal_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(animal_entity);
        world
            .entity_mut(animal_entity)
            .insert(NetworkSerial::new(animal_serial));

        // 2) 玩家登入進入視線，應主動收到三者的 0x98 MobileNameResponse
        let (_sid, mut rx) = join(&mut world, &sender, 0xE1, 1500, 1620);
        let evs = drain(&mut rx);

        let saw_name = |target_serial: u32, expected: &str| {
            evs.iter().any(|e| {
                matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse { serial, name })
                        if *serial == target_serial && name == expected
                )
            })
        };
        assert!(
            saw_name(npc_serial, "Aldric the Banker"),
            "NPC 進入視線時應主動下發包含人名與職業的 0x98 名稱封包"
        );
        assert!(
            saw_name(monster_serial, "Lich Lord"),
            "怪物進入視線時應主動下發正確 0x98 名稱封包"
        );
        assert!(
            saw_name(animal_serial, "Boar"),
            "動物進入視線時應主動下發正確 0x98 名稱封包"
        );

        // 3) 驗證純 ASCII 駝峰式與連字怪物／動物名稱可讀化與異常十六進位名稱安全回退
        assert_eq!(
            resolve_mobile_protocol_name_from_parts(
                None,
                None,
                Some("DiabolicalSeaweed"),
                None,
                false
            ),
            "Diabolical Seaweed"
        );
        assert_eq!(
            resolve_mobile_protocol_name_from_parts(None, None, Some("ridablellama"), None, false),
            "Ridable Llama"
        );
        assert_eq!(
            resolve_mobile_protocol_name_from_parts(None, None, Some("0x400029C7"), None, false),
            "NPC"
        );
    }

    #[test]
    fn despawn_player_entity_is_idempotent_after_already_despawned() {
        let (mut world, sender) = setup_world();
        let (_sid, _rx) = join(&mut world, &sender, 0xE2, 1500, 1620);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xE2)
            .expect("應取得玩家實體");

        despawn_player_entity_and_notify(&mut world, player, Some(0xE2));
        assert!(!world.entities().contains(player));

        let (reply_tx, mut reply_rx) = tokio::sync::oneshot::channel();
        despawn_player_entity_and_notify_with_reply(&mut world, player, Some(0xE2), Some(reply_tx));
        assert!(matches!(
            reply_rx.try_recv(),
            Ok(DisconnectPersistResult::NoPlayerEntity)
        ));
    }

    #[test]
    fn test_trammel_britain_enter_teleport_and_restored_mobiles_send_draw_before_update_and_names()
    {
        use crate::core::ecs::systems::teleport::{TeleportTarget, teleport_entity};
        use crate::core::map::MapFacet;

        let (mut world, sender) = setup_world();

        // 在 Trammel (map=1) Britain 建立一名 NPC（無 spawn_id）與一隻動物
        let npc = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1705.0, 0.0), 1, 2),
                Mobile {
                    name_mod: Some("Evan".to_string()),
                    ..Mobile::default()
                },
                UoAppearance {
                    body_type: 400,
                    hue: 33770,
                    status_flags: 0,
                    notoriety: 1,
                },
                Tag::new("Evan"),
            ))
            .id();
        let npc_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(npc);
        world.entity_mut(npc).insert(NetworkSerial::new(npc_serial));

        let animal = world
            .spawn((
                Transform::new(Vec3::new(1484.0, 1706.0, 0.0), 1, 4),
                Mobile::default(),
                UoAppearance {
                    body_type: 201, // Cat
                    hue: 0,
                    status_flags: 0,
                    notoriety: 0,
                },
                Tag::new("貓"),
            ))
            .id();
        let animal_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(animal);
        world
            .entity_mut(animal)
            .insert(NetworkSerial::new(animal_serial));

        // 1) 玩家直接登入 Trammel (map=1) Britain (1483, 1706)
        let (out_tx, mut rx) = sender.create_outbound_channel();
        let sid = SessionId(901);
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr: SocketAddr::from(([127, 0, 0, 1], 40901)),
                outbound_tx: out_tx,
            })
            .expect("register session");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: "acc_trammel".into(),
                character_name: "TrammelHero".into(),
                player_serial: 0x0000_0901,
                player_entity_id: 901,
                x: 1483,
                y: 1706,
                z: 0,
                map_id: 1,
                facing: 0,
                profile: Box::default(),
            })
            .expect("enter trammel");
        process_network_commands_in_world(&mut world);

        let enter_pkts: Vec<UoPacket> = drain(&mut rx)
            .into_iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(p) => Some(p),
                _ => None,
            })
            .collect();

        for (target_serial, expected_body, label) in
            [(npc_serial, 400u16, "NPC"), (animal_serial, 201u16, "動物")]
        {
            let draw_idx = enter_pkts
                .iter()
                .position(|p| {
                    matches!(
                        p,
                        UoPacket::DrawObject {
                            serial,
                            body_type,
                            status_flags,
                            ..
                        } if *serial == target_serial
                            && *body_type == expected_body
                            && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
                    )
                })
                .unwrap_or_else(|| panic!("登入 Trammel B 城應收到 {label} 的 0x78 DrawObject"));
            let update_idx = enter_pkts
                .iter()
                .position(|p| {
                    matches!(
                        p,
                        UoPacket::UpdateMobile { serial, .. } if *serial == target_serial
                    )
                })
                .unwrap_or_else(|| panic!("登入 Trammel B 城應收到 {label} 的 0x77 UpdateMobile"));
            assert!(
                draw_idx < update_idx,
                "{label} 必須先發送 0x78 DrawObject 再發送 0x77 UpdateMobile"
            );
            assert!(
                enter_pkts.iter().any(|p| matches!(
                    p,
                    UoPacket::MobileNameResponse { serial, name }
                    if *serial == target_serial && !name.is_empty()
                )),
                "登入 Trammel B 城應收到 {label} 的 0x98 名稱封包"
            );
        }

        // 2) 模擬區塊激活還原新實體（無 spawn_id）並即時同步給同圖 AOI 玩家
        let restored_bird = world
            .spawn((
                Transform::new(Vec3::new(1485.0, 1705.0, 0.0), 1, 1),
                Mobile::default(),
                UoAppearance {
                    body_type: 6, // Bird
                    hue: 0,
                    status_flags: 0,
                    notoriety: 0,
                },
                Tag::new("鳥"),
            ))
            .id();
        let bird_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(restored_bird);
        world
            .entity_mut(restored_bird)
            .insert(NetworkSerial::new(bird_serial));
        sync_restored_mobiles_to_aoi(&mut world, &[restored_bird]);

        let restored_pkts: Vec<UoPacket> = drain(&mut rx)
            .into_iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(p) => Some(p),
                _ => None,
            })
            .collect();
        assert!(
            restored_pkts.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject {
                    serial,
                    body_type: 6,
                    status_flags,
                    ..
                } if *serial == bird_serial && (*status_flags & MOBILE_FLAG_HIDDEN) == 0
            )),
            "區塊激活還原實體應即時下發 0x78 DrawObject"
        );

        // 3) 玩家從 Felucca 跨圖傳送抵達 Trammel (map=1) Britain，應收到全部 NPC 與動物 0x78
        let player_entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0x0000_0901)
            .expect("應存在玩家實體");
        teleport_entity(
            &mut world,
            player_entity,
            TeleportTarget::new(MapFacet::Felucca, 1483, 1706, 0),
        )
        .expect("傳送至 Felucca");
        drain(&mut rx);

        teleport_entity(
            &mut world,
            player_entity,
            TeleportTarget::new(MapFacet::Trammel, 1483, 1706, 0),
        )
        .expect("跨圖傳送回 Trammel B 城");
        let tp_pkts: Vec<UoPacket> = drain(&mut rx)
            .into_iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(p) => Some(p),
                _ => None,
            })
            .collect();
        for serial in [npc_serial, animal_serial, bird_serial] {
            assert!(
                tp_pkts.iter().any(|p| matches!(
                    p,
                    UoPacket::DrawObject { serial: s, .. } if *s == serial
                )),
                "跨圖傳送抵達 Trammel B 城應下發 serial=0x{serial:08X} 的 0x78 DrawObject"
            );
        }
    }

    #[test]
    fn test_trammel_britain_backpressure_does_not_poison_visible_mobiles_and_retries_0x78() {
        use bevy_ecs::schedule::Schedule;

        // 建立極小出站通道（容量 1）刻意觸發背壓，驗證不會在 0x78 失敗時誤標記 visible_mobiles
        let (sender, mut bridge) = create_network_bridge(16, 1);
        let sid = SessionId(902);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        bridge.register_session(sid, SocketAddr::from(([127, 0, 0, 1], 40902)), tx);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());

        let player = world
            .spawn((
                Transform::new(Vec3::new(1483.0, 1706.0, 0.0), 1, 0),
                Player::new("acc_bp", "BpHero", 0x0902),
                Mobile::default(),
                SessionLink {
                    session_id: sid,
                    player_serial: 0x0902,
                    persistent_entity_id: 902,
                },
                UoAppearance::default(),
                NetworkSerial::new(0x0902),
            ))
            .id();
        world.resource_mut::<EcsNetworkBridge>().bind_player_entity(
            sid,
            player,
            "acc_bp".into(),
            "BpHero".into(),
            0x0902,
            902,
        );

        let npc = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1705.0, 0.0), 1, 2),
                Mobile {
                    name_mod: Some("Evan".to_string()),
                    ..Mobile::default()
                },
                UoAppearance {
                    body_type: 400,
                    hue: 33770,
                    status_flags: 0,
                    notoriety: 1,
                },
                Tag::new("Evan"),
            ))
            .id();
        let npc_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(npc);
        world.entity_mut(npc).insert(NetworkSerial::new(npc_serial));

        // 塞滿唯一 1 格出站通道
        world
            .resource_mut::<EcsNetworkBridge>()
            .send_event(sid, EcsToNetEvent::Pong { seed: 1 })
            .expect("佔滿出站通道");

        let mut schedule = Schedule::default();
        schedule.add_systems(npc_movement_sync_system);

        // NPC 移動但出站通道已滿：0x78 遭背壓丟棄，絕不可誤寫入 visible_mobiles
        if let Some(mut tf) = world.get_mut::<Transform>(npc) {
            tf.position.x = 1482.0;
        }
        schedule.run(&mut world);
        assert!(
            !world
                .resource::<EcsNetworkBridge>()
                .session_entry(sid)
                .is_some_and(|e| e.visible_mobiles.contains(&npc_serial)),
            "0x78 DrawObject 因背壓未送出時，絕不可誤將 NPC 寫入 visible_mobiles"
        );

        // 排空出站通道後（即使 NPC 未再移動，僅觸發下一次同步），應自動補發 0x78 DrawObject
        let _ = drain(&mut rx);
        if let Some(mut tf) = world.get_mut::<Transform>(npc) {
            tf.facing = 3;
        }
        schedule.run(&mut world);

        let retry_pkts: Vec<UoPacket> = drain(&mut rx)
            .into_iter()
            .filter_map(|e| match e {
                EcsToNetEvent::SendPacket(p) => Some(p),
                _ => None,
            })
            .collect();
        assert!(
            retry_pkts.iter().any(|p| matches!(
                p,
                UoPacket::DrawObject { serial, body_type: 400, .. } if *serial == npc_serial
            )),
            "通道恢復後應立即補發 0x78 DrawObject"
        );
        assert!(
            world
                .resource::<EcsNetworkBridge>()
                .session_entry(sid)
                .is_some_and(|e| e.visible_mobiles.contains(&npc_serial)),
            "0x78 成功送出後才應寫入 visible_mobiles"
        );
        let _ = sender;
    }

    #[test]
    fn test_status_bar_0x11_displays_weapon_damage_resistances_and_refreshes_on_equip() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x0101, 100, 100);
        let _ = drain(&mut rx);

        let player_ent = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        // 穿戴自訂高傷武器與五系抗性防具（透過 PlayerEquipment）
        let sword = world
            .spawn((
                crate::core::ecs::components::Item {
                    item_id: 0x0F5E, // Broadsword
                    name: "Broadsword".to_string(),
                    amount: 1,
                    weight: 6,
                    movable: true,
                    color: 0,
                    stackable: false,
                    ..crate::core::ecs::components::Item::default()
                },
                crate::core::ecs::systems::item::WeaponStats {
                    min_damage: 18,
                    max_damage: 24,
                    attack_speed: 1.5,
                    weapon_type: crate::core::ecs::systems::item::WeaponType::Sword,
                    range: 1,
                    damage_bonus: 0,
                    hit_chance_bonus: 0,
                },
            ))
            .id();
        let plate_chest = world
            .spawn((
                crate::core::ecs::components::Item {
                    item_id: 0x1415, // Plate Chest
                    name: "Plate Chest".to_string(),
                    amount: 1,
                    weight: 10,
                    movable: true,
                    color: 0,
                    stackable: false,
                    ..crate::core::ecs::components::Item::default()
                },
                crate::core::ecs::systems::combat::ElementalResistances::new(25, 15, 12, 10, 18),
            ))
            .id();

        if let Some(mut peq) =
            world.get_mut::<crate::core::item_network::PlayerEquipment>(player_ent)
        {
            peq.layers
                .push((crate::core::item_network::layer::ONE_HANDED, sword));
            peq.layers
                .push((crate::core::item_network::layer::INNER_TORSO, plate_chest));
        }

        // 切換 WarMode 應自動刷新並下發含攻擊與五系抗性的 0x11 封包
        sender
            .try_send(NetToEcsCommand::PlayerSetWarMode {
                session_id: sid,
                player_serial: 0x0101,
                war: true,
            })
            .expect("切換戰鬥模式應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        let status_raw = evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendRawPacket(raw) if raw.len() == 121 && raw[0] == 0x11 => {
                    Some(raw)
                }
                _ => None,
            })
            .expect("切換戰鬥模式應刷新下發 121-byte KR/SA 0x11 封包");
        assert_eq!(status_raw[42], 0x06);

        let phys = u16::from_be_bytes([status_raw[62], status_raw[63]]);
        let fire = u16::from_be_bytes([status_raw[73], status_raw[74]]);
        let cold = u16::from_be_bytes([status_raw[75], status_raw[76]]);
        let poison = u16::from_be_bytes([status_raw[77], status_raw[78]]);
        let energy = u16::from_be_bytes([status_raw[79], status_raw[80]]);
        let dmg_min = u16::from_be_bytes([status_raw[83], status_raw[84]]);
        let dmg_max = u16::from_be_bytes([status_raw[85], status_raw[86]]);

        assert!(phys >= 25, "物理抗性應反映板甲數值 (got {phys})");
        assert!(fire >= 15, "火焰抗性應反映板甲數值 (got {fire})");
        assert!(cold >= 12, "冰冷抗性應反映板甲數值 (got {cold})");
        assert!(poison >= 10, "毒素抗性應反映板甲數值 (got {poison})");
        assert!(energy >= 18, "能量抗性應反映板甲數值 (got {energy})");
        assert!(dmg_min >= 18, "武器最小傷害應大於等於 18 (got {dmg_min})");
        assert!(
            dmg_max >= 24 && dmg_max >= dmg_min,
            "武器最大傷害應大於等於 24 (got {dmg_max})"
        );
    }

    #[test]
    fn test_status_query_0x34_for_monster_returns_compact_health_bar_0x11_and_0xa1() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x0202, 200, 200);
        let _ = drain(&mut rx);

        let monster = world
            .spawn((
                Transform::new(Vec3::new(203.0, 200.0, 0.0), 0, 0),
                Mobile::default(),
                Tag::new("Orc Brute"),
                CombatStats {
                    hit_points: 135,
                    max_hit_points: 180,
                    ..CombatStats::default()
                },
            ))
            .id();
        let monster_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(monster);

        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: sid,
                player_serial: 0x0202,
                request_type: STATUS_REQUEST_BASIC,
                target_serial: monster_serial,
            })
            .expect("送出 0x34 怪物狀態查詢應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        let bar_raw = evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendRawPacket(raw) if raw.len() == 43 && raw[0] == 0x11 => Some(raw),
                _ => None,
            })
            .expect("查詢怪物狀態應回傳 43-byte flag=0x00 精簡血條 0x11");
        assert_eq!(
            u32::from_be_bytes([bar_raw[3], bar_raw[4], bar_raw[5], bar_raw[6]]),
            monster_serial
        );
        assert_eq!(
            std::str::from_utf8(&bar_raw[7..37])
                .unwrap_or("")
                .trim_end_matches('\0'),
            "Orc Brute"
        );
        assert_eq!(u16::from_be_bytes([bar_raw[37], bar_raw[38]]), 135);
        assert_eq!(u16::from_be_bytes([bar_raw[39], bar_raw[40]]), 180);
        assert_eq!(bar_raw[42], 0x00);

        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial,
                    hp: 135,
                    max_hp: 180,
                }) if *serial == monster_serial
            )),
            "拉出怪物血條時應同步補發 0xA1 UpdateHealth"
        );
    }

    #[test]
    fn test_status_query_0x34_for_dead_player_and_corpse_returns_zero_hp_health_bar() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x0205, 200, 200);
        let (_dead_sid, mut dead_rx) = join(&mut world, &sender, 0x0206, 202, 200);
        let _ = drain(&mut rx);
        let _ = drain(&mut dead_rx);

        let dead_player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x0206)
            .expect("dead_player entity");
        world
            .entity_mut(dead_player)
            .insert(crate::core::ecs::systems::healer::GhostState);

        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: sid,
                player_serial: 0x0205,
                request_type: STATUS_REQUEST_BASIC,
                target_serial: 0x0206,
            })
            .expect("送出 0x34 死亡玩家狀態查詢應成功");
        process_network_commands_in_world(&mut world);

        let evs = drain(&mut rx);
        let bar_raw = evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendRawPacket(raw) if raw.len() == 43 && raw[0] == 0x11 => Some(raw),
                _ => None,
            })
            .expect("死亡玩家血條應回傳 43-byte flag=0x00 精簡血條 0x11");
        assert_eq!(u16::from_be_bytes([bar_raw[37], bar_raw[38]]), 0);
        assert_eq!(bar_raw[42], 0x00);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial: 0x0206,
                    hp: 0,
                    ..
                })
            )),
            "死亡玩家血條查詢應補發 hp=0 的 0xA1 UpdateHealth"
        );

        // 模擬怪物死亡後實體已銷毀，僅餘對應 owner_serial 的屍體容器
        let fallen_monster_serial = 0x0000_9991;
        world.spawn((
            Transform::new(Vec3::new(203.0, 200.0, 0.0), 0, 0),
            crate::core::item_network::Corpse {
                owner: Entity::PLACEHOLDER,
                owner_serial: Some(fallen_monster_serial),
                monster_type: "Lich".to_string(),
                created_at: std::time::Instant::now(),
                decay_seconds: 300.0,
                looted: false,
                carved: false,
            },
        ));
        sender
            .try_send(NetToEcsCommand::PlayerStatusQuery {
                session_id: sid,
                player_serial: 0x0205,
                request_type: STATUS_REQUEST_BASIC,
                target_serial: fallen_monster_serial,
            })
            .expect("送出 0x34 已死亡怪物血條查詢應成功");
        process_network_commands_in_world(&mut world);

        let corpse_evs = drain(&mut rx);
        let corpse_bar = corpse_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendRawPacket(raw) if raw.len() == 43 && raw[0] == 0x11 => Some(raw),
                _ => None,
            })
            .expect("已死亡怪物血條應由屍體回退並回傳 hp=0 的 0x11");
        assert_eq!(u16::from_be_bytes([corpse_bar[37], corpse_bar[38]]), 0);
        assert!(
            corpse_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial,
                    hp: 0,
                    ..
                }) if *serial == fallen_monster_serial
            )),
            "已死亡怪物血條應補發 hp=0 的 0xA1 UpdateHealth"
        );
    }

    #[tokio::test]
    async fn test_player_state_persistence_system_throttles_combat_ticks_and_ignores_unchanged() {
        use std::sync::atomic::AtomicUsize;

        #[derive(Debug)]
        struct CountingEntityStore {
            inner: Arc<dyn crate::persistence::EntityStore>,
            single_writes: Arc<AtomicUsize>,
            batch_writes: Arc<AtomicUsize>,
            saved_entity_rows: Arc<AtomicUsize>,
        }

        impl crate::persistence::EntityStore for CountingEntityStore {
            fn snapshot_entity(
                &self,
                entity: Entity,
                world: &World,
            ) -> Option<crate::persistence::entity_repository::EntityData> {
                self.inner.snapshot_entity(entity, world)
            }

            fn snapshot_entities(
                &self,
                entities: &[Entity],
                world: &World,
            ) -> Vec<crate::persistence::entity_repository::EntityData> {
                self.inner.snapshot_entities(entities, world)
            }

            fn save_entity_data(
                &self,
                entity_data: &crate::persistence::entity_repository::EntityData,
            ) -> crate::persistence::PersistenceResult<()> {
                self.single_writes.fetch_add(1, Ordering::SeqCst);
                self.saved_entity_rows.fetch_add(1, Ordering::SeqCst);
                self.inner.save_entity_data(entity_data)
            }

            fn save_entities_data(
                &self,
                entities: &[crate::persistence::entity_repository::EntityData],
            ) -> crate::persistence::PersistenceResult<()> {
                self.batch_writes.fetch_add(1, Ordering::SeqCst);
                self.saved_entity_rows
                    .fetch_add(entities.len(), Ordering::SeqCst);
                self.inner.save_entities_data(entities)
            }

            fn load_entity_data(
                &self,
                entity_id: u64,
            ) -> crate::persistence::PersistenceResult<
                crate::persistence::entity_repository::EntityData,
            > {
                self.inner.load_entity_data(entity_id)
            }

            fn save_entity(
                &self,
                entity: Entity,
                world: &World,
            ) -> crate::persistence::PersistenceResult<()> {
                self.inner.save_entity(entity, world)
            }

            fn save_entities(
                &self,
                entities: &[Entity],
                world: &World,
            ) -> crate::persistence::PersistenceResult<()> {
                self.inner.save_entities(entities, world)
            }

            fn load_entity(
                &self,
                entity_id: u64,
                world: &mut World,
            ) -> crate::persistence::PersistenceResult<Entity> {
                self.inner.load_entity(entity_id, world)
            }

            fn delete_entity(&self, entity_id: u64) -> crate::persistence::PersistenceResult<()> {
                self.inner.delete_entity(entity_id)
            }

            fn get_all_entity_ids(&self) -> crate::persistence::PersistenceResult<Vec<u64>> {
                self.inner.get_all_entity_ids()
            }

            fn entity_exists(&self, entity_id: u64) -> bool {
                self.inner.entity_exists(entity_id)
            }
        }

        let dir = tempfile::tempdir().expect("建立臨時目錄失敗");
        let storage = crate::persistence::PersistenceStorage::open(
            &crate::persistence::StorageConfig::new(dir.path().join("player_throttle.db")),
        )
        .expect("開啟 SQLite 儲存失敗");
        let inner_store = storage.entity_store();
        let single_writes = Arc::new(AtomicUsize::new(0));
        let batch_writes = Arc::new(AtomicUsize::new(0));
        let saved_rows = Arc::new(AtomicUsize::new(0));
        let store: Arc<dyn crate::persistence::EntityStore> = Arc::new(CountingEntityStore {
            inner: Arc::clone(&inner_store),
            single_writes: Arc::clone(&single_writes),
            batch_writes: Arc::clone(&batch_writes),
            saved_entity_rows: Arc::clone(&saved_rows),
        });
        let worker = crate::persistence::SnapshotPersistenceHandle::spawn(store.clone(), 64)
            .expect("建立背景快照 worker 失敗");

        let mut world = World::new();
        let mut persistence = PersistenceSystem::new(Some(store), None, Default::default());
        persistence.set_snapshot_worker(worker.clone());
        world.insert_resource(persistence);
        world.insert_resource(PlayerPersistenceThrottle::with_interval(
            Duration::from_millis(80),
        ));

        let player_entity = world
            .spawn((
                SessionLink {
                    session_id: SessionId(1),
                    player_serial: 0x0001_0001,
                    persistent_entity_id: 746_976_735,
                },
                Player::new("hero_acct", "Hero", 0x0001_0001),
                Transform::new(Vec3::new(100.0, 200.0, 0.0), 0, 0),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
            ))
            .id();

        // 模擬戰鬥中連續 10 個 Tick（皆在 80ms 節流間隔內）每次都有血量與位置變動
        for step in 1..=10u16 {
            world
                .get_mut::<CombatStats>(player_entity)
                .unwrap()
                .hit_points = 100 - step;
            world
                .get_mut::<Transform>(player_entity)
                .unwrap()
                .position
                .x += 1.0;
            player_state_persistence_system(&mut world);
        }
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待首次寫入失敗");

        let writes_in_burst =
            single_writes.load(Ordering::SeqCst) + batch_writes.load(Ordering::SeqCst);
        assert_eq!(
            writes_in_burst, 1,
            "節流視窗內連續 10 個戰鬥 Tick 僅應落盤 1 次，實際 {}",
            writes_in_burst
        );
        assert!(
            world
                .resource::<PlayerPersistenceThrottle>()
                .is_dirty(player_entity),
            "後續被節流的戰鬥變更應保留 dirty 旗標等待下一次落盤"
        );

        // 等待超過節流視窗後執行一次，應將最新血量 (90) 落盤
        tokio::time::sleep(Duration::from_millis(100)).await;
        player_state_persistence_system(&mut world);
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待合併寫入失敗");

        let writes_after_cooldown =
            single_writes.load(Ordering::SeqCst) + batch_writes.load(Ordering::SeqCst);
        assert_eq!(writes_after_cooldown, 2, "冷卻期滿後應合併補寫 1 次");
        let mut reload_world = World::new();
        let reloaded = inner_store
            .load_entity(746_976_735, &mut reload_world)
            .expect("應能自 SQLite 載入玩家實體");
        assert_eq!(
            reload_world.get::<Player>(reloaded).unwrap().hit_points,
            90,
            "落盤內容必須為最新血量"
        );

        // 之後玩家靜止不動、無任何組件變更，即使跨過多次冷卻期也不應再寫盤
        tokio::time::sleep(Duration::from_millis(100)).await;
        for _ in 0..5 {
            player_state_persistence_system(&mut world);
        }
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("等待閒置檢查失敗");
        let writes_when_idle =
            single_writes.load(Ordering::SeqCst) + batch_writes.load(Ordering::SeqCst);
        assert_eq!(
            writes_when_idle, 2,
            "無組件變更時不應重複觸發保存（修復 Bevy 臨時 QueryState Changed Bug）"
        );

        // 驗證 persist_player_entity_non_blocking 連續呼叫會被節流，而 immediate 會繞過節流
        let first = persist_player_entity_non_blocking(&mut world, player_entity);
        let second = persist_player_entity_non_blocking(&mut world, player_entity);
        let immediate = persist_player_entity_immediate(&mut world, player_entity);
        assert!(first.is_some(), "冷卻期滿後的首次非阻塞保存應立即派發");
        assert!(second.is_none(), "冷卻期內重複非阻塞保存應改為延後合併");
        assert!(immediate.is_some(), "關機／強制保存應繞過節流立即派發");

        worker.shutdown().await.expect("關閉背景 worker 失敗");
    }

    #[tokio::test]
    async fn test_player_only_stat_lock_and_skill_gain_changes_are_persisted() {
        let dir = tempfile::tempdir().expect("建立臨時目錄失敗");
        let db_path = dir.path().join("player_stat_skill_persist.db");
        let inner_store = Arc::new(
            crate::persistence::SqliteEntityStore::open(&db_path).expect("開啟 SQLite 失敗"),
        );
        let store: Arc<dyn crate::persistence::EntityStore> = inner_store.clone();
        let worker = crate::persistence::SnapshotPersistenceHandle::spawn(store.clone(), 32)
            .expect("建立背景快照 worker 失敗");

        let mut world = World::new();
        let mut persistence = PersistenceSystem::new(Some(store), None, Default::default());
        persistence.set_snapshot_worker(worker.clone());
        world.insert_resource(persistence);
        world.insert_resource(PlayerPersistenceThrottle::with_interval(
            Duration::from_millis(30),
        ));

        let mut player = Player::new("acct_skill", "SkillHero", 0x0002_0001);
        player.strength = 100;
        player.dexterity = 80;
        player.intelligence = 70;
        player.stat_cap = 225;
        player.stat_max = 100;

        let mut skills = SkillSet::new();
        let mut swordsmanship = Skill::new(SkillId::Swordsmanship, "Swordsmanship");
        swordsmanship.value = 50.0;
        skills.add_skill(swordsmanship);

        let entity = world
            .spawn((
                SessionLink {
                    session_id: SessionId(7),
                    player_serial: 0x0002_0001,
                    persistent_entity_id: 9001,
                },
                player,
                skills,
                Transform::new(Vec3::new(100.0, 200.0, 0.0), 0, 0),
                CombatStats {
                    strength: 100,
                    dexterity: 80,
                    intelligence: 70,
                    ..CombatStats::default()
                },
            ))
            .id();

        // 僅修改 Player（三圍上限與鎖定），不觸碰 CombatStats / SkillSet，
        // 驗證變更偵測確實涵蓋 Player 組件本身。
        {
            let mut player = world.get_mut::<Player>(entity).expect("玩家應存在");
            player.stat_cap = 240;
            player.stat_max = 105;
            player.strength_lock = StatLockState::Down;
            player.dexterity_lock = StatLockState::Locked;
            player.intelligence_lock = StatLockState::Up;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        player_state_persistence_system(&mut world);
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("三圍鎖定落盤失敗");

        let mut reload_world = World::new();
        let reloaded = inner_store
            .load_entity(9001, &mut reload_world)
            .expect("應能載入玩家實體");
        let loaded_player = reload_world.get::<Player>(reloaded).expect("應還原 Player");
        assert_eq!(loaded_player.stat_cap, 240);
        assert_eq!(loaded_player.stat_max, 105);
        assert_eq!(loaded_player.strength_lock, StatLockState::Down);
        assert_eq!(loaded_player.dexterity_lock, StatLockState::Locked);
        assert_eq!(loaded_player.intelligence_lock, StatLockState::Up);

        // 技能 +0.1 成長與鎖定變更同樣應落盤（值／上限／鎖定狀態）
        {
            let mut skills = world.get_mut::<SkillSet>(entity).expect("技能組應存在");
            assert!(skills.gain_skill(SkillId::Swordsmanship, 0.1));
            let skill = skills
                .get_skill_mut(SkillId::Swordsmanship)
                .expect("應有劍術技能");
            skill.cap = 100.0;
            skill.lock_state = SkillLockState::Locked;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        player_state_persistence_system(&mut world);
        worker
            .flush(Duration::from_secs(2))
            .await
            .expect("技能成長落盤失敗");

        let mut reload_world = World::new();
        let reloaded = inner_store
            .load_entity(9001, &mut reload_world)
            .expect("應能載入玩家實體");
        let loaded_skills = reload_world
            .get::<SkillSet>(reloaded)
            .expect("應還原 SkillSet");
        let swordsmanship = loaded_skills
            .get_skill(SkillId::Swordsmanship)
            .expect("應還原劍術技能");
        assert!(
            (swordsmanship.value - 50.1).abs() < 1e-4,
            "技能 +0.1 應落盤，實際 {}",
            swordsmanship.value
        );
        assert_eq!(swordsmanship.cap, 100.0);
        assert_eq!(swordsmanship.lock_state, SkillLockState::Locked);

        worker.shutdown().await.expect("關閉背景 worker 失敗");
    }

    #[tokio::test]
    async fn test_global_batch_coalescing_and_atomic_ground_drop_persistence() {
        use crate::core::ecs::components::Item;
        use crate::core::item_network::ItemLocation;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug)]
        struct CountingBatchStore {
            inner: Arc<crate::persistence::SqliteEntityStore>,
            single_writes: Arc<AtomicUsize>,
            batch_writes: Arc<AtomicUsize>,
            saved_rows: Arc<AtomicUsize>,
        }

        impl crate::persistence::EntityStore for CountingBatchStore {
            fn snapshot_entity(&self, entity: Entity, world: &World) -> Option<EntityData> {
                self.inner.snapshot_entity(entity, world)
            }
            fn snapshot_entities(&self, entities: &[Entity], world: &World) -> Vec<EntityData> {
                self.inner.snapshot_entities(entities, world)
            }
            fn save_entity_data(&self, entity_data: &EntityData) -> PersistenceResult<()> {
                self.single_writes.fetch_add(1, Ordering::SeqCst);
                self.saved_rows.fetch_add(1, Ordering::SeqCst);
                self.inner.save_entity_data(entity_data)
            }
            fn save_entities_data(&self, entities: &[EntityData]) -> PersistenceResult<()> {
                self.batch_writes.fetch_add(1, Ordering::SeqCst);
                self.saved_rows.fetch_add(entities.len(), Ordering::SeqCst);
                self.inner.save_entities_data(entities)
            }
            fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData> {
                self.inner.load_entity_data(entity_id)
            }
            fn save_entity(&self, entity: Entity, world: &World) -> PersistenceResult<()> {
                self.inner.save_entity(entity, world)
            }
            fn save_entities(&self, entities: &[Entity], world: &World) -> PersistenceResult<()> {
                self.inner.save_entities(entities, world)
            }
            fn load_entity(&self, entity_id: u64, world: &mut World) -> PersistenceResult<Entity> {
                self.inner.load_entity(entity_id, world)
            }
            fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()> {
                self.inner.delete_entity(entity_id)
            }
            fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>> {
                self.inner.get_all_entity_ids()
            }
            fn entity_exists(&self, entity_id: u64) -> bool {
                self.inner.entity_exists(entity_id)
            }
        }

        let dir = tempfile::tempdir().expect("建立暫存目錄失敗");
        let db_path = dir.path().join("global_batch_test.db");
        let inner_store = Arc::new(
            crate::persistence::SqliteEntityStore::open(&db_path).expect("開啟 SQLite 失敗"),
        );
        let single_writes = Arc::new(AtomicUsize::new(0));
        let batch_writes = Arc::new(AtomicUsize::new(0));
        let saved_rows = Arc::new(AtomicUsize::new(0));
        let store: Arc<dyn crate::persistence::EntityStore> = Arc::new(CountingBatchStore {
            inner: Arc::clone(&inner_store),
            single_writes: Arc::clone(&single_writes),
            batch_writes: Arc::clone(&batch_writes),
            saved_rows: Arc::clone(&saved_rows),
        });
        let worker = crate::persistence::SnapshotPersistenceHandle::spawn(store.clone(), 64)
            .expect("建立背景 worker 失敗");

        let mut world = World::new();
        let mut persistence = PersistenceSystem::new(Some(store), None, Default::default());
        persistence.set_snapshot_worker(worker.clone());
        world.insert_resource(persistence);
        world.insert_resource(PlayerPersistenceThrottle::with_interval(
            Duration::from_millis(80),
        ));

        let p1 = world
            .spawn((
                SessionLink {
                    session_id: SessionId(1),
                    player_serial: 0x0001_0001,
                    persistent_entity_id: 1001,
                },
                Player::new("acct1", "P1", 0x0001_0001),
                Transform::new(Vec3::new(10.0, 10.0, 0.0), 0, 0),
                CombatStats::default(),
            ))
            .id();
        let p2 = world
            .spawn((
                SessionLink {
                    session_id: SessionId(2),
                    player_serial: 0x0001_0002,
                    persistent_entity_id: 1002,
                },
                Player::new("acct2", "P2", 0x0001_0002),
                Transform::new(Vec3::new(20.0, 20.0, 0.0), 0, 0),
                CombatStats::default(),
            ))
            .id();

        // 首輪先觸發一次建立全域視窗起點
        assert!(persist_player_entity_non_blocking(&mut world, p1).is_some());
        worker.flush(Duration::from_secs(2)).await.expect("flush 1");
        single_writes.store(0, Ordering::SeqCst);
        batch_writes.store(0, Ordering::SeqCst);
        saved_rows.store(0, Ordering::SeqCst);

        // 同一視窗內 p1、p2 分別在不同時間產生新數據並呼叫 non_blocking，均不得立刻觸發獨立交易
        if let Some(mut tf) = world.get_mut::<Transform>(p1) {
            tf.position.x += 5.0;
        }
        if let Some(mut tf) = world.get_mut::<Transform>(p2) {
            tf.position.x += 5.0;
        }
        assert!(persist_player_entity_non_blocking(&mut world, p1).is_none());
        assert!(persist_player_entity_non_blocking(&mut world, p2).is_none());
        worker.flush(Duration::from_secs(2)).await.expect("flush 2");
        assert_eq!(single_writes.load(Ordering::SeqCst), 0);
        assert_eq!(batch_writes.load(Ordering::SeqCst), 0);

        // 全域視窗到期後，單一 batch 寫入同時包含 p1 與 p2
        tokio::time::sleep(Duration::from_millis(100)).await;
        player_state_persistence_system(&mut world);
        worker.flush(Duration::from_secs(2)).await.expect("flush 3");
        assert_eq!(single_writes.load(Ordering::SeqCst), 0);
        assert_eq!(batch_writes.load(Ordering::SeqCst), 1);
        assert_eq!(saved_rows.load(Ordering::SeqCst), 2);

        // 驗證跨實體原子寫入：玩家與地面物品於同一個 save_entities_data 事務提交
        batch_writes.store(0, Ordering::SeqCst);
        saved_rows.store(0, Ordering::SeqCst);
        let ground_item = world
            .spawn((
                Item {
                    item_id: 0x0EED,
                    amount: 50,
                    ..Item::default()
                },
                Transform::new(Vec3::new(11.0, 10.0, 0.0), 0, 0),
                ItemLocation::Ground,
            ))
            .id();
        let count = persist_player_and_entities_atomic(&mut world, p1, &[ground_item]);
        assert_eq!(count, 2);
        worker.flush(Duration::from_secs(2)).await.expect("flush 4");
        assert_eq!(batch_writes.load(Ordering::SeqCst), 1);
        assert_eq!(saved_rows.load(Ordering::SeqCst), 2);
        assert!(inner_store.entity_exists(ground_item.to_bits()));

        // 驗證沒有新數據產生時（即使觸動 Bevy Mut<Transform> 變更標記），5 秒批量保存會跳過不調用 SQLite
        single_writes.store(0, Ordering::SeqCst);
        batch_writes.store(0, Ordering::SeqCst);
        saved_rows.store(0, Ordering::SeqCst);
        if let Some(mut tf) = world.get_mut::<Transform>(p1) {
            // 僅觸發 Bevy 變更標記而不改變數值，驗證無新數據時批量保存會跳過
            bevy_ecs::change_detection::DetectChangesMut::set_changed(&mut tf);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        player_state_persistence_system(&mut world);
        worker.flush(Duration::from_secs(2)).await.expect("flush 5");
        assert_eq!(single_writes.load(Ordering::SeqCst), 0);
        assert_eq!(batch_writes.load(Ordering::SeqCst), 0);
        assert_eq!(saved_rows.load(Ordering::SeqCst), 0);

        worker.shutdown().await.expect("關閉背景 worker 失敗");
    }

    #[test]
    fn test_status_bar_0x11_flag_0x06_combat_and_equipment_bonuses_sync() {
        use crate::core::ecs::components::Item;
        use crate::core::ecs::systems::combat::{ElementalResistances, EquipmentCombatBonuses};
        use crate::core::ecs::systems::item::{WeaponStats, WeaponType};
        use crate::core::ecs::systems::skill::SkillSet;
        use crate::core::item_network::{ITEM_ID_GOLD, PlayerEquipment, layer};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0x0777, 150, 150);
        let _ = drain(&mut rx);

        let player_ent = world
            .resource::<EntityMappingManager>()
            .get_entity(0x0777)
            .expect("玩家應已建立");

        // 設定戰鬥屬性與技能：Str=80, Stam=60(+10% SSI), Swordsmanship=80(+8% HCI, +4% DCI),
        // Tactics=60(+37.5% DI), Anatomy=50(+25% DI), Parrying=60, Inscription=50(+5% SDI)
        if let Some(mut stats) = world.get_mut::<CombatStats>(player_ent) {
            stats.strength = 80;
            stats.stamina = 60;
            stats.max_stamina = 60;
            stats.damage_bonus = 5;
            stats.swing_speed_increase = 10;
            stats.faster_casting = 1;
            stats.faster_cast_recovery = 2;
        }
        let mut skills = SkillSet::new();
        for (sid_k, val) in [
            (SkillId::Swordsmanship, 80.0),
            (SkillId::Tactics, 60.0),
            (SkillId::Anatomy, 50.0),
            (SkillId::Parrying, 60.0),
            (SkillId::Inscription, 50.0),
        ] {
            let mut sk = crate::core::ecs::systems::skill::Skill::new(sid_k, "skill");
            sk.value = val;
            skills.add_skill(sk);
        }
        world.entity_mut(player_ent).insert(skills);

        // 背包確保有 100 金幣且 TithingPoints = 0
        let bp_ent = world
            .get::<PlayerEquipment>(player_ent)
            .and_then(|peq| peq.backpack_entity)
            .expect("玩家應有背包");
        if let Some(mut cont) =
            world.get_mut::<crate::core::ecs::systems::inventory::Container>(bp_ent)
        {
            cont.items.clear();
        }
        let gold_ent = world
            .spawn(Item {
                item_id: ITEM_ID_GOLD,
                amount: 100,
                weight: 1,
                movable: true,
                name: "Gold Coins".to_string(),
                ..Item::default()
            })
            .id();
        if let Some(mut cont) =
            world.get_mut::<crate::core::ecs::systems::inventory::Container>(bp_ent)
        {
            cont.items.push(gold_ent);
        }

        // 裝備武器、盾牌與帶詞綴飾品
        let sword = world
            .spawn((
                Item {
                    item_id: 0x13FE,
                    amount: 1,
                    weight: 6,
                    movable: true,
                    name: "Katana".to_string(),
                    ..Item::default()
                },
                WeaponStats {
                    min_damage: 11,
                    max_damage: 13,
                    attack_speed: 2.5,
                    weapon_type: WeaponType::Sword,
                    range: 1,
                    damage_bonus: 0,
                    hit_chance_bonus: 0,
                },
                EquipmentCombatBonuses {
                    hit_chance_increase: 10,
                    damage_increase: 20,
                    swing_speed_increase: 15,
                    ..EquipmentCombatBonuses::default()
                },
            ))
            .id();
        let shield = world
            .spawn((
                Item {
                    item_id: 0x1B76,
                    amount: 1,
                    weight: 8,
                    movable: true,
                    name: "Heater Shield".to_string(),
                    ..Item::default()
                },
                ElementalResistances::new(10, 5, 4, 3, 2),
                EquipmentCombatBonuses {
                    defense_chance_increase: 10,
                    ..EquipmentCombatBonuses::default()
                },
            ))
            .id();
        let ring = world
            .spawn((
                Item {
                    item_id: 0x108A,
                    amount: 1,
                    weight: 1,
                    movable: true,
                    name: "Mage Ring".to_string(),
                    ..Item::default()
                },
                EquipmentCombatBonuses {
                    lower_reagent_cost: 20,
                    spell_damage_increase: 12,
                    faster_cast_recovery: 2,
                    faster_casting: 1,
                    lower_mana_cost: 8,
                    luck: 50,
                    max_physical_resist_bonus: 5,
                    ..EquipmentCombatBonuses::default()
                },
            ))
            .id();

        if let Some(mut peq) = world.get_mut::<PlayerEquipment>(player_ent) {
            peq.layers.push((layer::ONE_HANDED, sword));
            peq.layers.push((layer::TWO_HANDED, shield));
            peq.layers.push((layer::RING, ring));
        }

        let pkt = build_status_bar_packet(&world, player_ent, 0x0777, true)
            .expect("應成功建立玩家 0x11 狀態封包");
        let raw = pkt.encode();
        assert_eq!(raw.len(), 121);
        assert_eq!(raw[0], 0x11);
        assert_eq!(raw[42], 0x06);

        // Gold (58..62) = 100，TithingPoints (87..91) = 0，兩者不應錯位
        assert_eq!(
            u32::from_be_bytes([raw[58], raw[59], raw[60], raw[61]]),
            100
        );
        assert_eq!(u32::from_be_bytes([raw[87], raw[88], raw[89], raw[90]]), 0);

        // 五系抗性與抗性上限（物理含飾品 +5 = 75，其餘預設 70）
        assert!(u16::from_be_bytes([raw[62], raw[63]]) >= 10);
        assert_eq!(u16::from_be_bytes([raw[91], raw[92]]), 75);
        assert_eq!(u16::from_be_bytes([raw[93], raw[94]]), 70);
        assert_eq!(u16::from_be_bytes([raw[95], raw[96]]), 70);
        assert_eq!(u16::from_be_bytes([raw[97], raw[98]]), 70);
        assert_eq!(u16::from_be_bytes([raw[99], raw[100]]), 70);

        // 戰鬥與法術加成驗證
        assert_eq!(u16::from_be_bytes([raw[81], raw[82]]), 50); // Luck
        assert_eq!(u16::from_be_bytes([raw[101], raw[102]]), 23); // DCI: floor(60*0.15 + 80*0.05) + 10 = 13 + 10
        assert_eq!(u16::from_be_bytes([raw[103], raw[104]]), 45); // MaxDCI
        assert_eq!(u16::from_be_bytes([raw[105], raw[106]]), 18); // HCI: floor(80/10) + 10 = 18
        assert_eq!(u16::from_be_bytes([raw[107], raw[108]]), 35); // SSI: (60/30)*5 + 10 + 15 = 35
        assert_eq!(u16::from_be_bytes([raw[109], raw[110]]), 88); // DI: round(37.5 + 25.0 + 25.0) = 88
        assert_eq!(u16::from_be_bytes([raw[111], raw[112]]), 20); // LRC
        assert_eq!(u16::from_be_bytes([raw[113], raw[114]]), 17); // SDI: floor(50/10) + 12 = 17
        assert_eq!(u16::from_be_bytes([raw[115], raw[116]]), 4); // FCR: 2 + 2
        assert_eq!(u16::from_be_bytes([raw[117], raw[118]]), 2); // FC: 1 + 1
        assert_eq!(u16::from_be_bytes([raw[119], raw[120]]), 8); // LMC

        // 卸下飾品並刷新狀態面板，確認即時下發更新後的 121-byte 封包
        if let Some(mut peq) = world.get_mut::<PlayerEquipment>(player_ent) {
            peq.layers.retain(|&(_, ent)| ent != ring);
        }
        send_player_status_bar_refresh(&mut world, sid, player_ent, 0x0777);
        let evs = drain(&mut rx);
        let refreshed = evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendRawPacket(b) if b.len() == 121 && b[0] == 0x11 => Some(b),
                _ => None,
            })
            .expect("卸下裝備刷新應立即下發 121-byte 0x11 封包");
        assert_eq!(u16::from_be_bytes([refreshed[81], refreshed[82]]), 0); // Luck 回落
        assert_eq!(u16::from_be_bytes([refreshed[91], refreshed[92]]), 70); // MaxPhysical 回落
        assert_eq!(u16::from_be_bytes([refreshed[111], refreshed[112]]), 0); // LRC 回落
        assert_eq!(u16::from_be_bytes([refreshed[113], refreshed[114]]), 5); // SDI 僅餘 Inscription +5
    }

    #[test]
    fn test_aoi_opl_0xdc_mega_cliloc_0xd6_and_single_click_0x09_for_npc_monster_animal() {
        use crate::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};

        let (mut world, sender) = setup_world();

        // 1) FunctionalNpc（僅傳入人名，spawn_functional_npc 自動補齊職業）
        let fn_banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Aldric",
            Transform::new(Vec3::new(1501.0, 1620.0, 0.0), 0, 0),
        );
        world.entity_mut(fn_banker).insert(UoAppearance {
            body_type: 400,
            notoriety: 1,
            ..UoAppearance::default()
        });
        let fn_banker_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(fn_banker);
        world
            .entity_mut(fn_banker)
            .insert(NetworkSerial::new(fn_banker_serial));

        // 2) 純人名 name_mod + 中文職業 Tag 應組合為 "Marcus the Blacksmith"
        let smith = world
            .spawn((
                Transform::new(Vec3::new(1502.0, 1620.0, 0.0), 0, 0),
                Mobile {
                    name_mod: Some("Marcus".to_string()),
                    ..Mobile::default()
                },
                UoAppearance {
                    body_type: 400,
                    notoriety: 1,
                    ..UoAppearance::default()
                },
                Tag::new("鐵匠"),
            ))
            .id();
        let smith_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(smith);
        world
            .entity_mut(smith)
            .insert(NetworkSerial::new(smith_serial));

        // 3) 怪物（中文名稱）
        let monster = world
            .spawn((
                Transform::new(Vec3::new(1503.0, 1620.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 79,
                    notoriety: 6,
                    ..UoAppearance::default()
                },
                Tag::new("巫妖領主"),
            ))
            .id();
        let monster_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(monster);
        world
            .entity_mut(monster)
            .insert(NetworkSerial::new(monster_serial));

        // 4) 動物（常見簡稱中文名）
        let animal = world
            .spawn((
                Transform::new(Vec3::new(1504.0, 1620.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 201,
                    notoriety: 3,
                    ..UoAppearance::default()
                },
                Tag::new("貓"),
            ))
            .id();
        let animal_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(animal);
        world
            .entity_mut(animal)
            .insert(NetworkSerial::new(animal_serial));

        // 玩家登入進入視線：應收到 0x78 + 0x98 + 0xDC OplInfo
        let (sid, mut rx) = join(&mut world, &sender, 0xF1, 1500, 1620);
        let enter_evs = drain(&mut rx);

        let expected = [
            (fn_banker_serial, "Aldric the Banker"),
            (smith_serial, "Marcus the Blacksmith"),
            (monster_serial, "Lich Lord"),
            (animal_serial, "Cat"),
        ];
        let mut opl_hashes = HashMap::new();
        for (target_serial, expected_name) in expected {
            assert!(
                enter_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::DrawObject { serial, .. })
                    if *serial == target_serial
                )),
                "進入視野應收到 {expected_name} 的 0x78 DrawObject"
            );
            assert!(
                enter_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse { serial, name })
                    if *serial == target_serial && name == expected_name
                )),
                "進入視野應收到 {expected_name} 的 0x98 名稱"
            );
            let hash = enter_evs
                .iter()
                .find_map(|e| match e {
                    EcsToNetEvent::SendPacket(UoPacket::OplInfo { serial, hash })
                        if *serial == target_serial =>
                    {
                        Some(*hash)
                    }
                    _ => None,
                })
                .expect("進入視野應主動收到 0xDC OplInfo");
            assert_ne!(hash, 0, "0xDC OplInfo hash 不得為 0");
            opl_hashes.insert(target_serial, hash);
        }

        // 模擬客戶端送出 0xD6 MegaCliloc 批次查詢
        sender
            .try_send(NetToEcsCommand::PlayerMegaClilocQuery {
                session_id: sid,
                player_serial: 0xF1,
                target_serials: vec![
                    fn_banker_serial,
                    smith_serial,
                    monster_serial,
                    animal_serial,
                ],
            })
            .expect("送出 0xD6 查詢失敗");
        process_network_commands_in_world(&mut world);
        let cliloc_evs = drain(&mut rx);

        for (target_serial, expected_name) in expected {
            let expected_hash = opl_hashes.get(&target_serial).copied().unwrap_or(0);
            let matched = cliloc_evs.iter().any(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MegaClilocResponse {
                    serial,
                    hash,
                    properties,
                }) if *serial == target_serial => {
                    *hash == expected_hash
                        && properties.len() == 1
                        && properties[0].cliloc_id == OPL_CLILOC_MOBILE_NAME
                        && properties[0].arguments == format!("\t{expected_name}\t")
                }
                _ => false,
            });
            assert!(
                matched,
                "0xD6 回應應與 0xDC hash 一致且包含 {expected_name}"
            );
        }

        // 模擬客戶端單擊 0x09（NPC 與怪物）
        sender
            .try_send(NetToEcsCommand::PlayerSingleClick {
                session_id: sid,
                player_serial: 0xF1,
                target_serial: fn_banker_serial,
            })
            .expect("送出 NPC 0x09 失敗");
        sender
            .try_send(NetToEcsCommand::PlayerSingleClick {
                session_id: sid,
                player_serial: 0xF1,
                target_serial: monster_serial,
            })
            .expect("送出怪物 0x09 失敗");
        process_network_commands_in_world(&mut world);
        let click_evs = drain(&mut rx);

        for (target_serial, expected_name) in [
            (fn_banker_serial, "Aldric the Banker"),
            (monster_serial, "Lich Lord"),
        ] {
            assert!(
                click_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MessageUnicode {
                        serial,
                        speech_type: 0x06,
                        text,
                        ..
                    }) if *serial == target_serial && text == expected_name
                )),
                "0x09 單擊應回傳 0xAE Label: {expected_name}"
            );
            assert!(
                click_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MobileNameResponse { serial, name })
                    if *serial == target_serial && name == expected_name
                )),
                "0x09 單擊應同步補發 0x98 名稱"
            );
            assert!(
                click_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::OplInfo { serial, .. })
                    if *serial == target_serial
                )),
                "0x09 單擊應同步補發 0xDC OplInfo"
            );
        }
    }

    /// 書本（法術書與一般文字書）不得回覆 `0xDC` OplInfo 或 `0xD6` MegaCliloc：
    /// ClassicUO 一收到書本的 MegaCliloc 就會 `RequestUpdateContents()` → `CreateBook()`
    /// → `SetActivePage(1)`，使玩家翻到的頁碼被重置回第 1 頁（滑鼠移開 Gump 懸停書本即觸發）。
    #[test]
    fn test_book_items_skip_opl_0xdc_and_0xd6_to_preserve_gump_page() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xF3, 1500, 1620);
        let _ = drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xF3)
            .expect("玩家實體應存在");

        let spawn_item = |world: &mut World, item_id: u16, name: &str| {
            world
                .spawn((
                    Item {
                        item_id,
                        name: name.to_string(),
                        ..Item::default()
                    },
                    ItemLocation::Backpack { owner: player },
                ))
                .id()
        };
        let spellbook = spawn_item(&mut world, 0x0EFA, "Magery Spellbook");
        world
            .entity_mut(spellbook)
            .insert(SpellbookComponent::new(SpellbookType::Magery));
        let text_book = spawn_item(&mut world, 0x0FF0, "A Book");
        // 對照組：非書本物品仍須正常取得 OPL，避免過度抑制。
        let rock = spawn_item(&mut world, 0x1363, "Rock");

        let (spellbook_serial, text_book_serial, rock_serial) = {
            let mut mapping = world.resource_mut::<EntityMappingManager>();
            let serials = (
                mapping.register_entity(spellbook),
                mapping.register_entity(text_book),
                mapping.register_entity(rock),
            );
            serials
        };
        for (entity, serial) in [
            (spellbook, spellbook_serial),
            (text_book, text_book_serial),
            (rock, rock_serial),
        ] {
            world.entity_mut(entity).insert(NetworkSerial::new(serial));
        }

        let targets = [spellbook_serial, text_book_serial, rock_serial];

        // 0x09 單擊：書本仍要回 0xAE 名稱標籤，但不得回 0xDC。
        for &target_serial in &targets {
            sender
                .try_send(NetToEcsCommand::PlayerSingleClick {
                    session_id: sid,
                    player_serial: 0xF3,
                    target_serial,
                })
                .expect("送出 0x09 單擊失敗");
        }
        process_network_commands_in_world(&mut world);
        let click_evs = drain(&mut rx);

        for (target_serial, expected_name) in [
            (spellbook_serial, "Magery Spellbook"),
            (text_book_serial, "A Book"),
        ] {
            assert!(
                click_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { serial, text, .. })
                    if *serial == target_serial && text == expected_name
                )),
                "書本 0x09 仍應回 0xAE 名稱標籤: {expected_name}"
            );
            assert!(
                !click_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::OplInfo { serial, .. })
                    if *serial == target_serial
                )),
                "書本 0x09 不得回 0xDC OplInfo（會重置翻頁頁碼）"
            );
        }
        assert!(
            click_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::OplInfo { serial, .. })
                if *serial == rock_serial
            )),
            "非書本物品仍應取得 0xDC OplInfo"
        );

        // 0xD6 MegaCliloc 查詢：書本不得回 0xD6，非書本仍須回覆。
        sender
            .try_send(NetToEcsCommand::PlayerMegaClilocQuery {
                session_id: sid,
                player_serial: 0xF3,
                target_serials: targets.to_vec(),
            })
            .expect("送出 0xD6 查詢失敗");
        process_network_commands_in_world(&mut world);
        let cliloc_evs = drain(&mut rx);

        for target_serial in [spellbook_serial, text_book_serial] {
            assert!(
                !cliloc_evs.iter().any(|e| matches!(
                    e,
                    EcsToNetEvent::SendPacket(UoPacket::MegaClilocResponse { serial, .. })
                    if *serial == target_serial
                )),
                "書本 0xD6 查詢不得回 MegaClilocResponse（會重建 Gump 並重置頁碼）"
            );
        }
        assert!(
            cliloc_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MegaClilocResponse { serial, .. })
                if *serial == rock_serial
            )),
            "非書本物品仍應回 0xD6 MegaClilocResponse"
        );
    }

    #[test]
    fn test_handle_bank_command_in_world_never_silent_on_denied_or_missing_session_link() {
        let (mut world, sender) = setup_world();
        let player_serial = 0xF4;
        let (sid, mut rx) = join(&mut world, &sender, player_serial, 1500, 1620);
        let _ = drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(player_serial)
            .expect("玩家實體應存在");

        // 在玩家旁放一位 Banker
        world.spawn((
            Transform::new(Vec3::new(1502.0, 1620.0, 0.0), 0, 0),
            Mobile::default(),
            Banker,
        ));

        // 1. 缺 SessionLink 且 EntityMappingManager 未註冊玩家序號 → 仍應開箱或下發系統訊息（不靜默）
        world.entity_mut(player).remove::<SessionLink>();
        world
            .resource_mut::<EntityMappingManager>()
            .unregister_entity(player);
        handle_bank_command_in_world(&mut world, sid, player, player_serial, BankSpeechCommand::Open);
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { .. })
                    | EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { .. })
            )),
            "缺 SessionLink 與映射時不得靜默無反應，實際={evs:?}"
        );

        // 2. PlayerMissingTransform → 必下發系統訊息
        world.entity_mut(player).remove::<Transform>();
        handle_bank_command_in_world(&mut world, sid, player, player_serial, BankSpeechCommand::Open);
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { .. })
            )),
            "PlayerMissingTransform 不得靜默，應下發系統訊息，實際={evs:?}"
        );

        // 3. PlayerNotFound → 必下發系統訊息
        world.despawn(player);
        handle_bank_command_in_world(&mut world, sid, player, player_serial, BankSpeechCommand::Open);
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { .. })
            )),
            "PlayerNotFound 不得靜默，應下發系統訊息，實際={evs:?}"
        );
    }

    #[test]
    fn test_bank_box_deposit_logout_relogin_and_new_char_flow() {
        let (mut world, sender) = setup_world();
        let player_serial = 0xF5;
        let expected_bank_serial = crate::core::item_network::bank_box_serial(player_serial);

        // 在安全區旁放一位 Banker
        world.spawn((
            Transform::new(Vec3::new(1502.0, 1620.0, 0.0), 0, 0),
            Mobile::default(),
            Banker,
        ));

        // 1. 新角色首次登入並說 bank：應透過惰性路徑成功建立並開啟銀行箱
        let (sid1, mut rx1) = join(&mut world, &sender, player_serial, 1500, 1620);
        let _ = drain(&mut rx1);
        let player1 = world
            .resource::<EntityMappingManager>()
            .get_entity(player_serial)
            .expect("新角玩家實體應存在");

        handle_bank_command_in_world(&mut world, sid1, player1, player_serial, BankSpeechCommand::Open);
        let new_char_evs = drain(&mut rx1);
        assert!(
            new_char_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                    item_serial,
                    layer: crate::core::item_network::layer::BANK_BOX,
                    ..
                }) if *item_serial == expected_bank_serial
            )),
            "新角首次開箱應下發 0x2E，實際={new_char_evs:?}"
        );
        assert!(
            new_char_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, .. })
                    if *serial == expected_bank_serial
            )),
            "新角首次開箱應下發 0x24，實際={new_char_evs:?}"
        );

        // 2. 存入金幣到銀行箱
        let bank_container = world
            .get::<crate::core::item_network::BankBox>(player1)
            .expect("開箱後應有 BankBox")
            .container;
        let gold_entity = world
            .spawn((
                crate::core::ecs::components::Item {
                    item_id: crate::core::item_network::ITEM_ID_GOLD,
                    amount: 777,
                    weight: 777,
                    stackable: true,
                    movable: true,
                    name: "Gold".to_string(),
                    ..crate::core::ecs::components::Item::default()
                },
                ItemLocation::BankBox { owner: player1 },
                crate::core::item_network::ContainerPosition { x: 25, y: 25 },
            ))
            .id();
        let gold_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_item(gold_entity);
        world
            .entity_mut(gold_entity)
            .insert(NetworkSerial::new(gold_serial));
        assert!(
            world
                .get_mut::<crate::core::ecs::systems::inventory::Container>(bank_container)
                .is_some_and(|mut c| c.add_item(gold_entity, 777))
        );
        let saved_items = crate::core::item_network::capture_player_items(&world, player1);
        assert_eq!(saved_items.bank_box.len(), 1);

        // 3. 登出：先擷取快照再 despawn，並徹底清理 EntityMappingManager 中的銀行箱序列號
        let (reply_tx, mut reply_rx) = tokio::sync::oneshot::channel();
        despawn_player_entity_and_notify_with_reply(
            &mut world,
            player1,
            Some(player_serial),
            Some(reply_tx),
        );
        assert!(
            matches!(
                reply_rx.try_recv(),
                Ok(DisconnectPersistResult::FallbackSnapshot(_))
            ),
            "登出應先擷取快照再 despawn"
        );
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(expected_bank_serial)
                .is_none(),
            "登出後銀行箱序列號應已反註冊"
        );

        // 4. 重登（帶入保存的 PersistedPlayerItems）：應還原銀行箱與金幣，且 LoginComplete 後已下發 0x2E
        let sid2 = sender.allocate_session_id();
        let (out_tx2, mut rx2) = sender.create_outbound_channel();
        let addr2: SocketAddr = "127.0.0.1:0".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr: addr2,
                outbound_tx: out_tx2,
            })
            .expect("註冊會話應成功");
        let mut profile = crate::core::network_bridge::PlayerInitProfile::default();
        profile.items = Some(saved_items);
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "acc".to_string(),
                character_name: "Tester".to_string(),
                player_serial,
                player_entity_id: u64::from(player_serial),
                x: 1500,
                y: 1620,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(profile),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let login_evs = drain(&mut rx2);
        assert!(
            login_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::EquipUpdate {
                    item_serial,
                    layer: crate::core::item_network::layer::BANK_BOX,
                    ..
                }) if *item_serial == expected_bank_serial
            )),
            "重登有銀行物品時，LoginComplete 後應下發 0x2E (Layer 0x1D)，實際={login_evs:?}"
        );

        let player2 = world
            .resource::<EntityMappingManager>()
            .get_entity(player_serial)
            .expect("重登玩家實體應存在");
        handle_bank_command_in_world(&mut world, sid2, player2, player_serial, BankSpeechCommand::Open);
        let relogin_bank_evs = drain(&mut rx2);
        assert!(
            relogin_bank_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, .. })
                    if *serial == expected_bank_serial
            )),
            "重登後說 bank 應下發 0x24 ContainerOpen，實際={relogin_bank_evs:?}"
        );
        assert!(
            relogin_bank_evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items })
                    if items.iter().any(|entry| entry.amount == 777)
            )),
            "重登後開箱應包含存入的金幣，實際={relogin_bank_evs:?}"
        );
    }

    #[test]
    fn test_opl_packets_sanitize_tiledata_placeholders() {
        let (_, item_pkt) = build_item_opl_packet_with_worth(0x4000_0001, "apple%s%", 50, None);
        match item_pkt {
            UoPacket::MegaClilocResponse { properties, .. } => {
                assert_eq!(properties[0].arguments, "apple");
                assert_eq!(properties[1].arguments, "Value: 50 gold");
            }
            other => panic!("預期 MegaClilocResponse，實際={other:?}"),
        }

        let (_, bacon_pkt) =
            build_item_opl_packet_with_worth(0x4000_0002, "slab%s% of bacon", 0, None);
        match bacon_pkt {
            UoPacket::MegaClilocResponse { properties, .. } => {
                assert_eq!(properties[0].arguments, "slab of bacon");
            }
            other => panic!("預期 MegaClilocResponse，實際={other:?}"),
        }

        let (_, equip_pkt) =
            build_item_opl_packet_with_worth(0x4000_0003, "katana", 120, Some((35, 50)));
        match equip_pkt {
            UoPacket::MegaClilocResponse { properties, .. } => {
                assert_eq!(properties.len(), 3);
                assert_eq!(properties[0].arguments, "katana");
                assert_eq!(properties[1].arguments, "Durability: 35/50");
                assert_eq!(properties[2].arguments, "Value: 120 gold");
            }
            other => panic!("預期 MegaClilocResponse，實際={other:?}"),
        }

        let (_, zero_max_pkt) =
            build_item_opl_packet_with_worth(0x4000_0004, "rock", 0, Some((0, 0)));
        match zero_max_pkt {
            UoPacket::MegaClilocResponse { properties, .. } => {
                assert_eq!(properties.len(), 1);
                assert_eq!(properties[0].arguments, "rock");
            }
            other => panic!("預期 MegaClilocResponse，實際={other:?}"),
        }

        let (_, mobile_pkt) = build_mobile_opl_packet(0x0000_0001, "Bob%s%");
        match mobile_pkt {
            UoPacket::MegaClilocResponse { properties, .. } => {
                assert_eq!(properties[0].arguments, "\tBob\t");
            }
            other => panic!("預期 MegaClilocResponse，實際={other:?}"),
        }
    }

    #[test]
    fn test_item_opl_resolves_machine_name_without_leaking_item_0x() {
        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xF5, 1500, 1620);
        let _ = drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xF5)
            .expect("玩家實體應存在");

        let apple = world
            .spawn((
                Item {
                    item_id: 0x09D0,
                    name: "item_0x09D0".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let apple_serial = {
            let mut mapping = world.resource_mut::<EntityMappingManager>();
            mapping.register_entity(apple)
        };
        world
            .entity_mut(apple)
            .insert(NetworkSerial::new(apple_serial));

        sender
            .try_send(NetToEcsCommand::PlayerSingleClick {
                session_id: sid,
                player_serial: 0xF5,
                target_serial: apple_serial,
            })
            .expect("送出 0x09 單擊失敗");
        process_network_commands_in_world(&mut world);
        let click_evs = drain(&mut rx);
        let click_text = click_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { serial, text, .. })
                    if *serial == apple_serial =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
            .expect("0x09 應回傳 0xAE 名稱標籤");
        assert!(
            !click_text.is_empty() && !click_text.contains("item_0x"),
            "0x09 名稱不得外洩機器名，實際={click_text:?}"
        );

        sender
            .try_send(NetToEcsCommand::PlayerMegaClilocQuery {
                session_id: sid,
                player_serial: 0xF5,
                target_serials: vec![apple_serial],
            })
            .expect("送出 0xD6 查詢失敗");
        process_network_commands_in_world(&mut world);
        let cliloc_evs = drain(&mut rx);
        let props = cliloc_evs
            .iter()
            .find_map(|e| match e {
                EcsToNetEvent::SendPacket(UoPacket::MegaClilocResponse {
                    serial,
                    properties,
                    ..
                }) if *serial == apple_serial => Some(properties.clone()),
                _ => None,
            })
            .expect("0xD6 應回傳 MegaClilocResponse");
        assert!(!props.is_empty(), "OPL properties 不得為空");
        assert!(
            !props[0].arguments.is_empty() && !props[0].arguments.contains("item_0x"),
            "OPL arguments 不得含 item_0x，實際={:?}",
            props[0].arguments
        );
        assert!(
            !props.iter().any(|p| p.arguments.starts_with("Durability:")),
            "食物（無 WeaponStats/ArmorStats）不得顯示 Durability 行，實際={props:?}"
        );

        let no_tiledata_item = world
            .spawn(Item {
                item_id: 0xFFFF,
                name: "item_0xFFFF".to_string(),
                ..Item::default()
            })
            .id();
        let fallback_name = resolve_item_opl_name(&world, no_tiledata_item, 0xFFFF);
        assert_eq!(fallback_name, "Item", "無 tiledata 可用時應回退 Item");
    }

    #[test]
    fn test_opl_durability_gate_and_dc_d6_hash_alignment() {
        use crate::core::ecs::systems::item::WeaponType;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xF6, 1500, 1620);
        let _ = drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xF6)
            .expect("玩家實體應存在");

        // 1. 金幣（Item::default() 耐久 100/100，無 WeaponStats/ArmorStats）不得顯示 Durability
        let gold = world
            .spawn((
                Item {
                    item_id: crate::core::item_network::ITEM_ID_GOLD,
                    amount: 500,
                    name: "Gold Coin".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let gold_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(gold);
        world
            .entity_mut(gold)
            .insert(NetworkSerial::new(gold_serial));

        // 2. 食材／試劑（無 WeaponStats/ArmorStats）不得顯示 Durability
        let reagent = world
            .spawn((
                Item {
                    item_id: 0x0F7A,
                    amount: 10,
                    name: "Black Pearl".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let reagent_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(reagent);
        world
            .entity_mut(reagent)
            .insert(NetworkSerial::new(reagent_serial));

        // 3. katana + WeaponStats 應顯示 Durability: 35/50
        let katana = world
            .spawn((
                Item {
                    item_id: 0x13FF,
                    durability: 35,
                    max_durability: 50,
                    worth: 120,
                    name: "katana".to_string(),
                    ..Item::default()
                },
                WeaponStats {
                    weapon_type: WeaponType::Sword,
                    ..WeaponStats::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let katana_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(katana);
        world
            .entity_mut(katana)
            .insert(NetworkSerial::new(katana_serial));

        for target_serial in [gold_serial, reagent_serial, katana_serial] {
            sender
                .try_send(NetToEcsCommand::PlayerSingleClick {
                    session_id: sid,
                    player_serial: 0xF6,
                    target_serial,
                })
                .expect("送出 0x09 單擊失敗");
        }
        process_network_commands_in_world(&mut world);
        let click_evs = drain(&mut rx);

        sender
            .try_send(NetToEcsCommand::PlayerMegaClilocQuery {
                session_id: sid,
                player_serial: 0xF6,
                target_serials: vec![gold_serial, reagent_serial, katana_serial],
            })
            .expect("送出 0xD6 查詢失敗");
        process_network_commands_in_world(&mut world);
        let cliloc_evs = drain(&mut rx);

        let find_dc_hash = |target: u32| -> u32 {
            click_evs
                .iter()
                .find_map(|e| match e {
                    EcsToNetEvent::SendPacket(UoPacket::OplInfo { serial, hash })
                        if *serial == target =>
                    {
                        Some(*hash)
                    }
                    _ => None,
                })
                .expect("0x09 應回傳 0xDC OplInfo")
        };
        let find_d6 = |target: u32| -> (u32, Vec<OplProperty>) {
            cliloc_evs
                .iter()
                .find_map(|e| match e {
                    EcsToNetEvent::SendPacket(UoPacket::MegaClilocResponse {
                        serial,
                        hash,
                        properties,
                    }) if *serial == target => Some((*hash, properties.clone())),
                    _ => None,
                })
                .expect("0xD6 應回傳 MegaClilocResponse")
        };

        let (gold_d6_hash, gold_props) = find_d6(gold_serial);
        assert_eq!(find_dc_hash(gold_serial), gold_d6_hash, "金幣 0xDC 與 0xD6 hash 必須一致");
        assert!(
            !gold_props.iter().any(|p| p.arguments.starts_with("Durability:")),
            "金幣不得顯示 Durability 行，實際={gold_props:?}"
        );

        let (reagent_d6_hash, reagent_props) = find_d6(reagent_serial);
        assert_eq!(
            find_dc_hash(reagent_serial),
            reagent_d6_hash,
            "試劑 0xDC 與 0xD6 hash 必須一致"
        );
        assert!(
            !reagent_props
                .iter()
                .any(|p| p.arguments.starts_with("Durability:")),
            "試劑不得顯示 Durability 行，實際={reagent_props:?}"
        );

        let (katana_d6_hash, katana_props) = find_d6(katana_serial);
        assert_eq!(
            find_dc_hash(katana_serial),
            katana_d6_hash,
            "katana 0xDC 與 0xD6 hash 必須一致"
        );
        assert!(
            katana_props
                .iter()
                .any(|p| p.arguments == "Durability: 35/50"),
            "katana 應顯示 Durability: 35/50，實際={katana_props:?}"
        );

        // 驗證堆疊刷新通道共用的 build_item_opl_packet_for_entity 產生完全一致的 hash
        let katana_item = world.get::<Item>(katana).expect("katana Item 應存在");
        let (refresh_hash, _) =
            build_item_opl_packet_for_entity(&world, katana, katana_serial, katana_item);
        assert_eq!(
            refresh_hash, katana_d6_hash,
            "堆疊刷新 0xDC hash 應與 0xD6 hash 一致"
        );
    }

    /// 模擬 restore 狀態：item_id 不在正列表且無 WeaponStats/ArmorStats 時，
    /// 只要被 Equipment 槽引用仍須顯示 Durability；unequip 後同一實體須無 Durability 行。
    #[test]
    fn test_opl_durability_gate_restore_equipped_without_stats() {
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xF7, 1500, 1620);
        let _ = drain(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xF7)
            .expect("玩家實體應存在");

        // item_id 0x0F54 不在正列表內，且不附帶 WeaponStats / ArmorStats
        let restored_item = world
            .spawn((
                Item {
                    item_id: 0x0F54,
                    durability: 20,
                    max_durability: 40,
                    name: "restored blade".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let item_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(restored_item);
        world
            .entity_mut(restored_item)
            .insert(NetworkSerial::new(item_serial));

        // 裝備到玩家 MainHand 槽
        if let Some(mut eq) = world.get_mut::<Equipment>(player) {
            eq.equip(EquipSlot::MainHand, restored_item);
        } else {
            let mut eq = Equipment::default();
            eq.equip(EquipSlot::MainHand, restored_item);
            world.entity_mut(player).insert(eq);
        }

        let query_dc_d6 = |world: &mut World, rx: &mut tokio::sync::mpsc::Receiver<EcsToNetEvent>| {
            sender
                .try_send(NetToEcsCommand::PlayerSingleClick {
                    session_id: sid,
                    player_serial: 0xF7,
                    target_serial: item_serial,
                })
                .expect("送出 0x09 單擊失敗");
            process_network_commands_in_world(world);
            let click_evs = drain(rx);

            sender
                .try_send(NetToEcsCommand::PlayerMegaClilocQuery {
                    session_id: sid,
                    player_serial: 0xF7,
                    target_serials: vec![item_serial],
                })
                .expect("送出 0xD6 查詢失敗");
            process_network_commands_in_world(world);
            let cliloc_evs = drain(rx);

            let dc_hash = click_evs
                .iter()
                .find_map(|e| match e {
                    EcsToNetEvent::SendPacket(UoPacket::OplInfo { serial, hash })
                        if *serial == item_serial =>
                    {
                        Some(*hash)
                    }
                    _ => None,
                })
                .expect("0x09 應回傳 0xDC OplInfo");
            let (d6_hash, props) = cliloc_evs
                .iter()
                .find_map(|e| match e {
                    EcsToNetEvent::SendPacket(UoPacket::MegaClilocResponse {
                        serial,
                        hash,
                        properties,
                    }) if *serial == item_serial => Some((*hash, properties.clone())),
                    _ => None,
                })
                .expect("0xD6 應回傳 MegaClilocResponse");

            (dc_hash, d6_hash, props)
        };

        let (dc_hash_eq, d6_hash_eq, props_eq) = query_dc_d6(&mut world, &mut rx);
        assert_eq!(dc_hash_eq, d6_hash_eq, "裝備時 0xDC 與 0xD6 hash 必須一致");
        assert!(
            props_eq
                .iter()
                .any(|p| p.arguments == "Durability: 20/40"),
            "裝備於 Equipment MainHand 時應顯示 Durability: 20/40，實際={props_eq:?}"
        );

        // unequip 後槽為空，同一實體不應再顯示 Durability
        world
            .get_mut::<Equipment>(player)
            .expect("玩家應有 Equipment")
            .unequip(EquipSlot::MainHand);

        let (dc_hash_uneq, d6_hash_uneq, props_uneq) = query_dc_d6(&mut world, &mut rx);
        assert_eq!(dc_hash_uneq, d6_hash_uneq, "卸下後 0xDC 與 0xD6 hash 必須一致");
        assert!(
            !props_uneq
                .iter()
                .any(|p| p.arguments.starts_with("Durability:")),
            "unequip 後同一實體不得顯示 Durability 行，實際={props_uneq:?}"
        );
    }

    #[test]
    fn test_opl_wearable_equipment_item_id_allowlist() {
        use crate::core::item_network::{ITEM_ID_GOLD, ITEM_ID_SPELLBOOK};

        assert!(is_wearable_equipment_item_id(0x13B4));
        assert!(is_wearable_equipment_item_id(0x27AE));

        assert!(!is_wearable_equipment_item_id(ITEM_ID_GOLD));
        assert!(!is_wearable_equipment_item_id(0x1F2D));
        assert!(!is_wearable_equipment_item_id(ITEM_ID_SPELLBOOK));
    }

    /// 購買成功後再次開啟商人視窗必須成功（回歸：買後重開出現「目前無法開啟商人視窗」）
    #[test]
    fn test_vendor_buy_window_reopens_after_purchase() {
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, deposit_carried_gold_u32,
            ensure_vendor_shop_containers,
        };
        use crate::core::item_network::open_vendor_buy_window;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD5, 1496, 1628);
        drain(&mut rx);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD5)
            .expect("應有玩家實體");
        deposit_carried_gold_u32(&mut world, player, 100).expect("給予測試金幣");

        let mut vendor_inv = VendorInventoryComponent::default();
        vendor_inv.for_sale.push(VendorListEntry {
            item_serial: 0x7101,
            item_id: 0x0E21,
            price: 1,
            amount: 5,
            weight: 1,
        });
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 400,
                    ..Default::default()
                },
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        let links = ensure_vendor_shop_containers(&mut world, vendor).expect("應建立商店容器");
        let shop_item = world
            .get::<crate::core::ecs::systems::inventory::Container>(links.shop_buy_container)
            .expect("商店容器應有 Container")
            .items[0];
        let shop_item_serial = world
            .get::<crate::core::entity_mapping::NetworkSerial>(shop_item)
            .expect("商店商品應有序列號")
            .serial;

        // 1) 購買前可開啟
        open_vendor_buy_window(&mut world, sid, player, vendor, vendor_serial);
        let evs = drain(&mut rx);
        assert!(
            evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { .. }))),
            "購買前應可開啟商人視窗，實際={evs:?}"
        );

        // 2) 成功購買 1 件
        sender
            .try_send(NetToEcsCommand::PlayerBuyItems {
                session_id: sid,
                player_serial: 0xD5,
                vendor_serial,
                items: vec![BuyItemEntry {
                    item_serial: shop_item_serial,
                    amount: 1,
                }],
            })
            .expect("發送購買命令失敗");
        process_network_commands_in_world(&mut world);
        let evs = drain(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text.contains("購買完成")
            )),
            "應購買成功，實際={evs:?}"
        );

        // 3) 購買後再次開啟必須仍成功
        open_vendor_buy_window(&mut world, sid, player, vendor, vendor_serial);
        let evs = drain(&mut rx);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text.contains("無法開啟商人視窗")
            )),
            "購買後重開不應失敗，實際={evs:?}"
        );
        assert!(
            evs.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::OpenBuyWindow { .. }))),
            "購買後應可再次開啟商人視窗，實際={evs:?}"
        );
    }

    /// 購買後持久化背包快照必須包含新購入物品（防重登遺失，回歸）
    #[test]
    fn test_purchase_persists_items_across_logout() {
        use crate::core::ecs::components::PersistedPlayerItems;
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, deposit_carried_gold_u32,
            ensure_vendor_shop_containers,
        };
        use crate::core::item_network::{open_vendor_buy_window, sync_player_items_snapshot};

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD6, 1496, 1628);
        drain(&mut rx);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD6)
            .expect("應有玩家實體");
        deposit_carried_gold_u32(&mut world, player, 100).expect("給予測試金幣");

        let mut vendor_inv = VendorInventoryComponent::default();
        vendor_inv.for_sale.push(VendorListEntry {
            item_serial: 0x7201,
            item_id: 0x0F5E,
            price: 10,
            amount: 1,
            weight: 1,
        });
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 400,
                    ..Default::default()
                },
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        let links = ensure_vendor_shop_containers(&mut world, vendor).expect("應建立商店容器");
        let shop_item = world
            .get::<Container>(links.shop_buy_container)
            .expect("商店容器應有 Container")
            .items[0];
        let shop_item_serial = world
            .get::<crate::core::entity_mapping::NetworkSerial>(shop_item)
            .expect("商店商品應有序列號")
            .serial;

        // 購買前快照不應包含該物品
        sync_player_items_snapshot(&mut world, player);
        let before = world
            .get::<PersistedPlayerItems>(player)
            .expect("應有 PersistedPlayerItems");
        assert!(
            before.backpack.iter().all(|i| i.item.item_id != 0x0F5E),
            "購買前背包不應包含該物品"
        );

        // 成功購買
        sender
            .try_send(NetToEcsCommand::PlayerBuyItems {
                session_id: sid,
                player_serial: 0xD6,
                vendor_serial,
                items: vec![BuyItemEntry {
                    item_serial: shop_item_serial,
                    amount: 1,
                }],
            })
            .expect("發送購買命令失敗");
        process_network_commands_in_world(&mut world);

        // 快照應包含購入物品（記憶體層，不依賴非同步落盤）
        sync_player_items_snapshot(&mut world, player);
        let after = world
            .get::<PersistedPlayerItems>(player)
            .expect("應有 PersistedPlayerItems");
        assert!(
            after.backpack.iter().any(|i| i.item.item_id == 0x0F5E),
            "購買後快照應包含新購入物品，實際={after:?}"
        );
    }

    /// 出售後持久化背包快照必須排除已售出物品（防重登重複，回歸）
    #[test]
    fn test_sell_removes_items_from_persistence() {
        use crate::core::ecs::components::PersistedPlayerItems;
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, deposit_carried_gold_u32,
        };
        use crate::core::item_network::sync_player_items_snapshot;

        let (mut world, sender) = setup_world();
        let (sid, mut rx) = join(&mut world, &sender, 0xD7, 1496, 1628);
        drain(&mut rx);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xD7)
            .expect("應有玩家實體");
        deposit_carried_gold_u32(&mut world, player, 0).expect("初始金幣");

        // 給玩家一個可出售的物品
        let peq = world
            .get::<crate::core::item_network::PlayerEquipment>(player)
            .expect("應有 PlayerEquipment");
        let bp = peq.backpack_entity.expect("應有背包實體");
        let item_entity = world
            .spawn((
                crate::core::ecs::components::Item {
                    item_id: 0x0F5E,
                    amount: 1,
                    weight: 1,
                    name: "測試劍".to_string(),
                    ..Default::default()
                },
                crate::core::item_network::ItemLocation::Backpack { owner: player },
            ))
            .id();
        let item_serial = world
            .resource_mut::<crate::core::entity_mapping::EntityMappingManager>()
            .register_item(item_entity);
        world
            .get_mut::<Container>(bp)
            .expect("應有 Container")
            .items
            .push(item_entity);
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.add_item(item_entity, 1);
        }

        sync_player_items_snapshot(&mut world, player);
        let before = world
            .get::<PersistedPlayerItems>(player)
            .expect("應有 PersistedPlayerItems");
        assert!(
            before.backpack.iter().any(|i| i.item.item_id == 0x0F5E),
            "出售前快照應包含該物品"
        );

        // 出售該物品（價格 1 金幣，商人有庫存）
        let mut vendor_inv = VendorInventoryComponent::default();
        vendor_inv.buy_prices.push((0x0F5E, 1));
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1498.0, 1628.0, 0.0), 0, 0),
                Mobile::default(),
                UoAppearance {
                    body_type: 400,
                    ..Default::default()
                },
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<crate::core::entity_mapping::EntityMappingManager>()
            .register_entity(vendor);

        sender
            .try_send(crate::core::network_bridge::NetToEcsCommand::PlayerSellItems {
                session_id: sid,
                player_serial: 0xD7,
                vendor_serial,
                items: vec![crate::core::network_bridge::SellItemEntry {
                    item_serial,
                    amount: 1,
                }],
            })
            .expect("發送出售命令失敗");
        process_network_commands_in_world(&mut world);

        // 快照應排除已售出物品
        sync_player_items_snapshot(&mut world, player);
        let after = world
            .get::<PersistedPlayerItems>(player)
            .expect("應有 PersistedPlayerItems");
        assert!(
            after.backpack.iter().all(|i| i.item.item_id != 0x0F5E),
            "出售後快照不應包含該物品，實際={after:?}"
        );
    }

    #[test]
    fn test_opl_weapon_stats_and_explicit_durability() {
        use crate::core::ecs::systems::item::WeaponType;

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x13FF,
            durability: 40,
            max_durability: 80,
            name: "katana".to_string(),
            ..Item::default()
        };
        let entity = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    ..WeaponStats::default()
                },
            ))
            .id();

        let (_, pkt) = build_item_opl_packet_for_entity(&world, entity, 0x4000_1001, &item);
        let UoPacket::MegaClilocResponse { properties, .. } = pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let args: Vec<&str> = properties.iter().map(|p| p.arguments.as_str()).collect();
        let dmg_idx = args.iter().position(|s| *s == "Damage: 11-15");
        let dur_idx = args.iter().position(|s| *s == "Durability: 40/80");
        assert!(dmg_idx.is_some(), "應包含 Damage: 11-15，實際={args:?}");
        assert!(dur_idx.is_some(), "應包含 Durability: 40/80，實際={args:?}");
        assert!(
            dmg_idx.unwrap() < dur_idx.unwrap(),
            "Damage 應排在 Durability 之前，實際={args:?}"
        );
    }

    #[test]
    fn test_opl_armor_resistances() {
        use crate::core::ecs::systems::item::{ArmorSlot, ArmorStats, ArmorType};

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x1415,
            name: "plate chest".to_string(),
            ..Item::default()
        };
        let entity = world
            .spawn((
                item.clone(),
                ArmorStats {
                    physical_resistance: 25,
                    magical_resistance: 12,
                    armor_type: ArmorType::Plate,
                    slot: ArmorSlot::Chest,
                },
            ))
            .id();

        let (_, pkt) = build_item_opl_packet_for_entity(&world, entity, 0x4000_1002, &item);
        let UoPacket::MegaClilocResponse { properties, .. } = pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let args: Vec<&str> = properties.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            args.contains(&"Physical Resistance: 25"),
            "應包含 Physical Resistance: 25，實際={args:?}"
        );
        assert!(
            args.contains(&"Magical Resistance: 12"),
            "應包含 Magical Resistance: 12，實際={args:?}"
        );
    }

    #[test]
    fn test_opl_plain_item_no_durability() {
        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x0F7A,
            name: "Black Pearl".to_string(),
            ..Item::default()
        };
        let entity = world.spawn(item.clone()).id();

        let (_, pkt) = build_item_opl_packet_for_entity(&world, entity, 0x4000_1003, &item);
        let UoPacket::MegaClilocResponse { properties, .. } = pkt else {
            panic!("應為 MegaClilocResponse");
        };
        assert!(
            !properties
                .iter()
                .any(|p| p.arguments.starts_with("Durability:")),
            "普通物品不應包含 Durability 行，實際={properties:?}"
        );
    }

    #[test]
    fn test_opl_poisoned_weapon() {
        use crate::core::ecs::systems::item::WeaponType;

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x0F51,
            poison_level: 3,
            name: "poisoned dagger".to_string(),
            ..Item::default()
        };
        let entity = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 6,
                    max_damage: 10,
                    weapon_type: WeaponType::Dagger,
                    ..WeaponStats::default()
                },
            ))
            .id();

        let (_, pkt) = build_item_opl_packet_for_entity(&world, entity, 0x4000_1004, &item);
        let UoPacket::MegaClilocResponse { properties, .. } = pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let args: Vec<&str> = properties.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            args.contains(&"Poison: 3"),
            "涂毒武器應包含 Poison: 3，實際={args:?}"
        );
    }

    #[test]
    fn test_opl_equipment_without_durability_source_omits_line() {
        use crate::core::ecs::systems::item::WeaponType;

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x13FF,
            durability: 0,
            max_durability: 0,
            name: "katana".to_string(),
            ..Item::default()
        };
        let entity = world
            .spawn((
                item.clone(),
                WeaponStats {
                    weapon_type: WeaponType::Sword,
                    ..WeaponStats::default()
                },
            ))
            .id();

        let (_, pkt) = build_item_opl_packet_for_entity(&world, entity, 0x4000_1005, &item);
        let UoPacket::MegaClilocResponse { properties, .. } = pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let args: Vec<&str> = properties.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            !args.iter().any(|s| s.starts_with("Durability:")),
            "無 Durability 元件且 max_durability=0 的裝備不應輸出 Durability 行，實際={args:?}"
        );
    }

    #[test]
    fn test_opl_forged_weapon_shows_actual_durability() {
        use crate::core::ecs::systems::item::{Durability, WeaponType};

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x13FF,
            name: "forged katana".to_string(),
            ..Item::default()
        };
        let entity = world
            .spawn((
                item.clone(),
                WeaponStats {
                    weapon_type: WeaponType::Sword,
                    ..WeaponStats::default()
                },
                Durability {
                    current: 50,
                    max: 100,
                },
            ))
            .id();

        let (_, pkt) = build_item_opl_packet_for_entity(&world, entity, 0x4000_1006, &item);
        let UoPacket::MegaClilocResponse { properties, .. } = pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let args: Vec<&str> = properties.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            args.contains(&"Durability: 50/100"),
            "鍛造武器應優先顯示 Durability 元件的 50/100，實際={args:?}"
        );
    }

    #[test]
    fn test_opl_weapon_damage_bonus() {
        use crate::core::ecs::systems::item::WeaponType;

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x13B9,
            name: "viking sword".to_string(),
            ..Item::default()
        };

        let zero_ent = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    damage_bonus: 0,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let (_, zero_pkt) = build_item_opl_packet_for_entity(&world, zero_ent, 0x4000_1007, &item);
        let UoPacket::MegaClilocResponse { properties: zero_props, .. } = zero_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let zero_args: Vec<&str> = zero_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            !zero_args.iter().any(|s| s.starts_with("Damage Increase")),
            "damage_bonus=0 不應輸出 Damage Increase 屬性，實際={zero_args:?}"
        );

        let bonus_ent = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    damage_bonus: 15,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let (_, bonus_pkt) = build_item_opl_packet_for_entity(&world, bonus_ent, 0x4000_1008, &item);
        let UoPacket::MegaClilocResponse { properties: bonus_props, .. } = bonus_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let bonus_args: Vec<&str> = bonus_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            bonus_args.contains(&"Damage Increase +15%"),
            "damage_bonus=15 應輸出 Damage Increase +15%，實際={bonus_args:?}"
        );

        let neg_ent = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    damage_bonus: -10,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let (_, neg_pkt) = build_item_opl_packet_for_entity(&world, neg_ent, 0x4000_1009, &item);
        let UoPacket::MegaClilocResponse { properties: neg_props, .. } = neg_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let neg_args: Vec<&str> = neg_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            neg_args.contains(&"Damage Increase -10%"),
            "damage_bonus=-10 應輸出 Damage Increase -10%，實際={neg_args:?}"
        );
    }

    #[test]
    fn test_opl_weapon_hit_chance_bonus() {
        use crate::core::ecs::systems::item::WeaponType;

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x13B9,
            name: "viking sword".to_string(),
            ..Item::default()
        };

        let zero_ent = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    hit_chance_bonus: 0,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let (_, zero_pkt) = build_item_opl_packet_for_entity(&world, zero_ent, 0x4000_1017, &item);
        let UoPacket::MegaClilocResponse { properties: zero_props, .. } = zero_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let zero_args: Vec<&str> = zero_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            !zero_args.iter().any(|s| s.starts_with("Hit Chance Increase")),
            "hit_chance_bonus=0 不應輸出 Hit Chance Increase 屬性，實際={zero_args:?}"
        );

        let bonus_ent = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    hit_chance_bonus: 25,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let (_, bonus_pkt) = build_item_opl_packet_for_entity(&world, bonus_ent, 0x4000_1018, &item);
        let UoPacket::MegaClilocResponse { properties: bonus_props, .. } = bonus_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let bonus_args: Vec<&str> = bonus_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            bonus_args.contains(&"Hit Chance Increase +25%"),
            "hit_chance_bonus=25 應輸出 Hit Chance Increase +25%，實際={bonus_args:?}"
        );

        let neg_ent = world
            .spawn((
                item.clone(),
                WeaponStats {
                    min_damage: 11,
                    max_damage: 15,
                    weapon_type: WeaponType::Sword,
                    hit_chance_bonus: -10,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let (_, neg_pkt) = build_item_opl_packet_for_entity(&world, neg_ent, 0x4000_1019, &item);
        let UoPacket::MegaClilocResponse { properties: neg_props, .. } = neg_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let neg_args: Vec<&str> = neg_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            neg_args.contains(&"Hit Chance Increase -10%"),
            "hit_chance_bonus=-10 應輸出 Hit Chance Increase -10%，實際={neg_args:?}"
        );
    }

    #[test]
    fn test_opl_five_resistances() {
        use crate::core::ecs::systems::combat::ElementalResistances;

        let (mut world, _) = setup_world();
        let item = Item {
            item_id: 0x1415,
            name: "plate chest".to_string(),
            ..Item::default()
        };

        let elem_ent = world
            .spawn((
                item.clone(),
                ElementalResistances::new(0, 15, 10, 0, 5),
            ))
            .id();
        let (_, elem_pkt) = build_item_opl_packet_for_entity(&world, elem_ent, 0x4000_1020, &item);
        let UoPacket::MegaClilocResponse { properties: elem_props, .. } = elem_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let elem_args: Vec<&str> = elem_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(elem_args.contains(&"Fire Resistance: 15"), "實際={elem_args:?}");
        assert!(elem_args.contains(&"Cold Resistance: 10"), "實際={elem_args:?}");
        assert!(elem_args.contains(&"Energy Resistance: 5"), "實際={elem_args:?}");
        assert!(
            !elem_args.iter().any(|s| s.starts_with("Poison Resistance")),
            "poison=0 不應輸出 Poison Resistance，實際={elem_args:?}"
        );

        let zero_ent = world
            .spawn((item.clone(), ElementalResistances::new(0, 0, 0, 0, 0)))
            .id();
        let (_, zero_pkt) = build_item_opl_packet_for_entity(&world, zero_ent, 0x4000_1021, &item);
        let UoPacket::MegaClilocResponse { properties: zero_props, .. } = zero_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let zero_args: Vec<&str> = zero_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            !zero_args.iter().any(|s| s.ends_with("Resistance: 0") || s.contains("Fire Resistance") || s.contains("Cold Resistance") || s.contains("Poison Resistance") || s.contains("Energy Resistance")),
            "全 0 不應輸出任何元素抗性，實際={zero_args:?}"
        );

        let plain_ent = world.spawn(item.clone()).id();
        let (_, plain_pkt) = build_item_opl_packet_for_entity(&world, plain_ent, 0x4000_1022, &item);
        let UoPacket::MegaClilocResponse { properties: plain_props, .. } = plain_pkt else {
            panic!("應為 MegaClilocResponse");
        };
        let plain_args: Vec<&str> = plain_props.iter().map(|p| p.arguments.as_str()).collect();
        assert!(
            !plain_args.iter().any(|s| s.contains("Resistance:")),
            "無組件不應輸出抗性，實際={plain_args:?}"
        );
    }

    #[test]
    fn resolve_initial_skills_blacksmith_fallback_includes_masonry_and_glassblowing_and_custom_returns_empty() {
        let skills = resolve_initial_skills(profession::BLACKSMITH, &[]);
        assert!(skills.contains(&(58, 400)));
        assert!(skills.contains(&(59, 400)));
        assert!(resolve_initial_skills(255, &[]).is_empty());
    }

    #[test]
    fn test_se_wearable_equipment_item_ids() {
        let se_weapon_ids = [
            0x27A2, 0x27A3, 0x27A4, 0x27A5, 0x27A7, 0x27A8, 0x27A9, 0x27AB, 0x27AD, 0x27AF,
        ];
        for item_id in se_weapon_ids {
            assert!(
                is_wearable_equipment_item_id(item_id),
                "SE 兵器 0x{item_id:04X} 應判定為可穿戴裝備"
            );
        }
    }
}
