use crate::core::ecs::components::CharacterAppearance;
use bytes::{Buf, BufMut, BytesMut};
use std::io;
use tokio_util::codec::{Decoder, Encoder};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SeasonType {
    Spring = 0,
    Summer = 1,
    Autumn = 2,
    Winter = 3,
    Desolation = 4,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum UoPacket {
    Seed(u32),
    LoginRequest {
        account: String,
        password: String,
    },
    LoginRejection {
        reason: u8,
    },
    LoginSeed {
        seed: u32,
    },
    VersionOk,
    ServerList {
        servers: Vec<(String, [u8; 4], u16, u8)>,
    },
    SelectServer {
        index: u16,
    },
    Relay {
        ip: [u8; 4],
        port: u16,
        key: u32,
    },
    GameLogin {
        key: u32,
        account: String,
        password: String,
    },
    ClientVersion {
        version: String,
    },
    CharactersList,
    CharactersListResponse {
        characters: Vec<String>,
    },
    /// 刪除角色後重新下發角色列表更新 (`0x86`, Resend Characters After Delete)
    CharacterListUpdate {
        characters: Vec<String>,
    },
    LoginComplete,
    CityList,
    Ping {
        seed: u8,
    },
    Features,
    DisableCompression,
    CreateCharacter {
        name: String,
        profession: u8,
        gender_race: u8,
        female: bool,
        race: u8,
        strength: u8,
        dexterity: u8,
        intelligence: u8,
        skills: Vec<(u8, u8)>,
        skin_hue: u16,
        hair_style: u16,
        hair_hue: u16,
        facial_hair_style: u16,
        facial_hair_hue: u16,
        city_index: u8,
        shirt_hue: u16,
        pants_hue: u16,
    },
    SelectCharacter {
        name: String,
    },
    /// 客戶端刪除角色請求 (`0x83`, 39 bytes)：char_name[30] + slot_index(1) + client_ip(4) + 填補
    DeleteCharacter {
        char_name: String,
        slot_index: u8,
        client_ip: [u8; 4],
    },
    MapLocation {
        serial: u32,
        x: u16,
        y: u16,
        z: u16,
        body_type: u16,
        direction: u8,
        map_width: u16,
        map_height: u16,
    },
    Season {
        season: SeasonType,
    },
    MapIndex {
        index: u16,
    },
    MapIndexes {
        indexes: Vec<u16>,
        current_map: u8,
    },
    PlayerMove {
        direction: u8,
        sequence: u8,
    },
    /// 繪製玩家本體封包 (`0x20`, 19 bytes)
    DrawPlayer {
        serial: u32,
        body_type: u16,
        hue: u16,
        status_flags: u8,
        x: u16,
        y: u16,
        direction: u8,
        z: i8,
    },
    /// 移動拒絕與座標回彈封包 (`0x21`, 8 bytes)
    MovementReject {
        sequence: u8,
        x: u16,
        y: u16,
        direction: u8,
        z: i8,
    },
    /// 移動確認封包 (`0x22`, 3 bytes)
    MovementAck {
        sequence: u8,
        notoriety: u8,
    },
    /// 更新周圍生物／玩家位置與外觀封包 (`0x77`, 17 bytes)
    UpdateMobile {
        serial: u32,
        body_type: u16,
        x: u16,
        y: u16,
        z: i8,
        direction: u8,
        hue: u16,
        status_flags: u8,
        notoriety: u8,
    },
    /// 移除視野內物件／實體封包 (`0x1D`, 5 bytes)
    DeleteObject {
        serial: u32,
    },
    Attack {
        target_serial: u32,
    },
    /// 客戶端 ASCII 語音請求 (`0x03`)
    Speech {
        speech_type: u8,
        hue: u16,
        font: u16,
        text: String,
    },
    /// 客戶端 Unicode 語音請求 (`0xAD`)
    ///
    /// `speech_type & 0xC0 != 0` 時為 12-bit keyword 壓縮變體，`keywords` 保存
    /// speech.mul 的索引（例如 `0x0002` = "bank"）；一般文字語音則為空。
    UnicodeSpeech {
        speech_type: u8,
        hue: u16,
        font: u16,
        language: String,
        text: String,
        keywords: Vec<u16>,
    },
    /// 伺服器 ASCII 語音廣播 (`0x1C`)
    MessageAscii {
        serial: u32,
        body_type: u16,
        speech_type: u8,
        hue: u16,
        font: u16,
        name: String,
        text: String,
    },
    /// 伺服器 Unicode 語音廣播 (`0xAE`)
    MessageUnicode {
        serial: u32,
        body_type: u16,
        speech_type: u8,
        hue: u16,
        font: u16,
        language: String,
        name: String,
        text: String,
    },
    /// 更新目前生命值 (`0xA1`, 9 bytes)
    UpdateHealth {
        serial: u32,
        max_hp: u16,
        hp: u16,
    },
    /// 更新目前耐力／體力 (`0xA3`, 9 bytes)
    UpdateStamina {
        serial: u32,
        max_stamina: u16,
        stamina: u16,
    },
    /// 更新目前法力 (`0xA2`, 9 bytes)
    ///
    /// 法術消耗／自然回復只走此輕量封包，不得重送整包 `0x11`（避免重建狀態面板）。
    UpdateMana {
        serial: u32,
        max_mana: u16,
        mana: u16,
    },
    /// 完整狀態列資訊 (`0x11`, ML type `0x05`, 91 bytes)
    StatusInfo {
        serial: u32,
        name: String,
        hp: u16,
        max_hp: u16,
        female: bool,
        stamina: u16,
        max_stamina: u16,
        mana: u16,
        max_mana: u16,
        strength: u16,
        dexterity: u16,
        intelligence: u16,
        weight: u16,
        max_weight: u16,
        race: u8,
        /// 聖騎士什一稅點數（`0x11` 尾端 `u32`，Flag 5+ / ML 狀態列）
        tithing_points: u32,
    },
    /// 伺服器：Buff／Debuff 狀態圖示 (`0xDF`, 變長)
    ///
    /// `buff_type`：`0x01` 新增／更新圖示（含剩餘秒數與 Cliloc 提示），
    /// `0x02` 移除圖示（僅編碼 opcode + 長度 + 類型 + 圖示 ID）。
    BuffIcon {
        buff_type: u8,
        buff_id: u16,
        remaining_seconds: u16,
        cliloc: u32,
        /// Cliloc 提示參數（已編碼的原始位元組，附加於封包尾端）
        args: Vec<u8>,
    },
    /// 伺服器：開啟紙娃娃視窗 (`0x88`, 66 bytes)
    OpenPaperdoll {
        serial: u32,
        text: String,
        flags: u8,
    },
    /// 伺服器：繪製生物／玩家本體與裝備列表 (`0x78`, 7.0.33.1+ 變長格式)
    DrawObject {
        serial: u32,
        body_type: u16,
        x: u16,
        y: u16,
        z: i8,
        direction: u8,
        hue: u16,
        status_flags: u8,
        notoriety: u8,
        items: Vec<EquippedItemInfo>,
    },
    /// 伺服器：單件裝備穿戴更新 (`0x2E`, 15 bytes)
    EquipUpdate {
        item_serial: u32,
        item_id: u16,
        layer: u8,
        parent_serial: u32,
        hue: u16,
    },
    /// 客戶端雙擊／使用物件 (`0x06`, 5 bytes)
    DoubleClick {
        serial: u32,
    },
    /// 客戶端拾取物品 (`0x07`, 7 bytes)
    PickUpItem {
        serial: u32,
        amount: u16,
    },
    /// 客戶端放下物品 (`0x08`，14 或 15 bytes；`container == 0xFFFF_FFFF` 代表地面)
    DropItem {
        serial: u32,
        x: u16,
        y: u16,
        z: i8,
        container: u32,
    },
    /// 客戶端請求穿戴物品 (`0x13`, 10 bytes)
    EquipRequest {
        item_serial: u32,
        layer: u8,
        player_serial: u32,
    },
    /// 伺服器：世界物件資訊 (`0x1A`，變長)
    ///
    /// `light` 為 UO `LightType` 光源類型：`0` 表示無光源（封包與舊版完全相同），
    /// 非 `0` 時設 X 座標最高位並於 Y 之後、Z 之前插入 1 byte 光源值。
    WorldItem {
        serial: u32,
        item_id: u16,
        amount: u16,
        x: u16,
        y: u16,
        z: i8,
        hue: u16,
        light: u8,
    },
    /// 伺服器：播放音效 (`0x54`, 12 bytes)
    ///
    /// 版面：`id(1) + serial(4) + sound_id(2) + x(2) + y(2) + z(1)`。
    /// `serial` 為發聲物件序列號；無特定物件時填 `0`。
    Sound {
        serial: u32,
        sound_id: u16,
        x: u16,
        y: u16,
        z: i8,
    },
    /// 伺服器：開啟容器 (`0x24`, 9 bytes)
    ContainerOpen {
        serial: u32,
        gump_id: u16,
    },
    /// 伺服器：法術書內容／位元遮罩 (`0xBF` 子命令 `0x001B`，23 bytes)
    ///
    /// 版面（對齊 ServUO `NewSpellbookContent` 與 ClassicUO `ExtendedCommand` case `0x1B`）：
    /// `sub(2) + 常數 0x0001(2) + book_serial(4) + item_id(2) + scroll_offset(2) + content(8)`。
    /// `content` 為 64-bit 法術位元遮罩的 **little-endian** 位元組序
    /// （ServUO 逐位元組寫入 `content >> (i*8)`），位 `n` 代表
    /// `scroll_offset + n` 號法術已解鎖。
    ///
    /// 注意：長度欄位必須等於實際寫出位元組數（23）；少寫會使殘留位元組污染
    /// 客戶端串流、導致 ClassicUO 停止解析所有後續封包（角色卡死）。
    SpellbookContent {
        book_serial: u32,
        item_id: u16,
        scroll_offset: u16,
        content: [u8; 8],
    },
    /// 伺服器：清除武器戰技圖示（`0xBF` 子命令 `0x0021`，9 bytes）
    ///
    /// 版面：`serial(4)`；`serial` 為清除目標玩家序列號，`0` 表示通用清除。
    ClearAbilityIcon {
        serial: u32,
    },
    /// 伺服器：任務／追蹤指引箭頭 (`0xBA`, 10 bytes；7.0.9+ 含目標序列號)
    QuestArrow {
        active: bool,
        x: u16,
        y: u16,
        serial: u32,
    },
    /// 伺服器：加入單一物品至容器 (`0x25`, 21 bytes)
    AddToContainer(ContainerItemInfo),
    /// 伺服器：容器內容 (`0x3C`，變長)
    ContainerContent {
        items: Vec<ContainerItemInfo>,
    },
    /// 伺服器：拒絕拾取／移動物品 (`0x27`, 2 bytes)
    LiftReject {
        reason: u8,
    },
    /// 客戶端：查詢角色狀態／技能 (`0x34`, 10 bytes)
    GetPlayerStatus {
        request_type: u8,
        serial: u32,
    },
    /// 伺服器：傳送角色技能表 (`0x3A`, type `0x02` 含 skill cap)
    SendSkills {
        skills: Vec<SkillEntryInfo>,
    },
    /// 雙向：切換／設定戰鬥模式 (`0x72`, 5 bytes)
    WarMode {
        war: bool,
    },
    /// 客戶端：讀取或更新角色個人簡介 (`0xB8`, 變長)
    CharProfileRequest {
        update: bool,
        serial: u32,
        text: String,
    },
    /// 伺服器：回應角色個人簡介 (`0xB8`, 變長)
    CharProfileResponse {
        serial: u32,
        header: String,
        footer: String,
        body: String,
    },
    /// 擴充指令 (`0xBF`, 變長)，雙向使用。
    /// 客戶端子命令：`0x001F` 美德（`EXTENDED_CMD_VIRTUE`）、`0x001C` 點擊法術書圖示施法（`EXTENDED_CMD_CAST_SPELL`）、
    /// `0x0019` 切換武器專長戰技（`EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY`）、`0x0021` 解除武裝／清除戰技圖示（`EXTENDED_CMD_CLEAR_ABILITY`）。
    /// 伺服器出站子命令：`0x0006` 組隊（`EXTENDED_CMD_PARTY`），與其他主動下發子命令共用
    /// `0xBF + u16 BE total_len + u16 BE subcommand + payload` 的通用編碼。
    ExtendedCommand {
        subcommand: u16,
        payload: Vec<u8>,
    },
    /// 客戶端聊天室指令 (`0xB3`, 變長)：`cmd(1) + 總長(2, BE, 含標頭) + Unicode語系(4) + type(2) + 子命令體`
    /// （對齊 POL Packet Docs `0xB3` Chat Text：`0x41` 改密碼、`0x58` 關閉、`0x61` 訊息、
    /// `0x62` 加入頻道、`0x63` 建立頻道；子命令體為 UTF-16BE 文字 + `0x0000` 結尾）
    ChatCommand {
        /// Unicode 語系代碼（如 `ENU\0`），原樣保留不解析
        language: [u8; 4],
        /// 指令類型（u16 BE，如 `0x0061` 訊息、`0x0062` 加入、`0x0063` 建立）
        command: u16,
        /// 依指令類型而定的子命令體（UTF-16BE）
        body: Vec<u8>,
    },
    /// 伺服器聊天室訊息 (`0xB2`, 變長)：`cmd(1) + 總長(2, BE, 含標頭) + message_type(2) + 訊息體`
    /// （對齊 POL Packet Docs `0xB2` Chat Message：`0x03E8` 建立頻道、`0x03E9` 解散、
    /// `0x03EE` 加入成員、`0x03EF` 移除成員、`0x03F0` 清空、`0x03F1` 已加入通知、`0x0025` 頻道訊息）
    ChatMessage {
        /// 訊息類型（u16 BE）
        message_type: u16,
        /// 依訊息類型而定的體（UTF-16BE 文字 + `0x0000` 結尾）
        body: Vec<u8>,
    },
    /// 伺服器：開啟房屋／船隻放置視圖 (`0x99`, 26 bytes)
    /// （對齊 POL Packet Docs `0x99` Give Boat/House Placement View：
    /// `cmd(1) + request=0x01(1) + 地契 serial(4, BE) + unknown 12 bytes 全零 + multi model(2, BE) + unknown 6 bytes 全零`）。
    /// 客戶端回報版本（request=0x00）之座標欄位 POL 未載明 `[待確認規格]`，
    /// 放置座標改由既有 `0x6C` Location 游標取得；客戶端 `0x99` 回包僅以固定長度安全略過。
    HousePlacementView {
        /// 地契道具序列號
        deed_serial: u32,
        /// Multi 模型 ID（`item model - 0x4000` 之 multi 索引）
        multi_id: u16,
    },
    /// 客戶端：編碼擴充指令 (`0xD7`, 變長)
    /// 常見子命令：`0x0028` 公會（`ENCODED_CMD_GUILD`）、`0x0032` 任務（`ENCODED_CMD_QUEST`）、
    /// `0x0019` 設定武器戰技（`ENCODED_CMD_SET_WEAPON_ABILITY`）、`0x000A` 切換特殊架勢／專精移動（`ENCODED_CMD_TOGGLE_SPECIAL_MOVE`）。
    EncodedCommand {
        serial: u32,
        subcommand: u16,
        payload: Vec<u8>,
    },
    /// 伺服器：通用 Gump 介面 (`0xB0`, 變長)
    GenericGump {
        serial: u32,
        gump_id: u32,
        x: u32,
        y: u32,
        layout: String,
        text_lines: Vec<String>,
    },
    /// 客戶端：斷線通知 (`0x01`, 5 bytes)
    DisconnectNotification,
    /// 客戶端：登出請求 (`0xD1`, 2 bytes)
    LogoutRequest,
    /// 客戶端：請求幫助選單 (`0x9B`, 258 bytes)
    HelpRequest,
    /// 伺服器：登出確認回應 (`0xD1`, 2 bytes: `[0xD1, 0x01]`)
    LogoutConfirm,
    /// 客戶端／伺服器：目標光標請求與回應（`0x6C`，固定 19 bytes；伺服器請求時 target_serial/x/y/z/graphic 均為 0）
    TargetRequest {
        /// 游標目標類型：`0=物件`, `1=地面`
        cursor_target: u8,
        /// 游標識別碼（伺服器請求時由客戶端原樣回傳）
        cursor_id: u32,
        /// 游標旗標：`0=中立`, `1=有害`, `2=有益`, `3=取消`
        cursor_flags: u8,
        /// 被點選物件序列號（地面目標為 `0`）
        target_serial: u32,
        /// 目標 X 座標
        x: u16,
        /// 目標 Y 座標
        y: u16,
        /// 目標 Z 座標
        z: i16,
        /// 目標圖形／物品 ID
        graphic: u16,
    },
    /// 客戶端：Gump 選單回應（`0xB1`，變長；含 switches 與 text_entries）
    GumpResponse {
        /// Gump 所屬物件序列號
        serial: u32,
        /// Gump 識別碼
        gump_id: u32,
        /// 按下的按鈕 ID
        button_id: u32,
        /// 勾選的交換器 ID 清單
        switches: Vec<u32>,
        /// 文字輸入欄位內容
        text_entries: Vec<GumpTextEntry>,
    },
    /// 技能封包：入站 `0x00` 改鎖（`LockChange`）／出站 `0xFF` 單項技能更新（`SingleUpdate`）
    SkillLockUpdate {
        /// 封包型態：區分入站改鎖與出站單項更新
        kind: SkillLockUpdateKind,
        /// 0-based 技能索引（編碼 `0x3A` type `0x00`/`0xFF` 時會加 1 轉為 1-based）
        skill_id: u16,
        /// 鎖定狀態：`0=Up`, `1=Down`, `2=Locked`
        lock: u8,
        /// 有效技能值 × 10（僅 `SingleUpdate` 使用）
        value: u16,
        /// 基礎技能值 × 10（僅 `SingleUpdate` 使用）
        base_value: u16,
        /// 技能上限 × 10（僅 `SingleUpdate` 使用）
        cap: u16,
    },
    /// 入站 `0x12` 文字指令（Send_UseSkill / Send_CastSpell / Send_OpenSpellbook）：
    /// `0x24` 藍色技能按鈕（參數 `<skill_id> 0`）、`0x56` 巨集施法（參數 `<spell_id>`）、
    /// `0x27` 從法術書施法（參數 `<spell_id> <book_serial>`）、`0x43` 開啟法術書（參數為 1 byte 類型）
    TextCommand {
        /// 子命令：`TEXT_CMD_USE_SKILL` / `TEXT_CMD_CAST_SPELL` / `TEXT_CMD_CAST_SPELL_FROM_BOOK` / `TEXT_CMD_OPEN_SPELLBOOK`
        cmd_type: u8,
        /// 純文字參數（已去除尾端 NUL 與空白，截取至 MAX_TEXT_COMMAND_CHARS 字元）
        args: String,
    },
    /// 伺服器：圖形特效 (`0xC0`, 26 bytes)
    ///
    /// 版面：`type(1)` + `from_serial(4)` + `to_serial(4)` + `item_id(2)` +
    /// `from_x(2)` + `from_y(2)` + `from_z(1)` + `to_x(2)` + `to_y(2)` + `to_z(1)` +
    /// `speed(1)` + `duration(1)` + `fixed_direction(1)` + `explode(1)`
    GraphicalEffect {
        /// 特效類型標記（預設 `0x00`）
        effect_type: u8,
        /// 特效來源序列號
        from: u32,
        /// 特效目標序列號
        to: u32,
        /// 特效圖形 ID
        item_id: u16,
        /// 來源座標 X
        from_x: u16,
        /// 來源座標 Y
        from_y: u16,
        /// 來源座標 Z
        from_z: i8,
        /// 目標座標 X
        to_x: u16,
        /// 目標座標 Y
        to_y: u16,
        /// 目標座標 Z
        to_z: i8,
        /// 移動速度
        speed: u8,
        /// 持續時間
        duration: u8,
        /// 固定方向
        fixed_direction: bool,
        /// 爆炸展開
        explode: bool,
    },
    /// 伺服器：角色動畫 (`0x6E`, 14 bytes)
    ///
    /// 版面：`serial(4)` + `action(2)` + `frame_count(2)` + `repeat_count(2)` +
    /// `forward(1)` + `repeat(1)` + `delay(1)`
    CharacterAnimation {
        serial: u32,
        /// 動作代號（例如 `0x0011` 施法）
        action: u16,
        /// 幀數
        frame_count: u16,
        /// 重複次數
        repeat_count: u16,
        /// 正向播放
        forward: bool,
        /// 無限重複
        repeat: bool,
        /// 幀延遲（毫秒）
        delay: u8,
    },
    /// 伺服器：新角色動畫 (`0xE2`, 10 bytes)
    ///
    /// 版面：`serial(4)` + `action(2)` + `sub_action(2)` + `delay(1)`
    NewCharacterAnimation {
        serial: u32,
        /// 動作代號
        action: u16,
        /// 子動作代號
        sub_action: u16,
        /// 延遲
        delay: u8,
    },
    /// 伺服器：開啟商人買入視窗／販售清單 (`0x74`，變長)
    ///
    /// 版面：`id(1) + len(2) + container_serial(4) + item_count(1)`，
    /// 每筆條目 `price(4, i32) + name_len(1) + ascii_desc`（無 NUL，`desc=""` 時 `name_len=0`）。
    OpenBuyWindow {
        container_serial: u32,
        items: Vec<VendorBuyEntry>,
    },
    /// 伺服器：商人出售（收購）清單 (`0x9E`，變長)
    ///
    /// 版面：`id(1) + len(2) + vendor_serial(4) + count(2)`，
    /// 每筆條目 `serial(4) + graphic(2) + hue(2) + amount(2) + price(u16) + name_len(u16) + name`
    /// （本實作下發 `hue=0`、`name_len=0` 與空字串，由客戶端以 OPL/TileData 補名）。
    VendorSellList {
        vendor_serial: u32,
        items: Vec<VendorListEntry>,
    },
    /// 客戶端：買入請求 (`0x3B`，變長長度前綴)
    ///
    /// ClassicUO 版面：`id(1) + len(2) + vendor_serial(4) + 0x02(1)`，每筆 `0x1A(1) + item_serial(4) + amount(2)`；
    /// 空清單為 `+ 0x00(1)`。另相容舊版面：`id(1)+len(2)+vendor_serial(4)+item_count(2)`，每筆 `item_serial(4)+amount(2)`。
    BuyItems {
        vendor_serial: u32,
        items: Vec<BuyItemEntry>,
    },
    /// 客戶端：出售請求 (`0x9F`，變長長度前綴)
    ///
    /// 版面：`id(1) + len(2) + vendor_serial(4) + item_count(2)`，每筆 `item_serial(4) + amount(2)`。
    SellItems {
        vendor_serial: u32,
        items: Vec<SellItemEntry>,
    },
    /// 客戶端：查詢指定生物名稱 (`0x98`, 7 bytes)
    MobileNameRequest {
        serial: u32,
    },
    /// 伺服器：回傳生物名稱 (`0x98`, 37 bytes)
    MobileNameResponse {
        serial: u32,
        name: String,
    },
    /// 客戶端：單擊物件或生物請求顯示名稱 (`0x09`, 5 bytes)
    SingleClick {
        serial: u32,
    },
    /// 客戶端：MegaCliloc 批次屬性與工具提示查詢 (`0xD6`, 變長 `3 + 4 * N`)
    MegaClilocRequest {
        serials: Vec<u32>,
    },
    /// 伺服器：通知物件屬性列表修訂雜湊 (`0xDC`, 9 bytes)
    OplInfo {
        serial: u32,
        hash: u32,
    },
    /// 伺服器：回傳物件屬性列表 / MegaCliloc 內容 (`0xD6`, 變長)
    MegaClilocResponse {
        serial: u32,
        hash: u32,
        properties: Vec<OplProperty>,
    },
    /// 雙向：安全交易視窗控制 (`0x6F`，變長 u16 BE)
    SecureTrade {
        /// 動作碼：`0` = 初始化開啟視窗、`1` = 關閉視窗、`2` = 更新確認狀態、`3` = 更新金幣
        action: u8,
        /// 對象或交易容器序列號（`action == 0` 時為交易對象玩家序列號；`action == 2` 時為己方容器序列號）
        serial: u32,
        /// 自己端臨時交易容器序列號（`action == 2` 時為己方確認狀態 `0/1`）
        first_container: u32,
        /// 對端臨時交易容器序列號（`action == 2` 時為對端確認狀態 `0/1`）
        second_container: u32,
        /// 是否附帶交易對象名稱（30 bytes 定長 ASCII）
        name: Option<String>,
    },
}

/// `0xD6` MegaCliloc 標準生物名稱 Cliloc（`~1_PREFIX~~2_NAME~~3_SUFFIX~`）
pub const OPL_CLILOC_MOBILE_NAME: u32 = 1_050_045;
/// `0xD6` MegaCliloc 通用純文字 Cliloc（`~1_NOTHING~`）
pub const OPL_CLILOC_PLAIN_TEXT: u32 = 1_042_971;

/// `0xD6` MegaCliloc 單筆屬性條目
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OplProperty {
    /// Cliloc 詞條編號
    pub cliloc_id: u32,
    /// 以 `\t` 分隔的參數文字（編碼時轉為不含結尾 NUL 的 UTF-16LE）
    pub arguments: String,
}

/// 單一技能條目資訊（`0x3A` SendSkills type `0x02` 共用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillEntryInfo {
    /// 0-based UO 技能索引（編碼 `0x3A` type `0x02` 時會加 1 轉為 1-based）
    pub skill_id: u16,
    /// 有效技能值 × 10
    pub value: u16,
    /// 基礎技能值 × 10
    pub base_value: u16,
    /// 鎖定狀態：`0=Up`, `1=Down`, `2=Locked`
    pub lock: u8,
    /// 技能上限 × 10（預設 `1000`）
    pub cap: u16,
}

/// `0xB1` Gump 回應中的單一文字輸入欄位
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GumpTextEntry {
    /// 文字欄位 ID
    pub text_id: u16,
    /// UTF-16 解碼後文字（已剔除結尾 NUL）
    pub text: String,
}

/// `0x3A` 技能封包型態：入站改鎖或出站單項更新
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillLockUpdateKind {
    /// 客戶端改鎖（`0x3A` 入站，長度 6，無型別位元組：skill_id + lock）
    LockChange,
    /// 伺服器單項技能更新（`0x3A` 出站，型別 `0xFF`）
    SingleUpdate,
}

/// 角色身上單件已裝備物品資訊（`0x78` DrawObject 共用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EquippedItemInfo {
    pub serial: u32,
    pub item_id: u16,
    pub layer: u8,
    pub hue: u16,
}

/// 容器內單一物品資訊（`0x25` / `0x3C` 共用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerItemInfo {
    pub serial: u32,
    pub item_id: u16,
    pub amount: u16,
    pub x: u16,
    pub y: u16,
    pub container: u32,
    pub hue: u16,
}

impl ContainerItemInfo {
    /// 寫入 20 bytes 的物品欄位（含 grid index）
    fn write_to(&self, dst: &mut BytesMut, grid_index: u8) {
        dst.put_u32(self.serial);
        dst.put_u16(self.item_id);
        dst.put_u8(0);
        dst.put_u16(self.amount);
        dst.put_u16(self.x);
        dst.put_u16(self.y);
        dst.put_u8(grid_index);
        dst.put_u32(self.container);
        dst.put_u16(self.hue);
    }
}

/// 商人物品清單條目（`0x9E VendorSellList` 使用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorListEntry {
    pub item_serial: u32,
    pub item_id: u16,
    pub amount: u16,
    pub weight: u16,
    pub price: u32,
}

/// 商人買入視窗清單條目（`0x74 OpenBuyWindow` 專用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorBuyEntry {
    pub price: i32,
    pub desc: String,
}

/// 買入請求條目（`0x3B BuyItems`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuyItemEntry {
    pub item_serial: u32,
    pub amount: u16,
}

/// 出售請求條目（`0x9F SellItems`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SellItemEntry {
    pub item_serial: u32,
    pub amount: u16,
}

/// `DropItem.container` 代表「放到地面」的哨兵值
pub const DROP_TO_GROUND: u32 = 0xFFFF_FFFF;

/// 語音封包文字長度上限（字元數）
pub const MAX_SPEECH_CHARS: usize = 256;

/// 從 MSB-first 位元流讀取 12-bit 整數（`0xAD` keyword 壓縮格式）
fn read_bits_12(data: &[u8], bit_offset: usize) -> Option<u16> {
    let end = bit_offset.checked_add(12)?;
    if end > data.len().checked_mul(8)? {
        return None;
    }
    let mut value: u16 = 0;
    for bit in bit_offset..end {
        let byte = *data.get(bit / 8)?;
        let one = (byte >> (7 - (bit % 8))) & 1;
        value = (value << 1) | u16::from(one);
    }
    Some(value)
}

/// 解碼 `0xAD` keyword 變體的 UTF-16BE／ASCII 文字（客戶端實作兩者皆有）。
fn decode_keyword_text(raw: &[u8]) -> String {
    let utf16_like = raw.len() >= 2
        && raw.len() % 2 == 0
        && raw.chunks_exact(2).take(8).all(|pair| pair[0] == 0);
    if utf16_like {
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .take_while(|&unit| unit != 0)
            .take(MAX_SPEECH_CHARS)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        raw.iter()
            .take_while(|&&byte| byte != 0)
            .take(MAX_SPEECH_CHARS)
            .map(|&byte| char::from(byte))
            .collect()
    }
}

/// 解析 `speech_type & 0xC0 != 0` 的 12-bit keyword 區段。
///
/// 格式：`NUMWORDS`(12-bit) 後接 `NUMWORDS` 個 12-bit speech.mul 索引，
/// 位元流 MSB-first 且整體 padding 到下一個位元組邊界，之後才是文字。
fn decode_keyword_payload(payload: &[u8]) -> Option<(Vec<u16>, String)> {
    let count = usize::from(read_bits_12(payload, 0)?);
    if count > MAX_SPEECH_CHARS {
        return None;
    }
    let keywords = (0..count)
        .map(|index| read_bits_12(payload, 12 + index * 12))
        .collect::<Option<Vec<u16>>>()?;
    let text_offset = (12 + count * 12).div_ceil(8);
    let text = decode_keyword_text(payload.get(text_offset..).unwrap_or(&[]));
    Some((keywords, text))
}

/// 個人簡介文字長度上限（字元數）
pub const MAX_PROFILE_CHARS: usize = 512;

/// 創角單項三圍最小允許值（防止異常封包傳入 0）
pub const MIN_CREATION_STAT: u8 = 10;
/// 創角單項三圍最大允許值
pub const MAX_CREATION_STAT: u8 = 60;
/// 創角單項初始技能最大允許值（整數百分比）
pub const MAX_CREATION_SKILL_VALUE: u8 = 100;

/// `0x34` GetPlayerStatus 請求類型：基本狀態 (`0x11`)
pub const STATUS_REQUEST_BASIC: u8 = 0x04;
/// `0x34` GetPlayerStatus 請求類型：技能表 (`0x3A`)
pub const STATUS_REQUEST_SKILLS: u8 = 0x05;

/// `0xBF` ExtendedCommand 子命令：美德按鈕
pub const EXTENDED_CMD_VIRTUE: u16 = 0x001F;
/// `0xBF` ExtendedCommand 子命令：點擊法術書圖示施法（CastSpell）
pub const EXTENDED_CMD_CAST_SPELL: u16 = 0x001C;
/// `0xBF` ExtendedCommand 子命令：切換武器專長戰技（ToggleSpecialAbility）
pub const EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY: u16 = 0x0019;
/// `0xBF` ExtendedCommand 子命令：解除武裝／清除戰技圖示（Disarm / ClearAbility；伺服器亦可下發此圖示清除）
pub const EXTENDED_CMD_CLEAR_ABILITY: u16 = 0x0021;
/// `0xBF` ExtendedCommand 子命令：組隊邀請／成員表管理（Party，雙向）
pub const EXTENDED_CMD_PARTY: u16 = 0x0006;
/// `0xD7` EncodedCommand 子命令：公會按鈕
pub const ENCODED_CMD_GUILD: u16 = 0x0028;
/// `0xD7` EncodedCommand 子命令：任務按鈕
pub const ENCODED_CMD_QUEST: u16 = 0x0032;
/// `0xD7` EncodedCommand 子命令：設定武器戰技（SetWeaponAbility）
pub const ENCODED_CMD_SET_WEAPON_ABILITY: u16 = 0x0019;
/// `0xD7` EncodedCommand 子命令：切換特殊架勢／專精移動（ToggleSpecialMove，如武士道／忍術架勢）
pub const ENCODED_CMD_TOGGLE_SPECIAL_MOVE: u16 = 0x000A;

/// `0x12` TextCommand 子命令：藍色技能按鈕（參數為 `<skill_id> 0`，技能索引為 0-based）
pub const TEXT_CMD_USE_SKILL: u8 = 0x24;
/// `0x12` TextCommand 子命令：巨集施法（參數為 `<spell_id>`；魔法 ID 為 1-based，範圍 1..=693）
pub const TEXT_CMD_CAST_SPELL: u8 = 0x56;
/// `0x12` TextCommand 子命令：從法術書施法（對齊 ServUO `case 0x27` 與
/// ClassicUO `Send_CastSpellFromBook`，參數為 `<spell_id> <book_serial>`）
pub const TEXT_CMD_CAST_SPELL_FROM_BOOK: u8 = 0x27;
/// `0x12` TextCommand 子命令：開啟法術書（對齊 ServUO `case 0x43` 與
/// ClassicUO `Send_OpenSpellBook`；參數為 1 byte 法書類型，非 ASCII）
pub const TEXT_CMD_OPEN_SPELLBOOK: u8 = 0x43;
/// `0x12` TextCommand 子命令：開啟美德面板／美德請求（`[待確認規格]`，部分客戶端或巨集以 `0xF4` 觸發）
pub const TEXT_CMD_VIRTUE: u8 = 0xF4;

/// `0x12` TextCommand 參數內容上限（字元；解碼時僅取前 N 個字元，避免畸形封包造成過大分配）
pub const MAX_TEXT_COMMAND_CHARS: usize = 128;
/// 合法法術 ID 上限（Magery 1..=64，其餘體系擴充後 693）
pub const MAX_SPELL_ID: u16 = 693;

/// 解析 `0x12` TextCommand 參數中的第一個十進位整數（如 `<skill_id> 0` / `<spell_id>`；
/// 參數空白或無法解析時回傳 `None`，呼叫端應安全丟棄該封包）
pub fn parse_text_command_u16(args: &str) -> Option<u16> {
    args.split_whitespace()
        .next()
        .and_then(|value| value.parse::<u16>().ok())
}

/// 本解碼器尚未建模、但 7.x 客戶端封包長度固定的封包（對齊 ClassicUO PacketsTable）
///
/// 未列入此表且不含長度前綴的封包，僅丟棄 1 byte 重新對齊，並以節流後的日誌記錄。
/// 長度錯誤比「不認識」更危險：少算會把下一封包的標頭當成 payload 吞掉，
/// 多算則會把本封包的殘留留在緩衝區，兩者都會造成永久錯位。
const UNHANDLED_CLIENT_FIXED_LEN: &[(u8, usize)] = &[
    (0x22, 3),  // Resync request（Send_Resync）
    (0x2C, 2),  // Death screen（Send_DeathScreen）
    (0x56, 11), // Map plot / message（Send_MapMessage）
    (0x75, 35), // Rename request：id + serial(4) + name[30]
    (0x7D, 13), // Menu response（Send_MenuResponse / Send_GrayMenuResponse）
    (0x93, 99), // Book header old（Send_BookHeaderChanged_Old）
    (0x95, 9),  // Dye data response（Send_DyeDataResponse）
    (0x99, 26), // 房屋／船隻放置視圖回報（client request=0x00，座標欄位未明 [待確認規格]，整包安全略過）
    (0xA7, 4),  // Tip request（Send_TipRequest）
    (0xAA, 5),  // Attack character
    (0xB5, 64), // Open chat window（ClassicUO LoginComplete 送出 Send_OpenChat("")，[0xB5, 0x00 × 63]）
    (0xC8, 2),  // Client view range（Send_ClientViewRange）
    (0xFA, 1),  // Open UO Store（Send_OpenUOStore，client >= 7.0.64.0）
    (0xFB, 2), // Show public house content（ClassicUO LoginConfirm >= 7.0.79.6 送出，[0xFB, bool]）
];

/// 每個帳號可用的角色槽位數量：`0xA9` 列表長度欄位必須與實際寫入的 60-byte 槽位總數一致，
/// 並以全 NUL 空槽位補齊至此數量，讓 ClassicUO 選角畫面顯示「建立新角色」按鈕
/// （相容 7.0.102.3，預設每帳號 7 個槽位）。
const MAX_CHARACTER_SLOTS: usize = 7;

/// `0xB9` (LockedFeatureFlags / SupportedFeatures)：開啟資料片與 6/7 槽位旗標，
/// 並刻意排除 `RoleplayFaces (0x2000)`、`TrialAccount (0x4000)` 與 `EndlessJourney (0x800000)`，
/// 避免 ClassicUO 誤判為試玩帳號或觸發 Samurai Empire 權限提示。
const FEATURE_FLAGS_0XB9: u32 = 0x0000_0001 // T2A
    | 0x0000_0002 // UOR
    | 0x0000_0004 // ThirdDawn
    | 0x0000_0008 // LBR
    | 0x0000_0010 // AOS
    | 0x0000_0020 // SixthCharacterSlot
    | 0x0000_0040 // SE (Samurai Empire)
    | 0x0000_0080 // ML (Mondain's Legacy)
    | 0x0000_0100 // EighthAge
    | 0x0000_0200 // NinthAge
    | 0x0000_0400 // TenthAge
    | 0x0000_0800 // IncreasedStorage
    | 0x0000_1000 // SeventhCharacterSlot
    | 0x0000_8000 // LiveAccount
    | 0x0001_0000 // SA (Stygian Abyss)
    | 0x0002_0000 // HS (High Seas)
    | 0x0004_0000 // Gothic
    | 0x0008_0000 // Rustic
    | 0x0010_0000 // Jungle
    | 0x0020_0000 // Shadowguard
    | 0x0040_0000; // TOL (Time of Legends)

/// `0xA9` 結尾的 CharacterListFlags：開啟 ContextMenus、AOS、SE、ML 與第 6/7 槽位，
/// 並排除 `OverwriteConfigButton (0x0002)`、`OneCharacterSlot (0x0004)`、`SlotLimit (0x0010)`，
/// 確保帳號可建立多個角色並使用完整資料片職業與起始城市。
const CHARACTER_LIST_FLAGS_0XA9: u32 = 0x0000_0008 // ContextMenus
    | 0x0000_0020 // AOS
    | 0x0000_0040 // SixthCharacterSlot
    | 0x0000_0080 // SE
    | 0x0000_0100 // ML
    | 0x0000_1000; // SeventhCharacterSlot

/// 以 u16 BE 總長度為前綴的變長客戶端封包（未建模者，對齊 ClassicUO 7.0.102.3 PacketsTable）
const UNHANDLED_CLIENT_LEN_PREFIXED: &[u8] = &[
    0x3F, // UOLive 雜湊回應（Send_UOLive_HashResponse）
    0x66, // 書籍頁面讀寫（Send_BookPageData / Send_BookPageDataRequest）
    0x71, // 佈告欄指令（Send_BulletinBoard*）
    0x9A, // ASCII 提示回應（Send_ASCIIPromptResponse）
    0xAC, // 文字輸入對話框回應（Send_TextEntryDialogResponse）
    0xC2, // Unicode 提示回應（Send_UnicodePromptResponse）
    0xD4, // 書籍標頭更新（Send_BookHeaderChanged）
    0xE1, // KR/SA 客戶端類型（>= 5.0.9.0 為 u16 BE 長度前綴）
    0xEC, // 裝備巨集（Send_EquipMacroKR）
    0xED, // 卸裝巨集（Send_UnequipMacroKR）
    0xF0, // Krrios / Razor / ClassicUO 協議擴充（Send_RazorACK / QueryGuildPosition / QueryPartyPosition）
    0xF1, // Freeshard List / 變長協議擴充（u16 BE 總長度前綴）
];

/// 單次 [`UoCodec::decode`] 允許的最大重新對齊次數
///
/// 正常串流不該連續丟棄上千個非法位元組；一旦超過即視為不可恢復的串流損毀，
/// 直接回報 I/O 錯誤讓上層關閉連線，避免無限迴圈耗費 CPU 或緩衝區無上限成長。
const MAX_RESYNC_PER_CALL: usize = 8192;

/// 重新對齊日誌的取樣間隔（前幾筆完整輸出，之後每 N 筆輸出一次，避免刷屏）
const RESYNC_LOG_SAMPLE: u64 = 256;

/// 創角封包（`0x00` / `0xF8`）固定標頭魔數：`0xEDED_EDED` + `0xFFFF_FFFF`
///
/// 兩者皆為「無長度前綴、固定 104/106 bytes」的封包。若緩衝區中殘留的雜散 `0x00`
/// 被誤認為封包開頭，將整包吞掉 104 bytes 造成嚴重串流錯位（後續封包全被丟棄），
/// 因此消費前必須先驗證此標頭，不符者僅前進 1 byte 重新對齊。
const CREATE_CHARACTER_MAGIC: [u8; 8] = [0xED, 0xED, 0xED, 0xED, 0xFF, 0xFF, 0xFF, 0xFF];

/// 檢查 `0x00` / `0xF8` 之後「已到齊的部分」是否符合創角標頭魔數
///
/// 只要任一已收到的位元組與魔數不符，就能斷定此標頭是串流殘留（例如前封包未消耗完的 NUL），
/// 不必等整個 104/106 bytes 封包到齊；否則 `FramedRead` 會停在 `Ok(None)` 等 socket，
/// 把緩衝區中後方已完整的封包（如 `0x02` 移動）無限期擱置。
fn matches_create_character_magic_prefix(data: &[u8]) -> bool {
    let Some(rest) = data.get(1..) else {
        return false;
    };
    let take = rest.len().min(CREATE_CHARACTER_MAGIC.len());
    // 剩餘至少一個位元組，且全部吻合魔數前綴；長度為 0 時（只剩單獨的 id 字節）無法視為有效片段，直接重對齊
    take > 0 && rest[..take] == CREATE_CHARACTER_MAGIC[..take]
}

/// 共用解析 `0x00` (104 bytes) 與 `0xF8` (106 bytes) 創角封包欄位
fn decode_create_character(data: &[u8], is_f8: bool) -> UoPacket {
    let raw_name = &data[10..40];
    let clean_name = raw_name.split(|&b| b == 0).next().unwrap_or(&[][..]);
    let name = String::from_utf8_lossy(clean_name).to_string();

    let profession = data[54];
    let gender_race = data[70];
    let (race, female) = CharacterAppearance::decode_gender_race(gender_race);

    let strength = data[71].clamp(MIN_CREATION_STAT, MAX_CREATION_STAT);
    let dexterity = data[72].clamp(MIN_CREATION_STAT, MAX_CREATION_STAT);
    let intelligence = data[73].clamp(MIN_CREATION_STAT, MAX_CREATION_STAT);

    let mut skills = vec![
        (data[74], data[75].min(MAX_CREATION_SKILL_VALUE)),
        (data[76], data[77].min(MAX_CREATION_SKILL_VALUE)),
        (data[78], data[79].min(MAX_CREATION_SKILL_VALUE)),
    ];
    if is_f8 && data[81] > 0 {
        skills.push((data[80], data[81].min(MAX_CREATION_SKILL_VALUE)));
    }

    let tail = if is_f8 { 82 } else { 80 };
    let skin_hue = u16::from_be_bytes([data[tail], data[tail + 1]]);
    let hair_style = u16::from_be_bytes([data[tail + 2], data[tail + 3]]);
    let hair_hue = u16::from_be_bytes([data[tail + 4], data[tail + 5]]);
    let facial_hair_style = u16::from_be_bytes([data[tail + 6], data[tail + 7]]);
    let facial_hair_hue = u16::from_be_bytes([data[tail + 8], data[tail + 9]]);
    let city_index = u16::from_be_bytes([data[tail + 10], data[tail + 11]]) as u8;
    let shirt_hue = u16::from_be_bytes([data[tail + 20], data[tail + 21]]);
    let pants_hue = u16::from_be_bytes([data[tail + 22], data[tail + 23]]);

    UoPacket::CreateCharacter {
        name,
        profession,
        gender_race,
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
    }
}

/// 解析 `0x12` 文字指令參數：截斷於第一個 NUL，去除控制字元與前後空白，
/// 並限制為 [`MAX_TEXT_COMMAND_CHARS`] 字元以抵抗畸形／超長輸入
fn decode_text_command_args(raw: &[u8]) -> String {
    let end = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end])
        .trim_matches(|c: char| c.is_control())
        .trim()
        .chars()
        .take(MAX_TEXT_COMMAND_CHARS)
        .collect()
}

/// 將字串以 UTF-8 寫入固定長度、NUL 補齊的欄位（於字元邊界安全截斷，保留最多 `len - 1` 位元組）
fn put_fixed_utf8(dst: &mut BytesMut, s: &str, len: usize) {
    let mut buf = vec![0u8; len];
    let max_bytes = len.saturating_sub(1);
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    buf[..end].copy_from_slice(&s.as_bytes()[..end]);
    dst.put_slice(&buf);
}

/// 將字串寫入固定長度、NUL 補齊的 ASCII 欄位
fn put_fixed_ascii(dst: &mut BytesMut, s: &str, len: usize) {
    let mut buf = vec![0u8; len];
    let bytes: Vec<u8> = s
        .chars()
        .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
        .take(len.saturating_sub(1))
        .collect();
    buf[..bytes.len()].copy_from_slice(&bytes);
    dst.put_slice(&buf);
}

#[derive(Debug)]
pub struct UoCodec {
    has_received_seed: bool,
    /// `0x08` 是否為 15 bytes（含 grid index，客戶端 >= 6.0.1.7）；預設 true（ClassicUO）
    drop_has_grid_index: bool,
    /// 累計重新對齊次數（僅用於日誌節流，避免錯位時每 byte 印一次 warn 刷屏）
    resync_events: u64,
}

impl Default for UoCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl UoCodec {
    pub fn new() -> Self {
        Self {
            has_received_seed: false,
            drop_has_grid_index: true,
            resync_events: 0,
        }
    }

    /// 設定 `0x08` 放下物品封包是否含 grid index（舊客戶端為 14 bytes）
    pub fn with_drop_grid_index(mut self, enabled: bool) -> Self {
        self.drop_has_grid_index = enabled;
        self
    }

    /// 丟棄 1 byte 重新對齊，並以節流方式輸出日誌
    ///
    /// 封包邊界一旦錯位，緩衝區開頭可能連續出現大量雜散位元組；若每個 byte 都印 warn，
    /// 日誌會被瞬間灌爆（使用者報告的「大量重複警告」即為此情況）。
    /// 前 3 筆以 warn 輸出（便於定位），之後僅每 [`RESYNC_LOG_SAMPLE`] 筆輸出一次。
    ///
    /// 日誌另附首位元組（`packet_id`）與前幾位元組的 hex，便於判斷被丟棄的 byte
    /// 是否屬於未建模的變長／定長封包標頭（例如 3-byte 變長標頭 `[id, 0x00, len]`）。
    fn resync_one_byte(
        &mut self,
        src: &mut BytesMut,
        reason: &'static str,
        budget: &mut usize,
    ) -> Result<(), io::Error> {
        if *budget == 0 {
            warn!(
                "❌ 封包串流連續錯位，單次解析已丟棄 {} bytes，中止連線",
                MAX_RESYNC_PER_CALL
            );
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "封包串流連續錯位，無法重新對齊",
            ));
        }
        *budget -= 1;

        self.resync_events = self.resync_events.saturating_add(1);
        let remaining = src.len();
        // src 非空是所有呼叫點的前置條件；取樣前 8 bytes 供診斷（避免未啟用 debug 時額外分配 String）。
        let first_byte = src.first().copied().unwrap_or(0);
        let preview = &src[..src.len().min(8)];
        if self.resync_events <= 3 || self.resync_events.is_multiple_of(RESYNC_LOG_SAMPLE) {
            warn!(
                "⚠️ {}，丟棄 1 byte 重新對齊（buffer 剩餘 {} bytes，累計 {} 次，首位元組 0x{:02X}，前幾位元組 {:02X?}）",
                reason, remaining, self.resync_events, first_byte, preview
            );
        } else {
            debug!(
                "{}，丟棄 1 byte 重新對齊（buffer 剩餘 {} bytes，累計 {} 次，首位元組 0x{:02X}，前幾位元組 {:02X?}）",
                reason, remaining, self.resync_events, first_byte, preview
            );
        }
        src.advance(1);
        Ok(())
    }
}

impl Decoder for UoCodec {
    type Item = UoPacket;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        // info!("Raw Buffer: {:02X?}", src.as_ref());

        // 重新對齊必須在同一次 decode 內「邊丟邊繼續解析」：
        // `FramedRead` 一旦看到 `Ok(None)` 就會停下來等 socket 新資料，
        // 若此時緩衝區裡還躺著完整封包（例如雜散 0x00 之後的 0x02 移動），
        // 該封包會被無限期擱置，客戶端等不到 0x22 MovementAck 就會卡住不動。
        let mut resync_budget = MAX_RESYNC_PER_CALL;

        loop {
            // --- 第一步：彈性處理 Seed ---
            if !self.has_received_seed {
                if src.is_empty() {
                    return Ok(None);
                }

                if let Some(pos) = src.iter().position(|&b| b == 0xEF) {
                    // 找到 0xEF
                    src.advance(pos);

                    // 檢查後面是否有 0x80 (登錄請求) 或 0x91 (遊戲登錄)
                    // 如果有，說明 Seed 只有 1 字節或者已經結束
                    let mut found_next = false;
                    for i in 1..src.len() {
                        if src[i] == 0x80 || src[i] == 0x91 {
                            src.advance(i); // 消耗掉 EF 和中間的雜訊，但不消耗 0x80
                            found_next = true;
                            break;
                        }
                    }

                    if !found_next && src.len() >= 4 {
                        // 如果沒看到 0x80 但長度夠 4，就按標準 Seed 消耗
                        src.advance(4);
                        found_next = true;
                    }

                    if found_next {
                        self.has_received_seed = true;
                        info!("🌱 Seed 握手對齊完成");
                        // 繼續向下執行解析
                    } else {
                        return Ok(None);
                    }
                } else {
                    // 如果完全沒看到 EF 但已經收到了 0x80，說明沒 Seed 直接開始了（某些重連情況）
                    if src[0] == 0x80 || src[0] == 0x91 {
                        self.has_received_seed = true;
                    } else {
                        self.resync_one_byte(src, "Seed 握手前收到未知標頭", &mut resync_budget)?;
                        continue; // 丟棄後立即在同一輪繼續解析，避免緩衝區停滯
                    }
                }
            }

            // --- 第二步：穩定解析 Packet ---
            // 檢查第一個字節，但不消耗它 (Peek)
            if src.is_empty() {
                return Ok(None);
            }

            let packet_id = src[0];
            match packet_id {
                0x80 => {
                    // 0x80 登錄請求：id + account[30] + password[30] + 尾端哨兵 0xFF = 62 bytes
                    // （對齊 ClassicUO OutgoingPackets.Send_FirstLogin：固定寫入 0xFF；
                    //   PacketsTable 0x80 = 0x3E。舊寫法只吃 61 bytes，會把尾端 0xFF 留成
                    //   孤立位元組並觸發一次「未知封包 ID」重對齊警告）
                    const LOGIN_REQUEST_LEN: usize = 62;
                    if src.len() < LOGIN_REQUEST_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(LOGIN_REQUEST_LEN);
                    let account = String::from_utf8_lossy(&data[1..31])
                        .trim_matches(char::from(0))
                        .to_string();
                    let password = String::from_utf8_lossy(&data[31..61])
                        .trim_matches(char::from(0))
                        .to_string();
                    return Ok(Some(UoPacket::LoginRequest { account, password }));
                }
                0x91 => {
                    // 遊戲伺服器登錄：id + key(4) + account[30] + password[30] = 65 bytes
                    const GAME_LOGIN_LEN: usize = 65;
                    if src.len() < GAME_LOGIN_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(GAME_LOGIN_LEN);
                    let key = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
                    let account = String::from_utf8_lossy(&data[5..35])
                        .trim_matches(char::from(0))
                        .to_string();
                    let password = String::from_utf8_lossy(&data[35..65])
                        .trim_matches(char::from(0))
                        .to_string();
                    return Ok(Some(UoPacket::GameLogin {
                        key,
                        account,
                        password,
                    }));
                }
                0xBD => {
                    // 客戶端版本：id + total_len(u16 BE) + version\0
                    // 必須「先確認整包到齊再消耗」；舊寫法先 advance(1) + get_u16 才檢查，
                    // TCP 分段送達（version 只到一半）時會先吃掉 3 bytes 再回 Ok(None)，
                    // 造成後續版本字串被當成封包標頭逐 byte 丟棄。
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let total_len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=67).contains(&total_len) {
                        self.resync_one_byte(src, "0xBD 長度前綴異常", &mut resync_budget)?;
                        continue;
                    }
                    if src.len() < total_len {
                        return Ok(None);
                    }
                    let data = src.split_to(total_len);
                    let version = String::from_utf8_lossy(&data[3..])
                        .trim_matches(char::from(0))
                        .to_string();
                    info!("📥 解析客戶端版本: {}", version);
                    return Ok(Some(UoPacket::ClientVersion { version }));
                }
                0x5D => {
                    // SelectCharacter 在 7.x 為固定 73 bytes，**沒有長度欄位**：
                    // 0x5D(1) + 0xEDEDEDED(4) + name[30] @5..35 + 0x0000(2)
                    // + protocol(4) @37..41 + 0x00×24 + index(4) @65..69 + client_ip(4) @69..73
                    // （對齊 ClassicUO OutgoingPackets.Send_SelectCharacter 與 PacketsTable 0x5D=0x49）
                    const SELECT_CHARACTER_LEN: usize = 73;

                    if src.len() < SELECT_CHARACTER_LEN {
                        return Ok(None);
                    }

                    let data = src.split_to(SELECT_CHARACTER_LEN);
                    let name = String::from_utf8_lossy(&data[5..35])
                        .trim_matches(char::from(0))
                        .to_string();
                    let index = u32::from_be_bytes([data[65], data[66], data[67], data[68]]);

                    info!(
                        "📥 解析 SelectCharacter (73 bytes): {} (slot index={})",
                        name, index
                    );
                    return Ok(Some(UoPacket::SelectCharacter { name }));
                }
                0xA0 => {
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    src.advance(1);
                    return Ok(Some(UoPacket::SelectServer {
                        index: src.get_u16(),
                    }));
                }
                0x83 => {
                    // 客戶端刪除角色請求 (0x83)：ClassicUO 固定 39 bytes
                    // id(1) + password[30] @1..31 + char_index(u32 BE) @31..35 + client_ip[4] @35..39
                    const DELETE_LEN: usize = 39;
                    if src.len() < DELETE_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(DELETE_LEN);
                    let raw_name = &data[1..31];
                    let char_name = String::from_utf8_lossy(raw_name)
                        .trim_matches(char::from(0))
                        .trim()
                        .to_string();
                    let slot_raw = u32::from_be_bytes([data[31], data[32], data[33], data[34]]);
                    let slot_index = u8::try_from(slot_raw).unwrap_or(u8::MAX);
                    let client_ip = [data[35], data[36], data[37], data[38]];
                    info!(
                        "🗑️ 解析 DeleteCharacter (0x83): char_name={}, slot_index={}, client_ip={:?}",
                        char_name, slot_index, client_ip
                    );
                    return Ok(Some(UoPacket::DeleteCharacter {
                        char_name,
                        slot_index,
                        client_ip,
                    }));
                }
                0xA9 => {
                    src.advance(1);
                    info!("📥 客戶端請求角色列表 (0xA9)");
                    return Ok(Some(UoPacket::CharactersList));
                }
                0x00 => {
                    // 創角封包需 104 bytes，但「標頭魔數」只佔前 9 bytes（id + 8 字節 ED/FF）。
                    // 只要已收到的位元組與魔數不符，立刻判定此 0x00 為串流殘留 NUL（非創角），
                    // 不可等 104 bytes 才驗證——否則 `FramedRead` 停在這裡等 socket，
                    // 後方完整的 0x02 移動封包被無限期擱置，客戶端卡住不動。
                    if !matches_create_character_magic_prefix(&src[..]) {
                        self.resync_one_byte(
                            src,
                            "0x00 標頭魔數不符（非創角封包）",
                            &mut resync_budget,
                        )?;
                        continue; // 丟棄後立即在同一輪繼續解析
                    }
                    if src.len() < 104 {
                        return Ok(None); // 創角封包尚未送齊，等更多資料
                    }

                    let data = src.split_to(104);
                    let packet = decode_create_character(&data, false);
                    info!("✅ 成功解析 CreateCharacter (0x00): {:?}", packet);
                    return Ok(Some(packet));
                }
                0xF8 => {
                    // 同 0x00：魔數在前 9 bytes，先驗不符即重對齊，不再等到 106 bytes。
                    if !matches_create_character_magic_prefix(&src[..]) {
                        self.resync_one_byte(
                            src,
                            "0xF8 標頭魔數不符（非創角封包）",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < 106 {
                        return Ok(None);
                    }

                    let data = src.split_to(106);
                    let packet = decode_create_character(&data, true);
                    info!("✅ 成功解析 CreateCharacter (0xF8): {:?}", packet);
                    return Ok(Some(packet));
                }
                0x73 => {
                    // Ping：id + seed(1) = 2 bytes（ClassicUO Send_Ping；PacketsTable 0x73=0x02）
                    // 先前誤將 0x73 放入未實作略過表，導致 session.rs 的 Ping 分支成死碼，
                    // 客戶端每 30 秒期待的 PollReply 永遠不會到。
                    const PING_LEN: usize = 2;
                    if src.len() < PING_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(PING_LEN);
                    debug!("🏓 解析 Ping: seed={}", data[1]);
                    return Ok(Some(UoPacket::Ping { seed: data[1] }));
                }
                0x02 => {
                    // 移動請求固定 7 bytes：id(1) + direction(1) + sequence(1) + fastwalk(4)
                    // （ClassicUO Send_WalkRequest；PacketsTable 0x02=0x07）
                    const WALK_REQUEST_LEN: usize = 7;
                    if src.len() < WALK_REQUEST_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(WALK_REQUEST_LEN);
                    let direction = data[1];
                    let sequence = data[2];

                    // info!("🎮 解析 PlayerMove: 方向={}, 序列={}", direction, sequence);
                    return Ok(Some(UoPacket::PlayerMove {
                        direction,
                        sequence,
                    }));
                }
                0x05 => {
                    // 攻擊封包：5字節（0x05 + 4字節目標序列號）
                    if src.len() < 5 {
                        return Ok(None);
                    }
                    src.advance(1); // 消耗 0x05
                    let target_serial = src.get_u32();

                    info!("⚔️ 解析攻擊封包: 目標序列號={}", target_serial);
                    return Ok(Some(UoPacket::Attack { target_serial }));
                }
                0x06 => {
                    // 雙擊封包：5 bytes
                    if src.len() < 5 {
                        return Ok(None);
                    }
                    src.advance(1);
                    let serial = src.get_u32();
                    return Ok(Some(UoPacket::DoubleClick { serial }));
                }
                0x07 => {
                    // 拾取封包：7 bytes（serial + amount）
                    if src.len() < 7 {
                        return Ok(None);
                    }
                    src.advance(1);
                    let serial = src.get_u32();
                    let amount = src.get_u16();
                    return Ok(Some(UoPacket::PickUpItem { serial, amount }));
                }
                0x08 => {
                    // 放下封包：14 bytes，或含 grid index 的 15 bytes
                    let total = if self.drop_has_grid_index { 15 } else { 14 };
                    if src.len() < total {
                        return Ok(None);
                    }
                    src.advance(1);
                    let serial = src.get_u32();
                    let x = src.get_u16();
                    let y = src.get_u16();
                    let z = src.get_i8();
                    if self.drop_has_grid_index {
                        src.advance(1);
                    }
                    let container = src.get_u32();
                    return Ok(Some(UoPacket::DropItem {
                        serial,
                        x,
                        y,
                        z,
                        container,
                    }));
                }
                0x13 => {
                    // 穿戴請求：id + item_serial(4) + layer(1) + player_serial(4)
                    if src.len() < 10 {
                        return Ok(None);
                    }
                    src.advance(1);
                    let item_serial = src.get_u32();
                    let layer = src.get_u8();
                    let player_serial = src.get_u32();
                    return Ok(Some(UoPacket::EquipRequest {
                        item_serial,
                        layer,
                        player_serial,
                    }));
                }
                0x03 => {
                    // ASCII 語音：id + len(u16) + type + hue(u16) + font(u16) + text\0
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(8..=1024).contains(&len) {
                        self.resync_one_byte(src, "0x03 語音封包長度異常", &mut resync_budget)?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    let speech_type = data[3];
                    let hue = u16::from_be_bytes([data[4], data[5]]);
                    let font = u16::from_be_bytes([data[6], data[7]]);
                    let raw = &data[8..];
                    let clean = raw.split(|&b| b == 0).next().unwrap_or(&[][..]);
                    let text: String = String::from_utf8_lossy(clean)
                        .chars()
                        .take(MAX_SPEECH_CHARS)
                        .collect();
                    return Ok(Some(UoPacket::Speech {
                        speech_type,
                        hue,
                        font,
                        text,
                    }));
                }
                0xAD => {
                    // Unicode 語音：id + len + type + hue + font + lang[4] + UTF-16BE text\0\0
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(12..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xAD UnicodeSpeech 長度異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    let speech_type = data[3];
                    let hue = u16::from_be_bytes([data[4], data[5]]);
                    let font = u16::from_be_bytes([data[6], data[7]]);
                    let lang_raw = &data[8..12];
                    let language = String::from_utf8_lossy(
                        lang_raw.split(|&b| b == 0).next().unwrap_or(&[][..]),
                    )
                    .to_string();
                    if speech_type & 0xC0 != 0 {
                        // 12-bit keyword 壓縮變體：擷取 speech.mul 索引與後續文字
                        let Some((keywords, text)) = decode_keyword_payload(&data[12..]) else {
                            warn!(
                                "⚠️ 0xAD UnicodeSpeech keyword 區段格式異常，安全丟棄: len={}",
                                len
                            );
                            return Ok(None);
                        };
                        return Ok(Some(UoPacket::UnicodeSpeech {
                            speech_type,
                            hue,
                            font,
                            language,
                            text,
                            keywords,
                        }));
                    }
                    let units: Vec<u16> = data[12..]
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .take_while(|&u| u != 0)
                        .take(MAX_SPEECH_CHARS)
                        .collect();
                    let text = String::from_utf16_lossy(&units);
                    return Ok(Some(UoPacket::UnicodeSpeech {
                        speech_type,
                        hue,
                        font,
                        language,
                        text,
                        keywords: Vec::new(),
                    }));
                }
                0x54 => {
                    // PlaySound：id(1) + serial(4) + sound_id(2) + x(2) + y(2) + z(1) = 12 bytes
                    const SOUND_LEN: usize = 12;
                    if src.len() < SOUND_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(SOUND_LEN);
                    let serial = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
                    let sound_id = u16::from_be_bytes([data[5], data[6]]);
                    let x = u16::from_be_bytes([data[7], data[8]]);
                    let y = u16::from_be_bytes([data[9], data[10]]);
                    let z = data[11] as i8;
                    return Ok(Some(UoPacket::Sound {
                        serial,
                        sound_id,
                        x,
                        y,
                        z,
                    }));
                }
                0x34 => {
                    // GetPlayerStatus：id(1) + unknown(4) + type(1) + serial(4) = 10 bytes
                    const GET_PLAYER_STATUS_LEN: usize = 10;
                    if src.len() < GET_PLAYER_STATUS_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(GET_PLAYER_STATUS_LEN);
                    let request_type = data[5];
                    let serial = u32::from_be_bytes([data[6], data[7], data[8], data[9]]);
                    return Ok(Some(UoPacket::GetPlayerStatus {
                        request_type,
                        serial,
                    }));
                }
                0x09 => {
                    // SingleClick：id(1) + serial(4) = 5 bytes
                    const SINGLE_CLICK_LEN: usize = 5;
                    if src.len() < SINGLE_CLICK_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(SINGLE_CLICK_LEN);
                    let serial = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
                    return Ok(Some(UoPacket::SingleClick { serial }));
                }
                0xD6 => {
                    // MegaClilocRequest：id(1) + len(2) + N * serial(4)
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xD6 MegaCliloc 封包長度異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    if len < 7 || !(len - 3).is_multiple_of(4) {
                        debug!("🔇 略過異常長度的 0xD6 MegaCliloc 查詢 ({} bytes)", len);
                        continue;
                    }
                    let serials = data[3..]
                        .chunks_exact(4)
                        .map(|chunk| u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                        .collect();
                    return Ok(Some(UoPacket::MegaClilocRequest { serials }));
                }
                0x98 => {
                    // MobileNameRequest：id(1) + len(2) + serial(4) = 7 bytes（含可選擴充長度）
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(7..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0x98 MobileName 封包長度異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    let serial = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                    return Ok(Some(UoPacket::MobileNameRequest { serial }));
                }
                0x9B => {
                    // Help Request：id(1) + reserved(257) = 258 bytes
                    const HELP_REQUEST_LEN: usize = 258;
                    if src.len() < HELP_REQUEST_LEN {
                        return Ok(None);
                    }
                    src.advance(HELP_REQUEST_LEN);
                    return Ok(Some(UoPacket::HelpRequest));
                }
                0x72 => {
                    // Request War Mode：id(1) + flag(1) + reserved(3) = 5 bytes
                    const WAR_MODE_LEN: usize = 5;
                    if src.len() < WAR_MODE_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(WAR_MODE_LEN);
                    let war = data[1] != 0;
                    return Ok(Some(UoPacket::WarMode { war }));
                }
                0xB8 => {
                    // Char Profile：id(1) + len(2) + mode(1) + serial(4) [+ type(2) + char_count(2) + UTF-16BE]
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(8..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xB8 CharProfile 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    let update = data[3] != 0;
                    let serial = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                    let text = if update && data.len() >= 12 {
                        let declared_chars = u16::from_be_bytes([data[10], data[11]]) as usize;
                        let units: Vec<u16> = data[12..]
                            .chunks_exact(2)
                            .take(declared_chars.min(MAX_PROFILE_CHARS))
                            .map(|c| u16::from_be_bytes([c[0], c[1]]))
                            .take_while(|&u| u != 0)
                            .collect();
                        String::from_utf16_lossy(&units)
                    } else {
                        String::new()
                    };
                    return Ok(Some(UoPacket::CharProfileRequest {
                        update,
                        serial,
                        text,
                    }));
                }
                0xBF => {
                    // Extended Command：id(1) + len(2) + subcommand(2) + payload
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xBF ExtendedCommand 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    if data.len() < 5 {
                        debug!("🔇 略過過短的 0xBF ExtendedCommand（{} bytes）", data.len());
                        continue;
                    }
                    let subcommand = u16::from_be_bytes([data[3], data[4]]);
                    let payload = data[5..].to_vec();
                    match subcommand {
                        EXTENDED_CMD_CAST_SPELL => {
                            debug!(
                                "🪄 解析 0xBF ExtendedCommand 0x001C CastSpell（{} payload bytes）",
                                payload.len()
                            );
                        }
                        EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY => {
                            debug!(
                                "⚔️ 解析 0xBF ExtendedCommand 0x0019 ToggleSpecialAbility（{} payload bytes）",
                                payload.len()
                            );
                        }
                        EXTENDED_CMD_CLEAR_ABILITY => {
                            debug!("🧹 解析 0xBF ExtendedCommand 0x0021 Disarm/ClearAbility");
                        }
                        EXTENDED_CMD_VIRTUE => {
                            debug!(
                                "🕊️ 解析 0xBF ExtendedCommand 0x001F Virtue（{} payload bytes）",
                                payload.len()
                            );
                        }
                        other => {
                            debug!(
                                "🔍 解析 0xBF ExtendedCommand 子命令 0x{:04X}（{} payload bytes）",
                                other,
                                payload.len()
                            );
                        }
                    }
                    return Ok(Some(UoPacket::ExtendedCommand {
                        subcommand,
                        payload,
                    }));
                }
                0xD7 => {
                    // Encoded Command：id(1) + len(2) + serial(4) + subcommand(2) + payload
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xD7 EncodedCommand 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    if data.len() < 9 {
                        debug!("🔇 略過過短的 0xD7 EncodedCommand（{} bytes）", data.len());
                        continue;
                    }
                    let serial = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                    let subcommand = u16::from_be_bytes([data[7], data[8]]);
                    let payload = data[9..].to_vec();
                    match subcommand {
                        ENCODED_CMD_SET_WEAPON_ABILITY => {
                            debug!(
                                "⚔️ 解析 0xD7 EncodedCommand 0x0019 SetWeaponAbility serial=0x{:08X}（{} payload bytes）",
                                serial,
                                payload.len()
                            );
                        }
                        ENCODED_CMD_TOGGLE_SPECIAL_MOVE => {
                            debug!(
                                "🥋 解析 0xD7 EncodedCommand 0x000A ToggleSpecialMove serial=0x{:08X}（{} payload bytes）",
                                serial,
                                payload.len()
                            );
                        }
                        other => {
                            debug!(
                                "🔍 解析 0xD7 EncodedCommand 子命令 0x{:04X} serial=0x{:08X}（{} payload bytes）",
                                other,
                                serial,
                                payload.len()
                            );
                        }
                    }
                    return Ok(Some(UoPacket::EncodedCommand {
                        serial,
                        subcommand,
                        payload,
                    }));
                }
                0x6C => {
                    // 目標光標：id(1) + cursor_target(1) + cursor_id(4) + cursor_flags(1)
                    //           + target_serial(4) + x(2) + y(2) + z(2) + graphic(2) = 19 bytes
                    const TARGET_LEN: usize = 19;
                    if src.len() < TARGET_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(TARGET_LEN);
                    let cursor_target = data[1];
                    let cursor_id = u32::from_be_bytes([data[2], data[3], data[4], data[5]]);
                    let cursor_flags = data[6];
                    let target_serial = u32::from_be_bytes([data[7], data[8], data[9], data[10]]);
                    let x = u16::from_be_bytes([data[11], data[12]]);
                    let y = u16::from_be_bytes([data[13], data[14]]);
                    let z = i16::from_be_bytes([data[15], data[16]]);
                    let graphic = u16::from_be_bytes([data[17], data[18]]);
                    return Ok(Some(UoPacket::TargetRequest {
                        cursor_target,
                        cursor_id,
                        cursor_flags,
                        target_serial,
                        x,
                        y,
                        z,
                        graphic,
                    }));
                }
                0x3A => {
                    // 技能封包：id(1) + len(2) + payload
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(src, "0x3A 技能封包長度前綴異常", &mut resync_budget)?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    // 出站單項更新：type(0xFF) + skill_id(2) + value(2) + base(2) + lock(1) + cap(2)
                    // 入站改鎖：skill_id(2) + lock(1)（無型別位元組）
                    if data.get(3) == Some(&0xFF) {
                        const SINGLE_UPDATE_LEN: usize = 13;
                        if data.len() != SINGLE_UPDATE_LEN {
                            warn!(
                                "⚠️ 丟棄長度異常的 0x3A 單項技能更新（{} bytes）",
                                data.len()
                            );
                            continue;
                        }
                        let skill_id = u16::from_be_bytes([data[4], data[5]]).saturating_sub(1);
                        let value = u16::from_be_bytes([data[6], data[7]]);
                        let base_value = u16::from_be_bytes([data[8], data[9]]);
                        let lock = data[10].min(2);
                        let cap = u16::from_be_bytes([data[11], data[12]]);
                        return Ok(Some(UoPacket::SkillLockUpdate {
                            kind: SkillLockUpdateKind::SingleUpdate,
                            skill_id,
                            lock,
                            value,
                            base_value,
                            cap,
                        }));
                    }
                    const LOCK_CHANGE_LEN: usize = 6;
                    if data.len() != LOCK_CHANGE_LEN {
                        warn!(
                            "⚠️ 丟棄長度異常的 0x3A 技能鎖定變更（{} bytes）",
                            data.len()
                        );
                        continue;
                    }
                    let skill_id = u16::from_be_bytes([data[3], data[4]]).saturating_sub(1);
                    let lock = data[5].min(2);
                    return Ok(Some(UoPacket::SkillLockUpdate {
                        kind: SkillLockUpdateKind::LockChange,
                        skill_id,
                        lock,
                        value: 0,
                        base_value: 0,
                        cap: 0,
                    }));
                }
                0xB1 => {
                    // Gump 回應：id(1) + len(2) + serial(4) + gump_id(4) + button_id(4)
                    //           + switch_count(4) + switches(4×N) + text_count(4) + entries
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=8192).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xB1 GumpResponse 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    // 固定欄位：header(3) + serial(4) + gump_id(4) + button_id(4) + switch_count(4) = 19
                    const FIXED_LEN: usize = 19;
                    if data.len() < FIXED_LEN {
                        warn!("⚠️ 丟棄過短的 0xB1 GumpResponse（{} bytes）", data.len());
                        continue;
                    }
                    let serial = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                    let gump_id = u32::from_be_bytes([data[7], data[8], data[9], data[10]]);
                    let button_id = u32::from_be_bytes([data[11], data[12], data[13], data[14]]);
                    let switch_count =
                        u32::from_be_bytes([data[15], data[16], data[17], data[18]]) as usize;
                    let mut cursor = FIXED_LEN;
                    let max_switches = data.len().saturating_sub(cursor) / 4;
                    if switch_count > max_switches {
                        warn!(
                            "⚠️ 丟棄畸形 0xB1 GumpResponse：switch_count={} 超出剩餘 {} bytes",
                            switch_count,
                            data.len().saturating_sub(cursor)
                        );
                        continue;
                    }
                    let mut switches = Vec::with_capacity(switch_count);
                    for _ in 0..switch_count {
                        switches.push(u32::from_be_bytes([
                            data[cursor],
                            data[cursor + 1],
                            data[cursor + 2],
                            data[cursor + 3],
                        ]));
                        cursor += 4;
                    }
                    if data.len() < cursor + 4 {
                        warn!("⚠️ 丟棄畸形 0xB1 GumpResponse：缺少 text_entry_count");
                        continue;
                    }
                    let text_count = u32::from_be_bytes([
                        data[cursor],
                        data[cursor + 1],
                        data[cursor + 2],
                        data[cursor + 3],
                    ]) as usize;
                    cursor += 4;
                    let mut text_entries = Vec::new();
                    let mut malformed = false;
                    for _ in 0..text_count {
                        if data.len() < cursor + 4 {
                            malformed = true;
                            break;
                        }
                        let text_id = u16::from_be_bytes([data[cursor], data[cursor + 1]]);
                        let char_count =
                            u16::from_be_bytes([data[cursor + 2], data[cursor + 3]]) as usize;
                        cursor += 4;
                        let byte_len = char_count.saturating_mul(2);
                        if data.len() < cursor.saturating_add(byte_len) {
                            malformed = true;
                            break;
                        }
                        let units: Vec<u16> = data[cursor..cursor + byte_len]
                            .chunks_exact(2)
                            .map(|c| u16::from_be_bytes([c[0], c[1]]))
                            .take_while(|&u| u != 0)
                            .collect();
                        cursor += byte_len;
                        text_entries.push(GumpTextEntry {
                            text_id,
                            text: String::from_utf16_lossy(&units),
                        });
                    }
                    if malformed {
                        warn!(
                            "⚠️ 丟棄畸形 0xB1 GumpResponse：文字欄位超出封包邊界（text_count={}）",
                            text_count
                        );
                        continue;
                    }
                    return Ok(Some(UoPacket::GumpResponse {
                        serial,
                        gump_id,
                        button_id,
                        switches,
                        text_entries,
                    }));
                }
                0x01 => {
                    // 斷線通知：id(1) + pattern(4) = 5 bytes（ClassicUO Send_Disconnect；PacketsTable 0x01=0x05）
                    const DISCONNECT_LEN: usize = 5;
                    if src.len() < DISCONNECT_LEN {
                        return Ok(None);
                    }
                    src.advance(DISCONNECT_LEN);
                    info!("🔌 解析 DisconnectNotification (0x01)");
                    return Ok(Some(UoPacket::DisconnectNotification));
                }
                0xD1 => {
                    // 登出請求：id(1) + status(1) = 2 bytes（ClassicUO Send_LogoutNotification；PacketsTable 0xD1=0x02）
                    const LOGOUT_REQUEST_LEN: usize = 2;
                    if src.len() < LOGOUT_REQUEST_LEN {
                        return Ok(None);
                    }
                    let data = src.split_to(LOGOUT_REQUEST_LEN);
                    info!("🚪 解析 LogoutRequest (0xD1, status=0x{:02X})", data[1]);
                    return Ok(Some(UoPacket::LogoutRequest));
                }
                0x12 => {
                    // 文字指令：id(1) + len(2, 總長度 BE) + cmd_type(1) + args（NUL 結尾 ASCII）
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(4..=2048).contains(&len) {
                        self.resync_one_byte(src, "0x12 文字指令長度前綴異常", &mut resync_budget)?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    let cmd_type = data[3];
                    let args = decode_text_command_args(&data[4..]);
                    debug!(
                        "📜 解析 TextCommand (0x12) cmd=0x{:02X} args={:?}",
                        cmd_type, args
                    );
                    return Ok(Some(UoPacket::TextCommand { cmd_type, args }));
                }
                0x6F => {
                    // 安全交易回應：id(1) + len(2) + action(1) + serial(4)
                    //              + first_container(4) + second_container(4)
                    //              + [has_name(1) + [name(30)]]
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0x6F SecureTrade 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    const MIN_LEN: usize = 16; // id(1)+len(2)+action(1)+serial(4)+first(4)+second(4)
                    if data.len() < MIN_LEN {
                        warn!("⚠️ 丟棄長度異常的 0x6F SecureTrade（{} bytes）", data.len());
                        continue;
                    }
                    let action = data[3];
                    let serial = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                    let first_container =
                        u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                    let second_container =
                        u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
                    let has_name = data.get(16).copied().unwrap_or(0);
                    let name = if has_name != 0 && data.len() >= 47 {
                        let raw = data[17..47].split(|&b| b == 0).next().unwrap_or(&[]);
                        Some(String::from_utf8_lossy(raw).into_owned())
                    } else {
                        None
                    };
                    debug!(
                        "🤝 解析 SecureTrade (0x6F) action={} serial=0x{:08X} first={} second={}",
                        action, serial, first_container, second_container
                    );
                    return Ok(Some(UoPacket::SecureTrade {
                        action,
                        serial,
                        first_container,
                        second_container,
                        name,
                    }));
                }
                0x3B => {
                    // 買入請求（變長）：
                    //   ClassicUO 版面：id(1)+len(2)+vendor_serial(4)+0x02(1)
                    //                   + 每筆 [0x1A(1)+item_serial(4)+amount(2)]
                    //   ClassicUO 空清單：id(1)+len(2)+vendor_serial(4)+0x00(1)（len=8）
                    //   相容舊版面：id(1)+len(2)+vendor_serial(4)+item_count(2)
                    //               + 每筆 [item_serial(4)+amount(2)]
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0x3B BuyItems 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    if data.len() < 8 {
                        warn!("⚠️ 丟棄長度異常的 0x3B BuyItems（{} bytes）", data.len());
                        continue;
                    }
                    let vendor_serial = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                    let mut items: Vec<BuyItemEntry> = Vec::new();

                    if data[7] == 0x02 {
                        // ClassicUO 版面：0x02 之後每筆為 0x1A 標記 + item_serial(4) + amount(2)
                        let mut base = 8;
                        while base + 7 <= data.len() && data[base] == 0x1A {
                            let item_serial = u32::from_be_bytes([
                                data[base + 1],
                                data[base + 2],
                                data[base + 3],
                                data[base + 4],
                            ]);
                            let amount = u16::from_be_bytes([data[base + 5], data[base + 6]]);
                            items.push(BuyItemEntry {
                                item_serial,
                                amount,
                            });
                            base += 7;
                        }
                        if base != data.len() {
                            warn!(
                                "⚠️ 丟棄版面異常的 0x3B BuyItems：已解析 {} 筆，剩餘 {} bytes 非 0x1A 條目",
                                items.len(),
                                data.len() - base
                            );
                            continue;
                        }
                    } else if data[7] == 0x00 && data.len() == 8 {
                        // ClassicUO 空清單：len=8、無條目
                    } else {
                        // 相容舊版面：count(2) + 每筆 [item_serial(4)+amount(2)]
                        const HEADER_LEN: usize = 9; // id(1)+len(2)+vendor_serial(4)+count(2)
                        if data.len() < HEADER_LEN {
                            warn!(
                                "⚠️ 丟棄長度異常的 0x3B BuyItems（{} bytes）",
                                data.len()
                            );
                            continue;
                        }
                        let count = u16::from_be_bytes([data[7], data[8]]) as usize;
                        let needed = HEADER_LEN.saturating_add(count.saturating_mul(6));
                        if data.len() < needed {
                            warn!(
                                "⚠️ 丟棄條目數不足的 0x3B BuyItems：count={} bytes={}",
                                count,
                                data.len()
                            );
                            continue;
                        }
                        items.reserve(count.min(1024));
                        for i in 0..count {
                            let base = HEADER_LEN + i * 6;
                            let item_serial = u32::from_be_bytes([
                                data[base],
                                data[base + 1],
                                data[base + 2],
                                data[base + 3],
                            ]);
                            let amount = u16::from_be_bytes([data[base + 4], data[base + 5]]);
                            items.push(BuyItemEntry {
                                item_serial,
                                amount,
                            });
                        }
                    }
                    debug!(
                        "🛒 解析 BuyItems (0x3B) vendor=0x{:08X} items={}",
                        vendor_serial,
                        items.len()
                    );
                    return Ok(Some(UoPacket::BuyItems {
                        vendor_serial,
                        items,
                    }));
                }
                0x9F => {
                    // 出售請求：id(1) + len(2) + vendor_serial(4) + item_count(2)
                    //           + 每筆 item_serial(4) + amount(2)
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0x9F SellItems 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    let data = src.split_to(len);
                    const HEADER_LEN: usize = 9;
                    if data.len() < HEADER_LEN {
                        warn!("⚠️ 丟棄長度異常的 0x9F SellItems（{} bytes）", data.len());
                        continue;
                    }
                    let vendor_serial = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                    let count = u16::from_be_bytes([data[7], data[8]]) as usize;
                    let needed = HEADER_LEN.saturating_add(count.saturating_mul(6));
                    if data.len() < needed {
                        warn!(
                            "⚠️ 丟棄條目數不足的 0x9F SellItems：count={} bytes={}",
                            count,
                            data.len()
                        );
                        continue;
                    }
                    let mut items: Vec<SellItemEntry> = Vec::with_capacity(count.min(1024));
                    for i in 0..count {
                        let base = HEADER_LEN + i * 6;
                        let item_serial = u32::from_be_bytes([
                            data[base],
                            data[base + 1],
                            data[base + 2],
                            data[base + 3],
                        ]);
                        let amount = u16::from_be_bytes([data[base + 4], data[base + 5]]);
                        items.push(SellItemEntry {
                            item_serial,
                            amount,
                        });
                    }
                    debug!(
                        "💰 解析 SellItems (0x9F) vendor=0x{:08X} items={}",
                        vendor_serial,
                        items.len()
                    );
                    return Ok(Some(UoPacket::SellItems {
                        vendor_serial,
                        items,
                    }));
                }
                0xB3 => {
                    // 聊天室指令：cmd(1) + 總長(2, BE, 含標頭) + Unicode語系(4) + type(2) + 子命令體
                    if src.len() < 3 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                    if !(3..=2048).contains(&len) {
                        self.resync_one_byte(
                            src,
                            "0xB3 ChatCommand 長度前綴異常",
                            &mut resync_budget,
                        )?;
                        continue;
                    }
                    if src.len() < len {
                        return Ok(None);
                    }
                    const HEADER_LEN: usize = 9;
                    if len < HEADER_LEN {
                        warn!("⚠️ 丟棄長度異常的 0xB3 ChatCommand（{} bytes）", len);
                        src.advance(len);
                        continue;
                    }
                    let data = src.split_to(len);
                    let language: [u8; 4] = [data[3], data[4], data[5], data[6]];
                    let command = u16::from_be_bytes([data[7], data[8]]);
                    let body = data[9..].to_vec();
                    debug!(
                        "💬 解析 ChatCommand (0xB3) type=0x{:04X} body={} bytes",
                        command,
                        body.len()
                    );
                    return Ok(Some(UoPacket::ChatCommand {
                        language,
                        command,
                        body,
                    }));
                }
                _ => {
                    // 7.x 客戶端在 0x55 之後會送出本解碼器尚未建模的封包（0x09/0xC8/0xD6…），
                    // 若只丟棄 1 byte，payload 殘留會被誤判為 0x00（104B）/0xF8（106B）而造成串流錯位。
                    // 因此優先依已知長度整包跳過，未知者才退回單 byte 重新對齊。
                    if let Some(&(_, len)) = UNHANDLED_CLIENT_FIXED_LEN
                        .iter()
                        .find(|(id, _)| *id == packet_id)
                    {
                        if src.len() < len {
                            return Ok(None);
                        }
                        debug!(
                            "🔇 略過未實作客戶端封包 0x{:02X}（固定 {} bytes）",
                            packet_id, len
                        );
                        src.advance(len);
                        continue;
                    } else if UNHANDLED_CLIENT_LEN_PREFIXED.contains(&packet_id) {
                        if src.len() < 3 {
                            return Ok(None);
                        }
                        let len = u16::from_be_bytes([src[1], src[2]]) as usize;
                        if !(3..=2048).contains(&len) {
                            self.resync_one_byte(
                                src,
                                "變長客戶端封包長度前綴異常",
                                &mut resync_budget,
                            )?;
                            continue;
                        } else if src.len() < len {
                            return Ok(None);
                        } else {
                            debug!(
                                "🔇 略過未實作變長客戶端封包 0x{:02X}（{} bytes）",
                                packet_id, len
                            );
                            src.advance(len);
                            continue;
                        }
                    } else {
                        self.resync_one_byte(src, "未知封包 ID，無法重新對齊", &mut resync_budget)?;
                        continue;
                    }
                }
            }
        } // loop
    }
}

impl Encoder<UoPacket> for UoCodec {
    type Error = io::Error;

    fn encode(&mut self, item: UoPacket, dst: &mut BytesMut) -> Result<(), Self::Error> {
        match item {
            UoPacket::Seed(seed) => {
                dst.put_u8(0xEF);
                dst.put_u32(seed);
            }
            UoPacket::LoginSeed { seed } => {
                dst.put_u8(0x02);
                dst.put_u32(seed);
            }
            UoPacket::VersionOk => {
                dst.put_u8(0xBD);
                dst.put_u16(0x0003);
            }
            UoPacket::ServerList { servers } => {
                dst.put_u8(0xA8);
                let start_pos = dst.len();
                dst.put_u16(0);
                dst.put_u8(0x5D);
                dst.put_u16(servers.len() as u16);
                for (i, (name, ip, port, timezone)) in servers.iter().enumerate() {
                    dst.put_u16(i as u16);
                    let mut name_b = [0u8; 32];
                    let b = name.as_bytes();
                    name_b[..b.len().min(32)].copy_from_slice(&b[..b.len().min(32)]);
                    dst.put(&name_b[..]);
                    dst.put_u8(100);
                    dst.put_u8(*timezone);
                    dst.put_u32(u32::from_be_bytes(*ip));
                    dst.put_u16(*port);
                }
                let total_len = (dst.len() - start_pos + 1) as u16;
                let len_bytes = total_len.to_be_bytes();
                dst[start_pos..start_pos + 2].copy_from_slice(&len_bytes);
            }
            UoPacket::Relay { ip, port, key } => {
                dst.put_u8(0x8C);
                dst.put(&ip[..]);
                dst.put_u16(port);
                dst.put_u32(key);
            }
            UoPacket::CharactersList => {
                encode_characters_list(&[], dst);
            }
            UoPacket::CharactersListResponse { characters } => {
                encode_characters_list(&characters, dst);
            }
            UoPacket::CharacterListUpdate { characters } => {
                encode_character_list_update(&characters, dst);
            }
            UoPacket::LoginComplete => {
                dst.put_u8(0x55);
            }
            UoPacket::CityList => {
                dst.put_u8(0xAC);
                let start = dst.len();
                dst.put_u16(0);

                struct CityInfo {
                    index: u8,
                    city_cliloc: u32,
                    area_cliloc: u32,
                    x: u16,
                    y: u16,
                    z: i16,
                    map_id: u8,
                }

                const CITIES: [CityInfo; 5] = [
                    CityInfo {
                        index: 0,
                        city_cliloc: 1075055,
                        area_cliloc: 1075055,
                        x: 1495,
                        y: 1629,
                        z: 10,
                        map_id: 0,
                    },
                    CityInfo {
                        index: 1,
                        city_cliloc: 1075058,
                        area_cliloc: 1075058,
                        x: 1495,
                        y: 1629,
                        z: 10,
                        map_id: 0,
                    },
                    CityInfo {
                        index: 2,
                        city_cliloc: 1075060,
                        area_cliloc: 1075060,
                        x: 1495,
                        y: 1629,
                        z: 10,
                        map_id: 0,
                    },
                    CityInfo {
                        index: 3,
                        city_cliloc: 1075061,
                        area_cliloc: 1075061,
                        x: 1495,
                        y: 1629,
                        z: 10,
                        map_id: 0,
                    },
                    CityInfo {
                        index: 4,
                        city_cliloc: 1072554,
                        area_cliloc: 1072554,
                        x: 1495,
                        y: 1629,
                        z: 10,
                        map_id: 0,
                    },
                ];

                dst.put_u8(CITIES.len() as u8);

                for city in &CITIES {
                    dst.put_u8(city.index);
                    dst.put_u32(city.city_cliloc);
                    dst.put_u32(city.area_cliloc);
                    dst.put_u16(city.x);
                    dst.put_u16(city.y);
                    dst.put_i16(city.z);
                    dst.put_u8(city.map_id);
                }

                let total_len = 1u16 + 2 + 1 + CITIES.len() as u16 * 16;
                dst[start..start + 2].copy_from_slice(&total_len.to_be_bytes());
            }
            UoPacket::Ping { seed } => {
                dst.put_u8(0x73);
                dst.put_u8(seed);
            }
            UoPacket::Features => {
                dst.put_u8(0xB9);
                dst.put_u32(FEATURE_FLAGS_0XB9);
            }
            UoPacket::Season { season } => {
                dst.put_u8(0xBC);
                dst.put_u8(season as u8);
                dst.put_u8(0);
            }
            UoPacket::MapIndex { index } => {
                dst.put_u8(0xBF);
                dst.put_u16(6);
                dst.put_u16(0x0008);
                dst.put_u8(index as u8);
            }
            UoPacket::MapIndexes {
                indexes,
                current_map,
            } => {
                const MAP_CONFIGS: [(u16, u16, &[u8]); 6] = [
                    (7168, 4096, b"Felucca\0"),
                    (7168, 4096, b"Trammel\0"),
                    (2304, 1600, b"Ilshenar\0"),
                    (2560, 2048, b"Malas\0"),
                    (1448, 1448, b"Tokuno\0"),
                    (1280, 4096, b"Ter Mur\0"),
                ];
                let count = indexes.len() as u8;
                let mut entries_size = 0u16;
                for idx in &indexes {
                    let (_, _, name) = MAP_CONFIGS[*idx as usize];
                    let raw = 1u16 + 2 + 2 + name.len() as u16;
                    let pad = (4 - (raw % 4)) % 4;
                    entries_size += raw + pad;
                }
                let len = 1 + 2 + 2 + 1 + 1 + entries_size;
                dst.put_u8(0xBF);
                dst.put_u16(len);
                dst.put_u16(0x0008);
                dst.put_u8(current_map);
                dst.put_u8(count);
                for idx in &indexes {
                    let (w, h, name) = MAP_CONFIGS[*idx as usize];
                    let entry_start = dst.len();
                    dst.put_u8(*idx as u8);
                    dst.put_u16(w);
                    dst.put_u16(h);
                    dst.put_slice(name);
                    let entry_size = dst.len() - entry_start;
                    let pad = (4 - (entry_size % 4)) % 4;
                    for _ in 0..pad {
                        dst.put_u8(0);
                    }
                }
            }
            UoPacket::MapLocation {
                serial,
                x,
                y,
                z,
                body_type,
                direction,
                map_width,
                map_height,
            } => {
                dst.put_u8(0x1B);
                dst.put_u32(serial);
                dst.put_u32(0);
                dst.put_u16(body_type);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_u16(z);
                dst.put_u8(direction);
                dst.put_u8(0);
                dst.put_u32(0xFFFFFFFF);
                dst.put_u16(0);
                dst.put_u16(0);
                dst.put_u16(map_width);
                dst.put_u16(map_height);
                dst.put_slice(&[0u8; 6]);
            }
            UoPacket::DisableCompression => {
                dst.put_u8(0xBF);
                dst.put_u16(11);
                dst.put_u16(0x24);
                dst.put_u8(1);
                dst.put_u32(0);
                dst.put_u8(0);
            }
            UoPacket::LoginRejection { reason } => {
                dst.put_u8(0x82);
                dst.put_u8(reason);
            }
            UoPacket::DrawPlayer {
                serial,
                body_type,
                hue,
                status_flags,
                x,
                y,
                direction,
                z,
            } => {
                dst.put_u8(0x20);
                dst.put_u32(serial);
                dst.put_u16(body_type);
                dst.put_u8(0x00);
                dst.put_u16(hue);
                dst.put_u8(status_flags);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_u16(0x0000);
                dst.put_u8(direction);
                dst.put_i8(z);
            }
            UoPacket::MovementReject {
                sequence,
                x,
                y,
                direction,
                z,
            } => {
                dst.put_u8(0x21);
                dst.put_u8(sequence);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_u8(direction);
                dst.put_i8(z);
            }
            UoPacket::MovementAck {
                sequence,
                notoriety,
            } => {
                dst.put_u8(0x22);
                dst.put_u8(sequence);
                dst.put_u8(notoriety);
            }
            UoPacket::UpdateMobile {
                serial,
                body_type,
                x,
                y,
                z,
                direction,
                hue,
                status_flags,
                notoriety,
            } => {
                dst.put_u8(0x77);
                dst.put_u32(serial);
                dst.put_u16(body_type);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_i8(z);
                dst.put_u8(direction);
                dst.put_u16(hue);
                dst.put_u8(status_flags);
                dst.put_u8(notoriety);
            }
            UoPacket::DeleteObject { serial } => {
                dst.put_u8(0x1D);
                dst.put_u32(serial);
            }
            UoPacket::MessageAscii {
                serial,
                body_type,
                speech_type,
                hue,
                font,
                name,
                text,
            } => {
                let text_bytes: Vec<u8> = text
                    .chars()
                    .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                    .take(MAX_SPEECH_CHARS)
                    .collect();
                let total = 44 + text_bytes.len() + 1;
                dst.put_u8(0x1C);
                dst.put_u16(total as u16);
                dst.put_u32(serial);
                dst.put_u16(body_type);
                dst.put_u8(speech_type);
                dst.put_u16(hue);
                dst.put_u16(font);
                put_fixed_ascii(dst, &name, 30);
                dst.put_slice(&text_bytes);
                dst.put_u8(0);
            }
            UoPacket::MessageUnicode {
                serial,
                body_type,
                speech_type,
                hue,
                font,
                language,
                name,
                text,
            } => {
                let units: Vec<u16> = text.encode_utf16().take(MAX_SPEECH_CHARS).collect();
                let total = 48 + units.len() * 2 + 2;
                dst.put_u8(0xAE);
                dst.put_u16(total as u16);
                dst.put_u32(serial);
                dst.put_u16(body_type);
                dst.put_u8(speech_type);
                dst.put_u16(hue);
                dst.put_u16(font);
                put_fixed_ascii(dst, &language, 4);
                put_fixed_ascii(dst, &name, 30);
                for u in units {
                    dst.put_u16(u);
                }
                dst.put_u16(0);
            }
            UoPacket::WorldItem {
                serial,
                item_id,
                amount,
                x,
                y,
                z,
                hue,
                light,
            } => {
                let stacked = amount > 1;
                let has_hue = hue != 0;
                let has_light = light != 0;
                let total = 3
                    + 4
                    + 2
                    + if stacked { 2 } else { 0 }
                    + 2
                    + 2
                    + if has_light { 1 } else { 0 }
                    + 1
                    + if has_hue { 2 } else { 0 };
                dst.put_u8(0x1A);
                dst.put_u16(total as u16);
                dst.put_u32(if stacked {
                    serial | 0x8000_0000
                } else {
                    serial & 0x7FFF_FFFF
                });
                dst.put_u16(item_id & 0x7FFF);
                if stacked {
                    dst.put_u16(amount);
                }
                dst.put_u16((x & 0x7FFF) | if has_light { 0x8000 } else { 0 });
                dst.put_u16((y & 0x3FFF) | if has_hue { 0x8000 } else { 0 });
                if has_light {
                    dst.put_u8(light);
                }
                dst.put_i8(z);
                if has_hue {
                    dst.put_u16(hue);
                }
            }
            UoPacket::Sound {
                serial,
                sound_id,
                x,
                y,
                z,
            } => {
                dst.put_u8(0x54);
                dst.put_u32(serial);
                dst.put_u16(sound_id);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_i8(z);
            }
            UoPacket::GraphicalEffect {
                effect_type,
                from,
                to,
                item_id,
                from_x,
                from_y,
                from_z,
                to_x,
                to_y,
                to_z,
                speed,
                duration,
                fixed_direction,
                explode,
            } => {
                dst.put_u8(0xC0);
                dst.put_u8(effect_type);
                dst.put_u32(from);
                dst.put_u32(to);
                dst.put_u16(item_id);
                dst.put_u16(from_x);
                dst.put_u16(from_y);
                dst.put_i8(from_z);
                dst.put_u16(to_x);
                dst.put_u16(to_y);
                dst.put_i8(to_z);
                dst.put_u8(speed);
                dst.put_u8(duration);
                dst.put_u8(if fixed_direction { 1 } else { 0 });
                dst.put_u8(if explode { 1 } else { 0 });
            }
            UoPacket::CharacterAnimation {
                serial,
                action,
                frame_count,
                repeat_count,
                forward,
                repeat,
                delay,
            } => {
                dst.put_u8(0x6E);
                dst.put_u32(serial);
                dst.put_u16(action);
                dst.put_u16(frame_count);
                dst.put_u16(repeat_count);
                dst.put_u8(if forward { 1 } else { 0 });
                dst.put_u8(if repeat { 1 } else { 0 });
                dst.put_u8(delay);
            }
            UoPacket::NewCharacterAnimation {
                serial,
                action,
                sub_action,
                delay,
            } => {
                dst.put_u8(0xE2);
                dst.put_u32(serial);
                dst.put_u16(action);
                dst.put_u16(sub_action);
                dst.put_u8(delay);
            }
            UoPacket::ContainerOpen { serial, gump_id } => {
                dst.put_u8(0x24);
                dst.put_u32(serial);
                dst.put_u16(gump_id);
                // 高海版本（0x24 為 9 bytes）尾端帶固定 0x007D；封包長度須與 ClassicUO PacketsTable
                // 的 0x24 = 9 對齊，少寫這 2 bytes 會讓後續封包整段錯位、Gump 點擊失效。
                dst.put_u16(0x007D);
            }
            UoPacket::SpellbookContent {
                book_serial,
                item_id,
                scroll_offset,
                content,
            } => {
                // 0xBF 子命令 0x001B：New Spellbook（對齊 ServUO NewSpellbookContent，23 bytes）
                // 版面：sub(2) + 常數 0x0001(2) + book_serial(4) + item_id(2) + scroll_offset(2)
                //       + content(8, little-endian 逐位元組 content >> (i*8))
                dst.put_u8(0xBF);
                dst.put_u16(23);
                dst.put_u16(0x001B);
                dst.put_u16(0x0001);
                dst.put_u32(book_serial);
                dst.put_u16(item_id);
                dst.put_u16(scroll_offset);
                dst.put_slice(&content);
            }
            UoPacket::ClearAbilityIcon { serial } => {
                dst.put_u8(0xBF);
                dst.put_u16(9);
                dst.put_u16(EXTENDED_CMD_CLEAR_ABILITY);
                dst.put_u32(serial);
            }
            UoPacket::QuestArrow {
                active,
                x,
                y,
                serial,
            } => {
                dst.put_u8(0xBA);
                dst.put_u8(u8::from(active));
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_u32(serial);
            }
            UoPacket::AddToContainer(info) => {
                dst.put_u8(0x25);
                info.write_to(dst, 0);
            }
            UoPacket::ContainerContent { items } => {
                let count = items.len().min(u16::MAX as usize);
                let total = 5 + count * 20;
                dst.put_u8(0x3C);
                dst.put_u16(total as u16);
                dst.put_u16(count as u16);
                for (idx, info) in items.iter().take(count).enumerate() {
                    info.write_to(dst, (idx % 256) as u8);
                }
            }
            UoPacket::LiftReject { reason } => {
                dst.put_u8(0x27);
                dst.put_u8(reason);
            }
            UoPacket::UpdateHealth { serial, max_hp, hp } => {
                dst.put_u8(0xA1);
                dst.put_u32(serial);
                dst.put_u16(max_hp);
                dst.put_u16(hp);
            }
            UoPacket::UpdateStamina {
                serial,
                max_stamina,
                stamina,
            } => {
                dst.put_u8(0xA3);
                dst.put_u32(serial);
                dst.put_u16(max_stamina);
                dst.put_u16(stamina);
            }
            UoPacket::UpdateMana {
                serial,
                max_mana,
                mana,
            } => {
                dst.put_u8(0xA2);
                dst.put_u32(serial);
                dst.put_u16(max_mana);
                dst.put_u16(mana);
            }
            UoPacket::BuffIcon {
                buff_type,
                buff_id,
                remaining_seconds,
                cliloc,
                args,
            } => {
                // 版面：opcode(1) + len(2) + type(1) + buff_id(2) [+ remaining(2) + cliloc(4) + args]
                let remove = buff_type == 0x02;
                let args = if remove {
                    &args[..0]
                } else {
                    &args[..args.len().min((u16::MAX as usize) - 12)]
                };
                let total: usize = if remove { 6 } else { 12 + args.len() };
                dst.put_u8(0xDF);
                dst.put_u16(total as u16);
                dst.put_u8(buff_type);
                dst.put_u16(buff_id);
                if !remove {
                    dst.put_u16(remaining_seconds);
                    dst.put_u32(cliloc);
                    dst.put_slice(args);
                }
            }
            UoPacket::StatusInfo {
                serial,
                name,
                hp,
                max_hp,
                female,
                stamina,
                max_stamina,
                mana,
                max_mana,
                strength,
                dexterity,
                intelligence,
                weight,
                max_weight,
                race,
                tithing_points,
            } => {
                dst.put_u8(0x11);
                dst.put_u16(91);
                dst.put_u32(serial);
                put_fixed_ascii(dst, &name, 30);
                dst.put_u16(hp);
                dst.put_u16(max_hp);
                dst.put_u8(0); // 不可改名
                dst.put_u8(0x05); // ML 擴充狀態類型
                dst.put_u8(u8::from(female)); // 性別：0=男, 1=女
                dst.put_u16(strength);
                dst.put_u16(dexterity);
                dst.put_u16(intelligence);
                dst.put_u16(stamina);
                dst.put_u16(max_stamina);
                dst.put_u16(mana);
                dst.put_u16(max_mana);
                dst.put_u32(0); // 金幣
                dst.put_u16(0); // 物理抗性／護甲
                dst.put_u16(weight);
                dst.put_u16(max_weight);
                dst.put_u8(race.min(2) + 1); // 種族：1=Human, 2=Elf, 3=Gargoyle
                dst.put_u16(225); // 屬性上限
                dst.put_u8(0); // 目前跟隨數
                dst.put_u8(5); // 最大跟隨數
                for _ in 0..7 {
                    dst.put_u16(0); // 火/冰/毒/能抗性、幸運、最小/最大傷害
                }
                dst.put_u32(tithing_points); // 奉獻點數 (Tithing points)
            }
            UoPacket::OpenPaperdoll {
                serial,
                text,
                flags,
            } => {
                dst.put_u8(0x88);
                dst.put_u32(serial);
                put_fixed_ascii(dst, &text, 60);
                dst.put_u8(flags);
            }
            UoPacket::DrawObject {
                serial,
                body_type,
                x,
                y,
                z,
                direction,
                hue,
                status_flags,
                notoriety,
                items,
            } => {
                const HEADER_LEN: usize = 19;
                const ITEM_LEN: usize = 9;
                const TERMINATOR_LEN: usize = 4;
                let max_items = (usize::from(u16::MAX) - HEADER_LEN - TERMINATOR_LEN) / ITEM_LEN;
                let count = items.len().min(max_items);
                let total_len = (HEADER_LEN + count * ITEM_LEN + TERMINATOR_LEN) as u16;
                dst.put_u8(0x78);
                dst.put_u16(total_len);
                dst.put_u32(serial);
                dst.put_u16(body_type);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_i8(z);
                dst.put_u8(direction);
                dst.put_u16(hue);
                dst.put_u8(status_flags);
                dst.put_u8(notoriety);
                for equip in items.iter().take(count) {
                    dst.put_u32(equip.serial);
                    dst.put_u16(equip.item_id & 0x7FFF);
                    dst.put_u8(equip.layer);
                    dst.put_u16(equip.hue);
                }
                dst.put_u32(0);
            }
            UoPacket::EquipUpdate {
                item_serial,
                item_id,
                layer,
                parent_serial,
                hue,
            } => {
                dst.put_u8(0x2E);
                dst.put_u32(item_serial);
                dst.put_u16(item_id);
                dst.put_u8(0x00);
                dst.put_u8(layer);
                dst.put_u32(parent_serial);
                dst.put_u16(hue);
            }
            UoPacket::SendSkills { skills } => {
                // 0x3A SendSkills (type 0x02 含 skill cap，每筆 9 bytes，結尾 0x0000)
                const HEADER_LEN: usize = 4;
                const ENTRY_LEN: usize = 9;
                const TERMINATOR_LEN: usize = 2;
                let max_entries = (usize::from(u16::MAX) - HEADER_LEN - TERMINATOR_LEN) / ENTRY_LEN;
                let count = skills.len().min(max_entries);
                let total_len = (HEADER_LEN + count * ENTRY_LEN + TERMINATOR_LEN) as u16;
                dst.put_u8(0x3A);
                dst.put_u16(total_len);
                dst.put_u8(0x02);
                for skill in skills.iter().take(count) {
                    dst.put_u16(skill.skill_id.saturating_add(1));
                    dst.put_u16(skill.value);
                    dst.put_u16(skill.base_value);
                    dst.put_u8(skill.lock.min(2));
                    dst.put_u16(skill.cap);
                }
                dst.put_u16(0x0000);
            }
            UoPacket::WarMode { war } => {
                dst.put_u8(0x72);
                dst.put_u8(u8::from(war));
                dst.put_u8(0x00);
                dst.put_u8(0x32);
                dst.put_u8(0x00);
            }
            UoPacket::CharProfileResponse {
                serial,
                header,
                footer,
                body,
            } => {
                // 對齊 ServUO/ClassicUO：header(ASCII+\0) → footer(UTF-16BE+\0\0) → body(UTF-16BE+\0\0)
                let header_bytes: Vec<u8> = header
                    .chars()
                    .filter(|&c| c != '\0')
                    .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                    .take(255)
                    .collect();
                let footer_units: Vec<u16> = footer
                    .encode_utf16()
                    .filter(|&u| u != 0)
                    .take(MAX_PROFILE_CHARS)
                    .collect();
                let body_units: Vec<u16> = body
                    .encode_utf16()
                    .filter(|&u| u != 0)
                    .take(MAX_PROFILE_CHARS)
                    .collect();

                let total_usize = (1usize + 2 + 4)
                    .checked_add(header_bytes.len())
                    .and_then(|n| n.checked_add(1))
                    .and_then(|n| n.checked_add(footer_units.len().saturating_mul(2)))
                    .and_then(|n| n.checked_add(2))
                    .and_then(|n| n.checked_add(body_units.len().saturating_mul(2)))
                    .and_then(|n| n.checked_add(2));
                let total_len =
                    total_usize
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "0xB8 CharProfileResponse 封包長度超過 u16 上限",
                            )
                        })?;

                dst.put_u8(0xB8);
                dst.put_u16(total_len);
                dst.put_u32(serial);
                dst.put_slice(&header_bytes);
                dst.put_u8(0);
                for u in footer_units {
                    dst.put_u16(u);
                }
                dst.put_u16(0);
                for u in body_units {
                    dst.put_u16(u);
                }
                dst.put_u16(0);
            }
            UoPacket::GenericGump {
                serial,
                gump_id,
                x,
                y,
                layout,
                text_lines,
            } => {
                let layout_bytes: Vec<u8> = layout
                    .chars()
                    .filter(|&c| c != '\0')
                    .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                    .collect();
                let encoded_lines: Vec<Vec<u16>> = text_lines
                    .iter()
                    .map(|line| line.encode_utf16().filter(|&u| u != 0).collect())
                    .collect();

                let overflow_err = || {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "0xB0 GenericGump 封包長度超過 u16 上限",
                    )
                };
                let layout_len = u16::try_from(layout_bytes.len()).map_err(|_| overflow_err())?;
                let line_count = u16::try_from(encoded_lines.len()).map_err(|_| overflow_err())?;
                let mut lines_byte_len = 0usize;
                for line in &encoded_lines {
                    let _ = u16::try_from(line.len()).map_err(|_| overflow_err())?;
                    let char_bytes = line.len().checked_mul(2).ok_or_else(overflow_err)?;
                    let entry_bytes = 2usize.checked_add(char_bytes).ok_or_else(overflow_err)?;
                    lines_byte_len = lines_byte_len
                        .checked_add(entry_bytes)
                        .ok_or_else(overflow_err)?;
                }
                let total_usize = 23usize
                    .checked_add(layout_bytes.len())
                    .and_then(|n| n.checked_add(lines_byte_len))
                    .ok_or_else(overflow_err)?;
                let total_len = u16::try_from(total_usize).map_err(|_| overflow_err())?;

                dst.put_u8(0xB0);
                dst.put_u16(total_len);
                dst.put_u32(serial);
                dst.put_u32(gump_id);
                dst.put_u32(x);
                dst.put_u32(y);
                dst.put_u16(layout_len);
                dst.put_slice(&layout_bytes);
                dst.put_u16(line_count);
                for line in encoded_lines {
                    dst.put_u16(line.len() as u16);
                    for u in line {
                        dst.put_u16(u);
                    }
                }
            }
            UoPacket::HelpRequest => {
                dst.put_u8(0x9B);
                dst.put_bytes(0, 257);
            }
            UoPacket::LogoutConfirm => {
                dst.put_u8(0xD1);
                dst.put_u8(0x01);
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
                // 0x6C 目標光標請求／回應：固定 19 bytes
                dst.put_u8(0x6C);
                dst.put_u8(cursor_target);
                dst.put_u32(cursor_id);
                dst.put_u8(cursor_flags);
                dst.put_u32(target_serial);
                dst.put_u16(x);
                dst.put_u16(y);
                dst.put_i16(z);
                dst.put_u16(graphic);
            }
            UoPacket::ExtendedCommand {
                subcommand,
                payload,
            } => {
                // 0xBF 通用出站編碼：id(1) + total_len(2) + subcommand(2) + payload
                // 組隊（0x0006）等伺服器主動下發的子命令共用此佈局；
                // total_len 依協議包含長度欄位本身，即 5 + payload.len()。
                let total_len = payload
                    .len()
                    .checked_add(5)
                    .and_then(|len| u16::try_from(len).ok())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "0xBF 子命令長度超過 u16")
                    })?;
                dst.put_u8(0xBF);
                dst.put_u16(total_len);
                dst.put_u16(subcommand);
                dst.put_slice(&payload);
            }
            UoPacket::ChatMessage { message_type, body } => {
                // 0xB2 Chat Message：cmd(1) + 總長(2, BE, 含標頭) + message_type(2) + 訊息體
                let total = 5usize.saturating_add(body.len()).min(u16::MAX as usize);
                dst.put_u8(0xB2);
                dst.put_u16(total as u16);
                dst.put_u16(message_type);
                dst.extend_from_slice(&body[..total.saturating_sub(5)]);
            }
            UoPacket::HousePlacementView {
                deed_serial,
                multi_id,
            } => {
                // 0x99 Give Boat/House Placement View：cmd + request=0x01 + deed serial + 12 bytes 補零
                //                  + multi model + 6 bytes 補零，共 26 bytes（POL Packet Docs）
                dst.put_u8(0x99);
                dst.put_u8(0x01);
                dst.put_u32(deed_serial);
                dst.put_bytes(0, 12);
                dst.put_u16(multi_id);
                dst.put_bytes(0, 6);
            }
            UoPacket::GumpResponse {
                serial,
                gump_id,
                button_id,
                switches,
                text_entries,
            } => {
                // 0xB1 Gump 回應：對稱編碼供 round-trip／回放使用
                let encoded_entries: Vec<(u16, Vec<u16>)> = text_entries
                    .iter()
                    .map(|entry| {
                        (
                            entry.text_id,
                            entry.text.encode_utf16().filter(|&u| u != 0).collect(),
                        )
                    })
                    .collect();
                let overflow_err = || {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "0xB1 GumpResponse 封包長度超過 u16 上限",
                    )
                };
                let mut body_len = 16usize; // serial + gump_id + button_id + switch_count
                body_len = body_len
                    .checked_add(switches.len().saturating_mul(4))
                    .ok_or_else(overflow_err)?;
                body_len = body_len.checked_add(4).ok_or_else(overflow_err)?; // text_count
                for (_, units) in &encoded_entries {
                    u16::try_from(units.len()).map_err(|_| overflow_err())?;
                    let entry_bytes = 4usize
                        .checked_add(units.len().checked_mul(2).ok_or_else(overflow_err)?)
                        .ok_or_else(overflow_err)?;
                    body_len = body_len.checked_add(entry_bytes).ok_or_else(overflow_err)?;
                }
                let total_len =
                    u16::try_from(3usize.saturating_add(body_len)).map_err(|_| overflow_err())?;
                dst.put_u8(0xB1);
                dst.put_u16(total_len);
                dst.put_u32(serial);
                dst.put_u32(gump_id);
                dst.put_u32(button_id);
                dst.put_u32(switches.len() as u32);
                for switch in switches {
                    dst.put_u32(switch);
                }
                dst.put_u32(encoded_entries.len() as u32);
                for (text_id, units) in encoded_entries {
                    dst.put_u16(text_id);
                    dst.put_u16(units.len() as u16);
                    for u in units {
                        dst.put_u16(u);
                    }
                }
            }
            UoPacket::SkillLockUpdate {
                kind,
                skill_id,
                lock,
                value,
                base_value,
                cap,
            } => match kind {
                SkillLockUpdateKind::LockChange => {
                    // 入站形式：id(1) + len(2)=6 + skill_id(2) + lock(1)
                    dst.put_u8(0x3A);
                    dst.put_u16(6);
                    dst.put_u16(skill_id.saturating_add(1));
                    dst.put_u8(lock.min(2));
                }
                SkillLockUpdateKind::SingleUpdate => {
                    // 出站形式：id(1) + len(2)=13 + type(0xFF) + skill_id(2) + value(2)
                    //           + base(2) + lock(1) + cap(2)
                    dst.put_u8(0x3A);
                    dst.put_u16(13);
                    dst.put_u8(0xFF);
                    dst.put_u16(skill_id.saturating_add(1));
                    dst.put_u16(value);
                    dst.put_u16(base_value);
                    dst.put_u8(lock.min(2));
                    dst.put_u16(cap);
                }
            },
            UoPacket::OpenBuyWindow {
                container_serial,
                items,
            } => {
                // 0x74 VendorBuyList：id(1)+len(2)+container_serial(4)+count(1)
                //   + 每筆 price(4, i32) + name_len(1) + ascii_desc（無 NUL）
                let item_count = u8::try_from(items.len()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "0x74 物品數超過 u8")
                })?;
                let mut entries: Vec<(i32, u8, &[u8])> = Vec::with_capacity(items.len());
                let mut payload_len = 0usize;
                for it in &items {
                    if !it.desc.is_ascii() || it.desc.as_bytes().contains(&0) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "0x74 商品描述須為無 NUL ASCII 字串",
                        ));
                    }
                    let raw_bytes = it.desc.as_bytes();
                    let desc_bytes = if raw_bytes.len() > usize::from(u8::MAX) {
                        warn!(
                            original_len = raw_bytes.len(),
                            "0x74 商品描述長度超過 u8 上限 (255)，截斷至 255 bytes（orig_len={}）",
                            raw_bytes.len()
                        );
                        &raw_bytes[..usize::from(u8::MAX)]
                    } else {
                        raw_bytes
                    };
                    let name_len = u8::try_from(desc_bytes.len()).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, "0x74 商品描述長度超過 u8")
                    })?;
                    let entry_len = 5usize
                        .checked_add(desc_bytes.len())
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "0x74 條目長度溢位"))?;
                    payload_len = payload_len
                        .checked_add(entry_len)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "0x74 長度溢位"))?;
                    entries.push((it.price, name_len, desc_bytes));
                }
                let total_len = 8usize
                    .checked_add(payload_len)
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "0x74 長度超過 u16")
                    })?;
                dst.put_u8(0x74);
                dst.put_u16(total_len);
                dst.put_u32(container_serial);
                dst.put_u8(item_count);
                for (price, name_len, desc_bytes) in entries {
                    dst.put_i32(price);
                    dst.put_u8(name_len);
                    dst.put_slice(desc_bytes);
                }
            }
            UoPacket::VendorSellList {
                vendor_serial,
                items,
            } => {
                // 0x9E VendorSellList：id(1)+len(2)+vendor_serial(4)+count(2)
                //   + 每筆 serial(4)+graphic(2)+hue(2)+amount(2)+price(2)+nameLen(2)+name(0)
                let mut valid_entries: Vec<(&VendorListEntry, u16)> =
                    Vec::with_capacity(items.len());
                for it in &items {
                    match u16::try_from(it.price) {
                        Ok(price) => valid_entries.push((it, price)),
                        Err(_) => {
                            warn!(
                                item_id = it.item_id,
                                price = it.price,
                                "0x9E VendorSellList 價格超過 u16 上限，略過該筆（item_id={}, price={}）",
                                it.item_id,
                                it.price
                            );
                        }
                    }
                }
                let entry_count = u16::try_from(valid_entries.len()).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "0x9E 物品數超過 u16")
                })?;
                let payload_len = valid_entries.len().checked_mul(14).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "0x9E 物品數過多")
                })?;
                let total_len = 9usize
                    .checked_add(payload_len)
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "0x9E 長度超過 u16")
                    })?;
                dst.put_u8(0x9E);
                dst.put_u16(total_len);
                dst.put_u32(vendor_serial);
                dst.put_u16(entry_count);
                for (it, price) in valid_entries {
                    dst.put_u32(it.item_serial);
                    dst.put_u16(it.item_id);
                    dst.put_u16(0);
                    dst.put_u16(it.amount);
                    dst.put_u16(price);
                    dst.put_u16(0);
                }
            }
            UoPacket::MobileNameResponse { serial, name } => {
                // 0x98 MobileName：id(1) + len(2, 37) + serial(4) + name(30) = 37 bytes
                dst.put_u8(0x98);
                dst.put_u16(37);
                dst.put_u32(serial);
                put_fixed_utf8(dst, &name, 30);
            }
            UoPacket::OplInfo { serial, hash } => {
                // 0xDC OPLInfo：id(1) + serial(4) + hash(4) = 9 bytes
                dst.put_u8(0xDC);
                dst.put_u32(serial);
                dst.put_u32(hash);
            }
            UoPacket::MegaClilocResponse {
                serial,
                hash,
                properties,
            } => {
                // 0xD6 MegaCliloc：header(15) + properties(each: cliloc(4) + len(2) + utf16le) + terminator(4)
                const HEADER_LEN: usize = 15;
                const TERMINATOR_LEN: usize = 4;
                let max_body = usize::from(u16::MAX) - HEADER_LEN - TERMINATOR_LEN;
                let mut encoded_props: Vec<(u32, Vec<u16>)> = Vec::with_capacity(properties.len());
                let mut body_len = 0usize;
                for prop in properties {
                    let remaining = max_body.saturating_sub(body_len);
                    if remaining < 6 {
                        break;
                    }
                    let max_arg_units = (remaining - 6).min(usize::from(u16::MAX)) / 2;
                    let mut units = Vec::with_capacity(prop.arguments.len().min(max_arg_units));
                    for ch in prop
                        .arguments
                        .chars()
                        .filter(|&c| c != '\0' && c != '\r' && c != '\n')
                    {
                        let mut buf = [0u16; 2];
                        let encoded = ch.encode_utf16(&mut buf);
                        if units.len() + encoded.len() > max_arg_units {
                            break;
                        }
                        units.extend_from_slice(encoded);
                    }
                    let entry_len = 6 + units.len() * 2;
                    body_len += entry_len;
                    encoded_props.push((prop.cliloc_id, units));
                }
                let total_len = (HEADER_LEN + body_len + TERMINATOR_LEN) as u16;
                dst.put_u8(0xD6);
                dst.put_u16(total_len);
                dst.put_u16(0x0001);
                dst.put_u32(serial);
                dst.put_u16(0x0000);
                dst.put_u32(hash);
                for (cliloc_id, units) in encoded_props {
                    dst.put_u32(cliloc_id);
                    dst.put_u16((units.len() * 2) as u16);
                    for unit in units {
                        dst.put_u16_le(unit);
                    }
                }
                dst.put_u32(0);
            }
            UoPacket::SecureTrade {
                action,
                serial,
                first_container,
                second_container,
                name,
            } => {
                // 0x6F SecureTrade：id(1) + len(2) + action(1) + serial(4)
                //                  + first_container(4) + second_container(4)
                //                  + has_name(1) + [name(30)]
                let has_name = name.is_some();
                let total_len: u16 = if has_name { 47 } else { 17 };
                dst.put_u8(0x6F);
                dst.put_u16(total_len);
                dst.put_u8(action);
                dst.put_u32(serial);
                dst.put_u32(first_container);
                dst.put_u32(second_container);
                dst.put_u8(u8::from(has_name));
                if let Some(ref partner_name) = name {
                    put_fixed_ascii(dst, partner_name, 30);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// 寫入角色槽位數量與固定 60-byte 槽位區塊（供 `0xA9` 與 `0x86` 共用）
fn encode_character_slots(characters: &[String], dst: &mut BytesMut) {
    // ClassicUO 依 byte 3（slot_count）迴圈讀取 `slot_count * 60` bytes，空槽位（名稱為全 NUL）
    // 由客戶端顯示為可建立新角色的空位。byte 3 必須與後方實際寫入的 60-byte 槽位總數完全一致，
    // 否則客戶端會把殘留的空槽位 NUL 誤讀為後續欄位（如 `0xA9` 的 `city_count = 0`）。
    let slot_count = characters
        .len()
        .max(MAX_CHARACTER_SLOTS)
        .min(u8::MAX as usize);
    dst.put_u8(slot_count as u8);

    for i in 0..slot_count {
        let mut name_buf = [0u8; 30];
        if let Some(name) = characters.get(i) {
            let name_bytes = name.as_bytes();
            let copy_len = name_bytes.len().min(30);
            name_buf[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
        }
        dst.put_slice(&name_buf);
        // 密碼欄固定保留 30 bytes NUL 填補（現有角色與空槽位均為零）
        dst.put_slice(&[0u8; 30]);
    }
}

/// 編碼 `0x86` 刪除角色後的角色列表更新封包（Resend Characters After Delete）
fn encode_character_list_update(characters: &[String], dst: &mut BytesMut) {
    let packet_start = dst.len();
    dst.put_u8(0x86);
    let start_pos = dst.len();
    dst.put_u16(0);

    encode_character_slots(characters, dst);

    let total_len = u16::try_from(dst.len().saturating_sub(packet_start)).unwrap_or(u16::MAX);
    if let Some(len_slot) = dst.get_mut(start_pos..start_pos + 2) {
        len_slot.copy_from_slice(&total_len.to_be_bytes());
    }
}

/// 編碼 `0xA9` 角色與起始城市清單封包（供 `CharactersList` 與 `CharactersListResponse` 共用）
fn encode_characters_list(characters: &[String], dst: &mut BytesMut) {
    let packet_start = dst.len();
    dst.put_u8(0xA9);
    let start_pos = dst.len();
    dst.put_u16(0);

    encode_character_slots(characters, dst);

    struct CityEntry {
        index: u8,
        name: &'static str,
        building: &'static str,
        cliloc: u32,
        x: u32,
        y: u32,
        z: u32,
        map_id: u32,
    }

    let cities = [
        CityEntry {
            index: 0,
            name: "Yew",
            building: "The Yew Crypt",
            cliloc: 1075075,
            x: 567,
            y: 982,
            z: 0,
            map_id: 0,
        },
        CityEntry {
            index: 1,
            name: "Minoc",
            building: "The Miners' City",
            cliloc: 1075073,
            x: 2476,
            y: 413,
            z: 0,
            map_id: 0,
        },
        CityEntry {
            index: 2,
            name: "Britain",
            building: "Castle Britannia",
            cliloc: 1075074,
            x: 1496,
            y: 1628,
            z: 10,
            map_id: 0,
        },
        CityEntry {
            index: 3,
            name: "Moonglow",
            building: "City of the Moon",
            cliloc: 1075078,
            x: 4408,
            y: 1168,
            z: 0,
            map_id: 0,
        },
        CityEntry {
            index: 4,
            name: "Heartwood",
            building: "The Refuge of the Elves",
            cliloc: 1075529,
            x: 6984,
            y: 337,
            z: 0,
            map_id: 1,
        },
        CityEntry {
            index: 5,
            name: "Ter Mur",
            building: "Gargoyle City",
            cliloc: 1076156,
            x: 849,
            y: 3514,
            z: 0,
            map_id: 5,
        },
    ];

    dst.put_u8(cities.len() as u8);

    for city in &cities {
        dst.put_u8(city.index);
        let mut name_buf = [0u8; 32];
        let nb = city.name.as_bytes();
        name_buf[..nb.len().min(32)].copy_from_slice(&nb[..nb.len().min(32)]);
        dst.put(&name_buf[..]);
        let mut bld_buf = [0u8; 32];
        let bb = city.building.as_bytes();
        bld_buf[..bb.len().min(32)].copy_from_slice(&bb[..bb.len().min(32)]);
        dst.put(&bld_buf[..]);
        dst.put_u32(city.x);
        dst.put_u32(city.y);
        dst.put_u32(city.z);
        dst.put_u32(city.map_id);
        dst.put_u32(city.cliloc);
        dst.put_u32(0);
    }

    dst.put_u32(CHARACTER_LIST_FLAGS_0XA9);

    let total_len = u16::try_from(dst.len().saturating_sub(packet_start)).unwrap_or(u16::MAX);
    if let Some(len_slot) = dst.get_mut(start_pos..start_pos + 2) {
        len_slot.copy_from_slice(&total_len.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::BytesMut;

    #[test]
    fn test_decode_attack_packet() {
        let mut codec = UoCodec::new();
        let mut src = BytesMut::new();

        // 構建攻擊封包: 0x05 + 目標序列號 0x12345678
        src.extend_from_slice(&[0x05, 0x12, 0x34, 0x56, 0x78]);

        // 解碼前需要設置 has_received_seed = true，因為攻擊封包在握手後
        codec.has_received_seed = true;

        let result = codec.decode(&mut src);
        assert!(result.is_ok());
        let packet = result.unwrap();
        assert!(packet.is_some());
        if let Some(UoPacket::Attack { target_serial }) = packet {
            assert_eq!(target_serial, 0x12345678);
        } else {
            panic!("解碼結果不是 Attack 封包");
        }
    }

    #[test]
    fn test_decode_attack_packet_insufficient_data() {
        let mut codec = UoCodec::new();
        let mut src = BytesMut::new();

        // 只有封包 ID，沒有足夠的數據
        src.extend_from_slice(&[0x05, 0x12, 0x34]);

        codec.has_received_seed = true;

        let result = codec.decode(&mut src);
        assert!(result.is_ok());
        let packet = result.unwrap();
        assert!(packet.is_none()); // 應該返回 None，等待更多數據
    }

    #[test]
    fn test_decode_0xb3_chat_command_full_fields() {
        let mut codec = UoCodec::new();
        let mut src = BytesMut::new();
        // 0xB3 Chat Text：len=11、lang=ENU\0、type=0x0061、body=[0x00,0x00]
        src.extend_from_slice(&[
            0xB3, 0x00, 0x0B, b'E', b'N', b'U', 0x00, 0x00, 0x61, 0x00, 0x41,
        ]);
        codec.has_received_seed = true;

        let packet = codec
            .decode(&mut src)
            .expect("0xB3 ChatCommand 解碼不應失敗")
            .expect("應解出一筆 ChatCommand");
        match packet {
            UoPacket::ChatCommand {
                language,
                command,
                body,
            } => {
                assert_eq!(language, *b"ENU\0");
                assert_eq!(command, 0x61);
                // body 為 type(2) 之後的殘餘：0x00 0x41
                assert_eq!(body, vec![0x00, 0x41]);
            }
            other => panic!("解碼結果不是 ChatCommand: {:?}", other),
        }
        assert!(src.is_empty(), "解碼後緩衝區應清空");
    }

    #[test]
    fn test_decode_0xb3_chat_command_waits_for_full_packet() {
        let mut codec = UoCodec::new();
        let mut src = BytesMut::new();
        // 僅放前 5 bytes，封包未完整
        src.extend_from_slice(&[0xB3, 0x00, 0x0B, b'E', b'N']);
        codec.has_received_seed = true;

        let result = codec.decode(&mut src);
        assert!(result.is_ok());
        assert!(result.expect("decode 應回 Ok").is_none());
        assert_eq!(src.len(), 5, "未完整封包不應消耗緩衝區");
    }

    #[test]
    fn test_decode_0xb3_chat_command_drops_short_header() {
        let mut codec = UoCodec::new();
        let mut src = BytesMut::new();
        // len=8 < HEADER_LEN(9)，該包應整包跳過
        src.extend_from_slice(&[0xB3, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00]);
        codec.has_received_seed = true;

        let result = codec.decode(&mut src);
        assert!(result.is_ok());
        assert!(result.expect("decode 應回 Ok").is_none());
        assert!(src.is_empty(), "過短標頭封包應被整包丟棄");
    }

    #[test]
    fn test_encode_0xb2_chat_message_length_prefix() {
        let mut codec = UoCodec::new();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::ChatMessage {
                    message_type: 0x03E8,
                    body: vec![0x00, 0x30],
                },
                &mut dst,
            )
            .expect("0xB2 ChatMessage 編碼不應失敗");
        assert_eq!(dst.as_ref(), &[0xB2, 0x00, 0x07, 0x03, 0xE8, 0x00, 0x30]);
    }

    #[test]
    fn test_encode_0x99_house_placement_view_layout() {
        let mut codec = UoCodec::new();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::HousePlacementView {
                    deed_serial: 0x1234_5678,
                    multi_id: 0x015E,
                },
                &mut dst,
            )
            .expect("0x99 HousePlacementView 編碼不應失敗");

        let mut expected = vec![0x99, 0x01, 0x12, 0x34, 0x56, 0x78];
        expected.extend_from_slice(&[0u8; 12]);
        expected.extend_from_slice(&[0x01, 0x5E]);
        expected.extend_from_slice(&[0u8; 6]);

        assert_eq!(dst.len(), 26, "0x99 放置視圖封包應為 26 bytes");
        assert_eq!(dst.as_ref(), expected.as_slice());
    }

    #[test]
    fn test_encode_0xbf_0x1b_new_spellbook_layout() {
        let mut codec = UoCodec::new();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::SpellbookContent {
                    book_serial: 0x4000_1234,
                    item_id: 0x0EFA,
                    scroll_offset: 1,
                    // 僅收錄法術 1（bit 0）：ServUO wire 序為 little-endian。
                    content: [0x01, 0, 0, 0, 0, 0, 0, 0],
                },
                &mut dst,
            )
            .expect("0xBF NewSpellbook 編碼不應失敗");

        let mut expected = vec![0xBF, 0x00, 0x17, 0x00, 0x1B, 0x00, 0x01];
        expected.extend_from_slice(&0x4000_1234u32.to_be_bytes());
        expected.extend_from_slice(&0x0EFAu16.to_be_bytes());
        expected.extend_from_slice(&1u16.to_be_bytes());
        expected.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);

        assert_eq!(
            dst.len(),
            23,
            "0xBF 0x1B NewSpellbook 總長必須為 23 bytes（0x17）"
        );
        assert_eq!(dst.as_ref(), expected.as_slice());
        // 長度欄位必須等於實際寫出位元組數，否則殘留位元組會使 ClassicUO 停止解析封包。
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]), 23);
    }

    #[test]
    fn test_decode_0x99_client_packet_skipped_cleanly() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let mut src = BytesMut::new();

        // 客戶端回報的 0x99（request=0x00），後 24 bytes 內容未建模，任意填滿
        let mut client_packet = vec![0x99, 0x00];
        client_packet.extend_from_slice(&[0xAA; 24]);
        assert_eq!(client_packet.len(), 26);
        src.extend_from_slice(&client_packet);

        let first = codec.decode(&mut src);
        assert!(first.is_ok());
        assert!(
            first.expect("decode 應回 Ok").is_none(),
            "客戶端 0x99 應被整包略過"
        );
        assert!(
            src.is_empty(),
            "0x99 應恰好吃掉 26 bytes，不得殘留或吞掉後續"
        );

        // 0x99 之後的 0x73 Ping 必須仍能正常解析
        src.extend_from_slice(&[0x73, 0x42]);
        let second = codec.decode(&mut src);
        assert!(second.is_ok());
        assert!(matches!(
            second.expect("decode 應回 Ok"),
            Some(UoPacket::Ping { seed: 0x42 })
        ));
        assert!(src.is_empty(), "Ping 應完整消耗緩衝區");
    }

    #[test]
    fn test_encode_characters_list() {
        let mut dst = BytesMut::new();
        let mut codec = UoCodec::new();

        let packet = UoPacket::CharactersList;

        let result = codec.encode(packet, &mut dst);
        assert!(result.is_ok());

        let expected_len = 1 + 2 + 1 + MAX_CHARACTER_SLOTS * 60 + 1 + 6 * 89 + 4;
        assert_eq!(dst.len(), expected_len, "0xA9 packet total length mismatch");

        assert_eq!(dst[0], 0xA9, "Packet ID must be 0xA9");

        let total_len = u16::from_be_bytes([dst[1], dst[2]]);
        assert_eq!(
            total_len as usize,
            dst.len(),
            "Length field must match actual packet size"
        );

        let slot_count = dst[3];
        assert_eq!(
            slot_count as usize, MAX_CHARACTER_SLOTS,
            "0xA9 byte 3 必須等於實際寫入的槽位總數（{}），避免 ClassicUO 把空槽 NUL 誤讀為 city_count=0",
            MAX_CHARACTER_SLOTS
        );

        // 無角色時，所有槽位的名稱與密碼皆應全為 NUL
        for i in 0..MAX_CHARACTER_SLOTS {
            let off = 4 + i * 60;
            assert!(
                dst[off..off + 30].iter().all(|&b| b == 0),
                "槽位 {} 名稱應全為 NUL",
                i
            );
            assert!(
                dst[off + 30..off + 60].iter().all(|&b| b == 0),
                "槽位 {} 密碼應全為 NUL",
                i
            );
        }

        let city_count = dst[4 + (slot_count as usize) * 60];
        assert_eq!(city_count, 6, "City count should be 6");

        let city_start = 4 + (slot_count as usize) * 60 + 1;
        let city_size = 89usize;
        for i in 0..6 {
            let off = city_start + i * city_size;
            assert_eq!(dst[off], i as u8, "City {} index mismatch", i);
            let name_end = off + 1 + 32;
            let name_bytes = &dst[off + 1..name_end];
            let name_len = name_bytes.iter().position(|&b| b == 0).unwrap_or(32);
            assert!(name_len > 0, "City {} name should not be empty", i);
            let bld_start = name_end;
            let bld_end = bld_start + 32;
            let bld_len = dst[bld_start..bld_end]
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(32);
            assert!(bld_len > 0, "City {} building should not be empty", i);
            let field_start = bld_end;
            assert_eq!(
                field_start + 24,
                off + city_size,
                "City {} field layout mismatch",
                i
            );
            let cliloc = u32::from_be_bytes([
                dst[field_start + 16],
                dst[field_start + 17],
                dst[field_start + 18],
                dst[field_start + 19],
            ]);
            assert_ne!(cliloc, 0, "City {} cliloc must not be 0", i);
        }

        let flags_off = city_start + 6 * city_size;
        let flags = u32::from_be_bytes([
            dst[flags_off],
            dst[flags_off + 1],
            dst[flags_off + 2],
            dst[flags_off + 3],
        ]);
        assert_eq!(
            flags, CHARACTER_LIST_FLAGS_0XA9,
            "0xA9 結尾應使用專屬 CharacterListFlags"
        );
        // 驗證 CharacterListFlags：ContextMenus(0x08)、AOS(0x20)、6th(0x40)、SE(0x80)、ML(0x100)、7th(0x1000) 開啟
        assert_ne!(flags & 0x0008, 0, "ContextMenus flag should be set");
        assert_ne!(flags & 0x0020, 0, "AOS flag should be set");
        assert_ne!(flags & 0x0040, 0, "SixthCharacterSlot flag should be set");
        assert_ne!(flags & 0x0080, 0, "SE flag should be set");
        assert_ne!(flags & 0x0100, 0, "ML flag should be set");
        assert_ne!(flags & 0x1000, 0, "SeventhCharacterSlot flag should be set");
        // 必須排除單角／槽位限制位元，否則 ClassicUO 會鎖住建立第二個角色
        assert_eq!(flags & 0x0002, 0, "OverwriteConfigButton must be clear");
        assert_eq!(flags & 0x0004, 0, "OneCharacterSlot must be clear");
        assert_eq!(flags & 0x0010, 0, "SlotLimit must be clear");
    }

    #[test]
    fn test_encode_characters_list_response_with_characters() {
        let mut dst = BytesMut::new();
        let mut codec = UoCodec::new();

        let packet = UoPacket::CharactersListResponse {
            characters: vec!["Arthur".to_string(), "Merlin".to_string()],
        };

        let result = codec.encode(packet, &mut dst);
        assert!(result.is_ok());

        let expected_len = 1 + 2 + 1 + MAX_CHARACTER_SLOTS * 60 + 1 + 6 * 89 + 4;
        assert_eq!(dst.len(), expected_len, "0xA9 含角色清單總長度不符");
        assert_eq!(dst[0], 0xA9);

        let total_len = u16::from_be_bytes([dst[1], dst[2]]);
        assert_eq!(total_len as usize, dst.len());
        assert_eq!(
            dst[3] as usize, MAX_CHARACTER_SLOTS,
            "0xA9 byte 3 應等於實際寫入的槽位總數（{}）",
            MAX_CHARACTER_SLOTS
        );

        // 現有 2 位角色之後的空槽位名稱與密碼須全為 NUL
        for i in 2..MAX_CHARACTER_SLOTS {
            let off = 4 + i * 60;
            assert!(
                dst[off..off + 60].iter().all(|&b| b == 0),
                "空槽位 {} 應全為 NUL",
                i
            );
        }

        let slot0_name = String::from_utf8_lossy(&dst[4..34])
            .trim_matches('\0')
            .to_string();
        assert_eq!(slot0_name, "Arthur");
        assert!(
            dst[34..64].iter().all(|&b| b == 0),
            "slot 0 密碼欄應全為 NUL"
        );

        let slot1_name = String::from_utf8_lossy(&dst[64..94])
            .trim_matches('\0')
            .to_string();
        assert_eq!(slot1_name, "Merlin");
        assert!(
            dst[94..124].iter().all(|&b| b == 0),
            "slot 1 密碼欄應全為 NUL"
        );

        let city_count_off = 4 + MAX_CHARACTER_SLOTS * 60;
        assert_eq!(dst[city_count_off], 6, "城市數量應維持為 6");

        let flags_off = city_count_off + 1 + 6 * 89;
        let flags = u32::from_be_bytes([
            dst[flags_off],
            dst[flags_off + 1],
            dst[flags_off + 2],
            dst[flags_off + 3],
        ]);
        assert_eq!(flags, CHARACTER_LIST_FLAGS_0XA9);
    }

    #[test]
    fn test_encode_character_list_update_0x86() {
        let mut codec = UoCodec::new();
        let expected_len = 1 + 2 + 1 + MAX_CHARACTER_SLOTS * 60;

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::CharacterListUpdate {
                    characters: vec!["Merlin".to_string()],
                },
                &mut dst,
            )
            .expect("編碼 0x86 失敗");

        assert_eq!(dst[0], 0x86);
        assert_eq!(dst.len(), expected_len);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, expected_len);
        assert_eq!(dst[3] as usize, MAX_CHARACTER_SLOTS);
        let slot0_name = String::from_utf8_lossy(&dst[4..34])
            .trim_matches('\0')
            .to_string();
        assert_eq!(slot0_name, "Merlin");
        assert!(dst[34..64].iter().all(|&b| b == 0));
        for i in 1..MAX_CHARACTER_SLOTS {
            let off = 4 + i * 60;
            assert!(
                dst[off..off + 60].iter().all(|&b| b == 0),
                "0x86 空槽位 {} 應全為 NUL",
                i
            );
        }

        let mut empty_dst = BytesMut::new();
        codec
            .encode(
                UoPacket::CharacterListUpdate {
                    characters: Vec::new(),
                },
                &mut empty_dst,
            )
            .expect("編碼空 0x86 失敗");

        assert_eq!(empty_dst[0], 0x86);
        assert_eq!(empty_dst.len(), expected_len);
        assert_eq!(
            u16::from_be_bytes([empty_dst[1], empty_dst[2]]) as usize,
            expected_len
        );
        assert_eq!(empty_dst[3] as usize, MAX_CHARACTER_SLOTS);
        for i in 0..MAX_CHARACTER_SLOTS {
            let off = 4 + i * 60;
            assert!(
                empty_dst[off..off + 60].iter().all(|&b| b == 0),
                "空 0x86 槽位 {} 應全為 NUL",
                i
            );
        }
    }

    #[test]
    fn test_decode_delete_character_packet() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        let mut src = BytesMut::new();
        let mut packet = [0u8; 39];
        packet[0] = 0x83;
        packet[1..1 + 6].copy_from_slice(b"Arthur");
        packet[31..35].copy_from_slice(&2u32.to_be_bytes()); // char_index (u32 BE)
        packet[35..39].copy_from_slice(&[192, 168, 1, 10]); // client_ip
        src.extend_from_slice(&packet);

        let result = codec.decode(&mut src);
        assert!(result.is_ok(), "0x83 解碼不應失敗");
        match result.unwrap() {
            Some(UoPacket::DeleteCharacter {
                char_name,
                slot_index,
                client_ip,
            }) => {
                assert_eq!(char_name, "Arthur");
                assert_eq!(slot_index, 2);
                assert_eq!(client_ip, [192, 168, 1, 10]);
            }
            other => panic!("解碼結果不是 DeleteCharacter：{:?}", other),
        }
        assert!(src.is_empty(), "完整 0x83 封包應被全部消耗");

        // ClassicUO 刪除第 2 位角色（slot=1）且密碼欄為空時：必須正確解出 slot_index=1 與 IP
        let mut packet2 = [0u8; 39];
        packet2[0] = 0x83;
        packet2[31..35].copy_from_slice(&1u32.to_be_bytes());
        packet2[35..39].copy_from_slice(&[127, 0, 0, 1]);
        src.extend_from_slice(&packet2);

        match codec.decode(&mut src).expect("0x83 第二筆解碼不應失敗") {
            Some(UoPacket::DeleteCharacter {
                char_name,
                slot_index,
                client_ip,
            }) => {
                assert_eq!(char_name, "");
                assert_eq!(slot_index, 1);
                assert_eq!(client_ip, [127, 0, 0, 1]);
            }
            other => panic!("解碼結果不是 DeleteCharacter：{:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn test_decode_delete_character_packet_insufficient_data() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        let mut src = BytesMut::new();
        src.extend_from_slice(&[0x83, b'A', b'r', b't', b'h', b'u', b'r']);

        let result = codec.decode(&mut src);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none(), "不足 39 bytes 應等待更多資料");
        assert_eq!(src.len(), 7, "不足資料時不應消耗任何位元組");
    }

    #[test]
    fn test_encode_city_list() {
        let mut dst = BytesMut::new();
        let mut codec = UoCodec::new();

        let packet = UoPacket::CityList;

        let result = codec.encode(packet, &mut dst);
        assert!(result.is_ok());

        assert_eq!(dst[0], 0xAC, "Packet ID must be 0xAC");

        let total_len = u16::from_be_bytes([dst[1], dst[2]]);
        assert_eq!(
            total_len as usize,
            dst.len(),
            "Length field must match actual packet size"
        );

        let city_count = dst[3];
        assert_eq!(city_count, 5, "City count should be 5");

        let city_size = 16usize;
        assert_eq!(
            dst.len(),
            1 + 2 + 1 + 5 * city_size,
            "0xAC packet total length mismatch"
        );

        let expected: [(u32, u32, u16, u16, i16, u8); 5] = [
            (1075055, 1075055, 1495, 1629, 10, 0),
            (1075058, 1075058, 1495, 1629, 10, 0),
            (1075060, 1075060, 1495, 1629, 10, 0),
            (1075061, 1075061, 1495, 1629, 10, 0),
            (1072554, 1072554, 1495, 1629, 10, 0),
        ];

        for i in 0..5 {
            let off = 4 + i * city_size;
            assert_eq!(dst[off], i as u8, "City {} index mismatch", i);

            let city_cliloc = u32::from_be_bytes(dst[off + 1..off + 5].try_into().unwrap());
            assert_eq!(
                city_cliloc, expected[i].0,
                "City {} city_cliloc mismatch",
                i
            );

            let area_cliloc = u32::from_be_bytes(dst[off + 5..off + 9].try_into().unwrap());
            assert_eq!(
                area_cliloc, expected[i].1,
                "City {} area_cliloc mismatch",
                i
            );

            let x = u16::from_be_bytes(dst[off + 9..off + 11].try_into().unwrap());
            assert_eq!(x, expected[i].2, "City {} X mismatch", i);

            let y = u16::from_be_bytes(dst[off + 11..off + 13].try_into().unwrap());
            assert_eq!(y, expected[i].3, "City {} Y mismatch", i);

            let z = i16::from_be_bytes(dst[off + 13..off + 15].try_into().unwrap());
            assert_eq!(z, expected[i].4, "City {} Z mismatch", i);

            assert_eq!(dst[off + 15], expected[i].5, "City {} map_id mismatch", i);
        }
    }

    #[test]
    fn test_decode_player_move_0x02() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        // 7.x 移動請求固定 7 bytes：id + direction + sequence + fastwalk(4)
        let mut src = BytesMut::from(&[0x02u8, 0x82, 0x1A, 0x00, 0x00, 0x00, 0x00][..]);

        let packet = codec
            .decode(&mut src)
            .expect("解碼 0x02 不應失敗")
            .expect("應解析出 PlayerMove 封包");
        assert!(matches!(
            packet,
            UoPacket::PlayerMove {
                direction: 0x82,
                sequence: 0x1A
            }
        ));
        assert!(src.is_empty());
    }

    #[test]
    fn test_decode_player_move_0x02_waits_for_seven_bytes() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let mut src = BytesMut::from(&[0x02u8, 0x82, 0x1A][..]);

        let packet = codec.decode(&mut src).expect("解碼不應失敗");
        assert!(packet.is_none(), "不足 7 bytes 時不得提前解析");
        assert_eq!(src.len(), 3, "等待期間不得消耗緩衝區");
    }

    #[test]
    fn test_encode_in_game_and_movement_packets() {
        let mut codec = UoCodec::new();

        // 0x20 DrawPlayer (19 bytes)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::DrawPlayer {
                    serial: 0x0000_0123,
                    body_type: 400,
                    hue: 0x83EA,
                    status_flags: 0x00,
                    x: 1496,
                    y: 1628,
                    direction: 0x82,
                    z: -5,
                },
                &mut dst,
            )
            .expect("編碼 0x20 應成功");
        assert_eq!(dst.len(), 19);
        assert_eq!(dst[0], 0x20);
        assert_eq!(&dst[1..5], &0x0000_0123u32.to_be_bytes());
        assert_eq!(&dst[5..7], &400u16.to_be_bytes());
        assert_eq!(dst[7], 0x00);
        assert_eq!(&dst[8..10], &0x83EAu16.to_be_bytes());
        assert_eq!(dst[10], 0x00);
        assert_eq!(&dst[11..13], &1496u16.to_be_bytes());
        assert_eq!(&dst[13..15], &1628u16.to_be_bytes());
        assert_eq!(&dst[15..17], &0u16.to_be_bytes());
        assert_eq!(dst[17], 0x82);
        assert_eq!(dst[18] as i8, -5);

        // 0x21 MovementReject (8 bytes)
        dst.clear();
        codec
            .encode(
                UoPacket::MovementReject {
                    sequence: 7,
                    x: 1496,
                    y: 1628,
                    direction: 2,
                    z: 10,
                },
                &mut dst,
            )
            .expect("編碼 0x21 應成功");
        assert_eq!(dst.len(), 8);
        assert_eq!(dst[0], 0x21);
        assert_eq!(dst[1], 7);
        assert_eq!(&dst[2..4], &1496u16.to_be_bytes());
        assert_eq!(&dst[4..6], &1628u16.to_be_bytes());
        assert_eq!(dst[6], 2);
        assert_eq!(dst[7] as i8, 10);

        // 0x22 MovementAck (3 bytes)
        dst.clear();
        codec
            .encode(
                UoPacket::MovementAck {
                    sequence: 7,
                    notoriety: 1,
                },
                &mut dst,
            )
            .expect("編碼 0x22 應成功");
        assert_eq!(dst.as_ref(), &[0x22, 7, 1]);

        // 0x77 UpdateMobile (17 bytes)
        dst.clear();
        codec
            .encode(
                UoPacket::UpdateMobile {
                    serial: 0x0000_0456,
                    body_type: 400,
                    x: 1500,
                    y: 1630,
                    z: 10,
                    direction: 4,
                    hue: 0x83EA,
                    status_flags: 0x00,
                    notoriety: 0x01,
                },
                &mut dst,
            )
            .expect("編碼 0x77 應成功");
        assert_eq!(dst.len(), 17);
        assert_eq!(dst[0], 0x77);
        assert_eq!(&dst[1..5], &0x0000_0456u32.to_be_bytes());
        assert_eq!(&dst[5..7], &400u16.to_be_bytes());
        assert_eq!(&dst[7..9], &1500u16.to_be_bytes());
        assert_eq!(&dst[9..11], &1630u16.to_be_bytes());
        assert_eq!(dst[11] as i8, 10);
        assert_eq!(dst[12], 4);
        assert_eq!(&dst[13..15], &0x83EAu16.to_be_bytes());
        assert_eq!(dst[15], 0x00);
        assert_eq!(dst[16], 0x01);

        // 0x1D DeleteObject (5 bytes)
        dst.clear();
        codec
            .encode(
                UoPacket::DeleteObject {
                    serial: 0x0000_0456,
                },
                &mut dst,
            )
            .expect("編碼 0x1D 應成功");
        assert_eq!(dst.as_ref(), &[0x1D, 0x00, 0x00, 0x04, 0x56]);

        // 0x1B MapLocation (37 bytes) & 0x55 LoginComplete (1 byte)
        dst.clear();
        codec
            .encode(
                UoPacket::MapLocation {
                    serial: 1,
                    x: 1496,
                    y: 1628,
                    z: 10,
                    body_type: 400,
                    direction: 0,
                    map_width: 7168,
                    map_height: 4096,
                },
                &mut dst,
            )
            .expect("編碼 0x1B 應成功");
        assert_eq!(dst.len(), 37);
        assert_eq!(dst[0], 0x1B);

        dst.clear();
        codec
            .encode(UoPacket::LoginComplete, &mut dst)
            .expect("編碼 0x55 應成功");
        assert_eq!(dst.as_ref(), &[0x55]);
    }

    /// 建立一個完整 104 bytes 的 0x00 CreateCharacter（ClassicUO 固定長度，無前綴長度欄位）。
    fn build_0x00_create_character(name: &str, city_index: u8, race: u8) -> Vec<u8> {
        let mut pkt = vec![0u8; 104];
        pkt[0] = 0x00;
        pkt[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());
        pkt[5..9].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        let name_bytes = name.as_bytes();
        pkt[10..10 + name_bytes.len().min(30)]
            .copy_from_slice(&name_bytes[..name_bytes.len().min(30)]);
        pkt[70] = race;
        pkt[90..92].copy_from_slice(&(city_index as u16).to_be_bytes());
        pkt
    }

    #[test]
    fn test_decode_0x00_create_character() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        let mut src = BytesMut::from(build_0x00_create_character("Runner", 2, 0).as_slice());

        let packet = codec.decode(&mut src).expect("解碼不應失敗");
        assert!(
            matches!(packet, Some(UoPacket::CreateCharacter { ref name, .. }) if name == "Runner")
        );
        assert_eq!(src.len(), 0, "固定 104 bytes 應整包消耗");
    }

    #[test]
    fn test_decode_0x00_create_character_insufficient_data_waits() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        // 僅 50 bytes：不足 104 bytes 時不得提前解析，也不得消耗緩衝區
        let mut src = BytesMut::from(&build_0x00_create_character("Runner", 2, 0)[..50]);
        let before = src.len();

        let packet = codec.decode(&mut src).expect("解碼不應失敗");
        assert!(packet.is_none());
        assert_eq!(src.len(), before, "不足長度時不得消耗任何緩衝區");
    }

    #[test]
    fn test_decode_0x00_create_character_rejects_misaligned_stream() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        // 前面加入 3 bytes 偽資料（例如殘留的 0x02 移動封包片段），使 0x00 不位於緩衝區開頭
        let prefix = build_0x00_create_character("Runner", 2, 0);
        let mut src = BytesMut::from(&[0xDE, 0xAD, 0xBE][..]);
        src.extend_from_slice(&prefix);

        let packet = codec.decode(&mut src).expect("解碼不應失敗");
        // 偽資料會被 _ 分支逐 byte 丟棄，直到 0x00 到達緩衝區開頭；首輪即完整解析出 CreateCharacter，不得誤判
        match packet {
            Some(UoPacket::CreateCharacter { name, .. }) => assert_eq!(name, "Runner"),
            other => panic!("預期 CreateCharacter(Runner)，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn test_decode_in_game_sequence_not_misread_as_create_character() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        // 進遊戲後客戶端可能連續送出固定長度封包（0x02 移動、0x05 攻擊、0x73 Ping）。
        // 確認各封包被整包消耗、不會吞下後續封包，也誤不成 0x00 CreateCharacter。
        let mut src = BytesMut::new();
        // 0x02 PlayerMove (7 bytes): id + direction + sequence + fastwalk(4)
        src.extend_from_slice(&[0x02u8, 0x82, 0x1A, 0x00, 0x00, 0x00, 0x00]);
        // 0x05 Attack (5 bytes): id + target_serial(4)
        src.extend_from_slice(&[0x05u8, 0x00, 0x00, 0x12, 0x34]);
        // 0x73 Ping (2 bytes): id + seed（現由專屬 arm 解析為 UoPacket::Ping）
        src.extend_from_slice(&[0x73u8, 0x42]);

        let p1 = codec
            .decode(&mut src)
            .expect("解碼不應失敗")
            .expect("應有 0x02");
        assert!(matches!(
            p1,
            UoPacket::PlayerMove {
                direction: 0x82,
                sequence: 0x1A
            }
        ));

        let p2 = codec
            .decode(&mut src)
            .expect("解碼不應失敗")
            .expect("應有 0x05");
        assert!(matches!(
            p2,
            UoPacket::Attack {
                target_serial: 0x1234
            }
        ));

        let p3 = codec
            .decode(&mut src)
            .expect("解碼不應失敗")
            .expect("應有 0x73");
        assert!(matches!(p3, UoPacket::Ping { seed: 0x42 }));

        assert_eq!(
            src.len(),
            0,
            "所有封包應被整包消耗完畢，不得殘留，且不得誤判為 0x00"
        );
    }
}

#[cfg(test)]
mod login_sequence_codec_tests {
    use super::*;
    use bytes::BytesMut;

    fn seed_ready_codec() -> UoCodec {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        codec
    }

    fn encode_one(packet: UoPacket) -> BytesMut {
        let mut dst = BytesMut::new();
        seed_ready_codec()
            .encode(packet, &mut dst)
            .expect("編碼登錄序列封包應成功");
        dst
    }

    #[test]
    fn test_version_ok_is_3_bytes() {
        // ClassicUO PacketsTable 將 0xBD 視為變長封包，長度欄位（u16 BE）必須為 3
        assert_eq!(
            encode_one(UoPacket::VersionOk).as_ref(),
            &[0xBD, 0x00, 0x03]
        );
    }

    #[test]
    fn test_login_request_consumes_trailing_0xff_sentinel() {
        // ClassicUO Send_FirstLogin 固定送出 62 bytes：id + account[30] + password[30] + 0xFF。
        // 尾端 0xFF 必須隨本封包一併消耗，不得殘留成孤立位元組觸發重對齊警告。
        let mut codec = seed_ready_codec();
        let mut src = BytesMut::new();
        src.put_u8(0x80);
        let mut account = [0u8; 30];
        account[..8].copy_from_slice(b"downcom\0");
        let mut password = [0u8; 30];
        password[..8].copy_from_slice(b"passwd\0\0");
        src.put_slice(&account);
        src.put_slice(&password);
        src.put_u8(0xFF);

        // 緊接其後的 0xBD 客戶端版本封包不得被尾端哨兵影響。
        let version = b"7.0.102.3\0";
        src.put_u8(0xBD);
        src.put_u16((3 + version.len()) as u16);
        src.put_slice(version);

        let login = codec
            .decode(&mut src)
            .expect("解碼 0x80 不應失敗")
            .expect("應解析出 LoginRequest");
        match login {
            UoPacket::LoginRequest {
                account: parsed_account,
                password: parsed_password,
            } => {
                assert_eq!(parsed_account, "downcom");
                assert_eq!(parsed_password, "passwd");
            }
            other => panic!("預期 LoginRequest，實際為 {:?}", other),
        }
        assert_eq!(codec.resync_events, 0, "尾端 0xFF 不應觸發重對齊");

        let version_packet = codec
            .decode(&mut src)
            .expect("解碼 0xBD 不應失敗")
            .expect("應解析出 ClientVersion");
        match version_packet {
            UoPacket::ClientVersion { version } => assert_eq!(version, "7.0.102.3"),
            other => panic!("預期 ClientVersion，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn test_buff_icon_add_encoding() {
        // 新增／更新：opcode(1) + len(2) + type(1) + buff_id(2) + remaining(2) + cliloc(4) = 12 bytes
        let dst = encode_one(UoPacket::BuffIcon {
            buff_type: 0x01,
            buff_id: 0x0464, // Clumsy 圖示
            remaining_seconds: 30,
            cliloc: 0x1078AD,
            args: Vec::new(),
        });
        assert_eq!(dst[0], 0xDF);
        assert_eq!(&dst[1..3], &[0x00, 0x0C]); // 長度 12
        assert_eq!(dst[3], 0x01);
        assert_eq!(&dst[4..6], &[0x04, 0x64]);
        assert_eq!(&dst[6..8], &[0x00, 0x1E]); // 30 秒
        assert_eq!(&dst[8..12], &[0x00, 0x10, 0x78, 0xAD]); // 0x001078AD
        assert_eq!(dst.len(), 12);
    }

    #[test]
    fn test_buff_icon_add_with_args() {
        // 含 Cliloc 參數時長度 = 12 + args.len()
        let args = vec![0x01, 0x02, 0x03, 0x04];
        let dst = encode_one(UoPacket::BuffIcon {
            buff_type: 0x01,
            buff_id: 0x03E9,
            remaining_seconds: 0,
            cliloc: 1150112,
            args: args.clone(),
        });
        assert_eq!(dst[0], 0xDF);
        assert_eq!(
            u16::from_be_bytes([dst[1], dst[2]]) as usize,
            12 + args.len()
        );
        assert_eq!(&dst[12..], &args[..]);
    }

    #[test]
    fn test_buff_icon_remove_encoding() {
        // 移除：僅 opcode(1) + len(2) + type(1) + buff_id(2) = 6 bytes，其餘欄位不編碼
        let dst = encode_one(UoPacket::BuffIcon {
            buff_type: 0x02,
            buff_id: 0x0464,
            remaining_seconds: 999,
            cliloc: 0xFFFF_FFFF,
            args: vec![0xAA, 0xBB],
        });
        assert_eq!(dst.as_ref(), &[0xDF, 0x00, 0x06, 0x02, 0x04, 0x64]);
        assert_eq!(dst.len(), 6);
    }

    #[test]
    fn test_features_is_5_bytes() {
        // 客戶端版本 >= 6.0.14.2 時 ClassicUO 期待 5 bytes（u32 旗標）
        assert_eq!(
            encode_one(UoPacket::Features).as_ref(),
            &[0xB9, 0x00, 0x7F, 0x9F, 0xFF]
        );
        let flags = FEATURE_FLAGS_0XB9;
        assert_eq!(
            flags & 0x0000_0020,
            0x0000_0020,
            "SixthCharacterSlot flag must be set"
        );
        assert_eq!(
            flags & 0x0000_0040,
            0x0000_0040,
            "SE flag must be set for Samurai/Ninja professions"
        );
        assert_eq!(flags & 0x0000_0080, 0x0000_0080, "ML flag must be set");
        assert_eq!(
            flags & 0x0000_1000,
            0x0000_1000,
            "SeventhCharacterSlot flag must be set"
        );
        assert_eq!(
            flags & 0x0000_8000,
            0x0000_8000,
            "LiveAccount flag must be set"
        );
        assert_eq!(flags & 0x0001_0000, 0x0001_0000, "SA flag must be set");
        assert_eq!(flags & 0x0040_0000, 0x0040_0000, "TOL flag must be set");
        // 必須排除試玩與無盡旅程旗標
        assert_eq!(flags & 0x0000_4000, 0, "TrialAccount must be clear");
        assert_eq!(flags & 0x0080_0000, 0, "EndlessJourney must be clear");
    }

    #[test]
    fn test_season_is_3_bytes() {
        assert_eq!(
            encode_one(UoPacket::Season {
                season: SeasonType::Summer,
            })
            .as_ref(),
            &[0xBC, 0x01, 0x00]
        );
    }

    #[test]
    fn test_login_complete_is_1_byte() {
        assert_eq!(encode_one(UoPacket::LoginComplete).as_ref(), &[0x55]);
    }

    #[test]
    fn test_map_location_is_37_bytes_with_expected_offsets() {
        let dst = encode_one(UoPacket::MapLocation {
            serial: 0x0000_0123,
            x: 1496,
            y: 1628,
            z: 10,
            body_type: 400,
            direction: 0x82,
            map_width: 7168,
            map_height: 4096,
        });

        assert_eq!(dst.len(), 37, "0x1B 必須為 37 bytes 才能與封包表對齊");
        assert_eq!(dst[0], 0x1B);
        assert_eq!(&dst[1..5], &0x0000_0123u32.to_be_bytes());
        assert_eq!(&dst[5..9], &[0u8; 4], "offset 5..9 為 0");
        assert_eq!(&dst[9..11], &400u16.to_be_bytes());
        assert_eq!(&dst[11..13], &1496u16.to_be_bytes());
        assert_eq!(&dst[13..15], &1628u16.to_be_bytes());
        assert_eq!(&dst[15..17], &10u16.to_be_bytes());
        assert_eq!(dst[17], 0x82);
        assert_eq!(dst[18], 0x00);
        assert_eq!(&dst[19..23], &0xFFFF_FFFFu32.to_be_bytes());
        assert_eq!(&dst[27..29], &7168u16.to_be_bytes());
        assert_eq!(&dst[29..31], &4096u16.to_be_bytes());
    }

    #[test]
    fn test_draw_player_is_19_bytes() {
        let dst = encode_one(UoPacket::DrawPlayer {
            serial: 0x0000_0456,
            body_type: 400,
            hue: 0x83EA,
            status_flags: 0x00,
            x: 1496,
            y: 1628,
            direction: 0x82,
            z: -5,
        });

        assert_eq!(dst.len(), 19, "0x20 必須為 19 bytes");
        assert_eq!(dst[0], 0x20);
        assert_eq!(&dst[1..5], &0x0000_0456u32.to_be_bytes());
        assert_eq!(&dst[5..7], &400u16.to_be_bytes());
        assert_eq!(dst[7], 0x00);
        assert_eq!(&dst[8..10], &0x83EAu16.to_be_bytes());
        assert_eq!(dst[10], 0x00);
        assert_eq!(&dst[11..13], &1496u16.to_be_bytes());
        assert_eq!(&dst[13..15], &1628u16.to_be_bytes());
        assert_eq!(&dst[15..17], &0u16.to_be_bytes());
        assert_eq!(dst[17], 0x82);
        assert_eq!(dst[18] as i8, -5);
    }

    #[test]
    fn test_decode_stray_nul_not_parsed_as_create_character() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        // 串流殘留的雜散 NUL（無 0xEDED_EDED/0xFFFFFFFF 標頭魔數）不得被當成 104 bytes 創角封包；
        // 而且重對齊後必須在「同一輪」繼續解析後方已完整的 0x02 移動封包，
        // 否則 FramedRead 會停在 Ok(None) 等 socket，客戶端移動幾秒後即卡死。
        let mut raw = vec![0u8, 0u8];
        raw.extend_from_slice(&[0x02, 0x01, 0x2A, 0x00, 0x00, 0x00, 0x00]);
        let mut src = BytesMut::from(&raw[..]);

        let packet = codec.decode(&mut src).expect("解碼不應失敗");
        match packet {
            Some(UoPacket::PlayerMove {
                direction,
                sequence,
            }) => {
                assert_eq!(direction, 0x01);
                assert_eq!(sequence, 0x2A);
            }
            other => panic!("雜散 NUL 後應解出 PlayerMove，實得 {:?}", other),
        }
        assert!(
            src.is_empty(),
            "雜散 NUL 與移動封包都應被消耗殆盡，不得停留在緩衝區"
        );
    }

    #[test]
    fn test_decode_stray_0xf8_not_parsed_as_create_character() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        let mut raw = [0u8; 120];
        raw[0] = 0xF8; // 標頭魔數仍為全 0，屬殘留資料
        let mut src = BytesMut::from(&raw[..]);

        let packet = codec.decode(&mut src).expect("解碼不應失敗");
        assert!(packet.is_none(), "雜散 0xF8 不得解析為 CreateCharacter");
        assert!(
            src.is_empty(),
            "殘留 0xF8/0x00 應在同一輪被連續重對齊丟棄，緩衝區不得仍有資料"
        );
    }

    #[test]
    fn test_decode_create_character_0x00_field_offsets() {
        let mut create = [0u8; 104];
        create[0] = 0x00;
        create[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());
        create[5..9].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        create[10..16].copy_from_slice(b"Alaric");
        create[54] = 1; // Warrior
        create[70] = 0x02; // 人類男性 (現代格式 race=0, female=false)
        create[71] = 45; // STR
        create[72] = 25; // DEX
        create[73] = 10; // INT
        create[74..80].copy_from_slice(&[40, 50, 27, 30, 17, 20]); // 3 組技能
        create[80..82].copy_from_slice(&0x0402u16.to_be_bytes()); // skin_hue
        create[82..84].copy_from_slice(&0x203Bu16.to_be_bytes()); // hair_style
        create[84..86].copy_from_slice(&0x044Eu16.to_be_bytes()); // hair_hue
        create[86..88].copy_from_slice(&0x203Eu16.to_be_bytes()); // facial_hair_style
        create[88..90].copy_from_slice(&0x044Fu16.to_be_bytes()); // facial_hair_hue
        create[90..92].copy_from_slice(&3u16.to_be_bytes()); // city_index
        create[100..102].copy_from_slice(&0x0111u16.to_be_bytes()); // shirt_hue
        create[102..104].copy_from_slice(&0x0222u16.to_be_bytes()); // pants_hue

        let mut src = BytesMut::from(&create[..]);
        let packet = seed_ready_codec()
            .decode(&mut src)
            .expect("解碼 0x00 不應失敗")
            .expect("應解析出 CreateCharacter");
        assert!(src.is_empty(), "0x00 應一次消耗完整的 104 bytes");

        match packet {
            UoPacket::CreateCharacter {
                name,
                profession,
                gender_race,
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
            } => {
                assert_eq!(name, "Alaric");
                assert_eq!(profession, 1);
                assert_eq!(gender_race, 0x02);
                assert!(!female);
                assert_eq!(race, 0);
                assert_eq!((strength, dexterity, intelligence), (45, 25, 10));
                assert_eq!(skills, vec![(40, 50), (27, 30), (17, 20)]);
                assert_eq!(skin_hue, 0x0402);
                assert_eq!((hair_style, hair_hue), (0x203B, 0x044E));
                assert_eq!((facial_hair_style, facial_hair_hue), (0x203E, 0x044F));
                assert_eq!(city_index, 3);
                assert_eq!((shirt_hue, pants_hue), (0x0111, 0x0222));
            }
            other => panic!("預期 CreateCharacter，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_create_character_0xf8_field_offsets_and_stat_clamping() {
        let mut create = [0u8; 106];
        create[0] = 0xF8;
        create[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());
        create[5..9].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
        create[10..15].copy_from_slice(b"Fiona");
        create[54] = 2; // Mage
        create[70] = 0x05; // 精靈女性 (race=1, female=true)
        create[71] = 2; // STR 低於下限 -> 應鉗制為 10
        create[72] = 250; // DEX 高於上限 -> 應鉗制為 60
        create[73] = 45; // INT 正常值
        create[74..82].copy_from_slice(&[25, 50, 16, 40, 46, 10, 43, 120]); // 4 組技能，第4組鉗制 100
        create[82..84].copy_from_slice(&0x03EAu16.to_be_bytes()); // skin_hue (+2 偏移)
        create[84..86].copy_from_slice(&0x2FCDu16.to_be_bytes()); // hair_style
        create[86..88].copy_from_slice(&0x0455u16.to_be_bytes()); // hair_hue
        create[88..90].copy_from_slice(&0x0000u16.to_be_bytes()); // facial_hair_style (無)
        create[90..92].copy_from_slice(&0x0000u16.to_be_bytes()); // facial_hair_hue
        create[92..94].copy_from_slice(&5u16.to_be_bytes()); // city_index
        create[102..104].copy_from_slice(&0x0333u16.to_be_bytes()); // shirt_hue (+2 偏移)
        create[104..106].copy_from_slice(&0x0444u16.to_be_bytes()); // pants_hue (+2 偏移)

        let mut src = BytesMut::from(&create[..]);
        let packet = seed_ready_codec()
            .decode(&mut src)
            .expect("解碼 0xF8 不應失敗")
            .expect("應解析出 CreateCharacter");
        assert!(src.is_empty(), "0xF8 應一次消耗完整的 106 bytes");

        match packet {
            UoPacket::CreateCharacter {
                name,
                profession,
                gender_race,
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
            } => {
                assert_eq!(name, "Fiona");
                assert_eq!(profession, 2);
                assert_eq!(gender_race, 0x05);
                assert!(female);
                assert_eq!(race, 1);
                assert_eq!((strength, dexterity, intelligence), (10, 60, 45));
                assert_eq!(skills, vec![(25, 50), (16, 40), (46, 10), (43, 100)]);
                assert_eq!(skin_hue, 0x03EA);
                assert_eq!((hair_style, hair_hue), (0x2FCD, 0x0455));
                assert_eq!((facial_hair_style, facial_hair_hue), (0, 0));
                assert_eq!(city_index, 5);
                assert_eq!((shirt_hue, pants_hue), (0x0333, 0x0444));
            }
            other => panic!("預期 CreateCharacter，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_select_character_0x5d_fixed_73_bytes() {
        // 依 ClassicUO OutgoingPackets.Send_SelectCharacter 佈局構建：
        // 0x5D + 0xEDEDEDED + name[30] + 0x0000 + protocol(4) + 0x00×24 + index(4) + ip(4)
        let mut select = vec![0u8; 73];
        select[0] = 0x5D;
        select[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());
        select[5..13].copy_from_slice(b"Lancelot");
        select[37..41].copy_from_slice(&0x0700_6603u32.to_be_bytes());
        select[65..69].copy_from_slice(&3u32.to_be_bytes());

        let mut src = BytesMut::from(&select[..]);
        let packet = seed_ready_codec()
            .decode(&mut src)
            .expect("解碼 0x5D 不應失敗")
            .expect("73 bytes 應可解析 SelectCharacter");
        assert!(src.is_empty(), "0x5D 應一次消耗完整 73 bytes");

        match packet {
            UoPacket::SelectCharacter { name } => assert_eq!(name, "Lancelot"),
            other => panic!("預期 SelectCharacter，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_select_character_0x5d_waits_for_complete_packet() {
        let mut select = vec![0u8; 72];
        select[0] = 0x5D;
        select[1..5].copy_from_slice(&0xEDED_EDEDu32.to_be_bytes());

        let mut src = BytesMut::from(&select[..]);
        let packet = seed_ready_codec().decode(&mut src).expect("解碼不應失敗");
        assert!(packet.is_none(), "不足 73 bytes 時不得提前解析");
        assert_eq!(src.len(), 72, "等待期間不得消耗緩衝區");
    }

    #[test]
    fn test_decode_equip_request_0x13() {
        let mut buf = BytesMut::new();
        buf.put_u8(0x13);
        buf.put_u32(0x4100_0042);
        buf.put_u8(0x05);
        buf.put_u32(0x0000_0009);

        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let packet = codec
            .decode(&mut buf)
            .expect("0x13 解碼不應失敗")
            .expect("應解出 EquipRequest");
        assert!(matches!(
            packet,
            UoPacket::EquipRequest {
                item_serial: 0x4100_0042,
                layer: 0x05,
                player_serial: 0x0000_0009,
            }
        ));
        assert!(buf.is_empty());
    }

    #[test]
    fn test_unknown_fixed_length_packet_is_skipped_whole() {
        // 0x56 MapMessage（11 bytes）後接 0x5D；若只丟 1 byte，payload 殘留會污染後續封包
        let mut buf = BytesMut::new();
        buf.put_u8(0x56);
        buf.put_slice(&9u32.to_be_bytes());
        buf.put_slice(&[0u8; 6]);

        let mut select = vec![0u8; 73];
        select[0] = 0x5D;
        select[5..10].copy_from_slice(b"Trist");
        buf.put_slice(&select);

        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        // 略過未實作的 0x56 後，同一輪 decode 應直接解出後方 0x5D（不再需要第二輪才前進）
        let packet = codec
            .decode(&mut buf)
            .expect("略過未實作封包不應失敗")
            .expect("略過 0x56 後應解析 SelectCharacter");
        match packet {
            UoPacket::SelectCharacter { name } => assert_eq!(name, "Trist"),
            other => panic!("預期 SelectCharacter，實際為 {:?}", other),
        }
        assert!(buf.is_empty());
    }

    #[test]
    fn test_unknown_length_prefixed_packet_is_skipped_whole() {
        // 0xE1 客戶端類型（仍在 UNHANDLED_CLIENT_LEN_PREFIXED，u16 長度前綴）後接 0x5D
        let mut buf = BytesMut::new();
        buf.put_u8(0xE1);
        buf.put_u16(5);
        buf.put_slice(&[0x01, 0x02]);

        let mut select = vec![0u8; 73];
        select[0] = 0x5D;
        select[5..10].copy_from_slice(b"Uther");
        buf.put_slice(&select);

        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        // 略過 0xE1 後同一輪 decode 應直接解出後方 0x5D
        let packet = codec
            .decode(&mut buf)
            .expect("略過變長未知封包不應失敗")
            .expect("略過 0xE1 後應解析 SelectCharacter");
        match packet {
            UoPacket::SelectCharacter { name } => assert_eq!(name, "Uther"),
            other => panic!("預期 SelectCharacter，實際為 {:?}", other),
        }
        assert!(buf.is_empty());
    }

    #[test]
    fn test_decode_and_encode_target_request_0x6c() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let encoded = encode_one(UoPacket::TargetRequest {
            cursor_target: 1,
            cursor_id: 0xDEAD_BEEF,
            cursor_flags: 2,
            target_serial: 0x1234_5678,
            x: 1496,
            y: 1628,
            z: 10,
            graphic: 0x0001,
        });
        let decoded = codec
            .decode(&mut encoded.clone())
            .expect("decode 不應失敗")
            .expect("應解析出 TargetRequest");
        match decoded {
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
                assert_eq!(cursor_target, 1);
                assert_eq!(cursor_id, 0xDEAD_BEEF);
                assert_eq!(cursor_flags, 2);
                assert_eq!(target_serial, 0x1234_5678);
                assert_eq!(x, 1496);
                assert_eq!(y, 1628);
                assert_eq!(z, 10);
                assert_eq!(graphic, 0x0001);
            }
            other => panic!("預期 TargetRequest，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_target_request_insufficient_data_returns_none() {
        // 0x6C 需 19 bytes，此處僅提供 id + 17 資料 bytes（共 18）→ 等待更多資料
        let mut buf = BytesMut::new();
        buf.put_u8(0x6C);
        buf.extend_from_slice(&[0u8; 17]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        assert!(decoded.is_none());
    }

    #[test]
    fn test_decode_and_encode_gump_response_0xb1() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let encoded = encode_one(UoPacket::GumpResponse {
            serial: 0x0000_0001,
            gump_id: 0x0000_0400,
            button_id: 5,
            switches: vec![0x10, 0x20],
            text_entries: vec![
                GumpTextEntry {
                    text_id: 3,
                    text: "Hello".to_string(),
                },
                GumpTextEntry {
                    text_id: 0,
                    text: "".to_string(),
                },
            ],
        });
        let decoded = codec
            .decode(&mut encoded.clone())
            .expect("decode 不應失敗")
            .expect("應解析出 GumpResponse");
        match decoded {
            UoPacket::GumpResponse {
                serial,
                gump_id,
                button_id,
                switches,
                text_entries,
            } => {
                assert_eq!(serial, 0x0000_0001);
                assert_eq!(gump_id, 0x0000_0400);
                assert_eq!(button_id, 5);
                assert_eq!(switches, vec![0x10, 0x20]);
                assert_eq!(text_entries.len(), 2);
                assert_eq!(text_entries[0].text_id, 3);
                assert_eq!(text_entries[0].text, "Hello");
                assert_eq!(text_entries[1].text_id, 0);
                assert!(text_entries[1].text.is_empty());
            }
            other => panic!("預期 GumpResponse，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_gump_response_malformed_text_entry_returns_none() {
        // text_count 宣告 1 筆但字元資料不足 → 觸發畸形保護並丟棄
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0xB1, 0x00, 0x1B]); // id + len = 27
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]); // serial
        buf.extend_from_slice(&[0x00, 0x00, 0x04, 0x00]); // gump_id
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x05]); // button_id
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // switch_count = 0
        buf.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]); // text_count = 1
        buf.extend_from_slice(&[0x00, 0x03]); // text_id = 3
        buf.extend_from_slice(&[0x00, 0x05]); // char_count = 5（字元資料不足，觸發 malformed）

        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        assert!(decoded.is_none());
    }

    #[test]
    fn test_decode_and_encode_skill_lock_change_0x3a() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let encoded = encode_one(UoPacket::SkillLockUpdate {
            kind: SkillLockUpdateKind::LockChange,
            skill_id: 5,
            lock: 1,
            value: 0,
            base_value: 0,
            cap: 0,
        });
        let decoded = codec
            .decode(&mut encoded.clone())
            .expect("decode 不應失敗")
            .expect("應解析出 SkillLockUpdate");
        match decoded {
            UoPacket::SkillLockUpdate {
                kind,
                skill_id,
                lock,
                value,
                base_value,
                cap,
            } => {
                assert_eq!(kind, SkillLockUpdateKind::LockChange);
                assert_eq!(skill_id, 5);
                assert_eq!(lock, 1);
                assert_eq!(value, 0);
                assert_eq!(base_value, 0);
                assert_eq!(cap, 0);
            }
            other => panic!("預期 SkillLockUpdate，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_and_encode_skill_single_update_0x3a() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let encoded = encode_one(UoPacket::SkillLockUpdate {
            kind: SkillLockUpdateKind::SingleUpdate,
            skill_id: 10,
            lock: 0,
            value: 500,
            base_value: 450,
            cap: 1000,
        });
        let decoded = codec
            .decode(&mut encoded.clone())
            .expect("decode 不應失敗")
            .expect("應解析出 SkillLockUpdate");
        match decoded {
            UoPacket::SkillLockUpdate {
                kind,
                skill_id,
                lock,
                value,
                base_value,
                cap,
            } => {
                assert_eq!(kind, SkillLockUpdateKind::SingleUpdate);
                assert_eq!(skill_id, 10);
                assert_eq!(lock, 0);
                assert_eq!(value, 500);
                assert_eq!(base_value, 450);
                assert_eq!(cap, 1000);
            }
            other => panic!("預期 SkillLockUpdate，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_text_command_use_skill_0x24() {
        // 0x12 + len=12 + cmd=0x24 + "36 0" + NUL
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x12, 0x00, 0x09, 0x24]);
        buf.extend_from_slice(b"36 0\x00");
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        match decoded {
            Some(UoPacket::TextCommand { cmd_type, args }) => {
                assert_eq!(cmd_type, 0x24);
                assert_eq!(args, "36 0");
            }
            other => panic!("預期 TextCommand(0x24)，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_text_command_cast_spell_0x56() {
        // 0x12 + len=7 + cmd=0x56 + "11"（無 NUL 結尾也應接受）
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x12, 0x00, 0x06, 0x56]);
        buf.extend_from_slice(b"11");
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        match decoded {
            Some(UoPacket::TextCommand { cmd_type, args }) => {
                assert_eq!(cmd_type, 0x56);
                assert_eq!(args, "11");
            }
            other => panic!("預期 TextCommand(0x56)，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_text_command_open_spellbook_0x27() {
        // 0x12 + len=5 + cmd=0x27 + 空參數
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x12, 0x00, 0x04, 0x27]);
        buf.extend_from_slice(b"");
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        match decoded {
            Some(UoPacket::TextCommand { cmd_type, args }) => {
                assert_eq!(cmd_type, 0x27);
                assert!(args.is_empty());
            }
            other => panic!("預期 TextCommand(0x27)，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_text_command_strips_control_and_trailing_nulls() {
        // 參數內含 NUL 與控制字元應被清理
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x12, 0x00, 0x0B, 0x24, 0x02, b'3', b'6', b' ', b'0', 0, 7]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        match decoded {
            Some(UoPacket::TextCommand { cmd_type, args }) => {
                assert_eq!(cmd_type, 0x24);
                assert_eq!(args, "36 0");
            }
            other => panic!("預期 TextCommand，實際為 {:?}", other),
        }
    }

    #[test]
    fn test_decode_text_command_insufficient_data_returns_none() {
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x12]); // 僅封包 ID，無長度前綴
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        assert!(decoded.is_none(), "資料不足時應回傳 None");
    }

    #[test]
    fn test_decode_text_command_invalid_length_resyncs() {
        // 長度欄位 3（低於最小合法長度 4）→ 觸發重新對齊並丟棄
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x12, 0x00, 0x03]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        assert!(decoded.is_none(), "畸形長度應丟棄並串流安全");
    }

    #[test]
    fn test_parse_text_command_u16() {
        assert_eq!(
            crate::network::codec::parse_text_command_u16("36 0"),
            Some(36)
        );
        assert_eq!(
            crate::network::codec::parse_text_command_u16("  11"),
            Some(11)
        );
        assert_eq!(crate::network::codec::parse_text_command_u16("abc"), None);
        assert_eq!(crate::network::codec::parse_text_command_u16(""), None);
    }

    #[test]
    fn test_decode_skill_lock_change_insufficient_data_returns_none() {
        // 鎖定變更需 6 bytes（id+len+skill_id+lock），此處僅 5 bytes → 等待更多資料
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x3A, 0x00, 0x06, 0x00, 0x05]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        assert!(decoded.is_none());
    }

    #[test]
    fn test_decode_skill_single_update_insufficient_data_returns_none() {
        // 單項更新需 13 bytes，此處僅 12 bytes → 等待更多資料
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&[0x3A, 0x00, 0x0D, 0xFF, 0x00, 0x0A, 0x01, 0xF4]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec.decode(&mut buf).expect("decode 不應回報錯誤");
        assert!(decoded.is_none());
    }
}

#[cfg(test)]
mod speech_combat_codec_tests {
    use super::*;

    fn ready_codec() -> UoCodec {
        UoCodec {
            has_received_seed: true,
            drop_has_grid_index: true,
            resync_events: 0,
        }
    }

    #[test]
    fn decode_ascii_speech_0x03() {
        let mut codec = ready_codec();
        let mut buf = BytesMut::new();
        let text = b"hello\0";
        buf.put_u8(0x03);
        buf.put_u16((8 + text.len()) as u16);
        buf.put_u8(0x00);
        buf.put_u16(0x0034);
        buf.put_u16(3);
        buf.put_slice(text);
        let pkt = codec.decode(&mut buf).expect("解碼不應失敗");
        assert!(matches!(
            pkt,
            Some(UoPacket::Speech { speech_type: 0, hue: 0x34, font: 3, ref text }) if text == "hello"
        ));
        assert!(buf.is_empty());
    }

    #[test]
    fn decode_ascii_speech_waits_for_full_packet() {
        let mut codec = ready_codec();
        let mut buf = BytesMut::from(&[0x03u8, 0x00, 0x10, 0x00][..]);
        assert!(codec.decode(&mut buf).expect("不應失敗").is_none());
        assert_eq!(buf.len(), 4);
    }

    #[test]
    fn decode_unicode_speech_0xad() {
        let mut codec = ready_codec();
        let mut buf = BytesMut::new();
        let units: Vec<u16> = "你好".encode_utf16().collect();
        buf.put_u8(0xAD);
        buf.put_u16((12 + units.len() * 2 + 2) as u16);
        buf.put_u8(0x00);
        buf.put_u16(0x0035);
        buf.put_u16(3);
        buf.put_slice(b"CHT\0");
        for u in units {
            buf.put_u16(u);
        }
        buf.put_u16(0);
        let pkt = codec.decode(&mut buf).expect("解碼不應失敗");
        assert!(matches!(
            pkt,
            Some(UoPacket::UnicodeSpeech { ref language, ref text, .. })
                if language == "CHT" && text == "你好"
        ));
    }

    #[test]
    fn encode_and_decode_sound_0x54() {
        let mut codec = ready_codec();
        let mut buf = BytesMut::new();
        buf.put_u8(0x54);
        buf.put_u32(0xDEAD_BEEF);
        buf.put_u16(0x0007);
        buf.put_u16(100);
        buf.put_u16(200);
        buf.put_i8(-3);

        let pkt = codec.decode(&mut buf).expect("解碼 0x54 不應失敗");
        assert!(matches!(
            pkt,
            Some(UoPacket::Sound { serial, sound_id, x, y, z })
                if serial == 0xDEAD_BEEF
                    && sound_id == 0x0007
                    && x == 100
                    && y == 200
                    && z == -3
        ));
        assert!(buf.is_empty(), "完整封包應被完全消費");
    }

    #[test]
    fn encode_graphical_effect_0xc0() {
        let mut codec = ready_codec();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::GraphicalEffect {
                    effect_type: 0x01,
                    from: 0xDEAD_BEEF,
                    to: 0x0000_000A,
                    item_id: 0x0F6C,
                    from_x: 100,
                    from_y: 200,
                    from_z: -3,
                    to_x: 150,
                    to_y: 250,
                    to_z: 0,
                    speed: 5,
                    duration: 10,
                    fixed_direction: true,
                    explode: false,
                },
                &mut dst,
            )
            .expect("編碼 0xC0 不應失敗");

        assert_eq!(dst[0], 0xC0, "封包標頭應為 0xC0");
        assert_eq!(dst[1], 0x01, "特效類型應為 0x01");
        assert_eq!(
            u32::from_be_bytes([dst[2], dst[3], dst[4], dst[5]]),
            0xDEAD_BEEF
        );
        assert_eq!(
            u32::from_be_bytes([dst[6], dst[7], dst[8], dst[9]]),
            0x0000_000A
        );
        assert_eq!(u16::from_be_bytes([dst[10], dst[11]]), 0x0F6C);
        assert_eq!(dst.len(), 26, "0xC0 封包長度應為 26 bytes");
    }

    #[test]
    fn encode_character_animation_0x6e() {
        let mut codec = ready_codec();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::CharacterAnimation {
                    serial: 0xDEAD_BEEF,
                    action: 0x0011,
                    frame_count: 4,
                    repeat_count: 1,
                    forward: true,
                    repeat: false,
                    delay: 50,
                },
                &mut dst,
            )
            .expect("編碼 0x6E 不應失敗");

        assert_eq!(dst[0], 0x6E, "封包標頭應為 0x6E");
        assert_eq!(dst.len(), 14, "0x6E 封包長度應為 14 bytes");
        assert_eq!(u16::from_be_bytes([dst[5], dst[6]]), 0x0011);
    }

    #[test]
    fn encode_new_character_animation_0xe2() {
        let mut codec = ready_codec();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::NewCharacterAnimation {
                    serial: 0xDEAD_BEEF,
                    action: 0x0011,
                    sub_action: 0x0001,
                    delay: 50,
                },
                &mut dst,
            )
            .expect("編碼 0xE2 不應失敗");

        assert_eq!(dst[0], 0xE2, "封包標頭應為 0xE2");
        assert_eq!(dst.len(), 10, "0xE2 封包長度應為 10 bytes");
        assert_eq!(u16::from_be_bytes([dst[5], dst[6]]), 0x0011);
    }

    #[test]
    fn decode_sound_0x54_partial_waits_without_consuming() {
        let mut codec = ready_codec();
        let mut buf = BytesMut::from(&[0x54u8, 0xDE, 0xAD, 0xBE][..]);
        let pkt = codec.decode(&mut buf).expect("部分緩衝不應報錯");
        assert!(pkt.is_none());
        assert_eq!(buf.len(), 4, "不完整封包不應被消費");
    }

    #[test]
    fn encode_server_messages_and_health_packets() {
        let mut codec = ready_codec();
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::MessageAscii {
                    serial: 7,
                    body_type: 400,
                    speech_type: 0,
                    hue: 5,
                    font: 3,
                    name: "Bob".to_string(),
                    text: "hi".to_string(),
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(dst[0], 0x1C);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(dst.len(), 44 + 2 + 1);

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::MessageUnicode {
                    serial: 7,
                    body_type: 400,
                    speech_type: 0,
                    hue: 5,
                    font: 3,
                    language: "ENU".to_string(),
                    name: "Bob".to_string(),
                    text: "hi".to_string(),
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(dst[0], 0xAE);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(dst.len(), 48 + 4 + 2);

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::UpdateHealth {
                    serial: 1,
                    max_hp: 100,
                    hp: 60,
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(&dst[..], &[0xA1, 0, 0, 0, 1, 0, 100, 0, 60]);

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::StatusInfo {
                    serial: 1,
                    name: "Bob".to_string(),
                    hp: 60,
                    max_hp: 100,
                    female: true,
                    stamina: 85,
                    max_stamina: 100,
                    mana: 45,
                    max_mana: 100,
                    strength: 50,
                    dexterity: 40,
                    intelligence: 30,
                    weight: 12,
                    max_weight: 400,
                    race: 1,
                    tithing_points: 0,
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(dst[0], 0x11);
        assert_eq!(dst.len(), 91);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, 91);
        assert_eq!(u32::from_be_bytes([dst[3], dst[4], dst[5], dst[6]]), 1);
        assert_eq!(u16::from_be_bytes([dst[37], dst[38]]), 60);
        assert_eq!(u16::from_be_bytes([dst[39], dst[40]]), 100);
        assert_eq!(dst[42], 0x05);
        assert_eq!(dst[43], 1, "female 應編碼為 1");
        assert_eq!(u16::from_be_bytes([dst[44], dst[45]]), 50);
        assert_eq!(u16::from_be_bytes([dst[46], dst[47]]), 40);
        assert_eq!(u16::from_be_bytes([dst[48], dst[49]]), 30);
        assert_eq!(u16::from_be_bytes([dst[50], dst[51]]), 85);
        assert_eq!(u16::from_be_bytes([dst[52], dst[53]]), 100);
        assert_eq!(u16::from_be_bytes([dst[54], dst[55]]), 45);
        assert_eq!(u16::from_be_bytes([dst[56], dst[57]]), 100);
        assert_eq!(u16::from_be_bytes([dst[64], dst[65]]), 12);
        assert_eq!(u16::from_be_bytes([dst[66], dst[67]]), 400);
        assert_eq!(dst[68], 2, "Elf 種族應編碼為 2");
        assert_eq!(u32::from_be_bytes([dst[87], dst[88], dst[89], dst[90]]), 0);

        // 什一稅點數可寫入尾端欄位（91 封包長度不變）
        let mut dst2 = BytesMut::new();
        codec
            .encode(
                UoPacket::StatusInfo {
                    serial: 1,
                    name: "Bob".to_string(),
                    hp: 60,
                    max_hp: 100,
                    female: true,
                    stamina: 85,
                    max_stamina: 100,
                    mana: 45,
                    max_mana: 100,
                    strength: 50,
                    dexterity: 40,
                    intelligence: 30,
                    weight: 12,
                    max_weight: 400,
                    race: 1,
                    tithing_points: 9999,
                },
                &mut dst2,
            )
            .expect("編碼失敗");
        assert_eq!(dst2.len(), 91);
        assert_eq!(
            u32::from_be_bytes([dst2[87], dst2[88], dst2[89], dst2[90]]),
            9999
        );

        // 0xA3 UpdateStamina (9 bytes)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::UpdateStamina {
                    serial: 1,
                    max_stamina: 100,
                    stamina: 85,
                },
                &mut dst,
            )
            .expect("編碼 0xA3 失敗");
        assert_eq!(&dst[..], &[0xA3, 0, 0, 0, 1, 0, 100, 0, 85]);

        // 0xA2 UpdateMana (9 bytes)：法力輕量同步不得走整包 0x11
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::UpdateMana {
                    serial: 1,
                    max_mana: 90,
                    mana: 42,
                },
                &mut dst,
            )
            .expect("編碼 0xA2 失敗");
        assert_eq!(&dst[..], &[0xA2, 0, 0, 0, 1, 0, 90, 0, 42]);

        // 0x88 OpenPaperdoll (66 bytes)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::OpenPaperdoll {
                    serial: 0x10,
                    text: "Arthur, Grandmaster".to_string(),
                    flags: 0x02,
                },
                &mut dst,
            )
            .expect("編碼 0x88 失敗");
        assert_eq!(dst.len(), 66);
        assert_eq!(dst[0], 0x88);
        assert_eq!(u32::from_be_bytes([dst[1], dst[2], dst[3], dst[4]]), 0x10);
        assert!(dst[5..65].starts_with(b"Arthur, Grandmaster\0"));
        assert_eq!(dst[65], 0x02);

        // 0x78 DrawObject (空裝備與含多件裝備，並保留方向跑步位元 0x80)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::DrawObject {
                    serial: 0x10,
                    body_type: 400,
                    x: 1496,
                    y: 1628,
                    z: 10,
                    direction: 0x82,
                    hue: 0x83EA,
                    status_flags: 0x00,
                    notoriety: 0x01,
                    items: Vec::new(),
                },
                &mut dst,
            )
            .expect("編碼空 0x78 失敗");
        assert_eq!(dst.len(), 23);
        assert_eq!(dst[0], 0x78);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]), 23);
        assert_eq!(dst[14], 0x82, "0x78 應保留跑步位元 0x80");
        assert_eq!(&dst[19..23], &[0, 0, 0, 0]);

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::DrawObject {
                    serial: 0x10,
                    body_type: 400,
                    x: 1496,
                    y: 1628,
                    z: 10,
                    direction: 0x84,
                    hue: 0x83EA,
                    status_flags: 0x00,
                    notoriety: 0x01,
                    items: vec![
                        EquippedItemInfo {
                            serial: 0x4000_0010,
                            item_id: 0x0E75,
                            layer: 0x15,
                            hue: 0,
                        },
                        EquippedItemInfo {
                            serial: 0x4100_0001,
                            item_id: 0x1F03,
                            layer: 0x16,
                            hue: 0x0455,
                        },
                    ],
                },
                &mut dst,
            )
            .expect("編碼含裝備 0x78 失敗");
        assert_eq!(dst.len(), 23 + 2 * 9);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(dst[14], 0x84);
        assert_eq!(
            u32::from_be_bytes([dst[19], dst[20], dst[21], dst[22]]),
            0x4000_0010
        );
        assert_eq!(u16::from_be_bytes([dst[23], dst[24]]), 0x0E75);
        assert_eq!(dst[25], 0x15);
        assert_eq!(u16::from_be_bytes([dst[26], dst[27]]), 0);
        assert_eq!(
            u32::from_be_bytes([dst[28], dst[29], dst[30], dst[31]]),
            0x4100_0001
        );
        assert_eq!(u16::from_be_bytes([dst[32], dst[33]]), 0x1F03);
        assert_eq!(dst[34], 0x16);
        assert_eq!(u16::from_be_bytes([dst[35], dst[36]]), 0x0455);
        assert_eq!(&dst[37..41], &[0, 0, 0, 0]);

        // 0x2E EquipUpdate (15 bytes)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::EquipUpdate {
                    item_serial: 0x4000_0010,
                    item_id: 0x0E75,
                    layer: 0x15,
                    parent_serial: 0x10,
                    hue: 0,
                },
                &mut dst,
            )
            .expect("編碼 0x2E 失敗");
        assert_eq!(dst.len(), 15);
        assert_eq!(dst[0], 0x2E);
        assert_eq!(
            u32::from_be_bytes([dst[1], dst[2], dst[3], dst[4]]),
            0x4000_0010
        );
        assert_eq!(u16::from_be_bytes([dst[5], dst[6]]), 0x0E75);
        assert_eq!(dst[7], 0x00);
        assert_eq!(dst[8], 0x15);
        assert_eq!(
            u32::from_be_bytes([dst[9], dst[10], dst[11], dst[12]]),
            0x10
        );
        assert_eq!(u16::from_be_bytes([dst[13], dst[14]]), 0);

        // 0x20 DrawPlayer 與 0x77 UpdateMobile 保留跑步位元 0x80
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::DrawPlayer {
                    serial: 0x10,
                    body_type: 400,
                    hue: 0x83EA,
                    status_flags: 0,
                    x: 100,
                    y: 200,
                    direction: 0x83,
                    z: 0,
                },
                &mut dst,
            )
            .expect("編碼 0x20 失敗");
        assert_eq!(dst[17], 0x83);

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::UpdateMobile {
                    serial: 0x10,
                    body_type: 400,
                    x: 100,
                    y: 200,
                    z: 0,
                    direction: 0x85,
                    hue: 0x83EA,
                    status_flags: 0,
                    notoriety: 1,
                },
                &mut dst,
            )
            .expect("編碼 0x77 失敗");
        assert_eq!(dst[12], 0x85);
    }

    #[test]
    fn decode_and_encode_item_container_packets() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        // 0x06 DoubleClick
        let mut src = BytesMut::from(&[0x06, 0x40, 0x00, 0x00, 0x10][..]);
        assert!(matches!(
            codec.decode(&mut src).expect("解碼失敗"),
            Some(UoPacket::DoubleClick {
                serial: 0x4000_0010
            })
        ));

        // 0x07 PickUpItem
        let mut src = BytesMut::from(&[0x07, 0x00, 0x00, 0x01, 0x02, 0x00, 0x05][..]);
        assert!(matches!(
            codec.decode(&mut src).expect("解碼失敗"),
            Some(UoPacket::PickUpItem {
                serial: 0x0000_0102,
                amount: 5
            })
        ));

        // 0x08 DropItem (15 bytes with grid index)
        let mut src = BytesMut::from(
            &[
                0x08, 0x00, 0x00, 0x01, 0x02, 0x00, 0x64, 0x00, 0xC8, 0xFE, 0x00, 0xFF, 0xFF, 0xFF,
                0xFF,
            ][..],
        );
        assert!(matches!(
            codec.decode(&mut src).expect("解碼失敗"),
            Some(UoPacket::DropItem {
                serial: 0x0000_0102,
                x: 100,
                y: 200,
                z: -2,
                container: DROP_TO_GROUND
            })
        ));

        // 0x1A WorldItem (stacked + hue)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::WorldItem {
                    serial: 0x1234,
                    item_id: 0x0F85,
                    amount: 3,
                    x: 100,
                    y: 200,
                    z: 0,
                    hue: 0x0022,
                    light: 0,
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(dst[0], 0x1A);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());

        // 0x1A WorldItem 帶光源（X 最高位 + Y 之後插入 light byte）
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::WorldItem {
                    serial: 0x1234,
                    item_id: 0x0F6C,
                    amount: 1,
                    x: 100,
                    y: 200,
                    z: 7,
                    hue: 0,
                    light: 29,
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(dst[0], 0x1A);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        // serial(4) + item(2) => X 起點為 offset 9
        assert_eq!(u16::from_be_bytes([dst[9], dst[10]]), 0x8000 | 100);
        assert_eq!(u16::from_be_bytes([dst[11], dst[12]]), 200);
        assert_eq!(dst[13], 29);
        assert_eq!(dst[14] as i8, 7);

        // 0x24 ContainerOpen, 0x25 AddToContainer, 0x3C ContainerContent, 0x27 LiftReject
        let info = ContainerItemInfo {
            serial: 0x55,
            item_id: 0x0F85,
            amount: 1,
            x: 20,
            y: 20,
            container: 0x4000_0010,
            hue: 0,
        };
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::ContainerOpen {
                    serial: 0x4000_0010,
                    gump_id: 0x003C,
                },
                &mut dst,
            )
            .expect("編碼失敗");
        assert_eq!(dst.len(), 9);
        assert_eq!(dst[0], 0x24);
        assert_eq!(
            u32::from_be_bytes([dst[1], dst[2], dst[3], dst[4]]),
            0x4000_0010
        );
        assert_eq!(u16::from_be_bytes([dst[5], dst[6]]), 0x003C);
        assert_eq!(u16::from_be_bytes([dst[7], dst[8]]), 0x007D);

        let mut dst = BytesMut::new();
        codec
            .encode(UoPacket::ContainerContent { items: Vec::new() }, &mut dst)
            .expect("編碼空 0x3C 失敗");
        assert_eq!(&dst[..], &[0x3C, 0x00, 0x05, 0x00, 0x00]);

        let mut dst = BytesMut::new();
        codec
            .encode(UoPacket::AddToContainer(info.clone()), &mut dst)
            .expect("編碼失敗");
        assert_eq!(dst.len(), 21);
        assert_eq!(dst[0], 0x25);

        let mut dst = BytesMut::new();
        codec
            .encode(UoPacket::ContainerContent { items: vec![info] }, &mut dst)
            .expect("編碼失敗");
        assert_eq!(dst[0], 0x3C);
        assert_eq!(dst.len(), 25);

        let mut dst = BytesMut::new();
        codec
            .encode(UoPacket::LiftReject { reason: 1 }, &mut dst)
            .expect("編碼失敗");
        assert_eq!(&dst[..], &[0x27, 0x01]);
    }
}

#[cfg(test)]
mod stream_resync_codec_tests {
    use super::*;
    use bytes::BytesMut;

    fn ready_codec() -> UoCodec {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        codec
    }

    #[test]
    fn decode_ping_0x73_emits_ping() {
        let mut codec = ready_codec();
        let mut src = BytesMut::from(&[0x73u8, 0x42][..]);

        let packet = codec
            .decode(&mut src)
            .expect("解碼 0x73 不應失敗")
            .expect("應解析出 Ping");
        match packet {
            UoPacket::Ping { seed } => assert_eq!(seed, 0x42),
            other => panic!("預期 Ping，實際為 {:?}", other),
        }
        assert!(src.is_empty(), "0x73 應整包消耗 2 bytes");
    }

    #[test]
    fn decode_ping_0x73_partial_buffer_waits_without_consuming() {
        let mut codec = ready_codec();
        let mut src = BytesMut::from(&[0x73u8][..]);

        assert!(
            codec.decode(&mut src).expect("解碼不應失敗").is_none(),
            "僅 1 byte 的 0x73 應等待 seed"
        );
        assert_eq!(src.len(), 1, "資料不足時不得先行消耗");
    }

    #[test]
    fn decode_split_0xbd_waits_then_completes_without_corruption() {
        let mut codec = ready_codec();
        let version = b"7.0.102.3\0";
        let total = (3 + version.len()) as u16;

        let mut src = BytesMut::new();
        src.put_u8(0xBD);
        src.put_u16(total);
        src.put_slice(&version[..4]);

        // 分段送達：版本字串只到一半，解碼器必須「原地等待」而非先吃掉 3 bytes 標頭
        assert!(
            codec.decode(&mut src).expect("解碼不應失敗").is_none(),
            "封包未到齊時應回 Ok(None)"
        );
        assert_eq!(src.len(), 7, "未到齊的 0xBD 不得被部分消耗");

        src.put_slice(&version[4..]);
        let packet = codec
            .decode(&mut src)
            .expect("解碼不應失敗")
            .expect("補齊後應解析出版本");
        match packet {
            UoPacket::ClientVersion { version } => assert_eq!(version, "7.0.102.3"),
            other => panic!("預期 ClientVersion，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn decode_resync_budget_exhaustion_reports_invalid_data() {
        let mut codec = ready_codec();
        // 全為 0xFF 的垃圾串流無法對齊到任何已知標頭，必須在預算耗盡時中止連線，
        // 而不是無界地逐 byte 丟棄（避免 CPU 空轉與緩衝區無界成長）。
        let mut src = BytesMut::from(&vec![0xFFu8; MAX_RESYNC_PER_CALL + 16][..]);

        let err = codec.decode(&mut src).expect_err("預算耗盡應回報錯誤");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn decode_stray_nul_then_double_click_in_same_call() {
        let mut codec = ready_codec();
        let mut raw = vec![0x00u8];
        raw.extend_from_slice(&[0x06, 0x00, 0x00, 0x00, 0xAB]);
        let mut src = BytesMut::from(&raw[..]);

        let packet = codec
            .decode(&mut src)
            .expect("解碼不應失敗")
            .expect("雜散 NUL 後應解出 DoubleClick");
        match packet {
            UoPacket::DoubleClick { serial } => assert_eq!(serial, 0xAB),
            other => panic!("預期 DoubleClick，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn decode_unknown_packet_does_not_stall_following_walk() {
        let mut codec = ready_codec();
        // 0xFF 不在任何已知/略過表中：丟棄 1 byte 後必須在同一輪繼續解析 0x02
        let mut raw = vec![0xFFu8];
        raw.extend_from_slice(&[0x02, 0x03, 0x07, 0x00, 0x00, 0x00, 0x00]);
        let mut src = BytesMut::from(&raw[..]);

        let packet = codec
            .decode(&mut src)
            .expect("解碼不應失敗")
            .expect("未知封包後應解出 PlayerMove");
        match packet {
            UoPacket::PlayerMove {
                direction,
                sequence,
            } => {
                assert_eq!(direction, 0x03);
                assert_eq!(sequence, 0x07);
            }
            other => panic!("預期 PlayerMove，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    /// 依 ClassicUO 7.0.102.3 進世界初期實際送出的 `0xF1` 封包建構測試資料：
    /// `[0xF1, 0x00, 0x62, ...]`，第 2 byte 為 `0x00`、u16 BE 總長度 98 bytes。
    ///
    /// 修正前 `0xF1` 不在任何略過表中，會被當成未知封包丟棄；殘留的 `0x00`
    /// 又觸發「0x00 標頭魔數不符」，造成每次登入固定兩行重對齊警告。
    fn f1_packet_98_bytes() -> Vec<u8> {
        let mut raw = vec![0u8; 98];
        raw[0] = 0xF1;
        raw[1] = 0x00;
        raw[2] = 0x62; // u16 BE = 98
        for (i, b) in raw.iter_mut().enumerate().skip(3) {
            *b = (i as u8).wrapping_mul(7);
        }
        raw
    }

    #[test]
    fn decode_skips_f1_len_prefixed_packet_without_resync() {
        let mut codec = ready_codec();
        let mut raw = f1_packet_98_bytes();
        // 後接一個完整 0x02 移動封包，驗證略過 0xF1 後串流仍對齊
        raw.extend_from_slice(&[0x02, 0x03, 0x07, 0x00, 0x00, 0x00, 0x00]);
        let mut src = BytesMut::from(&raw[..]);

        let packet = codec
            .decode(&mut src)
            .expect("略過 0xF1 不應失敗")
            .expect("略過 0xF1 後應解析出 PlayerMove");
        match packet {
            UoPacket::PlayerMove {
                direction,
                sequence,
            } => {
                assert_eq!(direction, 0x03);
                assert_eq!(sequence, 0x07);
            }
            other => panic!("預期 PlayerMove，實際為 {:?}", other),
        }
        assert!(src.is_empty(), "0xF1 與其後封包應整包消耗完畢");
        assert_eq!(
            codec.resync_events, 0,
            "0xF1 屬已知變長封包，不得觸發任何重對齊"
        );
    }

    #[test]
    fn decode_f1_partial_buffer_waits_without_consuming() {
        let mut codec = ready_codec();
        // 只有 50 bytes：長度前綴宣稱 98，必須原地等待而非先吃掉標頭
        let raw = f1_packet_98_bytes();
        let mut src = BytesMut::from(&raw[..50]);

        assert!(
            codec.decode(&mut src).expect("解碼不應失敗").is_none(),
            "0xF1 未到齊時應回 Ok(None)"
        );
        assert_eq!(src.len(), 50, "未到齊的 0xF1 不得被部分消耗");
        assert_eq!(codec.resync_events, 0, "等待期間不應觸發重對齊");
    }

    #[test]
    fn decode_f1_invalid_len_prefix_resyncs_safely() {
        let mut codec = ready_codec();
        // 長度前綴 0x0002 小於最小值 3：視為錯位，丟棄後仍須對齊到後方完整封包，
        // 不得中止解碼或整段吞掉後續資料。
        let mut raw = vec![0xF1u8, 0x00, 0x02];
        raw.extend_from_slice(&[0x02, 0x03, 0x07, 0x00, 0x00, 0x00, 0x00]);
        let mut src = BytesMut::from(&raw[..]);

        let packet = codec
            .decode(&mut src)
            .expect("長度前綴異常不應中止解碼")
            .expect("重對齊後應解析出 PlayerMove");
        // 無效前綴的前 2 bytes 被丟棄後，殘留的 0x02（原長度低位）與後方 0x02 串接，
        // 解析出的方向值為 0x02；此處只驗證「不中止、不遺失後方封包、有紀錄重對齊」。
        assert!(
            matches!(packet, UoPacket::PlayerMove { .. }),
            "預期 PlayerMove，實際為 {:?}",
            packet
        );
        assert!(
            src.len() <= 1,
            "後方封包應已被消耗，僅允許殘留 1 byte：實際 {}",
            src.len()
        );
        assert!(codec.resync_events > 0, "長度前綴異常必須留下重對齊紀錄");
    }

    #[test]
    fn decode_classicuo_701023_post_client_version_burst_without_resync() {
        let mut codec = ready_codec();
        let mut src = BytesMut::new();

        // 1. LoginConfirm (0x1B) 後 ClassicUO 7.0.102.3 依序送出：
        //    0xBF GameWindowSize(13) -> 0xBF Language(9) -> 0xBD ClientVersion(13)
        //    -> 0x09 SingleClick(5) -> 0x34 SkillsRequest(10) -> 0xFB ShowPublicHouseContent(2)
        src.extend_from_slice(&[
            0xBF, 0x00, 0x0D, 0x00, 0x05, 0x00, 0x00, 0x03, 0x20, 0x00, 0x00, 0x02, 0x58,
        ]);
        src.extend_from_slice(&[0xBF, 0x00, 0x09, 0x00, 0x0B, b'E', b'N', b'U', 0x00]);
        let version = b"7.0.102.3\0";
        src.put_u8(0xBD);
        src.put_u16((3 + version.len()) as u16);
        src.put_slice(version);

        // 0x09 SingleClick (5 bytes) + 0x34 SkillsRequest (10 bytes)
        src.extend_from_slice(&[0x09, 0x00, 0x00, 0x00, 0x01]);
        src.extend_from_slice(&[0x34, 0xED, 0xED, 0xED, 0xED, 0x05, 0x00, 0x00, 0x00, 0x01]);

        // 以下 6 個封包合計恰好 98 bytes：2 (0xFB) + 10 (0x34) + 64 (0xB5) + 10 (0x34) + 10 (0xBF) + 2 (0xC8)
        let burst_start = src.len();
        // 0xFB ShowPublicHouseContent(false) (2 bytes, 第 2 byte 為 0x00)
        src.extend_from_slice(&[0xFB, 0x00]);
        // 2. LoginComplete (0x55) 後依序送出：
        //    0x34 StatusRequest(10) -> 0xB5 OpenChat("")(64) -> 0x34 SkillsRequest(10)
        //    -> 0xBF ClientType(10) -> 0xC8 ClientViewRange(2)
        src.extend_from_slice(&[0x34, 0xED, 0xED, 0xED, 0xED, 0x04, 0x00, 0x00, 0x00, 0x01]);
        let mut open_chat = [0u8; 64];
        open_chat[0] = 0xB5;
        src.extend_from_slice(&open_chat);
        src.extend_from_slice(&[0x34, 0xED, 0xED, 0xED, 0xED, 0x05, 0x00, 0x00, 0x00, 0x01]);
        src.extend_from_slice(&[0xBF, 0x00, 0x0A, 0x00, 0x0F, 0x0A, 0x00, 0x00, 0x00, 0x1F]);
        src.extend_from_slice(&[0xC8, 0x12]);
        assert_eq!(
            src.len() - burst_start,
            98,
            "進世界初期後續封包總長應為 98 bytes"
        );

        // 後接一個正常玩家移動封包，確認串流全程對齊
        src.extend_from_slice(&[0x02, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00]);

        let mut decoded = Vec::new();
        while let Some(pkt) = codec.decode(&mut src).expect("解碼進世界初期封包不應失敗")
        {
            decoded.push(pkt);
        }

        assert!(src.is_empty(), "所有初期封包與移動封包應消耗完畢");
        assert_eq!(
            codec.resync_events, 0,
            "ClassicUO 7.0.102.3 進世界初期封包不得觸發任何重對齊警告"
        );
        assert_eq!(decoded.len(), 9);
        assert!(matches!(
            decoded[0],
            UoPacket::ExtendedCommand {
                subcommand: 0x0005,
                ..
            }
        ));
        assert!(matches!(
            decoded[1],
            UoPacket::ExtendedCommand {
                subcommand: 0x000B,
                ..
            }
        ));
        assert!(matches!(
            decoded[2],
            UoPacket::ClientVersion { ref version } if version == "7.0.102.3"
        ));
        assert!(matches!(decoded[3], UoPacket::SingleClick { serial: 1 }));
        assert!(matches!(
            decoded[4],
            UoPacket::GetPlayerStatus {
                request_type: 0x05,
                serial: 1
            }
        ));
        assert!(matches!(
            decoded[5],
            UoPacket::GetPlayerStatus {
                request_type: 0x04,
                serial: 1
            }
        ));
        assert!(matches!(
            decoded[6],
            UoPacket::GetPlayerStatus {
                request_type: 0x05,
                serial: 1
            }
        ));
        assert!(matches!(
            decoded[7],
            UoPacket::ExtendedCommand {
                subcommand: 0x000F,
                ..
            }
        ));
        assert!(matches!(
            decoded[8],
            UoPacket::PlayerMove {
                direction: 0x04,
                sequence: 0x01
            }
        ));
    }

    #[test]
    fn decode_partial_0xfb_and_0xb5_wait_without_resync() {
        let mut codec = ready_codec();

        // 0xFB 僅到 1 byte：等待第 2 byte，不觸發重對齊
        let mut src = BytesMut::from(&[0xFBu8][..]);
        assert!(codec.decode(&mut src).expect("不應失敗").is_none());
        assert_eq!(src.len(), 1);
        assert_eq!(codec.resync_events, 0);

        src.put_u8(0x00);
        assert!(codec.decode(&mut src).expect("不應失敗").is_none());
        assert!(src.is_empty());
        assert_eq!(codec.resync_events, 0);

        // 0xB5 僅到 32 bytes：等待補齊至 64 bytes，不觸發重對齊
        let mut open_chat = [0u8; 64];
        open_chat[0] = 0xB5;
        src.extend_from_slice(&open_chat[..32]);
        assert!(codec.decode(&mut src).expect("不應失敗").is_none());
        assert_eq!(src.len(), 32);
        assert_eq!(codec.resync_events, 0);

        src.extend_from_slice(&open_chat[32..]);
        src.extend_from_slice(&[0x73, 0x09]);
        let pkt = codec
            .decode(&mut src)
            .expect("補齊 0xB5 不應失敗")
            .expect("補齊後應解出後續 Ping");
        assert!(matches!(pkt, UoPacket::Ping { seed: 0x09 }));
        assert!(src.is_empty());
        assert_eq!(codec.resync_events, 0);
    }

    #[test]
    fn decode_skips_0x9b_fixed_258_and_0xf0_0x12_len_prefixed_without_resync() {
        let mut codec = ready_codec();
        let mut src = BytesMut::new();

        // 0x9B HelpRequest：固定 258 bytes（後 257 bytes 為 0x00；若誤放變長表會觸發 258 次重對齊）
        let mut help = [0u8; 258];
        help[0] = 0x9B;
        src.extend_from_slice(&help);

        // 0xF0 Krrios / ClassicUO 擴充（u16 BE 總長度前綴，例如 5 bytes）
        src.extend_from_slice(&[0xF0, 0x00, 0x05, 0x01, 0x00]);

        // 後接 Ping 驗證串流對齊（0x12 已改為真實解碼，不再在此路徑串流跳過）
        src.extend_from_slice(&[0x73, 0x7A]);

        let help_pkt = codec
            .decode(&mut src)
            .expect("解析 0x9B 不應失敗")
            .expect("應解析出 HelpRequest");
        assert!(matches!(help_pkt, UoPacket::HelpRequest));

        let pkt = codec
            .decode(&mut src)
            .expect("略過 0xF0/0x12 不應失敗")
            .expect("應解析出後續 Ping");
        assert!(matches!(pkt, UoPacket::Ping { seed: 0x7A }));
        assert!(src.is_empty());
        assert_eq!(
            codec.resync_events, 0,
            "0x9B/0xF0/0x12 皆應正確消費且不觸發重對齊"
        );
    }
}

#[cfg(test)]
mod paperdoll_buttons_codec_tests {
    use super::*;
    use bytes::BytesMut;

    fn ready_codec() -> UoCodec {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        codec
    }

    #[test]
    fn decode_0x34_status_and_skills_and_partial_wait() {
        let mut codec = ready_codec();

        // 不足 10 bytes 時應等待不消耗
        let mut partial = BytesMut::from(&[0x34u8, 0xED, 0xED, 0xED, 0xED][..]);
        assert!(codec.decode(&mut partial).expect("解碼不應失敗").is_none());
        assert_eq!(partial.len(), 5);

        // 補齊 0x05 Skills Request
        partial.extend_from_slice(&[STATUS_REQUEST_SKILLS, 0x00, 0x00, 0x00, 0x42]);
        let pkt = codec
            .decode(&mut partial)
            .expect("解碼 0x34 失敗")
            .expect("應解析出 GetPlayerStatus");
        assert!(matches!(
            pkt,
            UoPacket::GetPlayerStatus {
                request_type: STATUS_REQUEST_SKILLS,
                serial: 0x42
            }
        ));
        assert!(partial.is_empty());

        // 0x04 Basic Status Request
        let mut basic = BytesMut::from(
            &[
                0x34,
                0xED,
                0xED,
                0xED,
                0xED,
                STATUS_REQUEST_BASIC,
                0x12,
                0x34,
                0x56,
                0x78,
            ][..],
        );
        let pkt = codec
            .decode(&mut basic)
            .expect("解碼 0x34 失敗")
            .expect("應解析出 GetPlayerStatus");
        assert!(matches!(
            pkt,
            UoPacket::GetPlayerStatus {
                request_type: STATUS_REQUEST_BASIC,
                serial: 0x1234_5678
            }
        ));
    }

    #[test]
    fn roundtrip_0x72_war_mode_and_encode_0x3a_send_skills() {
        let mut codec = ready_codec();

        // 0x72 編碼與解碼
        for war in [true, false] {
            let mut dst = BytesMut::new();
            codec
                .encode(UoPacket::WarMode { war }, &mut dst)
                .expect("編碼 0x72 失敗");
            assert_eq!(&dst[..], &[0x72, u8::from(war), 0x00, 0x32, 0x00]);
            let decoded = codec
                .decode(&mut dst)
                .expect("解碼 0x72 失敗")
                .expect("應解析出 WarMode");
            assert!(matches!(decoded, UoPacket::WarMode { war: w } if w == war));
            assert!(dst.is_empty());
        }

        // 0x3A SendSkills (type=0x02, 1-based id, 9B/筆, 0x0000 結尾)
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::SendSkills {
                    skills: vec![
                        SkillEntryInfo {
                            skill_id: 0,
                            value: 500,
                            base_value: 450,
                            lock: 0,
                            cap: 1000,
                        },
                        SkillEntryInfo {
                            skill_id: 2,
                            value: 755,
                            base_value: 755,
                            lock: 2,
                            cap: 1000,
                        },
                    ],
                },
                &mut dst,
            )
            .expect("編碼 0x3A 失敗");

        assert_eq!(dst.len(), 4 + 2 * 9 + 2);
        assert_eq!(dst[0], 0x3A);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(dst[3], 0x02);
        // 第一筆：0-based 0 -> 1-based 1
        assert_eq!(u16::from_be_bytes([dst[4], dst[5]]), 1);
        assert_eq!(u16::from_be_bytes([dst[6], dst[7]]), 500);
        assert_eq!(u16::from_be_bytes([dst[8], dst[9]]), 450);
        assert_eq!(dst[10], 0);
        assert_eq!(u16::from_be_bytes([dst[11], dst[12]]), 1000);
        // 第二筆：0-based 2 -> 1-based 3
        assert_eq!(u16::from_be_bytes([dst[13], dst[14]]), 3);
        assert_eq!(u16::from_be_bytes([dst[15], dst[16]]), 755);
        assert_eq!(u16::from_be_bytes([dst[17], dst[18]]), 755);
        assert_eq!(dst[19], 2);
        assert_eq!(u16::from_be_bytes([dst[20], dst[21]]), 1000);
        // 結尾 0x0000
        assert_eq!(&dst[22..24], &[0x00, 0x00]);
    }

    #[test]
    fn decode_and_encode_0xb8_char_profile() {
        let mut codec = ready_codec();

        // 讀取模式：8 bytes
        let mut read_req = BytesMut::from(&[0xB8, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x10][..]);
        let pkt = codec
            .decode(&mut read_req)
            .expect("解碼 0xB8 讀取失敗")
            .expect("應解析出 CharProfileRequest");
        assert!(matches!(
            pkt,
            UoPacket::CharProfileRequest {
                update: false,
                serial: 0x10,
                ref text
            } if text.is_empty()
        ));

        // 寫入模式：含 UTF-16BE "Hi!"
        let units: Vec<u16> = "Hi!".encode_utf16().collect();
        let total = 12 + units.len() * 2 + 2;
        let mut write_req = BytesMut::new();
        write_req.put_u8(0xB8);
        write_req.put_u16(total as u16);
        write_req.put_u8(0x01);
        write_req.put_u32(0x10);
        write_req.put_u16(0x0001);
        write_req.put_u16(units.len() as u16);
        for u in units {
            write_req.put_u16(u);
        }
        write_req.put_u16(0);

        let pkt = codec
            .decode(&mut write_req)
            .expect("解碼 0xB8 寫入失敗")
            .expect("應解析出 CharProfileRequest");
        assert!(matches!(
            pkt,
            UoPacket::CharProfileRequest {
                update: true,
                serial: 0x10,
                ref text
            } if text == "Hi!"
        ));

        // 出站回應：驗證 header -> footer -> body 順序
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::CharProfileResponse {
                    serial: 0x10,
                    header: "Arthur".to_string(),
                    footer: "FTR".to_string(),
                    body: "BDY".to_string(),
                },
                &mut dst,
            )
            .expect("編碼 0xB8 回應失敗");
        assert_eq!(dst[0], 0xB8);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(u32::from_be_bytes([dst[3], dst[4], dst[5], dst[6]]), 0x10);
        // header: "Arthur\0" @7..14
        assert_eq!(&dst[7..14], b"Arthur\0");
        // footer: "FTR\0" UTF-16BE @14..22
        assert_eq!(&dst[14..22], &[0, b'F', 0, b'T', 0, b'R', 0, 0]);
        // body: "BDY\0" UTF-16BE @22..30
        assert_eq!(&dst[22..30], &[0, b'B', 0, b'D', 0, b'Y', 0, 0]);
    }

    #[test]
    fn decode_0xbf_0xd7_and_encode_0xb0_generic_gump() {
        let mut codec = ready_codec();

        // 0xBF Virtue (0x001F)
        let mut bf = BytesMut::from(&[0xBF, 0x00, 0x09, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x01][..]);
        let pkt = codec
            .decode(&mut bf)
            .expect("解碼 0xBF 失敗")
            .expect("應解析出 ExtendedCommand");
        assert!(matches!(
            pkt,
            UoPacket::ExtendedCommand {
                subcommand: EXTENDED_CMD_VIRTUE,
                ref payload
            } if payload == &[0x00, 0x00, 0x00, 0x01]
        ));

        // 0xBF 異常長度重對齊（0xFFFF 超出 3..=2048 上限，丟棄異常標頭後接續解出 Ping）
        let mut bad_bf = BytesMut::from(&[0xBF, 0xFF, 0xFF, 0x73, 0x55][..]);
        let pkt = codec
            .decode(&mut bad_bf)
            .expect("0xBF 長度異常應安全重對齊")
            .expect("重對齊後應解出 Ping");
        assert!(matches!(pkt, UoPacket::Ping { seed: 0x55 }));
        assert!(codec.resync_events > 0);

        // 0xD7 Quest (0x0032) 與 Guild (0x0028)，以及過短封包安全略過
        let mut d7 = BytesMut::new();
        d7.extend_from_slice(&[0xD7, 0x00, 0x05, 0x00, 0x01]); // 過短（<9 bytes），略過不回報錯誤
        d7.extend_from_slice(&[0xD7, 0x00, 0x09, 0x00, 0x00, 0x00, 0x10, 0x00, 0x32]);
        d7.extend_from_slice(&[0xD7, 0x00, 0x0A, 0x00, 0x00, 0x00, 0x10, 0x00, 0x28, 0x07]);

        let p1 = codec
            .decode(&mut d7)
            .expect("解碼 0xD7 Quest 失敗")
            .expect("應解析出 Quest EncodedCommand");
        assert!(matches!(
            p1,
            UoPacket::EncodedCommand {
                serial: 0x10,
                subcommand: ENCODED_CMD_QUEST,
                ref payload
            } if payload.is_empty()
        ));

        let p2 = codec
            .decode(&mut d7)
            .expect("解碼 0xD7 Guild 失敗")
            .expect("應解析出 Guild EncodedCommand");
        assert!(matches!(
            p2,
            UoPacket::EncodedCommand {
                serial: 0x10,
                subcommand: ENCODED_CMD_GUILD,
                ref payload
            } if payload == &[0x07]
        ));
        assert!(d7.is_empty());

        // 0xB0 GenericGump 編碼
        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::GenericGump {
                    serial: 0x10,
                    gump_id: 0x5155_4553,
                    x: 100,
                    y: 120,
                    layout: "{ page 0 }".to_string(),
                    text_lines: vec!["Quests".to_string(), "任務".to_string()],
                },
                &mut dst,
            )
            .expect("編碼 0xB0 失敗");

        assert_eq!(dst[0], 0xB0);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(u32::from_be_bytes([dst[3], dst[4], dst[5], dst[6]]), 0x10);
        assert_eq!(
            u32::from_be_bytes([dst[7], dst[8], dst[9], dst[10]]),
            0x5155_4553
        );
        assert_eq!(
            u32::from_be_bytes([dst[11], dst[12], dst[13], dst[14]]),
            100
        );
        assert_eq!(
            u32::from_be_bytes([dst[15], dst[16], dst[17], dst[18]]),
            120
        );
        let layout_len = u16::from_be_bytes([dst[19], dst[20]]) as usize;
        assert_eq!(layout_len, "{ page 0 }".len());
        assert_eq!(&dst[21..21 + layout_len], b"{ page 0 }");
        let lines_pos = 21 + layout_len;
        assert_eq!(u16::from_be_bytes([dst[lines_pos], dst[lines_pos + 1]]), 2);
        // 第一行 "Quests" (6 chars)
        let l0_len = u16::from_be_bytes([dst[lines_pos + 2], dst[lines_pos + 3]]) as usize;
        assert_eq!(l0_len, 6);
    }

    #[test]
    fn decode_0xbf_0xd7_weapon_ability_subcommands_preserve_payload() {
        let mut codec = ready_codec();

        // 0xBF 0x001C CastSpell（法術書圖示）：payload 為 2-byte 法術 ID
        let mut bf = BytesMut::new();
        bf.extend_from_slice(&[0xBF, 0x00, 0x07, 0x00, 0x1C, 0x00, 0x0B]);
        bf.extend_from_slice(&[0xBF, 0x00, 0x07, 0x00, 0x19, 0x00, 0x03]);
        bf.extend_from_slice(&[0xBF, 0x00, 0x09, 0x00, 0x21, 0x00, 0x00, 0x00, 0x00]);

        let p1 = codec
            .decode(&mut bf)
            .expect("解碼 0xBF 0x001C 失敗")
            .expect("應解析出 CastSpell ExtendedCommand");
        assert!(matches!(
            p1,
            UoPacket::ExtendedCommand {
                subcommand: EXTENDED_CMD_CAST_SPELL,
                ref payload
            } if payload == &[0x00, 0x0B]
        ));

        let p2 = codec
            .decode(&mut bf)
            .expect("解碼 0xBF 0x0019 失敗")
            .expect("應解析出 ToggleSpecialAbility ExtendedCommand");
        assert!(matches!(
            p2,
            UoPacket::ExtendedCommand {
                subcommand: EXTENDED_CMD_TOGGLE_SPECIAL_ABILITY,
                ref payload
            } if payload == &[0x00, 0x03]
        ));

        let p3 = codec
            .decode(&mut bf)
            .expect("解碼 0xBF 0x0021 失敗")
            .expect("應解析出 ClearAbility ExtendedCommand");
        assert!(matches!(
            p3,
            UoPacket::ExtendedCommand {
                subcommand: EXTENDED_CMD_CLEAR_ABILITY,
                ref payload
            } if payload == &[0x00, 0x00, 0x00, 0x00]
        ));
        assert!(bf.is_empty(), "0xBF 戰技子命令應完整消耗");

        // 0xD7 0x0019 SetWeaponAbility（4-byte）與 0x000A ToggleSpecialMove（2-byte）
        let mut d7 = BytesMut::new();
        d7.extend_from_slice(&[
            0xD7, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x10, 0x00, 0x19, 0x00, 0x00, 0x00, 0x03,
        ]);
        d7.extend_from_slice(&[
            0xD7, 0x00, 0x0B, 0x00, 0x00, 0x00, 0x10, 0x00, 0x0A, 0x00, 0x02,
        ]);

        let p4 = codec
            .decode(&mut d7)
            .expect("解碼 0xD7 0x0019 失敗")
            .expect("應解析出 SetWeaponAbility EncodedCommand");
        assert!(matches!(
            p4,
            UoPacket::EncodedCommand {
                serial: 0x10,
                subcommand: ENCODED_CMD_SET_WEAPON_ABILITY,
                ref payload
            } if payload == &[0x00, 0x00, 0x00, 0x03]
        ));

        let p5 = codec
            .decode(&mut d7)
            .expect("解碼 0xD7 0x000A 失敗")
            .expect("應解析出 ToggleSpecialMove EncodedCommand");
        assert!(matches!(
            p5,
            UoPacket::EncodedCommand {
                serial: 0x10,
                subcommand: ENCODED_CMD_TOGGLE_SPECIAL_MOVE,
                ref payload
            } if payload == &[0x00, 0x02]
        ));
        assert!(d7.is_empty(), "0xD7 戰技子命令應完整消耗");

        // 出站 0xBF 0x0021 清除圖示：BF + len(9) + 0x0021 + serial(4)
        let mut out = BytesMut::new();
        codec
            .encode(
                UoPacket::ClearAbilityIcon {
                    serial: 0x0000_0010,
                },
                &mut out,
            )
            .expect("編碼 ClearAbilityIcon 失敗");
        assert_eq!(
            &out[..],
            &[0xBF, 0x00, 0x09, 0x00, 0x21, 0x00, 0x00, 0x00, 0x10]
        );
    }
}

#[cfg(test)]
mod logout_disconnect_codec_tests {
    use super::*;
    use bytes::BytesMut;

    fn ready_codec() -> UoCodec {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        codec
    }

    #[test]
    fn decode_disconnect_notification_0x01_and_partial_wait() {
        let mut codec = ready_codec();

        // 不足 5 bytes 時應等待且不得消耗緩衝區
        let mut partial = BytesMut::from(&[0x01u8, 0xFF, 0xFF][..]);
        assert!(codec.decode(&mut partial).expect("解碼不應失敗").is_none());
        assert_eq!(partial.len(), 3);
        assert_eq!(codec.resync_events, 0);

        // 補齊 5 bytes 後接 0x73 Ping，驗證整包消耗且串流維持對齊
        partial.extend_from_slice(&[0xFF, 0xFF, 0x73, 0x33]);
        let p1 = codec
            .decode(&mut partial)
            .expect("解碼 0x01 失敗")
            .expect("應解析出 DisconnectNotification");
        assert!(matches!(p1, UoPacket::DisconnectNotification));

        let p2 = codec
            .decode(&mut partial)
            .expect("解碼後續 0x73 失敗")
            .expect("應解析出 Ping");
        assert!(matches!(p2, UoPacket::Ping { seed: 0x33 }));
        assert!(partial.is_empty());
        assert_eq!(codec.resync_events, 0);
    }

    #[test]
    fn decode_logout_request_0xd1_and_partial_wait() {
        let mut codec = ready_codec();

        // 僅 1 byte 時應等待不消耗
        let mut src = BytesMut::from(&[0xD1u8][..]);
        assert!(codec.decode(&mut src).expect("解碼不應失敗").is_none());
        assert_eq!(src.len(), 1);
        assert_eq!(codec.resync_events, 0);

        // 補齊為 2 bytes [0xD1, 0x01]
        src.put_u8(0x01);
        let pkt = codec
            .decode(&mut src)
            .expect("解碼 0xD1 失敗")
            .expect("應解析出 LogoutRequest");
        assert!(matches!(pkt, UoPacket::LogoutRequest));
        assert!(src.is_empty());
        assert_eq!(codec.resync_events, 0);
    }

    #[test]
    fn encode_logout_confirm_0xd1() {
        let mut codec = ready_codec();
        let mut dst = BytesMut::new();
        codec
            .encode(UoPacket::LogoutConfirm, &mut dst)
            .expect("編碼 0xD1 LogoutConfirm 失敗");
        assert_eq!(&dst[..], &[0xD1, 0x01]);
    }

    #[test]
    fn decode_keyword_unicode_speech_utf16_text() {
        let mut codec = ready_codec();

        // type=0xC0(Say+keyword)、1 個 keyword(0x0002="bank")、UTF-16BE "bank"
        let mut packet = vec![0xADu8, 0x00, 0x19, 0xC0, 0x00, 0x00, 0x00, 0x03];
        packet.extend_from_slice(b"ENU\0");
        packet.extend_from_slice(&[0x00, 0x10, 0x02]);
        packet.extend_from_slice(&[0x00, 0x62, 0x00, 0x61, 0x00, 0x6E, 0x00, 0x6B, 0x00, 0x00]);
        let mut src = BytesMut::from(&packet[..]);

        let packet = codec
            .decode(&mut src)
            .expect("解碼 0xAD keyword 失敗")
            .expect("應解析出 UnicodeSpeech");
        match packet {
            UoPacket::UnicodeSpeech {
                speech_type,
                language,
                text,
                keywords,
                ..
            } => {
                assert_eq!(speech_type, 0xC0);
                assert_eq!(language, "ENU");
                assert_eq!(keywords, vec![0x0002]);
                assert_eq!(text, "bank");
            }
            other => panic!("預期 UnicodeSpeech，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn decode_keyword_unicode_speech_ascii_text() {
        let mut codec = ready_codec();

        // 2 個 keyword(0x0002, 0x0003)，keyword 區段共 5 bytes，ASCII 文字 "bank"
        let mut packet = vec![0xADu8, 0x00, 0x16, 0xC0, 0x00, 0x00, 0x00, 0x03];
        packet.extend_from_slice(b"ENU\0");
        packet.extend_from_slice(&[0x00, 0x20, 0x02, 0x00, 0x30]);
        packet.extend_from_slice(b"bank\0");
        let mut src = BytesMut::from(&packet[..]);

        let packet = codec
            .decode(&mut src)
            .expect("解碼 0xAD keyword 失敗")
            .expect("應解析出 UnicodeSpeech");
        match packet {
            UoPacket::UnicodeSpeech { text, keywords, .. } => {
                assert_eq!(keywords, vec![0x0002, 0x0003]);
                assert_eq!(text, "bank");
            }
            other => panic!("預期 UnicodeSpeech，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn test_encode_decode_open_buy_window_0x74() {
        let packet = UoPacket::OpenBuyWindow {
            container_serial: 0x40_01_02_03,
            items: vec![
                VendorBuyEntry {
                    price: 100,
                    desc: String::new(),
                },
                VendorBuyEntry {
                    price: 25,
                    desc: "Bread".to_string(),
                },
            ],
        };
        let mut dst = BytesMut::new();
        let mut encoder = UoCodec::new();
        encoder
            .encode(packet, &mut dst)
            .expect("編碼應成功");
        // 0x74：header(8) + entry0(4+1+0=5) + entry1(4+1+5=10) = 23（無 NUL）
        assert_eq!(dst[0], 0x74);
        assert_eq!(&dst[1..3], &[0x00, 0x17]);
        assert_eq!(&dst[3..7], &[0x40, 0x01, 0x02, 0x03]);
        assert_eq!(dst[7], 2);
        // entry 0: price=100, nameLen=0（無 NUL）
        assert_eq!(&dst[8..12], &[0x00, 0x00, 0x00, 0x64]);
        assert_eq!(dst[12], 0);
        // entry 1: price=25, nameLen=5, b"Bread"（無 NUL）
        assert_eq!(&dst[13..17], &[0x00, 0x00, 0x00, 0x19]);
        assert_eq!(dst[17], 5);
        assert_eq!(&dst[18..23], b"Bread");
        assert_eq!(dst.len(), 23);
    }

    #[test]
    fn test_encode_open_buy_window_0x74_truncates_overlong_desc() {
        let overlong = "A".repeat(260);
        let packet = UoPacket::OpenBuyWindow {
            container_serial: 0x40_00_00_10,
            items: vec![
                VendorBuyEntry {
                    price: 123,
                    desc: overlong,
                },
                VendorBuyEntry {
                    price: 55,
                    desc: "Shield".to_string(),
                },
            ],
        };
        let mut dst = BytesMut::new();
        let mut encoder = UoCodec::new();
        encoder
            .encode(packet, &mut dst)
            .expect("超長 ASCII 描述應截斷至 255 而不 panic");
        // header(8) + entry0(4+1+255=260) + entry1(4+1+6=11) = 279
        assert_eq!(dst[0], 0x74);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]) as usize, dst.len());
        assert_eq!(dst.len(), 279);
        assert_eq!(dst[7], 2);
        // entry 0: 順序與 price 保持不變，nameLen=255
        assert_eq!(&dst[8..12], &123i32.to_be_bytes());
        assert_eq!(dst[12], 255);
        assert_eq!(&dst[13..268], vec![b'A'; 255].as_slice());
        // entry 1: 順序與 price 保持不變，nameLen=6, b"Shield"
        assert_eq!(&dst[268..272], &55i32.to_be_bytes());
        assert_eq!(dst[272], 6);
        assert_eq!(&dst[273..279], b"Shield");
    }

    #[test]
    fn test_encode_decode_vendor_sell_list_0x9e() {
        let packet = UoPacket::VendorSellList {
            vendor_serial: 0x00_01_02_03,
            items: vec![VendorListEntry {
                item_serial: 0x04_05_06_07,
                item_id: 0x12_34,
                amount: 3,
                weight: 20,
                price: 50,
            }],
        };
        let mut dst = BytesMut::new();
        let mut encoder = UoCodec::new();
        encoder.encode(packet, &mut dst).expect("編碼應成功");
        // 0x9E：header(9) + entry(serial(4)+graphic(2)+hue(2)+amount(2)+price(2)+nameLen(2)) = 23
        let expected: &[u8] = &[
            0x9E, 0x00, 0x17, // opcode + total_len (23)
            0x00, 0x01, 0x02, 0x03, // vendor_serial
            0x00, 0x01, // count = 1
            0x04, 0x05, 0x06, 0x07, // item_serial
            0x12, 0x34, // graphic = item_id
            0x00, 0x00, // hue = 0
            0x00, 0x03, // amount = 3 (非 weight=20)
            0x00, 0x32, // price = 50 (u16)
            0x00, 0x00, // nameLen = 0 (空字串)
        ];
        assert_eq!(&dst[..], expected);
    }

    #[test]
    fn test_encode_vendor_sell_list_0x9e_empty_list() {
        let packet = UoPacket::VendorSellList {
            vendor_serial: 0x10_20_30_40,
            items: Vec::new(),
        };
        let mut dst = BytesMut::new();
        let mut encoder = UoCodec::new();
        encoder.encode(packet, &mut dst).expect("空清單編碼應成功");
        assert_eq!(
            &dst[..],
            &[
                0x9E, 0x00, 0x09, // opcode + total_len (9)
                0x10, 0x20, 0x30, 0x40, // vendor_serial
                0x00, 0x00, // count = 0
            ]
        );
    }

    #[test]
    fn test_encode_vendor_sell_list_0x9e_skips_price_over_u16_max() {
        let packet = UoPacket::VendorSellList {
            vendor_serial: 0xAA_BB_CC_DD,
            items: vec![
                VendorListEntry {
                    item_serial: 0x11_11_11_11,
                    item_id: 0x0F_51,
                    amount: 1,
                    weight: 2,
                    price: u32::from(u16::MAX),
                },
                VendorListEntry {
                    item_serial: 0x22_22_22_22,
                    item_id: 0x0E_76,
                    amount: 5,
                    weight: 10,
                    price: u32::from(u16::MAX) + 1,
                },
                VendorListEntry {
                    item_serial: 0x33_33_33_33,
                    item_id: 0x13_B9,
                    amount: 2,
                    weight: 8,
                    price: 100,
                },
            ],
        };
        let mut dst = BytesMut::new();
        let mut encoder = UoCodec::new();
        encoder.encode(packet, &mut dst).expect("編碼應成功");

        let expected: &[u8] = &[
            0x9E, 0x00, 0x25, // opcode + total_len (9 + 2*14 = 37)
            0xAA, 0xBB, 0xCC, 0xDD, // vendor_serial
            0x00, 0x02, // count = 2 (略過 1 筆)
            // entry 0: price = 65535
            0x11, 0x11, 0x11, 0x11, // serial
            0x0F, 0x51, // graphic
            0x00, 0x00, // hue = 0
            0x00, 0x01, // amount = 1
            0xFF, 0xFF, // price = 65535
            0x00, 0x00, // nameLen = 0
            // entry 1: price = 100
            0x33, 0x33, 0x33, 0x33, // serial
            0x13, 0xB9, // graphic
            0x00, 0x00, // hue = 0
            0x00, 0x02, // amount = 2
            0x00, 0x64, // price = 100
            0x00, 0x00, // nameLen = 0
        ];
        assert_eq!(&dst[..], expected);
        assert!(
            !dst.windows(4).any(|w| w == [0x22, 0x22, 0x22, 0x22]),
            "price > u16::MAX 的項目不得出現於封包"
        );

        // 全部項目皆超過 u16::MAX 時，回落為 count = 0 空封包
        let all_overflow = UoPacket::VendorSellList {
            vendor_serial: 0x01_02_03_04,
            items: vec![VendorListEntry {
                item_serial: 0x99_99_99_99,
                item_id: 0x0F_51,
                amount: 1,
                weight: 1,
                price: u32::MAX,
            }],
        };
        let mut dst_all = BytesMut::new();
        encoder
            .encode(all_overflow, &mut dst_all)
            .expect("全部略過時仍應編出空封包");
        assert_eq!(
            &dst_all[..],
            &[0x9E, 0x00, 0x09, 0x01, 0x02, 0x03, 0x04, 0x00, 0x00]
        );
    }

    #[test]
    fn test_decode_buy_items_0x3b() {
        // 0x3B：opcode(1)+len(2)+vendor_serial(4)+count(2)+entry(item_serial(4)+amount(2)) = 15
        let mut packet = vec![
            0x3B, 0x00, 0x0F, // opcode + 長度 15
            0x00, 0x01, 0x02, 0x03, // vendor_serial
            0x00, 0x01, // count = 1
            0x04, 0x05, 0x06, 0x07, 0x00, 0x0A, // item_serial, amount = 10
        ];
        let mut src = BytesMut::from(&packet[..]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec
            .decode(&mut src)
            .expect("解碼 0x3B 應成功")
            .expect("應解析出 BuyItems");
        match decoded {
            UoPacket::BuyItems {
                vendor_serial,
                items,
            } => {
                assert_eq!(vendor_serial, 0x00_01_02_03);
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].item_serial, 0x04_05_06_07);
                assert_eq!(items[0].amount, 10);
            }
            other => panic!("預期 BuyItems，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn test_decode_sell_items_0x9f() {
        // 0x9F：opcode(1)+len(2)+vendor_serial(4)+count(2)+2*entry(12) = 21
        let mut packet = vec![
            0x9F, 0x00, 0x15, // opcode + 長度 21
            0x00, 0x01, 0x02, 0x03, // vendor_serial
            0x00, 0x02, // count = 2
            0x04, 0x05, 0x06, 0x07, 0x00, 0x0A, // entry 1
            0x08, 0x09, 0x0A, 0x0B, 0x00, 0x14, // entry 2, amount = 20
        ];
        let mut src = BytesMut::from(&packet[..]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec
            .decode(&mut src)
            .expect("解碼 0x9F 應成功")
            .expect("應解析出 SellItems");
        match decoded {
            UoPacket::SellItems {
                vendor_serial,
                items,
            } => {
                assert_eq!(vendor_serial, 0x00_01_02_03);
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].item_serial, 0x04_05_06_07);
                assert_eq!(items[0].amount, 10);
                assert_eq!(items[1].item_serial, 0x08_09_0A_0B);
                assert_eq!(items[1].amount, 20);
            }
            other => panic!("預期 SellItems，實際為 {:?}", other),
        }
        assert!(src.is_empty());
    }

    #[test]
    fn test_decode_0x3b_count_mismatch_is_rejected() {
        // 宣告 count=1 但緩衝只夠 header，應安全丟棄而非 panic
        let mut packet = vec![
            0x3B, 0x00, 0x09, // 長度 9（只有 header）
            0x00, 0x01, 0x02, 0x03, // vendor_serial
            0x00, 0x01, // count = 1（但無條目資料）
        ];
        let mut src = BytesMut::from(&packet[..]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let result = codec.decode(&mut src).expect("解碼不應回傳 Err");
        assert!(result.is_none() || matches!(result, Some(UoPacket::BuyItems { .. })));
    }

    #[test]
    fn test_0x98_mobile_name_roundtrip() {
        let mut src = BytesMut::from(&[0x98u8, 0x00, 0x07, 0x00, 0x00, 0x12, 0x34][..]);
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let decoded = codec
            .decode(&mut src)
            .expect("解碼 0x98 應成功")
            .expect("應解析出 MobileNameRequest");
        assert!(matches!(
            decoded,
            UoPacket::MobileNameRequest {
                serial: 0x0000_1234
            }
        ));

        let mut dst = BytesMut::new();
        codec
            .encode(
                UoPacket::MobileNameResponse {
                    serial: 0x0000_1234,
                    name: "銀行員".to_string(),
                },
                &mut dst,
            )
            .expect("編碼 0x98 回應應成功");
        assert_eq!(dst.len(), 37);
        assert_eq!(dst[0], 0x98);
        assert_eq!(u16::from_be_bytes([dst[1], dst[2]]), 37);
        assert_eq!(u32::from_be_bytes([dst[3], dst[4], dst[5], dst[6]]), 0x1234);
        assert!(dst[7..].starts_with("銀行員".as_bytes()));
        assert_eq!(dst[36], 0);
    }

    #[test]
    fn encode_secure_trade_0x6f_packets() {
        let mut codec = UoCodec::new();
        let mut with_name = BytesMut::new();
        codec
            .encode(
                UoPacket::SecureTrade {
                    action: 0,
                    serial: 0x0000_0022,
                    first_container: 0x4100_0001,
                    second_container: 0x4100_0002,
                    name: Some("Bob".to_string()),
                },
                &mut with_name,
            )
            .expect("編碼 0x6F 初始化封包應成功");
        assert_eq!(with_name.len(), 47);
        assert_eq!(with_name[0], 0x6F);
        assert_eq!(u16::from_be_bytes([with_name[1], with_name[2]]), 47);
        assert_eq!(with_name[3], 0);
        assert_eq!(
            u32::from_be_bytes([with_name[4], with_name[5], with_name[6], with_name[7]]),
            0x0000_0022
        );
        assert_eq!(
            u32::from_be_bytes([with_name[8], with_name[9], with_name[10], with_name[11]]),
            0x4100_0001
        );
        assert_eq!(
            u32::from_be_bytes([with_name[12], with_name[13], with_name[14], with_name[15]]),
            0x4100_0002
        );
        assert_eq!(with_name[16], 1);
        assert_eq!(&with_name[17..20], b"Bob");
        assert!(with_name[20..47].iter().all(|&b| b == 0));

        let mut without_name = BytesMut::new();
        codec
            .encode(
                UoPacket::SecureTrade {
                    action: 1,
                    serial: 0x4100_0001,
                    first_container: 0,
                    second_container: 0,
                    name: None,
                },
                &mut without_name,
            )
            .expect("編碼無名稱 0x6F 封包應成功");
        assert_eq!(without_name.len(), 17);
        assert_eq!(u16::from_be_bytes([without_name[1], without_name[2]]), 17);
        assert_eq!(without_name[16], 0);
    }

    #[test]
    fn decode_secure_trade_0x6f_confirmation_packets() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;

        // 勾選確認：action=2, serial=0x4100_0001, first_container=1, second_container=0
        let mut check_bytes = BytesMut::new();
        codec
            .encode(
                UoPacket::SecureTrade {
                    action: 2,
                    serial: 0x4100_0001,
                    first_container: 1,
                    second_container: 0,
                    name: None,
                },
                &mut check_bytes,
            )
            .expect("編碼 0x6F 確認封包應成功");

        let decoded = codec
            .decode(&mut check_bytes)
            .expect("解碼 0x6F 確認封包不應失敗")
            .expect("應解析出 SecureTrade");
        assert!(matches!(
            decoded,
            UoPacket::SecureTrade {
                action: 2,
                serial: 0x4100_0001,
                first_container: 1,
                second_container: 0,
                name: None,
            }
        ));

        // 取消確認：action=2, first_container=0, second_container=0
        let mut uncheck_bytes = BytesMut::new();
        codec
            .encode(
                UoPacket::SecureTrade {
                    action: 2,
                    serial: 0x4100_0001,
                    first_container: 0,
                    second_container: 0,
                    name: None,
                },
                &mut uncheck_bytes,
            )
            .expect("編碼 0x6F 取消確認封包應成功");

        let decoded_uncheck = codec
            .decode(&mut uncheck_bytes)
            .expect("解碼 0x6F 取消確認封包不應失敗")
            .expect("應解析出 SecureTrade");
        assert!(matches!(
            decoded_uncheck,
            UoPacket::SecureTrade {
                action: 2,
                serial: 0x4100_0001,
                first_container: 0,
                second_container: 0,
                name: None,
            }
        ));
    }
}

#[cfg(test)]
mod party_codec_tests {
    use super::*;
    use bytes::BytesMut;

    fn encode_one(packet: UoPacket) -> BytesMut {
        let mut dst = BytesMut::new();
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        codec
            .encode(packet, &mut dst)
            .expect("編碼 0xBF 出站封包應成功");
        dst
    }

    #[test]
    fn encode_party_member_list_has_exact_bytes() {
        // MemberList：[0x01, count, member_serials...]，外層 0xBF + 長度(5 + payload)
        let payload = vec![0x01, 0x02, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00];
        let dst = encode_one(UoPacket::ExtendedCommand {
            subcommand: EXTENDED_CMD_PARTY,
            payload,
        });
        assert_eq!(
            &dst[..],
            &[
                0xBF, 0x00, 0x0F, 0x00, 0x06, 0x01, 0x02, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02,
                0x00
            ]
        );
        assert_eq!(dst.len(), 15);
    }

    #[test]
    fn encode_party_invitation_has_exact_bytes() {
        // Invitation：[0x07, leader_serial(u32 BE)]，外層長度 = 5 + 5 = 10
        let dst = encode_one(UoPacket::ExtendedCommand {
            subcommand: EXTENDED_CMD_PARTY,
            payload: vec![0x07, 0x00, 0x00, 0x01, 0x00],
        });
        assert_eq!(
            &dst[..],
            &[0xBF, 0x00, 0x0A, 0x00, 0x06, 0x07, 0x00, 0x00, 0x01, 0x00]
        );
    }

    #[test]
    fn encode_extended_command_rejects_length_overflow() {
        let mut dst = BytesMut::new();
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let payload = vec![0u8; usize::from(u16::MAX) - 4];
        assert!(payload.len() + 5 > usize::from(u16::MAX));
        assert!(
            codec
                .encode(
                    UoPacket::ExtendedCommand {
                        subcommand: EXTENDED_CMD_PARTY,
                        payload,
                    },
                    &mut dst,
                )
                .is_err(),
            "長度超過 u16 必須回傳 io::Error 而非靜默截斷"
        );
    }

    #[test]
    fn test_0x09_single_click_decode_and_partial_wait() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let mut src = BytesMut::from(&[0x09u8, 0x00, 0x01][..]);
        assert!(
            codec
                .decode(&mut src)
                .expect("不完整 0x09 不應報錯")
                .is_none()
        );
        assert_eq!(src.len(), 3);

        src.extend_from_slice(&[0x02, 0x03]);
        let decoded = codec
            .decode(&mut src)
            .expect("完整 0x09 應成功解碼")
            .expect("應解析出 SingleClick");
        assert!(matches!(
            decoded,
            UoPacket::SingleClick {
                serial: 0x0001_0203
            }
        ));
        assert!(src.is_empty());
    }

    #[test]
    fn test_0xd6_mega_cliloc_request_decode_and_short_packet_skip() {
        let mut codec = UoCodec::new();
        codec.has_received_seed = true;
        let mut src = BytesMut::new();
        // 先放一個異常長度（5 bytes，非 3 + 4*N）的 0xD6，應安全略過不影響後續封包
        src.extend_from_slice(&[0xD6, 0x00, 0x05, 0x01, 0x02]);
        // 接著放一個合法雙 serial 的 0xD6（3 + 8 = 11 bytes）
        src.extend_from_slice(&[
            0xD6, 0x00, 0x0B, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
        ]);
        // 後接一個 0x09 SingleClick
        src.extend_from_slice(&[0x09, 0xAA, 0xBB, 0xCC, 0xDD]);

        let first = codec
            .decode(&mut src)
            .expect("略過異常 0xD6 後應繼續解碼")
            .expect("應解析出合法 MegaClilocRequest");
        assert!(matches!(
            first,
            UoPacket::MegaClilocRequest { ref serials }
                if serials.as_slice() == [0x1122_3344, 0x5566_7788]
        ));

        let second = codec
            .decode(&mut src)
            .expect("後續 0x09 應對齊成功")
            .expect("應解析出 SingleClick");
        assert!(matches!(
            second,
            UoPacket::SingleClick {
                serial: 0xAABB_CCDD
            }
        ));
        assert!(src.is_empty());
    }

    #[test]
    fn test_0xdc_opl_info_and_0xd6_mega_cliloc_response_encode() {
        let opl = encode_one(UoPacket::OplInfo {
            serial: 0x0000_0123,
            hash: 0xDEAD_BEEF,
        });
        assert_eq!(
            &opl[..],
            &[0xDC, 0x00, 0x00, 0x01, 0x23, 0xDE, 0xAD, 0xBE, 0xEF]
        );

        let arg = "\tAldric the Banker\t".to_string();
        let resp = encode_one(UoPacket::MegaClilocResponse {
            serial: 0x0000_0123,
            hash: 0xDEAD_BEEF,
            properties: vec![OplProperty {
                cliloc_id: OPL_CLILOC_MOBILE_NAME,
                arguments: arg.clone(),
            }],
        });

        let expected_utf16_bytes: Vec<u8> = arg.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let expected_len = 15 + 6 + expected_utf16_bytes.len() + 4;
        assert_eq!(resp.len(), expected_len);
        assert_eq!(resp[0], 0xD6);
        assert_eq!(
            u16::from_be_bytes([resp[1], resp[2]]) as usize,
            expected_len
        );
        assert_eq!(&resp[3..5], &[0x00, 0x01]);
        assert_eq!(&resp[5..9], &[0x00, 0x00, 0x01, 0x23]);
        assert_eq!(&resp[9..11], &[0x00, 0x00]);
        assert_eq!(&resp[11..15], &[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(
            u32::from_be_bytes([resp[15], resp[16], resp[17], resp[18]]),
            OPL_CLILOC_MOBILE_NAME
        );
        assert_eq!(
            u16::from_be_bytes([resp[19], resp[20]]) as usize,
            expected_utf16_bytes.len()
        );
        assert_eq!(
            &resp[21..21 + expected_utf16_bytes.len()],
            &expected_utf16_bytes[..]
        );
        assert_eq!(&resp[resp.len() - 4..], &[0x00, 0x00, 0x00, 0x00]);
    }
}
