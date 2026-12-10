# 集成測試目錄

## 目錄結構

### login/ - 登錄流程測試
- `test_full_login_flow.rs`: 完整登錄流程測試
- `test_player_creation.rs`: 玩家創建測試

### game_logic/ - 遊戲邏輯測試
- `test_game_logic_integration.rs`: 遊戲邏輯集成測試
- `test_combat_ai_performance.rs`: 戰鬥 AI 性能測試
- `test_spatial_integration.rs`: 空間索引集成測試
- `test_event_system_integration.rs`: 事件系統集成測試
- `movement_integration_test.rs`: 移動系統集成測試
- `movement_system_integration.rs`: 移動系統集成測試
- `quest_core_test.rs`: 任務核心測試
- `quest_event_integration_test.rs`: 任務事件集成測試
- `quest_event_integration_simple_test.rs`: 簡單任務事件集成測試
- `quest_monitoring_test.rs`: 任務監控測試
- `server_quest_integration_test.rs`: 服務器任務集成測試
- `test_quest_integration.rs`: 任務集成測試
- `quest_integration_demo.rs`: 任務集成演示
- `simple_quest_test.rs`: 簡單任務測試

### persistence/ - 持久化測試
- `test_shutdown.rs`: 關機流程測試
- `test_sled.rs`: Sled 數據庫測試
- `persistence_integration_test.rs`: 持久化集成測試
- `incremental_save_events_test.rs`: 增量存檔事件測試

### 根目錄集成測試
- `basic_integration_test.rs`: 基礎集成測試
- `integration_tests.rs`: 集成測試套件
- `test_integration.rs`: 集成測試
- `test_integration_tests.rs`: 集成測試套件

## 運行測試

```bash
# 使用測試腳本運行所有集成測試
./tests/scripts/run_tests.sh --integration

# 使用 cargo 直接運行
cargo test --test "*" -- --test-threads=1

# 運行特定類別的測試
cargo test --test "test_full_login_flow" -- --nocapture
cargo test --test "test_game_logic_integration" -- --nocapture

# 運行帶輸出的測試
cargo test -- --nocapture
```

## 測試特點

1. **系統集成**: 測試多個系統的協同工作
2. **端到端測試**: 模擬完整的用戶流程
3. **數據持久化**: 測試數據庫操作和持久化
4. **網絡通信**: 測試網絡協議和通信
5. **性能監控**: 監控系統性能和資源使用

## 測試數據

集成測試使用真實的數據庫和網絡連接，需要：
1. 測試數據庫實例
2. 網絡連接配置
3. 測試用戶帳戶
4. 遊戲世界狀態

## 注意事項

1. **測試隔離**: 每個測試應該獨立運行，不依賴其他測試的狀態
2. **資源清理**: 測試完成後清理創建的資源
3. **錯誤恢復**: 測試應該能夠從錯誤中恢復
4. **性能考慮**: 集成測試可能較慢，需要合理設置超時時間