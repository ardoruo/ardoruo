# SA（Stygian Abyss）鍛造缺口留證與占位字註記

## 狀態
- 本檔為 SA（Stygian Abyss）鍛造缺口留證單。
- 原則：**缺失即文件化排除，嚴禁硬塞未驗證 `item_id`**。
- 本 repo 目前對下列真缺口項目均無對應配方鍵或 `recipe_item_type_to_id` 臂；全數僅留證歸檔，禁止寫入任何 `src/` 或 `data/*.toml` 映射。

## 1. 真缺口表（僅留證未串接）

| 項目 | 正規 `item_id` | ServUO 出處 | 備註 |
|---|---|---|---|
| Disc Mace | `0x903` | `Scripts/Items/Equipment/Weapons/DiscMace.cs:11` (`base(0x903)`), `:6` (`FlipableAttribute(0x903, 0x406E)`) | flip 面 `0x406E` 屬同物，勿當第二件；未串接 |
| Boomerang | `0x8FF` | `Scripts/Items/Equipment/Weapons/Boomerang.cs:9` (`base(0x8FF)`) | 未串接 |
| Cyclone | `0x901` | `Scripts/Items/Equipment/Weapons/Cyclone.cs:9` (`base(0x901)`) | 未串接 |
| Glass Sword | `0x90C` | `Scripts/Items/Equipment/Weapons/GlassSword.cs:11` (`base(0x90C)`), `:6` (`FlipableAttribute(0x90C, 0x4073)`) | 與 `data/crafting/glassblowing.toml:245` 註解一致，本卡驗證其正確性；未串接鍛造映射 |
| Ecru Citrine | `0x3195` | `Scripts/Items/Resource/MiscMLResources.cs:681` (`base(0x3195)`) | Stackable 寶石（ML 資源）；本 repo 現僅有 Citrine `0x0F15`（`src/core/ecs/systems/vendor.rs:1338`），無 `EcruCitrine` 配方鍵，額外資源 x1 未硬塞 |

## 2. 占位字註記（僅歸檔，禁止修改程式碼與防禦數值）
- `src/core/ecs/systems/stone_glass.rs:67-82` `resolve_masonry_armor_stats`：頭註 `[待確認規格]`，各成品預設值（Arms `2` / Chest `4` / Hands `2` / Legs `3`，`armor_type` 為 `Plate`，`magical_resistance` 為 `0`）為暫定值，待規格確認。
- `src/core/ecs/systems/stone_glass.rs:60-61` `gargish_stone_chest => 0x0286`、`gargish_stone_kilt => 0x0288`；`:72` `gargish_stone_kilt => (ArmorSlot::Hands, 2)` 槽位語義（kilt 對 `Hands`）待對齊；`data/crafting/masonry.toml:122-131` kilt 配方存在（`0x288`），無 `item_id` 缺口。
- 以上僅文件歸檔，禁止修改 `src/core/ecs/systems/stone_glass.rs` 及任何防禦數值。

## 3. 防線
- 四大唯讀保護區未讀未改；無 commit/push；未佔 2593；既有 `cargo test --lib` 2031 passed 基線不回落。
