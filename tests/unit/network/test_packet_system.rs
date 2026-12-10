use ardor_uo::network::packet_processor::create_default_processor;
use ardor_uo::network::packets::client::ClientPacket;
use ardor_uo::network::session_trait::ClientSession;
use std::net::SocketAddr;
use std::str::FromStr;
use std::time::Duration;
use tokio::time;
use tracing::{Level, info};
use tracing_subscriber::FmtSubscriber;

/// 模擬客戶端會話
#[derive(Debug)]
struct MockClientSession {
    addr: SocketAddr,
}

impl MockClientSession {
    fn new() -> Self {
        Self {
            addr: SocketAddr::from_str("127.0.0.1:12345").unwrap(),
        }
    }
}

impl ClientSession for MockClientSession {
    fn addr(&self) -> SocketAddr {
        self.addr
    }
}

/// 測試封包處理器
async fn test_packet_processor() {
    info!("測試封包處理器...");

    // 創建封包處理器
    let processor = create_default_processor();

    // 啟動處理器
    processor.start().await;

    // 等待處理器初始化
    time::sleep(Duration::from_millis(100)).await;

    // 創建模擬會話
    let _session = MockClientSession::new();

    // 創建測試封包
    let packets = vec![
        ClientPacket::Seed { seed: 0x12345678 },
        ClientPacket::LoginRequest {
            account: "test_user".to_string(),
            password: "test_password".to_string(),
        },
        ClientPacket::GameLogin {
            key: 0x87654321,
            account: "test_user".to_string(),
            password: "test_password".to_string(),
        },
        ClientPacket::SelectServer { index: 0 },
        ClientPacket::SelectCharacter {
            index: 0,
            name: "TestCharacter".to_string(),
        },
        ClientPacket::CreateCharacter {
            name: "NewCharacter".to_string(),
        },
        ClientPacket::PlayerMove {
            direction: 0,
            sequence: 0,
        },
        ClientPacket::Turn { direction: 0 },
        ClientPacket::Attack {
            target_serial: 0x12345678,
        },
        ClientPacket::UseSkill { skill_id: 0 },
        ClientPacket::ClientLanguage {
            language: "zh-TW".to_string(),
        },
        ClientPacket::UseItem { serial: 0x12345678 },
        ClientPacket::ClientVersion {
            version: "7.0.15.1".to_string(),
        },
        ClientPacket::PollReply { seed: 0x42 },
    ];

    // 處理封包
    for packet in packets {
        info!("處理封包: {:?}", packet);

        // 將封包放入隊列
        processor.queue().enqueue(packet.clone()).await;

        // 等待處理
        time::sleep(Duration::from_millis(10)).await;
    }

    // 等待所有封包處理完成
    time::sleep(Duration::from_millis(100)).await;

    // 獲取隊列統計
    let queue_stats = processor.queue().get_stats().await;
    info!("隊列統計:");
    info!(
        "  - 高優先級: {} 入隊, {} 出隊",
        queue_stats.enqueued[0], queue_stats.dequeued[0]
    );
    info!(
        "  - 中優先級: {} 入隊, {} 出隊",
        queue_stats.enqueued[1], queue_stats.dequeued[1]
    );
    info!(
        "  - 低優先級: {} 入隊, {} 出隊",
        queue_stats.enqueued[2], queue_stats.dequeued[2]
    );

    // 停止處理器
    processor.stop().await;

    info!("封包處理器測試完成");
}

/// 測試封包優先級
async fn test_packet_priority() {
    info!("測試封包優先級...");

    // 創建封包處理器
    let processor = create_default_processor();

    // 啟動處理器
    processor.start().await;

    // 等待處理器初始化
    time::sleep(Duration::from_millis(100)).await;

    // 創建測試封包
    let high_priority_packet = ClientPacket::LoginRequest {
        account: "test_user".to_string(),
        password: "test_password".to_string(),
    };

    let medium_priority_packet = ClientPacket::PlayerMove {
        direction: 0,
        sequence: 0,
    };

    let low_priority_packet = ClientPacket::ClientLanguage {
        language: "zh-TW".to_string(),
    };

    // 按相反順序入隊
    processor.queue().enqueue(low_priority_packet.clone()).await;
    processor
        .queue()
        .enqueue(medium_priority_packet.clone())
        .await;
    processor
        .queue()
        .enqueue(high_priority_packet.clone())
        .await;

    // 等待處理
    time::sleep(Duration::from_millis(100)).await;

    // 獲取隊列統計
    let queue_stats = processor.queue().get_stats().await;
    info!("隊列統計:");
    info!(
        "  - 高優先級: {} 入隊, {} 出隊",
        queue_stats.enqueued[0], queue_stats.dequeued[0]
    );
    info!(
        "  - 中優先級: {} 入隊, {} 出隊",
        queue_stats.enqueued[1], queue_stats.dequeued[1]
    );
    info!(
        "  - 低優先級: {} 入隊, {} 出隊",
        queue_stats.enqueued[2], queue_stats.dequeued[2]
    );

    // 停止處理器
    processor.stop().await;

    info!("封包優先級測試完成");
}

/// 測試封包監控
async fn test_packet_monitor() {
    info!("測試封包監控...");

    // 創建封包處理器
    let processor = create_default_processor();

    // 啟動處理器
    processor.start().await;

    // 等待處理器初始化
    time::sleep(Duration::from_millis(100)).await;

    // 啟用詳細日誌
    processor.monitor().set_verbose(true).await;

    // 創建測試封包
    let packets = vec![
        ClientPacket::Seed { seed: 0x12345678 },
        ClientPacket::LoginRequest {
            account: "test_user".to_string(),
            password: "test_password".to_string(),
        },
        ClientPacket::GameLogin {
            key: 0x87654321,
            account: "test_user".to_string(),
            password: "test_password".to_string(),
        },
    ];

    // 處理封包
    for packet in packets {
        info!("處理封包: {:?}", packet);

        // 將封包放入隊列
        processor.queue().enqueue(packet.clone()).await;

        // 等待處理
        time::sleep(Duration::from_millis(10)).await;
    }

    // 等待所有封包處理完成
    time::sleep(Duration::from_millis(100)).await;

    // 獲取監控統計
    let monitor_stats = processor.monitor().get_stats().await;
    info!("監控統計:");
    info!("  - 總接收: {} 封包", monitor_stats.total_received);
    info!("  - 總發送: {} 封包", monitor_stats.total_sent);

    // 停止處理器
    processor.stop().await;

    info!("封包監控測試完成");
}

#[tokio::main]
async fn main() {
    // 初始化日誌
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::INFO)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("設置日誌訂閱者失敗");

    info!("開始測試封包系統...");

    // 測試封包處理器
    test_packet_processor().await;

    // 測試封包優先級
    test_packet_priority().await;

    // 測試封包監控
    test_packet_monitor().await;

    info!("封包系統測試完成！");
}
