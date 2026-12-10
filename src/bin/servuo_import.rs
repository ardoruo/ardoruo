//! ServUO 社群世界裝飾／刷怪／參考資料全量轉入工具 CLI。
//!
//! 支援重複指定 `--source` 同時讀取多個 ServUO 目錄（如 `Data` 與 `Spawns`）：
//! ```bash
//! cargo run --bin servuo_import -- \
//!   --source /Users/lai/Project/ServUO/Data \
//!   --source /Users/lai/Project/ServUO/Spawns \
//!   --dry-run
//! ```

use std::fs;
use std::path::PathBuf;

use ardor_uo::core::ecs::systems::spawner::SpawnerDensityConfig;
use ardor_uo::core::map::MapFacet;
use ardor_uo::core::servuo_converter::{
    DEFAULT_SERVUO_SOURCE_DIR, ServUoConvertOptions, convert_servuo_sources,
    normalize_world_spawner_density, rename_world_spawner_ids,
};

fn print_usage() {
    eprintln!("ServUO 世界裝飾／刷怪／參考資料全量轉入工具（對齊 ArdorUO 分層規範）");
    eprintln!();
    eprintln!("用法：");
    eprintln!("  cargo run --bin servuo_import -- [選項]");
    eprintln!();
    eprintln!("選項：");
    eprintln!(
        "  --source <路徑>         ServUO 原始資料目錄或檔案，可重複指定多次（預設：{}）",
        DEFAULT_SERVUO_SOURCE_DIR
    );
    eprintln!(
        "  --moongates-out <路徑>  公共月門樣板輸出檔（預設：data/world/public_moongates.cfg）"
    );
    eprintln!("  --world-out <目錄>      各大陸分類設定輸出根目錄（預設：data/world）");
    eprintln!("  --reference-out <目錄>  全域參考資料輸出根目錄（預設：data/reference）");
    eprintln!("  --default-map <0..=5>   當來源檔無法推斷大陸時的預設地圖編號");
    eprintln!("  --dry-run               僅解析、校驗並印出統計摘要，不寫入檔案（預設）");
    eprintln!("  --write                 實際寫入／合併至目標檔案");
    eprintln!("  --overwrite             停用合併模式，以本次轉換結果覆寫異動之目標檔");
    eprintln!("  --rename-spawners       對既有 --world-out 目錄批次重命名 servuo_* 刷怪點識別碼");
    eprintln!("  --mapping-out <路徑>    搭配 --rename-spawners 輸出新舊名稱對照表（TSV）");
    eprintln!(
        "  --normalize-density     對既有 --world-out 目錄套用單點上限收斂與野外治療師稀疏過濾"
    );
    eprintln!("  -h, --help              顯示本說明");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut sources: Vec<PathBuf> = Vec::new();
    let mut options = ServUoConvertOptions::default();
    let mut rename_spawners = false;
    let mut normalize_density = false;
    let mut mapping_out: Option<PathBuf> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return;
            }
            "--source" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("錯誤：--source 缺少路徑參數");
                    std::process::exit(1);
                };
                sources.push(PathBuf::from(val));
            }
            "--moongates-out" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("錯誤：--moongates-out 缺少路徑參數");
                    std::process::exit(1);
                };
                options.moongates_cfg_path = PathBuf::from(val);
            }
            "--world-out" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("錯誤：--world-out 缺少目錄參數");
                    std::process::exit(1);
                };
                options.world_facets_root = PathBuf::from(val);
            }
            "--reference-out" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("錯誤：--reference-out 缺少目錄參數");
                    std::process::exit(1);
                };
                options.reference_root = PathBuf::from(val);
            }
            "--default-map" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("錯誤：--default-map 缺少地圖編號（0..=5）");
                    std::process::exit(1);
                };
                let parsed = val
                    .parse::<u8>()
                    .ok()
                    .and_then(|id| MapFacet::from_index(id).ok());
                let Some(facet) = parsed else {
                    eprintln!("錯誤：無效的地圖編號 '{val}'，允許範圍為 0..=5");
                    std::process::exit(1);
                };
                options.default_facet = Some(facet);
            }
            "--dry-run" => {
                options.dry_run = true;
            }
            "--write" => {
                options.dry_run = false;
            }
            "--overwrite" => {
                options.merge_existing = false;
            }
            "--rename-spawners" => {
                rename_spawners = true;
            }
            "--normalize-density" => {
                normalize_density = true;
            }
            "--mapping-out" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("錯誤：--mapping-out 缺少路徑參數");
                    std::process::exit(1);
                };
                mapping_out = Some(PathBuf::from(val));
            }
            unknown => {
                eprintln!("錯誤：未知參數 '{unknown}'\n");
                print_usage();
                std::process::exit(1);
            }
        }
        i += 1;
    }

    if normalize_density {
        let density_cfg = SpawnerDensityConfig::default();
        match normalize_world_spawner_density(
            &options.world_facets_root,
            &density_cfg,
            options.dry_run,
        ) {
            Ok(report) => {
                println!("{}", report.format_summary(options.dry_run));
            }
            Err(err) => {
                eprintln!("❌ 刷怪點密度正規化失敗：{err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if rename_spawners {
        match rename_world_spawner_ids(&options.world_facets_root, options.dry_run) {
            Ok(report) => {
                println!("{}", report.format_summary(options.dry_run));
                if let Some(out_path) = mapping_out {
                    if let Some(parent) = out_path.parent()
                        && !parent.as_os_str().is_empty()
                        && let Err(err) = fs::create_dir_all(parent)
                    {
                        eprintln!("❌ 建立對照表目錄失敗 ({}): {err}", parent.display());
                        std::process::exit(1);
                    }
                    if let Err(err) = fs::write(&out_path, report.render_mapping_tsv()) {
                        eprintln!("❌ 寫入新舊名稱對照表失敗 ({}): {err}", out_path.display());
                        std::process::exit(1);
                    }
                    println!("已輸出新舊名稱對照表：{}", out_path.display());
                }
            }
            Err(err) => {
                eprintln!("❌ 刷怪點批次更名失敗：{err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if sources.is_empty() {
        sources.push(PathBuf::from(DEFAULT_SERVUO_SOURCE_DIR));
    }

    match convert_servuo_sources(&sources, &options) {
        Ok(report) => {
            println!("{}", report.format_summary(options.dry_run));
        }
        Err(err) => {
            eprintln!("❌ ServUO 資料轉換失敗：{err}");
            std::process::exit(1);
        }
    }
}
