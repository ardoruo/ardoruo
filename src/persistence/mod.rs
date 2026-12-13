pub mod account_manager;
#[allow(dead_code)]
pub mod audit_log;
pub mod entity_repository;
pub mod error;
pub mod guild_persistence;
pub mod house_persistence;
pub mod incremental_save;
pub mod migrations;
#[allow(dead_code)]
pub mod ops;
pub mod quest_persistence;
pub mod ship_persistence;
pub mod snapshot_worker;
pub mod sqlite_account_store;
pub mod sqlite_ai_store;
pub mod sqlite_db;
pub mod sqlite_dormant_zone_store;
pub mod sqlite_entity_store;
pub mod sqlite_guild_store;
pub mod sqlite_help_content_store;
pub mod sqlite_help_page_store;
pub mod sqlite_house_store;
pub mod sqlite_quest_store;
pub mod sqlite_ship_store;
pub mod sqlite_stable_store;
pub mod sqlite_static_build_store;
pub mod storage;
pub mod traits;

pub use error::{PersistenceError, PersistenceResult};
pub use guild_persistence::{
    Guild, GuildDiplomacyAction, GuildDiplomacyConfig, GuildDiplomacyKind, GuildDiplomacyPair,
    GuildDiplomacyRecord, GuildDiplomacyRelation, GuildDiplomacyStatus, GuildId, GuildMember,
    GuildMembershipLimit, GuildPermission, GuildPermissions, GuildRank, Guildstone,
};
pub use house_persistence::{
    HouseAccessEntryRecord, HouseAccessRole, HouseComponentKind, HouseComponentRecord,
    HouseLockdownRecord, HouseRecord, HouseSecureRecord,
};
pub use quest_persistence::*;
pub use ship_persistence::{
    PlankSide, ShipComponentKind, ShipComponentRecord, ShipFacing, ShipRecord, ShipSpeed, ShipType,
};
pub use snapshot_worker::{PersistenceWriteCommand, SnapshotPersistenceHandle};
pub use sqlite_account_store::SqliteAccountStore;
pub use sqlite_ai_store::{
    AiConfigScope, NpcAiConfigRecord, NpcPlayerMemoryRecord, PlayerMemoryEntry, PlayerMemorySummary,
    SqliteAiStore,
};
pub use sqlite_db::SqliteDb;
pub use sqlite_dormant_zone_store::{
    DEFAULT_ZONE_PERSISTENCE_QUEUE_CAPACITY, DormantAiControllerSnapshot, DormantChunkKey,
    DormantCombatStatsSnapshot, DormantEntityPayload, DormantEntityRecord,
    DormantFunctionalNpcSnapshot, DormantMonsterAiSnapshot, DormantQuestGiverSnapshot,
    DormantTamableSnapshot, SqliteDormantZoneStore, ZonePersistenceEvent, ZonePersistenceHandle,
};
pub use sqlite_entity_store::SqliteEntityStore;
pub use sqlite_guild_store::SqliteGuildStore;
pub use sqlite_help_content_store::{AnnouncementRecord, ServerNoteRecord, SqliteHelpContentStore};
pub use sqlite_help_page_store::{
    HELP_PAGE_CATEGORIES, HelpPageDraft, HelpPageRecord, HelpPageStatus, SqliteHelpPageStore,
    help_page_category_label_zh, normalize_help_page_category,
};
pub use sqlite_house_store::SqliteHouseStore;
pub use sqlite_quest_store::SqliteQuestStore;
pub use sqlite_ship_store::SqliteShipStore;
pub use sqlite_stable_store::SqliteStableStore;
pub use sqlite_static_build_store::{SqliteStaticBuildStore, StaticBuildingRecord};
pub use storage::{PersistenceStorage, StorageBackend, StorageConfig};
pub use traits::{AccountStore, BoxFuture, EntityStore, QuestStore, StableStore, StabledPetRecord};

#[cfg(test)]
mod contract_tests;
