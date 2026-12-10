use ardor_uo::network::twofish::{TwofishCipher, decrypt, encrypt};
use hex;
use std::time::Instant;
use tracing::{Level, info};
use tracing_subscriber::FmtSubscriber;

fn main() {
    // 初始化日誌
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("設置日誌訂閱者失敗");

    info!("開始測試 Twofish 加密/解密...");

    // 測試基本加密/解密
    test_basic_encryption();

    // 測試不同大小的數據
    test_different_data_sizes();

    // 測試性能
    test_performance();

    // 測試隨機密鑰
    test_random_key();

    // 測試十六進制密鑰
    test_hex_key();

    info!("Twofish 加密/解密測試完成！");
}

fn test_basic_encryption() {
    info!("測試基本加密/解密功能:");

    let key = b"0123456789ABCDEF"; // 16 字節密鑰
    let data = b"Hello, World! This is a test of Twofish encryption.";

    // 使用 TwofishCipher 實例
    let cipher = TwofishCipher::new(key).unwrap();
    let encrypted = cipher.encrypt(data).unwrap();
    let decrypted = cipher.decrypt(&encrypted).unwrap();

    info!("  - 原始數據: \"{}\"", String::from_utf8_lossy(data));
    info!(
        "  - 加密後 (十六進制): {}",
        hex::encode(&encrypted[..16]) + "..."
    );
    info!("  - 解密後: \"{}\"", String::from_utf8_lossy(&decrypted));
    info!(
        "  - 驗證結果: {}",
        if data == &decrypted[..] {
            "成功"
        } else {
            "失敗"
        }
    );

    // 使用全局函數
    let encrypted2 = encrypt(data, key).unwrap();
    let decrypted2 = decrypt(&encrypted2, key).unwrap();

    info!(
        "  - 使用全局函數: {}",
        if data == &decrypted2[..] {
            "成功"
        } else {
            "失敗"
        }
    );
}

fn test_different_data_sizes() {
    info!("測試不同大小的數據:");

    let key = b"0123456789ABCDEF";
    let cipher = TwofishCipher::new(key).unwrap();

    // 空數據
    let empty_data = b"";
    test_with_data(
        cipher.encrypt(empty_data).unwrap(),
        empty_data,
        &cipher,
        "空數據",
    );

    // 小數據 (1 字節)
    let small_data = b"A";
    test_with_data(
        cipher.encrypt(small_data).unwrap(),
        small_data,
        &cipher,
        "小數據 (1 字節)",
    );

    // 塊大小數據 (16 字節)
    let block_data = b"0123456789ABCDEF";
    test_with_data(
        cipher.encrypt(block_data).unwrap(),
        block_data,
        &cipher,
        "塊大小數據 (16 字節)",
    );

    // 大數據 (1000 字節)
    let large_data = "The quick brown fox jumps over the lazy dog. "
        .repeat(25)
        .as_bytes()
        .to_vec();
    test_with_data(
        cipher.encrypt(&large_data).unwrap(),
        &large_data,
        &cipher,
        "大數據 (1000 字節)",
    );
}

fn test_with_data(encrypted: Vec<u8>, original: &[u8], cipher: &TwofishCipher, name: &str) {
    let decrypted = cipher.decrypt(&encrypted).unwrap();
    let success = original == &decrypted[..];

    info!(
        "  - {}: {} (原始大小: {}, 加密大小: {})",
        name,
        if success { "成功" } else { "失敗" },
        original.len(),
        encrypted.len()
    );
}

fn test_performance() {
    info!("測試加密/解密性能:");

    let key = b"0123456789ABCDEF";
    let cipher = TwofishCipher::new(key).unwrap();

    // 準備不同大小的數據
    let small_data = "Small data for testing".as_bytes().to_vec();
    let medium_data = "Medium sized data for performance testing"
        .repeat(100)
        .as_bytes()
        .to_vec();
    let large_data = "Large data set for comprehensive performance evaluation of the Twofish encryption algorithm".repeat(1000).as_bytes().to_vec();

    // 測試小數據
    let start = Instant::now();
    let encrypted = cipher.encrypt(&small_data).unwrap();
    let encrypt_time = start.elapsed();

    let start = Instant::now();
    let _ = cipher.decrypt(&encrypted).unwrap();
    let decrypt_time = start.elapsed();

    info!(
        "  - 小數據 ({} 字節): 加密: {:.2?}, 解密: {:.2?}",
        small_data.len(),
        encrypt_time,
        decrypt_time
    );

    // 測試中等數據
    let start = Instant::now();
    let encrypted = cipher.encrypt(&medium_data).unwrap();
    let encrypt_time = start.elapsed();

    let start = Instant::now();
    let _ = cipher.decrypt(&encrypted).unwrap();
    let decrypt_time = start.elapsed();

    info!(
        "  - 中等數據 ({} 字節): 加密: {:.2?}, 解密: {:.2?}",
        medium_data.len(),
        encrypt_time,
        decrypt_time
    );

    // 測試大數據
    let start = Instant::now();
    let encrypted = cipher.encrypt(&large_data).unwrap();
    let encrypt_time = start.elapsed();

    let start = Instant::now();
    let _ = cipher.decrypt(&encrypted).unwrap();
    let decrypt_time = start.elapsed();

    info!(
        "  - 大數據 ({} 字節): 加密: {:.2?}, 解密: {:.2?}",
        large_data.len(),
        encrypt_time,
        decrypt_time
    );
}

fn test_random_key() {
    info!("測試隨機密鑰:");

    let cipher = TwofishCipher::random();
    let data = b"Testing with random key";

    let encrypted = cipher.encrypt(data).unwrap();
    let decrypted = cipher.decrypt(&encrypted).unwrap();

    info!("  - 隨機密鑰: {}", cipher.key_hex());
    info!(
        "  - 驗證結果: {}",
        if data == &decrypted[..] {
            "成功"
        } else {
            "失敗"
        }
    );
}

fn test_hex_key() {
    info!("測試十六進制密鑰:");

    let hex_key = "0123456789ABCDEF0123456789ABCDEF";
    let cipher = TwofishCipher::from_hex(hex_key).unwrap();
    let data = b"Testing with hex key";

    let encrypted = cipher.encrypt(data).unwrap();
    let decrypted = cipher.decrypt(&encrypted).unwrap();

    info!("  - 十六進制密鑰: {}", hex_key);
    info!(
        "  - 驗證結果: {}",
        if data == &decrypted[..] {
            "成功"
        } else {
            "失敗"
        }
    );

    // 測試無效的十六進制密鑰
    let invalid_hex = "ZZZZ"; // 非十六進制字符
    let result = TwofishCipher::from_hex(invalid_hex);

    info!(
        "  - 無效的十六進制密鑰: {}",
        if result.is_err() {
            "正確檢測到錯誤"
        } else {
            "未檢測到錯誤"
        }
    );
}
