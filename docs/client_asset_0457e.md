# 客戶端資源探測：`0x457E`（ClassicUO 7.0.102.3）

## 探測指令

```bash
UO_DIR=<你的 UO 安裝目錄> python3 scripts/uop_asset_probe.py --self-check 0x457E 0x457D 0x457F 0x1416 0x2641
```

自檢結果：`land_hits=4244/16384`，`static_hits=39189/65536`。

## 驗證結果

| ID | Art（bytes / flags / size） | Tiledata（layer / animId / name） | 紙娃娃 Gump（男 / 女） |
| :--- | :--- | :--- | :--- |
| `0x457E` | PRESENT / 2002 / `0x740` / 49x69 | layer=20 / animId=1058 / `WingArmor Leather SO` | `51058` PRESENT / `61058` ABSENT |
| `0x457D` | PRESENT / 5454 / `0x1464` / 70x113 | layer=0 / animId=0 / `Gryphon Sculpture Ea` | `50000` ABSENT / `60000` ABSENT |
| `0x457F` | PRESENT / 1990 / `0x734` / 49x69 | layer=20 / animId=1058 / `WingArmor Leather EA` | `51058` PRESENT / `61058` ABSENT |
| `0x1416` | PRESENT / 1836 / `0x6cc` / 44x44 | layer=13 / animId=527 / `platemail` | `50527` PRESENT / `60527` PRESENT |
| `0x2641` | PRESENT / 1618 / `0x5ec` / 44x47 | layer=13 / animId=680 / `dragon breastplate` | `50680` PRESENT / `60680` PRESENT |

## 結論

- **非「整套 SA 未掛載」**：static art 命中 `39189/65536`，鄰近 `0x457D`、`0x457F` 皆存在。
- **非「0x457E 缺圖」**：`0x457E` art 存在（2002 bytes，49x69），男性紙娃娃 gump `51058` 存在。
- **具體缺口**：女性紙娃娃 gump `61058` 不存在（`0x457F` 同）。
- **索引口徑**：靜態 art ＝ `0x4000 + graphic`；先前以 raw 索引 `0x457E` 讀到 44x44 diamond 與 tiledata「broken crystals」都是錯誤偏移（tiledata 另有 512 組地磚區）。對照組 `platemail`（`0x1416`）與 `dragon breastplate`（`0x2641`）皆正確對應至已知圖資。
- **未解**：地面／背包不可見（art 存在），需伺服器端 graphic／hue 或客戶端渲染另卡處理。
