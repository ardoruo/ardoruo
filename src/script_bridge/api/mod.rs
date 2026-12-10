//! 腳本 API 綁定
//!
//! 提供 Rhai 腳本可以訪問的遊戲世界接口。

pub mod ai_api;
pub mod base_api;
pub mod combat_api;
pub mod entity_api;
pub mod item_api;
pub mod skill_api;
pub mod world_api;

// 重新導出主要類型
pub use ai_api::{
    AiAPI, AiNpcScriptState, AiScriptCommand, AiScriptError, AiScriptHost, AiScriptState,
    ScopedAiScriptHostGuard, clear_ai_script_host, current_ai_script_host, set_ai_script_host,
};
pub use base_api::BaseAPI;
pub use combat_api::CombatAPI;
pub use entity_api::EntityAPI;
pub use item_api::ItemAPI;
pub use skill_api::SkillAPI;
pub use world_api::WorldAPI;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::inventory::{ItemWeight, Stackable};
    use crate::core::ecs::systems::item::{Durability, ItemData, ItemRarity, ItemType};
    use crate::core::script_host_bridge::{
        DEFAULT_SCRIPT_CMD_CAPACITY, ScopedScriptHostGuard, create_script_host_bridge,
    };
    use crate::core::world_manager::WorldManager;
    use rhai::Engine;

    #[test]
    fn test_rhai_world_and_entity_api_via_host_bridge() {
        let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let mut wm = WorldManager::new("API整合測試世界", 1).with_script_bridge(bridge);
        wm.start();

        let mut engine = Engine::new();
        BaseAPI::new().register(&mut engine);
        WorldAPI::new().register(&mut engine);
        EntityAPI::new().register(&mut engine);

        let npc_id: i64 = engine
            .eval(
                r#"
                let id = World::spawn_npc("guard", 10, 20, 0);
                World::set_time_of_day(18);
                World::set_weather("小雨");
                Entity::set_entity_position(id, 55, 66, 7);
                Entity::add_entity_tag(id, "sentinel");
                id
                "#,
            )
            .unwrap();
        assert!(npc_id > 0);

        wm.update();

        let mut scope = rhai::Scope::new();
        scope.push("npc_id", npc_id);
        let verified: bool = engine
            .eval_with_scope(
                &mut scope,
                r#"
                let count = World::get_entity_count();
                let hour = World::get_time_of_day();
                let weather = World::get_weather();
                let pos = Entity::get_entity_position(npc_id);
                let has_tag = Entity::has_entity_tag(npc_id, "sentinel");
                let tagged = Entity::find_entities_by_tag("sentinel");
                count == 1 && hour == 18 && weather == "小雨"
                    && pos[0] == 55 && pos[1] == 66 && pos[2] == 7
                    && has_tag && tagged.len() == 1
                "#,
            )
            .unwrap();
        assert!(verified);
    }

    #[test]
    fn test_rhai_item_api_via_host_bridge() {
        let (handle, bridge) = create_script_host_bridge(DEFAULT_SCRIPT_CMD_CAPACITY);
        let _guard = ScopedScriptHostGuard::install(handle);
        let mut wm = WorldManager::new("ItemAPI測試世界", 1).with_script_bridge(bridge);
        wm.start();

        let item_entity = wm
            .ecs_world
            .spawn((
                ItemData {
                    item_id: 0x13B9,
                    name: "騎士長劍".to_string(),
                    description: "測試用武器".to_string(),
                    base_value: 250,
                    item_type: ItemType::Weapon,
                    rarity: ItemRarity::Rare,
                    level_requirement: 1,
                },
                Durability {
                    current: 30,
                    max: 100,
                },
                ItemWeight(5),
                Stackable {
                    stack_size: 1,
                    max_stack: 1,
                },
            ))
            .id();
        wm.refresh_script_snapshot();

        let mut engine = Engine::new();
        ItemAPI::new().register(&mut engine);

        let mut scope = rhai::Scope::new();
        scope.push("item_id", item_entity.to_bits() as i64);

        let name: String = engine
            .eval_with_scope(&mut scope, "Item::get_item_name(item_id)")
            .unwrap();
        let dur_before: i64 = engine
            .eval_with_scope(&mut scope, "Item::get_item_durability(item_id)")
            .unwrap();
        let repaired: bool = engine
            .eval_with_scope(&mut scope, "Item::repair_item(item_id)")
            .unwrap();
        assert_eq!(name, "騎士長劍");
        assert_eq!(dur_before, 30);
        assert!(repaired);

        wm.update();

        let dur_after: i64 = engine
            .eval_with_scope(&mut scope, "Item::get_item_durability(item_id)")
            .unwrap();
        assert_eq!(dur_after, 100);
    }
}
