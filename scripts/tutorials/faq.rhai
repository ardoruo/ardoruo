// ============================================================================
// FAQ 腳本 - 常見問題解答系統
// ============================================================================
// 
// 這個腳本提供常見問題解答系統，幫助開發者快速解決問題。
// 包含：基礎問題、API問題、性能問題、錯誤處理、進階問題、故障排除工具
//
// 使用方式：
// 1. 直接調用 FAQ 函數獲取答案
// 2. 使用 search_faq() 搜索相關問題
// 3. 使用 get_troubleshooting_tool() 獲取故障排除工具
//
// 作者：ArdorUO 開發團隊
// 版本：1.0.0
// 更新日期：2026-01-30
// ============================================================================

// ============================================================================
// 1. 基礎問題解答
// ============================================================================

// 如何開始使用 Rhai 腳本？
fn get_started() {
    print("🎯 如何開始使用 Rhai 腳本？");
    print("==========================================");
    print("1. 確保已安裝 Rhai 引擎");
    print("2. 創建 scripts/ 目錄結構");
    print("3. 參考 api_tutorial.rhai 學習 API 使用");
    print("4. 從簡單腳本開始，逐步增加複雜度");
    print("5. 使用 print() 和 debug() 調試腳本");
    print("6. 參考 best_practices.rhai 了解最佳實踐");
}

// 如何調試腳本？
fn debug_scripts() {
    print("🔧 如何調試腳本？");
    print("==========================================");
    print("1. 使用 print() 輸出變量值");
    print("2. 使用 debug() 輸出詳細調試信息");
    print("3. 檢查日誌文件中的錯誤信息");
    print("4. 使用 try-catch 捕獲異常");
    print("5. 逐步執行代碼，確認每步結果");
    print("6. 使用單元測試驗證功能");
}

// 如何處理錯誤？
fn handle_errors() {
    print("⚠️ 如何處理錯誤？");
    print("==========================================");
    print("1. 使用 try-catch 塊捕獲異常");
    print("2. 檢查函數返回值是否為 null");
    print("3. 驗證輸入參數的有效性");
    print("4. 使用 assert() 進行斷言檢查");
    print("5. 記錄錯誤到日誌文件");
    print("6. 提供友好的錯誤信息給用戶");
}

// ============================================================================
// 2. API 問題解答
// ============================================================================

// 如何調用遊戲 API？
fn call_game_api() {
    print("🎮 如何調用遊戲 API？");
    print("==========================================");
    print("1. 確保已導入正確的 API 模塊");
    print("2. 使用正確的函數簽名和參數");
    print("3. 檢查返回值是否為 null");
    print("4. 處理可能的錯誤情況");
    print("5. 參考 api_tutorial.rhai 中的示例");
    print("6. 使用類型檢查確保參數正確");
}

// 如何註冊事件處理器？
fn register_event_handlers() {
    print("📡 如何註冊事件處理器？");
    print("==========================================");
    print("1. 使用 on_event() 函數註冊事件");
    print("2. 指定正確的事件類型");
    print("3. 提供事件處理函數");
    print("4. 確保事件處理函數返回正確類型");
    print("5. 使用 remove_event_handler() 取消註冊");
    print("6. 避免在事件處理器中執行長時間操作");
}

// 如何訪問實體數據？
fn access_entity_data() {
    print("🏷️ 如何訪問實體數據？");
    print("==========================================");
    print("1. 使用 get_entity() 獲取實體");
    print("2. 使用 get_component() 獲取組件");
    print("3. 檢查實體是否存在");
    print("4. 處理實體被銷毀的情況");
    print("5. 使用緩存避免頻繁查詢");
    print("6. 批量操作提高性能");
}

// ============================================================================
// 3. 性能問題解答
// ============================================================================

// 如何優化腳本性能？
fn optimize_performance() {
    print("⚡ 如何優化腳本性能？");
    print("==========================================");
    print("1. 避免在主循環中執行耗時操作");
    print("2. 使用緩存減少重複計算");
    print("3. 批量操作減少 API 調用次數");
    print("4. 使用惰性加載延遲初始化");
    print("5. 避免遞歸深度過大");
    print("6. 定期清理不再使用的資源");
}

// 如何避免內存洩漏？
fn avoid_memory_leaks() {
    print("💾 如何避免內存洩漏？");
    print("==========================================");
    print("1. 及時取消註冊事件處理器");
    print("2. 清理不再使用的變量和數據");
    print("3. 避免循環引用");
    print("4. 使用弱引用處理緩存");
    print("5. 定期檢查內存使用情況");
    print("6. 使用內存分析工具檢測洩漏");
}

// 如何處理大量實體？
fn handle_many_entities() {
    print("👥 如何處理大量實體？");
    print("==========================================");
    print("1. 使用空間索引加速查詢");
    print("2. 分批處理實體，避免卡頓");
    print("3. 使用異步操作提高響應性");
    print("4. 實現實體池重用對象");
    print("5. 使用視錐剔除減少渲染負載");
    print("6. 動態調整更新頻率");
}

// ============================================================================
// 4. 錯誤處理解答
// ============================================================================

// 常見錯誤代碼及解決方法
fn common_error_codes() {
    print("🚨 常見錯誤代碼及解決方法");
    print("==========================================");
    print("錯誤代碼 1001: 實體不存在");
    print("  解決方法: 檢查實體 ID 是否正確，實體是否已被銷毀");
    print("");
    print("錯誤代碼 1002: 組件不存在");
    print("  解決方法: 檢查組件類型是否正確，實體是否擁有該組件");
    print("");
    print("錯誤代碼 1003: 權限不足");
    print("  解決方法: 檢查當前上下文是否有足夠權限執行操作");
    print("");
    print("錯誤代碼 1004: 資源不足");
    print("  解決方法: 檢查內存、存儲空間是否足夠");
    print("");
    print("錯誤代碼 1005: 網絡錯誤");
    print("  解決方法: 檢查網絡連接，重試操作");
}

// 如何調試運行時錯誤？
fn debug_runtime_errors() {
    print("🐛 如何調試運行時錯誤？");
    print("==========================================");
    print("1. 檢查錯誤日誌中的堆棧跟踪");
    print("2. 使用 debug_backtrace() 獲取調用棧");
    print("3. 重現錯誤的最小測試用例");
    print("4. 檢查變量值和類型");
    print("5. 使用斷點調試（如果支持）");
    print("6. 搜索類似錯誤的解決方案");
}

// 如何報告錯誤？
fn report_errors() {
    print("📋 如何報告錯誤？");
    print("==========================================");
    print("1. 收集錯誤發生的詳細信息");
    print("2. 記錄錯誤代碼和錯誤信息");
    print("3. 提供重現步驟");
    print("4. 包含相關的代碼片段");
    print("5. 提供系統環境信息");
    print("6. 提交到錯誤跟踪系統");
}

// ============================================================================
// 5. 進階問題解答
// ============================================================================

// 如何創建自定義事件？
fn create_custom_events() {
    print("🎭 如何創建自定義事件？");
    print("==========================================");
    print("1. 定義事件數據結構");
    print("2. 使用 register_event_type() 註冊事件類型");
    print("3. 使用 emit_event() 發送事件");
    print("4. 在其他腳本中註冊事件處理器");
    print("5. 處理事件傳播和取消");
    print("6. 清理不再使用的事件類型");
}

// 如何實現插件系統？
fn implement_plugin_system() {
    print("🔌 如何實現插件系統？");
    print("==========================================");
    print("1. 定義插件接口和約定");
    print("2. 實現插件加載器");
    print("3. 提供插件配置系統");
    print("4. 實現插件依賴管理");
    print("5. 提供插件生命周期管理");
    print("6. 實現插件熱重載");
}

// 如何進行性能分析？
fn performance_profiling() {
    print("📊 如何進行性能分析？");
    print("==========================================");
    print("1. 使用 performance.now() 測量執行時間");
    print("2. 分析函數調用次數和頻率");
    print("3. 檢查內存使用模式和增長");
    print("4. 識別性能瓶頸和熱點");
    print("5. 使用性能分析工具");
    print("6. 優化關鍵路徑代碼");
}

// ============================================================================
// 6. 故障排除工具
// ============================================================================

// 獲取系統狀態信息
fn get_system_status() {
    print("📈 系統狀態信息");
    print("==========================================");
    
    // 獲取腳本引擎狀態
    let script_count = get_script_count();
    let memory_usage = get_memory_usage();
    let uptime = get_uptime();
    
    print(`運行中的腳本數量: ${script_count}`);
    print(`內存使用量: ${memory_usage} MB`);
    print(`運行時間: ${uptime} 秒`);
    
    // 獲取遊戲狀態
    let entity_count = get_entity_count();
    let player_count = get_player_count();
    let fps = get_fps();
    
    print(`實體數量: ${entity_count}`);
    print(`在線玩家數量: ${player_count}`);
    print(`FPS: ${fps}`);
    
    // 獲取性能指標
    let avg_frame_time = get_avg_frame_time();
    let peak_memory = get_peak_memory();
    let error_count = get_error_count();
    
    print(`平均幀時間: ${avg_frame_time} ms`);
    print(`峰值內存: ${peak_memory} MB`);
    print(`錯誤計數: ${error_count}`);
}

// 檢查常見配置問題
fn check_configuration_issues() {
    print("🔍 檢查常見配置問題");
    print("==========================================");
    
    let issues = [];
    
    // 檢查腳本目錄
    if !directory_exists("scripts") {
        issues.push("❌ scripts/ 目錄不存在");
    }
    
    // 檢查 API 可用性
    if !is_api_available("world") {
        issues.push("❌ World API 不可用");
    }
    
    // 檢查事件系統
    if !is_event_system_ready() {
        issues.push("❌ 事件系統未就緒");
    }
    
    // 檢查內存限制
    let memory_limit = get_memory_limit();
    if memory_limit < 100 {
        issues.push(`⚠️ 內存限制較低: ${memory_limit} MB`);
    }
    
    // 輸出檢查結果
    if issues.len() == 0 {
        print("✅ 所有配置檢查通過");
    } else {
        for issue in issues {
            print(issue);
        }
    }
}

// 清理系統資源
fn cleanup_system_resources() {
    print("🧹 清理系統資源");
    print("==========================================");
    
    let cleaned = 0;
    
    // 清理未使用的事件處理器
    let event_handlers = get_event_handler_count();
    cleaned += cleanup_unused_event_handlers();
    print(`清理事件處理器: ${cleaned}/${event_handlers}`);
    
    // 清理緩存
    let cache_size = get_cache_size();
    cleaned += cleanup_cache();
    print(`清理緩存: ${cleaned} 項，原大小: ${cache_size}`);
    
    // 清理臨時文件
    let temp_files = get_temp_file_count();
    cleaned += cleanup_temp_files();
    print(`清理臨時文件: ${cleaned} 個，原數量: ${temp_files}`);
    
    print(`總共清理資源: ${cleaned} 項`);
}

// ============================================================================
// 7. 主 FAQ 函數
// ============================================================================

// 獲取常見問題解答
// 註：Rhia 無 `match`，改用 `switch`。
fn faq(topic) {
    switch topic {
        "get_started" => get_started(),
        "debug_scripts" => debug_scripts(),
        "handle_errors" => handle_errors(),
        "call_game_api" => call_game_api(),
        "register_event_handlers" => register_event_handlers(),
        "access_entity_data" => access_entity_data(),
        "optimize_performance" => optimize_performance(),
        "avoid_memory_leaks" => avoid_memory_leaks(),
        "handle_many_entities" => handle_many_entities(),
        "common_error_codes" => common_error_codes(),
        "debug_runtime_errors" => debug_runtime_errors(),
        "report_errors" => report_errors(),
        "create_custom_events" => create_custom_events(),
        "implement_plugin_system" => implement_plugin_system(),
        "performance_profiling" => performance_profiling(),
        _ => print(`未找到主題: ${topic}`)
    }
}

// 搜索 FAQ
fn search_faq(keyword) {
    print(`🔍 搜索關鍵詞: ${keyword}`);
    print("==========================================");
    
    let topics = [
        "get_started", "debug_scripts", "handle_errors",
        "call_game_api", "register_event_handlers", "access_entity_data",
        "optimize_performance", "avoid_memory_leaks", "handle_many_entities",
        "common_error_codes", "debug_runtime_errors", "report_errors",
        "create_custom_events", "implement_plugin_system", "performance_profiling"
    ];
    
    let matches = [];
    
    for topic in topics {
        // 這裡應該實現關鍵詞匹配邏輯
        // 簡化版本：直接調用相關函數
        if contains(topic, keyword) {
            matches.push(topic);
        }
    }
    
    if matches.len() > 0 {
        print(`找到 ${matches.len()} 個相關主題:`);
        for m in matches {
            print(`  • ${m}`);
        }
    } else {
        print("未找到相關主題");
    }
}

// 獲取故障排除工具
// 註：Rhia 無 `match`，改用 `switch`。
fn get_troubleshooting_tool(tool_name) {
    switch tool_name {
        "system_status" => get_system_status(),
        "check_config" => check_configuration_issues(),
        "cleanup" => cleanup_system_resources(),
        _ => print(`未找到工具: ${tool_name}`)
    }
}

// ============================================================================
// 8. 輔助函數
// ============================================================================

// 檢查字符串是否包含關鍵詞（簡化版本）
fn contains(str, keyword) {
    // 簡化實現，實際應該使用正則表達式或更複雜的匹配
    str.to_string().to_lower().contains(keyword.to_string().to_lower())
}

// ============================================================================
// 9. 示例使用
// ============================================================================

// 顯示所有可用主題
fn show_all_topics() {
    print("📚 所有可用 FAQ 主題");
    print("==========================================");
    
    let categories = [
        ["基礎問題", ["get_started", "debug_scripts", "handle_errors"]],
        ["API 問題", ["call_game_api", "register_event_handlers", "access_entity_data"]],
        ["性能問題", ["optimize_performance", "avoid_memory_leaks", "handle_many_entities"]],
        ["錯誤處理", ["common_error_codes", "debug_runtime_errors", "report_errors"]],
        ["進階問題", ["create_custom_events", "implement_plugin_system", "performance_profiling"]]
    ];
    
    for category in categories {
        let category_name = category[0];
        let topics = category[1];
        
        print(`\n${category_name}:`);
        for topic in topics {
            print(`  • ${topic}`);
        }
    }
    
    print("\n🔧 故障排除工具:");
    print("  • system_status - 獲取系統狀態");
    print("  • check_config - 檢查配置問題");
    print("  • cleanup - 清理系統資源");
}

// ============================================================================
// 10. 初始化
// ============================================================================

// 初始化 FAQ 系統
fn init_faq() {
    print("✅ FAQ 系統已初始化");
    print("使用 faq('主題名稱') 獲取解答");
    print("使用 search_faq('關鍵詞') 搜索相關主題");
    print("使用 get_troubleshooting_tool('工具名稱') 使用故障排除工具");
    print("使用 show_all_topics() 查看所有可用主題");
}

// 自動初始化
init_faq();

// ============================================================================
// 結束
// ============================================================================