//! 世界管理系統
//!
//! 提供遊戲世界的管理和操作功能。

use bevy_ecs::prelude::*;
use std::time::{Duration, Instant};

/// 遊戲世界資源
#[derive(Resource)]
pub struct GameWorld {
    pub name: String,
    pub world_id: u32,
    pub created_at: Instant,
    pub last_update: Instant,
    pub update_count: u64,
    pub entity_count: usize,
    pub is_running: bool,
}

impl Default for GameWorld {
    fn default() -> Self {
        Self {
            name: "Default World".to_string(),
            world_id: 0,
            created_at: Instant::now(),
            last_update: Instant::now(),
            update_count: 0,
            entity_count: 0,
            is_running: false,
        }
    }
}

impl GameWorld {
    pub fn new(name: &str, world_id: u32) -> Self {
        Self {
            name: name.to_string(),
            world_id,
            created_at: Instant::now(),
            last_update: Instant::now(),
            update_count: 0,
            entity_count: 0,
            is_running: false,
        }
    }

    pub fn start(&mut self) {
        self.is_running = true;
        self.last_update = Instant::now();
    }

    pub fn stop(&mut self) {
        self.is_running = false;
    }

    pub fn update(&mut self) {
        if self.is_running {
            self.last_update = Instant::now();
            self.update_count += 1;
        }
    }

    pub fn uptime(&self) -> Duration {
        self.created_at.elapsed()
    }
}

/// 實體工廠
pub struct EntityFactory;

impl EntityFactory {
    pub fn create_player(
        world: &mut World,
        account_name: &str,
        character_name: &str,
        player_id: u32,
        position: glam::Vec3,
        map_id: u8,
    ) -> Entity {
        world
            .spawn((
                super::components::Transform::new(position, map_id, 0),
                super::components::Mobile::default(),
                super::components::Player::new(account_name, character_name, player_id),
                super::components::NetworkSync::default(),
                super::components::Tag::new("player"),
            ))
            .id()
    }

    pub fn create_item(
        world: &mut World,
        item_id: u16,
        name: &str,
        position: glam::Vec3,
        map_id: u8,
        amount: u16,
    ) -> Entity {
        let mut item = super::components::Item::new(item_id, name);
        item.amount = amount;

        let entity = world
            .spawn((
                super::components::Transform::new(position, map_id, 0),
                item,
                super::components::Tag::new("item"),
            ))
            .id();
        crate::core::item_network::sync_item_entity_defaults(world, entity, None);
        entity
    }

    pub fn create_npc(
        world: &mut World,
        _npc_id: u16,
        name: &str,
        position: glam::Vec3,
        map_id: u8,
    ) -> Entity {
        world
            .spawn((
                super::components::Transform::new(position, map_id, 0),
                super::components::Mobile::default(),
                super::components::Tag::new("npc"),
                super::components::Tag::new(name),
            ))
            .id()
    }
}

/// 移動系統
pub fn movement_system(
    mut query: Query<(
        &mut super::components::Transform,
        &mut super::components::Mobile,
    )>,
) {
    for (mut transform, mut mobile) in query.iter_mut() {
        if mobile.is_moving
            && let Some(target) = mobile.target_position
        {
            let direction = target - transform.position;
            let distance = direction.length();

            if distance > 0.1 {
                let move_distance = mobile.max_speed * 0.016; // 假設 60 FPS

                if move_distance >= distance {
                    transform.position = target;
                    mobile.stop_moving();
                } else {
                    let normalized_direction = direction / distance;
                    transform.position += normalized_direction * move_distance;
                }
            } else {
                mobile.stop_moving();
            }
        }
    }
}

/// 網路同步系統
pub fn network_sync_system(mut query: Query<(&mut super::components::NetworkSync,)>) {
    for (mut sync,) in query.iter_mut() {
        if sync.should_sync() {
            sync.clear_dirty();
        }
    }
}

/// 玩家狀態系統
pub fn player_state_system(mut query: Query<&mut super::components::Player>) {
    for mut player in query.iter_mut() {
        if player.hit_points < player.max_hit_points {
            player.hit_points = player.hit_points.saturating_add(1);
            if player.hit_points > player.max_hit_points {
                player.hit_points = player.max_hit_points;
            }
        }

        if player.mana < player.max_mana {
            player.mana = player.mana.saturating_add(2);
            if player.mana > player.max_mana {
                player.mana = player.max_mana;
            }
        }

        if player.stamina < player.max_stamina {
            player.stamina = player.stamina.saturating_add(3);
            if player.stamina > player.max_stamina {
                player.stamina = player.max_stamina;
            }
        }
    }
}

/// 世界更新系統
pub fn world_update_system(mut game_world: ResMut<GameWorld>) {
    if game_world.is_running {
        game_world.update();
        game_world.entity_count = 0; // 實際應用中需要計算實體數量
    }
}
