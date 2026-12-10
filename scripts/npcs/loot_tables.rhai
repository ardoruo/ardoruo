// scripts/npcs/loot_tables.rhai
// [W-22] 分級戰利品生成腳本。與 Rust 端 `item_network::roll_monster_loot` 保持語義同步。
// 供 Rhai 腳本層呼叫；怪物死亡流程於 Rust 端直接調用 `roll_monster_loot`，
// 本腳本同樣可供腳本驅動的掉落場景使用。異常或缺參一律回傳預設少量金幣，
// 絕不 panic。

/// 分級戰利品生成：回傳 `[[item_id, amount], ...]`。
/// `corpse_id` 為屍體實體序號（此版本僅用於日誌/未來擴展，不影響掉落表）；
/// `monster_type` 為怪物類型關鍵字（例如 "orc"、"skeleton"、"dragon"、"beast"）。
fn roll_monster_loot(corpse_id, monster_type) {
    // 缺參或非字串：安全回傳少量金幣，不 panic。
    if !is_string(monster_type) {
        return [[0x0EED, 3]];
    }
    let t = to_lower(monster_type);
    if contains(t, "orc") {
        return [[0x0EED, 12], [0x0F52, 1]];
    }
    if contains(t, "skeleton") {
        return [[0x0EED, 6], [0x0F61, 2]];
    }
    if contains(t, "dragon") {
        return [[0x0EED, 80], [0x101C, 1]];
    }
    if contains(t, "beast") || contains(t, "animal") {
        return [[0x0EED, 4], [0x1083, 2]];
    }
    if contains(t, "generic") || size_of(t) == 0 {
        return [[0x0EED, 2]];
    }
    // 未知類型：回傳少量金幣，不 panic。
    return [[0x0EED, 3]];
}
