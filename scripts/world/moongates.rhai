// 公共月門（Moongate）資料表與二級選單組裝腳本
//
// 職責：
//   1. 定義六大面（Felucca / Trammel / Ilshenar / Malas / Tokuno Islands / Ter Mur）
//      的中英雙文名稱與全部 32 座公共月門座標 `(x, y, z)`。
//   2. 提供 `public_moongate_facets()` 供核心載入與熱重載月門目錄。
//   3. 提供 `build_moongate_menu(current_map_id, view_map_id)` 組裝一級／二級選單
//      Gump 版面（`layout`）、文字行（`text_lines`）與按鈕動作表（`actions`）。
//
// 選單互動規格：
//   - 一級選單（`view_map_id == current_map_id`）：
//     標題顯示當前所在大陸（中英雙文），下方列出當前大陸所有月門，
//     接著列出除當前大陸以外的所有其餘大陸名稱（中英雙文）作為二級選單按鈕。
//   - 二級選單（`view_map_id != current_map_id`）：
//     標題顯示目標大陸（中英雙文），下方列出該大陸所有公共月門，
//     並提供「返回」按鈕回到當前所在大陸的一級選單。
//
// 按鈕 ID 編碼（嚴禁使用 0，0 為 UO 客戶端右鍵關閉保留值，且 15-byte 0xB1 封包會被解碼器略過）：
//   - `1000 + map_id * 100 + index`：傳送至指定大陸的第 `index` 座月門
//   - `2000 + map_id`：開啟指定大陸的二級月門選單
//   - `3000`：返回當前所在大陸的一級選單
//   - `3001`：取消並關閉選單（非零 ID 確保客戶端回傳完整 0xB1 封包以同步伺服器狀態）

fn button_teleport_base() { 1000 }
fn button_facet_base() { 2000 }
fn button_back() { 3000 }
fn button_cancel() { 3001 }

fn moongate_dest(name, map_id, x, y, z) {
    #{
        name: name,
        map_id: map_id,
        x: x,
        y: y,
        z: z,
    }
}

fn facet_entry(map_id, name, gates) {
    #{
        map_id: map_id,
        name: name,
        gates: gates,
    }
}

// 1. 費盧卡 Felucca（Map 0）
fn felucca_gates() {
    [
        moongate_dest("月光城 Moonglow", 0, 4467, 1283, 5),
        moongate_dest("不列顛城 Britain", 0, 1336, 1997, 5),
        moongate_dest("傑洛姆 Jhelom", 0, 1499, 3771, 5),
        moongate_dest("紫杉城 Yew", 0, 771, 752, 5),
        moongate_dest("米諾克 Minoc", 0, 2701, 692, 5),
        moongate_dest("特林西克 Trinsic", 0, 1828, 2948, -20),
        moongate_dest("斯卡拉布雷 Skara Brae", 0, 643, 2067, 5),
        moongate_dest("馬金西亞 Magincia", 0, 3563, 2139, 34),
        moongate_dest("海盜灣 Buccaneer's Den", 0, 2711, 2234, 0),
    ]
}

// 2. 崔美爾 Trammel（Map 1）
fn trammel_gates() {
    [
        moongate_dest("月光城 Moonglow", 1, 4467, 1283, 5),
        moongate_dest("不列顛城 Britain", 1, 1336, 1997, 5),
        moongate_dest("傑洛姆 Jhelom", 1, 1499, 3771, 5),
        moongate_dest("紫杉城 Yew", 1, 771, 752, 5),
        moongate_dest("米諾克 Minoc", 1, 2701, 692, 5),
        moongate_dest("特林西克 Trinsic", 1, 1828, 2948, -20),
        moongate_dest("斯卡拉布雷 Skara Brae", 1, 643, 2067, 5),
        moongate_dest("新避風港 New Haven", 1, 3450, 2677, 25),
    ]
}

// 3. 伊爾謝納 Ilshenar（Map 2）
fn ilshenar_gates() {
    [
        moongate_dest("慈悲神殿 Compassion", 2, 1215, 467, -13),
        moongate_dest("誠實神殿 Honesty", 2, 722, 1366, -60),
        moongate_dest("榮譽神殿 Honor", 2, 744, 724, -28),
        moongate_dest("謙卑神殿 Humility", 2, 281, 1016, 0),
        moongate_dest("正義神殿 Justice", 2, 987, 1011, -32),
        moongate_dest("犧牲神殿 Sacrifice", 2, 1174, 1286, -30),
        moongate_dest("靈性神殿 Spirituality", 2, 1532, 1340, -3),
        moongate_dest("勇氣神殿 Valor", 2, 528, 216, -45),
        moongate_dest("混沌神殿 Chaos", 2, 1721, 218, 96),
    ]
}

// 4. 瑪拉斯 Malas（Map 3）
fn malas_gates() {
    [
        moongate_dest("露娜城 Luna", 3, 1015, 527, -65),
        moongate_dest("昂布拉城 Umbra", 3, 1997, 1386, -85),
    ]
}

// 5. 德野 Tokuno Islands（Map 4）
fn tokuno_gates() {
    [
        moongate_dest("禪都 Zento", 4, 802, 1204, 25),
        moongate_dest("勇島 Isamu-Jima", 4, 1169, 998, 41),
        moongate_dest("誠島 Makoto-Jima", 4, 270, 628, 15),
    ]
}

// 6. 泰穆爾 Ter Mur（Map 5）
fn ter_mur_gates() {
    [
        moongate_dest("皇家城外門 Royal City", 5, 850, 3525, -38),
    ]
}

// 六大面完整公共月門目錄（依 Map 0..=5 順序排列）
fn public_moongate_facets() {
    [
        facet_entry(0, "費盧卡 Felucca", felucca_gates()),
        facet_entry(1, "崔美爾 Trammel", trammel_gates()),
        facet_entry(2, "伊爾謝納 Ilshenar", ilshenar_gates()),
        facet_entry(3, "瑪拉斯 Malas", malas_gates()),
        facet_entry(4, "德野 Tokuno Islands", tokuno_gates()),
        facet_entry(5, "泰穆爾 Ter Mur", ter_mur_gates()),
    ]
}

// 依 map_id 尋找對應大陸條目；找不到時回傳空值 `()`
fn find_facet(facets, target_map_id) {
    for f in facets {
        if f.map_id == target_map_id {
            return f;
        }
    }
    ()
}

fn gump_button_text(bx, by, g1, g2, btn_id, tx, ty, hue, text_idx) {
    let b = "{ button " + bx + " " + by + " " + g1 + " " + g2 + " 1 0 " + btn_id + " }";
    let t = "{ text " + tx + " " + ty + " " + hue + " " + text_idx + " }";
    b + t
}

fn build_gate_rows(gates, map_id, first_row_y, row_step, base_text_idx) {
    let layout = "";
    let texts = [];
    let actions = [];
    for i in 0..gates.len() {
        let dest = gates[i];
        let button_id = button_teleport_base() + map_id * 100 + i;
        let text_idx = base_text_idx + texts.len();
        texts.push(dest.name + " (" + dest.x + ", " + dest.y + ")");

        let row_y = first_row_y + i * row_step;
        layout += gump_button_text(28, row_y, 4005, 4007, button_id, 64, row_y, 0, text_idx);

        actions.push(#{
            button_id: button_id,
            kind: "teleport",
            name: dest.name,
            map_id: dest.map_id,
            x: dest.x,
            y: dest.y,
            z: dest.z,
        });
    }
    #{ layout: layout, texts: texts, actions: actions }
}

fn build_secondary_controls(bottom_y, base_text_idx) {
    let texts = [];
    let actions = [];
    let back_idx = base_text_idx;
    texts.push("返回");
    let layout = gump_button_text(28, bottom_y, 4014, 4016, button_back(), 64, bottom_y, 0, back_idx);
    actions.push(#{
        button_id: button_back(),
        kind: "back",
    });

    let cancel_idx = base_text_idx + 1;
    texts.push("取消");
    layout += gump_button_text(200, bottom_y, 4017, 4019, button_cancel(), 236, bottom_y, 0, cancel_idx);
    actions.push(#{
        button_id: button_cancel(),
        kind: "cancel",
    });
    #{ layout: layout, texts: texts, actions: actions }
}

fn build_primary_controls(other_facets, first_row_y, row_step, bottom_y, base_text_idx) {
    let texts = [];
    let actions = [];
    let section_idx = base_text_idx;
    texts.push("其他大陸 Other Facets");
    let layout = "{ text 370 42 1152 " + section_idx + " }";

    for j in 0..other_facets.len() {
        let other = other_facets[j];
        let button_id = button_facet_base() + other.map_id;
        let text_idx = base_text_idx + texts.len();
        texts.push(other.name);

        let row_y = first_row_y + j * row_step;
        layout += gump_button_text(370, row_y, 4005, 4007, button_id, 406, row_y, 0, text_idx);

        actions.push(#{
            button_id: button_id,
            kind: "open_facet",
            target_map_id: other.map_id,
        });
    }

    let cancel_idx = base_text_idx + texts.len();
    texts.push("取消");
    layout += gump_button_text(28, bottom_y, 4017, 4019, button_cancel(), 64, bottom_y, 0, cancel_idx);
    actions.push(#{
        button_id: button_cancel(),
        kind: "cancel",
    });
    #{ layout: layout, texts: texts, actions: actions }
}

// 組裝公共月門 Gump 選單（支援一級當前大陸與二級其他大陸頁面）
//
// 回傳格式：
//   #{
//       layout: String,
//       text_lines: [String, ...],
//       actions: [#{ button_id: i64, kind: "teleport"|"open_facet"|"back", ... }, ...]
//   }
fn build_moongate_menu(current_map_id, view_map_id) {
    let facets = public_moongate_facets();
    let active_facet = find_facet(facets, view_map_id);
    if active_facet == () {
        active_facet = find_facet(facets, current_map_id);
    }
    if active_facet == () && facets.len() > 0 {
        active_facet = facets[0];
    }
    if active_facet == () {
        return #{ layout: "", text_lines: [], actions: [] };
    }

    let is_secondary = active_facet.map_id != current_map_id;
    let text_lines = [];
    let actions = [];

    text_lines.push("公共月門 - " + active_facet.name);
    if is_secondary {
        text_lines.push("選擇 " + active_facet.name + " 傳送目的地：");
    } else {
        text_lines.push("請選擇傳送目的地或切換其他大陸：");
    }

    let gates = active_facet.gates;
    let other_facets = [];
    if !is_secondary {
        for f in facets {
            if f.map_id != active_facet.map_id {
                other_facets.push(f);
            }
        }
    }

    let left_rows = gates.len();
    let right_rows = if is_secondary { 1 } else { other_facets.len() };
    let max_rows = if left_rows > right_rows { left_rows } else { right_rows };
    if max_rows < 1 {
        max_rows = 1;
    }

    let first_row_y = 76;
    let row_step = 26;
    let bottom_y = first_row_y + max_rows * row_step + 16;
    let panel_width = if is_secondary { 440 } else { 640 };
    let panel_height = bottom_y + 44;

    let layout = "{ page 0 }{ resizepic 0 0 9200 " + panel_width + " " + panel_height + " }";
    layout += "{ text 28 18 1152 0 }{ text 28 42 0 1 }";
    let gate_part = build_gate_rows(gates, active_facet.map_id, first_row_y, row_step, text_lines.len());
    layout += gate_part.layout;
    for t in gate_part.texts { text_lines.push(t); }
    for a in gate_part.actions { actions.push(a); }

    let ctrl_part = if is_secondary {
        build_secondary_controls(bottom_y, text_lines.len())
    } else {
        build_primary_controls(other_facets, first_row_y, row_step, bottom_y, text_lines.len())
    };
    layout += ctrl_part.layout;
    for t in ctrl_part.texts { text_lines.push(t); }
    for a in ctrl_part.actions { actions.push(a); }

    #{
        layout: layout,
        text_lines: text_lines,
        actions: actions,
    }
}
