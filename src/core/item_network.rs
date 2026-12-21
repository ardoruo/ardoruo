//! 物品／背包網路命令處理（雙擊 `0x06`、拾取 `0x07`、放下 `0x08`、穿戴 `0x13`）
//!
//! 架構邊界：本模組僅在 ECS 世界（`&mut World`）內被 [`crate::core::network_bridge`] 呼叫，
//! 不持有任何網路 Socket 或跨 `.await` 的鎖；所有回傳封包皆經 [`EcsNetworkBridge`] 的有界通道送出。
//!
//! 物品位置狀態機（[`ItemLocation`]）：`Ground` ⇄ `Carried`（游標上） ⇄ `Backpack` / `Equipped`。
//! 拾取（lift）將物品移至 `Carried` 並記錄來源（[`CarriedItem`]）；放下（drop）依目標轉為
//! `Ground` 或 `Backpack`（拖曳至角色／紙娃娃時自動轉入該玩家背包），失敗則回彈到來源並送出 `0x27`。
//! 僅「從地面拾起並放入自己背包」會發出任務用的拾取事件，避免背包內搬移或脫裝入包被重複計數。

use bevy_ecs::message::{MessageReader, Messages};
use bevy_ecs::prelude::*;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;
use tracing::{debug, info, warn};

use crate::core::ecs::components::{
    CharacterAppearance, Item, LootType, Mobile, PersistedBackpackItem, PersistedEquippedItem,
    PersistedPlayerItems, Player, SyncedVendorShopEntry, SyncedVendorShopItemSnapshot, Tag,
    Transform, VendorBuyItem, VendorShopContainers, VendorShopSyncState, profession,
    world_item_light,
};
use crate::core::ecs::events::{
    DetailedItemPickedUpEvent, EntityDiedEvent, ItemPickedUpEvent, ItemUsedEvent,
};
use crate::core::ecs::systems::alchemy::{begin_alchemy, is_alchemy_tool_item_id};
#[path = "ecs/systems/inscription.rs"]
pub mod inscription;
use self::inscription::{
    ITEM_ID_RUNEBOOK, begin_inscription, is_inscription_tool_item_id,
    necro_scroll_item_id_to_spell_id,
};
use crate::core::ecs::systems::blacksmithy::{begin_blacksmithy, is_smith_tool_item_id};
use crate::core::ecs::systems::bowcraft::{begin_bowcraft, is_bowcraft_tool_item_id};
use crate::core::ecs::systems::carpentry::{begin_carpentry, is_carpentry_tool_item_id};
use crate::core::ecs::systems::cooking::begin_cooking;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::housing::{
    HouseDeedComponent, HousePlacementError, begin_house_placement, cancel_house_placement,
    update_house_placement_preview,
};
use crate::core::ecs::systems::housing_access::{house_id_for_sign, send_house_sign_info};
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::item::OnGround;
use crate::core::ecs::systems::persistence_system::PersistenceSystem;
use crate::core::ecs::systems::mining::{begin_mining, is_mining_tool_item_id, is_ore_item_id};
use crate::core::ecs::systems::ship::{
    ShipDeedComponent, ShipPlacementError, ShipPlacementRequest, ShipPlankComponent,
    place_ship_from_deed,
};
use crate::core::ecs::systems::ship_plank::{ShipPlankError, use_ship_plank};
use crate::core::ecs::systems::skill::fishing::{begin_fishing, is_fishing_pole_item_id};
use crate::core::ecs::systems::skill::lockpicking::{begin_lockpicking, is_lockpick_item_id};
use crate::core::ecs::systems::skill::lumberjacking::{begin_lumberjacking, is_axe_item_id};
use crate::core::ecs::systems::skinning_shearing::{
    begin_shearing, begin_skinning, is_blade_skinning_tool_item_id, is_shearing_tool_item_id,
};
use crate::core::ecs::systems::smelting::begin_smelting;
use crate::core::ecs::systems::spellbook::{SpellbookComponent, SpellbookType};
use crate::core::ecs::systems::stone_glass::{
    begin_glassblowing, begin_masonry, is_glassblowing_tool_item_id, is_masonry_tool_item_id,
};
use crate::core::ecs::systems::tailoring::{begin_tailoring, is_usable_sewing_kit};
use crate::core::ecs::systems::treasure_map::{
    TreasureDecodeOutcome, TreasureMapComponent, TreasureMapError, decode_treasure_map,
};
use crate::core::ecs::systems::vendor::{
    VendorInventoryComponent, VendorShopCleanupReport, cleanup_vendor_shop_containers,
    collect_active_shop_layer_items, ensure_vendor_shop_containers, is_eligible_vendor_entity,
    is_vendor_shop_layers_complete, is_vendor_tradeable,
};
use crate::core::ecs::systems::world_objects::{
    DOOR_MSG_LOCKED, DoorComponent, DoorToggleError, MoongateComponent, MoongateError,
    send_sys_message, toggle_door, use_moongate_double_click,
};
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::network_bridge::{
    DEFAULT_AOI_VIEW_RADIUS, EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance,
    build_item_opl_packet, is_within_aoi,
};
use crate::core::sound::{build_raw_sound_packet, creature_death_sound};
use crate::core::target_cursor::{
    TargetCursorCallback, TargetCursorFlag, TargetCursorType, TargetSelection,
    send_target_cursor_in_world,
};
use crate::network::codec::{
    ContainerItemInfo, DROP_TO_GROUND, EquippedItemInfo, UoPacket, VendorBuyEntry,
};
use crate::network::packets::server::CorpseClothingPacket;

/// 玩家可互動（拾取／放下／使用）的最大 Chebyshev 距離
pub const ITEM_REACH: i32 = 2;
/// 背包容器 gump 編號
pub const BACKPACK_GUMP_ID: u16 = 0x003C;
/// 屍體容器 gump 編號（ClassicUO / ServUO 標準屍體介面）
pub const CORPSE_GUMP_ID: u16 = 0x0009;
/// `[待確認規格]` 銀行箱容器 gump 編號（ServUO / ClassicUO `7.0.102.3` 常見為 `0x0049` 或 `0x004A`）
pub const BANK_BOX_GUMP_ID: u16 = 0x0049;
/// 商人購買視窗 gump 編號（ServUO / ClassicUO `0x24 DisplayBuyList` 標準值 `0x0030`）
pub const VENDOR_BUY_GUMP_ID: u16 = 0x0030;
/// `[待確認規格]` 銀行箱物品圖形編號（`0x0E7C` 銀色寶箱）
pub const ITEM_ID_BANK_BOX: u16 = 0x0E7C;
/// `[待確認規格]` 銀行箱預設最大件數上限
pub const BANK_BOX_MAX_ITEMS: u16 = 125;
/// `[待確認規格]` 銀行箱預設最大負重上限（ServUO 預設不限重或由伺服器配置）
pub const BANK_BOX_MAX_WEIGHT: u16 = 1600;
/// 告示牌／墓碑 Gump 編號
pub const SIGN_GUMP_ID: u32 = 0x0045;
/// 銀行員 NPC 的語音與互動服務範圍（Chebyshev 格數）
pub const BANKER_RANGE: i32 = 8;
/// 商人 NPC 的語音與互動服務範圍（Chebyshev 格數）
pub const VENDOR_RANGE: i32 = 8;
/// 銀行支票物品圖形（卷軸外觀 `0x14F0`）
pub const ITEM_ID_BANK_CHECK: u16 = 0x14F0;
/// 銀行支票色調（金色 `0x0034`）
pub const BANK_CHECK_HUE: u16 = 0x0034;
/// 單張銀行支票面額上限
pub const MAX_BANK_CHECK_AMOUNT: u64 = 1_000_000;
/// 單一金幣堆疊上限（對齊 [`crate::core::ecs::systems::inventory::Stackable`]）
pub const MAX_GOLD_STACK_AMOUNT: u16 = 60_000;
/// 紙娃娃戰鬥模式旗標 (`0x01`)
pub const PAPERDOLL_FLAG_WAR_MODE: u8 = 0x01;
/// 紙娃娃允許調整裝備旗標 (`0x02`)
pub const PAPERDOLL_FLAG_CAN_ALTER: u8 = 0x02;

/// UO 裝備穿戴層級常數
pub mod layer {
    pub const ONE_HANDED: u8 = 0x01;
    pub const TWO_HANDED: u8 = 0x02;
    pub const SHOES: u8 = 0x03;
    pub const PANTS: u8 = 0x04;
    pub const SHIRT: u8 = 0x05;
    pub const HELM: u8 = 0x06;
    pub const GLOVES: u8 = 0x07;
    pub const RING: u8 = 0x08;
    pub const TALISMAN: u8 = 0x09;
    pub const NECK: u8 = 0x0A;
    pub const HAIR: u8 = 0x0B;
    pub const WAIST: u8 = 0x0C;
    pub const INNER_TORSO: u8 = 0x0D;
    pub const BRACELET: u8 = 0x0E;
    pub const FACE: u8 = 0x0F;
    pub const FACIAL_HAIR: u8 = 0x10;
    pub const MIDDLE_TORSO: u8 = 0x11;
    pub const EARRINGS: u8 = 0x12;
    pub const ARMS: u8 = 0x13;
    pub const CLOAK: u8 = 0x14;
    pub const BACKPACK: u8 = 0x15;
    pub const OUTER_TORSO: u8 = 0x16;
    pub const OUTER_LEGS: u8 = 0x17;
    pub const INNER_LEGS: u8 = 0x18;
    /// 對應 client `ShopBuyRestock` 層（`0x1A`）；僅補註解、保留識別名 `SHOP_BUY` 與原值不變
    pub const SHOP_BUY: u8 = 0x1A;
    /// 對應 client `ShopBuy` 層（`0x1B`）；僅補註解、保留識別名 `SHOP_BUY_RESTOCK` 與原值不變
    pub const SHOP_BUY_RESTOCK: u8 = 0x1B;
    pub const BANK_BOX: u8 = 0x1D;
}

/// 判斷層位是否為死亡時永不掉落的基礎保留層位（背包、頭髮、鬍鬚、銀行箱）
#[inline]
pub fn is_protected_equipment_layer(equip_layer: u8) -> bool {
    matches!(
        equip_layer,
        layer::BACKPACK | layer::HAIR | layer::FACIAL_HAIR | layer::BANK_BOX
    )
}

/// 判斷層位是否允許玩家穿戴／卸下裝備
pub fn is_equippable_layer(equip_layer: u8) -> bool {
    (0x01..=0x18).contains(&equip_layer)
        && !matches!(
            equip_layer,
            layer::BACKPACK | layer::HAIR | layer::FACIAL_HAIR
        )
}

fn is_non_wearable_item_id(item_id: u16) -> bool {
    matches!(item_id, ITEM_ID_BACKPACK | ITEM_ID_GOLD | ITEM_ID_BANDAGE)
}

fn is_clothing_layer(equip_layer: u8) -> bool {
    matches!(
        equip_layer,
        layer::SHIRT
            | layer::PANTS
            | layer::OUTER_LEGS
            | layer::SHOES
            | layer::OUTER_TORSO
            | layer::HAIR
            | layer::FACIAL_HAIR
    )
}

/// 判定物品是否為初始衣物或純外觀類物品（襯衫、長褲、裙、鞋、長袍、髮型／鬍鬚），此類物品不寫入耐久。
pub fn is_clothing_or_cosmetic_item_id(item_id: u16) -> bool {
    if let Some(equip_layer) = infer_equip_layer(item_id)
        && is_clothing_layer(equip_layer)
    {
        return crate::core::ecs::systems::combat::build_weapon_stats_for_item_id(
            item_id,
            equip_layer,
        )
        .is_none()
            && crate::core::ecs::systems::combat::infer_armor_resistances_from_item_id(
                item_id,
                equip_layer,
            )
            .physical
                <= 1;
    }
    matches!(
        item_id,
        ITEM_ID_SHIRT | ITEM_ID_LONG_PANTS | ITEM_ID_SKIRT | ITEM_ID_SHOES | ITEM_ID_ROBE
    )
}

/// 依已知物品圖形編號推導預設裝備層位（供 `0x08` 拖曳至角色本體時判斷）
pub fn infer_equip_layer(item_id: u16) -> Option<u8> {
    match item_id {
        ITEM_ID_SHOES | 0x170B | 0x170D | 0x1711 => Some(layer::SHOES),
        ITEM_ID_LONG_PANTS | 0x152E => Some(layer::PANTS),
        ITEM_ID_SKIRT | 0x1537 => Some(layer::OUTER_LEGS),
        ITEM_ID_SHIRT | 0x1EFD | 0x1F7B => Some(layer::SHIRT),
        ITEM_ID_ROBE | 0x1F01 | 0x1F9F | 0x1FA1 | 0x1FFD => Some(layer::OUTER_TORSO),
        // SA-07 Gargish 披風（Wing Armor，ServUO Layer.Cloak）
        0x1515 | 0x457E => Some(layer::CLOAK),
        0x153B | 0x153D => Some(layer::WAIST),
        0x1713..=0x171C => Some(layer::HELM),
        ITEM_ID_DAGGER | ITEM_ID_SPELLBOOK => Some(layer::ONE_HANDED),
        // 單手武器（匕首／短劍／單手劍／單手錘／單手斧／投擲）
        0x0F51
        | 0x0F52
        | 0x1400
        | 0x1401
        | 0x0F5E..=0x0F60
        | 0x0F5C
        // 0x0F5D = Mace（對照 ServUO Mace.cs Flipable(0xF5C,0x0F5D)），單手，保留 ONE_HANDED
        | 0x0F5D
        | 0x0F43
        // [待確認規格] 0x13B9 (Viking Sword) 與 0x13FF (Katana)：種子清單列雙手劍族，
        // 但本庫 combat.rs 以 layer=1 測試 0x13B9 且既有測試斷言 0x13FF 為 ONE_HANDED，保留現值。
        | 0x13B5..=0x13BA
        | 0x13FE
        | 0x13FF
        | 0x1440
        | 0x1441
        | 0x1406
        | 0x1407
        | 0x143A..=0x143D
        | 0x0F4D
        | 0x0F4E
        | 0x27AE
        | 0x27A3
        | 0x27A4
        | 0x27A8
        | 0x27AB
        | 0x27AD
        | 0x27AF
        // SA-07 Gargish 單手武器（BloodBlade/GargishDagger/SoulGlaive/GlassSword/Cleaver/ButcherKnife/Katana/Kryss/WarFork/Maul/BoneHarvester/Lance）
        | 0x08FE
        | 0x0902
        | 0x090A
        | 0x090C
        | 0x48AE
        | 0x48B6
        | 0x48BA
        | 0x48BC
        | 0x48BE
        | 0x48C2
        | 0x48C6
        | 0x48CA => Some(layer::ONE_HANDED),
        // 雙手武器（弓／弩／長劍／長矛／戰戟／雙手斧／雙手錘／戰鎚／法杖）與盾牌
        // [待確認規格] 0x13B1 / 0x0F4F / 0x0F50：種子清單列 ONE_HANDED，但本庫 combat.rs
        // 定義為 Bow/Crossbow 且以 layer=2 測試（經典 UO 為雙手），保留現值 TWO_HANDED。
        0x13B1
        | 0x13B2
        | 0x0F4F
        | 0x0F50
        | 0x13FC
        | 0x13FD
        | 0x26C2
        | 0x26C3
        | 0x0F61
        | 0x0F62
        | 0x0F63
        | 0x0F44
        // 0x1402/0x1403 = Short Spear（對照 ServUO ShortSpear.cs Flipable(0x1403,0x1402)），雙手 Fencing，保留 TWO_HANDED
        | 0x1402
        | 0x1403
        | 0x143E
        | 0x143F
        | 0x26BA..=0x26C1
        | 0x26CE..=0x26D0
        | 0x0F45..=0x0F4C
        | 0x13FA
        | 0x13FB
        | 0x1438
        | 0x1439
        | 0x1442
        | 0x1443
        // 0x13AF/0x13B0 = War Axe（對照 ServUO WarAxe.cs Flipable(0x13B0,0x13AF)），
        // 雙手 Two-Handed Fighting，保留 TWO_HANDED
        | 0x13AF
        | 0x13B0
        | 0x13B4
        | 0x0DF0
        | 0x0DF1
        | 0x0E89
        | 0x0E8A
        | 0x13F8
        | 0x13F9
        | 0x1B72..=0x1B7B
        | 0x1BC3..=0x1BC5
        | 0x27A2
        | 0x27A5
        | 0x27A7
        | 0x27A9
        // SA-07 Gargish 雙手武器（DualShortAxes/Talwar/BattleAxe/Axe/Bardiche/GnarledStaff/WarHammer/Scythe/Pike/Tessen/Tekagi/Daisho）
        | 0x08FD
        | 0x0908
        | 0x48B0
        | 0x48B2
        | 0x48B4
        | 0x48B8
        | 0x48C0
        | 0x48C4
        | 0x48C8
        | 0x48CC
        | 0x48CE
        | 0x48D0
        // SA-07 Gargish 盾牌（Kite/Chaos/Order Shield，比照既有盾牌 0x1B72..=0x1B7B 歸 TWO_HANDED）
        | 0x4201
        | 0x4228
        | 0x422A => Some(layer::TWO_HANDED),
        // 護甲：頭盔／護頸／護手／護臂／胸甲／腿甲
        0x13BB
        | 0x13C0
        | 0x1408..=0x140F
        | 0x1412
        | 0x1419
        | 0x1451
        | 0x1456
        | 0x1DB9
        | 0x1DBA => Some(layer::HELM),
        // SA-07 Gargish 頸飾（Necklace 0x4210，ServUO Layer.Neck）
        0x13C7 | 0x13D6 | 0x1413 | 0x4210 => Some(layer::NECK),
        // SA-07 Gargish 飾品（Bracelet 0x4211 / Ring 0x4212 / Earrings 0x4213）
        0x4211 => Some(layer::BRACELET),
        0x4212 => Some(layer::RING),
        0x4213 => Some(layer::EARRINGS),
        // SA-07 Gargish 戰裙（Stone/Plate/Leather Kilt，ServUO Layer.Gloves）
        0x13C6
        | 0x13D5
        | 0x13EB
        | 0x13F2
        | 0x1414
        | 0x1418
        | 0x1450
        | 0x1455
        | 0x0288
        | 0x030C
        | 0x0311 => Some(layer::GLOVES),
        // SA-07 Gargish 護臂（Stone/Leather/Plate Arms，ServUO Layer.Arms）
        0x13C5 | 0x13CD | 0x13D4 | 0x13DC | 0x13EE | 0x13EF | 0x1410 | 0x1417 | 0x144E
        | 0x1453 | 0x0284 | 0x0302 | 0x0308 => Some(layer::ARMS),
        0x13BF
        | 0x13C4
        | 0x13CC
        | 0x13D3
        | 0x13DB
        | 0x13E2
        | 0x13EC
        | 0x13ED
        | 0x1415
        | 0x1416
        | 0x144F
        | 0x1454
        | 0x1C00..=0x1C0D
        // SA-07 Gargish 胸甲（Stone/Leather/Plate Chest、Cloth Armor，ServUO Layer.InnerTorso）
        | 0x0286
        | 0x0304
        | 0x030A
        | 0x0406 => Some(layer::INNER_TORSO),
        0x13BE
        | 0x13C3
        | 0x13CB
        | 0x13D2
        | 0x13DA
        | 0x13E1
        | 0x13F0
        | 0x13F1
        | 0x1411
        | 0x141A
        | 0x1452
        | 0x1457
        // SA-07 Gargish 護腿（Stone/Leather/Plate Legs，ServUO Layer.Pants）
        | 0x028A
        | 0x0305
        | 0x030E => Some(layer::PANTS),
        _ => None,
    }
}

fn resolve_equipment_stats(
    item_id: u16,
    layer_hint: Option<u8>,
) -> (
    Option<crate::core::ecs::systems::item::WeaponStats>,
    Option<crate::core::ecs::systems::item::ArmorStats>,
    Option<crate::core::ecs::systems::combat::ElementalResistances>,
) {
    if is_clothing_or_cosmetic_item_id(item_id) {
        return (None, None, None);
    }
    let Some(equip_layer) = layer_hint.or_else(|| infer_equip_layer(item_id)) else {
        return (None, None, None);
    };
    let weapon_stats =
        crate::core::ecs::systems::combat::build_weapon_stats_for_item_id(item_id, equip_layer);
    let armor_stats =
        crate::core::ecs::systems::combat::build_armor_stats_for_item_id(item_id, equip_layer);
    let elem = if armor_stats.is_some()
        || crate::core::ecs::systems::combat::is_shield_item_id(item_id)
        || equip_layer == layer::NECK
    {
        let inferred = crate::core::ecs::systems::combat::infer_armor_resistances_from_item_id(
            item_id,
            equip_layer,
        );
        if inferred != crate::core::ecs::systems::combat::ElementalResistances::default() {
            Some(inferred)
        } else {
            None
        }
    } else {
        None
    };
    (weapon_stats, armor_stats, elem)
}

/// 依 `item_id` 與選用層位提示補齊裝備實體缺失的 [`WeaponStats`]、[`ArmorStats`] 與 [`ElementalResistances`]（不覆寫既有元件）。
pub(crate) fn attach_equipment_stats_if_missing(
    world: &mut World,
    entity: Entity,
    item_id: u16,
    layer_hint: Option<u8>,
) {
    let (weapon_stats_opt, armor_stats_opt, elem_opt) =
        resolve_equipment_stats(item_id, layer_hint);
    if let Some(weapon_stats) = weapon_stats_opt
        && world
            .get::<crate::core::ecs::systems::item::WeaponStats>(entity)
            .is_none()
    {
        world.entity_mut(entity).insert(weapon_stats);
    }
    if let Some(armor_stats) = armor_stats_opt
        && world
            .get::<crate::core::ecs::systems::item::ArmorStats>(entity)
            .is_none()
    {
        world.entity_mut(entity).insert(armor_stats);
    }
    if let Some(elem) = elem_opt
        && world
            .get::<crate::core::ecs::systems::combat::ElementalResistances>(entity)
            .is_none()
    {
        world.entity_mut(entity).insert(elem);
    }
}

fn insert_equipment_stats_on_commands(
    entity_cmds: &mut EntityCommands<'_>,
    item_id: u16,
    layer_hint: Option<u8>,
) {
    let (weapon_stats_opt, armor_stats_opt, elem_opt) =
        resolve_equipment_stats(item_id, layer_hint);
    if let Some(weapon_stats) = weapon_stats_opt {
        entity_cmds.insert(weapon_stats);
    }
    if let Some(armor_stats) = armor_stats_opt {
        entity_cmds.insert(armor_stats);
    }
    if let Some(elem) = elem_opt {
        entity_cmds.insert(elem);
    }
}

/// 依 `item_id` 回填缺失的物品預設最大耐久（3A 規則：配方優先、工具 50、穿戴 100 兜底）。
pub fn apply_item_defaults(item: &mut Item) {
    if item.max_durability == 0 {
        let max_durability =
            crate::core::ecs::systems::vendor::resolve_item_max_durability(item.item_id);
        if max_durability > 0 {
            item.durability = max_durability;
            item.max_durability = max_durability;
        }
    }
}

/// 既有物品實體的集中預設同步入口（唯一實作點）：
/// 1. 耐久（`apply_item_defaults`：配方優先、工具 50、穿戴 100 兜底）；
/// 2. `WeaponStats`（含 R8 `weapon_type`/`range` 映射與 R9 盾牌排除）；
/// 3. `ArmorStats`（僅 OPL 顯示）與 `ElementalResistances`。
pub fn sync_item_entity_defaults(world: &mut World, entity: Entity, layer_hint: Option<u8>) {
    let skip_durability = matches!(layer_hint, Some(layer::HAIR | layer::FACIAL_HAIR));
    let Some(item_id) = world.get_mut::<Item>(entity).map(|mut item| {
        if !skip_durability {
            apply_item_defaults(&mut item);
        }
        item.item_id
    }) else {
        return;
    };
    attach_equipment_stats_if_missing(world, entity, item_id, layer_hint);
}

/// 建立物品實體並一次回填預設耐久、`WeaponStats`（含 `weapon_type`/`range`）與 `ArmorStats`/`ElementalResistances`。
pub fn spawn_item_with_defaults(
    world: &mut World,
    mut item: Item,
    layer_hint: Option<u8>,
) -> Entity {
    if !matches!(layer_hint, Some(layer::HAIR | layer::FACIAL_HAIR)) {
        apply_item_defaults(&mut item);
    }
    let item_id = item.item_id;
    let entity = world.spawn(item).id();
    attach_equipment_stats_if_missing(world, entity, item_id, layer_hint);
    entity
}

/// 預設背包圖形編號
pub const ITEM_ID_BACKPACK: u16 = 0x0E75;
/// 商人購買層容器（Layer `0x1A`／`0x1B`）固定圖形編號（`0x0E75` Backpack）。
///
/// 依 ClassicUO 硬不變量不得使用 `0x2AF8`（避免觸發 `SortContents(x)`），
/// 改以 `0x0E75` 搭配 `0x25 AddToContainer` 逆序插入與 `0x74` 價格陣列鏡像配對。
pub const ITEM_ID_VENDOR_SHOP_CONTAINER: u16 = 0x0E75;
/// 初始襯衫圖形編號
pub const ITEM_ID_SHIRT: u16 = 0x1517;
/// 初始長袍圖形編號
pub const ITEM_ID_ROBE: u16 = 0x1F03;
/// 初始長褲圖形編號
pub const ITEM_ID_LONG_PANTS: u16 = 0x1539;
/// 初始長裙圖形編號
pub const ITEM_ID_SKIRT: u16 = 0x1516;
/// 初始鞋子圖形編號
pub const ITEM_ID_SHOES: u16 = 0x170F;
/// 初始匕首圖形編號
pub const ITEM_ID_DAGGER: u16 = 0x0F52;
/// 初始金幣圖形編號
pub const ITEM_ID_GOLD: u16 = 0x0EED;
/// 金幣外觀形態區間（ClassicUO 依數量切換顯示圖形 `0x0EED..=0x0EF0`；伺服器統一以 [`ITEM_ID_GOLD`] 儲存）。
/// 任何來源生成的金幣一律可堆疊，否則 `0x07` 拆分與 `0x08` 併堆會被 `stackable` 檢查拒絕。
pub fn is_gold_item_id(item_id: u16) -> bool {
    matches!(item_id, 0x0EED..=0x0EF0)
}

/// 計算金幣堆疊總重（ServUO 對齊：單枚 `0.02` 石，無條件進位，飽和於 `u16::MAX`）。
pub fn gold_stack_weight(amount: u16) -> u16 {
    if amount == 0 {
        return 0;
    }
    let units = u32::from(amount).div_ceil(50);
    u16::try_from(units).unwrap_or(u16::MAX)
}

/// 判定屍體掉落物是否為本質可堆疊的資源類物品（藥水、試劑、肉類、皮類、羽毛、羊毛、
/// 骨頭、蜘蛛絲與捲軸）。[`apply_corpse_loot_system`] 對金幣與此分類標記 `stackable: true`，
/// 否則打怪掉落的煉金藥水會因 `stackable == false` 被 `0x08` 併堆與 `0x07` 拆分檢查拒絕，
/// 兩瓶同款藥水永遠無法合為一堆。武器／火把等裝備類一律不可堆疊。
pub fn is_stackable_loot_item_id(item_id: u16) -> bool {
    matches!(
        item_id,
        0x0F06..=0x0F0D  // 藥水瓶各型（0x0F06 夜視～0x0F0D 爆炸；0x0F0E 為空瓶不列入）
            | 0x09F1       // 生肉
            | 0x1079       // 獸皮
            | 0x1BD1       // 羽毛
            | 0x0DF8       // 羊毛
            | 0x0F7E       // 骨頭
            | 0x0F8D       // 蜘蛛絲
            | 0x0F7A       // 黑珍珠試劑
            | 0x1F2D       // 魔法捲軸
    )
}
/// 初始繃帶圖形編號
pub const ITEM_ID_BANDAGE: u16 = 0x0E21;
/// 初始魔法書圖形編號
pub const ITEM_ID_SPELLBOOK: u16 = 0x0EFA;
/// 回憶符石（Recall Rune）圖形編號
pub const ITEM_ID_RECALL_RUNE: u16 = 0x14F0;
/// 屍體容器圖形編號（0x2006）
pub const ITEM_ID_CORPSE: u16 = 0x2006;
/// `[待確認規格]` 玩家屍體腐化秒數（ServUO 預設 7 分鐘化骨 + 7 分鐘腐化，目前採單一階段 420 秒）
pub const DEFAULT_PLAYER_CORPSE_DECAY_SECONDS: f32 = 420.0;

const UNSPECIFIED_CONTAINER_COORD: u16 = u16::MAX;

/// 容器內「丟在堆疊上」的判定半徑（像素平方）：落點必須落在既有堆疊圖示的範圍內
/// 才視為指名合併。若整包容器掃描後一律併回第一堆／最近的同款堆疊，玩家把拆出的
/// 50 丟在背包空白處時會被無條件併回原堆，畫面上就變成「拆出的 50 消失、堆疊仍 100」。
const CONTAINER_STACK_DROP_RADIUS_SQ: i32 = 12 * 12;

/// 服別覆寫創角物資的腳本掛鉤：`(player_serial, profession_id, race_id)`。
/// 腳本引擎／函式未載入時保持為 `None`，核心會安全略過並記錄 debug!/warn!。
static STARTER_KIT_HOOK: OnceLock<RwLock<Option<Arc<dyn Fn(u32, u8, u8) + Send + Sync>>>> =
    OnceLock::new();

fn starter_kit_hook_slot() -> &'static RwLock<Option<Arc<dyn Fn(u32, u8, u8) + Send + Sync>>> {
    STARTER_KIT_HOOK.get_or_init(|| RwLock::new(None))
}

/// 註冊創角物資腳本掛鉤（由腳本主機於啟動時綁定）。
pub fn register_starter_kit_hook(hook: Arc<dyn Fn(u32, u8, u8) + Send + Sync>) {
    if let Ok(mut slot) = starter_kit_hook_slot().write() {
        *slot = Some(hook);
    }
}

/// 移除創角物資腳本掛鉤（測試／重載使用）。
pub fn clear_starter_kit_hook() {
    if let Ok(mut slot) = starter_kit_hook_slot().write() {
        *slot = None;
    }
}

/// 呼叫創角物資腳本掛鉤；掛鉤未註冊或鎖中毒時安全略過並記錄 debug!。
fn dispatch_starter_kit_hook(player_serial: u32, profession_id: u8, race_id: u8) {
    match starter_kit_hook_slot().read() {
        Ok(slot) => {
            if let Some(hook) = slot.as_ref() {
                hook(player_serial, profession_id, race_id);
            } else {
                debug!("創角物資腳本掛鉤尚未註冊，略過 on_character_starter_kit");
            }
        }
        Err(poisoned) => {
            if let Some(hook) = poisoned.into_inner().as_ref() {
                hook(player_serial, profession_id, race_id);
            } else {
                debug!("創角物資腳本掛鉤未載入（鎖中毒），略過 on_character_starter_kit");
            }
        }
    }
}

/// 單件初始裝備（層級＋ItemID）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StarterEquip {
    pub layer: u8,
    pub item_id: u16,
    pub name: String,
    #[serde(default = "default_equip_weight")]
    pub weight: u16,
    #[serde(default)]
    pub color: u16,
    #[serde(default = "default_true")]
    pub movable: bool,
}

/// 單件初始背包道具（可同時用於藥材／原料）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StarterItem {
    pub item_id: u16,
    #[serde(default = "default_amount")]
    pub amount: u16,
    pub name: String,
    #[serde(default = "default_weight")]
    pub weight: u16,
    #[serde(default = "default_true")]
    pub stackable: bool,
    #[serde(default = "default_true")]
    pub movable: bool,
}

/// 職業初始物資配置（來自 data/starter_kits.toml）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StarterKit {
    pub profession: u8,
    pub name: String,
    #[serde(default)]
    pub book_item_id: Option<u16>,
    #[serde(default)]
    pub gold: u16,
    #[serde(default)]
    pub spells: Vec<u32>,
    #[serde(default)]
    pub equipment: Vec<StarterEquip>,
    #[serde(default)]
    pub items: Vec<StarterItem>,
    #[serde(default)]
    pub reagents: Vec<StarterItem>,
}

/// 資料驅動的創角物資註冊表（缺檔時安全降級為內建預設）
#[derive(Debug, Clone, Deserialize, Serialize, Resource)]
pub struct StarterKitRegistry {
    #[serde(default)]
    pub kits: Vec<StarterKit>,
}

fn default_amount() -> u16 {
    1
}
fn default_weight() -> u16 {
    1
}
fn default_equip_weight() -> u16 {
    2
}
fn default_true() -> bool {
    true
}

impl StarterKit {
    /// 安全預設（未註冊職業給予匕首、金幣、繃帶，不 panic）
    pub fn fallback(profession: u8) -> StarterKit {
        StarterKit {
            profession,
            name: format!("Custom {}", profession),
            book_item_id: None,
            gold: 100,
            spells: vec![],
            equipment: vec![],
            items: vec![
                StarterItem {
                    item_id: ITEM_ID_DAGGER,
                    amount: 1,
                    name: "Dagger".to_string(),
                    weight: 1,
                    stackable: false,
                    movable: true,
                },
                StarterItem {
                    item_id: ITEM_ID_BANDAGE,
                    amount: 10,
                    name: "Bandage".to_string(),
                    weight: 1,
                    stackable: true,
                    movable: true,
                },
            ],
            reagents: vec![],
        }
    }

    pub fn builtin_defaults() -> Vec<StarterKit> {
        let reagent = |item_id: u16, name: &str, amount: u16| StarterItem {
            item_id,
            amount,
            name: name.to_string(),
            weight: 1,
            stackable: true,
            movable: true,
        };
        let item = |item_id: u16, amount: u16, name: &str| StarterItem {
            item_id,
            amount,
            name: name.to_string(),
            weight: 1,
            stackable: true,
            movable: true,
        };
        vec![
            StarterKit {
                profession: profession::WARRIOR,
                name: "Warrior".to_string(),
                book_item_id: None,
                gold: 100,
                spells: vec![],
                equipment: vec![StarterEquip {
                    layer: 2,
                    item_id: 0x0F61,
                    name: "Broadsword".to_string(),
                    weight: 6,
                    color: 0,
                    movable: true,
                }],
                items: vec![item(ITEM_ID_BANDAGE, 10, "Bandage")],
                reagents: vec![],
            },
            StarterKit {
                profession: profession::MAGE,
                name: "Mage".to_string(),
                book_item_id: Some(ITEM_ID_SPELLBOOK),
                gold: 100,
                spells: vec![4, 5, 6, 11, 12, 16, 18, 20, 22, 28, 29, 30],
                equipment: vec![StarterEquip {
                    layer: 1,
                    item_id: ITEM_ID_DAGGER,
                    name: "Dagger".to_string(),
                    weight: 1,
                    color: 0,
                    movable: true,
                }],
                items: vec![
                    item(ITEM_ID_BANDAGE, 10, "Bandage"),
                    item(0x1F2D, 1, "Clumsy Scroll"),
                    item(0x1F35, 1, "Spell Scroll"),
                    item(0x1F3D, 1, "Spell Scroll"),
                ],
                reagents: vec![
                    reagent(0x0F7A, "Black Pearl", 5),
                    reagent(0x0F7B, "Bloodmoss", 5),
                    reagent(0x0F86, "Mandrake Root", 5),
                ],
            },
            StarterKit {
                profession: profession::BLACKSMITH,
                name: "Blacksmith".to_string(),
                book_item_id: None,
                gold: 100,
                spells: vec![],
                equipment: vec![StarterEquip {
                    layer: 1,
                    item_id: 0x13E3,
                    name: "Smith's Hammer".to_string(),
                    weight: 8,
                    color: 0,
                    movable: true,
                }],
                items: vec![
                    item(0x0FBB, 1, "Tongs"),
                    item(0x1BF2, 50, "Iron Ingot"),
                    item(ITEM_ID_BANDAGE, 10, "Bandage"),
                ],
                reagents: vec![],
            },
            StarterKit {
                profession: profession::NECROMANCER,
                name: "Necromancer".to_string(),
                book_item_id: Some(0x2253),
                gold: 100,
                spells: vec![101, 108, 112, 116],
                equipment: vec![StarterEquip {
                    layer: 1,
                    item_id: ITEM_ID_DAGGER,
                    name: "Dagger".to_string(),
                    weight: 1,
                    color: 0,
                    movable: true,
                }],
                items: vec![item(ITEM_ID_BANDAGE, 10, "Bandage")],
                reagents: vec![
                    reagent(0x0F78, "Bat Wing", 5),
                    reagent(0x0F79, "Grave Dust", 5),
                ],
            },
            StarterKit {
                profession: profession::PALADIN,
                name: "Paladin".to_string(),
                book_item_id: Some(0x2252),
                gold: 100,
                spells: vec![201, 202, 203, 204, 205, 206, 207, 208, 209, 210],
                equipment: vec![StarterEquip {
                    layer: 2,
                    item_id: 0x0F61,
                    name: "Broadsword".to_string(),
                    weight: 6,
                    color: 0,
                    movable: true,
                }],
                items: vec![item(ITEM_ID_BANDAGE, 20, "Bandage")],
                reagents: vec![],
            },
            StarterKit {
                profession: profession::SAMURAI,
                name: "Samurai".to_string(),
                book_item_id: Some(0x238C),
                gold: 100,
                spells: vec![],
                equipment: vec![StarterEquip {
                    layer: 1,
                    item_id: 0x13FF,
                    name: "Katana".to_string(),
                    weight: 6,
                    color: 0,
                    movable: true,
                }],
                items: vec![item(ITEM_ID_BANDAGE, 10, "Bandage")],
                reagents: vec![],
            },
            StarterKit {
                profession: profession::NINJA,
                name: "Ninja".to_string(),
                book_item_id: Some(0x23A0),
                gold: 100,
                spells: vec![],
                equipment: vec![StarterEquip {
                    layer: 1,
                    item_id: ITEM_ID_DAGGER,
                    name: "Dagger".to_string(),
                    weight: 1,
                    color: 0,
                    movable: true,
                }],
                items: vec![
                    item(ITEM_ID_BANDAGE, 10, "Bandage"),
                    item(0x27AE, 25, "Shuriken"),
                ],
                reagents: vec![],
            },
        ]
    }
}

impl StarterKitRegistry {
    pub fn from_toml_str(content: &str) -> Result<Self, String> {
        toml::from_str::<StarterKitRegistry>(content)
            .map_err(|e| format!("解析 starter_kits.toml 失敗：{e}"))
    }

    pub fn load_from_path<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let p = path.as_ref();
        let content =
            std::fs::read_to_string(p).map_err(|e| format!("讀取 {} 失敗：{e}", p.display()))?;
        Self::from_toml_str(&content)
    }

    /// 讀取設定檔；缺檔或解析失敗時記錄 warn! 並降級為內建預設，不 panic。
    pub fn load_or_default<P: AsRef<Path>>(path: P) -> Self {
        let p = path.as_ref();
        match Self::load_from_path(p) {
            Ok(reg) if !reg.kits.is_empty() => reg,
            Ok(_) => {
                warn!(
                    "starter_kits.toml 未包含任何職業配置，改用內建預設：{}",
                    p.display()
                );
                Self::default()
            }
            Err(e) => {
                warn!(
                    "starter_kits.toml 載入失敗（{}），改用內建預設：{}",
                    e,
                    p.display()
                );
                Self::default()
            }
        }
    }

    /// 取得指定職業的初始物資；找不到則回傳安全預設。
    pub fn kit_for(&self, profession: u8) -> StarterKit {
        self.kits
            .iter()
            .find(|kit| kit.profession == profession)
            .cloned()
            .unwrap_or_else(|| StarterKit::fallback(profession))
    }
}

impl Default for StarterKitRegistry {
    fn default() -> Self {
        Self {
            kits: StarterKit::builtin_defaults(),
        }
    }
}

/// `0x27` 拒絕原因碼
pub mod reject {
    pub const CANNOT_LIFT: u8 = 0;
    pub const OUT_OF_RANGE: u8 = 1;
    pub const BELONGS_TO_OTHER: u8 = 3;
    pub const ALREADY_HOLDING: u8 = 4;
    pub const OTHER: u8 = 5;
}

/// 由玩家序列號推導其背包容器序列號（高位 `0x4000_0000` 標記為容器）
pub fn backpack_serial(player_serial: u32) -> u32 {
    (player_serial & 0x3FFF_FFFF) | 0x4000_0000
}

/// 由玩家序列號推導其銀行箱容器序列號
///
/// 必須與 [`backpack_serial`]（`0x4000_0000 | player_serial`）永遠不同。舊式寫法
/// `0x6000_0000 | player_serial` 在玩家序列號已含 bit 29（`0x2000_0000`，即序列號落在
/// `0x2000_0000..=0x3FFF_FFFF`）時會與背包序列號撞號——`0x4000_0000|p` 與 `0x6000_0000|p`
/// 皆等於 `0x6...`，導致銀行箱推導序列號被背包佔用、被迫改配新號，開箱身分因此不穩定。
/// 改以 bit 29 反轉後再套容器前綴：序列號 bit 29 未設時結果與舊式完全相同（零行為變更），
/// 已設時落在 `0x4...` 區間而與背包分離。
pub fn bank_box_serial(player_serial: u32) -> u32 {
    0x4000_0000 | ((player_serial & 0x3FFF_FFFF) ^ 0x2000_0000)
}

/// 物品目前所在位置
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemLocation {
    Ground,
    Backpack {
        owner: Entity,
    },
    BankBox {
        owner: Entity,
    },
    TradeContainer {
        trade_id: u64,
        owner: Entity,
        container: Entity,
    },
    Corpse {
        corpse: Entity,
    },
    Carried {
        by: Entity,
    },
    Equipped {
        owner: Entity,
        layer: u8,
    },
}

/// 容器內物品的 `(x, y)` 擺放座標
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerPosition {
    pub x: u16,
    pub y: u16,
}

/// 拆分後留在游標上的來源所攜帶的一次性防自併標記：指向剛建立、仍留在原容器座標的剩餘堆疊。
///
/// 首次放下時若僅以 `0x08` 的 `(x, y)` 就近搜尋同款堆疊，會立刻命中緊貼原座標的剩餘堆疊，
/// 讓「拆 8 放開」又併回原堆。此標記只抑制「座標就近」合併；客戶端明確以剩餘堆疊 serial
/// 作為 `container` 時仍優先合併。下一次拾取同一實體時清除，避免殘留影響後續操作。
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
struct SplitRemainderGuard {
    remainder: Entity,
}

/// 玩家身上已生成並綁定的預設裝備與背包索引
#[derive(Component, Debug, Clone, Default)]
pub struct PlayerEquipment {
    pub backpack_entity: Option<Entity>,
    pub backpack_serial: u32,
    pub layers: Vec<(u8, Entity)>,
}

/// 依 `PlayerEquipment.layers` 重建 ECS [`Equipment`] 槽位映射，確保穿戴／卸下／還原／死亡掉落維持單一真相。
fn sync_equipment_slots_from_layers(
    layers: &[(u8, Entity)],
    equipment: &mut crate::core::ecs::systems::inventory::Equipment,
    mut is_weapon: impl FnMut(Entity) -> bool,
) {
    equipment.slots.clear();
    for &(equip_layer, item_entity) in layers {
        let slot = if equip_layer == 2 && is_weapon(item_entity) {
            // [對齊 UO：兩手武器占主手] UO layer 2 同時承載雙手武器與盾牌；
            // 僅具 WeaponStats 元件的真實武器映射至 MainHand，盾牌等非武器維持 OffHand。
            Some(crate::core::ecs::systems::inventory::EquipSlot::MainHand)
        } else {
            crate::core::ecs::systems::combat::equip_slot_from_uo_layer(equip_layer)
        };
        if let Some(slot) = slot {
            equipment.equip(slot, item_entity);
        }
    }
}

/// 將 `PlayerEquipment.layers` 同步至實體的 [`Equipment`] 元件（若尚未掛載則插入 `Equipment::default()`）。
fn sync_equipment_from_player_equipment(world: &mut World, entity: Entity) {
    let Some(layers) = world.get::<PlayerEquipment>(entity).map(|eq| eq.layers.clone()) else {
        return;
    };
    let layer2_weapons: Vec<Entity> = layers
        .iter()
        .filter(|&&(equip_layer, item_entity)| {
            equip_layer == 2
                && world
                    .get::<crate::core::ecs::systems::item::WeaponStats>(item_entity)
                    .is_some()
        })
        .map(|&(_, item_entity)| item_entity)
        .collect();
    let is_weapon = |item_entity: Entity| layer2_weapons.contains(&item_entity);
    if let Some(mut combat_eq) =
        world.get_mut::<crate::core::ecs::systems::inventory::Equipment>(entity)
    {
        sync_equipment_slots_from_layers(&layers, &mut combat_eq, is_weapon);
    } else {
        let mut combat_eq = crate::core::ecs::systems::inventory::Equipment::default();
        sync_equipment_slots_from_layers(&layers, &mut combat_eq, is_weapon);
        world.entity_mut(entity).insert(combat_eq);
    }
}

/// 拾取來源（用於放下失敗時回彈，以及判斷是否發出任務拾取事件）
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LiftOrigin {
    Ground {
        position: Vec3,
        map_id: u8,
    },
    Backpack {
        position: Option<ContainerPosition>,
    },
    BankBox {
        position: Option<ContainerPosition>,
    },
    TradeContainer {
        trade_id: u64,
        container: Entity,
        position: Option<ContainerPosition>,
    },
    Corpse {
        corpse: Entity,
        position: Option<ContainerPosition>,
    },
    Equipped {
        layer: u8,
    },
}

/// 玩家游標上持有的物品
#[derive(Component, Debug, Clone, Copy)]
pub struct CarriedItem {
    pub item: Entity,
    pub origin: LiftOrigin,
}

/// 玩家銀行箱：容器實體掛在 Layer `0x1D`，隨玩家生命週期存在
#[derive(Component, Debug, Clone, Copy)]
pub struct BankBox {
    pub container: Entity,
    pub serial: u32,
}

/// 個人銀行箱建立／載入狀態
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankBoxOpenStatus {
    /// 首次呼叫時自動建立全新個人銀行箱容器
    Created,
    /// 從世界既有銀行箱實體（Layer `0x1D`）重新載入並綁定
    Loaded,
    /// 沿用玩家身上已綁定的個人銀行箱容器
    Existing,
}

/// 開啟個人銀行箱的執行結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankBoxOpenResult {
    pub container: Entity,
    pub serial: u32,
    pub status: BankBoxOpenStatus,
    pub item_count: usize,
}

/// 銀行箱存取操作失敗原因（保證失敗時零副作用、數量與重量守恆）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankTransferError {
    /// 玩家實體不存在
    PlayerNotFound,
    /// 個人銀行箱尚未建立或容器不存在
    BankBoxNotFound,
    /// 銀行箱目前處於鎖定狀態
    BankBoxLocked,
    /// 物品實體不存在
    ItemNotFound,
    /// 任務物品受保護禁止存入銀行箱
    QuestItemProtected,
    /// 物品不在預期的來源容器（背包或銀行箱）中
    NotInSourceContainer,
    /// 目標容器件數已達上限
    CapacityExceeded { current: usize, max: u16 },
    /// 目標容器負重已達上限
    WeightExceeded { current: u16, adding: u16, max: u16 },
    /// 玩家缺少背包組件或根容器
    BackpackNotFound,
}

/// 告示牌／墓碑：雙擊時彈出唯讀文字 Gump
#[derive(Component, Debug, Clone, Default)]
pub struct SignComponent {
    pub title: String,
    pub body: String,
}

/// 銀行員 NPC 標記（`bank` 語音指令需在 [`BANKER_RANGE`] 格內偵測）
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct Banker;

/// 屍體容器：死亡時生成，掛 `Container` 與 `ItemID = 0x2006`，帶腐爛計時。
#[derive(Component, Debug, Clone)]
pub struct Corpse {
    pub owner: Entity,
    pub owner_serial: Option<u32>,
    pub monster_type: String,
    pub created_at: Instant,
    pub decay_seconds: f32,
    pub looted: bool,
    pub carved: bool,
}

/// 標記玩家於本次死亡週期已生成屍體，避免重複生成（復活 `T-02-16` 時移除此組件）。
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct CorpseSpawnedOnDeath;

/// 待掛入屍體容器的戰利品（延遲至下一個 Tick 再實體化，避免 Bevy 命令遞延衝突）。
#[derive(Component, Debug, Clone)]
pub struct PendingLoot(pub Vec<(u16, u16)>);

fn resolve_player(world: &World, session_id: SessionId, serial: u32) -> Option<Entity> {
    world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .filter(|entry| entry.in_world && entry.player_serial == Some(serial))
        .and_then(|entry| entry.ecs_entity)
}

fn tile_of(transform: &Transform) -> (i32, i32, u8) {
    (
        transform.position.x.round() as i32,
        transform.position.y.round() as i32,
        transform.map_id,
    )
}

fn within_reach(world: &World, player: Entity, target: (i32, i32, u8)) -> bool {
    world.get::<Transform>(player).is_some_and(|t| {
        let (px, py, pmap) = tile_of(t);
        pmap == target.2 && is_within_aoi(px, py, target.0, target.1, ITEM_REACH)
    })
}

fn serial_of(world: &World, entity: Entity) -> Option<u32> {
    world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(entity))
}

/// 轉入背包落點的堆疊挑選基準：以本次 `0x08` 的 `(x, y)` 在容器內就近的既有堆疊
/// 作為合併目標（對齊客戶端「點在同款堆疊上」的手感，避免併到別的散堆）。
///
/// 僅在落點確實壓在候選堆疊的圖示範圍（[`CONTAINER_STACK_DROP_RADIUS_SQ`]）內時才回傳，
/// 丟在容器空白處一律回傳 `None`（建立獨立堆疊），否則拆分出來的堆疊會立刻被併回原堆。
fn nearest_container_stack_by_coords(
    world: &World,
    container: Entity,
    carried: Entity,
    item: &Item,
    x: u16,
    y: u16,
) -> Option<Entity> {
    let container = world.get::<Container>(container)?;
    let guarded_remainder = world
        .get::<SplitRemainderGuard>(carried)
        .map(|guard| guard.remainder);
    container
        .items
        .iter()
        .copied()
        .filter(|&entity| Some(entity) != guarded_remainder)
        .filter(|&entity| {
            world.get::<Item>(entity).is_some_and(|existing| {
                existing.stackable
                    && existing.item_id == item.item_id
                    && existing.color == item.color
                    && existing.amount < MAX_GOLD_STACK_AMOUNT
            })
        })
        .filter_map(|entity| {
            let pos = world
                .get::<ContainerPosition>(entity)
                .map(|p| (i32::from(p.x), i32::from(p.y)))
                .unwrap_or((0, 0));
            let dx = pos.0 - i32::from(x);
            let dy = pos.1 - i32::from(y);
            let dist = dx * dx + dy * dy;
            (dist <= CONTAINER_STACK_DROP_RADIUS_SQ).then_some((dist, entity))
        })
        .min_by_key(|(dist, _)| *dist)
        .map(|(_, entity)| entity)
}

/// 取得物品目前有效的網絡序列號（優先讀取實體上的 `NetworkSerial`，再回退映射表）。
fn item_serial_for_persistence(world: &World, entity: Entity) -> Option<u32> {
    world
        .get::<NetworkSerial>(entity)
        .map(|network_serial| network_serial.serial)
        .filter(|serial| *serial != 0)
        .or_else(|| serial_of(world, entity))
}

pub(crate) fn format_item_packet_log(
    stage: &str,
    session: impl std::fmt::Display,
    packet: &UoPacket,
) -> Vec<String> {
    match packet {
        UoPacket::WorldItem {
            serial,
            item_id,
            amount,
            x,
            y,
            z,
            hue,
            light,
        } => vec![format!(
            "stage=\"{stage}\" session={session} packet=\"0x1A\" serial=0x{serial:08X} item_id=0x{item_id:04X} graphic=0x{:04X} amount={amount} hue=0x{hue:04X} flags=0x{light:02X} x={x} y={y} z={z} container=0x00000000",
            item_id
        )],
        UoPacket::ContainerContent { items } => items
            .iter()
            .map(|item| {
                format!(
                    "stage=\"{stage}\" session={session} packet=\"0x3C\" serial=0x{:08X} item_id=0x{:04X} graphic=0x{:04X} amount={} hue=0x{:04X} flags=0x00 x={} y={} z=0 container=0x{:08X}",
                    item.serial,
                    item.item_id,
                    item.item_id,
                    item.amount,
                    item.hue,
                    item.x,
                    item.y,
                    item.container
                )
            })
            .collect(),
        UoPacket::AddToContainer(item) => vec![format!(
            "stage=\"{stage}\" session={session} packet=\"0x25\" serial=0x{:08X} item_id=0x{:04X} graphic=0x{:04X} amount={} hue=0x{:04X} flags=0x00 x={} y={} z=0 container=0x{:08X}",
            item.serial,
            item.item_id,
            item.item_id,
            item.amount,
            item.hue,
            item.x,
            item.y,
            item.container
        )],
        UoPacket::EquipUpdate {
            item_serial,
            item_id,
            layer,
            parent_serial,
            hue,
        } => vec![format!(
            "stage=\"{stage}\" session={session} packet=\"0x2E\" serial=0x{item_serial:08X} item_id=0x{item_id:04X} graphic=0x{item_id:04X} amount=1 hue=0x{hue:04X} flags=0x{layer:02X} x=0 y=0 z=0 container=0x{parent_serial:08X} layer=0x{layer:02X}"
        )],
        _ => Vec::new(),
    }
}

fn log_item_packet(stage: &str, session_id: SessionId, packet: &UoPacket) {
    if !tracing::enabled!(target: "packets", tracing::Level::INFO) {
        return;
    }
    for line in format_item_packet_log(stage, session_id, packet) {
        info!(target: "packets", "{}", line);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_world_item_0xf3(
    serial: u32,
    item_id: u16,
    amount: u16,
    x: u16,
    y: u16,
    z: i8,
    light: u8,
    hue: u16,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(26);
    buf.push(0xF3);
    buf.extend_from_slice(&[0x00, 0x01]);
    buf.push(0x01);
    buf.extend_from_slice(&serial.to_be_bytes());
    buf.extend_from_slice(&item_id.to_be_bytes());
    buf.push(0x00);
    buf.extend_from_slice(&amount.to_be_bytes());
    buf.extend_from_slice(&amount.to_be_bytes());
    buf.extend_from_slice(&x.to_be_bytes());
    buf.extend_from_slice(&y.to_be_bytes());
    buf.push(z as u8);
    buf.push(light);
    buf.extend_from_slice(&hue.to_be_bytes());
    buf.push(0x00);
    buf.extend_from_slice(&[0x00, 0x00]);
    buf
}

pub(crate) fn send_packet(world: &mut World, session_id: SessionId, packet: UoPacket) {
    log_item_packet("item_network::send_packet", session_id, &packet);
    if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
        && let Err(e) = bridge.send_event(session_id, EcsToNetEvent::SendPacket(packet))
    {
        // 物品封包遺失會讓客戶端畫面與伺服器狀態錯位（游標／堆疊數量不同步），
        // 因此提升為 `warn!`，便於鎖定出站背壓來源；不在此重試以免阻塞 ECS Tick。
        warn!("⚠️ 物品封包送往 {} 失敗: {}", session_id, e);
    }
}

pub(crate) fn broadcast_in_aoi(
    world: &mut World,
    map_id: u8,
    x: i32,
    y: i32,
    packet: &UoPacket,
    except: Option<SessionId>,
) {
    let recipients: Vec<SessionId> = {
        let mut query = world.query_filtered::<(&Transform, &SessionLink), With<Player>>();
        query
            .iter(world)
            .filter(|(t, link)| {
                let (tx, ty, tmap) = tile_of(t);
                tmap == map_id
                    && is_within_aoi(x, y, tx, ty, DEFAULT_AOI_VIEW_RADIUS)
                    && Some(link.session_id) != except
            })
            .map(|(_, link)| link.session_id)
            .collect()
    };
    for sid in recipients {
        send_packet(world, sid, packet.clone());
    }
}

pub(crate) fn world_item_packet(serial: u32, item: &Item, x: i32, y: i32, z: i8) -> UoPacket {
    UoPacket::WorldItem {
        serial,
        item_id: item.item_id,
        amount: item.amount,
        x: x.clamp(0, i32::from(u16::MAX)) as u16,
        y: y.clamp(0, i32::from(u16::MAX)) as u16,
        z,
        hue: item.color,
        light: world_item_light(item.item_id),
    }
}

fn z_of(position: Vec3) -> i8 {
    position
        .z
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8
}

pub(crate) fn default_container_coords(index: usize) -> (u16, u16) {
    ((index % 8 * 20 + 20) as u16, (index / 8 * 20 + 20) as u16)
}

pub(crate) fn player_backpack_serial(world: &World, player: Entity, player_serial: u32) -> u32 {
    world
        .get::<PlayerEquipment>(player)
        .map(|eq| eq.backpack_serial)
        .filter(|&serial| serial != 0)
        .unwrap_or_else(|| backpack_serial(player_serial))
}

pub(crate) fn sync_backpack_container(world: &mut World, player: Entity, item: Entity, add: bool) {
    let Some(bp_entity) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
    else {
        return;
    };
    let Some(mut container) = world.get_mut::<Container>(bp_entity) else {
        return;
    };
    if add {
        if !container.items.contains(&item) {
            container.items.push(item);
        }
    } else {
        container.items.retain(|&e| e != item);
    }
}

/// 玩家背包根容器實體（未綁定則為 None）
fn player_root_container(world: &World, player: Entity) -> Option<Entity> {
    world.get::<PlayerEquipment>(player)?.backpack_entity
}

/// 從背包根容器起，沿 `Container.items` 遞迴搜尋是否包含候選容器
fn container_in_player_tree(world: &World, player: Entity, candidate: Entity) -> bool {
    let root = match player_root_container(world, player) {
        Some(e) => e,
        None => return false,
    };
    let mut stack: Vec<Entity> = vec![root];
    let mut visited: Vec<Entity> = vec![root];
    while let Some(entity) = stack.pop() {
        let Some(container) = world.get::<Container>(entity) else {
            continue;
        };
        for &child in &container.items {
            if child == candidate {
                return true;
            }
            if !visited.contains(&child) {
                visited.push(child);
                stack.push(child);
            }
        }
    }
    false
}

/// 依序列號解析為實體，並確認該容器位於玩家背包歸屬鏈內。
///
/// 若客戶端把「堆疊物品本身」當作落下目標（`0x08 container` 為該物品 serial），
/// 則改以其直接父容器作為放入目標，讓後續堆疊合併流程能正確接手。
fn resolve_owned_container(
    world: &World,
    player: Entity,
    container_serial: u32,
) -> Option<(Entity, Option<Entity>)> {
    let mapping = world.get_resource::<EntityMappingManager>()?;
    let entity = mapping.get_entity(container_serial)?;
    if entity == player {
        return None;
    }
    let owned = world
        .get::<ItemLocation>(entity)
        .is_some_and(|loc| matches!(loc, ItemLocation::Backpack { owner } if *owner == player));
    if !owned {
        return None;
    }
    if world.get::<Container>(entity).is_some() {
        return container_in_player_tree(world, player, entity).then_some((entity, None));
    }
    player_tree_parent_container(world, player, entity)
        // `Container.items` 與 `Inventory.items` 失同步（舊存檔／外部系統直寫）時，
        // `player_tree_parent_container` 會找不到父容器而讓整筆落下回彈（`0x27`），
        // 實機表現就是「100 堆上的 10 沒有併成 110」。所有權已於上方驗證，改由根背包接手。
        .or_else(|| player_root_container(world, player))
        .map(|parent| (parent, Some(entity)))
}

/// 將物品從玩家背包樹中所有容器拆離（拾取或改投他處時避免重複歸屬與負重漂移）
fn detach_from_owned_containers(world: &mut World, player: Entity, item: Entity, weight: u16) {
    let root = match player_root_container(world, player) {
        Some(e) => e,
        None => return,
    };
    let mut containers: Vec<Entity> = vec![root];
    let mut visited: Vec<Entity> = vec![root];
    let mut index = 0;
    while index < containers.len() {
        let entity = containers[index];
        index += 1;
        let Some(container) = world.get::<Container>(entity) else {
            continue;
        };
        for &child in &container.items {
            if !visited.contains(&child) {
                visited.push(child);
                containers.push(child);
            }
        }
    }
    for entity in containers {
        if let Some(mut container) = world.get_mut::<Container>(entity) {
            container.remove_item(item, weight);
        }
    }
}

/// 將物品從玩家個人銀行箱容器拆離並扣減容器負重
fn detach_from_bank_box(world: &mut World, player: Entity, item: Entity, weight: u16) {
    let Some(bank_entity) = world.get::<BankBox>(player).map(|bank| bank.container) else {
        return;
    };
    if let Some(mut container) = world.get_mut::<Container>(bank_entity) {
        container.remove_item(item, weight);
    }
}

/// 找出玩家背包樹中直接持有該物品的容器（支援多層子容器）。
fn player_tree_parent_container(world: &World, player: Entity, item: Entity) -> Option<Entity> {
    let root = player_root_container(world, player)?;
    let mut pending: Vec<Entity> = vec![root];
    let mut visited: Vec<Entity> = vec![root];
    let mut index = 0;
    while index < pending.len() {
        let entity = pending[index];
        index += 1;
        let Some(container) = world.get::<Container>(entity) else {
            continue;
        };
        if container.items.contains(&item) {
            return Some(entity);
        }
        for &child in &container.items {
            if !visited.contains(&child) {
                visited.push(child);
                pending.push(child);
            }
        }
    }
    None
}

/// 拆分時將「留在游標上的來源實體」自原容器／Inventory 拆離。
fn detach_lifted_source(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
    item_serial: u32,
    origin: LiftOrigin,
    weight: u16,
) {
    match origin {
        LiftOrigin::Ground { .. } => {
            world
                .entity_mut(item_entity)
                .remove::<(Transform, OnGround)>();
        }
        LiftOrigin::Backpack { .. } => {
            if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                inv.remove_item(item_entity, weight);
            }
            detach_from_owned_containers(world, player, item_entity, weight);
        }
        LiftOrigin::BankBox { .. } => {
            detach_from_bank_box(world, player, item_entity, weight);
        }
        LiftOrigin::TradeContainer {
            trade_id,
            container,
            ..
        } => {
            if let Some(mut cont) = world.get_mut::<Container>(container) {
                cont.remove_item(item_entity, weight);
            }
            crate::core::secure_trade::sync_trade_container_item_remove(
                world,
                trade_id,
                player,
                item_serial,
            );
        }
        LiftOrigin::Corpse { corpse, .. } => {
            if let Some(mut cont) = world.get_mut::<Container>(corpse) {
                cont.remove_item(item_entity, weight);
            }
        }
        LiftOrigin::Equipped { .. } => {}
    }
}

/// 拆分後將「剩餘堆疊」新實體掛回原來源容器，並刷新客戶端顯示。
#[allow(clippy::too_many_arguments)]
fn attach_split_remainder(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    source_entity: Entity,
    remainder_entity: Entity,
    remainder_serial: u32,
    remainder: &Item,
    origin: LiftOrigin,
    weight: u16,
    backpack_parent: Option<Entity>,
    source_in_inventory: bool,
    fallback_coords: Option<(u16, u16)>,
) {
    // 來源有記錄座標則沿用；否則退回呼叫端預先計算的「容器列舉格位」，
    // 確保 0x25 刷新不會把剩餘堆疊打回 (0,0) 左上角。
    let coords = world
        .get::<ContainerPosition>(source_entity)
        .copied()
        .or_else(|| fallback_coords.map(|(x, y)| ContainerPosition { x, y }));
    match origin {
        LiftOrigin::Ground { position, map_id } => {
            world.entity_mut(remainder_entity).insert((
                Transform::new(position, map_id, 0),
                ItemLocation::Ground,
                on_ground_component(position, map_id),
            ));
            let (px, py) = (position.x.round() as i32, position.y.round() as i32);
            let packet =
                world_item_packet(remainder_serial, remainder, px, py, z_of(position));
            broadcast_in_aoi(world, map_id, px, py, &packet, None);
        }
        LiftOrigin::Backpack { .. } => {
            {
                let mut entity = world.entity_mut(remainder_entity);
                entity.insert(ItemLocation::Backpack { owner: player });
                if let Some(pos) = coords {
                    entity.insert(pos);
                }
            }
            // `player_tree_parent_container` 走的是 `Container.items` 鏈；若根背包的清單與
            // `Inventory.items` 失同步（舊存檔／外部系統直寫 Inventory），這裡會找不到父容器，
            // 導致 `0x25` 完全沒送出去、客戶端仍顯示拆分前的原數量（「拆 50、原堆仍 100」）。
            // 因此退回玩家根背包容器，至少保證剩餘堆疊會被登記並刷新給客戶端。
            let parent = backpack_parent.or_else(|| player_root_container(world, player));
            if let Some(parent) = parent {
                let already_listed = world
                    .get::<Container>(parent)
                    .is_some_and(|container| container.items.contains(&remainder_entity));
                if !already_listed
                    && let Some(mut container) = world.get_mut::<Container>(parent)
                {
                    container.items.push(remainder_entity);
                    container.current_weight = container.current_weight.saturating_add(weight);
                }
                if let Some(container_serial) = serial_of(world, parent) {
                    send_container_stack_refresh(
                        world,
                        session_id,
                        remainder_entity,
                        remainder_serial,
                        remainder,
                        container_serial,
                    );
                }
            }
            if source_in_inventory
                && let Some(mut inv) = world.get_mut::<Inventory>(player)
            {
                inv.items.push(remainder_entity);
                inv.current_weight = inv.current_weight.saturating_add(weight);
            }
        }
        LiftOrigin::BankBox { .. } => {
            {
                let mut entity = world.entity_mut(remainder_entity);
                entity.insert(ItemLocation::BankBox { owner: player });
                if let Some(pos) = coords {
                    entity.insert(pos);
                }
            }
            if let Some(bank) = world.get::<BankBox>(player).copied() {
                if let Some(mut container) = world.get_mut::<Container>(bank.container) {
                    container.items.push(remainder_entity);
                    container.current_weight = container.current_weight.saturating_add(weight);
                }
                send_container_stack_refresh(
                    world,
                    session_id,
                    remainder_entity,
                    remainder_serial,
                    remainder,
                    bank.serial,
                );
            }
        }
        LiftOrigin::TradeContainer {
            trade_id,
            container,
            position,
        } => {
            {
                let mut entity = world.entity_mut(remainder_entity);
                entity.insert(ItemLocation::TradeContainer {
                    trade_id,
                    owner: player,
                    container,
                });
                if let Some(pos) = coords.or(position) {
                    entity.insert(pos);
                }
            }
            if let Some(mut cont) = world.get_mut::<Container>(container) {
                cont.items.push(remainder_entity);
                cont.current_weight = cont.current_weight.saturating_add(weight);
            }
            let container_serial = serial_of(world, container).unwrap_or(0);
            let trade_coords = world
                .get::<ContainerPosition>(remainder_entity)
                .map(|p| (p.x, p.y))
                .unwrap_or((0, 0));
            crate::core::secure_trade::sync_trade_container_item_add(
                world,
                trade_id,
                player,
                container_serial,
                remainder_serial,
                remainder,
                trade_coords,
            );
        }
        LiftOrigin::Corpse { corpse, .. } => {
            {
                let mut entity = world.entity_mut(remainder_entity);
                entity.insert(ItemLocation::Corpse { corpse });
                if let Some(pos) = coords {
                    entity.insert(pos);
                }
            }
            if let Some(mut container) = world.get_mut::<Container>(corpse) {
                container.items.push(remainder_entity);
                container.current_weight = container.current_weight.saturating_add(weight);
            }
            if let Some(container_serial) = serial_of(world, corpse) {
                send_container_stack_refresh(
                    world,
                    session_id,
                    remainder_entity,
                    remainder_serial,
                    remainder,
                    container_serial,
                );
            }
        }
        LiftOrigin::Equipped { .. } => {
            // 拆分母層已排除裝備，僅作防禦性清理避免實體洩漏。
            unregister_and_despawn_item(world, remainder_entity);
        }
    }
}

pub(crate) fn container_info(
    serial: u32,
    item: &Item,
    coords: (u16, u16),
    container: u32,
) -> ContainerItemInfo {
    ContainerItemInfo {
        serial,
        item_id: item.item_id,
        amount: item.amount,
        x: coords.0,
        y: coords.1,
        container,
        hue: item.color,
    }
}

fn container_contents(
    world: &World,
    container_serial: u32,
    items: &[Entity],
) -> Vec<ContainerItemInfo> {
    items
        .iter()
        .enumerate()
        .filter_map(|(idx, &entity)| {
            let serial = serial_of(world, entity)?;
            let item = world.get::<Item>(entity)?;
            let coords = world
                .get::<ContainerPosition>(entity)
                .map(|p| (p.x, p.y))
                .unwrap_or_else(|| default_container_coords(idx));
            Some(container_info(serial, item, coords, container_serial))
        })
        .collect()
}

fn send_container_view_with_gump(
    world: &mut World,
    session_id: SessionId,
    serial: u32,
    gump_id: u16,
    items: Vec<Entity>,
) {
    let infos = container_contents(world, serial, &items);
    send_packet(
        world,
        session_id,
        UoPacket::ContainerOpen { serial, gump_id },
    );
    send_packet(
        world,
        session_id,
        UoPacket::ContainerContent { items: infos },
    );
}

/// 將 ECS 商人清單條目轉換為網路封包條目
/// `[待確認規格]`：目前沿用 `codec.rs` 既有 14-byte `VendorListEntry` 結構
pub(crate) fn to_codec_vendor_entries(
    entries: &[crate::core::ecs::systems::vendor::VendorListEntry],
) -> Vec<crate::network::codec::VendorListEntry> {
    entries
        .iter()
        .map(|e| crate::network::codec::VendorListEntry {
            item_serial: e.item_serial,
            item_id: e.item_id,
            amount: e.amount,
            weight: e.weight,
            price: e.price,
        })
        .collect()
}

/// 淨化商品或實體顯示名稱：移除 TileData 殘留的佔位符並整理空白。
///
/// 單趟 `char_indices` 掃描規則：
/// - 依長形態優先 lookup-table 處理已知成對 `%…%` 組（內文 1–6 字元且僅含字母或 `/`）：
///   `%ves/f%`→`f`、`%ies/y%`→`y`、`%es/e%`→`e`、`%es%`→`""`、`%s%`→`""`；
/// - 刪除尾端 `%`＋0–3 個純字母（其後即字串結尾），但僅當 `%` 前一個字元不是 ASCII 數字；
/// - 中間單 `%`、數字後尾端 `%` 或未知形態原樣保留；
/// - 發生替換或刪除時合併多餘空白並 trim，否則僅 trim 原樣回傳。
pub fn sanitize_item_display_name(name: &str) -> String {
    // 已知成對 `%...%` 佔位符查找表（長形態優先，全取單數）
    const PAIR_PLACEHOLDERS: &[(&str, &str)] = &[
        ("ves/f", "f"),
        ("ies/y", "y"),
        ("es/e", "e"),
        ("es", ""),
        ("s", ""),
    ];

    let mut out = String::with_capacity(name.len());
    let mut iter = name.char_indices().peekable();
    let mut modified = false;

    while let Some((_, ch)) = iter.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }

        let mut buf = String::new();
        let mut buf_chars = 0usize;
        let mut only_letters = true;
        let mut matched_pair = false;

        while let Some(&(_, next_ch)) = iter.peek() {
            if next_ch == '%' {
                if buf_chars > 0 {
                    iter.next();
                    matched_pair = true;
                }
                break;
            }
            if (next_ch.is_alphabetic() || next_ch == '/') && buf_chars < 6 {
                if !next_ch.is_alphabetic() {
                    only_letters = false;
                }
                buf.push(next_ch);
                buf_chars += 1;
                iter.next();
            } else {
                break;
            }
        }

        if matched_pair {
            if let Some(&(_, replacement)) = PAIR_PLACEHOLDERS.iter().find(|&&(key, _)| key == buf)
            {
                out.push_str(replacement);
                modified = true;
                continue;
            }
            out.push('%');
            out.push_str(&buf);
            out.push('%');
            continue;
        }

        if iter.peek().is_none()
            && only_letters
            && buf_chars <= 3
            && !out.chars().next_back().is_some_and(|c| c.is_ascii_digit())
        {
            modified = true;
            continue;
        }

        out.push('%');
        out.push_str(&buf);
    }

    if !modified {
        return out.trim().to_string();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_machine_generated_item_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.len() == 11
        && trimmed.starts_with("item_0x")
        && trimmed.as_bytes()[7..]
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
}

fn tiledata_item_display_name_with_assets(
    assets: Option<&crate::core::asset_manager::AssetManager>,
    item_id: u16,
) -> String {
    if let Some(assets) = assets
        && let Some(raw_name) = assets.item_name(item_id)
    {
        let sanitized = sanitize_item_display_name(raw_name);
        if !sanitized.is_empty() && !is_machine_generated_item_name(&sanitized) {
            return sanitized;
        }
    }
    String::new()
}

/// 自全域 `script_assets()` 的 TileData 名稱表查詢 `item_id` 並淨化顯示名稱；
/// 無有效名稱或未載入資源時回傳空字串 `""`。
pub fn tiledata_item_display_name(item_id: u16) -> String {
    let assets = crate::core::asset_manager::script_assets();
    tiledata_item_display_name_with_assets(assets.as_deref(), item_id)
}

fn vendor_item_display_name_for_entity_with_assets(
    world: &World,
    assets: Option<&crate::core::asset_manager::AssetManager>,
    entity: Entity,
    item_id: u16,
) -> String {
    if let Some(item) = world.get::<Item>(entity) {
        let sanitized = sanitize_item_display_name(&item.name);
        if !sanitized.is_empty() && !is_machine_generated_item_name(&sanitized) {
            return sanitized;
        }
    }
    tiledata_item_display_name_with_assets(assets, item_id)
}

/// 以實體直接解析顯示名稱：ECS Item.name → TileData 名稱 → 空字串。
/// item_0x#### 機器名一律視同無名；不經 EntityMappingManager 反查。
pub fn vendor_item_display_name_for_entity(
    world: &World,
    entity: Entity,
    item_id: u16,
) -> String {
    let assets = crate::core::asset_manager::script_assets();
    vendor_item_display_name_for_entity_with_assets(world, assets.as_deref(), entity, item_id)
}

fn vendor_item_display_name_with_assets(
    world: Option<&World>,
    assets: Option<&crate::core::asset_manager::AssetManager>,
    item_serial: u32,
    item_id: u16,
) -> String {
    if let Some(world) = world
        && let Some(mapping) = world.get_resource::<EntityMappingManager>()
        && let Some(entity) = mapping.get_entity(item_serial)
    {
        return vendor_item_display_name_for_entity_with_assets(world, assets, entity, item_id);
    }

    tiledata_item_display_name_with_assets(assets, item_id)
}

/// 解析商人商品顯示名稱：
/// 1. 優先自 `world` 讀取 `Item.name` 并經 [`sanitize_item_display_name`] 淨化（將 `item_0x####` 機器名視為無名）。
/// 2. 否則自全域 `script_assets()` 的 TileData 名稱表查詢 `item_id` 並淨化。
/// 3. 皆無有效名稱時回傳空字串 `""`。
pub fn vendor_item_display_name(
    world: Option<&World>,
    item_serial: u32,
    item_id: u16,
) -> String {
    let assets = crate::core::asset_manager::script_assets();
    vendor_item_display_name_with_assets(world, assets.as_deref(), item_serial, item_id)
}

/// 組裝 `0x74 OpenBuyWindow` 封包並回傳可購買清單是否為空，避免重複計算清單。
///
/// - `container_serial` 須為商人 Layer `0x1A` 購買容器序列號（不可填 `vendor_serial`）。
/// - 透過 [`vendor_item_display_name`] 解析商品名稱（優先 ECS `Item.name`，將 `item_0x####` 視為無名後
///   回退至 TileData 名稱表，皆無名時回傳空字串）。
fn build_vendor_buy_packet_with_status_and_assets(
    world: Option<&World>,
    assets: Option<&crate::core::asset_manager::AssetManager>,
    container_serial: u32,
    inventory: &VendorInventoryComponent,
) -> (UoPacket, bool) {
    let entries = crate::core::ecs::systems::vendor::build_buy_list(inventory);
    let is_empty = entries.is_empty();
    let buy_entries = entries
        .iter()
        .map(|e| VendorBuyEntry {
            price: i32::try_from(e.price).unwrap_or(i32::MAX),
            desc: vendor_item_display_name_with_assets(world, assets, e.item_serial, e.item_id),
        })
        .collect();
    let packet = UoPacket::OpenBuyWindow {
        container_serial,
        items: buy_entries,
    };
    (packet, is_empty)
}

pub fn build_vendor_buy_packet_with_status(
    world: Option<&World>,
    container_serial: u32,
    inventory: &VendorInventoryComponent,
) -> (UoPacket, bool) {
    let assets = crate::core::asset_manager::script_assets();
    build_vendor_buy_packet_with_status_and_assets(
        world,
        assets.as_deref(),
        container_serial,
        inventory,
    )
}

/// 組裝 `0x74 OpenBuyWindow` 封包（不傳入 `world`，僅嘗試 TileData 名稱表，無名時回退空字串）
pub fn build_vendor_buy_packet(
    container_serial: u32,
    inventory: &VendorInventoryComponent,
) -> UoPacket {
    build_vendor_buy_packet_with_status(None, container_serial, inventory).0
}

/// 組裝 `0x9E VendorSellList` 封包並回傳可販售清單是否為空，避免重複計算清單（`[待確認規格]`：賣方清單封包結構）
pub fn build_vendor_sell_packet_with_status(
    world: &World,
    player: Entity,
    vendor_serial: u32,
    inventory: &VendorInventoryComponent,
) -> (UoPacket, bool) {
    let entries = crate::core::ecs::systems::vendor::build_sell_list(world, player, inventory);
    let is_empty = entries.is_empty();
    let packet = UoPacket::VendorSellList {
        vendor_serial,
        items: to_codec_vendor_entries(&entries),
    };
    (packet, is_empty)
}

/// 組裝 `0x9E VendorSellList` 封包（`[待確認規格]`：賣方清單封包結構）
pub fn build_vendor_sell_packet(
    world: &World,
    player: Entity,
    vendor_serial: u32,
    inventory: &VendorInventoryComponent,
) -> UoPacket {
    build_vendor_sell_packet_with_status(world, player, vendor_serial, inventory).0
}

/// 商人購買層級資料缺失或不完整時下發的系統回退提示（E3A2b：不下發 `0x24`/`0x74`/`0x1D`）
pub const VENDOR_BUY_FALLBACK_MSG: &str = "目前無法開啟商人視窗，請稍後重試。";

/// 商人購買層級容器（Layer `0x1A` / `0x1B`）對單一玩家會話的 `0x2E` / `0x25` 同步結果（E3A2a/E3A2b）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VendorShopSyncOutcome {
    pub vendor_serial: u32,
    pub shop_buy_serial: u32,
    pub shop_buy_restock_serial: u32,
    pub equip_packets_sent: usize,
    pub item_packets_sent: usize,
}

struct ShopLayerSyncInput<'a> {
    vendor_serial: u32,
    equip_layer: u8,
    container_entity: Entity,
    container_serial: u32,
    prev_container_serial: Option<u32>,
    prev_items: &'a [SyncedVendorShopItemSnapshot],
    snapshots: &'a [SyncedVendorShopItemSnapshot],
    protected_serials: &'a [u32],
    extra_stale_serials: &'a [u32],
}

/// 擷取商店層容器在 ECS 中現存的所有非零子商品序列號（去重，供 `BuyWindowPrepare` 強制清除殘留）
fn collect_shop_container_child_serials(
    world: &World,
    container_entity: Entity,
    snapshots: &[SyncedVendorShopItemSnapshot],
) -> Vec<u32> {
    let mut serials = Vec::with_capacity(snapshots.len());
    for snap in snapshots {
        if snap.serial != 0 && !serials.contains(&snap.serial) {
            serials.push(snap.serial);
        }
    }
    if let Some(container) = world.get::<Container>(container_entity) {
        for &item_ent in &container.items {
            if let Some(serial) = serial_of(world, item_ent).filter(|&s| s != 0)
                && !serials.contains(&serial)
            {
                serials.push(serial);
            }
        }
    }
    serials
}

fn collect_shop_layer_item_snapshots(
    world: &World,
    items: &[Entity],
) -> Option<Vec<SyncedVendorShopItemSnapshot>> {
    let mut snapshots = Vec::with_capacity(items.len());
    for (idx, &entity) in items.iter().enumerate() {
        let serial = serial_of(world, entity).filter(|&s| s != 0)?;
        let item = world.get::<Item>(entity)?;
        let (x, y) = world
            .get::<ContainerPosition>(entity)
            .map(|p| (p.x, p.y))
            .unwrap_or_else(|| crate::core::ecs::systems::vendor::vendor_shop_item_coords(idx));
        snapshots.push(SyncedVendorShopItemSnapshot {
            serial,
            item_id: item.item_id,
            amount: item.amount,
            x,
            y,
            hue: item.color,
        });
    }
    Some(snapshots)
}

fn emit_stale_vendor_shop_deletes(
    world: &mut World,
    session_id: SessionId,
    stale_serials: &[u32],
    protected_serials: &[u32],
) {
    let mut sent = Vec::new();
    for &serial in stale_serials {
        if serial == 0 || protected_serials.contains(&serial) || sent.contains(&serial) {
            continue;
        }
        send_packet(world, session_id, UoPacket::DeleteObject { serial });
        sent.push(serial);
    }
}

fn sync_single_vendor_shop_layer(
    world: &mut World,
    session_id: SessionId,
    input: ShopLayerSyncInput<'_>,
) -> (Vec<SyncedVendorShopItemSnapshot>, usize, usize) {
    let container_hue = world
        .get::<Item>(input.container_entity)
        .map(|item| item.color)
        .unwrap_or(0);
    // ClassicUO 硬不變量：0x2E 必須使用 0x0E75（不可使用 0x2AF8，避免觸發 SortContents(x)）。
    let container_graphic = ITEM_ID_VENDOR_SHOP_CONTAINER;

    let need_equip = input.prev_container_serial != Some(input.container_serial);
    let mut stale = Vec::with_capacity(
        input.prev_items.len() + input.extra_stale_serials.len() + usize::from(need_equip),
    );
    if need_equip {
        for prev in input.prev_items {
            stale.push(prev.serial);
        }
        if let Some(prev_container) = input.prev_container_serial {
            stale.push(prev_container);
        }
    } else {
        for prev in input.prev_items {
            if input.snapshots.iter().all(|curr| curr.serial != prev.serial) {
                stale.push(prev.serial);
            }
        }
    }
    stale.extend_from_slice(input.extra_stale_serials);
    emit_stale_vendor_shop_deletes(world, session_id, &stale, input.protected_serials);

    let mut equip_sent = 0usize;
    if need_equip {
        send_packet(
            world,
            session_id,
            UoPacket::EquipUpdate {
                item_serial: input.container_serial,
                item_id: container_graphic,
                layer: input.equip_layer,
                parent_serial: input.vendor_serial,
                hue: container_hue,
            },
        );
        equip_sent = 1;
    }

    let mut item_sent = 0usize;
    // ClassicUO 硬不變量：當容器圖形非 0x2AF8（即 0x0E75）時，0x25 插入順序必須為 0x74 價格陣列之逆序。
    for &snap in input.snapshots.iter().rev() {
        let already_synced = !need_equip && input.prev_items.contains(&snap);
        if already_synced {
            continue;
        }
        send_packet(
            world,
            session_id,
            UoPacket::AddToContainer(ContainerItemInfo {
                serial: snap.serial,
                item_id: snap.item_id,
                amount: snap.amount,
                x: snap.x,
                y: snap.y,
                container: input.container_serial,
                hue: snap.hue,
            }),
        );
        item_sent += 1;
    }

    (input.snapshots.to_vec(), equip_sent, item_sent)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VendorShopLayerSyncMode {
    /// 完整同步 `0x1A` 與 `0x1B` 兩層容器與子商品（供 AOI／存檔還原路徑使用）
    FullLayers,
    /// 購買視窗前準備：保留 `0x1B` 層容器 `0x2E` 同步，清除客戶端殘留子商品並禁止對 `0x1B` 發送 `0x25`
    BuyWindowPrepare,
}

fn sync_validated_vendor_shop_layers_to_session(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    vendor: Entity,
    links: VendorShopContainers,
    mode: VendorShopLayerSyncMode,
) -> Option<VendorShopSyncOutcome> {
    let Some(vendor_serial) = serial_of(world, vendor).filter(|&s| s != 0) else {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    };
    if !is_vendor_shop_layers_complete(world, vendor) {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    }

    let buy_active = collect_active_shop_layer_items(world, vendor, layer::SHOP_BUY);
    let restock_active = collect_active_shop_layer_items(world, vendor, layer::SHOP_BUY_RESTOCK);
    let Some(buy_snapshots) = collect_shop_layer_item_snapshots(world, &buy_active) else {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    };
    let Some(restock_snapshots) = collect_shop_layer_item_snapshots(world, &restock_active) else {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    };
    let target_restock_snapshots: &[SyncedVendorShopItemSnapshot] = match mode {
        VendorShopLayerSyncMode::FullLayers => &restock_snapshots,
        VendorShopLayerSyncMode::BuyWindowPrepare => &[],
    };
    let restock_extra_stale = match mode {
        VendorShopLayerSyncMode::FullLayers => Vec::new(),
        VendorShopLayerSyncMode::BuyWindowPrepare => collect_shop_container_child_serials(
            world,
            links.shop_buy_restock_container,
            &restock_snapshots,
        ),
    };

    let mut protected_serials =
        Vec::with_capacity(buy_snapshots.len() + target_restock_snapshots.len() + 2);
    protected_serials.push(links.shop_buy_serial);
    protected_serials.push(links.shop_buy_restock_serial);
    for snap in buy_snapshots.iter().chain(target_restock_snapshots.iter()) {
        protected_serials.push(snap.serial);
    }

    let prev_same_session = world
        .get::<VendorShopSyncState>(player)
        .and_then(|state| state.vendors.get(&vendor))
        .filter(|entry| entry.session_id == session_id.0)
        .cloned();

    let (prev_buy_serial, prev_buy_items, prev_restock_serial, prev_restock_items) =
        match &prev_same_session {
            Some(entry) if entry.vendor_serial == vendor_serial => (
                Some(entry.shop_buy_serial),
                entry.buy_items.as_slice(),
                Some(entry.shop_buy_restock_serial),
                entry.restock_items.as_slice(),
            ),
            Some(entry) => {
                // 同 Entity ID 遭新 serial 商人重用時，僅針對原同會話清理舊殘留物件
                let stale = entry.all_synced_serials();
                emit_stale_vendor_shop_deletes(world, session_id, &stale, &protected_serials);
                (None, &[][..], None, &[][..])
            }
            None => (None, &[][..], None, &[][..]),
        };

    let buy_input = ShopLayerSyncInput {
        vendor_serial,
        equip_layer: layer::SHOP_BUY,
        container_entity: links.shop_buy_container,
        container_serial: links.shop_buy_serial,
        prev_container_serial: prev_buy_serial,
        prev_items: prev_buy_items,
        snapshots: &buy_snapshots,
        protected_serials: &protected_serials,
        extra_stale_serials: &[],
    };
    let restock_input = ShopLayerSyncInput {
        vendor_serial,
        equip_layer: layer::SHOP_BUY_RESTOCK,
        container_entity: links.shop_buy_restock_container,
        container_serial: links.shop_buy_restock_serial,
        prev_container_serial: prev_restock_serial,
        prev_items: prev_restock_items,
        snapshots: target_restock_snapshots,
        protected_serials: &protected_serials,
        extra_stale_serials: &restock_extra_stale,
    };
    let (
        (buy_items, buy_equip_sent, buy_item_sent),
        (restock_items, restock_equip_sent, restock_item_sent),
    ) = match mode {
        VendorShopLayerSyncMode::FullLayers => (
            sync_single_vendor_shop_layer(world, session_id, buy_input),
            sync_single_vendor_shop_layer(world, session_id, restock_input),
        ),
        // 先完成 0x1B 的 0x2E／0x1D 清空，再下發 0x1A 的 0x2E／0x25，確保封包類型序為 0x2E -> 0x25 -> 0x3C -> 0x74 -> 0x24
        VendorShopLayerSyncMode::BuyWindowPrepare => {
            let restock_res = sync_single_vendor_shop_layer(world, session_id, restock_input);
            let buy_res = sync_single_vendor_shop_layer(world, session_id, buy_input);
            (buy_res, restock_res)
        }
    };

    let new_entry = SyncedVendorShopEntry {
        session_id: session_id.0,
        vendor_serial,
        shop_buy_serial: links.shop_buy_serial,
        shop_buy_restock_serial: links.shop_buy_restock_serial,
        buy_items,
        restock_items,
    };
    let dead_vendors: Vec<Entity> = world
        .get::<VendorShopSyncState>(player)
        .map(|state| {
            state
                .vendors
                .keys()
                .copied()
                .filter(|&v| v != vendor && !world.entities().contains(v))
                .collect()
        })
        .unwrap_or_default();
    if let Some(mut state) = world.get_mut::<VendorShopSyncState>(player) {
        for dead in dead_vendors {
            state.vendors.remove(&dead);
        }
        state.vendors.insert(vendor, new_entry);
    } else {
        let mut state = VendorShopSyncState::default();
        state.vendors.insert(vendor, new_entry);
        world.entity_mut(player).insert(state);
    }

    Some(VendorShopSyncOutcome {
        vendor_serial,
        shop_buy_serial: links.shop_buy_serial,
        shop_buy_restock_serial: links.shop_buy_restock_serial,
        equip_packets_sent: buy_equip_sent + restock_equip_sent,
        item_packets_sent: buy_item_sent + restock_item_sent,
    })
}

/// 同步指定商人的 Layer `0x1A`／`0x1B` 購買容器（`0x2E EquipUpdate`）與購買商品（`0x25 AddToContainer`）
/// 至玩家當前連線會話（E3A2a/E3A2b：不下發 `0x24`/`0x74`；層級資料缺失或不完整時下發系統回退提示）。
pub fn sync_vendor_shop_containers_to_player(
    world: &mut World,
    player: Entity,
    vendor: Entity,
) -> Option<VendorShopSyncOutcome> {
    let session_id = world.get::<SessionLink>(player)?.session_id;
    sync_vendor_shop_containers_to_session(world, session_id, player, vendor)
}

/// 同步指定商人的 Layer `0x1A`／`0x1B` 購買容器（`0x2E EquipUpdate`）與購買商品（`0x25 AddToContainer`）
/// 至指定會話（E3A2a/E3A2b：不下發 `0x24`/`0x74`；層級資料缺失或不完整時下發系統回退提示且不發 `0x1D`）。
pub fn sync_vendor_shop_containers_to_session(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    vendor: Entity,
) -> Option<VendorShopSyncOutcome> {
    if world.get_entity(player).is_err() {
        return None;
    }
    if world.get_entity(vendor).is_err() || serial_of(world, vendor).filter(|&s| s != 0).is_none() {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    }
    let Some(links) = ensure_vendor_shop_containers(world, vendor) else {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    };
    sync_validated_vendor_shop_layers_to_session(
        world,
        session_id,
        player,
        vendor,
        links,
        VendorShopLayerSyncMode::FullLayers,
    )
}

/// 購買前驗證現有層級容器與商品（不自動重建缺失容器）並同步增量；
/// 若層級容器／商品缺失或不完整，抑制 `0x24`/`0x74`/`0x1D` 並下發回退系統訊息（E3A2b）。
/// 同時確保 `0x1B` 保留 `0x2E` 容器且客戶端無殘留子商品（以 `0x1D` 清除既有 `0x1B` 子項，不下發 `0x25`）。
pub fn prepare_vendor_buy_layers_or_fallback(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    vendor: Entity,
) -> Option<VendorShopSyncOutcome> {
    if world.get_entity(player).is_err() {
        return None;
    }
    let Some(links) = world.get::<VendorShopContainers>(vendor).copied() else {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    };
    if !is_vendor_shop_layers_complete(world, vendor) {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return None;
    }
    sync_validated_vendor_shop_layers_to_session(
        world,
        session_id,
        player,
        vendor,
        links,
        VendorShopLayerSyncMode::BuyWindowPrepare,
    )
}

/// 依玩家當前會話驗證現有商人購買層級容器與商品；缺失或不完整時下發回退系統訊息（不下發 `0x24`/`0x74`/`0x1D`）。
pub fn prepare_vendor_buy_layers_to_player(
    world: &mut World,
    player: Entity,
    vendor: Entity,
) -> Option<VendorShopSyncOutcome> {
    let session_id = world.get::<SessionLink>(player)?.session_id;
    prepare_vendor_buy_layers_or_fallback(world, session_id, player, vendor)
}

/// 商人購買視窗封包序列（`0x3C` -> `0x74` -> 可選 `0x24` 最後；省略 `0x24` 時 `0x74` 仍可建構 ShopGump）。
#[derive(Debug, Clone)]
pub struct VendorBuyWindowPackets {
    pub buy_content: UoPacket,
    pub buy_list: UoPacket,
    pub display_buy_list: Option<UoPacket>,
}

/// 自商人 Layer `0x1A` 活躍商品實體組裝 `0x3C` -> `0x74` -> 可選 `0x24` 封包序列。
///
/// - `0x3C`: 依 `collect_active_shop_layer_items(..., SHOP_BUY)` 順序建立，
///   每筆 `x = i + 1, y = 1, container = shop_buy_serial`
/// - `0x74`: `container_serial = shop_buy_serial`，items 為 `0x3C` 容器序的反序
///   （ClassicUO 非 `0x2AF8` 圖形時從串列尾反讀 price，故 price 陣列需反序），`desc` 經
///   `vendor_item_display_name` 解析（ECS `Item.name` → TileData 名稱 → 空字串；
///   `item_0x####` 機器名一律視同無名）。
/// - `0x24`（可選、最後）：僅在 `include_display_buy_list == true` 時產生 `vendor_serial` + `gump_id = 0x0030`。
/// - 任一欄位缺失、無可購商品或超過 `u8::MAX` 筆數時回傳 `None`。
pub fn build_vendor_buy_window_packets_with_options(
    world: &World,
    vendor: Entity,
    vendor_serial: u32,
    shop_buy_serial: u32,
    include_display_buy_list: bool,
) -> Option<VendorBuyWindowPackets> {
    if vendor_serial == 0 || shop_buy_serial == 0 {
        return None;
    }
    let buy_active = collect_active_shop_layer_items(world, vendor, layer::SHOP_BUY);
    if buy_active.is_empty() || buy_active.len() > usize::from(u8::MAX) {
        return None;
    }

    let mut content_items = Vec::with_capacity(buy_active.len());
    let mut buy_entries = Vec::with_capacity(buy_active.len());
    for (idx, &item_entity) in buy_active.iter().enumerate() {
        let item_serial = serial_of(world, item_entity).filter(|&s| s != 0)?;
        let item = world.get::<Item>(item_entity)?;
        let buy_item = world.get::<VendorBuyItem>(item_entity)?;
        if buy_item.vendor != vendor || buy_item.layer != layer::SHOP_BUY {
            return None;
        }
        let x = u16::try_from(idx).unwrap_or(u16::MAX - 1).saturating_add(1);
        content_items.push(ContainerItemInfo {
            serial: item_serial,
            item_id: item.item_id,
            amount: item.amount,
            x,
            y: 1,
            container: shop_buy_serial,
            hue: item.color,
        });
        buy_entries.push(VendorBuyEntry {
            price: i32::try_from(buy_item.price).unwrap_or(i32::MAX),
            desc: vendor_item_display_name(Some(world), item_serial, item.item_id),
        });
    }

    // 0x74 的 price 陣列須為 0x3C 容器序的反序：ClassicUO 非 0x2AF8 圖形時
    // 從容器串列尾端反讀 price（PacketHandlers.cs:2724-2741），故 price[0] 對應最後一項。
    buy_entries.reverse();

    Some(VendorBuyWindowPackets {
        buy_content: UoPacket::ContainerContent {
            items: content_items,
        },
        buy_list: UoPacket::OpenBuyWindow {
            container_serial: shop_buy_serial,
            items: buy_entries,
        },
        display_buy_list: include_display_buy_list.then_some(UoPacket::ContainerOpen {
            serial: vendor_serial,
            gump_id: VENDOR_BUY_GUMP_ID,
        }),
    })
}

/// 依 E3A/E3B 規範驗證層容器並下發商人購買視窗：
/// 先確保 `0x1A`/`0x1B` 層容器完整且已透過 `0x2E`（圖形 `0x0E75`）與逆序 `0x25` 同步至會話，
/// 空庫存僅回傳提示不開破窗；非空時依 `0x3C` -> `0x74` -> 可選 `0x24`（最後）順序發送。
pub fn try_open_vendor_buy_window_with_options<F, E>(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    vendor: Entity,
    vendor_serial: u32,
    include_display_buy_list: bool,
    mut send_pkt: F,
) where
    F: FnMut(&mut World, SessionId, UoPacket) -> Result<(), E>,
    E: std::fmt::Display,
{
    if world.get::<VendorInventoryComponent>(vendor).is_none() {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return;
    }
    let Some(outcome) = prepare_vendor_buy_layers_or_fallback(world, session_id, player, vendor)
    else {
        return;
    };
    if collect_active_shop_layer_items(world, vendor, layer::SHOP_BUY).is_empty() {
        send_sys_message(world, session_id, "本店暫無商品，無法購買。");
        return;
    }
    let Some(pkts) = build_vendor_buy_window_packets_with_options(
        world,
        vendor,
        vendor_serial,
        outcome.shop_buy_serial,
        include_display_buy_list,
    ) else {
        send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
        return;
    };

    let mut seq = Vec::with_capacity(3);
    seq.push(pkts.buy_content);
    seq.push(pkts.buy_list);
    if let Some(display_buy_list) = pkts.display_buy_list {
        seq.push(display_buy_list);
    }
    for pkt in seq {
        if let Err(e) = send_pkt(world, session_id, pkt) {
            warn!("⚠️ 下發商人視窗失敗 ({}): {}", session_id, e);
            send_sys_message(world, session_id, VENDOR_BUY_FALLBACK_MSG);
            return;
        }
    }
}

/// 依 E3A/E3B 規範驗證層容器並下發商人購買視窗（預設附加 `0x24` `gump_id=0x0030` 置於最後）。
pub fn try_open_vendor_buy_window_with<F, E>(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    vendor: Entity,
    vendor_serial: u32,
    send_pkt: F,
) where
    F: FnMut(&mut World, SessionId, UoPacket) -> Result<(), E>,
    E: std::fmt::Display,
{
    try_open_vendor_buy_window_with_options(
        world,
        session_id,
        player,
        vendor,
        vendor_serial,
        true,
        send_pkt,
    );
}

/// 雙擊商人或直接由 ECS 觸發開啟購買視窗的統一入口（最後附加 `0x24` `gump_id=0x0030`）。
pub fn open_vendor_buy_window(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    vendor: Entity,
    vendor_serial: u32,
) {
    try_open_vendor_buy_window_with_options(
        world,
        session_id,
        player,
        vendor,
        vendor_serial,
        true,
        |w, sid, pkt| {
            send_packet(w, sid, pkt);
            Ok::<(), std::convert::Infallible>(())
        },
    );
}

/// 清理指定商人的層級容器、商品實體、序列號映射及各玩家會話同步狀態（E3A2b）。
///
/// 清理前會通知仍在線且曾同步過該商人的玩家會話移除舊商品與容器物件，避免客戶端殘留過期物品。
pub fn cleanup_vendor_shop_sync_and_containers(
    world: &mut World,
    vendor: Entity,
) -> VendorShopCleanupReport {
    let pending_clears: Vec<(SessionId, Vec<u32>)> = {
        let mut query = world.query::<(&VendorShopSyncState, &SessionLink)>();
        query
            .iter(world)
            .filter_map(|(state, link)| {
                let entry = state.vendors.get(&vendor)?;
                (entry.session_id == link.session_id.0)
                    .then(|| (link.session_id, entry.all_synced_serials()))
            })
            .collect()
    };
    if world.get_resource::<EcsNetworkBridge>().is_some() {
        for (sid, serials) in pending_clears {
            emit_stale_vendor_shop_deletes(world, sid, &serials, &[]);
        }
    }
    cleanup_vendor_shop_containers(world, vendor)
}

fn send_container_view(world: &mut World, session_id: SessionId, serial: u32, items: Vec<Entity>) {
    send_container_view_with_gump(world, session_id, serial, BACKPACK_GUMP_ID, items);
}

/// 進世界或同步背包時下發玩家背包容器 (`0x24` ContainerOpen + `0x3C` ContainerContent)
pub fn send_player_backpack(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
) {
    send_player_backpack_to(world, session_id, player, player_serial);
}

/// 將指定玩家的背包容器下發給任意會話（GM `[viewpack` 遠端檢視）。
pub fn send_player_backpack_to(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
) {
    let bp_serial = player_backpack_serial(world, player, player_serial);
    let items = player_root_container(world, player)
        .and_then(|bp| world.get::<Container>(bp).map(|c| c.items.clone()))
        .or_else(|| world.get::<Inventory>(player).map(|inv| inv.items.clone()))
        .unwrap_or_default();
    send_container_view(world, session_id, bp_serial, items);
}

/// 建立並註冊玩家個人銀行箱容器（掛在 Layer `0x1D`）
fn spawn_bank_box_container(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    expected_serial: u32,
) -> Option<(Entity, u32)> {
    let entity = world
        .spawn((
            Item {
                item_id: ITEM_ID_BANK_BOX,
                amount: 1,
                weight: 0,
                movable: false,
                name: "Bank Box".to_string(),
                ..Item::default()
            },
            Container {
                max_items: BANK_BOX_MAX_ITEMS,
                max_weight: BANK_BOX_MAX_WEIGHT,
                ..Container::default()
            },
            ItemLocation::Equipped {
                owner: player,
                layer: layer::BANK_BOX,
            },
        ))
        .id();
    // 推導序列號可能已被動態物品分配器或已銷毀的陳舊實體占用；
    // 先回收已不在 World 中的陳舊映射，若仍被活體占用則改配新序列號，
    // 避免銀行箱因序列號碰撞而完全無法開啟。
    let stale_bank_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(expected_serial))
        .is_some_and(|mapped| !world.entities().contains(mapped));
    if stale_bank_serial
        && let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
    {
        mapping.unregister_serial(expected_serial);
    }
    let serial = {
        let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() else {
            world.despawn(entity);
            return None;
        };
        let adopted = if mapping.register_entity_with_serial(entity, expected_serial) {
            Some(expected_serial)
        } else {
            warn!(
                "⚠️ 玩家 0x{:08X} 的銀行箱推導序列號 0x{:08X} 已被占用，改分配新序列號",
                player_serial, expected_serial
            );
            mapping
                .allocate_item_serial()
                .filter(|serial| mapping.register_entity_with_serial(entity, *serial))
        };
        adopted
    };
    let Some(serial) = serial else {
        warn!(
            "⚠️ 無法為玩家 0x{:08X} 的銀行箱分配序列號",
            player_serial
        );
        world.despawn(entity);
        return None;
    };
    Some((entity, serial))
}

/// 查找世界中既有的玩家個人銀行箱容器（供角色載入或 `BankBox` 索引遺失時重建綁定）
fn find_existing_bank_box_container(
    world: &mut World,
    player: Entity,
    expected_serial: u32,
) -> Option<(Entity, u32)> {
    if let Some(mapped_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(expected_serial))
        && world.get::<Container>(mapped_entity).is_some()
        && matches!(
            world.get::<ItemLocation>(mapped_entity),
            Some(ItemLocation::Equipped {
                owner,
                layer: layer::BANK_BOX,
            }) if *owner == player
        )
    {
        return Some((mapped_entity, expected_serial));
    }

    let mut query = world.query_filtered::<(Entity, &ItemLocation), With<Container>>();
    let found = query
        .iter(world)
        .find_map(|(entity, location)| match location {
            ItemLocation::Equipped {
                owner,
                layer: layer::BANK_BOX,
            } if *owner == player => Some(entity),
            _ => None,
        })?;

    let existing_serial = serial_of(world, found);
    if let Some(serial) = existing_serial {
        return Some((found, serial));
    }

    let registered = world
        .get_resource_mut::<EntityMappingManager>()
        .and_then(|mut mapping| {
            if mapping.register_entity_with_serial(found, expected_serial) {
                Some(expected_serial)
            } else {
                warn!(
                    "⚠️ 玩家 {:?} 既有銀行箱推導序列號 0x{:08X} 已被占用，改分配新序列號",
                    player, expected_serial
                );
                mapping
                    .allocate_item_serial()
                    .filter(|serial| mapping.register_entity_with_serial(found, *serial))
            }
        });
    registered.map(|serial| (found, serial))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BankBoxOpenFailure {
    MissingSessionLink,
    MissingPlayerSerial,
    ContainerUnavailable,
}

/// 標記玩家當前連線已向客戶端下發過銀行箱 `0x2E EquipUpdate`（Layer `0x1D`），
/// 避免重登預建 `BankBox` 時漏發 `0x2E`，也避免同連線重開時重複下發。
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct BankBoxEquipSynced;

/// 登入／創角時確保玩家持有有效的個人銀行箱容器與 [`BankBox`] 元件（純 ECS 初始化，不下發封包）。
///
/// 登入初始化封包的 `0x2E` 須排在 `0x55 LoginComplete` 之後下發，因此由登入流程統一補發並標記 [`BankBoxEquipSynced`]；
/// 若未經登入流程直接開箱，[`ensure_bank_box_container_with_hints`] 也會偵測缺少 [`BankBoxEquipSynced`] 並補發一次 `0x2E`。
fn ensure_bank_box_initialized_for_login(
    world: &mut World,
    player: Entity,
    player_serial: u32,
) -> Option<(Entity, u32)> {
    if let Some(bank) = world.get::<BankBox>(player).copied() {
        let valid_container = world.get::<Container>(bank.container).is_some()
            && matches!(
                world.get::<ItemLocation>(bank.container),
                Some(ItemLocation::Equipped {
                    owner,
                    layer: layer::BANK_BOX,
                }) if *owner == player
            );
        if valid_container && let Some(actual_serial) = serial_of(world, bank.container) {
            if actual_serial != bank.serial {
                world.entity_mut(player).insert(BankBox {
                    container: bank.container,
                    serial: actual_serial,
                });
            }
            return Some((bank.container, actual_serial));
        }
    }

    let expected_serial = bank_box_serial(player_serial);
    let (bank_entity, bank_serial) =
        find_existing_bank_box_container(world, player, expected_serial)
            .or_else(|| spawn_bank_box_container(world, player, player_serial, expected_serial))?;
    world.entity_mut(player).insert(BankBox {
        container: bank_entity,
        serial: bank_serial,
    });
    Some((bank_entity, bank_serial))
}

fn resolve_player_serial_for_bank(
    world: &World,
    player: Entity,
    serial_hint: Option<u32>,
) -> Option<u32> {
    serial_of(world, player)
        .or(serial_hint)
        .or_else(|| world.get::<NetworkSerial>(player).map(|ns| ns.serial))
        .or_else(|| world.get::<SessionLink>(player).map(|link| link.player_serial))
}

/// 建立或載入玩家個人銀行箱容器，並下發容器外觀與內部既有物品列表至客戶端。
///
/// ## `[待確認規格]`
/// - **容器外觀同步 (`0x2E` `EquipUpdate`)**：目前僅在 `Created` 與 `Loaded` 時下發 `0x2E`（`layer = 0x1D`），
///   重開既有容器時不重發；對標 ServUO / ClassicUO `7.0.102.3` 是否每次開啟皆須重發 `0x2E` 或改由 `0x78` 同步待確認。
/// - **開啟容器封包 (`0x24` `ContainerOpen`)**：目前沿用 `BANK_BOX_GUMP_ID` (`0x0049`) 與固定 2-byte `0x007D`；
///   ClassicUO `7.0.102.3` 實際 `container_type` / HS 擴展欄位待確認。
/// - **序列號與容量**：序列號採 `0x4000_0000 | ((player_serial & 0x3FFF_FFFF) ^ 0x2000_0000)`，容量預設 `125` 件 / `1600` 負重，均待確認。
pub fn open_or_load_bank_box(world: &mut World, player: Entity) -> Option<BankBoxOpenResult> {
    open_or_load_bank_box_with_hints(world, player, None, None).ok()
}

fn open_or_load_bank_box_with_hints(
    world: &mut World,
    player: Entity,
    session_hint: Option<SessionId>,
    serial_hint: Option<u32>,
) -> Result<BankBoxOpenResult, BankBoxOpenFailure> {
    let session_id = session_hint
        .or_else(|| world.get::<SessionLink>(player).map(|link| link.session_id))
        .ok_or(BankBoxOpenFailure::MissingSessionLink)?;
    let (container, serial, status) =
        ensure_bank_box_container_with_hints(world, player, session_id, serial_hint)?;
    let items = world
        .get::<Container>(container)
        .map(|c| c.items.clone())
        .unwrap_or_default();
    let item_count = items.len();
    send_container_view_with_gump(world, session_id, serial, BANK_BOX_GUMP_ID, items);

    Ok(BankBoxOpenResult {
        container,
        serial,
        status,
        item_count,
    })
}

/// 將指定玩家的銀行箱容器下發給任意會話（GM `[viewbank` 遠端檢視）。
pub fn send_player_bank_box_to(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
) -> Option<BankBoxOpenResult> {
    let (container, serial, status) =
        ensure_bank_box_container_with_hints(world, player, session_id, None).ok()?;
    let items = world
        .get::<Container>(container)
        .map(|c| c.items.clone())
        .unwrap_or_default();
    let item_count = items.len();
    send_container_view_with_gump(world, session_id, serial, BANK_BOX_GUMP_ID, items);
    Some(BankBoxOpenResult {
        container,
        serial,
        status,
        item_count,
    })
}

/// 建立或載入玩家銀行箱容器；僅在 `Created` / `Loaded` 時同步 `0x2E` 外觀封包。
fn ensure_bank_box_container(
    world: &mut World,
    player: Entity,
) -> Option<(Entity, u32, BankBoxOpenStatus)> {
    let session_id = world
        .get::<SessionLink>(player)
        .map(|link| link.session_id)?;
    ensure_bank_box_container_with_hints(world, player, session_id, None).ok()
}

/// 建立或載入玩家銀行箱容器（支援傳入 `serial_hint`）；僅在 `Created` / `Loaded` 時同步 `0x2E` 外觀封包。
fn ensure_bank_box_container_with_hints(
    world: &mut World,
    player: Entity,
    session_id: SessionId,
    serial_hint: Option<u32>,
) -> Result<(Entity, u32, BankBoxOpenStatus), BankBoxOpenFailure> {
    let player_serial = resolve_player_serial_for_bank(world, player, serial_hint)
        .ok_or(BankBoxOpenFailure::MissingPlayerSerial)?;

    let existing = world.get::<BankBox>(player).copied().and_then(|bank| {
        let valid_container = world.get::<Container>(bank.container).is_some()
            && matches!(
                world.get::<ItemLocation>(bank.container),
                Some(ItemLocation::Equipped {
                    owner,
                    layer: layer::BANK_BOX,
                }) if *owner == player
            );
        if !valid_container {
            return None;
        }
        match serial_of(world, bank.container) {
            Some(actual_serial) if actual_serial == bank.serial => {
                Some((bank.container, bank.serial, BankBoxOpenStatus::Existing))
            }
            Some(actual_serial) => {
                warn!(
                    "⚠️ 玩家 0x{:08X} 的 BankBox 序列號不符（元件=0x{:08X}, 映射=0x{:08X}），同步修正",
                    player_serial, bank.serial, actual_serial
                );
                Some((bank.container, actual_serial, BankBoxOpenStatus::Loaded))
            }
            None => None,
        }
    });

    let (container, serial, status) = match existing {
        Some((container, serial, BankBoxOpenStatus::Existing)) => {
            if world.get::<BankBoxEquipSynced>(player).is_none() {
                send_packet(
                    world,
                    session_id,
                    UoPacket::EquipUpdate {
                        item_serial: serial,
                        item_id: ITEM_ID_BANK_BOX,
                        layer: layer::BANK_BOX,
                        parent_serial: player_serial,
                        hue: 0,
                    },
                );
                world.entity_mut(player).insert(BankBoxEquipSynced);
            }
            (container, serial, BankBoxOpenStatus::Existing)
        }
        Some((container, serial, status)) => {
            world
                .entity_mut(player)
                .insert((BankBox { container, serial }, BankBoxEquipSynced));
            send_packet(
                world,
                session_id,
                UoPacket::EquipUpdate {
                    item_serial: serial,
                    item_id: ITEM_ID_BANK_BOX,
                    layer: layer::BANK_BOX,
                    parent_serial: player_serial,
                    hue: 0,
                },
            );
            (container, serial, status)
        }
        None => {
            let expected_serial = bank_box_serial(player_serial);
            let (entity, serial, status) = if let Some((loaded_entity, loaded_serial)) =
                find_existing_bank_box_container(world, player, expected_serial)
            {
                (loaded_entity, loaded_serial, BankBoxOpenStatus::Loaded)
            } else {
                let (entity, serial) =
                    spawn_bank_box_container(world, player, player_serial, expected_serial)
                        .ok_or(BankBoxOpenFailure::ContainerUnavailable)?;
                (entity, serial, BankBoxOpenStatus::Created)
            };

            world.entity_mut(player).insert((
                BankBox {
                    container: entity,
                    serial,
                },
                BankBoxEquipSynced,
            ));
            // `[待確認規格]` 建立或載入時下發 0x2E 裝備封包同步銀行箱外觀至 Layer 0x1D
            send_packet(
                world,
                session_id,
                UoPacket::EquipUpdate {
                    item_serial: serial,
                    item_id: ITEM_ID_BANK_BOX,
                    layer: layer::BANK_BOX,
                    parent_serial: player_serial,
                    hue: 0,
                },
            );
            (entity, serial, status)
        }
    };

    Ok((container, serial, status))
}

/// 開啟玩家銀行箱（附帶已驗證的會話與玩家序列號，供語音指令等入口使用）：
/// 即使 `player` 缺少 `SessionLink` 或映射表未註冊玩家序列號，也能記錄含
/// `player_serial` 與 `session_id` 的診斷日誌並向客戶端下發系統訊息。
pub fn open_bank_box_for_session(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
) {
    let Err(failure) =
        open_or_load_bank_box_with_hints(world, player, Some(session_id), Some(player_serial))
    else {
        return;
    };

    warn!(
        "⚠️ 銀行箱開啟失敗: entity={:?} serial=0x{:08X} session={:?} reason={:?}",
        player, player_serial, session_id, failure
    );
    send_sys_message(world, session_id, "銀行箱目前無法開啟，請稍後再試。");
}

/// 開啟玩家銀行箱：首次開啟時生成掛在 Layer `0x1D` 的容器並以 `0x2E` 下發裝備，
/// 之後重開沿用同一容器（物品保留）。
///
/// 開啟失敗（缺 [`SessionLink`]、缺序列號、容器建立或序列號分配失敗）過去被 `let _ =`
/// 完全吞掉，玩家端毫無反應也無日誌。此處改為留下 `warn!` 診斷，並在仍能取得會話時
/// 下發系統訊息，讓「部分角色無法開啟銀行箱」可被回報與追查。
pub fn open_bank_box(world: &mut World, player: Entity) {
    let Err(failure) = open_or_load_bank_box_with_hints(world, player, None, None) else {
        return;
    };

    let session_id = world.get::<SessionLink>(player).map(|link| link.session_id);
    let player_serial = resolve_player_serial_for_bank(world, player, None);
    warn!(
        "⚠️ 銀行箱開啟失敗: entity={:?} serial={:?} session={:?} reason={:?}",
        player, player_serial, session_id, failure
    );

    if let Some(session_id) = session_id {
        send_sys_message(world, session_id, "銀行箱目前無法開啟，請稍後再試。");
    }
}

/// 銀行箱內的黃金總額
pub fn bank_box_gold(world: &World, player: Entity) -> u32 {
    let Some(container) = world
        .get::<BankBox>(player)
        .and_then(|bank| world.get::<Container>(bank.container))
    else {
        return 0;
    };
    container
        .items
        .iter()
        .filter_map(|&entity| world.get::<Item>(entity))
        .filter(|item| item.item_id == ITEM_ID_GOLD)
        .map(|item| u32::from(item.amount))
        .sum()
}

/// 從銀行箱提領黃金（`None` 代表全額），回傳實際提領數量並放入背包。
pub fn bank_box_withdraw_gold(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    amount: Option<u32>,
) -> u32 {
    let Some(bank) = world.get::<BankBox>(player).copied() else {
        return 0;
    };
    let (stacks, total) = {
        let Some(container) = world.get::<Container>(bank.container) else {
            return 0;
        };
        let stacks: Vec<(Entity, u16)> = container
            .items
            .iter()
            .filter_map(|&entity| {
                world
                    .get::<Item>(entity)
                    .filter(|item| item.item_id == ITEM_ID_GOLD)
                    .map(|item| (entity, item.amount))
            })
            .collect();
        let total: u32 = stacks.iter().map(|&(_, amount)| u32::from(amount)).sum();
        (stacks, total)
    };

    let wanted = amount.unwrap_or(total).min(total);
    let mut remaining = wanted;
    for (entity, stack_amount) in stacks {
        if remaining == 0 {
            break;
        }
        let take = u32::from(stack_amount).min(remaining);
        let left = u32::from(stack_amount) - take;
        if left == 0 {
            if let Some(mut container) = world.get_mut::<Container>(bank.container) {
                container.remove_item(entity, stack_amount);
            }
            if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                mapping.unregister_entity(entity);
            }
            world.despawn(entity);
        } else if let Some(mut item) = world.get_mut::<Item>(entity) {
            item.amount = left as u16;
            item.weight = gold_stack_weight(item.amount);
        }
        remaining -= take;
    }

    let withdrawn = wanted - remaining;
    if withdrawn > 0 {
        deposit_gold_to_backpack(world, player, player_serial, withdrawn as u16);
    }
    withdrawn
}

/// 由銀行箱直接扣除指定金幣（系統性支出，如復活費用）。
///
/// 僅在銀行總額足夠時才扣款；不足時回傳 `false` 且不變更任何金幣堆疊（零副作用）。
pub fn bank_box_spend_gold(world: &mut World, player: Entity, amount: u32) -> bool {
    if amount == 0 {
        return true;
    }
    let Some(bank) = world.get::<BankBox>(player).copied() else {
        return false;
    };
    let (stacks, total) = {
        let Some(container) = world.get::<Container>(bank.container) else {
            return false;
        };
        let stacks: Vec<(Entity, u16)> = container
            .items
            .iter()
            .filter_map(|&entity| {
                world
                    .get::<Item>(entity)
                    .filter(|item| item.item_id == ITEM_ID_GOLD)
                    .map(|item| (entity, item.amount))
            })
            .collect();
        let total: u32 = stacks.iter().map(|&(_, amount)| u32::from(amount)).sum();
        (stacks, total)
    };

    if total < amount {
        return false;
    }

    let mut remaining = amount;
    for (entity, stack_amount) in stacks {
        if remaining == 0 {
            break;
        }
        let take = u32::from(stack_amount).min(remaining);
        let left = u32::from(stack_amount) - take;
        if left == 0 {
            if let Some(mut container) = world.get_mut::<Container>(bank.container) {
                container.remove_item(entity, stack_amount);
            }
            if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                mapping.unregister_entity(entity);
            }
            world.despawn(entity);
        } else if let Some(mut item) = world.get_mut::<Item>(entity) {
            item.amount = left as u16;
            item.weight = gold_stack_weight(item.amount);
        }
        remaining -= take;
    }

    true
}

/// 銀行支票開立／兌現失敗原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BankCheckError {
    /// 金額為零或非正整數
    InvalidAmount,
    /// 單張面額超出上限
    AmountTooLarge,
    /// 銀行箱金幣不足
    InsufficientGold,
    /// 銀行箱不存在或無法建立
    BankBoxUnavailable,
    /// 銀行箱件數空間不足
    BankBoxFull,
    /// 目標物品不是有效支票
    NotACheck,
    /// 支票不在自身背包或銀行箱內
    NotOwned,
}

/// 建立銀行支票物品（`0x14F0`、Hue `0x0034`、Blessed、不可堆疊、獨立 `worth` 面額）
pub fn bank_check_item(worth: u64) -> Item {
    Item {
        item_id: ITEM_ID_BANK_CHECK,
        amount: 1,
        weight: 1,
        color: BANK_CHECK_HUE,
        worth,
        stackable: false,
        movable: true,
        loot_type: LootType::Blessed,
        name: "Bank Check".to_string(),
        ..Item::default()
    }
}

/// 由銀行箱扣除等額金幣（跨堆扣款、部分堆疊保留找零）並開立支票放入銀行箱。
pub fn issue_bank_check(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    amount: u64,
) -> Result<u32, BankCheckError> {
    if amount == 0 {
        return Err(BankCheckError::InvalidAmount);
    }
    if amount > MAX_BANK_CHECK_AMOUNT {
        return Err(BankCheckError::AmountTooLarge);
    }
    let Some((container, bank_serial, _)) = ensure_bank_box_container(world, player) else {
        return Err(BankCheckError::BankBoxUnavailable);
    };
    if u64::from(bank_box_gold(world, player)) < amount {
        return Err(BankCheckError::InsufficientGold);
    }
    let has_slot = world
        .get::<Container>(container)
        .is_some_and(|bank| bank.can_add(1));
    if !has_slot {
        return Err(BankCheckError::BankBoxFull);
    }
    let Ok(amount_u32) = u32::try_from(amount) else {
        return Err(BankCheckError::AmountTooLarge);
    };
    if !bank_box_spend_gold(world, player, amount_u32) {
        return Err(BankCheckError::InsufficientGold);
    }

    let check = spawn_bank_box_item_with_serial(
        world,
        player,
        container,
        player_serial,
        bank_check_item(amount),
        None,
        None,
        None,
    );
    let Some(check) = check else {
        // 序列配置失敗時回補金幣，避免憑空吞金
        let (merges, chunks) = bank_gold_deposit_plan(world, container, amount);
        for (entity, add) in merges {
            if let Some(mut item) = world.get_mut::<Item>(entity) {
                item.amount = item.amount.saturating_add(add);
                item.weight = gold_stack_weight(item.amount);
            }
        }
        for chunk in chunks {
            let _ = spawn_bank_box_item_with_serial(
                world,
                player,
                container,
                player_serial,
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: chunk,
                    weight: gold_stack_weight(chunk),
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                None,
                None,
                None,
            );
        }
        return Err(BankCheckError::BankBoxUnavailable);
    };

    if let Some(session_id) = world.get::<SessionLink>(player).map(|link| link.session_id) {
        let items = world
            .get::<Container>(container)
            .map(|bank| bank.items.clone())
            .unwrap_or_default();
        send_container_view_with_gump(world, session_id, bank_serial, BANK_BOX_GUMP_ID, items);
    }
    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    Ok(serial_of(world, check).unwrap_or(0))
}

/// 兌現銀行支票：驗算銀行空間後原子移除支票，並以單堆 `60,000` 上限拆堆存入銀行箱。
pub fn redeem_bank_check(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    check: Entity,
) -> Result<u64, BankCheckError> {
    let Some(item) = world.get::<Item>(check) else {
        return Err(BankCheckError::NotACheck);
    };
    if item.item_id != ITEM_ID_BANK_CHECK || item.worth == 0 {
        return Err(BankCheckError::NotACheck);
    }
    let worth = item.worth;
    let check_weight = item.weight;
    let location = world.get::<ItemLocation>(check).copied();
    let from_backpack =
        matches!(location, Some(ItemLocation::Backpack { owner }) if owner == player);
    let from_bank = matches!(location, Some(ItemLocation::BankBox { owner }) if owner == player);
    if !from_backpack && !from_bank {
        return Err(BankCheckError::NotOwned);
    }

    let Some((bank_container, bank_serial, _)) = ensure_bank_box_container(world, player) else {
        return Err(BankCheckError::BankBoxUnavailable);
    };
    let (merges, chunks) = bank_gold_deposit_plan(world, bank_container, worth);
    let (current_items, max_items) = world
        .get::<Container>(bank_container)
        .map(|bank| (bank.items.len(), usize::from(bank.max_items)))
        .ok_or(BankCheckError::BankBoxUnavailable)?;
    let freed_slot = usize::from(from_bank);
    if current_items.saturating_sub(freed_slot) + chunks.len() > max_items {
        return Err(BankCheckError::BankBoxFull);
    }

    // 先配置新金幣堆的序列號；任一失敗即完整回滾，不動支票與既有金幣
    let mut new_stacks = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let Some(stack) = spawn_unplaced_bank_gold_stack(world, player, player_serial, chunk) else {
            for entity in new_stacks {
                unregister_and_despawn_item(world, entity);
            }
            return Err(BankCheckError::BankBoxFull);
        };
        new_stacks.push(stack);
    }

    let check_serial = serial_of(world, check);
    if from_backpack {
        if let Some(mut inventory) = world.get_mut::<Inventory>(player) {
            inventory.remove_item(check, check_weight);
        }
        detach_from_owned_containers(world, player, check, check_weight);
    } else if let Some(mut bank) = world.get_mut::<Container>(bank_container) {
        bank.remove_item(check, check_weight);
    }
    unregister_and_despawn_item(world, check);

    apply_bank_gold_deposit(world, player, player_serial, bank_container, merges, new_stacks);

    if let Some(serial) = check_serial {
        send_packet(world, session_id, UoPacket::DeleteObject { serial });
    }
    let items = world
        .get::<Container>(bank_container)
        .map(|bank| bank.items.clone())
        .unwrap_or_default();
    send_container_view_with_gump(world, session_id, bank_serial, BANK_BOX_GUMP_ID, items);

    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    Ok(worth)
}

/// 解除序列綁定並移除實體
fn unregister_and_despawn_item(world: &mut World, entity: Entity) {
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        mapping.unregister_entity(entity);
    }
    world.despawn(entity);
}

/// 非同步移除物品實體的持久化紀錄（對齊 [`snapshot_entity`] 以 `Entity::to_bits()` 為主鍵）
fn delete_persisted_item_async(world: &mut World, persistent_id: u64) {
    let Some(worker) = world
        .get_resource::<PersistenceSystem>()
        .and_then(|ps| ps.snapshot_worker.clone())
    else {
        return;
    };
    if let Err(e) = worker.try_send_delete(persistent_id) {
        debug!("⚠️ 派發持久化刪除失敗 (id={}): {}", persistent_id, e);
    }
}

/// 重新下發容器內既有堆疊的數量與 OPL 屬性刷新（`0x25` + `0xDC`）。
///
/// 拆分或合併後容器視圖中的堆疊數量已改變，需重送 `AddToContainer` 讓 ClassicUO
/// 以新數量重建顯示，並附上 `OplInfo` 雜湊提示屬性列表已修訂。
fn send_container_stack_refresh(
    world: &mut World,
    session_id: SessionId,
    entity: Entity,
    serial: u32,
    item: &Item,
    container_serial: u32,
) {
    let coords = world
        .get::<ContainerPosition>(entity)
        .map(|p| (p.x, p.y))
        .unwrap_or((0, 0));
    send_packet(
        world,
        session_id,
        UoPacket::AddToContainer(container_info(serial, item, coords, container_serial)),
    );
    let (hash, _) =
        crate::core::network_bridge::build_item_opl_packet_for_entity(world, entity, serial, item);
    send_packet(world, session_id, UoPacket::OplInfo { serial, hash });
}

/// 堆疊合併結果
#[derive(Debug, PartialEq, Eq)]
enum StackMergeOutcome {
    /// 非可堆疊或無可併入目標，呼叫端續走一般放置流程
    NotApplicable,
    /// 已完全併入既有堆疊（來源實體已刪除並同步持久化），呼叫端直接返回
    FullyMerged,
    /// 既有堆疊已補滿單堆上限，來源實體剩餘數量由呼叫端續行一般放置
    PartiallyMerged,
}

/// 掃描容器內可併入的既有堆疊：相同 `ItemID`、相同 `Hue` 且未達單堆上限。
fn find_mergeable_stack_in_container(
    world: &World,
    container_entity: Entity,
    carried_item: Entity,
    item: &Item,
    preferred_target: Option<Entity>,
) -> Option<Entity> {
    let container = world.get::<Container>(container_entity)?;
    let is_mergeable = |entity: Entity| {
        entity != carried_item
            && world.get::<Item>(entity).is_some_and(|existing| {
                existing.stackable
                    && existing.item_id == item.item_id
                    && existing.color == item.color
                    && existing.amount < MAX_GOLD_STACK_AMOUNT
            })
    };
    // 客戶端直接落在某個堆疊物品上時，優先併入該堆疊（呼叫端已驗證該物品屬於目標
    // 容器／玩家背包）。不要求 `container.items` 已包含它：舊存檔或外部系統直寫
    // `Inventory.items` 時清單可能失同步，要求 `contains` 會讓實機「100 + 10」整筆
    // 判定為無可併入目標而不變 110。
    if let Some(target) = preferred_target
        && is_mergeable(target)
    {
        return Some(target);
    }
    container.items.iter().copied().find(|&entity| is_mergeable(entity))
}

/// 依單位重換算指定數量對應的權重（`weight` 為整堆總重；金幣 `weight == amount` 時逐枚對齊）
fn stack_unit_weight(item: &Item) -> u32 {
    if item.amount > 0 {
        u32::from(item.weight) / u32::from(item.amount)
    } else {
        0
    }
}

/// 將游標上的可堆疊物品併入容器既有堆疊（`StackWith` 語意，對齊 ServUO `Item.OnStack`）。
///
/// - 完全併入：來源實體自世界與 SQLite 移除（`0x1D`），刷新既有堆疊（`0x25` + `0xDC`），
///   同步負重（`0x11`）並派發持久化。
/// - 超過單堆上限（預設 `60000`）：補滿既有堆疊，剩餘數量留在來源實體由呼叫端續行放置。
#[allow(clippy::too_many_arguments)]
fn try_merge_carried_into_container(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    carried: CarriedItem,
    item: &Item,
    item_serial: u32,
    container_entity: Entity,
    container_serial: u32,
    container_tracks_weight: bool,
    preferred_target: Option<Entity>,
) -> StackMergeOutcome {
    if !item.stackable || item.quest_item {
        return StackMergeOutcome::NotApplicable;
    }
    let Some(existing_entity) = find_mergeable_stack_in_container(
        world,
        container_entity,
        carried.item,
        item,
        preferred_target,
    ) else {
        return StackMergeOutcome::NotApplicable;
    };
    let Some(existing) = world.get::<Item>(existing_entity).cloned() else {
        return StackMergeOutcome::NotApplicable;
    };
    let room = u32::from(MAX_GOLD_STACK_AMOUNT.saturating_sub(existing.amount));
    let add = u32::from(item.amount).min(room);
    if add == 0 {
        return StackMergeOutcome::NotApplicable;
    }
    let add = u16::try_from(add).unwrap_or(0);
    let is_gold = is_gold_item_id(item.item_id);
    let new_merged_amount = existing.amount.saturating_add(add);
    let (new_merged_weight, add_weight) = if is_gold {
        let w = gold_stack_weight(new_merged_amount);
        (w, w.saturating_sub(existing.weight))
    } else {
        let unit = stack_unit_weight(item);
        let aw = u16::try_from(unit * u32::from(add)).unwrap_or(item.weight);
        (existing.weight.saturating_add(aw), aw)
    };

    // 併入既有堆疊（數量與總重累加，飽和於單堆上限）
    {
        let Some(mut merged) = world.get_mut::<Item>(existing_entity) else {
            return StackMergeOutcome::NotApplicable;
        };
        merged.amount = new_merged_amount;
        merged.weight = new_merged_weight;
    }
    // 負重追蹤：背包樹容器同時登記於 Inventory；容器本體僅在既有流程有維護時調整
    if add_weight > 0 {
        if let Some(mut inv) = world.get_mut::<Inventory>(player)
            && inv.items.contains(&existing_entity)
        {
            inv.current_weight = inv.current_weight.saturating_add(add_weight);
        }
        if container_tracks_weight
            && let Some(mut cont) = world.get_mut::<Container>(container_entity)
        {
            cont.current_weight = cont.current_weight.saturating_add(add_weight);
        }
    }
    // 刷新既有堆疊顯示與屬性（0x25 + 0xDC）
    if let Some(updated) = world.get::<Item>(existing_entity).cloned() {
        send_container_stack_refresh(
            world,
            session_id,
            existing_entity,
            serial_of(world, existing_entity).unwrap_or(0),
            &updated,
            container_serial,
        );
    }

    let remaining = item.amount.saturating_sub(add);
    if remaining == 0 {
        // 完全併入：移除來源實體（0x1D + SQLite 刪除）並同步負重與持久化
        world.entity_mut(player).remove::<CarriedItem>();
        // 來源即將銷毀：先自背包與容器清單／負重拆離，避免 `Container.items` 留下
        // 懸空 Entity（Entity id 被重用時會讓後續放入／併堆失敗並回彈）。
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.remove_item(carried.item, item.weight);
        }
        detach_from_owned_containers(world, player, carried.item, item.weight);
        send_packet(world, session_id, UoPacket::DeleteObject { serial: item_serial });
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(carried.item);
        }
        let persistent_id = carried.item.to_bits();
        world.despawn(carried.item);
        delete_persisted_item_async(world, persistent_id);
        sync_player_items_snapshot(world, player);
        crate::core::network_bridge::send_player_status_bar_refresh(
            world,
            session_id,
            player,
            player_serial,
        );
        crate::core::network_bridge::persist_player_and_entities_atomic(
            world,
            player,
            &[existing_entity],
        );
        let sound_id =
            crate::core::sound::item_container_drop_sound(item.item_id, u32::from(item.amount));
        crate::core::sound::send_player_action_sound(world, session_id, player, sound_id, false);
        debug!(
            "📦 玩家 0x{:08X} 拖放 0x{:08X} 完全併入容器 0x{:08X} 既有堆疊 0x{:08X} (+{})",
            player_serial,
            item_serial,
            container_serial,
            serial_of(world, existing_entity).unwrap_or(0),
            add
        );
        return StackMergeOutcome::FullyMerged;
    }
    // 超過單堆上限：補滿既有堆疊，剩餘數量留在來源實體
    if let Some(mut source) = world.get_mut::<Item>(carried.item) {
        source.amount = remaining;
        source.weight = if is_gold {
            gold_stack_weight(remaining)
        } else {
            source.weight.saturating_sub(add_weight)
        };
    }
    debug!(
        "📦 拖放 0x{:08X} 部分併入容器 0x{:08X} (+{}, 剩餘 {})",
        item_serial, container_serial, add, remaining
    );
    sync_player_items_snapshot(world, player);
    StackMergeOutcome::PartiallyMerged
}

/// 將游標上的可堆疊物品併入地面同座標既有堆疊（同圖層、同 `ItemID`/`Hue`）。
#[allow(clippy::too_many_arguments)]
fn try_merge_carried_onto_ground(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    carried: CarriedItem,
    item: &Item,
    item_serial: u32,
    map_id: u8,
    x: u16,
    y: u16,
    z: i8,
) -> StackMergeOutcome {
    if !item.stackable || item.quest_item {
        return StackMergeOutcome::NotApplicable;
    }
    // 掃描同座標地面堆疊（同地圖、同格、相同 ItemID/Hue 且未達單堆上限）
    let target: Option<Entity> = {
        let mut query = world.query_filtered::<(Entity, &Transform, &Item), ()>();
        query
            .iter(world)
            .filter(|&(entity, transform, existing)| {
                entity != carried.item
                    && existing.stackable
                    && existing.item_id == item.item_id
                    && existing.color == item.color
                    && existing.amount < MAX_GOLD_STACK_AMOUNT
                    && transform.map_id == map_id
                    && transform.position.x.round() == f32::from(x).round()
                    && transform.position.y.round() == f32::from(y).round()
                    && world.get::<ItemLocation>(entity) == Some(&ItemLocation::Ground)
            })
            .map(|(entity, _, _)| entity)
            .next()
    };
    let Some(existing_entity) = target else {
        return StackMergeOutcome::NotApplicable;
    };
    let Some(existing) = world.get::<Item>(existing_entity).cloned() else {
        return StackMergeOutcome::NotApplicable;
    };
    let existing_serial = serial_of(world, existing_entity).unwrap_or(0);
    let room = u32::from(MAX_GOLD_STACK_AMOUNT.saturating_sub(existing.amount));
    let add = u32::from(item.amount).min(room);
    if add == 0 {
        return StackMergeOutcome::NotApplicable;
    }
    let add = u16::try_from(add).unwrap_or(0);
    let is_gold = is_gold_item_id(item.item_id);
    let new_merged_amount = existing.amount.saturating_add(add);
    let (new_merged_weight, add_weight) = if is_gold {
        let w = gold_stack_weight(new_merged_amount);
        (w, w.saturating_sub(existing.weight))
    } else {
        let unit = stack_unit_weight(item);
        let aw = u16::try_from(unit * u32::from(add)).unwrap_or(item.weight);
        (existing.weight.saturating_add(aw), aw)
    };
    if let Some(mut merged) = world.get_mut::<Item>(existing_entity) {
        merged.amount = new_merged_amount;
        merged.weight = new_merged_weight;
    }
    let updated = world.get::<Item>(existing_entity).cloned();
    let Some(updated) = updated else {
        return StackMergeOutcome::NotApplicable;
    };

    let remaining = item.amount.saturating_sub(add);
    if remaining == 0 {
        world.entity_mut(player).remove::<CarriedItem>();
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.remove_item(carried.item, item.weight);
        }
        // 地面併堆後來源實體銷毀：同步自背包容器清單拆離，避免懸空 Entity 殘留
        sync_backpack_container(world, player, carried.item, false);
        // 完全併入：通知 AOI 內所有客戶端移除來源實體並刷新既有堆疊（0x1D + 0x1A）
        let delete_pkt = UoPacket::DeleteObject { serial: item_serial };
        broadcast_in_aoi(world, map_id, i32::from(x), i32::from(y), &delete_pkt, None);
        let refresh_pkt = world_item_packet(
            existing_serial,
            &updated,
            i32::from(x),
            i32::from(y),
            z,
        );
        broadcast_in_aoi(world, map_id, i32::from(x), i32::from(y), &refresh_pkt, None);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(carried.item);
        }
        let persistent_id = carried.item.to_bits();
        world.despawn(carried.item);
        delete_persisted_item_async(world, persistent_id);
        sync_player_items_snapshot(world, player);
        crate::core::network_bridge::send_player_status_bar_refresh(
            world,
            session_id,
            player,
            player_serial,
        );
        crate::core::network_bridge::persist_player_and_entities_atomic(
            world,
            player,
            &[existing_entity],
        );
        debug!(
            "📦 玩家 0x{:08X} 地面放置 0x{:08X} 完全併入堆疊 0x{:08X} (+{})",
            player_serial, item_serial, existing_serial, add
        );
        StackMergeOutcome::FullyMerged
    } else {
        // 補滿既有堆疊後剩餘數量續行一般地面放置
        let refresh_pkt = world_item_packet(
            existing_serial,
            &updated,
            i32::from(x),
            i32::from(y),
            z,
        );
        broadcast_in_aoi(world, map_id, i32::from(x), i32::from(y), &refresh_pkt, None);
        if let Some(mut source) = world.get_mut::<Item>(carried.item) {
            source.amount = remaining;
            source.weight = if is_gold {
                gold_stack_weight(remaining)
            } else {
                source.weight.saturating_sub(add_weight)
            };
        }
        sync_player_items_snapshot(world, player);
        StackMergeOutcome::PartiallyMerged
    }
}

/// 計算銀行金幣存入計畫：可併入既有堆疊的增量與需新建的堆疊面額（每堆上限 `60,000`）
fn bank_gold_deposit_plan(
    world: &World,
    container: Entity,
    amount: u64,
) -> (Vec<(Entity, u16)>, Vec<u16>) {
    let mut remaining = amount;
    let mut merges = Vec::new();
    let stacks: Vec<(Entity, u16)> = world
        .get::<Container>(container)
        .map(|bank| {
            bank.items
                .iter()
                .filter_map(|&entity| {
                    world
                        .get::<Item>(entity)
                        .filter(|item| item.item_id == ITEM_ID_GOLD)
                        .map(|item| (entity, item.amount))
                })
                .collect()
        })
        .unwrap_or_default();
    for (entity, stack_amount) in stacks {
        if remaining == 0 {
            break;
        }
        let room = MAX_GOLD_STACK_AMOUNT.saturating_sub(stack_amount);
        if room == 0 {
            continue;
        }
        let add = u16::try_from(remaining.min(u64::from(room))).unwrap_or(room);
        merges.push((entity, add));
        remaining -= u64::from(add);
    }
    let mut chunks = Vec::new();
    while remaining > 0 {
        let chunk = u16::try_from(remaining.min(u64::from(MAX_GOLD_STACK_AMOUNT)))
            .unwrap_or(MAX_GOLD_STACK_AMOUNT);
        chunks.push(chunk);
        remaining -= u64::from(chunk);
    }
    (merges, chunks)
}

/// 生成尚未加入容器的銀行金幣堆（已登錄序列號與 `BankBox` 歸屬）
fn spawn_unplaced_bank_gold_stack(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    amount: u16,
) -> Option<Entity> {
    let entity = world
        .spawn((
            Item {
                item_id: ITEM_ID_GOLD,
                amount,
                weight: gold_stack_weight(amount),
                stackable: true,
                name: "Gold".to_string(),
                ..Item::default()
            },
            ItemLocation::BankBox { owner: player },
        ))
        .id();
    let assigned = assign_item_serial(
        world,
        entity,
        player_serial,
        None,
        "銀行金幣",
        "Gold",
    );
    if assigned.is_none() {
        world.despawn(entity);
        return None;
    }
    Some(entity)
}

/// 套用金幣存入計畫：併入既有堆疊並將新堆疊加入銀行箱（重量以 0 計，金幣於銀行不佔負重）
fn apply_bank_gold_deposit(
    world: &mut World,
    _player: Entity,
    _player_serial: u32,
    container: Entity,
    merges: Vec<(Entity, u16)>,
    new_stacks: Vec<Entity>,
) {
    for (entity, add) in merges {
        if let Some(mut item) = world.get_mut::<Item>(entity) {
            item.amount = item.amount.saturating_add(add);
            item.weight = gold_stack_weight(item.amount);
        }
    }
    for entity in new_stacks {
        let added = world
            .get_mut::<Container>(container)
            .is_some_and(|mut bank| bank.add_item(entity, 0));
        if !added {
            warn!("⚠️ 銀行金幣堆 0x{:?} 無法加入容器，已回收", entity);
            unregister_and_despawn_item(world, entity);
        }
    }
}

/// 將提領的黃金併入背包既有金幣堆疊；若無則新增一疊。
fn deposit_gold_to_backpack(world: &mut World, player: Entity, player_serial: u32, amount: u16) {
    let Some(bp) = player_root_container(world, player) else {
        return;
    };
    let stack = world.get::<Container>(bp).and_then(|container| {
        container.items.iter().copied().find(|&entity| {
            world
                .get::<Item>(entity)
                .is_some_and(|item| item.item_id == ITEM_ID_GOLD)
        })
    });
    if let Some(stack) = stack {
        let (old_weight, new_weight) = {
            let Some(mut item) = world.get_mut::<Item>(stack) else {
                return;
            };
            let old_weight = item.weight;
            item.amount = item.amount.saturating_add(amount);
            item.weight = gold_stack_weight(item.amount);
            (old_weight, item.weight)
        };
        let weight_delta = new_weight.saturating_sub(old_weight);
        if weight_delta > 0 {
            if let Some(mut cont) = world.get_mut::<Container>(bp) {
                cont.current_weight = cont.current_weight.saturating_add(weight_delta);
            }
            if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                inv.current_weight = inv.current_weight.saturating_add(weight_delta);
            }
            if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
                && let Some(mut p) = world.get_mut::<Player>(player)
            {
                p.current_weight = inv_weight;
            }
        }
        return;
    }
    spawn_backpack_item(
        world,
        player,
        bp,
        player_serial,
        Item {
            item_id: ITEM_ID_GOLD,
            amount,
            weight: gold_stack_weight(amount),
            stackable: true,
            name: "Gold".to_string(),
            ..Item::default()
        },
        None,
    );
}

/// 組出告示牌／墓碑的唯讀文字 Gump
fn build_sign_gump(serial: u32, title: &str, body: &str) -> UoPacket {
    UoPacket::GenericGump {
        serial,
        gump_id: SIGN_GUMP_ID,
        x: 100,
        y: 100,
        layout: "{ page 0 }{ resizepic 0 0 9200 320 240 }{ htmlgump 20 20 280 40 0 0 0 }{ htmlgump 20 70 280 140 1 1 1 }{ button 140 205 247 248 1 0 0 }".to_string(),
        text_lines: vec![format!("<CENTER>{title}</CENTER>"), body.to_string()],
    }
}

fn can_reach_item(world: &World, player: Entity, item: Entity) -> bool {
    match world.get::<ItemLocation>(item).copied() {
        Some(ItemLocation::Backpack { owner }) | Some(ItemLocation::BankBox { owner }) => {
            owner == player
        }
        Some(ItemLocation::TradeContainer { .. }) => false,
        Some(ItemLocation::Corpse { corpse }) => world
            .get::<Transform>(corpse)
            .is_some_and(|t| within_reach(world, player, tile_of(t))),
        Some(ItemLocation::Carried { by }) => by == player,
        Some(ItemLocation::Equipped { owner, .. }) => owner == player,
        Some(ItemLocation::Ground) | None => world
            .get::<Transform>(item)
            .is_some_and(|t| within_reach(world, player, tile_of(t))),
    }
}

/// 依怪物／動物類型與 `Body ID` 生成分級戰利品清單 `(item_id, amount)`。
/// 同時支援中英文名稱關鍵字與 UO `Body ID` 判定，每次死亡使用執行緒區域 RNG 獨立抽選，絕不 panic。
const ITEM_ID_RAW_MEAT: u16 = 0x09F1;
const ITEM_ID_HIDES: u16 = 0x1079;
const ITEM_ID_FEATHER: u16 = 0x1BD1;
const ITEM_ID_WOOL: u16 = 0x0DF8;
const ITEM_ID_BONE: u16 = 0x0F7E;
const ITEM_ID_SPIDER_SILK: u16 = 0x0F8D;
const ITEM_ID_HEAL_POTION: u16 = 0x0F0C;
const ITEM_ID_REAGENT_BP: u16 = 0x0F7A;
const ITEM_ID_SCROLL: u16 = 0x1F2D;
const ITEM_ID_CLUB: u16 = 0x13B4;
const ITEM_ID_LONGSWORD: u16 = 0x0F61;
const ITEM_ID_HEAVY_ARMOR: u16 = 0x101C;

/// ServUO 風格戰利品池項目（對應 `LootPackItem`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootPackItem {
    pub item_id: u16,
    pub min: u16,
    pub max: u16,
}

/// ServUO 風格戰利品條目（`chance` 以 10000 為分母；10000 表示必出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootPackEntry {
    pub chance: u32,
    pub items: &'static [LootPackItem],
}

/// 資料驅動戰利品包（對應 `Scripts/Misc/LootPack.cs`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootPack {
    pub entries: &'static [LootPackEntry],
}

pub const LOOT_PACK_POOR: LootPack = LootPack {
    entries: &[
        LootPackEntry {
            chance: 10000,
            items: &[LootPackItem { item_id: ITEM_ID_GOLD, min: 22, max: 40 }],
        },
        LootPackEntry {
            chance: 5000,
            items: &[
                LootPackItem { item_id: ITEM_ID_RAW_MEAT, min: 1, max: 3 },
                LootPackItem { item_id: ITEM_ID_HIDES, min: 1, max: 3 },
            ],
        },
        LootPackEntry {
            chance: 3500,
            items: &[
                LootPackItem { item_id: ITEM_ID_FEATHER, min: 3, max: 7 },
                LootPackItem { item_id: ITEM_ID_WOOL, min: 1, max: 3 },
            ],
        },
        LootPackEntry {
            chance: 2500,
            items: &[
                LootPackItem { item_id: ITEM_ID_BONE, min: 1, max: 2 },
                LootPackItem { item_id: ITEM_ID_DAGGER, min: 1, max: 1 },
            ],
        },
        LootPackEntry {
            chance: 1500,
            items: &[LootPackItem { item_id: ITEM_ID_HEAL_POTION, min: 1, max: 1 }],
        },
    ],
};

pub const LOOT_PACK_ANIMAL_POOR: LootPack = LootPack {
    entries: &[
        LootPackEntry {
            chance: 10000,
            items: &[LootPackItem { item_id: ITEM_ID_RAW_MEAT, min: 1, max: 1 }],
        },
        LootPackEntry {
            chance: 7500,
            items: &[LootPackItem { item_id: ITEM_ID_RAW_MEAT, min: 1, max: 3 }],
        },
        LootPackEntry {
            chance: 6000,
            items: &[LootPackItem { item_id: ITEM_ID_HIDES, min: 1, max: 4 }],
        },
        LootPackEntry {
            chance: 3500,
            items: &[LootPackItem { item_id: ITEM_ID_FEATHER, min: 3, max: 7 }],
        },
        LootPackEntry {
            chance: 3500,
            items: &[LootPackItem { item_id: ITEM_ID_WOOL, min: 1, max: 3 }],
        },
    ],
};

pub const LOOT_PACK_MEAGER: LootPack = LootPack {
    entries: &[
        LootPackEntry {
            chance: 10000,
            items: &[LootPackItem { item_id: ITEM_ID_GOLD, min: 44, max: 80 }],
        },
        LootPackEntry {
            chance: 6000,
            items: &[
                LootPackItem { item_id: ITEM_ID_LONGSWORD, min: 1, max: 2 },
                LootPackItem { item_id: ITEM_ID_DAGGER, min: 1, max: 1 },
            ],
        },
        LootPackEntry {
            chance: 5000,
            items: &[
                LootPackItem { item_id: ITEM_ID_BONE, min: 1, max: 3 },
                LootPackItem { item_id: ITEM_ID_SPIDER_SILK, min: 2, max: 5 },
            ],
        },
        LootPackEntry {
            chance: 3500,
            items: &[LootPackItem { item_id: ITEM_ID_HEAL_POTION, min: 1, max: 1 }],
        },
        LootPackEntry {
            chance: 2000,
            items: &[LootPackItem { item_id: ITEM_ID_REAGENT_BP, min: 1, max: 3 }],
        },
    ],
};

pub const LOOT_PACK_AVERAGE: LootPack = LootPack {
    entries: &[
        LootPackEntry {
            chance: 10000,
            items: &[LootPackItem { item_id: ITEM_ID_GOLD, min: 108, max: 180 }],
        },
        LootPackEntry {
            chance: 6500,
            items: &[
                LootPackItem { item_id: ITEM_ID_CLUB, min: 1, max: 1 },
                LootPackItem { item_id: ITEM_ID_DAGGER, min: 1, max: 1 },
                LootPackItem { item_id: ITEM_ID_LONGSWORD, min: 1, max: 1 },
            ],
        },
        LootPackEntry {
            chance: 5500,
            items: &[LootPackItem { item_id: ITEM_ID_HEAL_POTION, min: 1, max: 2 }],
        },
        LootPackEntry {
            chance: 3500,
            items: &[
                LootPackItem { item_id: ITEM_ID_REAGENT_BP, min: 2, max: 4 },
                LootPackItem { item_id: ITEM_ID_SCROLL, min: 1, max: 1 },
            ],
        },
        LootPackEntry {
            chance: 2000,
            items: &[LootPackItem { item_id: ITEM_ID_BONE, min: 1, max: 3 }],
        },
    ],
};

pub const LOOT_PACK_RICH: LootPack = LootPack {
    entries: &[
        LootPackEntry {
            chance: 10000,
            items: &[LootPackItem { item_id: ITEM_ID_GOLD, min: 403, max: 700 }],
        },
        LootPackEntry {
            chance: 7500,
            items: &[
                LootPackItem { item_id: ITEM_ID_SCROLL, min: 1, max: 2 },
                LootPackItem { item_id: ITEM_ID_REAGENT_BP, min: 2, max: 5 },
            ],
        },
        LootPackEntry {
            chance: 6000,
            items: &[
                LootPackItem { item_id: ITEM_ID_HEAVY_ARMOR, min: 1, max: 1 },
                LootPackItem { item_id: ITEM_ID_LONGSWORD, min: 1, max: 1 },
            ],
        },
        LootPackEntry {
            chance: 4500,
            items: &[LootPackItem { item_id: ITEM_ID_HEAL_POTION, min: 1, max: 3 }],
        },
        LootPackEntry {
            chance: 3000,
            items: &[LootPackItem { item_id: ITEM_ID_BONE, min: 1, max: 3 }],
        },
    ],
};

pub const LOOT_PACK_ULTRA_RICH: LootPack = LootPack {
    entries: &[
        LootPackEntry {
            chance: 10000,
            items: &[LootPackItem { item_id: ITEM_ID_GOLD, min: 606, max: 1200 }],
        },
        LootPackEntry {
            chance: 7500,
            items: &[
                LootPackItem { item_id: ITEM_ID_HEAVY_ARMOR, min: 1, max: 2 },
                LootPackItem { item_id: ITEM_ID_LONGSWORD, min: 1, max: 2 },
            ],
        },
        LootPackEntry {
            chance: 7000,
            items: &[
                LootPackItem { item_id: ITEM_ID_RAW_MEAT, min: 2, max: 6 },
                LootPackItem { item_id: ITEM_ID_HIDES, min: 2, max: 6 },
            ],
        },
        LootPackEntry {
            chance: 6000,
            items: &[LootPackItem { item_id: ITEM_ID_HEAL_POTION, min: 1, max: 3 }],
        },
        LootPackEntry {
            chance: 5000,
            items: &[
                LootPackItem { item_id: ITEM_ID_SCROLL, min: 1, max: 3 },
                LootPackItem { item_id: ITEM_ID_REAGENT_BP, min: 3, max: 6 },
            ],
        },
    ],
};

/// 兩段式戰利品抽取：逐 entry 判定 `chance / 10000` 門檻，過檻後自 `items` 隨機擇一並合併同 `item_id` 數量。
pub fn roll_loot_pack(pack: &LootPack, rng: &mut impl rand::Rng) -> Vec<(u16, u16)> {
    use rand::seq::SliceRandom;

    let mut drops: Vec<(u16, u16)> = Vec::new();
    for entry in pack.entries {
        if entry.items.is_empty() || entry.chance == 0 {
            continue;
        }
        if rng.gen_range(0..10000u32) < entry.chance {
            if let Some(picked) = entry.items.choose(rng) {
                let lo = picked.min.min(picked.max);
                let hi = picked.min.max(picked.max);
                let amount = if lo == hi { lo } else { rng.gen_range(lo..=hi) };
                if amount == 0 {
                    continue;
                }
                if let Some((_, total)) = drops.iter_mut().find(|(id, _)| *id == picked.item_id) {
                    *total = total.saturating_add(amount);
                } else {
                    drops.push((picked.item_id, amount));
                }
            }
        }
    }
    drops
}

/// 依怪物名稱關鍵字與 `body_id` 選擇對應的 ServUO [`LootPack`]。
pub fn select_loot_pack(creature_name: &str, body_id: u16) -> &'static LootPack {
    let t = creature_name.to_lowercase();

    // 1. 怪物／Boss 類別優先匹配
    if t.contains("dragon")
        || t.contains("drake")
        || t.contains("boss")
        || t.contains("龍")
        || matches!(body_id, 0x000C | 0x003B..=0x003D | 0x006A)
    {
        return &LOOT_PACK_ULTRA_RICH;
    }
    if t.contains("lich") || t.contains("巫妖") || matches!(body_id, 0x0018 | 0x004E | 0x004F) {
        return &LOOT_PACK_RICH;
    }
    if t.contains("ogre")
        || t.contains("ettin")
        || t.contains("troll")
        || t.contains("食人魔")
        || t.contains("雙頭")
        || t.contains("巨魔")
        || matches!(body_id, 0x0001 | 0x0002 | 0x0035..=0x0037)
    {
        return &LOOT_PACK_AVERAGE;
    }
    if t.contains("orc")
        || t.contains("獸人")
        || matches!(body_id, 0x0007 | 0x0011 | 0x0029 | 0x008C | 0x00BD)
    {
        return &LOOT_PACK_AVERAGE;
    }
    if t.contains("skeleton")
        || t.contains("zombie")
        || t.contains("骷髏")
        || t.contains("殭屍")
        || matches!(body_id, 0x0003 | 0x0032 | 0x0038 | 0x0039 | 0x0093)
    {
        return &LOOT_PACK_MEAGER;
    }
    if t.contains("spider") || t.contains("蜘蛛") || matches!(body_id, 0x0014 | 0x001C | 0x00AD) {
        return &LOOT_PACK_MEAGER;
    }

    // 2. 動物類：生肉、獸皮、羽毛、羊毛與小額金幣
    if t.contains("rat")
        || t.contains("鼠")
        || matches!(body_id, 0x00EE | 0x00D7)
        || t.contains("alligator")
        || t.contains("鱷魚")
        || matches!(body_id, 0x00CA)
        || t.contains("deer")
        || t.contains("hind")
        || t.contains("hart")
        || t.contains("鹿")
        || matches!(body_id, 0x00EA | 0x00ED)
        || t.contains("sheep")
        || t.contains("羊")
        || matches!(body_id, 0x00CF | 0x00DF)
        || t.contains("bird")
        || t.contains("eagle")
        || t.contains("chicken")
        || t.contains("鳥")
        || t.contains("鷹")
        || t.contains("雞")
        || matches!(body_id, 0x0005 | 0x0006 | 0x00D0)
        || t.contains("wolf")
        || t.contains("bear")
        || t.contains("boar")
        || t.contains("pig")
        || t.contains("panther")
        || t.contains("cougar")
        || t.contains("beast")
        || t.contains("animal")
        || t.contains("狼")
        || t.contains("熊")
        || t.contains("豬")
        || t.contains("豹")
        || matches!(
            body_id,
            0x0017 | 0x0019 | 0x001B | 0x00A7 | 0x00CB | 0x00D3 | 0x00D4 | 0x00D6 | 0x00D9 | 0x00E1
        )
    {
        return &LOOT_PACK_ANIMAL_POOR;
    }

    // 3. 通用／未知／人形 NPC 預設（MEAGER）
    &LOOT_PACK_MEAGER
}

pub fn roll_creature_loot(creature_name: &str, body_id: u16) -> Vec<(u16, u16)> {
    let mut rng = rand::thread_rng();
    roll_loot_pack(select_loot_pack(creature_name, body_id), &mut rng)
}

/// 分級戰利品生成（與 `scripts/npcs/loot_tables.rhai` 的 `roll_monster_loot` 保持同義）。
/// 依怪物類型關鍵字回傳 `(item_id, amount)` 清單；未知類型回傳少量金幣，絕不 panic。
pub fn roll_monster_loot(monster_type: &str) -> Vec<(u16, u16)> {
    roll_creature_loot(monster_type, 0)
}

fn loot_item_name(item_id: u16) -> String {
    match item_id {
        ITEM_ID_GOLD => "金幣".to_string(),
        ITEM_ID_DAGGER => "匕首".to_string(),
        0x09F1 => "生肉".to_string(),
        0x1083 => "肉塊".to_string(),
        0x1079 => "獸皮".to_string(),
        0x1BD1 => "羽毛".to_string(),
        0x0DF8 => "羊毛".to_string(),
        0x0F7E => "骨頭".to_string(),
        0x0F8D => "蜘蛛絲".to_string(),
        0x0F0C => "治療藥水".to_string(),
        0x0F7A => "黑珍珠".to_string(),
        0x1F2D => "魔法捲軸".to_string(),
        0x13B4 => "木棒".to_string(),
        0x0F60 | 0x0F61 => "長劍".to_string(),
        _ => format!("物品(0x{:04X})", item_id),
    }
}

/// 依 `Mobile.name_mod`、`Tag` 或 `body_id` 解析生物真實名稱，避免寫死為 `"beast"`。
fn resolve_creature_name(mobile: Option<&Mobile>, tag: Option<&Tag>, body_id: u16) -> String {
    if let Some(name) = mobile
        .and_then(|m| m.name_mod.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if let Some(name) = tag.map(|t| t.0.trim()).filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    default_name_for_body_id(body_id).to_string()
}

fn default_name_for_body_id(body_id: u16) -> &'static str {
    match body_id {
        0x00EE | 0x00D7 => "老鼠",
        0x00CA => "鱷魚",
        0x00EA | 0x00ED => "鹿",
        0x00E1 | 0x0017 | 0x0019 | 0x001B | 0x00D9 => "狼",
        0x00D3 | 0x00D4 | 0x00A7 => "熊",
        0x0007 | 0x0011 | 0x0029 | 0x008C | 0x00BD => "獸人",
        0x0032 | 0x0038 | 0x0039 | 0x0093 => "骷髏",
        0x0003 => "殭屍",
        0x0001 => "食人魔",
        0x0002 => "雙頭怪",
        0x0035..=0x0037 => "巨魔",
        0x000C | 0x003B..=0x003D | 0x006A => "巨龍",
        0x0190 | 0x0191 | 0x025D | 0x025E | 0x029A | 0x029B => "人類",
        _ => "生物",
    }
}

/// 生成屍體容器（`ItemID = 0x2006`）：掛 `Container`、`Corpse` 與腐爛計時，
/// 並把戰利品寫入容器、廣播世界物品封包。
pub fn spawn_corpse(
    world: &mut World,
    position: Vec3,
    map_id: u8,
    owner: Entity,
    monster_type: &str,
) -> Option<Entity> {
    let owner_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(owner));

    // 先生成屍體實體（不帶序列號，避免與 EntityMappingManager 的可變借用同時存活）。
    let corpse_entity = world
        .spawn((
            Item {
                item_id: ITEM_ID_CORPSE,
                amount: 1,
                weight: 0,
                name: format!("{} 的屍體", monster_type),
                movable: false,
                ..Item::default()
            },
            Container::default(),
            Corpse {
                owner,
                owner_serial,
                monster_type: monster_type.to_string(),
                created_at: Instant::now(),
                decay_seconds: 300.0,
                looted: false,
                carved: false,
            },
            Transform::new(position, map_id, 0),
            ItemLocation::Ground,
        ))
        .id();

    // 分配序列號並註冊映射（獨立區塊，借用在此結束）。
    let serial = match world.get_resource_mut::<EntityMappingManager>() {
        Some(mut mapping) => match allocate_item_serial(&mapping) {
            Some(serial) => {
                mapping.register_entity_with_serial(corpse_entity, serial);
                serial
            }
            None => return None,
        },
        None => {
            warn!("⚠️ 生成屍體失敗：缺少 EntityMappingManager");
            return None;
        }
    };
    world
        .entity_mut(corpse_entity)
        .insert(NetworkSerial::new(serial));

    // 先把戰利品實體化，再分配序列號與寫入容器（避免同時持有 world 兩個可變借用）。
    let loot_specs = roll_monster_loot(monster_type);
    let mut loot: Vec<Entity> = Vec::with_capacity(loot_specs.len());
    for (idx, (item_id, amount)) in loot_specs.into_iter().enumerate() {
        let (cx, cy) = default_container_coords(idx);
        let item_entity = world
            .spawn((
                Item {
                    item_id,
                    amount,
                    weight: 0,
                    name: loot_item_name(item_id),
                    movable: true,
                    ..Item::default()
                },
                ContainerPosition { x: cx, y: cy },
                ItemLocation::Corpse {
                    corpse: corpse_entity,
                },
            ))
            .id();
        let item_serial =
            world
                .get_resource_mut::<EntityMappingManager>()
                .and_then(|mut mapping| {
                    let s = allocate_item_serial(&mapping)?;
                    mapping.register_entity_with_serial(item_entity, s);
                    Some(s)
                });
        if let Some(s) = item_serial {
            world.entity_mut(item_entity).insert(NetworkSerial::new(s));
        }
        sync_item_entity_defaults(world, item_entity, None);
        loot.push(item_entity);
    }

    if let Some(mut container) = world.get_mut::<Container>(corpse_entity) {
        for loot_entity in loot {
            container.items.push(loot_entity);
        }
    }

    // 廣播世界物品封包，讓附近客戶端可見屍體。
    let item = Item {
        item_id: ITEM_ID_CORPSE,
        ..Item::default()
    };
    let packet = world_item_packet(
        serial,
        &item,
        position.x as i32,
        position.y as i32,
        position.z as i8,
    );
    broadcast_in_aoi(
        world,
        map_id,
        position.x as i32,
        position.y as i32,
        &packet,
        None,
    );

    Some(corpse_entity)
}

/// 剝皮／割肉：在玩家可及距離內，將皮與肉放入屍體容器並標記為已剝皮。
pub fn carve_corpse(
    world: &mut World,
    corpse_entity: Entity,
    carver: Entity,
) -> Result<(), String> {
    // 只讀檢查：屍體存在、未剝皮、未搜刮、玩家可及（共享借用序列結束後才進可變階段）。
    {
        let corpse = world
            .get::<Corpse>(corpse_entity)
            .ok_or_else(|| format!("實體 {} 不是屍體", corpse_entity.index()))?;
        if corpse.carved {
            return Err("屍體已經被剝皮".to_string());
        }
        if corpse.looted {
            return Err("屍體已被搜刮".to_string());
        }
        let reachable = world
            .get::<Transform>(corpse_entity)
            .is_some_and(|t| within_reach(world, carver, tile_of(t)));
        if !reachable {
            return Err("距離太遠，無法剝皮".to_string());
        }
    }

    // 標記已剝皮（可變借用獨立區塊）。
    if let Some(mut corpse) = world.get_mut::<Corpse>(corpse_entity) {
        corpse.carved = true;
    }

    // 先實體化皮與肉並分配序列號，再寫入容器（避免同時持有 world 兩個可變借用）。
    const SKIN_ITEM_ID: u16 = 0x1079;
    const MEAT_ITEM_ID: u16 = 0x1083;
    let existing_count = world
        .get::<Container>(corpse_entity)
        .map_or(0, |c| c.items.len());
    let mut additions: Vec<Entity> = Vec::with_capacity(2);
    for (idx, (item_id, amount)) in [(SKIN_ITEM_ID, 1u16), (MEAT_ITEM_ID, 1u16)]
        .into_iter()
        .enumerate()
    {
        let (cx, cy) = default_container_coords(existing_count + idx);
        let item_entity = world
            .spawn((
                Item {
                    item_id,
                    amount,
                    weight: 0,
                    name: loot_item_name(item_id),
                    movable: true,
                    ..Item::default()
                },
                ContainerPosition { x: cx, y: cy },
                ItemLocation::Corpse {
                    corpse: corpse_entity,
                },
            ))
            .id();
        let item_serial =
            world
                .get_resource_mut::<EntityMappingManager>()
                .and_then(|mut mapping| {
                    let s = allocate_item_serial(&mapping)?;
                    mapping.register_entity_with_serial(item_entity, s);
                    Some(s)
                });
        if let Some(s) = item_serial {
            world.entity_mut(item_entity).insert(NetworkSerial::new(s));
        }
        sync_item_entity_defaults(world, item_entity, None);
        additions.push(item_entity);
    }

    let Some(mut container) = world.get_mut::<Container>(corpse_entity) else {
        return Err("屍體缺少容器".to_string());
    };
    for item_entity in additions {
        container.items.push(item_entity);
    }
    Ok(())
}

/// 死亡事件處理系統：NPC／怪物死亡時於原位生成 0x2006 屍體容器（排除玩家），
/// 繼承死者生前真實 `Body ID`、`Hue` 與名稱，轉移生前裝備並生成戰利品，
/// 並向同地圖 AOI 內在線玩家廣播死亡動畫（`0x6E`）、死亡慘叫音效（`0x54`）、
/// 屍體（`0x1A WorldItem`，`Amount = body_id`）、`0x89` Corpse Clothing 與 `0xDC` OPL 雜湊。
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn corpse_death_system(
    mut events: MessageReader<EntityDiedEvent>,
    mut query: Query<
        (
            Entity,
            &Transform,
            Option<&CombatStats>,
            Option<&UoAppearance>,
            Option<&Mobile>,
            Option<&Tag>,
            Option<&mut PlayerEquipment>,
            Option<&mut crate::core::ecs::systems::inventory::Equipment>,
            Option<&mut Inventory>,
        ),
        Without<Player>,
    >,
    mut containers: Query<&mut Container>,
    mut items: Query<
        (
            &Item,
            Option<&mut ItemLocation>,
            Option<&ContainerPosition>,
            Option<&NetworkSerial>,
        ),
        (Without<Player>, Without<CombatStats>),
    >,
    observers: Query<(&Transform, &SessionLink), With<Player>>,
    weapon_markers: Query<(), With<crate::core::ecs::systems::item::WeaponStats>>,
    mut commands: Commands,
    mut mapping: ResMut<EntityMappingManager>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let deaths: Vec<Entity> = events.read().map(|e| e.entity).collect();
    if deaths.is_empty() {
        return;
    }
    for (entity, transform, combat_stats, appearance, mobile, tag, eq_opt, combat_eq_opt, mut inv_opt) in
        query.iter_mut()
    {
        if !deaths.contains(&entity) || combat_stats.is_none() {
            continue;
        }
        let position = transform.position;
        let map_id = transform.map_id;
        let facing = transform.facing;
        let base_body = appearance.map_or(0x0190, |a| a.body_type);
        let body_id = mobile
            .map(|m| m.effective_body(base_body))
            .unwrap_or(base_body);
        let body_id = if body_id == 0 { 0x0190 } else { body_id };
        let base_hue = appearance.map_or(0, |a| a.hue);
        let body_hue = mobile
            .map(|m| m.effective_hue(base_hue))
            .unwrap_or(base_hue);
        let creature_name = resolve_creature_name(mobile, tag, body_id);
        let corpse_name = format!("{} 的屍體", creature_name);

        let serial = match allocate_item_serial(&*mapping) {
            Some(s) => s,
            None => continue,
        };

        let corpse_entity = commands.spawn_empty().id();
        mapping.register_entity_with_serial(corpse_entity, serial);

        let mut corpse_container = Container {
            max_items: 255,
            max_weight: u16::MAX,
            ..Container::default()
        };
        let mut clothing_layers: Vec<(u8, u32)> = Vec::new();
        let mut clothing_infos: Vec<ContainerItemInfo> = Vec::new();

        // 若 NPC／人形怪物身上有穿戴裝備或背包，將可掉落物品轉移至屍體容器
        if let Some(mut eq) = eq_opt {
            let mut kept_layers = Vec::with_capacity(eq.layers.len());
            for (equip_layer, item_entity) in eq.layers.drain(..) {
                if is_protected_equipment_layer(equip_layer) {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                }
                let Ok((item, loc_opt, pos_opt, ns_opt)) = items.get_mut(item_entity) else {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                };
                if item.should_stay_on_death() {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                }
                let item_serial = if let Some(s) = ns_opt.map(|n| n.serial) {
                    s
                } else if let Some(s) = mapping.get_serial(item_entity) {
                    commands.entity(item_entity).insert(NetworkSerial::new(s));
                    s
                } else if let Some(s) = allocate_item_serial(&*mapping) {
                    mapping.register_entity_with_serial(item_entity, s);
                    commands.entity(item_entity).insert(NetworkSerial::new(s));
                    s
                } else {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                };

                if let Some(mut loc) = loc_opt {
                    *loc = ItemLocation::Corpse {
                        corpse: corpse_entity,
                    };
                } else {
                    commands.entity(item_entity).insert(ItemLocation::Corpse {
                        corpse: corpse_entity,
                    });
                }
                let coords = if let Some(p) = pos_opt {
                    (p.x, p.y)
                } else {
                    let c = default_container_coords(corpse_container.items.len());
                    commands
                        .entity(item_entity)
                        .insert(ContainerPosition { x: c.0, y: c.1 });
                    c
                };
                clothing_layers.push((equip_layer, item_serial));
                clothing_infos.push(container_info(item_serial, item, coords, serial));
                corpse_container.items.push(item_entity);
                corpse_container.current_weight =
                    corpse_container.current_weight.saturating_add(item.weight);
                if let Some(inv) = inv_opt.as_deref_mut() {
                    inv.remove_item(item_entity, item.weight);
                }
            }
            eq.layers = kept_layers;
            if let Some(mut combat_eq) = combat_eq_opt {
                sync_equipment_slots_from_layers(&eq.layers, &mut combat_eq, |e| {
                    weapon_markers.contains(e)
                });
            }

            if let Some(bp_entity) = eq.backpack_entity
                && let Ok(mut bp_container) = containers.get_mut(bp_entity)
            {
                let bp_items = std::mem::take(&mut bp_container.items);
                let mut kept_items = Vec::with_capacity(bp_items.len());
                for item_entity in bp_items {
                    let Ok((item, loc_opt, pos_opt, ns_opt)) = items.get_mut(item_entity) else {
                        kept_items.push(item_entity);
                        continue;
                    };
                    if item.should_stay_on_death() {
                        kept_items.push(item_entity);
                        continue;
                    }
                    if ns_opt.is_none()
                        && mapping.get_serial(item_entity).is_none()
                        && let Some(s) = allocate_item_serial(&*mapping)
                    {
                        mapping.register_entity_with_serial(item_entity, s);
                        commands.entity(item_entity).insert(NetworkSerial::new(s));
                    }
                    bp_container.current_weight =
                        bp_container.current_weight.saturating_sub(item.weight);
                    if let Some(mut loc) = loc_opt {
                        *loc = ItemLocation::Corpse {
                            corpse: corpse_entity,
                        };
                    } else {
                        commands.entity(item_entity).insert(ItemLocation::Corpse {
                            corpse: corpse_entity,
                        });
                    }
                    if pos_opt.is_none() {
                        let c = default_container_coords(corpse_container.items.len());
                        commands
                            .entity(item_entity)
                            .insert(ContainerPosition { x: c.0, y: c.1 });
                    }
                    corpse_container.items.push(item_entity);
                    corpse_container.current_weight =
                        corpse_container.current_weight.saturating_add(item.weight);
                    if let Some(inv) = inv_opt.as_deref_mut() {
                        inv.remove_item(item_entity, item.weight);
                    }
                }
                bp_container.items = kept_items;
            }
        }

        let corpse_item = Item {
            item_id: ITEM_ID_CORPSE,
            amount: body_id,
            weight: 0,
            color: body_hue,
            name: corpse_name.clone(),
            movable: false,
            ..Item::default()
        };
        let cx = position.x.round() as i32;
        let cy = position.y.round() as i32;
        let cz = z_of(position);
        let cx_u16 = position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        let cy_u16 = position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;

        let corpse_pkt = world_item_packet(serial, &corpse_item, cx, cy, cz);
        let clothing_raw = CorpseClothingPacket {
            corpse_serial: serial,
            items: clothing_layers,
        }
        .encode();
        let (opl_hash, _) = build_item_opl_packet(serial, &corpse_name);
        let opl_pkt = UoPacket::OplInfo {
            serial,
            hash: opl_hash,
        };
        let death_sound_raw =
            build_raw_sound_packet(creature_death_sound(body_id), cx_u16, cy_u16, cz);
        let victim_serial = mapping.get_serial(entity);
        let death_anim_pkt = victim_serial.map(|s| UoPacket::CharacterAnimation {
            serial: s,
            action: crate::core::ecs::systems::combat::ACTION_DEATH_FALL,
            frame_count: 4,
            repeat_count: 1,
            forward: true,
            repeat: false,
            delay: 0,
        });
        let delete_victim_pkt = victim_serial.map(|s| UoPacket::DeleteObject { serial: s });

        commands.entity(corpse_entity).insert((
            corpse_item,
            corpse_container,
            Corpse {
                owner: entity,
                owner_serial: victim_serial,
                monster_type: creature_name.clone(),
                created_at: Instant::now(),
                decay_seconds: 300.0,
                looted: false,
                carved: false,
            },
            Transform::new(position, map_id, facing),
            ItemLocation::Ground,
            NetworkSerial::new(serial),
            // 戰利品延遲填充（命令遞延後屍體實體才會存在於世界中）。
            PendingLoot(roll_creature_loot(&creature_name, body_id)),
        ));

        if let Some(bridge) = bridge.as_deref_mut() {
            for (obs_tf, link) in observers.iter() {
                if obs_tf.map_id != map_id
                    || !is_within_aoi(
                        cx,
                        cy,
                        obs_tf.position.x.round() as i32,
                        obs_tf.position.y.round() as i32,
                        DEFAULT_AOI_VIEW_RADIUS,
                    )
                {
                    continue;
                }
                if let Some(anim) = death_anim_pkt.as_ref() {
                    let _ =
                        bridge.send_event(link.session_id, EcsToNetEvent::SendPacket(anim.clone()));
                }
                let _ = bridge.send_event(
                    link.session_id,
                    EcsToNetEvent::SendRawPacket(death_sound_raw.clone()),
                );
                if let Some(del_pkt) = delete_victim_pkt.as_ref() {
                    if let Some(vs) = victim_serial
                        && let Some(stats) = combat_stats
                    {
                        let _ = bridge.send_event(
                            link.session_id,
                            EcsToNetEvent::SendPacket(UoPacket::UpdateHealth {
                                serial: vs,
                                max_hp: stats.max_hit_points.max(1),
                                hp: 0,
                            }),
                        );
                    }
                    let _ = bridge
                        .send_event(link.session_id, EcsToNetEvent::SendPacket(del_pkt.clone()));
                    if let Some(vs) = victim_serial
                        && let Some(entry) = bridge.session_entry_mut(link.session_id)
                    {
                        entry.visible_mobiles.remove(&vs);
                    }
                }
                log_item_packet("item_network::corpse_death_system", link.session_id, &corpse_pkt);
                if bridge
                    .send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(corpse_pkt.clone()),
                    )
                    .is_ok()
                    && let Some(entry) = bridge.session_entry_mut(link.session_id)
                {
                    entry.visible_items.insert(serial);
                }
                let _ = bridge.send_event(
                    link.session_id,
                    EcsToNetEvent::SendRawPacket(clothing_raw.clone()),
                );
                let _ =
                    bridge.send_event(link.session_id, EcsToNetEvent::SendPacket(opl_pkt.clone()));
                if !clothing_infos.is_empty() {
                    let content_pkt = UoPacket::ContainerContent {
                        items: clothing_infos.clone(),
                    };
                    log_item_packet(
                        "item_network::corpse_death_system",
                        link.session_id,
                        &content_pkt,
                    );
                    let _ = bridge.send_event(
                        link.session_id,
                        EcsToNetEvent::SendPacket(content_pkt),
                    );
                }
                if debug_06_enabled() {
                    info!(
                        "[DEATH-DIAG] system=corpse_death_system observer={} victim_serial={:?} corpse_serial=0x{:08X} open_container_0x24_sent=false delete_object_0x1d_sent={} order=anim->sound->hp0->0x1d_delete->0x1a_corpse->clothing->opl->0x3c_content->(after_loop:unregister_entity->commands_despawn) ts_ms={}",
                        link.session_id,
                        victim_serial.map(|s| format!("0x{s:08X}")),
                        serial,
                        delete_victim_pkt.is_some(),
                        diag_epoch_ms()
                    );
                }
            }
        }
        // 移除死亡怪物實體與網路序號映射，避免活體殘留並讓刷怪器計時重生
        mapping.unregister_entity(entity);
        commands.entity(entity).despawn();
        if debug_06_enabled() {
            info!(
                "[DEATH-DIAG] system=corpse_death_system victim_serial={:?} corpse_serial=0x{:08X} step=unregister_entity_then_commands_despawn ts_ms={}",
                victim_serial.map(|s| format!("0x{s:08X}")),
                serial,
                diag_epoch_ms()
            );
        }
    }
}

/// 將 `PendingLoot` 實體化為物品並寫入屍體容器（在命令遞延適用後執行），
/// 同時分配 `NetworkSerial` 並建立 `ItemLocation::Corpse` 關聯，確保 `0x3C` 可讀取與拾取。
pub fn apply_corpse_loot_system(
    mut commands: Commands,
    mut query: Query<(Entity, &mut Container, &PendingLoot)>,
    mut mapping: Option<ResMut<EntityMappingManager>>,
) {
    for (corpse_entity, mut container, pending) in query.iter_mut() {
        let base_idx = container.items.len();
        for (idx, (item_id, amount)) in pending.0.iter().enumerate() {
            let (cx, cy) = default_container_coords(base_idx + idx);
            let is_gold = is_gold_item_id(*item_id);
            let stackable = is_gold || is_stackable_loot_item_id(*item_id);
            let mut loot_item = Item {
                item_id: *item_id,
                amount: *amount,
                weight: if is_gold { gold_stack_weight(*amount) } else { 0 },
                name: loot_item_name(*item_id),
                movable: true,
                stackable,
                ..Item::default()
            };
            apply_item_defaults(&mut loot_item);
            let mut entity_cmds = commands.spawn((
                loot_item,
                ContainerPosition { x: cx, y: cy },
                ItemLocation::Corpse {
                    corpse: corpse_entity,
                },
            ));
            insert_equipment_stats_on_commands(&mut entity_cmds, *item_id, None);
            let item_entity = entity_cmds.id();
            if let Some(map_res) = mapping.as_deref_mut()
                && let Some(item_serial) = allocate_item_serial(map_res)
            {
                map_res.register_entity_with_serial(item_entity, item_serial);
                entity_cmds.insert(NetworkSerial::new(item_serial));
            }
            container.items.push(item_entity);
        }
        commands.entity(corpse_entity).remove::<PendingLoot>();
    }
}

/// 玩家死亡屍體生成與物品轉移系統（`T-02-13`）。
///
/// - 於死亡玩家原座標生成 `0x2006` 屍體容器實體（掛載 `Container`、`Corpse`、`Transform`、`ItemLocation::Ground`）。
/// - 將身上可掉落裝備（排除 `BACKPACK`、`HAIR`、`FACIAL_HAIR`、`BANK_BOX` 與 `Newbied`/`Blessed`/`quest_item`）轉移至屍體。
/// - 將背包內非 `Newbied`/`Blessed`/`quest_item` 物品轉移至屍體，保留祝福／新手／任務物品於角色身上。
/// - 啟動屍體腐化計時器（`DEFAULT_PLAYER_CORPSE_DECAY_SECONDS`）。
///
/// ## `[待確認規格]`
/// - 屍體腐化秒數（目前暫定 `420.0` 秒）、化骨階段轉換與戰利品拾取犯罪判定規則（交由 `T-02-14`）。
/// - 屍體 `0x78` / `0x89` 紙娃娃外觀同步與保險（Insured）／詛咒（Cursed）延伸規則。
#[allow(clippy::type_complexity)]
#[allow(clippy::too_many_arguments)]
pub fn player_corpse_death_system(
    mut commands: Commands,
    mut death_events: MessageReader<EntityDiedEvent>,
    mut players: Query<
        (
            Entity,
            &Player,
            &CombatStats,
            &Transform,
            Option<&UoAppearance>,
            Option<&mut PlayerEquipment>,
            Option<&mut crate::core::ecs::systems::inventory::Equipment>,
            Option<&mut Inventory>,
        ),
        (With<Player>, Without<CorpseSpawnedOnDeath>),
    >,
    mut containers: Query<&mut Container>,
    mut items: Query<(
        &Item,
        Option<&mut ItemLocation>,
        Option<&ContainerPosition>,
        Option<&NetworkSerial>,
    )>,
    observers: Query<(&Transform, &SessionLink), With<Player>>,
    weapon_markers: Query<(), With<crate::core::ecs::systems::item::WeaponStats>>,
    mut mapping: Option<ResMut<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let mut dead_players: std::collections::HashSet<Entity> =
        death_events.read().map(|ev| ev.entity).collect();
    for (entity, _, stats, _, _, _, _, _) in players.iter() {
        if !stats.is_alive() {
            dead_players.insert(entity);
        }
    }
    if dead_players.is_empty() {
        return;
    }

    for player_entity in dead_players {
        let Ok((_, player_info, stats, transform, appearance, eq_opt, combat_eq_opt, mut inv_opt)) =
            players.get_mut(player_entity)
        else {
            continue;
        };
        if stats.is_alive() {
            continue;
        }

        commands.entity(player_entity).insert(CorpseSpawnedOnDeath);

        let position = transform.position;
        let map_id = transform.map_id;
        let facing = transform.facing;
        let player_name = player_info.character_name.clone();
        let body_id = appearance.map_or(0x0190, |a| {
            if a.body_type == 0 {
                0x0190
            } else {
                a.body_type
            }
        });
        let hue = appearance.map_or(0, |a| a.hue);

        let corpse_entity = commands.spawn_empty().id();
        let corpse_serial = mapping.as_deref_mut().and_then(|m| {
            let s = allocate_item_serial(m)?;
            m.register_entity_with_serial(corpse_entity, s);
            Some(s)
        });

        let mut corpse_container = Container {
            max_items: 255,
            max_weight: u16::MAX,
            ..Container::default()
        };
        let mut clothing_layers: Vec<(u8, u32)> = Vec::new();
        let mut clothing_infos: Vec<ContainerItemInfo> = Vec::new();

        if let Some(mut eq) = eq_opt {
            // 1. 轉移身上裝備（保留基礎層位與 Newbied / Blessed / quest_item）
            let mut kept_layers = Vec::with_capacity(eq.layers.len());
            for (equip_layer, item_entity) in eq.layers.drain(..) {
                if is_protected_equipment_layer(equip_layer) {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                }
                let Ok((item, loc_opt, pos_opt, ns_opt)) = items.get_mut(item_entity) else {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                };
                if item.should_stay_on_death() {
                    kept_layers.push((equip_layer, item_entity));
                    continue;
                }
                let item_serial_opt = ns_opt.map(|n| n.serial).or_else(|| {
                    mapping.as_deref_mut().and_then(|m| {
                        let s = m.get_serial(item_entity).or_else(|| {
                            let s = allocate_item_serial(m)?;
                            m.register_entity_with_serial(item_entity, s);
                            Some(s)
                        })?;
                        commands.entity(item_entity).insert(NetworkSerial::new(s));
                        Some(s)
                    })
                });
                if let Some(mut loc) = loc_opt {
                    *loc = ItemLocation::Corpse {
                        corpse: corpse_entity,
                    };
                } else {
                    commands.entity(item_entity).insert(ItemLocation::Corpse {
                        corpse: corpse_entity,
                    });
                }
                let coords = if let Some(p) = pos_opt {
                    (p.x, p.y)
                } else {
                    let c = default_container_coords(corpse_container.items.len());
                    commands
                        .entity(item_entity)
                        .insert(ContainerPosition { x: c.0, y: c.1 });
                    c
                };
                if let Some(item_serial) = item_serial_opt {
                    clothing_layers.push((equip_layer, item_serial));
                    if let Some(c_serial) = corpse_serial {
                        clothing_infos.push(container_info(item_serial, item, coords, c_serial));
                    }
                }
                corpse_container.items.push(item_entity);
                corpse_container.current_weight =
                    corpse_container.current_weight.saturating_add(item.weight);
                if let Some(inv) = inv_opt.as_deref_mut() {
                    inv.remove_item(item_entity, item.weight);
                }
            }
            eq.layers = kept_layers;
            if let Some(mut combat_eq) = combat_eq_opt {
                sync_equipment_slots_from_layers(&eq.layers, &mut combat_eq, |e| {
                    weapon_markers.contains(e)
                });
            }

            // 2. 轉移背包內非新手／非祝福／非任務物品
            if let Some(bp_entity) = eq.backpack_entity
                && let Ok(mut bp_container) = containers.get_mut(bp_entity)
            {
                let bp_items = std::mem::take(&mut bp_container.items);
                let mut kept_items = Vec::with_capacity(bp_items.len());
                for item_entity in bp_items {
                    let Ok((item, loc_opt, pos_opt, ns_opt)) = items.get_mut(item_entity) else {
                        kept_items.push(item_entity);
                        continue;
                    };
                    if item.should_stay_on_death() {
                        kept_items.push(item_entity);
                        continue;
                    }
                    bp_container.current_weight =
                        bp_container.current_weight.saturating_sub(item.weight);
                    if let Some(mut loc) = loc_opt {
                        *loc = ItemLocation::Corpse {
                            corpse: corpse_entity,
                        };
                    } else {
                        commands.entity(item_entity).insert(ItemLocation::Corpse {
                            corpse: corpse_entity,
                        });
                    }
                    let coords = if let Some(p) = pos_opt {
                        (p.x, p.y)
                    } else {
                        let c = default_container_coords(corpse_container.items.len());
                        commands
                            .entity(item_entity)
                            .insert(ContainerPosition { x: c.0, y: c.1 });
                        c
                    };
                    // 為轉移物品補上網路序列號並納入屍體內容封包，確保客戶端可檢視／取回。
                    let item_serial_opt = ns_opt.map(|n| n.serial).or_else(|| {
                        mapping.as_deref_mut().and_then(|m| {
                            let s = m.get_serial(item_entity).or_else(|| {
                                let s = allocate_item_serial(m)?;
                                m.register_entity_with_serial(item_entity, s);
                                Some(s)
                            })?;
                            commands.entity(item_entity).insert(NetworkSerial::new(s));
                            Some(s)
                        })
                    });
                    if let (Some(item_serial), Some(c_serial)) = (item_serial_opt, corpse_serial) {
                        clothing_infos.push(container_info(item_serial, item, coords, c_serial));
                    }
                    corpse_container.items.push(item_entity);
                    corpse_container.current_weight =
                        corpse_container.current_weight.saturating_add(item.weight);
                    if let Some(inv) = inv_opt.as_deref_mut() {
                        inv.remove_item(item_entity, item.weight);
                    }
                }
                bp_container.items = kept_items;
            }
        }

        let corpse_name = format!("{} 的屍體", player_name);
        let corpse_item = Item {
            item_id: ITEM_ID_CORPSE,
            amount: body_id,
            weight: 0,
            color: hue,
            name: corpse_name.clone(),
            movable: false,
            ..Item::default()
        };

        let owner_serial = mapping.as_deref().and_then(|m| m.get_serial(player_entity));
        commands.entity(corpse_entity).insert((
            corpse_item.clone(),
            corpse_container,
            Corpse {
                owner: player_entity,
                owner_serial,
                monster_type: player_name,
                created_at: Instant::now(),
                decay_seconds: DEFAULT_PLAYER_CORPSE_DECAY_SECONDS,
                looted: false,
                carved: false,
            },
            Transform::new(position, map_id, facing),
            ItemLocation::Ground,
        ));

        if let Some(serial) = corpse_serial {
            commands
                .entity(corpse_entity)
                .insert(NetworkSerial::new(serial));
            if let Some(bridge) = bridge.as_deref_mut() {
                let x = position.x.round() as i32;
                let y = position.y.round() as i32;
                let z = position
                    .z
                    .round()
                    .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8;
                let x_u16 = position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
                let y_u16 = position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
                let packet = world_item_packet(serial, &corpse_item, x, y, z);
                let clothing_raw = CorpseClothingPacket {
                    corpse_serial: serial,
                    items: clothing_layers,
                }
                .encode();
                let (opl_hash, _) = build_item_opl_packet(serial, &corpse_name);
                let opl_pkt = UoPacket::OplInfo {
                    serial,
                    hash: opl_hash,
                };
                let death_sound_raw =
                    build_raw_sound_packet(creature_death_sound(body_id), x_u16, y_u16, z);

                for (obs_transform, obs_link) in observers.iter() {
                    if obs_transform.map_id != map_id {
                        continue;
                    }
                    let ox = obs_transform.position.x.round() as i32;
                    let oy = obs_transform.position.y.round() as i32;
                    if is_within_aoi(ox, oy, x, y, DEFAULT_AOI_VIEW_RADIUS) {
                        let _ = bridge.send_event(
                            obs_link.session_id,
                            EcsToNetEvent::SendRawPacket(death_sound_raw.clone()),
                        );
                        log_item_packet(
                            "item_network::player_corpse_death_system",
                            obs_link.session_id,
                            &packet,
                        );
                        if let Err(err) = bridge.send_event(
                            obs_link.session_id,
                            EcsToNetEvent::SendPacket(packet.clone()),
                        ) {
                            warn!("廣播玩家屍體至 {} 失敗: {}", obs_link.session_id, err);
                        }
                        let _ = bridge.send_event(
                            obs_link.session_id,
                            EcsToNetEvent::SendRawPacket(clothing_raw.clone()),
                        );
                        let _ = bridge.send_event(
                            obs_link.session_id,
                            EcsToNetEvent::SendPacket(opl_pkt.clone()),
                        );
                        if !clothing_infos.is_empty() {
                            let content_pkt = UoPacket::ContainerContent {
                                items: clothing_infos.clone(),
                            };
                            log_item_packet(
                                "item_network::player_corpse_death_system",
                                obs_link.session_id,
                                &content_pkt,
                            );
                            let _ = bridge.send_event(
                                obs_link.session_id,
                                EcsToNetEvent::SendPacket(content_pkt),
                            );
                        }
                        if debug_06_enabled() {
                            info!(
                                "[DEATH-DIAG] system=player_corpse_death_system observer={} victim_serial={:?} corpse_serial=0x{:08X} open_container_0x24_sent=false delete_object_0x1d_sent=false unregister_entity=false despawn=false order=sound->0x1a_corpse->clothing->opl->0x3c_content ts_ms={}",
                                obs_link.session_id,
                                owner_serial.map(|s| format!("0x{s:08X}")),
                                serial,
                                diag_epoch_ms()
                            );
                        }
                    }
                }
            }
        }
    }
}

/// 屍體腐爛清理系統：超過 `decay_seconds` 的屍體與其內部未拾取物品一併從世界移除。
pub fn corpse_decay_system(
    mut commands: Commands,
    query: Query<(Entity, &Corpse, Option<&Container>, Option<&Transform>)>,
    observers: Query<(&Transform, &SessionLink), With<Player>>,
    mut mapping: Option<ResMut<EntityMappingManager>>,
    mut bridge: Option<ResMut<EcsNetworkBridge>>,
) {
    let now = Instant::now();
    for (corpse_entity, corpse, container_opt, transform_opt) in query.iter() {
        if now.duration_since(corpse.created_at).as_secs_f32() >= corpse.decay_seconds {
            if let Some(container) = container_opt {
                for &item_entity in &container.items {
                    if let Some(m) = mapping.as_deref_mut() {
                        m.unregister_entity(item_entity);
                    }
                    commands.entity(item_entity).despawn();
                }
            }
            let corpse_serial = mapping
                .as_deref_mut()
                .and_then(|m| m.unregister_entity(corpse_entity));
            commands.entity(corpse_entity).despawn();

            if let (Some(serial), Some(transform), Some(bridge)) =
                (corpse_serial, transform_opt, bridge.as_deref_mut())
            {
                let cx = transform.position.x.round() as i32;
                let cy = transform.position.y.round() as i32;
                let packet = UoPacket::DeleteObject { serial };
                for (obs_transform, obs_link) in observers.iter() {
                    if obs_transform.map_id != transform.map_id {
                        continue;
                    }
                    let ox = obs_transform.position.x.round() as i32;
                    let oy = obs_transform.position.y.round() as i32;
                    if is_within_aoi(ox, oy, cx, cy, DEFAULT_AOI_VIEW_RADIUS) {
                        let _ = bridge.send_event(
                            obs_link.session_id,
                            EcsToNetEvent::SendPacket(packet.clone()),
                        );
                    }
                }
            }
        }
    }
}

/// 分配落於 UO 物品區間 (`0x4100_0000..=0x7FFE_FFFF`) 的無碰撞裝備序列號
pub(crate) fn allocate_item_serial(mapping: &EntityMappingManager) -> Option<u32> {
    mapping.allocate_item_serial()
}

/// 為物品實體登記序列號；優先沿用持久化序列號，衝突時才重新分配。
fn assign_item_serial(
    world: &mut World,
    entity: Entity,
    player_serial: u32,
    preferred_serial: Option<u32>,
    kind: &str,
    name: &str,
) -> Option<u32> {
    // 舊存檔可能把物品序列號存在 Mobile 區間；必須改配到 Item 區間，
    // 否則 ClassicUO 會把物品當成 Mobile 而完全無法顯示。
    if let Some(serial) =
        preferred_serial.filter(|serial| (0x4000_0000..0x8000_0000).contains(serial))
    {
        // 檢查該序列號是否僅被已失效（不在 `World` 中）的殘留映射占用；
        // 此類殭屍映射應回收重綁，否則持久化序列號會被永久卡住而反覆改配。
        let stale_entity = world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_entity(serial))
            .filter(|&mapped| world.get_entity(mapped).is_err());
        if let Some(stale) = stale_entity
            && let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
            && mapping.unregister_entity(stale).is_some()
            && mapping.register_entity_with_serial(entity, serial)
        {
            debug!(
                "♻️ 回收陳舊物品映射 {:?} 的序列號 0x{:08X} 給玩家 0x{:08X} 的{}「{}」",
                stale, serial, player_serial, kind, name
            );
            return Some(serial);
        }

        let mut mapping = world.get_resource_mut::<EntityMappingManager>()?;
        if mapping.register_entity_with_serial(entity, serial) {
            return Some(serial);
        }
        warn!(
            "⚠️ 玩家 0x{:08X} 的{}「{}」序列號 0x{:08X} 已被占用，改分配新序列號",
            player_serial, kind, name, serial
        );
    }

    let mut mapping = world.get_resource_mut::<EntityMappingManager>()?;
    match allocate_item_serial(&mapping) {
        Some(serial) if mapping.register_entity_with_serial(entity, serial) => Some(serial),
        _ => {
            warn!(
                "⚠️ 無法為玩家 0x{:08X} {}「{}」分配序列號",
                player_serial, kind, name
            );
            None
        }
    }
}

/// 產生單件已裝備物品實體並登記序列號
fn spawn_equipped_layer(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    equip_layer: u8,
    item: Item,
) -> Option<(Entity, EquippedItemInfo)> {
    spawn_equipped_layer_with_serial(world, player, player_serial, equip_layer, item, None, None)
}

/// 產生單件已裝備物品實體，並優先沿用指定的持久化序列號。
fn spawn_equipped_layer_with_serial(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    equip_layer: u8,
    item: Item,
    preferred_serial: Option<u32>,
    spellbook: Option<SpellbookComponent>,
) -> Option<(Entity, EquippedItemInfo)> {
    let item_id = item.item_id;
    let hue = item.color;
    let name = item.name.clone();

    let entity = world
        .spawn((
            item,
            ItemLocation::Equipped {
                owner: player,
                layer: equip_layer,
            },
        ))
        .id();
    if let Some(book) = spellbook {
        world.entity_mut(entity).insert(book);
    }

    let assigned_serial = assign_item_serial(
        world,
        entity,
        player_serial,
        preferred_serial,
        "初始裝備",
        &name,
    );

    if let Some(serial) = assigned_serial {
        Some((
            entity,
            EquippedItemInfo {
                serial,
                item_id,
                layer: equip_layer,
                hue,
            },
        ))
    } else {
        world.despawn(entity);
        None
    }
}

/// 在背包內生成道具並登記序列號、加入 `Inventory` 與背包 `Container`（可選指定容器內座標）
fn spawn_backpack_item(
    world: &mut World,
    player: Entity,
    bp_entity: Entity,
    player_serial: u32,
    item: Item,
    container_pos: Option<ContainerPosition>,
) {
    spawn_backpack_item_with_serial(
        world,
        player,
        bp_entity,
        player_serial,
        item,
        container_pos,
        None,
        None,
    );
}

/// 在背包內生成道具，並優先沿用指定的持久化序列號。
#[allow(clippy::too_many_arguments)]
fn spawn_backpack_item_with_serial(
    world: &mut World,
    player: Entity,
    bp_entity: Entity,
    player_serial: u32,
    item: Item,
    container_pos: Option<ContainerPosition>,
    preferred_serial: Option<u32>,
    spellbook: Option<SpellbookComponent>,
) -> Option<Entity> {
    let weight = item.weight;
    let name = item.name.clone();

    // 未指明座標（新手贈送道具／無座標存檔還原）時，沿用容器開啟畫面的列舉預設格位，
    // 避免日後拆分刷新（0x25）把剩餘堆疊回報成 (0,0) 而跳至背包左上角。
    let container_pos = container_pos.or_else(|| {
        let idx = world.get::<Container>(bp_entity).map_or(0, |c| c.items.len());
        let (x, y) = default_container_coords(idx);
        Some(ContainerPosition { x, y })
    });

    let entity = world
        .spawn((item, ItemLocation::Backpack { owner: player }))
        .id();
    if let Some(book) = spellbook {
        world.entity_mut(entity).insert(book);
    }
    if let Some(pos) = container_pos {
        world.entity_mut(entity).insert(pos);
    }

    let assigned_serial = assign_item_serial(
        world,
        entity,
        player_serial,
        preferred_serial,
        "背包道具",
        &name,
    );

    if assigned_serial.is_none() {
        world.despawn(entity);
        return None;
    }

    let added = world
        .get_mut::<Inventory>(player)
        .is_some_and(|mut inv| inv.add_item(entity, weight));
    if !added {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(entity);
        }
        world.despawn(entity);
        return None;
    }

    if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
        container.items.push(entity);
    }
    Some(entity)
}

/// 在背包內生成新手道具並登記序列號、加入 `Inventory` 與背包 `Container`
fn spawn_backpack_starter_item(
    world: &mut World,
    player: Entity,
    bp_entity: Entity,
    player_serial: u32,
    item: Item,
    spellbook: Option<SpellbookComponent>,
) {
    if let Some(entity) = spawn_backpack_item_with_serial(
        world,
        player,
        bp_entity,
        player_serial,
        item,
        None,
        None,
        spellbook,
    ) {
        sync_item_entity_defaults(world, entity, None);
    }
}

/// 在銀行箱內生成持久化還原的道具，並優先沿用指定的持久化序列號。
#[allow(clippy::too_many_arguments)]
fn spawn_bank_box_item_with_serial(
    world: &mut World,
    player: Entity,
    bank_entity: Entity,
    player_serial: u32,
    item: Item,
    container_pos: Option<ContainerPosition>,
    preferred_serial: Option<u32>,
    spellbook: Option<SpellbookComponent>,
) -> Option<Entity> {
    let weight = item.weight;
    let name = item.name.clone();

    let entity = world
        .spawn((item, ItemLocation::BankBox { owner: player }))
        .id();
    if let Some(book) = spellbook {
        world.entity_mut(entity).insert(book);
    }
    if let Some(pos) = container_pos {
        world.entity_mut(entity).insert(pos);
    }

    let assigned_serial = assign_item_serial(
        world,
        entity,
        player_serial,
        preferred_serial,
        "銀行箱道具",
        &name,
    );

    if assigned_serial.is_none() {
        world.despawn(entity);
        return None;
    }

    let added = world
        .get_mut::<Container>(bank_entity)
        .is_some_and(|mut container| container.add_item(entity, weight));
    if !added {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(entity);
        }
        world.despawn(entity);
        return None;
    }
    Some(entity)
}

/// 將新生成的道具放入玩家背包並同步容器、網路封包與持久化快照失敗原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddBackpackItemError {
    BackpackNotFound,
    SlotsFull,
    WeightExceeded,
    SerialAllocationFailed,
}

/// 將新生成的道具放入玩家背包、同步 `Inventory` 與背包 `Container`、發送 `AddToContainer` 並更新持久化快照
pub(crate) fn add_new_item_to_backpack(
    world: &mut World,
    player: Entity,
    item: Item,
) -> Result<Entity, AddBackpackItemError> {
    let (bp_index, max_slots, current_weight, max_weight) = {
        let Some(inv) = world.get::<Inventory>(player) else {
            return Err(AddBackpackItemError::BackpackNotFound);
        };
        (
            inv.items.len(),
            inv.max_slots,
            inv.current_weight,
            inv.max_weight,
        )
    };
    if bp_index >= usize::from(max_slots) {
        return Err(AddBackpackItemError::SlotsFull);
    }
    if current_weight
        .checked_add(item.weight)
        .is_none_or(|total| total > max_weight)
    {
        return Err(AddBackpackItemError::WeightExceeded);
    }

    let coords = default_container_coords(bp_index);
    let weight = item.weight;
    let item_snapshot = item.clone();

    let item_entity = world
        .spawn((
            item,
            ItemLocation::Backpack { owner: player },
            ContainerPosition {
                x: coords.0,
                y: coords.1,
            },
        ))
        .id();

    let assigned_serial =
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            match allocate_item_serial(&mapping) {
                Some(serial) if mapping.register_entity_with_serial(item_entity, serial) => {
                    Some(serial)
                }
                _ => {
                    world.despawn(item_entity);
                    return Err(AddBackpackItemError::SerialAllocationFailed);
                }
            }
        } else {
            None
        };

    let added = world
        .get_mut::<Inventory>(player)
        .is_some_and(|mut inv| inv.add_item(item_entity, weight));
    if !added {
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(item_entity);
        }
        world.despawn(item_entity);
        return Err(AddBackpackItemError::BackpackNotFound);
    }

    sync_backpack_container(world, player, item_entity, true);

    if let (Some(session_id), Some(player_serial), Some(item_serial)) = (
        world.get::<SessionLink>(player).map(|link| link.session_id),
        serial_of(world, player),
        assigned_serial,
    ) {
        let bp_serial = player_backpack_serial(world, player, player_serial);
        let info = container_info(item_serial, &item_snapshot, coords, bp_serial);
        send_packet(world, session_id, UoPacket::AddToContainer(info));
    }

    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    Ok(item_entity)
}

/// 優先疊加至背包內同類可堆疊物品，若無合適堆疊則呼叫 [`add_new_item_to_backpack`]
pub(crate) fn stack_or_add_item_to_backpack(
    world: &mut World,
    player: Entity,
    item: Item,
) -> Result<Entity, AddBackpackItemError> {
    if item.stackable && item.amount > 0 {
        let mut target_entity: Option<Entity> = None;
        {
            let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
            for (entity, existing, loc) in query.iter(world) {
                if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
                    && existing.stackable
                    && existing.item_id == item.item_id
                    && existing.color == item.color
                    && existing.amount.checked_add(item.amount).is_some()
                {
                    target_entity = Some(entity);
                    break;
                }
            }
        }

        if let Some(existing_entity) = target_entity {
            let Some(inv) = world.get::<Inventory>(player) else {
                return Err(AddBackpackItemError::BackpackNotFound);
            };
            if inv
                .current_weight
                .checked_add(item.weight)
                .is_none_or(|total| total > inv.max_weight)
            {
                return Err(AddBackpackItemError::WeightExceeded);
            }

            if let Some(mut existing_item) = world.get_mut::<Item>(existing_entity) {
                existing_item.amount = existing_item.amount.saturating_add(item.amount);
                existing_item.weight = existing_item.weight.saturating_add(item.weight);
            }
            if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                inv.current_weight = inv.current_weight.saturating_add(item.weight);
            }
            if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
                && let Some(mut p) = world.get_mut::<Player>(player)
            {
                p.current_weight = inv_weight;
            }

            if let (Some(session_id), Some(player_serial), Some(item_serial), Some(snapshot)) = (
                world.get::<SessionLink>(player).map(|link| link.session_id),
                serial_of(world, player),
                world
                    .get_resource::<EntityMappingManager>()
                    .and_then(|m| m.get_serial(existing_entity)),
                world.get::<Item>(existing_entity).cloned(),
            ) {
                let coords = world
                    .get::<ContainerPosition>(existing_entity)
                    .map_or((0, 0), |pos| (pos.x, pos.y));
                let bp_serial = player_backpack_serial(world, player, player_serial);
                let info = container_info(item_serial, &snapshot, coords, bp_serial);
                send_packet(world, session_id, UoPacket::AddToContainer(info));
            }

            sync_player_items_snapshot(world, player);
            crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
            return Ok(existing_entity);
        }
    }

    add_new_item_to_backpack(world, player, item)
}

/// 從玩家背包／隨身容器扣減指定物品實體的數量；若數量歸零則安全移除並發送 `DeleteObject`
pub(crate) fn consume_backpack_item_entity(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
    amount: u16,
) -> Result<u16, String> {
    if amount == 0 {
        return Ok(0);
    }

    let (item_id, current_amount, current_weight) = {
        let Some(item) = world.get::<Item>(item_entity) else {
            return Err("找不到目標物品實體".to_string());
        };
        (item.item_id, item.amount, item.weight)
    };

    if current_amount < amount {
        return Err(format!(
            "物品數量不足：需要 {amount}，目前僅有 {current_amount}"
        ));
    }

    let session_id = world.get::<SessionLink>(player).map(|link| link.session_id);

    if current_amount > amount {
        let new_amount = current_amount - amount;
        let new_weight = if is_gold_item_id(item_id) {
            gold_stack_weight(new_amount)
        } else {
            ((u32::from(current_weight) * u32::from(new_amount))
                / u32::from(current_amount)) as u16
        };
        let weight_delta = current_weight.saturating_sub(new_weight);
        if let Some(mut item) = world.get_mut::<Item>(item_entity) {
            item.amount = new_amount;
            item.weight = new_weight;
        }
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.current_weight = inv.current_weight.saturating_sub(weight_delta);
        }
        if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
            && let Some(mut p) = world.get_mut::<Player>(player)
        {
            p.current_weight = inv_weight;
        }
        if let Some(sid) = session_id
            && let Some(item_serial) = serial_of(world, item_entity)
            && let Some(item_snapshot) = world.get::<Item>(item_entity).cloned()
        {
            let bp_serial = player_root_container(world, player)
                .and_then(|bp| serial_of(world, bp))
                .or_else(|| {
                    world
                        .get::<PlayerEquipment>(player)
                        .map(|eq| eq.backpack_serial)
                })
                .or_else(|| {
                    world
                        .get::<SessionLink>(player)
                        .map(|link| backpack_serial(link.player_serial))
                });
            if let Some(container_serial) = bp_serial {
                let coords = world
                    .get::<ContainerPosition>(item_entity)
                    .map(|p| (p.x, p.y))
                    .unwrap_or((10, 10));
                let info = container_info(item_serial, &item_snapshot, coords, container_serial);
                send_packet(world, sid, UoPacket::AddToContainer(info));
            }
        }
    } else {
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.remove_item(item_entity, current_weight);
        }
        detach_from_owned_containers(world, player, item_entity, current_weight);
        if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
            && let Some(mut p) = world.get_mut::<Player>(player)
        {
            p.current_weight = inv_weight;
        }
        let item_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .and_then(|mut m| m.unregister_entity(item_entity));
        if let (Some(sid), Some(serial)) = (session_id, item_serial) {
            send_packet(world, sid, UoPacket::DeleteObject { serial });
        }
        world.despawn(item_entity);
    }

    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    Ok(amount)
}

/// 擷取玩家目前身上已裝備物品（不含背包本身）、背包內物品與個人銀行箱物品快照
pub fn capture_player_items(world: &World, player: Entity) -> PersistedPlayerItems {
    let mut equipped = Vec::new();
    if let Some(eq) = world.get::<PlayerEquipment>(player) {
        for &(equip_layer, entity) in &eq.layers {
            if equip_layer == layer::BACKPACK {
                continue;
            }
            if !matches!(
                world.get::<ItemLocation>(entity),
                Some(ItemLocation::Equipped { owner, layer }) if *owner == player && *layer == equip_layer
            ) {
                continue;
            }
            if let Some(item) = world.get::<Item>(entity) {
                equipped.push(PersistedEquippedItem {
                    layer: equip_layer,
                    item: item.clone(),
                    serial: item_serial_for_persistence(world, entity),
                    spellbook: world.get::<SpellbookComponent>(entity).cloned(),
                });
            }
        }
    }

    let mut backpack = Vec::new();
    let mut seen = Vec::new();
    if let Some(inv) = world.get::<Inventory>(player) {
        for &entity in &inv.items {
            if seen.contains(&entity) {
                continue;
            }
            seen.push(entity);
            if !matches!(
                world.get::<ItemLocation>(entity),
                Some(ItemLocation::Backpack { owner }) if *owner == player
            ) {
                continue;
            }
            if let Some(item) = world.get::<Item>(entity) {
                let pos = world.get::<ContainerPosition>(entity).copied();
                backpack.push(PersistedBackpackItem {
                    item: item.clone(),
                    container_x: pos.map(|p| p.x),
                    container_y: pos.map(|p| p.y),
                    serial: item_serial_for_persistence(world, entity),
                    spellbook: world.get::<SpellbookComponent>(entity).cloned(),
                });
            }
        }
    }

    let mut bank_box = Vec::new();
    let mut bank_seen = Vec::new();
    if let Some(bank_container) = world
        .get::<BankBox>(player)
        .and_then(|bank| world.get::<Container>(bank.container))
    {
        for &entity in &bank_container.items {
            if bank_seen.contains(&entity) {
                continue;
            }
            bank_seen.push(entity);
            if !matches!(
                world.get::<ItemLocation>(entity),
                Some(ItemLocation::BankBox { owner }) if *owner == player
            ) {
                continue;
            }
            if let Some(item) = world.get::<Item>(entity) {
                let pos = world.get::<ContainerPosition>(entity).copied();
                bank_box.push(PersistedBackpackItem {
                    item: item.clone(),
                    container_x: pos.map(|p| p.x),
                    container_y: pos.map(|p| p.y),
                    serial: item_serial_for_persistence(world, entity),
                    spellbook: world.get::<SpellbookComponent>(entity).cloned(),
                });
            }
        }
    }

    // 孤兒銀行物品回收：容器身分漂移（例如銀行箱序列號被改配、`BankBox` 元件改指向新容器）後，
    // 舊容器內的物品仍是 `ItemLocation::BankBox { owner: 此玩家 }`，卻不在 `BankBox` 目前指向的
    // 容器裡。若只依容器清單擷取，這些物品會被寫成空快照而永久遺失（金幣消失的成因）。
    // 僅在正規擷取為空時才掃描世界，正常路徑零額外開銷。
    if bank_box.is_empty() {
        // `capture_player_items` 只拿得到 `&World`，無法建立可變 `QueryState`，
        // 故走唯讀 `try_query`（與 `housing.rs` 的既有做法一致）。
        let candidates: Vec<Entity> = world
            .try_query::<(Entity, &ItemLocation)>()
            .map(|mut query| {
                query
                    .iter(world)
                    .filter_map(|(entity, location)| match location {
                        ItemLocation::BankBox { owner } if *owner == player => Some(entity),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        for entity in candidates {
            let Ok(entity_ref) = world.get_entity(entity) else {
                continue;
            };
            let Some(item) = entity_ref.get::<Item>() else {
                continue;
            };
            let pos = entity_ref.get::<ContainerPosition>().copied();
            bank_box.push(PersistedBackpackItem {
                item: item.clone(),
                container_x: pos.map(|p| p.x),
                container_y: pos.map(|p| p.y),
                serial: item_serial_for_persistence(world, entity),
                spellbook: entity_ref.get::<SpellbookComponent>().cloned(),
            });
        }
        if !bank_box.is_empty() {
            warn!(
                "♻️ 玩家 {:?} 的銀行箱容器為空但世界仍有 {} 件歸屬銀行物品，已回收至持久化快照",
                player,
                bank_box.len()
            );
        }
    }

    PersistedPlayerItems {
        equipped,
        backpack,
        bank_box,
    }
}

/// 同步玩家負重與 `PersistedPlayerItems` 組件（僅在內容確實變更時才寫入）
pub fn sync_player_items_snapshot(world: &mut World, player: Entity) {
    if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
        && world
            .get::<Player>(player)
            .is_some_and(|p| p.current_weight != inv_weight)
        && let Some(mut p) = world.get_mut::<Player>(player)
    {
        p.current_weight = inv_weight;
    }

    let captured = capture_player_items(world, player);
    if world
        .get::<PersistedPlayerItems>(player)
        .is_some_and(|existing| *existing == captured)
    {
        return;
    }
    if let Ok(mut entity_mut) = world.get_entity_mut(player) {
        entity_mut.insert(captured);
    }
}

fn spawn_backpack_container(
    world: &mut World,
    player: Entity,
    player_serial: u32,
) -> (Entity, u32, EquippedItemInfo) {
    let bp_serial = backpack_serial(player_serial);
    let bp_entity = world
        .spawn((
            Item {
                item_id: ITEM_ID_BACKPACK,
                amount: 1,
                weight: 0,
                movable: false,
                name: "Backpack".to_string(),
                ..Item::default()
            },
            Container::default(),
            ItemLocation::Equipped {
                owner: player,
                layer: layer::BACKPACK,
            },
        ))
        .id();

    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
        && !mapping.register_entity_with_serial(bp_entity, bp_serial)
    {
        warn!(
            "⚠️ 登記玩家 0x{:08X} 背包序列號 0x{:08X} 失敗",
            player_serial, bp_serial
        );
    }

    (
        bp_entity,
        bp_serial,
        EquippedItemInfo {
            serial: bp_serial,
            item_id: ITEM_ID_BACKPACK,
            layer: layer::BACKPACK,
            hue: 0,
        },
    )
}

/// 為新進世界玩家生成並綁定預設背包（Layer `0x15`）、髮型／鬍鬚、依創角設定配對之初始服裝（上衣、褲子／裙子與鞋子）及新手道具
pub fn spawn_starter_equipment(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    appearance: &CharacterAppearance,
) -> Vec<EquippedItemInfo> {
    let (bp_entity, bp_serial, bp_info) = spawn_backpack_container(world, player, player_serial);

    let mut layers = vec![(layer::BACKPACK, bp_entity)];
    let mut equipped_infos = vec![bp_info];

    // 1. 髮型（Layer 0x0B）與鬍鬚（Layer 0x10）
    if appearance.hair_style > 0
        && let Some((e, info)) = spawn_equipped_layer(
            world,
            player,
            player_serial,
            layer::HAIR,
            Item {
                item_id: appearance.hair_style,
                amount: 1,
                weight: 0,
                color: appearance.hair_hue,
                movable: false,
                name: "Hair".to_string(),
                ..Item::default()
            },
        )
    {
        layers.push((layer::HAIR, e));
        equipped_infos.push(info);
    }

    if appearance.facial_hair_style > 0
        && let Some((e, info)) = spawn_equipped_layer(
            world,
            player,
            player_serial,
            layer::FACIAL_HAIR,
            Item {
                item_id: appearance.facial_hair_style,
                amount: 1,
                weight: 0,
                color: appearance.facial_hair_hue,
                movable: false,
                name: "Facial Hair".to_string(),
                ..Item::default()
            },
        )
    {
        layers.push((layer::FACIAL_HAIR, e));
        equipped_infos.push(info);
    }

    // 2. 依創角性別與配色生成初始上衣、下裝（褲子／裙子）與鞋子，保留所選顏色不被 Robe 覆寫
    let (legs_layer, legs_id, legs_name) = if appearance.female {
        (layer::OUTER_LEGS, ITEM_ID_SKIRT, "Skirt")
    } else {
        (layer::PANTS, ITEM_ID_LONG_PANTS, "Long Pants")
    };

    let starter_clothes = [
        (layer::SHIRT, ITEM_ID_SHIRT, "Shirt", appearance.shirt_hue),
        (legs_layer, legs_id, legs_name, appearance.pants_hue),
        (layer::SHOES, ITEM_ID_SHOES, "Shoes", 0x0000),
    ];

    for (equip_layer, item_id, name, hue) in starter_clothes {
        if let Some((e, info)) = spawn_equipped_layer(
            world,
            player,
            player_serial,
            equip_layer,
            Item {
                item_id,
                amount: 1,
                weight: 1,
                color: hue,
                movable: true,
                name: name.to_string(),
                ..Item::default()
            },
        ) {
            sync_item_entity_defaults(world, e, Some(equip_layer));
            layers.push((equip_layer, e));
            equipped_infos.push(info);
        }
    }

    // 3. 職業初始物資（資料驅動；缺設定檔時使用內建安全預設）
    let registry = world
        .get_resource::<StarterKitRegistry>()
        .cloned()
        .unwrap_or_default();
    let kit = registry.kit_for(appearance.profession);

    // 3-1. 職業專屬裝備（紙娃娃層級）
    for equip in &kit.equipment {
        if let Some((e, info)) = spawn_equipped_layer(
            world,
            player,
            player_serial,
            equip.layer,
            Item {
                item_id: equip.item_id,
                amount: 1,
                weight: equip.weight,
                color: equip.color,
                movable: equip.movable,
                name: equip.name.clone(),
                ..Item::default()
            },
        ) {
            sync_item_entity_defaults(world, e, Some(equip.layer));
            layers.push((equip.layer, e));
            equipped_infos.push(info);
        }
    }

    // 3-2. 背包道具、藥材與起始金幣
    let mut starter_items: Vec<(Item, Option<SpellbookComponent>)> = Vec::new();
    if kit.gold > 0 {
        starter_items.push((
            Item {
                item_id: ITEM_ID_GOLD,
                amount: kit.gold,
                weight: 1,
                movable: true,
                stackable: true,
                name: "Gold".to_string(),
                ..Item::default()
            },
            None,
        ));
    }
    if let Some(book_id) = kit.book_item_id {
        // 依職業法書圖形建立 `SpellbookComponent`，並預寫 ServUO 創角對應的法術位元遮罩；
        // 缺少元件會導致首次開啟後書本空白，且抄錄流程無處累積已學法術。
        let spellbook = SpellbookType::from_item_id(book_id).map(|book_type| {
            let mut book = SpellbookComponent::new(book_type);
            for &spell_id in &kit.spells {
                match u16::try_from(spell_id) {
                    Ok(id) => book.unlock_spell(id),
                    Err(_) => warn!(
                        "⚠️ 職業 {} 初始法術 ID {} 超出 u16 範圍，已略過寫入法書",
                        kit.profession, spell_id
                    ),
                }
            }
            book
        });
        starter_items.push((
            Item {
                item_id: book_id,
                amount: 1,
                weight: 1,
                movable: true,
                stackable: false,
                name: "Spellbook".to_string(),
                ..Item::default()
            },
            spellbook,
        ));
    }
    for entry in kit.items.iter().chain(kit.reagents.iter()) {
        starter_items.push((
            Item {
                item_id: entry.item_id,
                amount: entry.amount,
                weight: entry.weight,
                movable: entry.movable,
                stackable: entry.stackable,
                name: entry.name.clone(),
                ..Item::default()
            },
            None,
        ));
    }
    for (item, spellbook) in starter_items {
        spawn_backpack_starter_item(world, player, bp_entity, player_serial, item, spellbook);
    }

    if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
        && let Some(mut p) = world.get_mut::<Player>(player)
    {
        p.current_weight = inv_weight;
    }

    world.entity_mut(player).insert(PlayerEquipment {
        backpack_entity: Some(bp_entity),
        backpack_serial: bp_serial,
        layers,
    });
    sync_equipment_from_player_equipment(world, player);
    sync_player_items_snapshot(world, player);

    // 4. 觸發腳本掛鉤（引擎／函式未載入時安全略過並記錄 debug!）
    dispatch_starter_kit_hook(player_serial, appearance.profession, appearance.race);

    equipped_infos
}

/// 依持久化快照還原玩家背包（Layer `0x15`）、身上裝備與背包內既有物品（不重複發放新手道具）
pub fn restore_player_equipment(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    saved: &PersistedPlayerItems,
) -> Vec<EquippedItemInfo> {
    let (bp_entity, bp_serial, bp_info) = spawn_backpack_container(world, player, player_serial);

    let mut layers = vec![(layer::BACKPACK, bp_entity)];
    let mut equipped_infos = vec![bp_info];

    for entry in &saved.equipped {
        if entry.layer == layer::BACKPACK {
            continue;
        }
        if let Some((e, info)) = spawn_equipped_layer_with_serial(
            world,
            player,
            player_serial,
            entry.layer,
            entry.item.clone(),
            entry.serial,
            entry.spellbook.clone(),
        ) {
            sync_item_entity_defaults(world, e, Some(entry.layer));
            layers.push((entry.layer, e));
            equipped_infos.push(info);
        }
    }

    for entry in &saved.backpack {
        let pos = match (entry.container_x, entry.container_y) {
            (Some(x), Some(y)) => Some(ContainerPosition { x, y }),
            _ => None,
        };
        if let Some(e) = spawn_backpack_item_with_serial(
            world,
            player,
            bp_entity,
            player_serial,
            entry.item.clone(),
            pos,
            entry.serial,
            entry.spellbook.clone(),
        ) {
            sync_item_entity_defaults(world, e, None);
        }
    }

    if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
        && let Some(mut p) = world.get_mut::<Player>(player)
    {
        p.current_weight = inv_weight;
    }

    if let Some((bank_entity, _bank_serial)) =
        ensure_bank_box_initialized_for_login(world, player, player_serial)
    {
        for entry in &saved.bank_box {
            let pos = match (entry.container_x, entry.container_y) {
                (Some(x), Some(y)) => Some(ContainerPosition { x, y }),
                _ => None,
            };
            if let Some(e) = spawn_bank_box_item_with_serial(
                world,
                player,
                bank_entity,
                player_serial,
                entry.item.clone(),
                pos,
                entry.serial,
                entry.spellbook.clone(),
            ) {
                sync_item_entity_defaults(world, e, None);
            }
        }
    }

    world.entity_mut(player).insert(PlayerEquipment {
        backpack_entity: Some(bp_entity),
        backpack_serial: bp_serial,
        layers,
    });
    sync_equipment_from_player_equipment(world, player);

    // 還原後重新擷取實際物品狀態，確保新分配或沿用的序列號寫回持久化快照；
    // 這也能讓缺少 `serial` 的舊存檔在下次登入時自動補齊。
    let restored_items = capture_player_items(world, player);
    world.entity_mut(player).insert(restored_items);

    equipped_infos
}

/// 彙整玩家目前身上已裝備的物件清單（供 `0x78 DrawObject` 同步）
pub fn equipped_items_for(world: &World, player: Entity) -> Vec<EquippedItemInfo> {
    let Some(eq) = world.get::<PlayerEquipment>(player) else {
        return Vec::new();
    };
    eq.layers
        .iter()
        .filter_map(|&(equip_layer, entity)| {
            let serial = serial_of(world, entity)?;
            let item = world.get::<Item>(entity)?;
            Some(EquippedItemInfo {
                serial,
                item_id: item.item_id,
                layer: equip_layer,
                hue: item.color,
            })
        })
        .collect()
}

/// 玩家離線／銷毀時釋放預設背包、初始衣物及背包內物品實體與序列號映射
pub fn despawn_player_equipment(world: &mut World, player: Entity) {
    if !world.entities().contains(player) {
        let _ = cleanup_vendor_shop_sync_and_containers(world, player);
        return;
    }

    if let Ok(mut entity_mut) = world.get_entity_mut(player) {
        entity_mut.remove::<VendorShopSyncState>();
    }
    let _ = cleanup_vendor_shop_sync_and_containers(world, player);

    let mut to_despawn: Vec<Entity> = Vec::new();
    if let Ok(mut entity_mut) = world.get_entity_mut(player)
        && let Some(eq) = entity_mut.take::<PlayerEquipment>()
    {
        let _ = entity_mut.take::<crate::core::ecs::systems::inventory::Equipment>();
        to_despawn.extend(eq.layers.into_iter().map(|(_, entity)| entity));
        if let Some(bp) = eq.backpack_entity
            && !to_despawn.contains(&bp)
        {
            to_despawn.push(bp);
        }
    }
    if let Some(mut inv) = world.get_mut::<Inventory>(player) {
        for item_entity in std::mem::take(&mut inv.items) {
            if !to_despawn.contains(&item_entity) {
                to_despawn.push(item_entity);
            }
        }
        inv.current_weight = 0;
    }
    let player_serial = resolve_player_serial_for_bank(world, player, None);
    let bank = world.get_entity_mut(player).ok().and_then(|mut entity_mut| {
        entity_mut.remove::<BankBoxEquipSynced>();
        entity_mut.take::<BankBox>()
    });
    let bank_serial_hint = bank.map(|b| b.serial);
    if let Some(bank) = bank {
        if let Some(container) = world.get::<Container>(bank.container) {
            for &item_entity in &container.items {
                if !to_despawn.contains(&item_entity) {
                    to_despawn.push(item_entity);
                }
            }
        }
        if !to_despawn.contains(&bank.container) {
            to_despawn.push(bank.container);
        }
    }
    // 清理可能因容器身分漂移或元件遺失而殘留的銀行箱容器與銀行箱內物品
    let orphan_bank_entities: Vec<Entity> = world
        .query::<(Entity, &ItemLocation)>()
        .iter(world)
        .filter_map(|(entity, location)| match location {
            ItemLocation::Equipped {
                owner,
                layer: layer::BANK_BOX,
            }
            | ItemLocation::BankBox { owner }
                if *owner == player =>
            {
                Some(entity)
            }
            _ => None,
        })
        .collect();
    for entity in orphan_bank_entities {
        if !to_despawn.contains(&entity) {
            if let Some(container) = world.get::<Container>(entity) {
                for &item_entity in &container.items {
                    if !to_despawn.contains(&item_entity) {
                        to_despawn.push(item_entity);
                    }
                }
            }
            to_despawn.push(entity);
        }
    }

    for &entity in &to_despawn {
        if matches!(
            world.get::<ItemLocation>(entity),
            Some(ItemLocation::Ground)
        ) {
            continue;
        }
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(entity);
        }
        if world.entities().contains(entity) {
            world.despawn(entity);
        }
    }

    // 確保 EntityMappingManager 中該玩家銀行箱的序列號映射（含推導序列號）徹底解除，
    // 防止後續重登或重建銀行箱時發生 register_entity_with_serial 衝突。
    let mut bank_serials_to_clear = Vec::new();
    if let Some(s) = bank_serial_hint {
        bank_serials_to_clear.push(s);
    }
    if let Some(expected) = player_serial.map(bank_box_serial)
        && !bank_serials_to_clear.contains(&expected)
    {
        bank_serials_to_clear.push(expected);
    }
    if !bank_serials_to_clear.is_empty() {
        let mut stale_serials = Vec::new();
        if let Some(mapping) = world.get_resource::<EntityMappingManager>() {
            for serial in bank_serials_to_clear {
                if let Some(mapped) = mapping.get_entity(serial)
                    && (to_despawn.contains(&mapped) || !world.entities().contains(mapped))
                {
                    stale_serials.push(serial);
                }
            }
        }
        if !stale_serials.is_empty()
            && let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
        {
            for serial in stale_serials {
                mapping.unregister_serial(serial);
            }
        }
    }
}

/// 建立地面物品腐朽追蹤組件
fn on_ground_component(position: Vec3, map_id: u8) -> OnGround {
    OnGround {
        position: (position.x, position.y),
        map_id,
        dropped_at: Instant::now(),
    }
}

/// 在地面生成物品實體、登記序列號並廣播 `0x1A` 給視野內玩家
pub fn spawn_ground_item(
    world: &mut World,
    item: Item,
    x: u16,
    y: u16,
    z: i8,
    map_id: u8,
) -> Option<(Entity, u32)> {
    let position = Vec3::new(f32::from(x), f32::from(y), f32::from(z));
    let entity = world
        .spawn((
            item.clone(),
            Transform::new(position, map_id, 0),
            ItemLocation::Ground,
            on_ground_component(position, map_id),
        ))
        .id();
    let serial = world
        .get_resource_mut::<EntityMappingManager>()
        .map(|mut m| m.register_item(entity));
    let Some(serial) = serial else {
        world.despawn(entity);
        warn!("⚠️ 缺少 EntityMappingManager，無法生成地面物品");
        return None;
    };
    let packet = world_item_packet(serial, &item, i32::from(x), i32::from(y), z);
    broadcast_in_aoi(world, map_id, i32::from(x), i32::from(y), &packet, None);
    Some((entity, serial))
}

/// 重新廣播指定地面物品的最新狀態（`0x1A`：座標／圖形／色碼）。
///
/// 供 GM 建設指令（`[inc`／`[hue`／`[flip`）即時同步周邊客戶端；非地面物品靜默略過。
pub fn refresh_ground_item_in_aoi(world: &mut World, entity: Entity) {
    let Some((item, transform)) = world
        .get::<Item>(entity)
        .cloned()
        .zip(world.get::<Transform>(entity).cloned())
    else {
        return;
    };
    if world.get::<ItemLocation>(entity) != Some(&ItemLocation::Ground) {
        return;
    }
    let Some(serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
    else {
        return;
    };
    let (x, y, _) = tile_of(&transform);
    let packet = world_item_packet(serial, &item, x, y, z_of(transform.position));
    broadcast_in_aoi(world, transform.map_id, x, y, &packet, None);
}

/// 玩家進入世界時，補送視野內既有地面物品 (`0x1A`)
pub fn send_visible_ground_items(
    world: &mut World,
    session_id: SessionId,
    x: u16,
    y: u16,
    map_id: u8,
) {
    let mut query = world.query::<(Entity, &Item, &Transform, &ItemLocation)>();
    let Some(mapping) = world.get_resource::<EntityMappingManager>() else {
        return;
    };
    let packets: Vec<(u32, UoPacket)> = query
        .iter(world)
        .filter(|(_, _, t, loc)| {
            **loc == ItemLocation::Ground && {
                let (ix, iy, imap) = tile_of(t);
                imap == map_id
                    && is_within_aoi(i32::from(x), i32::from(y), ix, iy, DEFAULT_AOI_VIEW_RADIUS)
            }
        })
        .filter_map(|(entity, item, t, _)| {
            let serial = mapping.get_serial(entity)?;
            let (ix, iy, _) = tile_of(t);
            Some((
                serial,
                world_item_packet(serial, item, ix, iy, z_of(t.position)),
            ))
        })
        .collect();
    for (serial, packet) in packets {
        send_packet(world, session_id, packet);
        if let Some(mut bridge) = world.get_resource_mut::<EcsNetworkBridge>()
            && let Some(entry) = bridge.session_entry_mut(session_id)
        {
            entry.visible_items.insert(serial);
        }
    }
}

/// 判斷指定 UO `body_id` 是否為具備紙娃娃介面的人形角色（Human / Elf / Gargoyle / GM）
#[must_use]
pub const fn is_humanoid_paperdoll_body(body_id: u16) -> bool {
    matches!(
        body_id,
        400 | 401 | 402 | 403 | 605 | 606 | 607 | 608 | 666 | 667 | 694 | 695 | 987
    )
}

fn is_target_dead(world: &World, target: Entity) -> bool {
    world
        .get::<crate::core::ecs::systems::healer::GhostState>(target)
        .is_some()
        || world
            .get::<CombatStats>(target)
            .is_some_and(|s| !s.is_alive())
        || world.get::<Player>(target).is_some_and(|p| !p.is_alive())
}

fn find_corpse_for_owner(
    world: &mut World,
    owner_entity: Option<Entity>,
    owner_serial: u32,
) -> Option<(Entity, u32)> {
    let mut query = world.query::<(Entity, &Corpse, Option<&NetworkSerial>)>();
    let mut best: Option<(Entity, Option<u32>, Instant)> = None;
    for (entity, corpse, net_serial) in query.iter(world) {
        let matches = corpse.owner_serial == Some(owner_serial)
            || owner_entity.is_some_and(|e| corpse.owner == e);
        if matches && best.is_none_or(|(_, _, t)| corpse.created_at > t) {
            best = Some((entity, net_serial.map(|ns| ns.serial), corpse.created_at));
        }
    }
    let (corpse_entity, net_serial, _) = best?;
    let corpse_serial = net_serial.or_else(|| {
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(corpse_entity))
    })?;
    Some((corpse_entity, corpse_serial))
}

fn debug_06_enabled() -> bool {
    ["ARDOR_DEBUG_06", "AR_DOR_DEBUG_06"].into_iter().any(|k| {
        std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0")
    })
}

fn diag_epoch_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

struct Debug06Guard {
    session_id: SessionId,
    player_serial: u32,
    raw_serial: u32,
    target_serial: u32,
    alive_mapping_hit: bool,
    is_target_dead: Option<bool>,
    corpse_fallback_hit: Option<u32>,
    branch: &'static str,
}

impl Drop for Debug06Guard {
    fn drop(&mut self) {
        info!(
            "[0x06-DIAG] session={} player=0x{:08X} raw=0x{:08X} target=0x{:08X} alive_mapping_hit={} is_target_dead={:?} corpse_fallback_hit={:?} branch={}",
            self.session_id,
            self.player_serial,
            self.raw_serial,
            self.target_serial,
            self.alive_mapping_hit,
            self.is_target_dead,
            self.corpse_fallback_hit.map(|s| format!("0x{s:08X}")),
            self.branch
        );
    }
}

fn open_container_with_reach_check(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    container_entity: Entity,
    container_serial: u32,
) -> &'static str {
    if !can_reach_item(world, player, container_entity) {
        send_packet(
            world,
            session_id,
            UoPacket::LiftReject {
                reason: reject::OUT_OF_RANGE,
            },
        );
        return "drop(out-of-range)";
    }
    let Some(container) = world.get::<Container>(container_entity) else {
        return "drop(no-container)";
    };
    if container.is_locked {
        send_sys_message(world, session_id, "It appears to be locked.");
        return "drop(locked)";
    }
    let items = container.items.clone();
    let is_corpse = world.get::<Corpse>(container_entity).is_some();
    let gump_id = if is_corpse {
        CORPSE_GUMP_ID
    } else {
        BACKPACK_GUMP_ID
    };
    send_container_view_with_gump(world, session_id, container_serial, gump_id, items);
    if is_corpse {
        "corpse-container"
    } else {
        "item-container"
    }
}

/// 處理雙擊 (`0x06`)：雙擊自己 → `0x88` 開啟紙娃娃；背包／容器 → `0x24` + `0x3C`；其餘物品 → 發出 [`ItemUsedEvent`]
pub fn handle_use_item(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    item_serial: u32,
) {
    // ClassicUO 在雙擊目標（0x06）時會將高位元 0x80000000 設為 mobile 標記（GameActions.OpenPaperdoll → DoubleClick(serial | 0x80000000)）。
    // Server 端序列號絕不包含此位元，故在比對前需遮罩，否則紙娃娃請求會被誤判為不存在目標而靜默丟棄。
    let target_serial = item_serial & 0x7FFF_FFFF;
    let mut diag = debug_06_enabled().then_some(Debug06Guard {
        session_id,
        player_serial,
        raw_serial: item_serial,
        target_serial,
        alive_mapping_hit: false,
        is_target_dead: None,
        corpse_fallback_hit: None,
        branch: "drop(unknown)",
    });

    let Some(player) = resolve_player(world, session_id, player_serial) else {
        if let Some(d) = diag.as_mut() {
            d.branch = "drop(unresolved-player)";
        }
        warn!(
            "⚠️ 忽略未就緒或序列號不符的雙擊請求: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };

    if target_serial == player_serial {
        if let Some(d) = diag.as_mut() {
            d.alive_mapping_hit = true;
            d.branch = "self-paperdoll";
        }
        let (name, in_combat) = world
            .get::<Player>(player)
            .map(|p| (p.character_name.clone(), p.in_combat))
            .unwrap_or_default();
        let war_flag = if in_combat {
            PAPERDOLL_FLAG_WAR_MODE
        } else {
            0
        };
        send_packet(
            world,
            session_id,
            UoPacket::OpenPaperdoll {
                serial: player_serial,
                text: name,
                flags: PAPERDOLL_FLAG_CAN_ALTER | war_flag,
            },
        );
        return;
    }

    let bound_bp_serial = world
        .get::<PlayerEquipment>(player)
        .map(|eq| eq.backpack_serial);
    if target_serial == backpack_serial(player_serial) || Some(target_serial) == bound_bp_serial {
        if let Some(d) = diag.as_mut() {
            d.alive_mapping_hit = true;
            d.branch = "item-container(backpack)";
        }
        let items = player_root_container(world, player)
            .and_then(|bp| world.get::<Container>(bp).map(|c| c.items.clone()))
            .or_else(|| world.get::<Inventory>(player).map(|inv| inv.items.clone()))
            .unwrap_or_default();
        send_container_view(world, session_id, target_serial, items);
        return;
    }

    let bound_bank_serial = world.get::<BankBox>(player).map(|bank| bank.serial);
    if target_serial == bank_box_serial(player_serial) || Some(target_serial) == bound_bank_serial {
        if let Some(d) = diag.as_mut() {
            d.alive_mapping_hit = true;
            d.branch = "item-container(bank)";
        }
        open_bank_box(world, player);
        return;
    }

    let Some(target_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(target_serial))
    else {
        if let Some((corpse_entity, corpse_serial)) =
            find_corpse_for_owner(world, None, target_serial)
        {
            debug!(
                "handle_use_item: 命中已移除死亡實體的屍體分支 target=0x{:08X} -> corpse=0x{:08X}",
                target_serial, corpse_serial
            );
            let branch = open_container_with_reach_check(
                world,
                session_id,
                player,
                corpse_entity,
                corpse_serial,
            );
            if let Some(d) = diag.as_mut() {
                d.corpse_fallback_hit = Some(corpse_serial);
                d.branch = branch;
            }
            return;
        }
        if let Some(d) = diag.as_mut() {
            d.branch = "drop(unmapped-no-corpse)";
        }
        debug!("⚠️ 雙擊目標 0x{:08X} 不存在", target_serial);
        return;
    };

    let target_dead = is_target_dead(world, target_entity);
    if let Some(d) = diag.as_mut() {
        d.alive_mapping_hit = true;
        d.is_target_dead = Some(target_dead);
    }

    if let Some(other_player) = world.get::<Player>(target_entity) {
        if target_dead {
            if let Some((corpse_entity, corpse_serial)) =
                find_corpse_for_owner(world, Some(target_entity), target_serial)
            {
                debug!(
                    "handle_use_item: 命中死亡玩家屍體分支 target=0x{:08X} -> corpse=0x{:08X}",
                    target_serial, corpse_serial
                );
                let branch = open_container_with_reach_check(
                    world,
                    session_id,
                    player,
                    corpse_entity,
                    corpse_serial,
                );
                if let Some(d) = diag.as_mut() {
                    d.corpse_fallback_hit = Some(corpse_serial);
                    d.branch = branch;
                }
            } else if let Some(d) = diag.as_mut() {
                d.branch = "drop(dead-player-no-corpse)";
            }
            return;
        }
        let in_view = match (
            world.get::<Transform>(player),
            world.get::<Transform>(target_entity),
        ) {
            (Some(pt), Some(ot)) => {
                let (px, py, pmap) = tile_of(pt);
                let (ox, oy, omap) = tile_of(ot);
                pmap == omap && is_within_aoi(px, py, ox, oy, DEFAULT_AOI_VIEW_RADIUS)
            }
            _ => false,
        };
        if in_view {
            let name = other_player.character_name.clone();
            let war_flag = if other_player.in_combat {
                PAPERDOLL_FLAG_WAR_MODE
            } else {
                0
            };
            send_packet(
                world,
                session_id,
                UoPacket::OpenPaperdoll {
                    serial: target_serial,
                    text: name,
                    flags: war_flag,
                },
            );
        }
        return;
    }

    if world.get::<Mobile>(target_entity).is_some() && target_dead {
        if let Some((corpse_entity, corpse_serial)) =
            find_corpse_for_owner(world, Some(target_entity), target_serial)
        {
            debug!(
                "handle_use_item: 命中死亡 Mobile 屍體分支 target=0x{:08X} -> corpse=0x{:08X}",
                target_serial, corpse_serial
            );
            let branch = open_container_with_reach_check(
                world,
                session_id,
                player,
                corpse_entity,
                corpse_serial,
            );
            if let Some(d) = diag.as_mut() {
                d.corpse_fallback_hit = Some(corpse_serial);
                d.branch = branch;
            }
            return;
        } else if world.get::<Container>(target_entity).is_some() {
            debug!(
                "handle_use_item: 命中死亡 Mobile 容器分支 target=0x{:08X}",
                target_serial
            );
            let branch = open_container_with_reach_check(
                world,
                session_id,
                player,
                target_entity,
                target_serial,
            );
            if let Some(d) = diag.as_mut() {
                d.branch = branch;
            }
            return;
        }
    }

    if let Some(mobile) = world.get::<Mobile>(target_entity) {
        let (in_view, in_interact_range, in_vendor_range) = match (
            world.get::<Transform>(player),
            world.get::<Transform>(target_entity),
        ) {
            (Some(pt), Some(nt)) => {
                let (px, py, pmap) = tile_of(pt);
                let (nx, ny, nmap) = tile_of(nt);
                (
                    pmap == nmap && is_within_aoi(px, py, nx, ny, DEFAULT_AOI_VIEW_RADIUS),
                    pmap == nmap && is_within_aoi(px, py, nx, ny, BANKER_RANGE),
                    pmap == nmap && is_within_aoi(px, py, nx, ny, VENDOR_RANGE),
                )
            }
            _ => {
                warn!(
                    "⚠️ 雙擊 NPC 0x{:08X} 失敗：玩家或 NPC 缺少 Transform",
                    target_serial
                );
                return;
            }
        };
        if !in_view {
            warn!(
                "⚠️ 忽略視野外雙擊 NPC 請求: player=0x{:08X}, npc=0x{:08X}",
                player_serial, target_serial
            );
            return;
        }

        let npc_name = mobile
            .name_mod
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                world
                    .get::<Tag>(target_entity)
                    .map(|t| t.0.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                warn!("⚠️ NPC 0x{:08X} 缺少名稱元件，回退預設名稱", target_serial);
                "NPC".to_string()
            });

        let is_eligible_vendor = world.get::<VendorInventoryComponent>(target_entity).is_some()
            && is_eligible_vendor_entity(world, target_entity);
        let is_banker = world.get::<Banker>(target_entity).is_some()
            || world
                .get::<crate::core::ecs::systems::npc::FunctionalNpc>(target_entity)
                .is_some_and(|npc| {
                    npc.role() == crate::core::ecs::systems::npc::FunctionalNpcRole::Banker
                });
        if is_banker && !is_eligible_vendor {
            if in_interact_range {
                open_bank_box(world, player);
            } else {
                send_sys_message(world, session_id, "你必須靠近銀行員才能開啟銀行箱。");
            }
            return;
        }

        if is_eligible_vendor {
            if let Some(d) = diag.as_mut() {
                d.branch = "mobile-vendor";
            }
            if !is_vendor_tradeable(world, target_entity) {
                send_sys_message(world, session_id, "附近沒有可交易的商人。");
                return;
            }
            if in_vendor_range {
                open_vendor_buy_window(world, session_id, player, target_entity, target_serial);
            } else {
                send_sys_message(world, session_id, "你必須靠近商人才能進行交易。");
            }
            return;
        }

        let is_quest_giver = world
            .get::<crate::core::ecs::systems::npc::QuestGiverComponent>(target_entity)
            .is_some()
            || world
                .get::<crate::core::ecs::systems::npc::FunctionalNpc>(target_entity)
                .is_some_and(|npc| {
                    npc.role() == crate::core::ecs::systems::npc::FunctionalNpcRole::QuestGiver
                });
        if is_quest_giver {
            let request = crate::core::ecs::systems::npc::NpcInteractionRequest::new(
                player,
                target_entity,
                crate::core::ecs::systems::npc::NpcInteractionTrigger::DoubleClick,
            );
            if let Ok(crate::core::ecs::systems::npc::NpcDispatchAction::OpenQuestGiver {
                player,
                quest_giver,
            }) = crate::core::ecs::systems::npc::dispatch_npc_interaction(
                world,
                &request,
                &crate::core::ecs::systems::npc::DefaultNpcRouter,
            ) {
                let _ = crate::core::ecs::systems::quest_gump::open_quest_giver_gump(
                    world,
                    session_id,
                    player,
                    quest_giver,
                );
            } else if in_interact_range {
                let _ = crate::core::ecs::systems::quest_gump::open_quest_giver_gump(
                    world,
                    session_id,
                    player,
                    target_entity,
                );
            } else {
                send_sys_message(world, session_id, "你必須靠近任務派發者才能檢視任務。");
            }
            return;
        }

        // 僅人形生物（Human/Elf/Gargoyle/GM）具備紙娃娃；非人形動物與怪物不得開啟人類紙娃娃（0x88）
        let target_body_id = world
            .get::<UoAppearance>(target_entity)
            .map(|a| a.body_type)
            .unwrap_or(400);
        if !is_humanoid_paperdoll_body(target_body_id) {
            debug!(
                "忽略對非人形生物（body={}）的紙娃娃開啟請求: player=0x{:08X}, target=0x{:08X}",
                target_body_id, player_serial, target_serial
            );
            return;
        }

        send_packet(
            world,
            session_id,
            UoPacket::OpenPaperdoll {
                serial: target_serial,
                text: npc_name,
                flags: 0,
            },
        );
        return;
    }

    let item_entity = target_entity;
    let Some(item_id) = world.get::<Item>(item_entity).map(|i| u32::from(i.item_id)) else {
        if let Some(d) = diag.as_mut() {
            d.branch = "drop(not-item)";
        }
        debug!("⚠️ 雙擊目標 0x{:08X} 不是物品", item_serial);
        return;
    };
    if !can_reach_item(world, player, item_entity) {
        if let Some(d) = diag.as_mut() {
            d.branch = "drop(item-out-of-range)";
        }
        send_packet(
            world,
            session_id,
            UoPacket::LiftReject {
                reason: reject::OUT_OF_RANGE,
            },
        );
        return;
    }

    // 銀行支票：僅允許兌現自身背包或銀行箱內的支票
    if item_id == u32::from(ITEM_ID_BANK_CHECK) {
        match redeem_bank_check(world, session_id, player, player_serial, item_entity) {
            Ok(worth) => send_sys_message(
                world,
                session_id,
                &format!("你兌現了支票，將 {worth} 金幣存入銀行箱。"),
            ),
            Err(BankCheckError::NotOwned) => send_sys_message(
                world,
                session_id,
                "你只能兌現自己背包或銀行箱內的支票。",
            ),
            Err(BankCheckError::BankBoxFull) => {
                send_sys_message(world, session_id, "銀行箱空間不足，無法兌現此支票。");
            }
            Err(BankCheckError::BankBoxUnavailable) => {
                send_sys_message(world, session_id, "銀行箱目前無法使用。");
            }
            Err(BankCheckError::InvalidAmount | BankCheckError::AmountTooLarge) => {
                send_sys_message(world, session_id, "支票面額無效，無法兌現。");
            }
            Err(BankCheckError::InsufficientGold | BankCheckError::NotACheck) => {}
        }
        return;
    }

    // 房屋地契（T-04-01）：啟動放置預覽（0x99 + 0x6C Location 游標），不進行一般道具行為
    if world.get::<HouseDeedComponent>(item_entity).is_some() {
        handle_house_deed_use(world, session_id, player_serial, player, item_entity);
        return;
    }

    // 船隻地契（T-04-05）：下發 0x6C Location 目標游標並呼叫 place_ship_from_deed
    if world.get::<ShipDeedComponent>(item_entity).is_some() {
        handle_ship_deed_use(world, session_id, player_serial, player, item_entity);
        return;
    }

    // 房屋門牌（T-04-03）：回傳房屋擁有者、目前角色層級與名單指令提示。
    if world
        .get::<crate::core::ecs::systems::housing_multi::HouseSignComponent>(item_entity)
        .is_some()
    {
        if let Some(house_id) = house_id_for_sign(world, item_entity) {
            send_house_sign_info(world, session_id, house_id, player_serial);
        }
        return;
    }

    // 寶圖（T-04-15）：雙擊進行解碼檢定或顯示已鎖定之藏寶座標
    if world.get::<TreasureMapComponent>(item_entity).is_some() {
        handle_treasure_map_use(world, session_id, player, item_entity);
        return;
    }

    // 船隻舷梯（T-04-08）：雙擊開關（含權限與上鎖檢核）或登船／離船
    if world.get::<ShipPlankComponent>(item_entity).is_some() {
        match use_ship_plank(world, player, item_entity) {
            Ok(_) => {}
            Err(
                ShipPlankError::Locked
                | ShipPlankError::OutOfRange
                | ShipPlankError::DifferentMap
                | ShipPlankError::PlankClosed
                | ShipPlankError::NoValidDeckTile
                | ShipPlankError::NoValidLandingTile,
            ) => {}
            Err(error) => debug!("⚠️ 舷梯 {:?} 操作失敗: {:?}", item_entity, error),
        }
        return;
    }

    if world.get::<DoorComponent>(item_entity).is_some() {
        match toggle_door(world, Some(player), item_entity, Instant::now()) {
            Ok(_) => {}
            Err(DoorToggleError::Locked) => {
                send_sys_message(world, session_id, DOOR_MSG_LOCKED);
            }
            Err(DoorToggleError::Occupied) => {
                send_sys_message(world, session_id, "Something is blocking the door.");
            }
            Err(error) => debug!("⚠️ 門扇 {:?} 切換失敗: {:?}", item_entity, error),
        }
        return;
    }

    if let Some(moongate) = world.get::<MoongateComponent>(item_entity) {
        let is_public = moongate.is_public;
        match use_moongate_double_click(world, player, item_entity) {
            Ok(_) => {}
            Err(MoongateError::Cooldown) => {
                send_sys_message(world, session_id, "The moongate is not ready yet.");
            }
            Err(MoongateError::NoTarget) => {
                send_sys_message(world, session_id, "This moongate is dormant.");
            }
            Err(MoongateError::OutOfRange) => {
                send_sys_message(world, session_id, "You are too far away from the moongate.");
            }
            Err(error) => {
                debug!(
                    "⚠️ 月門 {:?} 觸發失敗（public={}）: {:?}",
                    item_entity, is_public, error
                )
            }
        }
        return;
    }

    if let Some(sign) = world.get::<SignComponent>(item_entity) {
        let title = sign.title.clone();
        let body = sign.body.clone();
        send_packet(
            world,
            session_id,
            build_sign_gump(item_serial, &title, &body),
        );
        return;
    }

    // `T-04-04`：Secure 容器依房屋角色層級限制開啟／存取。
    if world
        .get::<crate::core::ecs::systems::housing_items::HouseSecureComponent>(item_entity)
        .is_some()
    {
        let config = world
            .get_resource::<crate::core::ecs::systems::housing_items::HouseItemLockConfig>()
            .cloned()
            .unwrap_or_default();
        match crate::core::ecs::systems::housing_items::evaluate_secure_open(
            world,
            item_entity,
            player_serial,
            &config,
        ) {
            crate::core::ecs::systems::housing_access::HouseDoorDecision::Allowed => {}
            crate::core::ecs::systems::housing_access::HouseDoorDecision::Denied(reason) => {
                let message = match reason {
                    crate::core::ecs::systems::housing_access::HouseAccessDenial::Banned => {
                        "You are banned from this house."
                    }
                    crate::core::ecs::systems::housing_access::HouseAccessDenial::NotPermitted => {
                        "You do not have permission to open this secure container."
                    }
                };
                send_sys_message(world, session_id, message);
                return;
            }
        }
    }

    // 法術書必須先於一般容器分支處理，確保只下發 `0x24 gump=0xFFFF` 與 `0xBF 0x1B`，
    // 不會因誤掛 `Container` 而先送出背包 gump。
    if let Some(book_type) = SpellbookType::from_item_id(item_id as u16) {
        if world.get::<SpellbookComponent>(item_entity).is_none() {
            world
                .entity_mut(item_entity)
                .insert(SpellbookComponent::new(book_type));
        }
        send_spellbook_open_packets(world, session_id, item_serial, item_entity, book_type);
        return;
    }

    if let Some(container) = world.get::<Container>(item_entity) {
        if container.is_locked {
            if let Some(d) = diag.as_mut() {
                d.branch = "drop(container-locked)";
            }
            send_sys_message(world, session_id, "It appears to be locked.");
            return;
        }
        let items = container.items.clone();
        let is_corpse = world.get::<Corpse>(item_entity).is_some();
        let gump_id = if is_corpse {
            CORPSE_GUMP_ID
        } else {
            BACKPACK_GUMP_ID
        };
        if let Some(d) = diag.as_mut() {
            d.branch = if is_corpse {
                "corpse-container"
            } else {
                "item-container"
            };
        }
        if is_corpse {
            debug!(
                "handle_use_item: 命中屍體物品容器分支 corpse=0x{:08X}, items={}",
                target_serial,
                items.len()
            );
        }
        send_container_view_with_gump(world, session_id, target_serial, gump_id, items);
        return;
    }

    // 乾淨繃帶（0x0E21）：雙擊觸發 0x6C 目標準星與治療讀條
    if item_id as u16 == ITEM_ID_BANDAGE {
        let _ = crate::core::ecs::systems::skill::healing::begin_bandage_use(
            world,
            player,
            item_entity,
        );
        return;
    }

    // [W-28] 雙擊回憶符石：讀取並提示儲存的傳送目標（Mark / Recall 共用）。
    if item_id as u16 == ITEM_ID_RECALL_RUNE {
        match recall_rune_target(world, item_entity) {
            Some((x, y, z, map_id)) => {
                let msg = format!(
                    "此符石已標記傳送目標：({}, {})，Z={}，地圖 {}",
                    x, y, z, map_id
                );
                send_sys_message(world, session_id, &msg);
            }
            None => {
                send_sys_message(world, session_id, "此符石尚未標記任何傳送目標。");
            }
        }
        return;
    }

    if is_lockpick_item_id(item_id as u16) {
        let _ = begin_lockpicking(world, player, item_entity);
        return;
    }

    if is_axe_item_id(item_id as u16) {
        let _ = begin_lumberjacking(world, player, item_entity);
        return;
    }

    if is_mining_tool_item_id(item_id as u16) {
        let _ = begin_mining(world, player, item_entity);
        return;
    }

    if is_blade_skinning_tool_item_id(item_id as u16) {
        let _ = begin_skinning(world, player, item_entity);
        return;
    }

    if is_shearing_tool_item_id(item_id as u16) {
        let _ = begin_shearing(world, player, item_entity);
        return;
    }

    if is_fishing_pole_item_id(item_id as u16) {
        let _ = begin_fishing(world, player, item_entity);
        return;
    }

    if is_ore_item_id(item_id as u16) {
        let _ = begin_smelting(world, player, item_entity);
        return;
    }

    if is_smith_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "smith_hammer")
    {
        let _ = begin_blacksmithy(world, player, item_entity);
        return;
    }

    if is_carpentry_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "saw" || tag.0 == "carpentry_tool")
    {
        let _ = begin_carpentry(world, player, item_entity);
        return;
    }

    if is_usable_sewing_kit(world, item_entity) {
        let _ = begin_tailoring(world, player);
        return;
    }

    if is_alchemy_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "mortar_pestle")
    {
        let _ = begin_alchemy(world, player, item_entity);
        return;
    }

    if world
        .get::<Tag>(item_entity)
        .is_some_and(|tag| tag.0 == "skillet")
    {
        match begin_cooking(world, player, item_entity) {
            Ok(_) => return,
            Err(err) => {
                tracing::error!(
                    "begin_cooking failed: player_serial=0x{:08X}, item_id=0x{:04X}, err={:?}",
                    player_serial,
                    item_id,
                    err
                );
                return;
            }
        }
    }

    if is_bowcraft_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "fletcher_tools")
    {
        match begin_bowcraft(world, player, item_entity) {
            Ok(_) => return,
            Err(err) => {
                tracing::error!(
                    "begin_bowcraft failed: player_serial=0x{:08X}, item_id=0x{:04X}, err={:?}",
                    player_serial,
                    item_id,
                    err
                );
                return;
            }
        }
    }

    if is_inscription_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "scribes_pen")
    {
        let _ = begin_inscription(world, player, item_entity);
        return;
    }

    if is_masonry_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "chisel")
    {
        let _ = begin_masonry(world, player, item_entity);
        return;
    }

    if is_glassblowing_tool_item_id(item_id as u16)
        || world
            .get::<Tag>(item_entity)
            .is_some_and(|tag| tag.0 == "glassblowing_tools")
    {
        let _ = begin_glassblowing(world, player, item_entity);
        return;
    }

    if let Some(mut events) = world.get_resource_mut::<Messages<ItemUsedEvent>>() {
        events.write(ItemUsedEvent {
            entity: player,
            item_entity,
            item_id,
            timestamp: Instant::now(),
        });
    }
}

/// 房屋地契放置失敗之玩家提示訊息（`T-04-01`）
fn house_placement_denied_message(error: &HousePlacementError) -> &'static str {
    match error {
        HousePlacementError::InvalidDeedEntity
        | HousePlacementError::NotAHouseDeed
        | HousePlacementError::DeedEmpty => "這份地契已無法使用。",
        HousePlacementError::UnauthorizedActor => "這份地契不屬於你。",
        HousePlacementError::NoTerrainData { .. } => "此地圖資料尚未載入，無法放置房屋。",
        HousePlacementError::OutOfBounds { .. } => "此處已超出地圖邊界。",
        HousePlacementError::NotInHousingRegion { .. } => "此處屬於禁建區，無法放置房屋。",
        HousePlacementError::NotFlatTerrain { .. } => "此處地形不平整，無法放置房屋。",
        HousePlacementError::BlockingLandTile { .. }
        | HousePlacementError::BlockingStatic { .. } => "此處地表無法放置房屋。",
        HousePlacementError::FootprintObstructed { .. } => "此處已有建築物或障礙物。",
        HousePlacementError::OverlapsExistingHouse { .. } => "此處已有其他房屋。",
        HousePlacementError::NoActivePreview => "你目前沒有進行中的房屋放置。",
    }
}

/// 處理房屋地契雙擊：啟動放置預覽（`T-04-01`）
///
/// - 依 [`begin_house_placement`] 驗證地契與玩家目前座標；地契層級錯誤或初始位置不合法時
///   僅提示玩家並保留地契，不進入放置流程。
/// - 成功後下發 `0x99` 房屋放置視圖與 `0x6C` Location 目標游標；游標回報座標時以
///   [`update_house_placement_preview`] 重新驗證（合法／不合法皆即時提示），取消則移除預覽。
/// - 實際生成房屋由 `T-04-02` 依 [`crate::core::ecs::systems::housing::confirm_house_placement`] 接續。
fn handle_house_deed_use(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    player: Entity,
    deed_entity: Entity,
) {
    let Some(deed_serial) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(deed_entity))
    else {
        debug!("⚠️ 房屋地契實體 {deed_entity:?} 未註冊網路序列號，忽略放置預覽");
        return;
    };

    match begin_house_placement(world, player, deed_entity) {
        Err(error) => {
            debug!(
                "🏠 房屋放置預覽被拒：player=0x{player_serial:08X} deed=0x{deed_serial:08X} error={error:?}"
            );
            send_sys_message(world, session_id, house_placement_denied_message(&error));
        }
        Ok(preview) => {
            // 初始位置即不合法時不進入放置流程，避免客戶端誤顯示可放置視圖
            if !preview.valid {
                if let Some(error) = &preview.last_error {
                    debug!("🏠 房屋放置初始位置不合法：player_entity={player:?} error={error:?}");
                    send_sys_message(world, session_id, house_placement_denied_message(error));
                }
                cancel_house_placement(world, player);
                return;
            }

            let multi_id = preview.multi_id;
            let fallback_map_id = preview.map_id;
            send_packet(
                world,
                session_id,
                UoPacket::HousePlacementView {
                    deed_serial,
                    multi_id,
                },
            );

            let callback: TargetCursorCallback = Box::new(move |world, resp| {
                match resp.selection {
                    TargetSelection::Cancelled => {
                        if cancel_house_placement(world, player) {
                            debug!("🏠 玩家取消房屋放置預覽：player_entity={player:?}");
                        }
                    }
                    TargetSelection::Entity { .. } => {
                        send_sys_message(world, session_id, "請選擇地面位置以放置房屋。");
                    }
                    TargetSelection::Location { x, y, .. } => {
                        let map_id = world
                            .get::<Transform>(player)
                            .map_or(fallback_map_id, |t| t.map_id);
                        match update_house_placement_preview(
                            world,
                            player,
                            map_id,
                            i32::from(x),
                            i32::from(y),
                        ) {
                            Err(error) => {
                                debug!(
                                    "🏠 房屋放置預覽更新失敗：player_entity={player:?} error={error:?}"
                                );
                            }
                            Ok(updated) => {
                                if updated.valid {
                                    send_sys_message(world, session_id, "此處可以放置房屋。");
                                } else if let Some(error) = &updated.last_error {
                                    send_sys_message(
                                        world,
                                        session_id,
                                        house_placement_denied_message(error),
                                    );
                                }
                            }
                        }
                    }
                }
            });

            if let Err(error) = send_target_cursor_in_world(
                world,
                session_id,
                player_serial,
                TargetCursorType::Location,
                TargetCursorFlag::Neutral,
                callback,
            ) {
                debug!("⚠️ 下發房屋放置游標失敗：session={session_id:?} {error:?}");
            }
        }
    }
}

fn ship_placement_denied_message(error: &ShipPlacementError) -> &'static str {
    match error {
        ShipPlacementError::InvalidDeedEntity
        | ShipPlacementError::NotAShipDeed
        | ShipPlacementError::DeedEmpty => "這份船契已無法使用。",
        ShipPlacementError::UnauthorizedActor => "這份船契不屬於你。",
        ShipPlacementError::NoTerrainData { .. } => "此地圖資料尚未載入，無法放置船隻。",
        ShipPlacementError::OutOfBounds { .. } => "此處已超出地圖邊界。",
        ShipPlacementError::LandOrNonWater { .. } => "船隻只能放置在深水域。",
        ShipPlacementError::ShallowOrBlocked { .. } => "此處水域過淺或有障礙物阻擋。",
        ShipPlacementError::OverlapsExistingShip { .. } => "此處已有其他船隻。",
        ShipPlacementError::DuplicateShipId { .. } | ShipPlacementError::SerialConflict { .. } => {
            "無法產生船隻識別碼，請稍後再試。"
        }
    }
}

/// 處理船隻地契雙擊（`T-04-05`）：下發 `0x6C` Location 目標游標並放置船隻。
fn handle_ship_deed_use(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    player: Entity,
    deed_entity: Entity,
) {
    let fallback_map_id = world.get::<Transform>(player).map_or(0, |t| t.map_id);
    let actor_account_id = world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_id))
        .and_then(|entry| entry.account.clone());

    send_sys_message(world, session_id, "請選擇要放置船隻的水域位置。");

    let callback: TargetCursorCallback = Box::new(move |world, resp| {
        if let TargetSelection::Location { x, y, .. } = resp.selection {
            let map_id = world
                .get::<Transform>(player)
                .map_or(fallback_map_id, |t| t.map_id);
            let req = ShipPlacementRequest {
                deed_entity,
                actor_serial: player_serial,
                actor_account_id: actor_account_id.clone(),
                map_id,
                target_x: i32::from(x),
                target_y: i32::from(y),
                facing: None,
                ship_name: None,
            };
            match place_ship_from_deed(world, req) {
                Ok(spawned) => {
                    if let Some(mut deed_item) = world.get_mut::<Item>(deed_entity) {
                        deed_item.amount = 0;
                    }
                    send_sys_message(
                        world,
                        session_id,
                        &format!("船隻已成功下水！（船隻編號 #{}）", spawned.ship_id),
                    );
                }
                Err(error) => {
                    send_sys_message(world, session_id, ship_placement_denied_message(&error));
                }
            }
        }
    });

    if let Err(error) = send_target_cursor_in_world(
        world,
        session_id,
        player_serial,
        TargetCursorType::Location,
        TargetCursorFlag::Neutral,
        callback,
    ) {
        debug!("⚠️ 下發船隻放置游標失敗：session={session_id:?} {error:?}");
    }
}

/// 法術書開啟：僅在玩家主動開啟（雙擊 `0x06` 或 `0x12/0x43` 開啟法術書）時
/// 下發一次 `0x24`（`gump_id = 0xFFFF`）＋ `0xBF 0x1B` 內容遮罩。
///
/// ClassicUO 收到 `0x24 gump_id=0xFFFF` 必定 `Dispose()` 並重建 `SpellbookGump`
/// （`CreateBook()` 內含 `SetActivePage(1)`），因此本函式只可被主動開啟流程呼叫，
/// 背景 Tick／狀態同步系統一律不得重送，否則翻頁會被強制重置回第 1 頁。
fn send_spellbook_open_packets(
    world: &mut World,
    session_id: SessionId,
    book_serial: u32,
    book_entity: Entity,
    book_type: SpellbookType,
) {
    // 遮罩為 0（舊存檔或缺元件補建）時 ClassicUO 只會算出 1 頁導致無法翻頁，開書前補成滿本。
    if let Some(mut comp) = world.get_mut::<SpellbookComponent>(book_entity)
        && comp.backfill_if_empty()
    {
        warn!("⚠️ 法術書 {book_serial:#x} 遮罩為 0，已補為滿本以確保可翻頁");
    }
    let Some(spellbook) = world.get::<SpellbookComponent>(book_entity) else {
        return;
    };
    let item_id = world
        .get::<Item>(book_entity)
        .map_or_else(|| book_type.item_id(), |item| item.item_id);
    let scroll_offset = spellbook.scroll_offset;
    let content = spellbook.encode_mask();
    send_packet(
        world,
        session_id,
        UoPacket::ContainerOpen {
            serial: book_serial,
            gump_id: 0xFFFF,
        },
    );
    send_packet(
        world,
        session_id,
        UoPacket::SpellbookContent {
            book_serial,
            item_id,
            scroll_offset,
            content,
        },
    );
}

/// 處理 `0x12 / 0x43` 開啟玩家法術書請求：搜尋裝備與背包中第一本魔法書並下發內容。
pub fn handle_open_player_spellbook(world: &mut World, session_id: SessionId, player_serial: u32) {
    let Some(player) = resolve_player(world, session_id, player_serial) else {
        return;
    };

    let mut candidates: Vec<Entity> = Vec::new();
    if let Some(eq) = world.get::<PlayerEquipment>(player) {
        candidates.extend(eq.layers.iter().map(|&(_, entity)| entity));
    }
    if let Some(bp) = player_root_container(world, player)
        && let Some(container) = world.get::<Container>(bp)
    {
        candidates.extend(container.items.iter().copied());
    }
    if let Some(inv) = world.get::<Inventory>(player) {
        candidates.extend(inv.items.iter().copied());
    }

    let found = candidates.into_iter().find_map(|entity| {
        let item_id = world.get::<Item>(entity)?.item_id;
        let book_type = SpellbookType::from_item_id(item_id)?;
        let serial = world
            .get_resource::<EntityMappingManager>()
            .and_then(|m| m.get_serial(entity))?;
        Some((entity, serial, book_type))
    });

    match found {
        Some((entity, serial, book_type)) => {
            if world.get::<SpellbookComponent>(entity).is_none() {
                world
                    .entity_mut(entity)
                    .insert(SpellbookComponent::new(book_type));
            }
            send_spellbook_open_packets(world, session_id, serial, entity, book_type);
        }
        None => {
            send_sys_message(world, session_id, "你沒有攜帶任何法術書。");
        }
    }
}

/// 處理雙擊寶圖（T-04-15）：未解碼時執行製圖學檢定與藏寶座標生成，已解碼時僅回報既有座標。
fn handle_treasure_map_use(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    map_entity: Entity,
) {
    match decode_treasure_map(world, player, map_entity) {
        Ok(TreasureDecodeOutcome::Decoded {
            facet,
            level,
            target,
            ..
        }) => {
            let msg = format!(
                "你成功解讀了 {} 級寶圖！藏寶位置位於 {} ({}, {}, {})。",
                level.as_u8(),
                facet.name(),
                target.x,
                target.y,
                target.z
            );
            send_sys_message(world, session_id, &msg);
        }
        Ok(TreasureDecodeOutcome::AlreadyDecoded {
            facet,
            level,
            target,
        }) => {
            let msg = format!(
                "這張 {} 級寶圖已解碼：藏寶位置位於 {} ({}, {}, {})。",
                level.as_u8(),
                facet.name(),
                target.x,
                target.y,
                target.z
            );
            send_sys_message(world, session_id, &msg);
        }
        Ok(TreasureDecodeOutcome::AlreadyDug {
            facet,
            level,
            target,
        }) => {
            let msg = match target {
                Some(coord) => format!(
                    "這張 {} 級寶圖（{} {}, {}）已被挖掘完畢。",
                    level.as_u8(),
                    facet.name(),
                    coord.x,
                    coord.y
                ),
                None => format!("這張 {} 級寶圖已被挖掘完畢。", level.as_u8()),
            };
            send_sys_message(world, session_id, &msg);
        }
        Ok(TreasureDecodeOutcome::InsufficientSkill {
            level,
            required_skill,
            ..
        }) => {
            let msg = format!(
                "你的製圖學技能不足以解讀這張 {} 級寶圖（需要 {:.1}）。",
                level.as_u8(),
                required_skill
            );
            send_sys_message(world, session_id, &msg);
        }
        Ok(TreasureDecodeOutcome::Failed { .. }) => {
            send_sys_message(world, session_id, "你嘗試解讀寶圖，但未能看清上面的標記。");
        }
        Err(TreasureMapError::NoValidTreasureLocation { facet }) => {
            let msg = format!("無法在地圖 {} 找到合法的藏寶陸地座標。", facet.name());
            send_sys_message(world, session_id, &msg);
        }
        Err(err) => {
            debug!("⚠️ 雙擊寶圖 {:?} 失敗: {:?}", map_entity, err);
        }
    }
}

/// [W-28] 回憶符石（RecallRune）目標儲存鍵值前綴。單一 `Tag` 欄位以
/// `recall_target:x:y:z:map` 形式儲存 Mark 法術寫入的目標座標與地圖，
/// 供 Recall 與符石雙擊檢視共用。
const RECALL_RUNE_TAG_PREFIX: &str = "recall_target:";

/// 將回憶符石的傳送目標座標與地圖寫入實體 Tag（供 Mark / Recall 共用）。
/// 若實體尚無 `Tag` 組件則自動插入。
fn set_recall_rune_target(
    world: &mut World,
    item_entity: Entity,
    x: i32,
    y: i32,
    z: i8,
    map_id: u8,
) -> bool {
    let tag = format!("{}{}:{}:{}:{}", RECALL_RUNE_TAG_PREFIX, x, y, z, map_id);
    if let Some(mut tag_comp) = world.get_mut::<Tag>(item_entity) {
        tag_comp.0 = tag;
    } else {
        world.entity_mut(item_entity).insert(Tag::new(&tag));
    }
    true
}

/// 讀取回憶符石儲存的傳送目標座標與地圖。
fn recall_rune_target(world: &World, item_entity: Entity) -> Option<(i32, i32, i8, u8)> {
    let tag = world.get::<Tag>(item_entity)?.0.as_str();
    let rest = tag.strip_prefix(RECALL_RUNE_TAG_PREFIX)?;
    let parts: Vec<&str> = rest.split(':').collect();
    if parts.len() != 4 {
        return None;
    }
    let x = parts[0].parse::<i32>().ok()?;
    let y = parts[1].parse::<i32>().ok()?;
    let z = parts[2].parse::<i8>().ok()?;
    let map_id = parts[3].parse::<u8>().ok()?;
    Some((x, y, z, map_id))
}

fn reject_lift(world: &mut World, session_id: SessionId, reason: u8) {
    debug!("⛔ 0x27 LiftReject: session={} reason={}", session_id, reason);
    send_packet(world, session_id, UoPacket::LiftReject { reason });
}

/// 實機 `0x08` 的 `container` 可能是「目標物品本身的 serial」：ClassicUO 在容器內或世界
/// 點選同款可堆疊物品時以 `dropcontainer = target.Serial` 送出（`ContainerGump` /
/// `GameSceneInputHandler`），而非父容器或 `0xFFFF_FFFF`。
///
/// 僅改寫「非容器」目標：
/// - 地面物品 → 改走地面放置，並以該格座標接手同格堆疊合併
/// - 銀行箱物品 → 銀行箱本體 serial
///
/// 背包鏈內的堆疊維持原值，交由 `resolve_owned_container` 以「目標堆疊優先」合併，
/// 以免多堆同款物品時併錯堆；真正的容器（背包、子容器）本身不得改寫。
fn normalize_drop_target(
    world: &World,
    player: Entity,
    player_serial: u32,
    container: u32,
    carried_item: Entity,
) -> Option<(u32, Option<(u16, u16, i8)>)> {
    if container == DROP_TO_GROUND {
        return None;
    }
    let target = world
        .get_resource::<EntityMappingManager>()?
        .get_entity(container)?;
    if target == carried_item || target == player {
        return None;
    }
    if world.get::<Container>(target).is_some() {
        return None;
    }
    let location = world.get::<ItemLocation>(target).copied()?;
    match location {
        ItemLocation::Ground => {
            let transform = world.get::<Transform>(target)?;
            let x = transform.position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            let y = transform.position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16;
            Some((DROP_TO_GROUND, Some((x, y, z_of(transform.position)))))
        }
        ItemLocation::BankBox { .. } => Some((
            world
                .get::<BankBox>(player)
                .map(|bank| bank.serial)
                .unwrap_or_else(|| bank_box_serial(player_serial)),
            None,
        )),
        _ => None,
    }
}

/// 處理拾取 (`0x07`)：驗證距離／所有權後，將物品（或拆出的堆疊）移到玩家游標
pub fn handle_lift_item(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    item_serial: u32,
    amount: u16,
) {
    let Some(player) = resolve_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的拾取請求: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    if world
        .get::<crate::core::ecs::systems::healer::GhostState>(player)
        .is_some()
    {
        reject_lift(world, session_id, reject::CANNOT_LIFT);
        return;
    }
    // 游標狀態自我修復：ClassicUO 在 `ItemHold.Enabled` 時不會再送 `0x07`
    // （`GameActions.PickUp` 直接返回），因此若伺服器仍持有游標物品、卻收到「另一個」
    // 物品的拾取請求，代表前次 `0x08` 的落地未被伺服器記錄（客戶端已視為放下）。
    // 此時強制把殘留物品歸位，避免整個角色永久卡在 `ALREADY_HOLDING`（所有物品都動不了）。
    if let Some(held) = world.get::<CarriedItem>(player).copied() {
        let hold_intact = world.get::<Item>(held.item).is_some()
            && matches!(
                world.get::<ItemLocation>(held.item),
                Some(ItemLocation::Carried { by }) if *by == player
            );
        let held_serial = serial_of(world, held.item);
        if hold_intact && held_serial == Some(item_serial) {
            debug!(
                "⛔ 0x07 被拒: player=0x{:08X} item=0x{:08X} 原因=ALREADY_HOLDING",
                player_serial, item_serial
            );
            reject_lift(world, session_id, reject::ALREADY_HOLDING);
            return;
        }
        warn!(
            "⚠️ 游標殘留自動歸位: player=0x{:08X} 殘留=0x{:08X} 新拾取=0x{:08X}",
            player_serial,
            held_serial.unwrap_or(0),
            item_serial
        );
        restore_carried(world, player, held, Some(session_id));
    }
    // 清除同角色名下已無 `CarriedItem` 對應的幽靈 `Carried` 殘留：即使前次
    // `0x08` 的收尾被中斷（併堆後來源銷毀、舊連線實體遺留），也不會讓本次
    // `0x07` 在 `5733` 被誤判為 `ALREADY_HOLDING` 而永久卡死。
    let still_held = world.get::<CarriedItem>(player).map(|held| held.item);
    clear_ghost_carried_locations(world, player, still_held);
    let Some(item_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_entity(item_serial))
    else {
        reject_lift(world, session_id, reject::CANNOT_LIFT);
        return;
    };
    let Some(item) = world.get::<Item>(item_entity).cloned() else {
        reject_lift(world, session_id, reject::CANNOT_LIFT);
        return;
    };
    // 前次拆分的一次性防自併標記僅涵蓋「剛拆出後第一次放下」；再次拾取代表新的
    // 操作意圖，清除後讓後續座標合併回歸一般規則。
    world.entity_mut(item_entity).remove::<SplitRemainderGuard>();
    if !item.movable {
        reject_lift(world, session_id, reject::CANNOT_LIFT);
        return;
    }
    // `T-04-04`：Lockdown 物品僅授權者可解除，其餘角色一律禁止拖走。
    if world
        .get::<crate::core::ecs::systems::housing_items::HouseLockdownComponent>(item_entity)
        .is_some()
    {
        match crate::core::ecs::systems::housing_items::evaluate_lockdown_lift(
            world,
            item_entity,
            player_serial,
        ) {
            crate::core::ecs::systems::housing_access::HouseDoorDecision::Allowed => {}
            crate::core::ecs::systems::housing_access::HouseDoorDecision::Denied(_) => {
                reject_lift(world, session_id, reject::CANNOT_LIFT);
                return;
            }
        }
    }

    let location = world
        .get::<ItemLocation>(item_entity)
        .copied()
        .unwrap_or(ItemLocation::Ground);
    let origin = match location {
        ItemLocation::Ground => {
            let Some(t) = world.get::<Transform>(item_entity) else {
                reject_lift(world, session_id, reject::CANNOT_LIFT);
                return;
            };
            let (position, map_id) = (t.position, t.map_id);
            if !within_reach(world, player, tile_of(t)) {
                reject_lift(world, session_id, reject::OUT_OF_RANGE);
                return;
            }
            LiftOrigin::Ground { position, map_id }
        }
        ItemLocation::Backpack { owner } if owner == player => LiftOrigin::Backpack {
            position: world.get::<ContainerPosition>(item_entity).copied(),
        },
        ItemLocation::BankBox { owner } if owner == player => LiftOrigin::BankBox {
            position: world.get::<ContainerPosition>(item_entity).copied(),
        },
        ItemLocation::TradeContainer {
            trade_id,
            owner,
            container,
        } if owner == player => {
            let valid_trade = world
                .get::<crate::core::secure_trade::ActiveTrade>(player)
                .is_some_and(|t| t.trade_id == trade_id && t.self_container == container)
                && world
                    .get_resource::<crate::core::secure_trade::SecureTradeRegistry>()
                    .is_some_and(|r| r.get(trade_id).is_some());
            if !valid_trade {
                reject_lift(world, session_id, reject::CANNOT_LIFT);
                return;
            }
            LiftOrigin::TradeContainer {
                trade_id,
                container,
                position: world.get::<ContainerPosition>(item_entity).copied(),
            }
        }
        ItemLocation::Corpse { corpse } => {
            let reachable = world
                .get::<Transform>(corpse)
                .is_some_and(|t| within_reach(world, player, tile_of(t)));
            if !reachable {
                reject_lift(world, session_id, reject::OUT_OF_RANGE);
                return;
            }
            LiftOrigin::Corpse {
                corpse,
                position: world.get::<ContainerPosition>(item_entity).copied(),
            }
        }
        ItemLocation::Backpack { .. }
        | ItemLocation::BankBox { .. }
        | ItemLocation::TradeContainer { .. } => {
            reject_lift(world, session_id, reject::BELONGS_TO_OTHER);
            return;
        }
        ItemLocation::Carried { by } => {
            let holder_intact = world
                .get::<CarriedItem>(by)
                .is_some_and(|held| held.item == item_entity);
            if holder_intact || by == player {
                reject_lift(world, session_id, reject::ALREADY_HOLDING);
                return;
            }
            // 持有者實體已離線／游標映射錯位：解除幽靈 `Carried` 標記並落回拾取者腳下，
            // 避免該物品因殘留標記而永久無法拾取（`ALREADY_HOLDING` 死結）。
            warn!(
                "⚠️ 幽靈 Carried 標記: item=0x{:08X} holder={:?} 拾取者=0x{:08X}",
                item_serial, by, player_serial
            );
            world.entity_mut(item_entity).remove::<ItemLocation>();
            if let Some((position, map_id)) = world
                .get::<Transform>(player)
                .map(|transform| (transform.position, transform.map_id))
            {
                world.entity_mut(item_entity).insert((
                    Transform::new(position, map_id, 0),
                    ItemLocation::Ground,
                    on_ground_component(position, map_id),
                ));
            }
            reject_lift(world, session_id, reject::CANNOT_LIFT);
            return;
        }
        ItemLocation::Equipped { owner, layer } => {
            if owner != player {
                reject_lift(world, session_id, reject::BELONGS_TO_OTHER);
                return;
            }
            if matches!(layer, layer::BACKPACK | layer::HAIR | layer::FACIAL_HAIR) {
                reject_lift(world, session_id, reject::CANNOT_LIFT);
                return;
            }
            LiftOrigin::Equipped { layer }
        }
    };

    // `0x07` 要求數量無效（可堆疊來源卻要求 0 個）：以 `0x27` 回彈解除游標鎖定
    if item.stackable && amount == 0 {
        reject_lift(world, session_id, reject::CANNOT_LIFT);
        return;
    }
    let split = !matches!(origin, LiftOrigin::Equipped { .. })
        && item.stackable
        && amount > 0
        && amount < item.amount;
    let lifted = if split {
        // 依單位重換算兩堆權重（`weight` 為整堆總重；金幣依 0.02/枚無條件進位）
        let old_amount = item.amount;
        let old_weight = item.weight;
        let remaining_amount = old_amount.saturating_sub(amount);
        let (piece_weight, remaining_weight) = if is_gold_item_id(item.item_id) {
            (
                gold_stack_weight(amount),
                gold_stack_weight(remaining_amount),
            )
        } else {
            let piece = u16::try_from(stack_unit_weight(&item) * u32::from(amount))
                .unwrap_or(item.weight);
            (piece, old_weight.saturating_sub(piece))
        };

        // 對齊 ServUO `Mobile.Lift` + `LiftItemDupe`：游標沿用來源實體與 serial，
        // 僅把數量改為拆分數；另建「剩餘堆疊」新實體留回原容器。ClassicUO 的
        // `0x08` 會回送游標上同一個來源 serial，若伺服器改持新 serial 會造成
        // 放下時 Serial 不符而回彈、`CarriedItem` 永久卡住。
        let mut remainder = item.clone();
        remainder.amount = remaining_amount;
        remainder.weight = remaining_weight;
        let remainder_entity = world.spawn(remainder.clone()).id();
        let registered_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut mapping| mapping.register_item(remainder_entity));
        let Some(remainder_serial) = registered_serial else {
            world.despawn(remainder_entity);
            reject_lift(world, session_id, reject::OTHER);
            return;
        };
        {
            let Some(mut original) = world.get_mut::<Item>(item_entity) else {
                unregister_and_despawn_item(world, remainder_entity);
                reject_lift(world, session_id, reject::OTHER);
                return;
            };
            original.amount = amount;
            original.weight = piece_weight;
        }
        // 剩餘堆疊掛回原來源前，先記錄來源的直接父容器與 Inventory 歸屬
        let backpack_parent = match origin {
            LiftOrigin::Backpack { .. } => {
                player_tree_parent_container(world, player, item_entity)
            }
            _ => None,
        };
        let source_in_inventory = world
            .get::<Inventory>(player)
            .is_some_and(|inv| inv.items.contains(&item_entity));
        // 來源無記錄座標（舊存檔／外部直寫）時，以「拆離前於直接父容器中的列舉格位」
        // 作為剩餘堆疊的回退座標，避免 0x25 刷新把剩餘堆疊打回 (0,0) 左上角。
        let source_fallback_coords = world
            .get::<ContainerPosition>(item_entity)
            .map(|pos| (pos.x, pos.y))
            .or_else(|| {
                let parent = match origin {
                    LiftOrigin::Backpack { .. } => backpack_parent,
                    LiftOrigin::BankBox { .. } => {
                        world.get::<BankBox>(player).map(|bank| bank.container)
                    }
                    _ => None,
                }?;
                let idx = world
                    .get::<Container>(parent)?
                    .items
                    .iter()
                    .position(|&entity| entity == item_entity)?;
                Some(default_container_coords(idx))
            });
        // 游標上的來源實體需自原容器/Inventory 拆離（換上剩餘堆疊後淨負重不變）
        detach_lifted_source(world, player, item_entity, item_serial, origin, old_weight);
        attach_split_remainder(
            world,
            session_id,
            player,
            item_entity,
            remainder_entity,
            remainder_serial,
            &remainder,
            origin,
            remaining_weight,
            backpack_parent,
            source_in_inventory,
            source_fallback_coords,
        );
        // 剩餘堆疊保留來源座標，與剛拆出的游標來源高度重疊；以一次性標記避免
        // 客戶端僅回報原格座標（未指定 serial）時被就近吸回。
        world
            .entity_mut(item_entity)
            .insert(SplitRemainderGuard {
                remainder: remainder_entity,
            });
        // 同步玩家負重（0x11）與快照，並將來源與剩餘堆疊皆寫入持久化管線
        sync_player_items_snapshot(world, player);
        crate::core::network_bridge::send_player_status_bar_refresh(
            world,
            session_id,
            player,
            player_serial,
        );
        crate::core::network_bridge::persist_player_and_entities_atomic(
            world,
            player,
            &[item_entity, remainder_entity],
        );
        item_entity
    } else {
        match origin {
            LiftOrigin::Ground { position, map_id } => {
                world
                    .entity_mut(item_entity)
                    .remove::<(Transform, OnGround)>();
                let packet = UoPacket::DeleteObject {
                    serial: item_serial,
                };
                broadcast_in_aoi(
                    world,
                    map_id,
                    position.x.round() as i32,
                    position.y.round() as i32,
                    &packet,
                    Some(session_id),
                );
            }
            LiftOrigin::Backpack { .. } => {
                if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                    inv.remove_item(item_entity, item.weight);
                }
                detach_from_owned_containers(world, player, item_entity, item.weight);
                if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
                    && world
                        .get::<Player>(player)
                        .is_some_and(|p| p.current_weight != inv_weight)
                    && let Some(mut p) = world.get_mut::<Player>(player)
                {
                    p.current_weight = inv_weight;
                }
            }
            LiftOrigin::BankBox { .. } => {
                detach_from_bank_box(world, player, item_entity, item.weight);
            }
            LiftOrigin::TradeContainer {
                trade_id,
                container,
                ..
            } => {
                if let Some(mut cont) = world.get_mut::<Container>(container) {
                    cont.remove_item(item_entity, item.weight);
                }
                crate::core::secure_trade::sync_trade_container_item_remove(
                    world,
                    trade_id,
                    player,
                    item_serial,
                );
            }
            LiftOrigin::Corpse { corpse, .. } => {
                if let Some(mut cont) = world.get_mut::<Container>(corpse) {
                    cont.remove_item(item_entity, item.weight);
                }
            }
            LiftOrigin::Equipped { layer } => {
                if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
                    eq.layers
                        .retain(|&(l, e)| !(l == layer && e == item_entity));
                }
                sync_equipment_from_player_equipment(world, player);
                if layer == layer::ONE_HANDED || layer == layer::TWO_HANDED {
                    crate::core::network_bridge::notify_weapon_changed_in_world(world, player);
                }
                // 卸下任意裝備（武器或防具）後即時刷新 0x11 狀態面板攻擊／抗性數值
                crate::core::network_bridge::send_player_status_bar_refresh(
                    world,
                    session_id,
                    player,
                    player_serial,
                );
                let packet = UoPacket::DeleteObject {
                    serial: item_serial,
                };
                if let Some((px, py, map_id)) = world.get::<Transform>(player).map(tile_of) {
                    broadcast_in_aoi(world, map_id, px, py, &packet, None);
                } else {
                    send_packet(world, session_id, packet);
                }
            }
        }
        item_entity
    };

    world
        .entity_mut(lifted)
        .insert(ItemLocation::Carried { by: player });
    world.entity_mut(player).insert(CarriedItem {
        item: lifted,
        origin,
    });
    crate::core::sound::send_player_action_sound(
        world,
        session_id,
        player,
        crate::core::sound::SOUND_ITEM_LIFT,
        false,
    );
    debug!(
        "🤲 玩家 0x{:08X} 拾起物品 0x{:08X} (split={}, amount={}, weight={}, origin={:?})",
        player_serial,
        item_serial,
        split,
        world.get::<Item>(lifted).map(|i| i.amount).unwrap_or(0),
        world.get::<Item>(lifted).map(|i| i.weight).unwrap_or(0),
        world.get::<CarriedItem>(player).map(|c| c.origin)
    );
}

/// 將游標上的物品放回來源；若來源已無法容納則落在玩家腳下
fn restore_carried(
    world: &mut World,
    player: Entity,
    carried: CarriedItem,
    session_id: Option<SessionId>,
) {
    world.entity_mut(player).remove::<CarriedItem>();
    let serial = serial_of(world, carried.item);
    let Some(item) = world.get::<Item>(carried.item).cloned() else {
        // 物品實體已銷毀或只剩殘骸：連同 `ItemLocation::Carried` 與序列號映射一併清除，
        // 否則該殘留會讓後續 `0x07`（`5733`）被 `ALREADY_HOLDING` 永久擋下且無法自癒。
        if world.entities().contains(carried.item) {
            world.entity_mut(carried.item).remove::<ItemLocation>();
        }
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(carried.item);
        }
        warn!(
            "⚠️ 游標物品實體已失效，清除殘留 Carried 標記: entity={:?} serial={:?}",
            carried.item, serial
        );
        return;
    };

    if let LiftOrigin::Equipped { layer } = carried.origin {
        let layer_free = world
            .get::<PlayerEquipment>(player)
            .is_some_and(|eq| !eq.layers.iter().any(|&(l, _)| l == layer));
        if layer_free {
            if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
                eq.layers.push((layer, carried.item));
            }
            sync_equipment_from_player_equipment(world, player);
            world
                .entity_mut(carried.item)
                .remove::<ContainerPosition>()
                .insert(ItemLocation::Equipped {
                    owner: player,
                    layer,
                });
            if let (Some(serial), Some(player_serial)) = (
                serial,
                world.get::<SessionLink>(player).map(|l| l.player_serial),
            ) {
                let packet = UoPacket::EquipUpdate {
                    item_serial: serial,
                    item_id: item.item_id,
                    layer,
                    parent_serial: player_serial,
                    hue: item.color,
                };
                if let Some((px, py, map_id)) = world.get::<Transform>(player).map(tile_of) {
                    broadcast_in_aoi(world, map_id, px, py, &packet, None);
                } else if let Some(sid) = session_id {
                    send_packet(world, sid, packet);
                }
            }
            sync_player_items_snapshot(world, player);
            if layer == layer::ONE_HANDED || layer == layer::TWO_HANDED {
                crate::core::network_bridge::notify_weapon_changed_in_world(world, player);
            }
            return;
        }
    }

    if let LiftOrigin::Backpack { position } = carried.origin {
        let added_index = world.get_mut::<Inventory>(player).and_then(|mut inv| {
            if inv.add_item(carried.item, item.weight) {
                Some(inv.items.len().saturating_sub(1))
            } else {
                None
            }
        });
        if let Some(index) = added_index {
            sync_backpack_container(world, player, carried.item, true);
            let coords = position
                .map(|p| (p.x, p.y))
                .unwrap_or_else(|| default_container_coords(index));
            world.entity_mut(carried.item).insert((
                ItemLocation::Backpack { owner: player },
                ContainerPosition {
                    x: coords.0,
                    y: coords.1,
                },
            ));
            if let (Some(sid), Some(serial), Some(player_serial)) = (
                session_id,
                serial,
                world.get::<SessionLink>(player).map(|l| l.player_serial),
            ) {
                let bp_serial = player_backpack_serial(world, player, player_serial);
                let info = container_info(serial, &item, coords, bp_serial);
                send_packet(world, sid, UoPacket::AddToContainer(info));
            }
            sync_player_items_snapshot(world, player);
            return;
        }
    }

    if let LiftOrigin::BankBox { position } = carried.origin
        && let Some(bank) = world.get::<BankBox>(player).copied()
    {
        let added_index = world
            .get_mut::<Container>(bank.container)
            .and_then(|mut c| {
                if c.add_item(carried.item, item.weight) {
                    Some(c.items.len().saturating_sub(1))
                } else {
                    None
                }
            });
        if let Some(index) = added_index {
            let coords = position
                .map(|p| (p.x, p.y))
                .unwrap_or_else(|| default_container_coords(index));
            world.entity_mut(carried.item).insert((
                ItemLocation::BankBox { owner: player },
                ContainerPosition {
                    x: coords.0,
                    y: coords.1,
                },
            ));
            if let (Some(sid), Some(serial)) = (session_id, serial) {
                let info = container_info(serial, &item, coords, bank.serial);
                send_packet(world, sid, UoPacket::AddToContainer(info));
            }
            sync_player_items_snapshot(world, player);
            return;
        }
    }

    if let LiftOrigin::TradeContainer {
        trade_id,
        container,
        position,
    } = carried.origin
        && world
            .get_resource::<crate::core::secure_trade::SecureTradeRegistry>()
            .is_some_and(|reg| reg.get(trade_id).is_some())
        && world
            .get::<crate::core::secure_trade::ActiveTrade>(player)
            .is_some_and(|t| t.trade_id == trade_id && t.self_container == container)
    {
        let added_index = world.get_mut::<Container>(container).and_then(|mut c| {
            if c.add_item(carried.item, item.weight) {
                Some(c.items.len().saturating_sub(1))
            } else {
                None
            }
        });
        if let Some(index) = added_index {
            let coords = position
                .map(|p| (p.x, p.y))
                .unwrap_or_else(|| default_container_coords(index));
            world.entity_mut(carried.item).insert((
                ItemLocation::TradeContainer {
                    trade_id,
                    owner: player,
                    container,
                },
                ContainerPosition {
                    x: coords.0,
                    y: coords.1,
                },
            ));
            if let Some(serial) = serial {
                let container_serial = serial_of(world, container).unwrap_or(0);
                crate::core::secure_trade::sync_trade_container_item_add(
                    world,
                    trade_id,
                    player,
                    container_serial,
                    serial,
                    &item,
                    coords,
                );
            }
            sync_player_items_snapshot(world, player);
            return;
        }
    }

    let (position, map_id) = match carried.origin {
        LiftOrigin::Ground { position, map_id } => (position, map_id),
        LiftOrigin::Backpack { .. }
        | LiftOrigin::BankBox { .. }
        | LiftOrigin::TradeContainer { .. }
        | LiftOrigin::Corpse { .. }
        | LiftOrigin::Equipped { .. } => match world.get::<Transform>(player) {
            Some(t) => (t.position, t.map_id),
            None => {
                world.despawn(carried.item);
                sync_player_items_snapshot(world, player);
                return;
            }
        },
    };
    world
        .entity_mut(carried.item)
        .remove::<ContainerPosition>()
        .insert((
            Transform::new(position, map_id, 0),
            ItemLocation::Ground,
            on_ground_component(position, map_id),
        ));
    if let Some(serial) = serial {
        let (x, y) = (position.x.round() as i32, position.y.round() as i32);
        let packet = world_item_packet(serial, &item, x, y, z_of(position));
        broadcast_in_aoi(world, map_id, x, y, &packet, None);
    }
    sync_player_items_snapshot(world, player);
}

/// 清除玩家名下殘留的 `ItemLocation::Carried` 幽靈標記。
///
/// 凡標記為「本角色持有」、但玩家的 [`CarriedItem`] 已不指向該實體者，皆視為前次
/// `0x08`（併堆／回彈）未收尾留下的殘留：解除 `Carried` 並落回角色腳下（無座標者
/// 直接解除定位與序列號映射），避免後續拾取被 `5733` 誤判為 `ALREADY_HOLDING`。
fn clear_ghost_carried_locations(world: &mut World, player: Entity, keep: Option<Entity>) {
    let ghosts: Vec<Entity> = {
        let mut query = world.query::<(Entity, &ItemLocation)>();
        query
            .iter(world)
            .filter_map(|(entity, location)| match *location {
                ItemLocation::Carried { by } if by == player => Some(entity),
                _ => None,
            })
            .filter(|entity| Some(*entity) != keep)
            .collect()
    };
    for entity in ghosts {
        if !world.entities().contains(entity) {
            continue;
        }
        // 目前仍由本人游標持有的物品不得清除
        if world
            .get::<CarriedItem>(player)
            .is_some_and(|held| held.item == entity)
        {
            continue;
        }
        let serial = serial_of(world, entity);
        let tile = world
            .get::<Transform>(player)
            .map(|transform| (transform.position, transform.map_id));
        match tile {
            Some((position, map_id)) => {
                world.entity_mut(entity).remove::<ContainerPosition>().insert((
                    Transform::new(position, map_id, 0),
                    ItemLocation::Ground,
                    on_ground_component(position, map_id),
                ));
            }
            None => {
                world.entity_mut(entity).remove::<ItemLocation>();
                if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                    mapping.unregister_entity(entity);
                }
            }
        }
        warn!(
            "⚠️ 清除幽靈游標殘留: player={:?} item={:?} serial={:?}",
            player, entity, serial
        );
    }
}

/// 玩家離線時，將游標上的物品放回地面／背包，避免實體洩漏
pub fn release_carried_item(world: &mut World, player: Entity) {
    if let Some(carried) = world.get::<CarriedItem>(player).copied() {
        restore_carried(world, player, carried, None);
    }
}

/// 掃出仍標記為 `Carried`、但持有者已失效或屬於指定角色的殘留物品。
///
/// `player` 為該角色目前綁定的實體（可能已不存在）；同序列號的舊連線實體亦視為
/// 同一角色，避免重登後新舊實體交錯留下幽靈抓取狀態。
fn stale_carried_items(
    world: &mut World,
    player_serial: u32,
    player: Option<Entity>,
) -> Vec<Entity> {
    let carried: Vec<(Entity, Entity)> = {
        let mut query = world.query::<(Entity, &ItemLocation)>();
        query
            .iter(world)
            .filter_map(|(entity, location)| match *location {
                ItemLocation::Carried { by } => Some((entity, by)),
                _ => None,
            })
            .collect()
    };

    carried
        .into_iter()
        .filter(|(_, by)| {
            Some(*by) == player
                || world
                    .get::<NetworkSerial>(*by)
                    .is_some_and(|serial| serial.serial == player_serial)
                || !world.entities().contains(*by)
        })
        .map(|(entity, _)| entity)
        .collect()
}

/// 登入／重連時重置殘留的 `Holding`（游標抓取）狀態。
///
/// 除玩家實體自身殘留的 [`CarriedItem`] 外，也回收仍標記為 [`ItemLocation::Carried`]、
/// 指向同角色舊實體或已失效持有者的幽靈物品：先嘗試歸還背包，背包無法容納或容器
/// 失效時安全落至角色腳下，並刷新 [`PersistedPlayerItems`] 避免跨連線殘留。
pub fn reset_holding_state_on_login(world: &mut World, player: Entity, player_serial: u32) {
    release_carried_item(world, player);

    for item in stale_carried_items(world, player_serial, Some(player)) {
        // 序列號已被重登還原的新實體佔用時，此為重複幽靈，直接清除避免物品重複。
        let duplicated = item_serial_for_persistence(world, item).is_some_and(|serial| {
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|mapping| mapping.get_entity(serial))
                .is_some_and(|mapped| mapped != item)
        });
        if duplicated {
            unregister_and_despawn_item(world, item);
            continue;
        }

        let position = world.get::<ContainerPosition>(item).copied();
        restore_carried(
            world,
            player,
            CarriedItem {
                item,
                origin: LiftOrigin::Backpack { position },
            },
            None,
        );
    }

    if world.get::<Inventory>(player).is_some() {
        sync_player_items_snapshot(world, player);
    }
}

/// 斷線或舊連線被替換時清理該角色殘留的抓取狀態。
///
/// 有存活玩家實體時先歸位（並寫回持久化快照）；實體已消失時僅清除幽靈
/// [`ItemLocation::Carried`] 標記，避免新連線的 `0x07` 被 `ALREADY_HOLDING` 擋下。
pub fn cleanup_holding_state_on_disconnect(
    world: &mut World,
    player_serial: u32,
    player: Option<Entity>,
) {
    match player.filter(|entity| world.entities().contains(*entity)) {
        Some(entity) => reset_holding_state_on_login(world, entity, player_serial),
        None => {
            for item in stale_carried_items(world, player_serial, None) {
                unregister_and_despawn_item(world, item);
            }
        }
    }
}

fn bounce_carried(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    carried: CarriedItem,
    reason: u8,
) {
    restore_carried(world, player, carried, Some(session_id));
    reject_lift(world, session_id, reason);
}

fn layer_is_free(world: &World, player: Entity, equip_layer: u8) -> bool {
    world
        .get::<PlayerEquipment>(player)
        .is_some_and(|eq| !eq.layers.iter().any(|&(l, _)| l == equip_layer))
}

fn emit_ground_pickup_events(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
    item: &Item,
    position: Vec3,
) {
    let now = Instant::now();
    let location = (
        position.x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
        position.y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
        position.z.round().clamp(0.0, 255.0) as u8,
    );
    if let Some(mut events) = world.get_resource_mut::<Messages<ItemPickedUpEvent>>() {
        events.write(ItemPickedUpEvent {
            entity: player,
            item_entity,
            timestamp: now,
        });
    }
    if let Some(mut events) = world.get_resource_mut::<Messages<DetailedItemPickedUpEvent>>() {
        events.write(DetailedItemPickedUpEvent {
            entity: player,
            item_id: u32::from(item.item_id),
            quantity: u32::from(item.amount),
            item_entity,
            location,
            timestamp: now,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn equip_carried_item(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    item_serial: u32,
    carried: CarriedItem,
    item: &Item,
    equip_layer: u8,
) {
    if !layer_is_free(world, player, equip_layer) {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }

    world.entity_mut(player).remove::<CarriedItem>();
    if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
        eq.layers.push((equip_layer, carried.item));
    }
    sync_equipment_from_player_equipment(world, player);
    world
        .entity_mut(carried.item)
        .remove::<Transform>()
        .remove::<ContainerPosition>()
        .insert(ItemLocation::Equipped {
            owner: player,
            layer: equip_layer,
        });

    let packet = UoPacket::EquipUpdate {
        item_serial,
        item_id: item.item_id,
        layer: equip_layer,
        parent_serial: player_serial,
        hue: item.color,
    };
    if let Some((px, py, map_id)) = world.get::<Transform>(player).map(tile_of) {
        broadcast_in_aoi(world, map_id, px, py, &packet, None);
    } else {
        send_packet(world, session_id, packet);
    }
    crate::core::sound::send_player_action_sound(
        world,
        session_id,
        player,
        crate::core::sound::SOUND_ITEM_EQUIP,
        false,
    );

    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    if equip_layer == layer::ONE_HANDED || equip_layer == layer::TWO_HANDED {
        crate::core::network_bridge::notify_weapon_changed_in_world(world, player);
    }
    // 穿戴任意裝備（武器或防具）後即時刷新 0x11 狀態面板攻擊／抗性數值
    crate::core::network_bridge::send_player_status_bar_refresh(
        world,
        session_id,
        player,
        player_serial,
    );

    if let LiftOrigin::Ground { position, .. } = carried.origin {
        emit_ground_pickup_events(world, player, carried.item, item, position);
    }
}

fn equip_layer_matches(item_id: u16, expected: u8, actual: u8) -> bool {
    if expected == actual {
        return true;
    }
    let is_weapon_layer = matches!(expected, layer::ONE_HANDED | layer::TWO_HANDED)
        && !matches!(item_id, ITEM_ID_SPELLBOOK | 0x1B72..=0x1B7B | 0x1BC3..=0x1BC5);
    is_weapon_layer && matches!(actual, layer::ONE_HANDED | layer::TWO_HANDED)
}

/// 處理穿戴請求 (`0x13`)：驗證玩家、游標物品與目標層位後裝備並廣播 `0x2E`
pub fn handle_equip_item(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    item_serial: u32,
    equip_layer: u8,
    target_serial: u32,
) {
    let Some(player) = resolve_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的穿戴請求: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    let Some(carried) = world.get::<CarriedItem>(player).copied() else {
        reject_lift(world, session_id, reject::OTHER);
        return;
    };
    let Some(item) = world.get::<Item>(carried.item).cloned() else {
        world.entity_mut(player).remove::<CarriedItem>();
        reject_lift(world, session_id, reject::OTHER);
        return;
    };
    // `0x13` 同樣以伺服器端游標物品為準，避免舊 serial 造成裝備流程卡住。
    let item_serial = serial_of(world, carried.item).unwrap_or(item_serial);

    if target_serial != player_serial
        || !item.movable
        || !is_equippable_layer(equip_layer)
        || is_non_wearable_item_id(item.item_id)
        || infer_equip_layer(item.item_id)
            .is_some_and(|expected| !equip_layer_matches(item.item_id, expected, equip_layer))
    {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }

    equip_carried_item(
        world,
        session_id,
        player,
        player_serial,
        item_serial,
        carried,
        &item,
        equip_layer,
    );
}

/// 處理放下 (`0x08`)：支援地面、自己背包與角色本體／紙娃娃（自動轉入背包），其餘目標一律回彈
#[allow(clippy::too_many_arguments)]
pub fn handle_drop_item(
    world: &mut World,
    session_id: SessionId,
    player_serial: u32,
    item_serial: u32,
    x: u16,
    y: u16,
    z: i8,
    container: u32,
) {
    let Some(player) = resolve_player(world, session_id, player_serial) else {
        warn!(
            "⚠️ 忽略未就緒或序列號不符的放下請求: {} serial=0x{:08X}",
            session_id, player_serial
        );
        return;
    };
    let Some(carried) = world.get::<CarriedItem>(player).copied() else {
        warn!(
            "⚠️ 0x08 無游標物品: player=0x{:08X} item=0x{:08X} container=0x{:08X}",
            player_serial, item_serial, container
        );
        reject_lift(world, session_id, reject::OTHER);
        return;
    };
    let Some(item) = world.get::<Item>(carried.item).cloned() else {
        world.entity_mut(player).remove::<CarriedItem>();
        reject_lift(world, session_id, reject::OTHER);
        return;
    };
    // 對齊 ServUO：`0x08` 的 serial 不作為放下依據，實際落下物一律取伺服器端
    // `CarriedItem`。客戶端拆分後可能仍持有來源 serial；若在此因 serial 不符而
    // 提早返回，會留下 `CarriedItem` 造成之後所有拾取都被 ALREADY_HOLDING 拒絕。
    let server_serial = serial_of(world, carried.item);
    if server_serial != Some(item_serial) {
        warn!(
            "⚠️ 放下封包 serial 0x{:08X} 與游標物品 {:?} 不符，仍以伺服器端為準: player=0x{:08X}",
            item_serial, server_serial, player_serial
        );
    }
    let item_serial = server_serial.unwrap_or(item_serial);
    debug!(
        "📤 0x08 放下: player=0x{:08X} item=0x{:08X} amount={} container=0x{:08X} pos=({},{},{})",
        player_serial, item_serial, item.amount, container, x, y, z
    );

    // 目標若為「物品本身」（同款堆疊互丟）改寫為實際落點；地面目標一併接管該格座標
    let mut x = x;
    let mut y = y;
    let mut z = z;
    let mut container = container;
    if let Some((normalized, coords)) =
        normalize_drop_target(world, player, player_serial, container, carried.item)
    {
        debug!(
            "🎯 0x08 落點改寫: item=0x{:08X} container=0x{:08X} → 0x{:08X} 座標={:?}",
            item_serial, container, normalized, coords
        );
        container = normalized;
        if let Some((nx, ny, nz)) = coords {
            x = nx;
            y = ny;
            z = nz;
        }
    }

    if container == DROP_TO_GROUND {
        if item.quest_item {
            warn!(
                "⚠️ 任務物品禁止丟棄至地面: player=0x{:08X} item=0x{:08X}",
                player_serial, item_serial
            );
            bounce_carried(world, session_id, player, carried, reject::CANNOT_LIFT);
            return;
        }
        let map_id = world
            .get::<Transform>(player)
            .map(|t| t.map_id)
            .unwrap_or(0);
        if !within_reach(world, player, (i32::from(x), i32::from(y), map_id)) {
            bounce_carried(world, session_id, player, carried, reject::OUT_OF_RANGE);
            return;
        }
        // 地面同座標自動堆疊：併入同格相同 ItemID/Hue 的既有堆疊（完全併入逕自返回）
        let item = if item.stackable {
            match try_merge_carried_onto_ground(
                world,
                session_id,
                player,
                player_serial,
                carried,
                &item,
                item_serial,
                map_id,
                x,
                y,
                z,
            ) {
                StackMergeOutcome::FullyMerged => return,
                StackMergeOutcome::PartiallyMerged => {
                    match world.get::<Item>(carried.item).cloned() {
                        Some(updated) => updated,
                        None => return,
                    }
                }
                StackMergeOutcome::NotApplicable => item,
            }
        } else {
            item
        };
        world.entity_mut(player).remove::<CarriedItem>();
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.remove_item(carried.item, item.weight);
        }
        sync_backpack_container(world, player, carried.item, false);
        let drop_position = Vec3::new(f32::from(x), f32::from(y), f32::from(z));
        world
            .entity_mut(carried.item)
            .remove::<ContainerPosition>()
            .insert((
                Transform::new(drop_position, map_id, 0),
                ItemLocation::Ground,
                on_ground_component(drop_position, map_id),
            ));
        sync_player_items_snapshot(world, player);
        crate::core::network_bridge::persist_player_and_entities_atomic(
            world,
            player,
            &[carried.item],
        );
        let packet = world_item_packet(item_serial, &item, i32::from(x), i32::from(y), z);
        broadcast_in_aoi(world, map_id, i32::from(x), i32::from(y), &packet, None);
        let sound_id =
            crate::core::sound::item_container_drop_sound(item.item_id, u32::from(item.amount));
        crate::core::sound::broadcast_sound_in_aoi(
            world,
            map_id,
            player_serial,
            sound_id,
            x,
            y,
            z,
            None,
        );
        return;
    }

    let bp_serial = player_backpack_serial(world, player, player_serial);
    let dropped_on_player = container == player_serial;
    let dropped_on_backpack = container == bp_serial || container == backpack_serial(player_serial);

    let bank_target = world.get::<BankBox>(player).copied().and_then(|bank| {
        (container == bank.serial || container == bank_box_serial(player_serial))
            .then_some(bank.container)
    });
    if let Some(bank_container) = bank_target {
        drop_into_bank(
            world,
            session_id,
            player,
            player_serial,
            carried,
            &item,
            item_serial,
            bank_container,
            x,
            y,
        );
        return;
    }

    let trade_container_target = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(container))
        .and_then(|entity| {
            world
                .get::<crate::core::secure_trade::TradeContainer>(entity)
                .copied()
                .map(|tc| (entity, tc))
        });
    if let Some((tc_entity, tc)) = trade_container_target {
        let owns_trade_container = world
            .get::<crate::core::secure_trade::ActiveTrade>(player)
            .is_some_and(|active| {
                active.trade_id == tc.trade_id
                    && active.self_container == tc_entity
                    && tc.owner == player
            });
        if owns_trade_container {
            drop_into_trade_container(
                world,
                session_id,
                player,
                player_serial,
                carried,
                &item,
                item_serial,
                tc.trade_id,
                tc_entity,
                container,
                x,
                y,
            );
        } else {
            bounce_carried(world, session_id, player, carried, reject::BELONGS_TO_OTHER);
        }
        return;
    }

    // 卷軸拖入法術書：抄錄（對齊 ServUO Spellbook.OnDragDrop）。
    if try_scribe_scroll_into_spellbook(
        world,
        session_id,
        player,
        carried,
        &item,
        item_serial,
        container,
    ) {
        return;
    }

    // 投入背包內子容器：須容器位於玩家背包歸屬鏈內，若目標為其他玩家則觸發安全交易初始化或直接放入己方交易容器，其餘回彈
    let sub_container = if dropped_on_backpack || dropped_on_player {
        None
    } else {
        let target_player = world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_entity(container))
            .filter(|&target| {
                target != player
                    && world
                        .get::<crate::core::ecs::components::Player>(target)
                        .is_some()
            });
        if let Some(target_entity) = target_player {
            let existing_trade = world
                .get::<crate::core::secure_trade::ActiveTrade>(player)
                .copied()
                .filter(|active| active.partner == target_entity);
            if let Some(active) = existing_trade {
                drop_into_trade_container(
                    world,
                    session_id,
                    player,
                    player_serial,
                    carried,
                    &item,
                    item_serial,
                    active.trade_id,
                    active.self_container,
                    active.self_container_serial,
                    UNSPECIFIED_CONTAINER_COORD,
                    UNSPECIFIED_CONTAINER_COORD,
                );
            } else {
                let _ = crate::core::secure_trade::initiate_secure_trade(
                    world,
                    session_id,
                    player_serial,
                    container,
                );
                bounce_carried(world, session_id, player, carried, reject::OTHER);
            }
            return;
        }
        match resolve_owned_container(world, player, container) {
            Some(destination) => Some(destination),
            None => {
                bounce_carried(world, session_id, player, carried, reject::OTHER);
                return;
            }
        }
    };

    if dropped_on_player
        && item.movable
        && let Some(target_layer) = infer_equip_layer(item.item_id)
        && is_equippable_layer(target_layer)
        && layer_is_free(world, player, target_layer)
    {
        equip_carried_item(
            world,
            session_id,
            player,
            player_serial,
            item_serial,
            carried,
            &item,
            target_layer,
        );
        return;
    }

    if let Some((container_entity, preferred_target)) = sub_container {
        if container_entity == carried.item {
            bounce_carried(world, session_id, player, carried, reject::OTHER);
            return;
        }
        // 自動堆疊合併：併入子容器內相同 ItemID/Hue 的既有堆疊（直接落在
        // 指定堆疊上時優先併入該堆疊）
        let merge_serial = serial_of(world, container_entity).unwrap_or(container);
        let preferred = preferred_target.or_else(|| {
            if x == UNSPECIFIED_CONTAINER_COORD
                || y == UNSPECIFIED_CONTAINER_COORD
            {
                None
            } else {
                nearest_container_stack_by_coords(
                    world,
                    container_entity,
                    carried.item,
                    &item,
                    x,
                    y,
                )
            }
        });
        let item = match try_merge_carried_into_container(
            world,
            session_id,
            player,
            player_serial,
            carried,
            &item,
            item_serial,
            container_entity,
            merge_serial,
            true,
            preferred,
        ) {
            StackMergeOutcome::FullyMerged => return,
            StackMergeOutcome::PartiallyMerged => {
                match world.get::<Item>(carried.item).cloned() {
                    Some(updated) => updated,
                    None => {
                        bounce_carried(world, session_id, player, carried, reject::OTHER);
                        return;
                    }
                }
            }
            StackMergeOutcome::NotApplicable => item,
        };
        let can_hold = world
            .get::<Container>(container_entity)
            .is_some_and(|c| !c.is_locked && c.can_add(item.weight));
        if !can_hold {
            bounce_carried(world, session_id, player, carried, reject::OTHER);
            return;
        }
        let added_index = world.get_mut::<Inventory>(player).and_then(|mut inv| {
            if inv.add_item(carried.item, item.weight) {
                Some(inv.items.len().saturating_sub(1))
            } else {
                None
            }
        });
        let Some(index) = added_index else {
            bounce_carried(world, session_id, player, carried, reject::OTHER);
            return;
        };
        let container_ok = world
            .get_mut::<Container>(container_entity)
            .is_some_and(|mut c| c.add_item(carried.item, item.weight));
        if !container_ok {
            if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                inv.remove_item(carried.item, item.weight);
            }
            bounce_carried(world, session_id, player, carried, reject::OTHER);
            return;
        }
        world.entity_mut(player).remove::<CarriedItem>();
        let coords = if x == UNSPECIFIED_CONTAINER_COORD || y == UNSPECIFIED_CONTAINER_COORD {
            default_container_coords(index)
        } else {
            (x, y)
        };
        world
            .entity_mut(carried.item)
            .remove::<Transform>()
            .insert((
                ItemLocation::Backpack { owner: player },
                ContainerPosition {
                    x: coords.0,
                    y: coords.1,
                },
            ));
        let target_serial = serial_of(world, container_entity).unwrap_or(container);
        let info = container_info(item_serial, &item, coords, target_serial);
        send_packet(world, session_id, UoPacket::AddToContainer(info));
        let sound_id =
            crate::core::sound::item_container_drop_sound(item.item_id, u32::from(item.amount));
        crate::core::sound::send_player_action_sound(world, session_id, player, sound_id, false);
        sync_player_items_snapshot(world, player);
        crate::core::network_bridge::persist_player_entity_non_blocking(world, player);

        if let LiftOrigin::Ground { position, .. } = carried.origin {
            emit_ground_pickup_events(world, player, carried.item, &item, position);
        }
        return;
    }

    // 自動堆疊合併：拖至背包或角色紙娃娃（轉入背包）時併入既有堆疊。
    // 丟到角色本體未指定背包格位 → 自動搜尋背包內同款堆疊合併；
    // 背包內點放僅在落點確實壓在同款堆疊的圖示上（`nearest_container_stack_by_coords` 有命中）
    // 才合併，未給座標或丟在背包空白處一律建立獨立堆疊（保留玩家手動分堆擺放）。
    let item = if let Some(bp_entity) = player_root_container(world, player).or_else(|| {
        // 背包實體未綁定於 `PlayerEquipment` 時，退回映射表查找，避免漏掉併堆機會
        // 而讓同款物品在背包內形成第二堆（客戶端看起來「100 + 10 沒有變 110」）。
        world
            .get_resource::<EntityMappingManager>()
            .and_then(|mapping| mapping.get_entity(bp_serial))
            .filter(|&entity| world.get::<Container>(entity).is_some())
    }) {
        let merge_target_serial = if dropped_on_player { bp_serial } else { container };
        // 丟到角色本體（紙娃娃／角色 Serial）時客戶端不提供背包格位，等同「自動入包」：
        // 必須主動搜尋背包內同款堆疊併入，否則同款物品會在背包內多出一堆獨立堆疊。
        let auto_merge_any = dropped_on_player;
        // 客戶端自角色本體／背包放入且未帶格位時會送 `(0, 0)`，等同「未指定座標」；
        // 真實容器圖示座標必為正值，需與「壓在同款堆疊圖示上」的座標合併語意區隔。
        let coords_unspecified = x == UNSPECIFIED_CONTAINER_COORD
            || y == UNSPECIFIED_CONTAINER_COORD
            || (x == 0 && y == 0);
        let preferred = if auto_merge_any || coords_unspecified {
            None
        } else {
            nearest_container_stack_by_coords(world, bp_entity, carried.item, &item, x, y)
        };
        // 背包內空白處點放不得進合併流程：`find_mergeable_stack_in_container` 會退回
        // 「容器內第一堆可合併堆疊」，造成剛拆出的 50 一丟回背包就被併回原堆
        // （實機表現：游標上的 50 消失、堆疊仍是 100）。
        if preferred.is_none() && !auto_merge_any && !coords_unspecified {
            debug!(
                "🧱 背包落點未命中同款堆疊（或為剛拆出的剩餘堆疊），保留獨立堆疊: item=0x{:08X} pos=({},{})",
                item_serial, x, y
            );
            item
        } else {
            match try_merge_carried_into_container(
                world,
                session_id,
                player,
                player_serial,
                carried,
                &item,
                item_serial,
                bp_entity,
                merge_target_serial,
                false,
                preferred,
            ) {
                StackMergeOutcome::FullyMerged => return,
                StackMergeOutcome::PartiallyMerged => {
                    match world.get::<Item>(carried.item).cloned() {
                        Some(updated) => updated,
                        None => {
                            bounce_carried(world, session_id, player, carried, reject::OTHER);
                            return;
                        }
                    }
                }
                StackMergeOutcome::NotApplicable => item,
            }
        }
    } else {
        item
    };

    let added_index = world.get_mut::<Inventory>(player).and_then(|mut inv| {
        if inv.add_item(carried.item, item.weight) {
            Some(inv.items.len().saturating_sub(1))
        } else {
            None
        }
    });
    let Some(index) = added_index else {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    };
    sync_backpack_container(world, player, carried.item, true);

    world.entity_mut(player).remove::<CarriedItem>();
    let coords = if dropped_on_player
        || x == UNSPECIFIED_CONTAINER_COORD
        || y == UNSPECIFIED_CONTAINER_COORD
    {
        default_container_coords(index)
    } else {
        (x, y)
    };
    world
        .entity_mut(carried.item)
        .remove::<Transform>()
        .insert((
            ItemLocation::Backpack { owner: player },
            ContainerPosition {
                x: coords.0,
                y: coords.1,
            },
        ));
    let target_container = if dropped_on_player {
        bp_serial
    } else {
        container
    };
    let info = container_info(item_serial, &item, coords, target_container);
    send_packet(world, session_id, UoPacket::AddToContainer(info));
    let sound_id =
        crate::core::sound::item_container_drop_sound(item.item_id, u32::from(item.amount));
    crate::core::sound::send_player_action_sound(world, session_id, player, sound_id, false);
    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);

    if let LiftOrigin::Ground { position, .. } = carried.origin {
        emit_ground_pickup_events(world, player, carried.item, &item, position);
    }
}

/// 將卷軸抄錄至玩家的法術書（對齊 ServUO `Spellbook.OnDragDrop`）。
///
/// 僅在目標為玩家持有（裝備中或背包歸屬鏈內）的法術書、且投入物為本法書
/// 對應卷軸時接手中止一般容器流程；成功則解鎖法術、消耗卷軸、播放音效並
/// 重新下發 `0xBF 0x1B` 內容遮罩。
///
/// 回傳 `true` 表示此拖放已由本函式處理（含拒絕重複抄錄），呼叫端應立即返回。
fn try_scribe_scroll_into_spellbook(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    carried: CarriedItem,
    item: &Item,
    item_serial: u32,
    container: u32,
) -> bool {
    let Some(book_entity) = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_entity(container))
    else {
        return false;
    };
    if book_entity == carried.item {
        return false;
    }
    let Some(book_item_id) = world.get::<Item>(book_entity).map(|b| b.item_id) else {
        return false;
    };
    let book_type = SpellbookType::from_item_id(book_item_id);
    let is_runebook = book_item_id == ITEM_ID_RUNEBOOK;
    if book_type.is_none() && !is_runebook {
        return false;
    }
    let owned = world
        .get::<PlayerEquipment>(player)
        .is_some_and(|eq| eq.layers.iter().any(|&(_, entity)| entity == book_entity))
        || container_in_player_tree(world, player, book_entity);
    if !owned {
        return false;
    }

    let spell_id = match book_type {
        Some(SpellbookType::Magery) => {
            crate::core::ecs::systems::spell_engine::scroll_item_id_to_spell_id(item.item_id)
        }
        Some(SpellbookType::Necromancy) => necro_scroll_item_id_to_spell_id(item.item_id),
        None if is_runebook => {
            // 符文書依 ServUO：Recall 卷軸（0x1F4C, spell_id=32）與 Gate Travel 卷軸（0x1F60, spell_id=52）皆可充能／寫入
            match item.item_id {
                0x1F4C => Some(32),
                0x1F60 => Some(52),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(spell_id) = spell_id else {
        return false;
    };

    if is_runebook && world.get::<SpellbookComponent>(book_entity).is_none() {
        let (cur, max_c) = world
            .get::<Item>(book_entity)
            .map(|b| (b.durability, b.max_durability.max(10)))
            .unwrap_or((0, 10));
        if cur >= max_c {
            send_sys_message(world, session_id, "該符文書充能已滿。");
            bounce_carried(world, session_id, player, carried, reject::OTHER);
            return true;
        }
        if let Some(mut b) = world.get_mut::<Item>(book_entity) {
            b.max_durability = max_c;
            b.durability = cur.saturating_add(1).min(max_c);
        }
    } else {
        let Some(already_known) = world
            .get::<SpellbookComponent>(book_entity)
            .map(|book| book.has_spell(spell_id))
        else {
            return false;
        };
        if already_known {
            send_sys_message(world, session_id, "該法術已存在於該法術書中。");
            bounce_carried(world, session_id, player, carried, reject::OTHER);
            return true;
        }
        if let Some(mut book) = world.get_mut::<SpellbookComponent>(book_entity) {
            book.unlock_spell(spell_id);
        }
    }
    if item.amount > 1 {
        if let Some(mut stack) = world.get_mut::<Item>(carried.item) {
            stack.amount = stack.amount.saturating_sub(1);
        }
        restore_carried(world, player, carried, Some(session_id));
    } else {
        world.entity_mut(player).remove::<CarriedItem>();
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            let _ = mapping.unregister_entity(carried.item);
        }
        send_packet(
            world,
            session_id,
            UoPacket::DeleteObject {
                serial: item_serial,
            },
        );
        world.despawn(carried.item);
    }

    crate::core::sound::send_player_action_sound(world, session_id, player, 0x0249, false);
    if let Some(bt) = book_type {
        send_spellbook_content_update(world, session_id, book_entity, bt, Some(spell_id));
    } else if is_runebook {
        send_spellbook_content_update(
            world,
            session_id,
            book_entity,
            SpellbookType::Magery,
            Some(spell_id),
        );
    }
    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    true
}

/// 重新下發單一法術書目前內容遮罩（不重開 gump）。
///
/// 僅在抄錄新法術後呼叫；ClassicUO 收到 `0xBF 0x1B` 會 `RequestUpdateContents()` 並
/// `CreateBook()`（頁碼重置為 1），因此其他時機不得呼叫本函式。
fn send_spellbook_content_update(
    world: &mut World,
    session_id: SessionId,
    book_entity: Entity,
    book_type: SpellbookType,
    only_if_unlocked: Option<u16>,
) {
    let Some(spellbook) = world.get::<SpellbookComponent>(book_entity) else {
        return;
    };
    let Some(book_serial) = serial_of(world, book_entity) else {
        return;
    };
    // 抄錄後重送前的最後檢核：法書內容確實已包含該法術才需要重繪，
    // 避免無效重送 `0xBF 0x1B` 打斷客戶端翻頁狀態。
    if let Some(spell_id) = only_if_unlocked
        && !spellbook.has_spell(spell_id)
    {
        return;
    }
    let item_id = world
        .get::<Item>(book_entity)
        .map_or_else(|| book_type.item_id(), |item| item.item_id);
    let scroll_offset = spellbook.scroll_offset;
    let content = spellbook.encode_mask();
    send_packet(
        world,
        session_id,
        UoPacket::SpellbookContent {
            book_serial,
            item_id,
            scroll_offset,
            content,
        },
    );
}

/// 將游標物品放入銀行箱（不計入攜帶負重，也不進入背包快照）
#[allow(clippy::too_many_arguments)]
fn drop_into_bank(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    carried: CarriedItem,
    item: &Item,
    item_serial: u32,
    bank_entity: Entity,
    x: u16,
    y: u16,
) {
    if item.quest_item {
        warn!(
            "⚠️ 任務物品禁止存入銀行箱（交易／轉移保護）: player=0x{:08X} item=0x{:08X}",
            player_serial, item_serial
        );
        bounce_carried(world, session_id, player, carried, reject::CANNOT_LIFT);
        return;
    }
    // 自動堆疊合併：併入銀行箱內相同 ItemID/Hue 的既有堆疊
    let bank_serial = world
        .get::<BankBox>(player)
        .map(|bank| bank.serial)
        .unwrap_or_else(|| bank_box_serial(player_serial));
    let bank_preferred = if x == UNSPECIFIED_CONTAINER_COORD
        || y == UNSPECIFIED_CONTAINER_COORD
    {
        None
    } else {
        nearest_container_stack_by_coords(world, bank_entity, carried.item, item, x, y)
    };
    let item = match try_merge_carried_into_container(
        world,
        session_id,
        player,
        player_serial,
        carried,
        item,
        item_serial,
        bank_entity,
        bank_serial,
        true,
        bank_preferred,
    ) {
        StackMergeOutcome::FullyMerged => return,
        StackMergeOutcome::PartiallyMerged => {
            match world.get::<Item>(carried.item).cloned() {
                Some(updated) => updated,
                None => {
                    bounce_carried(world, session_id, player, carried, reject::OTHER);
                    return;
                }
            }
        }
        StackMergeOutcome::NotApplicable => item.clone(),
    };
    let index = world
        .get::<Container>(bank_entity)
        .map(|container| container.items.len())
        .unwrap_or(0);
    let can_hold = world
        .get::<Container>(bank_entity)
        .is_some_and(|container| !container.is_locked && container.can_add(item.weight));
    if !can_hold {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }
    let added = world
        .get_mut::<Container>(bank_entity)
        .is_some_and(|mut container| container.add_item(carried.item, item.weight));
    if !added {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }

    if let Some(mut inventory) = world.get_mut::<Inventory>(player) {
        inventory.remove_item(carried.item, item.weight);
    }
    world.entity_mut(player).remove::<CarriedItem>();
    let coords = if x == UNSPECIFIED_CONTAINER_COORD || y == UNSPECIFIED_CONTAINER_COORD {
        default_container_coords(index)
    } else {
        (x, y)
    };
    world
        .entity_mut(carried.item)
        .remove::<Transform>()
        .insert((
            ItemLocation::BankBox { owner: player },
            ContainerPosition {
                x: coords.0,
                y: coords.1,
            },
        ));
    let target_serial = world
        .get::<BankBox>(player)
        .map(|bank| bank.serial)
        .unwrap_or_else(|| bank_box_serial(player_serial));
    let info = container_info(item_serial, &item, coords, target_serial);
    send_packet(world, session_id, UoPacket::AddToContainer(info));
    let sound_id =
        crate::core::sound::item_container_drop_sound(item.item_id, u32::from(item.amount));
    crate::core::sound::send_player_action_sound(world, session_id, player, sound_id, false);
    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);

    if let LiftOrigin::Ground { position, .. } = carried.origin {
        emit_ground_pickup_events(world, player, carried.item, &item, position);
    }
}

/// 將游標物品放入己方臨時交易容器，同步雙方顯示並強制重置確認狀態 (`T-01-29`)
#[allow(clippy::too_many_arguments)]
fn drop_into_trade_container(
    world: &mut World,
    session_id: SessionId,
    player: Entity,
    player_serial: u32,
    carried: CarriedItem,
    item: &Item,
    item_serial: u32,
    trade_id: u64,
    trade_container_entity: Entity,
    trade_container_serial: u32,
    x: u16,
    y: u16,
) {
    if !can_drop_or_trade_item(item) {
        warn!(
            "⚠️ 不可交易物品禁止放入安全交易容器: player=0x{:08X} item=0x{:08X}",
            player_serial, item_serial
        );
        bounce_carried(world, session_id, player, carried, reject::CANNOT_LIFT);
        return;
    }
    if trade_container_entity == carried.item {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }
    let partner_online = world
        .get_resource::<crate::core::secure_trade::SecureTradeRegistry>()
        .and_then(|reg| reg.get(trade_id))
        .map(|s| {
            if s.initiator == player {
                s.target
            } else {
                s.initiator
            }
        })
        .and_then(|partner| world.get::<SessionLink>(partner).map(|l| l.session_id))
        .is_some_and(|partner_sid| {
            world
                .get_resource::<EcsNetworkBridge>()
                .is_some_and(|bridge| {
                    bridge
                        .session_entry(partner_sid)
                        .is_some_and(|e| e.in_world)
                })
        });
    if !partner_online {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }

    let index = world
        .get::<Container>(trade_container_entity)
        .map(|c| c.items.len())
        .unwrap_or(0);
    let can_hold = world
        .get::<Container>(trade_container_entity)
        .is_some_and(|c| !c.is_locked && c.can_add(item.weight));
    if !can_hold {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }
    let added = world
        .get_mut::<Container>(trade_container_entity)
        .is_some_and(|mut c| c.add_item(carried.item, item.weight));
    if !added {
        bounce_carried(world, session_id, player, carried, reject::OTHER);
        return;
    }

    if let Some(mut inventory) = world.get_mut::<Inventory>(player) {
        inventory.remove_item(carried.item, item.weight);
    }
    world.entity_mut(player).remove::<CarriedItem>();
    let coords = if x == UNSPECIFIED_CONTAINER_COORD || y == UNSPECIFIED_CONTAINER_COORD {
        default_container_coords(index)
    } else {
        (x, y)
    };
    world
        .entity_mut(carried.item)
        .remove::<Transform>()
        .insert((
            ItemLocation::TradeContainer {
                trade_id,
                owner: player,
                container: trade_container_entity,
            },
            ContainerPosition {
                x: coords.0,
                y: coords.1,
            },
        ));

    crate::core::secure_trade::sync_trade_container_item_add(
        world,
        trade_id,
        player,
        trade_container_serial,
        item_serial,
        item,
        coords,
    );
    let sound_id =
        crate::core::sound::item_container_drop_sound(item.item_id, u32::from(item.amount));
    crate::core::sound::send_player_action_sound(world, session_id, player, sound_id, false);
    sync_player_items_snapshot(world, player);

    if let LiftOrigin::Ground { position, .. } = carried.origin {
        emit_ground_pickup_events(world, player, carried.item, item, position);
    }
}
/// 原子將玩家背包內物品存入個人銀行箱（檢核任務保護、鎖定、件數與重量上限並觸發持久化）
pub fn deposit_item_to_bank(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
    coords: Option<(u16, u16)>,
) -> Result<(), BankTransferError> {
    if !world.entities().contains(player) {
        return Err(BankTransferError::PlayerNotFound);
    }
    let bank = world
        .get::<BankBox>(player)
        .copied()
        .ok_or(BankTransferError::BankBoxNotFound)?;
    let item = world
        .get::<Item>(item_entity)
        .cloned()
        .ok_or(BankTransferError::ItemNotFound)?;
    if item.quest_item {
        return Err(BankTransferError::QuestItemProtected);
    }
    let in_backpack = matches!(
        world.get::<ItemLocation>(item_entity),
        Some(ItemLocation::Backpack { owner }) if *owner == player
    ) && world
        .get::<Inventory>(player)
        .is_some_and(|inv| inv.contains(item_entity));
    if !in_backpack {
        return Err(BankTransferError::NotInSourceContainer);
    }

    let bank_index = {
        let bank_container = world
            .get::<Container>(bank.container)
            .ok_or(BankTransferError::BankBoxNotFound)?;
        if bank_container.is_locked {
            return Err(BankTransferError::BankBoxLocked);
        }
        if bank_container.items.len() >= bank_container.max_items as usize {
            return Err(BankTransferError::CapacityExceeded {
                current: bank_container.items.len(),
                max: bank_container.max_items,
            });
        }
        let next_weight = bank_container.current_weight.checked_add(item.weight);
        if next_weight.is_none_or(|total| total > bank_container.max_weight) {
            return Err(BankTransferError::WeightExceeded {
                current: bank_container.current_weight,
                adding: item.weight,
                max: bank_container.max_weight,
            });
        }
        bank_container.items.len()
    };

    let removed_from_inv = world
        .get_mut::<Inventory>(player)
        .is_some_and(|mut inv| inv.remove_item(item_entity, item.weight));
    if !removed_from_inv {
        return Err(BankTransferError::NotInSourceContainer);
    }
    detach_from_owned_containers(world, player, item_entity, item.weight);

    let added = world
        .get_mut::<Container>(bank.container)
        .is_some_and(|mut c| c.add_item(item_entity, item.weight));
    if !added {
        // 理論上前置檢核已保證成功；若極端競態失敗則回滾至背包
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            let _ = inv.add_item(item_entity, item.weight);
        }
        sync_backpack_container(world, player, item_entity, true);
        return Err(BankTransferError::BankBoxNotFound);
    }

    let final_coords = coords.unwrap_or_else(|| default_container_coords(bank_index));
    world.entity_mut(item_entity).remove::<Transform>().insert((
        ItemLocation::BankBox { owner: player },
        ContainerPosition {
            x: final_coords.0,
            y: final_coords.1,
        },
    ));

    if let (Some(session_id), Some(item_serial)) = (
        world.get::<SessionLink>(player).map(|link| link.session_id),
        serial_of(world, item_entity),
    ) {
        let info = container_info(item_serial, &item, final_coords, bank.serial);
        send_packet(world, session_id, UoPacket::AddToContainer(info));
    }

    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    Ok(())
}

/// 原子將個人銀行箱內物品取出至玩家背包（檢核背包件數與重量上限並觸發持久化）
pub fn withdraw_item_from_bank(
    world: &mut World,
    player: Entity,
    item_entity: Entity,
    coords: Option<(u16, u16)>,
) -> Result<(), BankTransferError> {
    if !world.entities().contains(player) {
        return Err(BankTransferError::PlayerNotFound);
    }
    let bank = world
        .get::<BankBox>(player)
        .copied()
        .ok_or(BankTransferError::BankBoxNotFound)?;
    let item = world
        .get::<Item>(item_entity)
        .cloned()
        .ok_or(BankTransferError::ItemNotFound)?;

    let in_bank = matches!(
        world.get::<ItemLocation>(item_entity),
        Some(ItemLocation::BankBox { owner }) if *owner == player
    ) && world
        .get::<Container>(bank.container)
        .is_some_and(|c| !c.is_locked && c.items.contains(&item_entity));
    if !in_bank {
        if world
            .get::<Container>(bank.container)
            .is_some_and(|c| c.is_locked)
        {
            return Err(BankTransferError::BankBoxLocked);
        }
        return Err(BankTransferError::NotInSourceContainer);
    }

    let bp_index = {
        let inv = world
            .get::<Inventory>(player)
            .ok_or(BankTransferError::BackpackNotFound)?;
        if inv.is_full() {
            return Err(BankTransferError::CapacityExceeded {
                current: inv.items.len(),
                max: inv.max_slots,
            });
        }
        let next_weight = inv.current_weight.checked_add(item.weight);
        if next_weight.is_none_or(|total| total > inv.max_weight) {
            return Err(BankTransferError::WeightExceeded {
                current: inv.current_weight,
                adding: item.weight,
                max: inv.max_weight,
            });
        }
        inv.items.len()
    };

    let removed_from_bank = world
        .get_mut::<Container>(bank.container)
        .is_some_and(|mut c| c.remove_item(item_entity, item.weight));
    if !removed_from_bank {
        return Err(BankTransferError::NotInSourceContainer);
    }

    let added_to_inv = world
        .get_mut::<Inventory>(player)
        .is_some_and(|mut inv| inv.add_item(item_entity, item.weight));
    if !added_to_inv {
        if let Some(mut c) = world.get_mut::<Container>(bank.container) {
            let _ = c.add_item(item_entity, item.weight);
        }
        return Err(BankTransferError::BackpackNotFound);
    }

    sync_backpack_container(world, player, item_entity, true);
    let final_coords = coords.unwrap_or_else(|| default_container_coords(bp_index));
    world.entity_mut(item_entity).insert((
        ItemLocation::Backpack { owner: player },
        ContainerPosition {
            x: final_coords.0,
            y: final_coords.1,
        },
    ));

    if let (Some(session_id), Some(player_serial), Some(item_serial)) = (
        world.get::<SessionLink>(player).map(|link| link.session_id),
        serial_of(world, player),
        serial_of(world, item_entity),
    ) {
        let bp_serial = player_backpack_serial(world, player, player_serial);
        let info = container_info(item_serial, &item, final_coords, bp_serial);
        send_packet(world, session_id, UoPacket::AddToContainer(info));
    }

    sync_player_items_snapshot(world, player);
    crate::core::network_bridge::persist_player_entity_non_blocking(world, player);
    Ok(())
}

/// 原子將物品從來源持有者背包（含子容器）轉移至目標玩家背包，並同步雙邊容器與網路封包（`T-03-10`）。
///
/// 若任一步驟失敗會立即回滾，確保來源與目標容器、負重及 `ItemLocation` 保持一致。
pub(crate) fn transfer_item_between_backpacks(
    world: &mut World,
    source_owner: Entity,
    target_owner: Entity,
    item_entity: Entity,
) -> Result<(), &'static str> {
    if source_owner == target_owner {
        return Err("來源與目標持有者相同");
    }
    if !world.entities().contains(source_owner) || !world.entities().contains(target_owner) {
        return Err("持有者實體不存在");
    }
    let item = world
        .get::<Item>(item_entity)
        .cloned()
        .ok_or("找不到目標物品")?;

    let in_source_backpack = matches!(
        world.get::<ItemLocation>(item_entity),
        Some(ItemLocation::Backpack { owner }) if *owner == source_owner
    );
    if !in_source_backpack {
        return Err("目標物品不在來源持有者背包內");
    }

    // 先檢查目標玩家背包容量與負重上限（避免先拆離後失敗）
    let target_bp_index = {
        let inv = world
            .get::<Inventory>(target_owner)
            .ok_or("竊賊缺少背包組件")?;
        if inv.is_full() {
            return Err("目標背包欄位已滿");
        }
        let next_weight = inv.current_weight.checked_add(item.weight);
        if next_weight.is_none_or(|total| total > inv.max_weight) {
            return Err("目標背包負重已達上限");
        }
        inv.items.len()
    };

    if let Some(target_bp) = player_root_container(world, target_owner)
        && let Some(container) = world.get::<Container>(target_bp)
        && !container.can_add(item.weight)
    {
        return Err("目標背包容器已滿或已上鎖");
    }

    // 從來源持有者拆離（支援 Inventory 與 PlayerEquipment.backpack_entity 雙軌）
    let removed_from_source_inv = world
        .get_mut::<Inventory>(source_owner)
        .is_some_and(|mut inv| inv.remove_item(item_entity, item.weight));
    let source_had_in_container = player_root_container(world, source_owner)
        .and_then(|bp| world.get::<Container>(bp))
        .is_some_and(|c| c.items.contains(&item_entity));
    detach_from_owned_containers(world, source_owner, item_entity, item.weight);

    if !removed_from_source_inv && !source_had_in_container {
        return Err("來源背包未持有該物品");
    }

    // 寫入目標玩家背包
    let added_to_target = world
        .get_mut::<Inventory>(target_owner)
        .is_some_and(|mut inv| inv.add_item(item_entity, item.weight));
    if !added_to_target {
        if removed_from_source_inv && let Some(mut inv) = world.get_mut::<Inventory>(source_owner) {
            let _ = inv.add_item(item_entity, item.weight);
        }
        sync_backpack_container(world, source_owner, item_entity, true);
        return Err("寫入目標背包失敗");
    }
    if let Some(target_bp) = player_root_container(world, target_owner)
        && let Some(mut container) = world.get_mut::<Container>(target_bp)
        && !container.items.contains(&item_entity)
    {
        let _ = container.add_item(item_entity, item.weight);
    }

    let final_coords = default_container_coords(target_bp_index);
    world.entity_mut(item_entity).remove::<Transform>().insert((
        ItemLocation::Backpack {
            owner: target_owner,
        },
        ContainerPosition {
            x: final_coords.0,
            y: final_coords.1,
        },
    ));

    let item_serial = serial_of(world, item_entity);
    if let (Some(source_sid), Some(serial)) = (
        world
            .get::<SessionLink>(source_owner)
            .map(|link| link.session_id),
        item_serial,
    ) {
        send_packet(world, source_sid, UoPacket::DeleteObject { serial });
    }
    if let (Some(target_sid), Some(target_serial), Some(serial)) = (
        world
            .get::<SessionLink>(target_owner)
            .map(|link| link.session_id),
        serial_of(world, target_owner),
        item_serial,
    ) {
        let bp_serial = player_backpack_serial(world, target_owner, target_serial);
        let info = container_info(serial, &item, final_coords, bp_serial);
        send_packet(world, target_sid, UoPacket::AddToContainer(info));
    }

    if world.get::<Player>(source_owner).is_some() {
        sync_player_items_snapshot(world, source_owner);
        crate::core::network_bridge::persist_player_entity_non_blocking(world, source_owner);
    }
    if world.get::<Player>(target_owner).is_some() {
        sync_player_items_snapshot(world, target_owner);
        crate::core::network_bridge::persist_player_entity_non_blocking(world, target_owner);
    }
    Ok(())
}

/// 判斷物品是否受任務物品保護（禁止交易與丟棄）。
pub fn is_quest_item_protected(item: &Item) -> bool {
    item.quest_item
}

/// 判斷物品是否允許丟棄或交易。
pub fn can_drop_or_trade_item(item: &Item) -> bool {
    item.movable && !item.quest_item
}

/// 檢查世界中的物品實體是否允許交易或丟棄。
pub fn can_trade_entity_item(world: &World, item_entity: Entity) -> bool {
    world
        .get::<Item>(item_entity)
        .is_some_and(can_drop_or_trade_item)
}

/// 切換或設定指定實體的 `quest_item` 保護標記；成功回傳 `true`。
pub fn set_quest_item_flag(world: &mut World, item_entity: Entity, quest_item: bool) -> bool {
    let Some(mut item) = world.get_mut::<Item>(item_entity) else {
        return false;
    };
    item.set_quest_item(quest_item);
    let owner = world
        .get::<ItemLocation>(item_entity)
        .and_then(|loc| match *loc {
            ItemLocation::Backpack { owner }
            | ItemLocation::BankBox { owner }
            | ItemLocation::TradeContainer { owner, .. }
            | ItemLocation::Equipped { owner, .. } => Some(owner),
            ItemLocation::Ground | ItemLocation::Carried { .. } | ItemLocation::Corpse { .. } => {
                None
            }
        });
    if let Some(player) = owner {
        sync_player_items_snapshot(world, player);
    }
    true
}

/// 交付任務時從玩家背包中扣除標記為 `quest_item: true` 的指定 `item_id` 物品。
///
/// 採原子檢查：若玩家背包內已標記的任務物品總數不足 `amount`，回傳 `Err` 且不扣除任何物品。
pub fn consume_quest_items(
    world: &mut World,
    player: Entity,
    item_id: u16,
    amount: u16,
) -> Result<u16, String> {
    if amount == 0 {
        return Ok(0);
    }

    let mut candidates: Vec<(Entity, u16, u16)> = Vec::new();
    let mut total_available: u32 = 0;
    {
        let mut query = world.query::<(Entity, &Item, &ItemLocation)>();
        for (entity, item, loc) in query.iter(world) {
            if matches!(loc, ItemLocation::Backpack { owner } if *owner == player)
                && item.item_id == item_id
                && item.quest_item
                && item.amount > 0
            {
                total_available = total_available.saturating_add(u32::from(item.amount));
                candidates.push((entity, item.amount, item.weight));
            }
        }
    }

    if total_available < u32::from(amount) {
        return Err(format!(
            "任務物品 (0x{item_id:04X}) 數量不足：需要 {amount}，目前僅有 {total_available}"
        ));
    }

    let session_id = world.get::<SessionLink>(player).map(|link| link.session_id);
    let mut remaining = amount;

    for (item_entity, current_amount, weight) in candidates {
        if remaining == 0 {
            break;
        }
        if current_amount > remaining {
            let new_amount = current_amount - remaining;
            if let Some(mut item) = world.get_mut::<Item>(item_entity) {
                item.amount = new_amount;
            }
            remaining = 0;
        } else {
            remaining -= current_amount;
            if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                inv.remove_item(item_entity, weight);
            }
            detach_from_owned_containers(world, player, item_entity, weight);
            if let Some(inv_weight) = world.get::<Inventory>(player).map(|i| i.current_weight)
                && let Some(mut p) = world.get_mut::<Player>(player)
            {
                p.current_weight = inv_weight;
            }
            let item_serial = world
                .get_resource_mut::<EntityMappingManager>()
                .and_then(|mut m| m.unregister_entity(item_entity));
            if let (Some(sid), Some(serial)) = (session_id, item_serial) {
                send_packet(world, sid, UoPacket::DeleteObject { serial });
            }
            world.despawn(item_entity);
        }
    }

    sync_player_items_snapshot(world, player);
    Ok(amount)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::asset_manager::{AssetManager, MemoryTerrain, SharedAssetManager};
    use crate::core::ecs::systems::housing::{
        HouseBlockers, HouseMultiSpec, HousePlacementConfig, HousePlacementPreview,
    };
    use crate::core::ecs::systems::region_notice::RegionRegistryResource;
    use crate::core::ecs::systems::world_objects::DoorBlockers;
    use crate::core::network_bridge::{
        NetToEcsCommand, NetToEcsSender, create_network_bridge, process_network_commands_in_world,
    };
    use crate::core::region::{
        MapBounds, MapFacet as RegionMapFacet, RegionDefinition, RegionId, RegionKind,
        RegionRegistry, RegionRules,
    };
    use crate::core::target_cursor::{
        RawTargetResponse, TargetCursorRegistry, dispatch_target_response_in_world,
    };
    use std::net::SocketAddr;
    use tokio::sync::mpsc;

    fn setup() -> (World, NetToEcsSender) {
        let (sender, bridge) = create_network_bridge(64, 64);
        let mut world = World::new();
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<Messages<ItemUsedEvent>>();
        world.init_resource::<Messages<ItemPickedUpEvent>>();
        world.init_resource::<Messages<DetailedItemPickedUpEvent>>();
        (world, sender)
    }

    fn join(
        world: &mut World,
        sender: &NetToEcsSender,
        serial: u32,
        x: u16,
        y: u16,
    ) -> (SessionId, mpsc::Receiver<EcsToNetEvent>) {
        let sid = sender.allocate_session_id();
        let (out_tx, out_rx) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid,
                addr,
                outbound_tx: out_tx,
            })
            .expect("註冊命令應成功");
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid,
                account: format!("acc{serial}"),
                character_name: format!("P{serial}"),
                player_serial: serial,
                player_entity_id: u64::from(serial),
                x,
                y,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::default(),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(world);
        (sid, out_rx)
    }

    /// 收集送往會話的所有封包；音效走未壓縮標準 `0x54` 原始封包
    /// （`SendRawPacket`），不併入回傳清單，音效斷言請改用 [`drain_events`]
    /// 搭配 [`crate::core::sound::raw_sound_triples`]。
    fn drain_packets(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(p) = ev {
                out.push(p);
            }
        }
        out
    }

    /// 收集送往會話的所有事件（含 `SendRawPacket` 音效）。
    fn drain_events(rx: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<EcsToNetEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// 建立房屋放置測試用世界：平地草地 + HousingAllowed 區域 + 測試必備資源
    fn housing_setup() -> (World, NetToEcsSender) {
        let (mut world, sender) = setup();
        // `MemoryTerrain` 預設格點即為 terrain 0x0003 / flags 0 的平地草皮
        let mem = MemoryTerrain::new().with_flat_map(0, 64, 64, 0);
        world.insert_resource(SharedAssetManager(AssetManager::from_memory_terrain(mem)));
        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("housing_ok").expect("區域 ID 應合法"),
                    "Housing Allowed Test",
                    RegionMapFacet::Felucca,
                    RegionKind::HousingAllowed,
                    10,
                    vec![MapBounds::new(0, 0, 63, 63).expect("區域框應合法")],
                    RegionRules::default_for_kind(RegionKind::HousingAllowed),
                )
                .expect("區域定義應合法"),
            )
            .expect("區域註冊應成功");
        world.insert_resource(RegionRegistryResource(registry));
        world.insert_resource(HousePlacementConfig::default());
        world.insert_resource(HouseBlockers::default());
        world.insert_resource(DoorBlockers::default());
        world.init_resource::<EntityMappingManager>();
        (world, sender)
    }

    /// 於玩家背包生成房屋地契並註冊序列號
    fn spawn_house_deed(
        world: &mut World,
        owner: Entity,
        multi_id: u16,
        bound_owner: Option<u32>,
    ) -> (Entity, u32) {
        let deed_entity = world
            .spawn((
                Item {
                    item_id: 0x14F2,
                    name: "House Deed".to_string(),
                    amount: 1,
                    ..Item::default()
                },
                HouseDeedComponent {
                    spec: HouseMultiSpec::new(multi_id, 6, 6),
                    bound_owner_serial: bound_owner,
                },
                ItemLocation::Backpack { owner },
            ))
            .id();
        let serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(deed_entity);
        (deed_entity, serial)
    }

    fn player_entity_of(world: &World, serial: u32) -> Entity {
        world
            .resource::<EntityMappingManager>()
            .get_entity(serial)
            .expect("玩家實體應已註冊序列號")
    }

    fn active_cursor_id(world: &World, serial: u32) -> u32 {
        world
            .resource::<TargetCursorRegistry>()
            .active_cursor_for_player(serial)
            .expect("玩家應有活躍中的目標游標")
    }

    fn location_response(cursor_id: u32, x: u16, y: u16) -> RawTargetResponse {
        RawTargetResponse {
            cursor_target: 1,
            cursor_id,
            cursor_flags: 0,
            target_serial: 0,
            x,
            y,
            z: 0,
            graphic: 0x0001,
        }
    }

    #[test]
    fn house_deed_use_starts_preview_sends_0x99_and_location_cursor() {
        let (mut world, sender) = housing_setup();
        let (sid, mut out_rx) = join(&mut world, &sender, 0x123, 30, 30);
        let player_entity = player_entity_of(&world, 0x123);
        let (deed_entity, deed_serial) = spawn_house_deed(&mut world, player_entity, 0x015E, None);
        let _ = drain_packets(&mut out_rx);

        handle_use_item(&mut world, sid, 0x123, deed_serial);
        let packets = drain_packets(&mut out_rx);

        assert!(
            packets.iter().any(|p| matches!(
                p,
                UoPacket::HousePlacementView { deed_serial: serial, multi_id: 0x015E }
                    if *serial == deed_serial
            )),
            "應下發 0x99 房屋放置視圖，實際封包：{packets:?}"
        );
        assert!(
            packets.iter().any(|p| matches!(
                p,
                UoPacket::TargetRequest {
                    cursor_target: 1,
                    cursor_flags: 0,
                    target_serial: 0,
                    ..
                }
            )),
            "應下發 0x6C Location 中立游標，實際封包：{packets:?}"
        );

        let preview = world
            .get::<HousePlacementPreview>(player_entity)
            .expect("玩家應掛上房屋放置預覽");
        assert!(
            preview.valid,
            "玩家位於合法建屋平地，預覽應有效：{preview:?}"
        );
        assert_eq!(
            world.get::<Item>(deed_entity).map(|item| item.amount),
            Some(1),
            "啟動預覽不應消耗地契"
        );
    }

    #[test]
    fn house_deed_target_location_updates_preview_and_reports_rejection() {
        let (mut world, sender) = housing_setup();
        let (sid, mut out_rx) = join(&mut world, &sender, 0x123, 30, 30);
        let player_entity = player_entity_of(&world, 0x123);
        let (_deed_entity, deed_serial) = spawn_house_deed(&mut world, player_entity, 0x015E, None);
        let _ = drain_packets(&mut out_rx);

        handle_use_item(&mut world, sid, 0x123, deed_serial);
        let _ = drain_packets(&mut out_rx);

        world
            .resource_mut::<HouseBlockers>()
            .register_footprint(7, 0, &[(40, 40)]);

        let cursor_id = active_cursor_id(&world, 0x123);
        assert!(dispatch_target_response_in_world(
            &mut world,
            sid,
            0x123,
            location_response(cursor_id, 40, 40),
        ));

        let preview = world
            .get::<HousePlacementPreview>(player_entity)
            .expect("預覽應仍存在");
        assert!(!preview.valid, "與既有房屋重疊應為不合法");
        assert_eq!(
            preview.last_error,
            Some(HousePlacementError::OverlapsExistingHouse {
                x: 40,
                y: 40,
                house_id: 7
            })
        );
        let packets = drain_packets(&mut out_rx);
        assert!(
            packets
                .iter()
                .any(|p| matches!(p, UoPacket::MessageUnicode { .. })),
            "不合法座標應回覆系統提示，實際封包：{packets:?}"
        );

        // 移除既有房屋登記後重新雙擊，指向合法空地應可放置
        world.resource_mut::<HouseBlockers>().unregister_house(7);
        handle_use_item(&mut world, sid, 0x123, deed_serial);
        let _ = drain_packets(&mut out_rx);
        let cursor_id = active_cursor_id(&world, 0x123);
        assert!(dispatch_target_response_in_world(
            &mut world,
            sid,
            0x123,
            location_response(cursor_id, 45, 45),
        ));

        let preview = world
            .get::<HousePlacementPreview>(player_entity)
            .expect("預覽應仍存在");
        assert!(preview.valid, "空地應可放置：{preview:?}");
        assert_eq!(preview.last_error, None);
        assert_eq!(preview.center_x, 45);
        assert_eq!(preview.center_y, 45);
    }

    #[test]
    fn house_deed_target_cancel_removes_preview_and_preserves_deed() {
        let (mut world, sender) = housing_setup();
        let (sid, mut out_rx) = join(&mut world, &sender, 0x123, 30, 30);
        let player_entity = player_entity_of(&world, 0x123);
        let (deed_entity, deed_serial) = spawn_house_deed(&mut world, player_entity, 0x015E, None);
        let _ = drain_packets(&mut out_rx);

        handle_use_item(&mut world, sid, 0x123, deed_serial);
        let _ = drain_packets(&mut out_rx);

        let cursor_id = active_cursor_id(&world, 0x123);
        assert!(dispatch_target_response_in_world(
            &mut world,
            sid,
            0x123,
            RawTargetResponse {
                cursor_target: 1,
                cursor_id,
                cursor_flags: 3,
                target_serial: 0,
                x: 0xFFFF,
                y: 0xFFFF,
                z: 0,
                graphic: 0,
            },
        ));

        assert!(
            world.get::<HousePlacementPreview>(player_entity).is_none(),
            "取消游標應移除放置預覽"
        );
        assert_eq!(
            world.get::<Item>(deed_entity).map(|item| item.amount),
            Some(1),
            "取消不應消耗地契"
        );
    }

    #[test]
    fn house_deed_double_click_in_guardzone_is_rejected_without_preview() {
        let (mut world, sender) = housing_setup();
        let (sid, mut out_rx) = join(&mut world, &sender, 0x123, 30, 30);
        let player_entity = player_entity_of(&world, 0x123);
        let (deed_entity, deed_serial) = spawn_house_deed(&mut world, player_entity, 0x015E, None);
        let _ = drain_packets(&mut out_rx);

        // 以守衛區覆寫區域註冊表
        let mut registry = RegionRegistry::new();
        registry
            .register(
                RegionDefinition::new(
                    RegionId::new("guard_zone").expect("區域 ID 應合法"),
                    "Guard Zone Test",
                    RegionMapFacet::Felucca,
                    RegionKind::GuardZone,
                    10,
                    vec![MapBounds::new(0, 0, 63, 63).expect("區域框應合法")],
                    RegionRules::default_for_kind(RegionKind::GuardZone),
                )
                .expect("區域定義應合法"),
            )
            .expect("區域註冊應成功");
        world.insert_resource(RegionRegistryResource(registry));

        handle_use_item(&mut world, sid, 0x123, deed_serial);
        let packets = drain_packets(&mut out_rx);

        assert!(
            !packets
                .iter()
                .any(|p| matches!(p, UoPacket::HousePlacementView { .. })),
            "禁建區不應下發放置視圖，實際封包：{packets:?}"
        );
        assert!(
            !packets
                .iter()
                .any(|p| matches!(p, UoPacket::TargetRequest { .. })),
            "禁建區不應下發目標游標，實際封包：{packets:?}"
        );
        assert!(
            world.get::<HousePlacementPreview>(player_entity).is_none(),
            "禁建區雙擊不應留下放置預覽"
        );
        assert_eq!(
            world.get::<Item>(deed_entity).map(|item| item.amount),
            Some(1),
            "安全拒絕後應保留地契"
        );
    }

    #[test]
    fn test_roll_monster_loot_returns_non_empty_without_panic() {
        assert!(!roll_monster_loot("orc").is_empty());
        assert!(!roll_monster_loot("skeleton").is_empty());
        assert!(!roll_monster_loot("dragon").is_empty());
        assert!(!roll_monster_loot("beast").is_empty());
        assert!(!roll_monster_loot("generic").is_empty());
        // 未知類型也應回傳少量金幣，絕不 panic。
        assert!(!roll_monster_loot("unknown_creature").is_empty());
        assert!(!roll_monster_loot("").is_empty());
    }

    #[test]
    fn test_roll_creature_loot_varies_across_deaths() {
        let mut results = std::collections::HashSet::new();
        let mut gold_amounts = std::collections::HashSet::new();
        for _ in 0..40 {
            let drops = roll_creature_loot("bandit_npc", 0x0190);
            assert!(!drops.is_empty());
            if let Some((_, amount)) = drops.iter().find(|(id, _)| *id == ITEM_ID_GOLD) {
                gold_amounts.insert(*amount);
            }
            results.insert(drops);
        }
        assert!(
            gold_amounts.len() > 1,
            "未知怪物重複死亡的金幣數量不應恆為固定值: {:?}",
            gold_amounts
        );
        assert!(
            results.len() > 1,
            "未知怪物重複死亡的掉落集合應有隨機變化"
        );
    }

    #[test]
    fn test_loot_item_name_0x0f61_is_longsword() {
        assert_eq!(loot_item_name(0x0F61), "長劍");
        assert_ne!(loot_item_name(0x0F61), "火把");
    }

    #[test]
    fn test_loot_pack_skeleton_pool_contains_longsword_0x0f61() {
        let pack = select_loot_pack("skeleton", 0);
        let has_longsword = pack
            .entries
            .iter()
            .flat_map(|entry| entry.items.iter())
            .any(|item| item.item_id == 0x0F61);
        assert!(has_longsword, "skeleton 所選 LootPack 的物品池應包含長劍 0x0F61");
    }

    #[test]
    fn test_roll_loot_pack_chance_bounds() {
        let mut rng = rand::thread_rng();
        let always_pack = LootPack {
            entries: &[LootPackEntry {
                chance: 10000,
                items: &[LootPackItem {
                    item_id: ITEM_ID_GOLD,
                    min: 5,
                    max: 5,
                }],
            }],
        };
        let never_pack = LootPack {
            entries: &[LootPackEntry {
                chance: 0,
                items: &[LootPackItem {
                    item_id: ITEM_ID_GOLD,
                    min: 5,
                    max: 5,
                }],
            }],
        };

        for _ in 0..200 {
            let always_drops = roll_loot_pack(&always_pack, &mut rng);
            assert_eq!(always_drops, vec![(ITEM_ID_GOLD, 5)]);

            let never_drops = roll_loot_pack(&never_pack, &mut rng);
            assert!(never_drops.is_empty());
        }
    }

    #[test]
    fn test_all_default_loot_packs_always_non_empty() {
        let mut rng = rand::thread_rng();
        let packs = [
            &LOOT_PACK_POOR,
            &LOOT_PACK_ANIMAL_POOR,
            &LOOT_PACK_MEAGER,
            &LOOT_PACK_AVERAGE,
            &LOOT_PACK_RICH,
            &LOOT_PACK_ULTRA_RICH,
        ];
        for pack in packs {
            for _ in 0..30 {
                let drops = roll_loot_pack(pack, &mut rng);
                assert!(!drops.is_empty(), "LootPack 抽取結果不應為空");
                assert!(
                    drops.iter().all(|(_, amount)| *amount > 0),
                    "LootPack 抽取結果數量應大於 0: {:?}",
                    drops
                );
            }
        }
    }

    #[test]
    fn test_loot_pack_animal_poor_excludes_gold_and_keeps_animal_resources() {
        let pool_ids: Vec<u16> = LOOT_PACK_ANIMAL_POOR
            .entries
            .iter()
            .flat_map(|entry| entry.items.iter().map(|item| item.item_id))
            .collect();
        assert!(
            !pool_ids.contains(&ITEM_ID_GOLD),
            "LOOT_PACK_ANIMAL_POOR 不應包含金幣"
        );
        for expected in [ITEM_ID_RAW_MEAT, ITEM_ID_HIDES, ITEM_ID_FEATHER, ITEM_ID_WOOL] {
            assert!(
                pool_ids.contains(&expected),
                "LOOT_PACK_ANIMAL_POOR 應保留動物資源 0x{:04X}",
                expected
            );
        }

        let mut rng = rand::thread_rng();
        for _ in 0..50 {
            let drops = roll_loot_pack(&LOOT_PACK_ANIMAL_POOR, &mut rng);
            assert!(
                drops.iter().all(|(id, _)| *id != ITEM_ID_GOLD),
                "動物掉落不應出現金幣: {:?}",
                drops
            );
        }
    }

    #[test]
    fn double_click_spellbook_sends_open_and_unlocked_spell_mask() {
        let (mut world, sender) = setup();
        let player_serial = 0x0000_0099;
        let (sid, mut out_rx) = join(&mut world, &sender, player_serial, 100, 100);
        let _ = drain_packets(&mut out_rx);

        let mut magery_book = SpellbookComponent::new(SpellbookType::Magery);
        magery_book.unlock_spell(1);
        magery_book.unlock_spell(4);
        magery_book.unlock_spell(64);
        let magery_entity = world
            .spawn((
                Item {
                    item_id: SpellbookType::Magery.item_id(),
                    amount: 1,
                    ..Item::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                magery_book,
            ))
            .id();
        let magery_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(magery_entity);

        handle_use_item(&mut world, sid, player_serial, magery_serial);
        let packets = drain_packets(&mut out_rx);
        assert!(packets.iter().any(|p| matches!(
            p,
            UoPacket::ContainerOpen {
                serial,
                gump_id: 0xFFFF
            } if *serial == magery_serial
        )));
        let content_mask = packets.into_iter().find_map(|p| match p {
            UoPacket::SpellbookContent {
                book_serial,
                item_id,
                scroll_offset,
                content,
            } if book_serial == magery_serial => {
                assert_eq!(item_id, SpellbookType::Magery.item_id());
                assert_eq!(scroll_offset, 1);
                Some(u64::from_le_bytes(content))
            }
            _ => None,
        });
        assert_eq!(
            content_mask,
            Some((1u64 << 0) | (1u64 << 3) | (1u64 << 63)),
            "雙擊魔法書應下發正確的 64-bit 已收錄法術遮罩"
        );
    }

    /// 每次主動雙擊法術書只下發「一組」`0x24 gump_id=0xFFFF` ＋ `0xBF 0x1B`。
    ///
    /// ClassicUO 收到 `0x24` 會 Dispose 並重建 `SpellbookGump`（`CreateBook()` 內含
    /// `SetActivePage(1)`），因此同一 Tick 內不得重複下發；`0xBF 0x1B` 亦同（`CreateBook()`）。
    #[test]
    fn spellbook_double_click_sends_exactly_one_gump_and_content_pair() {
        let (mut world, sender) = setup();
        let player_serial = 0x0000_0099;
        let (sid, mut out_rx) = join(&mut world, &sender, player_serial, 100, 100);
        let _ = drain_packets(&mut out_rx);

        let mut magery_book = SpellbookComponent::new(SpellbookType::Magery);
        magery_book.unlock_spell(1);
        let magery_entity = world
            .spawn((
                Item {
                    item_id: SpellbookType::Magery.item_id(),
                    amount: 1,
                    ..Item::default()
                },
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                magery_book,
            ))
            .id();
        let magery_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(magery_entity);

        handle_use_item(&mut world, sid, player_serial, magery_serial);
        let packets = drain_packets(&mut out_rx);
        assert_eq!(
            packets
                .iter()
                .filter(|p| matches!(
                    p,
                    UoPacket::ContainerOpen {
                        serial,
                        gump_id: 0xFFFF
                    } if *serial == magery_serial
                ))
                .count(),
            1,
            "主動雙擊應恰好下發一次 0x24 gump_id=0xFFFF"
        );
        assert_eq!(
            packets
                .iter()
                .filter(|p| matches!(p, UoPacket::SpellbookContent { book_serial, .. } if *book_serial == magery_serial))
                .count(),
            1,
            "主動雙擊應恰好下發一次 0xBF 0x1B 內容遮罩"
        );
    }

    #[test]
    fn dropping_scroll_on_spellbook_scribes_spell_and_consumes_scroll() {
        let (mut world, sender) = setup();
        let player_serial = 0x0000_00BB;
        let (sid, mut out_rx) = join(&mut world, &sender, player_serial, 100, 100);
        let player = player_entity_of(&world, player_serial);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("玩家應有背包");

        let book_entity = world
            .spawn((
                Item {
                    item_id: SpellbookType::Magery.item_id(),
                    amount: 1,
                    ..Item::default()
                },
                SpellbookComponent::new(SpellbookType::Magery),
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let book_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(book_entity);
        if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
            container.items.push(book_entity);
        }

        let scroll_entity = world
            .spawn((
                Item {
                    item_id: 0x1F2D, // Clumsy 卷軸（spell_id = 1）
                    amount: 1,
                    weight: 0,
                    movable: true,
                    name: "Clumsy Scroll".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let scroll_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(scroll_entity);
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.add_item(scroll_entity, 0);
        }
        if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
            container.items.push(scroll_entity);
        }
        let _ = drain_packets(&mut out_rx);

        handle_lift_item(&mut world, sid, player_serial, scroll_serial, 1);
        handle_drop_item(
            &mut world,
            sid,
            player_serial,
            scroll_serial,
            0,
            0,
            0,
            book_serial,
        );

        let book = world
            .get::<SpellbookComponent>(book_entity)
            .expect("法術書元件應存在");
        assert!(book.has_spell(1), "Clumsy 應被抄錄進法術書");
        assert!(
            world.get_entity(scroll_entity).is_err(),
            "抄錄成功後卷軸應被消耗"
        );

        let updated_mask = drain_packets(&mut out_rx)
            .into_iter()
            .find_map(|packet| match packet {
                UoPacket::SpellbookContent {
                    book_serial: serial,
                    content,
                    ..
                } if serial == book_serial => Some(u64::from_le_bytes(content)),
                _ => None,
            });
        assert_eq!(
            updated_mask.map(|mask| mask & 1),
            Some(1),
            "抄錄後應重新下發含 Clumsy 位元的內容遮罩"
        );
    }

    #[test]
    fn dropping_recall_and_gate_scroll_on_runebook_charges_it() {
        let (mut world, sender) = setup();
        let player_serial = 0x0000_00BC;
        let (sid, mut out_rx) = join(&mut world, &sender, player_serial, 100, 100);
        let player = player_entity_of(&world, player_serial);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("玩家應有背包");

        let book_entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_RUNEBOOK,
                    amount: 1,
                    durability: 0,
                    max_durability: 10,
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let book_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(book_entity);
        if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
            container.items.push(book_entity);
        }

        let spawn_scroll = |world: &mut World, item_id: u16| {
            let ent = world
                .spawn((
                    Item {
                        item_id,
                        amount: 1,
                        weight: 0,
                        movable: true,
                        ..Item::default()
                    },
                    ItemLocation::Backpack { owner: player },
                ))
                .id();
            if let Some(mut inv) = world.get_mut::<Inventory>(player) {
                inv.add_item(ent, 0);
            }
            if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
                container.items.push(ent);
            }
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity(ent)
        };

        let recall_serial = spawn_scroll(&mut world, 0x1F4C);
        let gate_serial = spawn_scroll(&mut world, 0x1F60);
        let _ = drain_packets(&mut out_rx);

        for scroll_serial in [recall_serial, gate_serial] {
            handle_lift_item(&mut world, sid, player_serial, scroll_serial, 1);
            handle_drop_item(
                &mut world,
                sid,
                player_serial,
                scroll_serial,
                0,
                0,
                0,
                book_serial,
            );
        }

        let book = world.get::<Item>(book_entity).expect("符文書應存在");
        assert_eq!(book.durability, 2, "Recall 與 Gate Travel 卷軸都應各充能 1");
        assert_eq!(book.max_durability, 10);
        assert!(
            world.get::<SpellbookComponent>(book_entity).is_none(),
            "充能路徑不應把符文書變成法術書"
        );
    }

    #[test]
    fn test_spawn_corpse_creates_container_with_loot() {
        let (mut world, _sender) = setup();
        let owner = world.spawn_empty().id();
        let position = Vec3::new(100.0, 100.0, 0.0);
        let corpse =
            spawn_corpse(&mut world, position, 0, owner, "orc").expect("spawn_corpse 應成功");

        assert!(world.get::<Corpse>(corpse).is_some());
        let corpse_c = world.get::<Corpse>(corpse).unwrap();
        assert_eq!(corpse_c.monster_type, "orc");
        assert!(!corpse_c.carved);
        assert!(!corpse_c.looted);

        let container = world.get::<Container>(corpse).expect("屍體應掛 Container");
        assert!(!container.items.is_empty(), "屍體容器應含戰利品");
        assert!(
            world
                .get::<ItemLocation>(corpse)
                .is_some_and(|l| matches!(l, ItemLocation::Ground))
        );
        assert!(world.get::<NetworkSerial>(corpse).is_some());
    }

    #[test]
    fn test_player_death_spawns_corpse_and_transfers_non_blessed_items() {
        use crate::core::ecs::components::LootType;

        let (mut world, _sender) = setup();
        world.init_resource::<Messages<EntityDiedEvent>>();

        let death_pos = Vec3::new(150.0, 220.0, 5.0);
        let backpack = world.spawn(Container::default()).id();

        let regular_sword = world
            .spawn((
                Item {
                    item_id: 0x0F52,
                    name: "Ordinary Dagger".to_string(),
                    weight: 2,
                    loot_type: LootType::Regular,
                    ..Item::default()
                },
                ItemLocation::Ground,
            ))
            .id();
        let blessed_robe = world
            .spawn((
                Item {
                    item_id: ITEM_ID_ROBE,
                    name: "Blessed Robe".to_string(),
                    weight: 3,
                    loot_type: LootType::Blessed,
                    ..Item::default()
                },
                ItemLocation::Ground,
            ))
            .id();
        let newbied_shirt = world
            .spawn((
                Item {
                    item_id: ITEM_ID_SHIRT,
                    name: "Newbied Shirt".to_string(),
                    weight: 1,
                    loot_type: LootType::Newbied,
                    ..Item::default()
                },
                ItemLocation::Ground,
            ))
            .id();

        let gold = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    name: "Gold Coin".to_string(),
                    amount: 50,
                    weight: 1,
                    loot_type: LootType::Regular,
                    ..Item::default()
                },
                ContainerPosition { x: 10, y: 10 },
            ))
            .id();
        let blessed_rune = world
            .spawn((
                Item {
                    item_id: ITEM_ID_RECALL_RUNE,
                    name: "Blessed Rune".to_string(),
                    weight: 1,
                    loot_type: LootType::Blessed,
                    ..Item::default()
                },
                ContainerPosition { x: 20, y: 20 },
            ))
            .id();
        let quest_scroll = world
            .spawn((
                Item {
                    item_id: 0x0E34,
                    name: "Quest Scroll".to_string(),
                    weight: 1,
                    quest_item: true,
                    ..Item::default()
                },
                ContainerPosition { x: 30, y: 30 },
            ))
            .id();

        let player = world
            .spawn((
                Player::new("acc_dead", "DeadHero", 0x0000_5555),
                CombatStats {
                    hit_points: 0,
                    ..CombatStats::default()
                },
                Transform::new(death_pos, 1, 3),
                UoAppearance::default(),
                PlayerEquipment {
                    backpack_entity: Some(backpack),
                    backpack_serial: 0x4000_0001,
                    layers: vec![
                        (layer::BACKPACK, backpack),
                        (layer::ONE_HANDED, regular_sword),
                        (layer::OUTER_TORSO, blessed_robe),
                        (layer::SHIRT, newbied_shirt),
                    ],
                },
            ))
            .id();

        world
            .entity_mut(regular_sword)
            .insert(ItemLocation::Equipped {
                owner: player,
                layer: layer::ONE_HANDED,
            });
        world
            .entity_mut(blessed_robe)
            .insert(ItemLocation::Equipped {
                owner: player,
                layer: layer::OUTER_TORSO,
            });
        world
            .entity_mut(newbied_shirt)
            .insert(ItemLocation::Equipped {
                owner: player,
                layer: layer::SHIRT,
            });

        for (item_entity, weight) in [(gold, 1), (blessed_rune, 1), (quest_scroll, 1)] {
            world
                .entity_mut(item_entity)
                .insert(ItemLocation::Backpack { owner: player });
            let mut bp = world.get_mut::<Container>(backpack).unwrap();
            assert!(bp.add_item(item_entity, weight));
        }

        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: player,
                killer: None,
                timestamp: Instant::now(),
            });

        let mut schedule = Schedule::default();
        schedule.add_systems((player_corpse_death_system, corpse_death_system));
        schedule.run(&mut world);

        // 僅生成 1 個玩家屍體，且位置與原座標一致
        let mut corpse_q = world.query::<(Entity, &Corpse, &Container, &Transform, &Item)>();
        let corpses: Vec<_> = corpse_q.iter(&world).collect();
        assert_eq!(corpses.len(), 1, "玩家死亡應僅生成一個屍體容器");
        let (corpse_entity, corpse, corpse_container, corpse_tf, corpse_item) = corpses[0];
        assert_eq!(corpse.owner, player);
        assert_eq!(corpse_item.item_id, ITEM_ID_CORPSE);
        assert_eq!(corpse_tf.position, death_pos);
        assert_eq!(corpse_tf.map_id, 1);
        assert_eq!(corpse.decay_seconds, DEFAULT_PLAYER_CORPSE_DECAY_SECONDS);

        // 屍體應包含普通劍與金幣，不包含祝福／新手／任務物品
        assert_eq!(corpse_container.items.len(), 2);
        assert!(corpse_container.items.contains(&regular_sword));
        assert!(corpse_container.items.contains(&gold));
        assert_eq!(
            world.get::<ItemLocation>(regular_sword).copied(),
            Some(ItemLocation::Corpse {
                corpse: corpse_entity
            })
        );
        assert_eq!(
            world.get::<ItemLocation>(gold).copied(),
            Some(ItemLocation::Corpse {
                corpse: corpse_entity
            })
        );

        // 玩家身上裝備應僅保留背包層、祝福長袍與新手襯衫
        let eq = world.get::<PlayerEquipment>(player).unwrap();
        assert_eq!(eq.layers.len(), 3);
        assert!(eq.layers.iter().any(|&(_, e)| e == backpack));
        assert!(eq.layers.iter().any(|&(_, e)| e == blessed_robe));
        assert!(eq.layers.iter().any(|&(_, e)| e == newbied_shirt));
        assert!(!eq.layers.iter().any(|&(_, e)| e == regular_sword));

        // 玩家背包應僅保留祝福符石與任務卷軸，金幣不再殘留（物品總數 5 件守恆）
        let bp = world.get::<Container>(backpack).unwrap();
        assert_eq!(bp.items.len(), 2);
        assert!(bp.items.contains(&blessed_rune));
        assert!(bp.items.contains(&quest_scroll));
        assert!(!bp.items.contains(&gold));
        assert_eq!(bp.current_weight, 2);
    }

    #[test]
    fn test_player_death_does_not_spawn_duplicate_corpse_across_ticks() {
        let (mut world, _sender) = setup();
        world.init_resource::<Messages<EntityDiedEvent>>();

        let backpack = world.spawn(Container::default()).id();
        let player = world
            .spawn((
                Player::new("acc_dup", "DupHero", 0x0000_6666),
                CombatStats {
                    hit_points: 0,
                    ..CombatStats::default()
                },
                Transform::new(Vec3::new(10.0, 20.0, 0.0), 0, 0),
                PlayerEquipment {
                    backpack_entity: Some(backpack),
                    backpack_serial: 0x4000_0002,
                    layers: vec![(layer::BACKPACK, backpack)],
                },
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(player_corpse_death_system);
        schedule.run(&mut world);
        schedule.run(&mut world);

        let mut corpse_q = world.query::<&Corpse>();
        let count = corpse_q.iter(&world).filter(|c| c.owner == player).count();
        assert_eq!(count, 1, "同一死亡週期不得重複生成屍體");
    }

    #[test]
    fn test_dead_player_relogin_does_not_spawn_extra_corpse() {
        use crate::core::ecs::systems::death::player_death_transition_system;
        use crate::core::network_bridge::PlayerInitProfile;

        let (mut world, sender) = setup();
        world.init_resource::<Messages<EntityDiedEvent>>();

        let (sid1, mut rx1) = join(&mut world, &sender, 0x91, 100, 100);
        drain_packets(&mut rx1);
        let player1 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid1)
            .and_then(|entry| entry.ecs_entity)
            .expect("首次登入應建立玩家實體");

        // 第一次死亡：應生成 1 具屍體。
        if let Some(mut stats) = world.get_mut::<CombatStats>(player1) {
            stats.hit_points = 0;
        }
        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: player1,
                killer: None,
                timestamp: Instant::now(),
            });
        let mut death_schedule = Schedule::default();
        death_schedule.add_systems((player_death_transition_system, player_corpse_death_system));
        death_schedule.run(&mut world);

        let count_corpses = |world: &mut World| {
            let mut query = world.query::<&Corpse>();
            query.iter(world).count()
        };
        assert_eq!(count_corpses(&mut world), 1, "死亡時應生成一具屍體");

        // 靈魂狀態登出後以 0 生命值重登：不得再次生成屍體。
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionDisconnected {
                session_id: sid1,
                account: Some("acc145".to_string()),
                player_serial: Some(0x91),
                player_entity_id: Some(0x91),
                persist_reply: None,
            },
        );

        let sid2 = sender.allocate_session_id();
        let (out_tx2, mut rx2) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: out_tx2,
            },
        );
        let relog_profile = PlayerInitProfile {
            hit_points: 0,
            items: Some(PersistedPlayerItems::default()),
            ..PlayerInitProfile::default()
        };
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "acc145".to_string(),
                character_name: "P145".to_string(),
                player_serial: 0x91,
                player_entity_id: 0x91,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(relog_profile),
            },
        );
        drain_packets(&mut rx2);

        let relog_player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid2)
            .and_then(|entry| entry.ecs_entity)
            .expect("重登應建立玩家實體");
        assert!(
            world.get::<CorpseSpawnedOnDeath>(relog_player).is_some(),
            "以靈魂狀態重登時應保留已生成屍體標記"
        );

        death_schedule.run(&mut world);
        assert_eq!(count_corpses(&mut world), 1, "靈魂狀態重登不應額外生成屍體");
    }

    #[test]
    fn test_player_corpse_decay_despawns_corpse_and_contained_items() {
        use crate::core::ecs::components::LootType;

        let (mut world, _sender) = setup();
        world.init_resource::<Messages<EntityDiedEvent>>();

        let backpack = world.spawn(Container::default()).id();
        let drop_item = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 10,
                    weight: 1,
                    loot_type: LootType::Regular,
                    ..Item::default()
                },
                ContainerPosition { x: 0, y: 0 },
            ))
            .id();
        let blessed_item = world
            .spawn((
                Item {
                    item_id: ITEM_ID_ROBE,
                    weight: 2,
                    loot_type: LootType::Blessed,
                    ..Item::default()
                },
                ContainerPosition { x: 5, y: 5 },
            ))
            .id();

        let player = world
            .spawn((
                Player::new("acc_decay", "DecayHero", 0x0000_7777),
                CombatStats {
                    hit_points: 0,
                    ..CombatStats::default()
                },
                Transform::new(Vec3::new(50.0, 60.0, 0.0), 0, 0),
                PlayerEquipment {
                    backpack_entity: Some(backpack),
                    backpack_serial: 0x4000_0003,
                    layers: vec![(layer::BACKPACK, backpack)],
                },
            ))
            .id();

        world
            .entity_mut(drop_item)
            .insert(ItemLocation::Backpack { owner: player });
        world
            .entity_mut(blessed_item)
            .insert(ItemLocation::Backpack { owner: player });
        {
            let mut bp = world.get_mut::<Container>(backpack).unwrap();
            assert!(bp.add_item(drop_item, 1));
            assert!(bp.add_item(blessed_item, 2));
        }

        let mut schedule = Schedule::default();
        schedule.add_systems((player_corpse_death_system, corpse_decay_system).chain());
        schedule.run(&mut world);

        let corpse_entity = {
            let mut q = world.query::<(Entity, &Corpse)>();
            q.iter(&world).next().map(|(e, _)| e).expect("應已生成屍體")
        };

        // 模擬腐化時間到期
        world
            .get_mut::<Corpse>(corpse_entity)
            .unwrap()
            .decay_seconds = 0.0;
        schedule.run(&mut world);

        assert!(
            world.get_entity(corpse_entity).is_err(),
            "腐化到期後屍體實體應被清理"
        );
        assert!(
            world.get_entity(drop_item).is_err(),
            "腐化到期後屍體內未拾取物品應一併被清理"
        );
        assert!(
            world.get_entity(blessed_item).is_ok(),
            "留在玩家背包中的祝福物品不得被誤刪"
        );
    }

    #[test]
    fn test_carve_corpse_adds_skin_and_meat() {
        let (mut world, _sender) = setup();
        let owner = world.spawn_empty().id();
        let position = Vec3::new(100.0, 100.0, 0.0);
        let corpse =
            spawn_corpse(&mut world, position, 0, owner, "beast").expect("spawn_corpse 應成功");

        // 將屍體移到玩家腳邊並讓玩家可及
        let player = world.spawn_empty().id();
        let player_pos = Vec3::new(100.0, 100.0, 0.0);
        world
            .entity_mut(player)
            .insert(Transform::new(player_pos, 0, 0));

        let before = world
            .get::<Container>(corpse)
            .map(|c| c.items.len())
            .unwrap_or(0);

        let result = carve_corpse(&mut world, corpse, player);
        assert!(result.is_ok(), "剝皮應成功: {:?}", result.err());

        let corpse_c = world.get::<Corpse>(corpse).unwrap();
        assert!(corpse_c.carved);
        let container = world.get::<Container>(corpse).expect("屍體應有容器");
        assert_eq!(container.items.len(), before + 2, "剝皮應加入皮與肉");
    }

    fn herb() -> Item {
        Item {
            item_id: 0x0F85,
            weight: 1,
            name: "herb".to_string(),
            ..Item::default()
        }
    }

    fn send(sender: &NetToEcsSender, world: &mut World, cmd: NetToEcsCommand) {
        sender.try_send(cmd).expect("命令應成功送出");
        process_network_commands_in_world(world);
    }

    fn lift(
        sender: &NetToEcsSender,
        world: &mut World,
        sid: SessionId,
        p: u32,
        item: u32,
        amount: u16,
    ) {
        send(
            sender,
            world,
            NetToEcsCommand::PlayerLiftItem {
                session_id: sid,
                player_serial: p,
                item_serial: item,
                amount,
            },
        );
    }

    fn drop_to(
        sender: &NetToEcsSender,
        world: &mut World,
        sid: SessionId,
        p: u32,
        item: u32,
        container: u32,
    ) {
        drop_at(sender, world, sid, p, item, 0, 0, container);
    }

    #[allow(clippy::too_many_arguments)]
    fn drop_at(
        sender: &NetToEcsSender,
        world: &mut World,
        sid: SessionId,
        p: u32,
        item: u32,
        x: u16,
        y: u16,
        container: u32,
    ) {
        let _ = sender.try_send(NetToEcsCommand::PlayerDropItem {
            session_id: sid,
            player_serial: p,
            item_serial: item,
            x,
            y,
            z: 0,
            container,
        });
        process_network_commands_in_world(world);
    }

    #[test]
    fn test_pickup_into_backpack_emits_quest_events_and_packets() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x10, 100, 100);
        let (_, mut far_rx) = join(&mut world, &sender, 0x11, 105, 100);
        drain_packets(&mut rx);
        drain_packets(&mut far_rx);

        let (_, item_serial) =
            spawn_ground_item(&mut world, herb(), 101, 100, 0, 0).expect("應能生成物品");
        drain_packets(&mut rx);
        drain_packets(&mut far_rx);

        lift(&sender, &mut world, sid, 0x10, item_serial, 1);
        let watcher = drain_packets(&mut far_rx);
        assert!(
            watcher
                .iter()
                .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == item_serial))
        );

        drop_to(
            &sender,
            &mut world,
            sid,
            0x10,
            item_serial,
            backpack_serial(0x10),
        );
        let mine = drain_packets(&mut rx);
        assert!(
            mine.iter()
                .any(|p| matches!(p, UoPacket::AddToContainer(i) if i.serial == item_serial))
        );

        let detailed = world.resource::<Messages<DetailedItemPickedUpEvent>>();
        let mut cursor = detailed.get_cursor();
        let events: Vec<_> = cursor.read(detailed).collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].item_id, 0x0F85);
        assert_eq!(events[0].quantity, 1);
    }

    #[test]
    fn test_lift_out_of_range_is_rejected() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x20, 100, 100);
        drain_packets(&mut rx);
        let (_, serial) =
            spawn_ground_item(&mut world, herb(), 110, 100, 0, 0).expect("應能生成物品");
        drain_packets(&mut rx);

        lift(&sender, &mut world, sid, 0x20, serial, 1);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(
            |p| matches!(p, UoPacket::LiftReject { reason } if *reason == reject::OUT_OF_RANGE)
        ));
    }

    #[test]
    fn test_drop_on_ground_and_bounce_for_unknown_container() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x30, 100, 100);
        drain_packets(&mut rx);
        let (entity, serial) =
            spawn_ground_item(&mut world, herb(), 101, 100, 0, 0).expect("應能生成物品");
        drain_packets(&mut rx);

        lift(&sender, &mut world, sid, 0x30, serial, 1);
        drop_to(&sender, &mut world, sid, 0x30, serial, 0x1234_5678);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert_eq!(
            world.get::<ItemLocation>(entity),
            Some(&ItemLocation::Ground)
        );

        lift(&sender, &mut world, sid, 0x30, serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerDropItem {
                session_id: sid,
                player_serial: 0x30,
                item_serial: serial,
                x: 100,
                y: 101,
                z: 0,
                container: DROP_TO_GROUND,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter()
                .any(|p| matches!(p, UoPacket::WorldItem { y: 101, .. }))
        );
        assert_eq!(
            world.get::<ItemLocation>(entity),
            Some(&ItemLocation::Ground)
        );
    }

    #[test]
    fn test_stack_split_and_double_click_event() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x40, 100, 100);
        drain_packets(&mut rx);
        let stack = Item {
            amount: 10,
            stackable: true,
            ..herb()
        };
        let (entity, serial) =
            spawn_ground_item(&mut world, stack, 100, 101, 0, 0).expect("應能生成物品");
        drain_packets(&mut rx);

        lift(&sender, &mut world, sid, 0x40, serial, 4);
        assert_eq!(
            world.get::<Item>(entity).map(|i| i.amount),
            Some(4),
            "來源實體留在游標並改為拆分數量"
        );
        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("玩家實體");
        let carried = world
            .get::<CarriedItem>(player)
            .copied()
            .expect("應有游標物品");
        assert_eq!(carried.item, entity, "游標應沿用來源 serial");
        assert!(
            world
                .query::<(&Item, &ItemLocation)>()
                .iter(&world)
                .any(|(item, loc)| item.item_id == 0x0F85
                    && matches!(loc, ItemLocation::Ground)
                    && item.amount == 6),
            "地面應留下新實體的 6 個剩餘堆疊"
        );

        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x40,
                item_serial: serial,
            },
        );
        let used = world.resource::<Messages<ItemUsedEvent>>();
        let mut cursor = used.get_cursor();
        assert_eq!(cursor.read(used).count(), 1);
    }

    /// 依 ItemID/Hue 於玩家背包中定位測試堆疊實體與序列號
    fn locate_backpack_stack(world: &World, player: Entity, item_id: u16, hue: u16) -> (Entity, u32) {
        let entity = world
            .get::<Inventory>(player)
            .and_then(|inv| {
                inv.items.iter().copied().find(|&e| {
                    world
                        .get::<Item>(e)
                        .is_some_and(|i| i.item_id == item_id && i.color == hue)
                })
            })
            .expect("應能定位背包測試堆疊");
        let serial = world
            .resource::<EntityMappingManager>()
            .get_serial(entity)
            .expect("測試堆疊應已註冊序列號");
        (entity, serial)
    }

    /// 依 `amount` 定位背包內測試堆疊並取回序列號
    #[cfg(test)]
    fn locate_by_amount(world: &World, player: Entity, amount: u16) -> (Entity, u32) {
        let entity = world
            .get::<Inventory>(player)
            .and_then(|inv| {
                inv.items
                    .iter()
                    .copied()
                    .find(|&e| world.get::<Item>(e).is_some_and(|i| i.amount == amount))
            })
            .expect("應能依數量定位背包堆疊");
        let serial = world
            .resource::<EntityMappingManager>()
            .get_serial(entity)
            .expect("測試堆疊應已註冊序列號");
        (entity, serial)
    }

    /// 依 `color` + `amount` 精確定位背包內測試堆疊（避開 `join` 附帶的新手道具）
    fn locate_by_color_amount(
        world: &World,
        player: Entity,
        color: u16,
        amount: u16,
    ) -> (Entity, u32) {
        let entity = world
            .get::<Inventory>(player)
            .and_then(|inv| {
                inv.items.iter().copied().find(|&e| {
                    world
                        .get::<Item>(e)
                        .is_some_and(|i| i.color == color && i.amount == amount)
                })
            })
            .expect("應能依色碼與數量定位背包堆疊");
        let serial = world
            .resource::<EntityMappingManager>()
            .get_serial(entity)
            .expect("測試堆疊應已註冊序列號");
        (entity, serial)
    }

    /// 依 `color` 定位背包內測試物品並取回序列號
    fn locate_by_color(world: &World, player: Entity, color: u16) -> (Entity, u32) {        let entity = world
            .get::<Inventory>(player)
            .and_then(|inv| {
                inv.items
                    .iter()
                    .copied()
                    .find(|&e| world.get::<Item>(e).is_some_and(|i| i.color == color))
            })
            .expect("應能依色碼定位背包物品");
        let serial = world
            .resource::<EntityMappingManager>()
            .get_serial(entity)
            .expect("測試物品應已註冊序列號");
        (entity, serial)
    }

    fn test_herb_stack(amount: u16, weight: u16) -> Item {        Item {
            item_id: 0x0F85,
            amount,
            weight,
            color: 0x1234,
            stackable: true,
            name: "herb".to_string(),
            ..Item::default()
        }
    }

    /// 0x07 拆分（ClassicUO/ServUO 語意）：來源實體留在游標（原 serial、指定數量），
    /// 另建剩餘堆疊留在背包並以 0x25/0xDC 刷新；丟回背包後自動合併回 100。
    #[test]
    fn test_lift_split_backpack_stack_100_into_50_and_drop_merge_back() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x60, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x60);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        // 測試堆疊總重 100：放寬背包重量上限避免被 `can_add` 拒絕回收
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x60,
            test_herb_stack(100, 100),
            None,
        );
        let (stack_entity, stack_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        let weight_before = world
            .get::<Inventory>(player)
            .map(|i| i.current_weight)
            .unwrap_or(0);

        // 100 拆 50：來源實體留在游標（50），剩餘 50 建新實體留在背包
        lift(&sender, &mut world, sid, 0x60, stack_serial, 50);
        let carried = world.get::<CarriedItem>(player).copied().expect("應有游標物品");
        assert_eq!(carried.item, stack_entity, "游標應沿用來源實體與 serial");
        let piece = world.get::<Item>(carried.item).expect("來源實體應有 Item");
        assert_eq!(piece.amount, 50, "游標數量應為拆分數");
        assert_eq!(piece.weight, 50, "游標權重應同步換算");

        let (remainder_entity, remainder_serial) =
            locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        assert_ne!(remainder_entity, stack_entity, "剩餘堆疊應為新實體");
        assert_eq!(
            world.get::<Item>(remainder_entity).map(|i| i.amount),
            Some(50),
            "剩餘堆疊應保留 50"
        );
        assert_eq!(
            world.get::<Item>(remainder_entity).map(|i| i.weight),
            Some(50)
        );

        // 負重同步：游標上的 50 已自背包扣除
        assert_eq!(
            weight_before
                - world
                    .get::<Inventory>(player)
                    .map(|i| i.current_weight)
                    .unwrap_or(0),
            50
        );

        // 客戶端刷新：剩餘堆疊 0x25 AddToContainer（新 serial）與 0xDC OplInfo
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == remainder_serial && info.amount == 50
            )),
            "拆分後應以新 serial 重送剩餘堆疊 0x25: {:?}",
            out
        );
        assert!(
            out.iter().any(
                |p| matches!(p, UoPacket::OplInfo { serial, .. } if *serial == remainder_serial)
            ),
            "拆分後應附上 0xDC OPL 屬性刷新"
        );

        // 客戶端仍以來源 serial 放下：應合併進剩餘堆疊（0x1D 刪來源 + 0x25 刷新 100）
        drop_to(
            &sender,
            &mut world,
            sid,
            0x60,
            stack_serial,
            backpack_serial(0x60),
        );
        assert_eq!(
            world.get::<Item>(remainder_entity).map(|i| i.amount),
            Some(100),
            "丟回背包應自動合併回 100"
        );
        assert!(
            !world.entities().contains(stack_entity),
            "併入後游標來源實體應已移除"
        );
        assert!(world.get::<CarriedItem>(player).is_none());
        assert_eq!(
            world
                .get::<Inventory>(player)
                .map(|i| i.current_weight)
                .unwrap_or(0),
            weight_before,
            "合併後負重應回復原值"
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::DeleteObject { serial } if *serial == stack_serial
            )),
            "應發送 0x1D 移除多餘實體"
        );
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == remainder_serial && info.amount == 100
            )),
            "應刷新既有堆疊數量至 100"
        );

        // 無效數量（0）：應以 0x27 回彈且不留游標物品
        lift(&sender, &mut world, sid, 0x60, remainder_serial, 0);
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::LiftReject { reason } if *reason == reject::CANNOT_LIFT
            )),
            "數量無效應以 0x27 回彈"
        );
        assert!(world.get::<CarriedItem>(player).is_none());
    }

    /// 屍體戰利品金幣：`apply_corpse_loot_system` 生成的金幣必須可堆疊，且權重逐枚對齊數量。
    #[test]
    fn test_corpse_loot_gold_stackable_and_weight_per_coin() {
        let (mut world, _sender) = setup();
        let corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    amount: 1,
                    weight: 0,
                    name: "corpse".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Container::default(),
                PendingLoot(vec![(ITEM_ID_GOLD, 100)]),
                ItemLocation::Ground,
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(apply_corpse_loot_system);
        schedule.run(&mut world);

        let container = world.get::<Container>(corpse).expect("屍體應掛 Container");
        assert_eq!(container.items.len(), 1, "應生成一疊金幣戰利品");
        let gold = world
            .get::<Item>(container.items[0])
            .expect("戰利品應有 Item");
        assert!(gold.stackable, "屍體金幣必須可堆疊");
        assert_eq!(gold.amount, 100);
        assert_eq!(
            gold.weight,
            gold_stack_weight(100),
            "金幣權重應依 0.02/枚無條件進位換算"
        );
    }

    #[test]
    fn test_gold_stack_weight_calculation_and_small_split() {
        assert_eq!(gold_stack_weight(0), 0);
        assert_eq!(gold_stack_weight(1), 1);
        assert_eq!(gold_stack_weight(50), 1);
        assert_eq!(gold_stack_weight(51), 2);
        assert_eq!(gold_stack_weight(100), 2);
        assert_eq!(gold_stack_weight(60_000), 1200);
        assert_eq!(gold_stack_weight(u16::MAX), 1311);

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x72, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x72);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x72,
            Item {
                item_id: ITEM_ID_GOLD,
                amount: 10,
                weight: gold_stack_weight(10),
                color: 0x1235,
                movable: true,
                stackable: true,
                name: "Gold".to_string(),
                ..Item::default()
            },
            None,
        );
        let (stack_entity, stack_serial) = locate_backpack_stack(&world, player, ITEM_ID_GOLD, 0x1235);
        lift(&sender, &mut world, sid, 0x72, stack_serial, 5);
        let piece = world.get::<Item>(stack_entity).expect("游標金幣");
        assert_eq!(piece.amount, 5);
        assert_eq!(piece.weight, 1, "小額金幣拆分不得因整數除法歸零");

        let (remainder_entity, _) = locate_backpack_stack(&world, player, ITEM_ID_GOLD, 0x1235);
        let remainder = world.get::<Item>(remainder_entity).expect("剩餘金幣");
        assert_eq!(remainder.amount, 5);
        assert_eq!(remainder.weight, 1, "剩餘小額金幣不得因整數除法歸零");
    }

    /// 新手／贈送道具（未記錄座標）首次拆分：剩餘堆疊應沿用來源在容器中的列舉格位，
    /// 不得被 0x25 刷新回報成 (0,0) 而跳至背包左上角。
    #[test]
    fn test_split_positionless_backpack_stack_remainder_keeps_display_coords() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x70, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x70);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        // 模擬新手贈送道具：以無座標生成，應自動落於容器列舉預設格位
        let source_idx = world
            .get::<Container>(bp_entity)
            .map_or(0, |c| c.items.len());
        let expected = default_container_coords(source_idx);
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x70,
            test_herb_stack(50, 50),
            None,
        );
        let (stack_entity, stack_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        assert_eq!(
            world
                .get::<ContainerPosition>(stack_entity)
                .map(|pos| (pos.x, pos.y)),
            Some(expected),
            "無座標生成應自動落於容器列舉預設格位"
        );
        // 再模擬舊存檔／外部直寫：實體上無任何 ContainerPosition
        world.entity_mut(stack_entity).remove::<ContainerPosition>();

        lift(&sender, &mut world, sid, 0x70, stack_serial, 8);

        let (remainder_entity, remainder_serial) = locate_by_amount(&world, player, 42);
        assert_ne!(remainder_entity, stack_entity, "剩餘堆疊應為新實體");
        assert_eq!(
            world
                .get::<ContainerPosition>(remainder_entity)
                .map(|pos| (pos.x, pos.y)),
            Some(expected),
            "拆分剩餘堆疊應沿用來源顯示格位，而非左上角 (0,0)"
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == remainder_serial
                        && info.amount == 42
                        && (info.x, info.y) == expected
            )),
            "0x25 刷新應攜帶原格位座標 ({}, {})，而非 (0,0)",
            expected.0,
            expected.1
        );
    }

    /// 打怪掉落的煉金藥水必須標記 `stackable`（其他資源類掉落一併涵蓋）；
    /// 武器類（木棒）維持不可堆疊。
    #[test]
    fn test_corpse_loot_potion_is_stackable_but_club_is_not() {
        let (mut world, _sender) = setup();
        let corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    amount: 1,
                    weight: 0,
                    name: "corpse".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Container::default(),
                PendingLoot(vec![(0x0F0C, 1), (0x13B4, 1)]),
                ItemLocation::Ground,
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(apply_corpse_loot_system);
        schedule.run(&mut world);

        let container = world.get::<Container>(corpse).expect("屍體應掛 Container");
        assert_eq!(container.items.len(), 2, "應生成藥水與木棒各一件");
        let potion = world
            .get::<Item>(container.items[0])
            .expect("藥水應有 Item");
        assert_eq!(potion.item_id, 0x0F0C);
        assert!(potion.stackable, "屍體掉落的煉金藥水必須可堆疊");
        let club = world
            .get::<Item>(container.items[1])
            .expect("木棒應有 Item");
        assert!(!club.stackable, "武器類掉落不可堆疊");
    }

    /// 打怪掉落兩瓶煉金藥水：依序拾入背包後應自動合併為單一 2 瓶堆疊
    /// （掉落生成若缺 `stackable: true`，`0x08` 併堆檢查會拒絕、兩瓶永遠分立）。
    #[test]
    fn test_corpse_loot_potions_merge_in_backpack() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x70, 100, 100);
        drain_packets(&mut rx);
        let _player = player_entity_of(&world, 0x70);
        let corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    amount: 1,
                    weight: 0,
                    name: "corpse".to_string(),
                    movable: false,
                    ..Item::default()
                },
                Container::default(),
                PendingLoot(vec![(0x0F0C, 1), (0x0F0C, 1)]),
                ItemLocation::Ground,
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(apply_corpse_loot_system);
        schedule.run(&mut world);

        let potion_entities: Vec<Entity> = world
            .get::<Container>(corpse)
            .map(|c| c.items.clone())
            .unwrap_or_default();
        assert_eq!(potion_entities.len(), 2, "屍體應生成兩瓶治療藥水");
        let serials: Vec<u32> = potion_entities
            .iter()
            .map(|&e| {
                world
                    .resource::<EntityMappingManager>()
                    .get_serial(e)
                    .expect("掉落藥水應已註冊序列號")
            })
            .collect();

        // 第一瓶入包（背包尚無同款 → 獨立堆疊）
        lift(&sender, &mut world, sid, 0x70, serials[0], 1);
        drain_packets(&mut rx);
        drop_to(
            &sender,
            &mut world,
            sid,
            0x70,
            serials[0],
            backpack_serial(0x70),
        );
        assert!(
            world.entities().contains(potion_entities[0]),
            "第一瓶應留存在世界"
        );

        // 第二瓶入包：應自動併入第一瓶，合成單一 2 瓶堆疊
        lift(&sender, &mut world, sid, 0x70, serials[1], 1);
        drain_packets(&mut rx);
        drop_to(
            &sender,
            &mut world,
            sid,
            0x70,
            serials[1],
            backpack_serial(0x70),
        );

        let mut potions: Vec<u16> = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F0C && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| item.amount)
            .collect();
        potions.sort_unstable();
        assert_eq!(
            potions,
            vec![2],
            "兩瓶掉落藥水入包後應合併為單一 2 瓶堆疊: {potions:?}"
        );
    }

    /// 金幣 100 拆 50：來源實體留在游標（50），剩餘 50 留在背包；丟回背包合併回 100。
    #[test]
    fn test_lift_split_gold_stack_100_into_50_and_drop_merge_back() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x70, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x70);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x70,
            Item {
                item_id: ITEM_ID_GOLD,
                amount: 100,
                weight: gold_stack_weight(100),
                color: 0x1234,
                movable: true,
                stackable: true,
                name: "Gold".to_string(),
                ..Item::default()
            },
            None,
        );
        let (stack_entity, stack_serial) = locate_backpack_stack(&world, player, ITEM_ID_GOLD, 0x1234);

        lift(&sender, &mut world, sid, 0x70, stack_serial, 50);
        let carried = world.get::<CarriedItem>(player).copied().expect("應有游標物品");
        assert_eq!(carried.item, stack_entity, "游標應沿用來源實體與 serial");
        let piece = world.get::<Item>(carried.item).expect("來源實體應有 Item");
        assert_eq!(piece.amount, 50, "游標數量應為拆分數");
        assert_eq!(piece.weight, gold_stack_weight(50), "游標權重應同步換算");

        let (remainder_entity, remainder_serial) =
            locate_backpack_stack(&world, player, ITEM_ID_GOLD, 0x1234);
        assert_ne!(remainder_entity, stack_entity, "剩餘堆疊應為新實體");
        assert_eq!(
            world.get::<Item>(remainder_entity).map(|i| i.amount),
            Some(50),
            "剩餘堆疊應保留 50"
        );

        drop_to(
            &sender,
            &mut world,
            sid,
            0x70,
            stack_serial,
            backpack_serial(0x70),
        );
        assert_eq!(
            world.get::<Item>(remainder_entity).map(|i| i.amount),
            Some(100),
            "丟回背包應自動合併回 100"
        );
        assert!(
            !world.entities().contains(stack_entity),
            "併入後游標來源實體應已移除"
        );
        assert!(world.get::<CarriedItem>(player).is_none());

        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::DeleteObject { serial } if *serial == stack_serial
            )),
            "應發送 0x1D 移除多餘實體"
        );
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == remainder_serial && info.amount == 100
            )),
            "應刷新既有堆疊數量至 100"
        );
    }

    /// 金幣丟到同座標地面金幣堆：應合併為單一堆疊並以 0x1D 刪除來源。
    #[test]
    fn test_drop_gold_onto_ground_gold_stack_merges() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x71, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x71);

        let gold_stack = |amount: u16| Item {
            item_id: ITEM_ID_GOLD,
            amount,
            weight: gold_stack_weight(amount),
            color: 0x1234,
            movable: true,
            stackable: true,
            name: "Gold".to_string(),
            ..Item::default()
        };

        let (pile_entity, pile_serial) =
            spawn_ground_item(&mut world, gold_stack(100), 100, 100, 0, 0)
                .expect("應生成地面 100 金幣堆");
        let (source_entity, split_serial) =
            spawn_ground_item(&mut world, gold_stack(10), 101, 100, 0, 0)
                .expect("應生成地面 10 金幣堆");

        lift(&sender, &mut world, sid, 0x71, split_serial, 10);
        drop_at(&sender, &mut world, sid, 0x71, split_serial, 100, 100, pile_serial);

        assert!(
            world.get::<CarriedItem>(player).is_none(),
            "丟到地面堆疊上後不應殘留 CarriedItem"
        );
        assert_eq!(
            world.get::<Item>(pile_entity).map(|i| i.amount),
            Some(110),
            "地面同款金幣堆應合併為 110"
        );
        assert!(
            !world.entities().contains(source_entity),
            "併入後來源金幣實體應已移除"
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::DeleteObject { serial } if *serial == split_serial
            )),
            "應發送 0x1D 刪除來源金幣實體"
        );
    }

    /// 實機 ClassicUO 把物品丟到另一堆同款物品上時，`0x08` 的 `container` 是
    /// 「目標堆疊本身的 serial」（`ContainerGump`：`dropcontainer = target.Serial`），
    /// 而非父容器 serial。伺服器必須以目標堆疊的父容器接手合併。
    #[test]
    fn test_drop_split_stack_onto_remainder_serial_merges() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x62, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x62);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x62,
            test_herb_stack(100, 100),
            None,
        );
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x62,
            test_herb_stack(10, 10),
            Some(ContainerPosition { x: 40, y: 20 }),
        );
        let (pile_entity, _) = locate_by_color_amount(&world, player, 0x1234, 100);
        let (split_entity, split_serial) = locate_by_color_amount(&world, player, 0x1234, 10);
        assert_eq!(
            world.get::<Item>(split_entity).map(|i| i.amount),
            Some(10)
        );

        // 實機把 10 堆丢到 100 堆正上方（容器視窗內點在同款堆疊）：`0x08` 的 x/y 為
        // 容器內像素座標，container 為目標堆疊 serial。伺服器必須以目標堆疊優先合併。
        let pile_coords = world
            .get::<ContainerPosition>(pile_entity)
            .copied()
            .unwrap_or(ContainerPosition { x: 30, y: 10 });
        lift(&sender, &mut world, sid, 0x62, split_serial, 10);
        let pile_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(pile_entity)
            .expect("100 堆應已註冊序列號");
        drop_at(
            &sender,
            &mut world,
            sid,
            0x62,
            split_serial,
            pile_coords.x,
            pile_coords.y,
            pile_serial,
        );

        assert!(
            !world.entities().contains(split_entity),
            "併入後來源 10 堆實體應已銷毀"
        );
        assert_eq!(
            world.get::<Item>(pile_entity).map(|i| i.amount),
            Some(110),
            "丟在同款堆疊上應合併為 110（不得新增獨立堆）"
        );
    }

    /// 拆 50 後丟在背包空白處（落點未壓在任何同款堆疊上）必須保留為獨立堆疊，
    /// 不得被無條件併回原堆（實機症狀：拆出的 50 消失、堆疊仍顯示 100）。
    #[test]
    fn test_split_50_dropped_on_empty_backpack_space_keeps_two_stacks() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x68, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x68);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x68,
            test_herb_stack(100, 100),
            Some(ContainerPosition { x: 20, y: 20 }),
        );
        let (stack_entity, stack_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);

        lift(&sender, &mut world, sid, 0x68, stack_serial, 50);
        let (remainder_entity, _) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        assert_ne!(remainder_entity, stack_entity, "剩餘堆疊應為新實體");
        drain_packets(&mut rx);

        // 丟在遠離剩餘堆疊的空白處：不得併堆
        drop_at(
            &sender,
            &mut world,
            sid,
            0x68,
            stack_serial,
            400,
            400,
            backpack_serial(0x68),
        );

        let stacks: Vec<u16> = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F85 && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| item.amount)
            .collect();
        assert_eq!(
            stacks.len(),
            2,
            "拆出的 50 應與剩餘 50 並存為兩堆，不得併回單一堆疊: {stacks:?}"
        );
        assert_eq!(
            stacks.iter().map(|amount| u32::from(*amount)).sum::<u32>(),
            100,
            "背包內同類堆疊總量應保持 100"
        );
        assert!(
            world.get::<CarriedItem>(player).is_none(),
            "放下後不應殘留游標狀態"
        );
    }

    /// 從 11 拆出 8 後，客戶端僅以原格座標（未指定 serial）放回背包：
    /// 剩餘 3 堆疊仍留在原座標，不得因「座標就近」被立即吸回成 11。
    #[test]
    fn test_split_8_dropped_on_original_coords_keeps_two_stacks() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x70, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x70);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x70,
            test_herb_stack(11, 11),
            Some(ContainerPosition { x: 20, y: 20 }),
        );
        let (_, stack_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);

        lift(&sender, &mut world, sid, 0x70, stack_serial, 8);
        assert_eq!(
            world.get::<CarriedItem>(player).map(|c| c.item),
            world
                .get_resource::<EntityMappingManager>()
                .and_then(|m| m.get_entity(stack_serial)),
            "游標應沿用來源實體"
        );
        drain_packets(&mut rx);

        // 僅帶原格座標、container 為背包 serial：不得就近併回剩餘堆疊
        drop_at(
            &sender,
            &mut world,
            sid,
            0x70,
            stack_serial,
            20,
            20,
            backpack_serial(0x70),
        );

        let mut stacks: Vec<u16> = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F85 && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| item.amount)
            .collect();
        stacks.sort_unstable();
        assert_eq!(stacks, vec![3, 8], "拆出 8、剩餘 3 應並存為兩堆: {stacks:?}");
        assert!(world.get::<CarriedItem>(player).is_none());
    }

    /// 從 11 拆出 8 後，客戶端明確指定剩餘堆疊 serial 作為落點：應合併回 11，
    /// 證明「明確目標 serial」優先於「剛拆出的座標防自併」。
    #[test]
    fn test_split_8_dropped_onto_remainder_serial_merges_to_11() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x71, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x71);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x71,
            test_herb_stack(11, 11),
            Some(ContainerPosition { x: 20, y: 20 }),
        );
        let (_, stack_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        lift(&sender, &mut world, sid, 0x71, stack_serial, 8);
        let (remainder_entity, remainder_serial) =
            locate_by_color_amount(&world, player, 0x1234, 3);
        drain_packets(&mut rx);

        drop_to(&sender, &mut world, sid, 0x71, stack_serial, remainder_serial);

        assert_eq!(
            world.get::<Item>(remainder_entity).map(|i| i.amount),
            Some(11),
            "明確指定剩餘堆疊 serial 時應合併為 11"
        );
        let stacks: Vec<u16> = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F85 && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| item.amount)
            .collect();
        assert_eq!(stacks, vec![11], "合併後背包內應只剩單一堆疊: {stacks:?}");
        assert!(world.get::<CarriedItem>(player).is_none());
    }

    /// 舊存檔／外部系統直寫 `Inventory.items` 時，根背包 `Container.items` 可能失同步。
    /// 客戶端指定落在既有堆疊 serial 上時仍必須合併為 110（不得整筆回彈或新增獨立堆）。
    #[test]
    fn test_drop_onto_stack_serial_merges_even_when_container_list_is_stale() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x69, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x69);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x69,
            test_herb_stack(100, 100),
            Some(ContainerPosition { x: 60, y: 60 }),
        );
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x69,
            test_herb_stack(10, 10),
            Some(ContainerPosition { x: 40, y: 20 }),
        );
        let (pile_entity, pile_serial) = locate_by_color_amount(&world, player, 0x1234, 100);
        let (_, split_serial) = locate_by_color_amount(&world, player, 0x1234, 10);

        // 人為讓根背包清單失同步（僅 `Inventory.items` 仍持有該堆疊）
        if let Some(mut container) = world.get_mut::<Container>(bp_entity) {
            container.items.retain(|&entity| entity != pile_entity);
        }

        lift(&sender, &mut world, sid, 0x69, split_serial, 10);
        drop_to(&sender, &mut world, sid, 0x69, split_serial, pile_serial);
        let out = drain_packets(&mut rx);
        assert!(
            !out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "落在目標物品上不應回彈: {out:?}"
        );
        assert_eq!(
            world.get::<Item>(pile_entity).map(|i| i.amount),
            Some(110),
            "清單失同步時仍應合併為 110"
        );
        assert!(world.get::<CarriedItem>(player).is_none());
    }

    /// 實機把拆分堆丟到角色身上時 `container` 為 player serial、`x/y` 為 `0xFFFF`：
    /// 未指定背包格位應自動併回背包內同款堆疊（100 + 10 → 110），
    /// 放完後必須能立刻再拾取其他物品（不得殘留游標狀態）。
    #[test]
    fn test_drop_split_stack_onto_player_auto_merges_and_unlocks_cursor() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x63, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x63);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x63,
            test_herb_stack(100, 100),
            None,
        );
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x63,
            test_herb_stack(10, 10),
            Some(ContainerPosition { x: 40, y: 20 }),
        );
        let (pile_entity, _) = locate_by_color_amount(&world, player, 0x1234, 100);
        let (split_entity, split_serial) = locate_by_color_amount(&world, player, 0x1234, 10);
        assert_eq!(
            world.get::<Item>(split_entity).map(|i| i.amount),
            Some(10)
        );

        lift(&sender, &mut world, sid, 0x63, split_serial, 10);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x63,
            split_serial,
            UNSPECIFIED_CONTAINER_COORD,
            UNSPECIFIED_CONTAINER_COORD,
            0x63,
        );

        assert!(
            world.get::<CarriedItem>(player).is_none(),
            "丟到角色身上後不應殘留 CarriedItem"
        );
        assert_eq!(
            world.get::<Item>(pile_entity).map(|i| i.amount),
            Some(110),
            "丟在角色身上（未指名背包格位）應自動併回背包內同款堆疊"
        );
        let total: u32 = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F85 && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| u32::from(item.amount))
            .sum();
        assert_eq!(total, 110, "背包內同類堆疊總量應保持 110");

        // 游標必須已解鎖：下一次拾取不得被 ALREADY_HOLDING 拒絕
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x63,
            Item {
                item_id: 0x0F85,
                amount: 1,
                weight: 1,
                color: 0x5678,
                stackable: true,
                name: "herb".to_string(),
                ..Item::default()
            },
            None,
        );
        let (_, other_serial) = locate_by_color(&world, player, 0x5678);
        lift(&sender, &mut world, sid, 0x63, other_serial, 1);
        let out = drain_packets(&mut rx);
        assert!(
            !out.iter()
                .any(|p| matches!(p, UoPacket::LiftReject { reason } if *reason == reject::ALREADY_HOLDING)),
            "合併後再次拾取不應被 ALREADY_HOLDING 拒絕: {:?}",
            out
        );
        assert!(
            world.get::<CarriedItem>(player).is_some(),
            "第二次拾取應成功取得游標物品"
        );
    }

    /// 從地面撿起的同款堆疊直接丟到角色本體（`container == player serial`、`x/y == 0xFFFF`）
    /// 時未指定背包格位，必須自動併入背包內既有同款堆疊（100 + 10 → 110），
    /// 不得在背包內留下第二堆獨立堆疊。
    #[test]
    fn test_drop_ground_stack_onto_player_body_auto_merges_backpack_stack() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x65, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x65);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x65,
            test_herb_stack(100, 100),
            Some(ContainerPosition { x: 60, y: 60 }),
        );
        let (pile_entity, _) = locate_by_color_amount(&world, player, 0x1234, 100);
        let (ground_entity, ground_serial) =
            spawn_ground_item(&mut world, test_herb_stack(10, 10), 100, 100, 0, 0)
                .expect("應生成地面 10 堆");
        drain_packets(&mut rx);

        lift(&sender, &mut world, sid, 0x65, ground_serial, 10);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x65,
            ground_serial,
            UNSPECIFIED_CONTAINER_COORD,
            UNSPECIFIED_CONTAINER_COORD,
            0x65,
        );
        let out = drain_packets(&mut rx);
        assert!(
            !out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "丟到角色本體不應回彈: {out:?}"
        );
        assert_eq!(
            world.get::<Item>(pile_entity).map(|i| i.amount),
            Some(110),
            "丟到角色本體應自動併入背包既有堆疊"
        );
        assert!(
            out.iter()
                .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == ground_serial)),
            "完全併入後應送 0x1D 刪除來源實體: {out:?}"
        );
        assert!(
            world.get::<Item>(ground_entity).is_none(),
            "完全併入後來源實體應自世界移除"
        );
        assert!(
            world.get::<CarriedItem>(player).is_none(),
            "合併後不應殘留游標物品"
        );
        let amounts: Vec<u16> = world
            .get::<Inventory>(player)
            .map(|inv| {
                inv.items
                    .iter()
                    .filter_map(|&e| {
                        world
                            .get::<Item>(e)
                            .filter(|i| i.item_id == 0x0F85 && i.color == 0x1234)
                            .map(|i| i.amount)
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(amounts, vec![110], "背包內應僅存單一合併堆疊: {amounts:?}");
    }

    /// 實機把地面上的 10 堆丢到同格地面 100 堆上時，`0x08` 的 `container` 是目標堆疊
    /// serial（`GameSceneInputHandler`：可堆疊同款物品 `drop_container = obj.Serial`），
    /// 必須改寫為該格地面落點並合併，而不是當成非法容器回彈。
    #[test]
    fn test_drop_onto_ground_stack_serial_merges() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x64, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x64);

        let (pile_entity, pile_serial) =
            spawn_ground_item(&mut world, test_herb_stack(100, 100), 100, 100, 0, 0)
                .expect("應生成地面 100 堆");
        let (_, split_serial) = spawn_ground_item(&mut world, test_herb_stack(10, 10), 101, 100, 0, 0)
            .expect("應生成地面 10 堆");

        lift(&sender, &mut world, sid, 0x64, split_serial, 10);
        drop_at(&sender, &mut world, sid, 0x64, split_serial, 100, 100, pile_serial);

        assert!(
            world.get::<CarriedItem>(player).is_none(),
            "丟到地面堆疊上後不應殘留 CarriedItem"
        );
        assert_eq!(
            world.get::<Item>(pile_entity).map(|i| i.amount),
            Some(110),
            "地面同款堆疊應合併為 110"
        );
    }

    /// 超過單堆上限（60000）：丟入背包應補滿既有堆疊，剩餘數量獨立放入容器。
    #[test]
    fn test_drop_merge_over_capacity_keeps_remainder_stack() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x61, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x61);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");

        // 既有堆疊僅差 1 即滿（權重以 0 計，避免觸發背包重量上限）
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x61,
            test_herb_stack(MAX_GOLD_STACK_AMOUNT - 1, 0),
            None,
        );
        let (full_entity, full_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);

        let (ground_entity, ground_serial) =
            spawn_ground_item(&mut world, test_herb_stack(50, 0), 101, 100, 0, 0)
                .expect("應能生成地面堆疊");
        drain_packets(&mut rx);

        // 全堆拾起後丟入背包：補滿既有堆疊至 60000，剩餘 49 獨立放入
        lift(&sender, &mut world, sid, 0x61, ground_serial, 50);
        drain_packets(&mut rx);
        drop_to(
            &sender,
            &mut world,
            sid,
            0x61,
            ground_serial,
            backpack_serial(0x61),
        );
        assert_eq!(
            world.get::<Item>(full_entity).map(|i| i.amount),
            Some(MAX_GOLD_STACK_AMOUNT),
            "既有堆疊應補滿至單堆上限"
        );
        assert_eq!(
            world.get::<Item>(ground_entity).map(|i| i.amount),
            Some(49),
            "剩餘數量應保留於來源實體"
        );
        assert_eq!(
            world.get::<ItemLocation>(ground_entity),
            Some(&ItemLocation::Backpack { owner: player }),
            "剩餘實體應獨立放入背包"
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == full_serial && info.amount == MAX_GOLD_STACK_AMOUNT
            )),
            "應刷新補滿後的既有堆疊數量"
        );
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == ground_serial && info.amount == 49
            )),
            "剩餘實體應以獨立堆疊加入容器顯示"
        );
    }

    /// 100 + 10 同類堆疊：整堆拖到另一堆（背包座標或直接落在目標物品上）應合併為 110。
    #[test]
    fn test_drop_stack_onto_existing_stack_merges_to_single_110() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x62, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x62);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x62,
            test_herb_stack(10, 10),
            Some(ContainerPosition { x: 40, y: 40 }),
        );
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x62,
            test_herb_stack(100, 100),
            Some(ContainerPosition { x: 60, y: 60 }),
        );
        let ten_entity = world
            .query::<(Entity, &Item)>()
            .iter(&world)
            .find(|(_, item)| item.item_id == 0x0F85 && item.amount == 10)
            .map(|(entity, _)| entity)
            .expect("應有 10 的堆疊");
        let hundred_entity = world
            .query::<(Entity, &Item)>()
            .iter(&world)
            .find(|(_, item)| item.item_id == 0x0F85 && item.amount == 100)
            .map(|(entity, _)| entity)
            .expect("應有 100 的堆疊");
        let hundred_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(hundred_entity)
            .expect("100 堆疊應有 serial");

        // 1) 落在背包座標（ClassicUO 一般拖放），落點壓在同款堆疊圖示上
        let ten_coords = world
            .get::<ContainerPosition>(ten_entity)
            .copied()
            .unwrap_or(ContainerPosition { x: 20, y: 20 });
        lift(&sender, &mut world, sid, 0x62, hundred_serial, 100);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x62,
            hundred_serial,
            ten_coords.x,
            ten_coords.y,
            backpack_serial(0x62),
        );
        let out = drain_packets(&mut rx);
        assert!(
            !out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "合併不應回彈: {out:?}"
        );
        assert_eq!(
            world.get::<Item>(ten_entity).map(|i| i.amount),
            Some(110),
            "目標堆疊應累加為 110"
        );
        assert!(
            !world.entities().contains(hundred_entity),
            "來源堆疊應被銷毀"
        );
        assert!(world.get::<CarriedItem>(player).is_none());
        let total: u32 = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F85 && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| u32::from(item.amount))
            .sum();
        assert_eq!(total, 110, "背包內同類堆疊總量應保持 110");

        // 2) 直接落在目標堆疊物品 serial（部分客戶端以此作為 0x08 container）
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x62,
            test_herb_stack(100, 100),
            Some(ContainerPosition { x: 70, y: 70 }),
        );
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x62,
            test_herb_stack(10, 10),
            Some(ContainerPosition { x: 80, y: 80 }),
        );
        let hundred_serial = world
            .query::<(Entity, &Item)>()
            .iter(&world)
            .find(|(_, item)| item.item_id == 0x0F85 && item.amount == 100)
            .map(|(entity, _)| entity)
            .and_then(|entity| world.resource::<EntityMappingManager>().get_serial(entity))
            .expect("應有第二堆 100 及其 serial");
        let ten_entity = world
            .query::<(Entity, &Item)>()
            .iter(&world)
            .find(|(_, item)| item.item_id == 0x0F85 && item.amount == 10)
            .map(|(entity, _)| entity)
            .expect("應有第二堆 10");
        let ten_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(ten_entity)
            .expect("第二堆 10 應有 serial");
        lift(&sender, &mut world, sid, 0x62, hundred_serial, 100);
        drop_to(&sender, &mut world, sid, 0x62, hundred_serial, ten_serial);
        let out = drain_packets(&mut rx);
        assert!(
            !out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "落在目標物品上不應回彈: {out:?}"
        );
        assert_eq!(
            world.get::<Item>(ten_entity).map(|i| i.amount),
            Some(110),
            "直接落在目標物品上亦應合併為 110"
        );
    }

    /// 拆 10 後以客戶端持有的來源 serial 放下，不得卡住 Holding；之後仍能移動其他物品。
    #[test]
    fn test_split_10_then_drop_and_move_other_item_does_not_deadlock_holding() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x63, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x63);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x63,
            test_herb_stack(100, 100),
            None,
        );
        spawn_backpack_item(&mut world, player, bp_entity, 0x63, herb(), None);
        let (stack_entity, stack_serial) =
            locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        let other_serial = world
            .get::<Inventory>(player)
            .and_then(|inv| {
                inv.items.iter().copied().find(|&entity| {
                    entity != stack_entity
                        && world
                            .get::<Item>(entity)
                            .is_some_and(|item| item.item_id == 0x0F85)
                })
            })
            .and_then(|entity| world.resource::<EntityMappingManager>().get_serial(entity))
            .expect("應有另一件可移動物品");

        // 100 拆 10：伺服器游標必須保留來源 serial（ClassicUO 0x08 會回送該 serial）
        lift(&sender, &mut world, sid, 0x63, stack_serial, 10);
        let carried = world.get::<CarriedItem>(player).copied().expect("應有游標物品");
        assert_eq!(carried.item, stack_entity);
        assert_eq!(world.get::<Item>(carried.item).map(|i| i.amount), Some(10));
        drain_packets(&mut rx);

        // 以來源 serial 放回背包：應併回 100 且清空 Holding
        drop_to(
            &sender,
            &mut world,
            sid,
            0x63,
            stack_serial,
            backpack_serial(0x63),
        );
        let out = drain_packets(&mut rx);
        assert!(
            !out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "拆分後放下不應回彈: {out:?}"
        );
        assert!(world.get::<CarriedItem>(player).is_none(), "Holding 應已釋放");
        let total: u32 = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(item, loc)| {
                item.item_id == 0x0F85 && matches!(loc, ItemLocation::Backpack { .. })
            })
            .map(|(item, _)| u32::from(item.amount))
            .sum();
        assert_eq!(total, 101, "拆分後放回應保持 100 + 另 1 件物品");

        // 接著移動其他物品：不得再被 ALREADY_HOLDING 拒絕
        lift(&sender, &mut world, sid, 0x63, other_serial, 1);
        let out = drain_packets(&mut rx);
        assert!(
            !out
                .iter()
                .any(|p| matches!(p, UoPacket::LiftReject { reason } if *reason == reject::ALREADY_HOLDING)),
            "上一個 Holding 未釋放會導致後續拾取被 ALREADY_HOLDING 拒絕: {out:?}"
        );
        assert!(world.get::<CarriedItem>(player).is_some(), "其他物品應可正常拾起");
        drop_to(
            &sender,
            &mut world,
            sid,
            0x63,
            other_serial,
            backpack_serial(0x63),
        );
        assert!(world.get::<CarriedItem>(player).is_none());
    }

    /// 重登／重連必須清除殘留 Holding：幽靈游標物品歸位背包，後續拾取不得被拒絕。
    #[test]
    fn test_relogin_resets_stale_holding_and_restores_carried_item() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x64, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x64);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x64,
            test_herb_stack(1, 1),
            None,
        );
        let (item_entity, item_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);

        lift(&sender, &mut world, sid, 0x64, item_serial, 1);
        assert_eq!(
            world.get::<CarriedItem>(player).map(|carried| carried.item),
            Some(item_entity)
        );
        assert_eq!(
            world.get::<ItemLocation>(item_entity),
            Some(&ItemLocation::Carried { by: player })
        );

        // 模擬舊連線中斷時未釋放：Holding 組件遺失，但物品仍標記為 Carried。
        world.entity_mut(player).remove::<CarriedItem>();
        reset_holding_state_on_login(&mut world, player, 0x64);

        assert!(
            world.get::<CarriedItem>(player).is_none(),
            "重登必須清除殘留 Holding"
        );
        assert_eq!(
            world.get::<ItemLocation>(item_entity),
            Some(&ItemLocation::Backpack { owner: player }),
            "幽靈游標物品應歸位背包"
        );
        assert!(
            world
                .get::<Inventory>(player)
                .is_some_and(|inv| inv.items.contains(&item_entity)),
            "歸位後應重新列入 Inventory"
        );
        assert!(
            world.get::<PersistedPlayerItems>(player).is_some_and(|saved| saved
                .backpack
                .iter()
                .any(|entry| entry.serial == Some(item_serial))),
            "歸位後應刷新持久化快照"
        );

        // 重登後再次拾取不得被 ALREADY_HOLDING 阻擋
        drain_packets(&mut rx);
        lift(&sender, &mut world, sid, 0x64, item_serial, 1);
        let out = drain_packets(&mut rx);
        assert!(
            !out
                .iter()
                .any(|p| matches!(p, UoPacket::LiftReject { reason } if *reason == reject::ALREADY_HOLDING)),
            "殘留 Holding 會讓重登後所有拾取被拒: {out:?}"
        );
        assert!(
            world.get::<CarriedItem>(player).is_some(),
            "重登後應能正常拾取物品"
        );
    }

    #[test]
    fn test_split_and_merge_write_through_to_sqlite() {
        use crate::persistence::snapshot_worker::SnapshotPersistenceHandle;
        use crate::persistence::storage::{PersistenceStorage, StorageConfig};
        use crate::persistence::traits::EntityStore;
        use std::sync::Arc;
        use std::time::Duration;
        use tempfile::TempDir;

        let dir = TempDir::new().expect("建立臨時目錄失敗");
        let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("stack.db")))
            .expect("開啟 SQLite 儲存失敗");
        let store = storage.entity_store();
        let worker = SnapshotPersistenceHandle::spawn(Arc::clone(&store), 64)
            .expect("啟動背景快照管線失敗");

        let (mut world, sender) = setup();
        world.insert_resource(PersistenceSystem {
            entity_repository: Some(Arc::clone(&store) as Arc<dyn EntityStore>),
            snapshot_worker: Some(worker.clone()),
            ..PersistenceSystem::default()
        });
        let (sid, mut rx) = join(&mut world, &sender, 0x70, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x70);
        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("背包實體");
        // 放寬背包重量上限，容納總重 100 的測試堆疊
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.max_weight = 550;
        }

        // 背包既有 100 + 地面 100：自地面拆 25 起手
        spawn_backpack_item(
            &mut world,
            player,
            bp_entity,
            0x70,
            test_herb_stack(100, 100),
            None,
        );
        let (bp_stack_entity, _bp_serial) = locate_backpack_stack(&world, player, 0x0F85, 0x1234);
        let (ground_entity, ground_serial) =
            spawn_ground_item(&mut world, test_herb_stack(100, 100), 101, 100, 0, 0)
                .expect("應能生成地面堆疊");
        drain_packets(&mut rx);

        lift(&sender, &mut world, sid, 0x70, ground_serial, 25);
        let carried = world.get::<CarriedItem>(player).copied().expect("應有游標物品");
        assert_eq!(carried.item, ground_entity, "游標應沿用地面來源實體");
        let remainder_entity = world
            .query::<(Entity, &Item, &ItemLocation)>()
            .iter(&world)
            .find(|(_, item, loc)| {
                item.item_id == 0x0F85
                    && matches!(loc, ItemLocation::Ground)
                    && item.amount == 75
            })
            .map(|(entity, _, _)| entity)
            .expect("地面應留下 75 的剩餘堆疊");
        let ground_bits = ground_entity.to_bits();
        let remainder_bits = remainder_entity.to_bits();
        let bp_bits = bp_stack_entity.to_bits();

        // 拆分落盤：游標來源（25）與地面剩餘堆疊（75）均應寫入 SQLite
        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤逾時");
        assert_eq!(
            persisted_item_amount(store.as_ref(), ground_bits),
            Some(25),
            "游標上的來源實體數量應已寫入 SQLite"
        );
        assert_eq!(
            persisted_item_amount(store.as_ref(), remainder_bits),
            Some(75),
            "拆分剩餘堆疊應已寫入 SQLite"
        );

        // 丟入背包完全併入：背包堆疊 100→125，來源實體列應刪除
        drop_to(
            &sender,
            &mut world,
            sid,
            0x70,
            ground_serial,
            backpack_serial(0x70),
        );
        assert_eq!(
            world.get::<Item>(bp_stack_entity).map(|i| i.amount),
            Some(125),
            "應完全併入背包既有堆疊"
        );
        worker
            .flush_blocking(Duration::from_secs(5))
            .expect("刷盤逾時");
        assert_eq!(
            persisted_item_amount(store.as_ref(), bp_bits),
            Some(125),
            "併入後數量應已寫入 SQLite"
        );
        assert!(
            store.load_entity_data(ground_bits).is_err(),
            "被併入刪除的實體列應已自 SQLite 清理"
        );
        // 重啟一致性：全部列的數量總和應等於初始 100 + 100
        let total = persisted_item_amount(store.as_ref(), remainder_bits).unwrap_or(0)
            + persisted_item_amount(store.as_ref(), bp_bits).unwrap_or(0);
        assert_eq!(total, 200, "持久化後堆疊總數應與初始一致");
    }

    /// 自 SQLite 實體列反序列化 Item 組件並回傳數量
    fn persisted_item_amount(
        store: &dyn crate::persistence::traits::EntityStore,
        entity_id: u64,
    ) -> Option<u16> {
        let data = store.load_entity_data(entity_id).ok()?;
        let raw = data.components.get("Item")?;
        let serializers = crate::persistence::entity_repository::default_component_serializers();
        let serializer = serializers.get("Item")?.clone();
        let mut scratch = World::new();
        let scratch_entity = scratch.spawn_empty().id();
        serializer
            .deserialize(raw, scratch_entity, &mut scratch)
            .ok()?;
        scratch.get::<Item>(scratch_entity).map(|i| i.amount)
    }

    #[test]
    fn test_starter_equipment_bound_and_cleaned_on_despawn() {
        let (mut world, sender) = setup();
        let (sid, _rx) = join(&mut world, &sender, 0x50, 100, 100);
        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        let eq = world
            .get::<PlayerEquipment>(player)
            .expect("應有 PlayerEquipment")
            .clone();
        assert_eq!(eq.backpack_serial, backpack_serial(0x50));
        // 預設人類男性自訂職業：Backpack(0x15) + Shirt(0x05) + LongPants(0x04) + Shoes(0x03)
        assert_eq!(eq.layers.len(), 4);
        assert!(eq.layers.iter().any(|(l, _)| *l == layer::BACKPACK));
        assert!(eq.layers.iter().any(|(l, _)| *l == layer::SHIRT));
        assert!(eq.layers.iter().any(|(l, _)| *l == layer::PANTS));
        assert!(eq.layers.iter().any(|(l, _)| *l == layer::SHOES));

        let inv_items = world
            .get::<Inventory>(player)
            .expect("應有 Inventory")
            .items
            .clone();
        assert_eq!(
            inv_items.len(),
            3,
            "背包應含匕首、金幣與繃帶 3 項基礎新手道具"
        );

        let mapping = world.resource::<EntityMappingManager>();
        for &(_, item_entity) in &eq.layers {
            let item_serial = mapping.get_serial(item_entity).expect("裝備應已註冊序列號");
            assert!(item_serial >= 0x4000_0000, "裝備序列號應落於物品區間");
        }

        despawn_player_equipment(&mut world, player);
        assert!(world.get::<PlayerEquipment>(player).is_none());
        let mapping = world.resource::<EntityMappingManager>();
        for &(_, item_entity) in &eq.layers {
            assert!(!world.entities().contains(item_entity));
            assert!(mapping.get_serial(item_entity).is_none());
        }
        for bp_item in inv_items {
            assert!(
                !world.entities().contains(bp_item),
                "背包新手道具實體應一併銷毀"
            );
            assert!(mapping.get_serial(bp_item).is_none());
        }
    }

    #[test]
    fn test_starter_equipment_custom_gender_hair_facial_hair_profession_and_hues() {
        use crate::core::network_bridge::PlayerInitProfile;

        let (mut world, sender) = setup();

        // 1. 男性戰士：有髮型、有鬍鬚、襯衫+長褲+鞋子，並套用上衣與褲子顏色
        let sid_m = sender.allocate_session_id();
        let (tx_m, _rx_m) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid_m,
                addr,
                outbound_tx: tx_m,
            })
            .expect("註冊命令應成功");
        let male_app = CharacterAppearance {
            female: false,
            race: 0,
            body_type: 0x0190,
            skin_hue: 0x0402,
            hair_style: 0x203B,
            hair_hue: 0x044E,
            facial_hair_style: 0x203E,
            facial_hair_hue: 0x044F,
            profession: profession::WARRIOR,
            shirt_hue: 0x0111,
            pants_hue: 0x0222,
        };
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid_m,
                account: "acc_m".to_string(),
                character_name: "Conan".to_string(),
                player_serial: 0x51,
                player_entity_id: 0x51,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(PlayerInitProfile::from_creation(
                    45,
                    25,
                    10,
                    vec![(40, 500)],
                    male_app,
                )),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let male_entity = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid_m)
            .and_then(|e| e.ecs_entity)
            .expect("應有男性戰士實體");
        let male_eq = equipped_items_for(&world, male_entity);
        assert!(
            male_eq
                .iter()
                .any(|i| i.layer == layer::HAIR && i.item_id == 0x203B && i.hue == 0x044E)
        );
        assert!(
            male_eq
                .iter()
                .any(|i| i.layer == layer::FACIAL_HAIR && i.item_id == 0x203E && i.hue == 0x044F)
        );
        assert!(
            male_eq
                .iter()
                .any(|i| i.layer == layer::SHIRT && i.item_id == ITEM_ID_SHIRT && i.hue == 0x0111)
        );
        assert!(male_eq.iter().any(|i| i.layer == layer::PANTS
            && i.item_id == ITEM_ID_LONG_PANTS
            && i.hue == 0x0222));
        assert!(
            male_eq
                .iter()
                .any(|i| i.layer == layer::SHOES && i.item_id == ITEM_ID_SHOES)
        );
        assert!(!male_eq.iter().any(|i| i.layer == layer::OUTER_TORSO));

        // 2. 女性法師：上衣 + 長裙 + 鞋子 + 髮型（無鬍鬚、不得替換成 Robe）+ 背包附帶魔法書
        let sid_f = sender.allocate_session_id();
        let (tx_f, _rx_f) = sender.create_outbound_channel();
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid_f,
                addr,
                outbound_tx: tx_f,
            })
            .expect("註冊命令應成功");
        let female_app = CharacterAppearance {
            female: true,
            race: 1,
            body_type: 0x025E,
            skin_hue: 0x03EA,
            hair_style: 0x2FCD,
            hair_hue: 0x0455,
            facial_hair_style: 0,
            facial_hair_hue: 0,
            profession: profession::MAGE,
            shirt_hue: 0x0333,
            pants_hue: 0x0444,
        };
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid_f,
                account: "acc_f".to_string(),
                character_name: "Lyra".to_string(),
                player_serial: 0x52,
                player_entity_id: 0x52,
                x: 102,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(PlayerInitProfile::from_creation(
                    15,
                    20,
                    45,
                    vec![(25, 500)],
                    female_app,
                )),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let female_entity = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid_f)
            .and_then(|e| e.ecs_entity)
            .expect("應有女性法師實體");
        let female_eq = equipped_items_for(&world, female_entity);
        assert!(
            female_eq
                .iter()
                .any(|i| i.layer == layer::HAIR && i.item_id == 0x2FCD && i.hue == 0x0455)
        );
        assert!(!female_eq.iter().any(|i| i.layer == layer::FACIAL_HAIR));
        assert!(
            female_eq
                .iter()
                .any(|i| i.layer == layer::SHIRT && i.item_id == ITEM_ID_SHIRT && i.hue == 0x0333)
        );
        assert!(female_eq.iter().any(|i| i.layer == layer::OUTER_LEGS
            && i.item_id == ITEM_ID_SKIRT
            && i.hue == 0x0444));
        assert!(
            female_eq
                .iter()
                .any(|i| i.layer == layer::SHOES && i.item_id == ITEM_ID_SHOES)
        );
        assert!(!female_eq.iter().any(|i| i.layer == layer::OUTER_TORSO));

        let female_inv = world
            .get::<Inventory>(female_entity)
            .expect("應有 Inventory");
        assert_eq!(
            female_inv.items.len(),
            9,
            "法師背包應含金幣、魔法書、繃帶、3 種藥材與 3 張法術卷軸"
        );
        assert!(female_inv.items.iter().any(|&e| {
            world
                .get::<Item>(e)
                .is_some_and(|it| it.item_id == ITEM_ID_SPELLBOOK)
        }));

        // 3. 男性死靈法師：同樣保留上衣與長褲配色，不得替換成 Robe
        let sid_n = sender.allocate_session_id();
        let (tx_n, _rx_n) = sender.create_outbound_channel();
        sender
            .try_send(NetToEcsCommand::SessionConnected {
                session_id: sid_n,
                addr,
                outbound_tx: tx_n,
            })
            .expect("註冊命令應成功");
        let necro_app = CharacterAppearance {
            female: false,
            race: 0,
            body_type: 0x0190,
            skin_hue: 0x0402,
            hair_style: 0x203B,
            hair_hue: 0x044E,
            facial_hair_style: 0,
            facial_hair_hue: 0,
            profession: profession::NECROMANCER,
            shirt_hue: 0x0555,
            pants_hue: 0x0666,
        };
        sender
            .try_send(NetToEcsCommand::PlayerEnterWorld {
                session_id: sid_n,
                account: "acc_n".to_string(),
                character_name: "Malakor".to_string(),
                player_serial: 0x53,
                player_entity_id: 0x53,
                x: 104,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(PlayerInitProfile::from_creation(
                    20,
                    20,
                    40,
                    vec![(49, 500)],
                    necro_app,
                )),
            })
            .expect("進世界命令應成功");
        process_network_commands_in_world(&mut world);

        let necro_entity = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid_n)
            .and_then(|e| e.ecs_entity)
            .expect("應有男性死靈法師實體");
        let necro_eq = equipped_items_for(&world, necro_entity);
        assert!(
            necro_eq
                .iter()
                .any(|i| i.layer == layer::SHIRT && i.item_id == ITEM_ID_SHIRT && i.hue == 0x0555)
        );
        assert!(necro_eq.iter().any(|i| i.layer == layer::PANTS
            && i.item_id == ITEM_ID_LONG_PANTS
            && i.hue == 0x0666));
        assert!(!necro_eq.iter().any(|i| i.layer == layer::OUTER_TORSO));
    }

    #[test]
    fn test_double_click_self_opens_paperdoll_and_backpack_opens_container() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x60, 100, 100);
        let (_other_sid, mut _other_rx) = join(&mut world, &sender, 0x61, 102, 100);
        drain_packets(&mut rx);

        // 1. 雙擊自己 -> 0x88 OpenPaperdoll (flags=0x02)
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: 0x60,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::OpenPaperdoll { serial: 0x60, flags, text }
                    if (flags & 0x02) != 0 && text == "P96"
            )),
            "雙擊自己應收到 0x88 OpenPaperdoll，實際={out:?}"
        );
        assert!(
            !out.iter()
                .any(|p| matches!(p, UoPacket::ContainerOpen { .. })),
            "雙擊自己不應誤開背包視窗"
        );

        // 2. 雙擊背包 -> 0x24 ContainerOpen + 0x3C ContainerContent
        let bp = backpack_serial(0x60);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: bp,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::ContainerOpen { serial, gump_id: BACKPACK_GUMP_ID } if *serial == bp
        )));
        assert!(
            out.iter()
                .any(|p| matches!(p, UoPacket::ContainerContent { .. }))
        );

        // 3. 雙擊其他玩家 -> 唯讀 0x88 OpenPaperdoll (flags=0x00)
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: 0x61,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::OpenPaperdoll {
                serial: 0x61,
                flags: 0x00,
                ..
            }
        )));

        // 4. 進入戰鬥模式後雙擊自己 -> flags 包含 PAPERDOLL_FLAG_WAR_MODE | PAPERDOLL_FLAG_CAN_ALTER
        let self_entity = world
            .resource::<EntityMappingManager>()
            .get_entity(0x60)
            .expect("應有玩家實體");
        world
            .get_mut::<Player>(self_entity)
            .expect("應有 Player 元件")
            .in_combat = true;
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: 0x60,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::OpenPaperdoll { serial: 0x60, flags, .. }
                if *flags == (PAPERDOLL_FLAG_CAN_ALTER | PAPERDOLL_FLAG_WAR_MODE)
        )));

        // 5. ClassicUO 點擊目標（0x06）會帶 mobile 旗標 0x80000000
        //    （GameActions.OpenPaperdoll → DoubleClick(serial | 0x80000000)），
        //    server 必須在比對前遮罩，否則紙娃娃請求會被靜默丟棄。
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: 0x60 | 0x8000_0000,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::OpenPaperdoll { serial: 0x60, flags, text }
                    if (flags & 0x02) != 0 && text == "P96"
            )),
            "帶 mobile 旗標的雙擊自己（0x8000_0000）仍應收到 0x88 OpenPaperdoll，實際={out:?}"
        );
    }

    #[test]
    fn test_drop_in_backpack_preserves_coordinates_and_reopen_view() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x70, 100, 100);
        drain_packets(&mut rx);

        let Some((entity, item_serial)) = spawn_ground_item(&mut world, herb(), 101, 100, 0, 0)
        else {
            assert!(false, "應能生成地面物品");
            return;
        };
        drain_packets(&mut rx);

        let bp = backpack_serial(0x70);

        // 1. 拾起後放到背包指定座標 (92, 74)
        lift(&sender, &mut world, sid, 0x70, item_serial, 1);
        drop_at(&sender, &mut world, sid, 0x70, item_serial, 92, 74, bp);
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == item_serial && info.container == bp && info.x == 92 && info.y == 74
            )),
            "放下至背包應保留 (92, 74) 座標，實際={out:?}"
        );
        assert_eq!(
            world.get::<ContainerPosition>(entity),
            Some(&ContainerPosition { x: 92, y: 74 })
        );

        // 2. 背包內重新拖曳到新座標 (118, 63)，並驗證雙擊重開背包時維持該座標
        lift(&sender, &mut world, sid, 0x70, item_serial, 1);
        drop_at(&sender, &mut world, sid, 0x70, item_serial, 118, 63, bp);
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == item_serial && info.container == bp && info.x == 118 && info.y == 63
            )),
            "背包內拖曳應保留新座標 (118, 63)，實際={out:?}"
        );

        let _ = sender.try_send(NetToEcsCommand::PlayerUseItem {
            session_id: sid,
            player_serial: 0x70,
            item_serial: bp,
        });
        process_network_commands_in_world(&mut world);
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::ContainerContent { items }
                    if items.iter().any(|i| i.serial == item_serial && i.x == 118 && i.y == 63)
            )),
            "重開背包應回傳物品原座標 (118, 63)，實際={out:?}"
        );

        // 3. 背包內拾起後丟到無效容器，回彈時應保留原本座標 (118, 63)
        lift(&sender, &mut world, sid, 0x70, item_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x70,
            item_serial,
            10,
            10,
            0x1234_5678,
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == item_serial && info.container == bp && info.x == 118 && info.y == 63
            )),
            "回彈回背包應保留原座標 (118, 63)，實際={out:?}"
        );

        // 4. 若傳入 u16::MAX 未指定座標，應自動回退為合法預設座標
        lift(&sender, &mut world, sid, 0x70, item_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x70,
            item_serial,
            u16::MAX,
            u16::MAX,
            bp,
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == item_serial
                        && info.container == bp
                        && info.x != u16::MAX
                        && info.y != u16::MAX
            )),
            "未指定座標時應回退至合法格線座標，實際={out:?}"
        );
    }

    #[test]
    fn test_drop_on_player_serial_routes_to_backpack_and_emits_events() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x71, 100, 100);
        let (_other_sid, mut _other_rx) = join(&mut world, &sender, 0x72, 101, 100);
        drain_packets(&mut rx);

        let Some((entity1, serial1)) = spawn_ground_item(&mut world, herb(), 100, 101, 0, 0) else {
            assert!(false, "應能生成第一項地面物品");
            return;
        };
        let Some((entity2, serial2)) = spawn_ground_item(&mut world, herb(), 101, 101, 0, 0) else {
            assert!(false, "應能生成第二項地面物品");
            return;
        };
        drain_packets(&mut rx);

        // 1. 地面撿起後往玩家自身 serial（紙娃娃）放下，應自動放入背包並同步封包與拾取事件
        lift(&sender, &mut world, sid, 0x71, serial1, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x71,
            serial1,
            u16::MAX,
            u16::MAX,
            0x71,
        );
        let out = drain_packets(&mut rx);
        let bp = backpack_serial(0x71);
        assert!(!out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == serial1
                        && info.container == bp
                        && info.x != u16::MAX
                        && info.y != u16::MAX
            )),
            "丟至玩家自身應轉為背包 AddToContainer，實際={out:?}"
        );

        let Some(p71) = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
        else {
            assert!(false, "應有玩家 0x71 實體");
            return;
        };
        assert_eq!(
            world.get::<ItemLocation>(entity1),
            Some(&ItemLocation::Backpack { owner: p71 })
        );
        assert!(
            world
                .get::<Inventory>(p71)
                .is_some_and(|inv| inv.contains(entity1))
        );
        let bp_has_item = world
            .get::<PlayerEquipment>(p71)
            .and_then(|eq| eq.backpack_entity)
            .and_then(|bp_e| world.get::<Container>(bp_e))
            .is_some_and(|c| c.items.contains(&entity1));
        assert!(bp_has_item, "背包 Container 應包含新入包的物品");

        let detailed = world.resource::<Messages<DetailedItemPickedUpEvent>>();
        let mut cursor = detailed.get_cursor();
        assert_eq!(cursor.read(detailed).count(), 1);

        // 2. 丟往其他玩家 serial 仍應拒絕並回彈回地面
        lift(&sender, &mut world, sid, 0x71, serial2, 1);
        drop_at(&sender, &mut world, sid, 0x71, serial2, 0, 0, 0x72);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert_eq!(
            world.get::<ItemLocation>(entity2),
            Some(&ItemLocation::Ground)
        );
    }

    #[test]
    fn test_unequip_clothes_updates_state_broadcasts_delete_and_protects_fixed_layers() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x73, 100, 100);
        let (other_sid, mut other_rx) = join(&mut world, &sender, 0x74, 101, 100);

        // 先為 0x73 補上一個髮型裝備實體以便測試 HAIR 保護
        let Some(p73) = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
        else {
            assert!(false, "應有玩家 0x73 實體");
            return;
        };
        let Some((hair_entity, hair_info)) = spawn_equipped_layer(
            &mut world,
            p73,
            0x73,
            layer::HAIR,
            Item {
                item_id: 0x203B,
                amount: 1,
                weight: 0,
                movable: false,
                name: "Hair".to_string(),
                ..Item::default()
            },
        ) else {
            assert!(false, "應能生成測試髮型");
            return;
        };
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(p73) {
            eq.layers.push((layer::HAIR, hair_entity));
        }

        drain_packets(&mut rx);
        drain_packets(&mut other_rx);

        let Some(eq_snapshot) = world.get::<PlayerEquipment>(p73).cloned() else {
            assert!(false, "應有 PlayerEquipment");
            return;
        };
        let Some((_, shirt_entity)) = eq_snapshot
            .layers
            .iter()
            .copied()
            .find(|(l, _)| *l == layer::SHIRT)
        else {
            assert!(false, "應有初始上衣");
            return;
        };
        let Some((_, shoes_entity)) = eq_snapshot
            .layers
            .iter()
            .copied()
            .find(|(l, _)| *l == layer::SHOES)
        else {
            assert!(false, "應有初始鞋子");
            return;
        };
        let Some((_, bp_entity)) = eq_snapshot
            .layers
            .iter()
            .copied()
            .find(|(l, _)| *l == layer::BACKPACK)
        else {
            assert!(false, "應有初始背包");
            return;
        };

        let Some(shirt_serial) = serial_of(&world, shirt_entity) else {
            assert!(false, "上衣應有序列號");
            return;
        };
        let Some(shoes_serial) = serial_of(&world, shoes_entity) else {
            assert!(false, "鞋子應有序列號");
            return;
        };
        let Some(bp_item_serial) = serial_of(&world, bp_entity) else {
            assert!(false, "背包應有序列號");
            return;
        };

        // 1. 脫下身上上衣：PlayerEquipment 移除、ItemLocation 轉為 Carried、廣播 DeleteObject
        lift(&sender, &mut world, sid, 0x73, shirt_serial, 1);
        let self_out = drain_packets(&mut rx);
        let other_out = drain_packets(&mut other_rx);
        assert!(
            self_out
                .iter()
                .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == shirt_serial)),
            "自己應收到上衣的 DeleteObject，實際={self_out:?}"
        );
        assert!(
            other_out
                .iter()
                .any(|p| matches!(p, UoPacket::DeleteObject { serial } if *serial == shirt_serial)),
            "視野內觀察者應收到上衣的 DeleteObject，實際={other_out:?}"
        );
        assert!(
            !world
                .get::<PlayerEquipment>(p73)
                .is_some_and(|eq| eq.layers.iter().any(|(l, _)| *l == layer::SHIRT)),
            "PlayerEquipment.layers 應已移除 SHIRT"
        );
        assert_eq!(
            world.get::<ItemLocation>(shirt_entity),
            Some(&ItemLocation::Carried { by: p73 })
        );
        assert_eq!(
            world.get::<CarriedItem>(p73).map(|c| c.origin),
            Some(LiftOrigin::Equipped {
                layer: layer::SHIRT
            })
        );

        // 2. 丟向無效容器時，衣服應回彈回原穿戴層級並廣播 EquipUpdate (0x2E) + LiftReject
        drop_at(
            &sender,
            &mut world,
            sid,
            0x73,
            shirt_serial,
            0,
            0,
            0x9999_0001,
        );
        let self_out = drain_packets(&mut rx);
        let other_out = drain_packets(&mut other_rx);
        assert!(
            self_out
                .iter()
                .any(|p| matches!(p, UoPacket::LiftReject { .. }))
        );
        assert!(
            self_out.iter().any(|p| matches!(
                p,
                UoPacket::EquipUpdate {
                    item_serial,
                    layer: layer::SHIRT,
                    parent_serial: 0x73,
                    ..
                } if *item_serial == shirt_serial
            )),
            "自己應收到回彈 EquipUpdate，實際={self_out:?}"
        );
        assert!(
            other_out.iter().any(|p| matches!(
                p,
                UoPacket::EquipUpdate {
                    item_serial,
                    layer: layer::SHIRT,
                    parent_serial: 0x73,
                    ..
                } if *item_serial == shirt_serial
            )),
            "觀察者應收到回彈 EquipUpdate，實際={other_out:?}"
        );
        assert_eq!(
            world.get::<ItemLocation>(shirt_entity),
            Some(&ItemLocation::Equipped {
                owner: p73,
                layer: layer::SHIRT,
            })
        );

        // 3. 再次脫下並放入背包指定座標 (88, 66)，不應誤觸任務拾取事件
        lift(&sender, &mut world, sid, 0x73, shirt_serial, 1);
        drain_packets(&mut rx);
        drain_packets(&mut other_rx);
        let bp = backpack_serial(0x73);
        drop_at(&sender, &mut world, sid, 0x73, shirt_serial, 88, 66, bp);
        let self_out = drain_packets(&mut rx);
        assert!(
            self_out.iter().any(|p| matches!(
                p,
                UoPacket::AddToContainer(info)
                    if info.serial == shirt_serial && info.container == bp && info.x == 88 && info.y == 66
            )),
            "脫下的上衣應可放入背包並保留座標 (88, 66)，實際={self_out:?}"
        );
        assert_eq!(
            world.get::<ItemLocation>(shirt_entity),
            Some(&ItemLocation::Backpack { owner: p73 })
        );
        let detailed = world.resource::<Messages<DetailedItemPickedUpEvent>>();
        let mut cursor = detailed.get_cursor();
        assert_eq!(
            cursor.read(detailed).count(),
            0,
            "脫裝入包不應觸發地面拾取事件"
        );

        // 4. 固定層（背包與髮型）仍禁止卸除
        lift(&sender, &mut world, sid, 0x73, bp_item_serial, 1);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(
            |p| matches!(p, UoPacket::LiftReject { reason } if *reason == reject::CANNOT_LIFT)
        ));

        lift(&sender, &mut world, sid, 0x73, hair_info.serial, 1);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(
            |p| matches!(p, UoPacket::LiftReject { reason } if *reason == reject::CANNOT_LIFT)
        ));

        // 5. 他人不可卸除自己身上的穿戴物品
        lift(&sender, &mut world, other_sid, 0x74, shoes_serial, 1);
        let out = drain_packets(&mut other_rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::LiftReject { reason } if *reason == reject::BELONGS_TO_OTHER
            )),
            "他人嘗試卸除應被拒絕 BELONGS_TO_OTHER，實際={out:?}"
        );
    }

    #[test]
    fn test_drop_backpack_item_to_ground_and_relog_does_not_duplicate() {
        use crate::core::network_bridge::PlayerInitProfile;

        let (mut world, sender) = setup();
        let (sid1, mut rx1) = join(&mut world, &sender, 0x81, 100, 100);
        drain_packets(&mut rx1);

        let p1 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid1)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");
        let dagger_entity = world
            .get::<Inventory>(p1)
            .expect("應有 Inventory")
            .items
            .iter()
            .copied()
            .find(|&e| {
                world
                    .get::<Item>(e)
                    .is_some_and(|i| i.item_id == ITEM_ID_DAGGER)
            })
            .expect("新手背包應有匕首");
        let dagger_serial = serial_of(&world, dagger_entity).expect("匕首應有序列號");

        // 1. 將匕首丟到地上
        lift(&sender, &mut world, sid1, 0x81, dagger_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerDropItem {
                session_id: sid1,
                player_serial: 0x81,
                item_serial: dagger_serial,
                x: 101,
                y: 100,
                z: 0,
                container: DROP_TO_GROUND,
            },
        );
        assert_eq!(
            world.get::<ItemLocation>(dagger_entity),
            Some(&ItemLocation::Ground)
        );

        let saved_items = world
            .get::<PersistedPlayerItems>(p1)
            .cloned()
            .expect("丟棄後應更新 PersistedPlayerItems");
        assert!(
            !saved_items
                .backpack
                .iter()
                .any(|entry| entry.item.item_id == ITEM_ID_DAGGER),
            "快照背包不應再包含已丟棄的匕首"
        );

        // 2. 斷線並以 saved_items 重登
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionDisconnected {
                session_id: sid1,
                account: Some("acc129".to_string()),
                player_serial: Some(0x81),
                player_entity_id: Some(0x81),
                persist_reply: None,
            },
        );
        assert!(
            world.get::<Item>(dagger_entity).is_some()
                && world.get::<ItemLocation>(dagger_entity) == Some(&ItemLocation::Ground),
            "斷線後地面上的匕首應仍保留於世界"
        );

        let sid2 = sender.allocate_session_id();
        let (out_tx2, mut rx2) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: out_tx2,
            },
        );
        let mut relog_profile = PlayerInitProfile::default();
        relog_profile.items = Some(saved_items);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "acc129".to_string(),
                character_name: "P129".to_string(),
                player_serial: 0x81,
                player_entity_id: 0x81,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(relog_profile),
            },
        );
        let enter_packets = drain_packets(&mut rx2);
        assert!(
            enter_packets.iter().any(|p| matches!(
                p,
                UoPacket::WorldItem { serial, item_id, .. }
                    if *serial == dagger_serial && *item_id == ITEM_ID_DAGGER
            )),
            "重登時地面匕首應由 WorldItem 送出"
        );

        let p2 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid2)
            .and_then(|e| e.ecs_entity)
            .expect("重登應有玩家實體");
        let inv_items = &world.get::<Inventory>(p2).expect("應有 Inventory").items;
        assert_eq!(
            inv_items.len(),
            2,
            "重登後背包應只剩金幣與繃帶，不應再有匕首"
        );
        assert!(!inv_items.iter().any(|&e| {
            world
                .get::<Item>(e)
                .is_some_and(|i| i.item_id == ITEM_ID_DAGGER)
        }));
        let gold_amounts: Vec<u16> = inv_items
            .iter()
            .filter_map(|&e| world.get::<Item>(e))
            .filter(|i| i.item_id == ITEM_ID_GOLD)
            .map(|i| i.amount)
            .collect();
        assert_eq!(gold_amounts, vec![100], "重登不應重複發放新手金幣");

        let ground_daggers = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(it, loc)| it.item_id == ITEM_ID_DAGGER && **loc == ItemLocation::Ground)
            .count();
        assert_eq!(ground_daggers, 1, "世界上應只有地上的 1 把匕首");
    }

    #[test]
    fn test_empty_backpack_after_dropping_all_items_does_not_respawn_starter_items() {
        use crate::core::network_bridge::PlayerInitProfile;

        let (mut world, sender) = setup();
        let (sid1, _rx1) = join(&mut world, &sender, 0x82, 100, 100);
        let p1 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid1)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        let inv_entities = world
            .get::<Inventory>(p1)
            .expect("應有 Inventory")
            .items
            .clone();
        for item_entity in inv_entities {
            let s = serial_of(&world, item_entity).expect("物品應有序列號");
            // ClassicUO 0x07 一律攜帶實際數量（整堆拾起 = 原堆數量）；0 為無效請求會被 0x27 回彈
            let amount = world
                .get::<Item>(item_entity)
                .map(|i| i.amount)
                .unwrap_or(1);
            lift(&sender, &mut world, sid1, 0x82, s, amount);
            send(
                &sender,
                &mut world,
                NetToEcsCommand::PlayerDropItem {
                    session_id: sid1,
                    player_serial: 0x82,
                    item_serial: s,
                    x: 100,
                    y: 101,
                    z: 0,
                    container: DROP_TO_GROUND,
                },
            );
        }

        let saved_items = world
            .get::<PersistedPlayerItems>(p1)
            .cloned()
            .expect("應有 PersistedPlayerItems");
        assert!(saved_items.backpack.is_empty(), "全部丟出後快照背包應為空");

        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionDisconnected {
                session_id: sid1,
                account: Some("acc130".to_string()),
                player_serial: Some(0x82),
                player_entity_id: Some(0x82),
                persist_reply: None,
            },
        );

        let sid2 = sender.allocate_session_id();
        let (out_tx2, _rx2) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: out_tx2,
            },
        );
        let mut relog_profile = PlayerInitProfile::default();
        relog_profile.items = Some(saved_items);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "acc130".to_string(),
                character_name: "P130".to_string(),
                player_serial: 0x82,
                player_entity_id: 0x82,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(relog_profile),
            },
        );

        let p2 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid2)
            .and_then(|e| e.ecs_entity)
            .expect("重登應有玩家實體");
        assert!(
            world
                .get::<Inventory>(p2)
                .expect("應有 Inventory")
                .items
                .is_empty(),
            "空背包快照重登後不應重新發放新手道具"
        );
    }

    #[test]
    fn test_pickup_ground_item_into_backpack_persists_without_ground_duplicate() {
        use crate::core::network_bridge::PlayerInitProfile;

        let (mut world, sender) = setup();
        let (sid1, _rx1) = join(&mut world, &sender, 0x83, 100, 100);
        let (herb_entity, herb_serial) =
            spawn_ground_item(&mut world, herb(), 101, 100, 0, 0).expect("應能生成地面物品");

        lift(&sender, &mut world, sid1, 0x83, herb_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid1,
            0x83,
            herb_serial,
            64,
            72,
            backpack_serial(0x83),
        );

        let p1 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid1)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");
        let saved_items = world
            .get::<PersistedPlayerItems>(p1)
            .cloned()
            .expect("應有 PersistedPlayerItems");
        assert!(saved_items.backpack.iter().any(|e| e.item.item_id == 0x0F85
            && e.container_x == Some(64)
            && e.container_y == Some(72)));

        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionDisconnected {
                session_id: sid1,
                account: Some("acc131".to_string()),
                player_serial: Some(0x83),
                player_entity_id: Some(0x83),
                persist_reply: None,
            },
        );
        assert!(
            !world.entities().contains(herb_entity),
            "撿入背包的物品離線後不應留在地面"
        );

        let sid2 = sender.allocate_session_id();
        let (out_tx2, _rx2) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: out_tx2,
            },
        );
        let mut relog_profile = PlayerInitProfile::default();
        relog_profile.items = Some(saved_items);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "acc131".to_string(),
                character_name: "P131".to_string(),
                player_serial: 0x83,
                player_entity_id: 0x83,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(relog_profile),
            },
        );

        let p2 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid2)
            .and_then(|e| e.ecs_entity)
            .expect("重登應有玩家實體");
        let inv_items = &world.get::<Inventory>(p2).expect("應有 Inventory").items;
        let restored_herb = inv_items
            .iter()
            .copied()
            .find(|&e| world.get::<Item>(e).is_some_and(|i| i.item_id == 0x0F85))
            .expect("重登後背包應包含撿起的草藥");
        assert_eq!(
            world.get::<ContainerPosition>(restored_herb),
            Some(&ContainerPosition { x: 64, y: 72 })
        );
        let ground_herbs = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(it, loc)| it.item_id == 0x0F85 && **loc == ItemLocation::Ground)
            .count();
        assert_eq!(ground_herbs, 0, "地面不應有草藥殘留");
    }

    #[test]
    fn test_stack_split_drop_to_ground_and_relog_preserves_total_amount() {
        use crate::core::network_bridge::PlayerInitProfile;

        let (mut world, sender) = setup();
        let (sid1, _rx1) = join(&mut world, &sender, 0x84, 100, 100);
        let p1 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid1)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");
        let gold_entity = world
            .get::<Inventory>(p1)
            .expect("應有 Inventory")
            .items
            .iter()
            .copied()
            .find(|&e| {
                world
                    .get::<Item>(e)
                    .is_some_and(|i| i.item_id == ITEM_ID_GOLD)
            })
            .expect("應有初始金幣 100");
        let gold_serial = serial_of(&world, gold_entity).expect("金幣應有序列號");

        // 從背包拆分 30 金幣並丟到地面
        lift(&sender, &mut world, sid1, 0x84, gold_serial, 30);
        let carried_gold_serial = world
            .get::<CarriedItem>(p1)
            .and_then(|c| serial_of(&world, c.item))
            .expect("游標上應有拆出的金幣");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerDropItem {
                session_id: sid1,
                player_serial: 0x84,
                item_serial: carried_gold_serial,
                x: 101,
                y: 100,
                z: 0,
                container: DROP_TO_GROUND,
            },
        );

        let saved_items = world
            .get::<PersistedPlayerItems>(p1)
            .cloned()
            .expect("應有 PersistedPlayerItems");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionDisconnected {
                session_id: sid1,
                account: Some("acc132".to_string()),
                player_serial: Some(0x84),
                player_entity_id: Some(0x84),
                persist_reply: None,
            },
        );

        let sid2 = sender.allocate_session_id();
        let (out_tx2, _rx2) = sender.create_outbound_channel();
        let addr: SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        send(
            &sender,
            &mut world,
            NetToEcsCommand::SessionConnected {
                session_id: sid2,
                addr,
                outbound_tx: out_tx2,
            },
        );
        let mut relog_profile = PlayerInitProfile::default();
        relog_profile.items = Some(saved_items);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEnterWorld {
                session_id: sid2,
                account: "acc132".to_string(),
                character_name: "P132".to_string(),
                player_serial: 0x84,
                player_entity_id: 0x84,
                x: 100,
                y: 100,
                z: 0,
                map_id: 0,
                facing: 0,
                profile: Box::new(relog_profile),
            },
        );

        let p2 = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid2)
            .and_then(|e| e.ecs_entity)
            .expect("重登應有玩家實體");
        let bp_gold: u16 = world
            .get::<Inventory>(p2)
            .expect("應有 Inventory")
            .items
            .iter()
            .filter_map(|&e| world.get::<Item>(e))
            .filter(|i| i.item_id == ITEM_ID_GOLD)
            .map(|i| i.amount)
            .sum();
        let ground_gold: u16 = world
            .query::<(&Item, &ItemLocation)>()
            .iter(&world)
            .filter(|(i, loc)| i.item_id == ITEM_ID_GOLD && **loc == ItemLocation::Ground)
            .map(|(i, _)| i.amount)
            .sum();
        assert_eq!(bp_gold, 70, "背包應保留 70 金幣");
        assert_eq!(ground_gold, 30, "地上應有 30 金幣");
        assert_eq!(bp_gold + ground_gold, 100, "總金幣數量應守恆");
    }

    #[test]
    fn test_equip_request_0x13_from_backpack_updates_equipment_and_broadcasts_0x2e() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x85, 100, 100);
        let (_other_sid, mut other_rx) = join(&mut world, &sender, 0x86, 102, 100);
        drain_packets(&mut rx);
        drain_packets(&mut other_rx);

        let Some(player) = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
        else {
            assert!(false, "應有玩家實體");
            return;
        };

        // 在背包放入一件長袍（外衣層 0x16）
        let robe_entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_ROBE,
                    color: 0x044E,
                    name: "Robe".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 40, y: 60 },
            ))
            .id();
        let robe_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(robe_entity);
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(robe_entity, 1))
        );
        sync_backpack_container(&mut world, player, robe_entity, true);

        // 拾起並透過 0x13 穿戴到 OUTER_TORSO
        lift(&sender, &mut world, sid, 0x85, robe_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0x85,
                item_serial: robe_serial,
                layer: layer::OUTER_TORSO,
                target_serial: 0x85,
            },
        );

        let self_out = drain_packets(&mut rx);
        let other_out = drain_packets(&mut other_rx);
        assert!(
            !self_out
                .iter()
                .any(|p| matches!(p, UoPacket::LiftReject { .. }))
        );
        assert!(self_out.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                item_id,
                layer,
                parent_serial: 0x85,
                hue: 0x044E,
            } if *item_serial == robe_serial
                && *item_id == ITEM_ID_ROBE
                && *layer == layer::OUTER_TORSO
        )));
        assert!(other_out.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                layer,
                parent_serial: 0x85,
                ..
            } if *item_serial == robe_serial && *layer == layer::OUTER_TORSO
        )));

        assert!(world.get::<CarriedItem>(player).is_none());
        assert_eq!(
            world.get::<ItemLocation>(robe_entity),
            Some(&ItemLocation::Equipped {
                owner: player,
                layer: layer::OUTER_TORSO,
            })
        );
        assert!(
            world
                .get::<PlayerEquipment>(player)
                .is_some_and(|eq| eq.layers.contains(&(layer::OUTER_TORSO, robe_entity)))
        );
        assert!(world.get::<PersistedPlayerItems>(player).is_some_and(|p| {
            p.equipped
                .iter()
                .any(|e| e.layer == layer::OUTER_TORSO && e.item.item_id == ITEM_ID_ROBE)
        }));
        assert!(
            equipped_items_for(&world, player)
                .iter()
                .any(|info| info.serial == robe_serial && info.layer == layer::OUTER_TORSO)
        );
    }

    #[test]
    fn test_equip_request_0x13_rejects_occupied_or_invalid_layer_and_bounces() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x87, 100, 100);
        drain_packets(&mut rx);

        let Some(player) = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
        else {
            assert!(false, "應有玩家實體");
            return;
        };

        // 玩家初始已穿戴襯衫 (layer::SHIRT)，再放第二件襯衫至背包
        let extra_shirt = world
            .spawn((
                Item {
                    item_id: ITEM_ID_SHIRT,
                    name: "Extra Shirt".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 50, y: 70 },
            ))
            .id();
        let extra_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(extra_shirt);
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(extra_shirt, 1))
        );
        sync_backpack_container(&mut world, player, extra_shirt, true);

        // 1. 嘗試穿到已被佔用的 SHIRT 層 -> 應回彈回背包並送出 0x27
        lift(&sender, &mut world, sid, 0x87, extra_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0x87,
                item_serial: extra_serial,
                layer: layer::SHIRT,
                target_serial: 0x87,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert_eq!(
            world.get::<ItemLocation>(extra_shirt),
            Some(&ItemLocation::Backpack { owner: player })
        );
        assert!(world.get::<CarriedItem>(player).is_none());

        // 2. 嘗試穿到禁止層位 BACKPACK -> 同樣應回彈
        lift(&sender, &mut world, sid, 0x87, extra_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0x87,
                item_serial: extra_serial,
                layer: layer::BACKPACK,
                target_serial: 0x87,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert_eq!(
            world.get::<ItemLocation>(extra_shirt),
            Some(&ItemLocation::Backpack { owner: player })
        );
    }

    #[test]
    fn test_drop_0x08_wearable_on_player_serial_equips_when_layer_free() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x88, 100, 100);
        drain_packets(&mut rx);

        let Some(player) = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
        else {
            assert!(false, "應有玩家實體");
            return;
        };

        // 先脫下原本穿的襯衫，使 layer::SHIRT 空出
        let shirt_entity = world.get::<PlayerEquipment>(player).and_then(|eq| {
            eq.layers
                .iter()
                .find(|(l, _)| *l == layer::SHIRT)
                .map(|(_, e)| *e)
        });
        let Some(shirt_entity) = shirt_entity else {
            assert!(false, "玩家應有預設襯衫");
            return;
        };
        let Some(shirt_serial) = serial_of(&world, shirt_entity) else {
            assert!(false, "襯衫應有序列號");
            return;
        };

        lift(&sender, &mut world, sid, 0x88, shirt_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x88,
            shirt_serial,
            50,
            60,
            backpack_serial(0x88),
        );
        drain_packets(&mut rx);

        // 再從背包拾起並透過 0x08 拖至 player_serial 穿回身上
        lift(&sender, &mut world, sid, 0x88, shirt_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x88,
            shirt_serial,
            u16::MAX,
            u16::MAX,
            0x88,
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                layer,
                parent_serial: 0x88,
                ..
            } if *item_serial == shirt_serial && *layer == layer::SHIRT
        )));
        assert_eq!(
            world.get::<ItemLocation>(shirt_entity),
            Some(&ItemLocation::Equipped {
                owner: player,
                layer: layer::SHIRT,
            })
        );
    }

    #[test]
    fn test_drop_into_nested_backpack_container_keeps_views_and_lift_in_sync() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x90, 100, 100);
        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        let bag_entity = world
            .spawn((
                Item {
                    item_id: 0x0E76,
                    weight: 2,
                    movable: true,
                    name: "Bag".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                Container::default(),
            ))
            .id();
        let bag_serial = {
            let mut mapping = world.resource_mut::<EntityMappingManager>();
            let serial = allocate_item_serial(&mapping).expect("應可分配袋子序列號");
            assert!(mapping.register_entity_with_serial(bag_entity, serial));
            serial
        };
        assert!(
            world
                .get_mut::<Inventory>(player)
                .expect("應有 Inventory")
                .add_item(bag_entity, 2)
        );
        let root = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("應有背包實體");
        world
            .get_mut::<Container>(root)
            .expect("應有背包容器")
            .items
            .push(bag_entity);

        let dagger_entity = world
            .get::<Inventory>(player)
            .expect("應有 Inventory")
            .items
            .iter()
            .copied()
            .find(|&e| {
                world
                    .get::<Item>(e)
                    .is_some_and(|i| i.item_id == ITEM_ID_DAGGER)
            })
            .expect("背包應有新手匕首");
        let dagger_serial = serial_of(&world, dagger_entity).expect("匕首應有序列號");
        drain_packets(&mut rx);

        lift(&sender, &mut world, sid, 0x90, dagger_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x90,
            dagger_serial,
            10,
            12,
            bag_serial,
        );
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::AddToContainer(info)
                if info.serial == dagger_serial
                    && info.container == bag_serial
                    && info.x == 10
                    && info.y == 12
        )));

        assert!(
            world
                .get::<Container>(bag_entity)
                .expect("袋子應有容器元件")
                .items
                .contains(&dagger_entity)
        );
        assert!(
            !world
                .get::<Container>(root)
                .expect("應有背包容器")
                .items
                .contains(&dagger_entity),
            "子容器物品不應同時留在根背包"
        );
        assert_eq!(
            world.get::<ItemLocation>(dagger_entity),
            Some(&ItemLocation::Backpack { owner: player })
        );
        assert!(
            world
                .get::<PersistedPlayerItems>(player)
                .expect("應有物品快照")
                .backpack
                .iter()
                .any(|entry| entry.item.item_id == ITEM_ID_DAGGER),
            "投入子容器的物品仍須納入持久化快照"
        );

        // 根背包視圖不應再顯示子容器內的匕首
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x90,
                item_serial: backpack_serial(0x90),
            },
        );
        let packets = drain_packets(&mut rx);
        let root_view = packets
            .iter()
            .find_map(|p| match p {
                UoPacket::ContainerContent { items } => Some(items.clone()),
                _ => None,
            })
            .expect("應下發根背包內容");
        assert!(!root_view.iter().any(|i| i.serial == dagger_serial));

        // 開啟子容器應可看到匕首
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x90,
                item_serial: bag_serial,
            },
        );
        let packets = drain_packets(&mut rx);
        let bag_view = packets
            .iter()
            .find_map(|p| match p {
                UoPacket::ContainerContent { items } => Some(items.clone()),
                _ => None,
            })
            .expect("應下發子容器內容");
        assert!(
            bag_view
                .iter()
                .any(|i| i.serial == dagger_serial && i.container == bag_serial)
        );

        // 從子容器拾起後，袋子內不應殘留
        lift(&sender, &mut world, sid, 0x90, dagger_serial, 1);
        assert!(
            !world
                .get::<Container>(bag_entity)
                .expect("袋子應有容器元件")
                .items
                .contains(&dagger_entity),
            "拾起子容器物品後須自容器清單移除"
        );
    }
    #[test]
    fn test_open_bank_box_sends_container_equip_and_keeps_items() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x60, 100, 100);
        drain_packets(&mut rx);

        let bank_serial = bank_box_serial(0x60);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: bank_serial,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::EquipUpdate {
                    item_serial,
                    layer,
                    parent_serial,
                    ..
                } if *item_serial == bank_serial
                    && *layer == layer::BANK_BOX
                    && *parent_serial == 0x60
            )),
            "首次開啟銀行箱應下發 0x2E 裝備，實際={out:?}"
        );
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id: BANK_BOX_GUMP_ID }
                    if *serial == bank_serial
            )),
            "應下發 0x24 銀行箱容器，實際={out:?}"
        );
        assert!(
            out.iter()
                .any(|p| matches!(p, UoPacket::ContainerContent { .. }))
        );

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x60)
            .expect("應有玩家");
        let bank_entity = world
            .get::<BankBox>(player)
            .expect("應有 BankBox")
            .container;
        let gold_entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 75,
                    weight: 75,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 20, y: 20 },
            ))
            .id();
        let gold_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut mapping| mapping.register_entity(gold_entity))
            .expect("應有 EntityMappingManager");
        assert!(
            world
                .get_mut::<Container>(bank_entity)
                .is_some_and(|mut container| container.add_item(gold_entity, 75))
        );

        drain_packets(&mut rx);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: bank_serial,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::ContainerContent { items }
                    if items.iter().any(|i| i.serial == gold_serial && i.amount == 75)
            )),
            "重開銀行箱應保留既有物品，實際={out:?}"
        );
        assert!(
            !out.iter()
                .any(|p| matches!(p, UoPacket::EquipUpdate { .. })),
            "重開銀行箱不應重複下發 0x2E"
        );
    }

    #[test]
    fn test_open_bank_box_reports_failure_instead_of_silently_swallowing_it() {
        // 情境 1：有會話但無法取得序列號（EntityMappingManager 缺失）→ 應下發系統訊息
        let (mut world, sender) = setup();
        let (_sid, mut rx) = join(&mut world, &sender, 0x6A, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x6A);

        world.remove_resource::<EntityMappingManager>();
        open_bank_box(&mut world, player);
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::MessageUnicode { text, .. } if text.contains("無法開啟")
            )),
            "銀行箱開啟失敗時應下發系統訊息，實際={out:?}"
        );

        // 情境 2：連 SessionLink 都缺失 → 仍不得 panic、不得下發任何封包
        let (mut world, sender) = setup();
        let (_sid, mut rx) = join(&mut world, &sender, 0x6B, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x6B);

        world.entity_mut(player).remove::<SessionLink>();
        open_bank_box(&mut world, player);
        let out = drain_packets(&mut rx);
        assert!(
            out.is_empty(),
            "缺 SessionLink 時無處可送訊息，不應下發任何封包，實際={out:?}"
        );
    }

    #[test]
    fn test_bank_box_serial_never_collides_with_backpack_serial_on_high_bit29() {
        // 回歸：玩家序列號含 bit 29（0x2000_0000，例如 0x256B38BA / 0x3FFF_FFFF）時，
        // 舊式 `0x6000_0000 | p` 與 `backpack_serial` 的 `0x4000_0000 | p` 會撞號，
        // 導致銀行箱推導序列號被背包佔用、被迫改配新號而開箱身分不穩定。
        let samples = [
            0x0000_0001u32,
            0x0DAE_6696, // allen：不含 bit 29，舊公式本來就正確
            0x1FFF_FFFF, // 邊界：最大不含 bit 29
            0x2000_0000, // 邊界：最小含 bit 29
            0x256B_38BA, // mimi：實際回報症狀的角色
            0x3FFF_FFFF, // 邊界：最大玩家序列號
        ];

        for serial in samples {
            let bp = backpack_serial(serial);
            let bank = bank_box_serial(serial);
            assert_ne!(
                bp, bank,
                "背包與銀行箱序列號不得相同: player=0x{serial:08X} bp=0x{bp:08X}"
            );
            assert!(
                (0x4000_0000..0x8000_0000).contains(&bank),
                "銀行箱序列號須落在 Item 區間: player=0x{serial:08X} bank=0x{bank:08X}"
            );
            // 舊公式（0x6000_0000 | p）在 bit 29 未設時結果不變，確保既有角色序列號不受影響。
            if serial & 0x2000_0000 == 0 {
                assert_eq!(bank, 0x6000_0000 | serial);
            }
        }

        // 全區間縮樣掃描：任兩者的碰撞都不允許出現
        for serial in (0..0x4000_0000u32).step_by(0x00FF_FFFF) {
            assert_ne!(backpack_serial(serial), bank_box_serial(serial));
        }
    }

    #[test]
    fn test_open_bank_box_for_player_with_bit29_serial_uses_derived_serial() {
        let (mut world, sender) = setup();
        // mimi 的實際序列號：含 bit 29，舊公式會與背包撞號
        let (_sid, mut rx) = join(&mut world, &sender, 0x256B_38BA, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x256B_38BA);

        let opened = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");
        assert_eq!(opened.status, BankBoxOpenStatus::Created);
        assert_eq!(
            opened.serial,
            bank_box_serial(0x256B_38BA),
            "應沿用推導序列號，不得因與背包撞號而改配"
        );
        assert_ne!(
            opened.serial,
            backpack_serial(0x256B_38BA),
            "銀行箱序列號必須與背包序列號不同"
        );
    }

    #[test]
    fn test_capture_player_items_recovers_orphaned_bank_items_after_container_drift() {
        let (mut world, sender) = setup();
        let (_sid, mut rx) = join(&mut world, &sender, 0x256B_38BA, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x256B_38BA);

        // 模擬「舊銀行容器」：物品掛在 BankBox 位置但不屬於 BankBox 元件目前指向的容器
        let orphan_gold = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 350,
                    weight: 350,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::BankBox { owner: player },
            ))
            .id();
        let orphan_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut m| m.register_item(orphan_gold))
            .expect("應註冊序列號");

        // 目前 BankBox 指向一個空容器（容器身分漂移後的情形）
        let empty_container = world
            .spawn((
                Item {
                    item_id: ITEM_ID_BANK_BOX,
                    amount: 1,
                    weight: 0,
                    movable: false,
                    name: "Bank Box".to_string(),
                    ..Item::default()
                },
                Container::default(),
                ItemLocation::Equipped {
                    owner: player,
                    layer: layer::BANK_BOX,
                },
            ))
            .id();
        world.entity_mut(player).insert(BankBox {
            container: empty_container,
            serial: bank_box_serial(0x256B_38BA),
        });

        let captured = capture_player_items(&world, player);
        assert_eq!(
            captured.bank_box.len(),
            1,
            "空容器時應回收孤兒銀行物品，實際={:?}",
            captured.bank_box
        );
        assert_eq!(captured.bank_box[0].item.item_id, ITEM_ID_GOLD);
        assert_eq!(captured.bank_box[0].item.amount, 350);
        assert_eq!(captured.bank_box[0].serial, Some(orphan_serial));
    }

    #[test]
    fn test_capture_player_items_uses_container_contents_when_present() {
        let (mut world, sender) = setup();
        let (_sid, mut rx) = join(&mut world, &sender, 0x256B_38BA, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, 0x256B_38BA);

        let opened = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");
        // 容器內有物品，同時外面還有一件孤兒：正常路徑只取容器內容，不重複回收
        let in_container = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 20,
                    weight: 20,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::BankBox { owner: player },
            ))
            .id();
        world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut m| m.register_item(in_container));
        world
            .get_mut::<Container>(opened.container)
            .expect("銀行容器應存在")
            .add_item(in_container, 20);

        let captured = capture_player_items(&world, player);
        assert_eq!(
            captured.bank_box.len(),
            1,
            "容器非空時不應觸發孤兒回收，實際={:?}",
            captured.bank_box
        );
        assert_eq!(captured.bank_box[0].item.amount, 20);
    }

    #[test]
    fn test_open_bank_box_recovers_when_existing_container_serial_collides() {
        let (mut world, sender) = setup();
        let player_serial = 0x6C;
        let (_sid, mut rx) = join(&mut world, &sender, player_serial, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, player_serial);

        // 先讓其他實體佔用推導序列號，模擬序列號碰撞
        let expected_serial = bank_box_serial(player_serial);
        let blocker = world.spawn_empty().id();
        assert!(
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity_with_serial(blocker, expected_serial)
        );

        // 建立一個無序號的既有銀行容器（內含金幣）
        let gold = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 250,
                    ..Item::default()
                },
                ItemLocation::BankBox { owner: player },
            ))
            .id();
        let gold_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_item(gold);
        world
            .entity_mut(gold)
            .insert(NetworkSerial::new(gold_serial));

        let existing_container = world
            .spawn((
                Item {
                    item_id: ITEM_ID_BANK_BOX,
                    amount: 1,
                    movable: false,
                    name: "Bank Box".to_string(),
                    ..Item::default()
                },
                Container {
                    max_items: BANK_BOX_MAX_ITEMS,
                    max_weight: BANK_BOX_MAX_WEIGHT,
                    items: vec![gold],
                    ..Container::default()
                },
                ItemLocation::Equipped {
                    owner: player,
                    layer: layer::BANK_BOX,
                },
            ))
            .id();

        let opened = open_or_load_bank_box(&mut world, player).expect("既有容器應透過改配序列號成功載入");
        assert_eq!(opened.container, existing_container);
        assert_eq!(opened.status, BankBoxOpenStatus::Loaded);
        assert_ne!(opened.serial, expected_serial);
        assert_eq!(opened.item_count, 1);
    }

    #[test]
    fn test_open_bank_box_repairs_mismatched_bank_box_component_serial() {
        let (mut world, sender) = setup();
        let player_serial = 0x6D;
        let (_sid, mut rx) = join(&mut world, &sender, player_serial, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, player_serial);

        let first = open_or_load_bank_box(&mut world, player).expect("首次應建立銀行箱");
        drain_packets(&mut rx);

        // 模擬 BankBox 元件序列號與映射表實際序列號不符
        world.entity_mut(player).insert(BankBox {
            container: first.container,
            serial: 0x5FFF_FFFF,
        });

        let reopened = open_or_load_bank_box(&mut world, player).expect("應自動同步修正序列號");
        assert_eq!(reopened.status, BankBoxOpenStatus::Loaded);
        assert_eq!(reopened.serial, first.serial);
        assert_eq!(
            world.get::<BankBox>(player).map(|b| b.serial),
            Some(first.serial)
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::EquipUpdate { item_serial, .. } if *item_serial == first.serial
            )),
            "修正序列號時應補發 0x2E 同步正確序號"
        );
    }

    #[test]
    fn test_open_or_load_bank_box_loads_existing_container_when_index_missing() {
        let (mut world, sender) = setup();
        let (_sid, mut rx) = join(&mut world, &sender, 0x61, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x61)
            .expect("應有玩家");

        let created = open_or_load_bank_box(&mut world, player).expect("首次建立應成功");
        assert_eq!(created.status, BankBoxOpenStatus::Created);
        assert_eq!(created.serial, bank_box_serial(0x61));
        assert_eq!(created.item_count, 0);

        let gold_entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 50,
                    weight: 50,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 15, y: 15 },
            ))
            .id();
        let gold_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut mapping| mapping.register_entity(gold_entity))
            .expect("應有 EntityMappingManager");
        assert!(
            world
                .get_mut::<Container>(created.container)
                .is_some_and(|mut container| container.add_item(gold_entity, 50))
        );

        let existing = open_or_load_bank_box(&mut world, player).expect("重複開啟應成功");
        assert_eq!(existing.status, BankBoxOpenStatus::Existing);
        assert_eq!(existing.container, created.container);
        assert_eq!(existing.serial, created.serial);
        assert_eq!(existing.item_count, 1);

        // 模擬玩家重載／索引遺失：移除 BankBox 組件但保留世界中的 Layer 0x1D 容器實體
        world.entity_mut(player).remove::<BankBox>();
        drain_packets(&mut rx);

        let loaded = open_or_load_bank_box(&mut world, player).expect("應載入既有銀行箱容器");
        assert_eq!(loaded.status, BankBoxOpenStatus::Loaded);
        assert_eq!(loaded.container, created.container);
        assert_eq!(loaded.serial, created.serial);
        assert_eq!(loaded.item_count, 1);

        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                layer,
                parent_serial,
                ..
            } if *item_serial == created.serial
                && *layer == layer::BANK_BOX
                && *parent_serial == 0x61
        )));
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::ContainerOpen {
                serial,
                gump_id: BANK_BOX_GUMP_ID,
            } if *serial == created.serial
        )));
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::ContainerContent { items }
                if items.len() == 1 && items[0].serial == gold_serial && items[0].amount == 50
        )));
    }

    #[test]
    fn test_drop_into_bank_and_withdraw_gold_roundtrip() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x60, 100, 100);
        drain_packets(&mut rx);

        let bank_serial = bank_box_serial(0x60);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: bank_serial,
            },
        );
        drain_packets(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x60)
            .expect("應有玩家");
        let (_ground, ground_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: ITEM_ID_GOLD,
                amount: 100,
                weight: gold_stack_weight(100),
                name: "Gold".to_string(),
                ..Item::default()
            },
            100,
            100,
            0,
            0,
        )
        .expect("應生成地面金幣");

        lift(&sender, &mut world, sid, 0x60, ground_serial, 100);
        drain_packets(&mut rx);
        drop_to(&sender, &mut world, sid, 0x60, ground_serial, bank_serial);
        let events = drain_events(&mut rx);
        assert!(
            events.iter().any(|e| matches!(
                e,
                EcsToNetEvent::SendPacket(UoPacket::AddToContainer(info))
                    if info.container == bank_serial && info.serial == ground_serial
            )),
            "放入銀行箱應回送 0x25，實際={events:?}"
        );
        assert!(
            crate::core::sound::raw_sound_triples(&events).contains(&(
                crate::core::sound::SOUND_GOLD_DROP_LARGE,
                100,
                100,
                0
            )),
            "金幣放入銀行箱應回送 0x54 音效，實際={events:?}"
        );
        assert_eq!(bank_box_gold(&world, player), 100);

        let gold_before: u32 = world
            .get::<Inventory>(player)
            .map(|inventory| {
                inventory
                    .items
                    .iter()
                    .filter_map(|&entity| world.get::<Item>(entity))
                    .filter(|item| item.item_id == ITEM_ID_GOLD)
                    .map(|item| u32::from(item.amount))
                    .sum()
            })
            .unwrap_or_default();

        let withdrawn = bank_box_withdraw_gold(&mut world, player, 0x60, Some(40));
        assert_eq!(withdrawn, 40);
        assert_eq!(bank_box_gold(&world, player), 60);
        let backpack_gold: u32 = world
            .get::<Inventory>(player)
            .map(|inventory| {
                inventory
                    .items
                    .iter()
                    .filter_map(|&entity| world.get::<Item>(entity))
                    .filter(|item| item.item_id == ITEM_ID_GOLD)
                    .map(|item| u32::from(item.amount))
                    .sum()
            })
            .unwrap_or_default();
        assert_eq!(backpack_gold, gold_before + 40);

        let withdrawn = bank_box_withdraw_gold(&mut world, player, 0x60, None);
        assert_eq!(withdrawn, 60);
        assert_eq!(bank_box_gold(&world, player), 0);
    }

    #[test]
    fn test_double_click_sign_opens_read_only_gump() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x60, 100, 100);
        drain_packets(&mut rx);

        let (sign_entity, sign_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: 0x0E34,
                movable: false,
                name: "Sign".to_string(),
                ..Item::default()
            },
            100,
            100,
            0,
            0,
        )
        .expect("應生成告示牌");
        world.entity_mut(sign_entity).insert(SignComponent {
            title: "Welcome".to_string(),
            body: "Ardor UO".to_string(),
        });

        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: sign_serial,
            },
        );
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(
                p,
                UoPacket::GenericGump {
                    serial,
                    gump_id: SIGN_GUMP_ID,
                    text_lines,
                    ..
                } if *serial == sign_serial
                    && text_lines.iter().any(|line| line.contains("Welcome"))
            )),
            "雙擊告示牌應下發唯讀 Gump，實際={out:?}"
        );
    }

    #[test]
    fn test_double_click_npc_banker_vendor_and_paperdoll() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xE1, 1480, 1618);
        let _ = drain_packets(&mut rx);

        // 1. 銀行員 NPC
        let banker = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("銀行員"),
                Banker,
            ))
            .id();
        let banker_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(banker);

        handle_use_item(&mut world, sid, 0xE1, banker_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            evs.iter()
                .any(|e| matches!(e, UoPacket::ContainerOpen { .. })),
            "雙擊銀行員 NPC 應開啟銀行箱"
        );

        // 2. 商人 NPC
        let mut vendor_inv = VendorInventoryComponent::new();
        vendor_inv
            .for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_1234,
                item_id: 0x0F51,
                amount: 10,
                weight: 1,
                price: 25,
            });
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("鐵匠"),
                crate::core::network_bridge::UoAppearance {
                    body_type: 400,
                    ..Default::default()
                },
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        let vendor_links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("應建立商人購買層容器");

        handle_use_item(&mut world, sid, 0xE1, vendor_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                UoPacket::OpenBuyWindow { container_serial, items }
                    if *container_serial == vendor_links.shop_buy_serial && items.len() == 1
            )),
            "雙擊商人 NPC 應下發 0x74 OpenBuyWindow"
        );

        // 3. 一般／訓練師 NPC
        let trainer = world
            .spawn((
                Transform::new(Vec3::new(1483.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("劍術訓練師"),
            ))
            .id();
        let trainer_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(trainer);

        handle_use_item(&mut world, sid, 0xE1, trainer_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                UoPacket::OpenPaperdoll { serial, text, .. }
                    if *serial == trainer_serial && text == "劍術訓練師"
            )),
            "雙擊訓練師／一般 NPC 應開啟紙娃娃並帶出名稱"
        );

        // 4. 非人形動物與怪物（陸行鳥 219、巨鼠 215、牛蛙 81、毒蛇 52）不得開啟人類紙娃娃
        for (body_id, label) in [
            (219u16, "陸行鳥"),
            (215, "巨鼠"),
            (81, "牛蛙"),
            (52, "毒蛇"),
        ] {
            let creature = world
                .spawn((
                    Transform::new(Vec3::new(1484.0, 1618.0, 20.0), 0, 0),
                    Mobile::default(),
                    UoAppearance {
                        body_type: body_id,
                        ..UoAppearance::default()
                    },
                    Tag::new(label),
                ))
                .id();
            let creature_serial = world
                .resource_mut::<EntityMappingManager>()
                .register_entity(creature);

            handle_use_item(&mut world, sid, 0xE1, creature_serial | 0x8000_0000);
            let evs = drain_packets(&mut rx);
            assert!(
                !evs.iter()
                    .any(|e| matches!(e, UoPacket::OpenPaperdoll { .. })),
                "雙擊非人形生物 {label} (body={body_id}) 不應開啟人類紙娃娃，實際={evs:?}"
            );
        }
    }

    #[test]
    fn test_double_click_dead_vendor_does_not_open_buy_window() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xE1, 1480, 1618);
        let _ = drain_packets(&mut rx);

        let mut vendor_inv = VendorInventoryComponent::new();
        vendor_inv
            .for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_1234,
                item_id: 0x0F51,
                amount: 10,
                weight: 1,
                price: 25,
            });
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("鐵匠"),
                vendor_inv,
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 100,
                    ..Default::default()
                },
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);

        handle_use_item(&mut world, sid, 0xE1, vendor_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                UoPacket::OpenBuyWindow { .. }
            )),
            "雙擊死亡商人 NPC 不得下發 0x74 OpenBuyWindow"
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                UoPacket::MessageUnicode { text, .. }
                    if text == "附近沒有可交易的商人。"
            )),
            "雙擊死亡商人 NPC 應回覆不可交易訊息，實際={evs:?}"
        );
    }

    #[test]
    fn test_double_click_non_vendor_roles_with_inventory_reach_role_interaction_not_vendor() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xE2, 1480, 1618);
        let _ = drain_packets(&mut rx);

        let mut vendor_inv = VendorInventoryComponent::new();
        vendor_inv
            .for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_2234,
                item_id: 0x0F51,
                amount: 5,
                weight: 1,
                price: 25,
            });

        // 1. FunctionalNpcRole::Banker（無 Banker 標記元件，但誤掛 VendorInventoryComponent）應開啟銀行箱，不開商店
        let banker = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("銀行員"),
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                vendor_inv.clone(),
            ))
            .id();
        let banker_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(banker);

        handle_use_item(&mut world, sid, 0xE2, banker_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            evs.iter()
                .any(|e| matches!(e, UoPacket::ContainerOpen { .. })),
            "雙擊 FunctionalNpcRole::Banker 應開啟銀行箱，實際={evs:?}"
        );
        assert!(
            !evs.iter()
                .any(|e| matches!(e, UoPacket::OpenBuyWindow { .. })),
            "雙擊 Banker 不得開啟商店視窗"
        );

        // 2. Healer / Trainer / Stablemaster（即使誤掛 VendorInventoryComponent）應落入角色互動/紙娃娃，不開商店
        for (idx, (role, name)) in [
            (FunctionalNpcRole::Healer, "治療師"),
            (FunctionalNpcRole::Trainer, "訓練師"),
            (FunctionalNpcRole::Stablemaster, "馴獸師"),
        ]
        .into_iter()
        .enumerate()
        {
            let npc = world
                .spawn((
                    Transform::new(Vec3::new(1482.0 + idx as f32, 1618.0, 20.0), 0, 0),
                    Mobile::default(),
                    Tag::new(name),
                    FunctionalNpc::new(role, name),
                    vendor_inv.clone(),
                ))
                .id();
            let npc_serial = world
                .resource_mut::<EntityMappingManager>()
                .register_entity(npc);

            handle_use_item(&mut world, sid, 0xE2, npc_serial | 0x8000_0000);
            let evs = drain_packets(&mut rx);
            assert!(
                !evs.iter()
                    .any(|e| matches!(e, UoPacket::OpenBuyWindow { .. })),
                "雙擊 {name} 不得開啟商店視窗，實際={evs:?}"
            );
            assert!(
                evs.iter().any(|e| matches!(
                    e,
                    UoPacket::OpenPaperdoll { serial, .. } if *serial == npc_serial
                )),
                "雙擊 {name} 應回落至紙娃娃／角色互動，實際={evs:?}"
            );
        }

        // 3. 排除名稱 NPC（即使誤掛 VendorInventoryComponent）不得開啟商店
        let excluded = world
            .spawn((
                Transform::new(Vec3::new(1485.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("wanderinghealer"),
                vendor_inv.clone(),
            ))
            .id();
        let excluded_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(excluded);
        handle_use_item(&mut world, sid, 0xE2, excluded_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            !evs.iter()
                .any(|e| matches!(e, UoPacket::OpenBuyWindow { .. })),
            "雙擊排除名稱 NPC 不得開啟商店視窗"
        );

        // 4. 實際 FunctionalNpcRole::Vendor 仍正常開啟商店
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1486.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("鐵匠"),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "鐵匠"),
                vendor_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        let vendor_links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("應建立商人購買層容器");
        handle_use_item(&mut world, sid, 0xE2, vendor_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                UoPacket::OpenBuyWindow { container_serial, .. }
                    if *container_serial == vendor_links.shop_buy_serial
            )),
            "雙擊實際 Vendor 應開啟商店視窗，實際={evs:?}"
        );
    }

    #[test]
    fn test_double_click_empty_stock_vendor_opens_buy_window_with_prompt() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xE3, 1480, 1618);
        let _ = drain_packets(&mut rx);

        // 模擬玩家無背包與 0 金幣：仍應開啟購買視窗並提示暫無商品
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0xE3)
            .expect("應有玩家實體");
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.backpack_entity = None;
        }

        let mut sold_out_inv = VendorInventoryComponent::new();
        sold_out_inv
            .for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_2235,
                item_id: 0x0F51,
                amount: 0,
                weight: 1,
                price: 25,
            });

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("雜貨商"),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "雜貨商"),
                sold_out_inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        ensure_vendor_shop_containers(&mut world, vendor).expect("應建立空庫存商人購買層容器");

        handle_use_item(&mut world, sid, 0xE3, vendor_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                UoPacket::OpenBuyWindow { .. } | UoPacket::ContainerOpen { .. }
            )),
            "空庫存商人不得下發 0x24/0x74 破窗，實際={evs:?}"
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                UoPacket::MessageUnicode { text, .. }
                    if text == "本店暫無商品，無法購買。"
            )),
            "空庫存商人應附加系統提示訊息，實際={evs:?}"
        );
    }

    #[test]
    fn test_double_click_merchant_capable_banker_opens_buy_window_instead_of_bank_box() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::VendorPresetHint;

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xE4, 1480, 1618);
        let _ = drain_packets(&mut rx);

        let mut vendor_inv = VendorInventoryComponent::new();
        vendor_inv
            .for_sale
            .push(crate::core::ecs::systems::vendor::VendorListEntry {
                item_serial: 0x4000_2236,
                item_id: 0x0F51,
                amount: 3,
                weight: 1,
                price: 30,
            });

        let banker_merchant = world
            .spawn((
                Transform::new(Vec3::new(1481.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                Tag::new("銀行員"),
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                Banker,
                VendorPresetHint("Banker".to_string()),
                vendor_inv,
            ))
            .id();
        let banker_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(banker_merchant);
        let banker_links = ensure_vendor_shop_containers(&mut world, banker_merchant)
            .expect("應建立具備商人資格銀行員之購買層容器");

        handle_use_item(&mut world, sid, 0xE4, banker_serial | 0x8000_0000);
        let evs = drain_packets(&mut rx);
        let buy_pos = evs
            .iter()
            .position(|e| matches!(
                e,
                UoPacket::OpenBuyWindow { container_serial, items }
                    if *container_serial == banker_links.shop_buy_serial && items.len() == 1
            ))
            .expect("具備商人資格的銀行員雙擊應開啟 0x74 OpenBuyWindow");
        assert!(
            !evs.iter().any(|e| matches!(
                e,
                UoPacket::ContainerOpen { gump_id, .. } if *gump_id == BANK_BOX_GUMP_ID
            )),
            "具備商人資格的銀行員雙擊優先開啟商店，不應同次開啟銀行箱，實際={evs:?}"
        );
        if let Some(open_pos) = evs.iter().position(|e| {
            matches!(
                e,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == banker_serial && *gump_id == VENDOR_BUY_GUMP_ID
            )
        }) {
            assert!(open_pos > buy_pos, "可選 0x24 必須置於 0x74 之後");
        }
    }

    #[test]
    fn test_drop_container_sound_and_bounce_no_sound() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x60, 100, 100);
        drain_packets(&mut rx);

        let bp_serial = backpack_serial(0x60);
        let bank_serial = bank_box_serial(0x60);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerUseItem {
                session_id: sid,
                player_serial: 0x60,
                item_serial: bank_serial,
            },
        );
        drain_packets(&mut rx);

        // 1. 一般物品放入背包應觸發預設放置音效
        let (_dagger, dagger_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: ITEM_ID_DAGGER,
                amount: 1,
                weight: 1,
                name: "Dagger".to_string(),
                ..Item::default()
            },
            100,
            100,
            0,
            0,
        )
        .expect("應生成地面匕首");
        lift(&sender, &mut world, sid, 0x60, dagger_serial, 1);
        drain_packets(&mut rx);
        drop_to(&sender, &mut world, sid, 0x60, dagger_serial, bp_serial);
        let events = drain_events(&mut rx);
        assert!(
            crate::core::sound::raw_sound_triples(&events).contains(&(
                crate::core::sound::SOUND_ITEM_DROP_DEFAULT,
                100,
                100,
                0
            )),
            "一般物品放入背包應回送 0x54 音效，實際={events:?}"
        );

        // 2. 任務物品放入銀行箱被拒並回彈時，不可觸發音效
        let (_quest_item, quest_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: ITEM_ID_GOLD,
                amount: 10,
                weight: 1,
                quest_item: true,
                name: "Quest Gold".to_string(),
                ..Item::default()
            },
            100,
            100,
            0,
            0,
        )
        .expect("應生成地面任務物品");
        lift(&sender, &mut world, sid, 0x60, quest_serial, 10);
        drain_packets(&mut rx);
        drop_to(&sender, &mut world, sid, 0x60, quest_serial, bank_serial);
        let events = drain_events(&mut rx);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LiftReject { .. }))),
            "任務物品放入銀行箱應回彈 0x27，實際={events:?}"
        );
        assert!(
            crate::core::sound::raw_sound_triples(&events).is_empty(),
            "回彈時不可送出 0x54 音效，實際={events:?}"
        );
    }

    #[test]
    fn test_lift_ground_drop_and_equip_sound_with_bounce_guard() {
        let (mut world, sender) = setup();
        let (sid1, mut rx1) = join(&mut world, &sender, 0x60, 100, 100);
        let (_sid2, mut rx2) = join(&mut world, &sender, 0x61, 102, 101);
        drain_packets(&mut rx1);
        drain_packets(&mut rx2);

        // 1. 拾取成功應發送 SOUND_ITEM_LIFT；超距拾取失敗不應發送音效
        let (_far, far_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: ITEM_ID_DAGGER,
                amount: 1,
                weight: 1,
                name: "Far Dagger".to_string(),
                ..Item::default()
            },
            150,
            150,
            0,
            0,
        )
        .expect("應生成遠處匕首");
        lift(&sender, &mut world, sid1, 0x60, far_serial, 1);
        let out = drain_events(&mut rx1);
        assert!(
            out.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LiftReject { .. })))
        );
        assert!(
            crate::core::sound::raw_sound_triples(&out).is_empty(),
            "回彈不應送出音效: {out:?}"
        );

        let (_near, near_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: ITEM_ID_DAGGER,
                amount: 1,
                weight: 1,
                name: "Near Dagger".to_string(),
                ..Item::default()
            },
            100,
            100,
            0,
            0,
        )
        .expect("應生成近處匕首");
        lift(&sender, &mut world, sid1, 0x60, near_serial, 1);
        let out1 = drain_events(&mut rx1);
        assert!(
            crate::core::sound::raw_sound_triples(&out1).contains(&(
                crate::core::sound::SOUND_ITEM_LIFT,
                100,
                100,
                0
            )),
            "拾取成功應送出 SOUND_ITEM_LIFT，實際={out1:?}"
        );
        let _ = drain_packets(&mut rx2);

        // 2. 丟至超距地面應回彈且無音效；丟至鄰近地面應 AOI 廣播音效
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerDropItem {
                session_id: sid1,
                player_serial: 0x60,
                item_serial: near_serial,
                x: 200,
                y: 200,
                z: 0,
                container: DROP_TO_GROUND,
            },
        );
        let out1 = drain_events(&mut rx1);
        assert!(
            out1.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LiftReject { .. })))
        );
        assert!(
            crate::core::sound::raw_sound_triples(&out1).is_empty(),
            "回彈不應送出音效: {out1:?}"
        );

        lift(&sender, &mut world, sid1, 0x60, near_serial, 1);
        drain_packets(&mut rx1);
        drain_packets(&mut rx2);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerDropItem {
                session_id: sid1,
                player_serial: 0x60,
                item_serial: near_serial,
                x: 101,
                y: 100,
                z: 2,
                container: DROP_TO_GROUND,
            },
        );
        let out1 = drain_events(&mut rx1);
        let out2 = drain_events(&mut rx2);
        let expected = (
            crate::core::sound::SOUND_ITEM_DROP_DEFAULT,
            101,
            100,
            2,
        );
        assert!(
            crate::core::sound::raw_sound_triples(&out1).contains(&expected),
            "丟棄地面應送出音效給自己，實際={out1:?}"
        );
        assert!(
            crate::core::sound::raw_sound_triples(&out2).contains(&expected),
            "丟棄地面應 AOI 廣播音效給附近玩家，實際={out2:?}"
        );

        // 3. 穿戴裝備成功應送出 SOUND_ITEM_EQUIP；再次穿戴同層失敗應回彈無音效
        lift(&sender, &mut world, sid1, 0x60, near_serial, 1);
        drain_packets(&mut rx1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid1,
                player_serial: 0x60,
                item_serial: near_serial,
                layer: layer::ONE_HANDED,
                target_serial: 0x60,
            },
        );
        let out1 = drain_events(&mut rx1);
        assert!(
            crate::core::sound::raw_sound_triples(&out1).contains(&(
                crate::core::sound::SOUND_ITEM_EQUIP,
                100,
                100,
                0
            )),
            "穿戴成功應送出 SOUND_ITEM_EQUIP，實際={out1:?}"
        );

        let (_dup, dup_serial) = spawn_ground_item(
            &mut world,
            Item {
                item_id: ITEM_ID_DAGGER,
                amount: 1,
                weight: 1,
                name: "Dup Dagger".to_string(),
                ..Item::default()
            },
            100,
            100,
            0,
            0,
        )
        .expect("應生成第二把匕首");
        lift(&sender, &mut world, sid1, 0x60, dup_serial, 1);
        drain_packets(&mut rx1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid1,
                player_serial: 0x60,
                item_serial: dup_serial,
                layer: layer::ONE_HANDED,
                target_serial: 0x60,
            },
        );
        let out1 = drain_events(&mut rx1);
        assert!(
            out1.iter()
                .any(|e| matches!(e, EcsToNetEvent::SendPacket(UoPacket::LiftReject { .. })))
        );
        assert!(
            crate::core::sound::raw_sound_triples(&out1).is_empty(),
            "回彈不應送出音效: {out1:?}"
        );
    }

    #[test]
    fn test_bank_deposit_and_withdraw_conserves_counts_and_weights() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x62, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x62)
            .expect("應有玩家");
        let bank_open = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");
        let bank_serial = bank_open.serial;
        let bp_serial = player_backpack_serial(&world, player, 0x62);
        drain_packets(&mut rx);

        let initial_bp_count = world
            .get::<Inventory>(player)
            .expect("應有背包")
            .items
            .len();
        let initial_bp_weight = world
            .get::<Inventory>(player)
            .expect("應有背包")
            .current_weight;

        // 生成一個重量為 12 的物品放入玩家背包
        let sword = world
            .spawn((
                Item {
                    item_id: 0x13B9,
                    amount: 1,
                    weight: 12,
                    name: "Viking Sword".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 40, y: 50 },
            ))
            .id();
        let sword_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut m| m.register_entity(sword))
            .expect("應註冊序列號");
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(sword, 12))
        );
        sync_backpack_container(&mut world, player, sword, true);
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            initial_bp_count + 1
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().current_weight,
            initial_bp_weight + 12
        );

        // 透過 0x07 + 0x08 拖入銀行箱
        lift(&sender, &mut world, sid, 0x62, sword_serial, 1);
        drop_to(&sender, &mut world, sid, 0x62, sword_serial, bank_serial);
        drain_packets(&mut rx);

        assert_eq!(
            world.get::<ItemLocation>(sword).copied(),
            Some(ItemLocation::BankBox { owner: player })
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            initial_bp_count
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().current_weight,
            initial_bp_weight
        );
        let bank_container = world.get::<Container>(bank_open.container).unwrap();
        assert_eq!(bank_container.items.len(), 1);
        assert_eq!(bank_container.current_weight, 12);
        assert!(bank_container.items.contains(&sword));

        // 透過 0x07 + 0x08 從銀行箱拖回背包
        lift(&sender, &mut world, sid, 0x62, sword_serial, 1);
        drop_to(&sender, &mut world, sid, 0x62, sword_serial, bp_serial);
        drain_packets(&mut rx);

        assert_eq!(
            world.get::<ItemLocation>(sword).copied(),
            Some(ItemLocation::Backpack { owner: player })
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            initial_bp_count + 1
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().current_weight,
            initial_bp_weight + 12
        );
        let bank_container = world.get::<Container>(bank_open.container).unwrap();
        assert!(bank_container.items.is_empty());
        assert_eq!(bank_container.current_weight, 0);

        // 透過原子 API 存入與取出
        deposit_item_to_bank(&mut world, player, sword, Some((55, 66)))
            .expect("原子存入銀行箱應成功");
        assert_eq!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            initial_bp_count
        );

        withdraw_item_from_bank(&mut world, player, sword, Some((33, 44)))
            .expect("原子從銀行箱取出應成功");
        assert!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            initial_bp_count + 1
        );
    }

    #[test]
    fn test_bank_capacity_and_weight_limits_reject_and_conserve_items() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x63, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x63)
            .expect("應有玩家");
        let bank_open = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");
        let bank_serial = bank_open.serial;
        let bp_serial = player_backpack_serial(&world, player, 0x63);
        drain_packets(&mut rx);

        // 調整銀行箱上限為 1 件 / 10 重量以測試邊界拒絕
        {
            let mut bank_c = world.get_mut::<Container>(bank_open.container).unwrap();
            bank_c.max_items = 1;
            bank_c.max_weight = 10;
        }

        let light_item = world
            .spawn((
                Item {
                    item_id: 0x0EED,
                    amount: 5,
                    weight: 4,
                    name: "Light Item".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 10, y: 10 },
            ))
            .id();
        let heavy_item = world
            .spawn((
                Item {
                    item_id: 0x13B9,
                    amount: 1,
                    weight: 11,
                    name: "Heavy Item".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 20, y: 20 },
            ))
            .id();
        let extra_item = world
            .spawn((
                Item {
                    item_id: 0x0F51,
                    amount: 1,
                    weight: 2,
                    name: "Extra Item".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 30, y: 30 },
            ))
            .id();

        let (heavy_serial, extra_serial) = {
            let mut mapping = world.get_resource_mut::<EntityMappingManager>().unwrap();
            mapping.register_entity(light_item);
            let hs = mapping.register_entity(heavy_item);
            let es = mapping.register_entity(extra_item);
            (hs, es)
        };
        {
            let mut inv = world.get_mut::<Inventory>(player).unwrap();
            assert!(inv.add_item(light_item, 4));
            assert!(inv.add_item(heavy_item, 11));
            assert!(inv.add_item(extra_item, 2));
        }
        sync_backpack_container(&mut world, player, light_item, true);
        sync_backpack_container(&mut world, player, heavy_item, true);
        sync_backpack_container(&mut world, player, extra_item, true);

        let bp_count_before = world.get::<Inventory>(player).unwrap().items.len();
        let bp_weight_before = world.get::<Inventory>(player).unwrap().current_weight;

        // 1. 超重拒絕（原子 API 與 0x07/0x08 拖放皆應拒絕且數量守恆）
        let err =
            deposit_item_to_bank(&mut world, player, heavy_item, None).expect_err("超重應被拒絕");
        assert_eq!(
            err,
            BankTransferError::WeightExceeded {
                current: 0,
                adding: 11,
                max: 10
            }
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            bp_count_before
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().current_weight,
            bp_weight_before
        );
        assert!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .is_empty()
        );

        lift(&sender, &mut world, sid, 0x63, heavy_serial, 1);
        drop_to(&sender, &mut world, sid, 0x63, heavy_serial, bank_serial);
        let out = drain_packets(&mut rx);
        assert!(
            out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "超重拖入銀行箱應回傳 LiftReject，實際={out:?}"
        );
        assert_eq!(
            world.get::<ItemLocation>(heavy_item).copied(),
            Some(ItemLocation::Backpack { owner: player })
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            bp_count_before
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().current_weight,
            bp_weight_before
        );

        // 2. 存入 1 件輕物品（達件數上限 1）後，再存第 2 件應因件數上限被拒絕
        deposit_item_to_bank(&mut world, player, light_item, None).expect("輕物品應可存入");
        assert_eq!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            bp_count_before - 1
        );

        let err = deposit_item_to_bank(&mut world, player, extra_item, None)
            .expect_err("件數已滿應被拒絕");
        assert_eq!(
            err,
            BankTransferError::CapacityExceeded { current: 1, max: 1 }
        );
        lift(&sender, &mut world, sid, 0x63, extra_serial, 1);
        drop_to(&sender, &mut world, sid, 0x63, extra_serial, bank_serial);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert_eq!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            bp_count_before - 1
        );

        // 3. 背包超重時，從銀行箱取出應被拒絕且物品留在銀行箱
        {
            let mut inv = world.get_mut::<Inventory>(player).unwrap();
            inv.max_weight = inv.current_weight + 1; // 僅剩 1 重量，無法容納 light_item (weight=4)
        }
        let withdraw_err = withdraw_item_from_bank(&mut world, player, light_item, None)
            .expect_err("背包超重應拒絕取出");
        assert!(matches!(
            withdraw_err,
            BankTransferError::WeightExceeded { .. }
        ));
        assert_eq!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .len(),
            1
        );

        let light_serial = serial_of(&world, light_item).expect("應有序列號");
        lift(&sender, &mut world, sid, 0x63, light_serial, 1);
        drop_to(&sender, &mut world, sid, 0x63, light_serial, bp_serial);
        let out = drain_packets(&mut rx);
        assert!(out.iter().any(|p| matches!(p, UoPacket::LiftReject { .. })));
        assert_eq!(
            world.get::<ItemLocation>(light_item).copied(),
            Some(ItemLocation::BankBox { owner: player })
        );
        assert_eq!(
            world
                .get::<Container>(bank_open.container)
                .unwrap()
                .items
                .len(),
            1
        );
        assert_eq!(
            world.get::<Inventory>(player).unwrap().items.len(),
            bp_count_before - 1
        );
    }

    #[test]
    fn test_restore_player_equipment_backfills_legacy_item_serials() {
        let (mut world, sender) = setup();
        let (_sid, _rx) = join(&mut world, &sender, 0x66, 100, 100);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x66)
            .expect("應有玩家");
        despawn_player_equipment(&mut world, player);

        let legacy_items = PersistedPlayerItems {
            equipped: Vec::new(),
            backpack: vec![PersistedBackpackItem {
                item: Item {
                    item_id: 0x0F16,
                    amount: 3,
                    weight: 6,
                    name: "Amethyst".to_string(),
                    ..Item::default()
                },
                container_x: Some(10),
                container_y: Some(20),
                serial: None,
                spellbook: None,
            }],
            bank_box: Vec::new(),
        };

        let _ = restore_player_equipment(&mut world, player, 0x66, &legacy_items);

        let restored = world
            .get::<PersistedPlayerItems>(player)
            .expect("還原後應重建物品快照");
        let serial = restored.backpack[0].serial.expect("舊資料應補齊物品序列號");
        assert_ne!(serial, 0);
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(serial)
                .is_some(),
            "補齊的序列號應已註冊至實體映射"
        );
    }

    #[test]
    fn test_bank_items_persist_and_reload_via_entity_repository() {
        use crate::persistence::entity_repository::{
            EntityRepository, snapshot_entity_with_defaults,
        };
        use tempfile::tempdir;

        let temp_dir = tempdir().expect("應建立暫存目錄");
        let repository = EntityRepository::open(temp_dir.path().join("bank_persist.sqlite"))
            .expect("應開啟 SQLite");

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x64, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x64)
            .expect("應有玩家");
        let bank_open = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");
        let bank_serial = bank_open.serial;
        drain_packets(&mut rx);

        let gem = world
            .spawn((
                Item {
                    item_id: 0x0F16,
                    amount: 3,
                    weight: 6,
                    stackable: true,
                    color: 0x002B,
                    name: "Amethyst".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 44, y: 55 },
            ))
            .id();
        let gem_serial = world
            .get_resource_mut::<EntityMappingManager>()
            .map(|mut m| m.register_item(gem))
            .expect("應註冊序列號");
        assert!(
            (0x4000_0000..0x8000_0000).contains(&gem_serial),
            "物品序列號須落在 Item 區間: 0x{:08X}",
            gem_serial
        );
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(gem, 6))
        );
        sync_backpack_container(&mut world, player, gem, true);

        lift(&sender, &mut world, sid, 0x64, gem_serial, 3);
        drop_to(&sender, &mut world, sid, 0x64, gem_serial, bank_serial);
        drain_packets(&mut rx);

        let expected_bp_count = world.get::<Inventory>(player).unwrap().items.len();
        let expected_bp_weight = world.get::<Inventory>(player).unwrap().current_weight;

        // 寫入 SQLite 持久化
        let persistent_id = 64001u64;
        let snap = snapshot_entity_with_defaults(player, persistent_id, &world)
            .expect("應建立玩家持久化快照");
        repository
            .save_entity_data(&snap)
            .expect("應成功寫入資料庫");

        // 模擬離線銷毀後重新從資料庫載入
        despawn_player_equipment(&mut world, player);
        world.despawn(player);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(player);
        }

        let mut reload_world = World::new();
        let loaded_stub = repository
            .load_entity(persistent_id, &mut reload_world)
            .expect("應成功自資料庫讀取實體");
        let saved_items = reload_world
            .get::<PersistedPlayerItems>(loaded_stub)
            .cloned()
            .expect("應還原 PersistedPlayerItems");
        assert_eq!(saved_items.bank_box.len(), 1);
        assert_eq!(saved_items.bank_box[0].item.item_id, 0x0F16);
        assert_eq!(saved_items.bank_box[0].item.amount, 3);
        assert_eq!(saved_items.bank_box[0].serial, Some(gem_serial));

        // 在遊戲世界重建玩家並還原裝備、背包與銀行箱
        let (mut world2, sender2) = setup();
        let (sid2, mut rx2) = join(&mut world2, &sender2, 0x64, 100, 100);
        let player2 = world2
            .resource::<EntityMappingManager>()
            .get_entity(0x64)
            .expect("應有玩家");
        despawn_player_equipment(&mut world2, player2);
        let _ = restore_player_equipment(&mut world2, player2, 0x64, &saved_items);
        drain_packets(&mut rx2);

        assert_eq!(
            world2.get::<Inventory>(player2).unwrap().items.len(),
            expected_bp_count
        );
        assert_eq!(
            world2.get::<Inventory>(player2).unwrap().current_weight,
            expected_bp_weight
        );

        let reopened = open_or_load_bank_box(&mut world2, player2).expect("重登後應開啟銀行箱");
        assert_eq!(reopened.status, BankBoxOpenStatus::Existing);
        assert_eq!(reopened.item_count, 1);
        let restored_items = world2
            .get::<PersistedPlayerItems>(player2)
            .expect("還原後應重建物品快照");
        assert_eq!(restored_items.bank_box[0].serial, Some(gem_serial));

        let out = drain_packets(&mut rx2);
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::ContainerContent { items }
                if items.len() == 1 && items[0].item_id == 0x0F16 && items[0].amount == 3
        )));

        // 重載後從銀行箱取出該物品至背包，確認可正常取出
        let restored_gem = world2.get::<Container>(reopened.container).unwrap().items[0];
        let restored_gem_serial = serial_of(&world2, restored_gem).expect("應有序列號");
        assert_eq!(restored_gem_serial, gem_serial);
        let bp2_serial = player_backpack_serial(&world2, player2, 0x64);
        lift(&sender2, &mut world2, sid2, 0x64, restored_gem_serial, 3);
        drop_to(
            &sender2,
            &mut world2,
            sid2,
            0x64,
            restored_gem_serial,
            bp2_serial,
        );

        assert!(
            world2
                .get::<Container>(reopened.container)
                .unwrap()
                .items
                .is_empty()
        );
        assert_eq!(
            world2.get::<Inventory>(player2).unwrap().items.len(),
            expected_bp_count + 1
        );
        assert_eq!(
            world2.get::<Inventory>(player2).unwrap().current_weight,
            expected_bp_weight + 6
        );
    }

    #[test]
    fn despawn_player_equipment_is_idempotent_on_despawned_entity() {
        let (mut world, sender) = setup();
        let (_sid, _rx) = join(&mut world, &sender, 0x65, 100, 100);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x65)
            .expect("應有玩家");

        despawn_player_equipment(&mut world, player);
        world.despawn(player);

        // 對已銷毀的玩家實體重複呼叫不得 Panic
        despawn_player_equipment(&mut world, player);
        sync_player_items_snapshot(&mut world, player);
    }

    #[test]
    fn test_despawn_player_equipment_clears_bank_serial_mapping_and_orphans() {
        let (mut world, sender) = setup();
        let player_serial = 0x7A;
        let (_sid, mut rx) = join(&mut world, &sender, player_serial, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, player_serial);

        let opened = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");
        let expected_serial = bank_box_serial(player_serial);
        assert_eq!(opened.serial, expected_serial);

        // 額外模擬一個失去 BankBox 元件指向的孤兒銀行箱容器與銀行物品
        let orphan_gold = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 500,
                    weight: 500,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::BankBox { owner: player },
            ))
            .id();
        let orphan_gold_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_item(orphan_gold);
        let orphan_container = world
            .spawn((
                Item {
                    item_id: ITEM_ID_BANK_BOX,
                    amount: 1,
                    movable: false,
                    name: "Bank Box".to_string(),
                    ..Item::default()
                },
                Container {
                    max_items: BANK_BOX_MAX_ITEMS,
                    max_weight: BANK_BOX_MAX_WEIGHT,
                    items: vec![orphan_gold],
                    ..Container::default()
                },
                ItemLocation::Equipped {
                    owner: player,
                    layer: layer::BANK_BOX,
                },
            ))
            .id();
        let orphan_container_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_item(orphan_container);

        despawn_player_equipment(&mut world, player);

        let mapping = world.resource::<EntityMappingManager>();
        assert!(
            mapping.get_entity(expected_serial).is_none(),
            "登出銷毀後應從 EntityMappingManager 反註冊銀行箱推導序列號"
        );
        assert!(
            mapping.get_entity(orphan_container_serial).is_none(),
            "孤兒銀行箱容器序列號亦應一併反註冊"
        );
        assert!(
            mapping.get_entity(orphan_gold_serial).is_none(),
            "孤兒銀行物品序列號亦應一併反註冊"
        );
        assert!(!world.entities().contains(opened.container));
        assert!(!world.entities().contains(orphan_container));
        assert!(!world.entities().contains(orphan_gold));
    }

    #[test]
    fn test_restore_player_equipment_with_bank_items_syncs_equip_on_first_open() {
        let (mut world, sender) = setup();
        let player_serial = 0x7B;
        let (sid, mut rx) = join(&mut world, &sender, player_serial, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, player_serial);

        let saved = PersistedPlayerItems {
            equipped: Vec::new(),
            backpack: Vec::new(),
            bank_box: vec![PersistedBackpackItem {
                item: Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 250,
                    weight: 250,
                    stackable: true,
                    movable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                container_x: Some(30),
                container_y: Some(40),
                serial: None,
                spellbook: None,
            }],
        };

        let _ = restore_player_equipment(&mut world, player, player_serial, &saved);
        assert!(world.get::<BankBox>(player).is_some(), "還原時應重建 BankBox");

        open_bank_box_for_session(&mut world, sid, player, player_serial);
        let first_out = drain_packets(&mut rx);
        let expected_serial = bank_box_serial(player_serial);
        assert!(
            first_out.iter().any(|p| matches!(
                p,
                UoPacket::EquipUpdate {
                    item_serial,
                    layer: layer::BANK_BOX,
                    parent_serial,
                    ..
                } if *item_serial == expected_serial && *parent_serial == player_serial
            )),
            "未經登入流程補發 0x2E 時，首次開箱應補發 0x2E EquipUpdate，實際={first_out:?}"
        );
        assert!(
            first_out.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id: BANK_BOX_GUMP_ID }
                    if *serial == expected_serial
            )),
            "應下發 0x24 ContainerOpen，實際={first_out:?}"
        );
        assert!(
            first_out.iter().any(|p| matches!(
                p,
                UoPacket::ContainerContent { items }
                    if items.iter().any(|entry| entry.amount == 250)
            )),
            "應下發包含還原金幣的 0x3C ContainerContent，實際={first_out:?}"
        );

        // 第二次重開不重複發 0x2E
        open_bank_box_for_session(&mut world, sid, player, player_serial);
        let second_out = drain_packets(&mut rx);
        assert!(
            !second_out
                .iter()
                .any(|p| matches!(p, UoPacket::EquipUpdate { .. })),
            "同連線重開銀行箱不應重複下發 0x2E"
        );
    }

    #[test]
    fn test_restore_player_equipment_with_empty_bank_initializes_bank_box() {
        let (mut world, sender) = setup();
        let player_serial = 0x7C;
        let (_sid, mut rx) = join(&mut world, &sender, player_serial, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, player_serial);

        let saved = PersistedPlayerItems::default();
        let _ = restore_player_equipment(&mut world, player, player_serial, &saved);

        let bank = world
            .get::<BankBox>(player)
            .expect("空銀行箱重登還原時亦應初始化 BankBox 元件");
        assert_eq!(bank.serial, bank_box_serial(player_serial));
        assert!(world.get::<Container>(bank.container).is_some());
    }

    #[test]
    fn test_spawn_bank_box_reclaims_stale_serial_from_despawned_entity() {
        let (mut world, sender) = setup();
        let player_serial = 0x7D;
        let (sid, mut rx) = join(&mut world, &sender, player_serial, 100, 100);
        drain_packets(&mut rx);
        let player = player_entity_of(&world, player_serial);

        let expected_serial = bank_box_serial(player_serial);
        let stale_entity = world.spawn_empty().id();
        assert!(
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity_with_serial(stale_entity, expected_serial)
        );
        world.despawn(stale_entity);

        open_bank_box_for_session(&mut world, sid, player, player_serial);
        let bank = world
            .get::<BankBox>(player)
            .expect("回收陳舊序列號後應成功建立 BankBox");
        assert_eq!(bank.serial, expected_serial);
    }

    #[test]
    fn test_bank_check_issue_double_click_redeem_and_opl_value() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x314, 100, 100);
        drain_packets(&mut rx);
        let player = world
            .resource::<EntityMappingManager>()
            .get_entity(0x314)
            .expect("應有玩家");
        let bank_open = open_or_load_bank_box(&mut world, player).expect("應建立銀行箱");

        // 銀行箱預置兩堆金幣（60,000 + 10,000），重量以 0 計以避開測試容器上限
        for amount in [60_000u16, 10_000u16] {
            let gold = world
                .spawn((
                    Item {
                        item_id: ITEM_ID_GOLD,
                        amount,
                        weight: gold_stack_weight(amount),
                        name: "Gold".to_string(),
                        ..Item::default()
                    },
                    ItemLocation::BankBox { owner: player },
                ))
                .id();
            world
                .resource_mut::<EntityMappingManager>()
                .register_entity(gold);
            assert!(
                world
                    .get_mut::<Container>(bank_open.container)
                    .expect("應有銀行箱容器")
                    .add_item(gold, 0)
            );
        }

        let check_serial =
            issue_bank_check(&mut world, player, 0x314, 25_000).expect("開票應成功");
        assert_eq!(bank_box_gold(&world, player), 45_000);
        let check = world
            .resource::<EntityMappingManager>()
            .get_entity(check_serial)
            .expect("應生成支票");
        let check_item = world.get::<Item>(check).expect("支票應有 Item");
        assert_eq!(check_item.item_id, ITEM_ID_BANK_CHECK);
        assert_eq!(check_item.worth, 25_000);
        assert_eq!(check_item.color, BANK_CHECK_HUE);
        assert!(!check_item.stackable, "支票不可堆疊");
        assert_eq!(check_item.loot_type, LootType::Blessed);

        let (_, opl_packet) = crate::core::network_bridge::build_item_opl_packet_with_worth(
            check_serial,
            "Bank Check",
            25_000,
            None,
        );
        let UoPacket::MegaClilocResponse { properties, .. } = opl_packet else {
            unreachable!("應為 0xD6 MegaClilocResponse");
        };
        assert!(
            properties
                .iter()
                .any(|prop| prop.arguments.contains("Value: 25000 gold")),
            "OPL 應顯示支票面額"
        );

        drain_packets(&mut rx);
        handle_use_item(&mut world, sid, 0x314, check_serial);

        assert_eq!(bank_box_gold(&world, player), 70_000);
        assert!(!world.entities().contains(check), "兌現後應刪除支票");
        let stack_amounts: Vec<u16> = world
            .get::<Container>(bank_open.container)
            .expect("應有銀行箱容器")
            .items
            .iter()
            .filter_map(|&entity| {
                world
                    .get::<Item>(entity)
                    .filter(|item| item.item_id == ITEM_ID_GOLD)
                    .map(|item| item.amount)
            })
            .collect();
        assert!(
            stack_amounts
                .iter()
                .all(|&amount| amount <= MAX_GOLD_STACK_AMOUNT),
            "單堆金幣不得超過 60,000"
        );
        assert_eq!(
            stack_amounts
                .iter()
                .map(|&amount| u64::from(amount))
                .sum::<u64>(),
            70_000
        );
        assert!(
            drain_packets(&mut rx)
                .iter()
                .any(|packet| matches!(packet, UoPacket::DeleteObject { serial } if *serial == check_serial)),
            "兌現應同步 0x1D 刪除支票"
        );
    }

    #[test]
    fn test_shop_buy_layer_constants_and_no_sync_packets_emitted() {
        use crate::core::ecs::components::{VendorBuyItem, VendorShopContainer, VendorShopContainers};
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorPreset, ensure_all_vendor_shop_containers,
            ensure_vendor_shop_containers,
        };

        assert_eq!(layer::SHOP_BUY, 0x1A);
        assert_eq!(layer::SHOP_BUY_RESTOCK, 0x1B);
        assert!(!is_equippable_layer(layer::SHOP_BUY));
        assert!(!is_equippable_layer(layer::SHOP_BUY_RESTOCK));

        let (mut world, sender) = setup();
        let (_sid, mut rx) = join(&mut world, &sender, 0xE8, 1480, 1618);
        let _ = drain_events(&mut rx);

        let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        let expected_item_count = inv.for_sale.len();
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let containers = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("eligible vendor should get shop buy containers");
        assert_eq!(
            ensure_all_vendor_shop_containers(&mut world),
            1,
            "idempotent pass should reuse existing containers"
        );

        let events = drain_events(&mut rx);
        assert!(
            !events.iter().any(|ev| match ev {
                EcsToNetEvent::SendPacket(pkt) => matches!(
                    pkt,
                    UoPacket::EquipUpdate { .. }
                        | UoPacket::AddToContainer(_)
                        | UoPacket::ContainerOpen { .. }
                        | UoPacket::OpenBuyWindow { .. }
                ),
                EcsToNetEvent::SendRawPacket(raw) => {
                    matches!(raw.first().copied(), Some(0x2E | 0x25 | 0x24 | 0x74))
                }
                _ => false,
            }),
            "E3A1 容器建立不得下發 0x2E/0x25/0x24/0x74 封包，實際={events:?}"
        );

        assert_eq!(
            world.get::<VendorShopContainers>(vendor).copied(),
            Some(containers)
        );
        assert_eq!(
            world.get::<VendorShopContainer>(containers.shop_buy_container),
            Some(&VendorShopContainer {
                vendor,
                layer: layer::SHOP_BUY,
            })
        );
        assert_eq!(
            world.get::<VendorShopContainer>(containers.shop_buy_restock_container),
            Some(&VendorShopContainer {
                vendor,
                layer: layer::SHOP_BUY_RESTOCK,
            })
        );
        assert_eq!(
            world
                .get::<Container>(containers.shop_buy_container)
                .expect("0x1A container")
                .items
                .len(),
            expected_item_count
        );
        assert_eq!(
            world
                .get::<Container>(containers.shop_buy_restock_container)
                .expect("0x1B container")
                .items
                .len(),
            expected_item_count
        );
        let buy_item_entities: usize = world.query::<&VendorBuyItem>().iter(&world).count();
        assert_eq!(buy_item_entities, expected_item_count * 2);
    }

    #[test]
    fn test_sync_vendor_shop_containers_emits_0x2e_and_0x25_without_0x24_or_0x74() {
        use crate::core::ecs::components::VendorShopSyncState;
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xEA, 1480, 1618);
        let player = resolve_player(&world, sid, 0xEA).expect("player entity");
        let _ = drain_events(&mut rx);

        let mut inv = VendorInventoryComponent::new();
        for idx in 0..10u16 {
            inv.for_sale.push(VendorListEntry {
                item_serial: 0x4000_A000 + u32::from(idx),
                item_id: 0x0F51 + idx,
                amount: if idx == 3 { 0 } else { idx + 2 },
                weight: 1,
                price: u32::from(idx + 1) * 5,
            });
            inv.max_stocks
                .insert(0x4000_A000 + u32::from(idx), idx + 10);
        }

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let outcome = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("eligible vendor should sync 0x2E/0x25");
        assert_eq!(outcome.vendor_serial, vendor_serial);
        assert_eq!(outcome.equip_packets_sent, 2);
        assert_eq!(outcome.item_packets_sent, 9 + 10);

        let events = drain_events(&mut rx);
        assert!(
            !events.iter().any(|ev| match ev {
                EcsToNetEvent::SendPacket(pkt) => matches!(
                    pkt,
                    UoPacket::ContainerOpen { .. }
                        | UoPacket::OpenBuyWindow { .. }
                        | UoPacket::VendorSellList { .. }
                        | UoPacket::DeleteObject { .. }
                        | UoPacket::MessageUnicode { .. }
                        | UoPacket::MessageAscii { .. }
                ),
                EcsToNetEvent::SendRawPacket(raw) => {
                    matches!(raw.first().copied(), Some(0x24 | 0x74 | 0x9E | 0x1D))
                }
                _ => false,
            }),
            "E3A2a 同步不得下發 0x24/0x74/0x9E/0x1D 或回退提示，實際={events:?}"
        );

        let packets: Vec<UoPacket> = events
            .into_iter()
            .filter_map(|ev| match ev {
                EcsToNetEvent::SendPacket(pkt) => Some(pkt),
                _ => None,
            })
            .collect();

        let buy_equip_idx = packets
            .iter()
            .position(|pkt| {
                matches!(
                    pkt,
                    UoPacket::EquipUpdate {
                        item_serial,
                        item_id,
                        layer: layer::SHOP_BUY,
                        parent_serial,
                        hue: 0,
                    } if *item_serial == outcome.shop_buy_serial && *item_id == ITEM_ID_VENDOR_SHOP_CONTAINER && *parent_serial == vendor_serial
                )
            })
            .expect("應下發 Layer 0x1A EquipUpdate(0x2E)");
        let restock_equip_idx = packets
            .iter()
            .position(|pkt| {
                matches!(
                    pkt,
                    UoPacket::EquipUpdate {
                        item_serial,
                        item_id,
                        layer: layer::SHOP_BUY_RESTOCK,
                        parent_serial,
                        hue: 0,
                    } if *item_serial == outcome.shop_buy_restock_serial && *item_id == ITEM_ID_VENDOR_SHOP_CONTAINER && *parent_serial == vendor_serial
                )
            })
            .expect("應下發 Layer 0x1B EquipUpdate(0x2E)");

        let buy_item_indices: Vec<usize> = packets
            .iter()
            .enumerate()
            .filter_map(|(i, pkt)| match pkt {
                UoPacket::AddToContainer(info) if info.container == outcome.shop_buy_serial => {
                    Some(i)
                }
                _ => None,
            })
            .collect();
        let restock_item_indices: Vec<usize> = packets
            .iter()
            .enumerate()
            .filter_map(|(i, pkt)| match pkt {
                UoPacket::AddToContainer(info)
                    if info.container == outcome.shop_buy_restock_serial =>
                {
                    Some(i)
                }
                _ => None,
            })
            .collect();
        assert_eq!(buy_item_indices.len(), 9);
        assert_eq!(restock_item_indices.len(), 10);
        assert!(buy_item_indices.iter().all(|&i| i > buy_equip_idx));
        assert!(restock_item_indices.iter().all(|&i| i > restock_equip_idx));

        let sync_state = world
            .get::<VendorShopSyncState>(player)
            .expect("player should track VendorShopSyncState");
        let entry = sync_state
            .vendors
            .get(&vendor)
            .expect("vendor entry should exist");
        assert_eq!(entry.session_id, sid.0);
        assert_eq!(entry.vendor_serial, vendor_serial);
        assert_eq!(entry.shop_buy_serial, outcome.shop_buy_serial);
        assert_eq!(entry.shop_buy_restock_serial, outcome.shop_buy_restock_serial);
        assert_eq!(entry.buy_items.len(), 9);
        assert_eq!(entry.restock_items.len(), 10);
    }

    #[test]
    fn test_sync_vendor_shop_0x25_order_and_x_sort_invariant_mirror_0x74_list() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorPreset, build_buy_list,
        };

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xEB, 1480, 1618);
        let player = resolve_player(&world, sid, 0xEB).expect("player entity");
        let _ = drain_events(&mut rx);

        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Barkeeper)
            .expect("Barkeeper preset should load");
        assert!(
            inv.for_sale.len() > 8,
            "測試應涵蓋超過 8 項商品以驗證不回繞的 X 座標單調遞增不變量"
        );
        // 標記其中一項為售罄，驗證 0x25 與未來 E3B 0x74 清單同步排除且順序不偏位
        inv.for_sale[2].amount = 0;

        let expected_buy = build_buy_list(&inv);
        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Barkeeper"),
                inv.clone(),
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let outcome = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("eligible vendor should sync");
        let future_0x74_items = match build_vendor_buy_packet(outcome.shop_buy_serial, &inv) {
            UoPacket::OpenBuyWindow {
                container_serial,
                items,
            } => {
                assert_eq!(container_serial, outcome.shop_buy_serial);
                items
            }
            other => panic!("預期組裝 OpenBuyWindow 作為參考基準，實際={other:?}"),
        };
        let packets = drain_packets(&mut rx);
        assert!(
            !packets.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { .. } | UoPacket::OpenBuyWindow { .. }
            )),
            "E3A2a 同步不得實際下發 0x24 或 0x74"
        );

        let buy_infos: Vec<ContainerItemInfo> = packets
            .iter()
            .filter_map(|pkt| match pkt {
                UoPacket::AddToContainer(info) if info.container == outcome.shop_buy_serial => {
                    Some(info.clone())
                }
                _ => None,
            })
            .collect();
        let restock_infos: Vec<ContainerItemInfo> = packets
            .iter()
            .filter_map(|pkt| match pkt {
                UoPacket::AddToContainer(info)
                    if info.container == outcome.shop_buy_restock_serial =>
                {
                    Some(info.clone())
                }
                _ => None,
            })
            .collect();

        assert_eq!(buy_infos.len(), expected_buy.len());
        assert_eq!(buy_infos.len(), future_0x74_items.len());
        assert!(
            buy_infos.windows(2).all(|w| w[0].x > w[1].x),
            "0x0E75 容器內 0x25 必須以逆序（X 嚴格遞減）鏡像 0x74 清單，實際={:?}",
            buy_infos.iter().map(|i| i.x).collect::<Vec<_>>()
        );
        assert!(
            restock_infos.windows(2).all(|w| w[0].x > w[1].x),
            "0x1B 容器內 0x25 必須以逆序發送"
        );

        // 依 ClassicUO 0x0E75 硬不變量：0x25 逆序應精確鏡像 0x74 價格陣列（固定 desc=""）
        for ((sent, expected), buy_entry) in buy_infos
            .iter()
            .rev()
            .zip(expected_buy.iter())
            .zip(future_0x74_items.iter())
        {
            assert_eq!(sent.item_id, expected.item_id);
            assert_eq!(sent.amount, expected.amount);
            assert_eq!(
                buy_entry.price,
                i32::try_from(expected.price).unwrap_or(i32::MAX)
            );
            assert_eq!(buy_entry.desc, "");
        }
    }

    #[test]
    fn test_sync_vendor_shop_idempotent_within_session_and_resyncs_on_stock_or_session_change() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};

        let (mut world, sender) = setup();
        let (sid1, mut rx1) = join(&mut world, &sender, 0xEC, 1480, 1618);
        let player = resolve_player(&world, sid1, 0xEC).expect("player entity");
        let _ = drain_events(&mut rx1);

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_B001,
            item_id: 0x0F51,
            amount: 5,
            weight: 1,
            price: 15,
        });
        inv.max_stocks.insert(0x4000_B001, 10);

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let first = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("first sync should succeed");
        assert_eq!(first.equip_packets_sent, 2);
        assert_eq!(first.item_packets_sent, 2);
        let _ = drain_events(&mut rx1);

        // 同會話庫存未變再次同步應冪等（不重複下發 0x2E/0x25）
        let second = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("idempotent sync should succeed");
        assert_eq!(second.equip_packets_sent, 0);
        assert_eq!(second.item_packets_sent, 0);
        assert!(drain_events(&mut rx1).is_empty());

        // 庫存數量變更時，僅重發變更項 0x25（不發 0x1D 清除或 0x24/0x74）
        if let Some(mut v_inv) = world.get_mut::<VendorInventoryComponent>(vendor) {
            v_inv.for_sale[0].amount = 3;
        }
        let updated = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("updated stock sync should succeed");
        assert_eq!(updated.equip_packets_sent, 0);
        assert_eq!(updated.item_packets_sent, 1);
        let update_packets = drain_packets(&mut rx1);
        assert_eq!(update_packets.len(), 1);
        assert!(matches!(
            &update_packets[0],
            UoPacket::AddToContainer(info)
                if info.container == updated.shop_buy_serial && info.amount == 3
        ));

        // 切換會話時應為新會話完整補發 0x2E 與 0x25
        let (sid2, mut rx2) = join(&mut world, &sender, 0xED, 1480, 1618);
        let _ = drain_events(&mut rx2);
        let resynced = sync_vendor_shop_containers_to_session(&mut world, sid2, player, vendor)
            .expect("new session should resync");
        assert_eq!(resynced.equip_packets_sent, 2);
        assert_eq!(resynced.item_packets_sent, 2);
        let resync_packets = drain_packets(&mut rx2);
        assert_eq!(resync_packets.len(), 4);
    }

    #[test]
    fn test_vendor_shop_cleanup_on_despawn_and_respawn_avoids_orphans_stale_items_and_duplicate_sync() {
        use crate::core::ecs::components::{VendorBuyItem, VendorShopContainer, VendorShopContainers, VendorShopSyncState};
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xEE, 1480, 1618);
        let player = resolve_player(&world, sid, 0xEE).expect("player entity");
        let _ = drain_events(&mut rx);

        let mut inv = VendorInventoryComponent::new();
        for idx in 0..3u16 {
            inv.for_sale.push(VendorListEntry {
                item_serial: 0x4000_C000 + u32::from(idx),
                item_id: 0x0F51 + idx,
                amount: 4,
                weight: 1,
                price: 10 + u32::from(idx) * 5,
            });
            inv.max_stocks
                .insert(0x4000_C000 + u32::from(idx), 8);
        }

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv.clone(),
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let first = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("first sync should succeed");
        assert_eq!(first.equip_packets_sent, 2);
        assert_eq!(first.item_packets_sent, 6);
        let _ = drain_events(&mut rx);

        // 1) 單項商品售罄時，伺服器清理該商品實體與 serial，並向同會話下發 0x1D 移除客戶端殘留（無重複 0x2E/0x25 與 0x24/0x74）
        let old_sold_out_serial = world
            .get::<VendorShopSyncState>(player)
            .and_then(|s| s.vendors.get(&vendor))
            .expect("sync entry")
            .buy_items[1]
            .serial;
        if let Some(mut v_inv) = world.get_mut::<VendorInventoryComponent>(vendor) {
            v_inv.for_sale[1].amount = 0;
        }
        let after_sold_out = sync_vendor_shop_containers_to_player(&mut world, player, vendor)
            .expect("resync after sold out should succeed");
        assert_eq!(after_sold_out.equip_packets_sent, 0);
        assert_eq!(after_sold_out.item_packets_sent, 1);
        let packets = drain_packets(&mut rx);
        assert!(
            !packets.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { .. }
                    | UoPacket::OpenBuyWindow { .. }
                    | UoPacket::EquipUpdate { .. }
            )),
            "售罄重同步不得下發 0x24/0x74 或重複 0x2E，實際={packets:?}"
        );
        assert!(
            packets.iter().any(|p| matches!(
                p,
                UoPacket::DeleteObject { serial } if *serial == old_sold_out_serial
            )),
            "售罄下架商品應下發 0x1D 清除客戶端殘留，實際={packets:?}"
        );
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(old_sold_out_serial)
                .is_none(),
            "售罄清理後不得保留該商品序列號映射"
        );
        assert_eq!(
            world.query::<&VendorBuyItem>().iter(&world).count(),
            2 + 3
        );

        // 2) 商人被 despawn／卸載：清理層級容器、商品、序號映射與會話同步狀態，並通知在線客戶端移除舊物件
        let tracked_serials: Vec<u32> = world
            .get::<VendorShopSyncState>(player)
            .and_then(|s| s.vendors.get(&vendor))
            .expect("sync entry before despawn")
            .all_synced_serials();
        despawn_player_equipment(&mut world, vendor);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(vendor);
        }
        world.despawn(vendor);

        let despawn_packets = drain_packets(&mut rx);
        for old_serial in &tracked_serials {
            assert!(
                despawn_packets.iter().any(|p| matches!(
                    p,
                    UoPacket::DeleteObject { serial } if serial == old_serial
                )),
                "商人銷毀後應清除客戶端殘留 serial=0x{old_serial:08X}，實際={despawn_packets:?}"
            );
            assert!(
                world
                    .resource::<EntityMappingManager>()
                    .get_entity(*old_serial)
                    .is_none(),
                "商人銷毀後不得洩漏 serial=0x{old_serial:08X}"
            );
        }
        assert!(
            !despawn_packets.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { .. } | UoPacket::OpenBuyWindow { .. }
            )),
            "清理不得下發 0x24/0x74"
        );
        assert_eq!(world.query::<&VendorShopContainer>().iter(&world).count(), 0);
        assert_eq!(world.query::<&VendorBuyItem>().iter(&world).count(), 0);
        assert!(
            world
                .get::<VendorShopSyncState>(player)
                .is_none_or(|s| !s.vendors.contains_key(&vendor)),
            "商人銷毀後應移除玩家 VendorShopSyncState 紀錄"
        );

        // 3) 重生新商人後重新同步：分配全新無衝突序號，僅下發一次 0x2E/0x25 且再次呼叫維持冪等
        let respawned = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let respawned_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(respawned);
        world
            .entity_mut(respawned)
            .insert(NetworkSerial::new(respawned_serial));

        let resync = sync_vendor_shop_containers_to_player(&mut world, player, respawned)
            .expect("respawned vendor should sync cleanly");
        assert_eq!(resync.equip_packets_sent, 2);
        assert_eq!(resync.item_packets_sent, 6);
        assert!(!tracked_serials.contains(&resync.shop_buy_serial));
        assert!(!tracked_serials.contains(&resync.shop_buy_restock_serial));

        let resync_packets = drain_packets(&mut rx);
        let equip_count = resync_packets
            .iter()
            .filter(|p| matches!(p, UoPacket::EquipUpdate { .. }))
            .count();
        let item_count = resync_packets
            .iter()
            .filter(|p| matches!(p, UoPacket::AddToContainer(_)))
            .count();
        assert_eq!(equip_count, 2);
        assert_eq!(item_count, 6);
        assert!(
            !resync_packets.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { .. } | UoPacket::OpenBuyWindow { .. }
            )),
            "E3A2b 重生同步不得下發 0x24/0x74"
        );

        // 再次同步應完全冪等（0 封包）
        let idempotent = sync_vendor_shop_containers_to_player(&mut world, player, respawned)
            .expect("idempotent check should succeed");
        assert_eq!(idempotent.equip_packets_sent, 0);
        assert_eq!(idempotent.item_packets_sent, 0);
        assert!(drain_events(&mut rx).is_empty());
        assert!(world.get::<VendorShopContainers>(respawned).is_some());
    }

    #[test]
    fn test_vendor_buy_missing_or_incomplete_layer_data_suppresses_0x24_0x74_and_0x1d_with_fallback() {
        use crate::core::ecs::components::VendorShopContainers;
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, collect_active_shop_layer_items,
        };

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xEF, 1480, 1618);
        let player = resolve_player(&world, sid, 0xEF).expect("player entity");
        let _ = drain_events(&mut rx);

        // A) 缺少 VendorInventoryComponent 時，sync_vendor_shop_containers_to_player 回傳 None 並發系統訊息，無 0x24/0x74/0x1D
        let incomplete_vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
            ))
            .id();
        let incomplete_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(incomplete_vendor);
        world
            .entity_mut(incomplete_vendor)
            .insert(NetworkSerial::new(incomplete_serial));

        assert_eq!(
            sync_vendor_shop_containers_to_player(&mut world, player, incomplete_vendor),
            None
        );
        let events_a = drain_events(&mut rx);
        assert!(
            !events_a.iter().any(|ev| match ev {
                EcsToNetEvent::SendPacket(pkt) => matches!(
                    pkt,
                    UoPacket::ContainerOpen { .. }
                        | UoPacket::OpenBuyWindow { .. }
                        | UoPacket::DeleteObject { .. }
                        | UoPacket::EquipUpdate { .. }
                        | UoPacket::AddToContainer(_)
                ),
                EcsToNetEvent::SendRawPacket(raw) => {
                    matches!(raw.first().copied(), Some(0x24 | 0x74 | 0x1D | 0x2E | 0x25))
                }
                _ => false,
            }),
            "缺失資料時不得下發 0x24/0x74/0x1D 或殘缺 0x2E/0x25，實際={events_a:?}"
        );
        assert!(
            events_a.iter().any(|ev| matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == VENDOR_BUY_FALLBACK_MSG
            )),
            "缺失資料時應下發系統回退訊息，實際={events_a:?}"
        );

        // B) 建立完整商人後，模擬層級商品遺失（不完整狀態）呼叫購買層級預檢：不發 0x24/0x74/0x1D 並發系統訊息
        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_D001,
            item_id: 0x0F51,
            amount: 5,
            weight: 1,
            price: 20,
        });
        inv.max_stocks.insert(0x4000_D001, 10);
        world.entity_mut(incomplete_vendor).insert(inv);

        let initial_sync =
            sync_vendor_shop_containers_to_player(&mut world, player, incomplete_vendor)
                .expect("complete vendor should sync");
        assert_eq!(initial_sync.equip_packets_sent, 2);
        let _ = drain_events(&mut rx);

        // 故意銷毀其中一個 0x1A 商品實體造成層級資料不完整
        let active_item =
            collect_active_shop_layer_items(&world, incomplete_vendor, layer::SHOP_BUY)[0];
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(active_item);
        }
        world.despawn(active_item);

        assert_eq!(
            prepare_vendor_buy_layers_to_player(&mut world, player, incomplete_vendor),
            None
        );
        let events_b = drain_events(&mut rx);
        assert!(
            !events_b.iter().any(|ev| match ev {
                EcsToNetEvent::SendPacket(pkt) => matches!(
                    pkt,
                    UoPacket::ContainerOpen { .. }
                        | UoPacket::OpenBuyWindow { .. }
                        | UoPacket::DeleteObject { .. }
                        | UoPacket::EquipUpdate { .. }
                        | UoPacket::AddToContainer(_)
                ),
                EcsToNetEvent::SendRawPacket(raw) => {
                    matches!(raw.first().copied(), Some(0x24 | 0x74 | 0x1D | 0x2E | 0x25))
                }
                _ => false,
            }),
            "層級不完整時不得下發 0x24/0x74/0x1D 或半套視窗，實際={events_b:?}"
        );
        assert!(
            events_b.iter().any(|ev| matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == VENDOR_BUY_FALLBACK_MSG
            )),
            "層級不完整時應下發系統回退訊息，實際={events_b:?}"
        );

        // 移除整個 VendorShopContainers 亦應抑制 0x24/0x74/0x1D 並回退
        world
            .entity_mut(incomplete_vendor)
            .remove::<VendorShopContainers>();
        assert_eq!(
            prepare_vendor_buy_layers_to_player(&mut world, player, incomplete_vendor),
            None
        );
        let events_c = drain_events(&mut rx);
        assert!(
            events_c.iter().any(|ev| matches!(
                ev,
                EcsToNetEvent::SendPacket(UoPacket::MessageUnicode { text, .. })
                    if text == VENDOR_BUY_FALLBACK_MSG
            )) && !events_c.iter().any(|ev| matches!(
                ev,
                EcsToNetEvent::SendPacket(
                    UoPacket::ContainerOpen { .. }
                        | UoPacket::OpenBuyWindow { .. }
                        | UoPacket::DeleteObject { .. }
                )
            ))
        );

        // 修復補齊後可恢復正常同步（不發 0x24/0x74 且不重複發送未變更之 0x2E）
        let recovered =
            sync_vendor_shop_containers_to_player(&mut world, player, incomplete_vendor)
                .expect("recovered sync should succeed");
        assert_eq!(recovered.equip_packets_sent, 0);
        assert_eq!(recovered.item_packets_sent, 1);
        let recovered_packets = drain_packets(&mut rx);
        assert!(!recovered_packets.iter().any(|p| matches!(
            p,
            UoPacket::ContainerOpen { .. } | UoPacket::OpenBuyWindow { .. }
        )));
    }

    #[test]
    fn test_e3b_buy_window_fixed_sample_order_invariants_optional_0x24_and_fallback() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, ensure_vendor_shop_containers,
        };
        use crate::network::codec::UoCodec;
        use bytes::BytesMut;
        use tokio_util::codec::Encoder;

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xF1, 1480, 1618);
        let player = resolve_player(&world, sid, 0xF1).expect("player entity");
        let _ = drain_events(&mut rx);

        // 固定樣本：3 項異價異圖形商品，確保 0x25 逆序與 0x74 正序嚴格鏡像可辨識
        let mut inv = VendorInventoryComponent::new();
        let samples = [
            (0x4000_F101u32, 0x0F51u16, 4u16, 12u32, 0u16),
            (0x4000_F102u32, 0x13E3u16, 2u16, 45u32, 0x0480u16),
            (0x4000_F103u32, 0x1BF2u16, 7u16, 99u32, 0u16),
        ];
        for (serial, item_id, amount, price, _hue) in samples {
            inv.for_sale.push(VendorListEntry {
                item_serial: serial,
                item_id,
                amount,
                weight: 1,
                price,
            });
            inv.max_stocks.insert(serial, amount + 5);
        }

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("eligible vendor should create 0x1A/0x1B layer containers");

        // 1) 完整購買流程（含可選 0x24 置於最後）：0x2E(0x0E75) -> 0x25(逆序) -> 0x3C -> 0x74 -> 0x24
        try_open_vendor_buy_window_with_options(
            &mut world,
            sid,
            player,
            vendor,
            vendor_serial,
            true,
            |w, s, pkt| {
                send_packet(w, s, pkt);
                Ok::<(), std::convert::Infallible>(())
            },
        );
        let pkts = drain_packets(&mut rx);

        let equip_0x1a_idx = pkts
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::EquipUpdate {
                        item_serial,
                        item_id: 0x0E75,
                        layer: layer::SHOP_BUY,
                        parent_serial,
                        ..
                    } if *item_serial == links.shop_buy_serial && *parent_serial == vendor_serial
                )
            })
            .expect("應先下發 0x2E Layer 0x1A 容器且圖形固定為 0x0E75（不可為 0x2AF8）");

        let add_buy_positions: Vec<(usize, ContainerItemInfo)> = pkts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| match p {
                UoPacket::AddToContainer(info) if info.container == links.shop_buy_serial => {
                    Some((i, info.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(add_buy_positions.len(), 3);
        assert!(
            add_buy_positions
                .iter()
                .all(|(idx, _)| *idx > equip_0x1a_idx),
            "0x2E 必須嚴格先於 0x25"
        );

        let content_idx = pkts
            .iter()
            .position(|p| matches!(p, UoPacket::ContainerContent { .. }))
            .expect("應下發 0x3C ContainerContent");
        let buy_list_idx = pkts
            .iter()
            .position(|p| matches!(p, UoPacket::OpenBuyWindow { .. }))
            .expect("應下發 0x74 OpenBuyWindow");
        let display_idx = pkts
            .iter()
            .position(|p| {
                matches!(
                    p,
                    UoPacket::ContainerOpen { serial, gump_id }
                        if *serial == vendor_serial && *gump_id == VENDOR_BUY_GUMP_ID
                )
            })
            .expect("包含可選 0x24 時應下發 vendor_serial + gump 0x0030");

        let max_add_idx = add_buy_positions
            .iter()
            .map(|(idx, _)| *idx)
            .max()
            .expect("non-empty");
        assert!(max_add_idx < content_idx);
        assert!(content_idx < buy_list_idx);
        assert!(buy_list_idx < display_idx);
        assert_eq!(display_idx, pkts.len() - 1, "可選 0x24 必須置於最後");

        // 0x3C 內容驗證：container=shop_buy_serial, x=i+1, y=1
        match &pkts[content_idx] {
            UoPacket::ContainerContent { items } => {
                assert_eq!(items.len(), 3);
                for (i, item) in items.iter().enumerate() {
                    assert_eq!(item.container, links.shop_buy_serial);
                    assert_eq!(item.x, (i as u16) + 1);
                    assert_eq!(item.y, 1);
                    assert_eq!(item.item_id, samples[i].1);
                    assert_eq!(item.amount, samples[i].2);
                }
            }
            _ => unreachable!(),
        }

        // 0x74 與 0x25 逆序鏡像 + 編碼位元組（container_serial + price + nameLen=len(desc)，無 NUL）驗證
        match &pkts[buy_list_idx] {
            UoPacket::OpenBuyWindow {
                container_serial,
                items,
            } => {
                assert_eq!(*container_serial, links.shop_buy_serial);
                assert_ne!(*container_serial, vendor_serial);
                assert_eq!(items.len(), 3);

                // 0x25 插入順序必須為 0x74 價格陣列的嚴格逆序鏡像
                let add_item_ids: Vec<u16> = add_buy_positions
                    .iter()
                    .map(|(_, info)| info.item_id)
                    .collect();
                assert_eq!(add_item_ids, vec![0x1BF2, 0x13E3, 0x0F51]);

                // 0x74 為 0x3C 容器序（samples 順）的反序；0x25 最終順序由 0x3C 重建覆蓋。
                for (idx, entry) in items.iter().enumerate() {
                    let sample = &samples[samples.len() - 1 - idx];
                    assert_eq!(entry.price, sample.3 as i32);
                    assert_eq!(entry.desc, "");
                }

                let mut wire = BytesMut::new();
                UoCodec::new()
                    .encode(pkts[buy_list_idx].clone(), &mut wire)
                    .expect("0x74 encode");
                assert_eq!(wire[0], 0x74);
                assert_eq!(&wire[3..7], &links.shop_buy_serial.to_be_bytes());
                assert_eq!(wire[7], 3);
                // 每筆為 price(4) + nameLen(1 == len(desc)) + desc 位元組（無 NUL 終止符）
                let mut off = 8;
                for sample in samples.iter().rev() {
                    let expected_desc = "";
                    let expected_len = expected_desc.len();
                    assert_eq!(&wire[off..off + 4], &(sample.3 as i32).to_be_bytes());
                    assert_eq!(
                        wire[off + 4] as usize,
                        expected_len,
                        "nameLen 必須等於 desc.len()（無 NUL 終止符）"
                    );
                    assert_eq!(
                        &wire[off + 5..off + 5 + expected_len],
                        expected_desc.as_bytes()
                    );
                    off += 5 + expected_len;
                }
                assert_eq!(wire.len(), off);
            }
            _ => unreachable!(),
        }

        // 2) 可選省略 0x24 模式：仍下發 0x3C -> 0x74，不得下發 0x24
        try_open_vendor_buy_window_with_options(
            &mut world,
            sid,
            player,
            vendor,
            vendor_serial,
            false,
            |w, s, pkt| {
                send_packet(w, s, pkt);
                Ok::<(), std::convert::Infallible>(())
            },
        );
        let omitted_pkts = drain_packets(&mut rx);
        assert!(
            !omitted_pkts
                .iter()
                .any(|p| matches!(p, UoPacket::ContainerOpen { .. })),
            "省略 0x24 模式不得下發 0x24"
        );
        let c_idx = omitted_pkts
            .iter()
            .position(|p| matches!(p, UoPacket::ContainerContent { .. }))
            .expect("應下發 0x3C");
        let b_idx = omitted_pkts
            .iter()
            .position(|p| matches!(p, UoPacket::OpenBuyWindow { .. }))
            .expect("應下發 0x74");
        assert!(c_idx < b_idx);

        // 3) 缺失層容器回退：不得下發 0x24/0x74，且須下發 VENDOR_BUY_FALLBACK_MSG
        world.entity_mut(vendor).remove::<VendorShopContainers>();
        open_vendor_buy_window(&mut world, sid, player, vendor, vendor_serial);
        let fallback_pkts = drain_packets(&mut rx);
        assert!(
            !fallback_pkts.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { .. }
                    | UoPacket::OpenBuyWindow { .. }
                    | UoPacket::ContainerContent { .. }
            )),
            "缺失層容器時不得下發 0x24/0x74/0x3C"
        );
        assert!(fallback_pkts.iter().any(|p| matches!(
            p,
            UoPacket::MessageUnicode { text, .. } if text == VENDOR_BUY_FALLBACK_MSG
        )));
    }

    #[test]
    fn eq_opl_4a_e2e_0x13_equip_sword_syncs_equipment_and_deals_14_to_16_damage() {
        use std::time::{Duration, Instant};

        use crate::core::ecs::events::{
            DamageEvent, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent, SkillUsedEvent,
        };
        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, Combatant, combat_attack_system,
        };
        use crate::core::ecs::systems::combat_abilities::{
            CombatAbilityManager, WeaponAbilityConfig,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, ensure_vendor_shop_containers,
        };

        let (mut world, sender) = setup();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();
        world.init_resource::<CombatAbilityManager>();
        world.init_resource::<WeaponAbilityConfig>();

        let (sid, mut rx) = join(&mut world, &sender, 0xA1, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        // 1. 商店路徑生成 0x13B9 維京劍並放入玩家背包
        let mut v_inv = VendorInventoryComponent::new();
        v_inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9401,
            item_id: 0x13B9,
            amount: 1,
            weight: 6,
            price: 55,
        });
        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                v_inv,
            ))
            .id();
        let links = ensure_vendor_shop_containers(&mut world, vendor).expect("shop init");
        let sword_ent = world
            .get::<Container>(links.shop_buy_container)
            .expect("shop container")
            .items
            .iter()
            .copied()
            .find(|&e| world.get::<Item>(e).is_some_and(|it| it.item_id == 0x13B9))
            .expect("shop 0x13B9");
        let sword_serial = serial_of(&world, sword_ent).expect("sword serial");
        let sword_weight = world.get::<Item>(sword_ent).map_or(6, |it| it.weight);
        if let Some(mut item) = world.get_mut::<Item>(sword_ent) {
            item.movable = true;
        }
        world
            .entity_mut(sword_ent)
            .remove::<VendorBuyItem>()
            .insert((
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 40, y: 60 },
            ));
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(sword_ent, sword_weight)),
            "商店劍應可放入玩家背包"
        );
        sync_backpack_container(&mut world, player, sword_ent, true);

        // 2. 透過真實 0x07 拾起 + 0x13 穿戴請求處理器穿上
        lift(&sender, &mut world, sid, 0xA1, sword_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0xA1,
                item_serial: sword_serial,
                layer: layer::ONE_HANDED,
                target_serial: 0xA1,
            },
        );
        drain_packets(&mut rx);

        // 斷言 Equipment::MainHand == 劍 entity 且 PlayerEquipment.layers 同值
        assert_eq!(
            world
                .get::<Equipment>(player)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand)),
            Some(sword_ent),
            "0x13 穿戴後 Equipment::MainHand 必須同步為劍實體"
        );
        assert!(
            world
                .get::<PlayerEquipment>(player)
                .is_some_and(|peq| peq.layers.contains(&(layer::ONE_HANDED, sword_ent))),
            "PlayerEquipment.layers 應含 ONE_HANDED 劍實體"
        );

        // 3. 隔離力量／技能加成，實測 combat_attack_system 一刀傷害落在 14..=16
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        if let Some(mut cs) = world.get_mut::<CombatStats>(player) {
            cs.strength = 0;
            cs.dexterity = 0;
            cs.hit_points = 100;
            cs.max_hit_points = 100;
        }
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        world
            .entity_mut(player)
            .insert((Combatant, atk_state, AttackTarget { target: defender }));

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut armed_dmg = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(player)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world
                .get::<CombatStats>(defender)
                .expect("def stats")
                .hit_points;
            if hp < 100 {
                armed_dmg = Some(100 - hp);
                break;
            }
        }
        let dmg = armed_dmg.expect("持劍 32 次揮擊內應至少命中一次");
        assert!(
            (14..=16).contains(&dmg),
            "R13 穿戴後實戰一刀傷害應落在 14..=16，實際={dmg}"
        );

        // 4. 卸下裝備（0x07 從 Equipped 拿起）→ Equipment 槽位清零，傷害回到基礎 1
        lift(&sender, &mut world, sid, 0xA1, sword_serial, 1);
        drain_packets(&mut rx);
        assert_eq!(
            world
                .get::<Equipment>(player)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand)),
            None,
            "卸下後 Equipment::MainHand 應清零"
        );
        assert!(
            world
                .get::<PlayerEquipment>(player)
                .is_some_and(|peq| !peq.layers.iter().any(|&(_, e)| e == sword_ent)),
            "卸下後 PlayerEquipment.layers 不應殘留劍實體"
        );

        world
            .get_mut::<CombatStats>(defender)
            .expect("def stats")
            .hit_points = 100;
        let mut unarmed_dmg = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(player)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world
                .get::<CombatStats>(defender)
                .expect("def stats")
                .hit_points;
            if hp < 100 {
                unarmed_dmg = Some(100 - hp);
                break;
            }
        }
        assert_eq!(
            unarmed_dmg,
            Some(1),
            "卸下劍後空手傷害應回到基礎 1"
        );
    }

    #[test]
    fn eq_opl_4a_r15_equip_platemail_0x1415_combat_resist_equals_status_bar() {
        use crate::core::ecs::systems::combat::{
            ElementalResistances, ResistanceCaps, aggregate_equipment_resistances,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::item::ArmorStats;

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xA2, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        let plate_entity = spawn_item_with_defaults(
            &mut world,
            Item::new(0x1415, "Platemail Tunic"),
            Some(layer::INNER_TORSO),
        );
        let plate_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(plate_entity);
        world
            .entity_mut(plate_entity)
            .insert(NetworkSerial::new(plate_serial));
        let plate_weight = world.get::<Item>(plate_entity).map_or(10, |it| it.weight);
        world.entity_mut(plate_entity).insert((
            ItemLocation::Backpack { owner: player },
            ContainerPosition { x: 40, y: 60 },
        ));
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(plate_entity, plate_weight))
        );
        sync_backpack_container(&mut world, player, plate_entity, true);

        // 透過真實 0x13 穿戴流程穿上板甲
        lift(&sender, &mut world, sid, 0xA2, plate_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0xA2,
                item_serial: plate_serial,
                layer: layer::INNER_TORSO,
                target_serial: 0xA2,
            },
        );
        drain_packets(&mut rx);

        assert_eq!(
            world
                .get::<Equipment>(player)
                .and_then(|eq| eq.get_equipped(EquipSlot::Chest)),
            Some(plate_entity),
            "0x13 穿戴板甲後 Equipment::Chest 應同步"
        );

        let eq = world.get::<Equipment>(player).expect("Equipment");
        let combat_res = aggregate_equipment_resistances(
            eq.equipped_items().map(|(slot, ent)| {
                (
                    *slot,
                    world.get::<ArmorStats>(*ent),
                    world.get::<ElementalResistances>(*ent),
                )
            }),
            ElementalResistances::default(),
            ResistanceCaps::default(),
        );
        let status_metrics =
            crate::core::network_bridge::compute_entity_status_combat_metrics(&world, player);

        assert_eq!(combat_res.physical(), status_metrics.physical_resist);
        assert_eq!(combat_res.fire(), status_metrics.fire_resist);
        assert_eq!(combat_res.cold(), status_metrics.cold_resist);
        assert_eq!(combat_res.poison(), status_metrics.poison_resist);
        assert_eq!(combat_res.energy(), status_metrics.energy_resist);
        // 板甲 5；衣物（長褲/鞋子）不提供抗性
        assert_eq!(combat_res.physical(), 5);
    }

    #[test]
    fn eq_opl_4a_equip_persist_and_restore_keeps_equipment_in_sync() {
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::persistence::entity_repository::{
            default_component_serializers, snapshot_entity_with_defaults,
        };

        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0xA3, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        let sword_ent = spawn_item_with_defaults(
            &mut world,
            Item::new(0x13B9, "Viking Sword"),
            Some(layer::ONE_HANDED),
        );
        let sword_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(sword_ent);
        world
            .entity_mut(sword_ent)
            .insert(NetworkSerial::new(sword_serial));
        let sword_weight = world.get::<Item>(sword_ent).map_or(6, |it| it.weight);
        world.entity_mut(sword_ent).insert((
            ItemLocation::Backpack { owner: player },
            ContainerPosition { x: 40, y: 60 },
        ));
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(sword_ent, sword_weight))
        );
        sync_backpack_container(&mut world, player, sword_ent, true);

        lift(&sender, &mut world, sid, 0xA3, sword_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0xA3,
                item_serial: sword_serial,
                layer: layer::ONE_HANDED,
                target_serial: 0xA3,
            },
        );
        drain_packets(&mut rx);

        // 1. 驗證 EquipmentSerializer 在有 Equipment 元件時可序列化並還原
        let entity_data =
            snapshot_entity_with_defaults(player, 1, &world).expect("snapshot_entity_with_defaults");
        let eq_bytes = entity_data
            .components
            .get("Equipment")
            .expect("EquipmentSerializer 應序列化 Equipment 元件");
        let serializers = default_component_serializers();
        let restored_raw = world.spawn_empty().id();
        serializers
            .get("Equipment")
            .expect("EquipmentSerializer")
            .deserialize(eq_bytes, restored_raw, &mut world)
            .expect("Equipment deserialize");
        assert_eq!(
            world
                .get::<Equipment>(restored_raw)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand)),
            Some(sword_ent)
        );

        // 2. 驗證玩家持久化物品快照 capture + restore 後 Equipment 與 PlayerEquipment 一致
        let saved = capture_player_items(&world, player);
        let rehydrated_player = world.spawn((Player::default(), Inventory::new(100, 400))).id();
        restore_player_equipment(&mut world, rehydrated_player, 0xA4, &saved);

        let peq = world
            .get::<PlayerEquipment>(rehydrated_player)
            .expect("restored PlayerEquipment");
        let eq = world
            .get::<Equipment>(rehydrated_player)
            .expect("restored Equipment");
        let expected_sword = peq
            .layers
            .iter()
            .find_map(|&(l, e)| (l == layer::ONE_HANDED).then_some(e))
            .expect("還原後的 PlayerEquipment 應含 ONE_HANDED 武器");
        assert_eq!(
            eq.get_equipped(EquipSlot::MainHand),
            Some(expected_sword),
            "還原後 Equipment::MainHand 應與 PlayerEquipment 一致"
        );
    }

    #[test]
    fn test_infer_equip_layer_two_handed_and_one_handed_weapons() {
        for two_handed_id in [
            0x0F61, 0x0F62, 0x0F63, 0x0F44, 0x0F45, 0x0F46, 0x13B2, 0x1402, 0x13F8, 0x0DF0,
            0x0DF1, 0x13B0,
            // [待確認規格] 保留現值項目（與種子清單出入，依本庫 combat.rs / 既有規格保留）
            0x0F4F, 0x0F50, 0x13B1, 0x13AF,
        ] {
            assert_eq!(
                infer_equip_layer(two_handed_id),
                Some(layer::TWO_HANDED),
                "0x{two_handed_id:04X} 應映射為 TWO_HANDED"
            );
        }
        for one_handed_id in [
            ITEM_ID_DAGGER,
            0x0F51,
            0x0F52,
            0x0F5C,
            0x0F5D,
            0x0F43,
            0x0F5E,
            0x0F5F,
            0x0F60,
            0x13B5,
            0x13FE,
            // [待確認規格] 保留現值項目（0x13B9 Viking Sword、0x13FF Katana）
            0x13B9,
            0x13FF,
        ] {
            assert_eq!(
                infer_equip_layer(one_handed_id),
                Some(layer::ONE_HANDED),
                "0x{one_handed_id:04X} 應映射為 ONE_HANDED"
            );
        }
    }

    #[test]
    fn test_infer_equip_layer_r17_confirmed_ids() {
        for two_handed_id in [0x13AF, 0x13B0, 0x1402, 0x1403] {
            assert_eq!(
                infer_equip_layer(two_handed_id),
                Some(layer::TWO_HANDED),
                "0x{two_handed_id:04X} 應映射為 TWO_HANDED"
            );
        }
        assert_eq!(
            infer_equip_layer(0x0F5D),
            Some(layer::ONE_HANDED),
            "0x0F5D 應映射為 ONE_HANDED"
        );
    }

    #[test]
    fn test_infer_equip_layer_sa07_gargish_45_items() {
        let cases: &[(u16, u8)] = &[
            // 單手武器 (12)
            (0x08FE, layer::ONE_HANDED),
            (0x0902, layer::ONE_HANDED),
            (0x090A, layer::ONE_HANDED),
            (0x090C, layer::ONE_HANDED),
            (0x48AE, layer::ONE_HANDED),
            (0x48B6, layer::ONE_HANDED),
            (0x48BA, layer::ONE_HANDED),
            (0x48BC, layer::ONE_HANDED),
            (0x48BE, layer::ONE_HANDED),
            (0x48C2, layer::ONE_HANDED),
            (0x48C6, layer::ONE_HANDED),
            (0x48CA, layer::ONE_HANDED),
            // 雙手武器 (12)
            (0x08FD, layer::TWO_HANDED),
            (0x0908, layer::TWO_HANDED),
            (0x48B0, layer::TWO_HANDED),
            (0x48B2, layer::TWO_HANDED),
            (0x48B4, layer::TWO_HANDED),
            (0x48B8, layer::TWO_HANDED),
            (0x48C0, layer::TWO_HANDED),
            (0x48C4, layer::TWO_HANDED),
            (0x48C8, layer::TWO_HANDED),
            (0x48CC, layer::TWO_HANDED),
            (0x48CE, layer::TWO_HANDED),
            (0x48D0, layer::TWO_HANDED),
            // 盾牌 (3)
            (0x4201, layer::TWO_HANDED),
            (0x4228, layer::TWO_HANDED),
            (0x422A, layer::TWO_HANDED),
            // 飾品 (4)
            (0x4210, layer::NECK),
            (0x4211, layer::BRACELET),
            (0x4212, layer::RING),
            (0x4213, layer::EARRINGS),
            // 戰裙 Kilt (3)
            (0x0288, layer::GLOVES),
            (0x030C, layer::GLOVES),
            (0x0311, layer::GLOVES),
            // 翼甲 Wing Armor (1)
            (0x457E, layer::CLOAK),
            // 護臂 Arms (3)
            (0x0284, layer::ARMS),
            (0x0302, layer::ARMS),
            (0x0308, layer::ARMS),
            // 胸甲 Chest (4)
            (0x0286, layer::INNER_TORSO),
            (0x0304, layer::INNER_TORSO),
            (0x030A, layer::INNER_TORSO),
            (0x0406, layer::INNER_TORSO),
            // 護腿 Legs (3)
            (0x028A, layer::PANTS),
            (0x0305, layer::PANTS),
            (0x030E, layer::PANTS),
        ];
        assert_eq!(cases.len(), 45);
        for &(item_id, expected_layer) in cases {
            let actual = infer_equip_layer(item_id);
            assert!(actual.is_some(), "0x{item_id:04X} 應有裝備層位");
            assert_eq!(
                actual,
                Some(expected_layer),
                "0x{item_id:04X} 應映射為層位 0x{expected_layer:02X}"
            );
        }
    }

    #[test]
    fn test_equip_0x13_two_handed_weapon_0x0f61_layer_2_not_bounced() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x99, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        // 若初始裝備已佔用 TWO_HANDED 或 ONE_HANDED，先清空手部層位以便單獨驗證 0x13 穿戴
        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.layers
                .retain(|&(l, _)| l != layer::ONE_HANDED && l != layer::TWO_HANDED);
        }

        let longsword = world
            .spawn((
                Item {
                    item_id: 0x0F61,
                    name: "Longsword".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 30, y: 40 },
            ))
            .id();
        let longsword_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(longsword);
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(longsword, 1))
        );
        sync_backpack_container(&mut world, player, longsword, true);

        lift(&sender, &mut world, sid, 0x99, longsword_serial, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0x99,
                item_serial: longsword_serial,
                layer: layer::TWO_HANDED,
                target_serial: 0x99,
            },
        );

        let out = drain_packets(&mut rx);
        assert!(
            !out.iter()
                .any(|p| matches!(p, UoPacket::LiftReject { .. })),
            "客戶端以 layer 2 穿戴 0x0F61 不應被 bounce"
        );
        assert!(out.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                layer,
                ..
            } if *item_serial == longsword_serial && *layer == layer::TWO_HANDED
        )));
        assert_eq!(
            world.get::<ItemLocation>(longsword),
            Some(&ItemLocation::Equipped {
                owner: player,
                layer: layer::TWO_HANDED,
            })
        );
    }

    #[test]
    fn test_drop_0x08_broadsword_0x0f5e_one_handed_and_0x0f61_two_handed() {
        let (mut world, sender) = setup();
        let (sid, mut rx) = join(&mut world, &sender, 0x9A, 100, 100);
        drain_packets(&mut rx);

        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        if let Some(mut eq) = world.get_mut::<PlayerEquipment>(player) {
            eq.layers
                .retain(|&(l, _)| l != layer::ONE_HANDED && l != layer::TWO_HANDED);
        }

        let broadsword = world
            .spawn((
                Item {
                    item_id: 0x0F5E,
                    name: "Broadsword".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 30, y: 40 },
            ))
            .id();
        let broadsword_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(broadsword);
        let longsword = world
            .spawn((
                Item {
                    item_id: 0x0F61,
                    name: "Longsword".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
                ContainerPosition { x: 40, y: 40 },
            ))
            .id();
        let longsword_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(longsword);
        assert!(world.get_mut::<Inventory>(player).is_some_and(|mut inv| {
            inv.add_item(broadsword, 1) && inv.add_item(longsword, 1)
        }));
        sync_backpack_container(&mut world, player, broadsword, true);
        sync_backpack_container(&mut world, player, longsword, true);

        lift(&sender, &mut world, sid, 0x9A, broadsword_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x9A,
            broadsword_serial,
            u16::MAX,
            u16::MAX,
            0x9A,
        );
        let out_1h = drain_packets(&mut rx);
        assert!(out_1h.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                layer,
                ..
            } if *item_serial == broadsword_serial && *layer == layer::ONE_HANDED
        )));
        assert_eq!(
            world.get::<ItemLocation>(broadsword),
            Some(&ItemLocation::Equipped {
                owner: player,
                layer: layer::ONE_HANDED,
            })
        );

        lift(&sender, &mut world, sid, 0x9A, longsword_serial, 1);
        drop_at(
            &sender,
            &mut world,
            sid,
            0x9A,
            longsword_serial,
            u16::MAX,
            u16::MAX,
            0x9A,
        );
        let out_2h = drain_packets(&mut rx);
        assert!(out_2h.iter().any(|p| matches!(
            p,
            UoPacket::EquipUpdate {
                item_serial,
                layer,
                ..
            } if *item_serial == longsword_serial && *layer == layer::TWO_HANDED
        )));
        assert_eq!(
            world.get::<ItemLocation>(longsword),
            Some(&ItemLocation::Equipped {
                owner: player,
                layer: layer::TWO_HANDED,
            })
        );
    }

    fn equip_item_on_layer2_via_0x13(
        item_id: u16,
        item_name: &str,
        item_serial_seed: u32,
        player_pos: (u16, u16),
    ) -> (World, mpsc::Receiver<EcsToNetEvent>, Entity, Entity) {
        use crate::core::ecs::events::{
            DamageEvent, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent, SkillUsedEvent,
        };
        use crate::core::ecs::systems::combat_abilities::{
            CombatAbilityManager, WeaponAbilityConfig,
        };

        let (mut world, sender) = setup();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();
        world.init_resource::<CombatAbilityManager>();
        world.init_resource::<WeaponAbilityConfig>();

        let (sid, mut rx) = join(&mut world, &sender, 0xA2, player_pos.0, player_pos.1);
        drain_packets(&mut rx);

        let player = world
            .resource::<EcsNetworkBridge>()
            .session_entry(sid)
            .and_then(|e| e.ecs_entity)
            .expect("應有玩家實體");

        let item_ent = spawn_item_with_defaults(
            &mut world,
            Item::new(item_id, item_name),
            Some(layer::TWO_HANDED),
        );
        let item_weight = world.get::<Item>(item_ent).map_or(6, |it| it.weight);
        if let Some(mut item) = world.get_mut::<Item>(item_ent) {
            item.movable = true;
        }
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(item_ent, item_serial_seed);
        world.entity_mut(item_ent).insert((
            NetworkSerial::new(item_serial_seed),
            ItemLocation::Backpack { owner: player },
            ContainerPosition { x: 40, y: 60 },
        ));
        assert!(
            world
                .get_mut::<Inventory>(player)
                .is_some_and(|mut inv| inv.add_item(item_ent, item_weight)),
            "物品應可放入玩家背包"
        );
        sync_backpack_container(&mut world, player, item_ent, true);

        lift(&sender, &mut world, sid, 0xA2, item_serial_seed, 1);
        send(
            &sender,
            &mut world,
            NetToEcsCommand::PlayerEquipItem {
                session_id: sid,
                player_serial: 0xA2,
                item_serial: item_serial_seed,
                layer: layer::TWO_HANDED,
                target_serial: 0xA2,
            },
        );
        drain_packets(&mut rx);

        (world, rx, player, item_ent)
    }

    #[test]
    fn eq_opl_4d_layer2_longsword_0x0f61_equips_main_hand_and_deals_14_to_16() {
        use std::time::{Duration, Instant};

        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, Combatant, combat_attack_system,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};

        let (mut world, _rx, player, sword_ent) =
            equip_item_on_layer2_via_0x13(0x0F61, "Longsword", 0x4000_9501, (100, 100));

        let eq = world.get::<Equipment>(player).expect("player Equipment");
        assert_eq!(
            eq.get_equipped(EquipSlot::MainHand),
            Some(sword_ent),
            "layer 2 長劍 0x0F61 穿戴後應同步至 MainHand"
        );
        assert_eq!(
            eq.get_equipped(EquipSlot::OffHand),
            None,
            "layer 2 長劍 0x0F61 不應誤入 OffHand"
        );

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        if let Some(mut cs) = world.get_mut::<CombatStats>(player) {
            cs.strength = 0;
            cs.dexterity = 0;
            cs.hit_points = 100;
            cs.max_hit_points = 100;
        }
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        world
            .entity_mut(player)
            .insert((Combatant, atk_state, AttackTarget { target: defender }));

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut armed_dmg = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(player)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world
                .get::<CombatStats>(defender)
                .expect("def stats")
                .hit_points;
            if hp < 100 {
                armed_dmg = Some(100 - hp);
                break;
            }
        }
        let dmg = armed_dmg.expect("持 layer 2 長劍 32 次揮擊內應至少命中一次");
        assert!(
            (14..=16).contains(&dmg),
            "layer 2 長劍 0x0F61 實戰傷害應落在 14..=16，實際={dmg}"
        );
    }

    #[test]
    fn eq_opl_4d_layer2_bow_0x13b1_stays_ranged_and_deals_15_to_19() {
        use std::time::{Duration, Instant};

        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, Combatant, combat_attack_system, is_ranged_weapon,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::item::{WeaponStats, WeaponType};

        let (mut world, _rx, player, bow_ent) =
            equip_item_on_layer2_via_0x13(0x13B1, "Bow", 0x4000_9502, (100, 100));

        let bow_stats = world.get::<WeaponStats>(bow_ent).expect("bow WeaponStats");
        assert_eq!(bow_stats.weapon_type, WeaponType::Bow);
        assert!(
            is_ranged_weapon(Some(bow_stats.weapon_type)),
            "0x13B1 弓必須維持遠程武器判定"
        );
        assert_eq!(
            world
                .get::<Equipment>(player)
                .and_then(|eq| eq.get_equipped(EquipSlot::MainHand)),
            Some(bow_ent),
            "layer 2 弓 0x13B1 應同步至 MainHand"
        );

        // 距離 5 格（超出近戰射程，僅遠程攻擊可命中），並於玩家 Container 放入箭矢 0x0F3F
        use crate::core::ecs::systems::inventory::{ItemWeight, Stackable};
        use crate::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
        let arrows = world
            .spawn((
                ItemData {
                    item_id: 0x0F3F,
                    name: "Arrow".to_string(),
                    description: "箭矢".to_string(),
                    base_value: 2,
                    item_type: ItemType::Misc,
                    rarity: ItemRarity::Common,
                    level_requirement: 0,
                },
                ItemWeight(1),
                Stackable {
                    stack_size: 40,
                    max_stack: 100,
                },
            ))
            .id();
        let mut player_bag = Container::default();
        player_bag.add_item(arrows, 1);
        world.entity_mut(player).insert(player_bag);

        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(105.0, 100.0, 0.0), 0, 0),
            ))
            .id();
        if let Some(mut cs) = world.get_mut::<CombatStats>(player) {
            cs.strength = 0;
            cs.dexterity = 0;
            cs.hit_points = 100;
            cs.max_hit_points = 100;
        }
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        world
            .entity_mut(player)
            .insert((Combatant, atk_state, AttackTarget { target: defender }));

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut ranged_dmg = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(player)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world
                .get::<CombatStats>(defender)
                .expect("def stats")
                .hit_points;
            if hp < 100 {
                ranged_dmg = Some(100 - hp);
                break;
            }
        }
        let dmg = ranged_dmg.expect("距離 5 格持弓 32 次射擊內應至少命中一次");
        assert!(
            (15..=19).contains(&dmg),
            "layer 2 弓 0x13B1 遠程傷害應落在 15..=19，實際={dmg}"
        );
    }

    #[test]
    fn eq_opl_4d_layer2_shield_0x1b72_stays_off_hand_and_triggers_parry() {
        use std::time::{Duration, Instant};

        use crate::core::ecs::events::SkillUsedEvent;
        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, Combatant, combat_attack_system, is_shield_item_id,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::item::WeaponStats;
        use crate::core::ecs::systems::skill::{SkillId, SkillSet};

        let (mut world, _rx, defender, shield_ent) =
            equip_item_on_layer2_via_0x13(0x1B72, "Bronze Shield", 0x4000_9503, (100, 100));

        assert!(is_shield_item_id(0x1B72));
        assert!(
            world.get::<WeaponStats>(shield_ent).is_none(),
            "盾牌 0x1B72 不應掛載 WeaponStats"
        );
        let eq = world.get::<Equipment>(defender).expect("defender Equipment");
        assert_eq!(
            eq.get_equipped(EquipSlot::OffHand),
            Some(shield_ent),
            "layer 2 盾牌 0x1B72 必須維持在 OffHand"
        );
        assert_eq!(
            eq.get_equipped(EquipSlot::MainHand),
            None,
            "盾牌 0x1B72 不應進入 MainHand"
        );

        // 驗證防禦者走 combat_attack_system 的 has_shield 路徑會觸發 Parrying SkillUsedEvent
        use crate::core::ecs::systems::item::{ItemData, ItemRarity, ItemType};
        world.entity_mut(shield_ent).insert(ItemData {
            item_id: 0x1B72,
            name: "Bronze Shield".to_string(),
            description: "青銅盾".to_string(),
            base_value: 50,
            item_type: ItemType::Shield,
            rarity: ItemRarity::Common,
            level_requirement: 0,
        });
        world
            .entity_mut(defender)
            .insert((Combatant, SkillSet::new()));

        let attacker_weapon = world
            .spawn((
                Item::new(0x0F61, "Attacker Longsword"),
                WeaponStats {
                    min_damage: 14,
                    max_damage: 16,
                    ..WeaponStats::default()
                },
            ))
            .id();
        let mut atk_eq = Equipment::default();
        atk_eq.equip(EquipSlot::MainHand, attacker_weapon);
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        let attacker = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                atk_state,
                AttackTarget { target: defender },
                atk_eq,
                Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut saw_parry_skill = false;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(attacker)
                .expect("atk state")
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let mut events = world.resource_mut::<bevy_ecs::message::Messages<SkillUsedEvent>>();
            if events
                .drain()
                .any(|ev| ev.caster == defender && ev.skill_id == SkillId::Parrying.as_u16())
            {
                saw_parry_skill = true;
                break;
            }
        }
        assert!(
            saw_parry_skill,
            "持盾牌 0x1B72 受擊時應維持 has_shield=true 並觸發 Parrying 判定"
        );
    }

    #[test]
    fn test_weapon_hit_chance_bonus_flows_into_attack_system() {
        use std::time::{Duration, Instant};

        use crate::core::ecs::events::{
            DamageEvent, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent, SkillUsedEvent,
        };
        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, Combatant, combat_attack_system,
        };
        use crate::core::ecs::systems::combat_abilities::{
            CombatAbilityManager, WeaponAbilityConfig,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::item::WeaponStats;

        fn run_32_ticks_with_hit_bonus(hit_chance_bonus: i16) -> u16 {
            let mut world = World::new();
            world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
            world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
            world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
            world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
            world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();
            world.init_resource::<CombatAbilityManager>();
            world.init_resource::<WeaponAbilityConfig>();

            let weapon = world
                .spawn(WeaponStats {
                    min_damage: 20,
                    max_damage: 20,
                    hit_chance_bonus,
                    ..WeaponStats::default()
                })
                .id();

            let defender = world
                .spawn((
                    Combatant,
                    CombatStats {
                        hit_points: 100,
                        max_hit_points: 100,
                        strength: 0,
                        dexterity: 0,
                        ..CombatStats::default()
                    },
                    CombatState::default(),
                    Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
                ))
                .id();

            let mut eq = Equipment::default();
            eq.slots.insert(EquipSlot::MainHand, weapon);
            let mut atk_state = CombatState::default();
            atk_state.start_combat(defender);
            let attacker = world
                .spawn((
                    Combatant,
                    CombatStats {
                        hit_points: 100,
                        max_hit_points: 100,
                        strength: 0,
                        dexterity: 0,
                        ..CombatStats::default()
                    },
                    atk_state,
                    AttackTarget { target: defender },
                    Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
                    eq,
                ))
                .id();

            let mut schedule = Schedule::default();
            schedule.add_systems(combat_attack_system);
            for _ in 0..32 {
                world
                    .get_mut::<CombatState>(attacker)
                    .expect("atk state")
                    .last_attack_time = Instant::now() - Duration::from_secs(10);
                schedule.run(&mut world);
            }
            world
                .get::<CombatStats>(defender)
                .expect("def stats")
                .hit_points
        }

        assert_eq!(
            run_32_ticks_with_hit_bonus(-200),
            100,
            "hit_chance_bonus=-200 命中率必 clamp 至 0.0，32 次揮擊不應命中"
        );
        assert!(
            run_32_ticks_with_hit_bonus(200) < 100,
            "hit_chance_bonus=+200 命中率必 clamp 至 1.0，32 tick 內 defender HP 必下降"
        );
    }
}

#[cfg(test)]
mod starter_kit_tests {
    use super::*;

    fn load_registry() -> StarterKitRegistry {
        match StarterKitRegistry::from_toml_str(include_str!("../../data/starter_kits.toml")) {
            Ok(registry) => registry,
            Err(e) => panic!("內建 starter_kits.toml 應可解析：{e}"),
        }
    }

    fn item_amount(kit: &StarterKit, item_id: u16) -> Option<u16> {
        kit.items
            .iter()
            .chain(kit.reagents.iter())
            .find(|entry| entry.item_id == item_id)
            .map(|entry| entry.amount)
    }

    #[test]
    fn starter_kit_loads_seven_professions() {
        let registry = load_registry();
        for profession in [
            profession::WARRIOR,
            profession::MAGE,
            profession::BLACKSMITH,
            profession::NECROMANCER,
            profession::PALADIN,
            profession::SAMURAI,
            profession::NINJA,
        ] {
            assert!(
                registry.kits.iter().any(|kit| kit.profession == profession),
                "缺少職業 {profession} 的初始物資配置"
            );
        }
    }

    #[test]
    fn starter_kit_warrior_equipment_and_gold() {
        let kit = load_registry().kit_for(profession::WARRIOR);
        assert_eq!(kit.gold, 100);
        assert!(kit.book_item_id.is_none());
        assert_eq!(kit.equipment.len(), 1);
        assert_eq!(kit.equipment[0].item_id, 0x0F61);
        assert_eq!(item_amount(&kit, ITEM_ID_BANDAGE), Some(10));
    }

    #[test]
    fn starter_kit_mage_book_and_reagents() {
        let kit = load_registry().kit_for(profession::MAGE);
        assert_eq!(kit.book_item_id, Some(0x0EFA));
        // 對齊 ServUO CharacterCreation 的初始法術位元遮罩。
        assert_eq!(
            kit.spells,
            vec![4, 5, 6, 11, 12, 16, 18, 20, 22, 28, 29, 30]
        );
        // 附三張一至三圈卷軸供抄錄。
        assert_eq!(item_amount(&kit, 0x1F2D), Some(1));
        assert_eq!(item_amount(&kit, 0x1F35), Some(1));
        assert_eq!(item_amount(&kit, 0x1F3D), Some(1));
        assert_eq!(kit.reagents.len(), 3);
        let reagent_total: u16 = kit.reagents.iter().map(|entry| entry.amount).sum();
        assert_eq!(reagent_total, 15);
        assert_eq!(item_amount(&kit, 0x0F7A), Some(5));
    }

    #[test]
    fn starter_kit_blacksmith_tools_and_materials() {
        let kit = load_registry().kit_for(profession::BLACKSMITH);
        assert!(kit.book_item_id.is_none());
        assert_eq!(kit.equipment[0].item_id, 0x13E3);
        assert_eq!(item_amount(&kit, 0x0FBB), Some(1));
        assert_eq!(item_amount(&kit, 0x1BF2), Some(50));
    }

    #[test]
    fn starter_kit_necromancer_book_and_reagents() {
        let kit = load_registry().kit_for(profession::NECROMANCER);
        assert_eq!(kit.book_item_id, Some(0x2253));
        assert_eq!(kit.spells, vec![101, 108, 112, 116]);
        let reagent_total: u16 = kit.reagents.iter().map(|entry| entry.amount).sum();
        assert_eq!(reagent_total, 15);
    }

    #[test]
    fn starter_kit_paladin_samurai_ninja_books() {
        let registry = load_registry();
        let paladin = registry.kit_for(profession::PALADIN);
        assert_eq!(paladin.book_item_id, Some(0x2252));
        assert_eq!(paladin.spells, (201..=210).collect::<Vec<u32>>());
        let samurai = registry.kit_for(profession::SAMURAI);
        assert_eq!(samurai.book_item_id, Some(0x238C));
        assert!(samurai.spells.is_empty(), "武士初始法書應為空書");
        let ninja = registry.kit_for(profession::NINJA);
        assert_eq!(ninja.book_item_id, Some(0x23A0));
        assert!(ninja.spells.is_empty(), "忍者初始法書應為空書");
        assert_eq!(item_amount(&ninja, 0x27AE), Some(25));
    }

    #[test]
    fn starter_kit_missing_file_falls_back_without_panic() {
        let registry =
            StarterKitRegistry::load_or_default("/nonexistent/ardor_uo/starter_kits.toml");
        assert!(registry.kits.len() >= 7);
        let kit = registry.kit_for(profession::WARRIOR);
        assert_eq!(kit.gold, 100);
        assert!(kit.equipment.iter().any(|entry| entry.item_id == 0x0F61));
    }

    #[test]
    fn starter_kit_unknown_profession_uses_safe_fallback() {
        let kit = load_registry().kit_for(profession::CUSTOM);
        assert!(!kit.items.is_empty());
        assert_eq!(kit.gold, 100);
    }

    #[test]
    fn mage_starter_book_carries_servuo_spell_mask_and_scrolls() {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        world.insert_resource(load_registry());
        let player = world.spawn(Inventory::default()).id();
        let appearance = CharacterAppearance {
            profession: profession::MAGE,
            ..CharacterAppearance::default()
        };

        let _ = spawn_starter_equipment(&mut world, player, 0x0000_1234, &appearance);

        let bp_entity = world
            .get::<PlayerEquipment>(player)
            .and_then(|eq| eq.backpack_entity)
            .expect("創角後應有背包");
        let items = world
            .get::<Container>(bp_entity)
            .expect("背包應為容器")
            .items
            .clone();

        let book_entity = items
            .iter()
            .copied()
            .find(|&entity| {
                world
                    .get::<Item>(entity)
                    .is_some_and(|item| item.item_id == SpellbookType::Magery.item_id())
            })
            .expect("法師創角應在背包生成魔法書");
        let book = world
            .get::<SpellbookComponent>(book_entity)
            .expect("魔法書應掛載 SpellbookComponent");
        assert_eq!(book.scroll_offset, 1);
        assert!(book.has_spell(4), "應預寫 Heal");
        assert!(book.has_spell(30), "應預寫 Lightning");
        assert!(!book.has_spell(1), "不應預寫 Clumsy（僅可由卷軸抄錄）");

        let scroll_count = items
            .iter()
            .filter(|&&entity| {
                world
                    .get::<Item>(entity)
                    .is_some_and(|item| (0x1F2D..=0x1F6D).contains(&item.item_id))
            })
            .count();
        assert_eq!(scroll_count, 3, "法師創角應附三張法術卷軸");
    }

    #[test]
    fn test_corpse_death_preserves_body_id_name_loot_and_0x3c_for_rat_and_alligator() {
        let mut world = World::new();
        let (sender, mut bridge) = crate::core::network_bridge::create_network_bridge(16, 16);
        let sid = sender.allocate_session_id();
        let (tx, mut rx) = sender.create_outbound_channel();
        let addr: std::net::SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        bridge.register_session(sid, addr, tx);
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<Messages<EntityDiedEvent>>();

        let player = world
            .spawn((
                Player::new("acc_rat".into(), "Hunter".into(), 0x1001),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial: 0x1001,
                    persistent_entity_id: 1,
                },
                NetworkSerial::new(0x1001),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player, 0x1001);
        // 生產環境於進世界時必定綁定玩家實體；測試須補齊，否則 `resolve_player`
        // 因 `in_world=false` 拒絕雙擊請求而無法驗證屍體容器封包。
        world
            .resource_mut::<crate::core::network_bridge::EcsNetworkBridge>()
            .bind_player_entity(
                sid,
                player,
                "acc_rat".to_string(),
                "Hunter".to_string(),
                0x1001,
                1,
            );

        let rat = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                UoAppearance {
                    body_type: 0x00EE,
                    hue: 0x01BB,
                    ..UoAppearance::default()
                },
                Tag::new("老鼠"),
            ))
            .id();
        let rat_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(rat);
        world.entity_mut(rat).insert(NetworkSerial::new(rat_serial));

        let alligator = world
            .spawn((
                Transform::new(Vec3::new(102.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                UoAppearance {
                    body_type: 0x00CA,
                    hue: 0,
                    ..UoAppearance::default()
                },
                Mobile {
                    name_mod: Some("鱷魚".to_string()),
                    ..Mobile::default()
                },
            ))
            .id();
        let gator_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(alligator);
        world
            .entity_mut(alligator)
            .insert(NetworkSerial::new(gator_serial));

        {
            let mut msgs = world.resource_mut::<Messages<EntityDiedEvent>>();
            msgs.write(EntityDiedEvent {
                entity: rat,
                killer: Some(player),
                timestamp: Instant::now(),
            });
            msgs.write(EntityDiedEvent {
                entity: alligator,
                killer: Some(player),
                timestamp: Instant::now(),
            });
        }

        let mut schedule = Schedule::default();
        schedule.add_systems((corpse_death_system, apply_corpse_loot_system).chain());
        schedule.run(&mut world);

        // 1. 驗證兩個屍體的 Body ID (amount)、名稱、與非空戰利品
        let mut corpses: Vec<(Entity, Item, Vec<Entity>)> = Vec::new();
        {
            let mut q = world.query::<(Entity, &Item, &Container, &Corpse)>();
            for (ent, item, container, _) in q.iter(&world) {
                corpses.push((ent, item.clone(), container.items.clone()));
            }
        }
        assert_eq!(corpses.len(), 2, "應生成 2 具屍體");

        let rat_corpse = corpses
            .iter()
            .find(|(_, item, _)| item.amount == 0x00EE)
            .expect("應找到老鼠 Body ID (0x00EE) 的屍體");
        assert_eq!(rat_corpse.1.item_id, ITEM_ID_CORPSE);
        assert_eq!(rat_corpse.1.color, 0x01BB);
        assert_eq!(rat_corpse.1.name, "老鼠 的屍體");
        assert!(!rat_corpse.2.is_empty(), "老鼠屍體應包含掉落物");

        let gator_corpse = corpses
            .iter()
            .find(|(_, item, _)| item.amount == 0x00CA)
            .expect("應找到鱷魚 Body ID (0x00CA) 的屍體");
        assert_eq!(gator_corpse.1.name, "鱷魚 的屍體");
        assert!(!gator_corpse.2.is_empty(), "鱷魚屍體應包含掉落物");

        // 2. 驗證所有掉落物皆有 NetworkSerial 與 ItemLocation::Corpse
        for &(corpse_ent, _, ref loot_entities) in &corpses {
            for &loot_ent in loot_entities {
                assert!(
                    world.get::<NetworkSerial>(loot_ent).is_some(),
                    "戰利品應分配 NetworkSerial"
                );
                assert_eq!(
                    world.get::<ItemLocation>(loot_ent),
                    Some(&ItemLocation::Corpse { corpse: corpse_ent }),
                    "戰利品應關聯至該屍體容器"
                );
            }
        }

        // 3. 驗證死亡廣播封包：0x1A WorldItem (amount=0x00EE)、0x89 CorpseClothing、0x54 死亡音效
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendPacket(UoPacket::WorldItem {
                item_id: ITEM_ID_CORPSE,
                amount: 0x00EE,
                ..
            })
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendRawPacket(raw) if !raw.is_empty() && raw[0] == 0x89
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            EcsToNetEvent::SendRawPacket(raw)
                if raw.len() == 12
                    && raw[0] == 0x54
                    && u16::from_be_bytes([raw[2], raw[3]]) == creature_death_sound(0x00EE)
        )));

        // 4. 玩家雙擊老鼠屍體 -> 應收到 0x24 (gump=0x0009) 與非空 0x3C ContainerContent
        let rat_corpse_serial = world
            .get::<NetworkSerial>(rat_corpse.0)
            .expect("屍體應有 serial")
            .serial;
        handle_use_item(&mut world, sid, 0x1001, rat_corpse_serial);

        let mut open_gump = None;
        let mut content_items = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                EcsToNetEvent::SendPacket(UoPacket::ContainerOpen { serial, gump_id })
                    if serial == rat_corpse_serial =>
                {
                    open_gump = Some(gump_id);
                }
                EcsToNetEvent::SendPacket(UoPacket::ContainerContent { items }) => {
                    content_items = items;
                }
                _ => {}
            }
        }
        assert_eq!(open_gump, Some(CORPSE_GUMP_ID));
        assert!(
            !content_items.is_empty()
                && content_items
                    .iter()
                    .any(|info| info.item_id == ITEM_ID_RAW_MEAT)
                && !content_items
                    .iter()
                    .any(|info| info.item_id == ITEM_ID_GOLD)
                && content_items.iter().all(|info| {
                    matches!(
                        info.item_id,
                        ITEM_ID_RAW_MEAT | ITEM_ID_HIDES | ITEM_ID_FEATHER | ITEM_ID_WOOL
                    )
                }),
            "雙擊老鼠屍體 0x3C 應包含生肉(0x09F1)且僅含動物資源、不含金幣，實際：{content_items:?}"
        );
    }

    #[test]
    fn test_humanoid_npc_death_transfers_equipment_and_emits_0x89_clothing() {
        let mut world = World::new();
        let (sender, mut bridge) = crate::core::network_bridge::create_network_bridge(16, 16);
        let sid = sender.allocate_session_id();
        let (tx, mut rx) = sender.create_outbound_channel();
        let addr: std::net::SocketAddr = "127.0.0.1:2593".parse().expect("解析測試位址失敗");
        bridge.register_session(sid, addr, tx);
        world.insert_resource(bridge);
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<Messages<EntityDiedEvent>>();

        world.spawn((
            Player::new("acc_obs".into(), "Observer".into(), 0x1001),
            Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
            SessionLink {
                session_id: sid,
                player_serial: 0x1001,
                persistent_entity_id: 1,
            },
        ));

        let dagger_ent = world
            .spawn(Item {
                item_id: ITEM_ID_DAGGER,
                amount: 1,
                weight: 1,
                name: "匕首".to_string(),
                movable: true,
                ..Item::default()
            })
            .id();
        let dagger_serial = allocate_item_serial(&world.resource::<EntityMappingManager>())
            .expect("應可分配武器序號");
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(dagger_ent, dagger_serial);
        world
            .entity_mut(dagger_ent)
            .insert(NetworkSerial::new(dagger_serial));

        let mut npc_eq = PlayerEquipment::default();
        npc_eq.layers.push((layer::ONE_HANDED, dagger_ent));

        let bandit = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                CombatStats::default(),
                UoAppearance {
                    body_type: 0x0190,
                    ..UoAppearance::default()
                },
                Tag::new("強盜"),
                npc_eq,
            ))
            .id();
        let bandit_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(bandit);
        world
            .entity_mut(bandit)
            .insert(NetworkSerial::new(bandit_serial));

        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: bandit,
                killer: None,
                timestamp: Instant::now(),
            });

        let mut schedule = Schedule::default();
        schedule.add_systems((corpse_death_system, apply_corpse_loot_system).chain());
        schedule.run(&mut world);

        let mut q = world.query::<(&Item, &Container, &Corpse)>();
        let (corpse_item, corpse_container, _) = q.iter(&world).next().expect("應生成強盜屍體");
        assert_eq!(corpse_item.amount, 0x0190);
        assert_eq!(corpse_item.name, "強盜 的屍體");
        assert!(
            corpse_container.items.contains(&dagger_ent),
            "人形怪物裝備的匕首應轉移至屍體容器"
        );

        let mut found_0x89_with_dagger = false;
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendRawPacket(raw) = ev
                && raw.len() >= 13
                && raw[0] == 0x89
                && raw[7] == layer::ONE_HANDED
                && u32::from_be_bytes([raw[8], raw[9], raw[10], raw[11]]) == dagger_serial
            {
                found_0x89_with_dagger = true;
            }
        }
        assert!(
            found_0x89_with_dagger,
            "0x89 Corpse Clothing 應包含死者生前裝備層與序號"
        );
    }

    #[test]
    fn test_sanitize_item_display_name() {
        let sanitized_cases = [
            ("apple%s%", "apple"),
            ("slab%s% of bacon", "slab of bacon"),
            ("  bread %s%  loaf  ", "bread loaf"),
            ("Normal Sword", "Normal Sword"),
            ("  Apple  ", "Apple"),
            ("", ""),
            ("%s%", ""),
            ("torch%es%", "torch"),
            ("bread loa%ves/f%", "bread loaf"),
            ("wheel%s% of cheese", "wheel of cheese"),
            ("iron ingot%s", "iron ingot"),
            ("rub%ies/y%", "ruby"),
            ("pil%es/e% of hides", "pile of hides"),
            ("feather%s", "feather"),
            ("Executioner's Cap%", "Executioner's Cap"),
        ];
        for (input, expected) in sanitized_cases {
            let actual = sanitize_item_display_name(input);
            assert_eq!(actual, expected, "input={input:?}");
            assert!(!actual.contains('%'), "unexpected '%' in {actual:?}");
            assert!(
                !actual.contains("  ") && actual == actual.trim(),
                "unexpected whitespace in {actual:?}"
            );
        }

        let preserved_cases = [
            "cheers 100%",
            "Sword of 100% luck",
            "50% off armor",
        ];
        for input in preserved_cases {
            let actual = sanitize_item_display_name(input);
            assert_eq!(actual, input, "input={input:?}");
            assert!(
                !actual.contains("  ") && actual == actual.trim(),
                "unexpected whitespace in {actual:?}"
            );
        }

        let trailing_whitespace_cases = [
            ("Torch 100% ", "Torch 100%"),
            ("Torch 100%", "Torch 100%"),
        ];
        for (input, expected) in trailing_whitespace_cases {
            let actual = sanitize_item_display_name(input);
            assert_eq!(actual, expected, "input={input:?}");
            assert!(
                !actual.contains("  ") && actual == actual.trim(),
                "unexpected whitespace in {actual:?}"
            );
        }
    }

    #[test]
    fn test_build_vendor_buy_packet_sanitizes_item_names_and_preserves_empty() {
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let named_ent = world
            .spawn(Item {
                item_id: 0x09D0,
                name: "Apple%s%".to_string(),
                ..Item::default()
            })
            .id();
        let unnamed_ent = world
            .spawn(Item {
                item_id: 0x09D1,
                name: String::new(),
                ..Item::default()
            })
            .id();
        let named_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(named_ent);
        let unnamed_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(unnamed_ent);

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: named_serial,
            item_id: 0x09D0,
            amount: 5,
            weight: 1,
            price: 3,
        });
        inv.for_sale.push(VendorListEntry {
            item_serial: unnamed_serial,
            item_id: 0x09D1,
            amount: 2,
            weight: 1,
            price: 7,
        });

        let (pkt_in_world, is_empty) =
            build_vendor_buy_packet_with_status(Some(&world), 0x4000_9001, &inv);
        assert!(!is_empty);
        match pkt_in_world {
            UoPacket::OpenBuyWindow { items, .. } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].price, 3);
                assert_eq!(items[0].desc, "Apple");
                assert_eq!(items[1].price, 7);
                assert_eq!(items[1].desc, "");
            }
            other => panic!("預期 OpenBuyWindow，實際={other:?}"),
        }

        // 未提供 world 時維持空字串回退
        match build_vendor_buy_packet(0x4000_9001, &inv) {
            UoPacket::OpenBuyWindow { items, .. } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].desc, "");
                assert_eq!(items[1].desc, "");
            }
            other => panic!("預期 OpenBuyWindow，實際={other:?}"),
        }
    }

    #[test]
    fn test_build_vendor_buy_window_packets_sanitizes_item_names_and_preserves_empty() {
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, ensure_vendor_shop_containers,
        };

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_A101,
            item_id: 0x09D0,
            amount: 4,
            weight: 1,
            price: 3,
        });
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_A102,
            item_id: 0x0978,
            amount: 2,
            weight: 1,
            price: 9,
        });
        inv.max_stocks.insert(0x4000_A101, 10);
        inv.max_stocks.insert(0x4000_A102, 10);

        let vendor = world
            .spawn((
                Transform::new(Vec3::new(1482.0, 1618.0, 20.0), 0, 0),
                Mobile::default(),
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Provisioner"),
                inv,
            ))
            .id();
        let vendor_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(vendor);
        world
            .entity_mut(vendor)
            .insert(NetworkSerial::new(vendor_serial));

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("eligible vendor should create shop containers");
        let active = collect_active_shop_layer_items(&world, vendor, layer::SHOP_BUY);
        assert_eq!(active.len(), 2);
        world
            .get_mut::<Item>(active[0])
            .expect("first shop item")
            .name = "Apple%s%".to_string();
        world
            .get_mut::<Item>(active[1])
            .expect("second shop item")
            .name = String::new();

        let pkts = build_vendor_buy_window_packets_with_options(
            &world,
            vendor,
            vendor_serial,
            links.shop_buy_serial,
            false,
        )
        .expect("build_vendor_buy_window_packets_with_options should succeed");

        match pkts.buy_list {
            UoPacket::OpenBuyWindow { items, .. } => {
                assert_eq!(items.len(), 2);
                // 0x74 條目為 0x3C 容器序的反序：index 0 對應 active[1]，index 1 對應 active[0]
                assert_eq!(items[0].price, 9);
                assert_eq!(items[0].desc, "");
                assert_eq!(items[1].price, 3);
                assert_eq!(items[1].desc, "Apple");
            }
            other => panic!("預期 OpenBuyWindow，實際={other:?}"),
        }
    }

    #[test]
    fn test_vendor_item_display_name_resolution_and_machine_guard() {
        use crate::core::asset_manager::{AssetManager, TileDataTable};

        let _assets_guard = crate::core::asset_manager::SCRIPT_ASSETS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::core::asset_manager::clear_script_assets();

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let valid_ent = world
            .spawn(Item {
                item_id: 0x09D0,
                name: "Golden Apple%s%".to_string(),
                ..Item::default()
            })
            .id();
        let empty_ent = world
            .spawn(Item {
                item_id: 0x09D1,
                name: String::new(),
                ..Item::default()
            })
            .id();
        let machine_ent = world
            .spawn(Item {
                item_id: 0x0C4F,
                name: "item_0x0C4F".to_string(),
                ..Item::default()
            })
            .id();

        let valid_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(valid_ent);
        let empty_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(empty_ent);
        let machine_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(machine_ent);

        // 1. 世界路徑有效名稱
        assert_eq!(
            vendor_item_display_name(Some(&world), valid_serial, 0x09D0),
            "Golden Apple"
        );
        // 2. 無名稱回退空字串
        assert_eq!(
            vendor_item_display_name(Some(&world), empty_serial, 0x09D1),
            ""
        );
        // 3. 機器名 item_0x0C4F 視為無名，無 tiledata 時回傳空字串
        assert_eq!(
            vendor_item_display_name(Some(&world), machine_serial, 0x0C4F),
            ""
        );

        // 4. tiledata 路徑：有名稱時機器名/無名回退 tiledata；世界有效名稱仍優先覆蓋 tiledata
        const LAND_SEC: usize = (16_384 / 32) * (4 + 32 * 30);
        const ITEM_GRP: usize = 4 + 32 * 41;
        let mut raw = vec![0u8; LAND_SEC + (65_536 / 32) * ITEM_GRP];
        let set_tile_name = |buf: &mut [u8], iid: usize, name: &[u8]| {
            let off = LAND_SEC + (iid / 32) * ITEM_GRP + 4 + (iid % 32) * 41;
            buf[off + 21..off + 21 + name.len()].copy_from_slice(name);
        };
        set_tile_name(&mut raw, 0x09D0, b"apple%s%\0");
        set_tile_name(&mut raw, 0x0C4F, b"slab%s% of bacon\0");

        let table = TileDataTable::from_raw_bytes(&raw).expect("parse synthetic tiledata");
        let assets = AssetManager::from_tile_data_for_test(table);

        assert_eq!(
            vendor_item_display_name_with_assets(Some(&world), Some(&assets), valid_serial, 0x09D0),
            "Golden Apple",
            "世界有效名稱應優先覆蓋 tiledata 名稱"
        );
        assert_eq!(
            vendor_item_display_name_with_assets(
                Some(&world),
                Some(&assets),
                machine_serial,
                0x0C4F
            ),
            "slab of bacon",
            "機器名應視為無名並回退至 tiledata 名稱"
        );
        assert_eq!(
            vendor_item_display_name_with_assets(None, Some(&assets), 0, 0x09D0),
            "apple"
        );
        crate::core::asset_manager::clear_script_assets();
    }

    #[test]
    fn test_vendor_item_display_name_for_entity_unregistered_serial() {
        use crate::core::asset_manager::{AssetManager, TileDataTable};

        let _assets_guard = crate::core::asset_manager::SCRIPT_ASSETS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::core::asset_manager::clear_script_assets();

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());

        let unregistered_ent = world
            .spawn(Item {
                item_id: 0x09D0,
                name: "Unregistered Apple%s%".to_string(),
                ..Item::default()
            })
            .id();

        assert_eq!(
            vendor_item_display_name_for_entity(&world, unregistered_ent, 0x09D0),
            "Unregistered Apple"
        );

        let unregistered_serial = 0x4000_9999;
        let by_serial = vendor_item_display_name(Some(&world), unregistered_serial, 0x09D0);
        assert_ne!(
            by_serial, "Unregistered Apple",
            "未註冊 serial 不得反查到實體名稱"
        );

        assert_eq!(
            vendor_item_display_name_with_assets(Some(&world), None, unregistered_serial, 0x09D0),
            ""
        );

        const LAND_SEC: usize = (16_384 / 32) * (4 + 32 * 30);
        const ITEM_GRP: usize = 4 + 32 * 41;
        let mut raw = vec![0u8; LAND_SEC + (65_536 / 32) * ITEM_GRP];
        let off = LAND_SEC + (0x09D0 / 32) * ITEM_GRP + 4 + (0x09D0 % 32) * 41;
        let name = b"apple%s%\0";
        raw[off + 21..off + 21 + name.len()].copy_from_slice(name);
        let table = TileDataTable::from_raw_bytes(&raw).expect("parse synthetic tiledata");
        let assets = AssetManager::from_tile_data_for_test(table);

        assert_eq!(
            vendor_item_display_name_with_assets(
                Some(&world),
                Some(&assets),
                unregistered_serial,
                0x09D0
            ),
            "apple"
        );
        crate::core::asset_manager::clear_script_assets();
    }

    #[test]
    fn test_build_vendor_buy_packet_sanitizes_tiledata_es_placeholder() {
        use crate::core::asset_manager::{AssetManager, TileDataTable};
        use crate::core::ecs::systems::vendor::{VendorInventoryComponent, VendorListEntry};

        const LAND_SEC: usize = (16_384 / 32) * (4 + 32 * 30);
        const ITEM_GRP: usize = 4 + 32 * 41;
        let mut raw = vec![0u8; LAND_SEC + (65_536 / 32) * ITEM_GRP];
        let torch_id: usize = 0x0F64;
        let off = LAND_SEC + (torch_id / 32) * ITEM_GRP + 4 + (torch_id % 32) * 41;
        let name = b"torch%es%\0";
        raw[off + 21..off + 21 + name.len()].copy_from_slice(name);
        let table = TileDataTable::from_raw_bytes(&raw).expect("parse synthetic tiledata");
        let assets = AssetManager::from_tile_data_for_test(table);

        let mut world = World::new();
        world.insert_resource(EntityMappingManager::new());
        let torch_ent = world
            .spawn(Item {
                item_id: 0x0F64,
                name: String::new(),
                ..Item::default()
            })
            .id();
        let torch_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(torch_ent);

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: torch_serial,
            item_id: 0x0F64,
            amount: 1,
            weight: 1,
            price: 8,
        });

        let (pkt, is_empty) = build_vendor_buy_packet_with_status_and_assets(
            Some(&world),
            Some(&assets),
            0x4000_9002,
            &inv,
        );
        assert!(!is_empty);
        match pkt {
            UoPacket::OpenBuyWindow { items, .. } => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].desc, "torch");
                assert!(!items[0].desc.contains('%'));
            }
            other => panic!("預期 OpenBuyWindow，實際={other:?}"),
        }
    }

    #[test]
    fn test_tiledata_item_display_name_resolves_apple_not_synthetic() {
        use crate::core::asset_manager::{AssetManager, TileDataTable};

        const LAND_SEC: usize = (16_384 / 32) * (4 + 32 * 30);
        const ITEM_GRP: usize = 4 + 32 * 41;
        let mut raw = vec![0u8; LAND_SEC + (65_536 / 32) * ITEM_GRP];
        let apple_id: usize = 0x09D0;
        let off = LAND_SEC + (apple_id / 32) * ITEM_GRP + 4 + (apple_id % 32) * 41;
        let name = b"apple%s%\0";
        raw[off + 21..off + 21 + name.len()].copy_from_slice(name);
        let table = TileDataTable::from_raw_bytes(&raw).expect("parse synthetic tiledata");
        let assets = AssetManager::from_tile_data_for_test(table);

        let resolved = tiledata_item_display_name_with_assets(Some(&assets), 0x09D0);
        assert_eq!(resolved, "apple");
        assert_ne!(resolved, "item_2512");
        assert_ne!(resolved, "Item_2512");

        let _assets_guard = crate::core::asset_manager::SCRIPT_ASSETS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::core::asset_manager::clear_script_assets();

        assert_eq!(tiledata_item_display_name(0x09D0), "");

        crate::core::asset_manager::set_script_assets(std::sync::Arc::clone(&assets));
        let global_resolved = tiledata_item_display_name(0x09D0);
        assert_eq!(global_resolved, "apple");
        assert_ne!(global_resolved, "item_2512");
        assert_ne!(global_resolved, "Item_2512");

        crate::core::asset_manager::clear_script_assets();
    }

    #[test]
    fn warrior_starter_broadsword_has_recipe_durability_and_clothes_stay_zero() {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        world.insert_resource(load_registry());
        let player = world.spawn(Inventory::default()).id();
        let appearance = CharacterAppearance {
            profession: profession::WARRIOR,
            ..CharacterAppearance::default()
        };

        let _ = spawn_starter_equipment(&mut world, player, 0x0000_1234, &appearance);

        let eq = world
            .get::<PlayerEquipment>(player)
            .expect("創角後應有 PlayerEquipment");

        let sword_entity = eq
            .layers
            .iter()
            .map(|&(_, e)| e)
            .find(|&e| world.get::<Item>(e).is_some_and(|it| it.item_id == 0x0F61))
            .expect("Warrior 應持有初始武器 0x0F61");
        let sword_item = world.get::<Item>(sword_entity).expect("武器 Item");
        let expected = crate::core::ecs::systems::vendor::resolve_item_max_durability(0x0F61);
        assert_eq!(expected, 65);
        assert_eq!(sword_item.durability, expected);
        assert_eq!(sword_item.max_durability, expected);

        let sword_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(sword_entity)
            .unwrap_or(0x4000_0001);
        let (_, pkt) = crate::core::network_bridge::build_item_opl_packet_for_entity(
            &world,
            sword_entity,
            sword_serial,
            sword_item,
        );
        match pkt {
            crate::network::codec::UoPacket::MegaClilocResponse { properties, .. } => {
                assert!(
                    properties
                        .iter()
                        .any(|p| p.arguments == format!("Durability: {expected}/{expected}")),
                    "初始武器 OPL 應含 Durability: {expected}/{expected}，實際: {properties:?}"
                );
            }
            other => panic!("unexpected packet: {other:?}"),
        }

        // 初始衣物維持 0/0 且 OPL 不輸出 Durability
        let shirt_entity = eq
            .layers
            .iter()
            .map(|&(_, e)| e)
            .find(|&e| {
                world
                    .get::<Item>(e)
                    .is_some_and(|it| it.item_id == ITEM_ID_SHIRT)
            })
            .expect("創角應有初始襯衫");
        let shirt_item = world.get::<Item>(shirt_entity).expect("襯衫 Item");
        assert_eq!(shirt_item.durability, 0);
        assert_eq!(shirt_item.max_durability, 0);
    }

    #[test]
    fn test_r10_restore_legacy_viking_sword_rebuilds_weapon_stats_and_opl() {
        use crate::core::ecs::systems::item::WeaponStats;
        use crate::core::ecs::components::{PersistedEquippedItem, PersistedPlayerItems};

        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        let player = world
            .spawn((
                Player::default(),
                Inventory::new(100, 400),
                Transform::default(),
            ))
            .id();

        let saved = PersistedPlayerItems {
            equipped: vec![PersistedEquippedItem {
                serial: Some(0x4000_7001),
                layer: layer::ONE_HANDED,
                item: Item {
                    item_id: 0x13B9,
                    amount: 1,
                    weight: 6,
                    durability: 0,
                    max_durability: 0,
                    movable: true,
                    name: "Viking Sword".to_string(),
                    ..Item::default()
                },
                spellbook: None,
            }],
            ..PersistedPlayerItems::default()
        };

        let _ = restore_player_equipment(&mut world, player, 0x0000_1235, &saved);
        let eq = world
            .get::<PlayerEquipment>(player)
            .expect("應還原 PlayerEquipment");
        let sword_entity = eq
            .layers
            .iter()
            .find(|&&(l, _)| l == layer::ONE_HANDED)
            .map(|&(_, e)| e)
            .expect("應還原 0x13B9 武器");

        let ws = world
            .get::<WeaponStats>(sword_entity)
            .expect("R10 舊存檔還原後應重建 WeaponStats");
        assert_eq!((ws.min_damage, ws.max_damage), (14, 16));
        assert_ne!(ws.min_damage, 1);

        let sword_item = world.get::<Item>(sword_entity).expect("Item");
        let expected_dur = crate::core::ecs::systems::vendor::resolve_item_max_durability(0x13B9);
        assert_eq!(sword_item.durability, expected_dur);
        assert_eq!(sword_item.max_durability, expected_dur);

        let sword_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(sword_entity)
            .unwrap_or(0x4000_7001);
        let (_, pkt) = crate::core::network_bridge::build_item_opl_packet_for_entity(
            &world,
            sword_entity,
            sword_serial,
            sword_item,
        );
        match pkt {
            crate::network::codec::UoPacket::MegaClilocResponse { properties, .. } => {
                assert!(
                    properties.iter().any(|p| p.arguments == "Damage: 14-16"),
                    "R10 還原後 OPL 應含 Damage: 14-16，實際: {properties:?}"
                );
            }
            other => panic!("unexpected packet: {other:?}"),
        }
    }

    #[test]
    fn test_r11_plate_armor_combat_resistance_matches_status_panel() {
        use crate::core::ecs::systems::combat::{
            ElementalResistances, ResistanceCaps, aggregate_equipment_resistances,
        };
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::item::ArmorStats;

        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        let player = world
            .spawn((
                Player::default(),
                CombatStats::default(),
                Inventory::new(100, 400),
                Transform::default(),
            ))
            .id();

        let (plate_entity, _) = spawn_equipped_layer(
            &mut world,
            player,
            0x0000_2001,
            layer::INNER_TORSO,
            Item {
                item_id: 0x1415,
                amount: 1,
                weight: 10,
                movable: true,
                name: "Platemail Tunic".to_string(),
                ..Item::default()
            },
        )
        .expect("應生成板甲胸");
        attach_equipment_stats_if_missing(&mut world, plate_entity, 0x1415, Some(layer::INNER_TORSO));

        let armor_stats = world
            .get::<ArmorStats>(plate_entity)
            .expect("板甲應掛載 ArmorStats")
            .clone();
        let elem_res = *world
            .get::<ElementalResistances>(plate_entity)
            .expect("板甲應掛載 ElementalResistances");

        let mut eq = Equipment::default();
        eq.equip(EquipSlot::Chest, plate_entity);
        world.entity_mut(player).insert((
            eq,
            PlayerEquipment {
                backpack_entity: None,
                backpack_serial: 0,
                layers: vec![(layer::INNER_TORSO, plate_entity)],
            },
        ));

        let combat_res = aggregate_equipment_resistances(
            [(EquipSlot::Chest, Some(&armor_stats), Some(&elem_res))],
            ElementalResistances::default(),
            ResistanceCaps::default(),
        );
        let status_metrics =
            crate::core::network_bridge::compute_entity_status_combat_metrics(&world, player);

        assert_eq!(combat_res.physical(), status_metrics.physical_resist);
        assert_eq!(combat_res.fire(), status_metrics.fire_resist);
        assert_eq!(combat_res.cold(), status_metrics.cold_resist);
        assert_eq!(combat_res.poison(), status_metrics.poison_resist);
        assert_eq!(combat_res.energy(), status_metrics.energy_resist);
        // 板甲 5；衣物（長褲/鞋子）不提供抗性
        assert_eq!(combat_res.physical(), 5);
    }

    #[test]
    fn test_r12_shop_viking_sword_opl_status_and_combat_damage_consistency() {
        use std::time::{Duration, Instant};

        use crate::core::ecs::events::{
            DamageEvent, EntityDiedEvent, MonsterAggroEvent, OffensiveActionEvent, SkillUsedEvent,
        };
        use crate::core::ecs::systems::combat::{
            AttackTarget, CombatState, Combatant, combat_attack_system,
        };
        use crate::core::ecs::systems::combat_abilities::{CombatAbilityManager, WeaponAbilityConfig};
        use crate::core::ecs::systems::inventory::{EquipSlot, Equipment};
        use crate::core::ecs::systems::npc::{FunctionalNpc, FunctionalNpcRole};
        use crate::core::ecs::systems::vendor::{
            VendorInventoryComponent, VendorListEntry, ensure_vendor_shop_containers,
        };

        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();
        world.init_resource::<bevy_ecs::message::Messages<SkillUsedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<DamageEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<EntityDiedEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<MonsterAggroEvent>>();
        world.init_resource::<bevy_ecs::message::Messages<OffensiveActionEvent>>();
        world.init_resource::<CombatAbilityManager>();
        world.init_resource::<WeaponAbilityConfig>();

        // 1. 商店生成 0x13B9 維京劍
        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9301,
            item_id: 0x13B9,
            amount: 1,
            weight: 6,
            price: 55,
        });
        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let links = ensure_vendor_shop_containers(&mut world, vendor).expect("shop init");
        let sword_ent = world
            .get::<Container>(links.shop_buy_container)
            .expect("shop container")
            .items
            .iter()
            .copied()
            .find(|&e| world.get::<Item>(e).is_some_and(|it| it.item_id == 0x13B9))
            .expect("shop 0x13B9");

        // OPL 驗證
        let sword_item = world.get::<Item>(sword_ent).unwrap().clone();
        let sword_serial = world.get::<NetworkSerial>(sword_ent).unwrap().serial;
        let (_, pkt) = crate::core::network_bridge::build_item_opl_packet_for_entity(
            &world,
            sword_ent,
            sword_serial,
            &sword_item,
        );
        match pkt {
            crate::network::codec::UoPacket::MegaClilocResponse { properties, .. } => {
                assert!(
                    properties.iter().any(|p| p.arguments == "Damage: 14-16"),
                    "R12 OPL 應含 Damage: 14-16，實際: {properties:?}"
                );
            }
            other => panic!("unexpected packet: {other:?}"),
        }

        // 2. 裝備至攻擊者（strength=0、無技能加成以隔離基礎武器區間）並驗證 0x11 狀態面板
        let defender = world
            .spawn((
                Combatant,
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                CombatState::default(),
                Transform::new(glam::Vec3::new(100.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let mut eq = Equipment::default();
        eq.equip(EquipSlot::MainHand, sword_ent);
        let mut atk_state = CombatState::default();
        atk_state.start_combat(defender);
        let attacker = world
            .spawn((
                Combatant,
                Player::default(),
                CombatStats {
                    hit_points: 100,
                    max_hit_points: 100,
                    strength: 0,
                    dexterity: 0,
                    ..CombatStats::default()
                },
                atk_state,
                AttackTarget { target: defender },
                eq,
                PlayerEquipment {
                    backpack_entity: None,
                    backpack_serial: 0,
                    layers: vec![(layer::ONE_HANDED, sword_ent)],
                },
                Transform::new(glam::Vec3::new(101.0, 100.0, 0.0), 0, 0),
            ))
            .id();

        let status_metrics =
            crate::core::network_bridge::compute_entity_status_combat_metrics(&world, attacker);
        assert_eq!(
            (status_metrics.damage_min, status_metrics.damage_max),
            (14, 16),
            "R12 0x11 面板傷害區間應為 14-16"
        );

        // 3. 實測 combat_attack_system 一刀傷害落在 14..=16
        let mut schedule = Schedule::default();
        schedule.add_systems(combat_attack_system);
        let mut hit_damage = None;
        for _ in 0..32 {
            world
                .get_mut::<CombatState>(attacker)
                .unwrap()
                .last_attack_time = Instant::now() - Duration::from_secs(10);
            schedule.run(&mut world);
            let hp = world.get::<CombatStats>(defender).unwrap().hit_points;
            if hp < 100 {
                hit_damage = Some(100 - hp);
                break;
            }
        }
        let dmg = hit_damage.expect("32 次揮擊內應至少命中一次");
        assert!(
            (14..=16).contains(&dmg),
            "R12 商店劍實測一刀傷害應落在 14..=16，實際={dmg}"
        );
    }

    #[test]
    fn eq_opl_3d_spawn_item_with_defaults_three_representative_classes() {
        use crate::core::ecs::systems::item::{ArmorStats, WeaponStats, WeaponType};
        let mut world = World::new();

        // 1. 工具（0x1028 Dove Tail Saw）→ max_durability = 50，無戰鬥屬性
        let tool_ent = spawn_item_with_defaults(
            &mut world,
            Item::new(0x1028, "Dove Tail Saw"),
            None,
        );
        let tool_item = world.get::<Item>(tool_ent).expect("tool Item");
        assert_eq!(tool_item.durability, 50);
        assert_eq!(tool_item.max_durability, 50);
        assert!(world.get::<WeaponStats>(tool_ent).is_none());
        assert!(world.get::<ArmorStats>(tool_ent).is_none());
        assert!(world
            .get::<crate::core::ecs::systems::combat::ElementalResistances>(tool_ent)
            .is_none());

        // 2. 穿戴武器（0x13B9 Viking Sword）→ WeaponStats + 耐久
        let sword_ent = spawn_item_with_defaults(
            &mut world,
            Item::new(0x13B9, "Viking Sword"),
            None,
        );
        let sword_item = world.get::<Item>(sword_ent).expect("sword Item");
        let expected_dur = crate::core::ecs::systems::vendor::resolve_item_max_durability(0x13B9);
        assert!(expected_dur > 0);
        assert_eq!(sword_item.durability, expected_dur);
        assert_eq!(sword_item.max_durability, expected_dur);
        let ws = world.get::<WeaponStats>(sword_ent).expect("sword WeaponStats");
        assert_eq!(ws.weapon_type, WeaponType::Sword);
        assert_eq!(ws.range, 1);
        assert_eq!(ws.damage_bonus, 0);

        // 3. 金幣（0x0EED）→ stats 與耐久皆為空
        let gold_ent = spawn_item_with_defaults(
            &mut world,
            Item::new(0x0EED, "Gold Coin"),
            None,
        );
        let gold_item = world.get::<Item>(gold_ent).expect("gold Item");
        assert_eq!(gold_item.durability, 0);
        assert_eq!(gold_item.max_durability, 0);
        assert!(world.get::<WeaponStats>(gold_ent).is_none());
        assert!(world.get::<ArmorStats>(gold_ent).is_none());
        assert!(world
            .get::<crate::core::ecs::systems::combat::ElementalResistances>(gold_ent)
            .is_none());
    }

    #[test]
    fn test_weapon_damage_bonus_default_and_attach_does_not_overwrite() {
        use crate::core::ecs::systems::item::WeaponStats;

        let mut world = World::new();
        let sword_ent =
            spawn_item_with_defaults(&mut world, Item::new(0x13B9, "Viking Sword"), None);
        let ws = world.get::<WeaponStats>(sword_ent).expect("sword WeaponStats");
        assert_eq!(ws.damage_bonus, 0);

        let custom_ent = world
            .spawn((
                Item::new(0x13B9, "Custom Viking Sword"),
                WeaponStats {
                    damage_bonus: 25,
                    ..WeaponStats::default()
                },
            ))
            .id();
        attach_equipment_stats_if_missing(
            &mut world,
            custom_ent,
            0x13B9,
            Some(layer::ONE_HANDED),
        );
        let preserved = world.get::<WeaponStats>(custom_ent).expect("custom WeaponStats");
        assert_eq!(preserved.damage_bonus, 25);
    }

    #[test]
    fn eq_opl_3d_infer_weapon_and_shield_regression_guard() {
        use crate::core::ecs::systems::item::{WeaponStats, WeaponType};
        let mut world = World::new();

        // Fencing 清單：不退化為 Sword
        let fencing_ids: Vec<u16> = [0x0F51, 0x0F52, 0x0F62, 0x0F63]
            .into_iter()
            .chain(0x1400..=0x1403)
            .collect();
        for item_id in fencing_ids {
            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, "Fencing"), None);
            let ws = world
                .get::<WeaponStats>(ent)
                .unwrap_or_else(|| panic!("0x{item_id:04X} 應有 WeaponStats"));
            assert_ne!(ws.weapon_type, WeaponType::Sword, "0x{item_id:04X}");
            assert_eq!(ws.weapon_type, WeaponType::Dagger, "0x{item_id:04X}");
            assert_eq!(ws.range, 1, "0x{item_id:04X}");
            assert!(world.get::<Item>(ent).unwrap().max_durability > 0);
        }

        // MaceFighting 清單：不退化為 Sword
        let mace_ids: Vec<u16> = [
            0x0F5C, 0x0F5D, 0x1406, 0x1407, 0x0DF0, 0x0DF1, 0x0E89, 0x0E8A, 0x13F8, 0x13F9,
        ]
        .into_iter()
        .chain(0x1438..=0x143D)
        .collect();
        for item_id in mace_ids {
            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, "Mace"), None);
            let ws = world
                .get::<WeaponStats>(ent)
                .unwrap_or_else(|| panic!("0x{item_id:04X} 應有 WeaponStats"));
            assert_ne!(ws.weapon_type, WeaponType::Sword, "0x{item_id:04X}");
            assert_eq!(ws.weapon_type, WeaponType::Mace, "0x{item_id:04X}");
            assert_eq!(ws.range, 1, "0x{item_id:04X}");
            assert!(world.get::<Item>(ent).unwrap().max_durability > 0);
        }

        // Archery 清單（R8 弓/弩區分與 range=6，不退化為 Sword）
        let bow_ids = [0x13B1_u16, 0x13B2, 0x26C2, 0x26C3];
        for item_id in bow_ids {
            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, "Bow"), None);
            let ws = world
                .get::<WeaponStats>(ent)
                .unwrap_or_else(|| panic!("0x{item_id:04X} 應有 WeaponStats"));
            assert_ne!(ws.weapon_type, WeaponType::Sword, "0x{item_id:04X}");
            assert_eq!(ws.weapon_type, WeaponType::Bow, "0x{item_id:04X}");
            assert_eq!(ws.range, 6, "0x{item_id:04X}");
            assert!(world.get::<Item>(ent).unwrap().max_durability > 0);
        }
        let xbow_ids = [0x0F4F_u16, 0x0F50, 0x13FC, 0x13FD];
        for item_id in xbow_ids {
            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, "Crossbow"), None);
            let ws = world
                .get::<WeaponStats>(ent)
                .unwrap_or_else(|| panic!("0x{item_id:04X} 應有 WeaponStats"));
            assert_ne!(ws.weapon_type, WeaponType::Sword, "0x{item_id:04X}");
            assert_eq!(ws.weapon_type, WeaponType::Crossbow, "0x{item_id:04X}");
            assert_eq!(ws.range, 6, "0x{item_id:04X}");
            assert!(world.get::<Item>(ent).unwrap().max_durability > 0);
        }

        // 盾牌清單（R9 排除 WeaponStats，保留 ElementalResistances 與耐久）
        let shield_ids: Vec<u16> = (0x1B72..=0x1B7B).chain(0x1BC3..=0x1BC5).collect();
        for item_id in shield_ids {
            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, "Shield"), None);
            assert!(
                world.get::<WeaponStats>(ent).is_none(),
                "0x{item_id:04X} 盾牌不應掛載 WeaponStats"
            );
            assert!(
                world
                    .get::<crate::core::ecs::systems::combat::ElementalResistances>(ent)
                    .is_some(),
                "0x{item_id:04X} 盾牌應掛載 ElementalResistances"
            );
            assert!(world.get::<Item>(ent).unwrap().max_durability > 0);
        }
    }

    #[test]
    fn eq_opl_3d_clothes_and_cosmetics_have_zero_durability_and_no_weapon_stats() {
        use crate::core::ecs::systems::item::WeaponStats;
        use crate::core::ecs::systems::vendor::resolve_item_max_durability;
        let mut world = World::new();

        for (item_id, name, hint) in [
            (ITEM_ID_SHIRT, "Shirt", Some(layer::SHIRT)),
            (ITEM_ID_LONG_PANTS, "Long Pants", Some(layer::PANTS)),
            (ITEM_ID_SKIRT, "Skirt", Some(layer::OUTER_LEGS)),
            (ITEM_ID_SHOES, "Shoes", Some(layer::SHOES)),
            (ITEM_ID_ROBE, "Robe", Some(layer::OUTER_TORSO)),
        ] {
            assert_eq!(resolve_item_max_durability(item_id), 0, "0x{item_id:04X}");
            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, name), hint);
            let item = world.get::<Item>(ent).expect("clothing Item");
            assert_eq!(item.durability, 0, "0x{item_id:04X}");
            assert_eq!(item.max_durability, 0, "0x{item_id:04X}");
            assert!(
                world.get::<WeaponStats>(ent).is_none(),
                "0x{item_id:04X} 衣物不應掛載 WeaponStats"
            );
        }

        // 髮型 / 鬍鬚：即使傳入 layer_hint 也不寫入耐久與 WeaponStats
        let hair_ent =
            spawn_item_with_defaults(&mut world, Item::new(0x203B, "Hair"), Some(layer::HAIR));
        let hair_item = world.get::<Item>(hair_ent).expect("hair Item");
        assert_eq!(hair_item.durability, 0);
        assert_eq!(hair_item.max_durability, 0);
        assert!(world.get::<WeaponStats>(hair_ent).is_none());

        let beard_ent = spawn_item_with_defaults(
            &mut world,
            Item::new(0x203E, "Facial Hair"),
            Some(layer::FACIAL_HAIR),
        );
        let beard_item = world.get::<Item>(beard_ent).expect("facial hair Item");
        assert_eq!(beard_item.durability, 0);
        assert_eq!(beard_item.max_durability, 0);
        assert!(world.get::<WeaponStats>(beard_ent).is_none());

        // 護甲腿甲（同樣屬於 layer::PANTS）仍保留既有耐久
        assert!(resolve_item_max_durability(0x1411) > 0);
        assert!(resolve_item_max_durability(0x13BE) > 0);
    }

    #[test]
    fn eq_opl_4c_pants_and_clothing_variants_skip_durability_and_armor_stats() {
        use crate::core::ecs::systems::item::{ArmorStats, WeaponStats};
        use crate::core::ecs::systems::vendor::resolve_item_max_durability;

        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();

        // 0x152E（Short Pants）與同群衣物變體
        for (item_id, name, hint) in [
            (0x152E, "Short Pants", Some(layer::PANTS)),
            (0x1537, "Kilt", Some(layer::OUTER_LEGS)),
            (0x1EFD, "Fancy Shirt", Some(layer::SHIRT)),
            (0x170B, "Boots", Some(layer::SHOES)),
            (0x1F01, "Plain Dress", Some(layer::OUTER_TORSO)),
        ] {
            assert_eq!(resolve_item_max_durability(item_id), 0, "0x{item_id:04X}");

            let mut item = Item::new(item_id, name);
            apply_item_defaults(&mut item);
            assert_eq!(item.durability, 0, "0x{item_id:04X}");
            assert_eq!(item.max_durability, 0, "0x{item_id:04X}");

            let ent = spawn_item_with_defaults(&mut world, Item::new(item_id, name), hint);
            let spawned_item = world.get::<Item>(ent).expect("clothing Item");
            assert_eq!(spawned_item.durability, 0, "0x{item_id:04X}");
            assert_eq!(spawned_item.max_durability, 0, "0x{item_id:04X}");
            assert!(
                world.get::<ArmorStats>(ent).is_none(),
                "0x{item_id:04X} 衣物不應掛載 ArmorStats"
            );
            assert!(
                world.get::<WeaponStats>(ent).is_none(),
                "0x{item_id:04X} 衣物不應掛載 WeaponStats"
            );

            let serial = world
                .resource::<EntityMappingManager>()
                .get_serial(ent)
                .unwrap_or(0x4000_0100 + u32::from(item_id));
            let (_, pkt) = crate::core::network_bridge::build_item_opl_packet_for_entity(
                &world,
                ent,
                serial,
                spawned_item,
            );
            match pkt {
                crate::network::codec::UoPacket::MegaClilocResponse { properties, .. } => {
                    assert!(
                        !properties
                            .iter()
                            .any(|p| p.arguments.starts_with("Durability:")),
                        "0x{item_id:04X} 衣物 OPL 不應輸出 Durability 行，實際: {properties:?}"
                    );
                }
                other => panic!("unexpected packet: {other:?}"),
            }
        }

        // 武器與護甲（含 layer::PANTS 腿甲）不受影響
        let sword_ent =
            spawn_item_with_defaults(&mut world, Item::new(0x13B9, "Viking Sword"), None);
        assert!(world.get::<WeaponStats>(sword_ent).is_some());
        assert!(world.get::<Item>(sword_ent).unwrap().max_durability > 0);

        for armor_id in [0x1411, 0x13BE, 0x1452] {
            assert!(
                resolve_item_max_durability(armor_id) > 0,
                "0x{armor_id:04X} 護甲應保留耐久"
            );
            let armor_ent =
                spawn_item_with_defaults(&mut world, Item::new(armor_id, "Leg Armor"), None);
            assert!(
                world.get::<ArmorStats>(armor_ent).is_some(),
                "0x{armor_id:04X} 護甲應保留 ArmorStats"
            );
            assert!(
                world.get::<Item>(armor_ent).unwrap().max_durability > 0,
                "0x{armor_id:04X} 護甲應保留 max_durability > 0"
            );
        }
    }

    #[test]
    fn test_double_click_dead_health_bar_opens_corpse_and_respects_range() {
        let mut world = World::new();
        let (_net_tx, bridge) = crate::core::network_bridge::create_network_bridge(64, 64);
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());

        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let sid = SessionId(1);
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().expect("valid socket addr");
        let player_serial = 0x0000_0101;
        let player = world
            .spawn((
                Player::new("acc_looter", "Looter", player_serial),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        {
            let mut bridge = world.resource_mut::<EcsNetworkBridge>();
            bridge.register_session(sid, addr, tx);
            bridge.bind_player_entity(
                sid,
                player,
                "acc_looter".to_string(),
                "Looter".to_string(),
                player_serial,
                1,
            );
        }
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player, player_serial);

        // 1. 死亡玩家：雙擊其血條應開啟屍體容器而非 OpenPaperdoll
        let dead_player_serial = 0x0000_0102;
        let dead_player = world
            .spawn((
                Player::new("acc_fallen", "FallenHero", dead_player_serial),
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 100,
                    ..CombatStats::default()
                },
                crate::core::ecs::systems::healer::GhostState,
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(dead_player, dead_player_serial);

        let player_corpse_serial = 0x4000_0201;
        let player_corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    ..Item::default()
                },
                Container::default(),
                Corpse {
                    owner: dead_player,
                    owner_serial: Some(dead_player_serial),
                    monster_type: "FallenHero".to_string(),
                    created_at: Instant::now(),
                    decay_seconds: 300.0,
                    looted: false,
                    carved: false,
                },
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                ItemLocation::Ground,
                NetworkSerial::new(player_corpse_serial),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player_corpse, player_corpse_serial);

        handle_use_item(
            &mut world,
            sid,
            player_serial,
            dead_player_serial | 0x8000_0000,
        );
        let mut pkts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(p) = ev {
                pkts.push(p);
            }
        }
        assert!(
            pkts.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == player_corpse_serial && *gump_id == CORPSE_GUMP_ID
            )),
            "雙擊已死亡玩家血條應開啟屍體容器 (0x24 gump=0x09)"
        );
        assert!(
            !pkts.iter().any(|p| matches!(p, UoPacket::OpenPaperdoll { .. })),
            "雙擊已死亡玩家血條不應再開啟紙娃娃"
        );

        // 2. 已死亡且實體已被移除的怪物：透過 owner_serial 找到屍體並遵循距離檢查
        let dead_monster_serial = 0x0000_0301;
        let monster_corpse_serial = 0x4000_0302;
        let monster_corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    ..Item::default()
                },
                Container::default(),
                Corpse {
                    owner: Entity::PLACEHOLDER,
                    owner_serial: Some(dead_monster_serial),
                    monster_type: "Orc".to_string(),
                    created_at: Instant::now(),
                    decay_seconds: 300.0,
                    looted: false,
                    carved: false,
                },
                Transform::new(Vec3::new(110.0, 100.0, 0.0), 0, 0),
                ItemLocation::Ground,
                NetworkSerial::new(monster_corpse_serial),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(monster_corpse, monster_corpse_serial);

        // 距離過遠（10 格）：應回傳 LiftReject::OUT_OF_RANGE
        handle_use_item(
            &mut world,
            sid,
            player_serial,
            dead_monster_serial | 0x8000_0000,
        );
        let mut far_pkts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(p) = ev {
                far_pkts.push(p);
            }
        }
        assert!(
            far_pkts.iter().any(|p| matches!(
                p,
                UoPacket::LiftReject { reason } if *reason == reject::OUT_OF_RANGE
            )),
            "超出距離雙擊死亡怪物血條應回傳 OUT_OF_RANGE"
        );

        // 移近至 1 格內：應開啟屍體容器
        world
            .entity_mut(monster_corpse)
            .insert(Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0));
        handle_use_item(
            &mut world,
            sid,
            player_serial,
            dead_monster_serial | 0x8000_0000,
        );
        let mut near_pkts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(p) = ev {
                near_pkts.push(p);
            }
        }
        assert!(
            near_pkts.iter().any(|p| matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == monster_corpse_serial && *gump_id == CORPSE_GUMP_ID
            )),
            "近距離雙擊已死亡怪物血條應開啟其屍體容器"
        );
    }

    fn setup_06_diag_world() -> (
        World,
        tokio::sync::mpsc::Receiver<EcsToNetEvent>,
        SessionId,
        Entity,
        u32,
    ) {
        let mut world = World::new();
        world.init_resource::<Messages<EntityDiedEvent>>();
        let (_net_tx, bridge) = crate::core::network_bridge::create_network_bridge(64, 64);
        world.insert_resource(bridge);
        world.insert_resource(EntityMappingManager::new());

        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let sid = SessionId(1);
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().expect("valid socket addr");
        let player_serial = 0x0000_0701;
        let player = world
            .spawn((
                Player::new("acc_diag", "DiagLooter", player_serial),
                Transform::new(Vec3::new(100.0, 100.0, 0.0), 0, 0),
                SessionLink {
                    session_id: sid,
                    player_serial,
                    persistent_entity_id: 1,
                },
            ))
            .id();
        {
            let mut bridge = world.resource_mut::<EcsNetworkBridge>();
            bridge.register_session(sid, addr, tx);
            bridge.bind_player_entity(
                sid,
                player,
                "acc_diag".to_string(),
                "DiagLooter".to_string(),
                player_serial,
                1,
            );
        }
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(player, player_serial);
        (world, rx, sid, player, player_serial)
    }

    fn drain_send_packets(rx: &mut tokio::sync::mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
        let mut pkts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let EcsToNetEvent::SendPacket(p) = ev {
                pkts.push(p);
            }
        }
        pkts
    }

    #[test]
    fn test_06_ingress_live_corpse_item_serial() {
        let (mut world, mut rx, sid, _player, player_serial) = setup_06_diag_world();

        let corpse_serial = 0x4000_0710;
        let corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    ..Item::default()
                },
                Container::default(),
                Corpse {
                    owner: Entity::PLACEHOLDER,
                    owner_serial: Some(0x0000_0799),
                    monster_type: "Orc".to_string(),
                    created_at: Instant::now(),
                    decay_seconds: 300.0,
                    looted: false,
                    carved: false,
                },
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                ItemLocation::Ground,
                NetworkSerial::new(corpse_serial),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(corpse, corpse_serial);

        // (a-1) 距離內雙擊存活 corpse 物品 serial → 應命中 corpse-container 並下發 0x24
        handle_use_item(&mut world, sid, player_serial, corpse_serial);
        let near_pkts = drain_send_packets(&mut rx);
        let near_opened = near_pkts.iter().any(|p| {
            matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == corpse_serial && *gump_id == CORPSE_GUMP_ID
            )
        });
        println!(
            "[test_06_ingress_live_corpse_item_serial] near: branch=corpse-container opened={near_opened}"
        );
        assert!(near_opened, "近距離雙擊存活屍體物品應開啟 0x24 CORPSE_GUMP_ID");

        // (a-2) 距離外（> ITEM_REACH）雙擊同一 corpse serial → 被 can_reach_item 擋下並發 LiftReject::OUT_OF_RANGE
        world
            .entity_mut(corpse)
            .insert(Transform::new(Vec3::new(110.0, 100.0, 0.0), 0, 0));
        handle_use_item(&mut world, sid, player_serial, corpse_serial);
        let far_pkts = drain_send_packets(&mut rx);
        let far_opened = far_pkts
            .iter()
            .any(|p| matches!(p, UoPacket::ContainerOpen { .. }));
        let far_rejected = far_pkts.iter().any(|p| {
            matches!(
                p,
                UoPacket::LiftReject { reason } if *reason == reject::OUT_OF_RANGE
            )
        });
        println!(
            "[test_06_ingress_live_corpse_item_serial] far: branch=drop(item-out-of-range) opened={far_opened} rejected={far_rejected}"
        );
        assert!(!far_opened && far_rejected);
    }

    #[test]
    fn test_06_ingress_despawned_dead_mobile_serial() {
        let (mut world, mut rx, sid, player, player_serial) = setup_06_diag_world();

        let monster_serial = 0x0000_0720;
        let monster = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 2),
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 50,
                    ..CombatStats::default()
                },
                UoAppearance {
                    body_type: 0x0011,
                    hue: 0,
                    status_flags: 0,
                    notoriety: 0x03,
                },
                Mobile::default(),
                Tag::new("Orc"),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(monster, monster_serial);

        world
            .resource_mut::<Messages<EntityDiedEvent>>()
            .write(EntityDiedEvent {
                entity: monster,
                killer: Some(player),
                timestamp: Instant::now(),
            });

        let mut schedule = Schedule::default();
        schedule.add_systems((corpse_death_system, apply_corpse_loot_system).chain());
        schedule.run(&mut world);

        let death_pkts = drain_send_packets(&mut rx);
        let death_sent_open_container = death_pkts
            .iter()
            .any(|p| matches!(p, UoPacket::ContainerOpen { .. }));
        let corpse_serial = death_pkts
            .iter()
            .find_map(|p| match p {
                UoPacket::WorldItem {
                    serial, item_id, ..
                } if *item_id == ITEM_ID_CORPSE => Some(*serial),
                _ => None,
            })
            .expect("死亡應生成 0x2006 屍體 WorldItem");

        // 確認死亡後 mobile 已被 unregister & despawn
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(monster_serial)
                .is_none(),
            "corpse_death_system 後 monster_serial 應已從 EntityMappingManager 移除"
        );
        assert!(
            !death_sent_open_container,
            "死亡當下不應自動發送 0x24 ContainerOpen"
        );

        // (b) 雙擊已 despawn/unregister 的死亡 mobile serial（帶 0x8000_0000）
        handle_use_item(&mut world, sid, player_serial, monster_serial | 0x8000_0000);
        let bar_pkts = drain_send_packets(&mut rx);
        let opened = bar_pkts.iter().any(|p| {
            matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == corpse_serial && *gump_id == CORPSE_GUMP_ID
            )
        });
        println!(
            "[test_06_ingress_despawned_dead_mobile_serial] branch=corpse-container(unmapped-fallback) opened={opened} death_sent_0x24={death_sent_open_container}"
        );
        assert!(
            opened,
            "即使 mobile 已 despawn/unregister，伺服器端 find_corpse_for_owner 仍應兜底開櫃"
        );
    }

    #[test]
    fn test_06_ingress_brand_new_death_before_despawn() {
        let (mut world, mut rx, sid, _player, player_serial) = setup_06_diag_world();

        // (c) 死亡瞬間（hp == 0、mapping 仍在、尚未 despawn），且屍體已存在
        let monster_serial = 0x0000_0730;
        let monster = world
            .spawn((
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 2),
                CombatStats {
                    hit_points: 0,
                    max_hit_points: 50,
                    ..CombatStats::default()
                },
                UoAppearance {
                    body_type: 0x0011,
                    hue: 0,
                    status_flags: 0,
                    notoriety: 0x03,
                },
                Mobile::default(),
                Tag::new("Orc"),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(monster, monster_serial);

        let corpse_serial = 0x4000_0731;
        let corpse = world
            .spawn((
                Item {
                    item_id: ITEM_ID_CORPSE,
                    ..Item::default()
                },
                Container::default(),
                Corpse {
                    owner: monster,
                    owner_serial: Some(monster_serial),
                    monster_type: "Orc".to_string(),
                    created_at: Instant::now(),
                    decay_seconds: 300.0,
                    looted: false,
                    carved: false,
                },
                Transform::new(Vec3::new(101.0, 100.0, 0.0), 0, 0),
                ItemLocation::Ground,
                NetworkSerial::new(corpse_serial),
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity_with_serial(corpse, corpse_serial);

        handle_use_item(&mut world, sid, player_serial, monster_serial | 0x8000_0000);
        let pkts = drain_send_packets(&mut rx);
        let opened = pkts.iter().any(|p| {
            matches!(
                p,
                UoPacket::ContainerOpen { serial, gump_id }
                    if *serial == corpse_serial && *gump_id == CORPSE_GUMP_ID
            )
        });
        println!(
            "[test_06_ingress_brand_new_death_before_despawn] branch=corpse-container(dead-mobile-before-despawn) opened={opened}"
        );
        assert!(opened, "死亡瞬間 despawn 前雙擊 mobile serial 應開啟屍體容器");
    }

    #[test]
    fn test_se_weapon_equip_layers() {
        let cases = [
            (0x27A3, layer::ONE_HANDED), // tessen
            (0x27A4, layer::ONE_HANDED), // wakizashi
            (0x27A8, layer::ONE_HANDED), // bokuto
            (0x27AB, layer::ONE_HANDED), // tekagi
            (0x27AD, layer::ONE_HANDED), // kama
            (0x27AF, layer::ONE_HANDED), // sai
            (0x27A2, layer::TWO_HANDED), // no_dachi
            (0x27A5, layer::TWO_HANDED), // yumi
            (0x27A7, layer::TWO_HANDED), // lajatang
            (0x27A9, layer::TWO_HANDED), // daisho
        ];
        for (item_id, expected_layer) in cases {
            assert_eq!(
                infer_equip_layer(item_id),
                Some(expected_layer),
                "SE 兵器 0x{item_id:04X} 裝備層不符"
            );
        }
    }

    #[test]
    fn test_packets_log_0x457e_vs_0x1515() {
        let wing = Item::new(0x457E, "Gargish Leather Wing Armor");
        let cloak = Item::new(0x1515, "Cloak");
        let sid = SessionId(1);

        let world_wing = format_item_packet_log(
            "test",
            sid,
            &world_item_packet(0x4000_0001, &wing, 1483, 1629, 15),
        );
        assert_eq!(world_wing.len(), 1);
        assert!(world_wing[0].contains("stage=\"test\""));
        assert!(world_wing[0].contains("session=Session(1)"));
        assert!(world_wing[0].contains("packet=\"0x1A\""));
        assert!(world_wing[0].contains("serial=0x40000001"));
        assert!(world_wing[0].contains("item_id=0x457E"));
        assert!(world_wing[0].contains("graphic=0x457E"));
        assert!(world_wing[0].contains("container=0x00000000"));

        let world_cloak = format_item_packet_log(
            "test",
            sid,
            &world_item_packet(0x4000_0002, &cloak, 1496, 1630, 15),
        );
        assert_eq!(world_cloak.len(), 1);
        assert!(world_cloak[0].contains("packet=\"0x1A\""));
        assert!(world_cloak[0].contains("item_id=0x1515"));
        assert!(world_cloak[0].contains("graphic=0x1515"));

        let container_lines = format_item_packet_log(
            "test",
            sid,
            &UoPacket::ContainerContent {
                items: vec![
                    container_info(0x4000_0001, &wing, (44, 65), 0x4000_0100),
                    container_info(0x4000_0002, &cloak, (64, 65), 0x4000_0100),
                ],
            },
        );
        assert_eq!(container_lines.len(), 2);
        assert!(container_lines[0].contains("packet=\"0x3C\""));
        assert!(container_lines[0].contains("item_id=0x457E"));
        assert!(container_lines[0].contains("graphic=0x457E"));
        assert!(container_lines[0].contains("container=0x40000100"));
        assert!(container_lines[1].contains("packet=\"0x3C\""));
        assert!(container_lines[1].contains("item_id=0x1515"));
        assert!(container_lines[1].contains("graphic=0x1515"));
        assert!(container_lines[1].contains("container=0x40000100"));

        let add_lines = format_item_packet_log(
            "test",
            sid,
            &UoPacket::AddToContainer(container_info(
                0x4000_0001,
                &wing,
                (44, 65),
                0x4000_0100,
            )),
        );
        assert_eq!(add_lines.len(), 1);
        assert!(add_lines[0].contains("packet=\"0x25\""));
        assert!(add_lines[0].contains("item_id=0x457E"));
        assert!(add_lines[0].contains("container=0x40000100"));

        let equip_lines = format_item_packet_log(
            "test",
            sid,
            &UoPacket::EquipUpdate {
                item_serial: 0x4000_0001,
                item_id: 0x457E,
                layer: layer::CLOAK,
                parent_serial: 0x0000_0001,
                hue: 0,
            },
        );
        assert_eq!(equip_lines.len(), 1);
        assert!(equip_lines[0].contains("packet=\"0x2E\""));
        assert!(equip_lines[0].contains("item_id=0x457E"));
        assert!(equip_lines[0].contains("graphic=0x457E"));
        assert!(equip_lines[0].contains("container=0x00000001"));
    }

    #[test]
    fn test_build_world_item_0xf3_layout_0x457e() {
        let pkt = build_world_item_0xf3(0x4000_0001, 0x457E, 1, 1483, 1629, 15, 0, 0);
        assert_eq!(pkt.len(), 26);
        assert_eq!(pkt[0], 0xF3);
        assert_eq!(pkt[1], 0x00);
        assert_eq!(pkt[2], 0x01);
        assert_eq!(pkt[3], 0x01);
        assert_eq!(&pkt[4..8], &[0x40, 0x00, 0x00, 0x01]);
        assert_eq!(&pkt[8..10], &[0x45, 0x7E]);
        assert_eq!(pkt[10], 0x00);
        assert_eq!(&pkt[11..13], &[0x00, 0x01]);
        assert_eq!(&pkt[13..15], &[0x00, 0x01]);
        assert_eq!(&pkt[15..17], &[0x05, 0xCB]);
        assert_eq!(&pkt[17..19], &[0x06, 0x5D]);
        assert_eq!(pkt[19], 0x0F);
        assert_eq!(pkt[20], 0x00);
        assert_eq!(&pkt[21..23], &[0x00, 0x00]);
        assert_eq!(pkt[23], 0x00);
        assert_eq!(&pkt[24..26], &[0x00, 0x00]);
    }
}
