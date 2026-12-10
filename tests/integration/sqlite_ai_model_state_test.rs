//! `SqliteAiStore` 雙模型開關與 artifact 狀態持久化整合測試（`AI-01b`）。
//!
//! 驗證重點：
//! 1. 空資料庫回傳安全預設值（雙模型關閉、`NotDownloaded`）。
//! 2. 開關與模型 artifact 狀態可跨資料庫重開 round-trip。
//! 3. 資料表被移除後，下一次讀取會自動重建並回傳預設值。

use ardor_uo::core::ecs::systems::ai_model::{DualModelToggles, LocalModelState, ModelKind};
use ardor_uo::persistence::PersistenceError;
use ardor_uo::persistence::sqlite_ai_store::AiModelSettings;
use ardor_uo::persistence::{SqliteAiStore, SqliteDb};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn model_state_persists_across_reopen() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ai_model_state.sqlite");
    let ready = LocalModelState::ready("v1", "sha256-abc", "/models/npc_lightgbm.txt")?;

    {
        let store = SqliteAiStore::from_db(SqliteDb::open(&path)?)?;
        let defaults = store.load_model_states().await?;
        assert_eq!(defaults.status.toggles(), DualModelToggles::default());
        assert_eq!(
            defaults.status.state(ModelKind::Llm),
            &LocalModelState::NotDownloaded
        );

        store.save_model_toggle(ModelKind::Llm, true).await?;
        store
            .upsert_model_artifact(ModelKind::LightGbm, &ready)
            .await?;
    }

    let reopened = SqliteAiStore::from_db(SqliteDb::open(&path)?)?;
    let snapshot = reopened.load_model_states().await?;
    assert!(snapshot.status.is_enabled(ModelKind::Llm));
    assert!(!snapshot.status.is_enabled(ModelKind::LightGbm));
    assert_eq!(snapshot.status.state(ModelKind::LightGbm), &ready);
    Ok(())
}

#[tokio::test]
async fn settings_round_trip_and_missing_tables_recover() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("ai_model_missing.sqlite");
    let store = SqliteAiStore::from_db(SqliteDb::open(&path)?)?;

    let settings = AiModelSettings {
        toggles: DualModelToggles::new(false, true),
        llm_endpoint: Some("http://localhost:11434/v1".to_string()),
        lightgbm_model_file: Some("npc_lightgbm.txt".to_string()),
        updated_at_ms: 0,
    };
    let saved = store.save_model_settings(&settings).await?;
    assert_eq!(
        saved.llm_endpoint.as_deref(),
        Some("http://localhost:11434/v1")
    );

    // 由獨立連線刪除資料表，模擬舊資料庫或人為刪表情境。
    let dropper = SqliteDb::open(&path)?;
    dropper.execute_write(|conn| {
        conn.execute_batch(
            "DROP TABLE IF EXISTS ai_model_settings;
             DROP TABLE IF EXISTS ai_model_artifacts;",
        )
        .map_err(|e| PersistenceError::database("刪除測試資料表", e))
    })?;
    drop(dropper);

    let snapshot = store.load_model_states().await?;
    assert_eq!(snapshot.status.toggles(), DualModelToggles::default());
    assert_eq!(
        snapshot.status.state(ModelKind::LightGbm),
        &LocalModelState::NotDownloaded
    );
    assert!(snapshot.llm_endpoint.is_none());
    assert!(snapshot.lightgbm_model_file.is_none());

    // 自動重建後仍可正常寫入與讀回。
    store.save_model_toggle(ModelKind::LightGbm, true).await?;
    let reloaded = store.load_model_states().await?;
    assert!(reloaded.status.is_enabled(ModelKind::LightGbm));
    Ok(())
}
