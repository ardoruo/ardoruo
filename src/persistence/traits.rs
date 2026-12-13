//! 持久化領域儲存 Trait 定義
//!
//! 將儲存操作抽離為與底層引擎無關（現行採用 SQLite WAL）的領域介面，
//! 確保業務層與網路／ECS 層僅依賴抽象 Trait 而非具體資料庫實作。

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use bevy_ecs::prelude::{Entity, World};
use serde::{Deserialize, Serialize};

use crate::core::ecs::systems::quest_system::QuestProgress;
use crate::persistence::PersistenceResult;
use crate::persistence::account_manager::{
    AccountAccessLevel, AccountData, AccountStatus, CharacterData,
};
use crate::persistence::entity_repository::EntityData;
use crate::persistence::quest_persistence::QuestPlayerData;

/// 物件安全（Object-Safe）的跨執行緒非同步 Future 別名
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 帳號分頁查詢結果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountPage {
    /// 符合查詢條件的帳號總數（不受分頁限制）
    pub total: u64,
    /// 當頁帳號資料（含角色摘要）
    pub accounts: Vec<AccountData>,
}

/// 帳號與角色領域儲存抽象介面
pub trait AccountStore: Send + Sync + fmt::Debug {
    /// 建立新帳號
    fn create_account(
        &self,
        username: &str,
        password: &str,
        email: &str,
    ) -> PersistenceResult<AccountData>;

    /// 自動註冊帳號（支援併發競態下僅建立一筆）
    fn auto_register_account(
        &self,
        username: &str,
        password: &str,
    ) -> PersistenceResult<AccountData>;

    /// 驗證帳號登入憑證
    fn authenticate(
        &self,
        username: &str,
        password: &str,
        ip_address: &str,
    ) -> PersistenceResult<AccountData>;

    /// 驗證既有會話金鑰
    fn verify_session(&self, username: &str, session_key: &str) -> PersistenceResult<AccountData>;

    /// 登出並清除會話金鑰
    fn logout(&self, username: &str) -> PersistenceResult<()>;

    /// 讀取帳號資料
    fn get_account(&self, username: &str) -> PersistenceResult<AccountData>;

    /// 更新帳號資料
    fn update_account(&self, account: &AccountData) -> PersistenceResult<()>;

    /// 檢查帳號是否存在
    fn account_exists(&self, username: &str) -> PersistenceResult<bool>;

    /// 為帳號建立角色
    fn create_character(
        &self,
        username: &str,
        character_name: &str,
        entity_id: u64,
    ) -> PersistenceResult<CharacterData>;

    /// 軟刪除帳號下指定角色
    fn delete_character(&self, username: &str, character_name: &str) -> PersistenceResult<()>;

    /// 查詢帳號角色清單
    fn get_characters(
        &self,
        username: &str,
        include_deleted: bool,
    ) -> PersistenceResult<Vec<CharacterData>>;

    /// 依角色持久化實體 ID 查找所屬帳號與角色資料
    fn find_character_by_entity_id(
        &self,
        entity_id: u64,
    ) -> PersistenceResult<Option<(String, CharacterData)>>;

    /// 永久刪除指定帳號下「已軟刪除」的角色紀錄
    ///
    /// 僅刪除 `deleted = 1` 的資料列；未刪除或不存在時回傳 `false`，
    /// 確保管理後台無法藉此繞過軟刪除流程。
    fn delete_character_permanently(
        &self,
        username: &str,
        character_name: &str,
    ) -> PersistenceResult<bool>;

    /// 累加角色遊玩時間
    fn update_character_play_time(
        &self,
        username: &str,
        character_name: &str,
        play_time_seconds: u64,
    ) -> PersistenceResult<()>;

    /// 變更帳號密碼
    fn change_password(
        &self,
        username: &str,
        old_password: &str,
        new_password: &str,
    ) -> PersistenceResult<()>;

    /// 更新帳號狀態
    fn update_account_status(&self, username: &str, status: AccountStatus)
    -> PersistenceResult<()>;

    /// 更新帳號權限等級
    fn update_access_level(
        &self,
        username: &str,
        access_level: AccountAccessLevel,
    ) -> PersistenceResult<()>;

    /// 依關鍵字搜尋帳號
    fn search_accounts(&self, query: &str, limit: usize) -> PersistenceResult<Vec<AccountData>>;

    /// 分頁搜尋帳號，回傳符合條件的總數與當頁帳號資料（含角色摘要）
    fn list_accounts_paginated(
        &self,
        query: &str,
        page: u32,
        page_size: u32,
    ) -> PersistenceResult<AccountPage>;

    /// 依帳號 ID（使用者名稱）選擇性更新管理欄位（狀態／權限等級）
    ///
    /// 兩者皆為 `None` 時不執行任何寫入並直接成功返回。
    fn update_account_admin_fields(
        &self,
        account_id: &str,
        status: Option<AccountStatus>,
        access_level: Option<AccountAccessLevel>,
    ) -> PersistenceResult<()>;
}

/// ECS 實體領域儲存抽象介面
///
/// 同時涵蓋無鎖純記憶體快照（`snapshot_*` + `save_*_data`）供背景執行緒落盤，
/// 以及直接操作 `World` 的橋接方法供 ECS / 測試環境使用。
pub trait EntityStore: Send + Sync + fmt::Debug {
    /// 從 ECS World 擷取單一實體的序列化快照（純記憶體，無 I/O）
    fn snapshot_entity(&self, entity: Entity, world: &World) -> Option<EntityData>;

    /// 從 ECS World 擷取多個實體的序列化快照（純記憶體，無 I/O）
    fn snapshot_entities(&self, entities: &[Entity], world: &World) -> Vec<EntityData>;

    /// 將單筆已序列化的實體快照寫入儲存層
    fn save_entity_data(&self, entity_data: &EntityData) -> PersistenceResult<()>;

    /// 批量將已序列化的實體快照寫入儲存層
    fn save_entities_data(&self, entities: &[EntityData]) -> PersistenceResult<()>;

    /// 從儲存層讀取原始實體快照資料
    fn load_entity_data(&self, entity_id: u64) -> PersistenceResult<EntityData>;

    /// 保存單一 ECS 實體至儲存層
    fn save_entity(&self, entity: Entity, world: &World) -> PersistenceResult<()>;

    /// 批量保存 ECS 實體至儲存層
    fn save_entities(&self, entities: &[Entity], world: &World) -> PersistenceResult<()>;

    /// 從儲存層載入實體並生成至 ECS World
    fn load_entity(&self, entity_id: u64, world: &mut World) -> PersistenceResult<Entity>;

    /// 刪除指定實體資料
    fn delete_entity(&self, entity_id: u64) -> PersistenceResult<()>;

    /// 取得所有已儲存的實體 ID
    fn get_all_entity_ids(&self) -> PersistenceResult<Vec<u64>>;

    /// 檢查實體是否存在於儲存層
    fn entity_exists(&self, entity_id: u64) -> bool;

    /// 取得持久化資料中曾使用過的最大物品序列號（供啟動時校正序列號分配游標）。
    ///
    /// 預設實作回傳 `None`，讓不具備序列號資料的儲存後端無需額外實作。
    fn max_persisted_item_serial(&self) -> PersistenceResult<Option<u32>> {
        Ok(None)
    }
}

/// 任務進度與統計領域儲存抽象介面
pub trait QuestStore: Send + Sync + fmt::Debug {
    /// 非同步載入玩家任務資料
    fn load_player_data(&self, player_id: u32)
    -> BoxFuture<'_, PersistenceResult<QuestPlayerData>>;

    /// 非同步保存玩家任務資料
    fn save_player_data<'a>(
        &'a self,
        player_id: u32,
        player_data: &'a QuestPlayerData,
    ) -> BoxFuture<'a, PersistenceResult<()>>;

    /// 非同步批量保存多位玩家任務資料
    fn save_players_data<'a>(
        &'a self,
        player_data_map: &'a HashMap<u32, QuestPlayerData>,
    ) -> BoxFuture<'a, PersistenceResult<()>>;

    /// 非同步刪除玩家任務資料
    fn delete_player_data(&self, player_id: u32) -> BoxFuture<'_, PersistenceResult<()>>;

    /// 讀取玩家指定任務進度
    fn get_player_quest_progress<'a>(
        &'a self,
        player_id: u32,
        quest_id: &'a str,
    ) -> BoxFuture<'a, PersistenceResult<Option<QuestProgress>>>;

    /// 保存玩家單一任務進度
    fn save_player_quest_progress(
        &self,
        player_id: u32,
        progress: QuestProgress,
    ) -> BoxFuture<'_, PersistenceResult<()>>;

    /// 記錄玩家任務完成
    fn record_quest_completion<'a>(
        &'a self,
        player_id: u32,
        quest_id: &'a str,
    ) -> BoxFuture<'a, PersistenceResult<()>>;

    /// 檢查是否到達自動保存間隔並執行自動保存
    fn check_auto_save(&self) -> BoxFuture<'_, PersistenceResult<bool>>;

    /// 執行自動保存
    fn auto_save(&self) -> BoxFuture<'_, PersistenceResult<()>>;

    /// 清理過期的每日／每週任務完成記錄
    fn cleanup_expired_records(&self) -> BoxFuture<'_, PersistenceResult<()>>;

    /// 取得任務持久化統計摘要
    fn get_stats(&self) -> BoxFuture<'_, PersistenceResult<String>>;

    /// 非同步刷盤至底層儲存
    fn flush(&self) -> BoxFuture<'_, PersistenceResult<()>>;
}

/// 獸欄（Stable）已寄放寵物持久化領域記錄（`T-03-06`）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StabledPetRecord {
    /// 持久化記錄唯一識別碼（由儲存層於寫入時分配）
    pub pet_id: u64,
    /// 主人玩家序列號
    pub owner_serial: u32,
    /// 寵物名稱
    pub name: String,
    /// 外觀身體 ID
    pub body_type: u16,
    /// 外觀染色
    pub hue: u16,
    /// 陣營／名聲標記
    pub notoriety: u8,
    /// 跟隨者控制槽位數
    pub control_slots: u8,
    /// 當前生命值
    pub hit_points: u16,
    /// 最大生命值
    pub max_hit_points: u16,
    /// 當前魔力值
    pub mana: u16,
    /// 最大魔力值
    pub max_mana: u16,
    /// 當前體力值
    pub stamina: u16,
    /// 最大體力值
    pub max_stamina: u16,
    /// 力量
    pub strength: u16,
    /// 敏捷
    pub dexterity: u16,
    /// 智力
    pub intelligence: u16,
    /// 最低馴獸技能門檻
    pub min_taming_skill: f32,
    /// 是否具備可馴服標記
    pub tamable: bool,
    /// 寄放時間戳記（Unix 毫秒）
    pub stabled_at_ms: i64,
    /// `[待確認規格]` 預留擴充欄位（如忠誠度、技能、額外屬性序列化 JSON）
    #[serde(default)]
    pub extra_json: Option<String>,
}

/// 獸欄寵物領域儲存抽象介面（`T-03-06`）
pub trait StableStore: Send + Sync + fmt::Debug {
    /// 查詢玩家目前已寄放寵物數量
    fn count_owner_pets(&self, owner_serial: u32) -> PersistenceResult<usize>;

    /// 刪除指定玩家所有寄放寵物，回傳實際刪除筆數
    fn delete_owner_pets(&self, owner_serial: u32) -> PersistenceResult<usize>;

    /// 列出玩家目前所有已寄放寵物（依寄放順序排列）
    fn list_owner_pets(&self, owner_serial: u32) -> PersistenceResult<Vec<StabledPetRecord>>;

    /// 寫入一筆寄放寵物記錄並回傳分配的 `pet_id`
    fn deposit_pet(&self, record: &StabledPetRecord) -> PersistenceResult<u64>;

    /// 依 `pet_id` 原子性驗證歸屬、取出並刪除該筆寄放記錄
    fn claim_pet(
        &self,
        owner_serial: u32,
        pet_id: u64,
    ) -> PersistenceResult<Option<StabledPetRecord>>;

    /// 依寵物名稱（不分大小寫）原子性驗證歸屬、取出並刪除最早寄放的符合記錄
    fn claim_pet_by_name(
        &self,
        owner_serial: u32,
        name: &str,
    ) -> PersistenceResult<Option<StabledPetRecord>>;
}
