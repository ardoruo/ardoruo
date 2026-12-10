// ============================================================================
// 最佳實踐指南腳本 (best_practices.rhai)
// ============================================================================
// 這個腳本展示了 ArdorUO 腳本開發的最佳實踐模式
// 包含配置管理、錯誤處理、性能優化、事件驅動、狀態管理等模式
// ============================================================================

// ============================================================================
// 1. 配置管理最佳實踐
// ============================================================================
// 註：Rhia 無物件常值 `{}`（那是區塊），所有映射必須用 `#{ ... }`。

// 使用模塊化的配置管理
let config_module = #{};

// 1.1 分層配置結構
fn config_set_database(cfg) {
    cfg.database = #{ host: "localhost", port: 5432, username: "ardoruo", password: "secret", max_connections: 10 };
}
fn config_set_network(cfg) {
    cfg.network = #{ port: 2593, max_clients: 1000, timeout: 30000, compression: true, encryption: true };
}
fn config_set_game(cfg) {
    cfg.game = #{ tick_rate: 20, max_entities: 10000, save_interval: 300, log_level: "info" };
}

// 1.2 環境變數覆蓋（範例：env 模組由主機註冊，此處為語法示範）
fn config_get_env_config() {
    let env_config = #{};
    // 從環境變數讀取配置
    if env::get("DB_HOST") != () {
        env_config.database_host = env::get("DB_HOST");
    }
    if env::get("DB_PORT") != () {
        env_config.database_port = env::get("DB_PORT").to_int();
    }
    env_config
}

// 1.3 配置驗證
fn config_validate(cfg) {
    let errors = [];

    // 驗證資料庫配置
    if cfg.database.port <= 0 || cfg.database.port > 65535 {
        errors.push("資料庫端口必須在 1-65535 範圍內");
    }
    if cfg.database.max_connections <= 0 {
        errors.push("最大連接數必須大於 0");
    }
    // 驗證遊戲配置
    if cfg.game.tick_rate < 10 || cfg.game.tick_rate > 100 {
        errors.push("遊戲 tick 率必須在 10-100 範圍內");
    }
    if cfg.game.max_entities <= 0 {
        errors.push("最大實體數必須大於 0");
    }
    errors
}

// ============================================================================
// 2. 錯誤處理最佳實踐
// ============================================================================

// 2.1 定義錯誤類型
let ErrorType = #{ DatabaseError: 1, NetworkError: 2, GameLogicError: 3, ValidationError: 4, ResourceError: 5, PermissionError: 6 };

// 2.2 錯誤處理裝飾器模式
fn with_error_handling(func, error_type, fallback_value) {
    return || {
        try {
            return func();
        } catch(err) {
            // 記錄錯誤
            log::error(`[${error_type}] ${err}`);
            // 發送錯誤事件
            let error_event = #{ type: "error_occurred", error_type: error_type, message: err.to_string(), timestamp: time::now() };
            event::emit("system_error", error_event);
            // 返回備用值
            return fallback_value;
        }
    };
}

// 2.3 重試機制
fn with_retry(func, max_retries, delay_ms) {
    return || {
        let last_error = ();
        for i in 0..max_retries {
            try {
                return func();
            } catch(err) {
                last_error = err;
                if i < max_retries - 1 {
                    log::warn(`操作失敗，第 ${i + 1} 次重試: ${err}`);
                    time::sleep(delay_ms * (i + 1)); // 指數退避
                }
            }
        }
        throw `操作失敗，已重試 ${max_retries} 次: ${last_error}`;
    };
}

// 2.4 資源管理 (RAII 模式)
// 註：Rhia 沒有 finally/defer，必須在成功與失敗路徑都明確釋放資源。
fn with_resource(resource_name, acquire_func, release_func, use_func) {
    let resource = acquire_func();

    let result = ();
    let failure = ();
    try {
        result = call(use_func, resource);
    } catch(err) {
        failure = err;
        log::error(`資源 ${resource_name} 使用失敗: ${err}`);
    }

    // 確保釋放資源
    try {
        call(release_func, resource);
    } catch(release_err) {
        log::error(`資源 ${resource_name} 釋放失敗: ${release_err}`);
    }

    if failure != () {
        throw `資源 ${resource_name} 使用失敗: ${failure}`;
    }
    result
}

// ============================================================================
// 3. 性能優化最佳實踐
// ============================================================================

// 3.1 快取模式
let CacheManager = #{ cache: #{}, max_size: 1000, ttl: 300000 };

fn cache_get(key) {
    let entry = CacheManager.cache[key];
    if entry != () {
        let now = time::now();
        if now - entry.timestamp < CacheManager.ttl {
            entry.last_access = now;
            return entry.value;
        } else {
            call(CacheManager.cache.remove, key);
        }
    }
    return ();
}

fn cache_set(key, value) {
    if CacheManager.cache.len() >= CacheManager.max_size {
        let oldest_key = ();
        let oldest_time = time::now();
        for cache_key in CacheManager.cache.keys() {
            if CacheManager.cache[cache_key].last_access < oldest_time {
                oldest_time = CacheManager.cache[cache_key].last_access;
                oldest_key = cache_key;
            }
        }
        if oldest_key != () {
            call(CacheManager.cache.remove, oldest_key);
        }
    }
    CacheManager.cache[key] = #{ value: value, timestamp: time::now(), last_access: time::now() };
}

fn cache_clear() {
    CacheManager.cache = #{};
}

fn cache_cleanup() {
    let now = time::now();
    let expired_keys = [];
    for key in CacheManager.cache.keys() {
        if now - CacheManager.cache[key].timestamp > CacheManager.ttl {
            expired_keys.push(key);
        }
    }
    for key in expired_keys {
        call(CacheManager.cache.remove, key);
    }
    log::trace(`清理了 ${expired_keys.len()} 個過期快取項目`);
}

// 3.2 批量操作模式
fn batch_operation(operation_func, items, batch_size) {
    let results = [];
    let total_items = items.len();
    for i in range(0, total_items, batch_size) {
        let batch_end = min(i + batch_size, total_items);
        let batch = items.extract(i, batch_end - i);
        log::trace(`處理批次 ${i / batch_size + 1}/${ceil(total_items / batch_size)}`);
        let batch_results = call(operation_func, batch);
        results += batch_results;
        if i + batch_size < total_items {
            time::sleep(1);
        }
    }
    results
}

// 3.3 惰性加載模式
let LazyLoader = #{ loaded: false, data: (), loader_func: () };

fn lazy_init(loader) {
    LazyLoader.loader_func = loader;
}

fn lazy_get() {
    if !LazyLoader.loaded {
        LazyLoader.data = call(LazyLoader.loader_func);
        LazyLoader.loaded = true;
    }
    LazyLoader.data
}

fn lazy_reload() {
    LazyLoader.loaded = false;
    LazyLoader.data = ();
    lazy_get()
}

// ============================================================================
// 4. 事件驅動最佳實踐
// ============================================================================

// 4.1 事件匯流排模式
let EventBus = #{ listeners: #{} };

fn event_bus_on(event_type, handler, priority) {
    if !(event_type in EventBus.listeners) {
        EventBus.listeners[event_type] = [];
    }
    EventBus.listeners[event_type].push(#{ handler: handler, priority: priority });
    // 按優先級排序（降冪）
    EventBus.listeners[event_type].sort(|a, b| b.priority - a.priority);
}

fn event_bus_emit(event_type, data) {
    if event_type in EventBus.listeners {
        let handlers = EventBus.listeners[event_type];
        for handler_info in handlers {
            try {
                call(handler_info.handler, data);
            } catch(err) {
                log::error(`事件處理器錯誤 (${event_type}): ${err}`);
            }
        }
    }
}

fn event_bus_off(event_type, handler) {
    if event_type in EventBus.listeners {
        EventBus.listeners[event_type] = EventBus.listeners[event_type].filter(|h| h.handler != handler);
    }
}

// 4.2 反應式數據模式
let ReactiveValue = #{ value: (), subscribers: [] };

fn reactive_new(initial_value) {
    let obj = #{ value: initial_value, subscribers: [] };
    obj
}

fn reactive_get(obj) {
    obj.value
}

fn reactive_set(obj, new_value) {
    let old_value = obj.value;
    obj.value = new_value;
    for subscriber in obj.subscribers {
        try {
            call(subscriber, new_value, old_value);
        } catch(err) {
            log::error(`反應式值訂閱者錯誤: ${err}`);
        }
    }
}

fn reactive_subscribe(obj, callback) {
    obj.subscribers.push(callback);
    return || {
        obj.subscribers = obj.subscribers.filter(|cb| cb != callback);
    };
}

// ============================================================================
// 5. 狀態管理最佳實踐
// ============================================================================

// 5.1 有限狀態機模式
let StateMachine = #{ current_state: (), states: #{}, transitions: #{} };

fn sm_add_state(state_name, enter_func, exit_func, update_func) {
    StateMachine.states[state_name] = #{ enter: enter_func, exit: exit_func, update: update_func };
}

fn sm_add_transition(from_state, to_state, condition_func) {
    if !(from_state in StateMachine.transitions) {
        StateMachine.transitions[from_state] = [];
    }
    StateMachine.transitions[from_state].push(#{ to: to_state, condition: condition_func });
}

fn sm_transition_to(new_state) {
    if StateMachine.current_state != () {
        let current_state_info = StateMachine.states[StateMachine.current_state];
        if current_state_info.exit != () {
            call(current_state_info.exit);
        }
    }
    let old_state = StateMachine.current_state;
    StateMachine.current_state = new_state;
    let new_state_info = StateMachine.states[new_state];
    if new_state_info.enter != () {
        call(new_state_info.enter, old_state);
    }
    log::info(`狀態轉換: ${if old_state == () { "null" } else { old_state }} -> ${new_state}`);
}

fn sm_update() {
    if StateMachine.current_state == () {
        return ();
    }
    if StateMachine.current_state in StateMachine.transitions {
        let possible_transitions = StateMachine.transitions[StateMachine.current_state];
        for transition in possible_transitions {
            if call(transition.condition) {
                sm_transition_to(transition.to);
                break;
            }
        }
    }
    let current_state_info = StateMachine.states[StateMachine.current_state];
    if current_state_info.update != () {
        call(current_state_info.update);
    }
}

// 5.2 命令模式
let Command = #{ execute: || { throw "必須實現 execute 方法"; }, undo: || { throw "必須實現 undo 方法"; } };

let CommandManager = #{ history: [], max_history: 100 };

fn cmd_execute(command) {
    try {
        call(command.execute);
        CommandManager.history.push(command);
        if CommandManager.history.len() > CommandManager.max_history {
            CommandManager.history = CommandManager.history.extract(0, CommandManager.max_history);
        }
        return true;
    } catch(err) {
        log::error(`命令執行失敗: ${err}`);
        return false;
    }
}

fn cmd_undo() {
    if CommandManager.history.len() > 0 {
        let last_command = CommandManager.history.pop();
        try {
            call(last_command.undo);
            return true;
        } catch(err) {
            log::error(`命令撤銷失敗: ${err}`);
            CommandManager.history.push(last_command);
            return false;
        }
    }
    return false;
}

fn cmd_clear_history() {
    CommandManager.history = [];
}

// ============================================================================
// 6. 測試和調試最佳實踐
// ============================================================================

// 6.1 斷言工具
fn assert(condition, message) {
    if !condition {
        throw `斷言失敗: ${message}`;
    }
}

fn assert_equal(actual, expected, message) {
    if actual != expected {
        throw `斷言失敗 (${message}): 期望 ${expected}, 實際 ${actual}`;
    }
}

// 6.2 性能分析工具
let Profiler = #{ measurements: #{} };

fn profiler_start(name) {
    Profiler.measurements[name] = #{ start_time: time::now(), call_count: 0, total_time: 0 };
}

fn profiler_end(name) {
    if name in Profiler.measurements {
        let measurement = Profiler.measurements[name];
        let elapsed = time::now() - measurement.start_time;
        measurement.call_count += 1;
        measurement.total_time += elapsed;
        return elapsed;
    }
    return 0;
}

fn profiler_get_stats(name) {
    if name in Profiler.measurements {
        let m = Profiler.measurements[name];
        return #{ call_count: m.call_count, total_time: m.total_time, average_time: m.total_time / m.call_count };
    }
    return ();
}

fn profiler_print_stats() {
    log::info("=== 性能分析報告 ===");
    for name in Profiler.measurements.keys() {
        let stats = profiler_get_stats(name);
        log::info(`${name}: ${stats.call_count} 次調用, 總時間 ${stats.total_time}ms, 平均 ${stats.average_time}ms`);
    }
}

// 6.3 日誌記錄最佳實踐
let Logger = #{ log_levels: #{ DEBUG: 0, INFO: 1, WARN: 2, ERROR: 3, FATAL: 4 }, current_level: 1 };

fn logger_set_level(level) {
    Logger.current_level = level;
}

fn logger_debug(message) {
    if Logger.current_level <= Logger.log_levels.DEBUG {
        log::trace(`[DEBUG] ${message}`);
    }
}

fn logger_info(message) {
    if Logger.current_level <= Logger.log_levels.INFO {
        log::info(`[INFO] ${message}`);
    }
}

fn logger_warn(message) {
    if Logger.current_level <= Logger.log_levels.WARN {
        log::warn(`[WARN] ${message}`);
    }
}

fn logger_error(message) {
    if Logger.current_level <= Logger.log_levels.ERROR {
        log::error(`[ERROR] ${message}`);
    }
}

fn logger_fatal(message) {
    if Logger.current_level <= Logger.log_levels.FATAL {
        log::error(`[FATAL] ${message}`);
        event::emit("fatal_error", #{ message: message });
    }
}

// ============================================================================
// 7. 安全最佳實踐
// ============================================================================

// 7.1 輸入驗證
fn validate_input(input, rules) {
    let errors = [];
    for field in rules.keys() {
        let rule = rules[field];
        let value = input[field];
        if rule.required && (value == () || value == "") {
            errors.push(`${field} 是必填欄位`);
            continue;
        }
        if value != () {
            if rule.type == "string" && type_of(value) != "string" {
                errors.push(`${field} 必須是字串`);
            } else if rule.type == "number" && type_of(value) != "i64" && type_of(value) != "f64" {
                errors.push(`${field} 必須是數字`);
            } else if rule.type == "boolean" && type_of(value) != "bool" {
                errors.push(`${field} 必須是布林值`);
            }
            if "min_length" in rule && value.len() < rule.min_length {
                errors.push(`${field} 長度必須至少 ${rule.min_length} 個字元`);
            }
            if "max_length" in rule && value.len() > rule.max_length {
                errors.push(`${field} 長度不能超過 ${rule.max_length} 個字元`);
            }
            if "min" in rule && value < rule.min {
                errors.push(`${field} 必須大於等於 ${rule.min}`);
            }
            if "max" in rule && value > rule.max {
                errors.push(`${field} 必須小於等於 ${rule.max}`);
            }
            if "pattern" in rule {
                let regex = rule.pattern;
                if call(regex.test, value) == false {
                    errors.push(`${field} 格式不正確`);
                }
            }
        }
    }
    errors
}

// 7.2 權限檢查
fn check_permission(user, permission, resource) {
    if !("roles" in user) {
        return false;
    }
    let permission_matrix = #{ admin: ["*"], gm: ["player.*", "npc.*", "item.*", "quest.*"], player: ["player.self.*", "item.own.*", "quest.available.*"] };
    for role in user.roles {
        if role in permission_matrix {
            let permissions = permission_matrix[role];
            if permissions.contains("*") {
                return true;
            }
            for perm_pattern in permissions {
                if permission_matches(perm_pattern, permission) {
                    return true;
                }
            }
        }
    }
    false
}

fn permission_matches(pattern, permission) {
    let pattern_parts = pattern.split(".");
    let permission_parts = permission.split(".");
    if pattern_parts.len() != permission_parts.len() {
        return false;
    }
    for i in 0..pattern_parts.len() {
        if pattern_parts[i] != "*" && pattern_parts[i] != permission_parts[i] {
            return false;
        }
    }
    true
}

// 7.3 速率限制
let RateLimiter = #{ limits: #{} };

fn rate_limiter_check(key, limit, window_ms) {
    let now = time::now();
    if !(key in RateLimiter.limits) {
        RateLimiter.limits[key] = #{ count: 0, window_start: now };
    }
    let record = RateLimiter.limits[key];
    if now - record.window_start > window_ms {
        record.count = 0;
        record.window_start = now;
    }
    if record.count >= limit {
        return false;
    }
    record.count += 1;
    true
}

fn rate_limiter_reset(key) {
    call(RateLimiter.limits.remove, key);
}

// ============================================================================
// 8. 整合示例
// ============================================================================

// 8.1 完整的任務系統示例
let QuestSystem = #{ config: (), quest_cache: (), state_machine: (), event_bus: () };

fn qs_init() {
    QuestSystem.config = config_module;
    QuestSystem.state_machine = StateMachine;
    QuestSystem.event_bus = EventBus;

    call(QuestSystem.state_machine.add_state, "idle",
        || { logger_info("任務系統進入閒置狀態"); },
        || { logger_info("任務系統離開閒置狀態"); },
        || { qs_update_idle(); }
    );
    call(QuestSystem.state_machine.add_state, "active",
        || { logger_info("任務系統進入活動狀態"); },
        || { logger_info("任務系統離開活動狀態"); },
        || { qs_update_active(); }
    );
    call(QuestSystem.event_bus.on, "quest_started", |data| { logger_info(`任務開始: ${data.quest_id}`); qs_on_quest_started(data); }, 10);
    call(QuestSystem.event_bus.on, "quest_completed", |data| { logger_info(`任務完成: ${data.quest_id}`); qs_on_quest_completed(data); }, 10);
    time::set_interval(|| { call(cache_cleanup); }, 300000);
}

fn qs_update_idle() {
    logger_debug("任務系統閒置更新");
}

fn qs_update_active() {
    logger_debug("任務系統活動更新");
    profiler_start("quest_update");
    qs_process_active_quests();
    let elapsed = profiler_end("quest_update");
    if elapsed > 100 {
        logger_warn(`任務更新耗時過長: ${elapsed}ms`);
    }
}

fn qs_process_active_quests() {
    let active_quests = qs_get_active_quests();
    call(batch_operation, |batch| { for quest in batch { qs_update_quest_progress(quest); } }, active_quests, 50);
}

fn qs_update_quest_progress(quest) {
    let safe_update = with_error_handling(|| { qs_do_update_quest_progress(quest); }, ErrorType.GameLogicError, ());
    call(safe_update);
}

fn qs_do_update_quest_progress(quest) { /* 實際的任務更新邏輯 */ }
fn qs_on_quest_started(data) { /* 任務開始的處理邏輯 */ }
fn qs_on_quest_completed(data) { /* 任務完成的處理邏輯 */ }

fn qs_get_active_quests() {
    let cache_key = "active_quests";
    let cached = call(cache_get, cache_key);
    if cached != () {
        return cached;
    }
    let active_quests = qs_calculate_active_quests();
    call(cache_set, cache_key, active_quests);
    active_quests
}

fn qs_calculate_active_quests() { return []; }

// ============================================================================
// 9. 使用示例
// ============================================================================

// 9.1 初始化最佳實踐模組
fn init_best_practices() {
    logger_info("初始化最佳實踐模組...");
    let config = config_module;
    if config == () {
        logger_error("配置初始化失敗");
        return false;
    }
    logger_set_level(if config.game.log_level == "debug" { Logger.log_levels.DEBUG } else { Logger.log_levels.INFO });
    qs_init();
    call(QuestSystem.event_bus.on, "system_error", |error_data| {
        logger_error(`系統錯誤: ${error_data.message}`);
        if error_data.error_type == ErrorType.FatalError {
            call(QuestSystem.event_bus.emit, "emergency_shutdown", error_data);
        }
    });
    logger_info("最佳實踐模組初始化完成");
    true
}

// 9.2 示範使用各種模式
fn demonstrate_patterns() {
    logger_info("開始示範最佳實踐模式...");
    let safe_operation = with_error_handling(|| { let result = 10 / 0; return result; }, ErrorType.GameLogicError, 0);
    let result = call(safe_operation);
    logger_info(`錯誤處理示範結果: ${result}`);

    let retry_operation = with_retry(|| { let random = math::random(0, 10); if random < 3 { throw "隨機失敗"; } return "成功"; }, 3, 100);
    try {
        let retry_result = call(retry_operation);
        logger_info(`重試機制示範結果: ${retry_result}`);
    } catch(err) {
        logger_error(`重試機制示範失敗: ${err}`);
    }

    call(cache_set, "test_key", "test_value");
    let cached_value = call(cache_get, "test_key");
    logger_info(`快取示範結果: ${cached_value}`);

    let reactive_value = reactive_new("初始值");
    let unsubscribe = reactive_subscribe(reactive_value, |new_val, old_val| { logger_info(`反應式數據變化: ${old_val} -> ${new_val}`); });
    reactive_set(reactive_value, "新值");
    call(unsubscribe);

    profiler_start("demo_operation");
    time::sleep(50);
    let demo_time = profiler_end("demo_operation");
    logger_info(`性能分析示範: 操作耗時 ${demo_time}ms`);
    logger_info("最佳實踐模式示範完成");
}

// ============================================================================
// 10. 主函數
// ============================================================================

fn main() {
    logger_info("啟動最佳實踐指南腳本");
    if !init_best_practices() {
        logger_error("初始化失敗，腳本終止");
        return ();
    }
    demonstrate_patterns();
    call(sm_transition_to, "active");
    for i in 0..5 {
        sm_update();
        time::sleep(1000);
    }
    call(sm_transition_to, "idle");
    profiler_print_stats();
    logger_info("最佳實踐指南腳本執行完成");
}

// 執行主函數
main();
