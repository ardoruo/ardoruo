//! `SqliteAiStore` Per-Player NPC 記憶持久化整合測試（`AI-05a`）。
//!
//! 驗證重點：
//! 1. 多玩家對同一 NPC 的記憶與好感度互相隔離。
//! 2. 非同步寫入／讀取可跨資料庫重開 round-trip。
//! 3. `summary_json` 損壞時安全回退空記憶，且不影響同 NPC 其他玩家讀取。

use ardor_uo::persistence::{
    PersistenceError, PlayerMemoryEntry, PlayerMemorySummary, SqliteAiStore, SqliteDb,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn summary(kind: &str, text: &str, at_ms: i64) -> PlayerMemorySummary {
    PlayerMemorySummary {
        entries: vec![PlayerMemoryEntry {
            kind: kind.to_string(),
            summary: text.to_string(),
            at_ms,
        }],
    }
}

#[tokio::test]
async fn player_memories_persist_across_reopen_and_stay_isolated() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ai_player_memory.sqlite");
    let friendly = summary("helped", "替玩家解毒", 1_700_000_000_000);
    let hostile = summary("attacked", "遭到偷襲", 1_700_000_500_000);

    {
        let store = SqliteAiStore::from_db(SqliteDb::open(&path)?)?;
        store
            .upsert_player_memory_async("healer_npc", 0x0000_0011, 0.75, &friendly)
            .await?;
        store
            .upsert_player_memory_async("healer_npc", 0x0000_0022, -0.9, &hostile)
            .await?;

        let isolated = store.list_npc_player_memories_async("healer_npc").await?;
        assert_eq!(isolated.len(), 2);
        assert_eq!(isolated[0].player_serial, 0x0000_0011);
        assert_eq!(isolated[1].player_serial, 0x0000_0022);
        assert_eq!(isolated[0].summary, friendly);
        assert_eq!(isolated[1].summary, hostile);
    }

    let reopened = SqliteAiStore::from_db(SqliteDb::open(&path)?)?;
    let first = reopened
        .load_player_memory_async("healer_npc", 0x0000_0011)
        .await?
        .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "healer_npc/11"))?;
    let second = reopened
        .load_player_memory_async("healer_npc", 0x0000_0022)
        .await?
        .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "healer_npc/22"))?;

    assert_eq!(first.summary, friendly);
    assert_eq!(second.summary, hostile);
    assert!((first.relation_score - 0.75).abs() < f32::EPSILON);
    assert!((second.relation_score + 0.9).abs() < f32::EPSILON);
    assert!(!first.recovered_from_corrupt_json);
    assert!(!second.recovered_from_corrupt_json);

    // 刪除單一玩家記憶不影響同一 NPC 的其他玩家
    assert!(
        reopened
            .delete_player_memory_async("healer_npc", 0x0000_0011)
            .await?
    );
    assert!(
        reopened
            .load_player_memory_async("healer_npc", 0x0000_0011)
            .await?
            .is_none()
    );
    assert!(
        reopened
            .load_player_memory_async("healer_npc", 0x0000_0022)
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn corrupt_summary_json_falls_back_to_empty_memory() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ai_player_memory_corrupt.sqlite");
    let store = SqliteAiStore::from_db(SqliteDb::open(&path)?)?;

    // 以獨立連線植入損壞 JSON，模擬舊資料或人工破壞。
    let writer = SqliteDb::open(&path)?;
    writer.execute_write(|conn| {
        conn.execute(
            "INSERT INTO npc_player_memories
                 (npc_key, player_serial, relation_score, summary_json, updated_at)
             VALUES ('broken_npc', 11, 0.5, '{broken', 1000),
                    ('broken_npc', 22, -0.5, '[1, 2, 3]', 2000)",
            [],
        )
        .map_err(|e| PersistenceError::database("植入損壞記憶資料", e))?;
        Ok(())
    })?;
    drop(writer);

    let first = store
        .load_player_memory_async("broken_npc", 11)
        .await?
        .ok_or_else(|| PersistenceError::not_found("npc_player_memory", "broken_npc/11"))?;
    assert!(first.recovered_from_corrupt_json);
    assert!(first.summary.is_empty());
    assert!((first.relation_score - 0.5).abs() < f32::EPSILON);
    assert_eq!(first.updated_at_ms, 1000);

    let all = store.list_npc_player_memories_async("broken_npc").await?;
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|record| record.summary.is_empty()));

    // 覆寫後恢復為可正常讀取的記憶
    let repaired = store
        .upsert_player_memory_async("broken_npc", 11, 0.5, &summary("spoke", "重新對話", 3000))
        .await?;
    assert!(!repaired.recovered_from_corrupt_json);
    assert_eq!(repaired.summary.len(), 1);
    Ok(())
}
