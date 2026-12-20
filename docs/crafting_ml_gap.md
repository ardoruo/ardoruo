# ML（Mondain's Legacy）裝備 item_id 缺口留證單（ML-01 / ML-02）

## 狀態
- 串接已解凍（ML-02）；`elven_composite_longbow = 0x2D1E`、`magical_shortbow = 0x2D2B` 已於 `src/core/ecs/systems/vendor.rs` `bowcraft` 臂落地。
- 權威來源記錄：
  - ServUO：`Scripts/Items/Equipment/Weapons/ElvenCompositeLongbow.cs`（`base(0x2D1E)`）與 `MagicalShortbow.cs`（`base(0x2D2B)`，`Flipable(0x2D2B, 0x2D1F)`）。
  - UO Tavern 目錄：`elven composite longbow` `0x2D1E` / `magical shortbow` `0x2D2B`。
  - 本 repo `data/reference/bulk_orders.toml:496`（`0x2D1E` 一致）。

## 1. 客戶端證據（~/Game/Ultima Online Classic/tiledata.mul，3,188,736 B）
ML 名稱確實存在，但記錄佈局非標準（同名雙出現、間距非常數），tile_id 無法自本檔定錨：

| 名稱（截斷） | 檔案位偏移（byte，出現 1/出現 2） |
|---|---|
| Elven Composite (Longbow) | 968583 / 969079 |
| Elven Spellblade | 968669 / 969161 |
| Assassin Spike | 968710 / 969202 |
| Leafblade | 968751 / 969243 |
| War Cleaver | 968792 / 969284 |
| Diamond Mace | 968833 / 969325 |
| Wild Staff | 968874 / 969366 |
| Rune Blade | 968915 / 969407 |
| Radiant Scimitar | 968956 / 969448 |
| Magical Shortbow | 968624 / 969120 |
| Elven Plate（Belt/Gorget/Gloves/Legs 等 6 處） | 950532 / 950573 / 950614 / 950655 / 950696 / 950778 |

- 更正前文：候選 `0x763C` / `0x7640` / `0x7645` / `0x740D` 全數無效；`tiledata.mul` 名稱表之 `d`/`e` `u32` 欄（如 `0x226` / `0x3B6`）為客戶端資產索引，非 UO `item_id`。
- Cliloc.enu 二進位編碼 0 命中；art.def／Arttable.cfg 僅美術索引，非 item_id。

## 2. 伺服器端狀態與缺口（ardor-uo-server）
- `src/core/ecs/systems/vendor.rs` `recipe_item_type_to_id`：已於 ML-02 新增 `bowcraft` 臂，映射 `elven_composite_longbow` → `Some(0x2D1E)`、`magical_shortbow` → `Some(0x2D2B)`，其餘 `_ => None`（不影響 `bow` / `crossbow` / `yumi`）。
- `data/crafting/bowcraft.toml:237`（`magical_shortbow`）、`:251`（`elven_composite_longbow`）：配方存在，現可透過 `recipe_item_type_to_id` 解析為正規 item_id。
- `data/reference/item_catalog.toml`：無 Elven／ML 條目。
- `src/core/ecs/systems/bowcraft.rs`（10,520 B）：載入 toml 註冊 CraftEngine，不負責 item_id 映射。

## 3. ML 基礎武器類表（僅留證，無本伺服器配方故不串接）
來源：UO Tavern / ServUO

| 武器名稱 | 正規 `item_id` | 備註 |
|---|---|---|
| assassin spike | `0x2D21` | 無本伺服器配方，僅留證不串接 |
| leafblade | `0x2D22` | 無本伺服器配方，僅留證不串接 |
| spellblade | `0x2D20` | 無本伺服器配方，僅留證不串接 |
| war cleaver | `0x2D2F` | 無本伺服器配方，僅留證不串接 |

## 4. 後續追蹤與防線
- **ML-03（已決策：方向 A）**：`data/reference/bulk_orders.toml:485-489`／`531-535` shortbow 族使用 `0x2D1F`（flip 面）**維持不動**——係上游 ServUO `Data/Bulk Orders/Fletching/LargeElvenBows1.cfg` 故意以 flip 面登錄，與本 repo 轉換來源（`src/core/servuo_extra_parsers.rs:865`）一致；0x2D2B 才是 `MagicalShortbow.cs` `base(0x2D2B)` 正規 gfx，兩者同物。
- 唯讀四區未讀未改；無 commit/push；既有四臂（blacksmithy／carpentry／tailoring／tinkering）未改動。
