use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("🧪 測試客戶端連接...");

    // 嘗試連接到服務器
    match TcpStream::connect("127.0.0.1:2593") {
        Ok(mut stream) => {
            println!("✅ 成功連接到服務器");

            // 設置超時
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            stream.set_write_timeout(Some(Duration::from_secs(2)))?;

            // 發送 UO 客戶端握手包 (0xEF 字節)
            let handshake: [u8; 1] = [0xEF];
            match stream.write(&handshake) {
                Ok(_) => {
                    println!("📤 發送握手包: 0xEF");

                    // 嘗試讀取回應
                    let mut buffer = [0; 4];
                    match stream.read(&mut buffer) {
                        Ok(bytes_read) => {
                            println!("📥 收到回應: {} 字節", bytes_read);
                            if bytes_read == 4 {
                                println!("✅ 收到 4 字節種子回應");
                                println!(
                                    "   種子: 0x{:02X}{:02X}{:02X}{:02X}",
                                    buffer[0], buffer[1], buffer[2], buffer[3]
                                );
                            } else {
                                println!("⚠️  收到非標準長度回應");
                            }
                        }
                        Err(e) => {
                            println!("❌ 讀取回應失敗: {}", e);
                        }
                    }
                }
                Err(e) => {
                    println!("❌ 發送握手包失敗: {}", e);
                }
            }

            stream.shutdown(std::net::Shutdown::Both)?;
            println!("🔌 連接已關閉");
        }
        Err(e) => {
            println!("❌ 無法連接到服務器: {}", e);
            println!("   請確保服務器正在運行並監聽端口 2593");
        }
    }

    Ok(())
}
