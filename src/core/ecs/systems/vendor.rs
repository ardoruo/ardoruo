//! 商人買賣協議（W-23）：商人物品庫存、定價、金幣／銀行扣款與庫存補貨引擎。
//!
//! 本模組純粹為 ECS 邏輯，不涉及網路封包編碼；網路層透過
//! [`crate::core::network_bridge`] 呼叫此處的結算函式，並自行下發 `0x74`/`0x9E`
//! 視窗與狀態回饋。所有金幣操作皆採飽和運算，避免溢位與下溢，異常情境
//! 以 [`VendorError`] 回傳而不 Panic。

use std::collections::{HashMap, HashSet};
use std::fmt;

use bevy_ecs::component::Component;
use bevy_ecs::entity::Entity;
use bevy_ecs::query::With;
use bevy_ecs::world::{EntityWorldMut, World};

use crate::core::ecs::components::{
    Item, Mobile, Player, SummonComponent, Tag, Tamable, VendorBuyItem, VendorShopContainer,
    VendorShopContainers, VendorShopSyncState,
};
use crate::core::ecs::systems::carpentry::is_carpentry_tool_item_id;
use crate::core::ecs::systems::combat::CombatStats;
use crate::core::ecs::systems::guards::GuardEntity;
use crate::core::ecs::systems::healer::HealerComponent;
use crate::core::ecs::systems::inventory::{Container, Inventory};
use crate::core::ecs::systems::npc::{
    FunctionalNpc, FunctionalNpcRole, QuestGiverComponent,
};
use crate::core::ecs::systems::skill::skill_learning::SkillTrainer;
use crate::core::ecs::systems::stable::StablemasterComponent;
use crate::core::ecs::systems::tinkering::is_tinker_tools_item_id;
use crate::core::entity_mapping::{EntityMappingManager, NetworkSerial};
use crate::core::item_network::{
    BankBox, Banker, ContainerPosition, ITEM_ID_BANK_BOX, ITEM_ID_BANK_CHECK, ITEM_ID_GOLD,
    ITEM_ID_VENDOR_SHOP_CONTAINER, ItemLocation, PlayerEquipment, allocate_item_serial,
    bank_box_gold, layer, tiledata_item_display_name,
};
use crate::core::network_bridge::UoAppearance;

/// 商人物品清單條目（共用於 `0x74 OpenBuyWindow` 與 `0x9E VendorSellList` 的線路表單）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorListEntry {
    /// 該物品在商人處的識別序號（僅供客戶端對照，結算時以 `item_id` 為準）
    pub item_serial: u32,
    pub item_id: u16,
    pub amount: u16,
    /// 該物品重量（用於檢查買入後玩家負重）
    pub weight: u16,
    /// 單價（金幣）
    pub price: u32,
}

/// 預設商人業別，用於載入內建商店配置
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VendorPreset {
    Provisioner,
    Blacksmith,
    Mage,
    Healer,
    RealEstateBroker,
    Shipwright,
    Tailor,
    Cobbler,
    Fisherman,
    Cook,
    Barkeeper,
    Waiter,
    Alchemist,
    Carpenter,
    Jeweler,
    Innkeeper,
    Baker,
    Butcher,
    Herbalist,
    Scribe,
    Cartographer,
    Stablemaster,
    Banker,
    Trainer,
}

impl VendorPreset {
    /// 回傳業別預設的標準識別字串
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provisioner => "Provisioner",
            Self::Blacksmith => "Blacksmith",
            Self::Mage => "Mage",
            Self::Healer => "Healer",
            Self::RealEstateBroker => "RealEstateBroker",
            Self::Shipwright => "Shipwright",
            Self::Tailor => "Tailor",
            Self::Cobbler => "Cobbler",
            Self::Fisherman => "Fisherman",
            Self::Cook => "Cook",
            Self::Barkeeper => "Barkeeper",
            Self::Waiter => "Waiter",
            Self::Alchemist => "Alchemist",
            Self::Carpenter => "Carpenter",
            Self::Jeweler => "Jeweler",
            Self::Innkeeper => "Innkeeper",
            Self::Baker => "Baker",
            Self::Butcher => "Butcher",
            Self::Herbalist => "Herbalist",
            Self::Scribe => "Scribe",
            Self::Cartographer => "Cartographer",
            Self::Stablemaster => "Stablemaster",
            Self::Banker => "Banker",
            Self::Trainer => "Trainer",
        }
    }

    /// 自業別識別字串解析預設：先比對標準識別字串（[`Self::as_str`] 的輸出，休眠快照即存此格式），
    /// 再退而接受任意名稱別名（含中文），避免舊快照或外部 hint 用別名寫入時解析失敗。
    /// 兩階段皆不區分 ASCII 大小寫。
    pub fn from_str_name(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        let canonical = [
            Self::Provisioner,
            Self::Blacksmith,
            Self::Mage,
            Self::Healer,
            Self::RealEstateBroker,
            Self::Shipwright,
            Self::Tailor,
            Self::Cobbler,
            Self::Fisherman,
            Self::Cook,
            Self::Barkeeper,
            Self::Waiter,
            Self::Alchemist,
            Self::Carpenter,
            Self::Jeweler,
            Self::Innkeeper,
            Self::Baker,
            Self::Butcher,
            Self::Herbalist,
            Self::Scribe,
            Self::Cartographer,
            Self::Stablemaster,
            Self::Banker,
            Self::Trainer,
        ]
        .into_iter()
        .find(|preset| trimmed.eq_ignore_ascii_case(preset.as_str()));
        canonical.or_else(|| preset_from_alias(trimmed))
    }
}

/// 記錄實體生成時推斷的商人業別提示，供休眠快照還原使用
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct VendorPresetHint(pub String);

/// 單一可購買品項配置
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorForSaleConfig {
    pub item_id: u16,
    pub weight: u16,
    pub base_price: u32,
    pub initial_stock: u16,
    pub max_stock: u16,
    /// `[待確認規格]` 價格浮動／溢價百分比規則尚未定案，預設配置採固定 `0`
    pub markup_percent: u32,
}

/// 單一可收購品項配置
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorBuyBackConfig {
    pub item_id: u16,
    pub unit_price: u32,
}

/// Vendor 商店預設配置資料結構
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorShopConfig {
    pub preset_name: String,
    /// `[待確認規格]` 補貨週期規則（固定時間／動態縮短）尚未定案，預設採靜態秒數
    pub restock_interval_secs: u64,
    pub for_sale: Vec<VendorForSaleConfig>,
    pub buy_back: Vec<VendorBuyBackConfig>,
}

/// Vendor 配置載入與建構驗證錯誤
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VendorConfigError {
    EmptyCatalog,
    ZeroPrice {
        item_id: u16,
    },
    InvalidStockBounds {
        item_id: u16,
        initial: u16,
        max: u16,
    },
    DuplicateForSaleItem {
        item_id: u16,
    },
    DuplicateBuyBackItem {
        item_id: u16,
    },
}

impl fmt::Display for VendorConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCatalog => write!(f, "vendor catalog cannot be empty"),
            Self::ZeroPrice { item_id } => {
                write!(f, "item 0x{item_id:04X} must have a non-zero price")
            }
            Self::InvalidStockBounds {
                item_id,
                initial,
                max,
            } => write!(
                f,
                "item 0x{item_id:04X} has invalid stock bounds: initial={initial}, max={max}"
            ),
            Self::DuplicateForSaleItem { item_id } => {
                write!(f, "duplicate for-sale item_id 0x{item_id:04X}")
            }
            Self::DuplicateBuyBackItem { item_id } => {
                write!(f, "duplicate buy-back item_id 0x{item_id:04X}")
            }
        }
    }
}

impl std::error::Error for VendorConfigError {}

/// `[待確認規格]` 預設補貨週期（秒），待後續確認實際遊戲平衡週期
const DEFAULT_RESTOCK_INTERVAL_SECS: u64 = 3600;
const PRESET_SERIAL_BASE: u32 = 0x4001_0000;

/// 取得各業別預設商店配置
pub fn default_vendor_config(preset: VendorPreset) -> VendorShopConfig {
    match preset {
        VendorPreset::Provisioner => VendorShopConfig {
            preset_name: "Provisioner".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0E75, // Backpack
                    weight: 3,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F64, // Torch
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x097B, // Cooked Fish Steak
                    weight: 1,
                    base_price: 3,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0E75,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F64,
                    unit_price: 4,
                },
            ],
        },
        VendorPreset::Blacksmith => VendorShopConfig {
            preset_name: "Blacksmith".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0F51, // Dagger
                    weight: 1,
                    base_price: 21,
                    initial_stock: 15,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x13B9, // Viking Sword
                    weight: 6,
                    base_price: 55,
                    initial_stock: 10,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1B74, // Metal Kite Shield
                    weight: 7,
                    base_price: 123,
                    initial_stock: 8,
                    max_stock: 10,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0F51,
                    unit_price: 10,
                },
                VendorBuyBackConfig {
                    item_id: 0x1BF2, // Iron Ingot
                    unit_price: 4,
                },
            ],
        },
        VendorPreset::Mage => VendorShopConfig {
            preset_name: "Mage".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0F7A, // Black Pearl
                    weight: 1,
                    base_price: 5,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F7B, // Blood Moss
                    weight: 1,
                    base_price: 5,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F0E, // Empty Bottle
                    weight: 1,
                    base_price: 5,
                    initial_stock: 30,
                    max_stock: 30,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![VendorBuyBackConfig {
                item_id: 0x0F7A,
                unit_price: 2,
            }],
        },
        VendorPreset::Healer => VendorShopConfig {
            preset_name: "Healer".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0E21, // Clean Bandage
                    weight: 1,
                    base_price: 5,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F0C, // Lesser Heal Potion
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![VendorBuyBackConfig {
                item_id: 0x0F0E,
                unit_price: 2,
            }],
        },
        // 房地產仲介：販售房屋地契（0x14F0 / 43800 gp）、物業合約（0x14EF / 600 gp）與筆墨（0x0FBF / 8 gp），
        // 並按半價收購房屋地契與合約。
        VendorPreset::RealEstateBroker => VendorShopConfig {
            preset_name: "RealEstateBroker".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x14F0, // House Deed (Small Stone & Plaster House) - 43800 gp
                    weight: 1,
                    base_price: 43_800,
                    initial_stock: 5,
                    max_stock: 5,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x14EF, // Deed (Property / Vendor Contract) - 600 gp
                    weight: 1,
                    base_price: 600,
                    initial_stock: 10,
                    max_stock: 10,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FBF, // Pen and Ink - 8 gp
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x14F0, // House Deed - 21900 gp
                    unit_price: 21_900,
                },
                VendorBuyBackConfig {
                    item_id: 0x14EF, // Deed (Property / Vendor Contract) - 300 gp
                    unit_price: 300,
                },
            ],
        },
        // 造船師：販售船隻地契（0x14F2 / 10177 gp）、望遠鏡（0x14F5 / 10 gp）、六分儀（0x1057 / 13 gp）與繩索（0x14F8 / 12 gp），
        // 並收購船隻地契與航海儀器。
        VendorPreset::Shipwright => VendorShopConfig {
            preset_name: "Shipwright".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x14F2, // Ship Deed (Small Ship) - 10177 gp
                    weight: 1,
                    base_price: 10_177,
                    initial_stock: 5,
                    max_stock: 5,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x14F5, // Spyglass - 10 gp
                    weight: 1,
                    base_price: 10,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1057, // Sextant - 13 gp
                    weight: 2,
                    base_price: 13,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x14F8, // Coil of Rope - 12 gp
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x14F2, // Ship Deed - 5088 gp
                    unit_price: 5_088,
                },
                VendorBuyBackConfig {
                    item_id: 0x14F5, // Spyglass - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x1057, // Sextant - 6 gp
                    unit_price: 6,
                },
            ],
        },
        // 裁縫師：販售縫紉工具（0x0F9D / 3 gp）、剪刀（0x0F9E / 11 gp）、布匹（0x1766 / 2 gp）、長袍（0x1F03 / 68 gp）與披風（0x1515 / 43 gp），
        // 並收購布匹與成衣。
        VendorPreset::Tailor => VendorShopConfig {
            preset_name: "Tailor".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0F9D, // Sewing Kit - 3 gp
                    weight: 2,
                    base_price: 3,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F9E, // Scissors - 11 gp
                    weight: 1,
                    base_price: 11,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1766, // Cut Cloth - 2 gp
                    weight: 1,
                    base_price: 2,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F03, // Robe - 68 gp
                    weight: 3,
                    base_price: 68,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1515, // Cloak - 43 gp
                    weight: 5,
                    base_price: 43,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x1766, // Cut Cloth - 1 gp
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F03, // Robe - 34 gp
                    unit_price: 34,
                },
                VendorBuyBackConfig {
                    item_id: 0x1515, // Cloak - 21 gp
                    unit_price: 21,
                },
            ],
        },
        // 鞋匠：鞋履圖形 ID 依據 `item_network.rs` `layer::SHOES` 映射（0x170D 涼鞋、0x170F 鞋子、0x170B 長靴、0x1711 及膝靴），
        // 另收購 `skinning_shearing::ITEM_ID_LEATHER`（0x1081）；收購價為售價約 50%（無條件捨去）。
        VendorPreset::Cobbler => VendorShopConfig {
            preset_name: "Cobbler".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x170D, // Sandals - 5 gp
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x170F, // Shoes - 8 gp
                    weight: 2,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x170B, // Boots - 10 gp
                    weight: 3,
                    base_price: 10,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1711, // Thigh Boots - 15 gp
                    weight: 4,
                    base_price: 15,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x170D, // Sandals - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x170F, // Shoes - 4 gp
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x170B, // Boots - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x1711, // Thigh Boots - 7 gp
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x1081, // Leather (skinning_shearing::ITEM_ID_LEATHER) - 3 gp
                    unit_price: 3,
                },
            ],
        },
        // 漁夫：釣竿依據 `skill::fishing::FISHING_POLE_ITEM_IDS`（0x0DBF），魚類依據釣魚系統漁獲 ID（0x09CC..=0x09CF）；
        // 收購價為售價約 50%（無條件捨去）。
        VendorPreset::Fisherman => VendorShopConfig {
            preset_name: "Fisherman".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0DBF, // Fishing Pole - 15 gp
                    weight: 8,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09CC, // Fish (type 1) - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09CD, // Fish (type 2) - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09CE, // Fish (type 3) - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09CF, // Fish (type 4) - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0DBF, // Fishing Pole - 7 gp
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x09CC, // Fish (type 1) - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09CD, // Fish (type 2) - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09CE, // Fish (type 3) - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09CF, // Fish (type 4) - 3 gp
                    unit_price: 3,
                },
            ],
        },
        // 廚師：麵包（0x103B，見 `lore_tests.rs`）、烤魚排（0x097B，見 Provisioner / `cooking.toml`）、
        // 生肉（0x09F1，見 `skinning_shearing::ITEM_ID_RAW_MEAT`）、烤鳥肉（0x09B7，標準 UO 食譜對應 `cooking.toml`）與蘋果（0x09D0）；
        // 收購價為售價約 50%（無條件捨去）。
        VendorPreset::Cook => VendorShopConfig {
            preset_name: "Cook".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x103B, // Bread Loaf - 5 gp
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x097B, // Cooked Fish Steak - 3 gp
                    weight: 1,
                    base_price: 3,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09F1, // Raw Meat - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09B7, // Cooked Bird - 7 gp
                    weight: 1,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09D0, // Apple - 3 gp
                    weight: 1,
                    base_price: 3,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x103B, // Bread Loaf - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x097B, // Cooked Fish Steak - 1 gp
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x09F1, // Raw Meat - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09B7, // Cooked Bird - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09D0, // Apple - 1 gp
                    unit_price: 1,
                },
            ],
        },
        // 酒保：酒館飲品與下酒輕食（擴充酒館酒水與輕食貯藏）。
        // 原有：麥酒瓶（0x099F）、葡萄酒（0x09C7）、培根（0x0977，Cliloc: slab of bacon）、
        // 玻璃水壺（0x0FF6，Cliloc: glass pitcher）、起司（0x097D，Cliloc: wedge of cheese）、麵包（0x103B，Cliloc: bread loaf）；
        // 新增（皆經 Cliloc.enu 驗證）：烈酒瓶（0x099B，bottle of liquor）、蘋果酒壺（0x09C8，jug of cider）、
        // 單杯麥酒（0x09EE，mug of ale）、水壺（0x1F9D，pitcher of water）、麥酒壺（0x1F95，pitcher of ale）、
        // 葡萄酒壺（0x1F9B，pitcher of wine）、整輪起司（0x097E，wheel of cheese）、蘋果（0x09D0，apple）；
        // 收購價為售價約 50%（無條件捨去）。
        VendorPreset::Barkeeper => VendorShopConfig {
            preset_name: "Barkeeper".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x099F, // Bottle of Ale - 7 gp
                    weight: 1,
                    base_price: 7,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C7, // Bottle of Wine - 10 gp
                    weight: 1,
                    base_price: 10,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0977, // Slab of Bacon - 12 gp
                    weight: 1,
                    base_price: 12,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FF6, // Glass Pitcher - 6 gp
                    weight: 2,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x097D, // Wedge of Cheese - 4 gp
                    weight: 1,
                    base_price: 4,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x103B, // Bread Loaf - 5 gp
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x099B, // Bottle of Liquor - 12 gp
                    weight: 1,
                    base_price: 12,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C8, // Jug of Cider - 8 gp
                    weight: 2,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09EE, // Mug of Ale - 5 gp
                    weight: 1,
                    base_price: 5,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F9D, // Pitcher of Water - 7 gp
                    weight: 2,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F95, // Pitcher of Ale - 11 gp
                    weight: 2,
                    base_price: 11,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F9B, // Pitcher of Wine - 15 gp
                    weight: 2,
                    base_price: 15,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x097E, // Wheel of Cheese - 10 gp
                    weight: 2,
                    base_price: 10,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09D0, // Apple - 3 gp
                    weight: 1,
                    base_price: 3,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x099F, // Bottle of Ale - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C7, // Bottle of Wine - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x0977, // Slab of Bacon - 6 gp
                    unit_price: 6,
                },
                VendorBuyBackConfig {
                    item_id: 0x0FF6, // Glass Pitcher - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x097D, // Wedge of Cheese - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x103B, // Bread Loaf - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x099B, // Bottle of Liquor - 6 gp
                    unit_price: 6,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C8, // Jug of Cider - 4 gp
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x09EE, // Mug of Ale - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F9D, // Pitcher of Water - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F95, // Pitcher of Ale - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F9B, // Pitcher of Wine - 7 gp
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x097E, // Wheel of Cheese - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x09D0, // Apple - 1 gp
                    unit_price: 1,
                },
            ],
        },
        // 侍者：桌邊熟食餐點、配菜甜點與佐餐酒水（擴充酒館完整餐點菜單）。
        // 原有：切塊肋排（0x09F2，Cliloc: cut of ribs）、烤羊腿（0x160A，Cliloc: leg of lamb）、
        // 香腸（0x09C0，Cliloc: sausage）、瑪芬（0x09EB，Cliloc: muffins）、
        // 派（0x1041，Cliloc: baked pie）、葡萄酒（0x09C7，Cliloc: bottle of wine）；
        // 新增（皆經 Cliloc.enu 驗證）：烤鳥肉（0x09B7，cooked bird）、魚排（0x097B，fish steak）、
        // 煎蛋（0x09B6，fried eggs）、火腿（0x09C9，ham）、烤雞腿（0x1608，chicken leg）、
        // 燉湯碗（0x1604，bowl of stew）、法式麵包（0x098C，French bread）、蛋糕（0x09E9，cake）、
        // 餅乾盤（0x160C，plate of cookies）、葡萄酒壺（0x1F9B，pitcher of wine）；
        // 收購價為售價約 50%（無條件捨去）。
        VendorPreset::Waiter => VendorShopConfig {
            preset_name: "Waiter".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x09F2, // Cut of Ribs - 12 gp
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x160A, // Cooked Lamb Leg - 10 gp
                    weight: 1,
                    base_price: 10,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C0, // Sausage - 8 gp
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09EB, // Muffins - 4 gp
                    weight: 1,
                    base_price: 4,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1041, // Baked Pie - 8 gp
                    weight: 1,
                    base_price: 8,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C7, // Bottle of Wine - 10 gp
                    weight: 1,
                    base_price: 10,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09B7, // Cooked Bird - 7 gp
                    weight: 1,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x097B, // Fish Steak - 3 gp
                    weight: 1,
                    base_price: 3,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09B6, // Fried Eggs - 5 gp
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C9, // Ham - 11 gp
                    weight: 1,
                    base_price: 11,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1608, // Chicken Leg - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1604, // Bowl of Stew - 9 gp
                    weight: 1,
                    base_price: 9,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x098C, // French Bread - 5 gp
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09E9, // Cake - 11 gp
                    weight: 1,
                    base_price: 11,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x160C, // Plate of Cookies - 6 gp
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F9B, // Pitcher of Wine - 15 gp
                    weight: 2,
                    base_price: 15,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x09F2, // Cut of Ribs - 6 gp
                    unit_price: 6,
                },
                VendorBuyBackConfig {
                    item_id: 0x160A, // Cooked Lamb Leg - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C0, // Sausage - 4 gp
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x09EB, // Muffins - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x1041, // Baked Pie - 4 gp
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C7, // Bottle of Wine - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x09B7, // Cooked Bird - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x097B, // Fish Steak - 1 gp
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x09B6, // Fried Eggs - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C9, // Ham - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x1608, // Chicken Leg - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x1604, // Bowl of Stew - 4 gp
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x098C, // French Bread - 2 gp
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x09E9, // Cake - 5 gp
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x160C, // Plate of Cookies - 3 gp
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F9B, // Pitcher of Wine - 7 gp
                    unit_price: 7,
                },
            ],
        },
        VendorPreset::Alchemist => VendorShopConfig {
            preset_name: "Alchemist".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0F0B, // Red Potion (Refresh)
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F08, // Blue Potion (Agility)
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F09, // White Potion (Strength)
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F0C, // Yellow Potion (Heal)
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F07, // Orange Potion (Cure)
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F06, // Black Potion (Night Sight)
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F0E, // Empty Bottle
                    weight: 1,
                    base_price: 5,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E9B, // Mortar and Pestle
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0F0B,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F08,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F09,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F0C,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F07,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F06,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F0E,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E9B,
                    unit_price: 4,
                },
            ],
        },
        VendorPreset::Carpenter => VendorShopConfig {
            preset_name: "Carpenter".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x1034, // Saw
                    weight: 2,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x102A, // Hammer
                    weight: 2,
                    base_price: 21,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1030, // Jointing Plane
                    weight: 2,
                    base_price: 11,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1032, // Smoothing Plane
                    weight: 2,
                    base_price: 10,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1028, // Dovetail Saw
                    weight: 2,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x102E, // Nails
                    weight: 2,
                    base_price: 3,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1BD7, // Board
                    weight: 1,
                    base_price: 3,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E7D, // Wooden Box
                    weight: 2,
                    base_price: 14,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x1034,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x102A,
                    unit_price: 10,
                },
                VendorBuyBackConfig {
                    item_id: 0x1BD7,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x1BDD, // Log
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E7D,
                    unit_price: 7,
                },
            ],
        },
        VendorPreset::Jeweler => VendorShopConfig {
            preset_name: "Jeweler".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0F16, // Amethyst
                    weight: 1,
                    base_price: 100,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F15, // Citrine
                    weight: 1,
                    base_price: 50,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F26, // Diamond
                    weight: 1,
                    base_price: 200,
                    initial_stock: 10,
                    max_stock: 10,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F10, // Emerald
                    weight: 1,
                    base_price: 100,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F13, // Ruby
                    weight: 1,
                    base_price: 75,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F11, // Sapphire
                    weight: 1,
                    base_price: 100,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F18, // Tourmaline
                    weight: 1,
                    base_price: 75,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F25, // Amber
                    weight: 1,
                    base_price: 50,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F21, // Star Sapphire
                    weight: 1,
                    base_price: 125,
                    initial_stock: 10,
                    max_stock: 10,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1086, // Bracelet
                    weight: 1,
                    base_price: 24,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1087, // Earrings
                    weight: 1,
                    base_price: 24,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1088, // Necklace
                    weight: 1,
                    base_price: 27,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x108A, // Ring
                    weight: 1,
                    base_price: 27,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0F16,
                    unit_price: 50,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F15,
                    unit_price: 25,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F26,
                    unit_price: 100,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F10,
                    unit_price: 50,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F13,
                    unit_price: 37,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F11,
                    unit_price: 50,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F18,
                    unit_price: 37,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F25,
                    unit_price: 25,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F21,
                    unit_price: 62,
                },
                VendorBuyBackConfig {
                    item_id: 0x1086,
                    unit_price: 12,
                },
                VendorBuyBackConfig {
                    item_id: 0x1087,
                    unit_price: 12,
                },
                VendorBuyBackConfig {
                    item_id: 0x1088,
                    unit_price: 13,
                },
                VendorBuyBackConfig {
                    item_id: 0x108A,
                    unit_price: 13,
                },
            ],
        },
        VendorPreset::Innkeeper => VendorShopConfig {
            preset_name: "Innkeeper".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0A28, // Candle
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0A15, // Lantern
                    weight: 2,
                    base_price: 15,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E75, // Backpack
                    weight: 3,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E76, // Bag
                    weight: 2,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09D0, // Apple
                    weight: 1,
                    base_price: 3,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09D2, // Peach
                    weight: 1,
                    base_price: 3,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0994, // Pear
                    weight: 1,
                    base_price: 3,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x097D, // Wedge of Cheese
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F9D, // Pitcher of Water
                    weight: 2,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0A28,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x0A15,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E75,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E76,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09D0,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x097D,
                    unit_price: 2,
                },
            ],
        },
        VendorPreset::Baker => VendorShopConfig {
            preset_name: "Baker".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x103B, // Bread Loaf
                    weight: 1,
                    base_price: 6,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x098C, // French Bread
                    weight: 1,
                    base_price: 5,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09E9, // Cake
                    weight: 1,
                    base_price: 11,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1041, // Baked Pie
                    weight: 1,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x160C, // Plate of Cookies
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09EA, // Muffin
                    weight: 1,
                    base_price: 4,
                    initial_stock: 25,
                    max_stock: 25,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1040, // Pizza
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x103D, // Dough
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x103A, // Open Sack of Flour
                    weight: 5,
                    base_price: 3,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x103B,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x098C,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x09E9,
                    unit_price: 5,
                },
                VendorBuyBackConfig {
                    item_id: 0x1041,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x160C,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09EA,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x1040,
                    unit_price: 4,
                },
            ],
        },
        VendorPreset::Butcher => VendorShopConfig {
            preset_name: "Butcher".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x09F1, // Cut of Raw Ribs
                    weight: 1,
                    base_price: 16,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09B9, // Raw Bird
                    weight: 1,
                    base_price: 9,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1607, // Raw Chicken Leg
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1609, // Raw Leg of Lamb
                    weight: 2,
                    base_price: 9,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C9, // Ham
                    weight: 1,
                    base_price: 20,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0977, // Slab of Bacon
                    weight: 1,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x09C0, // Sausage
                    weight: 1,
                    base_price: 18,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0EC3, // Cleaver
                    weight: 2,
                    base_price: 15,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x13F6, // Butcher Knife
                    weight: 1,
                    base_price: 14,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0EC4, // Skinning Knife
                    weight: 1,
                    base_price: 14,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x09F1,
                    unit_price: 8,
                },
                VendorBuyBackConfig {
                    item_id: 0x09B9,
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x1607,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x1609,
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C9,
                    unit_price: 10,
                },
                VendorBuyBackConfig {
                    item_id: 0x0977,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x09C0,
                    unit_price: 9,
                },
            ],
        },
        VendorPreset::Herbalist => VendorShopConfig {
            preset_name: "Herbalist".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0F84, // Garlic
                    weight: 1,
                    base_price: 3,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F85, // Ginseng
                    weight: 1,
                    base_price: 3,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F86, // Mandrake Root
                    weight: 1,
                    base_price: 3,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F88, // Nightshade
                    weight: 1,
                    base_price: 3,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F7B, // Blood Moss
                    weight: 1,
                    base_price: 5,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F0E, // Empty Bottle
                    weight: 1,
                    base_price: 5,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E9B, // Mortar and Pestle
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E21, // Clean Bandage
                    weight: 1,
                    base_price: 2,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0F84,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F85,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F86,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F88,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F7B,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F0E,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E9B,
                    unit_price: 4,
                },
            ],
        },
        VendorPreset::Scribe => VendorShopConfig {
            preset_name: "Scribe".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0EF3, // Blank Scroll
                    weight: 1,
                    base_price: 5,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FBF, // Pen and Ink
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FF0, // Book
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FF1, // Book
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F2D, // Reactive Armor Scroll
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F2E, // Clumsy Scroll
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F31, // Heal Scroll
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F32, // Magic Arrow Scroll
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F33, // Night Sight Scroll
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F34, // Weaken Scroll
                    weight: 1,
                    base_price: 12,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0EF3,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x0FBF,
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x0FF0,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F2D,
                    unit_price: 6,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F31,
                    unit_price: 6,
                },
                VendorBuyBackConfig {
                    item_id: 0x1F32,
                    unit_price: 6,
                },
            ],
        },
        VendorPreset::Cartographer => VendorShopConfig {
            preset_name: "Cartographer".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x14EC, // Map
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x14ED, // Rolled Map
                    weight: 1,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x14EB, // Map
                    weight: 1,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FC0, // Pen and Ink
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1057, // Sextant
                    weight: 2,
                    base_price: 15,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0EF3, // Blank Scroll
                    weight: 1,
                    base_price: 5,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x14EC,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x14ED,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x14EB,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x0FC0,
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x1057,
                    unit_price: 7,
                },
            ],
        },
        VendorPreset::Stablemaster => VendorShopConfig {
            preset_name: "Stablemaster".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x09D0, // Apple
                    weight: 1,
                    base_price: 3,
                    initial_stock: 30,
                    max_stock: 30,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0C77, // Carrot
                    weight: 1,
                    base_price: 3,
                    initial_stock: 30,
                    max_stock: 30,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F36, // Sheaf of Hay
                    weight: 10,
                    base_price: 4,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1372, // Brush
                    weight: 1,
                    base_price: 9,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E21, // Clean Bandage
                    weight: 1,
                    base_price: 2,
                    initial_stock: 50,
                    max_stock: 50,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1F9D, // Pitcher of Water
                    weight: 2,
                    base_price: 7,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x09D0,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0C77,
                    unit_price: 1,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F36,
                    unit_price: 2,
                },
                VendorBuyBackConfig {
                    item_id: 0x1372,
                    unit_price: 4,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E21,
                    unit_price: 1,
                },
            ],
        },
        VendorPreset::Banker => VendorShopConfig {
            preset_name: "Banker".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: ITEM_ID_BANK_CHECK, // Blank / Bank Check (0x14F0)
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: ITEM_ID_BANK_BOX, // Bank Box / Silver Chest (0x0E7C)
                    weight: 5,
                    base_price: 50,
                    initial_stock: 10,
                    max_stock: 10,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E43, // Wooden Chest
                    weight: 5,
                    base_price: 30,
                    initial_stock: 10,
                    max_stock: 10,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x14EF, // Commodity Deed / Contract
                    weight: 1,
                    base_price: 5,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E79, // Pouch
                    weight: 1,
                    base_price: 6,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0FBF, // Pen and Ink
                    weight: 1,
                    base_price: 8,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: ITEM_ID_BANK_BOX,
                    unit_price: 25,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E43,
                    unit_price: 15,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E79,
                    unit_price: 3,
                },
                VendorBuyBackConfig {
                    item_id: 0x14EF,
                    unit_price: 2,
                },
            ],
        },
        VendorPreset::Trainer => VendorShopConfig {
            preset_name: "Trainer".to_string(),
            restock_interval_secs: DEFAULT_RESTOCK_INTERVAL_SECS,
            for_sale: vec![
                VendorForSaleConfig {
                    item_id: 0x0FF0, // Training Manual / Book
                    weight: 1,
                    base_price: 15,
                    initial_stock: 20,
                    max_stock: 20,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0EF3, // Blank Scroll
                    weight: 1,
                    base_price: 5,
                    initial_stock: 40,
                    max_stock: 40,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0F51, // Practice Dagger
                    weight: 1,
                    base_price: 20,
                    initial_stock: 15,
                    max_stock: 15,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x1B73, // Buckler
                    weight: 5,
                    base_price: 35,
                    initial_stock: 10,
                    max_stock: 10,
                    markup_percent: 0,
                },
                VendorForSaleConfig {
                    item_id: 0x0E21, // Clean Bandage
                    weight: 1,
                    base_price: 5,
                    initial_stock: 30,
                    max_stock: 30,
                    markup_percent: 0,
                },
            ],
            buy_back: vec![
                VendorBuyBackConfig {
                    item_id: 0x0FF0,
                    unit_price: 7,
                },
                VendorBuyBackConfig {
                    item_id: 0x0F51,
                    unit_price: 10,
                },
                VendorBuyBackConfig {
                    item_id: 0x1B73,
                    unit_price: 17,
                },
                VendorBuyBackConfig {
                    item_id: 0x0E21,
                    unit_price: 2,
                },
            ],
        },
    }
}

/// 商人物品庫存元件，掛載於商人／店員 NPC 實體上
#[derive(Component, Debug, Clone, Default)]
pub struct VendorInventoryComponent {
    /// 販售清單：玩家可從商人處購買的物品（對應 `0x74` 內容）
    pub for_sale: Vec<VendorListEntry>,
    /// 每個販售條目序號（`item_serial`）對應的最大庫存上限
    pub max_stocks: HashMap<u32, u16>,
    /// 收購價目：商人願意從玩家收購的物品類型與單價（對應 `0x9E` 內容）
    pub buy_prices: Vec<(u16, u32)>,
    /// 補貨週期（秒）
    pub restock_interval_secs: u64,
    /// 距下次補貨尚餘秒數（`vendor_restock_system` 於每 tick 遞減，歸零後補貨並重設）
    pub restock_timer_secs: u64,
}

impl VendorInventoryComponent {
    pub fn new() -> Self {
        Self::default()
    }

    /// 商店目錄是否為空（無任何可售或可收購條目）
    pub fn is_catalog_empty(&self) -> bool {
        self.for_sale.is_empty() && self.buy_prices.is_empty()
    }

    /// 依商店配置建構並驗證庫存元件
    pub fn from_config(config: &VendorShopConfig) -> Result<Self, VendorConfigError> {
        if config.for_sale.is_empty() && config.buy_back.is_empty() {
            return Err(VendorConfigError::EmptyCatalog);
        }

        let mut seen_sale_ids = HashSet::with_capacity(config.for_sale.len());
        let mut for_sale = Vec::with_capacity(config.for_sale.len());
        let mut max_stocks = HashMap::with_capacity(config.for_sale.len());

        for (idx, item) in config.for_sale.iter().enumerate() {
            if !seen_sale_ids.insert(item.item_id) {
                return Err(VendorConfigError::DuplicateForSaleItem {
                    item_id: item.item_id,
                });
            }
            if item.base_price == 0 {
                return Err(VendorConfigError::ZeroPrice {
                    item_id: item.item_id,
                });
            }
            if item.max_stock == 0 || item.initial_stock > item.max_stock {
                return Err(VendorConfigError::InvalidStockBounds {
                    item_id: item.item_id,
                    initial: item.initial_stock,
                    max: item.max_stock,
                });
            }

            let item_serial =
                PRESET_SERIAL_BASE.saturating_add(u32::try_from(idx + 1).unwrap_or(u32::MAX));
            let price = calculate_sale_price(item.base_price, item.markup_percent);
            for_sale.push(VendorListEntry {
                item_serial,
                item_id: item.item_id,
                amount: item.initial_stock,
                weight: item.weight,
                price,
            });
            max_stocks.insert(item_serial, item.max_stock);
        }

        let mut seen_buy_ids = HashSet::with_capacity(config.buy_back.len());
        let mut buy_prices = Vec::with_capacity(config.buy_back.len());
        for item in &config.buy_back {
            if !seen_buy_ids.insert(item.item_id) {
                return Err(VendorConfigError::DuplicateBuyBackItem {
                    item_id: item.item_id,
                });
            }
            if item.unit_price == 0 {
                return Err(VendorConfigError::ZeroPrice {
                    item_id: item.item_id,
                });
            }
            buy_prices.push((item.item_id, item.unit_price));
        }

        Ok(Self {
            for_sale,
            max_stocks,
            buy_prices,
            restock_interval_secs: config.restock_interval_secs,
            restock_timer_secs: config.restock_interval_secs,
        })
    }

    /// 載入內建商人業別預設配置
    pub fn load_preset(preset: VendorPreset) -> Result<Self, VendorConfigError> {
        let config = default_vendor_config(preset);
        Self::from_config(&config)
    }

    /// 依 NPC 顯示名稱推斷商人業別並載入非空預設商店庫存
    pub fn for_npc_name(name: &str) -> Self {
        Self::load_preset(preset_from_name(name))
            .or_else(|_| Self::load_preset(VendorPreset::Provisioner))
            .unwrap_or_else(|_| Self::new())
    }

    /// 查詢指定 `item_id` 的玩家購買單價（商人販售價）
    pub fn query_buy_price(&self, item_id: u16) -> Option<u32> {
        self.for_sale
            .iter()
            .find(|entry| entry.item_id == item_id)
            .map(|entry| entry.price)
    }

    /// 查詢指定 `item_id` 的玩家出售單價（商人收購價）
    pub fn query_sell_price(&self, item_id: u16) -> Option<u32> {
        self.buy_prices
            .iter()
            .find(|&&(id, _)| id == item_id)
            .map(|&(_, price)| price)
    }

    /// 查詢指定 `item_id` 的 `(當前庫存, 最大庫存)`
    pub fn query_stock(&self, item_id: u16) -> Option<(u16, u16)> {
        self.for_sale
            .iter()
            .find(|entry| entry.item_id == item_id)
            .map(|entry| {
                let max_stock = self
                    .max_stocks
                    .get(&entry.item_serial)
                    .copied()
                    .unwrap_or(entry.amount);
                (entry.amount, max_stock)
            })
    }

    /// 依 `item_serial` 查詢 `(當前庫存, 最大庫存)`
    pub fn query_stock_by_serial(&self, item_serial: u32) -> Option<(u16, u16)> {
        self.for_sale
            .iter()
            .find(|entry| entry.item_serial == item_serial)
            .map(|entry| {
                let max_stock = self
                    .max_stocks
                    .get(&entry.item_serial)
                    .copied()
                    .unwrap_or(entry.amount);
                (entry.amount, max_stock)
            })
    }

    /// 將販售清單補貨至各品項對應的最大庫存
    pub fn restock_to_max(&mut self) {
        for entry in &mut self.for_sale {
            if let Some(&max_stock) = self.max_stocks.get(&entry.item_serial) {
                entry.amount = max_stock;
            }
        }
    }

    /// 玩家出售物品給商人後更新商人庫存（僅更新既有販售品項，受 max_stocks 上限保護）
    pub fn record_sold_item(&mut self, item_id: u16, amount: u16) {
        if amount == 0 {
            return;
        }
        if let Some(entry) = self.for_sale.iter_mut().find(|e| e.item_id == item_id) {
            let next = entry.amount.saturating_add(amount);
            entry.amount = match self.max_stocks.get(&entry.item_serial) {
                Some(&max_stock) => next.min(max_stock.max(entry.amount)),
                None => next,
            };
        }
    }
}

/// 商人名稱／生成提示的單一權威規則表（`preset_from_name`、`from_str_name`、
/// `is_tradeable_vendor_name` 皆由此表推導，新增別名只改這裡一處）。
///
/// 比對語意：`keyword` 已預先小寫（ASCII），以 `name.to_ascii_lowercase().contains(keyword)`
/// 命中；CJK 關鍵字不受 `to_ascii_lowercase` 影響，可直接比對。**先命中者為準**，
/// 因此較具體的詞（`法師公會供應商`）必須排在較泛的詞（`法師`）之前。
///
/// `tradeable = false` 代表該關鍵字只用於「名稱→業別」映射，不足以判定為可交易商人
/// （例：`mage`／`法師` 也會命中 `escortablemage`／`hiremage` 等受雇 NPC，不應掛商店）。
#[derive(Debug, Clone, Copy)]
pub struct VendorNameRule {
    pub keyword: &'static str,
    pub preset: VendorPreset,
    pub tradeable: bool,
}

/// 商人名稱規則表；出貨前由 `vendor_name_rules_cover_all_attested_merchants` 等測試守門
pub const VENDOR_NAME_RULES: &[VendorNameRule] = &[
    VendorNameRule {
        keyword: "blacksmithguildmaster",
        preset: VendorPreset::Blacksmith,
        tradeable: false,
    },
    // ── 雜貨商（Provisioner）：中文為遊戲資料中最大宗的商人（377 處）──
    VendorNameRule {
        keyword: "雜貨商",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "雜貨",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "provisioner",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "merchant",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "vendor",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "shopkeeper",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "trader",
        preset: VendorPreset::Provisioner,
        tradeable: true,
    },
    // ── 鐵匠（Blacksmith）──
    VendorNameRule {
        keyword: "鐵匠",
        preset: VendorPreset::Blacksmith,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "blacksmith",
        preset: VendorPreset::Blacksmith,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "weaponsmith",
        preset: VendorPreset::Blacksmith,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "armorer",
        preset: VendorPreset::Blacksmith,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "armourer",
        preset: VendorPreset::Blacksmith,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "iron",
        preset: VendorPreset::Blacksmith,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "tool",
        preset: VendorPreset::Blacksmith,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "armor",
        preset: VendorPreset::Blacksmith,
        tradeable: false,
    },
    // ── 法師公會供應商（Mage）──
    VendorNameRule {
        keyword: "法師公會供應商",
        preset: VendorPreset::Mage,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "魔法公會供應商",
        preset: VendorPreset::Mage,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "mage",
        preset: VendorPreset::Mage,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "法師",
        preset: VendorPreset::Mage,
        tradeable: false,
    },
    // ── 房地產仲介（RealEstateBroker）──
    VendorNameRule {
        keyword: "realestatebroker",
        preset: VendorPreset::RealEstateBroker,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "real estate broker",
        preset: VendorPreset::RealEstateBroker,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "房產",
        preset: VendorPreset::RealEstateBroker,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "房地產",
        preset: VendorPreset::RealEstateBroker,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "房仲",
        preset: VendorPreset::RealEstateBroker,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "地產",
        preset: VendorPreset::RealEstateBroker,
        tradeable: true,
    },
    // ── 造船師（Shipwright）──
    VendorNameRule {
        keyword: "shipwright",
        preset: VendorPreset::Shipwright,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "造船",
        preset: VendorPreset::Shipwright,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "船匠",
        preset: VendorPreset::Shipwright,
        tradeable: true,
    },
    // ── 裁縫師（Tailor）：遊戲資料中的裁縫商多以 `weaver` 命名（47 處），沒有一處叫 `tailor`
    VendorNameRule {
        keyword: "tailor",
        preset: VendorPreset::Tailor,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "裁縫",
        preset: VendorPreset::Tailor,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "weaver",
        preset: VendorPreset::Tailor,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "seamstress",
        preset: VendorPreset::Tailor,
        tradeable: true,
    },
    // ── 鞋匠（Cobbler）──
    VendorNameRule {
        keyword: "cobbler",
        preset: VendorPreset::Cobbler,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "鞋匠",
        preset: VendorPreset::Cobbler,
        tradeable: true,
    },
    // ── 漁夫（Fisherman）：`fisherguildmaster` 含 `guildmaster` 由排除清單攔截且不匹配 `fisherman` ──
    VendorNameRule {
        keyword: "fisherman",
        preset: VendorPreset::Fisherman,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "漁夫",
        preset: VendorPreset::Fisherman,
        tradeable: true,
    },
    // ── 廚師（Cook）──
    VendorNameRule {
        keyword: "cook",
        preset: VendorPreset::Cook,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "廚師",
        preset: VendorPreset::Cook,
        tradeable: true,
    },
    // ── 酒保（Barkeeper）──
    VendorNameRule {
        keyword: "barkeeper",
        preset: VendorPreset::Barkeeper,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "bartender",
        preset: VendorPreset::Barkeeper,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "酒保",
        preset: VendorPreset::Barkeeper,
        tradeable: true,
    },
    // ── 侍者（Waiter）──
    VendorNameRule {
        keyword: "waiter",
        preset: VendorPreset::Waiter,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "waitress",
        preset: VendorPreset::Waiter,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "侍者",
        preset: VendorPreset::Waiter,
        tradeable: true,
    },
    // ── 煉金術師（Alchemist）──
    VendorNameRule {
        keyword: "alchemist",
        preset: VendorPreset::Alchemist,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "煉金術師",
        preset: VendorPreset::Alchemist,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "煉金",
        preset: VendorPreset::Alchemist,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "鍊金",
        preset: VendorPreset::Alchemist,
        tradeable: true,
    },
    // ── 木匠（Carpenter）──
    VendorNameRule {
        keyword: "carpenter",
        preset: VendorPreset::Carpenter,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "木匠",
        preset: VendorPreset::Carpenter,
        tradeable: true,
    },
    // ── 珠寶商（Jeweler）──
    VendorNameRule {
        keyword: "jeweler",
        preset: VendorPreset::Jeweler,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "jeweller",
        preset: VendorPreset::Jeweler,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "珠寶商",
        preset: VendorPreset::Jeweler,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "珠寶匠",
        preset: VendorPreset::Jeweler,
        tradeable: true,
    },
    // ── 旅店老闆（Innkeeper）──
    VendorNameRule {
        keyword: "innkeeper",
        preset: VendorPreset::Innkeeper,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "旅店老闆",
        preset: VendorPreset::Innkeeper,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "旅店",
        preset: VendorPreset::Innkeeper,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "客棧",
        preset: VendorPreset::Innkeeper,
        tradeable: true,
    },
    // ── 麵包師（Baker）──
    VendorNameRule {
        keyword: "baker",
        preset: VendorPreset::Baker,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "麵包師",
        preset: VendorPreset::Baker,
        tradeable: true,
    },
    // ── 屠夫（Butcher）──
    VendorNameRule {
        keyword: "butcher",
        preset: VendorPreset::Butcher,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "屠夫",
        preset: VendorPreset::Butcher,
        tradeable: true,
    },
    // ── 草藥商（Herbalist）──
    VendorNameRule {
        keyword: "herbalist",
        preset: VendorPreset::Herbalist,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "草藥商",
        preset: VendorPreset::Herbalist,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "藥草商",
        preset: VendorPreset::Herbalist,
        tradeable: true,
    },
    // ── 抄寫員（Scribe）──
    VendorNameRule {
        keyword: "scribe",
        preset: VendorPreset::Scribe,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "抄寫員",
        preset: VendorPreset::Scribe,
        tradeable: true,
    },
    // ── 製圖師（Cartographer）：遊戲資料多以 `mapmaker` 命名（22 處）──
    VendorNameRule {
        keyword: "cartographer",
        preset: VendorPreset::Cartographer,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "mapmaker",
        preset: VendorPreset::Cartographer,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "製圖師",
        preset: VendorPreset::Cartographer,
        tradeable: true,
    },
    // ── 馴獸師（Stablemaster）：遊戲資料多以 `馴獸師` 命名（31 處）；`gypsyanimaltrainer` 含 `trainer` 由排除清單攔截 ──
    VendorNameRule {
        keyword: "stablemaster",
        preset: VendorPreset::Stablemaster,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "animaltrainer",
        preset: VendorPreset::Stablemaster,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "animal trainer",
        preset: VendorPreset::Stablemaster,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "馴獸師",
        preset: VendorPreset::Stablemaster,
        tradeable: true,
    },
    VendorNameRule {
        keyword: "馬廄",
        preset: VendorPreset::Stablemaster,
        tradeable: true,
    },
    // ── 銀行員／治療師／訓練師（僅用於名稱→業別映射，不可僅憑名稱掛店）──
    VendorNameRule {
        keyword: "banker",
        preset: VendorPreset::Banker,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "銀行員",
        preset: VendorPreset::Banker,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "healer",
        preset: VendorPreset::Healer,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "治療師",
        preset: VendorPreset::Healer,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "trainer",
        preset: VendorPreset::Trainer,
        tradeable: false,
    },
    VendorNameRule {
        keyword: "訓練師",
        preset: VendorPreset::Trainer,
        tradeable: false,
    },
];

/// 明確不得開店的 NPC 名稱排除關鍵字（野外流浪／營地／邪惡／護送／綠哥布林）。
/// 銀行員／治療師／訓練師／公會長已改由 [`FunctionalNpc`] + 專業組件 + [`VendorPresetHint`]
/// 控制商店資格，不再於此處依名稱一刀切封鎖。
pub const VENDOR_EXCLUSION_KEYWORDS: &[&str] = &[
    "greengoblin",
    "green goblin",
    "camp",
    "evil",
    "escortable",
    "wandering",
];

/// 僅憑名稱出現時不得判定為可交易商人的職業／公會關鍵字，避免刷怪點或無提示實體誤掛商店。
const NON_TRADEABLE_ROLE_KEYWORDS: &[&str] = &[
    "guildmaster",
    "banker",
    "healer",
    "trainer",
    "銀行員",
    "治療師",
    "訓練師",
    "公會長",
    "tailor master",
];

/// 名稱是否屬於「明確不得開店」的 NPC（大小寫不敏感；CJK 直接比對）
pub fn is_excluded_vendor_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    VENDOR_EXCLUSION_KEYWORDS
        .iter()
        .any(|keyword| lower.contains(keyword))
}

/// 依名稱別名解析商人業別預設（單一權威規則表 [`VENDOR_NAME_RULES`]，先命中者為準）
///
/// 只用於「名稱→業別」映射（含受雇 NPC 這類不開店但仍有職業語意的名稱），
/// 可交易與否請看 [`is_tradeable_vendor_name`]。
pub fn preset_from_alias(name: &str) -> Option<VendorPreset> {
    let lower = name.to_ascii_lowercase();
    VENDOR_NAME_RULES
        .iter()
        .find(|rule| lower.contains(rule.keyword))
        .map(|rule| rule.preset)
}

/// 名稱是否足以判定為「可交易商人」（供刷怪點生成時掛載商店元件）
///
/// 先套 [`is_excluded_vendor_name`] 與 [`NON_TRADEABLE_ROLE_KEYWORDS`]，再要求命中至少一條 `tradeable` 規則；
/// 因此 `escortablemage`（受雇法師）不會開店，`blacksmithguildmaster` 也被排除。
pub fn is_tradeable_vendor_name(name: &str) -> bool {
    if is_excluded_vendor_name(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if NON_TRADEABLE_ROLE_KEYWORDS
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return false;
    }
    VENDOR_NAME_RULES
        .iter()
        .any(|rule| rule.tradeable && lower.contains(rule.keyword))
}

/// 依 NPC 名稱或生成提示字串推斷商人業別預設（未知名稱回退 Provisioner）
pub fn preset_from_name(name: &str) -> VendorPreset {
    preset_from_alias(name).unwrap_or(VendorPreset::Provisioner)
}

/// 依指定業別預設將商人庫存與業別提示元件插到實體
pub fn insert_vendor_inventory_for_preset(entity_mut: &mut EntityWorldMut, preset: VendorPreset) {
    let inventory = VendorInventoryComponent::load_preset(preset)
        .or_else(|_| VendorInventoryComponent::load_preset(VendorPreset::Provisioner))
        .unwrap_or_else(|_| VendorInventoryComponent::new());
    entity_mut.insert((inventory, VendorPresetHint(preset.as_str().to_string())));
}

/// 將商人庫存元件插到實體（NPC 生成／區域還原共用）
pub fn insert_vendor_inventory(entity_mut: &mut EntityWorldMut, name: &str) {
    insert_vendor_inventory_for_preset(entity_mut, preset_from_name(name));
}

/// 冪等確保實體具備非空商人庫存與 [`VendorPresetHint`]（僅於缺少元件或目錄為空時掛載庫存，不覆寫既有非空庫存）
pub fn ensure_vendor_inventory_with_preset(
    entity_mut: &mut EntityWorldMut,
    preset: VendorPreset,
) -> bool {
    let needs_mount = entity_mut
        .get::<VendorInventoryComponent>()
        .is_none_or(VendorInventoryComponent::is_catalog_empty);
    if needs_mount {
        insert_vendor_inventory_for_preset(entity_mut, preset);
        return true;
    }
    if entity_mut.get::<VendorPresetHint>().is_none() {
        entity_mut.insert(VendorPresetHint(preset.as_str().to_string()));
        return true;
    }
    false
}

/// 判斷 UO 外觀 `body_id` 是否為類人 NPC（Human / Elf / Gargoyle）。
pub fn is_humanoid_body_type(body_id: u16) -> bool {
    matches!(body_id, 400 | 401 | 605 | 606 | 666 | 667)
}

/// 判斷名稱是否明確屬於守衛角色，避免無 `GuardEntity` 的舊存檔守衛被誤掛商店。
pub fn is_guard_npc_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.contains("guard")
        || name.contains("守衛")
        || name.contains("警衛")
        || name.contains("衛兵")
}

fn entity_name_matches(
    world: &World,
    entity: Entity,
    mut predicate: impl FnMut(&str) -> bool,
) -> bool {
    world
        .get::<Mobile>(entity)
        .and_then(|m| m.name_mod.as_deref())
        .is_some_and(&mut predicate)
        || world
            .get::<Tag>(entity)
            .map(|t| t.0.as_str())
            .is_some_and(&mut predicate)
        || world
            .get::<FunctionalNpc>(entity)
            .map(|f| f.display_name())
            .is_some_and(predicate)
}

fn entity_has_guard_npc_name(world: &World, entity: Entity) -> bool {
    entity_name_matches(world, entity, is_guard_npc_name)
}

fn entity_has_excluded_vendor_name(world: &World, entity: Entity) -> bool {
    entity_name_matches(world, entity, is_excluded_vendor_name)
}

fn keyword_matches_professional_role(keyword: &str, role: Option<FunctionalNpcRole>) -> bool {
    match role {
        Some(FunctionalNpcRole::Banker) => matches!(keyword, "banker" | "銀行員"),
        Some(FunctionalNpcRole::Healer) => matches!(keyword, "healer" | "治療師"),
        Some(FunctionalNpcRole::Trainer) => matches!(keyword, "trainer" | "訓練師"),
        Some(FunctionalNpcRole::Stablemaster) => true,
        _ => false,
    }
}

fn is_disallowed_non_tradeable_role_name(
    name: &str,
    allowed_role: Option<FunctionalNpcRole>,
) -> bool {
    let lower = name.to_ascii_lowercase();
    NON_TRADEABLE_ROLE_KEYWORDS
        .iter()
        .any(|keyword| {
            !keyword_matches_professional_role(keyword, allowed_role) && lower.contains(keyword)
        })
}

fn entity_has_disallowed_non_tradeable_role_name(
    world: &World,
    entity: Entity,
    allowed_role: Option<FunctionalNpcRole>,
) -> bool {
    entity_name_matches(world, entity, |name| {
        is_disallowed_non_tradeable_role_name(name, allowed_role)
    })
}

fn inferred_professional_role(world: &World, entity: Entity) -> Option<FunctionalNpcRole> {
    if world.get::<Banker>(entity).is_some() {
        Some(FunctionalNpcRole::Banker)
    } else if world.get::<HealerComponent>(entity).is_some() {
        Some(FunctionalNpcRole::Healer)
    } else if world.get::<SkillTrainer>(entity).is_some() {
        Some(FunctionalNpcRole::Trainer)
    } else if world.get::<StablemasterComponent>(entity).is_some() {
        Some(FunctionalNpcRole::Stablemaster)
    } else {
        None
    }
}

fn entity_has_blacklisted_non_vendor_marker(world: &World, entity: Entity) -> bool {
    world.get::<QuestGiverComponent>(entity).is_some()
        || world.get::<GuardEntity>(entity).is_some()
        || world.get::<Player>(entity).is_some()
        || world.get::<SummonComponent>(entity).is_some()
        || world.get::<Tamable>(entity).is_some()
}

fn entity_has_non_vendor_marker(world: &World, entity: Entity) -> bool {
    entity_has_blacklisted_non_vendor_marker(world, entity)
        || world.get::<Banker>(entity).is_some()
        || world.get::<HealerComponent>(entity).is_some()
        || world.get::<SkillTrainer>(entity).is_some()
        || world.get::<StablemasterComponent>(entity).is_some()
}

fn has_matching_professional_component(
    world: &World,
    entity: Entity,
    role: FunctionalNpcRole,
) -> Option<bool> {
    match role {
        FunctionalNpcRole::Vendor => Some(true),
        FunctionalNpcRole::Banker => Some(world.get::<Banker>(entity).is_some()),
        FunctionalNpcRole::Healer => Some(world.get::<HealerComponent>(entity).is_some()),
        FunctionalNpcRole::Trainer => Some(world.get::<SkillTrainer>(entity).is_some()),
        FunctionalNpcRole::Stablemaster => Some(world.get::<StablemasterComponent>(entity).is_some()),
        FunctionalNpcRole::QuestGiver | FunctionalNpcRole::Guard => None,
    }
}

/// 單一權威：判斷實體是否具備「掛載商人庫存與 [`VendorPresetHint`]」的資格（由呼叫方確認類人外觀）。
///
/// - 拒絕 [`Player`]、[`SummonComponent`]、[`Tamable`]、[`GuardEntity`]、[`QuestGiverComponent`]；
/// - 拒絕名稱命中 [`VENDOR_EXCLUSION_KEYWORDS`] 的實體；
/// - 拒絕無對應專業組件卻命中 [`NON_TRADEABLE_ROLE_KEYWORDS`]（含 `guildmaster`／`公會長`）的實體；
/// - 具 [`FunctionalNpc`] 時：`Vendor` 須未命中 [`NON_TRADEABLE_ROLE_KEYWORDS`]；
///   `Banker`／`Healer`／`Trainer`／`Stablemaster` 須具備對應職業組件；`QuestGiver`／`Guard` 拒絕；
/// - 無 [`FunctionalNpc`] 時：僅當 `confirmed_humanoid` 為真、非守衛且無未授權 [`NON_TRADEABLE_ROLE_KEYWORDS`] 時允許。
pub fn can_mount_vendor_inventory_with_humanoid(
    world: &World,
    entity: Entity,
    confirmed_humanoid: bool,
) -> bool {
    if world.get_entity(entity).is_err() {
        return false;
    }
    if entity_has_blacklisted_non_vendor_marker(world, entity) {
        return false;
    }
    if entity_has_excluded_vendor_name(world, entity) {
        return false;
    }
    if let Some(fnpc) = world.get::<FunctionalNpc>(entity) {
        let Some(comp_ok) = has_matching_professional_component(world, entity, fnpc.role()) else {
            return false;
        };
        if !comp_ok {
            return false;
        }
        let allowed_role = match fnpc.role() {
            FunctionalNpcRole::Vendor => None,
            role => Some(role),
        };
        return !entity_has_disallowed_non_tradeable_role_name(world, entity, allowed_role);
    }
    let allowed_role = inferred_professional_role(world, entity);
    confirmed_humanoid
        && !entity_has_guard_npc_name(world, entity)
        && !entity_has_disallowed_non_tradeable_role_name(world, entity, allowed_role)
}

/// 單一權威：依實體自身組件與外觀判斷是否具備掛載商人庫存資格。
///
/// 無 [`FunctionalNpc`] 的實體須具備類人 [`UoAppearance`]（`400 | 401 | 605 | 606 | 666 | 667`）。
pub fn can_mount_vendor_inventory(world: &World, entity: Entity) -> bool {
    let confirmed_humanoid = world
        .get::<UoAppearance>(entity)
        .is_some_and(|appearance| is_humanoid_body_type(appearance.body_type));
    can_mount_vendor_inventory_with_humanoid(world, entity, confirmed_humanoid)
}

/// 判斷實體是否具備「作為商人開店／語音交易」的角色與名稱資格。
///
/// - 具 [`VendorInventoryComponent`]、名稱未被排除且不具任務／守衛／玩家／召喚／可馴服黑名單標記。
/// - 具 [`FunctionalNpc`] 時：
///   - [`FunctionalNpcRole::Vendor`] 直接放行；
///   - `Banker`／`Healer`／`Trainer`／`Stablemaster` 須同時具備對應職業組件與 [`VendorPresetHint`]；
///   - `QuestGiver`／`Guard` 永不開店。
/// - 無 [`FunctionalNpc`] 時，排除其他功能性／非商人標記元件，並要求名稱未被排除；
///   若具 [`VendorPresetHint`] 或無名稱（純測試實體）則視為已配置商人，否則名稱須命中 [`is_tradeable_vendor_name`]。
pub fn is_eligible_vendor_entity(world: &World, entity: Entity) -> bool {
    if world.get::<VendorInventoryComponent>(entity).is_none() {
        return false;
    }
    if entity_has_excluded_vendor_name(world, entity) {
        return false;
    }
    if entity_has_blacklisted_non_vendor_marker(world, entity) {
        return false;
    }
    if let Some(fnpc) = world.get::<FunctionalNpc>(entity) {
        let Some(comp_ok) = has_matching_professional_component(world, entity, fnpc.role()) else {
            return false;
        };
        if !comp_ok {
            return false;
        }
        if fnpc.role() == FunctionalNpcRole::Vendor {
            return !entity_has_disallowed_non_tradeable_role_name(world, entity, None);
        }
        return !entity_has_disallowed_non_tradeable_role_name(world, entity, Some(fnpc.role()))
            && world.get::<VendorPresetHint>(entity).is_some();
    }
    if entity_has_non_vendor_marker(world, entity) {
        return false;
    }
    if entity_has_disallowed_non_tradeable_role_name(world, entity, None) {
        return false;
    }
    if world.get::<VendorPresetHint>(entity).is_some() {
        return true;
    }
    let name_opt = world
        .get::<Mobile>(entity)
        .and_then(|m| m.name_mod.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            world
                .get::<Tag>(entity)
                .map(|t| t.0.trim())
                .filter(|s| !s.is_empty())
        });
    match name_opt {
        Some(name) => is_tradeable_vendor_name(name),
        None => true,
    }
}

/// 商人是否可交易：必須有 VendorInventoryComponent；若有 CombatStats 則須存活。
pub fn is_vendor_tradeable(world: &World, entity: Entity) -> bool {
    if world.get::<VendorInventoryComponent>(entity).is_none() {
        return false;
    }
    world
        .get::<CombatStats>(entity)
        .map_or(true, |stats| stats.is_alive())
}

/// 組裝玩家可向商人購買的物品清單（排除已售罄或單價為 0 的品項）
pub fn build_buy_list(inventory: &VendorInventoryComponent) -> Vec<VendorListEntry> {
    inventory
        .for_sale
        .iter()
        .filter(|entry| entry.amount > 0 && entry.price > 0)
        .cloned()
        .collect()
}

/// 依商人收購價目與玩家隨身背包內容，組裝玩家可出售給商人的物品清單
///
/// 僅納入具有有效世界序號（`serial != 0`）、數量大於 0 且存在於
/// [`VendorInventoryComponent::buy_prices`] 的背包根容器物品，與
/// [`settle_sale`] 的持有驗證保持一致。
pub fn build_sell_list(
    world: &World,
    player: Entity,
    inventory: &VendorInventoryComponent,
) -> Vec<VendorListEntry> {
    let Some(bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
    else {
        return Vec::new();
    };
    let Some(container) = world.get::<Container>(bp) else {
        return Vec::new();
    };
    let Some(mapping) = world.get_resource::<EntityMappingManager>() else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for &item_entity in &container.items {
        let Some(item_serial) = mapping.get_serial(item_entity) else {
            continue;
        };
        if item_serial == 0 {
            continue;
        }
        let Some(item) = world.get::<Item>(item_entity) else {
            continue;
        };
        if item.amount == 0 {
            continue;
        }
        let Some(price) = inventory.query_sell_price(item.item_id) else {
            continue;
        };
        if price == 0 {
            continue;
        }
        entries.push(VendorListEntry {
            item_serial,
            item_id: item.item_id,
            amount: item.amount,
            weight: item.weight,
            price,
        });
    }
    entries
}

/// 定價：`base_price × (1 + markup_percent / 100)`，飽和運算防止溢位
pub fn calculate_sale_price(base_price: u32, markup_percent: u32) -> u32 {
    let base = u64::from(base_price);
    let mult = u64::from(100u32.saturating_add(markup_percent));
    let price = base.saturating_mul(mult) / 100;
    u32::try_from(price).unwrap_or(u32::MAX)
}

/// 商人買賣結算錯誤
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VendorError {
    VendorNotFound,
    ItemNotForSale,
    InsufficientStock,
    PlayerOverweight,
    ItemNotOwned,
    InsufficientFunds,
    AmountOverflow,
    InvalidAmount,
    BackpackNotFound,
}

/// 商人買賣結算結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VendorOutcome {
    Purchased {
        item_serial: u32,
        item_id: u16,
        amount: u16,
        total_price: u32,
    },
    Sold {
        item_serial: u32,
        item_id: u16,
        amount: u16,
        total_price: u32,
    },
}

/// 玩家隨身攜帶的金幣總量（背包內 `ITEM_ID_GOLD`）
pub fn player_carried_gold(world: &World, player: Entity) -> u32 {
    let Some(bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
    else {
        return 0;
    };
    let Some(container) = world.get::<Container>(bp) else {
        return 0;
    };
    container
        .items
        .iter()
        .copied()
        .filter_map(|entity| world.get::<Item>(entity))
        .filter(|item| item.item_id == ITEM_ID_GOLD)
        .map(|item| u32::from(item.amount))
        .sum()
}

/// 從玩家隨身背包扣除金幣（防下溢），回傳實際扣除數量
fn remove_carried_gold(world: &mut World, player: Entity, amount: u32) -> Result<u32, VendorError> {
    let Some(bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
    else {
        return Err(VendorError::InsufficientFunds);
    };
    // 兩階段收集：先在不可變借用期間蒐集金幣堆疊，避免持有引用進入可變借用
    let gold_stacks: Vec<(Entity, u16, u16)> = world
        .get::<Container>(bp)
        .map(|container| {
            container
                .items
                .iter()
                .copied()
                .filter_map(|entity| {
                    world
                        .get::<Item>(entity)
                        .filter(|item| item.item_id == ITEM_ID_GOLD)
                        .map(|item| (entity, item.amount, item.weight))
                })
                .collect()
        })
        .unwrap_or_default();
    let total: u32 = gold_stacks
        .iter()
        .map(|&(_, amount, _)| u32::from(amount))
        .sum();
    if total < amount {
        return Err(VendorError::InsufficientFunds);
    }
    let mut remaining = amount;
    let mut removed = 0u32;
    for (entity, stack_amount, weight) in gold_stacks {
        if remaining == 0 {
            break;
        }
        let take = u32::from(stack_amount).min(remaining);
        let left = u32::from(stack_amount) - take;
        if let Some(mut container) = world.get_mut::<Container>(bp) {
            if left == 0 {
                container.remove_item(entity, weight);
                if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                    mapping.unregister_entity(entity);
                }
                let _ = world.despawn(entity);
            } else if let Some(mut item) = world.get_mut::<Item>(entity) {
                item.amount = left as u16;
                item.weight = left as u16;
            }
        }
        remaining -= take;
        removed += take;
    }
    Ok(removed)
}

/// 從玩家銀行箱扣除金幣（防下溢），回傳實際扣除數量
fn remove_bank_gold(world: &mut World, player: Entity, amount: u32) -> Result<u32, VendorError> {
    let Some(bank) = world.get::<BankBox>(player).copied() else {
        return Err(VendorError::InsufficientFunds);
    };
    let gold_stacks: Vec<(Entity, u16, u16)> = world
        .get::<Container>(bank.container)
        .map(|container| {
            container
                .items
                .iter()
                .copied()
                .filter_map(|entity| {
                    world
                        .get::<Item>(entity)
                        .filter(|item| item.item_id == ITEM_ID_GOLD)
                        .map(|item| (entity, item.amount, item.weight))
                })
                .collect()
        })
        .unwrap_or_default();
    let total: u32 = gold_stacks
        .iter()
        .map(|&(_, amount, _)| u32::from(amount))
        .sum();
    if total < amount {
        return Err(VendorError::InsufficientFunds);
    }
    let mut remaining = amount;
    let mut removed = 0u32;
    for (entity, stack_amount, weight) in gold_stacks {
        if remaining == 0 {
            break;
        }
        let take = u32::from(stack_amount).min(remaining);
        let left = u32::from(stack_amount) - take;
        if let Some(mut container) = world.get_mut::<Container>(bank.container) {
            if left == 0 {
                container.remove_item(entity, weight);
                if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                    mapping.unregister_entity(entity);
                }
                let _ = world.despawn(entity);
            } else if let Some(mut item) = world.get_mut::<Item>(entity) {
                item.amount = left as u16;
                item.weight = left as u16;
            }
        }
        remaining -= take;
        removed += take;
    }
    Ok(removed)
}

/// 將金幣併入玩家隨身背包既有堆疊；若無則新增一疊並註冊序列號
pub fn deposit_carried_gold(
    world: &mut World,
    player: Entity,
    amount: u16,
) -> Result<(), VendorError> {
    deposit_carried_gold_u32(world, player, u32::from(amount))
}

/// 將任意 `u32` 金額金幣放入玩家隨身背包（超過單疊上限 `u16::MAX` 時自動拆疊）
pub fn deposit_carried_gold_u32(
    world: &mut World,
    player: Entity,
    amount: u32,
) -> Result<(), VendorError> {
    let Some(bp) = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
    else {
        return Err(VendorError::InsufficientFunds);
    };
    if amount == 0 {
        return Ok(());
    }

    let mut remaining = amount;
    let existing_stacks: Vec<Entity> = world
        .get::<Container>(bp)
        .map(|container| {
            container
                .items
                .iter()
                .copied()
                .filter(|&entity| {
                    world
                        .get::<Item>(entity)
                        .is_some_and(|item| item.item_id == ITEM_ID_GOLD)
                })
                .collect()
        })
        .unwrap_or_default();

    for stack in existing_stacks {
        if remaining == 0 {
            break;
        }
        let mut added: u16 = 0;
        if let Some(mut item) = world.get_mut::<Item>(stack) {
            let room = u16::MAX.saturating_sub(item.amount);
            let add = u16::try_from(remaining.min(u32::from(room))).unwrap_or(u16::MAX);
            if add > 0 {
                item.amount = item.amount.saturating_add(add);
                item.weight = item.weight.saturating_add(add);
                added = add;
            }
        }
        if added > 0 {
            if let Some(mut container) = world.get_mut::<Container>(bp) {
                container.current_weight = container.current_weight.saturating_add(added);
            }
            remaining -= u32::from(added);
        }
    }

    while remaining > 0 {
        let chunk = u16::try_from(remaining.min(u32::from(u16::MAX))).unwrap_or(u16::MAX);
        let entity = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: chunk,
                    weight: chunk,
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_item(entity);
        }
        let added_ok = world
            .get_mut::<Container>(bp)
            .is_some_and(|mut container| container.add_item(entity, chunk));
        if !added_ok {
            if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
                mapping.unregister_entity(entity);
            }
            let _ = world.despawn(entity);
            return Err(VendorError::PlayerOverweight);
        }
        remaining -= u32::from(chunk);
    }
    Ok(())
}

/// 從玩家隨身金幣與銀行箱扣款（優先隨身，不足時從銀行補足），回傳實際扣款總額
/// `[待確認規格]` 金幣來源優先序為「隨身背包優先，不足再從銀行箱補足」。
/// 若資金不足，會將已扣除的隨身金幣退回後回傳錯誤，不會 Panic。
pub fn deduct_gold(
    world: &mut World,
    player: Entity,
    _player_serial: u32,
    amount: u32,
) -> Result<u32, VendorError> {
    if amount == 0 {
        return Ok(0);
    }
    let carried = player_carried_gold(world, player);
    if carried >= amount {
        remove_carried_gold(world, player, amount)?;
        return Ok(amount);
    }
    let bank_needed = amount
        .checked_sub(carried)
        .ok_or(VendorError::AmountOverflow)?;
    let bank_available = bank_box_gold(world, player);
    if bank_available < bank_needed {
        return Err(VendorError::InsufficientFunds);
    }
    // 隨身不足且總額足夠：先扣光隨身，再從銀行補足
    if carried > 0 {
        remove_carried_gold(world, player, carried)?;
    }
    remove_bank_gold(world, player, bank_needed)?;
    Ok(amount)
}

struct ValidatedPurchaseLine {
    item_serial: u32,
    item_id: u16,
    amount: u16,
    weight: u16,
    total_price: u32,
}

/// 原子性結算玩家向商人批次購買多筆物品：
/// 任一筆驗證失敗（數量為零、品項不存在、庫存不足、金額溢位、負重不足或金幣不足）時全部回滾。
pub fn settle_purchase_batch(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    inventory: &mut VendorInventoryComponent,
    requests: &[(u32, u16)],
) -> Result<Vec<VendorOutcome>, VendorError> {
    if requests.is_empty() {
        return Err(VendorError::InvalidAmount);
    }

    let mut remaining_stock: HashMap<u32, u16> = inventory
        .for_sale
        .iter()
        .map(|e| (e.item_serial, e.amount))
        .collect();
    let mut validated: Vec<ValidatedPurchaseLine> = Vec::with_capacity(requests.len());
    let mut grand_total_price: u32 = 0;
    let mut total_weight: u16 = 0;

    for &(item_serial, amount) in requests {
        if amount == 0 {
            return Err(VendorError::InvalidAmount);
        }
        let entry = inventory
            .for_sale
            .iter()
            .find(|e| e.item_serial == item_serial)
            .ok_or(VendorError::ItemNotForSale)?;
        let avail = remaining_stock
            .get_mut(&item_serial)
            .ok_or(VendorError::ItemNotForSale)?;
        if *avail < amount {
            return Err(VendorError::InsufficientStock);
        }
        *avail -= amount;

        let line_price = entry
            .price
            .checked_mul(u32::from(amount))
            .ok_or(VendorError::AmountOverflow)?;
        grand_total_price = grand_total_price
            .checked_add(line_price)
            .ok_or(VendorError::AmountOverflow)?;
        total_weight = total_weight
            .checked_add(entry.weight)
            .ok_or(VendorError::AmountOverflow)?;

        validated.push(ValidatedPurchaseLine {
            item_serial,
            item_id: entry.item_id,
            amount,
            weight: entry.weight,
            total_price: line_price,
        });
    }

    let bp = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        .ok_or(VendorError::BackpackNotFound)?;
    let can_fit_all = world.get::<Container>(bp).is_some_and(|container| {
        !container.is_locked
            && container
                .items
                .len()
                .checked_add(validated.len())
                .is_some_and(|count| count <= container.max_items as usize)
            && container
                .current_weight
                .checked_add(total_weight)
                .is_some_and(|w| w <= container.max_weight)
    });
    if !can_fit_all {
        return Err(VendorError::PlayerOverweight);
    }

    // 所有前置驗證已通過，執行不可逆階段：扣款 -> 發貨 -> 扣減商人庫存
    deduct_gold(world, player, player_serial, grand_total_price)?;

    let mut outcomes = Vec::with_capacity(validated.len());
    for line in validated {
        let resolved_name = tiledata_item_display_name(line.item_id);
        let name = if resolved_name.is_empty() {
            format!("item_{}", line.item_id)
        } else {
            resolved_name
        };
        let item_entity = world
            .spawn((
                Item {
                    item_id: line.item_id,
                    amount: line.amount,
                    weight: line.weight,
                    name,
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        crate::core::item_network::sync_item_entity_defaults(world, item_entity, None);
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.register_item(item_entity);
        }
        if let Some(mut container) = world.get_mut::<Container>(bp) {
            container.add_item(item_entity, line.weight);
        }
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.add_item(item_entity, line.weight);
        }
        if let Some(sale_entry) = inventory
            .for_sale
            .iter_mut()
            .find(|e| e.item_serial == line.item_serial)
        {
            sale_entry.amount = sale_entry.amount.saturating_sub(line.amount);
        }
        outcomes.push(VendorOutcome::Purchased {
            item_serial: line.item_serial,
            item_id: line.item_id,
            amount: line.amount,
            total_price: line.total_price,
        });
    }

    Ok(outcomes)
}

/// 結算玩家從商人購買單筆物品：扣款、發貨、減少商人庫存
pub fn settle_purchase(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    inventory: &mut VendorInventoryComponent,
    item_serial: u32,
    amount: u16,
) -> Result<VendorOutcome, VendorError> {
    let mut outcomes = settle_purchase_batch(
        world,
        player,
        player_serial,
        inventory,
        &[(item_serial, amount)],
    )?;
    outcomes.pop().ok_or(VendorError::InvalidAmount)
}

/// 結算玩家向商人出售物品：驗證持有與數量、移除玩家物品、給付金幣
pub fn settle_sale(
    world: &mut World,
    player: Entity,
    _player_serial: u32,
    item_entity: Entity,
    amount: u16,
    price: u32,
) -> Result<VendorOutcome, VendorError> {
    if amount == 0 {
        return Err(VendorError::InvalidAmount);
    }
    let Some(item) = world.get::<Item>(item_entity) else {
        return Err(VendorError::ItemNotOwned);
    };
    let item_id = item.item_id;
    let item_amount = item.amount;
    let item_weight = item.weight;
    let item_serial = world
        .get_resource::<EntityMappingManager>()
        .and_then(|m| m.get_serial(item_entity))
        .unwrap_or(0);

    if item_id == ITEM_ID_GOLD {
        return Err(VendorError::ItemNotForSale);
    }
    if item_amount < amount {
        return Err(VendorError::InsufficientStock);
    }
    let total_price = price
        .checked_mul(u32::from(amount))
        .ok_or(VendorError::AmountOverflow)?;

    let bp = world
        .get::<PlayerEquipment>(player)
        .and_then(|eq| eq.backpack_entity)
        .ok_or(VendorError::InsufficientFunds)?;
    // 確認物品位於玩家背包樹內
    let owned = world
        .get::<Container>(bp)
        .is_some_and(|container| container.items.contains(&item_entity));
    if !owned {
        return Err(VendorError::ItemNotOwned);
    }

    // 從背包移除物品（整堆銷毀或部分減量）
    if item_amount == amount {
        if let Some(mut container) = world.get_mut::<Container>(bp) {
            container.remove_item(item_entity, item_weight);
        }
        if let Some(mut inv) = world.get_mut::<Inventory>(player) {
            inv.remove_item(item_entity, item_weight);
        }
        if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
            mapping.unregister_entity(item_entity);
        }
        let _ = world.despawn(item_entity);
    } else if let Some(mut item) = world.get_mut::<Item>(item_entity) {
        let remaining_amount = item_amount.saturating_sub(amount);
        item.amount = remaining_amount;
        item.weight = u16::try_from(
            u32::from(item_weight) * u32::from(remaining_amount) / u32::from(item_amount),
        )
        .unwrap_or(0);
        // 重算背包負重：先在不可變借用下加總，再分離的可變借用寫回，避免同時借用
        let current_weight: u16 = world
            .get::<Container>(bp)
            .map(|container| {
                container
                    .items
                    .iter()
                    .copied()
                    .filter_map(|e| world.get::<Item>(e).map(|i| u32::from(i.weight)))
                    .sum::<u32>()
                    .min(u32::from(u16::MAX)) as u16
            })
            .unwrap_or(0);
        if let Some(mut container) = world.get_mut::<Container>(bp) {
            container.current_weight = current_weight;
        }
    }

    // 給付金幣（優先放入隨身，不再存入銀行；支援超過 u16::MAX 的大額結算）
    deposit_carried_gold_u32(world, player, total_price)?;

    Ok(VendorOutcome::Sold {
        item_serial,
        item_id,
        amount,
        total_price,
    })
}

/// 依 Vendor 收購清單結算玩家出售物品：驗證品項在收購清單內、移除物品、發放金幣並更新商人庫存
pub fn settle_sale_to_vendor(
    world: &mut World,
    player: Entity,
    player_serial: u32,
    inventory: &mut VendorInventoryComponent,
    item_entity: Entity,
    amount: u16,
) -> Result<VendorOutcome, VendorError> {
    if amount == 0 {
        return Err(VendorError::InvalidAmount);
    }
    let Some(item) = world.get::<Item>(item_entity) else {
        return Err(VendorError::ItemNotOwned);
    };
    let item_id = item.item_id;
    let Some(price) = inventory.query_sell_price(item_id).filter(|&p| p > 0) else {
        return Err(VendorError::ItemNotForSale);
    };

    let outcome = settle_sale(world, player, player_serial, item_entity, amount, price)?;
    inventory.record_sold_item(item_id, amount);
    Ok(outcome)
}

/// 商人庫存補貨系統：於每 tick 遞減補貨計時器，歸零後重設並（此處）重填庫存
pub fn vendor_restock_system(world: &mut World) {
    let mut vendors: Vec<Entity> = Vec::new();
    {
        let mut query = world.query::<(Entity, &VendorInventoryComponent)>();
        for (entity, component) in query.iter(world) {
            if component.restock_interval_secs > 0 {
                vendors.push(entity);
            }
            let _ = component;
        }
    }
    for entity in vendors {
        let Some(mut component) = world.get_mut::<VendorInventoryComponent>(entity) else {
            continue;
        };
        if component.restock_timer_secs > 0 {
            component.restock_timer_secs = component.restock_timer_secs.saturating_sub(1);
            continue;
        }
        // 補貨：將販售清單恢復至最大庫存並重設計時器
        component.restock_to_max();
        component.restock_timer_secs = component.restock_interval_secs;
    }
}

#[derive(Debug, Clone, Copy)]
struct ShopBuyItemSpec {
    catalog_serial: u32,
    item_id: u16,
    amount: u16,
    weight: u16,
    hue: u16,
    price: u32,
}

fn is_valid_item_serial(serial: u32) -> bool {
    (0x4000_0000..0x8000_0000).contains(&serial)
}

fn build_shop_layer_item_specs(
    inventory: &VendorInventoryComponent,
    equip_layer: u8,
) -> Vec<ShopBuyItemSpec> {
    if equip_layer != layer::SHOP_BUY && equip_layer != layer::SHOP_BUY_RESTOCK {
        return Vec::new();
    }
    inventory
        .for_sale
        .iter()
        .filter_map(|entry| {
            let amount = if equip_layer == layer::SHOP_BUY_RESTOCK {
                inventory
                    .max_stocks
                    .get(&entry.item_serial)
                    .copied()
                    .unwrap_or(entry.amount)
            } else {
                entry.amount
            };
            if amount == 0 || entry.price == 0 {
                return None;
            }
            Some(ShopBuyItemSpec {
                catalog_serial: entry.item_serial,
                item_id: entry.item_id,
                amount,
                weight: entry.weight,
                hue: 0,
                price: entry.price,
            })
        })
        .collect()
}

fn ensure_registered_item_serial(world: &mut World, entity: Entity) -> Option<u32> {
    let existing = world
        .get_resource::<EntityMappingManager>()
        .and_then(|mapping| mapping.get_serial(entity))
        .filter(|&serial| is_valid_item_serial(serial));
    if let Some(serial) = existing {
        return Some(serial);
    }

    let mut mapping = world.get_resource_mut::<EntityMappingManager>()?;
    if mapping.has_entity(entity) {
        mapping.unregister_entity(entity);
    }
    let serial = allocate_item_serial(&mapping)?;
    mapping
        .register_entity_with_serial(entity, serial)
        .then_some(serial)
}

fn is_valid_shop_container_entity(
    world: &World,
    vendor: Entity,
    equip_layer: u8,
    candidate: Entity,
) -> bool {
    world.get_entity(candidate).is_ok()
        && world.get::<Container>(candidate).is_some()
        && world.get::<Item>(candidate).is_some()
        && matches!(
            world.get::<ItemLocation>(candidate),
            Some(ItemLocation::Equipped { owner, layer })
                if *owner == vendor && *layer == equip_layer
        )
}

/// 商店購買層容器（Graphic `0x2AF8`）專用座標配置。
///
/// `x` 隨條目索引嚴格單調遞增（不採 8 欄回繞），確保 `0x25` 插入順序與 `X` 升序
/// 同步鏡像 `build_buy_list`／未來 E3B `0x74` 清單順序。
pub fn vendor_shop_item_coords(index: usize) -> (u16, u16) {
    let x = u16::try_from(index)
        .unwrap_or(u16::MAX - 1)
        .saturating_add(1);
    (x, 20)
}

fn find_existing_shop_container(
    world: &mut World,
    vendor: Entity,
    equip_layer: u8,
) -> Option<Entity> {
    if let Some(links) = world.get::<VendorShopContainers>(vendor) {
        let candidate = match equip_layer {
            layer::SHOP_BUY => Some(links.shop_buy_container),
            layer::SHOP_BUY_RESTOCK => Some(links.shop_buy_restock_container),
            _ => None,
        };
        if let Some(entity) = candidate
            && is_valid_shop_container_entity(world, vendor, equip_layer, entity)
        {
            return Some(entity);
        }
    }

    let mut query = world.query_filtered::<(Entity, &ItemLocation), (With<Container>, With<Item>)>();
    query.iter(world).find_map(|(entity, location)| match *location {
        ItemLocation::Equipped { owner, layer } if owner == vendor && layer == equip_layer => {
            Some(entity)
        }
        _ => None,
    })
}

fn ensure_shop_layer_container(
    world: &mut World,
    vendor: Entity,
    equip_layer: u8,
) -> Option<(Entity, u32)> {
    if let Some(existing) = find_existing_shop_container(world, vendor, equip_layer) {
        let serial = ensure_registered_item_serial(world, existing)?;
        if let Some(mut item) = world.get_mut::<Item>(existing) {
            item.item_id = ITEM_ID_VENDOR_SHOP_CONTAINER;
            item.movable = false;
            item.color = 0;
        }
        world.entity_mut(existing).insert((
            NetworkSerial::new(serial),
            VendorShopContainer {
                vendor,
                layer: equip_layer,
            },
        ));
        return Some((existing, serial));
    }

    let container_name = if equip_layer == layer::SHOP_BUY {
        "Vendor Shop Buy"
    } else {
        "Vendor Shop Buy Restock"
    };
    let entity = world
        .spawn((
            Item {
                item_id: ITEM_ID_VENDOR_SHOP_CONTAINER,
                amount: 1,
                weight: 0,
                movable: false,
                name: container_name.to_string(),
                ..Item::default()
            },
            Container {
                items: Vec::new(),
                max_items: u16::MAX,
                max_weight: u16::MAX,
                current_weight: 0,
                is_locked: false,
            },
            ItemLocation::Equipped {
                owner: vendor,
                layer: equip_layer,
            },
            VendorShopContainer {
                vendor,
                layer: equip_layer,
            },
        ))
        .id();

    let Some(serial) = ensure_registered_item_serial(world, entity) else {
        world.despawn(entity);
        return None;
    };
    world.entity_mut(entity).insert(NetworkSerial::new(serial));
    Some((entity, serial))
}

fn find_existing_buy_item_in_container(
    world: &World,
    vendor: Entity,
    container_entity: Entity,
    equip_layer: u8,
    spec: ShopBuyItemSpec,
    excluded: &HashSet<Entity>,
) -> Option<Entity> {
    let container = world.get::<Container>(container_entity)?;
    container.items.iter().copied().find(|&item_entity| {
        if excluded.contains(&item_entity) || world.get_entity(item_entity).is_err() {
            return false;
        }
        let Some(item) = world.get::<Item>(item_entity) else {
            return false;
        };
        if let Some(link) = world.get::<VendorBuyItem>(item_entity) {
            return link.vendor == vendor
                && link.container == container_entity
                && link.layer == equip_layer
                && link.catalog_serial == spec.catalog_serial;
        }
        item.item_id == spec.item_id
    })
}

fn recipe_item_type_to_id(system_key: &str, item_type: &str) -> Option<u16> {
    match system_key {
        "blacksmithy" => match item_type {
            "dagger" => Some(0x0F52),
            "katana" => Some(0x13FF),
            "broadsword" => Some(0x0F5E),
            "longsword" => Some(0x0F61),
            "halberd" => Some(0x143E),
            "war_mace" => Some(0x1407),
            "kryss" => Some(0x1401),
            "buckler" => Some(0x1B73),
            "metal_shield" => Some(0x1B7B),
            "heater_shield" => Some(0x1B76),
            "ringmail_gloves" => Some(0x13EB),
            "ringmail_tunic" => Some(0x13EC),
            "chainmail_leggings" => Some(0x13BE),
            "chainmail_tunic" => Some(0x13BF),
            "plate_helm" => Some(0x1412),
            "platemail_gorget" => Some(0x1413),
            "platemail_arms" => Some(0x1410),
            "platemail_gloves" => Some(0x1414),
            "platemail_legs" => Some(0x1411),
            "platemail_tunic" | "plate_chest" => Some(0x1415),
            "dragon_scale_tunic" => Some(0x2641),
            "dragon_scale_gloves" => Some(0x2643),
            "dragon_scale_arms" => Some(0x2657),
            "dragon_scale_legs" => Some(0x2647),
            "dragon_scale_helm" => Some(0x2645),
            "no_dachi" => Some(0x27A2),
            "tessen" => Some(0x27A3),
            "wakizashi" => Some(0x27A4),
            "lajatang" => Some(0x27A7),
            "bokuto" => Some(0x27A8),
            "daisho" => Some(0x27A9),
            "tekagi" => Some(0x27AB),
            "kama" => Some(0x27AD),
            "sai" => Some(0x27AF),
            _ => crate::core::crafting_ecs::default_crafting_item_id(item_type),
        },
        "carpentry" => match item_type {
            "wooden_shield" => Some(0x1B7A),
            "shepherds_crook" => Some(0x0E81),
            "quarter_staff" => Some(0x0E89),
            "gnarled_staff" => Some(0x13F8),
            "gargish_gnarled_staff" => Some(0x48B8),
            _ => None,
        },
        "tailoring" => {
            let spec = crate::core::ecs::systems::tailoring::resolve_tailoring_item_spec(item_type, 1);
            if spec.item_id == 0x1EFD && item_type != "fancy_shirt" {
                None
            } else {
                Some(spec.item_id)
            }
        }
        "tinkering" => {
            crate::core::ecs::systems::tinkering::tinkering_item_spec(item_type).map(|s| s.item_id)
        }
        "bowcraft" => match item_type {
            // ML 正規 gfx（ServUO ElvenCompositeLongbow.cs base(0x2D1E)；UO Tavern；bulk_orders.toml:496 一致）
            "elven_composite_longbow" => Some(0x2D1E),
            // ML 正規 gfx（ServUO MagicalShortbow.cs base(0x2D2B)，Flipable(0x2D2B, 0x2D1F)；0x2D1F 係同物反面，不採用）
            "magical_shortbow" => Some(0x2D2B),
            _ => None,
        },
        "masonry" => crate::core::ecs::systems::stone_glass::resolve_masonry_item_id(item_type),
        "glassblowing" => {
            crate::core::ecs::systems::stone_glass::resolve_glassblowing_item_id(item_type)
        }
        _ => None,
    }
}

fn recipe_durability_map() -> &'static HashMap<u16, u16> {
    static MAP: std::sync::OnceLock<HashMap<u16, u16>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let sources = [
            include_str!("../../../../data/crafting/blacksmithy.toml"),
            include_str!("../../../../data/crafting/tinkering.toml"),
            include_str!("../../../../data/crafting/carpentry.toml"),
            include_str!("../../../../data/crafting/tailoring.toml"),
        ];
        let mut map = HashMap::new();
        for toml_str in sources {
            if let Ok(def) = toml::from_str::<crate::core::crafting::CraftSystemDef>(toml_str) {
                for cat in &def.categories {
                    for recipe in &cat.recipes {
                        if let Some(dur) = recipe.base_durability
                            && dur > 0
                            && let Some(item_id) =
                                recipe_item_type_to_id(&def.system_key, &recipe.item_type)
                        {
                            let val = u16::try_from(dur).unwrap_or(u16::MAX);
                            map.entry(item_id).or_insert(val);
                        }
                    }
                }
            }
        }
        map
    })
}

fn is_wearable_durability_fallback(item_id: u16) -> bool {
    if crate::core::item_network::infer_equip_layer(item_id).is_some()
        && item_id != crate::core::item_network::ITEM_ID_SPELLBOOK
    {
        return true;
    }
    matches!(
        item_id,
        0x0F51 | 0x0F52 | 0x1400..=0x1403 | 0x0F62 | 0x0F63
        | 0x0F5C | 0x0F5D | 0x13B4 | 0x1406 | 0x1407 | 0x1438..=0x143D
        | 0x0DF0 | 0x0DF1 | 0x0E89 | 0x0E8A | 0x13F8 | 0x13F9
        | 0x13B1 | 0x13B2 | 0x0F4F | 0x0F50 | 0x13FC | 0x13FD | 0x26C2 | 0x26C3
        | 0x27AE
        | 0x1B72..=0x1B7B | 0x1BC3..=0x1BC5
        | 0x0F43..=0x0F4E | 0x0F5E..=0x0F61 | 0x13AF..=0x13B0
        | 0x13B5..=0x13BA | 0x13FE..=0x13FF | 0x143E..=0x1443
        | 0x26BA..=0x26C1 | 0x26CE..=0x26D0
        | 0x13BB..=0x13EB | 0x1408..=0x141A | 0x144E..=0x1452
    )
}

/// 依製作配方 `base_durability` 與類別兜底規則解析物品的預設最大耐久度（`0` 表示無耐久屬性）。
pub fn resolve_item_max_durability(item_id: u16) -> u16 {
    if crate::core::item_network::is_clothing_or_cosmetic_item_id(item_id) {
        return 0;
    }
    if let Some(&dur) = recipe_durability_map().get(&item_id) {
        return dur;
    }
    if is_carpentry_tool_item_id(item_id) || is_tinker_tools_item_id(item_id) {
        // 依 data/crafting/tinkering.toml（saw / tinker_tools）配方 base_durability = 50
        return 50;
    }
    if is_wearable_durability_fallback(item_id) {
        // [待確認規格] 無配方穿戴裝備預設耐久
        return 100;
    }
    0
}

fn populate_shop_container_items(
    world: &mut World,
    vendor: Entity,
    container_entity: Entity,
    equip_layer: u8,
    specs: &[ShopBuyItemSpec],
) {
    let mut ordered_items = Vec::with_capacity(specs.len());
    let mut matched = HashSet::with_capacity(specs.len());
    for (item_idx, &spec) in specs.iter().enumerate() {
        let (x, y) = vendor_shop_item_coords(item_idx);
        if let Some(existing) = find_existing_buy_item_in_container(
            world,
            vendor,
            container_entity,
            equip_layer,
            spec,
            &matched,
        ) {
            let Some(serial) = ensure_registered_item_serial(world, existing) else {
                continue;
            };
            if let Some(mut item) = world.get_mut::<Item>(existing) {
                item.item_id = spec.item_id;
                item.amount = spec.amount;
                item.weight = spec.weight;
                item.value = spec.price;
                item.color = spec.hue;
                item.movable = false;
                let max_durability = resolve_item_max_durability(spec.item_id);
                if max_durability > 0 {
                    item.durability = max_durability;
                    item.max_durability = max_durability;
                }
            }
            world.entity_mut(existing).insert((
                NetworkSerial::new(serial),
                ContainerPosition { x, y },
                VendorBuyItem {
                    vendor,
                    container: container_entity,
                    layer: equip_layer,
                    price: spec.price,
                    hue: spec.hue,
                    catalog_serial: spec.catalog_serial,
                },
            ));
            crate::core::item_network::attach_equipment_stats_if_missing(
                world,
                existing,
                spec.item_id,
                None,
            );
            matched.insert(existing);
            ordered_items.push(existing);
            continue;
        }

        let spawned_item = Item {
            item_id: spec.item_id,
            amount: spec.amount,
            weight: spec.weight,
            value: spec.price,
            color: spec.hue,
            movable: false,
            name: format!("item_0x{:04X}", spec.item_id),
            ..Item::default()
        };

        let item_entity = world
            .spawn((
                spawned_item,
                ContainerPosition { x, y },
                VendorBuyItem {
                    vendor,
                    container: container_entity,
                    layer: equip_layer,
                    price: spec.price,
                    hue: spec.hue,
                    catalog_serial: spec.catalog_serial,
                },
            ))
            .id();
        crate::core::item_network::sync_item_entity_defaults(world, item_entity, None);

        let Some(serial) = ensure_registered_item_serial(world, item_entity) else {
            world.despawn(item_entity);
            continue;
        };
        world
            .entity_mut(item_entity)
            .insert(NetworkSerial::new(serial));
        crate::core::item_network::attach_equipment_stats_if_missing(
            world,
            item_entity,
            spec.item_id,
            None,
        );
        matched.insert(item_entity);
        ordered_items.push(item_entity);
    }

    // 清除已不在當前有效 specs 內的遺留商品實體與序號，避免售罄／下架造成孤兒與序號洩漏
    let existing_items = world
        .get::<Container>(container_entity)
        .map(|container| container.items.clone())
        .unwrap_or_default();
    let mut stale_items: Vec<Entity> = Vec::new();
    for item_ent in existing_items {
        if !matched.contains(&item_ent) && !stale_items.contains(&item_ent) {
            stale_items.push(item_ent);
        }
    }
    let orphan_buy_items: Vec<Entity> = {
        let mut query = world.query::<(Entity, &VendorBuyItem)>();
        query
            .iter(world)
            .filter_map(|(entity, link)| {
                (link.vendor == vendor
                    && link.container == container_entity
                    && link.layer == equip_layer
                    && !matched.contains(&entity))
                .then_some(entity)
            })
            .collect()
    };
    for item_ent in orphan_buy_items {
        if !stale_items.contains(&item_ent) {
            stale_items.push(item_ent);
        }
    }
    for stale_ent in stale_items {
        let _ = despawn_shop_entity_and_unregister(world, stale_ent);
    }

    let total_weight: u16 = ordered_items.iter().fold(0u16, |acc, &ent| {
        let w = world.get::<Item>(ent).map_or(0, |item| item.weight);
        acc.saturating_add(w)
    });
    if let Some(mut container) = world.get_mut::<Container>(container_entity) {
        container.items = ordered_items;
        container.current_weight = total_weight;
    }
}

/// 商人商店購買層級容器、商品與玩家同步狀態清理報告（E3A2b）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VendorShopCleanupReport {
    pub containers_removed: usize,
    pub items_removed: usize,
    pub serials_unregistered: usize,
    pub sync_states_cleared: usize,
}

fn despawn_shop_entity_and_unregister(world: &mut World, entity: Entity) -> (bool, usize) {
    if matches!(
        world.get::<ItemLocation>(entity),
        Some(ItemLocation::Ground)
    ) {
        return (false, 0);
    }
    let serial_hint = world.get::<NetworkSerial>(entity).map(|ns| ns.serial);
    let mut unregistered = 0usize;
    if let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>() {
        if mapping.unregister_entity(entity).is_some() {
            unregistered += 1;
        }
        if let Some(serial) = serial_hint
            && mapping.get_entity(serial) == Some(entity)
            && mapping.unregister_serial(serial).is_some()
        {
            unregistered += 1;
        }
    }
    let despawned = world.entities().contains(entity) && world.despawn(entity);
    (despawned, unregistered)
}

/// 清理指定商人名下的 Layer `0x1A`／`0x1B` 購買容器、商品實體、序號映射及所有玩家會話同步記錄。
///
/// 即使 `vendor` 已被先行 `despawn`，仍可透過 `VendorShopContainer`、`ItemLocation::Equipped`
/// 與 `VendorBuyItem` 掃描清理所有殘留孤兒與序列號映射，確保無孤兒與序號洩漏。
pub fn cleanup_vendor_shop_containers(
    world: &mut World,
    vendor: Entity,
) -> VendorShopCleanupReport {
    let mut report = VendorShopCleanupReport::default();
    let mut container_entities: Vec<Entity> = Vec::new();
    let mut hint_serials: Vec<u32> = Vec::new();

    if let Ok(mut vendor_mut) = world.get_entity_mut(vendor)
        && let Some(links) = vendor_mut.take::<VendorShopContainers>()
    {
        for (c_ent, c_serial) in [
            (links.shop_buy_container, links.shop_buy_serial),
            (links.shop_buy_restock_container, links.shop_buy_restock_serial),
        ] {
            if !container_entities.contains(&c_ent) {
                container_entities.push(c_ent);
            }
            if c_serial != 0 && !hint_serials.contains(&c_serial) {
                hint_serials.push(c_serial);
            }
        }
    }

    let tagged_containers: Vec<Entity> = {
        let mut query = world.query::<(Entity, &VendorShopContainer)>();
        query
            .iter(world)
            .filter_map(|(entity, link)| (link.vendor == vendor).then_some(entity))
            .collect()
    };
    for c_ent in tagged_containers {
        if !container_entities.contains(&c_ent) {
            container_entities.push(c_ent);
        }
    }

    let equipped_containers: Vec<Entity> = {
        let mut query = world.query::<(Entity, &ItemLocation)>();
        query
            .iter(world)
            .filter_map(|(entity, location)| match *location {
                ItemLocation::Equipped { owner, layer: eq_layer }
                    if owner == vendor
                        && (eq_layer == layer::SHOP_BUY || eq_layer == layer::SHOP_BUY_RESTOCK) =>
                {
                    Some(entity)
                }
                _ => None,
            })
            .collect()
    };
    for c_ent in equipped_containers {
        if !container_entities.contains(&c_ent) {
            container_entities.push(c_ent);
        }
    }

    let mut item_entities: Vec<Entity> = Vec::new();
    for &c_ent in &container_entities {
        if let Some(container) = world.get::<Container>(c_ent) {
            for &item_ent in &container.items {
                if !container_entities.contains(&item_ent) && !item_entities.contains(&item_ent) {
                    item_entities.push(item_ent);
                }
            }
        }
    }
    let orphan_buy_items: Vec<Entity> = {
        let mut query = world.query::<(Entity, &VendorBuyItem)>();
        query
            .iter(world)
            .filter_map(|(entity, link)| {
                (link.vendor == vendor || container_entities.contains(&link.container))
                    .then_some(entity)
            })
            .collect()
    };
    for item_ent in orphan_buy_items {
        if !container_entities.contains(&item_ent) && !item_entities.contains(&item_ent) {
            item_entities.push(item_ent);
        }
    }

    let mut removed_entities: HashSet<Entity> = HashSet::new();
    for item_ent in item_entities {
        if let Some(ns) = world.get::<NetworkSerial>(item_ent)
            && ns.serial != 0
            && !hint_serials.contains(&ns.serial)
        {
            hint_serials.push(ns.serial);
        }
        let (despawned, unreg) = despawn_shop_entity_and_unregister(world, item_ent);
        if despawned {
            report.items_removed += 1;
        }
        report.serials_unregistered += unreg;
        removed_entities.insert(item_ent);
    }

    for c_ent in container_entities {
        if let Some(ns) = world.get::<NetworkSerial>(c_ent)
            && ns.serial != 0
            && !hint_serials.contains(&ns.serial)
        {
            hint_serials.push(ns.serial);
        }
        let (despawned, unreg) = despawn_shop_entity_and_unregister(world, c_ent);
        if despawned {
            report.containers_removed += 1;
        }
        report.serials_unregistered += unreg;
        removed_entities.insert(c_ent);
    }

    if !hint_serials.is_empty() {
        let stale_serials: Vec<u32> = world
            .get_resource::<EntityMappingManager>()
            .map(|mapping| {
                hint_serials
                    .into_iter()
                    .filter(|&serial| {
                        mapping.get_entity(serial).is_some_and(|mapped| {
                            removed_entities.contains(&mapped)
                                || !world.entities().contains(mapped)
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !stale_serials.is_empty()
            && let Some(mut mapping) = world.get_resource_mut::<EntityMappingManager>()
        {
            for serial in stale_serials {
                if mapping.unregister_serial(serial).is_some() {
                    report.serials_unregistered += 1;
                }
            }
        }
    }

    let player_entities: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, With<VendorShopSyncState>>();
        query.iter(world).collect()
    };
    for player_ent in player_entities {
        let live_vendors: Vec<Entity> = world
            .get::<VendorShopSyncState>(player_ent)
            .map(|state| {
                state
                    .vendors
                    .keys()
                    .copied()
                    .filter(|&v| v != vendor && !world.entities().contains(v))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(mut state) = world.get_mut::<VendorShopSyncState>(player_ent) {
            if state.vendors.remove(&vendor).is_some() {
                report.sync_states_cleared += 1;
            }
            for dead_vendor in live_vendors {
                if state.vendors.remove(&dead_vendor).is_some() {
                    report.sync_states_cleared += 1;
                }
            }
        }
    }

    report
}

fn validate_single_shop_layer_complete(
    world: &World,
    vendor: Entity,
    inventory: &VendorInventoryComponent,
    equip_layer: u8,
    container_entity: Entity,
    container_serial: u32,
    seen_serials: &mut HashSet<u32>,
) -> bool {
    if container_serial == 0 || !seen_serials.insert(container_serial) {
        return false;
    }
    if !is_valid_shop_container_entity(world, vendor, equip_layer, container_entity) {
        return false;
    }
    let Some(item) = world.get::<Item>(container_entity) else {
        return false;
    };
    if item.item_id != ITEM_ID_VENDOR_SHOP_CONTAINER {
        return false;
    }
    if world.get::<VendorShopContainer>(container_entity)
        != Some(&VendorShopContainer {
            vendor,
            layer: equip_layer,
        })
    {
        return false;
    }
    let Some(mapping) = world.get_resource::<EntityMappingManager>() else {
        return false;
    };
    if mapping.get_serial(container_entity) != Some(container_serial)
        || mapping.get_entity(container_serial) != Some(container_entity)
    {
        return false;
    }

    let specs = build_shop_layer_item_specs(inventory, equip_layer);
    let active_items = collect_active_shop_layer_items(world, vendor, equip_layer);
    if active_items.len() != specs.len() {
        return false;
    }

    let mut prev_x: Option<u16> = None;
    for (item_ent, spec) in active_items.iter().copied().zip(specs.iter().copied()) {
        let Some(item_comp) = world.get::<Item>(item_ent) else {
            return false;
        };
        if item_comp.item_id != spec.item_id || item_comp.amount != spec.amount {
            return false;
        }
        let Some(buy_link) = world.get::<VendorBuyItem>(item_ent) else {
            return false;
        };
        if buy_link.vendor != vendor
            || buy_link.container != container_entity
            || buy_link.layer != equip_layer
            || buy_link.catalog_serial != spec.catalog_serial
            || buy_link.price != spec.price
        {
            return false;
        }
        let Some(pos) = world.get::<ContainerPosition>(item_ent) else {
            return false;
        };
        if let Some(px) = prev_x
            && pos.x <= px
        {
            return false;
        }
        prev_x = Some(pos.x);

        let Some(item_serial) = mapping.get_serial(item_ent) else {
            return false;
        };
        if !is_valid_item_serial(item_serial)
            || mapping.get_entity(item_serial) != Some(item_ent)
            || !seen_serials.insert(item_serial)
        {
            return false;
        }
    }

    true
}

/// 唯讀驗證指定商人之 Layer `0x1A` 與 `0x1B` 容器、商品實體與序列號是否完整就緒（不自動重建）。
pub fn is_vendor_shop_layers_complete(world: &World, vendor: Entity) -> bool {
    if world.get_entity(vendor).is_err() || !can_mount_vendor_inventory(world, vendor) {
        return false;
    }
    let Some(inventory) = world.get::<VendorInventoryComponent>(vendor) else {
        return false;
    };
    let Some(links) = world.get::<VendorShopContainers>(vendor) else {
        return false;
    };
    if links.shop_buy_container == links.shop_buy_restock_container {
        return false;
    }
    let mut seen_serials = HashSet::new();
    validate_single_shop_layer_complete(
        world,
        vendor,
        inventory,
        layer::SHOP_BUY,
        links.shop_buy_container,
        links.shop_buy_serial,
        &mut seen_serials,
    ) && validate_single_shop_layer_complete(
        world,
        vendor,
        inventory,
        layer::SHOP_BUY_RESTOCK,
        links.shop_buy_restock_container,
        links.shop_buy_restock_serial,
        &mut seen_serials,
    )
}

/// 依當前販售清單順序擷取商人指定購買層（`0x1A`／`0x1B`）之有效商品實體。
///
/// 保證回傳順序與 [`build_shop_layer_item_specs`]（以及 `0x1A` 對應 [`build_buy_list`]／未來 E3B `0x74`）一致，
/// 不會誤納尚未清理的已售罄遺留實體。
pub fn collect_active_shop_layer_items(
    world: &World,
    vendor: Entity,
    equip_layer: u8,
) -> Vec<Entity> {
    let Some(links) = world.get::<VendorShopContainers>(vendor) else {
        return Vec::new();
    };
    let Some(inventory) = world.get::<VendorInventoryComponent>(vendor) else {
        return Vec::new();
    };
    let container_entity = match equip_layer {
        layer::SHOP_BUY => links.shop_buy_container,
        layer::SHOP_BUY_RESTOCK => links.shop_buy_restock_container,
        _ => return Vec::new(),
    };
    let specs = build_shop_layer_item_specs(inventory, equip_layer);
    let mut active = Vec::with_capacity(specs.len());
    let mut matched = HashSet::with_capacity(specs.len());
    for spec in specs {
        if let Some(entity) = find_existing_buy_item_in_container(
            world,
            vendor,
            container_entity,
            equip_layer,
            spec,
            &matched,
        ) {
            matched.insert(entity);
            active.push(entity);
        }
    }
    active
}

/// 將客戶端 0x3B 帶來的商店容器物品序列號，映射回商人販售目錄序列號
/// （`VendorBuyItem::catalog_serial`）。ClassicUO 送出的是容器內實體序列號，非目錄序列號。
pub fn catalog_serial_for_shop_item(
    world: &World,
    vendor: Entity,
    item_serial: u32,
) -> Option<u32> {
    let entity = world
        .get_resource::<EntityMappingManager>()?
        .get_entity(item_serial)?;
    let link = world.get::<VendorBuyItem>(entity)?;
    (link.vendor == vendor).then_some(link.catalog_serial)
}

/// 冪等確保合格商人擁有 Layer `0x1A` (`SHOP_BUY`) 與 Layer `0x1B` (`SHOP_BUY_RESTOCK`)
/// 兩個真實容器實體及對應可購買商品實體（純 ECS 建立與註冊，不下發網路封包）。
pub fn ensure_vendor_shop_containers(
    world: &mut World,
    vendor: Entity,
) -> Option<VendorShopContainers> {
    if world.get_entity(vendor).is_err() || !can_mount_vendor_inventory(world, vendor) {
        cleanup_vendor_shop_containers(world, vendor);
        return None;
    }
    if world.get_resource::<EntityMappingManager>().is_none() {
        return None;
    }
    let Some(inventory) = world.get::<VendorInventoryComponent>(vendor).cloned() else {
        cleanup_vendor_shop_containers(world, vendor);
        return None;
    };

    let had_existing_buy = find_existing_shop_container(world, vendor, layer::SHOP_BUY).is_some();
    let (shop_buy_container, shop_buy_serial) =
        ensure_shop_layer_container(world, vendor, layer::SHOP_BUY)?;
    let Some((shop_buy_restock_container, shop_buy_restock_serial)) =
        ensure_shop_layer_container(world, vendor, layer::SHOP_BUY_RESTOCK)
    else {
        if !had_existing_buy {
            let _ = despawn_shop_entity_and_unregister(world, shop_buy_container);
        }
        return None;
    };

    let buy_specs = build_shop_layer_item_specs(&inventory, layer::SHOP_BUY);
    let restock_specs = build_shop_layer_item_specs(&inventory, layer::SHOP_BUY_RESTOCK);
    populate_shop_container_items(world, vendor, shop_buy_container, layer::SHOP_BUY, &buy_specs);
    populate_shop_container_items(
        world,
        vendor,
        shop_buy_restock_container,
        layer::SHOP_BUY_RESTOCK,
        &restock_specs,
    );

    let links = VendorShopContainers {
        shop_buy_container,
        shop_buy_serial,
        shop_buy_restock_container,
        shop_buy_restock_serial,
    };
    world.entity_mut(vendor).insert(links);
    Some(links)
}

/// 冪等為世界中所有合格商人建立／補齊 Layer `0x1A` 與 `0x1B` 商店購買容器與商品實體，回傳合格且已完成建立的商人數量。
pub fn ensure_all_vendor_shop_containers(world: &mut World) -> usize {
    if world.get_resource::<EntityMappingManager>().is_none() {
        return 0;
    }
    let vendors: Vec<Entity> = {
        let mut query = world.query_filtered::<Entity, With<VendorInventoryComponent>>();
        query.iter(world).collect()
    };
    let mut ready_count = 0;
    for vendor in vendors {
        if ensure_vendor_shop_containers(world, vendor).is_some() {
            ready_count += 1;
        }
    }
    ready_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy_ecs::world::World;

    use crate::core::ecs::components::Player;

    fn make_world() -> World {
        World::new()
    }

    fn spawn_gold(world: &mut World, owner: Entity, amount: u16) -> Entity {
        world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount,
                    weight: amount,
                    stackable: true,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner },
            ))
            .id()
    }

    fn player_with_backpack(world: &mut World) -> (Entity, Entity) {
        let player = world.spawn(Player::default()).id();
        let bp = world
            .spawn((
                Container {
                    items: Vec::new(),
                    max_items: u16::MAX,
                    max_weight: u16::MAX,
                    current_weight: 0,
                    is_locked: false,
                },
                ItemLocation::Ground,
            ))
            .id();
        world.entity_mut(player).insert(PlayerEquipment {
            backpack_entity: Some(bp),
            backpack_serial: 0,
            layers: Vec::new(),
        });
        (player, bp)
    }

    fn add_gold_to_container(world: &mut World, container: Entity, owner: Entity, amount: u16) {
        let g = spawn_gold(world, owner, amount);
        world.get_mut::<Container>(container).unwrap().items.push(g);
    }

    #[test]
    fn test_deduct_gold_from_carried_only() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 100);
        assert_eq!(player_carried_gold(&world, player), 100);

        let res = deduct_gold(&mut world, player, 0, 30);
        assert_eq!(res, Ok(30));
        assert_eq!(player_carried_gold(&world, player), 70);
    }

    #[test]
    fn test_deduct_gold_carry_and_bank() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 30);
        let bank_cont = world
            .spawn((
                Container {
                    items: Vec::new(),
                    max_items: u16::MAX,
                    max_weight: u16::MAX,
                    current_weight: 0,
                    is_locked: false,
                },
                ItemLocation::Ground,
            ))
            .id();
        add_gold_to_container(&mut world, bank_cont, player, 100);
        world.entity_mut(player).insert(BankBox {
            container: bank_cont,
            serial: 0,
        });

        // 支付 80：隨身 30 + 銀行 50
        let res = deduct_gold(&mut world, player, 0, 80);
        assert_eq!(res, Ok(80));
        assert_eq!(player_carried_gold(&world, player), 0);
        assert_eq!(bank_box_gold(&world, player), 50);
    }

    #[test]
    fn test_deduct_gold_insufficient_rolls_back_carried() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 10);
        assert_eq!(player_carried_gold(&world, player), 10);

        // 欲支付 50，總資產只有 10，應失敗並將隨身扣款退回
        let res = deduct_gold(&mut world, player, 0, 50);
        assert_eq!(res, Err(VendorError::InsufficientFunds));
        assert_eq!(player_carried_gold(&world, player), 10);
    }

    #[test]
    fn test_settle_purchase_success() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 100);

        let mut inventory = VendorInventoryComponent::default();
        inventory.for_sale.push(VendorListEntry {
            item_serial: 1,
            item_id: 0x1234,
            amount: 5,
            weight: 2,
            price: 10,
        });

        let res = settle_purchase(&mut world, player, 0, &mut inventory, 1, 2);
        assert!(matches!(
            res,
            Ok(VendorOutcome::Purchased {
                total_price: 20,
                ..
            })
        ));
        // 金幣 100 -> 80
        assert_eq!(player_carried_gold(&world, player), 80);
        // 商人庫存減少
        assert_eq!(inventory.for_sale[0].amount, 3);
        // 物品發放到背包
        let container = world.get::<Container>(bp).unwrap();
        assert_eq!(container.items.len(), 2); // 金幣堆疊 + 新物品
    }

    #[test]
    fn test_settle_purchase_overweight_refunds() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        // 背包負重上限設為 0，無法放入任何重量物品
        world.get_mut::<Container>(bp).unwrap().max_weight = 0;
        add_gold_to_container(&mut world, bp, player, 100);

        let mut inventory = VendorInventoryComponent::default();
        inventory.for_sale.push(VendorListEntry {
            item_serial: 2,
            item_id: 0x5678,
            amount: 1,
            weight: 10,
            price: 30,
        });

        let res = settle_purchase(&mut world, player, 0, &mut inventory, 2, 1);
        assert_eq!(res, Err(VendorError::PlayerOverweight));
        // 扣款應被退回
        assert_eq!(player_carried_gold(&world, player), 100);
    }

    #[test]
    fn test_settle_purchase_insufficient_funds() {
        let mut world = make_world();
        let (player, _bp) = player_with_backpack(&mut world);
        // 無金幣
        let mut inventory = VendorInventoryComponent::default();
        inventory.for_sale.push(VendorListEntry {
            item_serial: 3,
            item_id: 0x9ABC,
            amount: 1,
            weight: 1,
            price: 1000,
        });

        let res = settle_purchase(&mut world, player, 0, &mut inventory, 3, 1);
        assert_eq!(res, Err(VendorError::InsufficientFunds));
    }

    #[test]
    fn test_settle_sale_success() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        // 玩家背包中有一疊 5 的可出售物品
        let item = world
            .spawn((
                Item {
                    item_id: 0x1234,
                    amount: 5,
                    weight: 2,
                    name: "Ore".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world.get_mut::<Container>(bp).unwrap().items.push(item);

        let res = settle_sale(&mut world, player, 0, item, 3, 10);
        assert!(matches!(
            res,
            Ok(VendorOutcome::Sold {
                total_price: 30,
                ..
            })
        ));
        // 玩家獲得 30 金幣
        assert_eq!(player_carried_gold(&world, player), 30);
        // 物品剩餘 2
        let container = world.get::<Container>(bp).unwrap();
        assert!(container.items.iter().any(|&e| e == item));
        let remaining = world.get::<Item>(item).unwrap();
        assert_eq!(remaining.amount, 2);
    }

    #[test]
    fn test_calculate_sale_price_saturating() {
        assert_eq!(calculate_sale_price(100, 20), 120);
        assert_eq!(calculate_sale_price(100, 0), 100);
        // 極大標價飽和而不 panic
        assert_eq!(
            calculate_sale_price(u32::MAX, 1000),
            u32::try_from(u64::from(u32::MAX) * 1100 / 100).unwrap_or(u32::MAX)
        );
    }

    #[test]
    fn test_load_preset_and_query_prices_and_stock() {
        let vendor = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load cleanly");

        // Dagger (0x0F51): base_price=21, initial=15, max=20, buy_back=10
        assert_eq!(vendor.query_buy_price(0x0F51), Some(21));
        assert_eq!(vendor.query_sell_price(0x0F51), Some(10));
        assert_eq!(vendor.query_stock(0x0F51), Some((15, 20)));

        // Iron Ingot (0x1BF2): 僅收購不販售
        assert_eq!(vendor.query_buy_price(0x1BF2), None);
        assert_eq!(vendor.query_sell_price(0x1BF2), Some(4));
        assert_eq!(vendor.query_stock(0x1BF2), None);

        // 不存在的品項
        assert_eq!(vendor.query_buy_price(0xDEAD), None);
        assert_eq!(vendor.query_sell_price(0xDEAD), None);
        assert_eq!(vendor.query_stock(0xDEAD), None);
    }

    #[test]
    fn test_from_config_validates_bounds_and_prices() {
        let empty = VendorShopConfig {
            preset_name: "Empty".to_string(),
            restock_interval_secs: 60,
            for_sale: Vec::new(),
            buy_back: Vec::new(),
        };
        assert_eq!(
            VendorInventoryComponent::from_config(&empty).unwrap_err(),
            VendorConfigError::EmptyCatalog
        );

        let bad_stock = VendorShopConfig {
            preset_name: "BadStock".to_string(),
            restock_interval_secs: 60,
            for_sale: vec![VendorForSaleConfig {
                item_id: 0x0F51,
                weight: 1,
                base_price: 10,
                initial_stock: 15,
                max_stock: 10,
                markup_percent: 0,
            }],
            buy_back: Vec::new(),
        };
        assert_eq!(
            VendorInventoryComponent::from_config(&bad_stock).unwrap_err(),
            VendorConfigError::InvalidStockBounds {
                item_id: 0x0F51,
                initial: 15,
                max: 10,
            }
        );

        let zero_price = VendorShopConfig {
            preset_name: "ZeroPrice".to_string(),
            restock_interval_secs: 60,
            for_sale: Vec::new(),
            buy_back: vec![VendorBuyBackConfig {
                item_id: 0x0F51,
                unit_price: 0,
            }],
        };
        assert_eq!(
            VendorInventoryComponent::from_config(&zero_price).unwrap_err(),
            VendorConfigError::ZeroPrice { item_id: 0x0F51 }
        );
    }

    #[test]
    fn test_restock_system_restores_stock_to_max() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 500);

        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        inv.restock_interval_secs = 10;
        inv.restock_timer_secs = 1;

        let dagger_serial = inv.for_sale[0].item_serial;
        let res = settle_purchase(&mut world, player, 0, &mut inv, dagger_serial, 5);
        assert!(res.is_ok());
        assert_eq!(inv.query_stock(0x0F51), Some((10, 20)));

        let vendor_entity = world.spawn(inv).id();

        // 第一次 tick：timer 1 -> 0（尚未觸發補貨）
        vendor_restock_system(&mut world);
        let after_first = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .unwrap();
        assert_eq!(after_first.query_stock(0x0F51), Some((10, 20)));
        assert_eq!(after_first.restock_timer_secs, 0);

        // 第二次 tick：timer == 0，觸發補貨至 max_stock=20 並重設 timer=10
        vendor_restock_system(&mut world);
        let after_second = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .unwrap();
        assert_eq!(after_second.query_stock(0x0F51), Some((20, 20)));
        assert_eq!(after_second.restock_timer_secs, 10);
    }

    #[test]
    fn test_build_buy_list_filters_zero_stock_and_matches_inventory() {
        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        // 將第一筆庫存設為 0，模擬售罄品項
        let sold_out_serial = inv.for_sale[0].item_serial;
        inv.for_sale[0].amount = 0;

        let buy_list = build_buy_list(&inv);
        assert!(
            buy_list.iter().all(|e| e.item_serial != sold_out_serial),
            "已售罄品項不應出現在可購買清單中"
        );
        let expected_count = inv
            .for_sale
            .iter()
            .filter(|e| e.amount > 0 && e.price > 0)
            .count();
        assert_eq!(buy_list.len(), expected_count);
    }

    #[test]
    fn test_build_sell_list_matches_player_backpack_and_vendor_buy_prices() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());
        let (player, bp) = player_with_backpack(&mut world);

        let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        let buyable_id = inv.buy_prices[0].0;
        let buyable_price = inv.buy_prices[0].1;

        // 可售物品（有註冊序號）
        let sellable_item = world
            .spawn((
                Item {
                    item_id: buyable_id,
                    amount: 3,
                    weight: 6,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let sellable_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(sellable_item);
        world
            .get_mut::<Container>(bp)
            .unwrap()
            .items
            .push(sellable_item);

        // 商人不收購的物品
        let non_buyable_item = world
            .spawn((
                Item {
                    item_id: 0x9999,
                    amount: 1,
                    weight: 1,
                    name: "Trash".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .resource_mut::<EntityMappingManager>()
            .register_entity(non_buyable_item);
        world
            .get_mut::<Container>(bp)
            .unwrap()
            .items
            .push(non_buyable_item);

        // 未註冊序號的可售物品（應略過）
        let unregistered_item = world
            .spawn((
                Item {
                    item_id: buyable_id,
                    amount: 2,
                    weight: 4,
                    name: "Unregistered".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_mut::<Container>(bp)
            .unwrap()
            .items
            .push(unregistered_item);

        let sell_list = build_sell_list(&world, player, &inv);
        assert_eq!(sell_list.len(), 1);
        assert_eq!(
            sell_list[0],
            VendorListEntry {
                item_serial: sellable_serial,
                item_id: buyable_id,
                amount: 3,
                weight: 6,
                price: buyable_price,
            }
        );
    }

    #[test]
    fn test_build_sell_list_returns_empty_without_backpack() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());
        let player = world.spawn(Player::default()).id();
        let inv = VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
            .expect("Provisioner preset should load");

        assert!(build_sell_list(&world, player, &inv).is_empty());
    }

    #[test]
    fn test_settle_sale_to_vendor_updates_stock_and_gold() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());
        let (player, bp) = player_with_backpack(&mut world);

        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        // Dagger (0x0F51): initial=15, max=20, buy_back=10
        let dagger = world
            .spawn((
                Item {
                    item_id: 0x0F51,
                    amount: 2,
                    weight: 4,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        let dagger_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_entity(dagger);
        world.get_mut::<Container>(bp).unwrap().add_item(dagger, 4);

        let res = settle_sale_to_vendor(&mut world, player, 0, &mut inv, dagger, 2);
        assert_eq!(
            res,
            Ok(VendorOutcome::Sold {
                item_serial: dagger_serial,
                item_id: 0x0F51,
                amount: 2,
                total_price: 20,
            })
        );
        assert_eq!(player_carried_gold(&world, player), 20);
        assert_eq!(inv.query_stock(0x0F51), Some((17, 20)));
        assert!(!world.get::<Container>(bp).unwrap().items.contains(&dagger));
        assert!(world.get::<Item>(dagger).is_none());
    }

    #[test]
    fn test_settle_sale_to_vendor_rejects_unowned_non_buyback_and_zero_amount() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        let (other_player, other_bp) = player_with_backpack(&mut world);

        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");

        // 非持有物品（屬於其他玩家）
        let foreign_dagger = world
            .spawn((
                Item {
                    item_id: 0x0F51,
                    amount: 1,
                    weight: 2,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack {
                    owner: other_player,
                },
            ))
            .id();
        world
            .get_mut::<Container>(other_bp)
            .unwrap()
            .add_item(foreign_dagger, 2);
        assert_eq!(
            settle_sale_to_vendor(&mut world, player, 0, &mut inv, foreign_dagger, 1),
            Err(VendorError::ItemNotOwned)
        );

        // 非收購品項
        let trash = world
            .spawn((
                Item {
                    item_id: 0x9999,
                    amount: 1,
                    weight: 1,
                    name: "Trash".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world.get_mut::<Container>(bp).unwrap().add_item(trash, 1);
        assert_eq!(
            settle_sale_to_vendor(&mut world, player, 0, &mut inv, trash, 1),
            Err(VendorError::ItemNotForSale)
        );

        // 數量為 0
        let valid_dagger = world
            .spawn((
                Item {
                    item_id: 0x0F51,
                    amount: 2,
                    weight: 4,
                    name: "Dagger".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_mut::<Container>(bp)
            .unwrap()
            .add_item(valid_dagger, 4);
        assert_eq!(
            settle_sale_to_vendor(&mut world, player, 0, &mut inv, valid_dagger, 0),
            Err(VendorError::InvalidAmount)
        );
        assert_eq!(player_carried_gold(&world, player), 0);
        assert_eq!(inv.query_stock(0x0F51), Some((15, 20)));
    }

    #[test]
    fn test_deposit_carried_gold_u32_splits_large_payout() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        // 先放入一疊接近 u16::MAX 的金幣（重量設為 0 以驗證拆疊邏輯不受 u16 負重上限干擾）
        let existing = world
            .spawn((
                Item {
                    item_id: ITEM_ID_GOLD,
                    amount: 60_000,
                    weight: 0,
                    name: "Gold".to_string(),
                    ..Item::default()
                },
                ItemLocation::Backpack { owner: player },
            ))
            .id();
        world
            .get_mut::<Container>(bp)
            .unwrap()
            .add_item(existing, 0);

        deposit_carried_gold_u32(&mut world, player, 10_000).expect("大額金幣應可拆疊發放");
        assert_eq!(player_carried_gold(&world, player), 70_000);
        assert_eq!(world.get::<Container>(bp).unwrap().items.len(), 2);
    }

    #[test]
    fn test_vendor_change_gold_stackable() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);

        // 找零／賣出金幣走 deposit_carried_gold_u32 建立新堆疊
        deposit_carried_gold_u32(&mut world, player, 10).expect("金幣應可發放到背包");

        let gold = world
            .get::<Container>(bp)
            .and_then(|container| container.items.first().copied())
            .expect("背包應有找零金幣");
        let item = world.get::<Item>(gold).expect("金幣實體應有 Item");
        assert_eq!(item.item_id, ITEM_ID_GOLD);
        assert!(item.stackable, "找零金幣必須可堆疊");
    }

    #[test]
    fn test_settle_purchase_zero_amount_rejected_and_unchanged() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 100);

        let mut inventory = VendorInventoryComponent::default();
        inventory.for_sale.push(VendorListEntry {
            item_serial: 10,
            item_id: 0x0E21,
            amount: 5,
            weight: 1,
            price: 10,
        });

        let res = settle_purchase(&mut world, player, 0, &mut inventory, 10, 0);
        assert_eq!(res, Err(VendorError::InvalidAmount));
        assert_eq!(player_carried_gold(&world, player), 100);
        assert_eq!(inventory.for_sale[0].amount, 5);
        assert_eq!(world.get::<Container>(bp).unwrap().items.len(), 1);
    }

    #[test]
    fn test_settle_purchase_batch_success_and_atomic_rollbacks() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 100);

        let mut inventory = VendorInventoryComponent::default();
        inventory.for_sale.push(VendorListEntry {
            item_serial: 1,
            item_id: 0x0E21,
            amount: 5,
            weight: 1,
            price: 10,
        });
        inventory.for_sale.push(VendorListEntry {
            item_serial: 2,
            item_id: 0x0F51,
            amount: 3,
            weight: 2,
            price: 20,
        });

        // 1. 金額不足時整批回滾（第一筆不可部分成交）
        let err_funds = settle_purchase_batch(
            &mut world,
            player,
            0,
            &mut inventory,
            &[(1, 5), (2, 3)], // 50 + 60 = 110 > 100
        );
        assert_eq!(err_funds, Err(VendorError::InsufficientFunds));
        assert_eq!(player_carried_gold(&world, player), 100);
        assert_eq!(inventory.for_sale[0].amount, 5);
        assert_eq!(inventory.for_sale[1].amount, 3);
        assert_eq!(world.get::<Container>(bp).unwrap().items.len(), 1);

        // 2. 重複品項累計超過庫存時整批回滾
        let err_dup_stock =
            settle_purchase_batch(&mut world, player, 0, &mut inventory, &[(1, 3), (1, 3)]);
        assert_eq!(err_dup_stock, Err(VendorError::InsufficientStock));
        assert_eq!(player_carried_gold(&world, player), 100);
        assert_eq!(inventory.for_sale[0].amount, 5);

        // 3. 任一筆數量為零時整批回滾
        let err_zero =
            settle_purchase_batch(&mut world, player, 0, &mut inventory, &[(1, 2), (2, 0)]);
        assert_eq!(err_zero, Err(VendorError::InvalidAmount));
        assert_eq!(player_carried_gold(&world, player), 100);
        assert_eq!(inventory.for_sale[0].amount, 5);
        assert_eq!(inventory.for_sale[1].amount, 3);

        // 4. 全部合法且資金／庫存／負重充足時整批成交
        let ok = settle_purchase_batch(&mut world, player, 0, &mut inventory, &[(1, 2), (2, 2)])
            .expect("批次購買應成功");
        assert_eq!(ok.len(), 2);
        assert_eq!(player_carried_gold(&world, player), 40); // 100 - (20 + 40)
        assert_eq!(inventory.for_sale[0].amount, 3);
        assert_eq!(inventory.for_sale[1].amount, 1);
        assert_eq!(world.get::<Container>(bp).unwrap().items.len(), 3);
    }

    #[test]
    fn insert_vendor_inventory_attaches_non_empty_catalog() {
        let mut world = World::new();
        let mut entity_mut = world.spawn_empty();
        insert_vendor_inventory(&mut entity_mut, "Blacksmith Bob");
        let id = entity_mut.id();

        let inv = world
            .get::<VendorInventoryComponent>(id)
            .expect("應已插入 VendorInventoryComponent");
        assert!(!inv.for_sale.is_empty());
        assert!(!inv.buy_prices.is_empty());
    }

    #[test]
    fn for_npc_name_maps_chinese_blacksmith() {
        let blacksmith = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith 預設應可載入");
        let inv = VendorInventoryComponent::for_npc_name("鐵匠");
        assert_eq!(inv.for_sale, blacksmith.for_sale);
        assert_eq!(inv.buy_prices, blacksmith.buy_prices);
    }

    #[test]
    fn for_npc_name_maps_chinese_mage() {
        let mage =
            VendorInventoryComponent::load_preset(VendorPreset::Mage).expect("Mage 預設應可載入");
        let inv = VendorInventoryComponent::for_npc_name("法師公會供應商");
        assert_eq!(inv.for_sale, mage.for_sale);
        assert_eq!(inv.buy_prices, mage.buy_prices);
    }

    #[test]
    fn for_npc_name_maps_furtrader_to_provisioner() {
        let provisioner = VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
            .expect("Provisioner 預設應可載入");
        let inv = VendorInventoryComponent::for_npc_name("furtrader");
        assert!(!inv.for_sale.is_empty());
        assert_eq!(inv.for_sale, provisioner.for_sale);
        assert_eq!(inv.buy_prices, provisioner.buy_prices);
    }

    #[test]
    fn craftsman_presets_load_distinct_non_empty_catalogs() {
        let provisioner = VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
            .expect("Provisioner 預設應可載入");

        for (preset, npc_name) in [
            (VendorPreset::RealEstateBroker, "realestatebroker"),
            (VendorPreset::Shipwright, "shipwright"),
            (VendorPreset::Tailor, "tailor"),
            (VendorPreset::Cobbler, "cobbler"),
            (VendorPreset::Fisherman, "fisherman"),
            (VendorPreset::Cook, "cook"),
            (VendorPreset::Barkeeper, "barkeeper"),
            (VendorPreset::Waiter, "waiter"),
        ] {
            let expected = VendorInventoryComponent::load_preset(preset).expect("工匠預設應可載入");
            assert!(!expected.for_sale.is_empty());
            assert!(!expected.buy_prices.is_empty());
            assert_ne!(expected.for_sale, provisioner.for_sale);

            let mapped = VendorInventoryComponent::for_npc_name(npc_name);
            assert_eq!(mapped.for_sale, expected.for_sale);
            assert_eq!(mapped.buy_prices, expected.buy_prices);
        }

        // 新增三個工匠預設的販售與收購目錄必須彼此互異
        let cobbler = VendorInventoryComponent::load_preset(VendorPreset::Cobbler).unwrap();
        let fisherman = VendorInventoryComponent::load_preset(VendorPreset::Fisherman).unwrap();
        let cook = VendorInventoryComponent::load_preset(VendorPreset::Cook).unwrap();
        assert_ne!(cobbler.for_sale, fisherman.for_sale);
        assert_ne!(cobbler.for_sale, cook.for_sale);
        assert_ne!(fisherman.for_sale, cook.for_sale);
        assert_ne!(cobbler.buy_prices, fisherman.buy_prices);
        assert_ne!(cobbler.buy_prices, cook.buy_prices);
        assert_ne!(fisherman.buy_prices, cook.buy_prices);

        // 酒保與侍者的販售與收購目錄必須彼此互異，且與 Cook / Provisioner 互異
        let barkeeper = VendorInventoryComponent::load_preset(VendorPreset::Barkeeper).unwrap();
        let waiter = VendorInventoryComponent::load_preset(VendorPreset::Waiter).unwrap();
        assert_ne!(barkeeper.for_sale, waiter.for_sale);
        assert_ne!(barkeeper.buy_prices, waiter.buy_prices);
        assert_ne!(barkeeper.for_sale, cook.for_sale);
        assert_ne!(waiter.for_sale, cook.for_sale);
        assert_ne!(barkeeper.for_sale, provisioner.for_sale);
        assert_ne!(waiter.for_sale, provisioner.for_sale);

        // 驗證擴充後的酒館菜單數量與關鍵條目（含售價與約 50% 收購價）
        assert_eq!(barkeeper.for_sale.len(), 14);
        assert_eq!(barkeeper.buy_prices.len(), 14);
        assert_eq!(waiter.for_sale.len(), 16);
        assert_eq!(waiter.buy_prices.len(), 16);

        for (id, price, buy_back) in [
            (0x099F_u16, 7_u32, 3_u32),
            (0x099B, 12, 6),
            (0x09C8, 8, 4),
            (0x09EE, 5, 2),
            (0x1F9D, 7, 3),
            (0x097E, 10, 5),
        ] {
            assert!(
                barkeeper
                    .for_sale
                    .iter()
                    .any(|e| e.item_id == id && e.price == price),
                "Barkeeper 應販售 0x{id:04X} ({price} gp)"
            );
            assert!(
                barkeeper.buy_prices.contains(&(id, buy_back)),
                "Barkeeper 應收購 0x{id:04X} ({buy_back} gp)"
            );
        }

        for (id, price, buy_back) in [
            (0x09F2_u16, 12_u32, 6_u32),
            (0x09B7, 7, 3),
            (0x097B, 3, 1),
            (0x09B6, 5, 2),
            (0x09C9, 11, 5),
            (0x1604, 9, 4),
            (0x160C, 6, 3),
        ] {
            assert!(
                waiter
                    .for_sale
                    .iter()
                    .any(|e| e.item_id == id && e.price == price),
                "Waiter 應販售 0x{id:04X} ({price} gp)"
            );
            assert!(
                waiter.buy_prices.contains(&(id, buy_back)),
                "Waiter 應收購 0x{id:04X} ({buy_back} gp)"
            );
        }
    }

    #[test]
    fn vendor_name_rules_map_chinese_merchants_to_presets() {
        // 中文別名覆蓋遊戲資料中實際出現的三種商人名稱，
        // 且必須先命中較具體的詞（法師公會供應商 → Mage，不可落到鐵匠／法師之前）。
        for (name, expected) in [
            ("雜貨商", VendorPreset::Provisioner),
            ("鐵匠", VendorPreset::Blacksmith),
            ("法師公會供應商", VendorPreset::Mage),
            ("裁縫", VendorPreset::Tailor),
            ("weaver", VendorPreset::Tailor),
            ("造船師", VendorPreset::Shipwright),
            ("房地產仲介", VendorPreset::RealEstateBroker),
            ("鞋匠", VendorPreset::Cobbler),
            ("漁夫", VendorPreset::Fisherman),
            ("廚師", VendorPreset::Cook),
            ("barkeeper", VendorPreset::Barkeeper),
            ("酒保", VendorPreset::Barkeeper),
            ("waiter", VendorPreset::Waiter),
            ("侍者", VendorPreset::Waiter),
            ("alchemist", VendorPreset::Alchemist),
            ("煉金術師", VendorPreset::Alchemist),
            ("carpenter", VendorPreset::Carpenter),
            ("木匠", VendorPreset::Carpenter),
            ("jeweler", VendorPreset::Jeweler),
            ("珠寶商", VendorPreset::Jeweler),
            ("innkeeper", VendorPreset::Innkeeper),
            ("旅店老闆", VendorPreset::Innkeeper),
            ("baker", VendorPreset::Baker),
            ("麵包師", VendorPreset::Baker),
            ("butcher", VendorPreset::Butcher),
            ("屠夫", VendorPreset::Butcher),
            ("herbalist", VendorPreset::Herbalist),
            ("草藥商", VendorPreset::Herbalist),
            ("scribe", VendorPreset::Scribe),
            ("抄寫員", VendorPreset::Scribe),
            ("cartographer", VendorPreset::Cartographer),
            ("mapmaker", VendorPreset::Cartographer),
            ("製圖師", VendorPreset::Cartographer),
            ("stablemaster", VendorPreset::Stablemaster),
            ("馴獸師", VendorPreset::Stablemaster),
        ] {
            assert_eq!(
                preset_from_name(name),
                expected,
                "名稱「{name}」應映射到 {expected:?}"
            );
        }
    }

    #[test]
    fn vendor_name_rules_gate_tradeability_on_merchant_aliases_only() {
        // 只有真正商人別名才可交易；受雇魔法師／法師等泛用字不得讓 NPC 掛上商店。
        for name in [
            "雜貨商",
            "鐵匠",
            "法師公會供應商",
            "裁縫",
            "weaver",
            "造船師",
            "房地產仲介",
            "furtrader",
            "cobbler",
            "鞋匠",
            "fisherman",
            "漁夫",
            "cook",
            "廚師",
            "barkeeper",
            "酒保",
            "waiter",
            "侍者",
            "alchemist",
            "煉金術師",
            "carpenter",
            "木匠",
            "jeweler",
            "珠寶商",
            "innkeeper",
            "旅店老闆",
            "baker",
            "麵包師",
            "butcher",
            "屠夫",
            "herbalist",
            "草藥商",
            "scribe",
            "抄寫員",
            "cartographer",
            "mapmaker",
            "製圖師",
            "stablemaster",
            "馴獸師",
        ] {
            assert!(
                is_tradeable_vendor_name(name),
                "「{name}」應判定為可交易商人"
            );
        }
        for name in [
            "escortablemage",
            "hiremage",
            "magic",
            "blacksmithguildmaster",
            "tailorguildmaster",
            "merchantguildmaster",
            "fisherguildmaster",
            "barkeeperguildmaster",
            "waiterguildmaster",
            "alchemistguildmaster",
            "alchemisttrainer",
            "carpenterbanker",
            "stablemasterhealer",
            "gypsyanimaltrainer",
            "greengoblinalchemist",
            "Greengoblinalchemist",
            "greengoblin alchemist",
            "Green Goblin Alchemist",
            "camp",
            "gypsycamp",
            "evil",
            "evilmage",
            "Evil Mage",
            "escortable",
            "wandering",
            "wanderinghealer",
            "Wandering Healer",
            "banker",
            "healer",
            "trainer",
            "nonexistent",
        ] {
            assert!(
                !is_tradeable_vendor_name(name),
                "「{name}」不應判定為可交易商人"
            );
        }
        for name in ["banker", "銀行員", "healer", "治療師", "trainer", "訓練師", "stablemaster", "馴獸師"] {
            assert!(
                !name.to_ascii_lowercase().contains("camp")
                    && !name.to_ascii_lowercase().contains("evil")
                    && !name.to_ascii_lowercase().contains("escortable")
                    && !name.to_ascii_lowercase().contains("wandering"),
                "合法職業名稱「{name}」不應受誤判過濾詞影響"
            );
        }
        // 映射用的泛用字仍可推斷業別，只是不足以開店。
        assert_eq!(preset_from_name("escortablemage"), VendorPreset::Mage);
    }

    #[test]
    fn preset_from_str_name_accepts_canonical_and_alias() {
        // 休眠快照存的是 as_str() 標準字串；舊快照或外部 hint 可能存別名／中文，兩者都要能解析。
        for preset in [
            VendorPreset::Provisioner,
            VendorPreset::Blacksmith,
            VendorPreset::Mage,
            VendorPreset::Healer,
            VendorPreset::RealEstateBroker,
            VendorPreset::Shipwright,
            VendorPreset::Tailor,
            VendorPreset::Cobbler,
            VendorPreset::Fisherman,
            VendorPreset::Cook,
            VendorPreset::Barkeeper,
            VendorPreset::Waiter,
            VendorPreset::Alchemist,
            VendorPreset::Carpenter,
            VendorPreset::Jeweler,
            VendorPreset::Innkeeper,
            VendorPreset::Baker,
            VendorPreset::Butcher,
            VendorPreset::Herbalist,
            VendorPreset::Scribe,
            VendorPreset::Cartographer,
            VendorPreset::Stablemaster,
            VendorPreset::Banker,
            VendorPreset::Trainer,
        ] {
            assert_eq!(VendorPreset::from_str_name(preset.as_str()), Some(preset));
        }
        assert_eq!(
            VendorPreset::from_str_name("realestatebroker"),
            Some(VendorPreset::RealEstateBroker)
        );
        assert_eq!(
            VendorPreset::from_str_name("房地產仲介"),
            Some(VendorPreset::RealEstateBroker)
        );
        assert_eq!(
            VendorPreset::from_str_name("法師公會供應商"),
            Some(VendorPreset::Mage)
        );
        assert_eq!(
            VendorPreset::from_str_name("cobbler"),
            Some(VendorPreset::Cobbler)
        );
        assert_eq!(
            VendorPreset::from_str_name("漁夫"),
            Some(VendorPreset::Fisherman)
        );
        assert_eq!(VendorPreset::from_str_name("廚師"), Some(VendorPreset::Cook));
        assert_eq!(
            VendorPreset::from_str_name("barkeeper"),
            Some(VendorPreset::Barkeeper)
        );
        assert_eq!(
            VendorPreset::from_str_name("酒保"),
            Some(VendorPreset::Barkeeper)
        );
        assert_eq!(
            VendorPreset::from_str_name("waiter"),
            Some(VendorPreset::Waiter)
        );
        assert_eq!(
            VendorPreset::from_str_name("侍者"),
            Some(VendorPreset::Waiter)
        );
        assert_eq!(
            VendorPreset::from_str_name("煉金術師"),
            Some(VendorPreset::Alchemist)
        );
        assert_eq!(
            VendorPreset::from_str_name("木匠"),
            Some(VendorPreset::Carpenter)
        );
        assert_eq!(
            VendorPreset::from_str_name("珠寶商"),
            Some(VendorPreset::Jeweler)
        );
        assert_eq!(
            VendorPreset::from_str_name("旅店老闆"),
            Some(VendorPreset::Innkeeper)
        );
        assert_eq!(
            VendorPreset::from_str_name("麵包師"),
            Some(VendorPreset::Baker)
        );
        assert_eq!(
            VendorPreset::from_str_name("屠夫"),
            Some(VendorPreset::Butcher)
        );
        assert_eq!(
            VendorPreset::from_str_name("草藥商"),
            Some(VendorPreset::Herbalist)
        );
        assert_eq!(
            VendorPreset::from_str_name("抄寫員"),
            Some(VendorPreset::Scribe)
        );
        assert_eq!(
            VendorPreset::from_str_name("mapmaker"),
            Some(VendorPreset::Cartographer)
        );
        assert_eq!(
            VendorPreset::from_str_name("馴獸師"),
            Some(VendorPreset::Stablemaster)
        );
        assert_eq!(
            VendorPreset::from_str_name("銀行員"),
            Some(VendorPreset::Banker)
        );
        assert_eq!(
            VendorPreset::from_str_name("訓練師"),
            Some(VendorPreset::Trainer)
        );
        assert_eq!(
            VendorPreset::from_str_name("治療師"),
            Some(VendorPreset::Healer)
        );
        assert_eq!(VendorPreset::from_str_name("nonsense"), None);
    }

    #[test]
    fn all_22_presets_have_distinct_non_empty_catalogs() {
        let all_presets = [
            VendorPreset::Provisioner,
            VendorPreset::Blacksmith,
            VendorPreset::Mage,
            VendorPreset::Healer,
            VendorPreset::RealEstateBroker,
            VendorPreset::Shipwright,
            VendorPreset::Tailor,
            VendorPreset::Cobbler,
            VendorPreset::Fisherman,
            VendorPreset::Cook,
            VendorPreset::Barkeeper,
            VendorPreset::Waiter,
            VendorPreset::Alchemist,
            VendorPreset::Carpenter,
            VendorPreset::Jeweler,
            VendorPreset::Innkeeper,
            VendorPreset::Baker,
            VendorPreset::Butcher,
            VendorPreset::Herbalist,
            VendorPreset::Scribe,
            VendorPreset::Cartographer,
            VendorPreset::Stablemaster,
            VendorPreset::Banker,
            VendorPreset::Trainer,
        ];
        let loaded: Vec<(VendorPreset, VendorInventoryComponent)> = all_presets
            .iter()
            .map(|&p| {
                let inv = VendorInventoryComponent::load_preset(p)
                    .expect("所有預設皆應可載入");
                assert!(!inv.for_sale.is_empty(), "{p:?} for_sale 不可為空");
                assert!(!inv.buy_prices.is_empty(), "{p:?} buy_prices 不可為空");
                (p, inv)
            })
            .collect();

        for i in 0..loaded.len() {
            for j in (i + 1)..loaded.len() {
                assert!(
                    loaded[i].1.for_sale != loaded[j].1.for_sale
                        || loaded[i].1.buy_prices != loaded[j].1.buy_prices,
                    "{:?} 與 {:?} 目錄不可完全相同",
                    loaded[i].0,
                    loaded[j].0
                );
            }
        }
    }

    #[test]
    fn insert_vendor_inventory_attaches_preset_hint() {
        let mut world = World::new();
        let mut entity_mut = world.spawn_empty();
        insert_vendor_inventory(&mut entity_mut, "realestatebroker");
        let id = entity_mut.id();

        let hint = world
            .get::<VendorPresetHint>(id)
            .expect("應已插入 VendorPresetHint");
        assert_eq!(hint.0, "RealEstateBroker");

        let expected = VendorInventoryComponent::load_preset(VendorPreset::RealEstateBroker)
            .expect("RealEstateBroker 預設應可載入");
        let inv = world
            .get::<VendorInventoryComponent>(id)
            .expect("應已插入 VendorInventoryComponent");
        assert_eq!(inv.for_sale, expected.for_sale);
    }

    #[test]
    fn test_vendor_sellout_empties_buy_list_and_restock_repopulates_for_repeated_purchase() {
        let mut world = make_world();
        let (player, bp) = player_with_backpack(&mut world);
        add_gold_to_container(&mut world, bp, player, 10_000);

        let mut inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        inv.for_sale.truncate(1);
        let item_serial = inv.for_sale[0].item_serial;
        let initial_stock = inv.for_sale[0].amount;
        let max_stock = inv.max_stocks[&item_serial];
        assert!(initial_stock > 0 && max_stock >= initial_stock);
        inv.restock_interval_secs = 5;
        inv.restock_timer_secs = 1;

        // 1. 買光所有庫存
        let buy_all = settle_purchase(&mut world, player, 0, &mut inv, item_serial, initial_stock);
        assert!(buy_all.is_ok(), "buy_all failed: {buy_all:?}");
        assert_eq!(inv.for_sale[0].amount, 0);
        assert!(
            build_buy_list(&inv).is_empty(),
            "全數售罄後 build_buy_list 應為空"
        );

        let vendor_entity = world.spawn(inv).id();

        // 2. 經過 2 次 1 Hz 補貨系統呼叫（timer: 1 -> 0 -> 觸發補貨至 max_stock）
        vendor_restock_system(&mut world);
        vendor_restock_system(&mut world);

        let mut restocked = world
            .get::<VendorInventoryComponent>(vendor_entity)
            .expect("vendor entity should exist")
            .clone();
        assert_eq!(restocked.for_sale[0].amount, max_stock);
        assert_eq!(restocked.restock_timer_secs, 5);

        let buy_list = build_buy_list(&restocked);
        assert_eq!(buy_list.len(), 1);
        assert_eq!(buy_list[0].amount, max_stock);

        // 3. 補貨後重複購買應再次正確扣減庫存
        let repeat_buy = settle_purchase(&mut world, player, 0, &mut restocked, item_serial, 3);
        assert!(repeat_buy.is_ok());
        assert_eq!(restocked.for_sale[0].amount, max_stock - 3);
    }

    #[test]
    fn is_eligible_vendor_entity_filters_roles_and_excluded_names() {
        let mut world = make_world();
        let inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");

        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv.clone(),
            ))
            .id();
        assert!(is_eligible_vendor_entity(&world, vendor));

        for (role, label) in [
            (FunctionalNpcRole::Banker, "Banker"),
            (FunctionalNpcRole::Healer, "Healer"),
            (FunctionalNpcRole::Trainer, "Trainer"),
            (FunctionalNpcRole::Stablemaster, "Stablemaster"),
            (FunctionalNpcRole::QuestGiver, "QuestGiver"),
            (FunctionalNpcRole::Guard, "Guard"),
        ] {
            let non_vendor = world
                .spawn((FunctionalNpc::new(role, label), inv.clone()))
                .id();
            assert!(
                !is_eligible_vendor_entity(&world, non_vendor),
                "非 Vendor 角色 {label} 不應成為可交易商人"
            );
        }

        for excluded in [
            "evilmage",
            "gypsycamp",
            "escortablemage",
            "wanderinghealer",
            "greengoblinalchemist",
            "blacksmithguildmaster",
            "公會長",
        ] {
            let npc = world.spawn((Tag::new(excluded), inv.clone())).id();
            assert!(
                !is_eligible_vendor_entity(&world, npc),
                "排除名稱「{excluded}」即使掛載庫存也不應成為可交易商人"
            );
        }

        let guildmaster_vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "blacksmithguildmaster"),
                inv.clone(),
                VendorPresetHint("Blacksmith".to_string()),
            ))
            .id();
        let guildmaster_hinted = world
            .spawn((
                Tag::new("blacksmithguildmaster"),
                inv.clone(),
                VendorPresetHint("Blacksmith".to_string()),
            ))
            .id();
        assert!(!is_eligible_vendor_entity(&world, guildmaster_vendor));
        assert!(!is_eligible_vendor_entity(&world, guildmaster_hinted));

        let legacy_vendor = world.spawn((Tag::new("鐵匠"), inv.clone())).id();
        let plain_blacksmith = world
            .spawn((FunctionalNpc::new(FunctionalNpcRole::Vendor, "blacksmith"), inv))
            .id();
        assert!(is_eligible_vendor_entity(&world, legacy_vendor));
        assert!(is_eligible_vendor_entity(&world, plain_blacksmith));
    }

    #[test]
    fn professional_npcs_require_component_and_hint_for_vendor_eligibility() {
        let mut world = make_world();
        let banker_inv = VendorInventoryComponent::load_preset(VendorPreset::Banker)
            .expect("Banker preset should load");
        let healer_inv = VendorInventoryComponent::load_preset(VendorPreset::Healer)
            .expect("Healer preset should load");
        let trainer_inv = VendorInventoryComponent::load_preset(VendorPreset::Trainer)
            .expect("Trainer preset should load");
        let stable_inv = VendorInventoryComponent::load_preset(VendorPreset::Stablemaster)
            .expect("Stablemaster preset should load");

        // Banker 商品必須含空白支票與銀行箱／寶箱；Healer 含繃帶與藥水
        assert!(
            banker_inv
                .for_sale
                .iter()
                .any(|e| e.item_id == ITEM_ID_BANK_CHECK),
            "Banker 商品必須包含空白支票 0x{ITEM_ID_BANK_CHECK:04X}"
        );
        assert!(
            banker_inv
                .for_sale
                .iter()
                .any(|e| e.item_id == ITEM_ID_BANK_BOX),
            "Banker 商品必須包含銀行箱 0x{ITEM_ID_BANK_BOX:04X}"
        );
        assert!(
            healer_inv.for_sale.iter().any(|e| e.item_id == 0x0E21)
                && healer_inv.for_sale.iter().any(|e| e.item_id == 0x0F0C),
            "Healer 商品必須包含繃帶與治療藥水"
        );

        let eligible_banker = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                Mobile {
                    name_mod: Some("Aldric the Banker".to_string()),
                    ..Mobile::default()
                },
                Banker,
                banker_inv.clone(),
                VendorPresetHint("Banker".to_string()),
            ))
            .id();
        let eligible_healer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Healer, "治療師"),
                HealerComponent::default(),
                healer_inv.clone(),
                VendorPresetHint("Healer".to_string()),
            ))
            .id();
        let eligible_trainer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Trainer, "訓練師"),
                SkillTrainer::default(),
                trainer_inv.clone(),
                VendorPresetHint("Trainer".to_string()),
            ))
            .id();
        let eligible_stable = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Stablemaster, "馴獸師"),
                StablemasterComponent,
                stable_inv.clone(),
                VendorPresetHint("Stablemaster".to_string()),
            ))
            .id();

        for npc in [
            eligible_banker,
            eligible_healer,
            eligible_trainer,
            eligible_stable,
        ] {
            assert!(is_eligible_vendor_entity(&world, npc));
        }

        // 缺少職業組件或缺少 VendorPresetHint 時不得視為可開店
        let missing_hint_banker = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                Banker,
                banker_inv.clone(),
            ))
            .id();
        let missing_comp_banker = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                banker_inv.clone(),
                VendorPresetHint("Banker".to_string()),
            ))
            .id();
        let missing_comp_healer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Healer, "治療師"),
                healer_inv.clone(),
                VendorPresetHint("Healer".to_string()),
            ))
            .id();
        let missing_hint_trainer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Trainer, "訓練師"),
                SkillTrainer::default(),
                trainer_inv,
            ))
            .id();
        let missing_hint_stable = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Stablemaster, "馴獸師"),
                StablemasterComponent,
                stable_inv,
            ))
            .id();

        // QuestGiver / Guard / WanderingHealer 仍不可開店
        let quest_npc = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::QuestGiver, "Quest"),
                QuestGiverComponent::new(1),
                banker_inv.clone(),
                VendorPresetHint("Provisioner".to_string()),
            ))
            .id();
        let guard_npc = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Guard, "Guard"),
                GuardEntity,
                banker_inv.clone(),
                VendorPresetHint("Provisioner".to_string()),
            ))
            .id();
        let wandering_healer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Healer, "wanderinghealer"),
                HealerComponent::default(),
                healer_inv,
                VendorPresetHint("Healer".to_string()),
            ))
            .id();

        for blocked in [
            missing_hint_banker,
            missing_comp_banker,
            missing_comp_healer,
            missing_hint_trainer,
            missing_hint_stable,
            quest_npc,
            guard_npc,
            wandering_healer,
        ] {
            assert!(!is_eligible_vendor_entity(&world, blocked));
        }
    }

    #[test]
    fn can_mount_vendor_inventory_enforces_single_authority_rules() {
        let mut world = make_world();

        let vendor = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"))
            .id();
        let banker = world
            .spawn((FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"), Banker))
            .id();
        let healer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Healer, "治療師"),
                HealerComponent::default(),
            ))
            .id();
        let trainer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Trainer, "訓練師"),
                SkillTrainer::default(),
            ))
            .id();
        let stablemaster = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Stablemaster, "馴獸師"),
                StablemasterComponent,
            ))
            .id();
        let human_townsfolk = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("Aldric"),
            ))
            .id();
        let human_blacksmith = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("blacksmith"),
            ))
            .id();

        for eligible in [
            vendor,
            banker,
            healer,
            trainer,
            stablemaster,
            human_townsfolk,
            human_blacksmith,
        ] {
            assert!(
                can_mount_vendor_inventory(&world, eligible),
                "合格 NPC {eligible:?} 應允許掛載商店庫存"
            );
        }

        // 缺乏對應專業組件、非類人怪物／動物、黑名單元件、排除名稱或守衛不得掛載
        let banker_missing_comp = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"))
            .id();
        let healer_missing_comp = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Healer, "治療師"))
            .id();
        let trainer_missing_comp = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Trainer, "訓練師"))
            .id();
        let stable_missing_comp = world
            .spawn(FunctionalNpc::new(
                FunctionalNpcRole::Stablemaster,
                "馴獸師",
            ))
            .id();
        let monster = world
            .spawn((
                UoAppearance {
                    body_type: 17,
                    ..UoAppearance::default()
                },
                Tag::new("orc"),
            ))
            .id();
        let animal = world
            .spawn((
                UoAppearance {
                    body_type: 200,
                    ..UoAppearance::default()
                },
                Tag::new("horse"),
            ))
            .id();
        let player = world
            .spawn((
                Player::default(),
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
            ))
            .id();
        let summon = world
            .spawn((
                SummonComponent::new(1, 1, None, false),
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
            ))
            .id();
        let tamable = world
            .spawn((
                Tamable {
                    tamable: true,
                    min_taming_skill: 50.0,
                    control_slots: 1,
                },
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
            ))
            .id();
        let quest_npc = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::QuestGiver, "Quest"),
                QuestGiverComponent::new(1),
            ))
            .id();
        let guard_npc = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Guard, "Guard"),
                GuardEntity,
            ))
            .id();
        let legacy_guard = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("guard"),
            ))
            .id();
        let wandering_healer = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Healer, "wanderinghealer"),
                HealerComponent::default(),
            ))
            .id();
        let unconfirmed_no_fnpc = world.spawn(Tag::new("Aldric")).id();
        let human_guildmaster = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("blacksmithguildmaster"),
            ))
            .id();
        let human_zh_guildmaster = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("公會長"),
            ))
            .id();
        let human_fake_banker = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("banker"),
            ))
            .id();
        let human_tailor_master = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("tailor master"),
            ))
            .id();
        let vendor_guildmaster = world
            .spawn(FunctionalNpc::new(
                FunctionalNpcRole::Vendor,
                "blacksmithguildmaster",
            ))
            .id();
        let vendor_zh_guildmaster = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Vendor, "鐵匠公會長"))
            .id();
        let vendor_banker_name = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Vendor, "banker"))
            .id();

        for blocked in [
            banker_missing_comp,
            healer_missing_comp,
            trainer_missing_comp,
            stable_missing_comp,
            monster,
            animal,
            player,
            summon,
            tamable,
            quest_npc,
            guard_npc,
            legacy_guard,
            wandering_healer,
            unconfirmed_no_fnpc,
            human_guildmaster,
            human_zh_guildmaster,
            human_fake_banker,
            human_tailor_master,
            vendor_guildmaster,
            vendor_zh_guildmaster,
            vendor_banker_name,
        ] {
            assert!(
                !can_mount_vendor_inventory(&world, blocked),
                "不合格實體 {blocked:?} 不得允許掛載商店庫存"
            );
        }

        // 確認已有非空庫存但缺少 VendorPresetHint 時，ensure_vendor_inventory_with_preset 僅補 Hint 不覆寫庫存
        let mut custom_inv = VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
            .expect("Provisioner 預設應可載入");
        custom_inv.for_sale[0].amount = 3;
        let existing_no_hint = world.spawn(custom_inv).id();
        {
            let mut entity_mut = world.entity_mut(existing_no_hint);
            assert!(ensure_vendor_inventory_with_preset(
                &mut entity_mut,
                VendorPreset::Banker
            ));
        }
        assert_eq!(
            world
                .get::<VendorPresetHint>(existing_no_hint)
                .map(|h| h.0.as_str()),
            Some("Banker")
        );
        assert_eq!(
            world
                .get::<VendorInventoryComponent>(existing_no_hint)
                .expect("既有庫存應保留")
                .for_sale[0]
                .amount,
            3
        );
    }

    #[test]
    fn ensure_vendor_shop_containers_creates_0x1a_and_0x1b_layers_with_items_and_is_idempotent() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());

        let blacksmith_inv = VendorInventoryComponent::load_preset(VendorPreset::Blacksmith)
            .expect("Blacksmith preset should load");
        let expected_specs_len = blacksmith_inv.for_sale.len();
        let first_entry = blacksmith_inv.for_sale[0].clone();
        let first_max_stock = blacksmith_inv.max_stocks[&first_entry.item_serial];

        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                blacksmith_inv,
            ))
            .id();
        let banker_vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Banker, "銀行員"),
                Banker,
                VendorInventoryComponent::load_preset(VendorPreset::Banker)
                    .expect("Banker preset should load"),
            ))
            .id();
        let human_townsfolk = world
            .spawn((
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                Tag::new("Aldric"),
                VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
                    .expect("Provisioner preset should load"),
            ))
            .id();

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("eligible vendor should create 0x1A/0x1B containers");
        assert_ne!(links.shop_buy_container, links.shop_buy_restock_container);
        assert_ne!(links.shop_buy_serial, links.shop_buy_restock_serial);
        assert!(links.shop_buy_serial >= 0x4000_0000);
        assert!(links.shop_buy_restock_serial >= 0x4000_0000);

        {
            let mapping = world.resource::<EntityMappingManager>();
            assert_eq!(
                mapping.get_entity(links.shop_buy_serial),
                Some(links.shop_buy_container)
            );
            assert_eq!(
                mapping.get_entity(links.shop_buy_restock_serial),
                Some(links.shop_buy_restock_container)
            );
        }

        assert_eq!(
            world.get::<ItemLocation>(links.shop_buy_container),
            Some(&ItemLocation::Equipped {
                owner: vendor,
                layer: layer::SHOP_BUY,
            })
        );
        assert_eq!(
            world.get::<ItemLocation>(links.shop_buy_restock_container),
            Some(&ItemLocation::Equipped {
                owner: vendor,
                layer: layer::SHOP_BUY_RESTOCK,
            })
        );
        assert_eq!(
            world.get::<VendorShopContainer>(links.shop_buy_container),
            Some(&VendorShopContainer {
                vendor,
                layer: layer::SHOP_BUY,
            })
        );
        assert_eq!(
            world.get::<VendorShopContainer>(links.shop_buy_restock_container),
            Some(&VendorShopContainer {
                vendor,
                layer: layer::SHOP_BUY_RESTOCK,
            })
        );

        let buy_container = world
            .get::<Container>(links.shop_buy_container)
            .expect("0x1A Container component")
            .clone();
        let restock_container = world
            .get::<Container>(links.shop_buy_restock_container)
            .expect("0x1B Container component")
            .clone();
        assert_eq!(buy_container.items.len(), expected_specs_len);
        assert_eq!(restock_container.items.len(), expected_specs_len);

        let first_buy_ent = buy_container.items[0];
        let first_restock_ent = restock_container.items[0];
        assert_ne!(first_buy_ent, first_restock_ent);

        let first_buy_item = world.get::<Item>(first_buy_ent).expect("0x1A buy item");
        assert_eq!(first_buy_item.item_id, first_entry.item_id);
        assert_eq!(first_buy_item.amount, first_entry.amount);
        assert_eq!(first_buy_item.value, first_entry.price);
        assert_eq!(first_buy_item.color, 0);

        let first_restock_item = world
            .get::<Item>(first_restock_ent)
            .expect("0x1B restock item");
        assert_eq!(first_restock_item.item_id, first_entry.item_id);
        assert_eq!(first_restock_item.amount, first_max_stock);
        assert_eq!(first_restock_item.value, first_entry.price);
        assert_eq!(first_restock_item.color, 0);

        assert_eq!(
            world.get::<VendorBuyItem>(first_buy_ent),
            Some(&VendorBuyItem {
                vendor,
                container: links.shop_buy_container,
                layer: layer::SHOP_BUY,
                price: first_entry.price,
                hue: 0,
                catalog_serial: first_entry.item_serial,
            })
        );

        let mut seen_serials = HashSet::new();
        for &item_ent in buy_container
            .items
            .iter()
            .chain(restock_container.items.iter())
        {
            let serial = world
                .resource::<EntityMappingManager>()
                .get_serial(item_ent)
                .expect("buy item should be registered in EntityMappingManager");
            assert!(serial >= 0x4000_0000);
            assert!(seen_serials.insert(serial));
            assert_eq!(
                world.get::<NetworkSerial>(item_ent).map(|ns| ns.serial),
                Some(serial)
            );
        }

        // 重複呼叫必須完全冪等，不重複生成容器或商品實體
        let container_count_before = world.query::<&VendorShopContainer>().iter(&world).count();
        let buy_item_count_before = world.query::<&VendorBuyItem>().iter(&world).count();

        let links_again = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("repeated call should reuse containers");
        assert_eq!(links_again, links);
        assert_eq!(
            world.query::<&VendorShopContainer>().iter(&world).count(),
            container_count_before
        );
        assert_eq!(
            world.query::<&VendorBuyItem>().iter(&world).count(),
            buy_item_count_before
        );

        // 移除索引組件後再次呼叫，仍能依 ItemLocation::Equipped 復用既有容器與商品
        world.entity_mut(vendor).remove::<VendorShopContainers>();
        let links_recovered = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("should recover existing layer containers");
        assert_eq!(links_recovered, links);
        assert_eq!(
            world.query::<&VendorShopContainer>().iter(&world).count(),
            container_count_before
        );
        assert_eq!(
            world.query::<&VendorBuyItem>().iter(&world).count(),
            buy_item_count_before
        );

        // 批次處理應涵蓋其他合格商人且保持冪等
        assert_eq!(ensure_all_vendor_shop_containers(&mut world), 3);
        assert!(world.get::<VendorShopContainers>(banker_vendor).is_some());
        assert!(world.get::<VendorShopContainers>(human_townsfolk).is_some());
        let total_containers = world.query::<&VendorShopContainer>().iter(&world).count();
        let total_buy_items = world.query::<&VendorBuyItem>().iter(&world).count();
        assert_eq!(ensure_all_vendor_shop_containers(&mut world), 3);
        assert_eq!(
            world.query::<&VendorShopContainer>().iter(&world).count(),
            total_containers
        );
        assert_eq!(
            world.query::<&VendorBuyItem>().iter(&world).count(),
            total_buy_items
        );
    }

    #[test]
    fn ensure_vendor_shop_containers_blocks_ineligible_entities() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());

        let inv = || {
            VendorInventoryComponent::load_preset(VendorPreset::Provisioner)
                .expect("Provisioner preset should load")
        };

        let guard = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Guard, "Guard"),
                GuardEntity,
                inv(),
            ))
            .id();
        let quest_giver = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::QuestGiver, "Quest"),
                QuestGiverComponent::new(1),
                inv(),
            ))
            .id();
        let monster = world
            .spawn((
                UoAppearance {
                    body_type: 17,
                    ..UoAppearance::default()
                },
                Tag::new("orc"),
                inv(),
            ))
            .id();
        let animal = world
            .spawn((
                UoAppearance {
                    body_type: 200,
                    ..UoAppearance::default()
                },
                Tag::new("horse"),
                inv(),
            ))
            .id();
        let player = world
            .spawn((
                Player::default(),
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                inv(),
            ))
            .id();
        let summon = world
            .spawn((
                SummonComponent::new(1, 1, None, false),
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                inv(),
            ))
            .id();
        let tamable = world
            .spawn((
                Tamable {
                    tamable: true,
                    min_taming_skill: 50.0,
                    control_slots: 1,
                },
                UoAppearance {
                    body_type: 400,
                    ..UoAppearance::default()
                },
                inv(),
            ))
            .id();
        let no_inventory_vendor = world
            .spawn(FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"))
            .id();

        for blocked in [
            guard,
            quest_giver,
            monster,
            animal,
            player,
            summon,
            tamable,
            no_inventory_vendor,
        ] {
            assert_eq!(
                ensure_vendor_shop_containers(&mut world, blocked),
                None,
                "被排除實體 {blocked:?} 不得建立 0x1A/0x1B 商店容器"
            );
            assert!(world.get::<VendorShopContainers>(blocked).is_none());
        }

        assert_eq!(ensure_all_vendor_shop_containers(&mut world), 0);
        assert_eq!(world.query::<&VendorShopContainer>().iter(&world).count(), 0);
        assert_eq!(world.query::<&VendorBuyItem>().iter(&world).count(), 0);
    }

    #[test]
    fn ensure_vendor_shop_containers_enforces_0x2af8_graphic_and_strict_x_sort_order() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());

        let mut inv = VendorInventoryComponent::new();
        for idx in 0..11u16 {
            inv.for_sale.push(VendorListEntry {
                item_serial: 0x4000_9000 + u32::from(idx),
                item_id: 0x0F00 + idx,
                amount: if idx == 4 { 0 } else { idx + 1 },
                weight: 1,
                price: u32::from(idx + 1) * 10,
            });
            inv.max_stocks
                .insert(0x4000_9000 + u32::from(idx), idx + 5);
        }

        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv.clone(),
            ))
            .id();

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("eligible vendor should create containers");
        assert_eq!(
            world
                .get::<Item>(links.shop_buy_container)
                .map(|i| i.item_id),
            Some(ITEM_ID_VENDOR_SHOP_CONTAINER)
        );
        assert_eq!(
            world
                .get::<Item>(links.shop_buy_restock_container)
                .map(|i| i.item_id),
            Some(ITEM_ID_VENDOR_SHOP_CONTAINER)
        );

        // 故意破壞既有容器圖形與商品座標順序，再驗證 ensure_vendor_shop_containers 會重新收斂
        if let Some(mut item) = world.get_mut::<Item>(links.shop_buy_container) {
            item.item_id = 0x0E75;
        }
        if let Some(mut container) = world.get_mut::<Container>(links.shop_buy_container) {
            container.items.reverse();
        }
        let first_active = collect_active_shop_layer_items(&world, vendor, layer::SHOP_BUY)[0];
        if let Some(mut pos) = world.get_mut::<ContainerPosition>(first_active) {
            pos.x = 999;
        }

        let links_repaired = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("repair should succeed");
        assert_eq!(links_repaired, links);
        assert_eq!(
            world
                .get::<Item>(links.shop_buy_container)
                .map(|i| i.item_id),
            Some(ITEM_ID_VENDOR_SHOP_CONTAINER)
        );

        let expected_buy = build_buy_list(&inv);
        let active_buy = collect_active_shop_layer_items(&world, vendor, layer::SHOP_BUY);
        assert_eq!(active_buy.len(), expected_buy.len());

        let mut xs = Vec::with_capacity(active_buy.len());
        for (entity, expected) in active_buy.iter().zip(expected_buy.iter()) {
            let item = world.get::<Item>(*entity).expect("buy item");
            let link = world.get::<VendorBuyItem>(*entity).expect("VendorBuyItem");
            let pos = world
                .get::<ContainerPosition>(*entity)
                .expect("ContainerPosition");
            assert_eq!(item.item_id, expected.item_id);
            assert_eq!(item.amount, expected.amount);
            assert_eq!(link.catalog_serial, expected.item_serial);
            xs.push(pos.x);
        }
        assert!(
            xs.windows(2).all(|w| w[0] < w[1]),
            "0x1A 容器商品 X 座標必須嚴格遞增不回繞，實際={xs:?}"
        );
    }

    #[test]
    fn cleanup_vendor_shop_containers_removes_orphans_serials_and_sync_states_on_despawn_and_respawn() {
        let mut world = make_world();
        world.insert_resource(EntityMappingManager::new());

        let mut inv = VendorInventoryComponent::new();
        for idx in 0..3u16 {
            inv.for_sale.push(VendorListEntry {
                item_serial: 0x4000_E000 + u32::from(idx),
                item_id: 0x0F51 + idx,
                amount: 5,
                weight: 1,
                price: 10 + u32::from(idx) * 5,
            });
            inv.max_stocks.insert(0x4000_E000 + u32::from(idx), 10);
        }

        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv.clone(),
            ))
            .id();
        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("eligible vendor should create shop containers");
        assert!(is_vendor_shop_layers_complete(&world, vendor));

        // 1) 售罄下架一項商品後重新收斂：舊商品實體與序號必須被清除，不殘留於容器尾端或世界
        let removed_item_ent = collect_active_shop_layer_items(&world, vendor, layer::SHOP_BUY)[1];
        let removed_item_serial = world
            .resource::<EntityMappingManager>()
            .get_serial(removed_item_ent)
            .expect("removed item should have serial");
        world
            .get_mut::<VendorInventoryComponent>(vendor)
            .unwrap()
            .for_sale[1]
            .amount = 0;

        let links_after_sold_out = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("update should succeed");
        assert_eq!(links_after_sold_out, links);
        assert!(is_vendor_shop_layers_complete(&world, vendor));
        assert!(world.get_entity(removed_item_ent).is_err());
        assert!(
            world
                .resource::<EntityMappingManager>()
                .get_entity(removed_item_serial)
                .is_none()
        );
        assert_eq!(
            world
                .get::<Container>(links.shop_buy_container)
                .unwrap()
                .items
                .len(),
            2
        );

        // 2) 建立玩家同步狀態與額外孤兒層級容器／商品，先 despawn vendor 本體再呼叫 cleanup
        let player = world.spawn(Player::default()).id();
        let mut sync_state = VendorShopSyncState::default();
        sync_state.vendors.insert(
            vendor,
            crate::core::ecs::components::SyncedVendorShopEntry {
                session_id: 1,
                vendor_serial: 0x0000_0100,
                shop_buy_serial: links.shop_buy_serial,
                shop_buy_restock_serial: links.shop_buy_restock_serial,
                buy_items: Vec::new(),
                restock_items: Vec::new(),
            },
        );
        world.entity_mut(player).insert(sync_state);

        let orphan_item = world
            .spawn((
                Item {
                    item_id: 0x0F51,
                    amount: 1,
                    ..Item::default()
                },
                VendorBuyItem {
                    vendor,
                    container: links.shop_buy_container,
                    layer: layer::SHOP_BUY,
                    price: 10,
                    hue: 0,
                    catalog_serial: 0x4000_E099,
                },
            ))
            .id();
        let orphan_serial = world
            .resource_mut::<EntityMappingManager>()
            .register_item(orphan_item);
        world
            .entity_mut(orphan_item)
            .insert(NetworkSerial::new(orphan_serial));

        let mut all_item_serials: Vec<u32> = world
            .query_filtered::<Entity, With<VendorBuyItem>>()
            .iter(&world)
            .filter_map(|e| world.resource::<EntityMappingManager>().get_serial(e))
            .collect();
        all_item_serials.push(links.shop_buy_serial);
        all_item_serials.push(links.shop_buy_restock_serial);

        world.despawn(vendor);
        assert!(!is_vendor_shop_layers_complete(&world, vendor));

        let report = cleanup_vendor_shop_containers(&mut world, vendor);
        assert_eq!(report.containers_removed, 2);
        assert_eq!(report.items_removed, 2 + 3 + 1);
        assert_eq!(report.sync_states_cleared, 1);
        assert_eq!(world.query::<&VendorShopContainer>().iter(&world).count(), 0);
        assert_eq!(world.query::<&VendorBuyItem>().iter(&world).count(), 0);
        assert!(
            world
                .get::<VendorShopSyncState>(player)
                .unwrap()
                .vendors
                .is_empty()
        );
        for serial in &all_item_serials {
            assert!(
                world
                    .resource::<EntityMappingManager>()
                    .get_entity(*serial)
                    .is_none(),
                "cleanup 後不得殘留 serial=0x{serial:08X}"
            );
        }

        // 重複清理完全冪等
        let second_report = cleanup_vendor_shop_containers(&mut world, vendor);
        assert_eq!(second_report, VendorShopCleanupReport::default());

        // 3) 重生新商人時可獲得全新不重複 serial 且完整性檢查通過
        let respawned = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let respawned_links = ensure_vendor_shop_containers(&mut world, respawned)
            .expect("respawned vendor should recreate shop containers");
        assert!(!all_item_serials.contains(&respawned_links.shop_buy_serial));
        assert!(!all_item_serials.contains(&respawned_links.shop_buy_restock_serial));
        assert!(is_vendor_shop_layers_complete(&world, respawned));
    }

    #[test]
    fn shop_viking_sword_populates_real_durability_and_opl() {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9100,
            item_id: 0x13B9, // Viking Sword
            amount: 5,
            weight: 6,
            price: 55,
        });
        inv.max_stocks.insert(0x4000_9100, 10);
        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("blacksmith shop should initialize");

        let container = world
            .get::<Container>(links.shop_buy_container)
            .expect("shop buy container should exist");
        let sword_entity = container
            .items
            .iter()
            .copied()
            .find(|&e| world.get::<Item>(e).is_some_and(|it| it.item_id == 0x13B9))
            .expect("blacksmith shop should sell Viking Sword 0x13B9");

        let sword_item = world
            .get::<Item>(sword_entity)
            .expect("sword item component");
        let expected = resolve_item_max_durability(0x13B9);
        assert_eq!(expected, 100);
        assert_eq!(sword_item.max_durability, expected);
        assert_eq!(sword_item.durability, expected);

        let serial = world
            .get::<NetworkSerial>(sword_entity)
            .expect("sword serial")
            .serial;
        let (_, pkt) = crate::core::network_bridge::build_item_opl_packet_for_entity(
            &world,
            sword_entity,
            serial,
            sword_item,
        );
        match pkt {
            crate::network::codec::UoPacket::MegaClilocResponse { properties, .. } => {
                assert!(
                    properties
                        .iter()
                        .any(|p| p.arguments == format!("Durability: {expected}/{expected}")),
                    "expected Durability: {expected}/{expected} in OPL, got: {properties:?}"
                );
            }
            other => panic!("unexpected packet: {other:?}"),
        }

        // 配方表優先與非裝備 0/0 驗證
        assert_eq!(resolve_item_max_durability(0x0F52), 40);
        assert_eq!(resolve_item_max_durability(0x0F61), 65);
        assert_eq!(resolve_item_max_durability(0x0EED), 0);
    }

    #[test]
    fn shop_carpentry_tools_use_recipe_durability_50() {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();

        let mut inv = VendorInventoryComponent::new();
        let saw_ids = [0x1028_u16, 0x1032_u16];
        for (idx, &saw_id) in saw_ids.iter().enumerate() {
            let serial = 0x4000_9200 + idx as u32;
            inv.for_sale.push(VendorListEntry {
                item_serial: serial,
                item_id: saw_id,
                amount: 10,
                weight: 2,
                price: 15 + idx as u32,
            });
            inv.max_stocks.insert(serial, 10);
        }
        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Carpenter"),
                inv,
            ))
            .id();

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("carpenter shop should initialize");
        let container = world
            .get::<Container>(links.shop_buy_container)
            .expect("shop buy container should exist");

        for &saw_id in &saw_ids {
            let saw_entity = container
                .items
                .iter()
                .copied()
                .find(|&e| world.get::<Item>(e).is_some_and(|it| it.item_id == saw_id))
                .unwrap_or_else(|| panic!("carpenter shop should sell tool 0x{saw_id:04X}"));
            let saw_item = world.get::<Item>(saw_entity).expect("saw item component");
            // 依 data/crafting/tinkering.toml（saw / tinker_tools）base_durability = 50
            assert_eq!(saw_item.durability, 50);
            assert_eq!(saw_item.max_durability, 50);
        }
    }

    #[test]
    fn shop_existing_entity_branch_syncs_durability_without_clobbering_non_gear() {
        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9300,
            item_id: 0x13B9, // Viking Sword (wearable fallback = 100)
            amount: 5,
            weight: 6,
            price: 55,
        });
        inv.max_stocks.insert(0x4000_9300, 10);
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9301,
            item_id: 0x0EED, // Gold Coin (non-gear = 0)
            amount: 10,
            weight: 1,
            price: 1,
        });
        inv.max_stocks.insert(0x4000_9301, 10);

        let specs = build_shop_layer_item_specs(&inv, layer::SHOP_BUY);
        let sword_spec = specs
            .iter()
            .copied()
            .find(|s| s.item_id == 0x13B9)
            .expect("sword spec");
        let non_gear_spec = specs
            .iter()
            .copied()
            .find(|s| s.item_id == 0x0EED)
            .expect("non-gear spec");

        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();
        let (shop_buy_container, _) =
            ensure_shop_layer_container(&mut world, vendor, layer::SHOP_BUY)
                .expect("shop buy container");

        let existing_sword = world
            .spawn((
                Item {
                    item_id: 0x0F51, // 舊圖形
                    durability: 10,
                    max_durability: 20,
                    ..Item::default()
                },
                VendorBuyItem {
                    vendor,
                    container: shop_buy_container,
                    layer: layer::SHOP_BUY,
                    price: sword_spec.price,
                    hue: sword_spec.hue,
                    catalog_serial: sword_spec.catalog_serial,
                },
            ))
            .id();
        let existing_non_gear = world
            .spawn((
                Item {
                    item_id: 0x0EED,
                    durability: 0,
                    max_durability: 0,
                    ..Item::default()
                },
                VendorBuyItem {
                    vendor,
                    container: shop_buy_container,
                    layer: layer::SHOP_BUY,
                    price: non_gear_spec.price,
                    hue: non_gear_spec.hue,
                    catalog_serial: non_gear_spec.catalog_serial,
                },
            ))
            .id();

        if let Some(mut container) = world.get_mut::<Container>(shop_buy_container) {
            container.items.push(existing_sword);
            container.items.push(existing_non_gear);
        }

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("shop should reuse existing entities");
        let container = world
            .get::<Container>(links.shop_buy_container)
            .expect("shop buy container");
        assert!(container.items.contains(&existing_sword));
        assert!(container.items.contains(&existing_non_gear));

        let synced_sword = world.get::<Item>(existing_sword).expect("synced sword");
        let expected_sword_dur = resolve_item_max_durability(sword_spec.item_id);
        assert_eq!(synced_sword.item_id, sword_spec.item_id);
        assert_eq!(synced_sword.durability, expected_sword_dur);
        assert_eq!(synced_sword.max_durability, expected_sword_dur);

        let synced_non_gear = world
            .get::<Item>(existing_non_gear)
            .expect("synced non-gear");
        assert_eq!(synced_non_gear.item_id, non_gear_spec.item_id);
        assert_eq!(synced_non_gear.durability, 0);
        assert_eq!(synced_non_gear.max_durability, 0);
    }

    #[test]
    fn shop_weapon_bow_and_shield_attach_expected_stats_and_opl() {
        use crate::core::ecs::systems::combat::{
            ElementalResistances, is_ranged_weapon, is_shield_item_id,
        };
        use crate::core::ecs::systems::item::{ArmorStats, WeaponStats, WeaponType};

        let mut world = World::new();
        world.init_resource::<EntityMappingManager>();

        let mut inv = VendorInventoryComponent::new();
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9201,
            item_id: 0x13B9, // Viking Sword
            amount: 1,
            weight: 6,
            price: 55,
        });
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9202,
            item_id: 0x13B1, // Bow
            amount: 1,
            weight: 6,
            price: 40,
        });
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9203,
            item_id: 0x1B72, // Bronze Shield
            amount: 1,
            weight: 6,
            price: 90,
        });
        inv.for_sale.push(VendorListEntry {
            item_serial: 0x4000_9204,
            item_id: 0x1415, // Platemail Tunic
            amount: 1,
            weight: 10,
            price: 200,
        });
        let vendor = world
            .spawn((
                FunctionalNpc::new(FunctionalNpcRole::Vendor, "Blacksmith"),
                inv,
            ))
            .id();

        let links = ensure_vendor_shop_containers(&mut world, vendor)
            .expect("shop containers should initialize");
        let items = world
            .get::<Container>(links.shop_buy_container)
            .expect("shop buy container")
            .items
            .clone();

        let find_item = |target_id: u16| -> Entity {
            items
                .iter()
                .copied()
                .find(|&e| world.get::<Item>(e).is_some_and(|it| it.item_id == target_id))
                .expect("item should exist in shop")
        };

        // 1. 商店劍 0x13B9：WeaponStats(14..=16) + OPL Damage: 14-16
        let sword_ent = find_item(0x13B9);
        let sword_ws = world
            .get::<WeaponStats>(sword_ent)
            .expect("0x13B9 should have WeaponStats");
        assert_eq!((sword_ws.min_damage, sword_ws.max_damage), (14, 16));
        assert_eq!(sword_ws.weapon_type, WeaponType::Sword);
        assert_eq!(sword_ws.range, 1);
        let sword_item = world.get::<Item>(sword_ent).unwrap();
        let sword_serial = world.get::<NetworkSerial>(sword_ent).unwrap().serial;
        let (_, pkt) = crate::core::network_bridge::build_item_opl_packet_for_entity(
            &world,
            sword_ent,
            sword_serial,
            sword_item,
        );
        match pkt {
            crate::network::codec::UoPacket::MegaClilocResponse { properties, .. } => {
                assert!(
                    properties.iter().any(|p| p.arguments == "Damage: 14-16"),
                    "0x13B9 OPL should contain Damage: 14-16, got: {properties:?}"
                );
            }
            other => panic!("unexpected packet: {other:?}"),
        }

        // 2. 弓 0x13B1：weapon_type 為 Bow 且 is_ranged_weapon 為真
        let bow_ent = find_item(0x13B1);
        let bow_ws = world
            .get::<WeaponStats>(bow_ent)
            .expect("0x13B1 should have WeaponStats");
        assert_eq!(bow_ws.weapon_type, WeaponType::Bow);
        assert!(is_ranged_weapon(Some(bow_ws.weapon_type)));
        assert_eq!(bow_ws.range, 6);

        // 3. 盾 0x1B72：無 WeaponStats 且 is_shield_item_id 為真，並具 ElementalResistances
        let shield_ent = find_item(0x1B72);
        assert!(is_shield_item_id(0x1B72));
        assert!(world.get::<WeaponStats>(shield_ent).is_none());
        assert!(world.get::<ElementalResistances>(shield_ent).is_some());

        // 4. 板甲 0x1415：具 ArmorStats 與 ElementalResistances，且既有 ElementalResistances 不被覆寫
        let plate_ent = find_item(0x1415);
        assert!(world.get::<ArmorStats>(plate_ent).is_some());
        let custom_res = ElementalResistances::new(9, 8, 7, 6, 5);
        world.entity_mut(plate_ent).insert(custom_res);
        let _ = ensure_vendor_shop_containers(&mut world, vendor);
        assert_eq!(
            world.get::<ElementalResistances>(plate_ent),
            Some(&custom_res),
            "existing ElementalResistances must not be overwritten"
        );
    }

    #[test]
    fn test_dragon_scale_tunic_recipe_item_id() {
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "dragon_scale_tunic"),
            Some(0x2641)
        );
    }

    #[test]
    fn test_dragon_scale_remaining_four_recipe_item_ids() {
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "dragon_scale_gloves"),
            Some(0x2643)
        );
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "dragon_scale_arms"),
            Some(0x2657)
        );
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "dragon_scale_legs"),
            Some(0x2647)
        );
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "dragon_scale_helm"),
            Some(0x2645)
        );
    }

    #[test]
    fn test_bowcraft_ml_elven_composite_longbow_recipe_item_id() {
        assert_eq!(
            recipe_item_type_to_id("bowcraft", "elven_composite_longbow"),
            Some(0x2D1E)
        );
    }

    #[test]
    fn test_bowcraft_ml_magical_shortbow_recipe_item_id() {
        assert_eq!(
            recipe_item_type_to_id("bowcraft", "magical_shortbow"),
            Some(0x2D2B)
        );
    }

    #[test]
    fn test_bowcraft_non_ml_recipes_not_overmapped() {
        assert_eq!(recipe_item_type_to_id("bowcraft", "bow"), None);
        assert_eq!(recipe_item_type_to_id("bowcraft", "crossbow"), None);
        assert_eq!(recipe_item_type_to_id("bowcraft", "yumi"), None);
    }

    #[test]
    fn test_sa_blacksmithy_recipe_item_ids() {
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "gargish_plate_chest"),
            Some(0x030A)
        );
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "gargish_kite_shield"),
            Some(0x4201)
        );
        assert_eq!(
            recipe_item_type_to_id("blacksmithy", "dual_short_axes"),
            Some(0x08FD)
        );
    }

    #[test]
    fn test_sa_remaining_blacksmithy_recipe_item_ids() {
        let cases = [
            ("blood_blade", 0x08FE),
            ("soul_glaive", 0x090A),
            ("gargish_plate_arms", 0x0308),
            ("gargish_plate_legs", 0x030E),
            ("gargish_plate_kilt", 0x030C),
            ("gargish_chaos_shield", 0x4228),
            ("gargish_order_shield", 0x422A),
            ("gargish_axe", 0x48B2),
            ("gargish_bardiche", 0x48B4),
            ("gargish_battle_axe", 0x48B0),
            ("gargish_bone_harvester", 0x48C6),
            ("gargish_dagger", 0x0902),
            ("gargish_daisho", 0x48D0),
            ("gargish_katana", 0x48BA),
            ("gargish_kryss", 0x48BC),
            ("gargish_lance", 0x48CA),
            ("gargish_maul", 0x48C2),
            ("gargish_pike", 0x48C8),
            ("gargish_scythe", 0x48C4),
            ("gargish_talwar", 0x0908),
            ("gargish_tekagi", 0x48CE),
            ("gargish_tessen", 0x48CC),
            ("gargish_war_fork", 0x48BE),
            ("gargish_war_hammer", 0x48C0),
            ("gargish_leather_arms", 0x0302),
            ("gargish_leather_chest", 0x0304),
            ("gargish_leather_legs", 0x0305),
            ("gargish_leather_kilt", 0x0311),
            ("gargish_cloth_chest", 0x0406),
            ("gargish_leather_wing_armor", 0x457E),
        ];
        assert_eq!(cases.len(), 30);
        for (key, expected) in cases {
            assert_eq!(
                recipe_item_type_to_id("blacksmithy", key),
                Some(expected),
                "key={}",
                key
            );
        }
    }

    #[test]
    fn test_sa_masonry_glassblowing_carpentry_recipe_item_ids() {
        assert_eq!(
            recipe_item_type_to_id("masonry", "gargish_stone_legs"),
            Some(0x028A)
        );
        assert_eq!(
            recipe_item_type_to_id("glassblowing", "glass_sword"),
            Some(0x090C)
        );
        assert_eq!(
            recipe_item_type_to_id("carpentry", "gargish_gnarled_staff"),
            Some(0x48B8)
        );
    }
}
