# 📦 Ardor-UO 通訊層：封包封裝與緩衝區規範

為了實現「零複製 (Zero-copy)」與「極速相容」，我們在適配層採用 **「雙緩衝與靜態對映（Dual-Buffer & Static Mapping）」** 策略。

## 一、 核心緩衝區流程 (Buffer Workflow)

1. **邏輯資料讀取**：從 `.rpx` 解壓縮對應區塊到「執行緒區域性緩衝區（Thread-local Buffer）」。

2. **連結表檢索**：查詢 `adapter_index` 獲取舊版 ID 與線性座標偏移量。

3. **封包組裝**：在「傳送緩衝區（Send Buffer）」中，按照 UO 協議格式填充位元組。

4. **傳送**：透過非同步 IO 將封包推送到客戶端。

---

## 二、 地圖資料封包 (Packet 0x40) 封裝規範

這是最複雜的封包，因為它涉及 Z-Order 到線性的重排。

### 1. 封包結構表 (Legacy 0x40)

| **偏移** | **長度** | **描述**          | **來源處理**          |
| ------ | ------ | --------------- | ----------------- |
| 0x00   | 1      | **Packet ID**   | 固定為 `0x40`        |
| 0x01   | 4      | **Block ID**    | 來自客戶端請求           |
| 0x05   | 192    | **Tile Data**   | **核心轉換區** (見下文)   |
| 0xC5   | 4      | **Grid Header** | 固定填寫 `0x00000000` |

### 2. 轉換邏輯：Z-Order 逆轉

服務端內部的 `world-map.rpx` 以 Z-Order 儲存以最佳化尋路效能。但在封裝 0x40 封包時，必須將其還原為舊版的線性 8x8 區塊。

Rust

```
// DeepSeek 實作參考
fn assemble_map_packet(rpx_chunk: &[u8], adapter_entry: &MapTranslationEntry) -> Vec<u8> {
    let mut packet = vec![0u8; 201];
    packet[0] = 0x40; // Packet ID

    // 從 RPX 緩衝區提取資料並根據連結表重排
    for i in 0..64 {
        let linear_idx = i;
        let z_order_idx = bit_to_zorder(i); // 透過位運算或查表
        let tile_offset = adapter_entry.offset_in_chunk + (z_order_idx * TILE_SIZE);

        // 填充 0x40 封包的 3-byte Tile 結構 (ID + Z)
        let target_pos = 5 + (linear_idx * 3);
        packet[target_pos..target_pos+3].copy_from_slice(&rpx_chunk[tile_offset..tile_offset+3]);
    }
    packet
}
```

---

## 三、 生物與物品封包 (Packet 0x1A / 0x77) 對映規範

### 1. 生物 ID 回溯邏輯

當服務端核心判定一個 BodyID 為 `1000` (整合後的龍) 時，傳送封包前必須查 `id_revert.bin`。

| **屬性**      | **核心處理 (RPX)**    | **通訊層處理 (Legacy Packet)**   |
| ----------- | ----------------- | --------------------------- |
| **Body ID** | `1000` (Internal) | `500` (來自 `Original_ID` 對映) |
| **Hue**     | `0x0481`          | `0x0481` (保持不變)             |
| **Flags**   | 內部許可權判定            | 轉換為舊版 Bitmask (如 0x02 代表隱身) |

---

## 四、 效能最佳化：緩衝區池化 (Buffer Pooling)

為了避免頻繁的記憶體分配（Allocation）導致服務端卡頓，實作 **「位元組緩衝池」**：

1. **預分配**：啟動時分配一組 64KB 的 `BytesMut` 池。

2. **重用**：每個網路連線持有自己的傳送環形緩衝區。

3. **零複製傳送**：使用 Rust 的 `tokio::io::write_all` 配合 `mmap` 切片。

---

## 五、 實作

> 「`ArdorProtocolAdapter` 模組：
>
> 1. 定義 `PacketHeader` 與 `PacketBody` 的固定佈局。
>
> 2. 實作一個高效能函式 `transform_to_legacy_id(internal_id: u32) -> u16`，該函式通過靜態對映表查詢原始客戶端 ID。
>
> 3. 針對地圖資料，實作 `ZOrder_to_Linear` 轉換函式，確保能在 1 微秒內完成單個 8x8 區塊的重排。
>
> 4. 使用 `bytes` crate 管理傳送緩衝區，確保高併發下的記憶體安全性與效率。」
