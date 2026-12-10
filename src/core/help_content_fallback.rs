//! 公告／官方設定說明 `settings.toml` fallback（`HP-03`／`HP-11`）。
//!
//! SQLite 資料表缺少資料時，以 `[help]` 區段（`announcements`／`server_notes`）
//! 之分頁設定作為唯讀備援；兩者皆缺席時安全回傳空清單，不在 ECS Tick 內執行 I/O。

use crate::core::help_gump::{HelpAnnouncementView, HelpContentSnapshot, HelpNoteView};
use crate::infra::config::HelpContentConfig;

impl HelpContentConfig {
    /// 將 `[help]` 區段轉為內容快照（`toml::Table` 依鍵排序，排序穩定可預期）
    pub fn to_snapshot(&self) -> HelpContentSnapshot {
        let announcements = self
            .announcements
            .iter()
            .filter_map(|(title, body)| {
                let body = body.as_str()?;
                (!title.trim().is_empty()).then(|| HelpAnnouncementView {
                    title: title.clone(),
                    body: body.to_string(),
                })
            })
            .collect();
        let notes = self
            .server_notes
            .iter()
            .filter_map(|(label, body)| {
                let body = body.as_str()?;
                (!label.trim().is_empty()).then(|| HelpNoteView {
                    label: label.clone(),
                    body: body.to_string(),
                })
            })
            .collect();
        HelpContentSnapshot {
            announcements,
            notes,
        }
    }
}

/// 僅在 SQLite 快照完全缺席時採用 fallback
pub fn merge_with_primary(
    primary: HelpContentSnapshot,
    fallback: &HelpContentSnapshot,
) -> HelpContentSnapshot {
    if primary.announcements.is_empty() && primary.notes.is_empty() {
        return fallback.clone();
    }
    HelpContentSnapshot {
        announcements: if primary.announcements.is_empty() {
            fallback.announcements.clone()
        } else {
            primary.announcements
        },
        notes: if primary.notes.is_empty() {
            fallback.notes.clone()
        } else {
            primary.notes
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_section_renders_announcements_and_notes() {
        let config: HelpContentConfig = toml::from_str(
            r#"
            [announcements]
            "維護公告" = "週四 06:00 停機"
            [server_notes]
            "經驗倍率" = "2.0x"
            "#,
        )
        .expect("fallback 設定應可解析");
        let snapshot = config.to_snapshot();
        assert_eq!(snapshot.announcements.len(), 1);
        assert_eq!(snapshot.announcements[0].title, "維護公告");
        assert_eq!(snapshot.notes[0].body, "2.0x");
    }

    #[test]
    fn missing_section_returns_empty_snapshot() {
        let config = HelpContentConfig::default();
        assert!(config.is_empty());
        let snapshot = config.to_snapshot();
        assert!(snapshot.announcements.is_empty());
        assert!(snapshot.notes.is_empty());
    }

    #[test]
    fn merge_keeps_primary_unless_absent() {
        let primary = HelpContentSnapshot::default();
        let fallback = HelpContentSnapshot::from_records(
            vec![
                crate::persistence::sqlite_help_content_store::AnnouncementRecord {
                    id: 1,
                    title: "備援".to_string(),
                    body: "b".to_string(),
                    priority: 0,
                    published_at_ms: 0,
                    expires_at_ms: None,
                    enabled: true,
                },
            ],
            Vec::new(),
        );
        assert_eq!(merge_with_primary(primary, &fallback), fallback);
    }
}
