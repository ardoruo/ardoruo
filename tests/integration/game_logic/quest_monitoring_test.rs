//! 任務監控系統測試

use ardor_uo::core::ecs::systems::quest_monitoring::{
    MonitoringConfig, QuestMonitoringManager, QuestMonitoringSystem,
};
use ardor_uo::core::ecs::systems::quest_system::{QuestData, QuestEvent, QuestRewards, QuestType};
use bevy_ecs::prelude::*;
use std::time::Duration;

#[test]
fn test_quest_monitoring_system_creation() {
    let config = MonitoringConfig::default();
    let manager = QuestMonitoringManager::new(config);

    assert!(manager.config.enabled);
    assert_eq!(manager.config.event_history_size, 10000);
    assert_eq!(manager.stats_update_interval, 60);
    assert!(manager.event_history.is_empty());
    assert!(manager.player_records.is_empty());
    assert!(manager.quest_completion_records.is_empty());
}

#[test]
fn test_quest_monitoring_event_recording() {
    let config = MonitoringConfig {
        enabled: true,
        event_history_size: 10,
        ..Default::default()
    };

    let mut manager = QuestMonitoringManager::new(config);

    // 記錄任務接受事件
    let accept_event = QuestEvent::QuestAccepted {
        entity_id: 1,
        quest_id: "test_quest_001".to_string(),
        timestamp: 1234567890,
    };

    manager.record_event(accept_event.clone());

    assert_eq!(manager.event_history.len(), 1);
    assert_eq!(manager.stats.active_quests, 1);
    assert!(manager.player_records.contains_key(&1));
    assert_eq!(manager.player_records[&1].active_quests, 1);

    // 記錄任務完成事件
    let complete_event = QuestEvent::QuestCompleted {
        entity_id: 1,
        quest_id: "test_quest_001".to_string(),
        rewards: QuestRewards::default(),
        completion_time: Duration::from_secs(60),
        timestamp: 1234567890,
    };

    manager.record_event(complete_event.clone());

    assert_eq!(manager.event_history.len(), 2);
    assert_eq!(manager.stats.completed_today, 1);
    assert_eq!(manager.stats.completed_this_week, 1);
    assert_eq!(manager.stats.total_completions, 1);
    assert_eq!(manager.stats.avg_completion_time, 60.0);
    assert!(
        manager
            .quest_completion_records
            .contains_key("test_quest_001")
    );
    assert_eq!(
        manager.quest_completion_records["test_quest_001"].completion_count,
        1
    );
    assert_eq!(manager.player_records[&1].completed_quests, 1);
    assert_eq!(manager.player_records[&1].active_quests, 0);
}

#[test]
fn test_quest_monitoring_performance_measurement() {
    let config = MonitoringConfig {
        enabled: true,
        enable_performance_monitoring: true,
        ..Default::default()
    };

    let mut manager = QuestMonitoringManager::new(config);

    // 記錄性能測量
    manager.record_performance_measurement("quest_load", Duration::from_millis(50));
    manager.record_performance_measurement("quest_load", Duration::from_millis(100));
    manager.record_performance_measurement("quest_load", Duration::from_millis(150));

    let stats = manager.get_performance_stats("quest_load").unwrap();

    assert_eq!(stats.count, 3);
    assert_eq!(stats.min, Duration::from_millis(50));
    assert_eq!(stats.max, Duration::from_millis(150));
    assert_eq!(stats.avg, Duration::from_millis(100));
}

#[test]
fn test_quest_monitoring_stats_update() {
    let config = MonitoringConfig {
        enabled: true,
        stats_update_interval_secs: 1, // 1秒更新一次，方便測試
        ..Default::default()
    };

    let mut manager = QuestMonitoringManager::new(config);

    // 創建一些測試任務數據
    let mut quest_data = std::collections::HashMap::new();
    quest_data.insert(
        "test_quest_001".to_string(),
        QuestData::new(
            "test_quest_001".to_string(),
            "測試任務".to_string(),
            "這是一個測試任務".to_string(),
            QuestType::KillQuest,
        ),
    );
    quest_data.insert(
        "test_quest_002".to_string(),
        QuestData::new(
            "test_quest_002".to_string(),
            "另一個測試任務".to_string(),
            "這是另一個測試任務".to_string(),
            QuestType::CollectQuest,
        ),
    );

    // 記錄一些事件
    manager.record_event(QuestEvent::QuestAccepted {
        entity_id: 1,
        quest_id: "test_quest_001".to_string(),
        timestamp: 1234567890,
    });

    manager.record_event(QuestEvent::QuestCompleted {
        entity_id: 1,
        quest_id: "test_quest_001".to_string(),
        rewards: QuestRewards::default(),
        completion_time: Duration::from_secs(60),
        timestamp: 1234567890,
    });

    // 更新統計
    manager.update_detailed_stats(&quest_data);

    assert_eq!(manager.stats.total_quests, 2);
    assert_eq!(manager.stats.by_type.len(), 2); // 應該有兩種任務類型
    assert!(manager.stats.by_type.contains_key(&QuestType::KillQuest));
    assert!(manager.stats.by_type.contains_key(&QuestType::CollectQuest));
}

#[test]
fn test_quest_monitoring_cleanup() {
    let config = MonitoringConfig {
        enabled: true,
        event_history_size: 10,
        ..Default::default()
    };

    let mut manager = QuestMonitoringManager::new(config);

    // 記錄一些事件
    for i in 0..15 {
        manager.record_event(QuestEvent::QuestAccepted {
            entity_id: i,
            quest_id: format!("test_quest_{}", i),
            timestamp: 1234567890 + i as u64,
        });
    }

    // 檢查事件歷史是否被限制
    assert_eq!(manager.event_history.len(), 10); // 應該只保留最後10個事件

    // 清理舊數據
    manager.cleanup_old_data(1); // 清理1天前的數據

    // 由於所有事件時間戳都很舊，應該被清理
    assert!(manager.event_history.is_empty());
}

#[test]
fn test_quest_monitoring_reports() {
    let config = MonitoringConfig::default();
    let mut manager = QuestMonitoringManager::new(config);

    // 記錄一些事件
    manager.record_event(QuestEvent::QuestAccepted {
        entity_id: 1,
        quest_id: "test_quest_001".to_string(),
        timestamp: 1234567890,
    });

    manager.record_event(QuestEvent::QuestCompleted {
        entity_id: 1,
        quest_id: "test_quest_001".to_string(),
        rewards: QuestRewards::default(),
        completion_time: Duration::from_secs(60),
        timestamp: 1234567890,
    });

    // 獲取統計報告
    let stats_report = manager.get_stats_report();
    assert!(!stats_report.is_empty());
    assert!(stats_report.contains("total_quests"));
    assert!(stats_report.contains("active_quests"));
    assert!(stats_report.contains("total_completions"));

    // 記錄性能測量並獲取性能報告
    manager.record_performance_measurement("test_operation", Duration::from_millis(100));
    let perf_report = manager.get_performance_report();
    assert!(!perf_report.is_empty());
    assert!(perf_report.contains("test_operation"));
}

#[test]
fn test_quest_monitoring_player_stats() {
    let config = MonitoringConfig::default();
    let mut manager = QuestMonitoringManager::new(config);

    // 為多個玩家記錄事件
    for player_id in 1..=5 {
        manager.record_event(QuestEvent::QuestAccepted {
            entity_id: player_id,
            quest_id: format!("test_quest_{}", player_id),
            timestamp: 1234567890,
        });

        manager.record_event(QuestEvent::QuestCompleted {
            entity_id: player_id,
            quest_id: format!("test_quest_{}", player_id),
            rewards: QuestRewards::default(),
            completion_time: Duration::from_secs(player_id as u64 * 10),
            timestamp: 1234567890,
        });
    }

    // 創建任務數據並更新統計
    let mut quest_data = std::collections::HashMap::new();
    for i in 1..=5 {
        quest_data.insert(
            format!("test_quest_{}", i),
            QuestData::new(
                format!("test_quest_{}", i),
                format!("測試任務 {}", i),
                format!("這是測試任務 {}", i),
                QuestType::KillQuest,
            ),
        );
    }

    manager.update_detailed_stats(&quest_data);

    // 檢查玩家統計
    assert_eq!(manager.stats.player_stats.total_players, 5);
    assert_eq!(manager.stats.player_stats.active_players, 5);
    assert_eq!(manager.stats.player_stats.avg_completions_per_player, 1.0);
    assert_eq!(manager.stats.player_stats.top_players.len(), 5); // 應該有5個頂級玩家
    assert_eq!(manager.stats.player_stats.progress_distribution.len(), 1); // 所有玩家都是新手
}

#[test]
fn test_quest_monitoring_time_series() {
    let config = MonitoringConfig::default();
    let mut manager = QuestMonitoringManager::new(config);

    // 記錄不同時間的事件
    let base_timestamp = 1234567890;

    // 記錄每小時的事件（模擬24小時）
    for hour in 0..24 {
        let timestamp = base_timestamp + (hour * 3600) as u64;

        manager.record_event(QuestEvent::QuestCompleted {
            entity_id: 1,
            quest_id: "test_quest".to_string(),
            rewards: QuestRewards::default(),
            completion_time: Duration::from_secs(60),
            timestamp,
        });
    }

    // 檢查時間序列數據
    assert_eq!(manager.stats.time_series.hourly_completions.len(), 24);

    // 每個小時應該至少有1個完成
    for &count in &manager.stats.time_series.hourly_completions {
        assert!(count >= 1);
    }
}

#[test]
fn test_quest_monitoring_disabled() {
    let config = MonitoringConfig {
        enabled: false, // 禁用監控
        ..Default::default()
    };

    let mut manager = QuestMonitoringManager::new(config);

    // 記錄事件（應該被忽略）
    manager.record_event(QuestEvent::QuestAccepted {
        entity_id: 1,
        quest_id: "test_quest".to_string(),
        timestamp: 1234567890,
    });

    // 檢查事件是否被忽略
    assert!(manager.event_history.is_empty());
    assert_eq!(manager.stats.active_quests, 0);
}

#[test]
fn test_quest_monitoring_configuration() {
    // 測試不同的配置選項
    let config = MonitoringConfig {
        enabled: true,
        event_history_size: 100,
        performance_measurement_count: 50,
        stats_update_interval_secs: 30,
        record_player_details: false,
        record_quest_details: false,
        enable_performance_monitoring: false,
    };

    let manager = QuestMonitoringManager::new(config);

    assert_eq!(manager.config.event_history_size, 100);
    assert_eq!(manager.config.performance_measurement_count, 50);
    assert_eq!(manager.stats_update_interval, 30);
    assert!(!manager.config.record_player_details);
    assert!(!manager.config.record_quest_details);
    assert!(!manager.config.enable_performance_monitoring);
}
