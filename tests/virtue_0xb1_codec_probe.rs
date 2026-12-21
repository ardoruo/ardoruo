//! 黑盒探查：驗證 `UoCodec` 對兩種 ClassicUO `0xB1` 封包格式的接受／丟棄行為。
//! - 15B `Send_VirtueGumpResponse`：`0xB1` + len(2) + serial(4) + `0x000001CD`(4) + code(4)
//! - 23B 標準 `Send_GumpResponse`：`0xB1` + len(2) + local(4) + server_gump(4) + button(4) + switches(4=0) + text_entries(4=0)
//!
//! # 客戶端路由證據（ClassicUO 靜態源碼審計）
//! - `PacketHandlers.cs:6644-6653`：Gump parser 僅在 `gumppic` token 第 5 參數含
//!   `virtuegumpitem`（不分大小寫，即 `class=VirtueGumpItem`）時才例化 `VirtueGumpPic`，
//!   進而走 15B `Send_VirtueGumpResponse`（`OutgoingPackets.cs:1321`）路徑。
//! - 本伺服現行 Virtue Gump layout 全為標準 `{ button ... }` token，且全倉 grep
//!   `class=VirtueGumpItem` 為 0 命中，因此客戶端點按按鈕必經 `GameActions.cs:553`
//!   → `OutgoingPackets.cs:1262` 的 `Send_GumpResponse`（動態長度 ≥23B）。
//! - 已知缺口：上述屬靜態源碼推論，live 2593 實機 wire 採集確認待用戶明文授權後另卡執行。

use ardor_uo::core::ecs::systems::virtues::{CLASSICUO_VIRTUE_REQUEST_GUMP_ID, VIRTUE_GUMP_ID};
use ardor_uo::network::codec::{UoCodec, UoPacket};
use bytes::BytesMut;
use tokio_util::codec::Decoder;

/// 最小 Seed 握手：0xEF + 3 bytes（codec 未見 0x80/0x91 時固定消耗 4 bytes）。
fn minimal_seed() -> [u8; 4] {
    [0xEF, 0x00, 0x00, 0x01]
}

/// ClassicUO `OutgoingPackets.Send_VirtueGumpResponse`（15 bytes）。
fn classicuo_virtue_gump_response_15b(serial: u32, code: u32) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(15);
    pkt.push(0xB1);
    pkt.extend_from_slice(&15u16.to_be_bytes());
    pkt.extend_from_slice(&serial.to_be_bytes());
    pkt.extend_from_slice(&CLASSICUO_VIRTUE_REQUEST_GUMP_ID.to_be_bytes());
    pkt.extend_from_slice(&code.to_be_bytes());
    assert_eq!(pkt.len(), 15);
    pkt
}

/// ClassicUO `OutgoingPackets.Send_GumpResponse`（0 switches / 0 text entries = 23 bytes）。
fn classicuo_standard_gump_response_23b(local: u32, server_gump: u32, button: u32) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(23);
    pkt.push(0xB1);
    pkt.extend_from_slice(&23u16.to_be_bytes());
    pkt.extend_from_slice(&local.to_be_bytes());
    pkt.extend_from_slice(&server_gump.to_be_bytes());
    pkt.extend_from_slice(&button.to_be_bytes());
    pkt.extend_from_slice(&0u32.to_be_bytes()); // switch_count = 0
    pkt.extend_from_slice(&0u32.to_be_bytes()); // text_count = 0
    assert_eq!(pkt.len(), 23);
    pkt
}

fn decode_one(codec: &mut UoCodec, chunk: &[u8]) -> Result<Option<UoPacket>, std::io::Error> {
    let mut src = BytesMut::from(chunk);
    codec.decode(&mut src)
}

#[test]
fn probe_0xb1_15b_virtue_vs_23b_standard_gump_response() {
    let player_serial: u32 = 0x0000_00AA;

    // 1) 對照組：確認 Seed 後 UoCodec 公開 decode API 正常運作
    let mut codec_15b = UoCodec::new();
    let _ = decode_one(&mut codec_15b, &minimal_seed());
    let control = decode_one(&mut codec_15b, &[0x06, 0x00, 0x00, 0x00, 0x42]);
    assert!(
        matches!(control, Ok(Some(UoPacket::DoubleClick { .. }))),
        "對照組 0x06 應解出 DoubleClick，實際：{control:?}"
    );

    // 2) 15B Send_VirtueGumpResponse：應被 UoCodec 丟棄（不解出 GumpResponse）
    let pkt_15b = classicuo_virtue_gump_response_15b(player_serial, 0x0069);
    let res_15b = decode_one(&mut codec_15b, &pkt_15b);
    assert!(
        !matches!(res_15b, Ok(Some(UoPacket::GumpResponse { .. }))),
        "15B 0xB1 VirtueGumpResponse 應被丟棄，實際：{res_15b:?}"
    );

    // 3) 23B 標準 Send_GumpResponse：應被 UoCodec 接受為 UoPacket::GumpResponse
    let mut codec_23b = UoCodec::new();
    let _ = decode_one(&mut codec_23b, &minimal_seed());
    let pkt_23b = classicuo_standard_gump_response_23b(player_serial, VIRTUE_GUMP_ID, 1);
    let res_23b = decode_one(&mut codec_23b, &pkt_23b);
    match res_23b {
        Ok(Some(UoPacket::GumpResponse {
            serial,
            gump_id,
            button_id,
            switches,
            text_entries,
        })) => {
            assert_eq!(serial, player_serial);
            assert_eq!(gump_id, VIRTUE_GUMP_ID);
            assert_eq!(button_id, 1);
            assert!(switches.is_empty());
            assert!(text_entries.is_empty());
        }
        other => panic!(
            "23B 標準 0xB1 Send_GumpResponse 應解出 UoPacket::GumpResponse，實際：{other:?}"
        ),
    }
}
