//! 唯讀通行性／land 資料診斷。可用 `WORLD_MAP_RPX` 指定待測檔。
//! 執行：`cargo test --test probe_passability -- --nocapture`

use std::path::PathBuf;

use ardor_uo::core::asset_manager::AssetManager;

fn map_path() -> PathBuf {
    std::env::var("WORLD_MAP_RPX")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/world-map.rpx"))
}

fn load() -> Option<std::sync::Arc<AssetManager>> {
    let world = map_path();
    let pt = PathBuf::from("data/physics-traits.rpx");
    if !world.exists() || !pt.exists() {
        println!("資源檔不存在，跳過: {world:?}");
        return None;
    }
    Some(AssetManager::load_world_assets(&world, Some(&pt)).expect("載入資源"))
}

#[test]
fn probe_land_non_placeholder_ratio() {
    let Some(assets) = load() else { return };
    println!("檔案: {:?}", map_path());
    for map in [0u8, 1u8] {
        let (mut real, mut ph, mut none) = (0u32, 0u32, 0u32);
        let (mut zmin, mut zmax) = (i8::MAX, i8::MIN);
        for y in (0..4096).step_by(64) {
            for x in (0..7168).step_by(64) {
                match assets.query_tile(map, x, y) {
                    Some(c) => {
                        if c.land.is_placeholder() {
                            ph += 1;
                        } else {
                            real += 1;
                            zmin = zmin.min(c.land.z);
                            zmax = zmax.max(c.land.z);
                        }
                    }
                    None => none += 1,
                }
            }
        }
        let total = (real + ph).max(1);
        println!(
            "map={map} 真實land={real} ({:.1}%) placeholder={ph} ({:.1}%) none={none} z={}..{}",
            real as f64 * 100.0 / total as f64,
            ph as f64 * 100.0 / total as f64,
            if real > 0 { zmin } else { 0 },
            if real > 0 { zmax } else { 0 }
        );
    }
}

#[test]
fn probe_hotspots() {
    let Some(assets) = load() else { return };
    for (tag, x, y) in [
        ("[1] 岸邊/街心", 1496i32, 1628i32),
        ("[2a] 碼頭", 1500, 1750),
        ("[2b] 黑塊", 1413, 1714),
        ("[3] B城橋南", 1416, 1610),
    ] {
        match assets.query_tile(0, x, y) {
            Some(c) => {
                println!(
                    "{tag} ({x},{y}) land(id=0x{:X},z={},ph={}) 表面={:?} spawn_z={:?}",
                    c.land.terrain_id,
                    c.land.z,
                    c.land.is_placeholder(),
                    AssetManager::resolve_walkable_surfaces(&c),
                    assets.try_resolve_spawn_z(0, x as u16, y as u16, 0)
                );
                for z in [0i8, 10] {
                    let mut dirs = Vec::new();
                    for (dx, dy, name) in [(1, 0, "E"), (-1, 0, "W"), (0, 1, "S"), (0, -1, "N")] {
                        dirs.push(match assets.can_move_step(0, x, y, z, x + dx, y + dy) {
                            Some(m) => format!("{name}->z{}", m.new_z),
                            None => format!("{name}->BLOCK"),
                        });
                    }
                    println!("   z={z}: {}", dirs.join("  "));
                }
            }
            None => println!("{tag} ({x},{y}) None"),
        }
    }
}

#[test]
fn probe_land_order_smoothness() {
    let Some(assets) = load() else { return };
    // 若 chunk 拼接順序正確，相鄰格高度差應集中在小值；順序錯亂會出現大量巨大跳變。
    let mut diffs: Vec<i32> = Vec::new();
    let mut water_ids = std::collections::HashMap::new();
    for y in (0..4096).step_by(16) {
        for x in (0..7160).step_by(16) {
            let Some(a) = assets.query_tile(0, x, y) else { continue };
            let Some(b) = assets.query_tile(0, x + 8, y) else { continue };
            diffs.push((i32::from(a.land.z) - i32::from(b.land.z)).abs());
            *water_ids.entry(a.land.terrain_id).or_insert(0u32) += 1;
        }
    }
    diffs.sort_unstable();
    let n = diffs.len().max(1);
    let pct = |p: f64| diffs[((n as f64) * p) as usize % n];
    let big = diffs.iter().filter(|&&d| d > 20).count();
    println!(
        "相鄰格 |Δz|: n={} 中位={} p90={} p99={} >20 佔 {:.1}%",
        n, pct(0.5), pct(0.9), pct(0.99),
        big as f64 * 100.0 / n as f64
    );
    let mut top: Vec<(u16, u32)> = water_ids.into_iter().collect();
    top.sort_by_key(|&(_, c)| std::cmp::Reverse(c));
    println!("最常見 terrain_id: {:?}", &top[..top.len().min(8)]);
}

#[test]
fn probe_chunk_boundary_continuity() {
    let Some(assets) = load() else { return };
    // 線性 block 順序：block b -> tile (x,y) = ((b % 896)*8, (b / 896)*8)
    // chunk 邊界 = b % 4096 == 4095（UOP 每條目 4096 blocks）
    let (mut inner_sum, mut inner_n, mut edge_sum, mut edge_n) = (0i64, 0u32, 0i64, 0u32);
    for b in (0..458_751u32).step_by(3) {
        let row = b / 896;
        let col = b % 896;
        if col == 895 {
            continue;
        }
        let (x, y) = ((col * 8) as i32, (row * 8) as i32);
        let Some(a) = assets.query_tile(0, x, y) else { continue };
        let Some(c) = assets.query_tile(0, x + 8, y) else { continue };
        let d = (i32::from(a.land.z) - i32::from(c.land.z)).abs() as i64;
        if b % 4096 == 4095 {
            edge_sum += d;
            edge_n += 1;
        } else {
            inner_sum += d;
            inner_n += 1;
        }
    }
    println!(
        "chunk 內部平均|Δz|={:.2} (n={})  chunk 邊界平均|Δz|={:.2} (n={})",
        inner_sum as f64 / inner_n.max(1) as f64,
        inner_n,
        edge_sum as f64 / edge_n.max(1) as f64,
        edge_n
    );
}

#[test]
fn probe_named_landmarks() {
    let Some(assets) = load() else { return };
    for (tag, map, x, y) in [
        ("Britain城心", 0u8, 1496i32, 1628i32),
        ("碼頭外側(海面測試格)", 0, 1436, 1748),
        ("碼頭外側2", 0, 1437, 1753),
        ("Felucca碼頭石板", 0, 1485, 1745),
        ("Luna拱門", 4, 1007, 519),
        ("Heartwood", 4, 6984, 337),
        ("橋南", 0, 1416, 1610),
        ("黑塊", 0, 1413, 1714),
        ("Britain城心(map1)", 1, 1496, 1628),
        ("對照組乾燥陸地A", 0, 1470, 1600),
        ("對照組乾燥陸地B", 0, 1485, 1744),
        ("海面格(map1)", 1, 1436, 1748),
    ] {
        match assets.query_tile(map, x, y) {
            Some(c) => println!(
                "LM {tag} map={map} ({x},{y}) land(id=0x{:X},z={},flags=0x{:X}) 表面={:?} spawn={:?}",
                c.land.terrain_id,
                c.land.z,
                c.land.flags,
                AssetManager::resolve_walkable_surfaces(&c),
                assets.try_resolve_spawn_z(map, x as u16, y as u16, c.land.z)
            ),
            None => println!("LM {tag} map={map} ({x},{y}) None"),
        }
    }
}

#[test]
fn probe_map0_map1_mirror() {
    let Some(assets) = load() else { return };
    let (mut same_z, mut diff_small, mut diff_big, mut n) = (0u32, 0u32, 0u32, 0u32);
    for y in (0..4096).step_by(64) {
        for x in (0..7168).step_by(64) {
            let (Some(a), Some(b)) = (assets.query_tile(0, x, y), assets.query_tile(1, x, y)) else { continue };
            n += 1;
            let d = (i32::from(a.land.z) - i32::from(b.land.z)).abs();
            if d == 0 { same_z += 1 } else if d <= 5 { diff_small += 1 } else { diff_big += 1 }
        }
    }
    println!("MIRROR n={n} 同z={same_z} ({}%) 差1-5={diff_small} 差>5={diff_big} ({}%)",
        same_z * 100 / n.max(1), diff_big * 100 / n.max(1));
}

/// R1：逐條目邊界 Δz vs 同處「局部基線」的比值（控制地貌差異，只看接縫是否異常）
#[test]
fn probe_seam_local_baseline() {
    let Some(assets) = load() else { return };
    let blocks_per_row = 896i32;
    let block_z = |assets: &AssetManager, b: i32| -> Option<i32> {
        let (col, row) = (b % blocks_per_row, b / blocks_per_row);
        assets.query_tile(0, col * 8, row * 8).map(|c| i32::from(c.land.z))
    };
    let mut ratios: Vec<f64> = Vec::new();
    let mut raw: Vec<(i32, i32, i32)> = Vec::new(); // (boundary_block, seam_dz, local_mean)
    for k in 1..112i32 {
        let b = k * 4096 - 1;
        let (Some(z0), Some(z1)) = (block_z(&assets, b), block_z(&assets, b + 1)) else { continue };
        let seam = (z0 - z1).abs();
        let mut local = Vec::new();
        for d in [-2i32, -1, 1, 2] {
            if let (Some(a), Some(c)) = (block_z(&assets, b + d), block_z(&assets, b + d + 1)) {
                local.push((a - c).abs());
            }
        }
        if local.is_empty() { continue }
        let mean = local.iter().sum::<i32>() as f64 / local.len() as f64;
        ratios.push(seam as f64 / (mean + 1.0));
        raw.push((b, seam, mean.round() as i32));
    }
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = ratios.len();
    println!(
        "SEAM n={n} 比值中位={:.2} p90={:.2} 最大={:.2} | 接縫Δz>局部基線+5 的條目數={}",
        ratios[n / 2],
        ratios[(n * 9) / 10],
        ratios[n - 1],
        raw.iter().filter(|&&(_, s, m)| s > m + 5).count()
    );
    for (b, s, m) in raw.iter().filter(|&&(_, s, m)| s > m + 5).take(6) {
        println!("  邊界 block {b}: 接縫Δz={s} 局部均值={m}");
    }
}

#[test]
fn probe_heartwood_map1() {
    let Some(assets) = load() else { return };
    match assets.query_tile(1, 6984, 337) {
        Some(c) => println!(
            "HEARTWOOD map1 (6984,337) land(id=0x{:X},z={},ph={}) 表面={:?} spawn={:?}",
            c.land.terrain_id, c.land.z, c.land.is_placeholder(),
            AssetManager::resolve_walkable_surfaces(&c),
            assets.try_resolve_spawn_z(1, 6984, 337, 0)
        ),
        None => println!("HEARTWOOD map1 (6984,337) None"),
    }
}

/// 獨立於地貌的對齊證據：地表 z 與靜態鋪面 z 是否互相吻合。
/// statics 走 MUL 路徑（另一條轉檔管線），若 land 串流位移，兩者會系統性錯開。
#[test]
fn probe_land_vs_static_agreement() {
    let Some(assets) = load() else { return };
    let mut n = 0u32;
    let mut within2 = 0u32;
    let mut within5 = 0u32;
    let mut far = 0u32;
    for y in (0..4096).step_by(8) {
        for x in (0..7168).step_by(8) {
            let Some(c) = assets.query_tile(0, x, y) else { continue };
            if c.land.is_placeholder() {
                continue;
            }
            let lz = i32::from(c.land.z);
            for s in &c.statics {
                let is_surface = (s.flags & 0x200) != 0 || (s.flags & 0x400) != 0;
                let blocked = (s.flags & (0x40 | 0x10 | 0x1000_0000 | 0x0002_0000)) != 0;
                if !is_surface || blocked {
                    continue;
                }
                let top = i32::from(s.z) + i32::from(s.height);
                let d = (top - lz).abs();
                n += 1;
                if d <= 2 { within2 += 1 } else if d <= 5 { within5 += 1 } else { far += 1 }
            }
        }
    }
    println!(
        "AGREE 靜態鋪面 n={n} 與地表z差<=2: {:.1}%  <=5: {:.1}%  >5: {:.1}%",
        within2 as f64 * 100.0 / n.max(1) as f64,
        within5 as f64 * 100.0 / n.max(1) as f64,
        far as f64 * 100.0 / n.max(1) as f64
    );
}

/// Britain 市區同層鋪面專用：只取 height==0 的 SURFACE 靜態（真正的路面磚），
/// 且限制在城區範圍，排除家具／階梯／二樓樓板造成的假性落差。
#[test]
fn probe_britain_pavement_agreement() {
    let Some(assets) = load() else { return };
    let (mut n, mut w2, mut w5, mut far) = (0u32, 0u32, 0u32, 0u32);
    for y in 1590..1720 {
        for x in 1400..1560 {
            let Some(c) = assets.query_tile(0, x, y) else { continue };
            if c.land.is_placeholder() {
                continue;
            }
            let lz = i32::from(c.land.z);
            for s in &c.statics {
                let is_surface = (s.flags & 0x200) != 0 && (s.flags & 0x400) == 0;
                let blocked = (s.flags & (0x40 | 0x10 | 0x1000_0000 | 0x0002_0000)) != 0;
                if !is_surface || blocked || s.height != 0 {
                    continue;
                }
                let d = (i32::from(s.z) - lz).abs();
                n += 1;
                if d <= 2 { w2 += 1 } else if d <= 5 { w5 += 1 } else { far += 1 }
            }
        }
    }
    println!("BRITAIN_PAVE n={n} 差<=2: {:.1}%  <=5: {:.1}%  >5: {:.1}%",
        w2 as f64 * 100.0 / n.max(1) as f64,
        w5 as f64 * 100.0 / n.max(1) as f64,
        far as f64 * 100.0 / n.max(1) as f64);
    let mut hist: std::collections::HashMap<i32, u32> = std::collections::HashMap::new();
    for y in 1590..1720 {
        for x in 1400..1560 {
            let Some(c) = assets.query_tile(0, x, y) else { continue };
            if c.land.is_placeholder() { continue }
            let lz = i32::from(c.land.z);
            for s in &c.statics {
                let is_surface = (s.flags & 0x200) != 0 && (s.flags & 0x400) == 0;
                let blocked = (s.flags & (0x40 | 0x10 | 0x1000_0000 | 0x0002_0000)) != 0;
                if !is_surface || blocked || s.height != 0 { continue }
                *hist.entry(i32::from(s.z) - lz).or_insert(0) += 1;
            }
        }
    }
    let mut v: Vec<(i32, u32)> = hist.into_iter().collect();
    v.sort_by_key(|&(_, c)| std::cmp::Reverse(c));
    println!("BRITAIN_PAVE 差值直方圖(static.z - land.z) 前10: {:?}", &v[..v.len().min(10)]);
}
