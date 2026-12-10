// scripts/world/bootstrap.rhai
// 世界啟動腳本入口 on_world_start()（[W-26]）
//
// 職責：
//   1. 天氣初始化
//   2. 確認世界啟動狀態（各大陸區域與非 Felucca 城鎮安全區已由 data/world/*/regions.toml 載入）
//
// 所有失敗情境僅透過 print! 記錄並安全略過，絕不 Panic。
// 若腳本引擎或受控宿主句柄未就緒，核心 `run_world_bootstrap`（core/main.rs）
// 會安全略過本入口，不影響伺服器啟動。

const WEATHER_CLEAR = "晴朗";

// 初始化世界天氣；缺參或空值時保持現狀並記錄警告。
fn init_weather() {
    let current = World::get_weather();
    if current == "" {
        World::set_weather(WEATHER_CLEAR);
        print("[bootstrap] 世界天氣已初始化為「晴朗」。");
    } else {
        print(`[bootstrap] 世界天氣已設定：${current}。`);
    }
    true
}

// 世界區域已由引擎載入 data/world/*/regions.toml 至 RegionRegistryResource，
// 此處僅記錄啟動完成，不再覆寫或限定為 Britain / New Haven 樣板兩城。
fn verify_world_regions_notice() {
    print("[bootstrap] 世界各大陸區域與非 Felucca 城鎮安全區設定已就緒。");
    true
}

// 世界啟動入口：由 core/main.rs `run_world_bootstrap` 在 ScriptWatcher
// 預編譯與 WorldManager 啟動完成後呼叫。
fn on_world_start() {
    // 1) 天氣初始化
    init_weather();

    // 2) 世界區域啟動通知
    verify_world_regions_notice();

    // 3) 廣播啟動訊息
    World::broadcast_message("世界全大陸區域與安全區初始化完成。");

    true
}
