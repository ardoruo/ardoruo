# ArdorUO Web 管理後台維運與部署指南

本文件說明 `ardor-uo` Web 管理後台（`src/web_admin/`、`web-admin/`）的部署、設定、認證權限、API 端點與日常維運流程。內容以目前程式碼實際掛載的路由與行為為準；未掛載的端點一律由 API fallback 回傳 JSON `404`。

相關文件：

- `settings.toml`：伺服器與 `[web_admin]` 設定。
- [`WEB_TASKS.md`](../../ardor-uo-server/WEB_TASKS.md)：Web 管理後台開發任務與進度。
- `docs/OPERATIONS.md`：`ops_admin` 備份、還原、審計與定向回檔。

> **安全原則**：管理後台預設停用、僅綁定 loopback，且未設定 Token 時拒絕所有請求。對外提供服務時，請置於 TLS 反向代理之後，不要直接暴露管理埠。

---

## 1. 架構與邊界

```text
瀏覽器 / web-admin
        │  HTTP + Authorization: Bearer <token>
        ▼
Axum 管理服務（獨立 Tokio 任務，預設 127.0.0.1:8080）
        │
        ├─ CORS → 稽核中介層 → Bearer 認證 → 角色守衛 → Handler
        │
        ├─ 查詢／寫入 SQLite、檔案系統：tokio::task::spawn_blocking
        │
        └─ AdminBridge（有界 mpsc，容量 256）
                 │  指令 + oneshot 回應，預設逾時 5 秒
                 ▼
           Bevy ECS Tick 迴圈（遊戲主迴圈，每 Tick 最多處理 32 筆管理指令）
```

重點：

- 管理 HTTP 服務與遊戲 TCP 服務（預設 `2593`）是兩個獨立任務；管理服務失敗不會直接終止遊戲主迴圈。
- HTTP Handler **不持有、也不鎖定** Bevy ECS `World`，只透過 `AdminBridge` 傳送指令。
- ECS Tick 內不做阻塞式磁碟 I/O、不 `.await`、不執行阻塞式推論；推論與持久化都在背景任務或阻塞執行緒池完成。
- SQLite 採 WAL 模式。`[database].path` 是**目錄**，實際主檔為 `<database.path>/ardor.sqlite`，伴隨 `-wal`、`-shm` 檔。

---

## 2. 部署

### 2.1 前置需求

- Rust 工具鏈（Edition 2024）與本專案相依套件。
- Node.js／npm（僅前端建置需要）。
- 可寫入的資料庫目錄、備份目錄與稽核目錄。
- 若對外服務：TLS 反向代理（Nginx、Caddy 等）。

### 2.2 建置

```bash
# 後端
cargo build --release

# 前端（產出 web-admin/dist）
cd web-admin
npm ci
npm run build
cd ..
```

前端開發模式：

```bash
cd web-admin
npm run dev
```

Vite 預設監聽 `5173`，並將 `/api` 代理至 `http://127.0.0.1:8080`。開發時不需要額外設定 CORS；若前端獨立部署到其他來源，才需要設定 `cors_origins`。

### 2.3 設定 `settings.toml`

```toml
[server]
host = "0.0.0.0"
port = 2593

[database]
# 目錄；實際 SQLite 主檔為 database/ardor_data.db/ardor.sqlite
path = "database/ardor_data.db"

[operations]
backup_dir = "database/backups"
audit_log_path = "database/audit/audit.jsonl"
backup_retention = 14

[web_admin]
enabled = true
bind_addr = "127.0.0.1:8080"
admin_token = ""                 # 建議改用 ARDOR_ADMIN_TOKEN 環境變數
# viewer_token = ""              # 選填；唯讀 Token
cors_origins = []                # 空清單 = 僅同源
static_dir = "web-admin/dist"    # 由管理服務直接提供前端靜態檔
audit_log_path = "database/audit/admin_audit.jsonl"
```

安全預設值：

| 欄位 | 預設 | 說明 |
|---|---|---|
| `enabled` | `false` | 未啟用時完全不啟動管理 HTTP 服務。 |
| `bind_addr` | `127.0.0.1:8080` | 僅 loopback；對外請用反向代理。 |
| `admin_token` | 空 | 空值代表未設定，**所有管理請求都會被拒絕**。 |
| `viewer_token` | 空 | 空值代表停用唯讀角色。 |
| `cors_origins` | `[]` | 空清單僅允許同源；`["*"]` 允許任意來源；否則為精確來源清單。 |
| `static_dir` | `None` | 未設定時只提供 API，不提供 SPA 靜態資源。 |
| `audit_log_path` | `database/audit/admin_audit.jsonl` | 管理操作稽核 JSONL。 |

### 2.4 環境變數

| 變數 | 對應設定 | 行為 |
|---|---|---|
| `ARDOR_ADMIN_TOKEN` | `[web_admin].admin_token` | 優先於 `settings.toml`；前後空白會去除，空字串或全空白視為未提供。讀取設定檔後套用，需重啟才生效。 |

`viewer_token` 目前沒有環境變數覆寫，請由 `settings.toml` 設定。Token 不建議寫入版本控制；正式環境請使用服務管理員（systemd、launchd、容器 secret 等）注入。

產生高強度 Token：

```bash
openssl rand -hex 32
```

### 2.5 啟動與驗證

```bash
export ARDOR_ADMIN_TOKEN="$(openssl rand -hex 32)"
./start_server.sh
```

啟動後日誌會出現管理服務位址，例如：

```text
🌐 Web 管理後台 HTTP 服務已啟動 address=127.0.0.1:8080
```

健康檢查（健康檢查同樣需要 Token）：

```bash
curl -sS \
  -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/health
```

預期回應：

```json
{
  "status": "ok",
  "server_name": "ardor-uo",
  "version": "0.x.x",
  "uptime_seconds": 12,
  "ecs_alive": true,
  "ecs_time_ms": 34567
}
```

`ecs_alive` 為 `true` 才代表管理層能透過 `AdminBridge` 與 ECS Tick 迴圈通訊。

### 2.6 反向代理與獨立前端

建議部署方式：

- 管理服務只綁定 `127.0.0.1:8080`。
- 由 Nginx／Caddy 終止 TLS，將 `/api/` 與靜態首頁代理至管理服務。
- 僅允許管理員網段或 VPN 存取。
- 不要在反向代理層快取 API 回應。

Nginx 範例：

```nginx
server {
    listen 443 ssl;
    server_name admin.example.com;

    # ssl_certificate ...; ssl_certificate_key ...;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

稽核日誌會優先解析 `X-Forwarded-For` 的第一個位址，其次 `X-Real-IP`，最後才使用連線位址；反代務必覆寫而非附加不可信來源。

若前端獨立部署（非由 `static_dir` 提供），需要：

1. 將前端 API Base URL 指向管理服務的 `/api`。
2. 在 `cors_origins` 加入前端來源，例如 `["https://admin.example.com"]`。
3. 前端登入時輸入 admin 或 viewer Token；Token 儲存在瀏覽器 `localStorage`（預設）或 `sessionStorage`，每次請求自動附帶 Bearer 標頭。

---

## 3. 認證與權限分級

### 3.1 角色

| 角色 | Token 來源 | 權限 |
|---|---|---|
| `admin` | `admin_token` 或 `ARDOR_ADMIN_TOKEN` | 完整查詢與寫入，包含封號、踢線、拆除房屋、腳本熱重載、AI 配額調整。 |
| `viewer` | `viewer_token` | 僅允許 `GET`／`HEAD`／`OPTIONS`；任何 `POST`／`PUT`／`PATCH`／`DELETE` 回傳 `403`。 |
| 未驗證 | 無效或缺少 Token | 一律 `401`。 |

規則：

- 必須先設定非空白的 `admin_token`；`admin_token` 為空時，即使設定了 `viewer_token`，所有請求仍會被拒絕。
- Token 使用固定時間位元組比對，避免時序攻擊。
- 所有 `/api/v1/*` 端點（包含 `/health`）都要認證。
- 寫入權限由全域中介層統一攔截，不依賴個別 Handler 自行檢查。
- 稽核日誌的 `operator` 會記錄 `admin`、`viewer` 或 `unknown`。

### 3.2 常見狀態碼

| 狀態碼 | 意義 | 常見原因 |
|---|---|---|
| `400` | 請求格式或參數錯誤 | JSON 格式錯誤、數值越界、缺少必要欄位、ID 無法解析。 |
| `401` | 未授權 | Token 未設定、未帶 `Authorization`、格式不是 `Bearer <token>`、Token 錯誤。 |
| `403` | 已驗證但權限不足 | viewer 執行寫入、操作內核腳本、路徑逃逸。 |
| `404` | 資源或端點不存在 | 角色／房屋／腳本／NPC 不存在、未知 API。 |
| `409` | 狀態衝突 | 熱備份已在執行、腳本檔名重複。 |
| `422` | 語意／語法錯誤 | Rhai 預編譯失敗。 |
| `500` | 內部錯誤 | SQLite 讀寫、檔案權限、備份失敗。 |
| `503` | 後端暫時不可用 | ECS 未回應、橋接逾時／關閉／背壓、子系統未掛載。 |

統一錯誤格式：

```json
{
  "code": "service_unavailable",
  "message": "ECS 世界未回應健康檢查",
  "details": "response timed out after 5s"
}
```

`details` 欄位恆存在，無細節時為 `null`。

### 3.3 Token 輪替

1. 產生新 Token。
2. 更新環境變數或 `settings.toml`。
3. 重啟伺服器（管理服務狀態在啟動時建立）。
4. 前端以新 Token 重新登入。
5. 確認舊 Token 已無法通過 `GET /api/v1/health`。

---

## 4. API 端點總覽

Base URL：`/api/v1`

必要標頭：

```http
Authorization: Bearer <token>
Content-Type: application/json   # 有 JSON 主體時
```

ID 格式：

- 角色／玩家：十進位、`0x` 十六進位，或 `character:`／`entity_id:`／`serial:` 前綴。
- 房屋：十進位、`0x` 十六進位，或 `house:`／`house_id:` 前綴。
- 物品：十進位或 `0x` 十六進位序列號。
- NPC AI：序列號（十進位／`0x`／`serial:`）、`entity_id:<bits>` 或 `template:<id>`。
- 腳本：相對於 `scripts/` 的路徑，例如 `custom/arena.rhai`；路徑可含 `/`，請逐段 URL 編碼。

### 4.1 端點清單

| 方法 | 路徑 | 角色 | 用途 |
|---|---|---|---|
| `GET` | `/health` | admin／viewer | 管理服務與 ECS 存活檢查。 |
| `GET` | `/system/metrics` | admin／viewer | CPU、記憶體、線上人數、實體數、Tick 延遲、SQLite 大小、上次存檔。 |
| `POST` | `/system/save` | admin | 觸發世界存檔＋SQLite 熱備份。 |
| `GET` | `/system/backups` | admin／viewer | 列出備份 manifest（新到舊）。 |
| `GET` | `/config/game` | admin／viewer | 讀取全域遊戲參數。 |
| `PUT` | `/config/game` | admin | 驗證、持久化並熱套用全域參數。 |
| `GET` | `/accounts` | admin／viewer | 帳號分頁搜尋（`q`、`page`、`page_size`）。 |
| `PATCH` | `/accounts/{id}` | admin | 封號／解封、調整權限等級。`id` 為帳號名稱。 |
| `GET` | `/characters/{id}` | admin／viewer | 角色屬性、技能、背包／銀行、名下房屋聚合。 |
| `POST` | `/players/{id}/kick` | admin | 踢除線上角色。 |
| `POST` | `/players/{id}/rescue` | admin | 救援傳送至安全點或指定座標。 |
| `POST` | `/world/broadcast` | admin | 全服系統廣播。 |
| `GET` | `/houses` | admin／viewer | 全服房屋查詢與篩選。 |
| `DELETE` | `/houses/{id}` | admin | 強制拆除房屋並回收物件。 |
| `GET` | `/spawners` | admin／viewer | 刷怪點清單、存活數與重生倒數（支援 `map`、`keyword` 篩選）。 |
| `POST` | `/spawners/{id}/respawn` | admin | 強制重置並立即補點指定刷怪點。 |
| `GET` | `/items/trace` | admin／viewer | 依序列號追蹤物品所在位置、持有者與容器歸屬鏈。 |
| `GET` | `/economy/summary` | admin／viewer | 全服金幣分布與高價值物資快照。 |

| `GET` | `/scripts` | admin／viewer | 腳本清單、狀態、效能。 |
| `POST` | `/scripts` | admin | 在 `custom/` 下新增腳本。 |
| `GET` | `/scripts/{*id}` | admin／viewer | 讀取單一腳本原始碼。 |
| `PUT` | `/scripts/{*id}` | admin | 預編譯、備份、原子寫入與 AST 熱替換。 |
| `PATCH` | `/scripts/{*id}/toggle` | admin | 啟用／停用非內核腳本。 |
| `DELETE` | `/scripts/{*id}` | admin | 刪除非內核腳本。 |

> 所有 `world-ops`（刷怪點、物品追蹤、經濟審計）相關端點皆已掛載；若前端或腳本呼叫未掛載的 `/api/v1/*`，會收到 JSON `404`，不會回傳 SPA 的 `index.html`。

### 4.2 查詢參數與請求主體摘要

#### 系統與設定

- `GET /system/metrics`：無參數。回應包含 `cpu_usage_percent`、`process_memory_bytes`、`system_total_memory_bytes`、`system_used_memory_bytes`、`connected_players`、`entity_count`、`tick`、`sqlite`、`last_save`。
- `GET /system/backups`：回傳 `BackupManifest[]`，欄位包含 `backup_id`、`created_at_ms`、`source_path`、`file_name`、`size_bytes`、`checksum_md5`、`sqlite_integrity`、`schema_version`。
- `GET /config/game`：尚無持久化紀錄時回傳預設值。
- `PUT /config/game`：主體為 `GameRuntimeConfig`：

```json
{
  "skill_cap": 100.0,
  "stat_cap": 225,
  "skill_gain_multiplier": 1.0,
  "murder_decay_hours": 8.0,
  "world_save_interval_secs": 300
}
```

#### 帳號、角色與玩家

- `GET /accounts?q=&page=1&page_size=20`：`q` 比對帳號名稱與電子郵件；`page_size` 上限 200。回應嚴格遮蔽 `password_hash`、`session_key`、`session_expiry`。
- `PATCH /accounts/{id}`：主體至少包含一項：

```json
{ "status": "Banned", "access_level": "GameMaster" }
```

  `status` 可為 `Active`、`Banned`、`Suspended`、`Inactive`；`access_level` 可為 `Player`、`Counselor`、`GameMaster`、`Seer`、`Administrator`、`Owner`。封號時會嘗試踢除該帳號所有線上會話；若橋接關閉，回應會帶 `kick_warning`。
- `GET /characters/{id}`：回傳 `stats`、`skills`、`location`、`online`、`backpack_gold`、`bank_gold`、`total_gold`、`backpack_items`、`bank_items`、`houses`。
- `POST /players/{id}/kick`：主體可省略，或 `{ "reason": "違規行為" }`。
- `POST /players/{id}/rescue`：主體可省略（預設 Britain `(1438, 1695, 0, map 0)`），或提供 `x`、`y`、`z`、`map_id`；一旦提供任一欄位，`x` 與 `y` 必須同時存在。
- `POST /world/broadcast`：`{ "message": "公告內容", "hue": 946 }`；訊息去除前後空白後必須為 1–256 個 Unicode 字元；`hue` 缺省為 `0x03B2`。

#### 房屋

- `GET /houses?owner=&map=&aging=&page=1&page_size=20`：
  - `owner`：屋主序列號（十進位／`0x`）或名稱模糊比對。
  - `map`：地圖 ID。
  - `aging`：`unknown`、`active`、`idle`、`condemned`。
  - `page_size` 上限 200。
- `DELETE /houses/{id}?refund_to_bank=true`：拆除並回收儲物箱、Lockdown／Secure 與地面物品；`refund_to_bank=false` 時改放安全回收箱。回應包含 `removed_entities`、`recovered_items`、`recovered_containers`、`refunded_to_bank`、`target_container_serial`。

#### 世界運維（刷怪點／物品追蹤／經濟審計）

- `GET /spawners?map=&keyword=`：
  - `map`：地圖 ID（`0`–`5`）。
  - `keyword`（別名 `q`）：比對刷怪點 ID 或生成條目名稱。
  - 回應 `total` 與 `spawners[]`，每筆包含 `spawn_id`、`map_id`、`x`／`y`／`z`、`max_count`、`live_count`、`pending_respawn`、`next_respawn_ms`、`min_delay_s`／`max_delay_s` 與 `entry_names`。
- `POST /spawners/{id}/respawn`：強制重置指定刷怪點的重生計時並立即補點；找不到刷怪點回 `404`。回應 `spawn_id`、`scheduled`、`live_count`、`max_count`。
- `GET /items/trace?serial=<serial>`：`serial` 支援十進位或 `0x` 十六進位（例如 `0x40001234`）。
  - 找到時 `found=true`，回傳 `item_id`、`name`、`amount`、`hue`、`value`、`location_kind`（`ground`／`backpack`／`bank`／`house_secure` 等）、座標、`owner_serial`／`owner_name`／`owner_online`、`container_serial`／`container_name` 與 `chain`（由內而外的容器／持有者鏈）。
  - 查無資料時仍回 `200`，`found=false`，前端顯示「查無此物品」。
  - `serial` 格式錯誤回 `400`。
- `GET /economy/summary`：
  - 回傳 `snapshot_at_ms`、`total_gold`、`gold_stack_count`、`gold_by_location[]`、`total_items`、`high_value_threshold`、`high_value_item_count`、`high_value_total_value` 與 `high_value_items[]`（依總價值排序，最多 20 筆）。
  - 金幣判定以 `Item.item_id == 0x0EED` 累計 `amount`；高價值門檻預設單件價值 `10000`。


- `PUT /ai/npcs/{id}?scope=entity|template`：主體為 `NpcAiConfig`：

```json
{
  "mode": "goap",
  "utility_ai": {
    "attack_weight": 0.35,
    "flee_weight": 0.25,
    "heal_weight": 0.2,
    "patrol_weight": 0.2,
    "curve_coefficient": 1.0,
    "response_curve": "linear"
  },
  "goap": {
    "goals": [
      { "goal": "flee", "priority": 90 },
      { "goal": "attack", "priority": 80 },
      { "goal": "heal", "priority": 70 },
      { "goal": "patrol", "priority": 50 }
    ],
    "max_plan_depth": 8
  }
}
```

  未指定 `scope` 時：純數字／`0x`／`serial:` 視為單體序列號；`entity_id:<bits>` 視為 ECS 實體位元；`template:<id>` 或其他字串視為範本 ID。



#### Rhai 腳本

- `GET /scripts`：回傳腳本 ID、路徑、分類、狀態、狀態燈號、是否內核、平均執行毫秒、執行次數、最後載入時間與錯誤。
- `GET /scripts/{*id}`：回傳摘要＋`content`、`size_bytes`、`sha256`（尚未計算時為 `null`）。
- `POST /scripts`：

```json
{ "id": "custom/arena.rhai", "content": "fn main() { 42 }" }
```

  僅允許在 `custom/` 下建立 `.rhai`；重複檔名回 `409`；語法錯誤回 `422`。
- `PUT /scripts/{*id}`：

```json
{ "content": "fn main() { 43 }" }
```

  先預編譯，成功才原子寫入；既有檔案先備份為 `<name>.rhai.bak`。內核腳本僅允許改內容，且強制備份。
- `PATCH /scripts/{*id}/toggle`：切換 `.rhai`／`.rhai.disabled`，卸載或重新載入 AST。內核腳本回 `403`。
- `DELETE /scripts/{*id}`：卸載並刪除自訂腳本。內核腳本回 `403`，成功回 `204`。

---

## 5. 維運操作流程

### 5.1 全域參數熱更新

1. `GET /api/v1/config/game` 取得目前值。
2. 修改欄位並確認落在合法範圍：

| 欄位 | 合法範圍 | 預設 |
|---|---|---|
| `skill_cap` | `0.0–1000.0` | `100.0` |
| `stat_cap` | `1–10000` | `225` |
| `skill_gain_multiplier` | `0.0–1000.0` | `1.0` |
| `murder_decay_hours` | `> 0` 且 `<= 87600` | `8.0` |
| `world_save_interval_secs` | `1–604800` | `300` |

3. `PUT /api/v1/config/game`。
4. 後端流程：`validate()` → `spawn_blocking` 寫入 SQLite `server_runtime_config` → `AdminBridge` 熱套用 ECS `Resource` 與自動存檔間隔。
5. 以 `GET` 再次確認；重啟後會從 SQLite 還原。

失敗處理：

- `400`：數值越界或 NaN／無限大；不會落盤，也不會改動 ECS。
- `500`：SQLite 寫入失敗。
- `503`：ECS 未在逾時內套用；設定可能已落盤，請稍後重試並確認 ECS 狀態。

### 5.2 Rhai 腳本熱重載

標準流程（前端「Rhai 腳本」頁）：

1. `GET /api/v1/scripts` 選擇腳本。
2. `GET /api/v1/scripts/{*id}` 讀取原始碼。
3. 編輯後按「儲存並熱重載」，前端呼叫 `PUT /api/v1/scripts/{*id}`。
4. 後端依序執行：
   - 獨立 Rhai 引擎預編譯（無副作用）。
   - 失敗回 `422`，`details` 包含行號、欄號與訊息；磁碟舊檔與記憶體舊 AST 均不變。
   - 成功後在 `spawn_blocking` 將舊版備份為 `<name>.rhai.bak`，寫入同目錄暫存檔、`sync_all`，再原子 `rename`。
   - 更新 `ScriptCache` 與 `ScriptRegistry`，新 AST 立即生效。
5. 回應包含 `compile_time_ms`、`sha256` 與 `backup_path`。

內核腳本保護：

- 內核範圍：`scripts/core/`、`scripts/world/`、`scripts/systems/`。
- 允許 `PUT` 修改內容（強制 `.bak`）。
- 嚴禁 `PATCH .../toggle`、`DELETE` 與改名；一律 `403`。
- 僅 `scripts/custom/` 可自由新增、停用、刪除。

建議：

- 先在測試環境驗證腳本，再對正式環境熱重載。
- 保留 `.bak` 與版本控制；熱重載後觀察 Tick 延遲與錯誤日誌。
- 若需回滾，將 `.bak` 內容以 `PUT` 送回（仍會再產生一份 `.bak`）。

### 5.3 熱備份

觸發：

```bash
curl -sS -X POST \
  -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/system/save
```

流程：

1. 以單例旗標防重入；已在執行時立即回 `409 Conflict`，不排隊。
2. `AdminBridge` 要求 ECS 於 Tick 內派發增量世界快照（僅派發，不阻塞主迴圈）。
3. 等待背景快照管線 flush（預設逾時 30 秒）與 SQLite 寫入佇列落盤（WAL checkpoint）。
4. 在 `spawn_blocking` 執行 `VACUUM INTO` 熱備份與 `PRAGMA integrity_check`。
5. 產出 `<backup_id>.sqlite` 與 `<backup_id>.manifest.json` 於 `[operations].backup_dir`。
6. 回應攤平 manifest 欄位，並附 `total_duration_ms`、`world_save_duration_ms`、`flush_duration_ms`、`backup_duration_ms`。

查詢：

```bash
curl -sS \
  -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/system/backups
```

注意：

- 熱備份可在伺服器運作中執行；**還原不可在運作中進行**。
- 還原、驗證與保留策略請使用 `ops_admin`，並先停止伺服器：

```bash
cargo run --bin ops_admin -- verify database/backups/<backup>.sqlite
cargo run --bin ops_admin -- restore database/backups/<backup>.sqlite
```

- 還原前請確認 `-wal`、`-journal` 狀態與磁碟空間，詳見 `docs/OPERATIONS.md`。
- 若備份失敗，檢查磁碟空間、目錄權限與 SQLite 鎖定狀態；`integrity_check` 非 `ok` 的備份不可用於還原。


   - 平均決策耗時上升但 ECS Tick 未受拖累：屬預期，因推論在背景執行。

參數範圍：

- Utility AI 權重：`0.0–1.0`；曲線係數：`0.1–8.0`。
- GOAP：目標數 `1–32`、優先級 `1–100`、最大深度 `1–32`，目標不可重複。


### 5.5 帳號、玩家與房屋處置

- 封號：`PATCH /api/v1/accounts/{username}`，主體 `{ "status": "Banned" }`；會同步嘗試踢除線上會話。
- 解封：`{ "status": "Active" }`。
- 權限調整：`{ "access_level": "GameMaster" }`。
- 踢線：`POST /api/v1/players/{character_id}/kick`。
- 救援：`POST /api/v1/players/{character_id}/rescue`；預設 Britain，亦可指定座標。
- 廣播：`POST /api/v1/world/broadcast`。
- 房屋拆除：`DELETE /api/v1/houses/{id}?refund_to_bank=true`；請先確認屋主、座標與回收去向，這是不可逆操作。

所有寫入類操作都會自動寫入管理稽核日誌。

### 5.6 世界運維（刷怪點、物品追蹤、經濟審計）

世界運維頁（`world-ops`）提供三個分頁：

1. **刷怪點管理**：`GET /api/v1/spawners` 列出 ID、座標、地圖、生成條目、存活／上限與下次重生倒數；可按地圖或關鍵字篩選。點擊「一鍵重生」呼叫 `POST /api/v1/spawners/{id}/respawn`，後端於 ECS Tick 內重置空槽位的重生計時並立即補點，完成後前端自動重新整理。
2. **物品 Serial 追蹤**：輸入十進位或 `0x` 十六進位序列號呼叫 `GET /api/v1/items/trace`，顯示位置類別（地面／背包／銀行／房屋 Secure 等）、持有者與容器歸屬鏈、座標與持有者在線狀態。角色詳情「背包與銀行」分頁的 Serial 可直接點擊跳轉並帶入查詢。
3. **經濟總量快照**：`GET /api/v1/economy/summary` 顯示流通金幣總額與各位置分布、高價值物資件數／總值與前 20 筆明細；高價值物資的 Serial 可點擊跳至物品追蹤。

注意：

- 物品追蹤僅涵蓋**執行期世界**中的實體；離線、已銷毀或僅存在於持久化快照的物品會回報 `found=false`。
- 一鍵重生只影響指定刷怪點，不會加速其他生態的重生節奏。
- 經濟快照為即時記憶體統計，非資料庫彙總；大量實體時仍由 ECS Tick 內同步計算，必要時請留意 Tick 延遲。

---

## 6. 架構紅線

1. **HTTP 層不得持有或鎖定 Bevy ECS `World`**：一律經 `AdminBridge` 有界通道與 `oneshot` 回應；容量 256、預設逾時 5 秒。
2. **不得使用無界通道**：避免 ECS 停擺時記憶體無限成長。
3. **不得在 async 任務或 ECS Tick 內執行阻塞式 I/O**：SQLite、檔案系統、備份一律 `tokio::task::spawn_blocking`。
4. **非測試程式碼不得 `.unwrap()`／`.expect()`／`panic!()`**：可預期錯誤一律轉為 `Result` 或統一 `ApiError`。
5. **不得修改唯讀保護區**：`src/core/rpx.rs`、`src/core/link_table.rs`、`src/network/codec.rs`、`src/network/huffman_table.rs`。
6. **內核腳本硬性保護**：`scripts/core/`、`scripts/world/`、`scripts/systems/` 不可停用、刪除或改名；內容更新必須備份。
7. **API 與靜態資源分離**：未知 `/api/v1/*` 必須回 JSON `404`，不可被 SPA `index.html` 回退吞掉。
8. **稽核只記錄必要中繼資料**：不得寫入 Token、密碼雜湊或完整敏感內容。
9. **SQLite 單一寫入者原則**：WAL 模式仍應避免多程序同時寫入；還原與維護請先停機。

---

## 7. 稽核與觀測

### 7.1 管理稽核日誌

- 路徑：`[web_admin].audit_log_path`，預設 `database/audit/admin_audit.jsonl`。
- 格式：JSONL，每行一筆。
- 只攔截 `POST`、`PUT`、`PATCH`、`DELETE`；`GET` 查詢不寫入。
- 寫入由有界 `mpsc`（容量 1024）背景任務執行；佇列滿或寫入失敗僅記錄 warning，不影響請求。

欄位：

```json
{
  "timestamp_utc8": "2026-12-06T02:00:00+08:00",
  "client_ip": "203.0.113.10",
  "operator": "admin",
  "method": "PUT",
  "path": "/api/v1/config/game",
  "action_type": "update",
  "target_id": null,
  "status_code": 200,
  "latency_ms": 12
}
```

### 7.2 系統指標

`GET /api/v1/system/metrics` 適合接入監控：

- `tick.average_ms`、`tick.p95_ms`、`tick.max_ms`：ECS Tick 延遲。
- `connected_players`、`entity_count`：負載與世界規模。
- `sqlite.main_bytes`、`sqlite.wal_bytes`、`sqlite.shm_bytes`、`sqlite.total_bytes`：資料庫成長。
- `last_save.last_saved_at_unix_ms`、`last_save.last_duration_ms`：存檔健康度。

建議告警：

- Tick P95 持續超過 Tick 預算（40Hz 約 25ms）。
- `last_save` 超過預期間隔仍未更新，或耗時異常上升。
- SQLite 總大小快速成長、`-wal` 長期過大。
- 503 比例上升、`AdminBridge` 逾時增加。

---

## 8. 故障排查

| 症狀 | 可能原因 | 處理 |
|---|---|---|
| 管理埠沒有監聽 | `enabled = false`、`bind_addr` 被占用、綁定失敗 | 確認設定；`lsof -i :8080`；查看 `❌ Web 管理後台無法綁定位址` 日誌。 |
| 所有請求 `401` | `admin_token` 未設定、環境變數空白、Token 前後有空白、標頭格式錯誤 | 設定 `ARDOR_ADMIN_TOKEN` 或 `admin_token` 後重啟；確認 `Authorization: Bearer <token>`。 |
| 只有 viewer 請求失敗 | 使用 viewer Token 執行寫入 | 改用 admin Token；viewer 僅供查詢。 |
| 未知 API 回 `404` | 端點未掛載或路徑拼錯 | 對照本文件端點表；確認回應為 JSON 而非 `index.html`。 |
| `503` 且訊息為 ECS 未回應 | ECS Tick 停擺、橋接逾時／關閉／背壓 | 檢查遊戲主迴圈、Tick 指標與日誌；必要時重啟。 |
| 子系統回 `503` | 設定儲存、腳本服務、備份服務或 AI runtime 未掛載 | 檢查啟動日誌與 `main.rs` 接線；確認 SQLite 初始化成功。 |
| `POST /system/save` 回 `409` | 已有熱備份執行中 | 等待目前備份完成；檢查是否有重複點選或前次卡住。 |
| 腳本 `PUT` 回 `422` | Rhai 語法錯誤 | 依 `details` 的行／欄修正；舊版 AST 仍運作，不會被覆蓋。 |
| 腳本操作回 `403` | 對內核腳本停用／刪除／改名，或路徑逃逸 | 內核腳本僅允許改內容；自訂腳本請放 `scripts/custom/`。 |
| 腳本 `POST` 回 `409` | 檔名重複 | 改用其他檔名或先刪除舊檔。 |
| `500` 讀取 SQLite 大小失敗 | `[database].path` 指錯、目錄或檔案權限不足 | 確認實際主檔為 `<path>/ardor.sqlite`；檢查目錄權限與磁碟。 |
| `500` 設定／儲存失敗 | SQLite 鎖定、毀損、WAL 異常 | 停止伺服器後檢查 `-wal`／`-shm`；使用備份還原；不要手動刪除使用中的 WAL。 |
| 備份失敗 | 磁碟空間不足、權限、`VACUUM INTO` 失敗、完整性檢查失敗 | 清理空間；確認備份目錄可寫；以 `ops_admin verify` 檢查；必要時停機備份。 |
| 前端空白或 API 404 | `static_dir` 未設定、`dist` 未建置、Base URL 錯誤 | 執行 `npm run build`；確認 `static_dir` 指向 `web-admin/dist`；檢查瀏覽器 Network。 |
| 瀏覽器 CORS 錯誤 | 前端來源不在 `cors_origins` | 加入精確來源；避免在生產環境使用 `*`。 |
| 稽核檔沒有新紀錄 | 只執行 GET、路徑不可寫、佇列滿 | 確認操作為寫入類；檢查目錄權限與伺服器 warning 日誌。 |

| Tick 延遲上升 | 世界實體過多、腳本過重、磁碟 I/O 阻塞 | 查看 `/system/metrics`；檢查腳本效能與 SQLite 大小；確認無阻塞 I/O 進入 Tick。 |

---

## 9. 上線前檢查清單

- [ ] `[web_admin].enabled = true` 且 `bind_addr` 僅綁定 loopback 或受控網段。
- [ ] 已設定高強度 `admin_token`；必要時另設 `viewer_token`。
- [ ] Token 未提交至版本控制，且已透過 secret 管理注入。
- [ ] `cors_origins` 僅包含必要來源。
- [ ] `static_dir` 指向已建置的 `web-admin/dist`。
- [ ] 稽核目錄與備份目錄可寫入，磁碟空間充足。
- [ ] `GET /api/v1/health` 回 `200` 且 `ecs_alive: true`。
- [ ] 以 viewer Token 驗證寫入回 `403`。
- [ ] 已演練手動熱備份與離線還原。
- [ ] 已設定 Tick、存檔、SQLite 大小與 503 比例告警。
- [ ] 已確認唯讀保護區與內核腳本未被繞過。

---

## 10. 快速指令附錄

```bash
# 健康檢查
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/health

# 系統指標
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/system/metrics

# 手動存檔＋熱備份
curl -sS -X POST -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/system/save

# 讀取全域設定
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/config/game

# 查詢智能 NPC
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  "http://127.0.0.1:8080/api/v1/ai/npcs?mode=goap"

# 查詢 AI 算力與熔斷狀態
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/ai/metrics

# 列出腳本
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/scripts

# 列出刷怪點（可加 ?map=0&keyword=orc）
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/spawners

# 一鍵重生指定刷怪點
curl -sS -X POST -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/spawners/britain_graveyard/respawn

# 依 Serial 追蹤物品（十進位或 0x）
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  "http://127.0.0.1:8080/api/v1/items/trace?serial=0x40001234"

# 全服經濟總量快照
curl -sS -H "Authorization: Bearer ${ARDOR_ADMIN_TOKEN}" \
  http://127.0.0.1:8080/api/v1/economy/summary
```
