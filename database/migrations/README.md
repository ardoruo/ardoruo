# SQLite 遷移腳本（版本化資料庫）

`ardor.sqlite` **不再納入版控**。資料庫由這裡的 SQL 腳本在伺服器啟動時建立與演進。

## 執行機制

`PersistenceStorage::open()`（`src/persistence/storage.rs`）在開啟資料庫前呼叫
`persistence::migrations::apply_migrations()`：

1. 資料庫檔不存在 → 依檔名排序套用本目錄所有 `.sql`。
2. 資料庫檔已存在 → 只套用尚未記錄於 `schema_migrations` 表的腳本。
3. 每支腳本在**單一交易**內執行；失敗即整支回滾且不記錄版本。
4. 全部成功後寫入 `schema_migrations(version, applied_at)`。

腳本目錄由主檔路徑推導：`<db 目錄>/../migrations`
（例：`database/ardor_data.db/ardor.sqlite` → `database/migrations`）。

## 命名慣例

```
0001_initial_schema.sql       ← 現行 schema（由 live DB .schema 匯出）
0002_seed_reference_data.sql  ← 內建參考資料（僅系統預設設定）
0003_<描述>.sql               ← 之後每一筆 schema／資料變更
```

## 規則

- **只新增，不改已套用的腳本**：已記錄在 `schema_migrations` 的檔案內容若被改動，不會重跑，
  會造成不同環境 schema 不一致。變更請一律新增 `000N_*.sql`。
- 每支腳本必須可**從前一版狀態**套用；避免依賴 live DB 的執行期資料。
- 種子資料只放系統預設值（`ai_model_settings`、`server_runtime_config` 之類），
  **不得**包含帳號、角色、實體、房屋等玩家執行期資料。
- 手動重建：刪除 `database/ardor_data.db/ardor.sqlite*` 後啟動伺服器即可全量重建。

## 手動檢查

```bash
sqlite3 database/ardor_data.db/ardor.sqlite "select version, applied_at from schema_migrations order by version;"
```
