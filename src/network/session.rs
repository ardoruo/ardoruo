use crate::core::ecs::components::{
    AccessControl, AccessLevel, BODY_HUMAN_MALE, CharacterAppearance, PersistedPlayerItems, Player,
    Transform, calculate_max_weight,
};
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::inventory::Inventory;
use crate::core::ecs::systems::skill::{SkillSet, UO_STANDARD_SKILL_COUNT, skill_id_to_u16};
use crate::core::map::MapFacet;
use crate::core::network_bridge::{
    BridgeError, DisconnectPersistResult, EcsToNetEvent, NetToEcsCommand, NetToEcsSender,
    PlayerInitProfile, PlayerProfile, SessionId, build_skill_set, resolve_initial_skills,
    resolve_map_dimensions,
};
use crate::infra::config::ServerConfig;
use crate::network::codec::{
    MAX_SPELL_ID, MAX_TEXT_COMMAND_CHARS, TEXT_CMD_CAST_SPELL, TEXT_CMD_CAST_SPELL_FROM_BOOK,
    TEXT_CMD_OPEN_SPELLBOOK, TEXT_CMD_USE_SKILL, TEXT_CMD_VIRTUE, UoCodec, UoPacket,
    parse_text_command_u16,
};
use crate::persistence::account_manager::{AccountAccessLevel, CharacterData};
use crate::persistence::entity_repository::EntityData;
use crate::persistence::{AccountStore, EntityStore, PersistenceError};
use bevy_ecs::prelude::{Entity, World};
use futures::{SinkExt, StreamExt};
use glam::Vec3;
use std::error::Error;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time;
use tokio_util::codec::Framed;
use tracing::{debug, error, info, warn};

/// 記錄透過網路會話實際送往客戶端的物品封包（`0x1A` / `0x3C` / `0x25` / `0x2E`）。
fn log_network_item_packet(addr: SocketAddr, packet: &UoPacket) {
    if !tracing::enabled!(target: "packets", tracing::Level::INFO) {
        return;
    }
    for line in crate::core::item_network::format_item_packet_log(
        "session::send_packet",
        addr,
        packet,
    ) {
        info!(target: "packets", "{}", line);
    }
}

/// 解析 0xBD `ClientVersion` 版本字串（如 `"7.0.100"`、`"7.0.100+"`、`"6.0.1.1"`）。
///
/// 缺段補 0；容忍尾綴 `+` 與前後空白；空字串或任一段含非數字回傳 `None`。
pub(crate) fn parse_client_version(s: &str) -> Option<(u16, u16, u16, u16)> {
    let trimmed = s.trim();
    let trimmed = trimmed.strip_suffix('+').unwrap_or(trimmed).trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = [0u16; 4];
    let mut count = 0usize;
    for seg in trimmed.split('.') {
        if count >= 4 || seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts[count] = seg.parse::<u16>().ok()?;
        count += 1;
    }
    Some((parts[0], parts[1], parts[2], parts[3]))
}

/// 判斷 `WorldItem` 是否應改以 0xF3（SA+ 26 bytes）下發。
///
/// 邊界語意：`(7, 0, 8, 9)` → 0x1A；`(7, 0, 9, 0)` → 0xF3；`None` → 0x1A（安全分幀優先）。
fn use_world_item_0xf3(item_id: u16, version: Option<(u16, u16, u16, u16)>) -> bool {
    item_id >= 0x4000 && version.is_some_and(|v| v >= (7, 0, 9, 0))
}

/// 將持久化帳號權限映射為 GM 分級（`GM-01`）。
///
/// `Seer` 介於遊戲管理員與系統管理員之間，此處保守映射為 `GameMaster`；
/// `Owner` 為最高權限，映射為 `Administrator`。
fn access_level_from_account(level: AccountAccessLevel) -> AccessLevel {
    match level {
        AccountAccessLevel::Player => AccessLevel::Player,
        AccountAccessLevel::Counselor => AccessLevel::Counselor,
        AccountAccessLevel::GameMaster | AccountAccessLevel::Seer => AccessLevel::GameMaster,
        AccountAccessLevel::Administrator | AccountAccessLevel::Owner => AccessLevel::Administrator,
    }
}

/// 會話錯誤類型
#[derive(Debug)]
#[allow(dead_code)]
pub enum SessionError {
    Io(io::Error),
    Protocol(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Io(e) => write!(f, "I/O error: {}", e),
            SessionError::Protocol(msg) => write!(f, "Protocol error: {}", msg),
        }
    }
}

impl Error for SessionError {}

impl From<io::Error> for SessionError {
    fn from(e: io::Error) -> Self {
        SessionError::Io(e)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    Handshaking,
    Authenticating,
    SelectingServer,
    CharSelect,
    InGame,
    Disconnected,
}

/// 角色出生／登入位置資訊
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnLocation {
    pub x: u16,
    pub y: u16,
    pub z: u16,
    pub map_id: u8,
    pub facing: u8,
}

impl SpawnLocation {
    /// 預設不列顛城出生座標（既有角色尚未落盤座標時的相容回退點）
    pub const DEFAULT_BRITAIN: Self = Self {
        x: 1496,
        y: 1628,
        z: 10,
        map_id: 0,
        facing: 0,
    };

    /// Heartwood 精靈主城入口廣場出生座標（Trammel Map 1，實測周邊 3×3 暢通、z=0）
    pub const HEARTWOOD: Self = Self {
        x: 6984,
        y: 337,
        z: 0,
        map_id: 1,
        facing: 0,
    };

    /// 依創角選定的起始城市索引與種族計算初始出生座標（與 `0xA9` 城市列表對齊）
    pub fn from_starting_city(city_index: u8, race: u8) -> Self {
        match (city_index, race) {
            (4, _) => Self::HEARTWOOD, // Heartwood (Map 1)
            (5, _) | (_, 2) => Self {
                x: 849,
                y: 3514,
                z: 0,
                map_id: 5,
                facing: 0,
            }, // Ter Mur / Gargoyle (Map 5)
            (0, _) => Self {
                x: 567,
                y: 982,
                z: 0,
                map_id: 0,
                facing: 0,
            }, // Yew
            (1, _) => Self {
                x: 2476,
                y: 413,
                z: 0,
                map_id: 0,
                facing: 0,
            }, // Minoc
            (2, _) => Self::DEFAULT_BRITAIN, // Britain
            (3, _) => Self {
                x: 4408,
                y: 1168,
                z: 0,
                map_id: 0,
                facing: 0,
            }, // Moonglow
            _ => Self::DEFAULT_BRITAIN,
        }
    }
}

/// 傳遞創角參數給 `handle_create_character` 的內部結構
struct CreateCharacterParams<'a> {
    name: &'a str,
    profession: u8,
    female: bool,
    race: u8,
    strength: u8,
    dexterity: u8,
    intelligence: u8,
    skills: &'a [(u8, u8)],
    skin_hue: u16,
    hair_style: u16,
    hair_hue: u16,
    facial_hair_style: u16,
    facial_hair_hue: u16,
    city_index: u8,
    shirt_hue: u16,
    pants_hue: u16,
}

#[derive(Debug)]
pub struct ClientSession<S = TcpStream> {
    framed: Framed<S, UoCodec>,
    addr: SocketAddr,
    state: SessionState,
    account_store: Arc<dyn AccountStore>,
    entity_store: Option<Arc<dyn EntityStore>>,
    session_id: Option<SessionId>,
    ecs_tx: Option<NetToEcsSender>,
    ecs_rx: Option<mpsc::Receiver<EcsToNetEvent>>,
    pending_outbound_tx: Option<mpsc::Sender<EcsToNetEvent>>,
    ecs_registered: bool,
    account: Option<String>,
    /// 目前登入帳號的 GM 權限分級（`GM-01`，預設 `Player`）
    access_level: AccessLevel,
    config: ServerConfig,
    last_activity: Instant,
    timeout_duration: Duration,
    player_serial: Option<u32>,
    player_entity_id: Option<u64>,
    character_name: Option<String>,
    entered_world_at: Option<Instant>,
    logout_saved: bool,
    client_version: Option<(u16, u16, u16, u16)>,
}

#[allow(dead_code)]
impl<S> ClientSession<S> {
    /// 預設會話逾時（握手與認證階段：120 秒）
    const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
    /// 選擇伺服器階段逾時（180 秒）
    const SELECTING_SERVER_TIMEOUT: Duration = Duration::from_secs(180);
    /// 選角／創角階段逾時（600 秒，避免創角操作期間因客戶端無封包而被踢）
    const CHAR_SELECT_TIMEOUT: Duration = Duration::from_secs(600);
    /// 遊戲中會話逾時（300 秒）
    const IN_GAME_TIMEOUT: Duration = Duration::from_secs(300);

    /// 依會話狀態回傳對應的閒置逾時門檻
    pub fn timeout_for_state(state: &SessionState) -> Duration {
        match state {
            SessionState::Handshaking | SessionState::Authenticating => Self::DEFAULT_TIMEOUT,
            SessionState::SelectingServer => Self::SELECTING_SERVER_TIMEOUT,
            SessionState::CharSelect => Self::CHAR_SELECT_TIMEOUT,
            SessionState::InGame => Self::IN_GAME_TIMEOUT,
            SessionState::Disconnected => Self::DEFAULT_TIMEOUT,
        }
    }

    /// 獲取目前會話的逾時門檻
    pub fn timeout_duration(&self) -> Duration {
        self.timeout_duration
    }

    /// 檢查是否允許從當前狀態轉換到目標狀態
    pub fn can_transition_to(&self, target_state: &SessionState) -> bool {
        match (&self.state, target_state) {
            // 初始握手狀態
            (SessionState::Handshaking, SessionState::Authenticating) => true,
            (SessionState::Handshaking, SessionState::Disconnected) => true,

            // 認證狀態
            (SessionState::Authenticating, SessionState::SelectingServer) => true,
            (SessionState::Authenticating, SessionState::Disconnected) => true,

            // 選擇伺服器狀態
            (SessionState::SelectingServer, SessionState::CharSelect) => true,
            (SessionState::SelectingServer, SessionState::Disconnected) => true,

            // 角色選擇狀態
            (SessionState::CharSelect, SessionState::InGame) => true,
            (SessionState::CharSelect, SessionState::Disconnected) => true,

            // 遊戲中狀態
            (SessionState::InGame, SessionState::Disconnected) => true,

            // 已斷線狀態（終止狀態）
            (SessionState::Disconnected, _) => false,

            // 其他轉換不允許
            _ => false,
        }
    }

    /// 安全地轉換狀態
    pub fn transition_to(&mut self, target_state: SessionState) -> Result<(), SessionError> {
        if !self.can_transition_to(&target_state) {
            return Err(SessionError::Protocol(format!(
                "不允許的狀態轉換: {:?} -> {:?}",
                self.state, target_state
            )));
        }

        info!(
            "🔄 [{}] 狀態轉換: {:?} -> {:?}",
            self.addr, self.state, target_state
        );
        self.state = target_state;
        if self.state != SessionState::Disconnected {
            self.timeout_duration = Self::timeout_for_state(&self.state);
        }
        self.update_activity();
        Ok(())
    }

    /// 更新最後活動時間
    pub fn update_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    /// 檢查是否超時
    pub fn is_timed_out(&self) -> bool {
        self.last_activity.elapsed() > self.timeout_duration
    }

    /// 獲取剩餘時間
    pub fn time_remaining(&self) -> Duration {
        self.timeout_duration
            .saturating_sub(self.last_activity.elapsed())
    }

    /// 檢查會話是否處於有效狀態（未斷線）
    pub fn is_active(&self) -> bool {
        self.state != SessionState::Disconnected
    }

    /// 驗證會話狀態是否允許繼續操作
    pub fn validate_session(&self) -> Result<(), SessionError> {
        if !self.is_active() {
            return Err(SessionError::Protocol("會話已斷線".to_string()));
        }

        if self.is_timed_out() {
            return Err(SessionError::Protocol("會話已超時".to_string()));
        }

        Ok(())
    }

    /// 強制斷線會話
    pub fn disconnect(&mut self) -> Result<(), SessionError> {
        info!("🔌 [{}] 強制斷線會話", self.addr);
        self.transition_to(SessionState::Disconnected)
    }

    /// 獲取當前狀態
    pub fn state(&self) -> &SessionState {
        &self.state
    }

    /// 獲取帳號名稱
    pub fn account(&self) -> Option<&String> {
        self.account.as_ref()
    }

    /// 獲取目前登入角色的網路序列號
    pub fn player_serial(&self) -> Option<u32> {
        self.player_serial
    }

    /// 獲取目前登入角色的持久化實體 ID
    pub fn player_entity_id(&self) -> Option<u64> {
        self.player_entity_id
    }

    /// 獲取目前登入角色名稱
    pub fn character_name(&self) -> Option<&str> {
        self.character_name.as_deref()
    }

    /// 獲取會話在 ECS 橋接器中的唯一識別碼（若已接入橋接器）
    pub fn session_id(&self) -> Option<SessionId> {
        self.session_id
    }

    /// 檢查是否在遊戲中
    pub fn is_in_game(&self) -> bool {
        self.state == SessionState::InGame
    }

    /// 檢查是否在登錄流程中
    pub fn is_in_login_flow(&self) -> bool {
        matches!(
            self.state,
            SessionState::Handshaking
                | SessionState::Authenticating
                | SessionState::SelectingServer
                | SessionState::CharSelect
        )
    }

    /// 檢查當前狀態是否允許處理特定封包類型
    pub fn can_handle_packet(&self, packet: &UoPacket) -> bool {
        match (&self.state, packet) {
            // Handshaking 狀態：Codec 層已透明處理 Seed，直通登入封包
            (SessionState::Handshaking, UoPacket::Seed(_)) => true,
            (SessionState::Handshaking, UoPacket::LoginRequest { .. }) => true,

            // Authenticating 狀態允許處理登錄相關封包
            (SessionState::Authenticating, UoPacket::LoginRequest { .. }) => true,
            (SessionState::Authenticating, UoPacket::ClientVersion { .. }) => true,
            (SessionState::Authenticating, UoPacket::ExtendedCommand { .. }) => true,

            // SelectingServer 狀態允許處理伺服器選擇
            (SessionState::SelectingServer, UoPacket::SelectServer { .. }) => true,
            (SessionState::SelectingServer, UoPacket::ExtendedCommand { .. }) => true,

            // CharSelect 狀態允許處理角色相關封包（含 0x5D SelectCharacter）
            (SessionState::CharSelect, UoPacket::CharactersList) => true,
            (SessionState::CharSelect, UoPacket::CreateCharacter { .. }) => true,
            (SessionState::CharSelect, UoPacket::SelectCharacter { .. }) => true,
            (SessionState::CharSelect, UoPacket::DeleteCharacter { .. }) => true,
            (SessionState::CharSelect, UoPacket::ExtendedCommand { .. }) => true,
            (SessionState::CharSelect, UoPacket::DisconnectNotification) => true,
            (SessionState::CharSelect, UoPacket::LogoutRequest) => true,

            // InGame 狀態僅放行遊戲內合法封包
            (SessionState::InGame, UoPacket::Ping { .. }) => true,
            (SessionState::InGame, UoPacket::PlayerMove { .. }) => true,
            (SessionState::InGame, UoPacket::Attack { .. }) => true,
            (SessionState::InGame, UoPacket::DoubleClick { .. }) => true,
            (SessionState::InGame, UoPacket::PickUpItem { .. }) => true,
            (SessionState::InGame, UoPacket::DropItem { .. }) => true,
            (SessionState::InGame, UoPacket::EquipRequest { .. }) => true,
            (SessionState::InGame, UoPacket::Speech { .. }) => true,
            (SessionState::InGame, UoPacket::UnicodeSpeech { .. }) => true,
            (SessionState::InGame, UoPacket::ClientVersion { .. }) => true,
            (SessionState::InGame, UoPacket::GetPlayerStatus { .. }) => true,
            (SessionState::InGame, UoPacket::MobileNameRequest { .. }) => true,
            (SessionState::InGame, UoPacket::SingleClick { .. }) => true,
            (SessionState::InGame, UoPacket::MegaClilocRequest { .. }) => true,
            (SessionState::InGame, UoPacket::WarMode { .. }) => true,
            (SessionState::InGame, UoPacket::CharProfileRequest { .. }) => true,
            (SessionState::InGame, UoPacket::ExtendedCommand { .. }) => true,
            (SessionState::InGame, UoPacket::EncodedCommand { .. }) => true,
            (SessionState::InGame, UoPacket::HelpRequest) => true,
            (SessionState::InGame, UoPacket::DisconnectNotification) => true,
            (SessionState::InGame, UoPacket::LogoutRequest) => true,
            (SessionState::InGame, UoPacket::TargetRequest { .. }) => true,
            (SessionState::InGame, UoPacket::GumpResponse { .. }) => true,
            (SessionState::InGame, UoPacket::SkillLockUpdate { .. }) => true,
            (SessionState::InGame, UoPacket::TextCommand { .. }) => true,
            (SessionState::InGame, UoPacket::BuyItems { .. }) => true,
            (SessionState::InGame, UoPacket::SellItems { .. }) => true,
            (SessionState::InGame, UoPacket::SecureTrade { .. }) => true,
            (SessionState::InGame, UoPacket::ChatCommand { .. }) => true,

            // Disconnected 與其餘未授權狀態組合一律拒絕
            _ => false,
        }
    }

    /// 獲取客戶端地址
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

#[allow(dead_code)]
impl<S> ClientSession<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    const MAX_MOBILE_SERIAL: u32 = 0x3FFF_FFFF;
    /// ECS 控制命令（註冊／斷線通知）投遞逾時
    const ECS_CONTROL_TIMEOUT: Duration = Duration::from_millis(500);
    /// ECS 關鍵生命週期命令（如 PlayerEnterWorld）投遞逾時
    const ECS_ENTER_WORLD_TIMEOUT: Duration = Duration::from_secs(1);
    /// ECS 物品抬放命令（`0x07`/`0x08`）背壓等待逾時；丟棄會造成游標狀態錯位
    const ECS_ITEM_COMMAND_TIMEOUT: Duration = Duration::from_millis(250);
    /// ECS 斷線快照擷取與背景落盤確認等待逾時
    const ECS_DISCONNECT_PERSIST_TIMEOUT: Duration = Duration::from_secs(1);

    pub fn new(
        socket: S,
        addr: SocketAddr,
        account_store: Arc<dyn AccountStore>,
        config: ServerConfig,
    ) -> Self {
        let framed = Framed::new(socket, UoCodec::new());

        Self {
            framed,
            addr,
            state: SessionState::Handshaking,
            account_store,
            entity_store: None,
            session_id: None,
            ecs_tx: None,
            ecs_rx: None,
            pending_outbound_tx: None,
            ecs_registered: false,
            account: None,
            access_level: AccessLevel::Player,
            config,
            last_activity: Instant::now(),
            timeout_duration: Self::timeout_for_state(&SessionState::Handshaking),
            player_serial: None,
            player_entity_id: None,
            character_name: None,
            entered_world_at: None,
            logout_saved: false,
            client_version: None,
        }
    }

    /// 注入實體持久化儲存（用於寫入與載入角色出生位置等 ECS 組件資料）
    pub fn with_entity_store(mut self, entity_store: Arc<dyn EntityStore>) -> Self {
        self.entity_store = Some(entity_store);
        self
    }

    /// 注入 Tokio ↔ ECS 有界通道並於 ECS 橋接器登記本會話出站事件端
    pub fn with_ecs_bridge(mut self, ecs_tx: NetToEcsSender) -> Self {
        let session_id = ecs_tx.allocate_session_id();
        let (outbound_tx, outbound_rx) = ecs_tx.create_outbound_channel();
        let mut ecs_registered = false;
        let mut pending_outbound_tx = None;

        match ecs_tx.try_send(NetToEcsCommand::SessionConnected {
            session_id,
            addr: self.addr,
            outbound_tx: outbound_tx.clone(),
        }) {
            Ok(()) => {
                ecs_registered = true;
            }
            Err(BridgeError::QueueFull) => {
                warn!(
                    "⚠️ [{}] ECS 入站通道暫滿，將於 run() 啟動時重試註冊 {}",
                    self.addr, session_id
                );
                pending_outbound_tx = Some(outbound_tx);
            }
            Err(e) => {
                warn!(
                    "⚠️ [{}] 註冊會話至 ECS 橋接器失敗 ({}): {}",
                    self.addr, session_id, e
                );
            }
        }

        self.session_id = Some(session_id);
        self.ecs_tx = Some(ecs_tx);
        self.ecs_rx = Some(outbound_rx);
        self.pending_outbound_tx = pending_outbound_tx;
        self.ecs_registered = ecs_registered;
        self
    }

    async fn ensure_ecs_registered(&mut self) {
        let Some(outbound_tx) = self.pending_outbound_tx.take() else {
            return;
        };
        let (Some(ecs_tx), Some(session_id)) = (&self.ecs_tx, self.session_id) else {
            return;
        };

        match ecs_tx
            .send_timeout(
                NetToEcsCommand::SessionConnected {
                    session_id,
                    addr: self.addr,
                    outbound_tx,
                },
                Self::ECS_CONTROL_TIMEOUT,
            )
            .await
        {
            Ok(()) => {
                self.ecs_registered = true;
            }
            Err(e) => {
                warn!(
                    "⚠️ [{}] 延遲註冊會話 {} 至 ECS 失敗: {}",
                    self.addr, session_id, e
                );
            }
        }
    }

    fn try_send_ecs_command(&self, cmd: NetToEcsCommand) {
        let Some(ecs_tx) = &self.ecs_tx else {
            return;
        };
        if let Err(e) = ecs_tx.try_send(cmd) {
            warn!(
                "⚠️ [{}] 送往 ECS 命令失敗（背壓或通道關閉）: {}",
                self.addr, e
            );
        }
    }

    /// 物品抬放命令（可能改變游標持有狀態）投遞：通道滿載時短暫等待背壓，
    /// 而非直接靜默丟棄造成伺服器與客戶端游標狀態永久錯位。
    async fn send_ecs_item_command(&self, cmd: NetToEcsCommand) {
        let Some(ecs_tx) = &self.ecs_tx else {
            return;
        };
        if let Err(e) = ecs_tx
            .send_timeout(cmd, Self::ECS_ITEM_COMMAND_TIMEOUT)
            .await
        {
            warn!(
                "⚠️ [{}] 物品抬放命令未送達 ECS（游標狀態可能不同步）: {}",
                self.addr, e
            );
        }
    }

    /// 將關鍵生命週期命令送往 ECS 橋接器；回傳是否確實送出
    async fn send_ecs_command_with_timeout(&self, cmd: NetToEcsCommand) -> bool {
        let Some(ecs_tx) = &self.ecs_tx else {
            return false;
        };
        match ecs_tx
            .send_timeout(cmd, Self::ECS_ENTER_WORLD_TIMEOUT)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                warn!("⚠️ [{}] 送往 ECS 關鍵生命週期命令失敗: {}", self.addr, e);
                false
            }
        }
    }

    async fn notify_ecs_disconnected(&mut self) {
        if !self.ecs_registered {
            return;
        }
        self.ecs_registered = false;
        let (Some(ecs_tx), Some(session_id)) = (&self.ecs_tx, self.session_id) else {
            return;
        };
        if let Err(e) = ecs_tx
            .send_timeout(
                NetToEcsCommand::SessionDisconnected {
                    session_id,
                    account: self.account.clone(),
                    player_serial: self.player_serial,
                    player_entity_id: self.player_entity_id,
                    persist_reply: None,
                },
                Self::ECS_CONTROL_TIMEOUT,
            )
            .await
        {
            debug!(
                "🔌 [{}] 通知 ECS 會話斷線失敗（可能伺服器正關閉）: {}",
                self.addr, e
            );
        }
    }

    async fn notify_ecs_disconnected_and_wait_persist(&mut self) -> Option<EntityData> {
        if !self.ecs_registered {
            return None;
        }
        let should_wait_persist = self.player_entity_id.is_some() && self.entity_store.is_some();
        if !should_wait_persist {
            self.notify_ecs_disconnected().await;
            return None;
        }

        self.ecs_registered = false;
        let (Some(ecs_tx), Some(session_id)) = (&self.ecs_tx, self.session_id) else {
            return None;
        };

        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        if let Err(e) = ecs_tx
            .send_timeout(
                NetToEcsCommand::SessionDisconnected {
                    session_id,
                    account: self.account.clone(),
                    player_serial: self.player_serial,
                    player_entity_id: self.player_entity_id,
                    persist_reply: Some(reply_tx),
                },
                Self::ECS_CONTROL_TIMEOUT,
            )
            .await
        {
            debug!(
                "🔌 [{}] 通知 ECS 會話斷線並請求快照失敗（可能伺服器正關閉）: {}",
                self.addr, e
            );
            return None;
        }

        let started = Instant::now();
        let reply = match tokio::time::timeout(Self::ECS_DISCONNECT_PERSIST_TIMEOUT, reply_rx).await
        {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                debug!("🔌 [{}] ECS 登出快照回覆通道已關閉", self.addr);
                return None;
            }
            Err(_) => {
                warn!("⚠️ [{}] 等待 ECS 登出快照回覆逾時", self.addr);
                return None;
            }
        };

        match reply {
            DisconnectPersistResult::PendingWorkerAck(ack_rx) => {
                let remaining = Self::ECS_DISCONNECT_PERSIST_TIMEOUT
                    .saturating_sub(started.elapsed())
                    .max(Duration::from_millis(200));
                match tokio::time::timeout(remaining, ack_rx).await {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(e))) => {
                        warn!("⚠️ [{}] 背景持久化登出快照寫入失敗: {}", self.addr, e);
                    }
                    Ok(Err(_)) => {
                        warn!("⚠️ [{}] 背景持久化登出快照確認通道提前關閉", self.addr);
                    }
                    Err(_) => {
                        warn!("⚠️ [{}] 等待背景持久化登出快照落盤逾時", self.addr);
                    }
                }
                None
            }
            DisconnectPersistResult::FallbackSnapshot(snapshot) => Some(snapshot),
            DisconnectPersistResult::NoPlayerEntity => None,
        }
    }

    async fn recv_ecs_event(
        rx: &mut Option<mpsc::Receiver<EcsToNetEvent>>,
    ) -> Option<EcsToNetEvent> {
        match rx {
            Some(receiver) => receiver.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn handle_ecs_event(&mut self, event: EcsToNetEvent) -> Result<bool, SessionError> {
        match event {
            EcsToNetEvent::SessionRegistered { session_id } => {
                debug!("🔗 [{}] ECS 確認會話註冊: {}", self.addr, session_id);
                Ok(true)
            }
            EcsToNetEvent::PlayerEnteredWorld {
                session_id,
                player_serial,
                player_entity_id,
            } => {
                self.update_activity();
                info!(
                    "🌍 [{}] ECS 確認玩家進世界 ({}): serial=0x{:08X}, entity_id={}",
                    self.addr, session_id, player_serial, player_entity_id
                );
                Ok(true)
            }
            EcsToNetEvent::Pong { seed } => {
                debug!("🏓 [{}] 收到 ECS Pong 事件 (seed={})", self.addr, seed);
                Ok(true)
            }
            EcsToNetEvent::SendPacket(packet) => {
                if let UoPacket::WorldItem {
                    serial,
                    item_id,
                    amount,
                    x,
                    y,
                    z,
                    hue,
                    light,
                } = &packet
                    && use_world_item_0xf3(*item_id, self.client_version)
                {
                    let raw = crate::core::item_network::build_world_item_0xf3(
                        *serial, *item_id, *amount, *x, *y, *z, *light, *hue,
                    );
                    self.framed.write_buffer_mut().extend_from_slice(&raw);
                    self.framed.flush().await?;
                    Ok(true)
                } else {
                    log_network_item_packet(self.addr, &packet);
                    debug!("📤 [{}] 透過 ECS 出站事件寫出封包: {:?}", self.addr, packet);
                    self.framed.send(packet).await?;
                    Ok(true)
                }
            }
            EcsToNetEvent::SendRawPacket(bytes) => {
                debug!(
                    "📤 [{}] 透過 ECS 出站事件寫出原始封包: opcode=0x{:02X} len={}",
                    self.addr,
                    bytes.first().copied().unwrap_or(0),
                    bytes.len()
                );
                self.framed.write_buffer_mut().extend_from_slice(&bytes);
                self.framed.flush().await?;
                Ok(true)
            }
            EcsToNetEvent::ServerNotice { message } => {
                info!("📢 [{}] ECS 伺服器通知: {}", self.addr, message);
                let packet = UoPacket::MessageUnicode {
                    serial: 0xFFFF_FFFF,
                    body_type: 0xFFFF,
                    speech_type: 0,
                    hue: 0x03B2,
                    font: 3,
                    language: "ENU".to_string(),
                    name: "System".to_string(),
                    text: message,
                };
                self.framed.send(packet).await?;
                Ok(true)
            }
            EcsToNetEvent::Disconnect { reason } => {
                info!("🔌 [{}] 收到 ECS 主動斷線指令: {}", self.addr, reason);
                if self.is_active() {
                    self.disconnect()?;
                }
                Ok(false)
            }
        }
    }

    pub async fn run(&mut self) -> Result<(), SessionError> {
        info!("🎮 會話開始: {}", self.addr);
        self.ensure_ecs_registered().await;

        loop {
            // 檢查會話狀態
            if let Err(e) = self.validate_session() {
                error!("❌ [{}] 會話驗證失敗: {}", self.addr, e);
                if self.is_active() {
                    let _ = self.disconnect();
                }
                break;
            }

            // 獲取剩餘時間
            let time_remaining = self.time_remaining();

            // 使用 select! 同時等待入站封包、ECS 出站事件與會話超時
            tokio::select! {
                result = self.framed.next() => {
                    match result {
                        Some(Ok(packet)) => {
                            if let Err(e) = self.handle_packet(packet).await {
                                error!("❌ 處理封包錯誤: {}", e);
                                if self.is_active() {
                                    let _ = self.disconnect();
                                }
                                break;
                            }
                            if !self.is_active() {
                                info!("🚪 [{}] 會話已完成登出/斷線轉換，結束會話迴圈", self.addr);
                                break;
                            }
                        }
                        Some(Err(e)) => {
                            error!("❌ 協議解析錯誤 ({}): {}", self.addr, e);
                            self.disconnect()?;
                            break;
                        }
                        None => {
                            info!("📤 [{}] 連接關閉", self.addr);
                            self.disconnect()?;
                            break;
                        }
                    }
                }
                ecs_event = Self::recv_ecs_event(&mut self.ecs_rx) => {
                    match ecs_event {
                        Some(event) => {
                            match self.handle_ecs_event(event).await {
                                Ok(true) => {}
                                Ok(false) => break,
                                Err(e) => {
                                    error!("❌ [{}] 處理 ECS 出站事件失敗: {}", self.addr, e);
                                    if self.is_active() {
                                        let _ = self.disconnect();
                                    }
                                    break;
                                }
                            }
                        }
                        None => {
                            debug!("🔌 [{}] ECS 出站事件通道已關閉", self.addr);
                            self.ecs_rx = None;
                        }
                    }
                }
                _ = time::sleep(time_remaining) => {
                    if self.is_timed_out() {
                        warn!(
                            "⏰ [{}] 會話超時，狀態: {:?}（門檻: {:?}）",
                            self.addr, self.state, self.timeout_duration
                        );
                        self.disconnect()?;
                        break;
                    }
                }
            }
        }

        self.save_character_on_logout().await;
        self.notify_ecs_disconnected().await;
        info!("🔚 [{}] 會話結束，最終狀態: {:?}", self.addr, self.state);
        Ok(())
    }

    async fn handle_packet(&mut self, packet: UoPacket) -> Result<(), SessionError> {
        debug!("📥 [{}] 收到封包: {:?}", self.addr, packet);

        // 更新活動時間
        self.update_activity();

        // 檢查當前狀態是否允許處理此封包
        if !self.can_handle_packet(&packet) {
            // 已進入遊戲世界後，收到登錄階段或未建模封包多半是封包邊界錯位後的殘留解碼結果
            // （例如雜散 0x00 被誤判為 CreateCharacter）。單一封包異常不應直接踢斷會話，
            // 記錄警告後安全丟棄，交由解碼器重新對齊後續串流。
            if self.state == SessionState::InGame {
                warn!(
                    "⚠️ [{}] 遊戲中收到非預期封包，已安全丟棄: {:?}",
                    self.addr, packet
                );
                return Ok(());
            }
            error!(
                "🚫 [{}] 狀態 {:?} 不允許處理封包: {:?}",
                self.addr, self.state, packet
            );
            return Err(SessionError::Protocol(format!(
                "狀態 {:?} 不允許處理封包 {:?}",
                self.state, packet
            )));
        }

        match packet {
            UoPacket::Seed(seed) => {
                self.handle_seed(seed).await?;
            }
            UoPacket::LoginRequest { account, password } => {
                self.handle_login_request(&account, &password).await?;
            }
            UoPacket::ClientVersion { version } => match self.state {
                SessionState::Authenticating => {
                    self.client_version = parse_client_version(&version);
                    info!("📥 [{}] 收到客戶端版本: {}", self.addr, version);
                    let server_ip: [u8; 4] = if self.config.host == "0.0.0.0" {
                        [127, 0, 0, 1]
                    } else {
                        self.config
                            .host
                            .parse::<Ipv4Addr>()
                            .unwrap_or(Ipv4Addr::new(127, 0, 0, 1))
                            .octets()
                    };
                    self.framed
                        .send(UoPacket::ServerList {
                            servers: vec![(
                                self.config.name.clone(),
                                server_ip,
                                self.config.port,
                                self.config.timezone,
                            )],
                        })
                        .await?;
                    info!("📤 [{}] ServerList 已發送", self.addr);
                    self.transition_to(SessionState::SelectingServer)?;
                }
                SessionState::InGame => {
                    self.client_version = parse_client_version(&version);
                    debug!("📥 [{}] 遊戲中收到客戶端版本確認: {}", self.addr, version);
                }
                _ => {
                    warn!(
                        "⚠️ [{}] 在狀態 {:?} 收到 ClientVersion ({})，安全忽略",
                        self.addr, self.state, version
                    );
                }
            },
            UoPacket::Ping { seed } => {
                self.handle_poll_reply(seed).await?;
            }
            UoPacket::SelectServer { index } => {
                self.handle_select_server(index).await?;
            }
            UoPacket::CharactersList => {
                self.handle_characters_list().await?;
            }
            UoPacket::CreateCharacter {
                name,
                profession,
                gender_race: _,
                female,
                race,
                strength,
                dexterity,
                intelligence,
                skills,
                skin_hue,
                hair_style,
                hair_hue,
                facial_hair_style,
                facial_hair_hue,
                city_index,
                shirt_hue,
                pants_hue,
            } => match self.state {
                SessionState::CharSelect => {
                    self.handle_create_character(CreateCharacterParams {
                        name: &name,
                        profession,
                        female,
                        race,
                        strength,
                        dexterity,
                        intelligence,
                        skills: &skills,
                        skin_hue,
                        hair_style,
                        hair_hue,
                        facial_hair_style,
                        facial_hair_hue,
                        city_index,
                        shirt_hue,
                        pants_hue,
                    })
                    .await?;
                }
                _ => {
                    warn!(
                        "[{}] 在錯誤的狀態收到創建角色封包: {:?}",
                        self.addr, self.state
                    );
                }
            },
            UoPacket::SelectCharacter { name } => match self.state {
                SessionState::CharSelect => {
                    self.handle_select_character(&name).await?;
                }
                _ => {
                    warn!(
                        "[{}] 在錯誤的狀態收到選擇角色封包: {:?}",
                        self.addr, self.state
                    );
                }
            },
            UoPacket::DeleteCharacter {
                char_name,
                slot_index,
                client_ip,
            } => match self.state {
                SessionState::CharSelect => {
                    self.handle_delete_character(&char_name, slot_index, client_ip)
                        .await?;
                }
                _ => {
                    warn!(
                        "[{}] 在錯誤的狀態收到刪除角色封包: {:?}（char_name={}, slot_index={}）",
                        self.addr, self.state, char_name, slot_index
                    );
                }
            },
            UoPacket::PlayerMove {
                direction,
                sequence,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerMoveRequest {
                        session_id,
                        player_serial,
                        direction,
                        sequence,
                    });
                } else {
                    warn!(
                        "⚠️ [{}] 收到 PlayerMove (direction={}, sequence={})，會話尚未接入 ECS 橋接器或未選角，安全忽略",
                        self.addr, direction, sequence
                    );
                }
            }
            UoPacket::Attack { target_serial } => {
                info!(
                    "⚔️ [{}] 收到攻擊封包，目標序列號: {}",
                    self.addr, target_serial
                );
                self.handle_attack(target_serial).await?;
            }
            UoPacket::DoubleClick { serial } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerUseItem {
                        session_id,
                        player_serial,
                        item_serial: serial,
                    });
                }
            }
            UoPacket::PickUpItem { serial, amount } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.send_ecs_item_command(NetToEcsCommand::PlayerLiftItem {
                        session_id,
                        player_serial,
                        item_serial: serial,
                        amount,
                    })
                    .await;
                }
            }
            UoPacket::DropItem {
                serial,
                x,
                y,
                z,
                container,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.send_ecs_item_command(NetToEcsCommand::PlayerDropItem {
                        session_id,
                        player_serial,
                        item_serial: serial,
                        x,
                        y,
                        z,
                        container,
                    })
                    .await;
                }
            }
            UoPacket::EquipRequest {
                item_serial,
                layer,
                player_serial: target_serial,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerEquipItem {
                        session_id,
                        player_serial,
                        item_serial,
                        layer,
                        target_serial,
                    });
                }
            }
            UoPacket::Speech {
                speech_type,
                hue,
                font,
                text,
            } => {
                self.forward_speech(
                    speech_type,
                    hue,
                    font,
                    String::new(),
                    text,
                    Vec::new(),
                    false,
                );
            }
            UoPacket::UnicodeSpeech {
                speech_type,
                hue,
                font,
                language,
                text,
                keywords,
            } => {
                self.forward_speech(speech_type, hue, font, language, text, keywords, true);
            }
            UoPacket::GetPlayerStatus {
                request_type,
                serial,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerStatusQuery {
                        session_id,
                        player_serial,
                        request_type,
                        target_serial: serial,
                    });
                }
            }
            UoPacket::MobileNameRequest { serial } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerNameQuery {
                        session_id,
                        player_serial,
                        target_serial: serial,
                    });
                }
            }
            UoPacket::SingleClick { serial } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerSingleClick {
                        session_id,
                        player_serial,
                        target_serial: serial,
                    });
                }
            }
            UoPacket::MegaClilocRequest { serials } => {
                if !serials.is_empty()
                    && let (Some(session_id), Some(player_serial)) =
                        (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerMegaClilocQuery {
                        session_id,
                        player_serial,
                        target_serials: serials,
                    });
                }
            }
            UoPacket::WarMode { war } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerSetWarMode {
                        session_id,
                        player_serial,
                        war,
                    });
                }
            }
            UoPacket::CharProfileRequest {
                update,
                serial,
                text,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerProfileRequest {
                        session_id,
                        player_serial,
                        target_serial: serial,
                        update,
                        text,
                    });
                }
            }
            UoPacket::ExtendedCommand {
                subcommand,
                payload,
            } => {
                if self.state == SessionState::InGame {
                    if let (Some(session_id), Some(player_serial)) =
                        (self.session_id, self.player_serial)
                    {
                        self.try_send_ecs_command(NetToEcsCommand::PlayerExtendedCommand {
                            session_id,
                            player_serial,
                            subcommand,
                            payload,
                        });
                    }
                } else {
                    debug!(
                        "📥 [{}] 在狀態 {:?} 收到 ExtendedCommand (0x{:04X})，安全忽略",
                        self.addr, self.state, subcommand
                    );
                }
            }
            UoPacket::EncodedCommand {
                serial,
                subcommand,
                payload,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerEncodedCommand {
                        session_id,
                        player_serial,
                        serial,
                        subcommand,
                        payload,
                    });
                }
            }
            UoPacket::ChatCommand {
                language,
                command,
                body,
            } => {
                if self.state == SessionState::InGame {
                    if let (Some(session_id), Some(player_serial)) =
                        (self.session_id, self.player_serial)
                    {
                        self.try_send_ecs_command(NetToEcsCommand::PlayerChatCommand {
                            session_id,
                            player_serial,
                            language,
                            command,
                            body,
                        });
                    }
                } else {
                    debug!(
                        "📥 [{}] 在狀態 {:?} 收到 ChatCommand (0x{:04X})，安全忽略",
                        self.addr, self.state, command
                    );
                }
            }
            UoPacket::TargetRequest {
                cursor_target,
                cursor_id,
                cursor_flags,
                target_serial,
                x,
                y,
                z,
                graphic,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerTargetResponse {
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
                    });
                }
            }
            UoPacket::GumpResponse {
                serial,
                gump_id,
                button_id,
                switches,
                text_entries,
            } => {
                if self.state != SessionState::InGame {
                    warn!(
                        "⚠️ [{}] 在非 InGame 狀態 ({:?}) 收到 0xB1 GumpResponse，安全拒絕",
                        self.addr, self.state
                    );
                } else if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerGumpResponse {
                        session_id,
                        player_serial,
                        serial,
                        gump_id,
                        button_id,
                        switches,
                        text_entries,
                    });
                } else {
                    warn!(
                        "⚠️ [{}] 缺少會話或角色序列號，安全拒絕 0xB1 GumpResponse",
                        self.addr
                    );
                }
            }
            UoPacket::SkillLockUpdate {
                kind,
                skill_id,
                lock,
                ..
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerSkillLockUpdate {
                        session_id,
                        player_serial,
                        kind,
                        skill_id,
                        lock,
                    });
                }
            }
            UoPacket::TextCommand { cmd_type, args } => {
                self.handle_text_command(cmd_type, &args);
            }
            UoPacket::HelpRequest => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerHelpRequest {
                        session_id,
                        player_serial,
                    });
                } else {
                    let serial = self.player_serial.unwrap_or(0x0000_0001);
                    self.framed
                        .send(UoPacket::GenericGump {
                            serial,
                            gump_id: 0x4845_4C50,
                            x: 120,
                            y: 100,
                            layout: "{ page 0 }{ resizepic 0 0 9200 380 260 }{ htmlgump 20 18 340 28 0 0 0 }{ htmlgump 20 52 340 160 1 1 1 }{ button 160 222 247 248 1 0 0 }".to_string(),
                            text_lines: vec![
                                "<CENTER>Help</CENTER>".to_string(),
                                "Welcome to ArdorUO!<BR>Double-click character for Paperdoll, backpack for Inventory.".to_string(),
                            ],
                        })
                        .await?;
                }
            }
            UoPacket::BuyItems {
                vendor_serial,
                items,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerBuyItems {
                        session_id,
                        player_serial,
                        vendor_serial,
                        items,
                    });
                }
            }
            UoPacket::SellItems {
                vendor_serial,
                items,
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerSellItems {
                        session_id,
                        player_serial,
                        vendor_serial,
                        items,
                    });
                }
            }
            UoPacket::SecureTrade {
                action,
                serial,
                first_container,
                second_container,
                ..
            } => {
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::PlayerSecureTrade {
                        session_id,
                        player_serial,
                        action,
                        serial,
                        first_container,
                        second_container,
                    });
                }
            }
            UoPacket::DisconnectNotification => {
                self.handle_logout("DisconnectNotification (0x01)").await?;
            }
            UoPacket::LogoutRequest => {
                self.handle_logout("LogoutRequest (0xD1)").await?;
            }
            other => {
                warn!(
                    "⚠️ [{}] 收到尚未實作處理的封包 {:?}（狀態: {:?}），安全忽略",
                    self.addr, other, self.state
                );
            }
        }

        if self.is_active() {
            self.update_activity();
        }

        Ok(())
    }

    /// 處理入站 `0x12` 文字指令：解析子命令與參數並派發為 ECS 命令。
    /// 畸形參數或非法會話狀態安全丟棄並僅記錄 `warn!`，不會 Panic。
    fn handle_text_command(&self, cmd_type: u8, args: &str) {
        if self.state != SessionState::InGame {
            warn!(
                "⚠️ [{}] 在非 InGame 狀態 ({:?}) 收到 0x12 文字指令 0x{:02X}，安全拒絕",
                self.addr, self.state, cmd_type
            );
            return;
        }
        match cmd_type {
            TEXT_CMD_USE_SKILL => {
                let Some(skill_id) = parse_text_command_u16(args) else {
                    warn!(
                        "⚠️ [{}] 丟棄非法 0x12 藍色技能按鈕參數：{:?}",
                        self.addr, args
                    );
                    return;
                };
                if skill_id >= UO_STANDARD_SKILL_COUNT as u16 {
                    warn!(
                        "⚠️ [{}] 丟棄超出範圍的 0x12 技能 ID：{}（上限 {}）",
                        self.addr, skill_id, UO_STANDARD_SKILL_COUNT as u16
                    );
                    return;
                }
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::UseActiveSkill {
                        session_id,
                        player_serial,
                        skill_id,
                    });
                    debug!(
                        "👆 [{}] 派發 0x12/0x24 藍色技能按鈕：skill_id={} 會話={}",
                        self.addr, skill_id, session_id
                    );
                }
            }
            TEXT_CMD_CAST_SPELL => {
                let Some(spell_id) = crate::network::codec::parse_text_command_u16(args) else {
                    warn!("⚠️ [{}] 丟棄非法 0x12 巨集施法參數：{:?}", self.addr, args);
                    return;
                };
                if spell_id == 0 || spell_id > MAX_SPELL_ID {
                    warn!(
                        "⚠️ [{}] 丟棄超出範圍的 0x12 法術 ID：{}（上限 {}）",
                        self.addr, spell_id, MAX_SPELL_ID
                    );
                    return;
                }
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::CastSpellReq {
                        session_id,
                        player_serial,
                        spell_id,
                    });
                    debug!(
                        "✨ [{}] 派發 0x12/0x56 巨集施法：spell_id={} 會話={}",
                        self.addr, spell_id, session_id
                    );
                }
            }
            TEXT_CMD_CAST_SPELL_FROM_BOOK => {
                // ClassicUO `Send_CastSpellFromBook`：`<spell_id> <book_serial>`。
                // 只取法術 ID；書本序列號用於驗證「法術書是否持有該法術」，目前交由施法引擎
                // 以技能／法術表檢核。**此子命令絕不可解讀為開啟法術書**，否則每次從書中
                // 施法都會重送 0x24 而 Dispose 重建 SpellbookGump（翻頁被強制重置）。
                let Some(spell_id) = crate::network::codec::parse_text_command_u16(args) else {
                    warn!(
                        "⚠️ [{}] 丟棄非法 0x12/0x27 書本施法參數：{:?}",
                        self.addr, args
                    );
                    return;
                };
                if spell_id == 0 || spell_id > MAX_SPELL_ID {
                    warn!(
                        "⚠️ [{}] 丟棄超出範圍的 0x12/0x27 法術 ID：{}（上限 {}）",
                        self.addr, spell_id, MAX_SPELL_ID
                    );
                    return;
                }
                if let (Some(session_id), Some(player_serial)) =
                    (self.session_id, self.player_serial)
                {
                    self.try_send_ecs_command(NetToEcsCommand::CastSpellReq {
                        session_id,
                        player_serial,
                        spell_id,
                    });
                    debug!(
                        "📖 [{}] 派發 0x12/0x27 從法術書施法：spell_id={} 會話={}",
                        self.addr, spell_id, session_id
                    );
                }
            }
            TEXT_CMD_OPEN_SPELLBOOK => {
                let (Some(session_id), Some(player_serial)) = (self.session_id, self.player_serial)
                else {
                    warn!(
                        "⚠️ [{}] 缺少會話或角色序列號，安全拒絕 0x12/0x43 開啟法術書請求",
                        self.addr
                    );
                    return;
                };
                self.try_send_ecs_command(NetToEcsCommand::OpenSpellbook {
                    session_id,
                    player_serial,
                });
                debug!(
                    "📖 [{}] 派發 0x12/0x43 開啟法術書請求：會話={} serial=0x{:08X}",
                    self.addr, session_id, player_serial
                );
            }
            TEXT_CMD_VIRTUE => {
                // [待確認規格] 0x12/0xF4 美德請求：允許空白或可選短參數，拒絕過長或含控制字元之異常參數
                if args.chars().count() > MAX_TEXT_COMMAND_CHARS
                    || args.chars().any(|c| c.is_control())
                {
                    warn!(
                        "⚠️ [{}] 丟棄非法 0x12/0xF4 美德請求參數：{:?}",
                        self.addr, args
                    );
                    return;
                }
                let (Some(session_id), Some(player_serial)) = (self.session_id, self.player_serial)
                else {
                    warn!(
                        "⚠️ [{}] 缺少會話或角色序列號，安全拒絕 0x12/0xF4 美德請求",
                        self.addr
                    );
                    return;
                };
                self.try_send_ecs_command(NetToEcsCommand::OpenVirtueGump {
                    session_id,
                    player_serial,
                });
                debug!(
                    "🕊️ [{}] 派發 0x12/0xF4 開啟美德面板請求：會話={} serial=0x{:08X}",
                    self.addr, session_id, player_serial
                );
            }
            other => {
                warn!(
                    "⚠️ [{}] 收到未知 0x12 文字指令子命令 0x{:02X}，安全忽略",
                    self.addr, other
                );
            }
        }
    }

    async fn handle_seed(&mut self, seed: u32) -> Result<(), SessionError> {
        info!("🌱 [{}] 收到 Seed: 0x{:08X}", self.addr, seed);
        Ok(())
    }

    async fn handle_login_request(
        &mut self,
        account: &str,
        password: &str,
    ) -> Result<(), SessionError> {
        let account_owned = account.to_string();
        let password_owned = password.to_string();
        let ip_owned = self.addr.ip().to_string();
        let store = Arc::clone(&self.account_store);

        let auth_result = tokio::task::spawn_blocking(move || {
            store.authenticate(&account_owned, &password_owned, &ip_owned)
        })
        .await
        .unwrap_or_else(|e| Err(PersistenceError::Custom(format!("阻塞認證任務失敗: {}", e))));

        match auth_result {
            Ok(account_data) => {
                info!("✅ 帳號 {} 驗證通過，發送 VersionOk", account);
                self.account = Some(account.to_string());
                self.access_level = access_level_from_account(account_data.access_level);

                self.framed.send(UoPacket::VersionOk).await?;
                info!("📤 [Session] VersionOk 已發送，等待客戶端版本");

                self.transition_to(SessionState::Authenticating)?;
                Ok(())
            }
            Err(ref e) if e.is_not_found() => {
                if self.config.auto_register {
                    info!("👤 帳號 {} 不存在，觸發自動註冊並成功持久化！", account);
                    enum AutoRegOutcome {
                        Authenticated,
                        PostAuthFailed(PersistenceError),
                        RegisterFailed(PersistenceError),
                    }

                    let store = Arc::clone(&self.account_store);
                    let account_owned = account.to_string();
                    let password_owned = password.to_string();
                    let ip_owned = self.addr.ip().to_string();

                    let reg_outcome = tokio::task::spawn_blocking(move || {
                        match store.auto_register_account(&account_owned, &password_owned) {
                            Ok(_) => {
                                match store.authenticate(&account_owned, &password_owned, &ip_owned)
                                {
                                    Ok(_) => AutoRegOutcome::Authenticated,
                                    Err(auth_err) => AutoRegOutcome::PostAuthFailed(auth_err),
                                }
                            }
                            Err(reg_err) => AutoRegOutcome::RegisterFailed(reg_err),
                        }
                    })
                    .await
                    .unwrap_or_else(|e| {
                        AutoRegOutcome::RegisterFailed(PersistenceError::Custom(format!(
                            "阻塞自動註冊任務失敗: {}",
                            e
                        )))
                    });

                    match reg_outcome {
                        AutoRegOutcome::Authenticated => {
                            self.account = Some(account.to_string());
                            self.framed.send(UoPacket::VersionOk).await?;
                            self.transition_to(SessionState::Authenticating)?;
                            Ok(())
                        }
                        AutoRegOutcome::PostAuthFailed(auth_err) => {
                            error!("自動註冊後驗證異常: {}", auth_err);
                            self.framed
                                .send(UoPacket::LoginRejection { reason: 0 })
                                .await?;
                            self.transition_to(SessionState::Disconnected)?;
                            Ok(())
                        }
                        AutoRegOutcome::RegisterFailed(reg_err) => {
                            error!("自動註冊失敗: {}", reg_err);
                            self.framed
                                .send(UoPacket::LoginRejection { reason: 0 })
                                .await?;
                            self.transition_to(SessionState::Disconnected)?;
                            Ok(())
                        }
                    }
                } else {
                    warn!(
                        "❌ 帳號 {} 嘗試登入但不存在，自動註冊已禁用，拒絕連線！",
                        account
                    );
                    self.framed
                        .send(UoPacket::LoginRejection { reason: 0 })
                        .await?;
                    self.transition_to(SessionState::Disconnected)?;
                    Ok(())
                }
            }
            Err(e) => {
                info!("🚫 帳號 {} 驗證失敗: {}", account, e);
                self.framed
                    .send(UoPacket::LoginRejection { reason: 0 })
                    .await?;
                self.transition_to(SessionState::Disconnected)?;
                Ok(())
            }
        }
    }

    async fn handle_poll_reply(&mut self, seed: u8) -> Result<(), SessionError> {
        debug!("📥 [{}] 收到 PollReply, seed: {}", self.addr, seed);
        if let Some(session_id) = self.session_id {
            self.try_send_ecs_command(NetToEcsCommand::Ping { session_id, seed });
        }
        Ok(())
    }

    /// 將玩家語音請求轉發至 ECS（空字串直接丟棄；未接入 ECS 時安全忽略）
    fn forward_speech(
        &mut self,
        speech_type: u8,
        hue: u16,
        font: u16,
        language: String,
        text: String,
        keywords: Vec<u16>,
        unicode: bool,
    ) {
        if text.trim().is_empty() && keywords.is_empty() {
            return;
        }
        if let (Some(session_id), Some(speaker_serial)) = (self.session_id, self.player_serial) {
            self.try_send_ecs_command(NetToEcsCommand::PlayerSpeech {
                session_id,
                speaker_serial,
                speech_type,
                hue,
                font,
                language,
                text,
                keywords,
                unicode,
            });
        } else {
            warn!(
                "⚠️ [{}] 收到語音封包但會話尚未接入 ECS，安全忽略",
                self.addr
            );
        }
    }

    async fn handle_attack(&mut self, target_serial: u32) -> Result<(), SessionError> {
        info!(
            "⚔️ [{}] 處理攻擊請求，目標序列號: {}",
            self.addr, target_serial
        );

        let attacker_entity = self
            .player_entity_id
            .map(Entity::from_bits)
            .unwrap_or_else(|| Entity::from_bits(1));
        let target_entity = Entity::from_bits(target_serial as u64);

        info!("⚔️ 攻擊命令: {:?} -> {:?}", attacker_entity, target_entity);

        if let (Some(session_id), Some(attacker_serial)) = (self.session_id, self.player_serial) {
            self.try_send_ecs_command(NetToEcsCommand::PlayerAttackRequest {
                session_id,
                attacker_serial,
                target_serial,
            });
        }

        Ok(())
    }

    /// 從 `AccountStore` 讀取目前登入帳號的未刪除角色清單
    async fn load_account_characters(&self) -> Result<Vec<CharacterData>, SessionError> {
        let account_name = self
            .account
            .clone()
            .ok_or_else(|| SessionError::Protocol("尚未登入帳號，無法讀取角色清單".to_string()))?;
        let store = Arc::clone(&self.account_store);

        let characters =
            tokio::task::spawn_blocking(move || store.get_characters(&account_name, false))
                .await
                .map_err(|e| SessionError::Protocol(format!("阻塞讀取角色清單失敗: {}", e)))?
                .map_err(|e| SessionError::Protocol(format!("讀取角色清單失敗: {}", e)))?;

        Ok(characters.into_iter().filter(|c| !c.deleted).collect())
    }

    /// 將持久化 `entity_id` 安全換算為 UO Mobile 合法網路序列號（`1..=MAX_MOBILE_SERIAL`）
    fn serial_from_entity_id(entity_id: u64) -> u32 {
        if entity_id >= 1 && entity_id <= u64::from(Self::MAX_MOBILE_SERIAL) {
            entity_id as u32
        } else {
            let folded = ((entity_id ^ (entity_id >> 32)) as u32) & Self::MAX_MOBILE_SERIAL;
            if folded == 0 { 1 } else { folded }
        }
    }

    /// 為新創角色分配在目前帳號內不碰撞且落於合法 serial 範圍的 `entity_id`
    fn allocate_character_entity_id(existing: &[CharacterData], name: &str) -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        let name_hash = name.as_bytes().iter().fold(5381u64, |acc, &b| {
            acc.wrapping_mul(33).wrapping_add(b as u64)
        });

        let mut candidate = Self::serial_from_entity_id(now ^ name_hash);
        while existing.iter().any(|c| {
            Self::serial_from_entity_id(c.entity_id) == candidate
                || c.entity_id == u64::from(candidate)
        }) {
            candidate = if candidate >= Self::MAX_MOBILE_SERIAL {
                1
            } else {
                candidate + 1
            };
        }

        u64::from(candidate)
    }

    /// 安全解析地圖維度（委派共用橋接器維度表，若 `map_id` 越界則回退至 Map 0）
    fn resolve_map_dimensions(map_id: u8) -> (u8, u16, u16) {
        resolve_map_dimensions(map_id)
    }

    /// 將新角色初始位置、屬性、技能與外觀組件持久化至 `EntityStore`（若已配置）
    async fn save_initial_character_entity(
        &self,
        account_name: &str,
        character: &CharacterData,
        serial: u32,
        spawn: SpawnLocation,
        profile: &PlayerInitProfile,
    ) {
        let Some(store) = self.entity_store.as_ref().map(Arc::clone) else {
            return;
        };

        let account_owned = account_name.to_string();
        let char_name = character.name.clone();
        let entity_id = character.entity_id;
        let profile_owned = profile.clone();

        let save_res = tokio::task::spawn_blocking(move || {
            let mut world = World::new();
            let mut player = Player::with_creation_stats(
                &account_owned,
                &char_name,
                serial,
                profile_owned.strength,
                profile_owned.dexterity,
                profile_owned.intelligence,
                profile_owned.skills.clone(),
            );
            player.hit_points = profile_owned.hit_points;
            player.max_hit_points = profile_owned.max_hit_points;
            player.stamina = profile_owned.stamina;
            player.max_stamina = profile_owned.max_stamina;
            player.mana = profile_owned.mana;
            player.max_mana = profile_owned.max_mana;
            player.backpack_capacity = profile_owned.max_weight;

            let combat_stats = CombatStats {
                strength: profile_owned.strength,
                dexterity: profile_owned.dexterity,
                intelligence: profile_owned.intelligence,
                hit_points: profile_owned.hit_points,
                max_hit_points: profile_owned.max_hit_points,
                mana: profile_owned.mana,
                max_mana: profile_owned.max_mana,
                stamina: profile_owned.stamina,
                max_stamina: profile_owned.max_stamina,
                ..Default::default()
            };
            let inventory = Inventory::new(125, profile_owned.max_weight);
            let skill_set = build_skill_set(&profile_owned.skills);

            let ecs_entity = world
                .spawn((
                    Transform::new(
                        Vec3::new(
                            f32::from(spawn.x),
                            f32::from(spawn.y),
                            f32::from(spawn.z as i16),
                        ),
                        spawn.map_id,
                        spawn.facing,
                    ),
                    player,
                    combat_stats,
                    inventory,
                    skill_set,
                    AccessControl::new(profile_owned.access_level),
                    profile_owned.appearance,
                ))
                .id();

            let Some(mut snapshot) = store.snapshot_entity(ecs_entity, &world) else {
                return Err(PersistenceError::Custom(
                    "擷取新角色初始實體快照失敗".to_string(),
                ));
            };
            snapshot.entity_id = entity_id;
            store.save_entity_data(&snapshot)
        })
        .await;

        match save_res {
            Ok(Ok(())) => {
                debug!(
                    "💾 [{}] 已保存角色 {} 初始出生位置 ({}, {}, {}, map={})",
                    self.addr, character.name, spawn.x, spawn.y, spawn.z, spawn.map_id
                );
            }
            Ok(Err(e)) => {
                warn!(
                    "⚠️ [{}] 保存角色 {} 初始位置失敗（將繼續登入流程）: {}",
                    self.addr, character.name, e
                );
            }
            Err(e) => {
                warn!(
                    "⚠️ [{}] 阻塞保存角色 {} 初始位置任務失敗: {}",
                    self.addr, character.name, e
                );
            }
        }
    }

    /// 自 `EntityStore` 讀取角色已儲存的出生／最後位置與完整角色屬性、技能與外觀；無記錄時安全回退預設值
    async fn load_character_profile(
        &self,
        character: &CharacterData,
    ) -> (SpawnLocation, PlayerInitProfile) {
        let Some(store) = self.entity_store.as_ref().map(Arc::clone) else {
            return (SpawnLocation::DEFAULT_BRITAIN, PlayerInitProfile::default());
        };

        let entity_id = character.entity_id;
        let char_name = character.name.clone();

        let load_res = tokio::task::spawn_blocking(move || {
            let mut world = World::new();
            let ecs_entity = store.load_entity(entity_id, &mut world)?;
            let transform = world.get::<Transform>(ecs_entity).cloned();
            let player = world.get::<Player>(ecs_entity).cloned();
            let stats = world.get::<CombatStats>(ecs_entity).cloned();
            let inventory = world.get::<Inventory>(ecs_entity).cloned();
            let skill_set = world.get::<SkillSet>(ecs_entity).cloned();
            let appearance = world.get::<CharacterAppearance>(ecs_entity).copied();
            let items = world.get::<PersistedPlayerItems>(ecs_entity).cloned();
            let profile_body = world
                .get::<PlayerProfile>(ecs_entity)
                .map(|p| p.body.clone());
            let access_control = world.get::<AccessControl>(ecs_entity).copied();
            Ok::<_, PersistenceError>((
                transform,
                player,
                stats,
                inventory,
                skill_set,
                appearance,
                items,
                profile_body,
                access_control,
            ))
        })
        .await;

        let (spawn, mut profile) = match load_res {
            Ok(Ok((
                maybe_transform,
                maybe_player,
                maybe_stats,
                maybe_inv,
                maybe_skills,
                maybe_app,
                maybe_items,
                maybe_profile_body,
                maybe_access_control,
            ))) => {
                let spawn = match maybe_transform {
                    Some(transform) => {
                        let x = transform.position.x.clamp(0.0, f32::from(u16::MAX)).round() as u16;
                        let y = transform.position.y.clamp(0.0, f32::from(u16::MAX)).round() as u16;
                        let z_signed = transform
                            .position
                            .z
                            .clamp(f32::from(i16::MIN), f32::from(i16::MAX))
                            .round() as i16;
                        let (valid_map_id, _, _) = Self::resolve_map_dimensions(transform.map_id);
                        SpawnLocation {
                            x,
                            y,
                            z: z_signed as u16,
                            map_id: valid_map_id,
                            facing: transform.facing & 0x07,
                        }
                    }
                    None => {
                        info!(
                            "ℹ️ [{}] 角色 {} 實體 {} 缺少 Transform 組件，回退至預設出生點",
                            self.addr, char_name, entity_id
                        );
                        SpawnLocation::DEFAULT_BRITAIN
                    }
                };

                let strength = maybe_stats
                    .as_ref()
                    .map(|s| s.strength)
                    .or_else(|| maybe_player.as_ref().map(|p| p.strength))
                    .unwrap_or(10);
                let dexterity = maybe_stats
                    .as_ref()
                    .map(|s| s.dexterity)
                    .or_else(|| maybe_player.as_ref().map(|p| p.dexterity))
                    .unwrap_or(10);
                let intelligence = maybe_stats
                    .as_ref()
                    .map(|s| s.intelligence)
                    .or_else(|| maybe_player.as_ref().map(|p| p.intelligence))
                    .unwrap_or(10);

                let (hit_points, max_hit_points, stamina, max_stamina, mana, max_mana) =
                    if let Some(stats) = maybe_stats.as_ref() {
                        (
                            stats.hit_points,
                            stats.max_hit_points,
                            stats.stamina,
                            stats.max_stamina,
                            stats.mana,
                            stats.max_mana,
                        )
                    } else if let Some(player) = maybe_player.as_ref() {
                        (
                            player.hit_points,
                            player.max_hit_points,
                            player.stamina,
                            player.max_stamina,
                            player.mana,
                            player.max_mana,
                        )
                    } else {
                        let def = PlayerInitProfile::from_creation(
                            strength,
                            dexterity,
                            intelligence,
                            Vec::new(),
                            CharacterAppearance::default(),
                        );
                        (
                            def.hit_points,
                            def.max_hit_points,
                            def.stamina,
                            def.max_stamina,
                            def.mana,
                            def.max_mana,
                        )
                    };

                let max_weight = maybe_inv
                    .as_ref()
                    .map(|inv| inv.max_weight)
                    .unwrap_or_else(|| calculate_max_weight(strength));

                let skills =
                    if let Some(skill_set) = maybe_skills.filter(|ss| !ss.skills.is_empty()) {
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
                    } else {
                        maybe_player
                            .as_ref()
                            .map(|p| p.skills.clone())
                            .unwrap_or_default()
                    };

                let appearance = maybe_app.unwrap_or_default();
                let profile = PlayerInitProfile {
                    strength,
                    dexterity,
                    intelligence,
                    hit_points,
                    max_hit_points,
                    stamina,
                    max_stamina,
                    mana,
                    max_mana,
                    max_weight,
                    skills,
                    appearance,
                    items: maybe_items,
                    profile_body: maybe_profile_body,
                    tithing_points: maybe_player
                        .as_ref()
                        .map(|p| p.tithing_points())
                        .unwrap_or(0),
                    karma: maybe_player.as_ref().map(|p| p.karma()).unwrap_or(0),
                    fame: maybe_player.as_ref().map(|p| p.fame()).unwrap_or(0),
                    // 權限以帳號為準；角色旗標沿用上次存檔（缺存檔時預設關閉）
                    access_level: self.access_level,
                    is_invulnerable: maybe_access_control
                        .map(|access| access.is_invulnerable)
                        .unwrap_or(false),
                    is_hidden: maybe_access_control
                        .map(|access| access.is_hidden)
                        .unwrap_or(false),
                };

                (spawn, profile)
            }
            Ok(Err(e)) if e.is_not_found() => {
                info!(
                    "ℹ️ [{}] 角色 {} 尚無實體位置存檔，使用預設出生點 Britain",
                    self.addr, char_name
                );
                (SpawnLocation::DEFAULT_BRITAIN, PlayerInitProfile::default())
            }
            Ok(Err(e)) => {
                warn!(
                    "⚠️ [{}] 載入角色 {} 位置存檔失敗，回退至預設出生點: {}",
                    self.addr, char_name, e
                );
                (SpawnLocation::DEFAULT_BRITAIN, PlayerInitProfile::default())
            }
            Err(e) => {
                warn!(
                    "⚠️ [{}] 阻塞載入角色 {} 位置任務失敗，回退至預設出生點: {}",
                    self.addr, char_name, e
                );
                (SpawnLocation::DEFAULT_BRITAIN, PlayerInitProfile::default())
            }
        };

        // 帳號權限一律以記憶體登入狀態覆蓋（含無存檔回退路徑），避免 GM 因缺少存檔降級
        profile.access_level = self.access_level;
        (spawn, profile)
    }

    async fn handle_select_server(&mut self, index: u16) -> Result<(), SessionError> {
        info!("🎮 玩家選擇了伺服器索引: {}，進入角色選擇", index);

        let characters = self.load_account_characters().await?;
        let character_names: Vec<String> = characters.into_iter().map(|c| c.name).collect();
        let char_count = character_names.len();

        // 先送功能旗標 (0xB9) 再送角色／起始城市列表 (0xA9)，
        // 確保 ClassicUO 建構選角／創角 UI 時已具備完整資料片與多槽位權限
        self.framed.send(UoPacket::Features).await?;
        info!("📤 [{}] Features (0xB9) 已發送", self.addr);

        self.framed
            .send(UoPacket::CharactersListResponse {
                characters: character_names,
            })
            .await?;
        info!(
            "📤 [{}] CharactersList (0xA9) 已發送（{} 位角色）",
            self.addr, char_count
        );

        self.framed
            .send(UoPacket::MapIndexes {
                indexes: vec![0, 1, 2, 3, 4, 5],
                current_map: 0,
            })
            .await?;
        info!(
            "📤 [{}] MapIndexes (0xBF 0x08) 已發送，激活 6 張地圖",
            self.addr
        );

        self.framed.send(UoPacket::CityList).await?;
        info!("📤 [{}] CityList (0xAC) 已發送", self.addr);

        self.transition_to(SessionState::CharSelect)?;

        Ok(())
    }

    async fn handle_characters_list(&mut self) -> Result<(), SessionError> {
        info!("📜 [{}] 處理角色列表請求", self.addr);

        let characters = self.load_account_characters().await?;
        let character_names: Vec<String> = characters.into_iter().map(|c| c.name).collect();

        self.framed
            .send(UoPacket::CharactersListResponse {
                characters: character_names,
            })
            .await?;
        self.framed.send(UoPacket::CityList).await?;

        Ok(())
    }

    /// 刪除角色後單次重讀剩餘角色清單，依序下發 `0xA9` + `0xAC` + `0x86`
    async fn send_character_list_after_delete(&mut self) -> Result<(), SessionError> {
        let characters = self.load_account_characters().await?;
        let character_names: Vec<String> = characters.into_iter().map(|c| c.name).collect();
        let remaining_count = character_names.len();

        self.framed
            .send(UoPacket::CharactersListResponse {
                characters: character_names.clone(),
            })
            .await?;
        self.framed.send(UoPacket::CityList).await?;
        self.framed
            .send(UoPacket::CharacterListUpdate {
                characters: character_names,
            })
            .await?;

        info!(
            "📤 [{}] 已下發刪角後刷新序列 0xA9 + 0xAC + 0x86（剩餘 {} 位角色）",
            self.addr, remaining_count
        );

        Ok(())
    }

    /// 處理客戶端刪除角色請求（0x83），刪除後重新下發角色與城市列表
    async fn handle_delete_character(
        &mut self,
        char_name: &str,
        slot_index: u8,
        client_ip: [u8; 4],
    ) -> Result<(), SessionError> {
        let name = char_name.trim();
        info!(
            "🗑️ [{}] 收到刪除角色請求: name='{}', slot={}, client_ip={:?}",
            self.addr, name, slot_index, client_ip
        );

        let account_name = self
            .account
            .clone()
            .ok_or_else(|| SessionError::Protocol("尚未登入帳號，無法刪除角色".to_string()))?;

        // 以帳號角色清單驗證角色歸屬（清單本身已過濾 deleted）
        let characters = self.load_account_characters().await?;

        // ClassicUO 刪除角色時常送出空名稱，僅帶 slot_index；
        // 此時以目前角色列表索引定位，非空名稱則優先以名稱精確比對。
        let delete_name = if name.is_empty() {
            characters
                .get(slot_index as usize)
                .map(|character| character.name.clone())
        } else {
            match characters.iter().position(|c| c.name == name) {
                Some(position) => {
                    if position != slot_index as usize {
                        warn!(
                            "⚠️ [{}] 刪除角色槽位不一致（client slot={}, server slot={}），以角色名稱 '{}' 為準",
                            self.addr, slot_index, position, name
                        );
                    }
                    Some(name.to_string())
                }
                None => None,
            }
        };

        let Some(delete_name) = delete_name else {
            warn!(
                "🚫 [{}] 刪除角色失敗：name='{}', slot={} 無法對應目前帳號的角色列表，僅刷新列表",
                self.addr, name, slot_index
            );
            self.send_character_list_after_delete().await?;
            return Ok(());
        };
        let delete_name_log = delete_name.clone();

        let store = Arc::clone(&self.account_store);
        tokio::task::spawn_blocking(move || store.delete_character(&account_name, &delete_name))
            .await
            .map_err(|e| SessionError::Protocol(format!("阻塞刪除角色失敗: {}", e)))?
            .map_err(|e| SessionError::Protocol(format!("刪除角色失敗: {}", e)))?;

        info!(
            "✅ [{}] 角色 '{}'（slot={}, name='{}'）已從持久化儲存刪除",
            self.addr, delete_name_log, slot_index, name
        );

        // 重新載入並下發 0xA9 + 0xAC + 0x86，讓 ClassicUO 關閉刪除視窗並即時刷新角色列表
        self.send_character_list_after_delete().await?;
        Ok(())
    }

    async fn handle_select_character(&mut self, name: &str) -> Result<(), SessionError> {
        info!(
            "👤 [{}] 玩家選擇角色: {}，驗證並載入角色資料",
            self.addr, name
        );

        let characters = self.load_account_characters().await?;
        let Some(character) = characters.into_iter().find(|c| c.name == name) else {
            warn!("🚫 [{}] 嘗試選擇不存在或已刪除的角色: {}", self.addr, name);
            return Err(SessionError::Protocol(format!(
                "角色 '{}' 不存在或已刪除",
                name
            )));
        };

        let serial = Self::serial_from_entity_id(character.entity_id);
        let (spawn, profile) = self.load_character_profile(&character).await;
        let body_type = profile.appearance.body_type;

        self.player_serial = Some(serial);
        self.player_entity_id = Some(character.entity_id);
        self.character_name = Some(character.name.clone());
        self.entered_world_at = Some(Instant::now());

        info!(
            "✅ [{}] 已載入角色 {} (entity_id={}, serial=0x{:08X}, pos=({}, {}, {}), map={}, body=0x{:04X})",
            self.addr,
            character.name,
            character.entity_id,
            serial,
            spawn.x,
            spawn.y,
            spawn.z,
            spawn.map_id,
            body_type
        );

        if let (Some(session_id), Some(account)) = (self.session_id, self.account.clone()) {
            self.transition_to(SessionState::InGame)?;
            let delivered = self
                .send_ecs_command_with_timeout(NetToEcsCommand::PlayerEnterWorld {
                    session_id,
                    account,
                    character_name: character.name,
                    player_serial: serial,
                    player_entity_id: character.entity_id,
                    x: spawn.x,
                    y: spawn.y,
                    z: (spawn.z as i16).clamp(i8::MIN as i16, i8::MAX as i16) as i8,
                    map_id: spawn.map_id,
                    facing: spawn.facing,
                    profile: Box::new(profile),
                })
                .await;
            if !delivered {
                // ECS 通道關閉或背壓逾時：改由網路層直接送出登錄序列，避免客戶端卡在選角畫面
                warn!(
                    "⚠️ [{}] PlayerEnterWorld 未送達 ECS，回退至直接登錄序列",
                    self.addr
                );
                self.send_login_sequence(spawn, body_type).await?;
            }
        } else {
            self.send_login_sequence(spawn, body_type).await?;
            self.transition_to(SessionState::InGame)?;
        }

        Ok(())
    }

    async fn handle_create_character(
        &mut self,
        params: CreateCharacterParams<'_>,
    ) -> Result<(), SessionError> {
        info!(
            "✨ [{}] 創建新角色: {}, city_index={}, race={}, female={}, prof={}, stats=({}/{}/{})",
            self.addr,
            params.name,
            params.city_index,
            params.race,
            params.female,
            params.profession,
            params.strength,
            params.dexterity,
            params.intelligence
        );

        let account_name = self
            .account
            .clone()
            .ok_or_else(|| SessionError::Protocol("尚未登入帳號，無法建立角色".to_string()))?;

        let store = Arc::clone(&self.account_store);
        let account_for_db = account_name.clone();
        let char_name = params.name.to_string();
        let create_result = tokio::task::spawn_blocking(move || {
            let existing = store
                .get_characters(&account_for_db, true)
                .unwrap_or_default();
            let entity_id = Self::allocate_character_entity_id(&existing, &char_name);
            store.create_character(&account_for_db, &char_name, entity_id)
        })
        .await;

        let created_character = match create_result {
            Ok(Ok(character)) => {
                info!(
                    "✅ 角色 {} 已持久化 (entity_id={})",
                    character.name, character.entity_id
                );
                Some(character)
            }
            Ok(Err(e)) => {
                warn!("⚠️ 角色持久化失敗: {}", e);
                None
            }
            Err(e) => {
                error!("❌ 角色建立阻塞任務失敗: {}", e);
                None
            }
        };

        // 注意：ClassicUO 的 0x2D 為 MobileAttributes（固定 17 bytes），
        // 並非「創角完成」通知；在此發送短封包會造成串流錯位，
        // 使後續 0xBD/0xB9/0x1B 無法解析、客戶端卡在 "Creating character..."。
        // 正確流程為：創角成功後直接送進入世界序列（0x1B → … → 0x55）。
        let Some(character) = created_character else {
            // 創角失敗時客戶端無對應封包可解除 Loading，只能關閉連線
            // （與 ServUO 的 state.Dispose() 行為一致）。
            return Err(SessionError::Protocol("角色建立失敗，關閉連線".to_string()));
        };

        let serial = Self::serial_from_entity_id(character.entity_id);
        let spawn = SpawnLocation::from_starting_city(params.city_index, params.race);
        let appearance = CharacterAppearance {
            female: params.female,
            race: params.race,
            body_type: CharacterAppearance::body_type_for(params.race, params.female),
            skin_hue: params.skin_hue,
            hair_style: params.hair_style,
            hair_hue: params.hair_hue,
            facial_hair_style: params.facial_hair_style,
            facial_hair_hue: params.facial_hair_hue,
            profession: params.profession,
            shirt_hue: params.shirt_hue,
            pants_hue: params.pants_hue,
        };
        let resolved_skills = resolve_initial_skills(params.profession, params.skills);
        let mut profile = PlayerInitProfile::from_creation(
            u16::from(params.strength),
            u16::from(params.dexterity),
            u16::from(params.intelligence),
            resolved_skills,
            appearance,
        );
        profile.access_level = self.access_level;
        let body_type = profile.appearance.body_type;

        self.player_serial = Some(serial);
        self.player_entity_id = Some(character.entity_id);
        self.character_name = Some(character.name.clone());
        self.entered_world_at = Some(Instant::now());

        self.save_initial_character_entity(&account_name, &character, serial, spawn, &profile)
            .await;

        if let (Some(session_id), Some(account)) = (self.session_id, self.account.clone()) {
            self.transition_to(SessionState::InGame)?;
            let delivered = self
                .send_ecs_command_with_timeout(NetToEcsCommand::PlayerEnterWorld {
                    session_id,
                    account,
                    character_name: character.name,
                    player_serial: serial,
                    player_entity_id: character.entity_id,
                    x: spawn.x,
                    y: spawn.y,
                    z: (spawn.z as i16).clamp(i8::MIN as i16, i8::MAX as i16) as i8,
                    map_id: spawn.map_id,
                    facing: spawn.facing,
                    profile: Box::new(profile),
                })
                .await;
            if !delivered {
                // ECS 通道關閉或背壓逾時：改由網路層直接送出登錄序列，避免客戶端卡在創角畫面
                warn!(
                    "⚠️ [{}] PlayerEnterWorld 未送達 ECS，回退至直接登錄序列",
                    self.addr
                );
                self.send_login_sequence(spawn, body_type).await?;
            }
        } else {
            self.send_login_sequence(spawn, body_type).await?;
            self.transition_to(SessionState::InGame)?;
        }

        Ok(())
    }

    async fn send_login_sequence(
        &mut self,
        spawn: SpawnLocation,
        body_type: u16,
    ) -> Result<(), SessionError> {
        info!("📤 登錄序列...");

        let (valid_map_id, map_width, map_height) = Self::resolve_map_dimensions(spawn.map_id);

        self.framed.send(UoPacket::VersionOk).await?;
        info!("  ✓ VersionOk (0xBD)");

        self.framed.send(UoPacket::Features).await?;
        info!("  ✓ Features (0xB9)");

        self.framed
            .send(UoPacket::Season {
                season: MapFacet::default_season_for_map_id(valid_map_id),
            })
            .await?;
        info!("  ✓ Season (0xBC)");

        self.framed
            .send(UoPacket::MapIndexes {
                indexes: vec![0, 1, 2, 3, 4, 5],
                current_map: valid_map_id,
            })
            .await?;
        info!("  ✓ MapIndexes (0xBF 0x08, current_map={})", valid_map_id);

        let serial = self.player_serial.unwrap_or(0x0000_0001);
        let resolved_body = if body_type == 0 {
            BODY_HUMAN_MALE
        } else {
            body_type
        };
        self.framed
            .send(UoPacket::MapLocation {
                serial,
                x: spawn.x,
                y: spawn.y,
                z: spawn.z,
                body_type: resolved_body,
                direction: spawn.facing,
                map_width,
                map_height,
            })
            .await?;
        info!("  ✓ MapLocation (0x1B)");

        self.framed
            .send(UoPacket::DrawPlayer {
                serial,
                body_type: resolved_body,
                hue: 0,
                status_flags: 0x00,
                x: spawn.x,
                y: spawn.y,
                direction: spawn.facing,
                z: (spawn.z as i16).clamp(i8::MIN as i16, i8::MAX as i16) as i8,
            })
            .await?;
        info!("  ✓ DrawPlayer (0x20)");

        // 0x1B 與 0x20 必須先於 0x55，ClassicUO 才會建立 world.Player 並切換場景
        self.framed.send(UoPacket::LoginComplete).await?;
        info!("  ✓ LoginComplete (0x55)");

        info!("📤 登錄序列完成");

        Ok(())
    }

    /// 登出時通知 ECS 擷取玩家最新位置／狀態／物品快照並等待背景落盤，再保存遊玩時間與清除帳號會話金鑰
    async fn save_character_on_logout(&mut self) {
        if self.logout_saved {
            return;
        }
        self.logout_saved = true;

        let fallback_snapshot = self.notify_ecs_disconnected_and_wait_persist().await;

        let play_time_seconds = self
            .entered_world_at
            .take()
            .map(|entered| entered.elapsed().as_secs())
            .unwrap_or(0);

        let account_name = self.account.clone();
        if account_name.is_none() && fallback_snapshot.is_none() {
            return;
        }
        let character_name = self.character_name.clone();
        let store = Arc::clone(&self.account_store);
        let entity_store = self.entity_store.clone();

        let save_res = tokio::task::spawn_blocking(move || {
            if let (Some(snapshot), Some(estore)) = (fallback_snapshot, entity_store)
                && let Err(e) = estore.save_entity_data(&snapshot)
            {
                warn!(
                    "⚠️ 登出回退保存角色實體 {} 快照失敗（不中斷登出流程）: {}",
                    snapshot.entity_id, e
                );
            }
            if let Some(account_name) = account_name {
                if let Some(char_name) = character_name
                    && let Err(e) = store.update_character_play_time(
                        &account_name,
                        &char_name,
                        play_time_seconds,
                    )
                {
                    warn!(
                        "⚠️ 保存角色 {} 遊玩時間失敗（不中斷登出流程）: {}",
                        char_name, e
                    );
                }
                if let Err(e) = store.logout(&account_name) {
                    warn!(
                        "⚠️ 清除帳號 {} 會話金鑰失敗（不中斷登出流程）: {}",
                        account_name, e
                    );
                }
            }
        })
        .await;

        if let Err(e) = save_res {
            warn!("⚠️ [{}] 登出保存阻塞任務執行失敗: {}", self.addr, e);
        }
    }

    /// 處理客戶端登出／斷線請求：保存角色資料、發送 `0xD1` 確認、清理 ECS 實體並關閉寫入端
    async fn handle_logout(&mut self, trigger: &str) -> Result<(), SessionError> {
        info!(
            "🚪 [{}] 收到 {}，開始執行登出與斷線清理",
            self.addr, trigger
        );

        self.save_character_on_logout().await;

        if let Err(e) = self.framed.send(UoPacket::LogoutConfirm).await {
            warn!(
                "⚠️ [{}] 發送登出確認封包 (0xD1) 失敗（客戶端可能已斷線）: {}",
                self.addr, e
            );
        } else if let Err(e) = self.framed.flush().await {
            warn!("⚠️ [{}] flush 登出確認封包失敗: {}", self.addr, e);
        }

        if self.is_active() {
            self.transition_to(SessionState::Disconnected)?;
        }

        self.notify_ecs_disconnected().await;

        if let Err(e) = self.framed.close().await {
            debug!("🔌 [{}] 關閉會話寫入端時回報（可忽略）: {}", self.addr, e);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::config::Config;
    use crate::persistence::{PersistenceStorage, StorageConfig};
    use tempfile::{TempDir, tempdir};
    use tokio::io::{AsyncReadExt, DuplexStream, duplex};

    fn test_storage() -> (TempDir, PersistenceStorage) {
        let dir = tempdir().expect("建立測試臨時目錄失敗");
        let cfg = StorageConfig::new(dir.path().join("session_test.db"));
        let storage = PersistenceStorage::open(&cfg).expect("開啟測試 SQLite 儲存失敗");
        (dir, storage)
    }

    fn build_test_session(
        storage: &PersistenceStorage,
    ) -> (ClientSession<DuplexStream>, DuplexStream) {
        let (server_stream, client_stream) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let config = Config::default().server;
        let session = ClientSession::new(server_stream, addr, storage.account_store(), config)
            .with_entity_store(storage.entity_store());
        (session, client_stream)
    }

    async fn advance_to_state(session: &mut ClientSession<DuplexStream>, target: SessionState) {
        let sequence: &[SessionState] = match target {
            SessionState::Handshaking => &[],
            SessionState::Authenticating => &[SessionState::Authenticating],
            SessionState::SelectingServer => {
                &[SessionState::Authenticating, SessionState::SelectingServer]
            }
            SessionState::CharSelect => &[
                SessionState::Authenticating,
                SessionState::SelectingServer,
                SessionState::CharSelect,
            ],
            SessionState::InGame => &[
                SessionState::Authenticating,
                SessionState::SelectingServer,
                SessionState::CharSelect,
                SessionState::InGame,
            ],
            SessionState::Disconnected => &[SessionState::Disconnected],
        };
        for st in sequence {
            session
                .transition_to(st.clone())
                .expect("測試前置狀態轉換應成功");
        }
    }

    async fn read_packet_bytes(stream: &mut DuplexStream) -> Vec<u8> {
        let mut id_buf = [0u8; 1];
        stream
            .read_exact(&mut id_buf)
            .await
            .expect("讀取封包 ID 失敗");
        let packet_id = id_buf[0];

        match packet_id {
            // 變長封包（u16 Big Endian 總長度含 header）
            0x86 | 0xA9 | 0xAC | 0xA8 | 0xBD | 0xBF => {
                let mut len_buf = [0u8; 2];
                stream
                    .read_exact(&mut len_buf)
                    .await
                    .expect("讀取變長封包長度失敗");
                let total_len = u16::from_be_bytes(len_buf) as usize;
                assert!(total_len >= 3, "封包長度異常: {}", total_len);
                let mut rest = vec![0u8; total_len - 3];
                stream
                    .read_exact(&mut rest)
                    .await
                    .expect("讀取變長封包負載失敗");
                let mut out = Vec::with_capacity(total_len);
                out.push(packet_id);
                out.extend_from_slice(&len_buf);
                out.extend_from_slice(&rest);
                out
            }
            0xB9 => {
                let mut rest = [0u8; 4];
                stream.read_exact(&mut rest).await.expect("讀取 0xB9 失敗");
                let mut out = vec![packet_id];
                out.extend_from_slice(&rest);
                out
            }
            0xBC => {
                let mut rest = [0u8; 2];
                stream.read_exact(&mut rest).await.expect("讀取 0xBC 失敗");
                let mut out = vec![packet_id];
                out.extend_from_slice(&rest);
                out
            }
            0x55 => vec![0x55],
            0xD1 => {
                let mut rest = [0u8; 1];
                stream.read_exact(&mut rest).await.expect("讀取 0xD1 失敗");
                vec![0xD1, rest[0]]
            }
            0x1B => {
                let mut rest = [0u8; 36];
                stream.read_exact(&mut rest).await.expect("讀取 0x1B 失敗");
                let mut out = vec![packet_id];
                out.extend_from_slice(&rest);
                out
            }
            0x20 => {
                let mut rest = [0u8; 18];
                stream.read_exact(&mut rest).await.expect("讀取 0x20 失敗");
                let mut out = vec![packet_id];
                out.extend_from_slice(&rest);
                out
            }
            other => panic!("測試讀取到未預期封包 ID: 0x{:02X}", other),
        }
    }

    fn parse_0xa9_character_names(pkt: &[u8]) -> Vec<String> {
        assert_eq!(pkt[0], 0xA9);
        let count = pkt[3] as usize;
        let mut names = Vec::with_capacity(count);
        for i in 0..count {
            let start = 4 + i * 60;
            let raw = &pkt[start..start + 30];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(30);
            let name = String::from_utf8_lossy(&raw[..end]).to_string();
            // 空槽位（名稱全為 NUL）不視為實際角色
            if !name.is_empty() {
                names.push(name);
            }
        }
        names
    }

    fn parse_0x86_character_names(pkt: &[u8]) -> Vec<String> {
        assert_eq!(pkt[0], 0x86);
        let count = pkt[3] as usize;
        let mut names = Vec::with_capacity(count);
        for i in 0..count {
            let start = 4 + i * 60;
            let raw = &pkt[start..start + 30];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(30);
            let name = String::from_utf8_lossy(&raw[..end]).to_string();
            if !name.is_empty() {
                names.push(name);
            }
        }
        names
    }

    fn assert_0x86_slots(pkt_86: &[u8], expected_names: &[&str]) {
        assert_eq!(pkt_86[0], 0x86);
        let expected_len = 4 + 7 * 60;
        assert_eq!(
            pkt_86.len(),
            expected_len,
            "0x86 總長度應為 {}",
            expected_len
        );
        assert_eq!(
            u16::from_be_bytes([pkt_86[1], pkt_86[2]]) as usize,
            expected_len,
            "0x86 長度欄應為 {}",
            expected_len
        );
        assert_eq!(pkt_86[3], 7, "0x86 槽位數應為 7");
        let expected: Vec<String> = expected_names.iter().map(|s| s.to_string()).collect();
        assert_eq!(parse_0x86_character_names(pkt_86), expected);
        for slot in expected_names.len()..7 {
            let off = 4 + slot * 60;
            assert!(
                pkt_86[off..off + 60].iter().all(|&b| b == 0),
                "0x86 空槽位 {} 應全為 NUL",
                slot
            );
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct ParsedMapLocation {
        serial: u32,
        x: u16,
        y: u16,
        z: u16,
        direction: u8,
        map_width: u16,
        map_height: u16,
    }

    fn parse_0x1b_map_location(pkt: &[u8]) -> ParsedMapLocation {
        assert_eq!(pkt[0], 0x1B);
        assert_eq!(pkt.len(), 37);
        ParsedMapLocation {
            serial: u32::from_be_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]),
            x: u16::from_be_bytes([pkt[11], pkt[12]]),
            y: u16::from_be_bytes([pkt[13], pkt[14]]),
            z: u16::from_be_bytes([pkt[15], pkt[16]]),
            direction: pkt[17],
            map_width: u16::from_be_bytes([pkt[27], pkt[28]]),
            map_height: u16::from_be_bytes([pkt[29], pkt[30]]),
        }
    }

    fn make_create_char(name: &str, city_index: u8, race: u8) -> UoPacket {
        UoPacket::CreateCharacter {
            name: name.to_string(),
            profession: 0,
            gender_race: race * 2,
            female: false,
            race,
            strength: 10,
            dexterity: 10,
            intelligence: 10,
            skills: Vec::new(),
            skin_hue: 0,
            hair_style: 0,
            hair_hue: 0,
            facial_hair_style: 0,
            facial_hair_hue: 0,
            city_index,
            shirt_hue: 0,
            pants_hue: 0,
        }
    }

    #[tokio::test]
    async fn test_session_state_transitions_and_disconnect() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);

        assert_eq!(session.state(), &SessionState::Handshaking);
        assert!(session.is_in_login_flow());
        assert!(!session.is_in_game());

        assert!(session.can_transition_to(&SessionState::Authenticating));
        assert!(!session.can_transition_to(&SessionState::SelectingServer));
        assert!(!session.can_transition_to(&SessionState::CharSelect));
        assert!(!session.can_transition_to(&SessionState::InGame));

        assert!(session.transition_to(SessionState::Authenticating).is_ok());
        assert!(session.transition_to(SessionState::SelectingServer).is_ok());
        assert!(session.transition_to(SessionState::CharSelect).is_ok());
        assert!(session.transition_to(SessionState::InGame).is_ok());

        assert!(session.is_in_game());
        assert!(!session.is_in_login_flow());
        assert!(!session.can_transition_to(&SessionState::CharSelect));

        assert!(session.disconnect().is_ok());
        assert_eq!(session.state(), &SessionState::Disconnected);
        assert!(!session.is_active());
        assert!(session.disconnect().is_err());
    }

    #[tokio::test]
    async fn test_packet_handling_permissions() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);

        let select_char = UoPacket::SelectCharacter {
            name: "Arthur".to_string(),
        };
        let game_login = UoPacket::GameLogin {
            key: 1,
            account: "acc".to_string(),
            password: "pw".to_string(),
        };
        let player_move = UoPacket::PlayerMove {
            direction: 2,
            sequence: 1,
        };

        // Handshaking：拒絕未實作的 GameLogin 與 CharSelect 封包
        assert!(session.can_handle_packet(&UoPacket::Seed(1)));
        assert!(!session.can_handle_packet(&game_login));
        assert!(!session.can_handle_packet(&select_char));

        // 進入 CharSelect：應明確放行 CharactersList、CreateCharacter 與 SelectCharacter (0x5D)
        advance_to_state(&mut session, SessionState::CharSelect).await;
        assert!(session.can_handle_packet(&UoPacket::CharactersList));
        assert!(session.can_handle_packet(&make_create_char("Arthur", 2, 0)));
        assert!(session.can_handle_packet(&select_char));
        assert!(session.can_handle_packet(&UoPacket::DeleteCharacter {
            char_name: "Arthur".to_string(),
            slot_index: 0,
            client_ip: [127, 0, 0, 1],
        }));
        assert!(!session.can_handle_packet(&player_move));

        // 進入 InGame：僅放行遊戲內合法封包，拒絕登入／選角封包
        session
            .transition_to(SessionState::InGame)
            .expect("應可轉換至 InGame");
        assert!(session.can_handle_packet(&player_move));
        assert!(session.can_handle_packet(&UoPacket::Attack { target_serial: 99 }));
        assert!(session.can_handle_packet(&UoPacket::Ping { seed: 7 }));
        assert!(session.can_handle_packet(&UoPacket::ClientVersion {
            version: "7.0.95.0".to_string(),
        }));
        assert!(!session.can_handle_packet(&select_char));
        assert!(!session.can_handle_packet(&game_login));
    }

    #[tokio::test]
    async fn test_in_game_unexpected_packet_is_dropped_without_disconnect() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);
        advance_to_state(&mut session, SessionState::InGame).await;

        // 模擬封包邊界錯位誤解碼出的 CreateCharacter：遊戲中應安全丟棄，不得斷線
        session
            .handle_packet(make_create_char("J", 255, 0))
            .await
            .expect("遊戲中非預期封包應被安全丟棄");
        assert_eq!(session.state(), &SessionState::InGame);
        assert!(session.is_active());

        // 反例：登錄階段（CharSelect）收到遊戲內封包仍應視為協議錯誤
        let (mut session2, _client2) = build_test_session(&storage);
        advance_to_state(&mut session2, SessionState::CharSelect).await;
        let res = session2
            .handle_packet(UoPacket::PlayerMove {
                direction: 2,
                sequence: 1,
            })
            .await;
        assert!(matches!(res, Err(SessionError::Protocol(_))));
    }

    #[tokio::test]
    async fn test_session_timeout_and_validation() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);

        assert!(session.validate_session().is_ok());
        assert!(!session.is_timed_out());

        session.timeout_duration = Duration::from_millis(1);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(session.is_timed_out());
        assert!(session.validate_session().is_err());

        session.update_activity();
        session.timeout_duration = Duration::from_secs(30);
        assert!(session.validate_session().is_ok());

        session.disconnect().expect("斷線應成功");
        assert!(session.validate_session().is_err());
    }

    #[tokio::test]
    async fn test_select_server_and_characters_list_loads_real_characters() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("hero_acct", "pass123", "hero@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("hero_acct", "Arthur", 101)
            .expect("建立角色 Arthur 失敗");
        account_store
            .create_character("hero_acct", "Merlin", 102)
            .expect("建立角色 Merlin 失敗");
        account_store
            .create_character("hero_acct", "Ghost", 103)
            .expect("建立角色 Ghost 失敗");
        account_store
            .delete_character("hero_acct", "Ghost")
            .expect("軟刪除角色 Ghost 失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("hero_acct".to_string());
        advance_to_state(&mut session, SessionState::SelectingServer).await;

        session
            .handle_packet(UoPacket::SelectServer { index: 0 })
            .await
            .expect("SelectServer 應成功");
        assert_eq!(session.state(), &SessionState::CharSelect);

        let pkt_b9 = read_packet_bytes(&mut client).await;
        assert_eq!(pkt_b9[0], 0xB9, "SelectServer 應先發送 0xB9 Features");
        let pkt_a9 = read_packet_bytes(&mut client).await;
        assert_eq!(pkt_a9[0], 0xA9, "緊接著應發送 0xA9 CharactersList");
        assert_eq!(pkt_a9[3], 7, "0xA9 應宣稱與寫入 7 個槽位");
        let _pkt_bf = read_packet_bytes(&mut client).await;
        let _pkt_ac = read_packet_bytes(&mut client).await;
        assert_eq!(
            parse_0xa9_character_names(&pkt_a9),
            vec!["Arthur".to_string(), "Merlin".to_string()]
        );

        session
            .handle_packet(UoPacket::CharactersList)
            .await
            .expect("CharactersList 請求應成功");
        let pkt_a9_refresh = read_packet_bytes(&mut client).await;
        let _pkt_ac_refresh = read_packet_bytes(&mut client).await;
        assert_eq!(
            parse_0xa9_character_names(&pkt_a9_refresh),
            vec!["Arthur".to_string(), "Merlin".to_string()]
        );
    }

    #[tokio::test]
    async fn test_delete_character_removes_and_refreshes_list() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("del_acct", "pass123", "del@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("del_acct", "Arthur", 201)
            .expect("建立角色 Arthur 失敗");
        account_store
            .create_character("del_acct", "Merlin", 202)
            .expect("建立角色 Merlin 失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("del_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: "Merlin".to_string(),
                slot_index: 1,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("刪除角色應成功");

        assert_eq!(session.state(), &SessionState::CharSelect);
        let pkt_a9 = read_packet_bytes(&mut client).await;
        let _pkt_ac = read_packet_bytes(&mut client).await;
        let pkt_86 = read_packet_bytes(&mut client).await;

        assert_eq!(
            parse_0xa9_character_names(&pkt_a9),
            vec!["Arthur".to_string()],
            "刪除後僅剩 Arthur"
        );
        assert_eq!(pkt_a9[3], 7, "角色列表應補齊 7 個槽位");
        let empty_slot = 4 + 60;
        assert!(
            pkt_a9[empty_slot..empty_slot + 60].iter().all(|&b| b == 0),
            "被刪除角色留下的槽位應以 NUL 填補"
        );
        assert_0x86_slots(&pkt_86, &["Arthur"]);

        let remaining = account_store
            .get_characters("del_acct", false)
            .expect("讀取剩餘角色失敗");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "Arthur");
    }

    #[tokio::test]
    async fn test_delete_last_character_returns_empty_padded_list() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("last_acct", "pass123", "last@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("last_acct", "Solo", 301)
            .expect("建立角色失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("last_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: "Solo".to_string(),
                slot_index: 0,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("刪除最後一位角色應安全成功");

        assert_eq!(session.state(), &SessionState::CharSelect);
        let pkt_a9 = read_packet_bytes(&mut client).await;
        let _pkt_ac = read_packet_bytes(&mut client).await;
        let pkt_86 = read_packet_bytes(&mut client).await;

        assert!(
            parse_0xa9_character_names(&pkt_a9).is_empty(),
            "最後一位角色刪除後不應再有角色"
        );
        assert_eq!(pkt_a9[3], 7, "空角色列表仍應補齊 7 個槽位");
        for i in 0..7 {
            let off = 4 + i * 60;
            assert!(
                pkt_a9[off..off + 60].iter().all(|&b| b == 0),
                "槽位 {} 應全為 NUL",
                i
            );
        }
        assert_0x86_slots(&pkt_86, &[]);

        assert!(
            account_store
                .get_characters("last_acct", false)
                .expect("讀取角色失敗")
                .is_empty(),
            "持久化層不應再有未刪除角色"
        );
    }

    #[tokio::test]
    async fn test_delete_character_rejects_foreign_character() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("owner_a", "pass123", "a@example.com")
            .expect("建立帳號 A 失敗");
        account_store
            .create_account("owner_b", "pass123", "b@example.com")
            .expect("建立帳號 B 失敗");
        account_store
            .create_character("owner_a", "Arthur", 401)
            .expect("建立角色 Arthur 失敗");
        account_store
            .create_character("owner_b", "Excalibur", 402)
            .expect("建立角色 Excalibur 失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("owner_a".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: "Excalibur".to_string(),
                slot_index: 0,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("刪除非本帳號角色應安全忽略並刷新列表");

        let pkt_a9 = read_packet_bytes(&mut client).await;
        let _pkt_ac = read_packet_bytes(&mut client).await;
        let pkt_86 = read_packet_bytes(&mut client).await;
        assert_eq!(
            parse_0xa9_character_names(&pkt_a9),
            vec!["Arthur".to_string()]
        );
        assert_0x86_slots(&pkt_86, &["Arthur"]);

        assert_eq!(
            account_store
                .get_characters("owner_b", false)
                .expect("讀取帳號 B 角色失敗")
                .len(),
            1,
            "其他帳號的角色不應被刪除"
        );
    }

    #[tokio::test]
    async fn test_delete_character_by_empty_name_uses_slot_index() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("slot_acct", "pass123", "slot@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("slot_acct", "Arthur", 501)
            .expect("建立角色 Arthur 失敗");
        account_store
            .create_character("slot_acct", "Merlin", 502)
            .expect("建立角色 Merlin 失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("slot_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        // ClassicUO 實務上送出空名稱 + slot_index
        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: String::new(),
                slot_index: 1,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("以空名稱 + slot_index 刪除角色應成功");

        assert_eq!(session.state(), &SessionState::CharSelect);
        let pkt_a9 = read_packet_bytes(&mut client).await;
        let _pkt_ac = read_packet_bytes(&mut client).await;
        let pkt_86 = read_packet_bytes(&mut client).await;
        assert_eq!(
            parse_0xa9_character_names(&pkt_a9),
            vec!["Arthur".to_string()],
            "slot=1 的 Merlin 應被刪除"
        );
        assert_0x86_slots(&pkt_86, &["Arthur"]);

        let remaining = account_store
            .get_characters("slot_acct", false)
            .expect("讀取剩餘角色失敗");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "Arthur");
    }

    #[tokio::test]
    async fn test_delete_character_by_empty_name_invalid_slot_only_refreshes() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("badslot_acct", "pass123", "badslot@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("badslot_acct", "Arthur", 601)
            .expect("建立角色 Arthur 失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("badslot_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: String::new(),
                slot_index: 4,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("無效槽位應安全忽略並刷新列表");

        let pkt_a9 = read_packet_bytes(&mut client).await;
        let _pkt_ac = read_packet_bytes(&mut client).await;
        let pkt_86 = read_packet_bytes(&mut client).await;
        assert_eq!(
            parse_0xa9_character_names(&pkt_a9),
            vec!["Arthur".to_string()],
            "無效槽位不應刪除任何角色"
        );
        assert_0x86_slots(&pkt_86, &["Arthur"]);

        assert_eq!(
            account_store
                .get_characters("badslot_acct", false)
                .expect("讀取角色失敗")
                .len(),
            1,
            "持久化層應保留原角色"
        );
    }

    #[tokio::test]
    async fn test_select_character_loads_real_serial_and_persisted_spawn() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        let entity_store = storage.entity_store();

        account_store
            .create_account("paladin_acct", "pass123", "paladin@example.com")
            .expect("建立測試帳號失敗");
        let created = account_store
            .create_character("paladin_acct", "Lancelot", 4242)
            .expect("建立角色失敗");

        let mut world = World::new();
        let ecs_entity = world
            .spawn((
                Transform::new(Vec3::new(2476.0, 413.0, 5.0), 1, 3),
                Player::new("paladin_acct", "Lancelot", 4242),
            ))
            .id();
        let mut snapshot = entity_store
            .snapshot_entity(ecs_entity, &world)
            .expect("應能建立實體快照");
        snapshot.entity_id = created.entity_id;
        entity_store
            .save_entity_data(&snapshot)
            .expect("保存角色出生座標失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("paladin_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        session
            .handle_packet(UoPacket::SelectCharacter {
                name: "Lancelot".to_string(),
            })
            .await
            .expect("SelectCharacter 應放行並成功載入角色");

        assert_eq!(session.state(), &SessionState::InGame);
        assert_eq!(session.player_serial(), Some(4242));
        assert_eq!(session.player_entity_id(), Some(4242));
        assert_eq!(session.character_name(), Some("Lancelot"));

        let _bd = read_packet_bytes(&mut client).await;
        let _b9 = read_packet_bytes(&mut client).await;
        let _bc = read_packet_bytes(&mut client).await;
        let bf = read_packet_bytes(&mut client).await;
        assert_eq!(bf[5], 1, "MapIndexes current_map 應為 1");
        let map_loc = read_packet_bytes(&mut client).await;
        let draw_player = read_packet_bytes(&mut client).await;
        assert_eq!(draw_player[0], 0x20);
        let login_complete = read_packet_bytes(&mut client).await;
        assert_eq!(login_complete, vec![0x55]);

        assert_eq!(
            parse_0x1b_map_location(&map_loc),
            ParsedMapLocation {
                serial: 4242,
                x: 2476,
                y: 413,
                z: 5,
                direction: 3,
                map_width: 7168,
                map_height: 4096,
            }
        );
    }

    #[tokio::test]
    async fn test_select_character_rejects_missing_or_deleted_character() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("rogue_acct", "pass123", "rogue@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("rogue_acct", "DeletedHero", 777)
            .expect("建立角色失敗");
        account_store
            .delete_character("rogue_acct", "DeletedHero")
            .expect("軟刪除角色失敗");

        let (mut session, _client) = build_test_session(&storage);
        session.account = Some("rogue_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        let missing_res = session
            .handle_packet(UoPacket::SelectCharacter {
                name: "Nobody".to_string(),
            })
            .await;
        assert!(matches!(missing_res, Err(SessionError::Protocol(_))));
        assert_eq!(session.state(), &SessionState::CharSelect);
        assert_eq!(session.player_serial(), None);

        let deleted_res = session
            .handle_packet(UoPacket::SelectCharacter {
                name: "DeletedHero".to_string(),
            })
            .await;
        assert!(matches!(deleted_res, Err(SessionError::Protocol(_))));
        assert_eq!(session.state(), &SessionState::CharSelect);
        assert_eq!(session.player_serial(), None);
    }

    #[tokio::test]
    async fn test_create_character_persists_and_reselect_restores_spawn() {
        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("elf_acct", "pass123", "elf@example.com")
            .expect("建立測試帳號失敗");

        // 第一個會話創角：Heartwood (city_index=4 -> map 1, (6984, 337, 0))
        let (mut session1, mut client1) = build_test_session(&storage);
        session1.account = Some("elf_acct".to_string());
        advance_to_state(&mut session1, SessionState::CharSelect).await;

        session1
            .handle_packet(make_create_char("Sylvanas", 4, 1))
            .await
            .expect("CreateCharacter 應成功");
        assert_eq!(session1.state(), &SessionState::InGame);
        let created_serial = session1.player_serial().expect("創角後應分配合法 serial");
        assert_ne!(created_serial, 0);

        // 創角成功後不再發送 0x2D（ClassicUO 視其為 17 bytes MobileAttributes），
        // 直接進入登錄序列：0xBD → 0xB9 → 0xBC → 0xBF → 0x1B → 0x55
        let version_ok = read_packet_bytes(&mut client1).await;
        assert_eq!(version_ok, vec![0xBD, 0x00, 0x03]);
        let _b9 = read_packet_bytes(&mut client1).await;
        let _bc = read_packet_bytes(&mut client1).await;
        let _bf = read_packet_bytes(&mut client1).await;
        let map_loc1 = parse_0x1b_map_location(&read_packet_bytes(&mut client1).await);
        assert_eq!(map_loc1.serial, created_serial);
        assert_eq!((map_loc1.x, map_loc1.y, map_loc1.z), (6984, 337, 0));
        // 0x1B 與 0x20 必須先於 0x55
        let draw_player = read_packet_bytes(&mut client1).await;
        assert_eq!(draw_player[0], 0x20);
        let login_complete = read_packet_bytes(&mut client1).await;
        assert_eq!(login_complete, vec![0x55]);

        // 第二個會話重登：確認 0xA9 列出新角色且 SelectCharacter 還原相同 serial 與出生點
        let (mut session2, mut client2) = build_test_session(&storage);
        session2.account = Some("elf_acct".to_string());
        advance_to_state(&mut session2, SessionState::SelectingServer).await;

        session2
            .handle_packet(UoPacket::SelectServer { index: 0 })
            .await
            .expect("重登 SelectServer 應成功");
        let pkt_b9 = read_packet_bytes(&mut client2).await;
        assert_eq!(pkt_b9[0], 0xB9, "重登 SelectServer 應先發送 0xB9");
        let pkt_a9 = read_packet_bytes(&mut client2).await;
        assert_eq!(pkt_a9[0], 0xA9);
        assert_eq!(pkt_a9[3], 7);
        let _bf = read_packet_bytes(&mut client2).await;
        let _ac = read_packet_bytes(&mut client2).await;
        assert_eq!(
            parse_0xa9_character_names(&pkt_a9),
            vec!["Sylvanas".to_string()]
        );

        session2
            .handle_packet(UoPacket::SelectCharacter {
                name: "Sylvanas".to_string(),
            })
            .await
            .expect("重登 SelectCharacter 應成功");
        assert_eq!(session2.player_serial(), Some(created_serial));

        let _bd2 = read_packet_bytes(&mut client2).await;
        let _b9_2 = read_packet_bytes(&mut client2).await;
        let _bc2 = read_packet_bytes(&mut client2).await;
        let bf2 = read_packet_bytes(&mut client2).await;
        assert_eq!(bf2[5], 1, "重登後 current_map 應還原為 Heartwood Map 1");
        let map_loc2 = parse_0x1b_map_location(&read_packet_bytes(&mut client2).await);
        let _login_complete_relogin = read_packet_bytes(&mut client2).await;
        assert_eq!(map_loc2, map_loc1);
    }

    #[tokio::test]
    async fn test_unhandled_packets_and_invalid_map_do_not_panic() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);
        advance_to_state(&mut session, SessionState::InGame).await;

        // 尚未接通 ECS 的 PlayerMove 與遊戲中 ClientVersion 不應 panic 或誤斷線
        session
            .handle_packet(UoPacket::PlayerMove {
                direction: 4,
                sequence: 12,
            })
            .await
            .expect("PlayerMove 應安全忽略而不 panic");
        session
            .handle_packet(UoPacket::ClientVersion {
                version: "7.0.95.0".to_string(),
            })
            .await
            .expect("遊戲中 ClientVersion 應安全忽略而不 panic");
        assert_eq!(session.state(), &SessionState::InGame);

        // 越界 map_id 應安全回退至 Map 0
        let (fallback_map, width, height) =
            ClientSession::<DuplexStream>::resolve_map_dimensions(99);
        assert_eq!((fallback_map, width, height), (0, 7168, 4096));
    }

    #[tokio::test]
    async fn test_session_ecs_bridge_sends_commands_and_receives_events() {
        use crate::core::network_bridge::create_network_bridge;

        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("bridge_acct", "pass123", "bridge@example.com")
            .expect("建立測試帳號失敗");

        let (ecs_tx, mut bridge) = create_network_bridge(32, 32);
        let (server_stream, _client) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session = ClientSession::new(
            server_stream,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(storage.entity_store())
        .with_ecs_bridge(ecs_tx);

        let sid = session.session_id().expect("接入橋接器後應分配 SessionId");
        session.account = Some("bridge_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        // 創角進遊戲：接入橋接器後只送出 PlayerEnterWorld，初始化封包由 ECS 回傳
        session
            .handle_packet(make_create_char("BridgeHero", 2, 0))
            .await
            .expect("創角應成功");

        // 在遊戲中發送移動與攻擊
        session
            .handle_packet(UoPacket::PlayerMove {
                direction: 3,
                sequence: 5,
            })
            .await
            .expect("移動命令應成功");
        session
            .handle_packet(UoPacket::Attack { target_serial: 777 })
            .await
            .expect("攻擊命令應成功");

        // ECS 端應依序收到 SessionConnected + PlayerEnterWorld + PlayerMoveRequest + PlayerAttackRequest
        let commands = bridge.drain_commands();
        assert_eq!(commands.len(), 4);
        assert!(matches!(
            commands[0],
            NetToEcsCommand::SessionConnected { session_id, .. } if session_id == sid
        ));
        assert!(matches!(
            commands[1],
            NetToEcsCommand::PlayerEnterWorld { session_id, .. } if session_id == sid
        ));
        assert!(matches!(
            commands[2],
            NetToEcsCommand::PlayerMoveRequest {
                session_id,
                direction: 3,
                sequence: 5,
                ..
            } if session_id == sid
        ));
        assert!(matches!(
            commands[3],
            NetToEcsCommand::PlayerAttackRequest {
                session_id,
                target_serial: 777,
                ..
            } if session_id == sid
        ));

        // 測試出站事件：從 ECS 送出 Season 封包與 Disconnect 給運行中的 session.run()
        let (ecs_tx2, mut bridge2) = create_network_bridge(16, 16);
        let (srv2, mut cli2) = duplex(4096);
        let mut session2 = ClientSession::new(
            srv2,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx2);
        let sid2 = session2.session_id().expect("應分配 SessionId");
        assert_eq!(bridge2.process_incoming_commands(), 1);

        let run_task = tokio::spawn(async move { session2.run().await });

        bridge2
            .send_event(
                sid2,
                EcsToNetEvent::SendPacket(UoPacket::Season {
                    season: crate::network::codec::SeasonType::Winter,
                }),
            )
            .expect("發送 SendPacket 事件應成功");
        let season_bytes = read_packet_bytes(&mut cli2).await;
        assert_eq!(season_bytes, vec![0xBC, 0x03, 0x00]);

        bridge2
            .send_event(
                sid2,
                EcsToNetEvent::Disconnect {
                    reason: "測試關閉".to_string(),
                },
            )
            .expect("發送 Disconnect 事件應成功");

        run_task
            .await
            .expect("會話任務應正常結束")
            .expect("會話應乾淨退出");

        let post_cmds = bridge2.drain_commands();
        assert!(matches!(
            post_cmds.last(),
            Some(NetToEcsCommand::SessionDisconnected { session_id, .. }) if *session_id == sid2
        ));
    }

    #[tokio::test]
    async fn test_paperdoll_button_packets_permission_and_forwarding() {
        use crate::core::network_bridge::create_network_bridge;
        use crate::network::codec::{
            ENCODED_CMD_GUILD, ENCODED_CMD_QUEST, EXTENDED_CMD_VIRTUE, STATUS_REQUEST_SKILLS,
        };

        let (_dir, storage) = test_storage();
        let (ecs_tx, mut bridge) = create_network_bridge(32, 32);
        let (server_stream, _client) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session = ClientSession::new(
            server_stream,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx);

        let sid = session.session_id().expect("應分配 SessionId");
        session.player_serial = Some(0x2A);

        let status_pkt = UoPacket::GetPlayerStatus {
            request_type: STATUS_REQUEST_SKILLS,
            serial: 0x2A,
        };
        let war_pkt = UoPacket::WarMode { war: true };
        let profile_pkt = UoPacket::CharProfileRequest {
            update: false,
            serial: 0x2A,
            text: String::new(),
        };
        let ext_pkt = UoPacket::ExtendedCommand {
            subcommand: EXTENDED_CMD_VIRTUE,
            payload: vec![0x01],
        };
        let quest_pkt = UoPacket::EncodedCommand {
            serial: 0x2A,
            subcommand: ENCODED_CMD_QUEST,
            payload: Vec::new(),
        };
        let guild_pkt = UoPacket::EncodedCommand {
            serial: 0x2A,
            subcommand: ENCODED_CMD_GUILD,
            payload: Vec::new(),
        };

        // Handshaking 拒絕全部 5 類新封包
        assert!(!session.can_handle_packet(&status_pkt));
        assert!(!session.can_handle_packet(&war_pkt));
        assert!(!session.can_handle_packet(&profile_pkt));
        assert!(!session.can_handle_packet(&ext_pkt));
        assert!(!session.can_handle_packet(&quest_pkt));

        // CharSelect 放行 ExtendedCommand（視窗大小／語系），其餘拒絕
        advance_to_state(&mut session, SessionState::CharSelect).await;
        assert!(session.can_handle_packet(&ext_pkt));
        assert!(!session.can_handle_packet(&status_pkt));
        assert!(!session.can_handle_packet(&war_pkt));
        assert!(!session.can_handle_packet(&profile_pkt));
        assert!(!session.can_handle_packet(&quest_pkt));

        // 切換到 InGame 應全部放行並轉發至 ECS
        session
            .transition_to(SessionState::InGame)
            .expect("應成功進入 InGame");
        assert!(session.can_handle_packet(&status_pkt));
        assert!(session.can_handle_packet(&war_pkt));
        assert!(session.can_handle_packet(&profile_pkt));
        assert!(session.can_handle_packet(&ext_pkt));
        assert!(session.can_handle_packet(&quest_pkt));
        assert!(session.can_handle_packet(&guild_pkt));

        // 清空初始 SessionConnected
        let _ = bridge.drain_commands();

        for pkt in [
            status_pkt,
            war_pkt,
            profile_pkt,
            ext_pkt,
            quest_pkt,
            guild_pkt,
        ] {
            session
                .handle_packet(pkt)
                .await
                .expect("InGame 轉發紙娃娃按鈕封包不應失敗");
        }

        let cmds = bridge.drain_commands();
        assert_eq!(cmds.len(), 6);
        assert!(matches!(
            cmds[0],
            NetToEcsCommand::PlayerStatusQuery {
                session_id,
                player_serial: 0x2A,
                request_type: STATUS_REQUEST_SKILLS,
                target_serial: 0x2A,
            } if session_id == sid
        ));
        assert!(matches!(
            cmds[1],
            NetToEcsCommand::PlayerSetWarMode {
                session_id,
                player_serial: 0x2A,
                war: true,
            } if session_id == sid
        ));
        assert!(matches!(
            cmds[2],
            NetToEcsCommand::PlayerProfileRequest {
                session_id,
                player_serial: 0x2A,
                target_serial: 0x2A,
                update: false,
                ..
            } if session_id == sid
        ));
        assert!(matches!(
            cmds[3],
            NetToEcsCommand::PlayerExtendedCommand {
                session_id,
                player_serial: 0x2A,
                subcommand: EXTENDED_CMD_VIRTUE,
                ..
            } if session_id == sid
        ));
        assert!(matches!(
            cmds[4],
            NetToEcsCommand::PlayerEncodedCommand {
                session_id,
                player_serial: 0x2A,
                serial: 0x2A,
                subcommand: ENCODED_CMD_QUEST,
                ..
            } if session_id == sid
        ));
        assert!(matches!(
            cmds[5],
            NetToEcsCommand::PlayerEncodedCommand {
                session_id,
                player_serial: 0x2A,
                serial: 0x2A,
                subcommand: ENCODED_CMD_GUILD,
                ..
            } if session_id == sid
        ));

        // Disconnected 一律拒絕
        session
            .transition_to(SessionState::Disconnected)
            .expect("應成功斷線");
        assert!(!session.can_handle_packet(&UoPacket::ExtendedCommand {
            subcommand: 0x0005,
            payload: Vec::new(),
        }));
    }

    #[tokio::test]
    async fn test_chat_command_state_gate_and_forwarding() {
        use crate::core::network_bridge::create_network_bridge;

        let (_dir, storage) = test_storage();
        let (ecs_tx, mut bridge) = create_network_bridge(32, 32);
        let (server_stream, _client) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session = ClientSession::new(
            server_stream,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx);

        let sid = session.session_id().expect("應分配 SessionId");
        session.player_serial = Some(0x2A);

        // 0x61 = 頻道訊息，body 為 UTF-16BE "Hi" + NUL 結尾
        let chat_pkt = UoPacket::ChatCommand {
            language: *b"ENU\0",
            command: 0x61,
            body: vec![0x00, 0x48, 0x00, 0x69, 0x00, 0x00],
        };

        // Handshaking 階段一律拒絕
        assert!(!session.can_handle_packet(&chat_pkt));

        // CharSelect 階段仍拒絕，handle_packet 以協議錯誤拒絕、不轉發
        advance_to_state(&mut session, SessionState::CharSelect).await;
        assert!(!session.can_handle_packet(&chat_pkt));
        let _ = bridge.drain_commands();
        let char_select_result = session.handle_packet(chat_pkt.clone()).await;
        assert!(
            char_select_result.is_err(),
            "CharSelect 階段應以協議錯誤拒絕 ChatCommand"
        );
        assert!(
            bridge.drain_commands().is_empty(),
            "CharSelect 階段不應轉發 ChatCommand"
        );

        // 進入 InGame 後放行並轉發至 ECS
        session
            .transition_to(SessionState::InGame)
            .expect("應成功進入 InGame");
        assert!(session.can_handle_packet(&chat_pkt));

        let _ = bridge.drain_commands();
        session
            .handle_packet(chat_pkt)
            .await
            .expect("InGame 轉發 ChatCommand 不應失敗");

        let cmds = bridge.drain_commands();
        assert_eq!(cmds.len(), 1, "InGame 應恰好轉發 1 筆 ChatCommand");
        assert!(matches!(
            cmds.first(),
            Some(NetToEcsCommand::PlayerChatCommand {
                session_id,
                player_serial: 0x2A,
                language,
                command: 0x61,
                body,
            }) if *session_id == sid
                && *language == *b"ENU\0"
                && *body == vec![0x00, 0x48, 0x00, 0x69, 0x00, 0x00]
        ));
    }

    #[tokio::test]
    async fn test_logout_and_disconnect_packet_permissions() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);

        for pkt in [UoPacket::LogoutRequest, UoPacket::DisconnectNotification] {
            assert!(!session.can_handle_packet(&pkt), "Handshaking 應拒絕");
        }

        advance_to_state(&mut session, SessionState::Authenticating).await;
        for pkt in [UoPacket::LogoutRequest, UoPacket::DisconnectNotification] {
            assert!(!session.can_handle_packet(&pkt), "Authenticating 應拒絕");
        }

        session
            .transition_to(SessionState::SelectingServer)
            .expect("應可轉至 SelectingServer");
        for pkt in [UoPacket::LogoutRequest, UoPacket::DisconnectNotification] {
            assert!(!session.can_handle_packet(&pkt), "SelectingServer 應拒絕");
        }

        session
            .transition_to(SessionState::CharSelect)
            .expect("應可轉至 CharSelect");
        for pkt in [UoPacket::LogoutRequest, UoPacket::DisconnectNotification] {
            assert!(session.can_handle_packet(&pkt), "CharSelect 應放行");
        }

        session
            .transition_to(SessionState::InGame)
            .expect("應可轉至 InGame");
        for pkt in [UoPacket::LogoutRequest, UoPacket::DisconnectNotification] {
            assert!(session.can_handle_packet(&pkt), "InGame 應放行");
        }

        session
            .transition_to(SessionState::Disconnected)
            .expect("應可轉至 Disconnected");
        for pkt in [UoPacket::LogoutRequest, UoPacket::DisconnectNotification] {
            assert!(!session.can_handle_packet(&pkt), "Disconnected 應拒絕");
        }
    }

    #[tokio::test]
    async fn test_in_game_logout_0xd1_saves_character_sends_confirm_notifies_ecs_and_broadcasts_delete()
     {
        use crate::core::ecs::components::Mobile;
        use crate::core::entity_mapping::EntityMappingManager;
        use crate::core::network_bridge::{
            SessionLink, create_network_bridge, process_network_commands_in_world,
        };
        use tokio::io::AsyncWriteExt;

        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("logout_acct", "pass123", "logout@example.com")
            .expect("建立測試帳號失敗");
        let authed = account_store
            .authenticate("logout_acct", "pass123", "127.0.0.1")
            .expect("登入測試帳號失敗");
        assert!(authed.session_key.is_some());
        let character = account_store
            .create_character("logout_acct", "LogoutHero", 5050)
            .expect("建立角色失敗");

        let (ecs_tx, mut bridge) = create_network_bridge(32, 32);

        // 建立 World 與同視野觀察者 player_b，將 player_a 註冊為已進世界實體
        let mut world = World::new();
        let mut mapping = EntityMappingManager::new();

        let (observer_tx, mut observer_rx) = ecs_tx.create_outbound_channel();
        let observer_sid = ecs_tx.allocate_session_id();
        let observer_addr: SocketAddr = "127.0.0.1:2594".parse().expect("解析測試位址失敗");
        bridge.register_session(observer_sid, observer_addr, observer_tx);
        let observer_entity = world.spawn((Mobile::default(),)).id();
        bridge.bind_player_entity(
            observer_sid,
            observer_entity,
            "observer_acct".to_string(),
            "Observer".to_string(),
            6060,
            6060,
        );

        let (server_stream, mut client) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session = ClientSession::new(
            server_stream,
            addr,
            Arc::clone(&account_store),
            Config::default().server,
        )
        .with_entity_store(storage.entity_store())
        .with_ecs_bridge(ecs_tx);

        let player_sid = session.session_id().expect("應分配 SessionId");
        session.account = Some("logout_acct".to_string());
        session.character_name = Some(character.name.clone());
        session.player_serial = Some(5050);
        session.player_entity_id = Some(character.entity_id);
        session.entered_world_at = Instant::now().checked_sub(Duration::from_secs(5));
        advance_to_state(&mut session, SessionState::InGame).await;

        let run_handle = tokio::spawn(async move {
            let res = session.run().await;
            (res, session.state().clone())
        });

        // 先讓橋接器處理 Player A 的 SessionConnected，再把 Player A 實體綁入 World 並加入 Observer 視野
        tokio::task::yield_now().await;
        let _ = bridge.process_incoming_commands();

        let player_entity = world
            .spawn((
                Mobile::default(),
                SessionLink {
                    session_id: player_sid,
                    player_serial: 5050,
                    persistent_entity_id: character.entity_id,
                },
            ))
            .id();
        assert!(mapping.register_entity_with_serial(player_entity, 5050));
        bridge.bind_player_entity(
            player_sid,
            player_entity,
            "logout_acct".to_string(),
            character.name.clone(),
            5050,
            character.entity_id,
        );
        bridge
            .session_entry_mut(observer_sid)
            .expect("觀察者應存在")
            .visible_players
            .insert(5050);

        world.insert_resource(bridge);
        world.insert_resource(mapping);

        // 客戶端送出 4-byte Seed 握手前綴 + 0xD1 LogoutRequest
        client
            .write_all(&[0xEF, 0x00, 0x00, 0x00, 0xD1, 0x01])
            .await
            .expect("寫入 0xD1 失敗");

        let confirm = read_packet_bytes(&mut client).await;
        assert_eq!(confirm, vec![0xD1, 0x01], "應收到 [0xD1, 0x01] 登出確認");

        // 寫入端關閉後應讀到 EOF (0)
        let mut eof_buf = [0u8; 8];
        let eof_n = client.read(&mut eof_buf).await.expect("讀取 EOF 不應出錯");
        assert_eq!(eof_n, 0, "登出後應關閉 TCP 寫入端並送出 EOF");

        let (run_res, final_state) = run_handle.await.expect("會話任務不應 panic");
        assert!(run_res.is_ok(), "登出後 run() 應正常退出: {:?}", run_res);
        assert_eq!(final_state, SessionState::Disconnected);

        // 驗證帳號會話金鑰已清除，且角色遊玩時間與 last_played 已保存
        let updated_acct = account_store
            .get_account("logout_acct")
            .expect("讀取帳號應成功");
        assert!(updated_acct.session_key.is_none(), "登出應清除 session_key");
        let updated_char = updated_acct
            .characters
            .iter()
            .find(|c| c.name == "LogoutHero")
            .expect("應找得到 LogoutHero");
        assert!(
            updated_char.total_play_time >= 5,
            "應累加至少 5 秒遊玩時間，實際: {}",
            updated_char.total_play_time
        );
        assert!(updated_char.last_played > 0, "應更新 last_played");

        // 在 World 處理斷線命令，確認玩家實體已銷毀且觀察者收到 0x1D DeleteObject
        let processed = process_network_commands_in_world(&mut world);
        assert!(processed >= 1);
        assert!(
            !world.entities().contains(player_entity),
            "登出玩家的 ECS 實體應被銷毀"
        );

        let mut saw_delete_object = false;
        while let Ok(evt) = observer_rx.try_recv() {
            if matches!(
                evt,
                EcsToNetEvent::SendPacket(UoPacket::DeleteObject { serial: 5050 })
            ) {
                saw_delete_object = true;
            }
        }
        assert!(saw_delete_object, "周圍玩家應收到 0x1D DeleteObject (5050)");
    }

    #[tokio::test]
    async fn test_disconnect_0x01_in_game_and_char_select_exits_cleanly() {
        use crate::core::network_bridge::create_network_bridge;
        use tokio::io::AsyncWriteExt;

        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("disc_acct", "pass123", "disc@example.com")
            .expect("建立測試帳號失敗");

        // 1. InGame 收到 0x01 DisconnectNotification (5 bytes)
        let (ecs_tx1, mut bridge1) = create_network_bridge(16, 16);
        let (srv1, mut cli1) = duplex(4096);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session1 = ClientSession::new(
            srv1,
            addr,
            Arc::clone(&account_store),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx1);
        let sid1 = session1.session_id().expect("應分配 SessionId");
        session1.account = Some("disc_acct".to_string());
        session1.player_serial = Some(101);
        advance_to_state(&mut session1, SessionState::InGame).await;

        let h1 = tokio::spawn(async move {
            let res = session1.run().await;
            (res, session1.state().clone())
        });

        cli1.write_all(&[0xEF, 0x00, 0x00, 0x00, 0x01, 0xFF, 0xFF, 0xFF, 0xFF])
            .await
            .expect("寫入 0x01 失敗");
        let confirm1 = read_packet_bytes(&mut cli1).await;
        assert_eq!(confirm1, vec![0xD1, 0x01]);
        let mut buf = [0u8; 4];
        assert_eq!(cli1.read(&mut buf).await.expect("讀取 EOF 失敗"), 0);

        let (res1, st1) = h1.await.expect("任務不應 panic");
        assert!(res1.is_ok());
        assert_eq!(st1, SessionState::Disconnected);

        let cmds1 = bridge1.drain_commands();
        let disc_count1 = cmds1
            .iter()
            .filter(|c| matches!(c, NetToEcsCommand::SessionDisconnected { session_id, .. } if *session_id == sid1))
            .count();
        assert_eq!(disc_count1, 1, "SessionDisconnected 應只發送一次");

        // 2. CharSelect 收到 0xD1 LogoutRequest (2 bytes)
        let (ecs_tx2, mut bridge2) = create_network_bridge(16, 16);
        let (srv2, mut cli2) = duplex(4096);
        let mut session2 = ClientSession::new(
            srv2,
            addr,
            Arc::clone(&account_store),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx2);
        let sid2 = session2.session_id().expect("應分配 SessionId");
        session2.account = Some("disc_acct".to_string());
        advance_to_state(&mut session2, SessionState::CharSelect).await;

        let h2 = tokio::spawn(async move {
            let res = session2.run().await;
            (res, session2.state().clone())
        });

        cli2.write_all(&[0xEF, 0x00, 0x00, 0x00, 0xD1, 0x01])
            .await
            .expect("寫入 0xD1 失敗");
        let confirm2 = read_packet_bytes(&mut cli2).await;
        assert_eq!(confirm2, vec![0xD1, 0x01]);
        assert_eq!(cli2.read(&mut buf).await.expect("讀取 EOF 失敗"), 0);

        let (res2, st2) = h2.await.expect("任務不應 panic");
        assert!(res2.is_ok());
        assert_eq!(st2, SessionState::Disconnected);

        let cmds2 = bridge2.drain_commands();
        let disc_count2 = cmds2
            .iter()
            .filter(|c| matches!(c, NetToEcsCommand::SessionDisconnected { session_id, .. } if *session_id == sid2))
            .count();
        assert_eq!(
            disc_count2, 1,
            "CharSelect 登出也應只發送一次 SessionDisconnected"
        );
    }

    #[tokio::test]
    async fn test_create_character_persists_full_profile_and_reselect_restores_all_fields() {
        use crate::core::ecs::components::{BODY_ELF_FEMALE, profession};
        use crate::core::network_bridge::create_network_bridge;

        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("custom_acct", "pass123", "custom@example.com")
            .expect("建立測試帳號失敗");

        let (ecs_tx1, mut bridge1) = create_network_bridge(16, 16);
        let (srv1, _cli1) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session1 = ClientSession::new(
            srv1,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(storage.entity_store())
        .with_ecs_bridge(ecs_tx1);
        session1.account = Some("custom_acct".to_string());
        advance_to_state(&mut session1, SessionState::CharSelect).await;

        session1
            .handle_packet(UoPacket::CreateCharacter {
                name: "Elara".to_string(),
                profession: profession::MAGE,
                gender_race: 5,
                female: true,
                race: 1,
                strength: 18,
                dexterity: 22,
                intelligence: 40,
                skills: vec![(25, 50), (16, 30), (46, 20)],
                skin_hue: 0x03EA,
                hair_style: 0x2FCD,
                hair_hue: 0x0455,
                facial_hair_style: 0,
                facial_hair_hue: 0,
                city_index: 4,
                shirt_hue: 0x0150,
                pants_hue: 0x0260,
            })
            .await
            .expect("創角應成功");

        let cmds1 = bridge1.drain_commands();
        let created_profile = cmds1
            .iter()
            .find_map(|c| match c {
                NetToEcsCommand::PlayerEnterWorld { profile, .. } => Some((**profile).clone()),
                _ => None,
            })
            .expect("應送出攜帶完整 PlayerInitProfile 的 PlayerEnterWorld");

        assert_eq!(created_profile.strength, 18);
        assert_eq!(created_profile.dexterity, 22);
        assert_eq!(created_profile.intelligence, 40);
        assert_eq!(created_profile.max_hit_points, 59); // 50 + 18/2
        assert_eq!(created_profile.max_stamina, 22);
        assert_eq!(created_profile.max_mana, 40);
        assert_eq!(created_profile.max_weight, 103); // 40 + (18*7)/2
        assert_eq!(created_profile.appearance.body_type, BODY_ELF_FEMALE);
        assert_eq!(created_profile.appearance.skin_hue, 0x03EA);
        assert_eq!(created_profile.appearance.hair_style, 0x2FCD);
        assert_eq!(created_profile.appearance.hair_hue, 0x0455);
        assert_eq!(created_profile.appearance.profession, profession::MAGE);
        assert_eq!(created_profile.appearance.shirt_hue, 0x0150);
        assert_eq!(created_profile.appearance.pants_hue, 0x0260);
        assert_eq!(
            created_profile.skills,
            vec![(25, 500), (16, 300), (46, 200)]
        );

        // 第二個會話選擇角色重登：應從 SQLite 完整還原三圍、衍生上限、技能與外觀
        let (ecs_tx2, mut bridge2) = create_network_bridge(16, 16);
        let (srv2, _cli2) = duplex(8192);
        let mut session2 = ClientSession::new(
            srv2,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(storage.entity_store())
        .with_ecs_bridge(ecs_tx2);
        session2.account = Some("custom_acct".to_string());
        advance_to_state(&mut session2, SessionState::CharSelect).await;

        session2
            .handle_packet(UoPacket::SelectCharacter {
                name: "Elara".to_string(),
            })
            .await
            .expect("重登選角應成功");

        let cmds2 = bridge2.drain_commands();
        let restored_profile = cmds2
            .iter()
            .find_map(|c| match c {
                NetToEcsCommand::PlayerEnterWorld { profile, .. } => Some((**profile).clone()),
                _ => None,
            })
            .expect("重登應送出完整還原的 PlayerInitProfile");

        assert_eq!(restored_profile.strength, created_profile.strength);
        assert_eq!(restored_profile.dexterity, created_profile.dexterity);
        assert_eq!(restored_profile.intelligence, created_profile.intelligence);
        assert_eq!(
            restored_profile.max_hit_points,
            created_profile.max_hit_points
        );
        assert_eq!(restored_profile.max_stamina, created_profile.max_stamina);
        assert_eq!(restored_profile.max_mana, created_profile.max_mana);
        assert_eq!(restored_profile.max_weight, created_profile.max_weight);
        assert_eq!(restored_profile.appearance, created_profile.appearance);
        // SkillSet 載入排序為 skill_id 升冪
        assert_eq!(
            restored_profile.skills,
            vec![(16, 300), (25, 500), (46, 200)]
        );
    }

    fn assert_0xa9_slots_cities_and_flags(pkt_a9: &[u8], expected_names: &[&str]) {
        assert_eq!(pkt_a9[0], 0xA9);
        assert_eq!(pkt_a9[3], 7, "0xA9 槽位數應為 7");
        let expected: Vec<String> = expected_names.iter().map(|s| s.to_string()).collect();
        assert_eq!(parse_0xa9_character_names(pkt_a9), expected);
        for slot in expected_names.len()..7 {
            let off = 4 + slot * 60;
            assert!(
                pkt_a9[off..off + 60].iter().all(|&b| b == 0),
                "空槽位 {} 應全為 NUL",
                slot
            );
        }
        let city_count_off = 4 + 7 * 60;
        assert_eq!(pkt_a9[city_count_off], 6, "0xA9 應含 6 個起始城市");
        let flags_off = city_count_off + 1 + 6 * 89;
        let flags = u32::from_be_bytes([
            pkt_a9[flags_off],
            pkt_a9[flags_off + 1],
            pkt_a9[flags_off + 2],
            pkt_a9[flags_off + 3],
        ]);
        assert_eq!(flags & 0x0004, 0, "不得開啟 OneCharacterSlot");
        assert_eq!(flags & 0x0010, 0, "不得開啟 SlotLimit");
        assert_ne!(flags & 0x0080, 0, "應開啟 SE 旗標");
    }

    #[tokio::test]
    async fn test_create_second_character_persists_and_appears_in_list() {
        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("multi_acct", "pass123", "multi@example.com")
            .expect("建立測試帳號失敗");

        // 1. 建立第一個角色 HeroOne
        let (mut s1, _c1) = build_test_session(&storage);
        s1.account = Some("multi_acct".to_string());
        advance_to_state(&mut s1, SessionState::CharSelect).await;
        s1.handle_packet(make_create_char("HeroOne", 2, 0))
            .await
            .expect("建立第一個角色應成功");
        assert_eq!(s1.state(), &SessionState::InGame);
        let serial1 = s1.player_serial().expect("第一個角色應有合法 serial");

        // 2. 重登 SelectServer：驗證先 0xB9 後 0xA9（1 位角色 + 6 個空槽 + 6 起始城市）
        let (mut s2, mut c2) = build_test_session(&storage);
        s2.account = Some("multi_acct".to_string());
        advance_to_state(&mut s2, SessionState::SelectingServer).await;
        s2.handle_packet(UoPacket::SelectServer { index: 0 })
            .await
            .expect("SelectServer 應成功");
        let pkt_b9 = read_packet_bytes(&mut c2).await;
        assert_eq!(pkt_b9[0], 0xB9);
        let pkt_a9_1 = read_packet_bytes(&mut c2).await;
        assert_0xa9_slots_cities_and_flags(&pkt_a9_1, &["HeroOne"]);
        let _bf1 = read_packet_bytes(&mut c2).await;
        let _ac1 = read_packet_bytes(&mut c2).await;

        // 3. 在 CharSelect 建立第二個角色 HeroTwo
        s2.handle_packet(make_create_char("HeroTwo", 0, 0))
            .await
            .expect("建立第二個角色應成功");
        assert_eq!(s2.state(), &SessionState::InGame);
        let serial2 = s2.player_serial().expect("第二個角色應有合法 serial");
        assert_ne!(serial1, serial2, "兩位角色 serial 不得碰撞");

        // 4. 再次重登驗證 0xA9 同時包含兩位角色與 5 個空槽
        let (mut s3, mut c3) = build_test_session(&storage);
        s3.account = Some("multi_acct".to_string());
        advance_to_state(&mut s3, SessionState::SelectingServer).await;
        s3.handle_packet(UoPacket::SelectServer { index: 0 })
            .await
            .expect("第二次重登 SelectServer 應成功");
        let pkt_b9_3 = read_packet_bytes(&mut c3).await;
        assert_eq!(pkt_b9_3[0], 0xB9);
        let pkt_a9_2 = read_packet_bytes(&mut c3).await;
        assert_0xa9_slots_cities_and_flags(&pkt_a9_2, &["HeroOne", "HeroTwo"]);
        let _bf2 = read_packet_bytes(&mut c3).await;
        let _ac2 = read_packet_bytes(&mut c3).await;
    }

    #[tokio::test]
    async fn test_delete_character_then_create_new_character_refreshes_list() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("recreate_acct", "pass123", "recreate@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("recreate_acct", "HeroOne", 801)
            .expect("建立角色 HeroOne 失敗");
        account_store
            .create_character("recreate_acct", "HeroTwo", 802)
            .expect("建立角色 HeroTwo 失敗");

        let (mut s1, mut c1) = build_test_session(&storage);
        s1.account = Some("recreate_acct".to_string());
        advance_to_state(&mut s1, SessionState::CharSelect).await;

        // 1. 以 ClassicUO 格式（空名稱 + slot_index=1）刪除 HeroTwo
        s1.handle_packet(UoPacket::DeleteCharacter {
            char_name: String::new(),
            slot_index: 1,
            client_ip: [127, 0, 0, 1],
        })
        .await
        .expect("刪除角色 HeroTwo 應成功");

        let pkt_a9_after_del = read_packet_bytes(&mut c1).await;
        let _pkt_ac_after_del = read_packet_bytes(&mut c1).await;
        let pkt_86_after_del = read_packet_bytes(&mut c1).await;
        assert_0xa9_slots_cities_and_flags(&pkt_a9_after_del, &["HeroOne"]);
        assert_0x86_slots(&pkt_86_after_del, &["HeroOne"]);

        // 2. 刪除後在同一 CharSelect 會話直接建立新角色 HeroThree
        s1.handle_packet(make_create_char("HeroThree", 2, 0))
            .await
            .expect("刪除角色後建立新角色 HeroThree 應成功");
        assert_eq!(s1.state(), &SessionState::InGame);
        assert_eq!(s1.character_name(), Some("HeroThree"));

        // 3. 重登驗證角色列表刷新為 HeroOne + HeroThree
        let (mut s2, mut c2) = build_test_session(&storage);
        s2.account = Some("recreate_acct".to_string());
        advance_to_state(&mut s2, SessionState::SelectingServer).await;
        s2.handle_packet(UoPacket::SelectServer { index: 0 })
            .await
            .expect("重登 SelectServer 應成功");
        let pkt_b9 = read_packet_bytes(&mut c2).await;
        assert_eq!(pkt_b9[0], 0xB9);
        let pkt_a9_final = read_packet_bytes(&mut c2).await;
        assert_0xa9_slots_cities_and_flags(&pkt_a9_final, &["HeroOne", "HeroThree"]);
        let _bf = read_packet_bytes(&mut c2).await;
        let _ac = read_packet_bytes(&mut c2).await;
    }

    #[tokio::test]
    async fn test_delete_first_of_two_characters_shifts_slot_and_refreshes_all_packets() {
        let (_dir, storage) = test_storage();
        let account_store = storage.account_store();
        account_store
            .create_account("shift_acct", "pass123", "shift@example.com")
            .expect("建立測試帳號失敗");
        account_store
            .create_character("shift_acct", "Arthur", 901)
            .expect("建立角色 Arthur 失敗");
        account_store
            .create_character("shift_acct", "Merlin", 902)
            .expect("建立角色 Merlin 失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("shift_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        // 1. 以 ClassicUO 格式（空名稱 + slot_index=0）刪除第 0 個角色 Arthur
        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: String::new(),
                slot_index: 0,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("刪除第 0 個角色 Arthur 應成功");

        let pkt_a9_1 = read_packet_bytes(&mut client).await;
        let pkt_ac_1 = read_packet_bytes(&mut client).await;
        let pkt_86_1 = read_packet_bytes(&mut client).await;
        assert_eq!(pkt_ac_1[0], 0xAC);
        assert_0xa9_slots_cities_and_flags(&pkt_a9_1, &["Merlin"]);
        assert_0x86_slots(&pkt_86_1, &["Merlin"]);

        let remaining_1 = account_store
            .get_characters("shift_acct", false)
            .expect("讀取剩餘角色失敗");
        assert_eq!(remaining_1.len(), 1);
        assert_eq!(remaining_1[0].name, "Merlin");

        // 2. 再以 slot_index=0 刪除前移後的 Merlin
        session
            .handle_packet(UoPacket::DeleteCharacter {
                char_name: String::new(),
                slot_index: 0,
                client_ip: [127, 0, 0, 1],
            })
            .await
            .expect("刪除前移後的 Merlin 應成功");

        let pkt_a9_2 = read_packet_bytes(&mut client).await;
        let pkt_ac_2 = read_packet_bytes(&mut client).await;
        let pkt_86_2 = read_packet_bytes(&mut client).await;
        assert_eq!(pkt_ac_2[0], 0xAC);
        assert_0xa9_slots_cities_and_flags(&pkt_a9_2, &[]);
        assert_0x86_slots(&pkt_86_2, &[]);

        assert!(
            account_store
                .get_characters("shift_acct", false)
                .expect("讀取剩餘角色失敗")
                .is_empty(),
            "全部角色刪除後應無剩餘角色"
        );
    }

    #[tokio::test]
    async fn test_britain_starting_city_spawn_and_login_sequence() {
        let spawn = SpawnLocation::from_starting_city(2, 0);
        assert_eq!(spawn, SpawnLocation::DEFAULT_BRITAIN);
        assert_eq!(
            (spawn.x, spawn.y, spawn.z, spawn.map_id, spawn.facing),
            (1496, 1628, 10, 0, 0)
        );

        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("brit_acct", "pass123", "brit@example.com")
            .expect("建立測試帳號失敗");

        let (mut session, mut client) = build_test_session(&storage);
        session.account = Some("brit_acct".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        session
            .handle_packet(make_create_char("BritHero", 2, 0))
            .await
            .expect("Britain 創角應成功");
        assert_eq!(session.state(), &SessionState::InGame);
        let serial = session.player_serial().expect("創角後應有 serial");

        let _bd = read_packet_bytes(&mut client).await;
        let _b9 = read_packet_bytes(&mut client).await;
        let _bc = read_packet_bytes(&mut client).await;
        let bf = read_packet_bytes(&mut client).await;
        assert_eq!(bf[5], 0, "Britain 應位於 Map 0");
        let map_loc = parse_0x1b_map_location(&read_packet_bytes(&mut client).await);
        assert_eq!(map_loc.serial, serial);
        assert_eq!((map_loc.x, map_loc.y, map_loc.z), (1496, 1628, 10));
        let draw_player = read_packet_bytes(&mut client).await;
        assert_eq!(draw_player[0], 0x20);
        assert_eq!(read_packet_bytes(&mut client).await, vec![0x55]);
    }

    #[tokio::test]
    async fn test_session_stage_timeouts_relax_during_char_select_and_in_game() {
        let (_dir, storage) = test_storage();
        let (mut session, _client) = build_test_session(&storage);

        assert_eq!(session.state(), &SessionState::Handshaking);
        assert_eq!(session.timeout_duration(), Duration::from_secs(120));

        assert!(session.transition_to(SessionState::Authenticating).is_ok());
        assert_eq!(session.timeout_duration(), Duration::from_secs(120));

        assert!(session.transition_to(SessionState::SelectingServer).is_ok());
        assert_eq!(session.timeout_duration(), Duration::from_secs(180));

        assert!(session.transition_to(SessionState::CharSelect).is_ok());
        assert_eq!(session.timeout_duration(), Duration::from_secs(600));

        // 模擬創角操作閒置 45 秒（過去 30 秒門檻會超時，現在應安全存活）
        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(45)) {
            session.last_activity = past;
        }
        assert!(!session.is_timed_out());
        assert!(session.validate_session().is_ok());

        assert!(session.transition_to(SessionState::InGame).is_ok());
        assert_eq!(session.timeout_duration(), Duration::from_secs(300));

        // 手動覆寫逾時門檻仍應即時生效
        session.timeout_duration = Duration::from_millis(1);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(session.is_timed_out());
        assert!(session.validate_session().is_err());
    }

    #[tokio::test]
    async fn test_create_character_and_enter_world_refresh_last_activity() {
        use crate::core::network_bridge::create_network_bridge;

        let (_dir, storage) = test_storage();
        assert!(
            storage
                .account_store()
                .create_account("slow_creator", "pass123", "slow@example.com")
                .is_ok()
        );

        let (ecs_tx, _bridge) = create_network_bridge(16, 16);
        let (server_stream, _client) = duplex(8192);
        let Ok(addr) = "127.0.0.1:2593".parse::<SocketAddr>() else {
            panic!("解析測試位址失敗");
        };
        let mut session = ClientSession::new(
            server_stream,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(storage.entity_store())
        .with_ecs_bridge(ecs_tx);

        session.account = Some("slow_creator".to_string());
        advance_to_state(&mut session, SessionState::CharSelect).await;

        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(45)) {
            session.last_activity = past;
        }
        let create_res = session
            .handle_packet(make_create_char("SlowCreator", 2, 0))
            .await;
        assert!(create_res.is_ok(), "創角應成功: {:?}", create_res);
        assert_eq!(session.state(), &SessionState::InGame);
        assert_eq!(session.timeout_duration(), Duration::from_secs(300));
        assert!(session.last_activity.elapsed() < Duration::from_secs(5));

        if let Some(past) = Instant::now().checked_sub(Duration::from_secs(45)) {
            session.last_activity = past;
        }
        let Some(sid) = session.session_id() else {
            panic!("session_id 應已配置");
        };
        let Some(serial) = session.player_serial() else {
            panic!("player_serial 應已配置");
        };
        let Some(entity_id) = session.player_entity_id() else {
            panic!("player_entity_id 應已配置");
        };
        let enter_res = session
            .handle_ecs_event(EcsToNetEvent::PlayerEnteredWorld {
                session_id: sid,
                player_serial: serial,
                player_entity_id: entity_id,
            })
            .await;
        assert!(matches!(enter_res, Ok(true)));
        assert!(session.last_activity.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn test_logout_and_tcp_eof_persist_position_stats_and_profile() {
        use crate::core::ecs::components::Transform;
        use crate::core::ecs::systems::combat::CombatStats;
        use crate::core::ecs::systems::persistence_system::{PersistenceConfig, PersistenceSystem};
        use crate::core::entity_mapping::EntityMappingManager;
        use crate::core::network_bridge::{
            SessionLink, create_network_bridge, process_network_commands_in_world,
        };
        use tokio::io::AsyncWriteExt;

        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("persist_pos_acct", "pass123", "pos@example.com")
            .expect("建立測試帳號失敗");

        let entity_store = storage.entity_store();
        let worker = storage
            .create_snapshot_worker(32)
            .expect("建立背景快照 worker 失敗");
        let (ecs_tx, bridge) = create_network_bridge(32, 32);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.insert_resource(
            PersistenceSystem::new(
                Some(entity_store.clone()),
                None,
                PersistenceConfig::default(),
            )
            .with_snapshot_worker(worker.clone()),
        );

        let world_arc = Arc::new(std::sync::Mutex::new(world));
        let world_tick = Arc::clone(&world_arc);
        let tick_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tick_stop_clone = Arc::clone(&tick_stop);
        let tick_thread = std::thread::spawn(move || {
            while !tick_stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                if let Ok(mut w) = world_tick.lock() {
                    process_network_commands_in_world(&mut w);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        // 1. 創角並進入世界，隨後修改座標 (x, y, z, map_id, facing)、血量與簡介
        let (srv1, mut cli1) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session1 = ClientSession::new(
            srv1,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(entity_store.clone())
        .with_ecs_bridge(ecs_tx.clone());
        session1.account = Some("persist_pos_acct".to_string());
        advance_to_state(&mut session1, SessionState::CharSelect).await;
        session1
            .handle_packet(make_create_char("Nomad", 2, 0))
            .await
            .expect("創角應成功");

        let h1 = tokio::spawn(async move { session1.run().await });

        // 等待 ECS 處理 PlayerEnterWorld
        let mut entered = false;
        for _ in 0..100 {
            if let Ok(mut w) = world_arc.lock()
                && w.query::<&SessionLink>().iter(&w).count() == 1
            {
                entered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(entered, "ECS 應已生成玩家實體");

        {
            let mut w = world_arc.lock().expect("取得世界鎖失敗");
            let mut q = w.query::<(&mut Transform, &mut CombatStats, &mut PlayerProfile)>();
            for (mut t, mut stats, mut prof) in q.iter_mut(&mut w) {
                t.position = Vec3::new(2555.0, 512.0, -5.0);
                t.map_id = 1;
                t.facing = 6;
                stats.hit_points = 37;
                prof.body = "Travelling across Trammel".to_string();
            }
        }

        // 送出 0xD1 正常登出並等候連線退出
        cli1.write_all(&[0xEF, 0x00, 0x00, 0x00, 0xD1, 0x01])
            .await
            .expect("寫入 0xD1 失敗");
        h1.await.expect("任務不應 panic").expect("登出應成功");
        let mut drained_cli1 = Vec::new();
        cli1.read_to_end(&mut drained_cli1)
            .await
            .expect("讀取登出端剩餘封包失敗");
        assert!(
            drained_cli1.windows(2).any(|w| w == [0xD1, 0x01]),
            "登出後應收到 0xD1 LogoutConfirm"
        );

        // 2. 重登選角並驗證位置與狀態未回到預設出生點
        let (srv2, cli2) = duplex(8192);
        let mut session2 = ClientSession::new(
            srv2,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(entity_store.clone())
        .with_ecs_bridge(ecs_tx.clone());
        session2.account = Some("persist_pos_acct".to_string());
        advance_to_state(&mut session2, SessionState::CharSelect).await;
        session2
            .handle_packet(UoPacket::SelectCharacter {
                name: "Nomad".to_string(),
            })
            .await
            .expect("重登選角應成功");

        let h2 = tokio::spawn(async move { session2.run().await });

        let mut restored_ok = false;
        for _ in 0..100 {
            if let Ok(mut w) = world_arc.lock() {
                let mut q = w.query::<(&Transform, &CombatStats, &PlayerProfile)>();
                if let Some((t, stats, prof)) = q.iter(&w).next() {
                    assert_eq!(t.position.x.round() as u16, 2555);
                    assert_eq!(t.position.y.round() as u16, 512);
                    assert_eq!(t.position.z.round() as i8, -5);
                    assert_eq!(t.map_id, 1);
                    assert_eq!(t.facing, 6);
                    assert_eq!(stats.hit_points, 37);
                    assert_eq!(prof.body, "Travelling across Trammel");
                    restored_ok = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(restored_ok, "重登後應完整還原最新座標、朝向、血量與簡介");

        // 再次移動並以 TCP EOF（直接關閉 client 端）異常斷線，驗證同樣持久化
        {
            let mut w = world_arc.lock().expect("取得世界鎖失敗");
            let mut q = w.query::<&mut Transform>();
            for mut t in q.iter_mut(&mut w) {
                t.position = Vec3::new(3001.0, 777.0, 12.0);
                t.map_id = 0;
                t.facing = 3;
            }
        }
        drop(cli2);
        h2.await.expect("任務不應 panic").expect("EOF 應乾淨退出");

        // 3. 第三次重登應還原 EOF 前的位置
        let (srv3, _cli3) = duplex(8192);
        let mut session3 = ClientSession::new(
            srv3,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(entity_store)
        .with_ecs_bridge(ecs_tx);
        session3.account = Some("persist_pos_acct".to_string());
        advance_to_state(&mut session3, SessionState::CharSelect).await;
        let chars = session3
            .load_account_characters()
            .await
            .expect("讀取角色應成功");
        let (spawn3, _) = session3.load_character_profile(&chars[0]).await;
        assert_eq!(spawn3.x, 3001);
        assert_eq!(spawn3.y, 777);
        assert_eq!(spawn3.z as i16, 12);
        assert_eq!(spawn3.map_id, 0);
        assert_eq!(spawn3.facing, 3);

        tick_stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = tick_thread.join();
        worker.shutdown().await.expect("關閉 worker 失敗");
    }

    #[tokio::test]
    async fn test_drop_backpack_item_to_ground_and_relog_session_roundtrip() {
        use crate::core::ecs::components::Item;
        use crate::core::ecs::events::{
            DetailedItemPickedUpEvent, ItemPickedUpEvent, ItemUsedEvent,
        };
        use crate::core::ecs::systems::inventory::Inventory;
        use crate::core::ecs::systems::persistence_system::{PersistenceConfig, PersistenceSystem};
        use crate::core::entity_mapping::EntityMappingManager;
        use crate::core::item_network::{ITEM_ID_DAGGER, ItemLocation};
        use crate::core::network_bridge::{
            SessionLink, create_network_bridge, process_network_commands_in_world,
        };
        use crate::network::codec::DROP_TO_GROUND;
        use tokio::io::AsyncWriteExt;

        let (_dir, storage) = test_storage();
        storage
            .account_store()
            .create_account("drop_item_acct", "pass123", "drop@example.com")
            .expect("建立測試帳號失敗");

        let entity_store = storage.entity_store();
        let worker = storage
            .create_snapshot_worker(32)
            .expect("建立背景快照 worker 失敗");
        let (ecs_tx, bridge) = create_network_bridge(32, 32);

        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<bevy_ecs::message::Messages<ItemUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<ItemPickedUpEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DetailedItemPickedUpEvent>>();
        world.insert_resource(
            PersistenceSystem::new(
                Some(entity_store.clone()),
                None,
                PersistenceConfig::default(),
            )
            .with_snapshot_worker(worker.clone()),
        );

        let world_arc = Arc::new(std::sync::Mutex::new(world));
        let world_tick = Arc::clone(&world_arc);
        let tick_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tick_stop_clone = Arc::clone(&tick_stop);
        let tick_thread = std::thread::spawn(move || {
            while !tick_stop_clone.load(std::sync::atomic::Ordering::Acquire) {
                if let Ok(mut w) = world_tick.lock() {
                    process_network_commands_in_world(&mut w);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        let (srv1, mut cli1) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session1 = ClientSession::new(
            srv1,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(entity_store.clone())
        .with_ecs_bridge(ecs_tx.clone());
        session1.account = Some("drop_item_acct".to_string());
        advance_to_state(&mut session1, SessionState::CharSelect).await;
        session1
            .handle_packet(make_create_char("Dropper", 2, 0))
            .await
            .expect("創角應成功");

        let h1 = tokio::spawn(async move { session1.run().await });

        let mut player_info = None;
        for _ in 0..100 {
            if let Ok(mut w) = world_arc.lock() {
                let mut q = w.query::<(Entity, &SessionLink, &Inventory)>();
                if let Some((pe, link, inv)) = q.iter(&w).next() {
                    let dagger_serial = inv
                        .items
                        .iter()
                        .copied()
                        .find(|&e| {
                            w.get::<Item>(e)
                                .is_some_and(|i| i.item_id == ITEM_ID_DAGGER)
                        })
                        .and_then(|e| w.resource::<EntityMappingManager>().get_serial(e));
                    if let Some(ds) = dagger_serial {
                        player_info = Some((pe, link.session_id, link.player_serial, ds));
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (_pe, sid1, player_serial, dagger_serial) =
            player_info.expect("應已生成玩家與新手匕首");

        // 拾起匕首並丟到地上
        ecs_tx
            .send(NetToEcsCommand::PlayerLiftItem {
                session_id: sid1,
                player_serial,
                item_serial: dagger_serial,
                amount: 1,
            })
            .await
            .expect("送出拾取命令失敗");
        ecs_tx
            .send(NetToEcsCommand::PlayerDropItem {
                session_id: sid1,
                player_serial,
                item_serial: dagger_serial,
                x: 1497,
                y: 1628,
                z: 10,
                container: DROP_TO_GROUND,
            })
            .await
            .expect("送出放下至地面命令失敗");

        // 確認 ECS 已完成丟棄再登出
        let mut dropped = false;
        for _ in 0..100 {
            if let Ok(mut w) = world_arc.lock() {
                let cnt = w
                    .query::<(&Item, &ItemLocation)>()
                    .iter(&w)
                    .filter(|(it, loc)| {
                        it.item_id == ITEM_ID_DAGGER && **loc == ItemLocation::Ground
                    })
                    .count();
                if cnt == 1 {
                    dropped = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(dropped, "匕首應已丟到地上");

        cli1.write_all(&[0xEF, 0x00, 0x00, 0x00, 0xD1, 0x01])
            .await
            .expect("寫入 0xD1 失敗");
        h1.await.expect("任務不應 panic").expect("登出應成功");

        // 第二次登入選角：地上應只有 1 把匕首，且背包不再重新生成匕首
        let (srv2, _cli2) = duplex(8192);
        let mut session2 = ClientSession::new(
            srv2,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_entity_store(entity_store)
        .with_ecs_bridge(ecs_tx);
        session2.account = Some("drop_item_acct".to_string());
        advance_to_state(&mut session2, SessionState::CharSelect).await;
        session2
            .handle_packet(UoPacket::SelectCharacter {
                name: "Dropper".to_string(),
            })
            .await
            .expect("重登選角應成功");

        let mut verified = false;
        for _ in 0..100 {
            if let Ok(mut w) = world_arc.lock() {
                let mut q = w.query::<(&SessionLink, &Inventory)>();
                if let Some((_, inv)) = q.iter(&w).next() {
                    let has_dagger_in_bp = inv.items.iter().any(|&e| {
                        w.get::<Item>(e)
                            .is_some_and(|i| i.item_id == ITEM_ID_DAGGER)
                    });
                    assert!(!has_dagger_in_bp, "重登後背包不應再次出現匕首");
                    assert_eq!(inv.items.len(), 2, "背包應只剩金幣與繃帶 2 件物品");
                    let ground_daggers = w
                        .query::<(&Item, &ItemLocation)>()
                        .iter(&w)
                        .filter(|(it, loc)| {
                            it.item_id == ITEM_ID_DAGGER && **loc == ItemLocation::Ground
                        })
                        .count();
                    assert_eq!(ground_daggers, 1, "地面上應保留原本的 1 把匕首");
                    verified = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(verified, "應完成重登後地面與背包物品不重複驗證");

        tick_stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = tick_thread.join();
        worker.shutdown().await.expect("關閉 worker 失敗");
    }

    #[tokio::test]
    async fn test_virtue_text_command_and_gump_response_validation() {
        use crate::core::ecs::systems::virtues::VIRTUE_GUMP_ID;
        use crate::core::network_bridge::create_network_bridge;

        let (_dir, storage) = test_storage();
        let (ecs_tx, mut bridge) = create_network_bridge(32, 32);
        let (server_stream, _client) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session = ClientSession::new(
            server_stream,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx);
        let sid = session.session_id().expect("應分配 SessionId");
        session.player_serial = Some(0x2A);

        let virtue_text_pkt = UoPacket::TextCommand {
            cmd_type: TEXT_CMD_VIRTUE,
            args: String::new(),
        };
        let virtue_gump_resp = UoPacket::GumpResponse {
            serial: 0x2A,
            gump_id: VIRTUE_GUMP_ID,
            button_id: 1,
            switches: Vec::new(),
            text_entries: Vec::new(),
        };

        // 非 InGame 狀態拒絕 0x12 與 0xB1
        assert!(!session.can_handle_packet(&virtue_text_pkt));
        assert!(!session.can_handle_packet(&virtue_gump_resp));
        let _ = bridge.drain_commands();
        session.handle_text_command(TEXT_CMD_VIRTUE, "");
        assert!(
            session
                .handle_packet(virtue_gump_resp.clone())
                .await
                .is_err(),
            "非 InGame 狀態應拒絕 GumpResponse"
        );
        assert!(bridge.drain_commands().is_empty());

        // 進入 InGame 但缺少 player_serial 時仍安全拒絕
        advance_to_state(&mut session, SessionState::CharSelect).await;
        session
            .transition_to(SessionState::InGame)
            .expect("應成功進入 InGame");
        session.player_serial = None;
        let _ = bridge.drain_commands();
        session.handle_text_command(TEXT_CMD_VIRTUE, "");
        assert!(bridge.drain_commands().is_empty());

        // 恢復合法 player_serial，含控制字元的畸形參數仍拒絕
        session.player_serial = Some(0x2A);
        session.handle_text_command(TEXT_CMD_VIRTUE, "\x07bad");
        assert!(bridge.drain_commands().is_empty());

        // 合法 0x12/0xF4 與 0xB1 Virtue Gump 回應應正確轉發至 ECS
        session
            .handle_packet(virtue_text_pkt)
            .await
            .expect("InGame 0x12/0xF4 應成功處理");
        session
            .handle_packet(virtue_gump_resp)
            .await
            .expect("InGame 0xB1 應成功處理");

        let cmds = bridge.drain_commands();
        assert_eq!(cmds.len(), 2);
        assert!(matches!(
            cmds[0],
            NetToEcsCommand::OpenVirtueGump {
                session_id,
                player_serial: 0x2A,
            } if session_id == sid
        ));
        assert!(matches!(
            cmds[1],
            NetToEcsCommand::PlayerGumpResponse {
                session_id,
                player_serial: 0x2A,
                gump_id: VIRTUE_GUMP_ID,
                button_id: 1,
                ..
            } if session_id == sid
        ));
    }

    /// `0x12/0x27` 是「從法術書施法」（ClassicUO `Send_CastSpellFromBook`，參數
    /// `<spell_id> <book_serial>`），不可解讀為開啟法術書；`0x12/0x43` 才是開啟法術書。
    ///
    /// 若把 `0x27` 當成開啟，客戶端每次從書中施法都會收到 `0x24` 而 Dispose 重建
    /// `SpellbookGump`（頁碼強制重置為 1），造成翻頁點擊看似無效。
    #[tokio::test]
    async fn test_cast_spell_from_book_does_not_open_spellbook() {
        use crate::core::network_bridge::create_network_bridge;

        let (_dir, storage) = test_storage();
        let (ecs_tx, mut bridge) = create_network_bridge(32, 32);
        let (server_stream, _client) = duplex(8192);
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        let mut session = ClientSession::new(
            server_stream,
            addr,
            storage.account_store(),
            Config::default().server,
        )
        .with_ecs_bridge(ecs_tx);
        let sid = session.session_id().expect("應分配 SessionId");

        advance_to_state(&mut session, SessionState::CharSelect).await;
        session
            .transition_to(SessionState::InGame)
            .expect("應成功進入 InGame");
        session.player_serial = Some(0x2A);
        let _ = bridge.drain_commands();

        // 0x27 = 從法術書施法：只派發 CastSpellReq，絕不派發 OpenSpellbook
        session
            .handle_packet(UoPacket::TextCommand {
                cmd_type: TEXT_CMD_CAST_SPELL_FROM_BOOK,
                args: "42 0x40001000".to_string(),
            })
            .await
            .expect("InGame 0x12/0x27 應成功處理");
        let cmds = bridge.drain_commands();
        assert_eq!(cmds.len(), 1, "0x27 應恰好派發一個 ECS 命令");
        assert!(
            matches!(
                cmds[0],
                NetToEcsCommand::CastSpellReq {
                    session_id,
                    player_serial: 0x2A,
                    spell_id: 42,
                } if session_id == sid
            ),
            "0x27 應派發從法術書施法請求，實際 {:?}",
            cmds[0]
        );

        // 0x43 = 開啟法術書（參數為 1 byte 類型，經 NUL 去除後可能為空字串）
        session
            .handle_packet(UoPacket::TextCommand {
                cmd_type: TEXT_CMD_OPEN_SPELLBOOK,
                args: String::new(),
            })
            .await
            .expect("InGame 0x12/0x43 應成功處理");
        let cmds = bridge.drain_commands();
        assert_eq!(cmds.len(), 1, "0x43 應恰好派發一個 ECS 命令");
        assert!(
            matches!(
                cmds[0],
                NetToEcsCommand::OpenSpellbook {
                    session_id,
                    player_serial: 0x2A,
                } if session_id == sid
            ),
            "0x43 應派發開啟法術書請求"
        );
    }

    #[test]
    fn test_parse_client_version() {
        assert_eq!(parse_client_version("6.0.1.1"), Some((6, 0, 1, 1)));
        assert_eq!(parse_client_version("7.0.100"), Some((7, 0, 100, 0)));
        assert_eq!(parse_client_version("7.0.100+"), Some((7, 0, 100, 0)));
        assert_eq!(parse_client_version(""), None);
        assert_eq!(parse_client_version("abc"), None);
        assert_eq!(parse_client_version("7.x"), None);
    }

    #[test]
    fn test_use_world_item_0xf3() {
        assert!(use_world_item_0xf3(0x457E, Some((7, 0, 102, 3))));
        assert!(use_world_item_0xf3(0x457E, Some((7, 0, 9, 0))));
        assert!(!use_world_item_0xf3(0x457E, Some((6, 0, 1, 1))));
        assert!(!use_world_item_0xf3(0x457E, Some((7, 0, 8, 9))));
        assert!(!use_world_item_0xf3(0x457E, None));
        assert!(!use_world_item_0xf3(0x1515, Some((7, 0, 102, 3))));
    }
}
