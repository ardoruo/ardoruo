//! Help 五分頁 Gump 骨架、內容組版與玩家功能入口註冊（`HP-04`／`HP-05`／`HP-11`）。
//!
//! 本模組僅負責純函式組版、`0xB1` reply id 解析與可擴充入口註冊；實際封包傳送、
//! 求助單寫入與回城發起由 `network_bridge` 於 `0xB1` 攔截器呼叫既有服務完成，
//! 因此可由字串快照測試版面，且不直接持有 ECS `World` 以外的網路狀態。

use bevy_ecs::prelude::*;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::network::codec::UoPacket;
use crate::persistence::PersistenceResult;
use crate::persistence::sqlite_help_content_store::{
    AnnouncementRecord, ServerNoteRecord, SqliteHelpContentStore,
};

/// Help Gump 固定 ID（沿用既有 `GUMP_ID_HELP` 語意，避免與 Virtue／Craft／Quest 衝突）
pub const HELP_GUMP_ID: u32 = 0x4845_4C50;

/// Help 分頁
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpGumpTab {
    /// 求助單
    Page,
    /// 自助回城
    Stuck,
    /// 公告通知
    Announcement,
    /// 官方設定說明
    ServerNotes,
    /// 玩家常用功能入口
    PlayerMenu,
}

impl HelpGumpTab {
    /// 全部五分頁（顯示順序）
    pub const ALL: [Self; 5] = [
        Self::Page,
        Self::Stuck,
        Self::Announcement,
        Self::ServerNotes,
        Self::PlayerMenu,
    ];

    /// 分頁索引（0 起算）
    pub const fn index(self) -> u32 {
        match self {
            Self::Page => 0,
            Self::Stuck => 1,
            Self::Announcement => 2,
            Self::ServerNotes => 3,
            Self::PlayerMenu => 4,
        }
    }

    /// 繁中頁籤標題
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Page => "求助單",
            Self::Stuck => "自助回城",
            Self::Announcement => "公告通知",
            Self::ServerNotes => "官方設定說明",
            Self::PlayerMenu => "常用功能",
        }
    }

    /// 由頁籤索引還原
    pub const fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::Page),
            1 => Some(Self::Stuck),
            2 => Some(Self::Announcement),
            3 => Some(Self::ServerNotes),
            4 => Some(Self::PlayerMenu),
            _ => None,
        }
    }
}

/// Help Gump 版面配置；reply id 集中管理避免與既有 Gump 衝突。
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct HelpGumpConfig {
    pub width: u32,
    pub height: u32,
    /// 分頁按鈕起始 id（五個分頁依序 +0..+4）
    pub tab_button_base: u32,
    /// 分頁文字輸入框 id（求助內容）
    pub message_text_id: u32,
    /// 送出求助單按鈕 id
    pub submit_button_id: u32,
    /// 發起自助回城按鈕 id
    pub return_button_id: u32,
    /// 取消回城倒數按鈕 id
    pub cancel_return_button_id: u32,
    /// 玩家功能入口按鈕起始 id
    pub menu_button_base: u32,
    /// 玩家功能入口按鈕數量上限（超出視為未知 reply id）
    pub menu_button_limit: u32,
    /// 關閉按鈕 id（UO 慣例為 0）
    pub close_button_id: u32,
}

impl Default for HelpGumpConfig {
    fn default() -> Self {
        Self {
            width: 420,
            height: 340,
            tab_button_base: 1,
            message_text_id: 10,
            submit_button_id: 100,
            return_button_id: 101,
            cancel_return_button_id: 102,
            menu_button_base: 200,
            menu_button_limit: 900,
            close_button_id: 0,
        }
    }
}

impl HelpGumpConfig {
    /// 指定分頁的 reply id
    pub const fn tab_reply_id(&self, tab: HelpGumpTab) -> u32 {
        self.tab_button_base + tab.index()
    }

    /// 由 reply id 反查分頁
    pub const fn tab_for_reply_id(&self, reply_id: u32) -> Option<HelpGumpTab> {
        if reply_id < self.tab_button_base {
            return None;
        }
        HelpGumpTab::from_index(reply_id - self.tab_button_base)
    }
}

/// 公告／設定說明內容快照（由非同步啟動流程載入後掛為 ECS 資源）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelpContentSnapshot {
    pub announcements: Vec<HelpAnnouncementView>,
    pub notes: Vec<HelpNoteView>,
}

/// 公告顯示資料
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpAnnouncementView {
    pub title: String,
    pub body: String,
}

/// 設定說明顯示資料
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpNoteView {
    pub label: String,
    pub body: String,
}

impl HelpContentSnapshot {
    /// 由 SQLite 唯讀來源載入（僅限非 ECS Tick 的啟動／維護流程呼叫）
    pub fn load(store: &SqliteHelpContentStore, now_ms: i64) -> PersistenceResult<Self> {
        let announcements = store
            .list_active(now_ms)?
            .into_iter()
            .map(HelpAnnouncementView::from)
            .collect();
        let notes = store
            .list_notes()?
            .into_iter()
            .map(HelpNoteView::from)
            .collect();
        Ok(Self {
            announcements,
            notes,
        })
    }

    /// SQLite 優先、缺席時以 `settings.toml` fallback 補齊（`HP-03`）
    pub fn load_with_fallback(
        store: Option<&SqliteHelpContentStore>,
        now_ms: i64,
        fallback: HelpContentSnapshot,
    ) -> Self {
        let primary = match store {
            Some(store) => match Self::load(store, now_ms) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!("⚠️ 公告／設定說明查詢失敗，改用設定檔 fallback：{}", error);
                    Self::default()
                }
            },
            None => Self::default(),
        };
        crate::core::help_content_fallback::merge_with_primary(primary, &fallback)
    }

    /// 由已載入資料建立（測試與替換內容用）
    pub fn from_records(
        announcements: Vec<AnnouncementRecord>,
        notes: Vec<ServerNoteRecord>,
    ) -> Self {
        Self {
            announcements: announcements
                .into_iter()
                .map(HelpAnnouncementView::from)
                .collect(),
            notes: notes.into_iter().map(HelpNoteView::from).collect(),
        }
    }
}

impl From<AnnouncementRecord> for HelpAnnouncementView {
    fn from(record: AnnouncementRecord) -> Self {
        Self {
            title: record.title,
            body: record.body,
        }
    }
}

impl From<ServerNoteRecord> for HelpNoteView {
    fn from(record: ServerNoteRecord) -> Self {
        Self {
            label: record.label,
            body: record.body,
        }
    }
}

/// ECS 資源：啟動時載入的公告／設定說明快照
#[derive(Resource, Debug, Clone, Default)]
pub struct HelpContentRuntime {
    pub snapshot: HelpContentSnapshot,
}

impl HelpContentRuntime {
    pub fn new(snapshot: HelpContentSnapshot) -> Self {
        Self { snapshot }
    }
}

/// Help Gump 回應有效期
pub const HELP_GUMP_TTL: Duration = Duration::from_secs(600);

/// 已綁定會話的 Help Gump 快照（防偽與逾期清理）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingHelpGump {
    pub player_serial: u32,
    pub tab: HelpGumpTab,
    pub opened_at: Instant,
}

/// 綁定會話與 `player_serial` 的 Help Gump 註冊表；斷線與逾期即失效。
#[derive(Resource, Debug, Default)]
pub struct PendingHelpGumpRegistry {
    entries: HashMap<u64, PendingHelpGump>,
}

impl PendingHelpGumpRegistry {
    /// 由 Help 入口登記（或更新）目前會話的分頁
    pub fn bind(&mut self, session_id: u64, player_serial: u32, tab: HelpGumpTab, now: Instant) {
        self.entries.insert(
            session_id,
            PendingHelpGump {
                player_serial,
                tab,
                opened_at: now,
            },
        );
    }

    /// 驗證回應來源；未登記、序號不符或逾期回傳 `None`
    pub fn validate(
        &mut self,
        session_id: u64,
        player_serial: u32,
        now: Instant,
    ) -> Option<HelpGumpTab> {
        let entry = *self.entries.get(&session_id)?;
        if entry.player_serial != player_serial
            || now.duration_since(entry.opened_at) > HELP_GUMP_TTL
        {
            self.entries.remove(&session_id);
            return None;
        }
        Some(entry.tab)
    }

    /// 分頁切換後更新目前分頁
    pub fn update_tab(&mut self, session_id: u64, tab: HelpGumpTab) {
        if let Some(entry) = self.entries.get_mut(&session_id) {
            entry.tab = tab;
        }
    }

    /// 會話結束時清除
    pub fn clear_session(&mut self, session_id: u64) {
        self.entries.remove(&session_id);
    }
}

/// 玩家功能入口回呼參數
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerMenuContext {
    pub session_id: u64,
    pub player_serial: u32,
    pub player: Entity,
}

/// 玩家功能入口回呼型別（函式指標，免 `Box` 即可跨執行緒共享）
pub type PlayerMenuHandler = fn(&mut World, PlayerMenuContext);

/// 單一玩家功能入口
#[derive(Debug, Clone)]
pub struct PlayerMenuEntry {
    pub id: u16,
    pub label: String,
    pub enabled: bool,
    pub handler: PlayerMenuHandler,
}

// 函式指標位址不具可比性，故僅比較可觀察欄位，避免
// `unpredictable_function_pointer_comparisons`。
impl PartialEq for PlayerMenuEntry {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.label == other.label && self.enabled == other.enabled
    }
}

impl Eq for PlayerMenuEntry {}

/// 玩家功能入口註冊表（新增入口免改主流程，未登記者 reply id 安全忽略）
#[derive(Resource, Default)]
pub struct PlayerMenuRegistry {
    entries: Vec<PlayerMenuEntry>,
}

impl std::fmt::Debug for PlayerMenuRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayerMenuRegistry")
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl PlayerMenuRegistry {
    /// 註冊新入口；重複 `id` 回傳 `false` 且不覆寫既有回呼
    pub fn register(&mut self, entry: PlayerMenuEntry) -> bool {
        if self.entries.iter().any(|existing| existing.id == entry.id) {
            return false;
        }
        self.entries.push(entry);
        true
    }

    /// 已啟用入口（依註冊順序）
    pub fn enabled_entries(&self) -> impl Iterator<Item = &PlayerMenuEntry> {
        self.entries.iter().filter(|entry| entry.enabled)
    }

    /// 以 reply id 查找入口
    pub fn find_by_reply_id(
        &self,
        config: &HelpGumpConfig,
        reply_id: u32,
    ) -> Option<&PlayerMenuEntry> {
        let id = u16::try_from(reply_id.checked_sub(config.menu_button_base)?).ok()?;
        self.enabled_entries().find(|entry| entry.id == id)
    }

    /// 依目前註冊表動態產生按鈕版面片段，並同步補入按鈕文字
    fn layout_buttons(
        &self,
        config: &HelpGumpConfig,
        top: u32,
        text_lines: &mut Vec<String>,
    ) -> String {
        let mut layout = String::new();
        for (index, entry) in self.enabled_entries().enumerate() {
            if u32::from(entry.id) >= config.menu_button_limit {
                continue;
            }
            let y = top + index as u32 * 24;
            let Some(reply_id) = config.menu_button_base.checked_add(u32::from(entry.id)) else {
                continue;
            };
            text_lines.push(entry.label.clone());
            let text_id = text_lines.len() - 1;
            layout.push_str(&format!(
                "{{ button 40 {y} 4005 4007 1 0 {reply_id} }}{{ text 80 {} 1153 {text_id} }}",
                18 + y
            ));
        }
        layout
    }
}

/// 非 GM 玩家的 Help 指令入口（避免與 GM `[help` 前綴衝突，字串形式 `[待確認規格]`）
pub fn is_player_help_command(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "helpme" | "?help" | "help menu"
    )
}

/// `0xB1` 解析後的 Help 動作
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelpGumpAction {
    /// 切換分頁
    SwitchTab(HelpGumpTab),
    /// 送出求助單
    SubmitPage,
    /// 發起自助回城
    StartReturnToTown,
    /// 取消回城倒數
    CancelReturn,
    /// 玩家功能入口（id 為註冊表 `PlayerMenuEntry.id`）
    MenuEntry(u16),
    /// 關閉介面
    Close,
}

/// 將 `0xB1` 的 button id 映射為 Help 動作；未知 id 回傳 `None`
pub fn parse_help_gump_response(button_id: u32, config: &HelpGumpConfig) -> Option<HelpGumpAction> {
    if button_id == config.close_button_id {
        return Some(HelpGumpAction::Close);
    }
    if let Some(tab) = config.tab_for_reply_id(button_id) {
        return Some(HelpGumpAction::SwitchTab(tab));
    }
    if button_id == config.submit_button_id {
        return Some(HelpGumpAction::SubmitPage);
    }
    if button_id == config.return_button_id {
        return Some(HelpGumpAction::StartReturnToTown);
    }
    if button_id == config.cancel_return_button_id {
        return Some(HelpGumpAction::CancelReturn);
    }
    let index = button_id.checked_sub(config.menu_button_base)?;
    if index >= config.menu_button_limit {
        return None;
    }
    u16::try_from(index).ok().map(HelpGumpAction::MenuEntry)
}

/// 送出求助單所需的輸入內容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpPageSubmission {
    pub message: String,
}

/// 由 Gump 文字輸入框擷取求助內容；空白內容回傳 `None`
pub fn extract_help_page_submission(
    config: &HelpGumpConfig,
    text_entries: &[(u32, String)],
) -> Option<HelpPageSubmission> {
    let message = text_entries
        .iter()
        .find(|(text_id, _)| *text_id == config.message_text_id)
        .map(|(_, text)| text.trim().to_string())
        .filter(|text| !text.is_empty())?;
    Some(HelpPageSubmission { message })
}

/// 依分頁建立 Help Gump 封包（純函式，固定 [`HELP_GUMP_ID`]）
pub fn build_help_gump_packet(
    config: &HelpGumpConfig,
    serial: u32,
    player_name: &str,
    tab: HelpGumpTab,
    content: &HelpContentSnapshot,
    registry: &PlayerMenuRegistry,
) -> UoPacket {
    let mut layout = String::new();
    layout.push_str("{ page 0 }");
    layout.push_str(&format!(
        "{{ resizepic 0 0 9200 {} {} }}",
        config.width, config.height
    ));

    // 五分頁頁籤
    for (index, candidate) in HelpGumpTab::ALL.iter().enumerate() {
        let x = 20 + index as u32 * 76;
        layout.push_str(&format!(
            "{{ button {x} 15 4005 4007 1 0 {} }}{{ text {} 40 1153 {} }}",
            config.tab_reply_id(*candidate),
            x + 32,
            index + 1
        ));
    }

    // 分頁內容區
    layout.push_str(&format!(
        "{{ htmlgump 20 60 {} 200 0 0 0 }}",
        config.width.saturating_sub(40)
    ));

    let mut text_lines = vec![format!(
        "<CENTER>{} — {}</CENTER>",
        player_name,
        tab.label_zh()
    )];

    match tab {
        HelpGumpTab::Page => {
            layout.push_str(&format!(
                "{{ textentry 20 268 {} 24 1153 {} 400 0 }}",
                config.width.saturating_sub(40),
                config.message_text_id
            ));
            layout.push_str(&format!(
                "{{ button 20 300 4005 4007 1 0 {} }}{{ text 60 302 1153 1 }}",
                config.submit_button_id
            ));
            text_lines.push(
                "請描述遇到的問題，送出後 GM 可於 [pages 查看。<BR>請勿重複送出相同內容。"
                    .to_string(),
            );
        }
        HelpGumpTab::Stuck => {
            layout.push_str(&format!(
                "{{ button 20 300 4005 4007 1 0 {} }}{{ text 60 302 1153 1 }}",
                config.return_button_id
            ));
            layout.push_str(&format!(
                "{{ button 180 300 4005 4007 1 0 {} }}{{ text 220 302 1153 2 }}",
                config.cancel_return_button_id
            ));
            text_lines.push("自助回城：每日首次免費，戰鬥中與脫戰冷卻內無法使用。".to_string());
            text_lines.push("取消回城倒數".to_string());
        }
        HelpGumpTab::Announcement => {
            if content.announcements.is_empty() {
                text_lines.push("目前沒有有效公告。".to_string());
            } else {
                for announcement in &content.announcements {
                    text_lines.push(format!(
                        "<B>{}</B><BR>{}",
                        escape_gump_text(&announcement.title),
                        escape_gump_text(&announcement.body)
                    ));
                }
            }
        }
        HelpGumpTab::ServerNotes => {
            if content.notes.is_empty() {
                text_lines.push("尚未提供官方設定說明。".to_string());
            } else {
                for note in &content.notes {
                    text_lines.push(format!(
                        "<B>{}</B>：{}",
                        escape_gump_text(&note.label),
                        escape_gump_text(&note.body)
                    ));
                }
            }
        }
        HelpGumpTab::PlayerMenu => {
            if registry.enabled_entries().next().is_none() {
                text_lines.push("目前沒有可用的功能入口。".to_string());
            } else {
                text_lines.push("請選擇功能：".to_string());
            }
            layout.push_str(&registry.layout_buttons(config, 240, &mut text_lines));
        }
    }

    layout.push_str(&format!(
        "{{ button {} {} 4014 4017 1 0 {} }}",
        config.width.saturating_sub(40),
        config.height.saturating_sub(30),
        config.close_button_id
    ));

    UoPacket::GenericGump {
        serial,
        gump_id: HELP_GUMP_ID,
        x: 120,
        y: 80,
        layout,
        text_lines,
    }
}

/// 避免玩家／後台輸入內容破壞 Gump 標記
fn escape_gump_text(text: &str) -> String {
    text.replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_content() -> HelpContentSnapshot {
        HelpContentSnapshot {
            announcements: vec![HelpAnnouncementView {
                title: "維護公告".to_string(),
                body: "週四 06:00 停機".to_string(),
            }],
            notes: vec![HelpNoteView {
                label: "經驗倍率".to_string(),
                body: "2.0x".to_string(),
            }],
        }
    }

    #[test]
    fn tab_reply_ids_are_unique_and_round_trip() {
        let config = HelpGumpConfig::default();
        let mut seen = Vec::new();
        for tab in HelpGumpTab::ALL {
            let id = config.tab_reply_id(tab);
            assert!(!seen.contains(&id));
            seen.push(id);
            assert_eq!(config.tab_for_reply_id(id), Some(tab));
        }
        assert_eq!(config.tab_for_reply_id(999), None);
    }

    #[test]
    fn build_packet_contains_each_tab_content() {
        let config = HelpGumpConfig::default();
        let registry = PlayerMenuRegistry::default();
        let content = sample_content();

        let announcement = build_help_gump_packet(
            &config,
            0xAA,
            "Tester",
            HelpGumpTab::Announcement,
            &content,
            &registry,
        );
        match announcement {
            UoPacket::GenericGump {
                gump_id,
                text_lines,
                layout,
                ..
            } => {
                assert_eq!(gump_id, HELP_GUMP_ID);
                assert!(text_lines.iter().any(|line| line.contains("維護公告")));
                assert!(layout.contains("4005"));
            }
            other => panic!("應為 GenericGump，實際為 {other:?}"),
        }

        let notes = build_help_gump_packet(
            &config,
            0xAA,
            "Tester",
            HelpGumpTab::ServerNotes,
            &content,
            &registry,
        );
        match notes {
            UoPacket::GenericGump { text_lines, .. } => {
                assert!(text_lines.iter().any(|line| line.contains("經驗倍率")));
            }
            other => panic!("應為 GenericGump，實際為 {other:?}"),
        }
    }

    #[derive(Resource, Default)]
    struct MenuHits(u32);

    fn menu_handler(world: &mut World, _context: PlayerMenuContext) {
        let mut hits = world.get_resource_or_insert_with(MenuHits::default);
        hits.0 += 1;
    }

    #[test]
    fn registry_generates_buttons_and_dispatches_by_reply_id() {
        let config = HelpGumpConfig::default();
        let mut registry = PlayerMenuRegistry::default();
        assert!(registry.register(PlayerMenuEntry {
            id: 3,
            label: "領取每日禮包".to_string(),
            enabled: true,
            handler: menu_handler,
        }));
        assert!(!registry.register(PlayerMenuEntry {
            id: 3,
            label: "重複".to_string(),
            enabled: true,
            handler: menu_handler,
        }));

        let packet = build_help_gump_packet(
            &config,
            0xAA,
            "Tester",
            HelpGumpTab::PlayerMenu,
            &HelpContentSnapshot::default(),
            &registry,
        );
        match packet {
            UoPacket::GenericGump { layout, .. } => {
                assert!(layout.contains(&(config.menu_button_base + 3).to_string()));
            }
            other => panic!("應為 GenericGump，實際為 {other:?}"),
        }
        let reply_id = config.menu_button_base + 3;
        assert!(registry.find_by_reply_id(&config, reply_id).is_some());
        assert_eq!(
            parse_help_gump_response(reply_id, &config),
            Some(HelpGumpAction::MenuEntry(3))
        );
        assert!(registry.find_by_reply_id(&config, reply_id + 1).is_none());
    }

    #[test]
    fn parse_response_covers_all_buttons() {
        let config = HelpGumpConfig::default();
        assert_eq!(
            parse_help_gump_response(config.close_button_id, &config),
            Some(HelpGumpAction::Close)
        );
        assert_eq!(
            parse_help_gump_response(config.submit_button_id, &config),
            Some(HelpGumpAction::SubmitPage)
        );
        assert_eq!(
            parse_help_gump_response(config.return_button_id, &config),
            Some(HelpGumpAction::StartReturnToTown)
        );
        assert_eq!(
            parse_help_gump_response(config.cancel_return_button_id, &config),
            Some(HelpGumpAction::CancelReturn)
        );
        assert_eq!(
            parse_help_gump_response(config.tab_reply_id(HelpGumpTab::ServerNotes), &config),
            Some(HelpGumpAction::SwitchTab(HelpGumpTab::ServerNotes))
        );
        assert_eq!(parse_help_gump_response(9_999, &config), None);
    }

    #[test]
    fn submission_requires_non_empty_message() {
        let config = HelpGumpConfig::default();
        assert_eq!(
            extract_help_page_submission(
                &config,
                &[(config.message_text_id, "  卡在牆內 ".into())]
            ),
            Some(HelpPageSubmission {
                message: "卡在牆內".to_string()
            })
        );
        assert_eq!(
            extract_help_page_submission(&config, &[(config.message_text_id, "   ".into())]),
            None
        );
    }
}
