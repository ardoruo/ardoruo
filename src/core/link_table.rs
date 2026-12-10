//! 鏈接表載入器，支援從各種鏈接表檔案載入映射關係。
//!
//! 鏈接表用於將內部 ID 映射到客戶端可識別的 ID，或將區塊 ID 映射到檔案偏移量。
//! 根據《Ardor-UO 資源包兼容性補充方案》，轉換器在生成 `.rpx` 資源包時
//! 必須同步產生對應的「適配索引表」，以實現服務端內部高效結構與舊版客戶端二進制通訊格式的兼容。

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use tracing::{debug, info};

/// 鏈接表錯誤
#[derive(Debug)]
pub enum LinkTableError {
    /// IO 錯誤
    Io(io::Error),
    /// 無效的鏈接表格式
    InvalidFormat(String),
    /// 索引超出範圍
    IndexOutOfRange(u32),
}

impl From<io::Error> for LinkTableError {
    fn from(err: io::Error) -> Self {
        LinkTableError::Io(err)
    }
}

impl std::fmt::Display for LinkTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkTableError::Io(err) => write!(f, "IO 錯誤: {}", err),
            LinkTableError::InvalidFormat(msg) => write!(f, "無效的鏈接表格式: {}", msg),
            LinkTableError::IndexOutOfRange(idx) => write!(f, "索引超出範圍: {}", idx),
        }
    }
}

impl std::error::Error for LinkTableError {}

/// 鏈接表的結果類型
pub type LinkTableResult<T> = Result<T, LinkTableError>;

/// 地圖區塊地址映射項目（用於 `world-map.rpx`）。
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapTranslationEntry {
    /// 對應 RPX 內的哪一個 Zstd 塊（0‑based）。
    pub rpx_chunk_index: u32,
    /// 在該解壓塊內的偏移量（單位：位元組）。
    pub offset_in_chunk: u16,
}

/// ID 回溯映射項目（用於 `mob_registry.rpx`）。
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdTranslationEntry {
    /// 客戶端本地文件能識別的原始 ID。
    pub original_client_id: u16,
    /// 標識該 ID 是生物、物品還是容器。
    pub client_type_flags: u8,
}

/// 地圖鏈接表，支援從 `.map.idx` 檔案載入映射表
pub struct MapLinkTable {
    /// 映射項目列表
    entries: Vec<MapTranslationEntry>,
}

impl MapLinkTable {
    /// 從檔案路徑載入地圖鏈接表
    pub fn load<P: AsRef<Path>>(path: P) -> LinkTableResult<Self> {
        let path = path.as_ref();
        info!("載入地圖鏈接表: {:?}", path);

        let mut file = File::open(path)?;
        let file_size = file.metadata()?.len();

        // 檢查檔案大小是否為 MapTranslationEntry 的整數倍
        let entry_size = std::mem::size_of::<MapTranslationEntry>();
        if file_size % entry_size as u64 != 0 {
            return Err(LinkTableError::InvalidFormat(format!(
                "檔案大小 {} 不是 {} 的整數倍",
                file_size, entry_size
            )));
        }

        let entry_count = (file_size / entry_size as u64) as usize;
        debug!("地圖鏈接表包含 {} 個項目", entry_count);

        // 讀取所有項目
        let mut buffer = vec![0u8; file_size as usize];
        file.read_exact(&mut buffer)?;

        // 將緩衝區轉換為 MapTranslationEntry 數組
        let mut entries = Vec::with_capacity(entry_count);
        for i in 0..entry_count {
            let offset = i * entry_size;
            let rpx_chunk_index = u32::from_le_bytes([
                buffer[offset],
                buffer[offset + 1],
                buffer[offset + 2],
                buffer[offset + 3],
            ]);
            let offset_in_chunk = u16::from_le_bytes([buffer[offset + 4], buffer[offset + 5]]);

            entries.push(MapTranslationEntry {
                rpx_chunk_index,
                offset_in_chunk,
            });
        }

        info!("成功載入地圖鏈接表，包含 {} 個項目", entries.len());

        Ok(Self { entries })
    }

    /// 取得指定區塊 ID 的映射項目
    pub fn get_entry(&self, block_id: u32) -> Option<MapTranslationEntry> {
        if block_id as usize >= self.entries.len() {
            return None;
        }

        Some(self.entries[block_id as usize])
    }

    /// 取得項目數量
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 檢查是否為空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// ID 鏈接表，支援從 `.id_revert.bin` 檔案載入映射表
pub struct IdLinkTable {
    /// 映射項目列表
    entries: Vec<IdTranslationEntry>,
}

impl IdLinkTable {
    /// 從檔案路徑載入 ID 鏈接表
    pub fn load<P: AsRef<Path>>(path: P) -> LinkTableResult<Self> {
        let path = path.as_ref();
        info!("載入 ID 鏈接表: {:?}", path);

        let mut file = File::open(path)?;
        let file_size = file.metadata()?.len();

        // 檢查檔案大小是否為 IdTranslationEntry 的整數倍
        let entry_size = std::mem::size_of::<IdTranslationEntry>();
        if file_size % entry_size as u64 != 0 {
            return Err(LinkTableError::InvalidFormat(format!(
                "檔案大小 {} 不是 {} 的整數倍",
                file_size, entry_size
            )));
        }

        let entry_count = (file_size / entry_size as u64) as usize;
        debug!("ID 鏈接表包含 {} 個項目", entry_count);

        // 讀取所有項目
        let mut buffer = vec![0u8; file_size as usize];
        file.read_exact(&mut buffer)?;

        // 將緩衝區轉換為 IdTranslationEntry 數組
        let mut entries = Vec::with_capacity(entry_count);
        for i in 0..entry_count {
            let offset = i * entry_size;
            let original_client_id = u16::from_le_bytes([buffer[offset], buffer[offset + 1]]);
            let client_type_flags = buffer[offset + 2];

            entries.push(IdTranslationEntry {
                original_client_id,
                client_type_flags,
            });
        }

        info!("成功載入 ID 鏈接表，包含 {} 個項目", entries.len());

        Ok(Self { entries })
    }

    /// 取得指定內部 ID 的原始 ID
    pub fn get_original_id(&self, internal_id: u32) -> Option<u16> {
        if internal_id as usize >= self.entries.len() {
            return None;
        }

        Some(self.entries[internal_id as usize].original_client_id)
    }

    /// 取得指定內部 ID 的完整映射項目
    pub fn get_entry(&self, internal_id: u32) -> Option<IdTranslationEntry> {
        if internal_id as usize >= self.entries.len() {
            return None;
        }

        Some(self.entries[internal_id as usize])
    }

    /// 取得項目數量
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 檢查是否為空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_map_link_table() {
        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("data/world-map.map.idx");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let link_table = MapLinkTable::load(test_path).expect("無法載入地圖鏈接表");
        assert!(!link_table.is_empty(), "鏈接表不應為空");

        // 測試取得第一個項目
        let entry = link_table.get_entry(0).expect("無法取得第一個項目");
        println!("第一個項目: {:?}", entry);

        // 測試取得不存在的項目
        let invalid_entry = link_table.get_entry(u32::MAX);
        assert!(invalid_entry.is_none(), "不存在的項目應返回 None");
    }

    #[test]
    fn test_id_link_table() {
        // 測試路徑需要根據實際情況調整
        let test_path = PathBuf::from("data/mob-registry.id_revert.bin");
        if !test_path.exists() {
            println!("測試檔案不存在，跳過測試");
            return;
        }

        let link_table = IdLinkTable::load(test_path).expect("無法載入 ID 鏈接表");
        assert!(!link_table.is_empty(), "鏈接表不應為空");

        // 測試取得第一個項目的原始 ID
        let original_id = link_table
            .get_original_id(0)
            .expect("無法取得第一個項目的原始 ID");
        println!("第一個項目的原始 ID: {}", original_id);

        // 測試取得第一個項目的完整映射
        let entry = link_table.get_entry(0).expect("無法取得第一個項目");
        println!("第一個項目: {:?}", entry);

        // 測試取得不存在的項目
        let invalid_id = link_table.get_original_id(u32::MAX);
        assert!(invalid_id.is_none(), "不存在的項目應返回 None");
    }
}
