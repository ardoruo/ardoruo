//! 求助單共用服務與 GM 指令（`GM-23`）。
//!
//! SQLite 寫入由專屬工作執行緒處理，ECS Tick 僅讀取記憶體快取與投遞有界指令，
//! 不執行任何阻塞式資料庫 I/O；Web 後台與遊戲內指令共用同一份
//! [`crate::persistence::SqliteHelpPageStore`] 資料表。

use std::path::Path;
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use bevy_ecs::prelude::*;
use tracing::{debug, warn};

use crate::core::ecs::components::{AccessLevel, Player};
use crate::core::ecs::systems::gm::{gm_operator_name, record_gm_audit, send_gm_system_message};
use crate::core::gm::world_service::WorldService;
use crate::core::network_bridge::{EcsNetworkBridge, SessionId};
use crate::persistence::sqlite_help_page_store::{
    HelpPageDraft, HelpPageRecord, HelpPageStatus, SqliteHelpPageStore,
};
use crate::persistence::{PersistenceError, PersistenceResult};

/// 求助單指令佇列容量
const HELP_PAGE_QUEUE_CAPACITY: usize = 64;
/// `[pages` 單次最多顯示筆數
const PAGES_DISPLAY_LIMIT: usize = 20;

/// 求助單服務指令
enum HelpPageCommand {
    Create {
        draft: HelpPageDraft,
        reply: Option<SyncSender<Option<i64>>>,
    },
    UpdateStatus {
        id: i64,
        status: HelpPageStatus,
        assigned_to: Option<String>,
    },
}

/// 遊戲內與 Web 後台共用的求助單服務（執行期 Handle）
#[derive(Clone)]
pub struct HelpPageService {
    cache: Arc<RwLock<Vec<HelpPageRecord>>>,
    notices: Arc<Mutex<Vec<HelpPageNotice>>>,
    sender: SyncSender<HelpPageCommand>,
}

/// 待推送給玩家的求助單狀態變更通知
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpPageNotice {
    pub character_name: String,
    pub text: String,
}

impl std::fmt::Debug for HelpPageService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelpPageService")
            .field("cached", &self.cached_len())
            .finish()
    }
}

impl HelpPageService {
    /// 開啟資料庫、載入快取並啟動專屬寫入執行緒
    pub fn open(path: impl AsRef<Path>) -> PersistenceResult<Self> {
        let store = SqliteHelpPageStore::open(path)?;
        let initial = store.list_all()?;
        let cache = Arc::new(RwLock::new(initial));
        let worker_cache = Arc::clone(&cache);
        let notices = Arc::new(Mutex::new(Vec::new()));
        let worker_notices = Arc::clone(&notices);
        let (sender, receiver) = mpsc::sync_channel(HELP_PAGE_QUEUE_CAPACITY);

        thread::Builder::new()
            .name("ardor-help-page".to_string())
            .spawn(move || run_worker(store, receiver, worker_cache, worker_notices))
            .map_err(|e| PersistenceError::Custom(format!("啟動求助單工作執行緒失敗: {e}")))?;

        Ok(Self {
            cache,
            notices,
            sender,
        })
    }

    /// 目前未結案求助單快照
    pub fn list_unresolved(&self) -> Vec<HelpPageRecord> {
        self.cached_snapshot()
            .into_iter()
            .filter(|record| record.status != HelpPageStatus::Closed)
            .collect()
    }

    /// 全部求助單快照
    pub fn cached_snapshot(&self) -> Vec<HelpPageRecord> {
        self.cache
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn cached_len(&self) -> usize {
        self.cache.read().map(|guard| guard.len()).unwrap_or(0)
    }

    /// 新增求助單（Web 後台用）
    pub fn create(&self, draft: HelpPageDraft) -> bool {
        self.sender
            .send(HelpPageCommand::Create { draft, reply: None })
            .is_ok()
    }

    /// 新增求助單並等待單號（僅限非 ECS Tick 的專屬執行緒使用）
    pub fn create_and_wait(&self, draft: HelpPageDraft) -> Option<i64> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.sender
            .send(HelpPageCommand::Create {
                draft,
                reply: Some(reply_tx),
            })
            .ok()?;
        reply_rx.recv().ok().flatten()
    }

    /// 認領求助單；成功投遞即回傳 `true`
    pub fn claim(&self, id: i64, gm_name: impl Into<String>) -> bool {
        self.sender
            .send(HelpPageCommand::UpdateStatus {
                id,
                status: HelpPageStatus::Claimed,
                assigned_to: Some(gm_name.into()),
            })
            .is_ok()
    }

    /// 結案求助單
    pub fn close(&self, id: i64) -> bool {
        self.sender
            .send(HelpPageCommand::UpdateStatus {
                id,
                status: HelpPageStatus::Closed,
                assigned_to: None,
            })
            .is_ok()
    }

    /// 取出待推送的玩家通知（ECS Tick 內呼叫，不執行阻塞 I/O）
    pub fn drain_notices(&self) -> Vec<HelpPageNotice> {
        self.notices
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }
}

fn run_worker(
    store: SqliteHelpPageStore,
    receiver: mpsc::Receiver<HelpPageCommand>,
    cache: Arc<RwLock<Vec<HelpPageRecord>>>,
    notices: Arc<Mutex<Vec<HelpPageNotice>>>,
) {
    while let Ok(command) = receiver.recv() {
        let mut create_reply: Option<(SyncSender<Option<i64>>, Option<i64>)> = None;
        match command {
            HelpPageCommand::Create { draft, reply } => match store.create(&draft) {
                Ok(id) => {
                    debug!(page_id = id, "新增求助單");
                    if let Ok(mut guard) = notices.lock() {
                        guard.push(HelpPageNotice {
                            character_name: draft.character_name.clone(),
                            text: format!("已收到您的求助單 #{id}，GM 上線後會盡快處理。"),
                        });
                    }
                    if let Some(reply) = reply {
                        create_reply = Some((reply, Some(id)));
                    }
                }
                Err(error) => {
                    warn!("新增求助單失敗: {error}");
                    if let Some(reply) = reply {
                        create_reply = Some((reply, None));
                    }
                }
            },
            HelpPageCommand::UpdateStatus {
                id,
                status,
                assigned_to,
            } => {
                let target = store.get(id).ok().flatten();
                match store.update_status(id, status, assigned_to) {
                    Ok(true) => {
                        debug!(page_id = id, status = status.as_str(), "更新求助單狀態");
                        if let Some(record) = target {
                            let text = match status {
                                HelpPageStatus::Claimed => {
                                    format!("您的求助單 #{id} 已由 GM 認領處理，請留意後續回覆。")
                                }
                                HelpPageStatus::Closed => {
                                    format!("您的求助單 #{id} 已結案，感謝您的回報。")
                                }
                                HelpPageStatus::Open => String::new(),
                            };
                            if !text.is_empty()
                                && let Ok(mut guard) = notices.lock()
                            {
                                guard.push(HelpPageNotice {
                                    character_name: record.character_name,
                                    text,
                                });
                            }
                        }
                    }
                    Ok(false) => warn!(page_id = id, "更新求助單狀態失敗：單號不存在"),
                    Err(error) => warn!("更新求助單狀態失敗: {error}"),
                }
            }
        }

        match store.list_all() {
            Ok(records) => match cache.write() {
                Ok(mut guard) => *guard = records,
                Err(error) => warn!("更新求助單快取失敗: {error}"),
            },
            Err(error) => warn!("重載求助單快取失敗: {error}"),
        }

        // 快取更新完成後才回覆單號，確保 `create_and_wait` 之後立即可見。
        if let Some((reply, id)) = create_reply {
            let _ = reply.send(id);
        }
    }
}

/// 掛載於 ECS 世界的求助單服務資源
#[derive(Resource, Clone)]
pub struct HelpPageRuntime(pub Arc<HelpPageService>);

/// `[pages`：列出未處理求助單
pub(crate) fn handle_pages_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let Some(runtime) = world.get_resource::<HelpPageRuntime>().cloned() else {
        send_gm_system_message(world, session_id, "求助單服務尚未啟動。".to_string());
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "pages",
            args,
            None,
            Some("service=unavailable".to_string()),
            "failed",
        );
        return;
    };

    let pages = runtime.0.list_unresolved();
    let message = if pages.is_empty() {
        "目前沒有未處理的求助單。".to_string()
    } else {
        let mut lines = vec![format!("【求助單】未處理 {} 筆", pages.len())];
        for page in pages.iter().take(PAGES_DISPLAY_LIMIT) {
            let age_min = (unix_ms_now() - page.created_at_ms).max(0) / 60_000;
            lines.push(format!(
                "#{} [{}] {}（{}）@ map{} {}:{}:{} — {} 分鐘前：{}",
                page.id,
                page.status.label_zh(),
                page.character_name,
                page.category,
                page.map_id,
                page.x,
                page.y,
                page.z,
                age_min,
                truncate(&page.message, 40),
            ));
        }
        if pages.len() > PAGES_DISPLAY_LIMIT {
            lines.push(format!(
                "其餘 {} 筆請於 Web 後台查看。",
                pages.len() - PAGES_DISPLAY_LIMIT
            ));
        }
        lines.join("\n")
    };
    send_gm_system_message(world, session_id, message);
    record_gm_audit(
        world,
        entity,
        session_id,
        player_serial,
        access_level,
        "pages",
        args,
        None,
        Some(format!("unresolved={}", pages.len())),
        "ok",
    );
}

/// `[pagego <單號>`：瞬移至求助座標並標記為處理中
pub(crate) fn handle_pagego_command(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    player_serial: u32,
    access_level: AccessLevel,
    args: &str,
) {
    let Some(runtime) = world.get_resource::<HelpPageRuntime>().cloned() else {
        send_gm_system_message(world, session_id, "求助單服務尚未啟動。".to_string());
        return;
    };
    let Ok(page_id) = args.trim().parse::<i64>() else {
        send_gm_system_message(
            world,
            session_id,
            "用法：[pagego <單號>（可用 [pages 查詢）。".to_string(),
        );
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "pagego",
            args,
            None,
            Some("invalid_page_id".to_string()),
            "failed",
        );
        return;
    };
    let Some(page) = runtime
        .0
        .list_unresolved()
        .into_iter()
        .find(|record| record.id == page_id)
    else {
        send_gm_system_message(
            world,
            session_id,
            format!("找不到未處理的求助單 #{page_id}。"),
        );
        record_gm_audit(
            world,
            entity,
            session_id,
            player_serial,
            access_level,
            "pagego",
            args,
            None,
            Some(format!("page_id={page_id}")),
            "failed",
        );
        return;
    };

    let destination = format!("map={} x={} y={} z={}", page.map_id, page.x, page.y, page.z);
    match WorldService::teleport(world, entity, page.map_id, page.x, page.y, page.z) {
        Ok(()) => {
            let gm_name = gm_operator_name(world, entity, session_id);
            let claimed = runtime.0.claim(page_id, gm_name);
            send_gm_system_message(
                world,
                session_id,
                format!(
                    "已前往求助單 #{page_id}（{}），{}。",
                    page.character_name,
                    if claimed {
                        "狀態已標記為處理中"
                    } else {
                        "但狀態更新佇列已滿"
                    }
                ),
            );
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "pagego",
                args,
                None,
                Some(format!("page_id={page_id} {destination} claimed={claimed}")),
                if claimed { "ok" } else { "failed" },
            );
        }
        Err(error) => {
            send_gm_system_message(world, session_id, format!("傳送至求助座標失敗：{error}"));
            record_gm_audit(
                world,
                entity,
                session_id,
                player_serial,
                access_level,
                "pagego",
                args,
                None,
                Some(format!("page_id={page_id} {destination} error={error}")),
                "failed",
            );
        }
    }
}

/// 每 Tick 將求助單狀態變更推送給線上玩家（系統訊息），Web／GM 共用同一佇列。
pub fn help_page_notice_system(world: &mut World) {
    let Some(runtime) = world.get_resource::<HelpPageRuntime>().cloned() else {
        return;
    };
    let notices = runtime.0.drain_notices();
    if notices.is_empty() {
        return;
    }

    let mut online: Vec<(String, Entity)> = Vec::new();
    {
        let mut query = world.query::<(Entity, &Player)>();
        for (entity, player) in query.iter(world) {
            online.push((player.character_name.clone(), entity));
        }
    }
    for notice in notices {
        let Some((_, entity)) = online
            .iter()
            .find(|(name, _)| name == &notice.character_name)
        else {
            debug!(
                character = %notice.character_name,
                "求助單狀態通知：玩家不在線，略過推送"
            );
            continue;
        };
        let Some(session_id) = world
            .get_resource::<EcsNetworkBridge>()
            .and_then(|bridge| bridge.session_for_entity(*entity))
        else {
            continue;
        };
        send_gm_system_message(world, session_id, notice.text);
    }
}

fn truncate(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let shortened: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{shortened}…")
    } else {
        shortened
    }
}

fn unix_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(character: &str) -> HelpPageDraft {
        HelpPageDraft {
            account_name: "tester".to_string(),
            character_name: character.to_string(),
            category: "stuck".to_string(),
            message: "卡在 Britain 城牆內".to_string(),
            map_id: 1,
            x: 1496,
            y: 1622,
            z: 10,
        }
    }

    #[test]
    fn created_page_is_visible_and_claim_notifies_player() {
        let dir = tempfile::tempdir().expect("建立暫存目錄");
        let service =
            HelpPageService::open(dir.path().join("help-pages.db")).expect("開啟求助單服務");
        let id = service
            .create_and_wait(draft("ArdorTester"))
            .expect("建立求助單");

        assert!(
            service
                .list_unresolved()
                .iter()
                .any(|record| record.id == id),
            "GM 佇列應立即可見新求助單"
        );

        assert!(service.claim(id, "GM Tester"), "認領指令應成功投遞");

        let created_notice = service
            .drain_notices()
            .into_iter()
            .find(|notice| notice.character_name == "ArdorTester")
            .expect("建立後應產生受理通知");
        assert!(created_notice.text.contains("已收到您的求助單"));

        let mut notice = None;
        for _ in 0..100 {
            if let Some(found) = service
                .drain_notices()
                .into_iter()
                .filter(|notice| notice.character_name == "ArdorTester")
                .find(|notice| notice.text.contains("已由 GM 認領"))
            {
                notice = Some(found);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let notice = notice.expect("認領後應產生玩家通知");
        assert!(notice.text.contains("已由 GM 認領"));
        assert!(service.close(id), "結案指令應成功投遞");
    }
}
