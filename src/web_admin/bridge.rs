//! Web 管理後台跨執行緒橋接協議
//!
//! HTTP 層與 Bevy ECS 世界之間僅透過有界通道交換 [`AdminCommand`] 與
//! `oneshot` 回應，任何一層皆不得直接持有或鎖定 `World`。
//!
//! 本模組定義協議列舉、錯誤型別與有界傳送端 [`AdminBridge`]；超大請求
//! 一律以 `try_send` 立即回報背壓，並以可配置超時等待 ECS 回應。

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::core::ecs::systems::ai_tiered::{AiTierMode, NpcAiConfig};
use crate::core::ecs::systems::spawner::SpawnerDensityConfig;
use crate::infra::game_config::GameRuntimeConfig;
use crate::persistence::{HelpPageDraft, HelpPageRecord, HelpPageStatus};
use crate::web_admin::metrics::{RuntimeStats, TickLatencySnapshot};

/// 管理指令的統一回應型別
pub type AdminResult<T> = Result<T, AdminBridgeError>;

/// 橋接通道錯誤
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AdminBridgeError {
    /// 有界通道已滿（背壓），ECS 消費速度不足
    #[error("管理指令通道已滿（容量 {capacity}）")]
    ChannelFull {
        /// 通道容量上限
        capacity: usize,
    },

    /// 通道已關閉（ECS Tick 迴圈已結束或 Bridge 已卸載）
    #[error("管理指令通道已關閉")]
    ChannelClosed,

    /// 等待 ECS 回應超時，避免 HTTP 請求無限掛起
    #[error("等候 ECS 回應超時（{timeout_ms} 毫秒）")]
    ResponseTimeout {
        /// 超時門檻（毫秒）
        timeout_ms: u64,
    },

    /// ECS 端未回傳結果即丟棄 `oneshot::Sender`
    #[error("ECS 已丟棄回應端，未回傳結果")]
    ResponseDropped,

    /// 指令處理過程發生錯誤
    #[error("{message}")]
    HandlerFailed {
        /// 人類可讀錯誤訊息
        message: String,
    },
}

impl AdminBridgeError {
    /// 通道已滿
    pub fn channel_full(capacity: usize) -> Self {
        Self::ChannelFull { capacity }
    }

    /// 等待回應超時
    pub fn response_timeout(timeout_ms: u64) -> Self {
        Self::ResponseTimeout { timeout_ms }
    }

    /// 指令處理失敗
    pub fn handler_failed(message: impl Into<String>) -> Self {
        Self::HandlerFailed {
            message: message.into(),
        }
    }

    /// 是否屬於可重試的暫時性錯誤（背壓或超時）
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::ChannelFull { .. } | Self::ResponseTimeout { .. }
        )
    }
}

/// `Ping` 指令回應：ECS 存活確認
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Pong {
    /// ECS 端單調時鐘毫秒數
    pub server_time_ms: u64,
}

impl Pong {
    /// 以指定時間戳建立回應
    pub fn new(server_time_ms: u64) -> Self {
        Self { server_time_ms }
    }
}

/// `GetWorldStats` 指令回應：世界狀態快照
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct WorldStats {
    /// 目前在線玩家數
    pub connected_players: usize,
    /// 世界中 Mobile 實體總數
    pub mobile_count: usize,
    /// 世界中 Item 實體總數
    pub item_count: usize,
    /// ECS 累計 Tick 次數
    pub tick_count: u64,
}

/// 智能 NPC 清單快照（供 Web 管理後台查詢與除錯）
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AiNpcSnapshot {
    /// 網絡序列號（無 `NetworkSerial` 時為 `0`）
    pub serial: u32,
    /// ECS 實體位元識別碼（供無序列號實體定位）
    pub entity_id: u64,
    /// 生物顯示名稱
    pub name: String,
    /// 所屬 AI 範本 ID
    pub template_id: String,
    /// 當前決策模式
    pub mode: AiTierMode,
    /// 所在地圖 ID
    pub map_id: u8,
    /// 所在 X 座標
    pub x: f32,
    /// 所在 Y 座標
    pub y: f32,
    /// 所在 Z 座標
    pub z: f32,
    /// 最近目標的網絡序列號
    pub recent_target: Option<u32>,
    /// 最近目標最後已知位置 `(x, y)`
    pub recent_target_position: Option<(f32, f32)>,
    /// LightGBM 意圖分數（非 LLM 模式為 0）
    pub lightgbm_intent_score: f32,
    /// 決策來源（人類可讀）
    pub decision_source: String,
    /// 當前決策行為（人類可讀）
    pub behavior: String,
    /// LLM 決策摘要
    pub decision_summary: String,
    /// 最近一次推論耗時（毫秒）
    pub inference_ms: f32,
    /// 最近決策時間（Unix 毫秒）
    pub last_decision_at_ms: u64,
}

/// NPC AI 熱更新目標
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum AiNpcUpdateTarget {
    /// 依網絡序列號定位單體
    Entity {
        /// 網絡序列號
        serial: u32,
    },
    /// 依 ECS 實體位元定位單體（適用無 `NetworkSerial` 的實體）
    EntityId {
        /// ECS 實體位元識別碼
        entity_id: u64,
    },
    /// 依範本 ID 批次熱更新整類 NPC
    Template {
        /// AI 範本 ID
        template_id: String,
    },
}

/// NPC AI 熱更新結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiNpcUpdateOutcome {
    /// 符合條件的 NPC 數
    pub matched: usize,
    /// 實際完成熱更新的 NPC 數
    pub updated: usize,
    /// 套用的決策模式
    pub mode: AiTierMode,
}

/// 踢除指定帳號在線會話的結果
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct KickAccountOutcome {
    /// 目標帳號 ID（使用者名稱）
    pub account: String,
    /// 實際送出斷線指令的會話數
    pub kicked_sessions: usize,
}

/// 踢除指定角色在線會話的結果
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct KickPlayerOutcome {
    /// 目標角色持久化實體 ID
    pub character_id: u64,
    /// 實際送出斷線指令的會話數
    pub kicked_sessions: usize,
}

/// 線上角色快照（供帳號／角色清單判定「在線」狀態）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OnlineCharacterSnapshot {
    /// 角色持久化實體 ID
    pub character_id: u64,
    /// 角色網絡序列號（部分舊資料以序列號作為持久化鍵）
    pub owner_serial: u32,
    /// 所屬帳號名稱
    pub account_name: Option<String>,
    /// 角色名稱
    pub character_name: Option<String>,
}

/// 救援傳送的目標座標（`map_id` 對應 `MapFacet::from_index`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RescueTarget {
    /// 目標 X 座標
    pub x: u16,
    /// 目標 Y 座標
    pub y: u16,
    /// 目標 Z 高度
    pub z: i8,
    /// 目標地圖 ID（`0` = Felucca／Britain 所屬標準地圖）
    pub map_id: u8,
}

impl RescueTarget {
    /// 預設安全座標 Britain `(1438, 1695, 0, map 0)`
    pub const BRITAIN: Self = Self {
        x: 1438,
        y: 1695,
        z: 0,
        map_id: 0,
    };
}

impl Default for RescueTarget {
    fn default() -> Self {
        Self::BRITAIN
    }
}

/// 救援傳送結果
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RescuePlayerOutcome {
    /// 目標角色持久化實體 ID
    pub character_id: u64,
    /// 實際送達的地圖 ID
    pub map_id: u8,
    /// 實際送達的 X 座標
    pub x: u16,
    /// 實際送達的 Y 座標
    pub y: u16,
    /// 實際送達的 Z 高度
    pub z: i8,
}

/// 全服系統訊息廣播結果
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct BroadcastMessageOutcome {
    /// 實際送達的 `InGame` 會話數
    pub delivered_count: usize,
}

/// 強制拆除房屋結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DemolishHouseOutcome {
    /// 房屋持久化 ID
    pub house_id: u64,
    /// 實際移除的 ECS 實體數（含主體與附屬組件）
    pub removed_entities: usize,
    /// 實際回收的物件根數（儲物箱／鎖定物件）
    pub recovered_items: usize,
    /// 回收物件中包含的容器數
    pub recovered_containers: usize,
    /// 回收目標是否為屋主銀行箱（`false` 代表安全回收箱）
    pub refunded_to_bank: bool,
    /// 回收目標容器序列號（`0` 代表未建立回收容器）
    pub target_container_serial: u32,
}

/// 刷怪點類別（對應世界配置中的 NPC、怪物與動物）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnerCategory {
    /// NPC
    Npc,
    /// 怪物
    Monster,
    /// 動物
    Animal,
}

/// 刷怪點各類別數量統計
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnerCategoryCounts {
    /// 總數
    pub total: usize,
    /// NPC 刷怪點數
    pub npc: usize,
    /// 怪物刷怪點數
    pub monster: usize,
    /// 動物刷怪點數
    pub animal: usize,
}

impl SpawnerCategoryCounts {
    /// 依類別累加一筆刷怪點數量
    pub fn record(&mut self, category: SpawnerCategory) {
        self.total += 1;
        match category {
            SpawnerCategory::Npc => self.npc += 1,
            SpawnerCategory::Monster => self.monster += 1,
            SpawnerCategory::Animal => self.animal += 1,
        }
    }
}

/// 單一區域（城鎮／地下城／野外）刷怪點統計摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnerRegionSummary {
    /// 區域識別碼（未歸屬任何區域時為 `"__wilderness__"`）
    pub region_id: String,
    /// 區域顯示名稱
    pub region_name: String,
    /// 區域分類型別（如 `guard_zone`／`dungeon`／`wilderness`）
    pub region_kind: Option<String>,
    /// 該區域下各類別刷怪點統計
    pub counts: SpawnerCategoryCounts,
}

/// 單一位面（Facet）刷怪點統計摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnerFacetSummary {
    /// 地圖 ID（`0..=5`）
    pub map_id: u8,
    /// 位面名稱（如 `Felucca`、`Trammel`）
    pub facet_name: String,
    /// 該位面下各類別刷怪點統計
    pub counts: SpawnerCategoryCounts,
    /// 該位面下的城鎮／地下城／區域統計清單
    pub regions: Vec<SpawnerRegionSummary>,
}

/// 全服「位面 → 區域 → 類別」輕量刷怪點統計摘要
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SpawnerHierarchySummary {
    /// 全服各類別總數
    pub counts: SpawnerCategoryCounts,
    /// 各位面統計清單
    pub facets: Vec<SpawnerFacetSummary>,
}

/// 刷怪點清單查詢篩選與分頁條件
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnerListFilter {
    /// 地圖 ID 篩選
    pub map_id: Option<u8>,
    /// 區域識別碼篩選
    pub region_id: Option<String>,
    /// 類別篩選（`None` 表示全部）
    pub category: Option<SpawnerCategory>,
    /// 關鍵字篩選（小寫化後比對 `spawn_id`、`region_name` 或條目名稱）
    pub keyword: Option<String>,
    /// 1-based 頁碼
    pub page: usize,
    /// 每頁筆數
    pub page_size: usize,
}

impl Default for SpawnerListFilter {
    fn default() -> Self {
        Self {
            map_id: None,
            region_id: None,
            category: None,
            keyword: None,
            page: 1,
            page_size: 50,
        }
    }
}

/// 刷怪點分頁查詢結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnerListPage {
    /// 符合條件的刷怪點總數
    pub total: usize,
    /// 目前頁碼（1-based）
    pub page: usize,
    /// 每頁筆數
    pub page_size: usize,
    /// 總頁數
    pub total_pages: usize,
    /// 本頁刷怪點快照清單
    pub spawners: Vec<SpawnerSnapshot>,
}

/// 單一刷怪點執行期快照（供世界運維頁「刷怪點管理」）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpawnerSnapshot {
    /// 刷怪點唯一識別碼
    pub spawn_id: String,
    /// 刷怪點類別（`npc` / `monster` / `animal`）
    pub category: SpawnerCategory,
    /// 所在地圖 ID
    pub map_id: u8,
    /// 所屬區域識別碼
    pub region_id: String,
    /// 所屬區域顯示名稱
    pub region_name: String,
    /// 刷怪中心 X 座標
    pub x: i32,
    /// 刷怪中心 Y 座標
    pub y: i32,
    /// 刷怪中心 Z 高度
    pub z: i32,
    /// 同時存活上限
    pub max_count: usize,
    /// 目前存活數
    pub live_count: usize,
    /// 尚待補齊／冷卻中的缺額
    pub pending_respawn: usize,
    /// 下次重生剩餘毫秒數（無空槽位時為 `None`）
    pub next_respawn_ms: Option<u64>,
    /// 最短重生延遲（秒）
    pub min_delay_s: u64,
    /// 最長重生延遲（秒）
    pub max_delay_s: u64,
    /// 生成條目名稱（供辨識刷怪點類型）
    pub entry_names: Vec<String>,
}

/// 一鍵重生刷怪點結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForceRespawnOutcome {
    /// 刷怪點唯一識別碼
    pub spawn_id: String,
    /// 本次被排程立即重生的空槽位數量
    pub scheduled: usize,
    /// 執行後存活數
    pub live_count: usize,
    /// 同時存活上限
    pub max_count: usize,
}

/// 多層級刷怪數量上限熱套用結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnerDensityApplyOutcome {
    /// 實際生效並正規化後的設定內容
    pub config: SpawnerDensityConfig,
    /// 若啟用即時清理超量實體，回報本次安全移除的場上刷怪實體數量
    pub pruned_entities: usize,
}

/// 物品歸屬鏈節點（持有者或容器）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemTraceNode {
    /// 節點類別（`player`／`container`／`house` 等）
    pub kind: String,
    /// 節點網絡序列號（無序列號時為 `None`）
    pub serial: Option<u32>,
    /// 節點名稱（角色名或物件名）
    pub name: Option<String>,
}

/// 物品 Serial 全服追蹤結果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ItemTraceSnapshot {
    /// 查詢的網絡序列號
    pub serial: u32,
    /// 是否於執行期世界中找到該物品
    pub found: bool,
    /// 圖形 ID
    pub item_id: u16,
    /// 物件名稱
    pub name: String,
    /// 堆疊數量
    pub amount: u16,
    /// 顏色 Hue
    pub hue: u16,
    /// 物件價值
    pub value: u32,
    /// 所在位置類別（`ground`／`backpack`／`bank`／`house_secure` 等）
    pub location_kind: String,
    /// 所在地圖 ID（無座標時為 `None`）
    pub map_id: Option<u8>,
    /// X 座標
    pub x: Option<i32>,
    /// Y 座標
    pub y: Option<i32>,
    /// Z 高度
    pub z: Option<i32>,
    /// 持有者網絡序列號
    pub owner_serial: Option<u32>,
    /// 持有者角色名稱
    pub owner_name: Option<String>,
    /// 持有者是否在線
    pub owner_online: Option<bool>,
    /// 所屬容器序列號
    pub container_serial: Option<u32>,
    /// 所屬容器名稱
    pub container_name: Option<String>,
    /// 持有者／容器歸屬鏈（由內而外）
    pub chain: Vec<ItemTraceNode>,
}

impl ItemTraceSnapshot {
    /// 建立「查無此物品」的回應
    pub fn not_found(serial: u32) -> Self {
        Self {
            serial,
            found: false,
            item_id: 0,
            name: String::new(),
            amount: 0,
            hue: 0,
            value: 0,
            location_kind: "unknown".to_string(),
            map_id: None,
            x: None,
            y: None,
            z: None,
            owner_serial: None,
            owner_name: None,
            owner_online: None,
            container_serial: None,
            container_name: None,
            chain: Vec::new(),
        }
    }
}

/// 金幣分布單一位置桶
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EconomyGoldBucket {
    /// 位置類別（`ground`／`backpack`／`bank` 等）
    pub location: String,
    /// 該位置流通金幣總額
    pub total_gold: u64,
    /// 金幣堆疊數
    pub stack_count: usize,
}

/// 高價值物資單筆摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EconomyHighValueItem {
    /// 物件網絡序列號（無序列號時為 `0`）
    pub serial: u32,
    /// 物件名稱
    pub name: String,
    /// 圖形 ID
    pub item_id: u16,
    /// 堆疊數量
    pub amount: u16,
    /// 單件價值
    pub value: u32,
    /// 總價值（`value × amount`）
    pub total_value: u64,
    /// 所在位置類別
    pub location: String,
}

/// 全服經濟總量快照
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EconomySummarySnapshot {
    /// 快照產生時間（Unix 毫秒）
    pub snapshot_at_ms: u64,
    /// 全服流通總額（金幣小計 + 支票小計）
    pub total_gold: u64,
    /// 金幣小計（金幣堆疊數量合計）
    pub gold_total: u64,
    /// 支票小計（支票面額合計，含離線背包／銀行；本版尚無支票物品時為 `0`）
    pub cheque_total: u64,
    /// 金幣堆疊數
    pub gold_stack_count: usize,
    /// 金幣位置分布
    pub gold_by_location: Vec<EconomyGoldBucket>,
    /// 世界物品總數
    pub total_items: usize,
    /// 高價值物資門檻（單件價值）
    pub high_value_threshold: u32,
    /// 高價值物資件數
    pub high_value_item_count: usize,
    /// 高價值物資總價值
    pub high_value_total_value: u64,
    /// 高價值物資明細（依總價值排序，最多 20 筆）
    pub high_value_items: Vec<EconomyHighValueItem>,
    /// 線上角色序列號（供 HTTP 層排除離線聚合重複計算，不對外序列化）
    #[serde(skip)]
    pub online_character_serials: Vec<u32>,
}

/// HTTP 層送往 ECS Tick 迴圈的管理指令
///
/// 每個變體皆攜帶 `oneshot::Sender`，由 ECS 端處理完畢後回填結果；
/// 所有變體均滿足 `Send + 'static`，可安全跨執行緒移動。
pub enum AdminCommand {
    /// 存活探測
    Ping {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<Pong>>,
    },

    /// 取得世界統計快照
    GetWorldStats {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<WorldStats>>,
    },

    /// 取得執行期統計快照（在線人數、世界實體總數與 Tick 耗時）
    GetRuntimeStats {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<RuntimeStats>>,
    },

    /// 列出所有智能 NPC（含模式、座標、目標、推論分數與決策摘要）
    ListAiNpcs {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<Vec<AiNpcSnapshot>>>,
    },

    /// 熱切換單體或整類範本 NPC 的三階 AI 設定
    UpdateNpcAi {
        /// 更新目標（單體序列號／實體位元或範本 ID）
        target: AiNpcUpdateTarget,
        /// 已驗證的候選配置；ECS 端會再次驗證後才套用
        config: NpcAiConfig,
        /// 回應通道（回傳符合與實際更新數量）
        respond: oneshot::Sender<AdminResult<AiNpcUpdateOutcome>>,
    },

    /// 熱套用遊戲全局參數至 ECS `Resource`
    UpdateGameConfig {
        /// 已驗證的候選參數；ECS 端會再次驗證後才套用
        config: GameRuntimeConfig,
        /// 回應通道（回傳實際套用的參數）
        respond: oneshot::Sender<AdminResult<GameRuntimeConfig>>,
    },

    /// 熱套用多層級刷怪數量上限設定至 ECS `Resource`（可選立即清理場上超量刷怪實體）
    UpdateSpawnerDensityConfig {
        /// 已驗證的候選多層級上限設定；ECS 端會再次驗證並正規化後套用
        config: SpawnerDensityConfig,
        /// 是否於套用後立即清理場上已超出新上限的既有刷怪實體
        prune_excess: bool,
        /// 回應通道（回傳實際套用設定與清理數量）
        respond: oneshot::Sender<AdminResult<SpawnerDensityApplyOutcome>>,
    },

    /// 觸發 ECS 增量世界存檔（僅派發實體快照，不等待 SQLite 落盤）
    RequestSaveWorld {
        /// 回應通道（快照派發完成即回傳）
        respond: oneshot::Sender<AdminResult<()>>,
    },

    /// 取得目前已在世界中的線上角色清單（供帳號角色排序與清空前置檢查）
    ListOnlineCharacters {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<Vec<OnlineCharacterSnapshot>>>,
    },

    /// 踢除指定帳號目前在線的所有會話（例如封號後強制下線）
    KickAccount {
        /// 目標帳號 ID（使用者名稱）
        account: String,
        /// 斷線原因（回報給客戶端）
        reason: String,
        /// 回應通道（回傳實際踢除的會話數）
        respond: oneshot::Sender<AdminResult<KickAccountOutcome>>,
    },

    /// 踢除指定角色目前在線的會話（先發系統訊息再關閉連線）
    KickPlayer {
        /// 目標角色持久化實體 ID
        character_id: u64,
        /// 斷線原因（同時作為系統訊息內容）
        reason: String,
        /// 回應通道（回傳實際踢除的會話數）
        respond: oneshot::Sender<AdminResult<KickPlayerOutcome>>,
    },

    /// 將指定在線角色救援傳送至安全座標並同步推送移動封包
    RescuePlayer {
        /// 目標角色持久化實體 ID
        character_id: u64,
        /// 目標座標（預設 Britain 安全點）
        target_pos: RescueTarget,
        /// 回應通道（回傳實際送達座標）
        respond: oneshot::Sender<AdminResult<RescuePlayerOutcome>>,
    },

    /// 向所有 `InGame` 會話廣播系統文字封包
    BroadcastMessage {
        /// 系統訊息內容
        message: String,
        /// 訊息色相（Hue）
        hue: u16,
        /// 回應通道（回傳實際送達的會話數）
        respond: oneshot::Sender<AdminResult<BroadcastMessageOutcome>>,
    },

    /// 強制拆除指定房屋並回收屋內儲物箱／鎖定物件
    DemolishHouse {
        /// 房屋持久化 ID
        house_id: u64,
        /// 是否將回收物件送入屋主銀行箱（`false` 時改放安全回收箱）
        refund_to_bank: bool,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<DemolishHouseOutcome>>,
    },

    /// 取得全服「位面 → 區域 → 類別」輕量刷怪點統計摘要
    GetSpawnerSummary {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<SpawnerHierarchySummary>>,
    },

    /// 依篩選與分頁條件列出刷怪點的執行期快照
    ListSpawners {
        /// 篩選與分頁條件
        filter: SpawnerListFilter,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<SpawnerListPage>>,
    },

    /// 強制重置並立即補點指定刷怪點
    ForceRespawnSpawner {
        /// 刷怪點唯一識別碼
        spawn_id: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<ForceRespawnOutcome>>,
    },

    /// 依網絡序列號追蹤單一物品的所在位置與歸屬鏈
    TraceItem {
        /// 物品網絡序列號
        serial: u32,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<ItemTraceSnapshot>>,
    },

    /// 取得全服經濟總量快照
    GetEconomySummary {
        /// 回應通道
        respond: oneshot::Sender<AdminResult<EconomySummarySnapshot>>,
    },

    /// `GM-24`：於指定座標生成物品或 NPC（與 `[add` 共用 `WorldService`）
    GmSpawnEntity {
        /// 範本名稱、ItemID 或 BodyID
        template: String,
        /// 物品堆疊數量（`None` 時採用範本預設值）
        amount: Option<u16>,
        /// 目標位面
        map_id: u8,
        /// 目標 X 座標
        x: u16,
        /// 目標 Y 座標
        y: u16,
        /// 目標 Z 高度
        z: i8,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<GmActionOutcome>>,
    },

    /// `GM-24`：將指定網絡序列號實體傳送至目標座標
    GmTeleportEntity {
        /// 目標實體網絡序列號
        serial: u32,
        /// 目標位面
        map_id: u8,
        /// 目標 X 座標
        x: i32,
        /// 目標 Y 座標
        y: i32,
        /// 目標 Z 高度
        z: i32,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<GmActionOutcome>>,
    },

    /// `GM-24`：修改指定網絡序列號實體的屬性
    GmSetAttribute {
        /// 目標實體網絡序列號
        serial: u32,
        /// 屬性名稱（與 `[set` 相同）
        attribute: String,
        /// 屬性數值或 AI 模式
        value: String,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<GmActionOutcome>>,
    },

    /// `GM-24`：於指定座標佈設刷怪點（與 `[spawner` 共用 `WorldService`）
    PlaceSpawner {
        /// 怪物範本名稱
        template: String,
        /// 同時存活上限
        count: u16,
        /// 重生間隔秒數
        respawn_secs: u64,
        /// 目標位面
        map_id: u8,
        /// 中心 X 座標
        x: u16,
        /// 中心 Y 座標
        y: u16,
        /// 中心 Z 高度
        z: i8,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<GmActionOutcome>>,
    },

    /// `GM-24`：匯出範圍內鎖定建築為藍圖（與 `[export` 共用 `WorldService`）
    ExportBlueprint {
        /// 藍圖／區域名稱
        name: String,
        /// 收集半徑
        radius: u16,
        /// 原點位面
        map_id: u8,
        /// 原點 X 座標
        x: u16,
        /// 原點 Y 座標
        y: u16,
        /// 原點 Z 高度
        z: i8,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<GmActionOutcome>>,
    },

    /// `GM-24`：還原藍圖至指定原點（與 `[import` 共用 `WorldService`）
    ImportBlueprint {
        /// 藍圖名稱
        name: String,
        /// 原點位面
        map_id: u8,
        /// 原點 X 座標
        x: u16,
        /// 原點 Y 座標
        y: u16,
        /// 原點 Z 高度
        z: i8,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<GmActionOutcome>>,
    },

    /// `HP-12`：讀取求助單快照（`status` 為 `None` 時僅列未結案）
    ListHelpPages {
        /// 已正規化的狀態篩選（`all`／`open`／`claimed`／`closed`）
        status: Option<String>,
        /// 回應通道
        respond: oneshot::Sender<AdminResult<Vec<HelpPageRecord>>>,
    },

    /// `HP-12`：建立求助單（僅確認已投遞有界工作佇列）
    CreateHelpPage {
        /// 求助單內容
        draft: HelpPageDraft,
        /// 回應通道（成功投遞佇列即回傳 `true`）
        respond: oneshot::Sender<AdminResult<bool>>,
    },

    /// `HP-12`：更新求助單狀態並寫入 GM 稽核
    UpdateHelpPageStatus {
        /// 求助單單號
        id: i64,
        /// 目標狀態（僅 `claimed`／`closed`）
        status: HelpPageStatus,
        /// 認領 GM 名稱（`claimed` 時使用）
        assigned_to: Option<String>,
        /// 操作者名稱（稽核用）
        operator: String,
        /// 回應通道（成功投遞佇列即回傳 `true`）
        respond: oneshot::Sender<AdminResult<bool>>,
    },
}

/// 世界動作執行結果（生成／傳送／屬性修改／刷怪點／藍圖共用）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GmActionOutcome {
    /// 執行的指令名稱（例如 `add`／`spawner`）
    pub command: String,
    /// 目標實體網絡序列號（無特定目標時為 `None`）
    pub serial: Option<u32>,
    /// 人類可讀結果摘要
    pub detail: String,
}

impl GmActionOutcome {
    /// 建立動作結果
    pub fn new(command: impl Into<String>, serial: Option<u32>, detail: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            serial,
            detail: detail.into(),
        }
    }
}

impl AdminCommand {
    /// 建立 `Ping` 指令與對應回應接收端
    pub fn ping() -> (Self, oneshot::Receiver<AdminResult<Pong>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::Ping { respond }, receiver)
    }

    /// 建立 `GetWorldStats` 指令與對應回應接收端
    pub fn get_world_stats() -> (Self, oneshot::Receiver<AdminResult<WorldStats>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::GetWorldStats { respond }, receiver)
    }

    /// 建立 `GetRuntimeStats` 指令與對應回應接收端
    pub fn get_runtime_stats() -> (Self, oneshot::Receiver<AdminResult<RuntimeStats>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::GetRuntimeStats { respond }, receiver)
    }

    /// 建立 `ListAiNpcs` 指令與對應回應接收端
    pub fn list_ai_npcs() -> (Self, oneshot::Receiver<AdminResult<Vec<AiNpcSnapshot>>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::ListAiNpcs { respond }, receiver)
    }

    /// 建立 `UpdateNpcAi` 指令與對應回應接收端
    pub fn update_npc_ai(
        target: AiNpcUpdateTarget,
        config: NpcAiConfig,
    ) -> (Self, oneshot::Receiver<AdminResult<AiNpcUpdateOutcome>>) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::UpdateNpcAi {
                target,
                config,
                respond,
            },
            receiver,
        )
    }

    /// 建立 `UpdateGameConfig` 指令與對應回應接收端
    pub fn update_game_config(
        config: GameRuntimeConfig,
    ) -> (Self, oneshot::Receiver<AdminResult<GameRuntimeConfig>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::UpdateGameConfig { config, respond }, receiver)
    }

    /// 建立 `ListOnlineCharacters` 指令與對應回應接收端
    pub fn list_online_characters() -> (
        Self,
        oneshot::Receiver<AdminResult<Vec<OnlineCharacterSnapshot>>>,
    ) {
        let (respond, receiver) = oneshot::channel();
        (Self::ListOnlineCharacters { respond }, receiver)
    }

    /// 建立 `ListHelpPages` 指令與對應回應接收端
    pub fn list_help_pages(
        status: Option<String>,
    ) -> (Self, oneshot::Receiver<AdminResult<Vec<HelpPageRecord>>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::ListHelpPages { status, respond }, receiver)
    }

    /// 建立 `CreateHelpPage` 指令與對應回應接收端
    pub fn create_help_page(draft: HelpPageDraft) -> (Self, oneshot::Receiver<AdminResult<bool>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::CreateHelpPage { draft, respond }, receiver)
    }

    /// 建立 `UpdateHelpPageStatus` 指令與對應回應接收端
    pub fn update_help_page_status(
        id: i64,
        status: HelpPageStatus,
        assigned_to: Option<String>,
        operator: impl Into<String>,
    ) -> (Self, oneshot::Receiver<AdminResult<bool>>) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::UpdateHelpPageStatus {
                id,
                status,
                assigned_to,
                operator: operator.into(),
                respond,
            },
            receiver,
        )
    }

    /// 建立 `KickPlayer` 指令與對應回應接收端
    pub fn kick_player(
        character_id: u64,
        reason: impl Into<String>,
    ) -> (Self, oneshot::Receiver<AdminResult<KickPlayerOutcome>>) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::KickPlayer {
                character_id,
                reason: reason.into(),
                respond,
            },
            receiver,
        )
    }

    /// 建立 `RescuePlayer` 指令與對應回應接收端
    ///
    /// `target_pos` 為 `None` 時採用 [`RescueTarget::BRITAIN`] 安全點。
    pub fn rescue_player(
        character_id: u64,
        target_pos: Option<RescueTarget>,
    ) -> (Self, oneshot::Receiver<AdminResult<RescuePlayerOutcome>>) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::RescuePlayer {
                character_id,
                target_pos: target_pos.unwrap_or_default(),
                respond,
            },
            receiver,
        )
    }

    /// 建立 `BroadcastMessage` 指令與對應回應接收端
    pub fn broadcast_message(
        message: impl Into<String>,
        hue: u16,
    ) -> (
        Self,
        oneshot::Receiver<AdminResult<BroadcastMessageOutcome>>,
    ) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::BroadcastMessage {
                message: message.into(),
                hue,
                respond,
            },
            receiver,
        )
    }

    /// 建立 `DemolishHouse` 指令與對應回應接收端
    pub fn demolish_house(
        house_id: u64,
        refund_to_bank: bool,
    ) -> (Self, oneshot::Receiver<AdminResult<DemolishHouseOutcome>>) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::DemolishHouse {
                house_id,
                refund_to_bank,
                respond,
            },
            receiver,
        )
    }

    /// 建立 `GetSpawnerSummary` 指令與對應回應接收端
    pub fn get_spawner_summary() -> (
        Self,
        oneshot::Receiver<AdminResult<SpawnerHierarchySummary>>,
    ) {
        let (respond, receiver) = oneshot::channel();
        (Self::GetSpawnerSummary { respond }, receiver)
    }

    /// 建立 `ListSpawners` 指令與對應回應接收端
    pub fn list_spawners(
        filter: SpawnerListFilter,
    ) -> (Self, oneshot::Receiver<AdminResult<SpawnerListPage>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::ListSpawners { filter, respond }, receiver)
    }

    /// 建立 `ForceRespawnSpawner` 指令與對應回應接收端
    pub fn force_respawn_spawner(
        spawn_id: impl Into<String>,
    ) -> (Self, oneshot::Receiver<AdminResult<ForceRespawnOutcome>>) {
        let (respond, receiver) = oneshot::channel();
        (
            Self::ForceRespawnSpawner {
                spawn_id: spawn_id.into(),
                respond,
            },
            receiver,
        )
    }

    /// 建立 `TraceItem` 指令與對應回應接收端
    pub fn trace_item(serial: u32) -> (Self, oneshot::Receiver<AdminResult<ItemTraceSnapshot>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::TraceItem { serial, respond }, receiver)
    }

    /// 建立 `GetEconomySummary` 指令與對應回應接收端
    pub fn get_economy_summary() -> (Self, oneshot::Receiver<AdminResult<EconomySummarySnapshot>>) {
        let (respond, receiver) = oneshot::channel();
        (Self::GetEconomySummary { respond }, receiver)
    }

    /// 指令名稱（供日誌與稽核使用）
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ping { .. } => "ping",
            Self::GetWorldStats { .. } => "get_world_stats",
            Self::GetRuntimeStats { .. } => "get_runtime_stats",
            Self::ListAiNpcs { .. } => "list_ai_npcs",
            Self::UpdateNpcAi { .. } => "update_npc_ai",
            Self::UpdateGameConfig { .. } => "update_game_config",
            Self::UpdateSpawnerDensityConfig { .. } => "update_spawner_density_config",
            Self::RequestSaveWorld { .. } => "request_save_world",
            Self::ListOnlineCharacters { .. } => "list_online_characters",
            Self::KickAccount { .. } => "kick_account",
            Self::KickPlayer { .. } => "kick_player",
            Self::RescuePlayer { .. } => "rescue_player",
            Self::BroadcastMessage { .. } => "broadcast_message",
            Self::DemolishHouse { .. } => "demolish_house",
            Self::GetSpawnerSummary { .. } => "get_spawner_summary",
            Self::ListSpawners { .. } => "list_spawners",
            Self::ForceRespawnSpawner { .. } => "force_respawn_spawner",
            Self::TraceItem { .. } => "trace_item",
            Self::GetEconomySummary { .. } => "get_economy_summary",
            Self::GmSpawnEntity { .. } => "gm_spawn_entity",
            Self::GmTeleportEntity { .. } => "gm_teleport_entity",
            Self::GmSetAttribute { .. } => "gm_set_attribute",
            Self::PlaceSpawner { .. } => "place_spawner",
            Self::ExportBlueprint { .. } => "export_blueprint",
            Self::ImportBlueprint { .. } => "import_blueprint",
            Self::ListHelpPages { .. } => "list_help_pages",
            Self::CreateHelpPage { .. } => "create_help_page",
            Self::UpdateHelpPageStatus { .. } => "update_help_page_status",
        }
    }
}

impl fmt::Debug for AdminCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// HTTP 層持有的有界通道傳送端
///
/// 僅複製 `mpsc::Sender`（內部為 Arc），不持有任何 ECS 世界狀態，
/// 可安全放入 Axum `State` 並跨 Handler 共享。
#[derive(Clone)]
pub struct AdminBridge {
    command_tx: mpsc::Sender<AdminCommand>,
    capacity: usize,
    timeout: Duration,
}

impl AdminBridge {
    /// 預設通道容量
    pub const DEFAULT_CAPACITY: usize = 256;

    /// 預設回應超時（5 秒）
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

    /// 建立有界通道，回傳傳送端與 ECS 端接收器
    ///
    /// `capacity` 為 0 時自動提升為 1，避免 `mpsc::channel` 觸發 panic。
    pub fn new(capacity: usize) -> (Self, AdminCommandReceiver) {
        let capacity = capacity.max(1);
        let (command_tx, command_rx) = mpsc::channel(capacity);
        let bridge = Self {
            command_tx,
            capacity,
            timeout: Self::DEFAULT_TIMEOUT,
        };
        (bridge, AdminCommandReceiver::new(command_rx))
    }

    /// 以 [`Self::DEFAULT_CAPACITY`] 建立有界通道
    pub fn with_default_capacity() -> (Self, AdminCommandReceiver) {
        Self::new(Self::DEFAULT_CAPACITY)
    }

    /// 覆寫預設回應超時
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 通道容量上限
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 目前預設回應超時
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// ECS 端是否已關閉接收器
    pub fn is_closed(&self) -> bool {
        self.command_tx.is_closed()
    }

    /// 非阻塞送出指令；通道滿時立即回報 [`AdminBridgeError::ChannelFull`]
    pub fn try_send(&self, command: AdminCommand) -> Result<(), AdminBridgeError> {
        self.command_tx
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => AdminBridgeError::channel_full(self.capacity),
                mpsc::error::TrySendError::Closed(_) => AdminBridgeError::ChannelClosed,
            })
    }

    /// 以預設超時送出指令並等待 ECS 回應
    pub async fn request<T, F>(&self, build: F) -> AdminResult<T>
    where
        T: Send + 'static,
        F: FnOnce(oneshot::Sender<AdminResult<T>>) -> AdminCommand,
    {
        self.request_with_timeout(self.timeout, build).await
    }

    /// 以指定超時送出指令並等待 ECS 回應
    ///
    /// 超時後 `oneshot::Receiver` 隨之釋放，ECS 端的回填失敗會被安全忽略。
    pub async fn request_with_timeout<T, F>(&self, timeout: Duration, build: F) -> AdminResult<T>
    where
        T: Send + 'static,
        F: FnOnce(oneshot::Sender<AdminResult<T>>) -> AdminCommand,
    {
        let (respond, receiver) = oneshot::channel();
        self.try_send(build(respond))?;

        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AdminBridgeError::ResponseDropped),
            Err(_) => Err(AdminBridgeError::response_timeout(duration_millis(timeout))),
        }
    }

    /// 存活探測
    pub async fn ping(&self) -> AdminResult<Pong> {
        self.request(|respond| AdminCommand::Ping { respond }).await
    }

    /// 取得世界統計快照
    pub async fn get_world_stats(&self) -> AdminResult<WorldStats> {
        self.request(|respond| AdminCommand::GetWorldStats { respond })
            .await
    }

    /// 取得執行期統計快照（在線人數、世界實體總數與 Tick 耗時）
    pub async fn get_runtime_stats(&self) -> AdminResult<RuntimeStats> {
        self.request(|respond| AdminCommand::GetRuntimeStats { respond })
            .await
    }

    /// 列出所有智能 NPC 的執行期狀態
    #[allow(dead_code)] // 由 T5.3.2 AI 路由接線
    pub async fn list_ai_npcs(&self) -> AdminResult<Vec<AiNpcSnapshot>> {
        self.request(|respond| AdminCommand::ListAiNpcs { respond })
            .await
    }

    /// 列出目前已在世界中的線上角色（用於帳號角色排序與清空前置檢查）
    pub async fn list_online_characters(&self) -> AdminResult<Vec<OnlineCharacterSnapshot>> {
        self.request(|respond| AdminCommand::ListOnlineCharacters { respond })
            .await
    }

    /// 熱切換單體或整類範本 NPC 的三階 AI 設定
    #[allow(dead_code)] // 由 T5.3.2 AI 路由接線
    pub async fn update_npc_ai(
        &self,
        target: AiNpcUpdateTarget,
        config: NpcAiConfig,
    ) -> AdminResult<AiNpcUpdateOutcome> {
        self.request(move |respond| AdminCommand::UpdateNpcAi {
            target,
            config,
            respond,
        })
        .await
    }

    /// 熱套用遊戲全局參數（ECS Tick 內僅更新 `Resource`，不執行阻塞 I/O）
    pub async fn update_game_config(
        &self,
        config: GameRuntimeConfig,
    ) -> AdminResult<GameRuntimeConfig> {
        self.request(move |respond| AdminCommand::UpdateGameConfig { config, respond })
            .await
    }

    /// 熱套用多層級刷怪數量上限設定（可選立即清理場上超量刷怪實體）
    pub async fn update_spawner_density_config(
        &self,
        config: SpawnerDensityConfig,
        prune_excess: bool,
    ) -> AdminResult<SpawnerDensityApplyOutcome> {
        self.request(move |respond| AdminCommand::UpdateSpawnerDensityConfig {
            config,
            prune_excess,
            respond,
        })
        .await
    }

    /// 要求 ECS 派發增量世界存檔（快照派發完成即回傳，落盤由呼叫端另行 flush）
    #[allow(dead_code)] // 由 `AdminBackupService` 呼叫；bin target 待 T2.4.2 路由接線
    pub async fn request_save_world(&self) -> AdminResult<()> {
        self.request(|respond| AdminCommand::RequestSaveWorld { respond })
            .await
    }

    /// 讀取求助單快照（走有界管理通道，不直接鎖定 ECS `World`）
    pub async fn list_help_pages(
        &self,
        status: Option<String>,
    ) -> AdminResult<Vec<HelpPageRecord>> {
        self.request(move |respond| AdminCommand::ListHelpPages { status, respond })
            .await
    }

    /// 建立求助單（僅確認已投遞有界工作佇列）
    pub async fn create_help_page(&self, draft: HelpPageDraft) -> AdminResult<bool> {
        self.request(move |respond| AdminCommand::CreateHelpPage { draft, respond })
            .await
    }

    /// 更新求助單狀態（有界指令；ECS 端同步寫入 GM 稽核）
    pub async fn update_help_page_status(
        &self,
        id: i64,
        status: HelpPageStatus,
        assigned_to: Option<String>,
        operator: impl Into<String>,
    ) -> AdminResult<bool> {
        let operator = operator.into();
        self.request(move |respond| AdminCommand::UpdateHelpPageStatus {
            id,
            status,
            assigned_to,
            operator,
            respond,
        })
        .await
    }

    /// 踢除指定帳號目前在線的所有會話（封號後強制下線）
    pub async fn kick_account(
        &self,
        account: impl Into<String>,
        reason: impl Into<String>,
    ) -> AdminResult<KickAccountOutcome> {
        let account = account.into();
        let reason = reason.into();
        self.request(move |respond| AdminCommand::KickAccount {
            account,
            reason,
            respond,
        })
        .await
    }

    /// 踢除指定角色目前的在線會話（先發系統訊息再關閉連線）
    #[allow(dead_code)] // 由 T3.3.2 玩家路由接線
    pub async fn kick_player(
        &self,
        character_id: u64,
        reason: impl Into<String>,
    ) -> AdminResult<KickPlayerOutcome> {
        let reason = reason.into();
        self.request(move |respond| AdminCommand::KickPlayer {
            character_id,
            reason,
            respond,
        })
        .await
    }

    /// 救援傳送指定在線角色（`target_pos` 為 `None` 時採 Britain 安全點）
    #[allow(dead_code)] // 由 T3.3.2 玩家路由接線
    pub async fn rescue_player(
        &self,
        character_id: u64,
        target_pos: Option<RescueTarget>,
    ) -> AdminResult<RescuePlayerOutcome> {
        let target_pos = target_pos.unwrap_or_default();
        self.request(move |respond| AdminCommand::RescuePlayer {
            character_id,
            target_pos,
            respond,
        })
        .await
    }

    /// 向所有 `InGame` 會話廣播系統文字封包
    #[allow(dead_code)] // 由 T3.3.3 廣播路由接線
    pub async fn broadcast_message(
        &self,
        message: impl Into<String>,
        hue: u16,
    ) -> AdminResult<BroadcastMessageOutcome> {
        let message = message.into();
        self.request(move |respond| AdminCommand::BroadcastMessage {
            message,
            hue,
            respond,
        })
        .await
    }

    /// 強制拆除指定房屋並要求 ECS 回收屋內儲物箱／鎖定物件
    #[allow(dead_code)] // 由 T3.4.2 房屋路由接線
    pub async fn demolish_house(
        &self,
        house_id: u64,
        refund_to_bank: bool,
    ) -> AdminResult<DemolishHouseOutcome> {
        self.request(move |respond| AdminCommand::DemolishHouse {
            house_id,
            refund_to_bank,
            respond,
        })
        .await
    }

    /// 取得「位面 → 區域 → 類別」輕量刷怪點統計摘要
    pub async fn get_spawner_summary(&self) -> AdminResult<SpawnerHierarchySummary> {
        self.request(|respond| AdminCommand::GetSpawnerSummary { respond })
            .await
    }

    /// 依篩選與分頁條件列出刷怪點的執行期快照
    pub async fn list_spawners(&self, filter: SpawnerListFilter) -> AdminResult<SpawnerListPage> {
        self.request(move |respond| AdminCommand::ListSpawners { filter, respond })
            .await
    }

    /// 強制重置並立即補點指定刷怪點
    pub async fn force_respawn_spawner(
        &self,
        spawn_id: impl Into<String>,
    ) -> AdminResult<ForceRespawnOutcome> {
        let spawn_id = spawn_id.into();
        self.request(move |respond| AdminCommand::ForceRespawnSpawner { spawn_id, respond })
            .await
    }

    /// 依網絡序列號追蹤單一物品
    pub async fn trace_item(&self, serial: u32) -> AdminResult<ItemTraceSnapshot> {
        self.request(move |respond| AdminCommand::TraceItem { serial, respond })
            .await
    }

    /// 取得全服經濟總量快照
    pub async fn get_economy_summary(&self) -> AdminResult<EconomySummarySnapshot> {
        self.request(|respond| AdminCommand::GetEconomySummary { respond })
            .await
    }

    /// `GM-24`：生成物品或 NPC（與 `[add` 共用 `WorldService`）
    pub async fn gm_spawn_entity(
        &self,
        template: impl Into<String>,
        amount: Option<u16>,
        map_id: u8,
        x: u16,
        y: u16,
        z: i8,
        operator: impl Into<String>,
    ) -> AdminResult<GmActionOutcome> {
        let template = template.into();
        let operator = operator.into();
        self.request(move |respond| AdminCommand::GmSpawnEntity {
            template,
            amount,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        })
        .await
    }

    /// `GM-24`：傳送指定實體
    #[allow(clippy::too_many_arguments)]
    pub async fn gm_teleport_entity(
        &self,
        serial: u32,
        map_id: u8,
        x: i32,
        y: i32,
        z: i32,
        operator: impl Into<String>,
    ) -> AdminResult<GmActionOutcome> {
        let operator = operator.into();
        self.request(move |respond| AdminCommand::GmTeleportEntity {
            serial,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        })
        .await
    }

    /// `GM-24`：修改指定實體屬性（與 `[set` 共用 `WorldService`）
    pub async fn gm_set_attribute(
        &self,
        serial: u32,
        attribute: impl Into<String>,
        value: impl Into<String>,
        operator: impl Into<String>,
    ) -> AdminResult<GmActionOutcome> {
        let attribute = attribute.into();
        let value = value.into();
        let operator = operator.into();
        self.request(move |respond| AdminCommand::GmSetAttribute {
            serial,
            attribute,
            value,
            operator,
            respond,
        })
        .await
    }

    /// `GM-24`：佈設刷怪點（與 `[spawner` 共用 `WorldService`）
    #[allow(clippy::too_many_arguments)]
    pub async fn place_spawner(
        &self,
        template: impl Into<String>,
        count: u16,
        respawn_secs: u64,
        map_id: u8,
        x: u16,
        y: u16,
        z: i8,
        operator: impl Into<String>,
    ) -> AdminResult<GmActionOutcome> {
        let template = template.into();
        let operator = operator.into();
        self.request(move |respond| AdminCommand::PlaceSpawner {
            template,
            count,
            respawn_secs,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        })
        .await
    }

    /// `GM-24`：匯出藍圖（與 `[export` 共用 `WorldService`）
    #[allow(clippy::too_many_arguments)]
    pub async fn export_blueprint(
        &self,
        name: impl Into<String>,
        radius: u16,
        map_id: u8,
        x: u16,
        y: u16,
        z: i8,
        operator: impl Into<String>,
    ) -> AdminResult<GmActionOutcome> {
        let name = name.into();
        let operator = operator.into();
        self.request(move |respond| AdminCommand::ExportBlueprint {
            name,
            radius,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        })
        .await
    }

    /// `GM-24`：還原藍圖（與 `[import` 共用 `WorldService`）
    #[allow(clippy::too_many_arguments)]
    pub async fn import_blueprint(
        &self,
        name: impl Into<String>,
        map_id: u8,
        x: u16,
        y: u16,
        z: i8,
        operator: impl Into<String>,
    ) -> AdminResult<GmActionOutcome> {
        let name = name.into();
        let operator = operator.into();
        self.request(move |respond| AdminCommand::ImportBlueprint {
            name,
            map_id,
            x,
            y,
            z,
            operator,
            respond,
        })
        .await
    }
}

impl fmt::Debug for AdminBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminBridge")
            .field("capacity", &self.capacity)
            .field("timeout", &self.timeout)
            .field("closed", &self.is_closed())
            .finish()
    }
}

/// ECS Tick 迴圈持有的有界通道接收端
pub struct AdminCommandReceiver {
    command_rx: mpsc::Receiver<AdminCommand>,
}

impl AdminCommandReceiver {
    /// 包裝既有 `mpsc::Receiver`
    pub fn new(command_rx: mpsc::Receiver<AdminCommand>) -> Self {
        Self { command_rx }
    }

    /// 非阻塞取出指令，供 ECS Tick 批次消費使用
    pub fn try_recv(&mut self) -> Result<AdminCommand, mpsc::error::TryRecvError> {
        self.command_rx.try_recv()
    }

    /// 非同步取出指令（ECS Tick 內禁止使用）
    pub async fn recv(&mut self) -> Option<AdminCommand> {
        self.command_rx.recv().await
    }

    /// 關閉通道，之後的送出一律回報 [`AdminBridgeError::ChannelClosed`]
    pub fn close(&mut self) {
        self.command_rx.close();
    }

    /// 通道是否已關閉
    pub fn is_closed(&self) -> bool {
        self.command_rx.is_closed()
    }
}

impl fmt::Debug for AdminCommandReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminCommandReceiver")
            .field("closed", &self.is_closed())
            .finish()
    }
}

/// 將 `Duration` 飽和轉為毫秒，供錯誤訊息使用
fn duration_millis(duration: Duration) -> u64 {
    let millis = duration.as_millis();
    let saturated = millis.min(u128::from(u64::MAX));
    saturated as u64
}

// 編譯期保證：協議列舉與 payload 皆可跨執行緒傳遞且不借用外部資料。
const _: fn() = || {
    fn assert_send_static<T: Send + 'static>() {}

    assert_send_static::<AdminCommand>();
    assert_send_static::<AdminBridgeError>();
    assert_send_static::<Pong>();
    assert_send_static::<WorldStats>();
    assert_send_static::<RuntimeStats>();
    assert_send_static::<AiNpcSnapshot>();
    assert_send_static::<AiNpcUpdateTarget>();
    assert_send_static::<AiNpcUpdateOutcome>();
    assert_send_static::<KickPlayerOutcome>();
    assert_send_static::<RescueTarget>();
    assert_send_static::<RescuePlayerOutcome>();
    assert_send_static::<BroadcastMessageOutcome>();
    assert_send_static::<DemolishHouseOutcome>();
    assert_send_static::<SpawnerCategory>();
    assert_send_static::<SpawnerCategoryCounts>();
    assert_send_static::<SpawnerRegionSummary>();
    assert_send_static::<SpawnerFacetSummary>();
    assert_send_static::<SpawnerHierarchySummary>();
    assert_send_static::<SpawnerListFilter>();
    assert_send_static::<SpawnerListPage>();
    assert_send_static::<SpawnerSnapshot>();
    assert_send_static::<ForceRespawnOutcome>();
    assert_send_static::<ItemTraceSnapshot>();
    assert_send_static::<EconomySummarySnapshot>();
    assert_send_static::<NpcAiConfig>();
    assert_send_static::<TickLatencySnapshot>();
    assert_send_static::<GameRuntimeConfig>();
    assert_send_static::<AdminBridge>();
    assert_send_static::<AdminCommandReceiver>();
};

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn ping_round_trip_through_try_recv() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);

        let (result, ecs_side) = tokio::join!(bridge.ping(), async {
            let command = receiver.try_recv()?;
            let AdminCommand::Ping { respond } = command else {
                return Err("預期收到 Ping 指令".into());
            };
            respond
                .send(Ok(Pong::new(42)))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });

        ecs_side?;
        assert_eq!(result, Ok(Pong::new(42)));
        Ok(())
    }

    #[tokio::test]
    async fn update_game_config_round_trip_through_try_recv() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);
        let config = GameRuntimeConfig {
            skill_gain_multiplier: 2.0,
            world_save_interval_secs: 120,
            ..GameRuntimeConfig::default()
        };
        let expected = config.clone();

        let (result, ecs_side) = tokio::join!(bridge.update_game_config(config), async {
            let command = receiver.try_recv()?;
            let AdminCommand::UpdateGameConfig { config, respond } = command else {
                return Err("預期收到 UpdateGameConfig 指令".into());
            };
            respond
                .send(Ok(config))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });

        ecs_side?;
        assert_eq!(result, Ok(expected));
        Ok(())
    }

    #[tokio::test]
    async fn full_channel_maps_to_channel_full() -> TestResult {
        let (bridge, _receiver) = AdminBridge::new(1);

        let (first, _first_response) = AdminCommand::ping();
        bridge.try_send(first)?;

        let (second, _second_response) = AdminCommand::ping();
        assert_eq!(
            bridge.try_send(second),
            Err(AdminBridgeError::ChannelFull { capacity: 1 })
        );
        Ok(())
    }

    #[tokio::test]
    async fn dropped_receiver_maps_to_channel_closed() -> TestResult {
        let (bridge, receiver) = AdminBridge::new(4);
        drop(receiver);

        assert!(bridge.is_closed());
        assert_eq!(bridge.ping().await, Err(AdminBridgeError::ChannelClosed));
        Ok(())
    }

    #[tokio::test]
    async fn request_times_out_without_response() -> TestResult {
        let (bridge, _receiver) = AdminBridge::new(4);

        let result = bridge
            .request_with_timeout(Duration::from_millis(10), |respond| AdminCommand::Ping {
                respond,
            })
            .await;

        assert_eq!(
            result,
            Err(AdminBridgeError::ResponseTimeout { timeout_ms: 10 })
        );
        assert!(matches!(
            AdminBridgeError::response_timeout(1),
            AdminBridgeError::ResponseTimeout { timeout_ms: 1 }
        ));
        Ok(())
    }

    #[tokio::test]
    async fn request_reports_response_dropped_when_receiver_dropped() -> TestResult {
        let (bridge, receiver) = AdminBridge::new(4);

        let (result, ()) = tokio::join!(bridge.ping(), async {
            drop(receiver);
        });

        assert_eq!(result, Err(AdminBridgeError::ResponseDropped));
        Ok(())
    }

    #[tokio::test]
    async fn custom_timeout_is_applied_to_request() -> TestResult {
        let (bridge, _receiver) = AdminBridge::new(4);
        let bridge = bridge.with_timeout(Duration::from_millis(5));

        let result = bridge.ping().await;

        assert_eq!(
            result,
            Err(AdminBridgeError::ResponseTimeout { timeout_ms: 5 })
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_world_stats_round_trip() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);

        let (result, ecs_side) = tokio::join!(bridge.get_world_stats(), async {
            let command = receiver.try_recv()?;
            let AdminCommand::GetWorldStats { respond } = command else {
                return Err("預期收到 GetWorldStats 指令".into());
            };
            respond
                .send(Ok(WorldStats {
                    connected_players: 3,
                    mobile_count: 120,
                    item_count: 640,
                    tick_count: 99,
                }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });

        ecs_side?;
        let stats = result?;
        assert_eq!(stats.connected_players, 3);
        assert_eq!(stats.mobile_count, 120);
        assert_eq!(stats.item_count, 640);
        assert_eq!(stats.tick_count, 99);
        Ok(())
    }

    #[tokio::test]
    async fn get_runtime_stats_round_trip() -> TestResult {
        let (bridge, mut receiver) = AdminBridge::new(8);

        let (result, ecs_side) = tokio::join!(bridge.get_runtime_stats(), async {
            let command = receiver.try_recv()?;
            let AdminCommand::GetRuntimeStats { respond } = command else {
                return Err("預期收到 GetRuntimeStats 指令".into());
            };
            respond
                .send(Ok(RuntimeStats {
                    connected_players: 5,
                    entity_count: 812,
                    tick: TickLatencySnapshot {
                        sample_count: 120,
                        average_ms: 1.25,
                        p95_ms: 2.5,
                        max_ms: 4.0,
                    },
                    ticks_recorded: 7_200,
                }))
                .map_err(|_| std::io::Error::other("回應接收端已關閉"))?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });

        ecs_side?;
        let stats = result?;
        assert_eq!(stats.connected_players, 5);
        assert_eq!(stats.entity_count, 812);
        assert_eq!(stats.tick.sample_count, 120);
        assert!((stats.tick.average_ms - 1.25).abs() < 1e-9);
        assert!((stats.tick.p95_ms - 2.5).abs() < 1e-9);
        assert!((stats.tick.max_ms - 4.0).abs() < 1e-9);
        assert_eq!(stats.ticks_recorded, 7_200);
        Ok(())
    }
}
