# 單元測試目錄

## 目錄結構

### crypto/ - 加密/壓縮測試
- `test_huffman.rs`: Huffman 壓縮算法測試
- `test_twofish.rs`: Twofish 加密算法測試

### network/ - 網絡協議測試
- `test_tcp_basic.rs`: TCP 基礎連接測試
- `test_client_connection.rs`: 客戶端連接測試
- `test_packet_system.rs`: 封包系統測試

### ecs/ - ECS 組件測試
- `test_ecs_simple.rs`: ECS 基礎功能測試
- `test_spatial_index.rs`: 空間索引測試
- `test_ecs_conflict.rs`: ECS 衝突檢測測試
- `test_ecs_game_loop.rs`: 遊戲循環測試
- `test_simple_spatial.rs`: 簡單空間查詢測試

### script/ - 腳本系統測試
- `test_script_system.rs`: 腳本系統基礎測試
- `test_script_loading.rs`: 腳本加載測試
- `test_script_watcher.rs`: 腳本監視器測試
- `test_entity_api.rs`: 實體 API 測試
- `test_world_api.rs`: 世界 API 測試

### resources/ - 資源管理測試
- `test_rpx.rs`: RPX 資源加載器測試
- `test_link_table.rs`: 鏈接表測試
- `test_asset_manager.rs`: 資源管理器測試

## 運行測試

```bash
# 使用測試腳本運行所有單元測試
./tests/scripts/run_tests.sh --unit

# 快速運行單元測試
./tests/scripts/run_unit_tests.sh

# 使用 cargo 直接運行
cargo test --test "*" -- --test-threads=1

# 運行特定類別的測試
cargo test --test "test_huffman" -- --nocapture
cargo test --test "test_ecs_simple" -- --nocapture

# 運行帶輸出的測試
cargo test -- --nocapture
```

## 測試規範

1. **命名規範**: 所有測試文件以 `test_` 開頭
2. **測試函數**: 使用 `#[test]` 屬性標記測試函數
3. **異步測試**: 使用 `#[tokio::test]` 進行異步測試
4. **測試數據**: 測試數據放在 `test_data/` 目錄
5. **錯誤處理**: 使用 `Result` 類型進行錯誤處理

## 添加新測試

1. 在適當的子目錄中創建新測試文件
2. 遵循現有的測試模式
3. 更新此 README 文件
4. 確保測試可以獨立運行