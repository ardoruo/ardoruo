# ML（Mondain's Legacy）裝備 item_id 缺口留證單（ML-01）

## 狀態
- SE／SE-04b 已收斂；本卡純留證：不串接、不寫假 ID、不 commit/push。
- 串接狀態：BLOCKED — 待用戶採信權威物品目錄（後續卡 ML-02 標記 FROZEN，解凍條件＝用戶明文採信 item_id）。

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

- Butler 獨立複查：在標準 32B／64B 物件記錄佈局下，Scout 快照候選 0x763C／0x7640／0x7645／0x740D 落於空位元 → 4 個 ID 降級為 UNVERIFIED，嚴禁當作有效來源引用。
- Cliloc.enu 二進位編碼 0 命中；art.def／Arttable.cfg 僅美術索引，非 item_id。

## 2. 伺服器端缺口（ardor-uo-server，baseline 0563bf3）
- `src/core/ecs/systems/vendor.rs:4163-4222` `recipe_item_type_to_id`：僅 blacksmithy／carpentry／tailoring／tinkering 四臂＋`_ => None`，無 bowcraft 臂 → 所有 bowcraft item_type 無法解析為 item_id。
- `data/crafting/bowcraft.toml:248-260`：`elven_composite_longbow` 配方存在（min_skill 95、板材 x20、耐久 75、傷害 20），無 item_id 欄位。
- `data/reference/item_catalog.toml`：無 Elven／ML 條目。
- `src/core/ecs/systems/bowcraft.rs`（10,520 B）：載入 toml 註冊 CraftEngine，不負責 item_id 映射。

## 3. 防線與基線
- 唯讀四區未讀未改；無 commit/push；既有測試基線（blacksmithy／carpentry／tailoring／alchemy／tinkering／inscription／bowcraft）不受本卡影響（純文件，0 行代碼變更）。
