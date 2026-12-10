//! Web 管理後台線上玩家干預端對端整合測試（`T3.3.4`）
//!
//! 以真實 [`WorldManager`] 與有界網路橋接建立「模擬世界」，並登記兩條線上
//! 會話：
//! 1. 會話 A：橋接層模擬玩家，用於驗證救援傳送座標與全服廣播封包。
//! 2. 會話 B：真實 [`ClientSession`]（`DuplexStream`），用於驗證踢線後
//!    [`SessionState`] 轉為 [`SessionState::Disconnected`]。
//!
//! 三條 [`AdminCommand`] 皆經由 ECS 管理命令通道派發，由
//! [`WorldManager::process_admin_commands`] 於同步 Tick 內處理，Handler 端
//! 僅透過 `AdminBridge` 契約溝通，不直接持有或鎖定 Bevy ECS `World`。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ardor_uo::core::ecs::components::{Player, Transform};
use ardor_uo::core::ecs::systems::movement::Movement;
use ardor_uo::core::network_bridge::{
    EcsNetworkBridge, EcsToNetEvent, SessionId, SessionLink, UoAppearance, create_network_bridge,
};
use ardor_uo::core::world_manager::WorldManager;
use ardor_uo::infra::config::Config;
use ardor_uo::network::codec::UoPacket;
use ardor_uo::network::session::{ClientSession, SessionState};
use ardor_uo::persistence::{AccountStore, PersistenceStorage, StorageConfig};
use ardor_uo::web_admin::bridge::{
    AdminCommand, AdminCommandReceiver, BroadcastMessageOutcome, KickPlayerOutcome,
    RescuePlayerOutcome, RescueTarget,
};
use bevy_ecs::prelude::Entity;
use glam::Vec3;
use tokio::sync::mpsc;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 模擬玩家持久化實體 ID（會話 A）
const CHARACTER_A: u64 = 1001;
/// 真實會話玩家持久化實體 ID（會話 B，踢線目標）
const CHARACTER_B: u64 = 1002;

/// 在模擬世界中登記一條線上會話並生成對應玩家實體
fn spawn_simulated_player(
    world: &mut WorldManager,
    session_id: SessionId,
    position: (u16, u16, i8),
    serial: u32,
    character_id: u64,
) -> Result<(Entity, mpsc::Receiver<EcsToNetEvent>), Box<dyn std::error::Error>> {
    let (outbound_tx, outbound_rx) = mpsc::channel(32);
    let addr: SocketAddr = "127.0.0.1:2593".parse()?;

    let entity = world
        .ecs_world
        .spawn((
            Player::default(),
            Transform::new(
                Vec3::new(
                    f32::from(position.0),
                    f32::from(position.1),
                    f32::from(position.2),
                ),
                0,
                0,
            ),
            Movement::default(),
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: character_id,
            },
            UoAppearance::default(),
        ))
        .id();

    let Some(mut bridge) = world.ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
        return Err(std::io::Error::other("ECS 網路橋接資源尚未初始化").into());
    };
    bridge.register_session(session_id, addr, outbound_tx);
    bridge.bind_player_entity(
        session_id,
        entity,
        format!("account-{serial:08X}"),
        format!("player-{serial:08X}"),
        serial,
        character_id,
    );

    Ok((entity, outbound_rx))
}

/// 建立已進入 `InGame` 的真實會話，並在 ECS 世界生成／綁定其玩家實體
///
/// 回傳會話 Handle 與客戶端端點；客戶端端點必須由呼叫端持有至會話結束，
/// 否則 `run()` 會因 EOF 提前斷線。
#[allow(clippy::type_complexity)]
fn spawn_real_in_game_session(
    world: &mut WorldManager,
    net_sender: &ardor_uo::core::network_bridge::NetToEcsSender,
    account_store: Arc<dyn AccountStore>,
    serial: u32,
    character_id: u64,
) -> Result<
    (
        SessionId,
        Arc<tokio::sync::Mutex<ClientSession<tokio::io::DuplexStream>>>,
        tokio::io::DuplexStream,
    ),
    Box<dyn std::error::Error>,
> {
    let addr: SocketAddr = "127.0.0.1:2593".parse()?;
    let (server_stream, client_stream) = tokio::io::duplex(16 * 1024);

    let mut session =
        ClientSession::new(server_stream, addr, account_store, Config::default().server);
    for state in [
        SessionState::Authenticating,
        SessionState::SelectingServer,
        SessionState::CharSelect,
        SessionState::InGame,
    ] {
        session.transition_to(state)?;
    }
    session = session.with_ecs_bridge(net_sender.clone());

    let session_id = session
        .session_id()
        .ok_or_else(|| std::io::Error::other("真實會話未分配 session_id"))?;

    // 處理 `with_ecs_bridge` 送出的 SessionConnected，完成 ECS 端登記
    {
        let Some(mut bridge) = world.ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
            return Err(std::io::Error::other("ECS 網路橋接資源尚未初始化").into());
        };
        bridge.process_incoming_commands();
    }

    let entity = world
        .ecs_world
        .spawn((
            Player::default(),
            Transform::new(Vec3::new(2048.0, 2048.0, 0.0), 0, 0),
            Movement::default(),
            SessionLink {
                session_id,
                player_serial: serial,
                persistent_entity_id: character_id,
            },
            UoAppearance::default(),
        ))
        .id();

    let Some(mut bridge) = world.ecs_world.get_resource_mut::<EcsNetworkBridge>() else {
        return Err(std::io::Error::other("ECS 網路橋接資源尚未初始化").into());
    };
    bridge.bind_player_entity(
        session_id,
        entity,
        "account-real".to_string(),
        "KickTarget".to_string(),
        serial,
        character_id,
    );

    // 客戶端端點必須存活至會話結束，否則 `run()` 會立即看到 EOF 而斷線
    Ok((
        session_id,
        Arc::new(tokio::sync::Mutex::new(session)),
        client_stream,
    ))
}

/// 排空指定會話的出站事件，僅保留送出的 UO 封包
fn drain_packets(receiver: &mut mpsc::Receiver<EcsToNetEvent>) -> Vec<UoPacket> {
    let mut packets = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if let EcsToNetEvent::SendPacket(packet) = event {
            packets.push(packet);
        }
    }
    packets
}

#[tokio::test]
async fn admin_player_commands_update_rescue_broadcast_and_kick() -> TestResult {
    let dir = tempfile::tempdir()?;
    let storage = PersistenceStorage::open(&StorageConfig::new(dir.path().join("players.db")))?;

    let (net_sender, network_bridge) = create_network_bridge(32, 32);
    let (admin_tx, admin_rx) = mpsc::channel(8);
    let mut world = WorldManager::new("WebAdminPlayersIntegration", 1)
        .with_network_bridge(network_bridge)
        .with_admin_command_receiver(AdminCommandReceiver::new(admin_rx));

    // 模擬會話 A：位於 Britain 西北方，救援後應被傳送至安全點
    let session_a = net_sender.allocate_session_id();
    let (entity_a, mut rx_a) = spawn_simulated_player(
        &mut world,
        session_a,
        (1500, 1600, 0),
        0x0000_000A,
        CHARACTER_A,
    )?;

    // 真實會話 B：踢線後應由 `ClientSession` 自行轉為 `Disconnected`
    let (session_b, session_b_handle, _client_b) = spawn_real_in_game_session(
        &mut world,
        &net_sender,
        storage.account_store(),
        0x0000_000B,
        CHARACTER_B,
    )?;
    let session_runner = {
        let session = Arc::clone(&session_b_handle);
        tokio::spawn(async move { session.lock().await.run().await })
    };

    // ── 1. 救援傳送：缺省座標應採用 Britain 安全點 ──
    let (command, response) = AdminCommand::rescue_player(CHARACTER_A, None);
    admin_tx.send(command).await?;
    assert_eq!(world.process_admin_commands(), 1);
    let rescue: RescuePlayerOutcome = response.await??;
    assert_eq!(rescue.character_id, CHARACTER_A);
    assert_eq!(
        (rescue.map_id, rescue.x, rescue.y, rescue.z),
        (RescueTarget::BRITAIN.map_id, 1438, 1695, 0)
    );

    let transform_a = world
        .ecs_world
        .get::<Transform>(entity_a)
        .ok_or_else(|| std::io::Error::other("會話 A 缺少 Transform 組件"))?;
    assert_eq!(transform_a.position, Vec3::new(1438.0, 1695.0, 0.0));
    assert_eq!(transform_a.map_id, 0);

    let rescue_packets = drain_packets(&mut rx_a);
    assert!(
        rescue_packets.iter().any(|packet| matches!(
            packet,
            UoPacket::DrawPlayer {
                x: 1438,
                y: 1695,
                z: 0,
                ..
            }
        )),
        "救援後會話 A 應收到 0x20 DrawPlayer 座標同步封包"
    );

    // ── 2. 全服廣播：所有 InGame 會話都應收到系統訊息封包 ──
    let (command, response) = AdminCommand::broadcast_message("全服測試公告", 0x0021);
    admin_tx.send(command).await?;
    assert_eq!(world.process_admin_commands(), 1);
    let broadcast: BroadcastMessageOutcome = response.await??;
    assert_eq!(broadcast.delivered_count, 2);

    let broadcast_packets = drain_packets(&mut rx_a);
    assert!(
        broadcast_packets.iter().any(|packet| matches!(
            packet,
            UoPacket::MessageUnicode { text, hue: 0x0021, .. } if text == "全服測試公告"
        )),
        "會話 A 應收到 0xAE MessageUnicode 全服廣播封包"
    );

    // ── 3. 踢線：真實會話應收到斷線指令並轉為 Disconnected ──
    let (command, response) = AdminCommand::kick_player(CHARACTER_B, "整合測試踢線");
    admin_tx.send(command).await?;
    assert_eq!(world.process_admin_commands(), 1);
    let kick: KickPlayerOutcome = response.await??;
    assert_eq!(kick.character_id, CHARACTER_B);
    assert_eq!(kick.kicked_sessions, 1);

    let session_result = tokio::time::timeout(Duration::from_secs(3), session_runner)
        .await
        .map_err(|_| std::io::Error::other("等待被踢會話結束逾時"))??;
    session_result?;

    let final_state = session_b_handle.lock().await.state().clone();
    assert_eq!(
        final_state,
        SessionState::Disconnected,
        "踢線後真實會話狀態應轉為 Disconnected"
    );

    // 會話結束時送出 SessionDisconnected，處理後橋接表應移除該會話
    if let Some(mut bridge) = world.ecs_world.get_resource_mut::<EcsNetworkBridge>() {
        bridge.process_incoming_commands();
    }
    let remaining = world
        .ecs_world
        .get_resource::<EcsNetworkBridge>()
        .and_then(|bridge| bridge.session_entry(session_b).map(|_| ()));
    assert!(remaining.is_none(), "踢線後會話 B 應自 ECS 橋接表移除");

    Ok(())
}
