//! 鏈接表載入器測試程式

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use tracing::info;

// 定義錯誤類型
#[derive(Debug)]
enum TestError {
    Io(io::Error),
    Format(String),
}

impl From<io::Error> for TestError {
    fn from(err: io::Error) -> Self {
        TestError::Io(err)
    }
}

impl std::fmt::Display for TestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestError::Io(err) => write!(f, "IO 錯誤: {}", err),
            TestError::Format(msg) => write!(f, "格式錯誤: {}", msg),
        }
    }
}

impl std::error::Error for TestError {}

type TestResult<T> = Result<T, TestError>;

/// 地圖區塊地址映射項目
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
struct MapTranslationEntry {
    /// 對應 RPX 內的哪一個 Zstd 塊
    rpx_chunk_index: u32,
    /// 在該解壓塊內的偏移量
    offset_in_chunk: u16,
}

/// ID 回溯映射項目
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
struct IdTranslationEntry {
    /// 客戶端本地文件能識別的原始 ID
    original_client_id: u16,
    /// 標識該 ID 是生物、物品還是容器
    client_type_flags: u8,
}

fn main() -> TestResult<()> {
    // 初始化日誌
    tracing_subscriber::fmt()
        .with_env_filter("test_link_table=debug")
        .init();

    info!("開始測試鏈接表載入器...");

    // 測試地圖鏈接表
    test_map_link_table()?;

    // 測試 ID 鏈接表
    test_id_link_table()?;

    info!("鏈接表載入器測試完成！");

    Ok(())
}

/// 測試地圖鏈接表
fn test_map_link_table() -> TestResult<()> {
    let path = Path::new("data/world-map.map.idx");
    info!("測試載入地圖鏈接表: {:?}", path);

    if !path.exists() {
        info!("檔案不存在，跳過測試");
        return Ok(());
    }

    // 打開檔案
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    info!("檔案大小: {} 位元組", file_size);

    // 檢查檔案大小是否為 MapTranslationEntry 的整數倍
    let entry_size = std::mem::size_of::<MapTranslationEntry>();
    if file_size % entry_size as u64 != 0 {
        return Err(TestError::Format(format!(
            "檔案大小 {} 不是 {} 的整數倍",
            file_size, entry_size
        )));
    }

    let entry_count = (file_size / entry_size as u64) as usize;
    info!("地圖鏈接表包含 {} 個項目", entry_count);

    // 讀取前 5 個項目
    let max_entries = 5.min(entry_count);
    let mut buffer = vec![0u8; max_entries * entry_size];
    file.read_exact(&mut buffer)?;

    for i in 0..max_entries {
        let offset = i * entry_size;
        let rpx_chunk_index = u32::from_le_bytes([
            buffer[offset],
            buffer[offset + 1],
            buffer[offset + 2],
            buffer[offset + 3],
        ]);
        let offset_in_chunk = u16::from_le_bytes([buffer[offset + 4], buffer[offset + 5]]);

        info!(
            "項目 {}: 區塊索引 = {}, 偏移量 = {}",
            i, rpx_chunk_index, offset_in_chunk
        );
    }

    info!("地圖鏈接表測試完成");
    Ok(())
}

/// 測試 ID 鏈接表
fn test_id_link_table() -> TestResult<()> {
    let path = Path::new("data/mob-registry.id_revert.bin");
    info!("測試載入 ID 鏈接表: {:?}", path);

    if !path.exists() {
        info!("檔案不存在，跳過測試");
        return Ok(());
    }

    // 打開檔案
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    info!("檔案大小: {} 位元組", file_size);

    // 檢查檔案大小是否為 IdTranslationEntry 的整數倍
    let entry_size = std::mem::size_of::<IdTranslationEntry>();
    if file_size % entry_size as u64 != 0 {
        return Err(TestError::Format(format!(
            "檔案大小 {} 不是 {} 的整數倍",
            file_size, entry_size
        )));
    }

    let entry_count = (file_size / entry_size as u64) as usize;
    info!("ID 鏈接表包含 {} 個項目", entry_count);

    // 讀取前 5 個項目
    let max_entries = 5.min(entry_count);
    let mut buffer = vec![0u8; max_entries * entry_size];
    file.read_exact(&mut buffer)?;

    for i in 0..max_entries {
        let offset = i * entry_size;
        let original_client_id = u16::from_le_bytes([buffer[offset], buffer[offset + 1]]);
        let client_type_flags = buffer[offset + 2];

        info!(
            "內部 ID {}: 原始 ID = {}, 類型標誌 = {}",
            i, original_client_id, client_type_flags
        );
    }

    info!("ID 鏈接表測試完成");
    Ok(())
}
