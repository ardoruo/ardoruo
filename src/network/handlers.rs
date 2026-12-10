use crate::network::codec::UoPacket;
use crate::persistence::{AccountStore, PersistenceError};
use std::sync::Arc;
use tracing::{error, info};

pub struct PacketHandler {
    account_store: Arc<dyn AccountStore>,
}

impl PacketHandler {
    pub fn new(account_store: Arc<dyn AccountStore>) -> Self {
        Self { account_store }
    }

    pub async fn handle(&self, packet: UoPacket) {
        match packet {
            UoPacket::Seed(seed) => {
                info!("🌱 處理種子握手: 0x{:08X}", seed);
            }
            UoPacket::LoginRequest { account, password } => {
                info!("🔑 收到登錄請求 - 帳號: {}, 密碼: {}", account, password);

                // 使用 AccountStore 進行身份驗證，透過 spawn_blocking 避免阻塞 Tokio Worker
                // 注意：這裡需要客戶端IP地址，但在當前上下文中無法獲取
                // 暫時使用"127.0.0.1"作為佔位符
                let store = Arc::clone(&self.account_store);
                let auth_res = tokio::task::spawn_blocking(move || {
                    store.authenticate(&account, &password, "127.0.0.1")
                })
                .await
                .unwrap_or_else(|e| {
                    Err(PersistenceError::Custom(format!("阻塞認證任務失敗: {}", e)))
                });

                match auth_res {
                    Ok(account_data) => {
                        info!("✅ 身份驗證成功: {}", account_data.username);
                        // 這裡可以發送登錄成功封包
                    }
                    Err(e) => {
                        error!("❌ 身份驗證失敗: {}", e);
                        // 這裡可以發送登錄失敗封包
                    }
                }
            }
            UoPacket::VersionOk => {
                info!("✅ 客戶端版本確認 (Version OK)");
            }
            UoPacket::ServerList { servers } => {
                for (name, ip, port, timezone) in &servers {
                    info!(
                        "📤 發送 ServerList (0xA8): {} -> {}.{}.{}.{}:{}, 時區: {}",
                        name, ip[0], ip[1], ip[2], ip[3], port, timezone
                    );
                }
            }
            UoPacket::LoginRejection { reason } => {
                info!("📤 邏輯層發出拒絕信號，原因代碼: {}", reason);
            }
            UoPacket::LoginSeed { seed } => {
                info!("🌱 發送 LoginSeed: 0x{:08X}", seed);
            }
            UoPacket::Ping { seed } => {
                info!("🏓 發送 Ping: {}", seed);
            }
            UoPacket::ClientVersion { version } => {
                info!("📥 收到客戶端版本: {}", version);
            }

            UoPacket::SelectServer { index } => {
                info!("🎮 收到選擇伺服器請求，索引: {}", index);
            }
            UoPacket::Relay { ip, port, .. } => {
                info!(
                    "🚀 正在重定向客戶端至遊戲服 -> {}.{}.{}.{}:{}",
                    ip[0], ip[1], ip[2], ip[3], port
                );
            }
            UoPacket::GameLogin { account, .. } => {
                info!("🕹️ 處理遊戲服邏輯: {}", account);
            }
            UoPacket::CharactersList => {
                info!("📜 顯示角色清單");
            }
            UoPacket::CharactersListResponse { characters } => {
                info!("📜 發送角色清單（共 {} 位角色）", characters.len());
            }
            UoPacket::LoginComplete => {
                info!("✅ 登錄完成，準備進入遊戲世界");
            }
            UoPacket::CityList => {
                info!("🏙️ 顯示城市清單");
            }
            UoPacket::Features => {
                info!("⚙️ 處理客戶端功能啟用");
            }
            UoPacket::DisableCompression => {
                info!("❌ 客戶端請求禁用壓縮");
            }
            UoPacket::CreateCharacter {
                name,
                city_index,
                race,
                ..
            } => {
                info!(
                    "🆕 處理創建角色請求，角色名: {}, city_index: {}, race: {}",
                    name, city_index, race
                );
            }
            UoPacket::SelectCharacter { name } => {
                info!("🎯 處理選擇角色請求，角色名: {}", name);
            }
            UoPacket::DeleteCharacter {
                char_name,
                slot_index,
                client_ip,
            } => {
                info!(
                    "🗑️ 處理刪除角色請求，角色名: {}, slot_index: {}, client_ip: {:?}",
                    char_name, slot_index, client_ip
                );
            }
            // 處理發送給客戶端的狀態包（只需打印日誌確認邏輯已觸發）
            UoPacket::MapLocation { x, y, z, .. } => {
                info!("📍 設置玩家位置: {}, {}, {}", x, y, z);
            }

            UoPacket::Season { season } => {
                info!("🍂 設置季節: {:?}", season);
            }

            UoPacket::MapIndex { index } => {
                info!("🗺️ 設置地圖索引: {}", index);
            }
            UoPacket::MapIndexes { indexes, .. } => {
                info!("🗺️ 初始化地圖索引群: {:?}", indexes);
            }
            UoPacket::PlayerMove {
                direction,
                sequence,
            } => {
                info!("🎮 收到玩家移動封包: 方向={}, 序列={}", direction, sequence);
                // 移動處理已移至 movement_handler.rs
                // 由 MovementHandler::handle_packet 處理
            }
            UoPacket::Attack { target_serial } => {
                info!("⚔️ 收到攻擊封包: 目標序列={}", target_serial);
                // 實際分派由 ClientSession → NetToEcsCommand::PlayerAttackRequest → ECS 橋接器處理
            }
            UoPacket::ChatCommand { .. } => {
                // 實際分派由 ClientSession → NetToEcsCommand::PlayerChatCommand → ECS 橋接器處理
            }
            UoPacket::Speech { .. } | UoPacket::UnicodeSpeech { .. } => {
                // 語音由 ClientSession → NetToEcsCommand::PlayerSpeech 轉發至 ECS 廣播
            }
            UoPacket::DoubleClick { .. }
            | UoPacket::PickUpItem { .. }
            | UoPacket::DropItem { .. }
            | UoPacket::EquipRequest { .. }
            | UoPacket::GetPlayerStatus { .. }
            | UoPacket::MobileNameRequest { .. }
            | UoPacket::SingleClick { .. }
            | UoPacket::MegaClilocRequest { .. }
            | UoPacket::WarMode { .. }
            | UoPacket::CharProfileRequest { .. }
            | UoPacket::ExtendedCommand { .. }
            | UoPacket::EncodedCommand { .. }
            | UoPacket::DisconnectNotification
            | UoPacket::LogoutRequest
            | UoPacket::TextCommand { .. } => {
                // 由 ClientSession → NetToEcsCommand::UseActiveSkill / CastSpellReq → ECS 橋接器處理
            }
            UoPacket::Sound { .. } => {
                // 0x54 音效封包為伺服器→客戶端下發，不會作為客戶端輸入處理
            }
            UoPacket::DrawPlayer { .. }
            | UoPacket::WorldItem { .. }
            | UoPacket::ContainerOpen { .. }
            | UoPacket::AddToContainer(..)
            | UoPacket::ContainerContent { .. }
            | UoPacket::LiftReject { .. }
            | UoPacket::SpellbookContent { .. }
            | UoPacket::ClearAbilityIcon { .. }
            | UoPacket::MessageAscii { .. }
            | UoPacket::MessageUnicode { .. }
            | UoPacket::UpdateHealth { .. }
            | UoPacket::UpdateStamina { .. }
            | UoPacket::UpdateMana { .. }
            | UoPacket::StatusInfo { .. }
            | UoPacket::OpenPaperdoll { .. }
            | UoPacket::DrawObject { .. }
            | UoPacket::EquipUpdate { .. }
            | UoPacket::MovementReject { .. }
            | UoPacket::MovementAck { .. }
            | UoPacket::UpdateMobile { .. }
            | UoPacket::DeleteObject { .. }
            | UoPacket::SendSkills { .. }
            | UoPacket::CharProfileResponse { .. }
            | UoPacket::GenericGump { .. }
            | UoPacket::CharacterListUpdate { .. }
            | UoPacket::LogoutConfirm
            | UoPacket::HelpRequest
            | UoPacket::TargetRequest { .. }
            | UoPacket::GumpResponse { .. }
            | UoPacket::SkillLockUpdate { .. }
            | UoPacket::GraphicalEffect { .. }
            | UoPacket::CharacterAnimation { .. }
            | UoPacket::NewCharacterAnimation { .. }
            | UoPacket::BuffIcon { .. }
            | UoPacket::OpenBuyWindow { .. }
            | UoPacket::VendorSellList { .. }
            | UoPacket::BuyItems { .. }
            | UoPacket::SellItems { .. }
            | UoPacket::MobileNameResponse { .. }
            | UoPacket::OplInfo { .. }
            | UoPacket::MegaClilocResponse { .. }
            | UoPacket::SecureTrade { .. }
            | UoPacket::QuestArrow { .. }
            | UoPacket::ChatMessage { .. }
            | UoPacket::HousePlacementView { .. } => {
                // 伺服器出站封包，不需於舊版入站處理器執行動作
            }
        }
    }
}
