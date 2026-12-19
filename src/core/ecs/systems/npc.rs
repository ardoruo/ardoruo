//! 功能性 NPC 角色分類與互動分派骨架（T-01-12）
//!
//! 本模組定義 ArdorUO 世界中的五大功能性 NPC 角色（Banker、Vendor、Trainer、Healer、Guard）
//! 與基礎實體標記，並提供雙擊（DoubleClick）與語句（Speech）互動之統一分派入口骨架。
//!
//! ## `[待確認規格]` 標註項
//! - **NPC 外觀封包規格** (`[待確認規格]`)：對標 ServUO / ClassicUO `7.0.102.3` 之實際 Body ID、
//!   預設染色（Hue）、紙娃娃／裝備層以及 `0x78` / `0x77` 封包欄位組裝尚未定案，目前以
//!   [`NpcAppearanceSpec`] 占位。
//! - **互動清單（Context Menu）封包規格** (`[待確認規格]`)：右鍵單擊展開之互動清單（`0xBF`
//!   subcommand `0x14` / `0x15`）之 Cliloc 編號與選項排列尚未定案，目前以
//!   [`NpcContextMenuEntry`] 占位。

use std::collections::VecDeque;

use bevy_ecs::prelude::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::ecs::components::{Mobile, Tag, Transform};
use crate::core::ecs::systems::guards::GuardEntity;
use crate::core::ecs::systems::healer::HealerComponent;
use crate::core::ecs::systems::skill::SkillId;
use crate::core::ecs::systems::skill::skill_learning::{SkillTrainer, TRAIN_SKILL_CAP};
use crate::core::ecs::systems::stable::StablemasterComponent;
use crate::core::ecs::systems::vendor::{
    VendorPreset, ensure_vendor_shop_containers, insert_vendor_inventory,
    insert_vendor_inventory_for_preset,
};
use crate::core::item_network::Banker;

// ---------------------------------------------------------------------------
// 角色分類與基礎實體標記
// ---------------------------------------------------------------------------

/// 功能性 NPC 角色類型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FunctionalNpcRole {
    /// 銀行家：負責開啟玩家銀行箱與存款查詢
    Banker,
    /// 商人：負責買賣交易視窗與庫存管理
    Vendor,
    /// 技能訓練師：負責技能訓練諮詢與教學
    Trainer,
    /// 治療師：負責復活與基礎治療鉤子
    Healer,
    /// 城鎮守衛：負責巡邏與治安介入
    Guard,
    /// 獸欄管理員：負責寵物寄放與領回
    Stablemaster,
    /// 任務派發者：負責提供任務介面（Quest Gump）與接取／放棄流程（T-04-10）
    QuestGiver,
}

impl FunctionalNpcRole {
    /// 回傳角色之固定識別字串
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Banker => "banker",
            Self::Vendor => "vendor",
            Self::Trainer => "trainer",
            Self::Healer => "healer",
            Self::Guard => "guard",
            Self::Stablemaster => "stablemaster",
            Self::QuestGiver => "quest_giver",
        }
    }

    /// 回傳角色預設稱號（供顯示與除錯用）
    pub fn default_title(&self) -> &'static str {
        match self {
            Self::Banker => "the banker",
            Self::Vendor => "the vendor",
            Self::Trainer => "the trainer",
            Self::Healer => "the healer",
            Self::Guard => "the guard",
            Self::Stablemaster => "the animal trainer",
            Self::QuestGiver => "the quest giver",
        }
    }

    /// 回傳適用於 UO 名稱格式（`<人名> the <職業>`）之標準英文職業稱謂
    pub fn profession_label(&self) -> &'static str {
        match self {
            Self::Banker => "Banker",
            Self::Vendor => "Vendor",
            Self::Trainer => "Trainer",
            Self::Healer => "Healer",
            Self::Guard => "Guard",
            Self::Stablemaster => "Animal Trainer",
            Self::QuestGiver => "Quest Giver",
        }
    }
}

/// 功能性 NPC 基礎實體標記組件
#[derive(Component, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NpcEntity;

/// 任務派發 NPC 組件（T-04-10，`[待確認規格]`）
///
/// 若 `offered_quests` 為空，則依 `npc_id`（`Some(npc_id)`）或通用任務（`giver_npc_id.is_none()`）
/// 從 `QuestManager` 篩選可接取任務；若 `offered_quests` 非空，僅顯示該清單內的任務。
#[derive(Component, Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QuestGiverComponent {
    /// NPC 業務識別碼（對應 `QuestData::giver_npc_id`）
    pub npc_id: u32,
    /// 指定此 NPC 可派發的任務 ID 清單（空表示依 `npc_id` 自動匹配）
    pub offered_quests: Vec<String>,
}

impl QuestGiverComponent {
    /// 建立指定 `npc_id` 的任務派發組件
    pub fn new(npc_id: u32) -> Self {
        Self {
            npc_id,
            offered_quests: Vec::new(),
        }
    }

    /// 指定固定派發任務清單
    pub fn with_offered_quests(mut self, quests: Vec<String>) -> Self {
        self.offered_quests = quests;
        self
    }
}

/// 功能性 NPC 核心組件（封裝角色分類、顯示名稱與無敵旗標）
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionalNpc {
    role: FunctionalNpcRole,
    display_name: String,
    is_invulnerable: bool,
}

impl FunctionalNpc {
    /// 建立新的功能性 NPC 組件（預設為無敵狀態）
    pub fn new(role: FunctionalNpcRole, display_name: impl Into<String>) -> Self {
        Self {
            role,
            display_name: display_name.into(),
            is_invulnerable: true,
        }
    }

    /// 取得角色分類
    pub fn role(&self) -> FunctionalNpcRole {
        self.role
    }

    /// 取得顯示名稱
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// 是否為無敵狀態
    pub fn is_invulnerable(&self) -> bool {
        self.is_invulnerable
    }

    /// 設定無敵旗標（例如部分可被攻擊的守衛或特殊 NPC）
    pub fn with_invulnerable(mut self, invulnerable: bool) -> Self {
        self.is_invulnerable = invulnerable;
        self
    }
}

// ---------------------------------------------------------------------------
// `[待確認規格]` 外觀與互動清單封包占位結構
// ---------------------------------------------------------------------------

/// `[待確認規格]` NPC 外觀規格占位結構
///
/// 後續需對齊 ClassicUO `7.0.102.3` 之移動體外觀封包（如 `0x78` / `0x77`）與裝備層定義。
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NpcAppearanceSpec {
    body_id: u16,
    hue: u16,
}

impl NpcAppearanceSpec {
    /// 建立暫定外觀規格
    pub fn new(body_id: u16, hue: u16) -> Self {
        Self { body_id, hue }
    }

    pub fn body_id(&self) -> u16 {
        self.body_id
    }

    pub fn hue(&self) -> u16 {
        self.hue
    }
}

/// `[待確認規格]` NPC 右鍵互動清單條目占位結構
///
/// 後續需對齊 `0xBF` subcommand `0x14` / `0x15` Context Menu 封包格式與 Cliloc 索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpcContextMenuEntry {
    entry_tag: u16,
    cliloc_id: u32,
    enabled: bool,
}

impl NpcContextMenuEntry {
    pub fn new(entry_tag: u16, cliloc_id: u32, enabled: bool) -> Self {
        Self {
            entry_tag,
            cliloc_id,
            enabled,
        }
    }

    pub fn entry_tag(&self) -> u16 {
        self.entry_tag
    }

    pub fn cliloc_id(&self) -> u32 {
        self.cliloc_id
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

// ---------------------------------------------------------------------------
// 實體生成輔助函式
// ---------------------------------------------------------------------------

/// 在 ECS 世界中生成功能性 NPC 實體，並依角色掛載基礎關聯組件
pub fn spawn_functional_npc(
    world: &mut World,
    role: FunctionalNpcRole,
    display_name: impl Into<String>,
    transform: Transform,
) -> Entity {
    let raw_display_name: String = display_name.into();
    let formatted_name = crate::core::ecs::systems::spawner::format_functional_npc_display_name(
        &raw_display_name,
        role.profession_label(),
    );
    let npc = FunctionalNpc::new(role, raw_display_name.clone());
    let mobile = Mobile {
        name_mod: Some(formatted_name),
        ..Mobile::default()
    };
    let mut entity_mut = world.spawn((
        NpcEntity,
        npc,
        transform,
        mobile,
        Tag::new(&raw_display_name),
    ));

    match role {
        FunctionalNpcRole::Guard => {
            entity_mut.insert(GuardEntity);
        }
        FunctionalNpcRole::Vendor => {
            insert_vendor_inventory(&mut entity_mut, &raw_display_name);
        }
        FunctionalNpcRole::Healer => {
            entity_mut.insert(HealerComponent::default());
            insert_vendor_inventory_for_preset(&mut entity_mut, VendorPreset::Healer);
        }
        FunctionalNpcRole::Trainer => {
            entity_mut.insert(SkillTrainer {
                available_skills: vec![
                    SkillId::Blacksmithy,
                    SkillId::Carpentry,
                    SkillId::Tailoring,
                    SkillId::Alchemy,
                    SkillId::Inscription,
                    SkillId::Tinkering,
                    SkillId::BowcraftFletching,
                    SkillId::Cooking,
                    SkillId::Masonry,
                    SkillId::Glassblowing,
                ],
                max_skill_level: TRAIN_SKILL_CAP,
                ..SkillTrainer::default()
            });
            insert_vendor_inventory_for_preset(&mut entity_mut, VendorPreset::Trainer);
        }
        FunctionalNpcRole::Banker => {
            entity_mut.insert(Banker);
            insert_vendor_inventory_for_preset(&mut entity_mut, VendorPreset::Banker);
        }
        FunctionalNpcRole::Stablemaster => {
            entity_mut.insert(StablemasterComponent);
            insert_vendor_inventory_for_preset(&mut entity_mut, VendorPreset::Stablemaster);
        }
        FunctionalNpcRole::QuestGiver => {
            let npc_id = entity_mut.id().to_bits() as u32;
            entity_mut.insert(QuestGiverComponent::new(npc_id));
        }
    }

    let entity = entity_mut.id();
    if matches!(
        role,
        FunctionalNpcRole::Vendor
            | FunctionalNpcRole::Healer
            | FunctionalNpcRole::Trainer
            | FunctionalNpcRole::Banker
            | FunctionalNpcRole::Stablemaster
    ) {
        let _ = ensure_vendor_shop_containers(world, entity);
    }
    entity
}

// ---------------------------------------------------------------------------
// 互動觸發與分派骨架
// ---------------------------------------------------------------------------

/// 玩家與功能性 NPC 的互動觸發來源
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NpcInteractionTrigger {
    /// 雙擊 NPC 實體（對應 `0x06 DoubleClick`）
    DoubleClick,
    /// 對 NPC 附近說出語句（對應 `0x03` / `0xAD` Speech）
    Speech { text: String },
}

/// NPC 互動請求
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpcInteractionRequest {
    player: Entity,
    npc: Entity,
    trigger: NpcInteractionTrigger,
}

impl NpcInteractionRequest {
    /// 建立新的互動請求
    pub fn new(player: Entity, npc: Entity, trigger: NpcInteractionTrigger) -> Self {
        Self {
            player,
            npc,
            trigger,
        }
    }

    pub fn player(&self) -> Entity {
        self.player
    }

    pub fn npc(&self) -> Entity {
        self.npc
    }

    pub fn trigger(&self) -> &NpcInteractionTrigger {
        &self.trigger
    }
}

/// 商人互動子模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VendorShopMode {
    /// 雙擊預設瀏覽／購買清單
    Browse,
    /// 語句明確要求購買（`"buy"`）
    Buy,
    /// 語句明確要求販售（`"sell"`）
    Sell,
}

/// 守衛互動觸發原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardInteractReason {
    /// 雙擊巡邏或檢視守衛
    Inspect,
    /// 玩家喊出 `"guards"` 求援
    CallForHelp,
}

/// 獸欄互動子模式（`T-03-06`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StableInteractMode {
    /// 雙擊查看或準備互動
    Browse,
    /// 語句要求寄放寵物（`"stable"`）
    Deposit,
    /// 語句要求領回寵物（`"claim"` / `"claim <name>"`）
    Claim { pet_name: Option<String> },
    /// 語句要求領回所有寵物（`"claimall"`）
    ClaimAll,
    /// 查詢寄放清單（`"stable list"`）
    List,
}

/// 路由分派後的結果動作骨架（供後續階段或網路橋接層消費）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NpcDispatchAction {
    /// 銀行家處理器：準備開啟玩家銀行箱
    OpenBank { player: Entity, banker: Entity },
    /// 商人處理器：準備開啟買賣視窗
    OpenVendorShop {
        player: Entity,
        vendor: Entity,
        mode: VendorShopMode,
    },
    /// 訓練師處理器：準備列出可訓練技能或進入訓練流程
    OpenTrainer {
        player: Entity,
        trainer: Entity,
        speech_hint: Option<String>,
    },
    /// 治療師處理器：準備進行復活或治療檢核
    TriggerHealer { player: Entity, healer: Entity },
    /// 守衛處理器：準備回應檢視或守衛呼叫
    InvokeGuard {
        caller: Entity,
        guard: Entity,
        reason: GuardInteractReason,
    },
    /// 獸欄管理員處理器：準備寄放、領回或查詢獸欄寵物
    OpenStable {
        player: Entity,
        stablemaster: Entity,
        mode: StableInteractMode,
    },
    /// 任務派發者處理器：準備篩選可用任務並下發 Quest Gump（T-04-10）
    OpenQuestGiver { player: Entity, quest_giver: Entity },
    /// 語句未命中該角色關鍵字，安全忽略
    Ignored,
}

/// NPC 互動分派錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NpcInteractionError {
    #[error("指定的 NPC 實體不存在: {0:?}")]
    NpcNotFound(Entity),
    #[error("目標實體不具備功能性 NPC 組件: {0:?}")]
    NotFunctionalNpc(Entity),
    #[error("指定的玩家實體不存在: {0:?}")]
    PlayerNotFound(Entity),
}

/// 功能性 NPC 互動處理器介面（可於各角色專屬模組覆寫或擴充）
pub trait NpcRoleRouter {
    fn handle_banker(
        &self,
        player: Entity,
        banker: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction;
    fn handle_vendor(
        &self,
        player: Entity,
        vendor: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction;
    fn handle_trainer(
        &self,
        player: Entity,
        trainer: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction;
    fn handle_healer(
        &self,
        player: Entity,
        healer: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction;
    fn handle_guard(
        &self,
        caller: Entity,
        guard: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction;
    fn handle_stablemaster(
        &self,
        player: Entity,
        stablemaster: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        let _ = (player, stablemaster, trigger);
        NpcDispatchAction::Ignored
    }
    fn handle_quest_giver(
        &self,
        player: Entity,
        quest_giver: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        let _ = (player, quest_giver, trigger);
        NpcDispatchAction::Ignored
    }
}

/// 預設之功能性 NPC 分派路由器
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultNpcRouter;

impl NpcRoleRouter for DefaultNpcRouter {
    fn handle_banker(
        &self,
        player: Entity,
        banker: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => NpcDispatchAction::OpenBank { player, banker },
            NpcInteractionTrigger::Speech { text } => {
                if contains_keyword(text, &["bank", "balance", "withdraw", "check"]) {
                    NpcDispatchAction::OpenBank { player, banker }
                } else {
                    NpcDispatchAction::Ignored
                }
            }
        }
    }

    fn handle_vendor(
        &self,
        player: Entity,
        vendor: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => NpcDispatchAction::OpenVendorShop {
                player,
                vendor,
                mode: VendorShopMode::Browse,
            },
            NpcInteractionTrigger::Speech { text } => {
                if contains_keyword(text, &["sell"]) {
                    NpcDispatchAction::OpenVendorShop {
                        player,
                        vendor,
                        mode: VendorShopMode::Sell,
                    }
                } else if contains_keyword(text, &["buy", "vendor"]) {
                    NpcDispatchAction::OpenVendorShop {
                        player,
                        vendor,
                        mode: VendorShopMode::Buy,
                    }
                } else {
                    NpcDispatchAction::Ignored
                }
            }
        }
    }

    fn handle_trainer(
        &self,
        player: Entity,
        trainer: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => NpcDispatchAction::OpenTrainer {
                player,
                trainer,
                speech_hint: None,
            },
            NpcInteractionTrigger::Speech { text } => {
                if contains_keyword(text, &["train", "teach", "skill"]) {
                    NpcDispatchAction::OpenTrainer {
                        player,
                        trainer,
                        speech_hint: Some(text.trim().to_string()),
                    }
                } else {
                    NpcDispatchAction::Ignored
                }
            }
        }
    }

    fn handle_healer(
        &self,
        player: Entity,
        healer: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => {
                NpcDispatchAction::TriggerHealer { player, healer }
            }
            NpcInteractionTrigger::Speech { text } => {
                if contains_keyword(text, &["heal", "res", "resurrect", "help"]) {
                    NpcDispatchAction::TriggerHealer { player, healer }
                } else {
                    NpcDispatchAction::Ignored
                }
            }
        }
    }

    fn handle_guard(
        &self,
        caller: Entity,
        guard: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => NpcDispatchAction::InvokeGuard {
                caller,
                guard,
                reason: GuardInteractReason::Inspect,
            },
            NpcInteractionTrigger::Speech { text } => {
                if contains_keyword(text, &["guard", "guards"]) {
                    NpcDispatchAction::InvokeGuard {
                        caller,
                        guard,
                        reason: GuardInteractReason::CallForHelp,
                    }
                } else {
                    NpcDispatchAction::Ignored
                }
            }
        }
    }

    fn handle_stablemaster(
        &self,
        player: Entity,
        stablemaster: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => NpcDispatchAction::OpenStable {
                player,
                stablemaster,
                mode: StableInteractMode::Browse,
            },
            NpcInteractionTrigger::Speech { text } => {
                match crate::core::ecs::systems::stable::parse_stable_speech_command(text) {
                    Some(crate::core::ecs::systems::stable::StableSpeechCommand::Deposit) => {
                        NpcDispatchAction::OpenStable {
                            player,
                            stablemaster,
                            mode: StableInteractMode::Deposit,
                        }
                    }
                    Some(crate::core::ecs::systems::stable::StableSpeechCommand::Claim(
                        pet_name,
                    )) => NpcDispatchAction::OpenStable {
                        player,
                        stablemaster,
                        mode: StableInteractMode::Claim { pet_name },
                    },
                    Some(crate::core::ecs::systems::stable::StableSpeechCommand::ClaimAll) => {
                        NpcDispatchAction::OpenStable {
                            player,
                            stablemaster,
                            mode: StableInteractMode::ClaimAll,
                        }
                    }
                    Some(crate::core::ecs::systems::stable::StableSpeechCommand::List) => {
                        NpcDispatchAction::OpenStable {
                            player,
                            stablemaster,
                            mode: StableInteractMode::List,
                        }
                    }
                    None => NpcDispatchAction::Ignored,
                }
            }
        }
    }

    fn handle_quest_giver(
        &self,
        player: Entity,
        quest_giver: Entity,
        trigger: &NpcInteractionTrigger,
    ) -> NpcDispatchAction {
        match trigger {
            NpcInteractionTrigger::DoubleClick => NpcDispatchAction::OpenQuestGiver {
                player,
                quest_giver,
            },
            NpcInteractionTrigger::Speech { text } => {
                // [待確認規格] 任務 NPC 對話關鍵字
                if contains_keyword(text, &["quest", "quests", "hail", "任務"]) {
                    NpcDispatchAction::OpenQuestGiver {
                        player,
                        quest_giver,
                    }
                } else {
                    NpcDispatchAction::Ignored
                }
            }
        }
    }
}

/// 不分大小寫比對語句是否包含任一關鍵字
fn contains_keyword(text: &str, keywords: &[&str]) -> bool {
    let lower = text.to_ascii_lowercase();
    keywords.iter().any(|kw| lower.contains(kw))
}

/// 驗證玩家與 NPC 實體後，依 [`FunctionalNpcRole`] 分派至對應處理器
pub fn dispatch_npc_interaction(
    world: &World,
    request: &NpcInteractionRequest,
    router: &dyn NpcRoleRouter,
) -> Result<NpcDispatchAction, NpcInteractionError> {
    if world.get_entity(request.player()).is_err() {
        return Err(NpcInteractionError::PlayerNotFound(request.player()));
    }

    let npc_ref = world
        .get_entity(request.npc())
        .map_err(|_| NpcInteractionError::NpcNotFound(request.npc()))?;

    let functional_npc = npc_ref
        .get::<FunctionalNpc>()
        .ok_or_else(|| NpcInteractionError::NotFunctionalNpc(request.npc()))?;

    let action = match functional_npc.role() {
        FunctionalNpcRole::Banker => {
            router.handle_banker(request.player(), request.npc(), request.trigger())
        }
        FunctionalNpcRole::Vendor => {
            router.handle_vendor(request.player(), request.npc(), request.trigger())
        }
        FunctionalNpcRole::Trainer => {
            router.handle_trainer(request.player(), request.npc(), request.trigger())
        }
        FunctionalNpcRole::Healer => {
            router.handle_healer(request.player(), request.npc(), request.trigger())
        }
        FunctionalNpcRole::Guard => {
            router.handle_guard(request.player(), request.npc(), request.trigger())
        }
        FunctionalNpcRole::Stablemaster => {
            router.handle_stablemaster(request.player(), request.npc(), request.trigger())
        }
        FunctionalNpcRole::QuestGiver => {
            router.handle_quest_giver(request.player(), request.npc(), request.trigger())
        }
    };

    Ok(action)
}

// ---------------------------------------------------------------------------
// ECS 互動佇列與排程系統骨架
// ---------------------------------------------------------------------------

/// 待處理之功能性 NPC 互動請求佇列
#[derive(Resource, Default)]
pub struct PendingNpcInteractions {
    requests: VecDeque<NpcInteractionRequest>,
}

impl PendingNpcInteractions {
    pub fn push(&mut self, request: NpcInteractionRequest) {
        self.requests.push_back(request);
    }

    pub fn pop_front(&mut self) -> Option<NpcInteractionRequest> {
        self.requests.pop_front()
    }

    pub fn len(&self) -> usize {
        self.requests.len()
    }

    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }
}

/// 本 Tick 已分派之 NPC 互動結果緩衝（供下游系統或網路橋接讀取）
#[derive(Resource, Default)]
pub struct DispatchedNpcActions {
    actions: Vec<NpcDispatchAction>,
}

impl DispatchedNpcActions {
    pub fn push(&mut self, action: NpcDispatchAction) {
        self.actions.push(action);
    }

    pub fn as_slice(&self) -> &[NpcDispatchAction] {
        &self.actions
    }

    pub fn clear(&mut self) {
        self.actions.clear();
    }
}

/// 功能性 NPC 互動分派系統：依序消費 [`PendingNpcInteractions`] 並寫入 [`DispatchedNpcActions`]
pub fn npc_interaction_dispatch_system(world: &mut World) {
    let mut drained = Vec::new();
    if let Some(mut queue) = world.get_resource_mut::<PendingNpcInteractions>() {
        while let Some(req) = queue.pop_front() {
            drained.push(req);
        }
    }

    if drained.is_empty() {
        return;
    }

    let router = DefaultNpcRouter;
    let mut results = Vec::with_capacity(drained.len());
    for req in &drained {
        match dispatch_npc_interaction(world, req, &router) {
            Ok(action) if action != NpcDispatchAction::Ignored => results.push(action),
            Ok(_) => {}
            Err(err) => {
                tracing::warn!("功能性 NPC 互動分派失敗，已安全略過: {}", err);
            }
        }
    }

    if let Some(mut out) = world.get_resource_mut::<DispatchedNpcActions>() {
        out.actions.extend(results);
    } else {
        world.insert_resource(DispatchedNpcActions { actions: results });
    }
}

// ---------------------------------------------------------------------------
// 單元測試
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::vendor::VendorInventoryComponent;
    use glam::Vec3;

    fn spawn_dummy_player(world: &mut World) -> Entity {
        world.spawn((Transform::default(), Mobile::default())).id()
    }

    #[test]
    fn spawn_all_functional_npc_roles_and_verify_markers() {
        let mut world = World::new();
        let pos = Transform::new(Vec3::new(100.0, 200.0, 0.0), 0, 0);

        let banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Garrick",
            pos.clone(),
        );
        let vendor =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Vendor, "Selina", pos.clone());
        let trainer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Trainer,
            "Aldric",
            pos.clone(),
        );
        let healer =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Healer, "Lyra", pos.clone());
        let guard = spawn_functional_npc(&mut world, FunctionalNpcRole::Guard, "Marcus", pos);

        let expected = [
            (banker, FunctionalNpcRole::Banker, "Garrick"),
            (vendor, FunctionalNpcRole::Vendor, "Selina"),
            (trainer, FunctionalNpcRole::Trainer, "Aldric"),
            (healer, FunctionalNpcRole::Healer, "Lyra"),
            (guard, FunctionalNpcRole::Guard, "Marcus"),
        ];

        for (entity, role, name) in expected {
            let entity_ref = world.entity(entity);
            assert!(entity_ref.contains::<NpcEntity>());
            assert!(entity_ref.contains::<Mobile>());
            let npc = entity_ref
                .get::<FunctionalNpc>()
                .expect("FunctionalNpc component should exist");
            assert_eq!(npc.role(), role);
            assert_eq!(npc.display_name(), name);
            assert!(npc.is_invulnerable());
        }

        // Guard 應掛載守衛標記；Vendor 與 Banker/Healer/Trainer/Stablemaster 應同時掛載專業組件與商店庫存
        assert!(world.entity(guard).contains::<GuardEntity>());
        assert!(!world.entity(guard).contains::<VendorInventoryComponent>());
        assert!(world.entity(vendor).contains::<VendorInventoryComponent>());

        assert!(world.entity(banker).contains::<Banker>());
        assert!(world.entity(banker).contains::<VendorInventoryComponent>());
        assert_eq!(
            world
                .entity(banker)
                .get::<crate::core::ecs::systems::vendor::VendorPresetHint>(),
            Some(&crate::core::ecs::systems::vendor::VendorPresetHint(
                "Banker".to_string()
            ))
        );
        assert!(
            crate::core::ecs::systems::vendor::is_eligible_vendor_entity(&world, banker),
            "spawn_functional_npc(Banker) 應可開啟商店"
        );
        let banker_inv = world
            .entity(banker)
            .get::<VendorInventoryComponent>()
            .expect("Banker 應具備 VendorInventoryComponent");
        assert!(
            banker_inv
                .for_sale
                .iter()
                .any(|e| e.item_id == crate::core::item_network::ITEM_ID_BANK_CHECK),
            "Banker 商店應販售空白支票"
        );
        assert!(
            banker_inv
                .for_sale
                .iter()
                .any(|e| e.item_id == crate::core::item_network::ITEM_ID_BANK_BOX),
            "Banker 商店應販售銀行箱"
        );

        assert!(world.entity(trainer).contains::<SkillTrainer>());
        assert!(world.entity(trainer).contains::<VendorInventoryComponent>());
        assert!(
            crate::core::ecs::systems::vendor::is_eligible_vendor_entity(&world, trainer),
            "spawn_functional_npc(Trainer) 應可開啟商店"
        );

        assert!(world.entity(healer).contains::<HealerComponent>());
        assert!(world.entity(healer).contains::<VendorInventoryComponent>());
        assert!(
            crate::core::ecs::systems::vendor::is_eligible_vendor_entity(&world, healer),
            "spawn_functional_npc(Healer) 應可開啟商店"
        );

        let stablemaster = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Stablemaster,
            "Barnaby",
            Transform::default(),
        );
        assert!(world.entity(stablemaster).contains::<StablemasterComponent>());
        assert!(world.entity(stablemaster).contains::<VendorInventoryComponent>());
        assert!(
            crate::core::ecs::systems::vendor::is_eligible_vendor_entity(&world, stablemaster),
            "spawn_functional_npc(Stablemaster) 應可開啟商店"
        );

        let quest_giver = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::QuestGiver,
            "Questor",
            Transform::default(),
        );
        assert!(world.entity(quest_giver).contains::<QuestGiverComponent>());
        assert!(!world.entity(quest_giver).contains::<VendorInventoryComponent>());
        assert!(!crate::core::ecs::systems::vendor::is_eligible_vendor_entity(
            &world,
            quest_giver
        ));
    }

    #[test]
    fn double_click_routes_to_each_role_handler() {
        let mut world = World::new();
        let player = spawn_dummy_player(&mut world);
        let pos = Transform::default();
        let router = DefaultNpcRouter;

        let banker =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Banker, "Banker", pos.clone());
        let vendor =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Vendor, "Vendor", pos.clone());
        let trainer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Trainer,
            "Trainer",
            pos.clone(),
        );
        let healer =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Healer, "Healer", pos.clone());
        let guard = spawn_functional_npc(&mut world, FunctionalNpcRole::Guard, "Guard", pos);

        let cases = [
            (banker, NpcDispatchAction::OpenBank { player, banker }),
            (
                vendor,
                NpcDispatchAction::OpenVendorShop {
                    player,
                    vendor,
                    mode: VendorShopMode::Browse,
                },
            ),
            (
                trainer,
                NpcDispatchAction::OpenTrainer {
                    player,
                    trainer,
                    speech_hint: None,
                },
            ),
            (healer, NpcDispatchAction::TriggerHealer { player, healer }),
            (
                guard,
                NpcDispatchAction::InvokeGuard {
                    caller: player,
                    guard,
                    reason: GuardInteractReason::Inspect,
                },
            ),
        ];

        for (npc, expected_action) in cases {
            let req = NpcInteractionRequest::new(player, npc, NpcInteractionTrigger::DoubleClick);
            let actual = dispatch_npc_interaction(&world, &req, &router)
                .expect("dispatch should succeed for valid NPC");
            assert_eq!(actual, expected_action);
        }
    }

    #[test]
    fn speech_routes_by_role_and_ignores_unrelated_text() {
        let mut world = World::new();
        let player = spawn_dummy_player(&mut world);
        let pos = Transform::default();
        let router = DefaultNpcRouter;

        let banker =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Banker, "Banker", pos.clone());
        let vendor =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Vendor, "Vendor", pos.clone());
        let trainer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Trainer,
            "Trainer",
            pos.clone(),
        );
        let healer =
            spawn_functional_npc(&mut world, FunctionalNpcRole::Healer, "Healer", pos.clone());
        let guard = spawn_functional_npc(&mut world, FunctionalNpcRole::Guard, "Guard", pos);

        let req_bank = NpcInteractionRequest::new(
            player,
            banker,
            NpcInteractionTrigger::Speech {
                text: "Open BANK please".to_string(),
            },
        );
        assert_eq!(
            dispatch_npc_interaction(&world, &req_bank, &router),
            Ok(NpcDispatchAction::OpenBank { player, banker })
        );

        let req_sell = NpcInteractionRequest::new(
            player,
            vendor,
            NpcInteractionTrigger::Speech {
                text: "vendor sell".to_string(),
            },
        );
        assert_eq!(
            dispatch_npc_interaction(&world, &req_sell, &router),
            Ok(NpcDispatchAction::OpenVendorShop {
                player,
                vendor,
                mode: VendorShopMode::Sell,
            })
        );

        let req_train = NpcInteractionRequest::new(
            player,
            trainer,
            NpcInteractionTrigger::Speech {
                text: "Can you train swordsmanship?".to_string(),
            },
        );
        assert_eq!(
            dispatch_npc_interaction(&world, &req_train, &router),
            Ok(NpcDispatchAction::OpenTrainer {
                player,
                trainer,
                speech_hint: Some("Can you train swordsmanship?".to_string()),
            })
        );

        let req_heal = NpcInteractionRequest::new(
            player,
            healer,
            NpcInteractionTrigger::Speech {
                text: "resurrect me".to_string(),
            },
        );
        assert_eq!(
            dispatch_npc_interaction(&world, &req_heal, &router),
            Ok(NpcDispatchAction::TriggerHealer { player, healer })
        );

        let req_guard = NpcInteractionRequest::new(
            player,
            guard,
            NpcInteractionTrigger::Speech {
                text: "GUARDS!".to_string(),
            },
        );
        assert_eq!(
            dispatch_npc_interaction(&world, &req_guard, &router),
            Ok(NpcDispatchAction::InvokeGuard {
                caller: player,
                guard,
                reason: GuardInteractReason::CallForHelp,
            })
        );

        let req_unrelated = NpcInteractionRequest::new(
            player,
            banker,
            NpcInteractionTrigger::Speech {
                text: "nice weather today".to_string(),
            },
        );
        assert_eq!(
            dispatch_npc_interaction(&world, &req_unrelated, &router),
            Ok(NpcDispatchAction::Ignored)
        );
    }

    #[test]
    fn dispatch_returns_typed_errors_for_invalid_entities() {
        let mut world = World::new();
        let player = spawn_dummy_player(&mut world);
        let non_npc = world.spawn(Transform::default()).id();
        let ghost_entity = world.spawn_empty().id();
        world.despawn(ghost_entity);
        let router = DefaultNpcRouter;

        let req_not_npc =
            NpcInteractionRequest::new(player, non_npc, NpcInteractionTrigger::DoubleClick);
        assert_eq!(
            dispatch_npc_interaction(&world, &req_not_npc, &router),
            Err(NpcInteractionError::NotFunctionalNpc(non_npc))
        );

        let req_missing_npc =
            NpcInteractionRequest::new(player, ghost_entity, NpcInteractionTrigger::DoubleClick);
        assert_eq!(
            dispatch_npc_interaction(&world, &req_missing_npc, &router),
            Err(NpcInteractionError::NpcNotFound(ghost_entity))
        );

        let banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Banker",
            Transform::default(),
        );
        let req_missing_player =
            NpcInteractionRequest::new(ghost_entity, banker, NpcInteractionTrigger::DoubleClick);
        assert_eq!(
            dispatch_npc_interaction(&world, &req_missing_player, &router),
            Err(NpcInteractionError::PlayerNotFound(ghost_entity))
        );
    }

    #[test]
    fn ecs_dispatch_system_drains_queue_and_records_actions() {
        let mut world = World::new();
        let player = spawn_dummy_player(&mut world);
        let banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Banker",
            Transform::default(),
        );
        let healer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Healer",
            Transform::default(),
        );

        let mut queue = PendingNpcInteractions::default();
        queue.push(NpcInteractionRequest::new(
            player,
            banker,
            NpcInteractionTrigger::DoubleClick,
        ));
        queue.push(NpcInteractionRequest::new(
            player,
            healer,
            NpcInteractionTrigger::Speech {
                text: "just passing by".to_string(),
            },
        ));
        queue.push(NpcInteractionRequest::new(
            player,
            healer,
            NpcInteractionTrigger::Speech {
                text: "heal".to_string(),
            },
        ));
        world.insert_resource(queue);

        npc_interaction_dispatch_system(&mut world);

        let remaining = world
            .get_resource::<PendingNpcInteractions>()
            .expect("queue resource should exist");
        assert!(remaining.is_empty());

        let dispatched = world
            .get_resource::<DispatchedNpcActions>()
            .expect("dispatched resource should exist");
        assert_eq!(
            dispatched.as_slice(),
            &[
                NpcDispatchAction::OpenBank { player, banker },
                NpcDispatchAction::TriggerHealer { player, healer },
            ]
        );
    }

    #[test]
    fn spawn_functional_npc_populates_mobile_name_and_tag() {
        let mut world = World::new();
        let named_banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Aldric",
            Transform::default(),
        );
        let mobile = world
            .get::<Mobile>(named_banker)
            .expect("FunctionalNpc 應具備 Mobile 組件");
        assert_eq!(mobile.name_mod.as_deref(), Some("Aldric the Banker"));
        let tag = world
            .get::<crate::core::ecs::components::Tag>(named_banker)
            .expect("FunctionalNpc 應具備 Tag 組件");
        assert_eq!(tag.0, "Aldric");

        let fallback_healer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "治療師",
            Transform::default(),
        );
        let healer_mobile = world
            .get::<Mobile>(fallback_healer)
            .expect("治療師應具備 Mobile 組件");
        assert_eq!(healer_mobile.name_mod.as_deref(), Some("Healer"));
    }

    #[test]
    fn spawn_functional_npc_creates_shop_containers_when_mapping_present() {
        use crate::core::ecs::components::VendorShopContainers;
        use crate::core::ecs::systems::vendor::{
            collect_active_shop_layer_items, is_vendor_shop_layers_complete,
        };
        use crate::core::entity_mapping::EntityMappingManager;
        use crate::core::item_network::layer;

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let vendor = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Vendor,
            "Blacksmith",
            Transform::default(),
        );
        let banker = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Banker,
            "Garrick",
            Transform::default(),
        );
        let guard = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Guard,
            "Marcus",
            Transform::default(),
        );

        for shop_npc in [vendor, banker] {
            assert!(world.get::<VendorShopContainers>(shop_npc).is_some());
            assert!(is_vendor_shop_layers_complete(&world, shop_npc));
            assert!(!collect_active_shop_layer_items(&world, shop_npc, layer::SHOP_BUY).is_empty());
        }
        assert!(world.get::<VendorShopContainers>(guard).is_none());
    }

    #[test]
    fn spawn_functional_npc_trainer_includes_masonry_and_glassblowing() {
        let mut world = World::new();
        let trainer_entity = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Trainer,
            "Aldric",
            Transform::default(),
        );
        let trainer = world
            .get::<SkillTrainer>(trainer_entity)
            .expect("Trainer 應掛載 SkillTrainer");
        assert!(!trainer.available_skills.is_empty());
        assert!(trainer.available_skills.contains(&SkillId::Masonry));
        assert!(trainer.available_skills.contains(&SkillId::Glassblowing));
    }
}
