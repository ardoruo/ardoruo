// 創角初始物資腳本掛鉤（服別覆寫 / 動態發放特殊新手道具）
//
// 由核心在資料驅動物資發放完畢後呼叫；若腳本引擎或此函式未載入，
// 核心會安全略過並記錄 debug!/warn!，不影響創角流程。
//
// 參數：
//   player_id     - 玩家序列號（u32）
//   profession_id - 職業 ID（u8，對應 data/starter_kits.toml 的 profession）
//   race_id       - 種族 ID（u8）
//
// 回傳：
//   true  - 表示腳本已額外客製發放，核心無需再處理
//   false - 表示僅完成標準物資發放

fn on_character_starter_kit(player_id, profession_id, race_id) {
    // 預設不覆寫；服別可在此依 profession_id / race_id 發放特殊新手道具。
    print(`[starter_kits] player=${player_id} profession=${profession_id} race=${race_id}`);
    false
}