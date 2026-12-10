//! Phase P3 [W-68] 世界內容回歸驗收測試套件
//! 整合驗證：
//! 1. 58 項標準技能（0..=57）索引與雙向名稱查找
//! 2. 7 大法術／職業書位元遮罩與施法派發（`SpellEngine` + `PendingInteractions`）
//! 3. 全量 `scripts/**/*.rhai` AST 編譯
//! 4. `data/` 靜態資源載入與 `rpx.rs` / `link_table.rs` 零改動驗證

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use ardor_uo::core::asset_manager::AssetManager;
use ardor_uo::core::ecs::components::{Item, Player, Transform};
use ardor_uo::core::ecs::events::SkillUsedEvent;
use ardor_uo::core::ecs::systems::combat::CombatStats;
use ardor_uo::core::ecs::systems::inventory::Container;
use ardor_uo::core::ecs::systems::skill::{
    ALL_SKILL_IDS, Skill, SkillId, SkillSet, UO_STANDARD_SKILL_COUNT, uo_skill_name,
};
use ardor_uo::core::ecs::systems::spell_engine::{
    SpellDefinition, SpellEngine, SpellRegistry, SpellbookTypeRef,
};
use ardor_uo::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use ardor_uo::core::entity_mapping::EntityMappingManager;
use ardor_uo::core::item_network::{ItemLocation, PlayerEquipment};
use ardor_uo::core::network_bridge::{SessionId, SessionLink, create_network_bridge};
use ardor_uo::core::script_host_bridge::PendingInteractions;
use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use glam::Vec3;

fn collect_rhai_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_rhai_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("rhai") {
            out.push(path);
        }
    }
    Ok(())
}

fn build_spell_test_world() -> World {
    let (_sender, bridge) = create_network_bridge(16, 16);
    let mut world = World::new();
    world.insert_resource(bridge);
    world.init_resource::<EntityMappingManager>();
    world.init_resource::<SpellEngine>();
    world.init_resource::<Messages<SkillUsedEvent>>();
    world.init_resource::<PendingInteractions>();
    world
}

fn spawn_omni_caster(world: &mut World, serial: u32) -> Entity {
    let entity = world
        .spawn((
            CombatStats {
                mana: 500,
                max_mana: 500,
                hit_points: 200,
                max_hit_points: 200,
                ..Default::default()
            },
            Player {
                tithing_points: 1000,
                ..Default::default()
            },
            SessionLink {
                session_id: SessionId(serial as u64),
                player_serial: serial,
                persistent_entity_id: serial as u64,
            },
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            SkillSet::new(),
        ))
        .id();

    let magic_skills = [
        SkillId::Magery,
        SkillId::Necromancy,
        SkillId::Chivalry,
        SkillId::Bushido,
        SkillId::Ninjitsu,
        SkillId::Spellweaving,
        SkillId::Mysticism,
    ];
    if let Some(mut skill_set) = world.get_mut::<SkillSet>(entity) {
        for skill_id in magic_skills {
            let mut skill = Skill::new(skill_id, skill_id.name());
            skill.value = 120.0;
            skill_set.add_skill(skill);
        }
    }

    let backpack = world.spawn(Container::default()).id();
    world.entity_mut(entity).insert(PlayerEquipment {
        backpack_entity: Some(backpack),
        ..Default::default()
    });

    // 放入常用施法材料，確保登記表中需要材料的法術可順利開始詠唱
    let reagent_ids: [u16; 14] = [
        0x0F7A, 0x0F7B, 0x0F7D, 0x0F7E, 0x0F84, 0x0F85, 0x0F86, 0x0F88, 0x0F8C, 0x0F8D, 0x0F8F,
        0x0F90, 0x0F91, 0x0F8A,
    ];
    for reagent_id in reagent_ids {
        let item_ent = world
            .spawn((
                Item {
                    item_id: reagent_id,
                    amount: 20,
                    ..Default::default()
                },
                ItemLocation::Backpack { owner: entity },
            ))
            .id();
        if let Some(mut container) = world.get_mut::<Container>(backpack) {
            container.items.push(item_ent);
        }
    }

    entity
}

#[test]
fn test_all_58_skills_index_and_name_roundtrip() {
    assert_eq!(UO_STANDARD_SKILL_COUNT, 58, "標準技能總數必須為 58");
    assert_eq!(ALL_SKILL_IDS.len(), 58, "ALL_SKILL_IDS 長度必須為 58");

    let mut seen_ids = HashSet::new();
    let mut seen_names = HashSet::new();

    for idx in 0..UO_STANDARD_SKILL_COUNT {
        let raw_id = idx as u16;
        let expected_skill = ALL_SKILL_IDS[idx];
        let converted = SkillId::from(raw_id);

        assert_eq!(
            converted, expected_skill,
            "索引 {} 的 SkillId::from 轉換結果不符",
            raw_id
        );
        assert_eq!(
            expected_skill.as_u16(),
            raw_id,
            "SkillId::{:?} 的 as_u16() 應為 {}",
            expected_skill,
            raw_id
        );

        let name = expected_skill.name();
        assert!(!name.is_empty(), "技能 {} 名稱不應為空", raw_id);
        assert_ne!(name, "Unknown", "技能 {} 不應為 Unknown", raw_id);
        assert_eq!(
            name,
            uo_skill_name(raw_id),
            "技能 {} 的 name() 與 uo_skill_name() 不一致",
            raw_id
        );
        assert_eq!(
            SkillId::from_name(name),
            Some(expected_skill),
            "SkillId::from_name({:?}) 無法反查回 {:?}",
            name,
            expected_skill
        );

        assert!(seen_ids.insert(raw_id), "技能索引 {} 重複", raw_id);
        assert!(seen_names.insert(name), "技能名稱 {} 重複", name);
    }
}

#[test]
fn test_seven_spellbooks_bitmask_and_spell_dispatch() {
    let book_specs = [
        (SpellbookType::Magery, 0x0F61u16, 1u16),
        (SpellbookType::Necromancy, 0x2253, 101),
        (SpellbookType::Chivalry, 0x2252, 201),
        (SpellbookType::Bushido, 0x238C, 401),
        (SpellbookType::Ninjitsu, 0x23A0, 501),
        (SpellbookType::Spellweaving, 0x2F8D, 601),
        (SpellbookType::Mysticism, 0x2F8E, 678),
    ];

    for (book_type, expected_item_id, expected_offset) in book_specs {
        assert_eq!(book_type.item_id(), expected_item_id);
        assert_eq!(
            SpellbookType::from_item_id(expected_item_id),
            Some(book_type)
        );
        assert_eq!(book_type.scroll_offset(), expected_offset);

        let mut comp = SpellbookComponent::new(book_type);
        assert_eq!(comp.bitmask, 0);
        assert!(!comp.has_spell(expected_offset));

        comp.unlock_spell(expected_offset);
        comp.unlock_spell(expected_offset + 63);
        assert!(comp.has_spell(expected_offset));
        assert!(comp.has_spell(expected_offset + 63));
        assert!(!comp.has_spell(expected_offset + 64));

        // 驗證 64-bit big-endian 遮罩編碼（bit 0 + bit 63）
        let mask_bytes = comp.encode_mask();
        assert_eq!(mask_bytes[0], 0x80);
        assert_eq!(mask_bytes[7], 0x01);
        assert_eq!(mask_bytes[1..7], [0u8; 6]);
    }

    // 載入法術登記表並驗證 7 大法系皆可成功開始詠唱與完成派發
    let registry = SpellRegistry::load_from_path(Path::new("data/spells_registry.toml"))
        .expect("應成功載入 data/spells_registry.toml");
    assert!(!registry.is_empty(), "spells_registry.toml 不應為空");

    let mut representative_by_book: HashMap<SpellbookTypeRef, SpellDefinition> = HashMap::new();
    for (_id, def) in registry.iter() {
        representative_by_book
            .entry(def.book_type)
            .and_modify(|cur| {
                if def.spell_id < cur.spell_id {
                    *cur = def.clone();
                }
            })
            .or_insert_with(|| def.clone());
    }

    let all_book_refs = [
        SpellbookTypeRef::Magery,
        SpellbookTypeRef::Necromancy,
        SpellbookTypeRef::Chivalry,
        SpellbookTypeRef::Bushido,
        SpellbookTypeRef::Ninjitsu,
        SpellbookTypeRef::Spellweaving,
        SpellbookTypeRef::Mysticism,
    ];
    for book_ref in all_book_refs {
        assert!(
            representative_by_book.contains_key(&book_ref),
            "法術登記表缺少法系 {:?}",
            book_ref
        );
    }

    let mut world = build_spell_test_world();
    let engine = SpellEngine::default().with_registry(registry);
    world.insert_resource(engine.clone());

    for (idx, book_ref) in all_book_refs.iter().enumerate() {
        let def = representative_by_book
            .get(book_ref)
            .expect("每個法系應有代表法術");
        let caster = spawn_omni_caster(&mut world, 0x1000 + idx as u32);
        let target = spawn_omni_caster(&mut world, 0x2000 + idx as u32);

        let start = engine
            .begin_cast(&mut world, caster, def.spell_id, Some(target))
            .unwrap_or_else(|e| {
                panic!(
                    "法系 {:?} 法術 {} ({}) begin_cast 失敗: {}",
                    book_ref, def.spell_id, def.script_handler, e
                )
            });
        assert_eq!(start.spell_id, def.spell_id);

        let completed = engine.tick_casting(&mut world, def.cast_ms.saturating_add(100));
        assert!(
            completed
                .iter()
                .any(|(ent, out)| *ent == caster && out.spell_id == def.spell_id),
            "法系 {:?} 法術 {} 應完成詠唱",
            book_ref,
            def.spell_id
        );

        let outcome = completed
            .into_iter()
            .find(|(ent, _)| *ent == caster)
            .map(|(_, out)| out)
            .expect("應取得施法結果");
        engine
            .complete_cast(&mut world, caster, &outcome)
            .unwrap_or_else(|e| {
                panic!(
                    "法系 {:?} 法術 {} complete_cast 失敗: {}",
                    book_ref, def.spell_id, e
                )
            });

        let mut pending = world
            .get_resource_mut::<PendingInteractions>()
            .expect("PendingInteractions 應存在");
        let callbacks = pending.take_callbacks();
        assert_eq!(
            callbacks.len(),
            1,
            "法系 {:?} 應排入 1 筆 Rhai 回呼",
            book_ref
        );
        assert_eq!(
            callbacks[0].name, def.script_handler,
            "法系 {:?} 派發的 Rhai handler 名稱不符",
            book_ref
        );
    }
}

#[test]
fn test_all_rhai_scripts_compile_ast() {
    let mut files = Vec::new();
    collect_rhai_files(Path::new("scripts"), &mut files).expect("走訪 scripts/ 目錄失敗");
    files.sort();
    assert!(!files.is_empty(), "scripts/ 目錄下應至少有一個 .rhai 檔案");

    let mut engine = rhai::Engine::new();
    engine.set_max_expr_depths(64, 32);

    let mut errors = Vec::new();
    for path in &files {
        let source = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                errors.push(format!("{}: 讀取失敗 ({})", path.display(), e));
                continue;
            }
        };
        if let Err(e) = engine.compile(&source) {
            errors.push(format!("{}: AST 編譯失敗 ({})", path.display(), e));
        }
    }

    assert!(
        errors.is_empty(),
        "以下 {} 支 Rhai 腳本 AST 編譯失敗：\n{}",
        errors.len(),
        errors.join("\n")
    );
}

#[test]
fn test_data_assets_load_and_core_archive_untouched() {
    let assets = AssetManager::load_world_assets(
        Path::new("data/world-map.rpx"),
        Some(Path::new("data/physics-traits.rpx")),
    )
    .expect("應成功載入 data/world-map.rpx 與 data/physics-traits.rpx");

    assert!(
        assets.has_terrain_map(0),
        "AssetManager 應已掛載 Map 0 地形"
    );
    assert!(
        assets.get_tile_info(0, 1400, 1600).is_some(),
        "AssetManager 應可查詢 Britain 座標 (1400, 1600) 地形"
    );

    let local_assets = AssetManager::new();
    let mob_registry = local_assets
        .load_mob_registry(Path::new("data/mob-registry.rpx"))
        .expect("應成功載入 data/mob-registry.rpx");
    assert!(
        mob_registry.get_chunk(0).is_ok(),
        "data/mob-registry.rpx 應可讀取第 0 區塊"
    );

    let string_table = local_assets
        .load_string_table(Path::new("data/string-table.rpx"))
        .expect("應成功載入 data/string-table.rpx");
    assert!(
        string_table.get_chunk(0).is_ok(),
        "data/string-table.rpx 應可讀取第 0 區塊"
    );

    // 確認 rpx.rs 與 link_table.rs 在工作區內保持零改動
    if let Ok(output) = Command::new("git")
        .args([
            "diff",
            "--name-only",
            "HEAD",
            "--",
            "src/core/rpx.rs",
            "src/core/link_table.rs",
        ])
        .output()
    {
        if output.status.success() {
            let changed = String::from_utf8_lossy(&output.stdout);
            assert!(
                changed.trim().is_empty(),
                "禁止改動的核心檔案出現變更：\n{}",
                changed
            );
        }
    }
}
