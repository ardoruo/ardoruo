# Ardor-UO: 高效能 Rust 重構方案說明書

本專案旨在通過 Rust 語言重構 ServUO 核心，利用非同步 IO 和記憶體安全特性，實現在 Linux 輕量化環境（如小主機、樹莓派）下承載百人以上併發的高效能遊戲伺服器。

---

## 一、 核心技術棧 (Technology Stack)

| 模組        | 元件                     | 說明                               |
|:--------- |:---------------------- |:-------------------------------- |
| **非同步執行時** | `Tokio`                | 驅動多核並發，處理大規模 Socket 連線。          |
| **網路層**   | `Bytes` + `Tokio-util` | 零複製記憶體管理，通過 Frame Codec 處理 UO 封包。 |
| **儲存引擎**  | `Sled`                 | 純 Rust 編寫的高效能嵌入式 KV 資料庫，替代 XML。  |
| **實體架構**  | `Bevy_ecs`             | 解決 OOP 模式下的 CPU 快取失效問題，極大提升邏輯速度。 |
| **腳本系統**  | `Rhai`                 | 輕量化指令碼語言，用於處理物品屬性與 NPC 邏輯，支援熱載入。  |
| **資源對映**  | `Memmap2`              | 將 UO 地圖檔案直接對映到地址空間，按需載入，極省記憶體。    |

---

## 二、最小粒度開發路線圖 (Milestones)

### 第一階段：核心基礎 (Bootstrap)

* **日誌與診斷**：整合 `tracing` + `tracing-appender` 實現非阻塞非同步日誌。
* **配置系統**：使用 `serde` + `toml` 載入伺服器倍率、埠及路徑。
* **優雅關機**：監聽 `SIGINT`/`SIGTERM` 訊號，確保 `sled` 資料庫安全寫入磁碟。

### 第二階段：高效能網路層 (Networking)

* **Seed 握手**：實現 4 位元組 `Seed` (0xEF) 的識別與響應。
* **UoCodec 構建**：利用 `tokio-util` 的 `Decoder` 介面處理二進位制流分包。
* **協議介面卡**：實現雙模適配，識別 `Classic Client` 與 `Enhanced Client` (3D) 。
* **解密邏輯**：實現 `Twofish` 與 `Huffman` 壓縮/解密 (僅針對需加密客戶端) 。

### 第三階段：資源與空間索引 (Assets & Spatial)

* **Asset Loader**：使用 `memmap2` 對映地圖資源，實現隨用隨讀。
* **空間索引最佳化**：引入 `Quadtree` 或 `Static Hash Grid`，將定址複雜度降至 $O(1)$ 。
* **TileData 解析**：讀取原版資源中的阻擋、高度、標誌位等屬性。

### 第四階段：世界引擎與 ECS (World Engine)

* **AOI 演算法**：實現九宮格視野裁剪 (Area of Interest)，減少網路頻寬損耗。
* **心跳時鐘 (World Tick)**：建立固定步長 (如 25ms) 的高頻時鐘。
* **移動同步**：實現玩家移動演算法與座標修正補丁。

### 第五階段：持久化與邏輯 (Logic & Persistence)

* **增量存檔**：利用 `sled` 實現即時 `KV` 儲存，摒棄 `ServUO` 的整體 `XML` 存檔模式。
* **指令碼整合**：將物品屬性與技能邏輯移至 `rhai` 指令碼。

---

## 三、 終極最佳化策略 (High Performance Strategy)

### 1. 零複製傳輸 (Zero-Copy)

利用 Rust 的生命週期管理，使資料包從網絡卡讀取到邏輯處理過程中，盡可能保持為記憶體切片（Slices），不發生資料搬運。

### 2. 多核 Region 隔離

將遊戲地圖劃分為不同的 `Region` 單元，每個單元由獨立的 ECS Schedule 執行，利用多核 CPU 分擔邏輯壓力，徹底消除 ServUO 的單執行緒瓶頸。

### 3. 極致持久化

摒棄 ServUO 傳統的整點存檔（World Save）造成的卡頓。通過 `Sled` 實現**行級增量更新**，玩家資料變動即刻非同步寫入磁碟。

---

## 四、客戶端核心版本定位 (Client Versioning)

| 類別     | 版本範圍                | 推薦核心開發版本              |
|:------ |:------------------- |:--------------------- |
| 支援上限   | 7.0.100+ (UOP 格式時期) | 7.0.102.x             |
| 支援下限   | 6.0.1.1 (MUL 格式末期)  | -                     |
| 推薦核心版本 | ClassicUO (最新穩定版)   | 使用 ClassicUO 作為唯一除錯基準 |

---

## 五、Ardor-UO：極致細粒度目錄架構

```text
Ardor-UO/
├── Cargo.toml
├── src/
│   ├── main.rs                 # 服務啟動器：初始化 Tokio 與訊號監聽
│   │
│   ├── network/                # 第二階段：高效能網路層
│   │   ├── mod.rs              # 網路層入口
│   │   ├── acceptor.rs         # 非同步 TCP Listener 監聽與 Seed 握手
│   │   ├── session.rs          # 連線會話狀態機 (Handshaking -> InGame)
│   │   ├── codec/              # 編解碼核心
│   │   │   ├── mod.rs
│   │   │   ├── uo_codec.rs     # 基於 tokio-util 的 Frame 處理
│   │   │   ├── huffman.rs      # 針對舊版協議的 Huffman 壓縮/解密
│   │   │   └── twofish.rs      # 針對加密客戶端的 Twofish 演算法
│   │   └── packets/            # 協議資料單元 (PDU)
│   │       ├── mod.rs
│   │       ├── client/         # 客戶端封包解析 (如：0x02 移動)
│   │       └── server/         # 伺服器封包封裝 (如：0x20 更新)
│   │
│   ├── world/                  # 第四階段：世界引擎 (ECS 模式)
│   │   ├── mod.rs
│   │   ├── scheduler.rs        # 25ms 固定步長的心跳時鐘 (World Tick)
│   │   ├── entities/           # 實體工廠
│   │   ├── components/         # Bevy_ecs 元件 (最小資料單元)
│   │   │   ├── transform.rs    # 座標、高度、朝向
│   │   │   ├── stats.rs        # 血量、魔力、耐力
│   │   │   └── network_sync.rs # 標記需要同步到客戶端的元件
│   │   └── systems/            # 邏輯執行器 (平行化運算)
│   │       ├── move_sys.rs     # 移動演算法與座標修正
│   │       ├── aoi_sys.rs      # 九宮格視野裁剪 (AOI)
│   │       └── logic_sys.rs    # 環境判定與過濾 (EMA/Vegas 邏輯落點)
│   │
│   ├── assets/                 # 第三階段：資源與空間索引
│   │   ├── mod.rs
│   │   ├── loader.rs           # memmap2 按需載入實作
│   │   ├── map_parser.rs       # 地圖 .mul/.uop 格式解析
│   │   ├── tile_data.rs        # 阻擋、高度、標誌位解析
│   │   └── spatial_hash.rs     # O(1) 複雜度的空間查詢索引
│   │
│   ├── persistence/            # 第五階段：持久化層
│   │   ├── mod.rs
│   │   ├── sled_db.rs          # Sled 資料庫例項封裝
│   │   └── incremental.rs      # 行級增量更新邏輯
│   │
│   ├── script_bridge/          # 指令碼驅動層
│   │   ├── mod.rs
│   │   ├── rhai_vm.rs          # Rhai 引擎繫結與熱載入
│   │   └── api/                # 暴露給指令碼的 C-API 介面
│   │
│   └── infra/                  # 基礎設施 (第一階段)
│       ├── config.rs           # Serde + TOML 配置載入
│       ├── logger.rs           # Tracing 非阻塞日誌
│       └── diagnostics.rs      # 效能監控與診斷
│
├── scripts/                    # 外部指令碼目錄 (Rhai)
└── data/                       # Sled 存檔與 UO 客戶端資源
```

---

## 六、最小粒度模組設計說明

### 1. network/codec (加解密分離)

- **目的**：將 Huffman 與 Twofish 獨立，是為了方便在 CPU 密集型任務中呼叫 Rayon 進行多執行緒並行處理。
- **優點**：即使在高頻封包下，也不會阻塞 Tokio 的非同步排程任務。

### 2. world/components (資料純粹化)

- **目的**：徹底拆分資料，例如將「座標」與「血量」分開存放。
- **優點**：提升 CPU L1/L2 Cache 命中率，解決 ServUO 中大型類別導致的快取失效問題。

### 3. assets/loader (零複製載入)

- **目的**：使用 memmap2 封裝，將地圖檔案當作記憶體直接讀取。
- **優點**：極省記憶體，即使在樹莓派上也能瞬間啟動並載入數 GB 的地圖檔案。

### 4. persistence/incremental (存檔去卡頓)

- **目的**：封裝 Sled 的非同步寫入，資料變動即刻寫入磁碟。
- **優點**：徹底取消 ServUO 的「World Save」定時存檔機制，消滅整點卡頓。

## 七、其它

Reference Repositories

- **ServUO**: [GitHub - ServUO/ServUO: An Ultima Online server emulator written in C# .NET](https://github.com/ServUO/ServUO/tree/pub57) (登入流程、封包結構)
- **ClassicUO**: [GitHub - ClassicUO/ClassicUO: ClassicUO - an open source implementation of the Ultima Online Classic Client.](https://github.com/ClassicUO/ClassicUO) (客戶端封包解析)
- **POL**: https://docs.polserver.com/packets/index.php (協議文件)

## Data Persistence and Rollback Strategy

### Background

在傳統的 ServUO 或 RunUO 架構中，回檔依賴於整點存檔產生的 `.xml` 或 `.bin` 快照檔案。由於 Sled 是基於 LSM-tree (Log-Structured Merge-tree) 架構的即時持久化資料庫，其設計初衷是「變動即寫入」以消滅卡頓。為此，ArdorUO 實現以下機制來平衡效能與資料安全：

### Feature 1: Startup Physical Backup (開發時停用)

在伺服器啟動時，複製整個 Sled 資料庫目錄作為備份。適用於計畫性維護前的安全網。

```rust
// src/infra/backup.rs
const BACKUP_ENABLED: bool = cfg!(feature = "enable-backup");

pub async fn create_backup(db_path: &Path) -> Result<(), Box<dyn Error>> {
    if !BACKUP_ENABLED {
        info!("[Backup] 功能已停用 (開發模式)");
        return Ok(());
    }

    let backup_path = db_path.with_extension(format!(
        ".backup.{}",
        chrono::Local::now().format("%Y%m%d_%H%M%S")
    ));

    tokio::fs::copy(db_path, &backup_path).await?;
    info!("[Backup] 備份已建立: {}", backup_path.display());
    Ok(())
}
```

### Feature 2: Transaction Audit Log

在寫入 Sled 的同時，將關鍵操作（交易、轉帳、怪物掉落）非同步寫入 Append-only 日誌檔案。若發現外掛洗錢，可根據日誌追蹤受影響帳號，僅對特定玩家進行「定向回檔」，而非全服回檔。

```rust
// src/persistence/audit_log.rs
use tokio::sync::mpsc;
use std::io::Write;

pub struct AuditLog {
    tx: mpsc::Sender<AuditEvent>,
    _handle: tokio::task::JoinHandle<()>,
}

pub enum AuditEvent {
    Trade {
        from_account: String,
        to_account: String,
        amount: u64,
        timestamp: u64,
    },
    Drop {
        account: String,
        item_id: u32,
        amount: u32,
        monster_serial: u32,
    },
}

impl AuditLog {
    pub fn new(log_path: &Path) -> Self {
        let (tx, mut rx) = mpsc::channel(1000);
        let log_path = log_path.to_path_buf();

        let handle = tokio::spawn(async move {
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .await
                .expect("無法開啟審計日誌");

            while let Some(event) = rx.recv().await {
                let line = format!("{}\n", serde_json::to_string(&event).unwrap());
                file.write_all(line.as_bytes()).await.unwrap();
            }
        });

        Self { tx, _handle: handle }
    }

    pub async fn log(&self, event: AuditEvent) {
        self.tx.send(event).await.unwrap();
    }
}
```

#### Targeted Rollback Strategy

```rust
// src/persistence/rollback.rs
use sled::Batch;

pub async fn rollback_account(
    db: &sled::Db,
    account: &str,
    target_time: u64,
) -> Result<(), Box<dyn Error>> {
    // 1. 讀取 Audit Log，找出 target_time 之後的所有操作
    // 2. 構建反向 Batch，將資料還原
    // 3. 執行 Batch：確保「要麼全部寫入，要麼全部失敗」

    let mut batch = Batch::default();
    // ... 填充需要回滾的鍵值對 ...

    db.apply_batch(batch)?;
    info!("[Rollback] 帳號 {} 已回檔至 {}", account, target_time);
    Ok(())
}
```

### Feature 3: Rhai Script Auto-Snapshot (可選，待評估)

透過 Rhai 指令碼攔截非法邏輯，並在資料汙染前觸發自動快照。當前為可選功能，需進一步評估效能影響。

```rust
// src/core/rhai_snapshot.rs
#[cfg(feature = "rhai-snapshot")]
pub async fn try_snapshot(
    engine: &rhai::Engine,
    ctx: &rhai::Scope,
    operation: &str,
) -> bool {
    if operation == "suspicious_transfer" {
        // 觸發即時快照
        create_snapshot().await;
        return true;
    }
    false
}
```
