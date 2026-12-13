-- ArdorUO SQLite 初始 schema（由 live DB 的 .schema 匯出，2026-12-13）
-- 用途：資料庫檔不存在時由啟動期遷移套用；已是版本化腳本，不再把 ardor.sqlite 納入版控。
-- 腳本按檔名排序執行，成功後記錄於 schema_migrations。

CREATE TABLE IF NOT EXISTS accounts (
    username TEXT PRIMARY KEY NOT NULL,
    password_hash TEXT NOT NULL,
    email TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    last_login INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK (status IN ('Active', 'Banned', 'Suspended', 'Inactive')),
    access_level TEXT NOT NULL CHECK (access_level IN ('Player', 'Counselor', 'GameMaster', 'Seer', 'Administrator', 'Owner')),
    ip_addresses_json TEXT NOT NULL DEFAULT '[]',
    failed_attempts INTEGER NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
    last_failed_attempt INTEGER NOT NULL DEFAULT 0,
    session_key TEXT,
    session_expiry INTEGER
);
CREATE TABLE IF NOT EXISTS characters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_username TEXT NOT NULL REFERENCES accounts(username) ON DELETE CASCADE,
    name TEXT NOT NULL,
    entity_id INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_played INTEGER NOT NULL,
    total_play_time INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1))
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_characters_account_active_name
    ON characters (account_username, name)
    WHERE deleted = 0;
CREATE INDEX IF NOT EXISTS idx_characters_account_id
    ON characters (account_username, id);
CREATE INDEX IF NOT EXISTS idx_characters_entity_id
    ON characters (entity_id);
CREATE INDEX IF NOT EXISTS idx_accounts_status
    ON accounts (status);
CREATE TABLE IF NOT EXISTS entities (
    entity_id INTEGER PRIMARY KEY NOT NULL,
    last_modified INTEGER NOT NULL,
    version INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS entity_components (
    entity_id INTEGER NOT NULL REFERENCES entities(entity_id) ON DELETE CASCADE,
    component_name TEXT NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (entity_id, component_name)
);
CREATE INDEX IF NOT EXISTS idx_entities_last_modified
    ON entities (last_modified);
CREATE TABLE IF NOT EXISTS quest_players (
    player_id INTEGER PRIMARY KEY NOT NULL CHECK (player_id >= 0),
    last_save INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS quest_progress (
    player_id INTEGER NOT NULL REFERENCES quest_players(player_id) ON DELETE CASCADE,
    quest_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('NotStarted', 'InProgress', 'Completable', 'Completed', 'Failed', 'Abandoned')),
    progress_json TEXT NOT NULL DEFAULT '{}',
    completed_objectives_json TEXT NOT NULL DEFAULT '[]',
    start_time INTEGER NOT NULL DEFAULT 0,
    completion_time INTEGER,
    failure_time INTEGER,
    abandonment_time INTEGER,
    quest_version INTEGER NOT NULL DEFAULT 1,
    progress_version INTEGER NOT NULL DEFAULT 1,
    custom_data_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (player_id, quest_id)
);
CREATE TABLE IF NOT EXISTS quest_completion_stats (
    player_id INTEGER NOT NULL REFERENCES quest_players(player_id) ON DELETE CASCADE,
    quest_id TEXT NOT NULL,
    completion_count INTEGER NOT NULL DEFAULT 0 CHECK (completion_count >= 0),
    PRIMARY KEY (player_id, quest_id)
);
CREATE TABLE IF NOT EXISTS quest_period_completions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    player_id INTEGER NOT NULL REFERENCES quest_players(player_id) ON DELETE CASCADE,
    period_type TEXT NOT NULL CHECK (period_type IN ('daily', 'weekly')),
    period_key TEXT NOT NULL,
    quest_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_quest_progress_player_status
    ON quest_progress (player_id, status);
CREATE INDEX IF NOT EXISTS idx_quest_progress_quest_id
    ON quest_progress (quest_id);
CREATE INDEX IF NOT EXISTS idx_quest_completion_stats_quest_id
    ON quest_completion_stats (quest_id);
CREATE INDEX IF NOT EXISTS idx_quest_period_completions_player_type_key
    ON quest_period_completions (player_id, period_type, period_key);
CREATE INDEX IF NOT EXISTS idx_quest_period_completions_type_key
    ON quest_period_completions (period_type, period_key);
CREATE TABLE IF NOT EXISTS stabled_pets (
                    pet_id          INTEGER PRIMARY KEY AUTOINCREMENT,
                    owner_serial    INTEGER NOT NULL,
                    name            TEXT NOT NULL,
                    payload_json    TEXT NOT NULL,
                    stabled_at_ms   INTEGER NOT NULL
                );
CREATE INDEX IF NOT EXISTS idx_stabled_pets_owner
                    ON stabled_pets (owner_serial, pet_id);
CREATE TABLE IF NOT EXISTS guilds (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE
        CHECK (length(trim(name)) BETWEEN 1 AND 40),
    abbreviation TEXT NOT NULL CHECK (length(trim(abbreviation)) >= 1),
    leader_serial INTEGER NOT NULL CHECK (leader_serial >= 0),
    member_limit INTEGER NOT NULL CHECK (member_limit > 0)
);
CREATE TABLE IF NOT EXISTS guild_members (
    guild_id INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    player_serial INTEGER NOT NULL CHECK (player_serial >= 0),
    rank INTEGER NOT NULL CHECK (rank BETWEEN 0 AND 4),
    PRIMARY KEY (guild_id, player_serial),
    UNIQUE (player_serial)
);
CREATE TABLE IF NOT EXISTS guild_rank_permissions (
    guild_id INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    rank INTEGER NOT NULL CHECK (rank BETWEEN 0 AND 4),
    permissions INTEGER NOT NULL CHECK (permissions BETWEEN 0 AND 511),
    PRIMARY KEY (guild_id, rank)
);
CREATE TABLE IF NOT EXISTS guildstones (
    item_serial INTEGER PRIMARY KEY NOT NULL CHECK (item_serial >= 0),
    guild_id INTEGER NOT NULL UNIQUE REFERENCES guilds(id) ON DELETE CASCADE,
    map_id INTEGER NOT NULL CHECK (map_id >= 0),
    x INTEGER NOT NULL CHECK (x >= 0),
    y INTEGER NOT NULL CHECK (y >= 0),
    z INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_guild_members_player_serial
    ON guild_members (player_serial);
CREATE TABLE IF NOT EXISTS guild_diplomacy_relations (
    guild_a INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    guild_b INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('War', 'Alliance')),
    status TEXT NOT NULL CHECK (status IN ('Pending', 'Active')),
    initiator_guild_id INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    updated_at INTEGER NOT NULL CHECK (updated_at >= 0),
    expires_at INTEGER CHECK (expires_at IS NULL OR expires_at >= 0),
    PRIMARY KEY (guild_a, guild_b),
    CHECK (guild_a < guild_b)
);
CREATE TABLE IF NOT EXISTS guild_diplomacy_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_a INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    guild_b INTEGER NOT NULL REFERENCES guilds(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('War', 'Alliance')),
    action TEXT NOT NULL CHECK (action IN ('Proposed', 'Accepted', 'Declined', 'Cancelled', 'Terminated', 'Expired')),
    actor_guild_id INTEGER NOT NULL,
    actor_player_serial INTEGER NOT NULL CHECK (actor_player_serial >= 0),
    occurred_at INTEGER NOT NULL CHECK (occurred_at >= 0),
    CHECK (guild_a < guild_b)
);
CREATE INDEX IF NOT EXISTS idx_guild_diplomacy_history_guilds
    ON guild_diplomacy_history (guild_a, guild_b, id DESC);
CREATE TABLE IF NOT EXISTS ships (
    ship_id INTEGER PRIMARY KEY NOT NULL CHECK (ship_id > 0),
    hull_serial INTEGER NOT NULL UNIQUE CHECK (hull_serial >= 0),
    ship_type INTEGER NOT NULL CHECK (ship_type BETWEEN 0 AND 5),
    multi_id INTEGER NOT NULL CHECK (multi_id >= 0),
    facing INTEGER NOT NULL CHECK (facing IN (0, 2, 4, 6)),
    map_id INTEGER NOT NULL CHECK (map_id >= 0),
    x INTEGER NOT NULL CHECK (x >= 0),
    y INTEGER NOT NULL CHECK (y >= 0),
    z INTEGER NOT NULL,
    owner_serial INTEGER NOT NULL CHECK (owner_serial >= 0),
    owner_account_id TEXT,
    co_owners_json TEXT NOT NULL DEFAULT '[]',
    name TEXT NOT NULL,
    anchored INTEGER NOT NULL CHECK (anchored IN (0, 1)),
    speed INTEGER NOT NULL CHECK (speed BETWEEN 0 AND 3),
    target_heading INTEGER NOT NULL CHECK (target_heading IN (0, 2, 4, 6))
);
CREATE TABLE IF NOT EXISTS ship_components (
    ship_id INTEGER NOT NULL REFERENCES ships(ship_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL UNIQUE CHECK (serial >= 0),
    kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 3),
    item_id INTEGER NOT NULL CHECK (item_id >= 0),
    offset_x INTEGER NOT NULL,
    offset_y INTEGER NOT NULL,
    offset_z INTEGER NOT NULL,
    locked INTEGER NOT NULL CHECK (locked IN (0, 1)),
    is_open INTEGER NOT NULL CHECK (is_open IN (0, 1)),
    key_id INTEGER NOT NULL CHECK (key_id >= 0),
    name TEXT NOT NULL,
    PRIMARY KEY (ship_id, serial)
);
CREATE INDEX IF NOT EXISTS idx_ships_owner_serial
    ON ships (owner_serial);
CREATE INDEX IF NOT EXISTS idx_ship_components_ship_id
    ON ship_components (ship_id);
CREATE TABLE IF NOT EXISTS houses (
    house_id INTEGER PRIMARY KEY NOT NULL CHECK (house_id > 0),
    house_serial INTEGER NOT NULL UNIQUE CHECK (house_serial >= 0),
    multi_id INTEGER NOT NULL CHECK (multi_id >= 0),
    half_width INTEGER NOT NULL CHECK (half_width >= 0),
    half_length INTEGER NOT NULL CHECK (half_length >= 0),
    map_id INTEGER NOT NULL CHECK (map_id >= 0),
    x INTEGER NOT NULL CHECK (x >= 0),
    y INTEGER NOT NULL CHECK (y >= 0),
    z INTEGER NOT NULL,
    owner_serial INTEGER NOT NULL CHECK (owner_serial >= 0),
    owner_account_id TEXT,
    name TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS house_components (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL UNIQUE CHECK (serial >= 0),
    kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 4),
    item_id INTEGER NOT NULL CHECK (item_id >= 0),
    offset_x INTEGER NOT NULL,
    offset_y INTEGER NOT NULL,
    offset_z INTEGER NOT NULL,
    blocks_movement INTEGER NOT NULL CHECK (blocks_movement IN (0, 1)),
    closed_item_id INTEGER NOT NULL CHECK (closed_item_id >= 0),
    open_item_id INTEGER NOT NULL CHECK (open_item_id >= 0),
    open_offset_dx INTEGER NOT NULL,
    open_offset_dy INTEGER NOT NULL,
    is_open INTEGER NOT NULL CHECK (is_open IN (0, 1)),
    locked INTEGER NOT NULL CHECK (locked IN (0, 1)),
    lock_id INTEGER NOT NULL CHECK (lock_id >= 0),
    key_id INTEGER NOT NULL CHECK (key_id >= 0),
    name TEXT NOT NULL,
    PRIMARY KEY (house_id, serial)
);
CREATE INDEX IF NOT EXISTS idx_houses_owner_serial
    ON houses (owner_serial);
CREATE INDEX IF NOT EXISTS idx_house_components_house_id
    ON house_components (house_id);
CREATE TABLE IF NOT EXISTS house_access_list (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL CHECK (serial > 0),
    role INTEGER NOT NULL CHECK (role BETWEEN 0 AND 2),
    PRIMARY KEY (house_id, serial)
);
CREATE INDEX IF NOT EXISTS idx_house_access_list_house_id
    ON house_access_list (house_id);
CREATE TABLE IF NOT EXISTS house_lockdowns (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL CHECK (serial > 0),
    locked_by INTEGER NOT NULL CHECK (locked_by >= 0),
    PRIMARY KEY (house_id, serial)
);
CREATE INDEX IF NOT EXISTS idx_house_lockdowns_house_id
    ON house_lockdowns (house_id);
CREATE TABLE IF NOT EXISTS house_secures (
    house_id INTEGER NOT NULL REFERENCES houses(house_id) ON DELETE CASCADE,
    serial INTEGER NOT NULL CHECK (serial > 0),
    owner_serial INTEGER NOT NULL CHECK (owner_serial >= 0),
    PRIMARY KEY (house_id, serial)
);
CREATE INDEX IF NOT EXISTS idx_house_secures_house_id
    ON house_secures (house_id);
CREATE TABLE IF NOT EXISTS server_runtime_config (
                    config_key TEXT PRIMARY KEY NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );
CREATE TABLE IF NOT EXISTS npc_ai_configs (
                    scope        TEXT NOT NULL CHECK (scope IN ('template', 'entity')),
                    target_key   TEXT NOT NULL,
                    config_json  TEXT NOT NULL,
                    updated_at   INTEGER NOT NULL,
                    PRIMARY KEY (scope, target_key)
                );
CREATE INDEX IF NOT EXISTS idx_npc_ai_configs_scope
                    ON npc_ai_configs (scope, target_key);
CREATE TABLE IF NOT EXISTS ai_quota_settings (
                    config_key   TEXT PRIMARY KEY,
                    config_json  TEXT NOT NULL,
                    updated_at   INTEGER NOT NULL
                );
CREATE TABLE IF NOT EXISTS dormant_zone_entities (
    record_id TEXT PRIMARY KEY NOT NULL,
    map_id INTEGER NOT NULL,
    chunk_x INTEGER NOT NULL,
    chunk_y INTEGER NOT NULL,
    spawn_id TEXT,
    entity_name TEXT NOT NULL,
    pos_x REAL NOT NULL,
    pos_y REAL NOT NULL,
    pos_z REAL NOT NULL,
    facing INTEGER NOT NULL,
    body_type INTEGER NOT NULL,
    hue INTEGER NOT NULL,
    notoriety INTEGER NOT NULL,
    hit_points INTEGER NOT NULL,
    max_hit_points INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    hibernated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_dormant_zone_chunk
    ON dormant_zone_entities(map_id, chunk_x, chunk_y);
CREATE TABLE IF NOT EXISTS static_buildings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    map_id INTEGER NOT NULL,
    x INTEGER NOT NULL,
    y INTEGER NOT NULL,
    z INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    hue INTEGER NOT NULL DEFAULT 0,
    amount INTEGER NOT NULL DEFAULT 1,
    direction INTEGER NOT NULL DEFAULT 0,
    name TEXT NOT NULL DEFAULT '',
    region TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT 'lock',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    UNIQUE(map_id, x, y, z, item_id)
);
CREATE INDEX IF NOT EXISTS idx_static_buildings_region
    ON static_buildings(region);
CREATE TABLE IF NOT EXISTS help_pages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_name TEXT NOT NULL DEFAULT '',
    character_name TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT 'general',
    message TEXT NOT NULL DEFAULT '',
    map_id INTEGER NOT NULL DEFAULT 0,
    x INTEGER NOT NULL DEFAULT 0,
    y INTEGER NOT NULL DEFAULT 0,
    z INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'open'
        CHECK (status IN ('open', 'claimed', 'closed')),
    assigned_to TEXT,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_help_pages_status_created
    ON help_pages(status, created_at_ms);
CREATE TABLE IF NOT EXISTS announcements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    priority INTEGER NOT NULL DEFAULT 0,
    published_at_ms INTEGER NOT NULL DEFAULT 0,
    expires_at_ms INTEGER,
    enabled INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_announcements_active
    ON announcements(enabled, priority DESC, published_at_ms DESC);
CREATE TABLE IF NOT EXISTS server_notes (
    key TEXT PRIMARY KEY,
    label TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS ai_model_settings (
                    config_key           TEXT PRIMARY KEY,
                    llm_enabled          INTEGER NOT NULL CHECK (llm_enabled IN (0, 1)),
                    lightgbm_enabled     INTEGER NOT NULL CHECK (lightgbm_enabled IN (0, 1)),
                    llm_endpoint         TEXT NOT NULL DEFAULT '',
                    lightgbm_model_file  TEXT NOT NULL DEFAULT '',
                    updated_at           INTEGER NOT NULL
                );
CREATE TABLE IF NOT EXISTS ai_model_artifacts (
                    model_kind    TEXT PRIMARY KEY CHECK (model_kind IN ('llm', 'lightgbm')),
                    state         TEXT NOT NULL
                        CHECK (state IN ('not_downloaded', 'downloading', 'ready', 'corrupted')),
                    local_path    TEXT,
                    sha256        TEXT,
                    state_detail  TEXT NOT NULL DEFAULT '{}',
                    updated_at    INTEGER NOT NULL
                );
CREATE TABLE IF NOT EXISTS npc_player_memories (
                    npc_key        TEXT NOT NULL,
                    player_serial  INTEGER NOT NULL CHECK (player_serial > 0),
                    relation_score REAL NOT NULL DEFAULT 0.0,
                    summary_json   TEXT NOT NULL DEFAULT '{"entries":[]}',
                    updated_at     INTEGER NOT NULL,
                    PRIMARY KEY (npc_key, player_serial)
                );
CREATE INDEX IF NOT EXISTS idx_npc_player_memories_player
                    ON npc_player_memories (player_serial, npc_key);