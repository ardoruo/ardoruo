//!
//! 遊戲系統調度器，負責管理和執行所有 ECS 系統。
//!

use bevy_ecs::message::Messages;
use bevy_ecs::prelude::*;
use bevy_ecs::schedule::Schedule;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

use crate::core::ecs::events::{
    DamageEvent, EntityDiedEvent, HealEvent, ItemUsedEvent, MonsterAggroEvent,
    TransformChangedEvent,
};

use crate::core::ecs::systems::movement::MovementSystem;
use crate::core::ecs::systems::movement::animation::MovementAnimationSystem;
use crate::core::ecs::systems::movement::manager::MovementManagerSystems;
use crate::core::ecs::systems::transform_events::{
    transform_change_detection_system, transform_change_event_handler_system,
};
use crate::core::ecs::world::GameWorld;

/// 遊戲系統調度器
#[derive(Resource)]
pub struct GameScheduler {
    /// 主更新調度
    pub main_schedule: Schedule,
    /// 固定時間步長調度
    pub fixed_schedule: Schedule,
    /// 最後更新時間
    pub last_update: Instant,
    /// 累積時間
    pub accumulated_time: Duration,
    /// 固定時間步長（毫秒）
    pub fixed_timestep: Duration,
}

impl Default for GameScheduler {
    fn default() -> Self {
        let mut main_schedule = Schedule::default();
        let mut fixed_schedule = Schedule::default();

        // 設置主更新調度
        Self::setup_main_schedule(&mut main_schedule);

        // 設置固定時間步長調度
        Self::setup_fixed_schedule(&mut fixed_schedule);

        Self {
            main_schedule,
            fixed_schedule,
            last_update: Instant::now(),
            accumulated_time: Duration::ZERO,
            fixed_timestep: Duration::from_millis(50), // 20 FPS
        }
    }
}

impl GameScheduler {
    /// 創建新的調度器
    pub fn new() -> Self {
        Self::default()
    }

    /// 設置主更新調度
    fn setup_main_schedule(schedule: &mut Schedule) {
        // 第1組：初始化系統（TransformTracker 由 transform_change_detection_system 於首次掃描時單次掛載，
        // 避免同幀與 transform_tracker_init_system 重複對數萬個實體排隊 Commands::insert）

        // 第2組：核心移動命令、移動驗證、確認發送與統計鏈
        // 注意：這個系統鏈會修改 Transform，必須在讀取 Transform 的系統之前運行
        MovementManagerSystems::register(schedule);

        // 第2.2組：動畫系統
        schedule.add_systems(MovementAnimationSystem::update_animations);

        // [T-04-07] 船隻週期航行移動、碰撞判定與甲板實體同步
        schedule.add_systems(
            crate::core::ecs::systems::ship_navigation::ship_navigation_tick_system
                .before(transform_change_detection_system),
        );

        // 第3組：Transform 變化檢測和事件處理 - 暫時禁用
        // 注意：這個系統讀取 Transform，必須在所有修改 Transform 的系統之後運行
        schedule.add_systems(
            (
                transform_change_detection_system,
                transform_change_event_handler_system,
            )
                .after(MovementSystem::update_movement),
        );

        // 第4組：空間索引和實體變化監聽（事件驅動）- 啟用空間索引系統
        // 注意：這些系統讀取 TransformChangedEvent，必須在 transform_change_detection_system 之後運行
        schedule.add_systems(
            (
                crate::core::spatial::system::spatial_index_update_system,
                crate::core::spatial::system::player_spatial_system,
                crate::core::spatial::system::player_registration_system,
                crate::core::spatial::system::entity_registration_system,
                crate::core::spatial::system::entity_removal_system,
                crate::core::spatial::system::player_removal_system,
            )
                .after(transform_change_detection_system),
        );

        // 第5組：任務系統 - 添加任務相關系統
        schedule.add_systems(
            (
                crate::core::ecs::systems::quest_system::QuestSystem::process_quest_updates,
                crate::core::ecs::systems::quest_system::QuestSystem::process_quest_events,
                crate::core::ecs::systems::quest_system::QuestSystem::update_quest_stats,
                crate::core::ecs::systems::quest_system::QuestSystem::check_quest_time_limits,
                crate::core::ecs::systems::quest_system::QuestSystem::process_quest_objectives,
            )
                .after(crate::core::spatial::system::spatial_index_update_system),
        );

        // 第5.1～5.2組：任務觸發 -> 任務事件 -> 任務整合（完成判定）-> 任務獎勵發放
        schedule.add_systems(
            (
                crate::core::ecs::systems::quest_trigger::quest_trigger_system,
                crate::core::ecs::systems::quest_events::quest_event_handler_system,
                crate::core::ecs::systems::quest_tracking::quest_progress_tracking_system,
                crate::core::ecs::systems::quest_integration::quest_integration_system,
                crate::core::ecs::systems::quest_rewards::quest_reward_system,
            )
                .chain(),
        );

        // 第5.3組：任務監控系統
        schedule.add_systems(
            (
                crate::core::ecs::systems::quest_monitoring::QuestMonitoringSystem::process_and_record_events,
                crate::core::ecs::systems::quest_monitoring::QuestMonitoringSystem::update_monitoring_stats,
                crate::core::ecs::systems::quest_monitoring::QuestMonitoringSystem::output_stats_report,
                crate::core::ecs::systems::quest_monitoring::QuestMonitoringSystem::cleanup_old_monitoring_data,
            )
                .after(crate::core::ecs::systems::quest_system::QuestSystem::process_quest_events),
        );

        // 第4.1組：實體變化監聽系統 - 暫時禁用（有編譯問題）
        // schedule.add_systems(entity_change_listener_system);

        // 第4.2組：持久化系統（新增）
        schedule
            .add_systems(crate::core::ecs::systems::persistence_system::persistence_system_update);
        // `GM-19`：非同步藍圖讀取結果於每 Tick 套用至世界
        schedule.add_systems(crate::core::gm_build::import_blueprint_result_system);
        // `HP-12`：推送 Web／GM 造成的求助單狀態變更給線上玩家
        schedule.add_systems(crate::core::gm::help_page::help_page_notice_system);
        schedule.add_systems(crate::core::ecs::systems::persistence_system::entity_load_system);
        schedule
            .add_systems(crate::core::ecs::systems::persistence_system::incremental_save_system);
        schedule.add_systems(
            crate::core::ecs::systems::persistence_system::performance_monitoring_system,
        );

        // 第4.3組：增量保存事件系統（新增）
        schedule.add_systems(
            crate::core::ecs::systems::incremental_save_events::entity_changed_event_system,
        );
        schedule.add_systems(
            crate::core::ecs::systems::incremental_save_events::entity_deleted_event_system,
        );
        schedule.add_systems(
            crate::core::ecs::systems::incremental_save_events::persistence_error_event_system,
        );
        schedule.add_systems(
            crate::core::ecs::systems::incremental_save_events::incremental_save_events_update_system,
        );

        // 第4.4組：腳本系統（僅將每幀處理系統放入主排程；init/start/stop 屬生命週期系統，不可每幀執行以免重複 spawn 執行緒）
        schedule.add_systems(crate::core::ecs::systems::script_system::process_script_commands);
        schedule.add_systems(crate::core::ecs::systems::script_system::process_script_events);
        schedule.add_systems(crate::core::ecs::systems::script_system::handle_script_events);

        // 第5組：AI和感知系統 - 啟用基礎AI系統
        schedule.add_systems((
            // 10. AI 決策系統
            crate::core::ecs::systems::ai::ai_decision_system,
            // 10.1 AI 行為執行系統（移動、追擊、歸巢）
            crate::core::ecs::systems::ai::ai_behavior_system,
            // 10.2 進階 AI 決策（僅處理帶有 AdvancedAIController 的實體）
            crate::core::ecs::systems::advanced_ai::advanced_ai_system,
            // 11. 感知系統
            crate::core::ecs::systems::sensing::perception_system,
        ));

        // 第6組：戰鬥系統 - 啟用基礎戰鬥系統
        schedule.add_systems((
            // 12. 戰鬥系統
            crate::core::ecs::systems::combat::combat_attack_system,
            crate::core::ecs::systems::combat::combat_state_cleanup_system
                .after(crate::core::ecs::systems::combat::combat_attack_system),
            crate::core::ecs::systems::bushido::bushido_state_cleanup_system
                .after(crate::core::ecs::systems::combat::combat_attack_system),
            crate::core::ecs::systems::combat::poison_dot_system,
            crate::core::ecs::systems::combat::clear_poison_on_death_system
                .after(crate::core::ecs::systems::combat::combat_attack_system),
            crate::core::ecs::systems::combat_effects::damage_over_time_system,
            crate::core::ecs::systems::combat_effects::debuff_system,
            crate::core::ecs::systems::combat_effects::paralyze_expiration_system,
            crate::core::ecs::systems::combat_effects::buff_system,
            crate::core::ecs::systems::combat::regeneration_system,
        ));
        // [T-02-06] 流血狀態週期傷害與治療解除（於血量同步前執行）
        schedule.add_systems(
            (
                crate::core::ecs::systems::bleed::bleed_heal_cleanup_system,
                crate::core::ecs::systems::bleed::bleed_dot_system,
            )
                .chain()
                .before(crate::core::network_bridge::combat_health_sync_system),
        );
        // 12.0 PvP 旗標衰減與戰鬥記錄（需在戰鬥結算後依序更新，避免同幀漏記）
        schedule.add_systems(
            (
                crate::core::ecs::systems::combat_pvp::PvPCombatSystem::update_pvp_flags,
                crate::core::ecs::systems::combat_pvp::PvPCombatSystem::update_pvp_combat_state,
                crate::core::ecs::systems::combat_pvp::PvPCombatSystem::record_pvp_combat,
            )
                .chain()
                .after(crate::core::ecs::systems::combat::combat_attack_system),
        );

        // 12.1 戰鬥結算後同步血量／狀態封包（0xA1 / 0x11）與命中視覺回饋（0x0B / 0x6E / 0xC0 / 地面血跡）
        schedule.add_systems((
            crate::core::ecs::systems::combat::combat_visual_feedback_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .after(crate::core::ecs::systems::combat::poison_dot_system)
                .after(crate::core::ecs::systems::bleed::bleed_dot_system),
            crate::core::ecs::systems::combat::blood_decal_cleanup_system
                .after(crate::core::ecs::systems::combat::combat_visual_feedback_system),
            crate::core::network_bridge::combat_health_sync_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .after(crate::core::ecs::systems::combat::poison_dot_system)
                .after(crate::core::ecs::systems::combat::regeneration_system)
                .after(crate::core::ecs::systems::combat_effects::damage_over_time_system),
        ));

        // 12.1.0a 死亡觸發與鬼魂狀態切換（0x0192 / 0x0193）
        schedule.add_systems(
            crate::core::ecs::systems::death::player_death_transition_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .after(crate::core::ecs::systems::combat_effects::damage_over_time_system),
        );

        // 12.1.0a-2 自助回城倒數、僵直中斷與傳送落地（HP-07～HP-10）
        schedule.add_systems(
            crate::core::ecs::systems::return_to_town::return_to_town_tick_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .after(crate::core::ecs::systems::death::player_death_transition_system),
        );

        // 12.1.0b 玩家死亡生成屍體容器與物品轉移（T-02-13）
        schedule.add_systems(
            crate::core::item_network::player_corpse_death_system
                .after(crate::core::ecs::systems::death::player_death_transition_system),
        );

        // 12.1.0 善惡名聲事件結算（T-02-10）、計時衰減與周邊視野名色同步（T-02-09：0x77 UpdateMobile）
        schedule.add_systems(
            (
                crate::core::ecs::systems::notoriety::process_offensive_actions_system,
                crate::core::ecs::systems::notoriety::process_player_kills_system,
                crate::core::ecs::systems::notoriety::update_notoriety_timers_system,
                crate::core::ecs::systems::notoriety::notoriety_sync_system,
            )
                .chain()
                .after(crate::core::ecs::systems::combat::combat_attack_system),
        );

        // 12.1.1 在線玩家位置、血量、技能、簡介與物品快照非阻塞持久化
        schedule.add_systems(
            crate::core::network_bridge::player_state_persistence_system
                .after(transform_change_detection_system)
                .after(crate::core::network_bridge::combat_health_sync_system),
        );

        // 12.2 戰鬥統計：事件累積 -> 效率更新 -> 全局排行榜
        schedule.add_systems(
            (
                crate::core::ecs::systems::combat_statistics::damage_statistics_system,
                crate::core::ecs::systems::combat_statistics::death_statistics_system,
                crate::core::ecs::systems::combat_statistics::healing_statistics_system,
                crate::core::ecs::systems::combat_statistics::statistics_update_system,
                crate::core::ecs::systems::combat_statistics::global_statistics_system,
            )
                .chain()
                .after(crate::core::ecs::systems::combat::combat_attack_system),
        );

        // 第7組：技能系統 - 啟用技能系統
        schedule.add_systems((
            // 13. 技能冷卻更新
            crate::core::ecs::systems::skill::skill_cooldown_system,
            // 14. 技能增益更新
            crate::core::ecs::systems::skill::skill_buff_system,
        ));
        // 15. [T-03-01] 0x12 主動技能分派與全域冷卻控制（獨佔系統）
        schedule.add_systems(
            crate::core::ecs::systems::skill::use_skill_dispatch::use_skill_dispatch_system,
        );
        // 15.1 [T-03-04] 馴獸（Animal Taming）讀條、打斷清理與成功綁定（獨佔系統）
        schedule.add_systems(
            crate::core::ecs::systems::skill::animal_taming::animal_taming_tick_system.after(
                crate::core::ecs::systems::skill::use_skill_dispatch::use_skill_dispatch_system,
            ),
        );

        // [W-24] 職業訓練師：付費技能訓練請求處理（train 對話）
        schedule
            .add_systems(crate::core::ecs::systems::skill::skill_learning::skill_training_system);

        // [W-26] 技能熟練度成長：消費 SkillUsedEvent，依鎖定／上限／機率／冷卻規則結算漲點並同步 0x3A
        schedule.add_systems(crate::core::ecs::systems::skill::skill_learning::skill_gain_system);
        // [W-27] 三圍屬性成長：消費同一批 SkillUsedEvent，依技能權重結算 Str/Dex/Int
        schedule.add_systems(
            crate::core::ecs::systems::skill::skill_learning::stat_gain_system
                .after(crate::core::ecs::systems::skill::skill_learning::skill_gain_system),
        );
        // [W-27] 三圍屬性成長回饋：同步 0x11 狀態列與 0xAE 提示
        schedule.add_systems(
            crate::core::ecs::systems::skill::skill_learning::stat_gain_feedback_system
                .after(crate::core::ecs::systems::skill::skill_learning::stat_gain_system),
        );

        // [W-24] 城區守衛系統：守護區域內喊叫 guards 即出動制伏犯罪者
        schedule.add_systems(crate::core::ecs::systems::guards::guard_system);

        // [T-01-15] 城鎮守衛巡邏系統：於 Guard Zone 邊界內定時巡邏並自動避障轉向
        schedule.add_systems(crate::core::ecs::systems::guard_patrol::guard_patrol_system);

        // [T-01-14] 治療師（Healer）感知範圍掃描與復活觸發鉤子
        schedule.add_systems(crate::core::ecs::systems::healer::healer_proximity_system);

        // [T-02-14] 神殿感應掃描與復活確認 Gump 分派系統
        schedule.add_systems(
            (
                crate::core::ecs::systems::resurrection::shrine_proximity_system,
                crate::core::ecs::systems::resurrection::resurrection_offer_dispatch_system,
            )
                .chain()
                .after(crate::core::ecs::systems::healer::healer_proximity_system),
        );

        // [T-03-38 / T-03-39] 八大美德主動狀態清理與行為累積持久化系統
        schedule.add_systems((
            crate::core::ecs::systems::virtues::prune_expired_virtue_effects_system,
            crate::core::ecs::systems::virtues::virtue_progression_system,
        ));

        // 第8組：物品系統 - 啟用物品系統
        schedule.add_systems((
            // 15. 物品耐久度更新
            crate::core::ecs::systems::item::item_durability_system,
            // 16. 物品效果更新
            crate::core::ecs::systems::item::item_effect_system,
            // 16.1 怪物死亡生成 0x2006 屍體容器並移除已死亡活體模型 [W-22]
            crate::core::item_network::corpse_death_system
                .after(crate::core::network_bridge::combat_health_sync_system)
                .after(crate::core::ecs::systems::combat::combat_visual_feedback_system),
            // 16.2 將待填充戰利品寫入屍體容器 [W-22]
            crate::core::item_network::apply_corpse_loot_system
                .after(crate::core::item_network::corpse_death_system),
            // 16.3 屍體腐爛清理 [W-22]
            crate::core::item_network::corpse_decay_system,
            // 16.4 地上物品自然腐朽清理（含 AOI 0x1D 與 SQLite 同步刪除）
            crate::core::ecs::systems::item::item_decay_system,
        ));

        // 第8.5組：門扇初始阻擋同步與自動關閉（10 秒）
        schedule.add_systems((
            crate::core::ecs::systems::world_objects::door_blocker_sync_system,
            crate::core::ecs::systems::world_objects::door_auto_close_system,
        ));
        // 第8.6組：公共月門踏上觸發（含冷卻）與傳送觸發器／傳送請求系統
        schedule.add_systems((
            crate::core::ecs::systems::world_objects::moongate_step_system,
            crate::core::ecs::systems::teleporter_triggers::teleporter_trigger_system,
            crate::core::ecs::systems::teleport::teleport_request_system,
        ));
        // 區域生命週期系統：無人區靜默寫入 SQLite 並卸載，玩家近距／傳送抵達時非阻塞激活
        // 排程於傳送系統之後、刷怪器之前，確保激活還原的實體先綁回刷怪器槽位，避免重複補怪
        schedule.add_systems(
            crate::core::ecs::systems::zone_lifecycle::zone_lifecycle_tick_system
                .after(crate::core::ecs::systems::teleport::teleport_request_system)
                .before(crate::core::ecs::systems::spawner::spawner_tick_system),
        );
        // 第8.7組：腳本生成的魔法領域／牆體臨時障礙物附著組件 [W-29]
        schedule.add_systems(crate::core::ecs::systems::world_objects::magic_field_attach_system);
        // 第8.8組：魔法領域／牆體到期自動清理 [W-29]
        schedule.add_systems(crate::core::ecs::systems::world_objects::magic_field_decay_system);
        // 第8.9組：魔法領域／牆體移動碰撞檢查 [W-29]
        schedule.add_systems(
            crate::core::ecs::systems::world_objects::magic_field_movement_collision_system,
        );
        // 第8.7組：生態刷怪器低頻再生（冷卻排程內建於 SpawnerComponent 重生時刻）
        // [T-04-13 / T-04-14] 冠軍祭壇：擊殺推進、Boss 傷害／死亡結算、閒置降級與 Boss 生成須在 spawner_tick_system 之前更新波次與上限，
        // 並在 spawner_tick_system 之後同步新生成怪物標記
        schedule.add_systems((
            crate::core::ecs::systems::champion_spawn::champion_spawn_kill_system
                .before(crate::core::ecs::systems::spawner::spawner_tick_system),
            crate::core::ecs::systems::champion_spawn::champion_spawn_boss_system
                .after(crate::core::ecs::systems::champion_spawn::champion_spawn_kill_system)
                .before(crate::core::ecs::systems::spawner::spawner_tick_system),
            crate::core::ecs::systems::champion_spawn::champion_boss_damage_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .before(crate::core::ecs::systems::champion_spawn::champion_boss_death_system),
            crate::core::ecs::systems::champion_spawn::champion_boss_death_system
                .before(crate::core::ecs::systems::spawner::spawner_tick_system),
            crate::core::ecs::systems::champion_spawn::champion_spawn_decay_system
                .before(crate::core::ecs::systems::spawner::spawner_tick_system),
        ));
        schedule.add_systems(crate::core::ecs::systems::spawner::spawner_tick_system);
        // [T-04-16] 挖寶玩法：同步寶箱開鎖狀態、推進守衛波次與回收清理
        schedule.add_systems(
            crate::core::ecs::systems::treasure_hunt::treasure_hunt_tick_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system),
        );
        schedule.add_systems(
            crate::core::ecs::systems::champion_spawn::champion_spawn_sync_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system),
        );
        // [T-03-25 / T-03-26] 區域採集資源池（HarvestBank）冷卻到期自動再生
        schedule.add_systems(crate::core::ecs::systems::harvest::harvest_bank_respawn_system);
        // [T-01-04] 區域進出系統提示通知系統（訂閱 RegionTransitionEvent）
        schedule.add_systems(crate::core::ecs::systems::region_notice::region_notice_system);
        // [T-05-02] 六位面天候演變、位面切換與地下城進出天氣同步
        schedule.add_systems(crate::core::ecs::systems::weather::weather_evolution_tick_system);
        schedule.add_systems(crate::core::ecs::systems::weather::handle_facet_weather_sync);
        schedule.add_systems(crate::core::ecs::systems::weather::handle_weather_region_transition);
        // [T-03-28] 釣魚（Fishing）延遲讀條、打斷清理與漁獲結算
        schedule.add_systems(crate::core::ecs::systems::skill::fishing::fishing_tick_system);
        // 繃帶治療（Healing）讀條計時、中斷清理與結算
        schedule
            .add_systems(crate::core::ecs::systems::skill::healing::bandage_healing_tick_system);
        // [T-03-29] 羊隻剪羊毛再生冷卻計時系統
        schedule
            .add_systems(crate::core::ecs::systems::skinning_shearing::sheep_wool_regrow_system);
        // [T-01-20] 刷怪器生成怪物基礎 AI 巡邏、索敵與回歸狀態機
        // [T-02-04] 怪物受擊仇恨事件切換目標（需在戰鬥結算後、AI 步進前執行）
        schedule.add_systems(
            crate::core::ecs::systems::monster_ai::monster_ai_aggro_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .before(crate::core::ecs::systems::monster_ai::monster_ai_system),
        );
        schedule.add_systems(
            crate::core::ecs::systems::monster_ai::monster_ai_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system),
        );
        // 生態刷怪視野同步：新生成 NPC 廣播 0x77 / 0x78 給同地圖 AOI 內會話（需在 spawner_tick_system 與 monster_ai_system 之後）
        schedule.add_systems(
            crate::core::network_bridge::spawned_npc_visibility_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system)
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system),
        );
        // 第8.8組：限時召喚到期自動 despawn（歸還跟隨者槽位）[W-18]
        schedule.add_systems(crate::core::ecs::systems::followers::summon_expire_system);
        // [T-03-05] 寵物受擊／護主仇恨與跟隨／停留／攻擊狀態機
        schedule.add_systems(
            crate::core::ecs::systems::followers::pet_combat_aggro_system
                .after(crate::core::ecs::systems::combat::combat_attack_system)
                .before(crate::core::ecs::systems::followers::pet_ai_system),
        );
        schedule.add_systems(
            crate::core::ecs::systems::followers::pet_ai_system
                .after(crate::core::ecs::systems::spawner::spawner_tick_system),
        );
        // 陸地 NPC 異常水域位置自癒：低頻巡檢並歸巢傳送，變更 Transform 後交由下方
        // `npc_movement_sync_system` 對視野內玩家補發 0x77 UpdateMobile。
        schedule.add_systems(
            crate::core::ecs::systems::npc_water_recovery::npc_water_recovery_system
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system)
                .before(crate::core::network_bridge::npc_movement_sync_system),
        );
        // 非玩家生物（NPC、怪物、動物、守衛、寵物）移動／轉向即時同步：
        // 向視野內玩家發送 0x77 UpdateMobile，步入補發 0x78 DrawObject，步出補發 0x1D DeleteObject
        schedule.add_systems(
            crate::core::network_bridge::npc_movement_sync_system
                .after(crate::core::network_bridge::spawned_npc_visibility_system)
                .after(crate::core::ecs::systems::monster_ai::monster_ai_system)
                .after(crate::core::ecs::systems::guard_patrol::guard_patrol_system)
                .after(crate::core::ecs::systems::followers::pet_ai_system)
                .after(MovementSystem::update_movement),
        );
        // 補發因出站通道短暫背壓而延後的非玩家生物 0x78 DrawObject（無待補項目時零開銷）
        schedule.add_systems(
            crate::core::network_bridge::retry_pending_mobile_visibility_system
                .after(crate::core::network_bridge::npc_movement_sync_system),
        );

        // [T-03-13] 施法共用管線（請求分派、捲軸施法、受擊／移動打斷、詠唱計時與完成）
        crate::core::ecs::systems::spell_engine::register_spell_systems(schedule);

        // 消耗品使用系統（藥水／食物等，置於捲軸施法系統之後）
        schedule.add_systems(
            crate::core::ecs::systems::item_extended::consumable_use_system
                .after(crate::core::ecs::systems::spell_engine::spell_scroll_use_system),
        );

        // 第9組：清理和同步（暫時禁用）
        /*
        schedule.add_systems((
            // 17. 碰撞系統
            CollisionSystem::resolve_collisions,
            // 18. 狀態清理
            combat_state_cleanup_system,
            effect_cleanup_system,
            // 18. 實體清理
            entity_cleanup_system,
            // 19. 同步系統
            MovementSyncSystem::update_sync_state,
            // 20. 網絡確認（最低優先級）
            MoveConfirmationSystem::send_confirmations,
        ));
        */
    }

    /// 設置固定時間步長調度
    fn setup_fixed_schedule(schedule: &mut Schedule) {
        // 第1組：物理和網絡同步系統 - 暫時禁用
        /*
        schedule.add_systems((
            CollisionSystem::apply_movement_restrictions,
            MovementSyncSystem::handle_network_sync,
        ));
        */

        // 第2組：AI 團隊管理（固定頻率更新）
        schedule.add_systems((
            // 2. 團隊管理系統
            crate::core::ecs::systems::advanced_ai::team_management_system,
        ));

        // 第3組：商人庫存補貨系統（1 Hz 節流：固定步長 50ms / 20 FPS 下每 20 次執行一次）
        schedule.add_systems(vendor_restock_1hz_system);
    }

    /// 更新調度器
    pub fn update(&mut self, world: &mut World) {
        let current_time = Instant::now();
        let delta_time = current_time.duration_since(self.last_update);
        self.last_update = current_time;
        self.accumulated_time += delta_time;

        // 性能監控：記錄更新開始時間
        let update_start = Instant::now();

        // 推進 Bevy Time 資源，確保技能冷卻、物品效果與戰鬥持續時間正確計時
        if let Some(mut time) = world.get_resource_mut::<bevy_time::Time>() {
            time.advance_by(delta_time);
        }

        // 輪替高頻事件雙緩衝區（於本幀系統執行前清理前兩幀舊事件，防止事件佇列長期無限膨脹，
        // 同時保留本幀新寫入事件供排程內系統及呼叫端於 update() 後即時讀取）
        Self::rotate_message_buffers(world);

        // 運行主更新調度
        self.main_schedule.run(world);

        // 性能監控：主更新耗時
        let main_update_duration = update_start.elapsed();

        // 運行固定時間步長調度
        let mut fixed_updates = 0;
        let fixed_update_start = Instant::now();

        while self.accumulated_time >= self.fixed_timestep {
            self.fixed_schedule.run(world);
            self.accumulated_time -= self.fixed_timestep;
            fixed_updates += 1;

            // 更新遊戲世界時間
            if let Some(mut game_world) = world.get_resource_mut::<GameWorld>() {
                game_world.update();
            }
        }

        // 性能監控：固定更新耗時
        let fixed_update_duration = fixed_update_start.elapsed();

        // 性能監控：記錄統計信息
        self.log_performance_stats(
            delta_time,
            main_update_duration,
            fixed_update_duration,
            fixed_updates,
            world,
        );
    }

    /// 獲取固定時間步長
    pub fn fixed_timestep(&self) -> Duration {
        self.fixed_timestep
    }

    /// 設置固定時間步長
    pub fn set_fixed_timestep(&mut self, timestep: Duration) {
        self.fixed_timestep = timestep;
    }

    /// 重置累積時間
    pub fn reset_accumulated_time(&mut self) {
        self.accumulated_time = Duration::ZERO;
    }

    /// 輪替高頻 Bevy `Messages<T>` 雙緩衝區，避免獨立 World 執行期無界累積歷史事件
    fn rotate_message_buffers(world: &mut World) {
        if let Some(mut msgs) = world.get_resource_mut::<Messages<TransformChangedEvent>>() {
            msgs.update();
        }
        if let Some(mut msgs) = world.get_resource_mut::<Messages<DamageEvent>>() {
            msgs.update();
        }
        if let Some(mut msgs) = world.get_resource_mut::<Messages<HealEvent>>() {
            msgs.update();
        }
        if let Some(mut msgs) = world.get_resource_mut::<Messages<EntityDiedEvent>>() {
            msgs.update();
        }
        if let Some(mut msgs) = world.get_resource_mut::<Messages<MonsterAggroEvent>>() {
            msgs.update();
        }
        if let Some(mut msgs) = world.get_resource_mut::<Messages<ItemUsedEvent>>() {
            msgs.update();
        }
    }

    /// 記錄性能統計信息
    fn log_performance_stats(
        &self,
        delta_time: Duration,
        main_update_duration: Duration,
        fixed_update_duration: Duration,
        fixed_updates: u32,
        world: &World,
    ) {
        // 計算性能指標
        let frame_time_ms = delta_time.as_millis();
        let main_update_ms = main_update_duration.as_millis();
        let fixed_update_ms = fixed_update_duration.as_millis();

        // 獲取實體統計
        let entity_count = world.entities().len();

        // 性能警告閾值
        const WARNING_THRESHOLD_MS: u128 = 100; // 100ms警告
        const CRITICAL_THRESHOLD_MS: u128 = 200; // 200ms嚴重

        // 記錄性能統計（每60幀記錄一次，避免日誌過多）
        static FRAME_COUNT: AtomicU32 = AtomicU32::new(0);
        let frame_count = FRAME_COUNT.fetch_add(1, Ordering::Relaxed) + 1;

        if frame_count >= 60 {
            FRAME_COUNT.store(0, Ordering::Relaxed);

            let delta_secs = delta_time.as_secs_f64();
            let fps = if delta_secs > 0.0 {
                1.0 / delta_secs
            } else {
                0.0
            };
            let cpu_usage = if frame_time_ms > 0 {
                ((main_update_ms + fixed_update_ms) as f64 / frame_time_ms as f64) * 100.0
            } else {
                0.0
            };

            debug!(
                "ECS性能統計: 幀率={:.1}fps, 主更新={}ms, 固定更新={}ms(x{}), 實體={}, CPU使用率={:.1}%",
                fps, main_update_ms, fixed_update_ms, fixed_updates, entity_count, cpu_usage
            );

            // 性能警告
            if main_update_ms > CRITICAL_THRESHOLD_MS {
                warn!(
                    "⚠️ ECS主更新耗時過高: {}ms (超過{}ms)",
                    main_update_ms, CRITICAL_THRESHOLD_MS
                );
            } else if main_update_ms > WARNING_THRESHOLD_MS {
                warn!(
                    "⚠️ ECS主更新耗時偏高: {}ms (超過{}ms)",
                    main_update_ms, WARNING_THRESHOLD_MS
                );
            }

            // 固定更新警告
            if fixed_update_ms > 50 {
                warn!("⚠️ ECS固定更新耗時過高: {}ms", fixed_update_ms);
            }
        }

        // 調試級別日誌（每幀記錄，用於詳細調試）
        debug!(
            "ECS幀更新: 幀時間={}ms, 主更新={}ms, 固定更新={}ms, 實體={}",
            frame_time_ms, main_update_ms, fixed_update_ms, entity_count
        );
    }
}

/// `fixed_schedule` 預設為 50ms（20 FPS），每 20 次固定步進對應 1 秒（1 Hz）
const VENDOR_RESTOCK_TICKS_PER_SEC: u8 = 20;

/// 商人補貨系統的 1 Hz 節流包裝：
/// `vendor_restock_system` 的語意為「每次呼叫代表經過 1 秒」，
/// 若直接掛載於 20 FPS 固定排程會以 20 倍速倒數，故以 `Local<u8>` 計數器節流為 1 Hz。
fn vendor_restock_1hz_system(world: &mut World, mut tick_counter: Local<u8>) {
    *tick_counter = tick_counter.saturating_add(1);
    if *tick_counter < VENDOR_RESTOCK_TICKS_PER_SEC {
        return;
    }
    *tick_counter = 0;
    crate::core::ecs::systems::vendor::vendor_restock_system(world);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ecs::systems::vendor::{
        VendorInventoryComponent, VendorPreset, build_buy_list,
    };

    #[test]
    fn test_vendor_restock_throttled_to_1hz_in_fixed_schedule() {
        let mut scheduler = GameScheduler::new();
        assert_eq!(scheduler.fixed_timestep(), Duration::from_millis(50));

        let mut world = World::new();
        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        // 僅保留單一品項並將庫存歸零，模擬已售罄狀態
        inv.for_sale.truncate(1);
        inv.for_sale[0].amount = 0;
        let expected_max = inv.max_stocks[&inv.for_sale[0].item_serial];
        inv.restock_interval_secs = 2;
        inv.restock_timer_secs = 1;

        assert!(build_buy_list(&inv).is_empty(), "售罄後可買清單應為空");
        let vendor_entity = world.spawn(inv).id();

        // 前 19 次固定步進（950ms @ 20 FPS）不應觸發 1 Hz 補貨系統，計時器維持 1
        for _ in 0..19 {
            scheduler.fixed_schedule.run(&mut world);
        }
        let after_19 = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .expect("vendor entity should exist");
        assert_eq!(
            after_19.restock_timer_secs, 1,
            "19 ticks (< 1s) 不應遞減 restock_timer_secs"
        );
        assert_eq!(after_19.for_sale[0].amount, 0);

        // 第 20 次固定步進（滿 1 秒）：timer 1 -> 0（尚未補貨）
        scheduler.fixed_schedule.run(&mut world);
        let after_1s = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .expect("vendor entity should exist");
        assert_eq!(after_1s.restock_timer_secs, 0);
        assert_eq!(after_1s.for_sale[0].amount, 0);

        // 第 21..39 次固定步進（1.95s）：仍不應補貨
        for _ in 0..19 {
            scheduler.fixed_schedule.run(&mut world);
        }
        let after_39 = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .expect("vendor entity should exist");
        assert_eq!(after_39.restock_timer_secs, 0);
        assert_eq!(after_39.for_sale[0].amount, 0);

        // 第 40 次固定步進（滿 2 秒）：timer == 0，觸發補貨並重設 timer=2
        scheduler.fixed_schedule.run(&mut world);
        let after_2s = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .expect("vendor entity should exist");
        assert_eq!(after_2s.for_sale[0].amount, expected_max);
        assert_eq!(after_2s.restock_timer_secs, 2);
        assert_eq!(build_buy_list(after_2s).len(), 1);
    }
}
