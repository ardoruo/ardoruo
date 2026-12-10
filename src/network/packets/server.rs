/// 服務器封包定義
/// 範圍：0x00-0xBF
///
/// 參考：ClassicUO 協議文檔
/// https://github.com/ClassicUO/ClassicUO/blob/master/src/Network/PacketHandlers.cs

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ServerPacket {
    /// 0x01 - 刪除角色（保留）
    DeleteCharacter,
    /// 0x02 - 登錄種子（服務器加密初始化）
    /// 用於向客戶端發送服務器 seed，啟動加密協商
    LoginSeed { seed: u32 },
    /// 0x07 - 遊戲服務器列表（保留）
    GameServerList,
    /// 0x1B - 玩家位置確認
    /// 0x1B = MapLocation
    MapLocation {
        x: u16,
        y: u16,
        z: u16,
        body_type: u16,
    },
    /// 0x1D - 登錄確認
    /// 告訴客戶端登錄已確認，進入遊戲世界
    LoginConfirm {
        character_serial: u32,
        body_type: u16,
        x: u16,
        y: u16,
        z: i8,
        direction: u8,
    },
    /// 0x20 - 物件狀態更新
    /// 發送玩家角色信息給客戶端
    UpdateObject {
        serial: u32,
        body: u16,
        x: u16,
        y: u16,
        z: i8,
        direction: u8,
    },
    /// 0x21 - 移動確認（保留）
    MovementAck,
    /// 0x22 - 移動拒絕（保留）
    MovementReject,
    /// 0x23 - 拖曳響應（保留）
    DragResponse,
    /// 0x24 - 攻擊響應（保留）
    AttackResponse,
    /// 0x2D - 新角色創建成功（保留）
    NewCharacterCreated,
    /// 0x2E - 角色創建失敗（保留）
    CharacterCreateFailed,
    /// 0x53 - 遊戲時鐘（保留）
    GameTime,
    /// 0x55 - 登錄完成
    /// 通知客戶端所有登錄數據已發送完成
    LoginComplete,
    /// 0x66 - 區域變化（保留）
    RegionChange,
    /// 0x6E - 物件信息（保留）
    ObjectInfo,
    /// 0x72 - 能力開關（保留）
    SetAbility,
    /// 0x73 - Ping (保持連接)
    Ping { seed: u8 },
    /// 0x77 - 可見物品列表（保留）
    VisibleItems,
    /// 0x78 - 玩家信息（保留）
    PlayerInfo,
    /// 0x7C - 容器內容（保留）
    ContainerContents,
    /// 0x82 - 登錄拒絕
    LoginRejection { reason: u8 },
    /// 0x68 - 登錄確認/角色狀態
    /// 告訴客戶端登錄已確認，進入遊戲世界
    LoginConfirmed {
        character_serial: u32,
        body_type: u16,
        x: u16,
        y: u16,
        z: i8,
        direction: u8,
    },
    /// 0x86 - 字符移動失敗（保留）
    MoveCharacterFailed,
    /// 0x8C - 重定向到遊戲服務器
    Relay { ip: [u8; 4], port: u16, key: u32 },
    /// 0xA1 - 更新生命值（保留）
    UpdateHealth,
    /// 0xA2 - 更新Mana（保留）
    UpdateMana,
    /// 0xA3 - 更新耐力（保留）
    UpdateStamina,
    /// 0xA8 - 遊戲伺服器列表
    /// servers: Vec<(name: String, ip: [u8; 4], port: u16, timezone: u8)>
    ServerList {
        servers: Vec<(String, [u8; 4], u16, u8)>,
    },
    /// 0xA9 - 角色列表
    CharactersList,
    /// 0xAA - 啟動遊戲（保留）
    StartGame,
    /// 0xAD - 選擇城市/出生點（保留）
    SelectCity,
    /// 0xB6 - 特性開關（保留）
    Features,
    /// 0xB9 - 客戶端功能開關
    ClientFeatures,
    /// 0xBD - 版本確認
    VersionOk,
    /// 0xBF - 擴展封包（保留）
    ExtendedPacket,
    /// 0xC1 - 季節變化
    Season { season: u8 },
    /// 0xC8 - 服務器最佳化信息（保留）
    ServerOptimization,
    /// 0xD6 - 顯示地圖（保留）
    DisplayMap,
    /// 0xDB - 角色概要（保留）
    CharacterProfile,
    /// 0xDC - 量子傳送（保留）
    Quantum,
    /// 0xDD - 粒子效果（保留）
    ParticleEffect,
    /// 0xDF - 設置槓桿/拉桿（保留）
    SetLever,
    /// 0xE2 - 粒子效果2（保留）
    ParticleEffect2,
    /// 0xE4 - UOP 協議封包（保留）
    UopPacket,
    /// 0xF0 - 客戶端加密初始化（保留）
    EncryptionInit,
    /// 0xF1 - 客戶端類型通知（保留）
    ClientType,
    /// 0xF3 - 顯示物質（保留）
    ShowMaterial,
    /// 0xFF - 封包分割標記（保留）
    PacketSplit,
    /// 禁用壓縮
    DisableCompression,
    /// 地圖索引
    MapIndex { index: u16 },
    /// 0x1B 的變體使用
    MapData { x: u16, y: u16, z: u16 },
}

#[allow(dead_code)]
impl ServerPacket {
    /// 獲取封包 ID
    pub fn packet_id(&self) -> u8 {
        match self {
            ServerPacket::DeleteCharacter => 0x01,
            ServerPacket::LoginSeed { .. } => 0x02,
            ServerPacket::GameServerList => 0x07,
            ServerPacket::MapLocation { .. } => 0x1B,
            ServerPacket::LoginConfirm { .. } => 0x1D,
            ServerPacket::UpdateObject { .. } => 0x20,
            ServerPacket::MovementAck => 0x21,
            ServerPacket::MovementReject => 0x22,
            ServerPacket::DragResponse => 0x23,
            ServerPacket::AttackResponse => 0x24,
            ServerPacket::NewCharacterCreated => 0x2D,
            ServerPacket::CharacterCreateFailed => 0x2E,
            ServerPacket::GameTime => 0x53,
            ServerPacket::LoginComplete => 0x55,
            ServerPacket::RegionChange => 0x66,
            ServerPacket::ObjectInfo => 0x6E,
            ServerPacket::SetAbility => 0x72,
            ServerPacket::Ping { .. } => 0x73,
            ServerPacket::VisibleItems => 0x77,
            ServerPacket::PlayerInfo => 0x78,
            ServerPacket::ContainerContents => 0x7C,
            ServerPacket::LoginRejection { .. } => 0x82,
            ServerPacket::MoveCharacterFailed => 0x86,
            ServerPacket::LoginConfirmed { .. } => 0x68,
            ServerPacket::Relay { .. } => 0x8C,
            ServerPacket::UpdateHealth => 0xA1,
            ServerPacket::UpdateMana => 0xA2,
            ServerPacket::UpdateStamina => 0xA3,
            ServerPacket::ServerList { .. } => 0xA8,
            ServerPacket::CharactersList => 0xA9,
            ServerPacket::StartGame => 0xAA,
            ServerPacket::SelectCity => 0xAD,
            ServerPacket::Features => 0xB6,
            ServerPacket::ClientFeatures => 0xB9,
            ServerPacket::VersionOk => 0xBD,
            ServerPacket::ExtendedPacket => 0xBF,
            ServerPacket::Season { .. } => 0xC1,
            ServerPacket::ServerOptimization => 0xC8,
            ServerPacket::DisplayMap => 0xD6,
            ServerPacket::CharacterProfile => 0xDB,
            ServerPacket::Quantum => 0xDC,
            ServerPacket::ParticleEffect => 0xDD,
            ServerPacket::SetLever => 0xDF,
            ServerPacket::ParticleEffect2 => 0xE2,
            ServerPacket::UopPacket => 0xE4,
            ServerPacket::EncryptionInit => 0xF0,
            ServerPacket::ClientType => 0xF1,
            ServerPacket::ShowMaterial => 0xF3,
            ServerPacket::PacketSplit => 0xFF,
            ServerPacket::DisableCompression => 0xBF,
            ServerPacket::MapIndex { .. } => 0xBF,
            ServerPacket::MapData { .. } => 0x1B,
        }
    }
}

/// `0x11` Status Bar Info 封包協議旗標（對齊 ClassicUO / ServUO）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StatusBarFlag {
    /// `0x00`：精簡血條模式（43 bytes），供怪物／NPC／非本人目標拉出血條
    Basic = 0x00,
    /// `0x04`：AOS 擴充狀態列（88 bytes，含五系抗性與武器傷害區間）
    Aos = 0x04,
    /// `0x05`：ML 擴充狀態列（91 bytes，含最大負重與種族，ClassicUO 7.0.x 預設）
    Ml = 0x05,
    /// `0x06`：KR/SA 完整擴充狀態列（121 bytes，含抗性上限與進階戰鬥屬性）
    KrSa = 0x06,
}

impl StatusBarFlag {
    /// 對應此旗標的 `0x11` 封包總位元組長度
    #[must_use]
    pub const fn packet_len(self) -> u16 {
        match self {
            Self::Basic => 43,
            Self::Aos => 88,
            Self::Ml => 91,
            Self::KrSa => 121,
        }
    }
}

/// `0x11` Status Bar Info 完整封包資料（支援 `flag = 0x00 / 0x04 / 0x05 / 0x06`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarInfoPacket {
    pub serial: u32,
    pub name: String,
    pub hp: u16,
    pub max_hp: u16,
    pub allow_name_change: bool,
    pub flag: StatusBarFlag,
    pub female: bool,
    pub strength: u16,
    pub dexterity: u16,
    pub intelligence: u16,
    pub stamina: u16,
    pub max_stamina: u16,
    pub mana: u16,
    pub max_mana: u16,
    pub gold: u32,
    /// 物理抗性／護甲（ClassicUO 狀態面板 AR / Physical Resist）
    pub physical_resist: u16,
    pub weight: u16,
    pub max_weight: u16,
    /// 0=Human, 1=Elf, 2=Gargoyle（編碼時自動 +1 轉為 UO 協議 1/2/3）
    pub race: u8,
    pub stat_cap: u16,
    pub followers: u8,
    pub max_followers: u8,
    pub fire_resist: u16,
    pub cold_resist: u16,
    pub poison_resist: u16,
    pub energy_resist: u16,
    pub luck: u16,
    pub damage_min: u16,
    pub damage_max: u16,
    pub tithing_points: u32,
    /// 以下為 `flag = 0x06` (KR/SA) 擴充欄位
    pub max_physical_resist: u16,
    pub max_fire_resist: u16,
    pub max_cold_resist: u16,
    pub max_poison_resist: u16,
    pub max_energy_resist: u16,
    pub defense_chance_increase: u16,
    pub max_defense_chance_increase: u16,
    pub hit_chance_increase: u16,
    pub swing_speed_increase: u16,
    pub damage_increase: u16,
    pub lower_reagent_cost: u16,
    pub spell_damage_increase: u16,
    pub faster_cast_recovery: u16,
    pub faster_casting: u16,
    pub lower_mana_cost: u16,
}

impl Default for StatusBarInfoPacket {
    fn default() -> Self {
        Self {
            serial: 0,
            name: String::new(),
            hp: 0,
            max_hp: 1,
            allow_name_change: false,
            flag: StatusBarFlag::Ml,
            female: false,
            strength: 10,
            dexterity: 10,
            intelligence: 10,
            stamina: 10,
            max_stamina: 10,
            mana: 10,
            max_mana: 10,
            gold: 0,
            physical_resist: 0,
            weight: 0,
            max_weight: 400,
            race: 0,
            stat_cap: 225,
            followers: 0,
            max_followers: 5,
            fire_resist: 0,
            cold_resist: 0,
            poison_resist: 0,
            energy_resist: 0,
            luck: 0,
            damage_min: 1,
            damage_max: 4,
            tithing_points: 0,
            max_physical_resist: 70,
            max_fire_resist: 70,
            max_cold_resist: 70,
            max_poison_resist: 70,
            max_energy_resist: 70,
            defense_chance_increase: 0,
            max_defense_chance_increase: 45,
            hit_chance_increase: 0,
            swing_speed_increase: 0,
            damage_increase: 0,
            lower_reagent_cost: 0,
            spell_damage_increase: 0,
            faster_cast_recovery: 0,
            faster_casting: 0,
            lower_mana_cost: 0,
        }
    }
}

impl StatusBarInfoPacket {
    /// 建立怪物／NPC／其他目標用的精簡血條封包（`flag = 0x00`, 43 bytes）
    #[must_use]
    pub fn compact_health_bar(serial: u32, name: String, hp: u16, max_hp: u16) -> Self {
        Self {
            serial,
            name,
            hp: hp.min(max_hp.max(1)),
            max_hp: max_hp.max(1),
            allow_name_change: false,
            flag: StatusBarFlag::Basic,
            ..Self::default()
        }
    }

    /// 編碼為 ClassicUO 相容之 `0x11` 二進制封包位元組
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let total_len = self.flag.packet_len();
        let mut buf = Vec::with_capacity(usize::from(total_len));
        buf.push(0x11);
        buf.extend_from_slice(&total_len.to_be_bytes());
        buf.extend_from_slice(&self.serial.to_be_bytes());

        // 30 bytes 固定長度 ASCII 名稱（尾端補 0x00）
        let mut name_buf = [0u8; 30];
        let name_bytes = self.name.as_bytes();
        let copy_len = name_bytes.len().min(29);
        name_buf[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
        buf.extend_from_slice(&name_buf);

        buf.extend_from_slice(&self.hp.to_be_bytes());
        buf.extend_from_slice(&self.max_hp.to_be_bytes());
        buf.push(u8::from(self.allow_name_change));
        buf.push(self.flag as u8);

        if self.flag == StatusBarFlag::Basic {
            return buf;
        }

        // flag >= 0x01：基礎屬性與負重
        buf.push(u8::from(self.female));
        buf.extend_from_slice(&self.strength.to_be_bytes());
        buf.extend_from_slice(&self.dexterity.to_be_bytes());
        buf.extend_from_slice(&self.intelligence.to_be_bytes());
        buf.extend_from_slice(&self.stamina.to_be_bytes());
        buf.extend_from_slice(&self.max_stamina.to_be_bytes());
        buf.extend_from_slice(&self.mana.to_be_bytes());
        buf.extend_from_slice(&self.max_mana.to_be_bytes());
        buf.extend_from_slice(&self.gold.to_be_bytes());
        buf.extend_from_slice(&self.physical_resist.to_be_bytes());
        buf.extend_from_slice(&self.weight.to_be_bytes());

        // flag >= 0x05 (ML)：最大負重 + 種族
        if matches!(self.flag, StatusBarFlag::Ml | StatusBarFlag::KrSa) {
            buf.extend_from_slice(&self.max_weight.to_be_bytes());
            buf.push(self.race.min(2) + 1);
        }

        // flag >= 0x03：屬性上限與跟隨數
        buf.extend_from_slice(&self.stat_cap.to_be_bytes());
        buf.push(self.followers);
        buf.push(self.max_followers);

        // flag >= 0x04 (AOS)：四元素抗性、幸運、最小/最大傷害、什一稅點數
        buf.extend_from_slice(&self.fire_resist.to_be_bytes());
        buf.extend_from_slice(&self.cold_resist.to_be_bytes());
        buf.extend_from_slice(&self.poison_resist.to_be_bytes());
        buf.extend_from_slice(&self.energy_resist.to_be_bytes());
        buf.extend_from_slice(&self.luck.to_be_bytes());
        buf.extend_from_slice(&self.damage_min.to_be_bytes());
        buf.extend_from_slice(&self.damage_max.to_be_bytes());
        buf.extend_from_slice(&self.tithing_points.to_be_bytes());

        // flag >= 0x06 (KR/SA)：抗性上限與戰鬥詞綴
        if self.flag == StatusBarFlag::KrSa {
            buf.extend_from_slice(&self.max_physical_resist.to_be_bytes());
            buf.extend_from_slice(&self.max_fire_resist.to_be_bytes());
            buf.extend_from_slice(&self.max_cold_resist.to_be_bytes());
            buf.extend_from_slice(&self.max_poison_resist.to_be_bytes());
            buf.extend_from_slice(&self.max_energy_resist.to_be_bytes());
            buf.extend_from_slice(&self.defense_chance_increase.to_be_bytes());
            buf.extend_from_slice(&self.max_defense_chance_increase.to_be_bytes());
            buf.extend_from_slice(&self.hit_chance_increase.to_be_bytes());
            buf.extend_from_slice(&self.swing_speed_increase.to_be_bytes());
            buf.extend_from_slice(&self.damage_increase.to_be_bytes());
            buf.extend_from_slice(&self.lower_reagent_cost.to_be_bytes());
            buf.extend_from_slice(&self.spell_damage_increase.to_be_bytes());
            buf.extend_from_slice(&self.faster_cast_recovery.to_be_bytes());
            buf.extend_from_slice(&self.faster_casting.to_be_bytes());
            buf.extend_from_slice(&self.lower_mana_cost.to_be_bytes());
        }

        buf
    }
}

/// `0x0B` Damage Packet（7 bytes）：於目標頭頂顯示傷害數字飄字
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamagePacket {
    pub serial: u32,
    pub damage: u16,
}

impl DamagePacket {
    /// 編碼為 ClassicUO 相容之 `0x0B` 傷害封包（固定 7 bytes）
    #[must_use]
    pub fn encode(self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(7);
        buf.push(0x0B);
        buf.extend_from_slice(&self.serial.to_be_bytes());
        buf.extend_from_slice(&self.damage.to_be_bytes());
        buf
    }
}

/// `0xC0` Hued Graphical Effect 封包（固定 36 bytes，對齊 ClassicUO / POL 協議）
///
/// 註：既有 `UoPacket::GraphicalEffect` 僅編碼 26 bytes（缺少 `unk(2) + hue(4) + render_mode(4)`），
/// 會導致 ClassicUO 多吞 10 bytes 而串流錯位閃退；此結構嚴格編碼為標準 36 bytes。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HuedGraphicalEffectPacket {
    pub effect_type: u8,
    pub from: u32,
    pub to: u32,
    pub item_id: u16,
    pub from_x: u16,
    pub from_y: u16,
    pub from_z: i8,
    pub to_x: u16,
    pub to_y: u16,
    pub to_z: i8,
    pub speed: u8,
    pub duration: u8,
    pub fixed_direction: bool,
    pub explode: bool,
    pub hue: u32,
    pub render_mode: u32,
}

impl HuedGraphicalEffectPacket {
    /// 編碼為 ClassicUO 相容之 `0xC0` 圖形特效封包（固定 36 bytes）
    #[must_use]
    pub fn encode(self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(36);
        buf.push(0xC0); // 0
        buf.push(self.effect_type); // 1
        buf.extend_from_slice(&self.from.to_be_bytes()); // 2..6
        buf.extend_from_slice(&self.to.to_be_bytes()); // 6..10
        buf.extend_from_slice(&self.item_id.to_be_bytes()); // 10..12
        buf.extend_from_slice(&self.from_x.to_be_bytes()); // 12..14
        buf.extend_from_slice(&self.from_y.to_be_bytes()); // 14..16
        buf.push(self.from_z as u8); // 16
        buf.extend_from_slice(&self.to_x.to_be_bytes()); // 17..19
        buf.extend_from_slice(&self.to_y.to_be_bytes()); // 19..21
        buf.push(self.to_z as u8); // 21
        buf.push(self.speed); // 22
        buf.push(self.duration); // 23
        buf.extend_from_slice(&0u16.to_be_bytes()); // 24..26 unknown
        buf.push(u8::from(self.fixed_direction)); // 26
        buf.push(u8::from(self.explode)); // 27
        buf.extend_from_slice(&self.hue.to_be_bytes()); // 28..32
        buf.extend_from_slice(&self.render_mode.to_be_bytes()); // 32..36
        buf
    }
}

/// `0x54` Play Sound Effect 封包（固定 12 bytes，對齊 ClassicUO / POL 協議）
///
/// 格式：`0x54 | mode(1) | sound_id(2) | unknown(2) | x(2) | y(2) | z(2)`
/// 註：既有 `UoPacket::Sound` 將 `serial(4)` 置於 offset 1 導致欄位錯位，
/// 為遵守唯讀保護區規範（不改 `codec.rs`），於此實作標準 12-byte 編碼。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaySoundEffectPacket {
    /// 播放模式（`0x01` = 單次正常播放，`0x00` = 重複／靜音控制）
    pub mode: u8,
    /// 音效 ID
    pub sound_id: u16,
    /// 保留欄位（預設 `0x0000`）
    pub unknown: u16,
    /// 音源 X 座標
    pub x: u16,
    /// 音源 Y 座標
    pub y: u16,
    /// 音源 Z 座標（big-endian i16）
    pub z: i16,
}

impl PlaySoundEffectPacket {
    /// 建立標準單次播放的 `0x54` 音效封包
    pub fn new(sound_id: u16, x: u16, y: u16, z: i16) -> Self {
        Self {
            mode: 0x01,
            sound_id,
            unknown: 0,
            x,
            y,
            z,
        }
    }

    /// 編碼為 ClassicUO 相容之 `0x54` 音效封包（固定 12 bytes）
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(12);
        buf.push(0x54); // 0
        buf.push(self.mode); // 1
        buf.extend_from_slice(&self.sound_id.to_be_bytes()); // 2..4
        buf.extend_from_slice(&self.unknown.to_be_bytes()); // 4..6
        buf.extend_from_slice(&self.x.to_be_bytes()); // 6..8
        buf.extend_from_slice(&self.y.to_be_bytes()); // 8..10
        buf.extend_from_slice(&self.z.to_be_bytes()); // 10..12
        buf
    }
}

/// `0x89` Corpse Clothing 封包（變長，對齊 ClassicUO / ServUO 協議）
///
/// 通知客戶端 `0x2006` 屍體所穿戴的裝備層位與物件序號列表，
/// 讓屍體外觀正確渲染生前裝備與毛髮；無裝備時僅含結尾 `0x00`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpseClothingPacket {
    /// 屍體物件序列號
    pub corpse_serial: u32,
    /// 裝備層列表：`(layer, item_serial)`
    pub items: Vec<(u8, u32)>,
}

impl CorpseClothingPacket {
    /// 編碼為 ClassicUO 相容之 `0x89` Corpse Clothing 封包
    pub fn encode(&self) -> Vec<u8> {
        let max_items = usize::from(u16::MAX - 8) / 5;
        let count = self.items.len().min(max_items);
        let length = (8 + count * 5) as u16;
        let mut buf = Vec::with_capacity(usize::from(length));
        buf.push(0x89); // 0
        buf.extend_from_slice(&length.to_be_bytes()); // 1..3
        buf.extend_from_slice(&self.corpse_serial.to_be_bytes()); // 3..7
        for &(layer, item_serial) in self.items.iter().take(count) {
            if layer == 0 {
                continue;
            }
            buf.push(layer);
            buf.extend_from_slice(&item_serial.to_be_bytes());
        }
        buf.push(0x00); // 結尾標記
        // 若有跳過 layer==0 的異常條目，回寫實際長度
        let actual_len = u16::try_from(buf.len()).unwrap_or(u16::MAX);
        buf[1..3].copy_from_slice(&actual_len.to_be_bytes());
        buf
    }
}

/// `0x65` Set Weather 封包之密度上限（對齊 ClassicUO / POL，`0..=70`）。
pub const MAX_WEATHER_DENSITY: u8 = 70;

/// 雷聲預設音效 ID `[待確認規格]`（對齊 ServUO `0x0054`）。
pub const WEATHER_THUNDER_SOUND_ID: u16 = 0x0054;

/// `0x65` Set Weather 封包（固定 4 bytes，對齊 ClassicUO / POL 協議）
///
/// 格式：`0x65 | weather_type(1) | density(1) | temperature(1)`
/// 註：為遵守唯讀保護區規範（不改 `codec.rs`），於此仿 [`PlaySoundEffectPacket`] 獨立實作。
/// `density` 上限由 [`SetWeatherPacket::new`] 鉗制為 [`MAX_WEATHER_DENSITY`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetWeatherPacket {
    /// 天氣類型（`0x00` 晴、`0x01` 雨、`0x02` 暴雨、`0x03` 雪、`0x04` 暴風雪）
    pub weather_type: u8,
    /// 天氣密度（`0..=70`）
    pub density: u8,
    /// 溫度（有符號 `i8`）
    pub temperature: i8,
}

impl SetWeatherPacket {
    /// 建立 `0x65` 天氣封包，`density` 自動鉗制至 [`MAX_WEATHER_DENSITY`]。
    pub fn new(weather_type: u8, density: u8, temperature: i8) -> Self {
        Self {
            weather_type,
            density: density.min(MAX_WEATHER_DENSITY),
            temperature,
        }
    }

    /// 編碼為 ClassicUO 相容之 `0x65` 天氣封包（固定 4 bytes）。
    pub fn encode(&self) -> Vec<u8> {
        vec![
            0x65,
            self.weather_type,
            self.density,
            self.temperature as u8,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_status_bar_0x11_flags_lengths_and_combat_fields() {
        let base = StatusBarInfoPacket {
            serial: 0x0000_1234,
            name: "Warrior".to_string(),
            hp: 95,
            max_hp: 120,
            allow_name_change: false,
            flag: StatusBarFlag::Ml,
            female: false,
            strength: 100,
            dexterity: 80,
            intelligence: 45,
            stamina: 80,
            max_stamina: 80,
            mana: 45,
            max_mana: 45,
            gold: 2500,
            physical_resist: 42,
            weight: 120,
            max_weight: 390,
            race: 0,
            stat_cap: 225,
            followers: 2,
            max_followers: 5,
            fire_resist: 31,
            cold_resist: 22,
            poison_resist: 19,
            energy_resist: 28,
            luck: 100,
            damage_min: 21,
            damage_max: 29,
            tithing_points: 777,
            ..StatusBarInfoPacket::default()
        };

        // flag = 0x05 (ML, 91 bytes)
        let ml = base.encode();
        assert_eq!(ml.len(), 91);
        assert_eq!(ml[0], 0x11);
        assert_eq!(u16::from_be_bytes([ml[1], ml[2]]), 91);
        assert_eq!(ml[42], 0x05);
        assert_eq!(u32::from_be_bytes([ml[58], ml[59], ml[60], ml[61]]), 2500);
        assert_eq!(u16::from_be_bytes([ml[62], ml[63]]), 42); // Physical
        assert_eq!(u16::from_be_bytes([ml[64], ml[65]]), 120); // Weight
        assert_eq!(u16::from_be_bytes([ml[66], ml[67]]), 390); // MaxWeight
        assert_eq!(ml[68], 1); // Race Human
        assert_eq!(u16::from_be_bytes([ml[69], ml[70]]), 225); // StatCap
        assert_eq!(ml[71], 2); // Followers
        assert_eq!(ml[72], 5); // MaxFollowers
        assert_eq!(u16::from_be_bytes([ml[73], ml[74]]), 31); // Fire
        assert_eq!(u16::from_be_bytes([ml[75], ml[76]]), 22); // Cold
        assert_eq!(u16::from_be_bytes([ml[77], ml[78]]), 19); // Poison
        assert_eq!(u16::from_be_bytes([ml[79], ml[80]]), 28); // Energy
        assert_eq!(u16::from_be_bytes([ml[81], ml[82]]), 100); // Luck
        assert_eq!(u16::from_be_bytes([ml[83], ml[84]]), 21); // Damage Min
        assert_eq!(u16::from_be_bytes([ml[85], ml[86]]), 29); // Damage Max
        assert_eq!(u32::from_be_bytes([ml[87], ml[88], ml[89], ml[90]]), 777);

        // flag = 0x04 (AOS, 88 bytes)
        let mut aos_pkt = base.clone();
        aos_pkt.flag = StatusBarFlag::Aos;
        let aos = aos_pkt.encode();
        assert_eq!(aos.len(), 88);
        assert_eq!(u16::from_be_bytes([aos[1], aos[2]]), 88);
        assert_eq!(aos[42], 0x04);
        assert_eq!(u16::from_be_bytes([aos[80], aos[81]]), 21); // Damage Min
        assert_eq!(u16::from_be_bytes([aos[82], aos[83]]), 29); // Damage Max

        // flag = 0x06 (KR/SA, 121 bytes)：驗證全部 15 個擴充欄位與 Gold / TithingPoints 獨立偏移
        let mut sa_pkt = base.clone();
        sa_pkt.flag = StatusBarFlag::KrSa;
        sa_pkt.gold = 100;
        sa_pkt.tithing_points = 0;
        sa_pkt.max_physical_resist = 70;
        sa_pkt.max_fire_resist = 71;
        sa_pkt.max_cold_resist = 72;
        sa_pkt.max_poison_resist = 73;
        sa_pkt.max_energy_resist = 75;
        sa_pkt.defense_chance_increase = 18;
        sa_pkt.max_defense_chance_increase = 45;
        sa_pkt.hit_chance_increase = 22;
        sa_pkt.swing_speed_increase = 25;
        sa_pkt.damage_increase = 85;
        sa_pkt.lower_reagent_cost = 60;
        sa_pkt.spell_damage_increase = 15;
        sa_pkt.faster_cast_recovery = 4;
        sa_pkt.faster_casting = 2;
        sa_pkt.lower_mana_cost = 30;
        let sa = sa_pkt.encode();
        assert_eq!(sa.len(), 121);
        assert_eq!(u16::from_be_bytes([sa[1], sa[2]]), 121);
        assert_eq!(sa[42], 0x06);
        assert_eq!(u32::from_be_bytes([sa[58], sa[59], sa[60], sa[61]]), 100); // Gold
        assert_eq!(u16::from_be_bytes([sa[62], sa[63]]), 42); // Physical
        assert_eq!(u16::from_be_bytes([sa[66], sa[67]]), 390); // MaxWeight
        assert_eq!(sa[68], 1); // Race
        assert_eq!(u16::from_be_bytes([sa[69], sa[70]]), 225); // StatCap
        assert_eq!(u16::from_be_bytes([sa[83], sa[84]]), 21); // Damage Min
        assert_eq!(u16::from_be_bytes([sa[85], sa[86]]), 29); // Damage Max
        assert_eq!(u32::from_be_bytes([sa[87], sa[88], sa[89], sa[90]]), 0); // TithingPoints
        assert_eq!(u16::from_be_bytes([sa[91], sa[92]]), 70); // MaxPhysical
        assert_eq!(u16::from_be_bytes([sa[93], sa[94]]), 71); // MaxFire
        assert_eq!(u16::from_be_bytes([sa[95], sa[96]]), 72); // MaxCold
        assert_eq!(u16::from_be_bytes([sa[97], sa[98]]), 73); // MaxPoison
        assert_eq!(u16::from_be_bytes([sa[99], sa[100]]), 75); // MaxEnergy
        assert_eq!(u16::from_be_bytes([sa[101], sa[102]]), 18); // DCI
        assert_eq!(u16::from_be_bytes([sa[103], sa[104]]), 45); // MaxDCI
        assert_eq!(u16::from_be_bytes([sa[105], sa[106]]), 22); // HCI
        assert_eq!(u16::from_be_bytes([sa[107], sa[108]]), 25); // SSI
        assert_eq!(u16::from_be_bytes([sa[109], sa[110]]), 85); // DI
        assert_eq!(u16::from_be_bytes([sa[111], sa[112]]), 60); // LRC
        assert_eq!(u16::from_be_bytes([sa[113], sa[114]]), 15); // SDI
        assert_eq!(u16::from_be_bytes([sa[115], sa[116]]), 4); // FCR
        assert_eq!(u16::from_be_bytes([sa[117], sa[118]]), 2); // FC
        assert_eq!(u16::from_be_bytes([sa[119], sa[120]]), 30); // LMC

        // flag = 0x00 (Basic compact health bar, 43 bytes)
        let compact =
            StatusBarInfoPacket::compact_health_bar(0x5555, "Lich".to_string(), 80, 200).encode();
        assert_eq!(compact.len(), 43);
        assert_eq!(u16::from_be_bytes([compact[1], compact[2]]), 43);
        assert_eq!(compact[42], 0x00);
        assert_eq!(u16::from_be_bytes([compact[37], compact[38]]), 80);
        assert_eq!(u16::from_be_bytes([compact[39], compact[40]]), 200);
    }

    #[test]
    fn test_damage_packet_0x0b_encoding() {
        let encoded = DamagePacket {
            serial: 0x0001_00AB,
            damage: 45,
        }
        .encode();
        assert_eq!(encoded, vec![0x0B, 0x00, 0x01, 0x00, 0xAB, 0x00, 0x2D]);
    }

    #[test]
    fn test_hued_graphical_effect_0xc0_is_36_bytes() {
        let encoded = HuedGraphicalEffectPacket {
            effect_type: 0x03,
            from: 0x0001_0001,
            to: 0x0001_0002,
            item_id: 0x122A,
            from_x: 100,
            from_y: 200,
            from_z: 5,
            to_x: 100,
            to_y: 200,
            to_z: 5,
            speed: 10,
            duration: 10,
            fixed_direction: true,
            explode: false,
            hue: 0,
            render_mode: 0,
        }
        .encode();
        assert_eq!(encoded.len(), 36);
        assert_eq!(encoded[0], 0xC0);
        assert_eq!(encoded[1], 0x03);
        assert_eq!(u16::from_be_bytes([encoded[10], encoded[11]]), 0x122A);
        assert_eq!(encoded[24], 0);
        assert_eq!(encoded[25], 0);
        assert_eq!(encoded[26], 1);
        assert_eq!(encoded[27], 0);
        assert_eq!(&encoded[28..36], &[0u8; 8]);
    }

    #[test]
    fn test_play_sound_effect_0x54_is_12_bytes() {
        let encoded = PlaySoundEffectPacket::new(0x023B, 1420, 1690, -5).encode();
        assert_eq!(encoded.len(), 12);
        assert_eq!(encoded[0], 0x54);
        assert_eq!(encoded[1], 0x01);
        assert_eq!(u16::from_be_bytes([encoded[2], encoded[3]]), 0x023B);
        assert_eq!(u16::from_be_bytes([encoded[4], encoded[5]]), 0x0000);
        assert_eq!(u16::from_be_bytes([encoded[6], encoded[7]]), 1420);
        assert_eq!(u16::from_be_bytes([encoded[8], encoded[9]]), 1690);
        assert_eq!(i16::from_be_bytes([encoded[10], encoded[11]]), -5);
    }

    #[test]
    fn test_corpse_clothing_0x89_encoding() {
        let empty = CorpseClothingPacket {
            corpse_serial: 0x4000_0001,
            items: Vec::new(),
        }
        .encode();
        assert_eq!(empty.len(), 8);
        assert_eq!(empty[0], 0x89);
        assert_eq!(u16::from_be_bytes([empty[1], empty[2]]), 8);
        assert_eq!(
            u32::from_be_bytes([empty[3], empty[4], empty[5], empty[6]]),
            0x4000_0001
        );
        assert_eq!(empty[7], 0x00);

        let equipped = CorpseClothingPacket {
            corpse_serial: 0x4000_0002,
            items: vec![(0x05, 0x4000_0010), (0x0B, 0x4000_0011)],
        }
        .encode();
        assert_eq!(equipped.len(), 18);
        assert_eq!(u16::from_be_bytes([equipped[1], equipped[2]]), 18);
        assert_eq!(equipped[7], 0x05);
        assert_eq!(
            u32::from_be_bytes([equipped[8], equipped[9], equipped[10], equipped[11]]),
            0x4000_0010
        );
        assert_eq!(equipped[12], 0x0B);
        assert_eq!(equipped[17], 0x00);
    }
}
