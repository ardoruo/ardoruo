//! 事件系統定義
//!
//! 提供 ArdorUO 伺服器的事件驅動架構，用於解耦系統間通信。
//! 使用 Bevy ECS 0.18 的 Observer 模式實現事件處理。

use bevy_ecs::prelude::*;
use std::time::Instant;

#[derive(Event, Message, Debug, Clone)]
pub struct DamageEvent {
    pub source: Entity,
    pub target: Entity,
    pub damage: u16,
    pub damage_type: DamageType,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DamageType {
    #[default]
    Physical,
    Magical,
    Fire,
    Cold,
    Poison,
    Energy,
}

#[derive(Event, Message, Debug, Clone)]
pub struct SkillUsedEvent {
    pub caster: Entity,
    pub skill_id: u16,
    pub skill_name: String,
    pub target: Option<Entity>,
    pub timestamp: Instant,
}

/// 三圍屬性（Str/Dex/Int）成長事件；由技能檢定管線發出，供狀態列與提示系統下發 `0x11` / `0xAE`。
#[derive(Event, Message, Debug, Clone)]
pub struct StatGainedEvent {
    pub entity: Entity,
    pub kind: crate::core::ecs::components::StatKind,
    pub new_value: u16,
    pub timestamp: Instant,
}

/// 施法詠唱完成事件（供後續 T-03-14 目標游標與效果結算串接）
#[derive(Event, Message, Debug, Clone)]
pub struct SpellCastCompletedEvent {
    pub caster: Entity,
    pub spell_id: u16,
    pub target: Option<Entity>,
    pub script_handler: String,
    pub timestamp: Instant,
}

#[derive(Event, Debug, Clone)]
pub struct ItemEquippedEvent {
    pub entity: Entity,
    pub item_entity: Entity,
    pub slot: EquipmentSlot,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquipmentSlot {
    Head,
    Neck,
    Chest,
    Arms,
    Hands,
    Legs,
    Feet,
    Weapon,
    Shield,
    Ring,
    Talisman,
}

#[derive(Event, Message, Debug, Clone)]
pub struct ItemPickedUpEvent {
    pub entity: Entity,
    pub item_entity: Entity,
    pub timestamp: Instant,
}

#[derive(Event, Message, Debug, Clone)]
pub struct DetailedItemPickedUpEvent {
    pub entity: Entity,           // 拾取者實體
    pub item_id: u32,             // 物品ID
    pub quantity: u32,            // 數量
    pub item_entity: Entity,      // 物品實體
    pub location: (u16, u16, u8), // 位置 (x, y, z)
    pub timestamp: Instant,       // 時間戳
}

#[derive(Event, Debug, Clone)]
pub struct ItemDroppedEvent {
    pub entity: Entity,
    pub item_entity: Entity,
    pub position: (f32, f32),
    pub timestamp: Instant,
}

/// 玩家雙擊／使用物品（由 `0x06` 封包經橋接器產生，供任務觸發等系統消費）
#[derive(Event, Message, Debug, Clone)]
pub struct ItemUsedEvent {
    pub entity: Entity,
    pub item_entity: Entity,
    pub item_id: u32,
    pub timestamp: Instant,
}

/// 任務完成事件（由任務整合系統發出，供獎勵發放系統消費）
///
/// `player_id` 與任務系統一致，為玩家 `Entity::to_bits() as u32`。
#[derive(Event, Message, Debug, Clone)]
pub struct QuestCompletedEvent {
    pub player_id: u32,
    pub quest_id: String,
}

#[derive(Event, Message, Debug, Clone)]
pub struct InventoryChangedEvent {
    pub entity: Entity,
    pub change_type: InventoryChangeType,
    pub item_entity: Option<Entity>,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryChangeType {
    ItemAdded,
    ItemRemoved,
    ItemMoved,
    WeightChanged,
    CapacityChanged,
}

#[derive(Event, Debug, Clone)]
pub struct CombatStartedEvent {
    pub attacker: Entity,
    pub defender: Entity,
    pub timestamp: Instant,
}

#[derive(Event, Debug, Clone)]
pub struct CombatEndedEvent {
    pub entity1: Entity,
    pub entity2: Entity,
    pub winner: Option<Entity>,
    pub timestamp: Instant,
}

#[derive(Event, Message, Debug, Clone)]
pub struct EntityDiedEvent {
    pub entity: Entity,
    pub killer: Option<Entity>,
    pub timestamp: Instant,
}

/// 怪物受擊仇恨觸發事件（`T-02-04`）
///
/// 當非玩家怪物受到有效傷害且仍存活時發射，通知怪物 AI 將仇恨目標切換至攻擊者。
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonsterAggroEvent {
    pub monster: Entity,
    pub attacker: Entity,
    pub damage: u16,
    pub timestamp: Instant,
}

#[derive(Event, Message, Debug, Clone)]
pub struct PvPCombatEvent {
    pub attacker: Entity,
    pub target: Entity,
    pub damage: u16,
    pub is_kill: bool,
    pub timestamp: Instant,
}

/// 主動冒犯／違法行為類型（供善惡名聲系統 `T-02-10` 判定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OffensiveActionKind {
    /// 物理或武器攻擊（含揮空與命中）。
    Attack,
    /// 偷竊行為（Stealing）。
    Stealing,
    /// 負面施法（Harmful Spell）。
    HarmfulSpell,
}

/// 主動冒犯／違法行為事件（`T-02-10`）。
///
/// 當玩家對目標發起主動攻擊、偷竊或負面施法時發射，供善惡名聲系統判定是否觸發犯罪狀態（灰名）。
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OffensiveActionEvent {
    pub actor: Entity,
    pub target: Entity,
    pub kind: OffensiveActionKind,
    pub timestamp: Instant,
}

#[derive(Event, Message, Debug, Clone)]
pub struct TransformChangedEvent {
    pub entity: Entity,
    pub old_position: (f32, f32, u8),
    pub new_position: (f32, f32, u8),
    pub old_rotation: f32,
    pub new_rotation: f32,
    pub timestamp: Instant,
}

#[derive(Event, Message, Debug, Clone)]
pub struct EntityChangedEvent {
    pub entity: Entity,
    pub change_type: EntityChangeType,
    pub component_types: Vec<String>,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityChangeType {
    ComponentAdded,
    ComponentRemoved,
    ComponentChanged,
    EntityCreated,
    EntityDeleted,
}

#[derive(Event, Message, Debug, Clone)]
pub struct EntityDeletedEvent {
    pub entity: Entity,
    pub reason: EntityDeletionReason,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityDeletionReason {
    PlayerLogout,
    ItemDestroyed,
    MonsterKilled,
    Cleanup,
    AdminAction,
}

#[derive(Event, Message, Debug, Clone)]
pub struct PersistenceErrorEvent {
    pub entity: Option<Entity>,
    pub error_type: PersistenceErrorType,
    pub error_message: String,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistenceErrorType {
    SaveFailed,
    LoadFailed,
    SerializationError,
    DeserializationError,
    DatabaseError,
    NetworkError,
}

#[derive(Event, Message, Debug, Clone)]
pub struct HealEvent {
    pub healer: Entity,
    pub target: Entity,
    pub amount: u16,
    pub timestamp: Instant,
}

/// 玩家復活完成事件（供八大美德與統計系統消費）。
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerResurrectedEvent {
    pub target: Entity,
    pub helper: Option<Entity>,
    pub is_shrine: bool,
    pub timestamp: Instant,
}

/// Fame／Karma 變更原因分類（供美德系統 `T-03-39` 連動判斷）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FameKarmaChangeReason {
    Kill,
    Crime,
    Murder,
    Death,
    Quest,
    Other,
}

/// Fame／Karma 變更事件（`T-02-10`, `T-02-11`, `T-03-39`）。
#[derive(Event, Message, Debug, Clone, Copy, PartialEq, Eq)]
pub struct FameKarmaChangedEvent {
    pub entity: Entity,
    pub fame_delta: i32,
    pub karma_delta: i32,
    pub new_fame: i32,
    pub new_karma: i32,
    pub reason: FameKarmaChangeReason,
    pub timestamp: Instant,
}

#[derive(Event, Debug, Clone)]
pub struct BuffAppliedEvent {
    pub applier: Entity,
    pub target: Entity,
    pub buff_type: BuffType,
    pub amount: i16,
    pub duration_seconds: u32,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuffType {
    Strength,
    Dexterity,
    Intelligence,
    HitPoints,
    Mana,
    Stamina,
    PhysicalResistance,
    MagicalResistance,
    Speed,
    Damage,
    Defense,
    Custom(u16),
}

#[derive(Event, Debug, Clone)]
pub struct AIPerceptionEvent {
    pub perceiver: Entity,
    pub perceived: Entity,
    pub perception_type: PerceptionType,
    pub timestamp: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerceptionType {
    Sight,
    Sound,
    Combat,
    Movement,
    Item,
}

#[derive(Component, Debug, Clone)]
pub struct EventListener {
    pub event_types: Vec<EventType>,
    pub last_processed: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventType {
    Damage,
    SkillUsed,
    ItemEquipped,
    ItemPickedUp,
    DetailedItemPickedUp,
    ItemDropped,
    InventoryChanged,
    CombatStarted,
    CombatEnded,
    EntityDied,
    EntityRespawned,
    AIPerception,
    TransformChanged,
    EntityChanged,
    EntityDeleted,
    PersistenceError,
}

impl EventListener {
    pub fn new(event_types: Vec<EventType>) -> Self {
        Self {
            event_types,
            last_processed: Instant::now(),
        }
    }

    pub fn listens_to(&self, event_type: EventType) -> bool {
        self.event_types.contains(&event_type)
    }
}

pub fn register_event_observers(world: &mut World) {
    world.add_observer(on_damage_event);
    world.add_observer(on_combat_started_event);
    world.add_observer(on_entity_died_event);
    world.add_observer(on_entity_changed_event);
    world.add_observer(on_entity_deleted_event);
    world.add_observer(on_persistence_error_event);
}

fn on_damage_event(trigger: On<DamageEvent>) {
    let event = trigger.event();
    tracing::debug!(
        "[EVENT] Damage: {:?} -> {:?} ({} {:?} damage)",
        event.source,
        event.target,
        event.damage,
        event.damage_type
    );
}

fn on_combat_started_event(trigger: On<CombatStartedEvent>) {
    let event = trigger.event();
    tracing::debug!(
        "[EVENT] Combat Started: {:?} vs {:?}",
        event.attacker,
        event.defender
    );
}

fn on_entity_died_event(trigger: On<EntityDiedEvent>) {
    let event = trigger.event();
    tracing::debug!(
        "[EVENT] Entity Died: {:?}, killer: {:?}",
        event.entity,
        event.killer
    );
}

fn on_entity_changed_event(trigger: On<EntityChangedEvent>) {
    let event = trigger.event();
    tracing::debug!(
        "[EVENT] Entity Changed: {:?}, type: {:?}, components: {:?}",
        event.entity,
        event.change_type,
        event.component_types
    );
}

fn on_entity_deleted_event(trigger: On<EntityDeletedEvent>) {
    let event = trigger.event();
    tracing::debug!(
        "[EVENT] Entity Deleted: {:?}, reason: {:?}",
        event.entity,
        event.reason
    );
}

fn on_persistence_error_event(trigger: On<PersistenceErrorEvent>) {
    let event = trigger.event();
    tracing::error!(
        "[EVENT] Persistence Error: entity: {:?}, type: {:?}, message: {}",
        event.entity,
        event.error_type,
        event.error_message
    );
}
