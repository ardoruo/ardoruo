//! 角色復活觸發、Gump 確認與生者狀態恢復系統（T-02-15 / T-02-16）
//!
//! 整合三種復活來源：
//! 1. Healer NPC（消費 `T-01-14` 的 [`PendingHealerResurrections`] 佇列）
//! 2. 神殿（[`ShrineComponent`] 感應範圍掃描）
//! 3. 法術復活（[`PendingSpellResurrections`] / [`request_spell_resurrection`]）
//!
//! 當鬼魂符合條件時，向客戶端下發復活確認 Gump（`0xB0` [`UoPacket::GenericGump`]）；
//! 玩家點擊確認後驗證鬼魂狀態與有效距離，移除 [`GhostState`]、恢復生者外觀、
//! 重置基礎血量／精力／魔力，並同步本人與 AOI 視野玩家。

use std::collections::HashMap;

use bevy_ecs::prelude::*;
use thiserror::Error;
use tracing::{debug, warn};

use crate::core::ecs::components::{
    BODY_GHOST_FEMALE, BODY_GHOST_MALE, BODY_HUMAN_FEMALE, BODY_HUMAN_MALE, Mobile, Player,
    Transform,
};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::combat_pvp::{PvPFlag, PvPStats};
use crate::core::ecs::systems::healer::{
    DEFAULT_HEALER_SENSE_RANGE, GhostState, PendingHealerResurrections, is_target_ghost,
    tile_distance_if_same_map,
};
use crate::core::ecs::systems::resurrection_fee::{
    DEFAULT_RESURRECTION_FEE, RESURRECTION_FEE_RETRY_COOLDOWN, ResurrectionFeeBlocklist,
    ResurrectionFeeConfig, charge_notice, free_resurrection_day, is_young_player,
    send_resurrection_system_message, settle_resurrection_charge,
};
use crate::core::entity_mapping::EntityMappingManager;
use crate::core::item_network::bank_box_gold;
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionLink, UoAppearance,
    is_within_aoi,
};
use crate::network::codec::UoPacket;

// ---------------------------------------------------------------------------
// 常數與 [待確認規格]
// ---------------------------------------------------------------------------

/// 復活確認 Gump 識別碼（`[待確認規格]`：需與 ClassicUO / ServUO `ResurrectGump` 對齊）
pub const RESURRECTION_GUMP_ID: u32 = 0x0000_0801;

/// 復活確認 Gump 畫面座標 X（`[待確認規格]`）
pub const RESURRECTION_GUMP_X: u32 = 120;

/// 復活確認 Gump 畫面座標 Y（`[待確認規格]`）
pub const RESURRECTION_GUMP_Y: u32 = 120;

/// 復活確認 Gump 按鈕：接受復活（`[待確認規格]`）
pub const RESURRECT_BUTTON_ACCEPT: u32 = 1;

/// 復活確認 Gump 按鈕：拒絕／取消復活（`[待確認規格]`，UO 關閉視窗預設回傳 `0`）
pub const RESURRECT_BUTTON_DECLINE: u32 = 0;

/// 神殿預設復活感應半徑（tiles，`[待確認規格]`）
pub const DEFAULT_SHRINE_SENSE_RANGE: i32 = 2;

/// 神殿重新下發復活 Gump 之冷卻 ticks（`[待確認規格]`）
pub const DEFAULT_SHRINE_COOLDOWN_TICKS: u64 = 20;

/// 復活後預設恢復血量百分比（`[待確認規格]`：如 10% / 100% 依伺服器規則定案）
pub const DEFAULT_RESURRECT_HP_PERCENT: u16 = 100;

/// 復活後預設恢復精力百分比（`[待確認規格]`）
pub const DEFAULT_RESURRECT_STAMINA_PERCENT: u16 = 100;

/// 復活後預設恢復魔力百分比（`[待確認規格]`）
pub const DEFAULT_RESURRECT_MANA_PERCENT: u16 = 100;

/// 復活確認 Gump 文字色調（Hues.mul 索引 `0x0481` / 十進位 `1145`）。
///
/// 復活 Gump 背景為深灰色（`resizepic 3600`），黑色（Hue `0`）對比不足；
/// 此亮色系索引供 `text` 指令的 Hue 參數使用。
pub const RESURRECTION_GUMP_TEXT_HUE: u16 = 0x0481;

/// `htmlgump` 內文的亮色（HTML 顏色語法，白色於深色背景上對比度最高）。
///
/// `htmlgump` 指令本身沒有 Hue 參數，需透過 `<basefont color>` 標籤指定文字顏色。
pub const RESURRECTION_GUMP_BODY_COLOR: &str = "#FFFFFF";

/// 復活確認 Gump 預設版面配置（`[待確認規格]`：實際貼圖 ID 與座標依客戶端版本定案）
///
/// 注意：UO Gump 的 `text` 指令格式為 `{ text X Y Hue TextIndex }`（4 個參數），
/// 而 `htmlgump` 才是 `{ htmlgump X Y Width Height TextIndex Background Scrollbar }`（7 個參數）。
/// 過去誤將 `htmlgump` 的 7 參數套在 `text` 上，ClassicUO 會把第 3、4 個數字當成色相與
/// 文字索引（例如 260 / 24），索引遠超出文字陣列長度，導致對話框內完全不顯示文字。
/// 內文改用 `htmlgump` 顯示並自動換行，按鈕標籤則使用正確的 `text` 4 參數格式。
///
/// `text` 的 Hue 使用 [`RESURRECTION_GUMP_TEXT_HUE`]（`0x0481` = `1145`）以提升深色背景可讀性。
pub const RESURRECTION_GUMP_LAYOUT: &str = concat!(
    "{ page 0 }",
    "{ resizepic 0 0 3600 320 180 }",
    "{ htmlgump 30 24 260 90 0 0 0 }",
    "{ button 45 125 4005 4007 1 0 1 }",
    "{ text 80 127 1145 1 }",
    "{ button 175 125 4017 4019 1 0 0 }",
    "{ text 210 127 1145 2 }",
);

// ---------------------------------------------------------------------------
// 錯誤與基礎型別
// ---------------------------------------------------------------------------

/// 復活系統錯誤
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ResurrectionError {
    #[error("找不到對應的玩家實體")]
    PlayerNotFound,
    #[error("目標目前非鬼魂狀態")]
    NotGhost,
    #[error("距離復活來源過遠或已不在同一張地圖")]
    OutOfRange,
    #[error("找不到待確認的復活邀請")]
    NoPendingOffer,
    #[error("玩家缺乏必要的連線會話資訊")]
    MissingSession,
    #[error(
        "銀行金幣不足：復活費用 {fee}，目前僅有 {available}，距下次免費重置尚有 {next_free_reset_secs} 秒"
    )]
    InsufficientBankFunds {
        fee: u32,
        available: u32,
        next_free_reset_secs: u64,
    },
}

/// 復活觸發來源類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResurrectionSource {
    /// 治療師 NPC（由 `T-01-14` Healer 感知掃描觸發）
    Healer,
    /// 美德神殿（Shrine）
    Shrine,
    /// 復活法術（如 Resurrection / Noble Sacrifice）
    Spell,
}

/// 復活回應處理結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResurrectionOutcome {
    /// 玩家確認復活，已恢復生者狀態
    Resurrected,
    /// 玩家拒絕或關閉 Gump，維持鬼魂狀態
    Declined,
}

/// 復活後數值恢復百分比設定（`[待確認規格]`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResurrectionRestoreRatios {
    pub hp_percent: u16,
    pub stamina_percent: u16,
    pub mana_percent: u16,
}

impl Default for ResurrectionRestoreRatios {
    fn default() -> Self {
        Self {
            hp_percent: DEFAULT_RESURRECT_HP_PERCENT,
            stamina_percent: DEFAULT_RESURRECT_STAMINA_PERCENT,
            mana_percent: DEFAULT_RESURRECT_MANA_PERCENT,
        }
    }
}

// ---------------------------------------------------------------------------
// 神殿元件與待確認佇列／狀態資源
// ---------------------------------------------------------------------------

/// 神殿（Shrine）復活觸發元件
#[derive(Component, Debug, Clone)]
pub struct ShrineComponent {
    pub name: String,
    /// 感應半徑（Chebyshev 磚塊距離，`[待確認規格]`）
    pub sense_range: i32,
    /// 同一鬼魂重新觸發的冷卻 ticks（`[待確認規格]`）
    pub cooldown_ticks: u64,
    /// 是否允許復活紅名／謀殺者（`[待確認規格]`）
    pub can_resurrect_murderer: bool,
    /// 是否允許復活灰名／罪犯（`[待確認規格]`）
    pub can_resurrect_criminal: bool,
}

impl Default for ShrineComponent {
    fn default() -> Self {
        Self {
            name: String::from("Shrine"),
            sense_range: DEFAULT_SHRINE_SENSE_RANGE,
            cooldown_ticks: DEFAULT_SHRINE_COOLDOWN_TICKS,
            can_resurrect_murderer: true,
            can_resurrect_criminal: true,
        }
    }
}

/// 預設神殿座標與屬性定義（`[待確認規格]`：實際清單、座標與 Map ID 依伺服器世界資料定案）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShrineDefinition {
    pub name: &'static str,
    pub map_id: u8,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub sense_range: i32,
    pub can_resurrect_murderer: bool,
    pub can_resurrect_criminal: bool,
}

/// 預設美德神殿與渾沌神殿清單（`[待確認規格]`：對標 ServUO Britannia 基準座標）
pub const DEFAULT_SHRINE_DEFINITIONS: &[ShrineDefinition] = &[
    ShrineDefinition {
        name: "Compassion",
        map_id: 0,
        x: 1858.0,
        y: 875.0,
        z: 0.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Honesty",
        map_id: 0,
        x: 4209.0,
        y: 564.0,
        z: 36.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Honor",
        map_id: 0,
        x: 1727.0,
        y: 3528.0,
        z: 3.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Humility",
        map_id: 0,
        x: 4273.0,
        y: 3697.0,
        z: 0.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Justice",
        map_id: 0,
        x: 1301.0,
        y: 634.0,
        z: 16.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Sacrifice",
        map_id: 0,
        x: 3355.0,
        y: 290.0,
        z: 4.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Spirituality",
        map_id: 0,
        x: 1606.0,
        y: 2490.0,
        z: 20.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Valor",
        map_id: 0,
        x: 2492.0,
        y: 3931.0,
        z: 5.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
    ShrineDefinition {
        name: "Chaos",
        map_id: 0,
        x: 1458.0,
        y: 844.0,
        z: 5.0,
        sense_range: DEFAULT_SHRINE_SENSE_RANGE,
        can_resurrect_murderer: true,
        can_resurrect_criminal: true,
    },
];

/// 於世界中批次生成預設神殿觸發實體
pub fn spawn_default_shrines(world: &mut World) -> Vec<Entity> {
    DEFAULT_SHRINE_DEFINITIONS
        .iter()
        .map(|def| {
            world
                .spawn((
                    ShrineComponent {
                        name: def.name.to_string(),
                        sense_range: def.sense_range,
                        cooldown_ticks: DEFAULT_SHRINE_COOLDOWN_TICKS,
                        can_resurrect_murderer: def.can_resurrect_murderer,
                        can_resurrect_criminal: def.can_resurrect_criminal,
                    },
                    Transform::new(glam::Vec3::new(def.x, def.y, def.z), def.map_id, 0),
                ))
                .id()
        })
        .collect()
}

/// 神殿掃描冷卻追蹤資源
#[derive(Resource, Default)]
pub struct ShrineScanState {
    pub current_tick: u64,
    last_triggered: HashMap<(Entity, Entity), u64>,
}

impl ShrineScanState {
    pub fn is_on_cooldown(&self, shrine: Entity, target: Entity, cooldown_ticks: u64) -> bool {
        if cooldown_ticks == 0 {
            return false;
        }
        match self.last_triggered.get(&(shrine, target)) {
            Some(&last_tick) => self.current_tick.saturating_sub(last_tick) < cooldown_ticks,
            None => false,
        }
    }

    pub fn mark_triggered(&mut self, shrine: Entity, target: Entity) {
        self.last_triggered
            .insert((shrine, target), self.current_tick);
    }

    pub fn clear_pair(&mut self, shrine: Entity, target: Entity) {
        self.last_triggered.remove(&(shrine, target));
    }
}

/// 法術復活請求項目
#[derive(Debug, Clone)]
pub struct SpellResurrectionRequest {
    pub caster: Option<Entity>,
    pub target: Entity,
    /// 若設定則於確認復活時驗證施法者與目標距離（`[待確認規格]`）
    pub max_distance: Option<i32>,
    pub ratios: ResurrectionRestoreRatios,
}

/// 待分派之法術復活請求佇列
#[derive(Resource, Default)]
pub struct PendingSpellResurrections {
    requests: Vec<SpellResurrectionRequest>,
}

impl PendingSpellResurrections {
    pub fn push(&mut self, request: SpellResurrectionRequest) {
        self.requests.push(request);
    }

    pub fn drain_all(&mut self) -> Vec<SpellResurrectionRequest> {
        std::mem::take(&mut self.requests)
    }

    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }
}

/// 已下發給玩家、等待 Gump 回應的復活邀請
#[derive(Debug, Clone)]
pub struct PendingResurrectionOffer {
    pub player_entity: Entity,
    pub player_serial: u32,
    pub source_entity: Option<Entity>,
    pub source_kind: ResurrectionSource,
    pub max_distance: Option<i32>,
    pub ratios: ResurrectionRestoreRatios,
}

/// 追蹤目前等待玩家確認之復活 Gump 邀請（以 `player_serial` 為索引）
#[derive(Resource, Default)]
pub struct PendingResurrectionOffers {
    offers: HashMap<u32, PendingResurrectionOffer>,
}

impl PendingResurrectionOffers {
    pub fn insert(&mut self, offer: PendingResurrectionOffer) {
        self.offers.insert(offer.player_serial, offer);
    }

    pub fn get(&self, player_serial: u32) -> Option<&PendingResurrectionOffer> {
        self.offers.get(&player_serial)
    }

    pub fn remove(&mut self, player_serial: u32) -> Option<PendingResurrectionOffer> {
        self.offers.remove(&player_serial)
    }

    pub fn has_pending(&self, player_serial: u32) -> bool {
        self.offers.contains_key(&player_serial)
    }

    pub fn len(&self) -> usize {
        self.offers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.offers.is_empty()
    }
}

/// 清除指定玩家的待確認復活邀請與收費封鎖。
///
/// 復活邀請以 `player_serial` 為索引且不會隨 ECS 實體銷毀自動移除；若玩家在尚未回應
/// Gump 前登出，殘留邀請會在重登後以 `has_pending` 阻擋首次詢問。登出與進世界時皆需清理。
pub fn clear_resurrection_state_for_player(
    world: &mut World,
    player_serial: u32,
    player_entity: Option<Entity>,
) {
    if let Some(mut offers) = world.get_resource_mut::<PendingResurrectionOffers>() {
        offers.remove(player_serial);
    }
    if let Some(entity) = player_entity
        && let Some(mut blocklist) = world.get_resource_mut::<ResurrectionFeeBlocklist>()
    {
        blocklist.clear(entity);
    }
}

// ---------------------------------------------------------------------------
// 純函式輔助邏輯
// ---------------------------------------------------------------------------

/// 依最大值與百分比計算復活後數值（至少回傳 1 點或按比例計算）
pub fn scaled_restore_value(max_value: u16, percent: u16, min_value: u16) -> u16 {
    if max_value == 0 {
        return 0;
    }
    let clamped_percent = percent.min(100);
    let scaled = (u32::from(max_value) * u32::from(clamped_percent)) / 100;
    let capped = scaled.min(u32::from(max_value)) as u16;
    capped.max(min_value).min(max_value)
}

/// 依鬼魂身體 ID 推斷預設生者身體 ID（僅於缺乏 `Mobile` 外觀覆蓋時作為後備）
pub fn living_body_fallback(current_body: u16) -> u16 {
    match current_body {
        BODY_GHOST_FEMALE => BODY_HUMAN_FEMALE,
        BODY_GHOST_MALE => BODY_HUMAN_MALE,
        other => other,
    }
}

/// 建立復活確認 Gump 的內文（合併詢問句與治療師費用提示，置於文字索引 `0`）。
///
/// 回傳單一可換行字串，交由 `htmlgump` 顯示；按鈕標籤固定為索引 `1`（CONTINUE）與 `2`（CANCEL）。
fn build_resurrection_gump_text(
    world: &World,
    target: Entity,
    source_kind: ResurrectionSource,
    source_label: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let prompt = match (source_kind, source_label) {
        (ResurrectionSource::Healer, _) => {
            String::from("It is possible for you to be resurrected now. Do you wish to try?")
        }
        (ResurrectionSource::Shrine, Some(name)) => {
            format!("You stand before the Shrine of {name}. Do you wish to be resurrected?")
        }
        (ResurrectionSource::Shrine, None) => {
            String::from("You stand before a Shrine. Do you wish to be resurrected?")
        }
        (ResurrectionSource::Spell, _) => {
            String::from("Someone is attempting to resurrect you. Do you wish to return to life?")
        }
    };

    let body = if matches!(source_kind, ResurrectionSource::Healer) {
        format!("{prompt}\n\n{}", build_healer_cost_note(world, target, now))
    } else {
        prompt
    };

    format!("<basefont color={}>{body}", RESURRECTION_GUMP_BODY_COLOR)
}

/// 建立治療師復活 Gump 的費用提示（附加於詢問文字後方）。
///
/// 新手期顯示免費；非新手期若今日尚有免費額度則提示免費，否則顯示銀行扣費金額與餘額。
fn build_healer_cost_note(
    world: &World,
    target: Entity,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    if is_young_player(world, target) {
        return String::from("(Young players are resurrected free of charge.)");
    }

    let today = free_resurrection_day(now);
    let has_free = world
        .get::<crate::core::ecs::systems::resurrection_fee::ResurrectionQuota>(target)
        .and_then(|quota| quota.last_free_day)
        != Some(today);
    if has_free {
        return String::from("(Your one free resurrection for today will be used.)");
    }

    let fee = world
        .get_resource::<ResurrectionFeeConfig>()
        .map_or(DEFAULT_RESURRECTION_FEE, |config| config.fee);
    let balance = bank_box_gold(world, target);
    format!(
        "(Today's free resurrection is used. Cost: {fee} gold from your bank; balance: {balance}.)"
    )
}

// ---------------------------------------------------------------------------
// Gump 下發與系統整合
// ---------------------------------------------------------------------------

/// 供法術系統或外部橋接呼叫：將法術復活請求加入佇列並立即嘗試下發 Gump
pub fn request_spell_resurrection(
    world: &mut World,
    caster: Option<Entity>,
    target: Entity,
    max_distance: Option<i32>,
) -> Result<(), ResurrectionError> {
    offer_resurrection_to_target(
        world,
        target,
        caster,
        ResurrectionSource::Spell,
        None,
        max_distance,
        ResurrectionRestoreRatios::default(),
    )
}

/// 嘗試向指定鬼魂玩家下發復活確認 Gump（活體或已有待確認邀請時不重複下發）
pub fn offer_resurrection_to_target(
    world: &mut World,
    target: Entity,
    source_entity: Option<Entity>,
    source_kind: ResurrectionSource,
    source_label: Option<&str>,
    max_distance: Option<i32>,
    ratios: ResurrectionRestoreRatios,
) -> Result<(), ResurrectionError> {
    let (is_ghost, session_id, player_serial) = {
        let Ok(entity_ref) = world.get_entity(target) else {
            return Err(ResurrectionError::PlayerNotFound);
        };
        let player = entity_ref.get::<Player>();
        let stats = entity_ref.get::<CombatStats>();
        let ghost = entity_ref.get::<GhostState>();
        let link = entity_ref.get::<SessionLink>();

        let ghost_flag = is_target_ghost(player, stats, ghost);
        if !ghost_flag {
            return Err(ResurrectionError::NotGhost);
        }

        let Some(link) = link else {
            return Err(ResurrectionError::MissingSession);
        };

        (ghost_flag, link.session_id, link.player_serial)
    };
    let _ = is_ghost;

    if world.get_resource::<PendingResurrectionOffers>().is_none() {
        world.insert_resource(PendingResurrectionOffers::default());
    }

    if let Some(offers) = world.get_resource::<PendingResurrectionOffers>()
        && offers.has_pending(player_serial)
    {
        // 已有待確認復活對話框，不重複下發
        return Ok(());
    }

    // 治療師復活若先前因銀行金幣不足失敗，冷卻期內不再重複彈窗。
    if matches!(source_kind, ResurrectionSource::Healer) {
        let now = std::time::Instant::now();
        if let Some(mut blocklist) = world.get_resource_mut::<ResurrectionFeeBlocklist>() {
            blocklist.retain_active(now);
            if blocklist.is_blocked(target, now) {
                return Ok(());
            }
        }
    }

    let gump_serial = source_entity
        .and_then(|e| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_serial(e))
        })
        .unwrap_or(player_serial);

    let offer = PendingResurrectionOffer {
        player_entity: target,
        player_serial,
        source_entity,
        source_kind,
        max_distance,
        ratios,
    };

    if let Some(mut offers) = world.get_resource_mut::<PendingResurrectionOffers>() {
        offers.insert(offer);
    }

    let text_lines = vec![
        build_resurrection_gump_text(world, target, source_kind, source_label, chrono::Utc::now()),
        String::from("CONTINUE"),
        String::from("CANCEL"),
    ];
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(err) = bridge.send_event(
            session_id,
            EcsToNetEvent::SendPacket(UoPacket::GenericGump {
                serial: gump_serial,
                gump_id: RESURRECTION_GUMP_ID,
                x: RESURRECTION_GUMP_X,
                y: RESURRECTION_GUMP_Y,
                layout: RESURRECTION_GUMP_LAYOUT.to_string(),
                text_lines,
            }),
        )
    {
        warn!(
            "發送復活確認 Gump 至玩家 0x{:08X} ({}) 失敗: {}",
            player_serial, session_id, err
        );
    }

    debug!(
        "✨ 已下發復活確認 Gump 給玩家 0x{:08X} (source={:?})",
        player_serial, source_kind
    );
    Ok(())
}

/// 神殿感應範圍掃描系統：掃描具備 [`ShrineComponent`] 之實體周邊鬼魂玩家並觸發復活 Gump
pub fn shrine_proximity_system(world: &mut World) {
    if world.get_resource::<ShrineScanState>().is_none() {
        world.insert_resource(ShrineScanState::default());
    }

    if let Some(mut state) = world.get_resource_mut::<ShrineScanState>() {
        state.current_tick = state.current_tick.saturating_add(1);
    }

    let shrines: Vec<(Entity, ShrineComponent, Transform)> = world
        .query::<(Entity, &ShrineComponent, &Transform)>()
        .iter(world)
        .map(|(entity, shrine, transform)| (entity, shrine.clone(), transform.clone()))
        .collect();

    if shrines.is_empty() {
        return;
    }

    struct GhostTargetSnapshot {
        entity: Entity,
        transform: Transform,
        is_ghost: bool,
        pvp_flag: Option<PvPFlag>,
    }

    let targets: Vec<GhostTargetSnapshot> = world
        .query::<(
            Entity,
            &Transform,
            Option<&Player>,
            Option<&CombatStats>,
            Option<&GhostState>,
            Option<&PvPStats>,
        )>()
        .iter(world)
        .filter_map(|(entity, transform, player, combat, ghost, pvp)| {
            if player.is_none() && ghost.is_none() {
                return None;
            }
            Some(GhostTargetSnapshot {
                entity,
                transform: transform.clone(),
                is_ghost: is_target_ghost(player, combat, ghost),
                pvp_flag: pvp.map(|p| p.pvp_flag),
            })
        })
        .collect();

    if targets.is_empty() {
        return;
    }

    let mut to_offer = Vec::new();
    let mut pairs_to_clear = Vec::new();

    {
        let scan_state = world.get_resource::<ShrineScanState>();
        for (shrine_entity, shrine, shrine_transform) in &shrines {
            for target in &targets {
                if !target.is_ghost {
                    pairs_to_clear.push((*shrine_entity, target.entity));
                    continue;
                }

                let Some(distance) = tile_distance_if_same_map(shrine_transform, &target.transform)
                else {
                    pairs_to_clear.push((*shrine_entity, target.entity));
                    continue;
                };

                if distance > shrine.sense_range {
                    pairs_to_clear.push((*shrine_entity, target.entity));
                    continue;
                }

                match target.pvp_flag {
                    Some(PvPFlag::Red | PvPFlag::Murderer) if !shrine.can_resurrect_murderer => {
                        continue;
                    }
                    Some(PvPFlag::Grey) if !shrine.can_resurrect_criminal => continue,
                    _ => {}
                }

                let on_cooldown = scan_state.is_some_and(|s| {
                    s.is_on_cooldown(*shrine_entity, target.entity, shrine.cooldown_ticks)
                });
                if on_cooldown {
                    continue;
                }

                to_offer.push((
                    *shrine_entity,
                    target.entity,
                    shrine.name.clone(),
                    shrine.sense_range,
                ));
            }
        }
    }

    if let Some(mut state) = world.get_resource_mut::<ShrineScanState>() {
        for (shrine_entity, target_entity) in pairs_to_clear {
            state.clear_pair(shrine_entity, target_entity);
        }
    }

    for (shrine_entity, target_entity, shrine_name, sense_range) in to_offer {
        if offer_resurrection_to_target(
            world,
            target_entity,
            Some(shrine_entity),
            ResurrectionSource::Shrine,
            Some(shrine_name.as_str()),
            Some(sense_range),
            ResurrectionRestoreRatios::default(),
        )
        .is_ok()
            && let Some(mut state) = world.get_resource_mut::<ShrineScanState>()
        {
            state.mark_triggered(shrine_entity, target_entity);
        }
    }
}

/// 消費 [`PendingHealerResurrections`] 與 [`PendingSpellResurrections`]，下發復活確認 Gump
pub fn resurrection_offer_dispatch_system(world: &mut World) {
    // 1. 消費 Healer 感知掃描佇列（T-01-14 銜接）
    let mut healer_events = Vec::new();
    if let Some(mut pending_healers) = world.get_resource_mut::<PendingHealerResurrections>() {
        while let Some(ev) = pending_healers.pop_front() {
            healer_events.push(ev);
        }
    }

    for ev in healer_events {
        let max_distance = world
            .get::<crate::core::ecs::systems::healer::HealerComponent>(ev.healer)
            .map_or(DEFAULT_HEALER_SENSE_RANGE, |h| h.sense_range);
        if let Err(err) = offer_resurrection_to_target(
            world,
            ev.target,
            Some(ev.healer),
            ResurrectionSource::Healer,
            None,
            Some(max_distance),
            ResurrectionRestoreRatios::default(),
        ) {
            debug!(
                "略過 Healer 復活邀請 ({:?} -> {:?}): {}",
                ev.healer, ev.target, err
            );
        }
    }

    // 2. 消費法術復活請求佇列
    let spell_requests =
        if let Some(mut pending_spells) = world.get_resource_mut::<PendingSpellResurrections>() {
            pending_spells.drain_all()
        } else {
            Vec::new()
        };

    for req in spell_requests {
        if let Err(err) = offer_resurrection_to_target(
            world,
            req.target,
            req.caster,
            ResurrectionSource::Spell,
            None,
            req.max_distance,
            req.ratios,
        ) {
            debug!("略過法術復活邀請 ({:?}): {}", req.target, err);
        }
    }
}

// ---------------------------------------------------------------------------
// 復活確認 Gump 回應與狀態恢復
// ---------------------------------------------------------------------------

/// 處理玩家回應復活確認 Gump（由 `network_bridge` 攔截 `RESURRECTION_GUMP_ID` 呼叫）
pub fn handle_resurrection_gump_response(
    world: &mut World,
    player_entity: Entity,
    _gump_serial: u32,
    button_id: u32,
) -> Result<ResurrectionOutcome, ResurrectionError> {
    let player_serial = world
        .get::<SessionLink>(player_entity)
        .map(|link| link.player_serial)
        .ok_or(ResurrectionError::MissingSession)?;

    let Some(offer) = world
        .get_resource_mut::<PendingResurrectionOffers>()
        .and_then(|mut offers| offers.remove(player_serial))
    else {
        return Err(ResurrectionError::NoPendingOffer);
    };

    if offer.player_entity != player_entity {
        return Err(ResurrectionError::NoPendingOffer);
    }

    if button_id != RESURRECT_BUTTON_ACCEPT {
        debug!(
            "👻 玩家 0x{:08X} 拒絕復活 (button_id={})，維持鬼魂狀態",
            player_serial, button_id
        );
        return Ok(ResurrectionOutcome::Declined);
    }

    // 驗證玩家仍為鬼魂狀態
    let (is_ghost, player_transform) = {
        let Ok(entity_ref) = world.get_entity(player_entity) else {
            return Err(ResurrectionError::PlayerNotFound);
        };
        let ghost_flag = is_target_ghost(
            entity_ref.get::<Player>(),
            entity_ref.get::<CombatStats>(),
            entity_ref.get::<GhostState>(),
        );
        let Some(transform) = entity_ref.get::<Transform>().cloned() else {
            return Err(ResurrectionError::PlayerNotFound);
        };
        (ghost_flag, transform)
    };

    if !is_ghost {
        return Err(ResurrectionError::NotGhost);
    }

    // 若來源帶有距離限制（例如 Healer / Shrine），確認時再次檢核距離
    if let (Some(source_entity), Some(max_dist)) = (offer.source_entity, offer.max_distance) {
        let Some(source_transform) = world.get::<Transform>(source_entity) else {
            return Err(ResurrectionError::OutOfRange);
        };
        let Some(distance) = tile_distance_if_same_map(source_transform, &player_transform) else {
            return Err(ResurrectionError::OutOfRange);
        };
        if distance > max_dist {
            debug!(
                "👻 玩家 0x{:08X} 確認復活時距離過遠 ({} > {})，維持鬼魂狀態",
                player_serial, distance, max_dist
            );
            return Err(ResurrectionError::OutOfRange);
        }
    }

    // 治療師復活依新手期／每日免費額度／銀行扣費規則收費；失敗時保留待確認邀請，
    // 避免治療師感知冷卻結束後每秒重複彈窗，同時讓玩家可再次嘗試。
    if matches!(offer.source_kind, ResurrectionSource::Healer) {
        match settle_resurrection_charge(world, player_entity, chrono::Utc::now()) {
            Ok(charge) => {
                if let Some(notice) = charge_notice(charge) {
                    send_resurrection_system_message(world, player_entity, &notice);
                }
            }
            Err(err) => {
                let (fee, available, next_free_reset_secs) = match err {
                    crate::core::ecs::systems::resurrection_fee::ResurrectionFeeError::InsufficientBankFunds {
                        fee,
                        available,
                        next_free_reset_secs,
                    } => (fee, available, next_free_reset_secs),
                };
                // 暫時封鎖治療師重新彈窗，避免每秒重複干擾；冷卻結束後若銀行仍不足會再次提示。
                if world.get_resource::<ResurrectionFeeBlocklist>().is_none() {
                    world.insert_resource(ResurrectionFeeBlocklist::default());
                }
                if let Some(mut blocklist) = world.get_resource_mut::<ResurrectionFeeBlocklist>() {
                    let now = std::time::Instant::now();
                    blocklist.retain_active(now);
                    blocklist.block(player_entity, now, RESURRECTION_FEE_RETRY_COOLDOWN);
                }
                let hours = next_free_reset_secs / 3600;
                let minutes = (next_free_reset_secs % 3600) / 60;
                send_resurrection_system_message(
                    world,
                    player_entity,
                    &format!(
                        "銀行金幣不足，無法支付復活費用 {fee} 金幣（目前銀行餘額：{available}）。下次免費復活將於 {hours} 小時 {minutes} 分後（UTC+8 00:00）重置。"
                    ),
                );
                debug!(
                    "👻 玩家 0x{:08X} 復活失敗：銀行金幣不足 (fee={}, available={})",
                    player_serial, fee, available
                );
                return Err(ResurrectionError::InsufficientBankFunds {
                    fee,
                    available,
                    next_free_reset_secs,
                });
            }
        }
    }

    restore_living_state(world, player_entity, offer.ratios)?;
    if let Some(mut events) =
        world.get_resource_mut::<bevy_ecs::message::Messages<crate::core::ecs::events::PlayerResurrectedEvent>>()
    {
        events.write(crate::core::ecs::events::PlayerResurrectedEvent {
            target: player_entity,
            helper: offer.source_entity,
            is_shrine: matches!(offer.source_kind, ResurrectionSource::Shrine),
            timestamp: std::time::Instant::now(),
        });
    }
    Ok(ResurrectionOutcome::Resurrected)
}

/// 執行生者狀態恢復：移除 [`GhostState`]、還原外觀、重置血量／精力／魔力並同步 AOI 封包
pub fn restore_living_state(
    world: &mut World,
    player_entity: Entity,
    ratios: ResurrectionRestoreRatios,
) -> Result<(), ResurrectionError> {
    // 1. 移除 GhostState 標記，解除鬼魂行動／互動限制；
    //    同時清除死亡週期標記，確保復活後再次死亡仍能正常生成屍體。
    world
        .entity_mut(player_entity)
        .remove::<GhostState>()
        .remove::<crate::core::item_network::CorpseSpawnedOnDeath>();

    // 2. 重置 CombatStats 與 Player 基礎血量／精力／魔力，並恢復生者外觀
    let (
        restored_hp,
        restored_max_hp,
        restored_stam,
        restored_max_stam,
        restored_mana,
        restored_max_mana,
    ) = {
        let mut entity_mut = world.entity_mut(player_entity);

        let (hp, max_hp, stam, max_stam, mana, max_mana) =
            if let Some(mut stats) = entity_mut.get_mut::<CombatStats>() {
                let new_hp = scaled_restore_value(stats.max_hit_points, ratios.hp_percent, 1);
                let new_stam = scaled_restore_value(stats.max_stamina, ratios.stamina_percent, 0);
                let new_mana = scaled_restore_value(stats.max_mana, ratios.mana_percent, 0);
                stats.hit_points = new_hp;
                stats.stamina = new_stam;
                stats.mana = new_mana;
                (
                    new_hp,
                    stats.max_hit_points,
                    new_stam,
                    stats.max_stamina,
                    new_mana,
                    stats.max_mana,
                )
            } else if let Some(player) = entity_mut.get::<Player>() {
                let new_hp = scaled_restore_value(player.max_hit_points, ratios.hp_percent, 1);
                let new_stam = scaled_restore_value(player.max_stamina, ratios.stamina_percent, 0);
                let new_mana = scaled_restore_value(player.max_mana, ratios.mana_percent, 0);
                (
                    new_hp,
                    player.max_hit_points,
                    new_stam,
                    player.max_stamina,
                    new_mana,
                    player.max_mana,
                )
            } else {
                return Err(ResurrectionError::PlayerNotFound);
            };

        if let Some(mut player) = entity_mut.get_mut::<Player>() {
            player.hit_points = hp;
            player.stamina = stam;
            player.mana = mana;
            player.in_combat = false;
        }

        (hp, max_hp, stam, max_stam, mana, max_mana)
    };

    // 恢復外觀：優先透過 Mobile::clear_appearance_mod() 還原；無 Mobile 時則以預設男女生者身體作為後備
    let (effective_body, effective_hue) = {
        let mut entity_mut = world.entity_mut(player_entity);
        let cleared_mobile = if let Some(mut mobile) = entity_mut.get_mut::<Mobile>() {
            mobile.clear_appearance_mod();
            Some((mobile.body_mod, mobile.hue_mod))
        } else {
            None
        };

        let Some(mut appearance) = entity_mut.get_mut::<UoAppearance>() else {
            return Err(ResurrectionError::PlayerNotFound);
        };

        if cleared_mobile.is_none() {
            appearance.body_type = living_body_fallback(appearance.body_type);
        }
        (appearance.body_type, appearance.hue)
    };

    // 3. 讀取同步所需資訊並下發網路封包
    let Some(link) = world.get::<SessionLink>(player_entity).cloned() else {
        return Err(ResurrectionError::MissingSession);
    };
    let Some(transform) = world.get::<Transform>(player_entity).cloned() else {
        return Err(ResurrectionError::PlayerNotFound);
    };
    let Some(appearance) = world.get::<UoAppearance>(player_entity).cloned() else {
        return Err(ResurrectionError::PlayerNotFound);
    };

    let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
    let z = transform
        .position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;

    let observers: Vec<(Entity, Transform, SessionLink)> = world
        .query_filtered::<(Entity, &Transform, &SessionLink), With<Player>>()
        .iter(world)
        .map(|(e, t, l)| (e, t.clone(), *l))
        .collect();

    // 復活等同「屬性實際變動」：迴圈結束後以標準面板建構器補發一次完整 0x11，
    // 確保欄位版面（含抗性／戰鬥詞綴／負重）與登入時期一致；不可在迴圈內自行拼裝
    // 精簡版 `StatusInfo`，否則會把其餘面板欄位覆寫成 0。
    let mut self_is_observer = false;

    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>() {
        for (obs_entity, obs_transform, obs_link) in observers {
            if obs_transform.map_id != transform.map_id {
                continue;
            }
            if !is_within_aoi(
                i32::from(x),
                i32::from(y),
                obs_transform.position.x.round() as i32,
                obs_transform.position.y.round() as i32,
                DEFAULT_AOI_VIEW_RADIUS,
            ) {
                continue;
            }

            if obs_entity == player_entity {
                let _ = bridge.send_event(
                    obs_link.session_id,
                    EcsToNetEvent::SendPacket(UoPacket::DrawPlayer {
                        serial: link.player_serial,
                        body_type: effective_body,
                        hue: effective_hue,
                        status_flags: appearance.status_flags,
                        x,
                        y,
                        direction: transform.facing,
                        z,
                    }),
                );
                let _ = bridge.send_event(
                    obs_link.session_id,
                    EcsToNetEvent::SendPacket(UoPacket::UpdateStamina {
                        serial: link.player_serial,
                        max_stamina: restored_max_stam,
                        stamina: restored_stam,
                    }),
                );
                self_is_observer = true;
            }

            let _ = bridge.send_event(
                obs_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                    serial: link.player_serial,
                    max_hp: restored_max_hp,
                    hp: restored_hp,
                }),
            );
            let _ = bridge.send_event(
                obs_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::UpdateMobile {
                    serial: link.player_serial,
                    body_type: effective_body,
                    x,
                    y,
                    z,
                    direction: transform.facing,
                    hue: effective_hue,
                    status_flags: appearance.status_flags,
                    notoriety: appearance.notoriety,
                }),
            );
            let _ = bridge.send_event(
                obs_link.session_id,
                EcsToNetEvent::SendPacket(UoPacket::DrawObject {
                    serial: link.player_serial,
                    body_type: effective_body,
                    x,
                    y,
                    z,
                    direction: transform.facing,
                    hue: effective_hue,
                    status_flags: appearance.status_flags,
                    notoriety: appearance.notoriety,
                    items: Vec::new(),
                }),
            );
        }
    }

    if self_is_observer {
        // 以本次復活後數值作為輕量同步基準，並強制補發一次完整 0x11：
        // 先清除面板指紋，避免「僅生命／耐力／魔力變動」被去重而讓客戶端保留鬼魂期面板。
        if let Ok(mut entity_mut) = world.get_entity_mut(player_entity) {
            entity_mut.remove::<crate::core::network_bridge::LastSentStatusPanel>();
            entity_mut.insert(crate::core::network_bridge::LastSyncedHealth {
                hp: restored_hp,
                max_hp: restored_max_hp,
            });
            entity_mut.insert(crate::core::network_bridge::LastSyncedVitals {
                stamina: restored_stam,
                max_stamina: restored_max_stam,
                mana: restored_mana,
                max_mana: restored_max_mana,
            });
        }
        crate::core::network_bridge::send_player_status_bar_refresh(
            world,
            link.session_id,
            player_entity,
            link.player_serial,
        );
    }

    debug!(
        "🕊️ 玩家 0x{:08X} 已復活：恢復外觀 body=0x{:04X}, HP={}/{}, Stam={}/{}, Mana={}/{}",
        link.player_serial,
        effective_body,
        restored_hp,
        restored_max_hp,
        restored_stam,
        restored_max_stam,
        restored_mana,
        restored_max_mana
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 單元測試
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::components::BODY_HUMAN_MALE;
    use crate::core::ecs::events::EntityDiedEvent;
    use crate::core::ecs::systems::combat::{CombatState, Combatant};
    use crate::core::ecs::systems::death::player_death_transition_system;
    use crate::core::ecs::systems::healer::healer_proximity_system;
    use crate::core::ecs::systems::npc::{FunctionalNpcRole, spawn_functional_npc};
    use crate::core::network_bridge::{
        NetToEcsCommand, NetToEcsSender, SessionId, create_network_bridge,
        process_network_commands_in_world,
    };
    use bevy_ecs::message::Messages;
    use glam::Vec3;
    use std::net::SocketAddr;
    use tokio::sync::mpsc;

    fn setup_world() -> (World, NetToEcsSender) {
        let mut world = World::new();
        let (net_tx, bridge) = create_network_bridge(64, 64);
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());
        world.init_resource::<Messages<EntityDiedEvent>>();
        world.insert_resource(PendingHealerResurrections::default());
        world.insert_resource(PendingSpellResurrections::default());
        world.insert_resource(PendingResurrectionOffers::default());
        (world, net_tx)
    }

    fn spawn_player(
        world: &mut World,
        serial: u32,
        x: f32,
        y: f32,
        hp: u16,
    ) -> (Entity, SessionId, mpsc::Receiver<EcsToNetEvent>) {
        let (tx, rx) = mpsc::channel(64);
        let sid = SessionId(u64::from(serial));
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("valid test socket addr");
        {
            let mut bridge = world.resource_mut::<EcsNetworkBridge>();
            bridge.register_session(sid, addr, tx);
            if let Some(entry) = bridge.session_entry_mut(sid) {
                entry.in_world = true;
                entry.player_serial = Some(serial);
            }
        }

        let stats = CombatStats {
            hit_points: hp,
            max_hit_points: 100,
            stamina: if hp == 0 { 0 } else { 80 },
            max_stamina: 80,
            mana: if hp == 0 { 0 } else { 60 },
            max_mana: 60,
            ..CombatStats::default()
        };

        let entity = world
            .spawn((
                Player::new(&format!("acc_{serial:x}"), &format!("p_{serial:x}"), serial),
                Combatant,
                stats,
                CombatState::default(),
                Mobile::default(),
                Transform {
                    position: Vec3::new(x, y, 0.0),
                    map_id: 0,
                    facing: 2,
                    ..Default::default()
                },
                SessionLink {
                    session_id: sid,
                    player_serial: serial,
                    persistent_entity_id: u64::from(serial),
                },
                UoAppearance {
                    body_type: BODY_HUMAN_MALE,
                    hue: 0x03EA,
                    status_flags: 0,
                    notoriety: 0x01,
                },
            ))
            .id();

        if let Some(entry) = world
            .resource_mut::<EcsNetworkBridge>()
            .session_entry_mut(sid)
        {
            entry.ecs_entity = Some(entity);
        }
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(entity, serial);

        (entity, sid, rx)
    }

    fn kill_player(world: &mut World, player: Entity) {
        if let Some(mut stats) = world.get_mut::<CombatStats>(player) {
            stats.hit_points = 0;
            stats.stamina = 0;
            stats.mana = 0;
        }
        if let Some(mut p) = world.get_mut::<Player>(player) {
            p.hit_points = 0;
            p.stamina = 0;
            p.mana = 0;
        }
        let mut schedule = Schedule::default();
        schedule.add_systems(player_death_transition_system);
        schedule.run(world);
    }

    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut packets = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(pkt) = ev {
                packets.push(pkt);
            }
        }
        packets
    }

    #[test]
    fn test_healer_triggers_resurrect_gump_and_accept_restores_living_state() {
        let (mut world, net_tx) = setup_world();
        let (player, sid, mut rx) = spawn_player(&mut world, 0x0001_0001, 100.0, 100.0, 100);
        let (observer, _obs_sid, mut obs_rx) =
            spawn_player(&mut world, 0x0001_0002, 103.0, 100.0, 100);
        let _ = observer;

        kill_player(&mut world, player);
        assert!(world.get::<GhostState>(player).is_some());
        let _ = drain_packets(&mut rx);
        let _ = drain_packets(&mut obs_rx);

        // 生成 Healer（距離 2 tiles <= 4）
        let healer = spawn_functional_npc(
            &mut world,
            FunctionalNpcRole::Healer,
            "Lyra",
            Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
        );
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(healer, 0x0002_0001);

        // 執行 Healer 掃描與復活 Gump 分派
        healer_proximity_system(&mut world);
        resurrection_offer_dispatch_system(&mut world);

        let packets = drain_packets(&mut rx);
        assert!(
            packets.iter().any(|p| matches!(
                p,
                UoPacket::GenericGump { gump_id, .. } if *gump_id == RESURRECTION_GUMP_ID
            )),
            "鬼魂靠近 Healer 應收到復活確認 GenericGump"
        );

        // 模擬玩家透過網路送回確認復活 GumpResponse
        net_tx
            .try_send(NetToEcsCommand::PlayerGumpResponse {
                session_id: sid,
                player_serial: 0x0001_0001,
                serial: 0x0002_0001,
                gump_id: RESURRECTION_GUMP_ID,
                button_id: RESURRECT_BUTTON_ACCEPT,
                switches: Vec::new(),
                text_entries: Vec::new(),
            })
            .expect("send gump response");
        process_network_commands_in_world(&mut world);

        // 驗證鬼魂狀態解除、外觀還原、基礎三圍重置
        assert!(
            world.get::<GhostState>(player).is_none(),
            "確認復活後應移除 GhostState"
        );
        let mobile = world.get::<Mobile>(player).expect("mobile exists");
        let app = world
            .get::<UoAppearance>(player)
            .expect("appearance exists");
        assert_eq!(mobile.effective_body(app.body_type), BODY_HUMAN_MALE);
        assert_eq!(mobile.effective_hue(app.hue), 0x03EA);

        let stats = world.get::<CombatStats>(player).expect("stats exists");
        assert!(stats.hit_points > 0);
        assert_eq!(stats.stamina, stats.max_stamina);
        assert_eq!(stats.mana, stats.max_mana);

        // 驗證本人與觀察者皆收到生者外觀同步封包
        let player_pkts = drain_packets(&mut rx);
        assert!(player_pkts.iter().any(|p| matches!(
            p,
            UoPacket::DrawPlayer { body_type, .. } if *body_type == BODY_HUMAN_MALE
        )));
        let obs_pkts = drain_packets(&mut obs_rx);
        assert!(obs_pkts.iter().any(|p| matches!(
            p,
            UoPacket::UpdateMobile { body_type, .. } if *body_type == BODY_HUMAN_MALE
        )));
    }

    #[test]
    fn test_shrine_proximity_triggers_once_and_living_player_is_ignored() {
        let (mut world, _net_tx) = setup_world();
        let (ghost, _sid, mut ghost_rx) = spawn_player(&mut world, 0x0001_0011, 50.0, 50.0, 100);
        let (living, _lsid, mut living_rx) = spawn_player(&mut world, 0x0001_0012, 51.0, 50.0, 100);
        let _ = living;

        kill_player(&mut world, ghost);
        let _ = drain_packets(&mut ghost_rx);

        world.spawn((
            ShrineComponent {
                name: String::from("Compassion"),
                ..Default::default()
            },
            Transform {
                position: Vec3::new(50.0, 51.0, 0.0),
                map_id: 0,
                ..Default::default()
            },
        ));

        shrine_proximity_system(&mut world);
        // 再次執行不應重複發送
        shrine_proximity_system(&mut world);

        let ghost_pkts = drain_packets(&mut ghost_rx);
        let gump_count = ghost_pkts
            .iter()
            .filter(|p| matches!(p, UoPacket::GenericGump { gump_id, .. } if *gump_id == RESURRECTION_GUMP_ID))
            .count();
        assert_eq!(gump_count, 1, "同一鬼魂待確認期間不應重複下發復活 Gump");

        let living_pkts = drain_packets(&mut living_rx);
        assert!(
            !living_pkts
                .iter()
                .any(|p| matches!(p, UoPacket::GenericGump { gump_id, .. } if *gump_id == RESURRECTION_GUMP_ID)),
            "活體玩家靠近神殿不應收到復活 Gump"
        );
    }

    #[test]
    fn test_decline_resurrection_keeps_ghost_state() {
        let (mut world, _net_tx) = setup_world();
        let (player, _sid, mut rx) = spawn_player(&mut world, 0x0001_0021, 10.0, 10.0, 100);
        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);

        request_spell_resurrection(&mut world, None, player, None).expect("spell offer");
        let outcome = handle_resurrection_gump_response(
            &mut world,
            player,
            0x0001_0021,
            RESURRECT_BUTTON_DECLINE,
        )
        .expect("decline handled");

        assert_eq!(outcome, ResurrectionOutcome::Declined);
        assert!(
            world.get::<GhostState>(player).is_some(),
            "拒絕復活應維持鬼魂狀態"
        );
        let stats = world.get::<CombatStats>(player).expect("stats exists");
        assert_eq!(stats.hit_points, 0);
    }

    #[test]
    fn test_accept_out_of_range_keeps_ghost_state() {
        let (mut world, _net_tx) = setup_world();
        let (player, _sid, mut rx) = spawn_player(&mut world, 0x0001_0031, 100.0, 100.0, 100);
        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);

        let shrine = world
            .spawn((
                ShrineComponent {
                    sense_range: 2,
                    ..Default::default()
                },
                Transform {
                    position: Vec3::new(101.0, 100.0, 0.0),
                    map_id: 0,
                    ..Default::default()
                },
            ))
            .id();

        shrine_proximity_system(&mut world);

        // 鬼魂在點擊確認前走遠到 10 tiles 外
        if let Some(mut t) = world.get_mut::<Transform>(player) {
            t.position = Vec3::new(120.0, 100.0, 0.0);
        }

        let err = handle_resurrection_gump_response(
            &mut world,
            player,
            0x0001_0031,
            RESURRECT_BUTTON_ACCEPT,
        )
        .expect_err("out of range should fail");
        let _ = shrine;

        assert_eq!(err, ResurrectionError::OutOfRange);
        assert!(
            world.get::<GhostState>(player).is_some(),
            "距離過遠時應維持鬼魂狀態"
        );
    }

    fn install_non_young_skills(world: &mut World, player: Entity) {
        use crate::core::ecs::systems::skill::{Skill, SkillId, SkillSet};
        let mut skills = SkillSet::default();
        let mut tactics = Skill::new(SkillId::Tactics, "Tactics");
        tactics.value = 100.0;
        skills.add_skill(tactics);
        world.entity_mut(player).insert(skills);
    }

    fn install_bank_gold(world: &mut World, player: Entity, gold: u16) {
        use crate::core::ecs::components::Item;
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::item_network::{BankBox, ITEM_ID_GOLD, ItemLocation};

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
            serial: 0x6000_0100,
        });
    }

    #[test]
    fn test_resurrection_bank_gold_stackable() {
        use crate::core::ecs::components::Item;
        use crate::core::ecs::systems::inventory::Container;
        use crate::core::item_network::BankBox;

        let (mut world, _net_tx) = setup_world();
        let (player, _sid, _rx) = spawn_player(&mut world, 0x0001_0201, 100.0, 100.0, 100);
        install_bank_gold(&mut world, player, 250);

        let bank_container = world.get::<BankBox>(player).map(|bank| bank.container);
        let gold_entity = bank_container
            .and_then(|container| world.get::<Container>(container))
            .and_then(|container| container.items.first().copied());
        let is_stackable = gold_entity
            .and_then(|entity| world.get::<Item>(entity))
            .is_some_and(|item| item.stackable);
        assert!(is_stackable, "復活流程建立的銀行箱金幣應可堆疊");
    }

    #[test]
    fn test_non_young_healer_resurrection_uses_daily_free_then_bank_fee() {
        use crate::core::ecs::systems::resurrection_fee::{
            ResurrectionQuota, free_resurrection_day,
        };

        let (mut world, _net_tx) = setup_world();
        let (player, _sid, mut rx) = spawn_player(&mut world, 0x0001_0101, 100.0, 100.0, 100);
        install_non_young_skills(&mut world, player);
        install_bank_gold(&mut world, player, 250);

        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);

        // 第一次復活：使用每日免費額度，不扣銀行
        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("offer healer resurrection");
        let outcome = handle_resurrection_gump_response(
            &mut world,
            player,
            0x0001_0101,
            RESURRECT_BUTTON_ACCEPT,
        )
        .expect("first healer resurrection");
        assert_eq!(outcome, ResurrectionOutcome::Resurrected);
        assert_eq!(
            crate::core::item_network::bank_box_gold(&world, player),
            250,
            "每日免費復活不應扣除銀行金幣"
        );
        let quota = world
            .get::<ResurrectionQuota>(player)
            .expect("每日免費額度應寫入 ResurrectionQuota");
        assert_eq!(
            quota.last_free_day,
            Some(free_resurrection_day(chrono::Utc::now()))
        );

        // 第二次復活：今日額度已用，改扣銀行
        let _ = drain_packets(&mut rx);
        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);
        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("second offer");
        handle_resurrection_gump_response(&mut world, player, 0x0001_0101, RESURRECT_BUTTON_ACCEPT)
            .expect("second healer resurrection");
        assert_eq!(
            crate::core::item_network::bank_box_gold(&world, player),
            150,
            "免費額度用盡後應自銀行扣除 100 金幣"
        );
    }

    #[test]
    fn test_non_young_insufficient_bank_keeps_ghost_and_notifies_reset_time() {
        let (mut world, _net_tx) = setup_world();
        let (player, _sid, mut rx) = spawn_player(&mut world, 0x0001_0102, 100.0, 100.0, 100);
        install_non_young_skills(&mut world, player);
        install_bank_gold(&mut world, player, 40);

        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);
        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("first offer");
        handle_resurrection_gump_response(&mut world, player, 0x0001_0102, RESURRECT_BUTTON_ACCEPT)
            .expect("daily free resurrection");
        let _ = drain_packets(&mut rx);

        // 同日第二次復活且銀行不足 100
        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);
        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("second offer");
        let err = handle_resurrection_gump_response(
            &mut world,
            player,
            0x0001_0102,
            RESURRECT_BUTTON_ACCEPT,
        )
        .expect_err("insufficient bank funds should fail");

        match err {
            ResurrectionError::InsufficientBankFunds {
                fee,
                available,
                next_free_reset_secs,
            } => {
                assert_eq!(fee, 100);
                assert_eq!(available, 40);
                assert!(next_free_reset_secs > 0 && next_free_reset_secs <= 86_400);
            }
            other => panic!("預期銀行不足錯誤，實際為 {other:?}"),
        }
        assert!(
            world.get::<GhostState>(player).is_some(),
            "扣費失敗時應維持鬼魂狀態"
        );
        assert_eq!(
            crate::core::item_network::bank_box_gold(&world, player),
            40,
            "扣費失敗不得變更銀行餘額"
        );

        let packets = drain_packets(&mut rx);
        assert!(
            packets.iter().any(|p| matches!(
                p,
                UoPacket::MessageUnicode { text, .. }
                    if text.contains("銀行金幣不足") && text.contains("重置")
            )),
            "應提示銀行金幣不足與下次免費重置時間"
        );

        // 封鎖期內治療師不得再重複下發復活 Gump
        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("blocked offer should be a no-op");
        let blocked_packets = drain_packets(&mut rx);
        assert!(
            !blocked_packets.iter().any(|p| matches!(
                p,
                UoPacket::GenericGump { gump_id, .. } if *gump_id == RESURRECTION_GUMP_ID
            )),
            "銀行不足封鎖期內不應重複彈出復活視窗"
        );
    }

    #[test]
    fn test_young_player_healer_resurrection_is_free_without_consuming_quota() {
        use crate::core::ecs::systems::resurrection_fee::ResurrectionQuota;

        let (mut world, _net_tx) = setup_world();
        let (player, _sid, mut rx) = spawn_player(&mut world, 0x0001_0103, 100.0, 100.0, 100);
        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);

        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("young healer offer");
        let outcome = handle_resurrection_gump_response(
            &mut world,
            player,
            0x0001_0103,
            RESURRECT_BUTTON_ACCEPT,
        )
        .expect("young resurrection");
        assert_eq!(outcome, ResurrectionOutcome::Resurrected);
        assert!(
            world.get::<ResurrectionQuota>(player).is_none(),
            "新手期復活不應消耗每日免費額度"
        );
    }

    #[test]
    fn test_resurrection_gump_contains_non_empty_text_and_button_ids() {
        let (mut world, _net_tx) = setup_world();
        let (player, _sid, mut rx) = spawn_player(&mut world, 0x0001_0201, 100.0, 100.0, 100);
        kill_player(&mut world, player);
        let _ = drain_packets(&mut rx);

        offer_resurrection_to_target(
            &mut world,
            player,
            None,
            ResurrectionSource::Healer,
            None,
            None,
            ResurrectionRestoreRatios::default(),
        )
        .expect("healer offer");

        let gump = drain_packets(&mut rx)
            .into_iter()
            .find_map(|pkt| match pkt {
                UoPacket::GenericGump {
                    gump_id,
                    layout,
                    text_lines,
                    ..
                } if gump_id == RESURRECTION_GUMP_ID => Some((layout, text_lines)),
                _ => None,
            })
            .expect("應下發復活確認 Gump");

        let (layout, text_lines) = gump;
        assert_eq!(text_lines.len(), 3, "應有內文、CONTINUE、CANCEL 三段文字");
        assert!(
            !text_lines[0].trim().is_empty(),
            "復活確認 Gump 內文不可為空"
        );
        assert!(
            text_lines[0].contains("resurrect"),
            "內文應包含復活詢問說明"
        );
        assert!(
            text_lines[0].starts_with("<basefont color=#FFFFFF>"),
            "內文應以亮色（白色）basefont 標籤開頭，確保深色背景可讀"
        );
        assert_eq!(text_lines[1], "CONTINUE");
        assert_eq!(text_lines[2], "CANCEL");

        // 版面需使用 htmlgump 指向索引 0，並以正確的 `text` 4 參數格式標示按鈕文字。
        assert!(layout.contains("{ htmlgump 30 24 260 90 0 0 0 }"));
        // 按鈕文字 Hue 應為亮色 0x0481（十進位 1145），不可為黑色 0。
        assert_eq!(RESURRECTION_GUMP_TEXT_HUE, 0x0481);
        assert!(layout.contains("{ text 80 127 1145 1 }"));
        assert!(layout.contains("{ text 210 127 1145 2 }"));
        assert!(!layout.contains("{ text 80 127 0 1 }"));
        assert!(!layout.contains("{ text 210 127 0 2 }"));
        // 接受按鈕 ID = 1、取消按鈕 ID = 0。
        assert!(layout.contains("{ button 45 125 4005 4007 1 0 1 }"));
        assert!(layout.contains("{ button 175 125 4017 4019 1 0 0 }"));
    }
}
