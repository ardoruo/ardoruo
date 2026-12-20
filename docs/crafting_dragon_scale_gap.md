# 鍛造擴充配方缺口清單（SE 龍鱗甲、ML／SA）

## 1. 狀態與原則
- 本文件記錄 `data/crafting/blacksmithy.toml` 尚未實作或缺少真實物件 ID（`item_id`）的擴充鍛造配方缺口。
- 原則：**物件 ID 缺失即文件化排除，嚴禁硬塞未驗證之 `item_id`**。
- 現況查核：`src/core/ecs/systems/blacksmithy.rs` 之 `CraftedEquipmentSpec` 與 `src/core/ecs/systems/vendor.rs` 之 `recipe_item_type_to_id` 目前對龍鱗胸甲（`dragon_scale_tunic`）已有 **1 命中**（`0x2641`），gloves/arms/legs/helm 4 件已映射（`0x2643`/`0x2657`/`0x2647`/`0x2645`，tiledata.mul 用戶採信）；ML／SA 擴充鍛造項目仍為 **0 命中**。
- `data/reference/item_catalog.toml` 僅存在分類名（`DragonArms`、`DragonChest`、`DragonGloves`、`DragonLegs`、`DragonHelm`）；`0x2641` 之 `item_id` 與 `CraftedEquipmentSpec` 映射建立於代碼（`blacksmithy.rs`／`vendor.rs`），其餘部位尚未建立。

## 2. `blacksmithy.toml` 現有龍鱗條目說明
- `[[materials]]` 新增 `key = "dragon_scale"`（`resource_item = "dragon_scale"`），因 `dragon_scale` 目前無對應實體物件 ID，暫以 `hue = 0` 與基礎加成為 `0` 登錄於材料表，供 `CraftEngine` 載入與可選副材語意測試使用。
- `[[categories.recipes]]` 新增 `dragon_scale_tunic`（主料 `dragon_scale` x1、`use_selected_material = true`；可選副材 `iron` x1、`required = false`），並已對應 `CraftedEquipmentSpec` 與 `recipe_item_type_to_id` 之實體 `item_id = 0x2641`。
- 配方可載入並通過測試，runtime 映射已補（CraftedEquipmentSpec 與 recipe_item_type_to_id 均回 0x2641）。

## 3. SE（Samurai Empire）龍鱗甲缺口清單
以下龍鱗甲部位因缺少真實 UO `item_id` 與 `CraftedEquipmentSpec` 定義，暫以文件化排除：
- 龍鱗手套（`DragonGloves` / `dragon_scale_gloves`）— 已映射至 `0x2643`
- 龍鱗臂甲（`DragonArms` / `dragon_scale_arms`）— 已映射至 `0x2657`
- 龍鱗護腿（`DragonLegs` / `dragon_scale_legs`）— 已映射至 `0x2647`
- 龍鱗胸甲（`DragonChest` / `dragon_scale_tunic`）— 已映射至 `0x2641`
- 龍鱗頭盔（`DragonHelm` / `dragon_scale_helm`）— 已映射至 `0x2645`
- SE 武士／忍者鍛造兵器（Bokuto、Daisho、Kama、Lajatang、No-Dachi、Sai、Tekagi、Tessen、Wakizashi）— 已依 7.0.102.3 Cliloc item 名稱補齊 `CraftedEquipmentSpec` 與 `recipe_item_type_to_id`（0x27A2–0x27AF）
- SE 弓（Yumi）— 已補齊：`bowcraft.toml` 配方＋`default_crafting_item_id` 映射 0x27A5（注意：`bulk_orders.toml` 之 0x27F0 非權威來源）

### 3.1 已知資料源差異：tiledata.mul 的 layer 欄位

- 用戶 `tiledata.mul`（7.0.102.3）item 記錄 +29 為 layer 欄位；以 dagger=1、pants=4、shirt=5、helm=6 驗證欄位位置正確。
- 但該欄位在客戶端本身不可靠：弓 `0x13B1`=1、戰鎚 `0x1438`=1（實際皆雙手武器）、複合弓 `0x26C2`=2。
- SE 十件實測 layer：`0x27A2`=2、`0x27A3`=1、`0x27A4`=2、`0x27A5`=2、`0x27A7`=1、`0x27A8`=2、`0x27A9`=1、`0x27AB`=0、`0x27AD`=2、`0x27AF`=0。
- 與 `infer_equip_layer` 現值不符者（wakizashi、lajatang、bokuto、daisho、kama）：維持現值（UO 玩法慣例：No-Dachi／Lajatang／Yumi／Daisho 雙手，其餘單手），不依不可靠欄位改值。

## 4. ML（Mondain's Legacy）擴充鍛造缺口清單
以下 ML 鍛造武器與防具因缺少真實 UO `item_id` 與 `CraftedEquipmentSpec` 定義，暫以文件化排除：
- 精靈鍛造武器（如 `Assassin Spike`、`Diamond Mace`、`Elven Machete`、`Elven Spellblade`、`Leafblade`、`Ornate Axe`、`Radiant Scimitar`、`Rune Blade`、`War Cleaver`、`Wild Staff`）
- 精靈／樹妖鍛造防具（如 `Elven Plate Helm` 等 ML 專屬金屬甲冑）

## 5. SA（Stygian Abyss）擴充鍛造缺口清單
以下 SA 鍛造武器與防具因缺少真實 UO `item_id` 與 `CraftedEquipmentSpec` 定義，暫以文件化排除：
- 石像鬼鍛造武器（如 `Bloodblade`、`Disc Mace`、`Dual Pointed Spear`、`Gargish Dagger`、`Gargish Katana`、`Gargish Talwar`、`Glass Sword`、`Shortblade`、`Soul Glaive`、`Boomerang`、`Cyclone`）
- 石像鬼鍛造防具（如 `Gargish Plate` 系列與 `Gargish Shield` 系列）
- 附錄：SA 缺口留證與占位字註記見 docs/crafting_sa_gap.md（本檔 §5 清單為早期版本，細節以新檔為準）。
- 附錄：ML（Mondain's Legacy）item_id 缺口見 docs/crafting_ml_gap.md（ML-01 留證；串接 BLOCKED，待用戶採信權威目錄，後續卡 ML-02 FROZEN）。
