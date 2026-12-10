use ardor_uo::network::codec::{UoCodec, UoPacket};
use futures::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::sleep;
use tokio_util::codec::Framed;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("🚀 開始完整登錄流程測試");

    // 連接到服務器
    let addr: SocketAddr = "127.0.0.1:2593".parse()?;
    let stream = TcpStream::connect(&addr).await?;
    println!("✅ 已連接到服務器: {}", addr);

    let mut framed = Framed::new(stream, UoCodec::new());

    // 步驟1: 種子握手
    println!("📤 發送種子請求 (0xEF)");
    let seed_packet = UoPacket::Seed(0);
    framed.send(seed_packet).await?;

    // 接收種子響應
    match framed.next().await {
        Some(Ok(packet)) => {
            if let UoPacket::Seed(seed) = packet {
                println!("📥 收到種子響應: 0x{:08X}", seed);
            } else {
                println!("❌ 預期種子響應，但收到其他封包");
                return Ok(());
            }
        }
        Some(Err(e)) => {
            println!("❌ 接收種子響應錯誤: {}", e);
            return Ok(());
        }
        None => {
            println!("❌ 連接已關閉");
            return Ok(());
        }
    }

    // 步驟2: 登錄請求
    println!("📤 發送登錄請求 (0x80)");
    let login_packet = UoPacket::LoginRequest {
        account: "admin".to_string(),
        password: "admin".to_string(),
    };
    framed.send(login_packet).await?;

    // 接收服務器列表
    match framed.next().await {
        Some(Ok(packet)) => {
            if let UoPacket::ServerList { servers } = packet {
                println!("📥 收到服務器列表: {} 個服務器", servers.len());
                for (i, (name, ip, port, tz)) in servers.iter().enumerate() {
                    println!(
                        "  {}. {} ({}.{}.{}.{}:{}, 時區: {})",
                        i, name, ip[0], ip[1], ip[2], ip[3], port, tz
                    );
                }
            } else if let UoPacket::LoginRejection { reason } = packet {
                println!("❌ 登錄被拒絕: 原因代碼 {}", reason);
                return Ok(());
            } else {
                println!("❌ 預期服務器列表或登錄拒絕");
                return Ok(());
            }
        }
        Some(Err(e)) => {
            println!("❌ 接收服務器列表錯誤: {}", e);
            return Ok(());
        }
        None => {
            println!("❌ 連接已關閉");
            return Ok(());
        }
    }

    // 步驟3: 選擇服務器
    println!("📤 發送選擇服務器請求 (0xA0)");
    let select_packet = UoPacket::SelectServer { index: 0 };
    framed.send(select_packet).await?;

    // 接收重定向
    match framed.next().await {
        Some(Ok(packet)) => {
            if let UoPacket::Relay { ip, port, key } = packet {
                println!(
                    "📥 收到重定向: {}.{}.{}.{}:{}, 密鑰: 0x{:08X}",
                    ip[0], ip[1], ip[2], ip[3], port, key
                );
            } else {
                println!("❌ 預期重定向封包");
                return Ok(());
            }
        }
        Some(Err(e)) => {
            println!("❌ 接收重定向錯誤: {}", e);
            return Ok(());
        }
        None => {
            println!("❌ 連接已關閉");
            return Ok(());
        }
    }

    // 短暫延遲，模擬客戶端重新連接
    println!("⏳ 模擬客戶端重新連接到遊戲服務器...");
    sleep(Duration::from_millis(500)).await;

    // 重新連接到遊戲服務器（實際上是同一個端口）
    let stream = TcpStream::connect(&addr).await?;
    let mut framed = Framed::new(stream, UoCodec::new());

    // 步驟4: 遊戲服務器登錄
    println!("📤 發送遊戲服務器登錄請求 (0x91)");
    let game_login_packet = UoPacket::GameLogin {
        key: 0,
        account: "admin".to_string(),
        password: "admin".to_string(),
    };
    framed.send(game_login_packet).await?;

    // 接收遊戲服務器響應序列
    let mut received_responses = Vec::new();

    for i in 0..5 {
        match tokio::time::timeout(Duration::from_secs(2), framed.next()).await {
            Ok(Some(Ok(packet))) => match &packet {
                UoPacket::VersionOk => {
                    println!("📥 {}. 收到版本確認 (0xBD)", i + 1);
                    received_responses.push("VersionOk");
                }
                UoPacket::Features => {
                    println!("📥 {}. 收到特性設置 (0xB9)", i + 1);
                    received_responses.push("Features");
                }
                UoPacket::DisableCompression => {
                    println!("📥 {}. 收到禁用壓縮 (0xBF)", i + 1);
                    received_responses.push("DisableCompression");
                }
                UoPacket::CityList => {
                    println!("📥 {}. 收到城市列表 (0xA9)", i + 1);
                    received_responses.push("CityList");
                }
                UoPacket::CharactersList => {
                    println!("📥 {}. 收到角色列表 (0xA9)", i + 1);
                    received_responses.push("CharactersList");
                }
                _ => {
                    println!("📥 {}. 收到其他封包: {:?}", i + 1, packet);
                }
            },
            Ok(Some(Err(e))) => {
                println!("❌ 接收封包錯誤: {}", e);
                break;
            }
            Ok(None) => {
                println!("❌ 連接已關閉");
                break;
            }
            Err(_) => {
                println!("⏰ 接收封包超時");
                break;
            }
        }
    }

    // 檢查是否收到所有必要的響應
    let required_responses = [
        "VersionOk",
        "Features",
        "DisableCompression",
        "CityList",
        "CharactersList",
    ];
    let mut missing_responses = Vec::new();

    for required in &required_responses {
        if !received_responses.contains(required) {
            missing_responses.push(*required);
        }
    }

    if missing_responses.is_empty() {
        println!("✅ 所有必要的遊戲服務器響應都已收到");
    } else {
        println!("⚠️  缺少以下響應: {:?}", missing_responses);
    }

    // 步驟5: 創建角色
    println!("📤 發送創建角色請求 (0x00)");
    let create_char_packet = UoPacket::CreateCharacter {
        name: "TestPlayer".to_string(),
    };
    framed.send(create_char_packet).await?;

    // 接收角色創建響應序列
    let mut received_char_responses = Vec::new();

    for i in 0..4 {
        match tokio::time::timeout(Duration::from_secs(2), framed.next()).await {
            Ok(Some(Ok(packet))) => match &packet {
                UoPacket::MapLocation { x, y, z, body_type, .. } => {
                    println!(
                        "📥 {}. 收到地圖位置: ({}, {}, {}), 身體類型: {}",
                        i + 1,
                        x,
                        y,
                        z,
                        body_type
                    );
                    received_char_responses.push("MapLocation");
                }
                UoPacket::Season { .. } => {
                    println!("📥 {}. 收到季節設置", i + 1);
                    received_char_responses.push("Season");
                }
                UoPacket::MapIndex { index } => {
                    println!("📥 {}. 收到地圖索引: {}", i + 1, index);
                    received_char_responses.push("MapIndex");
                }
                UoPacket::MapIndexes { indexes, .. } => {
                    println!("📥 {}. 收到地圖索引群: {:?} (共 {} 張地圖)", i + 1, indexes, indexes.len());
                    received_char_responses.push("MapIndexes");
                }
                UoPacket::LoginComplete => {
                    println!("📥 {}. 收到登錄完成 (0x55)", i + 1);
                    received_char_responses.push("LoginComplete");
                    println!("🎉 角色創建成功！玩家已進入世界");
                }
                _ => {
                    println!("📥 {}. 收到其他封包: {:?}", i + 1, packet);
                }
            },
            Ok(Some(Err(e))) => {
                println!("❌ 接收封包錯誤: {}", e);
                break;
            }
            Ok(None) => {
                println!("❌ 連接已關閉");
                break;
            }
            Err(_) => {
                println!("⏰ 接收封包超時");
                break;
            }
        }
    }

    // 檢查角色創建響應
    let required_char_responses = ["MapLocation", "Season", "MapIndexes", "MapIndex", "LoginComplete"];
    let mut missing_char_responses = Vec::new();

    for required in &required_char_responses {
        if !received_char_responses.contains(required) {
            missing_char_responses.push(*required);
        }
    }

    if missing_char_responses.is_empty() {
        println!("✅ 所有必要的角色創建響應都已收到");
        println!("🎮 完整登錄流程測試成功！");
    } else {
        println!("⚠️  角色創建缺少以下響應: {:?}", missing_char_responses);
    }

    // 保持連接一段時間，模擬玩家在線
    println!("⏳ 模擬玩家在線狀態 (10秒)...");
    sleep(Duration::from_secs(10)).await;

    println!("👋 測試完成，斷開連接");
    Ok(())
}
