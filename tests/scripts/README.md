# 測試運行腳本目錄

## 腳本文件

### `run_tests.sh` - 完整測試運行腳本
功能齊全的測試運行腳本，支持多種測試模式。

**用法：**
```bash
./tests/scripts/run_tests.sh [選項]
```

**選項：**
- `--unit` - 只運行單元測試
- `--integration` - 只運行集成測試
- `--performance` - 只運行性能測試
- `--all` - 運行所有測試（默認）
- `--help` - 顯示幫助信息

**示例：**
```bash
# 運行所有測試
./tests/scripts/run_tests.sh --all

# 只運行單元測試
./tests/scripts/run_tests.sh --unit

# 只運行集成測試
./tests/scripts/run_tests.sh --integration

# 只運行性能測試
./tests/scripts/run_tests.sh --performance
```

**功能：**
- 彩色輸出顯示測試結果
- 分類統計測試通過/失敗數量
- 自動檢查 cargo 是否可用
- 支持詳細的測試輸出

### `run_unit_tests.sh` - 快速單元測試腳本
快速運行單元測試的簡化腳本。

**用法：**
```bash
./tests/scripts/run_unit_tests.sh
```

**功能：**
- 自動運行代碼格式化檢查
- 自動運行代碼 lint 檢查
- 運行單元測試並顯示詳細輸出
- 簡單易用的單命令測試

## 為什麼將測試腳本放在 tests/ 目錄下？

1. **邏輯分組**：測試相關文件應該放在一起
2. **避免混淆**：`scripts/` 目錄用於 Rhai 遊戲腳本
3. **易於維護**：所有測試相關內容在一個目錄樹中
4. **標準實踐**：許多 Rust 項目將測試輔助腳本放在 tests/ 目錄下

## 與 cargo test 的區別

| 功能 | `run_tests.sh` | `cargo test` |
|------|----------------|--------------|
| 彩色輸出 | ✅ 支持 | ❌ 不支持 |
| 分類統計 | ✅ 支持 | ❌ 不支持 |
| 測試模式選擇 | ✅ 支持 | ❌ 不支持 |
| 自動格式化檢查 | ✅ 支持 | ❌ 不支持 |
| 自動 lint 檢查 | ✅ 支持 | ❌ 不支持 |
| 原生 Rust 支持 | ❌ 不支持 | ✅ 支持 |
| 直接集成 | ❌ 不支持 | ✅ 支持 |

## 推薦使用方式

### 開發過程中
```bash
# 快速檢查單元測試
./tests/scripts/run_unit_tests.sh

# 運行特定類型的測試
./tests/scripts/run_tests.sh --unit
```

### 提交前檢查
```bash
# 運行所有測試確保代碼質量
./tests/scripts/run_tests.sh --all
```

### CI/CD 流程
```bash
# 在 CI 中運行測試
./tests/scripts/run_tests.sh --all
```

## 自定義和擴展

如果需要自定義測試行為，可以：
1. 修改現有腳本
2. 創建新的測試腳本
3. 添加環境變量支持
4. 集成其他測試工具

## 注意事項

1. 確保腳本有執行權限：`chmod +x tests/scripts/*.sh`
2. 需要在項目根目錄運行腳本
3. 腳本依賴於 cargo 命令
4. 性能測試需要使用 `--release` 模式