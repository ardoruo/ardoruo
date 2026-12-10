//! RPX 資源載入器測試程式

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

fn main() -> TestResult<()> {
    // 初始化日誌
    tracing_subscriber::fmt()
        .with_env_filter("test_rpx=debug")
        .init();

    info!("開始測試 RPX 檔案讀取...");

    // 測試讀取世界地圖
    test_rpx_file("data/world-map.rpx", "世界地圖")?;

    // 測試讀取其他 RPX 檔案
    test_rpx_file("data/mob-registry.rpx", "生物註冊包")?;
    test_rpx_file("data/physics-traits.rpx", "物理特徵包")?;
    test_rpx_file("data/string-table.rpx", "字串表包")?;

    info!("RPX 檔案測試完成！");

    Ok(())
}

/// 測試讀取 RPX 檔案
fn test_rpx_file(file_path: &str, file_type: &str) -> TestResult<()> {
    let path = Path::new(file_path);
    info!("測試讀取 {} RPX 檔案: {:?}", file_type, path);

    if !path.exists() {
        info!("檔案不存在，跳過測試");
        return Ok(());
    }

    // 打開檔案
    let file = File::open(path)?;
    let file_size = file.metadata()?.len();
    info!("檔案大小: {} 位元組", file_size);

    // 讀取檔案頭部
    let mut header_buf = vec![0u8; 32];
    let mut file_reader = io::BufReader::new(file);
    file_reader.read_exact(&mut header_buf)?;

    // 檢查魔術數字
    let magic = &header_buf[0..4];
    let magic_str = String::from_utf8_lossy(magic);
    info!("魔術數字: {}", magic_str);

    // 讀取版本
    let version = u32::from_le_bytes([header_buf[4], header_buf[5], header_buf[6], header_buf[7]]);
    info!("版本: {}", version);

    // 讀取區塊大小
    let chunk_size =
        u32::from_le_bytes([header_buf[8], header_buf[9], header_buf[10], header_buf[11]]);
    info!("區塊大小: {} 位元組", chunk_size);

    // 讀取區塊數量
    let chunk_count = u32::from_le_bytes([
        header_buf[12],
        header_buf[13],
        header_buf[14],
        header_buf[15],
    ]);
    info!("區塊數量: {}", chunk_count);

    // 讀取壓縮等級
    let zstd_level = header_buf[16];
    info!("Zstd 壓縮等級: {}", zstd_level);

    info!("{} 檔案測試完成", file_type);
    Ok(())
}
