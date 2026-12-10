use ardor_uo::network::huffman::{compress, decompress};
use std::time::Instant;
use tracing::{Level, info};
use tracing_subscriber::FmtSubscriber;

fn main() {
    // 初始化日誌
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("設置日誌訂閱者失敗");

    info!("開始測試 Huffman 壓縮/解壓縮...");

    // 測試簡單字串
    let test_data = "Hello, World! This is a test of the Huffman compression algorithm.";
    test_compression(test_data.as_bytes(), "簡單字串");

    // 測試重複字串
    let repeated_data = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".as_bytes();
    test_compression(repeated_data, "重複字串");

    // 測試二進制數據
    let binary_data = (0..255).collect::<Vec<u8>>();
    test_compression(&binary_data, "二進制數據");

    // 測試大型數據
    let large_data = "The quick brown fox jumps over the lazy dog. "
        .repeat(1000)
        .into_bytes();
    test_compression(&large_data, "大型數據");

    info!("Huffman 壓縮/解壓縮測試完成！");
}

fn test_compression(data: &[u8], test_name: &str) {
    info!("測試 {} (原始大小: {} 位元組):", test_name, data.len());

    // 壓縮
    let start = Instant::now();
    let compressed = compress(data);
    let compress_time = start.elapsed();

    // 解壓縮
    let start = Instant::now();
    let decompressed = decompress(&compressed, Some(data.len())).expect("解壓縮失敗");
    let decompress_time = start.elapsed();

    // 驗證結果
    let is_valid = data == decompressed.as_slice();
    let compression_ratio = if compressed.len() > 0 {
        data.len() as f64 / compressed.len() as f64
    } else {
        0.0
    };

    info!(
        "  - 壓縮後大小: {} 位元組 (壓縮比: {:.2})",
        compressed.len(),
        compression_ratio
    );
    info!(
        "  - 壓縮時間: {:.2?}, 解壓縮時間: {:.2?}",
        compress_time, decompress_time
    );
    info!("  - 驗證結果: {}", if is_valid { "成功" } else { "失敗" });
}
