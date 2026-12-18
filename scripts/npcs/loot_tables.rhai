// scripts/npcs/loot_tables.rhai
// [W-22] ServUO LootPack 對齊戰利品表鏡像（對應 Rust 端 `item_network::LOOT_PACK_*` 與 `roll_creature_loot`）。
// Rhai 層無 RNG，僅回傳代表固定清單，非與 Rust 端隨機抽樣之分布等價（實際隨機掉落以 Rust `roll_loot_pack` 為準）。
// 異常或缺參一律安全回傳 MEAGER 代表少量金幣，絕不 panic；本檔供腳本層查詢／鏡像，請勿刪除。

/// 依怪物類型回傳代表戰利品清單 `[[item_id, amount], ...]`（與 Rust `LootPack` 模型對齊）。
/// `corpse_id` 為屍體實體序號（僅供擴展，不影響掉落表）；
/// `monster_type` 為怪物類型關鍵字（例如 "dragon"、"lich"、"ogre"、"orc"、"skeleton"、"spider"、"beast"）。
fn roll_monster_loot(corpse_id, monster_type) {
    // 缺參或非字串：安全回傳 MEAGER 代表金幣，不 panic。
    if !is_string(monster_type) {
        return [[0x0EED, 44]]; // MEAGER: 金幣 44..=80 (4d10+40)
    }
    let t = to_lower(monster_type);
    if contains(t, "dragon") || contains(t, "drake") || contains(t, "boss") {
        // ULTRA_RICH: 金幣 606..=1200 (6d100+600)；重裝(0x101C)/長劍(0x0F61)/生肉/獸皮/治療藥水/捲軸
        return [[0x0EED, 606], [0x101C, 1], [0x09F1, 2], [0x0F0C, 1]];
    }
    if contains(t, "lich") {
        // RICH: 金幣 403..=700 (3d100+400)；魔法捲軸(0x1F2D)/黑珍珠(0x0F7A)/骨頭(0x0F7E)
        return [[0x0EED, 403], [0x1F2D, 1], [0x0F7A, 2], [0x0F7E, 1]];
    }
    if contains(t, "ogre") || contains(t, "ettin") || contains(t, "troll") || contains(t, "orc") {
        // AVERAGE: 金幣 108..=180 (8d10+100)；木棒(0x13B4)/匕首(0x0F52)/治療藥水(0x0F0C)
        return [[0x0EED, 108], [0x13B4, 1], [0x0F52, 1], [0x0F0C, 1]];
    }
    if contains(t, "skeleton") || contains(t, "zombie") {
        // MEAGER: 金幣 44..=80 (4d10+40)；必含長劍(0x0F61)與骨頭(0x0F7E)池
        return [[0x0EED, 44], [0x0F61, 1], [0x0F7E, 1]];
    }
    if contains(t, "spider") {
        // MEAGER: 金幣 44..=80 (4d10+40)；含蜘蛛絲(0x0F8D)池
        return [[0x0EED, 44], [0x0F8D, 2]];
    }
    if contains(t, "beast") || contains(t, "animal") || contains(t, "rat") || contains(t, "deer") || contains(t, "sheep") || contains(t, "bird") || contains(t, "wolf") || contains(t, "bear") || contains(t, "alligator") {
        // ANIMAL_POOR: 無金幣；Rhai 無 RNG，僅為代表固定清單（生肉 0x09F1 + 獸皮 0x1079），非分布等價（Rust 端僅生肉保底，其餘依機率隨機）
        return [[0x09F1, 1], [0x1079, 1]];
    }
    if contains(t, "generic") || size_of(t) == 0 {
        // MEAGER: 金幣 44..=80 (4d10+40)
        return [[0x0EED, 44]];
    }
    // 未知／人形類型：對齊 MEAGER（金幣 44..=80）
    return [[0x0EED, 44]];
}
