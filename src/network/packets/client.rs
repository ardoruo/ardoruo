/// 客戶端封包定義
/// 範圍：0x80-0xFF
///
/// 參考：ClassicUO 協議文檔
/// https://github.com/ClassicUO/ClassicUO/blob/master/src/Network/PacketHandlers.cs

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ClientPacket {
    /// 0xEF - Seed 握手（客戶端連接時發送的第一個封包）
    Seed { seed: u32 },
    /// 0x80 - 帳號登錄請求
    LoginRequest { account: String, password: String },
    /// 0x82 - 登錄拒絕（服務器發送，這裡保留為兼容性）
    LoginRejection { reason: u8 },
    /// 0x91 - 遊戲服務器登錄
    GameLogin {
        key: u32,
        account: String,
        password: String,
    },
    /// 0xA0 - 選擇遊戲服務器
    SelectServer { index: u16 },
    /// 0x5D - 選擇角色登入遊戲
    SelectCharacter { index: u8, name: String },
    /// 0xA9 - 請求角色列表
    CharactersList,
    /// 0x00 - 創建新角色
    CreateCharacter { name: String },
    /// 0x02 - 玩家移動（保留）
    PlayerMove { direction: u8, sequence: u8 },
    /// 0x03 - 人物朝向（保留）
    Turn { direction: u8 },
    /// 0x05 - 攻擊請求（保留）
    Attack { target_serial: u32 },
    /// 0x07 - 使用技能（保留）
    UseSkill { skill_id: u8 },
    /// 0x12 - 客戶端語言選擇（保留）
    ClientLanguage { language: String },
    /// 0x34 - 物品使用（保留）
    UseItem { serial: u32 },
    /// 0xBD - 客戶端版本
    ClientVersion { version: String },
    /// 0x73 - Ping 回應
    PollReply { seed: u8 },
    /// 0x73 - 客戶端初始化完成（保留）
    ClientInitialization,
    /// 0x80-0xFF 範圍內的其他封包
    Raw { id: u8, data: Vec<u8> },
}

#[allow(dead_code)]
impl ClientPacket {
    /// 獲取封包 ID
    pub fn packet_id(&self) -> u8 {
        match self {
            ClientPacket::Seed { .. } => 0xEF,
            ClientPacket::LoginRequest { .. } => 0x80,
            ClientPacket::LoginRejection { .. } => 0x82,
            ClientPacket::GameLogin { .. } => 0x91,
            ClientPacket::SelectServer { .. } => 0xA0,
            ClientPacket::SelectCharacter { .. } => 0x5D,
            ClientPacket::CharactersList => 0xA9,
            ClientPacket::CreateCharacter { .. } => 0x00,
            ClientPacket::PlayerMove { .. } => 0x02,
            ClientPacket::Turn { .. } => 0x02,
            ClientPacket::Attack { .. } => 0x05,
            ClientPacket::UseSkill { .. } => 0x07,
            ClientPacket::ClientLanguage { .. } => 0x12,
            ClientPacket::UseItem { .. } => 0x34,
            ClientPacket::ClientVersion { .. } => 0xBD,
            ClientPacket::PollReply { .. } => 0x73,
            ClientPacket::ClientInitialization => 0x73,
            ClientPacket::Raw { id, .. } => *id,
        }
    }

    /// 檢查是否為登錄相關封包
    pub fn is_login_packet(&self) -> bool {
        matches!(
            self,
            ClientPacket::Seed { .. }
                | ClientPacket::LoginRequest { .. }
                | ClientPacket::GameLogin { .. }
                | ClientPacket::SelectServer { .. }
                | ClientPacket::SelectCharacter { .. }
                | ClientPacket::CreateCharacter { .. }
        )
    }
}
