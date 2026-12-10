//! ServUO 延伸資料檔解析與輸出渲染（傳送點、區域、地標、採集點、商店招牌與全域參考表）。
//!
//! 搭配 [`crate::core::servuo_converter`] 使用，零外部新增依賴、非測試碼禁止 Panic。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::core::map::{MapFacet, MapRegistry};

/// `Data/signs.cfg` 解析後的單筆招牌
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSignLine {
    pub facets: Vec<MapFacet>,
    pub item_id: u16,
    pub x: i32,
    pub y: i32,
    pub z: i8,
    pub label: String,
}

/// `Data/teleporters.csv` 解析後的單筆傳送點
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTeleporterRow {
    pub src_facet: MapFacet,
    pub src_x: i32,
    pub src_y: i32,
    pub src_z: i8,
    pub dst_facet: MapFacet,
    pub dst_x: i32,
    pub dst_y: i32,
    pub dst_z: i8,
    pub bidirectional: bool,
}

/// `Data/Regions.xml` 單筆區域
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRegion {
    pub name: String,
    pub region_type: String,
    pub priority: i32,
    pub guards_disabled: bool,
    pub rects: Vec<(i32, i32, i32, i32)>,
    pub go: Option<(i32, i32, i8)>,
    pub music: Option<String>,
}

/// `Data/Locations/*.xml` 單筆地標
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLocation {
    pub category: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub z: i8,
}

/// 解析 ServUO `Data/signs.cfg`：`<map_code> <item_id> <x> <y> <z> <label>`
pub fn parse_servuo_signs_cfg(
    content: &str,
    registry: &MapRegistry,
) -> (Vec<ParsedSignLine>, Vec<(usize, String)>) {
    let mut out = Vec::new();
    let mut issues = Vec::new();

    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let mut parts = line.splitn(6, char::is_whitespace);
        let (Some(map_s), Some(id_s), Some(x_s), Some(y_s), Some(z_s), Some(label_s)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            issues.push((line_no, format!("signs.cfg 欄位不足：{line}")));
            continue;
        };

        let facets = match map_s.trim() {
            "0" => vec![MapFacet::Felucca, MapFacet::Trammel],
            "1" => vec![MapFacet::Felucca],
            "2" => vec![MapFacet::Trammel],
            "3" => vec![MapFacet::Ilshenar],
            "4" => vec![MapFacet::Malas],
            "5" => vec![MapFacet::Tokuno],
            "6" => vec![MapFacet::TerMur],
            other => {
                issues.push((line_no, format!("signs.cfg 未知 map_code={other}")));
                continue;
            }
        };
        let Ok(item_id) = id_s.trim().parse::<u16>() else {
            issues.push((line_no, format!("signs.cfg 無效 item_id={id_s}")));
            continue;
        };
        let (Ok(x), Ok(y), Ok(z_raw)) = (
            x_s.trim().parse::<i32>(),
            y_s.trim().parse::<i32>(),
            z_s.trim().parse::<i32>(),
        ) else {
            issues.push((line_no, format!("signs.cfg 座標無效：{line}")));
            continue;
        };
        let Ok(z) = i8::try_from(z_raw) else {
            issues.push((line_no, format!("signs.cfg Z 高度超出範圍：z={z_raw}")));
            continue;
        };
        let valid_facets: Vec<MapFacet> = facets
            .into_iter()
            .filter(|f| registry.validate_coord_by_index(f.as_u8(), x, y).is_ok())
            .collect();
        if valid_facets.is_empty() {
            issues.push((line_no, format!("signs.cfg 座標 ({x}, {y}) 越界，已略過")));
            continue;
        }
        let label = label_s.trim().to_string();
        out.push(ParsedSignLine {
            facets: valid_facets,
            item_id,
            x,
            y,
            z,
            label,
        });
    }

    (out, issues)
}

/// 解析 ServUO `Data/teleporters.csv`
pub fn parse_servuo_teleporters_csv(
    content: &str,
    registry: &MapRegistry,
) -> (Vec<ParsedTeleporterRow>, Vec<(usize, String)>) {
    let mut out = Vec::new();
    let mut issues = Vec::new();

    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 9 {
            issues.push((line_no, format!("teleporters.csv 欄位不足：{line}")));
            continue;
        }
        let (Ok(sx), Ok(sy), Ok(sz_raw), Ok(dx), Ok(dy), Ok(dz_raw)) = (
            cols[0].parse::<i32>(),
            cols[1].parse::<i32>(),
            cols[2].parse::<i32>(),
            cols[4].parse::<i32>(),
            cols[5].parse::<i32>(),
            cols[6].parse::<i32>(),
        ) else {
            issues.push((line_no, format!("teleporters.csv 座標解析失敗：{line}")));
            continue;
        };
        let (Some(src_facet), Some(dst_facet)) =
            (parse_single_facet(cols[3]), parse_single_facet(cols[7]))
        else {
            issues.push((
                line_no,
                format!("teleporters.csv 未知地圖名稱：{} -> {}", cols[3], cols[7]),
            ));
            continue;
        };
        let (Ok(src_z), Ok(dst_z)) = (i8::try_from(sz_raw), i8::try_from(dz_raw)) else {
            issues.push((
                line_no,
                format!("teleporters.csv Z 高度超出範圍：{sz_raw} -> {dz_raw}"),
            ));
            continue;
        };
        if registry
            .validate_coord_by_index(src_facet.as_u8(), sx, sy)
            .is_err()
            || registry
                .validate_coord_by_index(dst_facet.as_u8(), dx, dy)
                .is_err()
        {
            issues.push((
                line_no,
                format!(
                    "teleporters.csv 座標越界：{}({sx},{sy}) -> {}({dx},{dy})",
                    src_facet.name(),
                    dst_facet.name()
                ),
            ));
            continue;
        }
        let bidirectional = cols[8].eq_ignore_ascii_case("true");
        out.push(ParsedTeleporterRow {
            src_facet,
            src_x: sx,
            src_y: sy,
            src_z,
            dst_facet,
            dst_x: dx,
            dst_y: dy,
            dst_z,
            bidirectional,
        });
    }

    (out, issues)
}

/// 渲染單一大陸 `data/world/<facet>/teleporters.toml`（直接對齊 `teleporter_triggers.rs`）
#[must_use]
pub fn render_facet_teleporters_toml(facet: MapFacet, rows: &[ParsedTeleporterRow]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 傳送觸發器（轉換自 ServUO Data/teleporters.csv）\n\n",
        facet.name(),
        facet.as_u8()
    ));

    let base_id = 100_000u32 + u32::from(facet.as_u8()) * 10_000;
    let mut next_id = base_id;

    for (idx, row) in rows.iter().enumerate() {
        let name = format!(
            "servuo_{}_tp_{}_{}_to_{}_{}",
            facet.dir_name(),
            row.src_x,
            row.src_y,
            row.dst_x,
            row.dst_y
        );
        if row.bidirectional {
            let fwd = next_id;
            let rev = next_id + 1;
            next_id += 2;
            out.push_str("[[bidirectional]]\n");
            out.push_str(&format!("forward_id = {fwd}\n"));
            out.push_str(&format!("reverse_id = {rev}\n"));
            out.push_str(&format!("name = \"{name}_{idx}\"\n"));
            out.push_str("kind = \"teleporter_pad\"\n");
            out.push_str("cooldown_ms = 1000\n");
            out.push_str(&format!(
                "a = {{ map = {}, min_x = {}, max_x = {}, min_y = {}, max_y = {} }}\n",
                row.src_facet.as_u8(),
                row.src_x,
                row.src_x,
                row.src_y,
                row.src_y
            ));
            out.push_str(&format!(
                "dest_a_to_b = {{ map = {}, x = {}, y = {}, z = {} }}\n",
                row.dst_facet.as_u8(),
                row.dst_x,
                row.dst_y,
                row.dst_z
            ));
            out.push_str(&format!(
                "b = {{ map = {}, min_x = {}, max_x = {}, min_y = {}, max_y = {} }}\n",
                row.dst_facet.as_u8(),
                row.dst_x,
                row.dst_x,
                row.dst_y,
                row.dst_y
            ));
            out.push_str(&format!(
                "dest_b_to_a = {{ map = {}, x = {}, y = {}, z = {} }}\n\n",
                row.src_facet.as_u8(),
                row.src_x,
                row.src_y,
                row.src_z
            ));
        } else {
            let id = next_id;
            next_id += 1;
            out.push_str("[[teleporters]]\n");
            out.push_str(&format!("id = {id}\n"));
            out.push_str(&format!("name = \"{name}_{idx}\"\n"));
            out.push_str("kind = \"teleporter_pad\"\n");
            out.push_str("cooldown_ms = 1000\n");
            out.push_str(&format!(
                "source = {{ map = {}, min_x = {}, max_x = {}, min_y = {}, max_y = {} }}\n",
                row.src_facet.as_u8(),
                row.src_x,
                row.src_x,
                row.src_y,
                row.src_y
            ));
            out.push_str(&format!(
                "dest = {{ map = {}, x = {}, y = {}, z = {} }}\n\n",
                row.dst_facet.as_u8(),
                row.dst_x,
                row.dst_y,
                row.dst_z
            ));
        }
    }
    out
}

/// 解析 ServUO `Data/Regions.xml`
pub fn parse_servuo_regions_xml(content: &str) -> BTreeMap<u8, Vec<ParsedRegion>> {
    let mut by_map: BTreeMap<u8, Vec<ParsedRegion>> = BTreeMap::new();
    let mut current_facet: Option<MapFacet> = None;
    let mut stack: Vec<ParsedRegion> = Vec::new();

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("<!--") || line.starts_with("<?") {
            continue;
        }
        if line.starts_with("<Facet ") {
            current_facet = extract_attr(line, "name").and_then(|n| parse_single_facet(&n));
            continue;
        }
        if line.starts_with("</Facet>") {
            current_facet = None;
            continue;
        }
        let Some(facet) = current_facet else {
            continue;
        };

        if line.starts_with("<region ") {
            let name = extract_attr(line, "name").unwrap_or_default();
            let region_type = extract_attr(line, "type").unwrap_or_else(|| "Region".to_string());
            let priority = extract_attr(line, "priority")
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(50);
            let region = ParsedRegion {
                name,
                region_type,
                priority,
                guards_disabled: false,
                rects: Vec::new(),
                go: None,
                music: None,
            };
            if line.ends_with("/>") {
                if !region.name.is_empty() {
                    by_map.entry(facet.as_u8()).or_default().push(region);
                }
            } else {
                stack.push(region);
            }
            continue;
        }
        if line.starts_with("</region>") {
            if let Some(done) = stack.pop()
                && !done.name.is_empty()
            {
                by_map.entry(facet.as_u8()).or_default().push(done);
            }
            continue;
        }

        if let Some(active) = stack.last_mut() {
            if line.starts_with("<rect ") {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    extract_attr(line, "x").and_then(|s| s.parse::<i32>().ok()),
                    extract_attr(line, "y").and_then(|s| s.parse::<i32>().ok()),
                    extract_attr(line, "width").and_then(|s| s.parse::<i32>().ok()),
                    extract_attr(line, "height").and_then(|s| s.parse::<i32>().ok()),
                ) {
                    active.rects.push((x, y, w, h));
                }
            } else if line.starts_with("<go ") {
                if let (Some(x), Some(y), Some(z)) = (
                    extract_attr(line, "x").and_then(|s| s.parse::<i32>().ok()),
                    extract_attr(line, "y").and_then(|s| s.parse::<i32>().ok()),
                    extract_attr(line, "z")
                        .and_then(|s| s.parse::<i32>().ok())
                        .and_then(|v| i8::try_from(v).ok()),
                ) {
                    active.go = Some((x, y, z));
                }
            } else if line.starts_with("<music ") {
                active.music = extract_attr(line, "name");
            } else if line.starts_with("<guards ")
                && extract_attr(line, "disabled")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            {
                active.guards_disabled = true;
            }
        }
    }

    by_map
}

/// 渲染單一大陸 `data/world/<facet>/regions.toml`
#[must_use]
pub fn render_facet_regions_toml(facet: MapFacet, regions: &[ParsedRegion]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 區域定義（轉換自 ServUO Data/Regions.xml）\n\n",
        facet.name(),
        facet.as_u8()
    ));
    out.push_str(&format!("enabled = true\nmap_id = {}\n", facet.as_u8()));
    if regions.is_empty() {
        out.push_str("regions = []\n");
        return out;
    }
    for r in regions {
        out.push_str("\n[[regions]]\n");
        out.push_str(&format!("name = \"{}\"\n", escape_toml(&r.name)));
        out.push_str(&format!(
            "region_type = \"{}\"\n",
            escape_toml(&r.region_type)
        ));
        out.push_str(&format!("priority = {}\n", r.priority));
        if r.guards_disabled {
            out.push_str("guards_disabled = true\n");
        }
        if let Some((gx, gy, gz)) = r.go {
            out.push_str(&format!("go_x = {gx}\ngo_y = {gy}\ngo_z = {gz}\n"));
        }
        if let Some(music) = &r.music {
            out.push_str(&format!("music = \"{}\"\n", escape_toml(music)));
        }
        if !r.rects.is_empty() {
            out.push_str("rects = [\n");
            for (x, y, w, h) in &r.rects {
                out.push_str(&format!(
                    "  {{ x = {x}, y = {y}, width = {w}, height = {h} }},\n"
                ));
            }
            out.push_str("]\n");
        }
    }
    out
}

/// 解析 ServUO `Data/Locations/<facet>.xml`
pub fn parse_servuo_locations_xml(
    content: &str,
    facet: MapFacet,
    registry: &MapRegistry,
) -> (Vec<ParsedLocation>, usize) {
    let mut out = Vec::new();
    let mut skipped = 0usize;
    let mut path_stack: Vec<String> = Vec::new();

    for raw in content.lines() {
        let line = raw.trim();
        if line.starts_with("<parent ") {
            if let Some(name) = extract_attr(line, "name") {
                path_stack.push(name);
            }
        } else if line.starts_with("</parent>") {
            path_stack.pop();
        } else if line.starts_with("<child ") {
            let Some(name) = extract_attr(line, "name") else {
                skipped += 1;
                continue;
            };
            let (Some(x), Some(y), Some(z)) = (
                extract_attr(line, "x").and_then(|s| s.trim().parse::<i32>().ok()),
                extract_attr(line, "y").and_then(|s| s.trim().parse::<i32>().ok()),
                extract_attr(line, "z")
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .and_then(|v| i8::try_from(v).ok()),
            ) else {
                skipped += 1;
                continue;
            };
            if registry
                .validate_coord_by_index(facet.as_u8(), x, y)
                .is_err()
            {
                skipped += 1;
                continue;
            }
            let category = path_stack.join(" / ");
            out.push(ParsedLocation {
                category,
                name,
                x,
                y,
                z,
            });
        }
    }
    (out, skipped)
}

/// 渲染單一大陸 `data/world/<facet>/locations.toml`
#[must_use]
pub fn render_facet_locations_toml(facet: MapFacet, locations: &[ParsedLocation]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 地標傳送點目錄（轉換自 ServUO Data/Locations/）\n\n",
        facet.name(),
        facet.as_u8()
    ));
    out.push_str(&format!("enabled = true\nmap_id = {}\n", facet.as_u8()));
    if locations.is_empty() {
        out.push_str("locations = []\n");
        return out;
    }
    for loc in locations {
        out.push_str("\n[[locations]]\n");
        out.push_str(&format!("category = \"{}\"\n", escape_toml(&loc.category)));
        out.push_str(&format!("name = \"{}\"\n", escape_toml(&loc.name)));
        out.push_str(&format!("x = {}\ny = {}\nz = {}\n", loc.x, loc.y, loc.z));
    }
    out
}

/// 解析 ServUO `Data/HarvestLocs/{MinerLocs,LumberLocs}_<Facet>.cfg`
pub fn parse_servuo_harvest_cfg(
    content: &str,
    facet: MapFacet,
    registry: &MapRegistry,
) -> (Vec<(u16, u16)>, usize) {
    let mut coords = Vec::new();
    let mut seen: HashSet<(u16, u16)> = HashSet::new();
    let mut skipped = 0usize;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(xs), Some(ys)) = (parts.next(), parts.next()) else {
            skipped += 1;
            continue;
        };
        let (Ok(x), Ok(y)) = (xs.parse::<u16>(), ys.parse::<u16>()) else {
            skipped += 1;
            continue;
        };
        if registry
            .validate_coord_by_index(facet.as_u8(), i32::from(x), i32::from(y))
            .is_err()
        {
            skipped += 1;
            continue;
        }
        if seen.insert((x, y)) {
            coords.push((x, y));
        }
    }
    (coords, skipped)
}

/// 渲染單一大陸 `data/world/<facet>/harvest_locs.toml`
#[must_use]
pub fn render_facet_harvest_toml(
    facet: MapFacet,
    mining: &[(u16, u16)],
    lumber: &[(u16, u16)],
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 採礦與伐木資源點座標（轉換自 ServUO Data/HarvestLocs/）\n\n",
        facet.name(),
        facet.as_u8()
    ));
    out.push_str(&format!("enabled = true\nmap_id = {}\n\n", facet.as_u8()));
    out.push_str("mining = [\n");
    for (x, y) in mining {
        out.push_str(&format!("  {{ x = {x}, y = {y} }},\n"));
    }
    out.push_str("]\n\nlumber = [\n");
    for (x, y) in lumber {
        out.push_str(&format!("  {{ x = {x}, y = {y} }},\n"));
    }
    out.push_str("]\n");
    out
}

/// 渲染單一大陸 `data/world/<facet>/statics.cfg`
#[must_use]
pub fn render_facet_statics_cfg(facet: MapFacet, statics: &[(u16, i32, i32, i8)]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# {} (Map {}) — 靜態世界裝飾物件（轉換自 ServUO Data/Decoration/ 與 Mondain's Legacy/）\n",
        facet.name(),
        facet.as_u8()
    ));
    out.push_str("# 說明：僅允許 Static 條目且與公共月門樣板完全隔離。\n\n");
    out.push_str(&format!("Map {}\n", facet.as_u8()));
    for &(item_id, x, y, z) in statics {
        out.push_str(&format!("Static 0x{item_id:04X} ({x}, {y}, {z})\n"));
    }
    out
}

/// 解析 `Data/mobiles.cfg`，回傳 `(動物名稱集合, NPC 名稱集合, 怪物名稱集合, 完整目錄條目)`
pub fn parse_servuo_mobiles_catalog(
    content: &str,
) -> (
    HashSet<String>,
    HashSet<String>,
    HashSet<String>,
    Vec<(String, Vec<String>)>,
) {
    let mut animals = HashSet::new();
    let mut npcs = HashSet::new();
    let mut monsters = HashSet::new();
    let mut categories = Vec::new();
    let mut section_stack: Vec<(usize, String)> = Vec::new();

    for raw in content.lines() {
        let trimmed_end = raw.trim_end();
        let trimmed = trimmed_end.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = trimmed_end.len() - trimmed.len();
        let Some(open) = trimmed.find('(') else {
            continue;
        };
        let Some(close) = trimmed.rfind(')') else {
            continue;
        };
        if close <= open {
            continue;
        }
        let cat_name = trimmed[..open].trim_start_matches('+').trim().to_string();
        while section_stack.last().is_some_and(|(ind, _)| *ind >= indent) {
            section_stack.pop();
        }
        section_stack.push((indent, cat_name.clone()));

        let path_label = section_stack
            .iter()
            .map(|(_, n)| n.as_str())
            .collect::<Vec<_>>()
            .join(" / ");
        let lower_path = path_label.to_ascii_lowercase();

        let members: Vec<String> = trimmed[open + 1..close]
            .split(';')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with("Base"))
            .collect();

        for m in &members {
            let key = m.to_ascii_lowercase();
            if lower_path.contains("animal") {
                animals.insert(key);
            } else if lower_path.contains("vendor")
                || lower_path.contains("healer")
                || lower_path.contains("guard")
                || lower_path.contains("escort")
                || lower_path.contains("guildmaster")
            {
                npcs.insert(key);
            } else {
                monsters.insert(key);
            }
        }
        if !members.is_empty() {
            categories.push((path_label, members));
        }
    }

    (animals, npcs, monsters, categories)
}

/// 解析 `Data/SpawnDefinitions.xml` 群組定義（`group_name_lower -> Vec<type_name>`）
pub fn parse_servuo_spawn_groups_xml(content: &str) -> BTreeMap<String, Vec<String>> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;

    for raw in content.lines() {
        let line = raw.trim();
        if line.starts_with("<spawnGroup ") {
            current = extract_attr(line, "name");
        } else if line.starts_with("</spawnGroup>") {
            current = None;
        } else if line.starts_with("<object ")
            && let (Some(group), Some(obj_type)) = (&current, extract_attr(line, "type"))
        {
            groups
                .entry(group.to_ascii_lowercase())
                .or_default()
                .push(obj_type);
        }
    }
    groups
}

/// 轉換全域參考表檔案並回傳 `(輸出檔名, TOML 內容, 轉換筆數)`
pub fn convert_reference_treasure_cfg(content: &str, registry: &MapRegistry) -> (String, usize) {
    let mut coords = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        if let (Some(xs), Some(ys)) = (parts.next(), parts.next())
            && let (Ok(x), Ok(y)) = (xs.parse::<i32>(), ys.parse::<i32>())
            && registry.validate_coord_by_index(0, x, y).is_ok()
        {
            coords.push((x, y));
        }
    }
    let mut out = String::from("# 藏寶圖座標池（轉換自 ServUO Data/treasure.cfg）\n\ncoords = [\n");
    for (x, y) in &coords {
        out.push_str(&format!("  {{ x = {x}, y = {y} }},\n"));
    }
    out.push_str("]\n");
    (out, coords.len())
}

pub fn convert_reference_body_table_cfg(content: &str) -> (String, usize) {
    let mut entries = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        if let (Some(id_s), Some(kind_s)) = (parts.next(), parts.next())
            && let Ok(body_id) = id_s.parse::<u16>()
        {
            entries.push((body_id, kind_s.to_string()));
        }
    }
    let mut out = String::from("# BodyID 類型對照表（轉換自 ServUO Data/bodyTable.cfg）\n\n");
    for (id, kind) in &entries {
        out.push_str(&format!(
            "[[bodies]]\nbody_id = {id}\nbody_type = \"{}\"\n\n",
            escape_toml(kind)
        ));
    }
    (out, entries.len())
}

pub fn convert_reference_containers_cfg(content: &str) -> (String, usize) {
    let mut count = 0usize;
    let mut out = String::from("# 容器介面與掉落音效表（轉換自 ServUO Data/containers.cfg）\n\n");
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
        if cols.len() < 3 {
            continue;
        }
        let rect: Vec<&str> = cols[1].split_whitespace().collect();
        if rect.len() < 4 {
            continue;
        }
        let item_ids: Vec<&str> = cols
            .get(3)
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        out.push_str("[[containers]]\n");
        out.push_str(&format!("gump_id = \"{}\"\n", escape_toml(cols[0])));
        out.push_str(&format!("bounds = [{}]\n", rect.join(", ")));
        out.push_str(&format!("drop_sound = \"{}\"\n", escape_toml(cols[2])));
        if !item_ids.is_empty() {
            let quoted: Vec<String> = item_ids
                .iter()
                .map(|s| format!("\"{}\"", escape_toml(s)))
                .collect();
            out.push_str(&format!("item_ids = [{}]\n", quoted.join(", ")));
        }
        out.push('\n');
        count += 1;
    }
    (out, count)
}

pub fn convert_reference_names_xml(content: &str) -> (String, usize) {
    let mut out = String::from("# NPC 隨機命名池（轉換自 ServUO Data/names.xml）\n\n");
    let mut cursor = 0usize;
    let mut total_lists = 0usize;

    while let Some(start_rel) = content[cursor..].find("<namelist ") {
        let tag_start = cursor + start_rel;
        let Some(tag_end_rel) = content[tag_start..].find('>') else {
            break;
        };
        let open_tag = &content[tag_start..tag_start + tag_end_rel + 1];
        let body_start = tag_start + tag_end_rel + 1;
        let Some(close_rel) = content[body_start..].find("</namelist>") else {
            break;
        };
        let body = &content[body_start..body_start + close_rel];
        cursor = body_start + close_rel + "</namelist>".len();

        let list_type =
            extract_attr(open_tag, "type").unwrap_or_else(|| format!("list_{total_lists}"));
        let names: Vec<String> = body
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if names.is_empty() {
            continue;
        }
        out.push_str("[[name_lists]]\n");
        out.push_str(&format!("category = \"{}\"\n", escape_toml(&list_type)));
        let quoted: Vec<String> = names
            .iter()
            .map(|n| format!("\"{}\"", escape_toml(n)))
            .collect();
        out.push_str(&format!("names = [{}]\n\n", quoted.join(", ")));
        total_lists += 1;
    }
    (out, total_lists)
}

pub fn convert_reference_guide_definitions(content: &str) -> (String, usize) {
    let mut out =
        String::from("# 城鎮導覽商店定義（轉換自 ServUO Data/Guide/Definitions.cfg）\n\n");
    let mut count = 0usize;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
        if cols.len() < 3 {
            continue;
        }
        if let (Ok(shop_id), Ok(cliloc)) = (cols[0].parse::<u32>(), cols[1].parse::<u32>()) {
            out.push_str(&format!(
                "[[shops]]\nshop_id = {shop_id}\ncliloc = {cliloc}\nname = \"{}\"\n\n",
                escape_toml(cols[2])
            ));
            count += 1;
        }
    }
    (out, count)
}

pub fn convert_reference_tree_catalog(
    title: &str,
    categories: &[(String, Vec<String>)],
) -> (String, usize) {
    let mut out = format!("# {title}\n\n");
    let mut count = 0usize;
    for (path, members) in categories {
        out.push_str("[[categories]]\n");
        out.push_str(&format!("path = \"{}\"\n", escape_toml(path)));
        let quoted: Vec<String> = members
            .iter()
            .map(|m| format!("\"{}\"", escape_toml(m)))
            .collect();
        out.push_str(&format!("members = [{}]\n\n", quoted.join(", ")));
        count += members.len();
    }
    (out, count)
}

pub fn convert_reference_bulk_orders(files: &[(String, String, String)]) -> (String, usize) {
    let mut out = String::from("# 工匠大型／小型訂單定義（轉換自 ServUO Data/Bulk Orders/）\n\n");
    let mut count = 0usize;
    for (profession, group_name, content) in files {
        let mut items = Vec::new();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((item_type, item_id)) = line.split_once(',') {
                items.push((item_type.trim().to_string(), item_id.trim().to_string()));
            }
        }
        if items.is_empty() {
            continue;
        }
        out.push_str("[[groups]]\n");
        out.push_str(&format!("profession = \"{}\"\n", escape_toml(profession)));
        out.push_str(&format!("group = \"{}\"\n", escape_toml(group_name)));
        out.push_str("entries = [\n");
        for (ty, id) in &items {
            out.push_str(&format!(
                "  {{ item_type = \"{}\", item_id = \"{}\" }},\n",
                escape_toml(ty),
                escape_toml(id)
            ));
        }
        out.push_str("]\n\n");
        count += items.len();
    }
    (out, count)
}

pub fn convert_reference_house_components(files: &[(String, String)]) -> (String, usize) {
    let mut out = String::from("# 自建屋元件定義表（轉換自 ServUO Data/Components/）\n\n");
    let mut count = 0usize;
    for (component_kind, content) in files {
        let mut rows = 0usize;
        let mut header: Vec<String> = Vec::new();
        let mut sample_lines: Vec<String> = Vec::new();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("int\t") || line.starts_with("string\t") {
                continue;
            }
            if header.is_empty() {
                header = line.split('\t').map(|s| s.trim().to_string()).collect();
                continue;
            }
            sample_lines.push(line.to_string());
            rows += 1;
        }
        out.push_str("[[tables]]\n");
        out.push_str(&format!("kind = \"{}\"\n", escape_toml(component_kind)));
        let hq: Vec<String> = header
            .iter()
            .map(|h| format!("\"{}\"", escape_toml(h)))
            .collect();
        out.push_str(&format!("columns = [{}]\n", hq.join(", ")));
        out.push_str("rows = [\n");
        for row in &sample_lines {
            out.push_str(&format!("  \"{}\",\n", escape_toml(row)));
        }
        out.push_str("]\n\n");
        count += rows;
    }
    (out, count)
}

pub fn convert_reference_spawn_groups(groups: &BTreeMap<String, Vec<String>>) -> (String, usize) {
    let mut out = String::from("# 刷怪群組定義（轉換自 ServUO Data/SpawnDefinitions.xml）\n\n");
    let mut count = 0usize;
    for (name, members) in groups {
        out.push_str("[[groups]]\n");
        out.push_str(&format!("name = \"{}\"\n", escape_toml(name)));
        let mq: Vec<String> = members
            .iter()
            .map(|m| format!("\"{}\"", escape_toml(m)))
            .collect();
        out.push_str(&format!("members = [{}]\n\n", mq.join(", ")));
        count += members.len();
    }
    (out, count)
}

/// 依路徑判斷 HarvestLocs 檔案所屬 `(MapFacet, is_mining)`
#[must_use]
pub fn classify_harvest_filename(path: &Path) -> Option<(MapFacet, bool)> {
    let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
    let is_mining = if stem.starts_with("minerlocs_") {
        true
    } else if stem.starts_with("lumberlocs_") {
        false
    } else {
        return None;
    };
    let facet_part = stem.split_once('_')?.1;
    let facet = parse_single_facet(facet_part)?;
    Some((facet, is_mining))
}

#[must_use]
pub fn parse_single_facet(token: &str) -> Option<MapFacet> {
    match token.trim().trim_matches('"').to_ascii_lowercase().as_str() {
        "0" | "felucca" => Some(MapFacet::Felucca),
        "1" | "trammel" => Some(MapFacet::Trammel),
        "2" | "ilshenar" => Some(MapFacet::Ilshenar),
        "3" | "malas" => Some(MapFacet::Malas),
        "4" | "tokuno" | "tokuno islands" | "tokunoislands" => Some(MapFacet::Tokuno),
        "5" | "termur" | "ter mur" | "ter_mur" => Some(MapFacet::TerMur),
        _ => None,
    }
}

fn extract_attr(line: &str, attr_name: &str) -> Option<String> {
    let needle = format!("{attr_name}=\"");
    let start = line.find(&needle)? + needle.len();
    let end = line[start..].find('"')? + start;
    Some(line[start..end].to_string())
}

fn escape_toml(input: &str) -> String {
    input.replace('\\', "\\\\").replace('"', "\\\"")
}
