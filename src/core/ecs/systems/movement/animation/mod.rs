//! 移動動畫系統
//!
//! 處理實體移動時的動畫狀態和幀同步。

use bevy_ecs::prelude::*;
use tracing::debug;

use crate::core::ecs::components::Transform;
use crate::core::ecs::systems::movement::Movement;

/// 動畫狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Component)]
pub enum AnimationState {
    /// 站立
    Idle,
    /// 行走
    Walking,
    /// 奔跑
    Running,
    /// 游泳
    Swimming,
    /// 飛行
    Flying,
    /// 騎乘
    Mounted,
}

/// 動畫幀信息
#[derive(Debug, Clone, Component)]
pub struct AnimationFrame {
    /// 當前幀索引
    pub current_frame: u8,
    /// 總幀數
    pub total_frames: u8,
    /// 幀間隔（毫秒）
    pub frame_interval: u32,
    /// 上次更新時間
    pub last_update: u64,
    /// 是否循環
    pub looping: bool,
}

impl Default for AnimationFrame {
    fn default() -> Self {
        Self {
            current_frame: 0,
            total_frames: 4,
            frame_interval: 200,
            last_update: 0,
            looping: true,
        }
    }
}

impl AnimationFrame {
    pub fn new(total_frames: u8, frame_interval: u32, looping: bool) -> Self {
        Self {
            current_frame: 0,
            total_frames,
            frame_interval,
            last_update: 0,
            looping,
        }
    }

    pub fn update(&mut self, current_time: u64) -> bool {
        if current_time - self.last_update >= self.frame_interval as u64 {
            self.current_frame = (self.current_frame + 1) % self.total_frames;
            self.last_update = current_time;
            true
        } else {
            false
        }
    }

    pub fn reset(&mut self) {
        self.current_frame = 0;
        self.last_update = 0;
    }
}

/// 移動動畫組件
#[derive(Debug, Clone, Component)]
pub struct MovementAnimation {
    /// 行走動畫幀
    pub walk_frames: AnimationFrame,
    /// 奔跑動畫幀
    pub run_frames: AnimationFrame,
    /// 游泳動畫幀
    pub swim_frames: AnimationFrame,
    /// 飛行動畫幀
    pub fly_frames: AnimationFrame,
    /// 當前動畫狀態
    pub current_state: AnimationState,
    /// 上次狀態變化時間
    pub last_state_change: u64,
}

impl Default for MovementAnimation {
    fn default() -> Self {
        Self {
            walk_frames: AnimationFrame::new(4, 200, true),
            run_frames: AnimationFrame::new(4, 100, true),
            swim_frames: AnimationFrame::new(4, 300, true),
            fly_frames: AnimationFrame::new(4, 150, true),
            current_state: AnimationState::Idle,
            last_state_change: 0,
        }
    }
}

impl MovementAnimation {
    pub fn get_current_frame(&self) -> &AnimationFrame {
        match self.current_state {
            AnimationState::Walking => &self.walk_frames,
            AnimationState::Running => &self.run_frames,
            AnimationState::Swimming => &self.swim_frames,
            AnimationState::Flying => &self.fly_frames,
            _ => &self.walk_frames,
        }
    }

    pub fn get_current_frame_mut(&mut self) -> &mut AnimationFrame {
        match self.current_state {
            AnimationState::Walking => &mut self.walk_frames,
            AnimationState::Running => &mut self.run_frames,
            AnimationState::Swimming => &mut self.swim_frames,
            AnimationState::Flying => &mut self.fly_frames,
            _ => &mut self.walk_frames,
        }
    }

    pub fn set_state(&mut self, new_state: AnimationState, current_time: u64) {
        if self.current_state != new_state {
            self.current_state = new_state;
            self.last_state_change = current_time;

            // 重置動畫幀
            match new_state {
                AnimationState::Walking => self.walk_frames.reset(),
                AnimationState::Running => self.run_frames.reset(),
                AnimationState::Swimming => self.swim_frames.reset(),
                AnimationState::Flying => self.fly_frames.reset(),
                _ => {}
            }
        }
    }

    pub fn calculate_animation_id(&self) -> u16 {
        let base_id = match self.current_state {
            AnimationState::Idle => 0x100,
            AnimationState::Walking => 0x200,
            AnimationState::Running => 0x300,
            AnimationState::Swimming => 0x400,
            AnimationState::Flying => 0x500,
            AnimationState::Mounted => 0x600,
        };

        let frame_offset = self.get_current_frame().current_frame as u16;
        base_id + frame_offset
    }
}

/// 移動動畫系統
pub struct MovementAnimationSystem;

impl MovementAnimationSystem {
    pub fn update_animations(mut query: Query<(&Movement, &mut MovementAnimation, &Transform)>) {
        let current_time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        for (movement, mut animation, transform) in query.iter_mut() {
            // 根據移動狀態更新動畫狀態
            let new_state = if movement.is_moving {
                match movement.movement_type {
                    crate::core::ecs::systems::movement::MovementType::Walk => {
                        if movement.current_speed > 3.0 {
                            AnimationState::Running
                        } else {
                            AnimationState::Walking
                        }
                    }
                    crate::core::ecs::systems::movement::MovementType::Swim => {
                        AnimationState::Swimming
                    }
                    crate::core::ecs::systems::movement::MovementType::Fly => {
                        AnimationState::Flying
                    }
                    crate::core::ecs::systems::movement::MovementType::Teleport => {
                        AnimationState::Idle
                    }
                }
            } else {
                AnimationState::Idle
            };

            // 設置新狀態
            animation.set_state(new_state, current_time);

            // 更新動畫幀
            if new_state != AnimationState::Idle {
                let frame = animation.get_current_frame_mut();
                frame.update(current_time);
            }

            // 計算動畫ID（用於客戶端同步）
            let animation_id = animation.calculate_animation_id();

            debug!(
                "🎬 動畫更新: 狀態={:?}, 幀={}, ID={:04X}, 位置=({:.1}, {:.1})",
                animation.current_state,
                animation.get_current_frame().current_frame,
                animation_id,
                transform.position.x,
                transform.position.y
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_animation_frame_update() {
        let mut frame = AnimationFrame::new(4, 200, true);
        assert_eq!(frame.current_frame, 0);

        // 第一次更新應該成功
        assert!(frame.update(200));
        assert_eq!(frame.current_frame, 1);

        // 時間不夠，不應該更新
        assert!(!frame.update(300));
        assert_eq!(frame.current_frame, 1);

        // 時間足夠，應該更新
        assert!(frame.update(400));
        assert_eq!(frame.current_frame, 2);
    }

    #[test]
    fn test_animation_frame_wrap() {
        let mut frame = AnimationFrame::new(3, 100, true);
        frame.current_frame = 2;

        // 應該從 2 回到 0
        assert!(frame.update(100));
        assert_eq!(frame.current_frame, 0);

        // 再更新一次
        assert!(frame.update(200));
        assert_eq!(frame.current_frame, 1);
    }

    #[test]
    fn test_movement_animation_state_change() {
        let mut animation = MovementAnimation::default();
        assert_eq!(animation.current_state, AnimationState::Idle);

        animation.set_state(AnimationState::Walking, 1000);
        assert_eq!(animation.current_state, AnimationState::Walking);
        assert_eq!(animation.last_state_change, 1000);
        assert_eq!(animation.walk_frames.current_frame, 0);

        // 相同狀態不應該重置
        animation.walk_frames.current_frame = 2;
        animation.set_state(AnimationState::Walking, 2000);
        assert_eq!(animation.walk_frames.current_frame, 2);
    }

    #[test]
    fn test_animation_id_calculation() {
        let mut animation = MovementAnimation::default();

        animation.set_state(AnimationState::Walking, 0);
        animation.walk_frames.current_frame = 0;
        assert_eq!(animation.calculate_animation_id(), 0x200);

        animation.set_state(AnimationState::Running, 0);
        animation.run_frames.current_frame = 2;
        assert_eq!(animation.calculate_animation_id(), 0x302);

        animation.set_state(AnimationState::Idle, 0);
        assert_eq!(animation.calculate_animation_id(), 0x100);
    }
}
