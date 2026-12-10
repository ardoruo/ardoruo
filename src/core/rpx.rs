//! RPX 資源載入器，支援從記憶體映射讀取 RPX 檔案。
//!
//! RPX 檔案格式包含：
//! - 檔案標頭 (Header)：32 位元組，包含魔數、版本、區塊大小等資訊。
//! - 索引表 (Index Table)：每個索引項 16 位元組，支援 O(1) 定址。
//! - 資料區 (Data Payloads)：經過 Zstd 區塊壓縮的原始二進制資料。

use memmap2::Mmap;
use std::fs::File;
use std::io::{self};
use std::path::Path;
use tracing::{debug, info};
use zstd::decode_all;

/// RPX 檔案格式的魔術數字
const RPX_MAGIC_WORLD_MAP: [u8; 4] = *b"RPXM";
const RPX_MAGIC_MOB_REGISTRY: [u8; 4] = *b"RPXA";
const RPX_MAGIC_PHYSICS_TRAITS: [u8; 4] = *b"RPXP";
const RPX_MAGIC_STRING_TABLE: [u8; 4] = *b"RPXS";

/// RPX 檔案格式版本
const RPX_VERSION: u32 = 1;

/// RPX 檔案讀取錯誤
#[derive(Debug)]
pub enum RpxError {
    /// IO 錯誤
    Io(io::Error),
    /// 無效的 RPX 檔案格式
    InvalidFormat(String),
    /// 區塊索引超出範圍
    ChunkIndexOutOfRange(u32),
    /// 解壓縮錯誤
    DecompressionError(String),
}

impl From<io::Error> for RpxError {
    fn from(err: io::Error) -> Self {
        RpxError::Io(err)
    }
}

impl std::fmt::Display for RpxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpxError::Io(err) => write!(f, "IO 錯誤: {}", err),
            RpxError::InvalidFormat(msg) => write!(f, "無效的 RPX 檔案格式: {}", msg),
            RpxError::ChunkIndexOutOfRange(idx) => write!(f, "區塊索引超出範圍: {}", idx),
            RpxError::DecompressionError(msg) => write!(f, "解壓縮錯誤: {}", msg),
        }
    }
}

impl std::error::Error for RpxError {}

/// RPX 檔案的結果類型
pub type RpxResult<T> = Result<T, RpxError>;

/// 資源類型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceType {
    /// 世界地圖包
    WorldMap,
    /// 生物註冊包
    MobRegistry,
    /// 物理特徵包
    PhysicsTraits,
    /// 字串表包
    StringTable,
    /// 其他未分類資源
    Other,
}

/// 壓縮演算法
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionAlgorithm {
    /// 未壓縮
    None,
    /// Zstd 壓縮
    Zstd,
}

/// 索引表項目，記錄每個區塊的偏移量和大小
#[derive(Debug, Clone, Copy)]
struct IndexEntry {
    /// 壓縮後資料在檔案中的偏移量（從檔案開頭計算）
    compressed_offset: u64,
    /// 壓縮後資料的長度（單位：位元組）
    compressed_len: u32,
    /// 原始資料的長度（單位：位元組）
    raw_len: u32,
}

/// RPX 檔案標頭
#[derive(Debug)]
struct RpxHeader {
    /// 魔數
    magic: [u8; 4],
    /// 版本
    version: u32,
    /// 區塊大小
    chunk_size: u32,
    /// 總區塊數
    total_chunks: u32,
    /// Zstd 壓縮等級
    zstd_level: u8,
    /// 資源類型
    resource_type: ResourceType,
    /// 壓縮演算法
    compression: CompressionAlgorithm,
}

impl RpxHeader {
    /// 從記憶體緩衝區讀取標頭
    fn from_bytes(bytes: &[u8]) -> RpxResult<Self> {
        if bytes.len() < 32 {
            return Err(RpxError::InvalidFormat("標頭資料不足".into()));
        }

        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];

        // 根據魔數推斷資源類型
        let resource_type = match &magic {
            b"RPXM" => ResourceType::WorldMap,
            b"RPXA" => ResourceType::MobRegistry,
            b"RPXP" => ResourceType::PhysicsTraits,
            b"RPXS" => ResourceType::StringTable,
            _ => {
                return Err(RpxError::InvalidFormat(format!(
                    "無效的 RPX 魔數: {:?}",
                    magic
                )));
            }
        };

        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != RPX_VERSION {
            return Err(RpxError::InvalidFormat(format!(
                "不支援的 RPX 版本: {}",
                version
            )));
        }

        let chunk_size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let total_chunks = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let zstd_level = bytes[16];

        // 目前僅支援 Zstd 壓縮
        let compression = CompressionAlgorithm::Zstd;

        Ok(Self {
            magic,
            version,
            chunk_size,
            total_chunks,
            zstd_level,
            resource_type,
            compression,
        })
    }
}

/// RPX 檔案讀取器，提供對 RPX 檔案的隨機訪問
pub struct RpxReader {
    /// 記憶體映射的檔案內容
    mmap: Mmap,
    /// 檔案標頭
    header: RpxHeader,
    /// 索引表
    index_entries: Vec<IndexEntry>,
}

impl RpxReader {
    /// 從檔案路徑打開 RPX 檔案
    pub fn open<P: AsRef<Path>>(path: P) -> RpxResult<Self> {
        let file = File::open(path)?;
        let file_size = file.metadata()?.len();

        if file_size < 32 {
            return Err(RpxError::InvalidFormat(
                "檔案太小，不是有效的 RPX 檔案".into(),
            ));
        }

        // 建立記憶體映射
        let mmap = unsafe { Mmap::map(&file)? };

        // 讀取標頭
        let header = RpxHeader::from_bytes(&mmap[0..32])?;

        debug!("RPX 檔案標頭: {:?}", header);
        debug!("區塊數量: {}", header.total_chunks);

        // 讀取索引表
        let mut index_entries = Vec::with_capacity(header.total_chunks as usize);
        let index_start = 32; // 標頭後開始
        let index_end = index_start + (header.total_chunks as usize * 16); // 每個索引項 16 位元組

        if mmap.len() < index_end {
            return Err(RpxError::InvalidFormat("索引表資料不足".into()));
        }

        for i in 0..header.total_chunks as usize {
            let entry_start = index_start + i * 16;
            let compressed_offset = u64::from_le_bytes([
                mmap[entry_start],
                mmap[entry_start + 1],
                mmap[entry_start + 2],
                mmap[entry_start + 3],
                mmap[entry_start + 4],
                mmap[entry_start + 5],
                mmap[entry_start + 6],
                mmap[entry_start + 7],
            ]);
            let compressed_len = u32::from_le_bytes([
                mmap[entry_start + 8],
                mmap[entry_start + 9],
                mmap[entry_start + 10],
                mmap[entry_start + 11],
            ]);
            let raw_len = u32::from_le_bytes([
                mmap[entry_start + 12],
                mmap[entry_start + 13],
                mmap[entry_start + 14],
                mmap[entry_start + 15],
            ]);

            index_entries.push(IndexEntry {
                compressed_offset,
                compressed_len,
                raw_len,
            });
        }

        info!("成功載入 RPX 檔案，區塊數量: {}", header.total_chunks);

        Ok(Self {
            mmap,
            header,
            index_entries,
        })
    }

    /// 取得區塊數量
    pub fn chunk_count(&self) -> u32 {
        self.header.total_chunks
    }

    /// 取得資源類型
    pub fn resource_type(&self) -> ResourceType {
        self.header.resource_type
    }

    /// 取得指定索引的壓縮區塊
    pub fn get_chunk(&self, index: u32) -> RpxResult<&[u8]> {
        if index >= self.header.total_chunks {
            return Err(RpxError::ChunkIndexOutOfRange(index));
        }

        let entry = &self.index_entries[index as usize];
        let start = entry.compressed_offset as usize;
        let end = start + entry.compressed_len as usize;

        if end > self.mmap.len() {
            return Err(RpxError::InvalidFormat(format!(
                "區塊 {} 超出檔案範圍 ({}..{})",
                index, start, end
            )));
        }

        Ok(&self.mmap[start..end])
    }

    /// 解壓縮區塊
    pub fn decompress_chunk(&self, chunk: &[u8]) -> RpxResult<Vec<u8>> {
        match self.header.compression {
            CompressionAlgorithm::None => Ok(chunk.to_vec()),
            CompressionAlgorithm::Zstd => match decode_all(chunk) {
                Ok(decompressed) => Ok(decompressed),
                Err(err) => Err(RpxError::DecompressionError(err.to_string())),
            },
        }
    }

    /// 取得並解壓縮指定索引的區塊
    pub fn get_decompressed_chunk(&self, index: u32) -> RpxResult<Vec<u8>> {
        let chunk = self.get_chunk(index)?;
        self.decompress_chunk(chunk)
    }
}

/// 地圖區塊，包含地形和高度資訊
#[derive(Debug, Clone)]
pub struct MapBlock {
    /// 區塊 ID
    pub id: u32,
    /// 區塊 X 座標
    pub x: u32,
    /// 區塊 Y 座標
    pub y: u32,
    /// 地形 ID 陣列 (8x8)
    pub terrain_ids: [[u16; 8]; 8],
    /// 高度陣列 (8x8)
    pub heights: [[i8; 8]; 8],
}

impl MapBlock {
    /// 從原始 192 位元組資料解析區塊。
    pub fn from_raw(data: &[u8], block_id: u32) -> RpxResult<Self> {
        if data.len() < 192 {
            return Err(RpxError::InvalidFormat(format!(
                "區塊 {} 資料不足，長度: {}",
                block_id,
                data.len()
            )));
        }
        let mut terrain_ids = [[0u16; 8]; 8];
        let mut heights = [[0i8; 8]; 8];
        for row in 0..8 {
            for col in 0..8 {
                let idx = (row * 8 + col) * 3;
                terrain_ids[row][col] = u16::from_le_bytes([data[idx], data[idx + 1]]);
                heights[row][col] = data[idx + 2] as i8;
            }
        }
        Ok(Self {
            id: block_id,
            x: 0,
            y: 0,
            terrain_ids,
            heights,
        })
    }
}

/// 世界地圖讀取器，專門用於讀取 world-map.rpx 檔案
pub struct WorldMapReader {
    /// 內部 RPX 讀取器
    rpx_reader: RpxReader,
}

impl WorldMapReader {
    /// 從檔案路徑打開世界地圖
    pub fn open<P: AsRef<Path>>(path: P) -> RpxResult<Self> {
        let rpx_reader = RpxReader::open(path)?;

        // 檢查資源類型
        if rpx_reader.resource_type() != ResourceType::WorldMap {
            return Err(RpxError::InvalidFormat(
                "不是有效的世界地圖 RPX 檔案".into(),
            ));
        }

        Ok(Self { rpx_reader })
    }

    /// 取得並解壓縮指定索引的區塊資料
    pub fn get_decompressed_chunk(&self, chunk_index: u32) -> RpxResult<Vec<u8>> {
        self.rpx_reader.get_decompressed_chunk(chunk_index)
    }

    /// 取得指定 ID 的地圖區塊
    pub fn get_block(&self, block_id: u32) -> RpxResult<MapBlock> {
        // 解壓縮區塊資料
        let data = self.rpx_reader.get_decompressed_chunk(block_id)?;

        // 檢查資料大小
        if data.len() < 192 {
            // 8x8x3 (每個格子 3 位元組：2 位元組地形 ID + 1 位元組高度)
            return Err(RpxError::InvalidFormat(format!(
                "區塊 {} 資料不足，長度: {}",
                block_id,
                data.len()
            )));
        }

        // 計算區塊座標
        let blocks_per_row = 8; // 假設每行 8 個區塊，可根據實際情況調整
        let x = block_id % blocks_per_row;
        let y = block_id / blocks_per_row;

        // 解析地形 ID 和高度
        let mut terrain_ids = [[0u16; 8]; 8];
        let mut heights = [[0i8; 8]; 8];

        for row in 0..8 {
            for col in 0..8 {
                let idx = (row * 8 + col) * 3;
                terrain_ids[row][col] = u16::from_le_bytes([data[idx], data[idx + 1]]);
                heights[row][col] = data[idx + 2] as i8;
            }
        }

        Ok(MapBlock {
            id: block_id,
            x,
            y,
            terrain_ids,
            heights,
        })
    }

    /// 取得區塊數量
    pub fn block_count(&self) -> u32 {
        self.rpx_reader.chunk_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_rpx_reader() {
        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("../ardor-converter/output/world-map.rpx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let reader = RpxReader::open(test_path).expect("無法打開 RPX 檔案");
        assert!(reader.chunk_count() > 0, "區塊數量應大於 0");

        // 測試讀取第一個區塊
        let chunk = reader.get_chunk(0).expect("無法讀取區塊 0");
        assert!(!chunk.is_empty(), "區塊不應為空");

        // 測試解壓縮
        let decompressed = reader.decompress_chunk(chunk).expect("無法解壓縮區塊");
        assert!(!decompressed.is_empty(), "解壓縮後的資料不應為空");
    }

    #[test]
    fn test_world_map_reader() {
        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("../ardor-converter/output/world-map.rpx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let reader = WorldMapReader::open(test_path).expect("無法打開世界地圖");
        assert!(reader.block_count() > 0, "區塊數量應大於 0");

        // 測試讀取第一個區塊
        let block = reader.get_block(0).expect("無法讀取區塊 0");
        assert_eq!(block.id, 0, "區塊 ID 應為 0");
    }
}
