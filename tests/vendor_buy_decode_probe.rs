//! v3 偵查：驗證 `UoCodec` 能否解碼 ClassicUO 實際送出的 client→server 封包。
//! 不連網、不綁埠。Seed 依 codec 握手語意只餵 4 bytes（0xEF + 3）。

use ardor_uo::network::codec::{UoCodec, UoPacket};
use bytes::BytesMut;
use tokio_util::codec::Decoder;

/// 最小 Seed 握手：0xEF + 3 bytes（codec 未見 0x80/0x91 時固定消耗 4 bytes）。
fn minimal_seed() -> [u8; 4] {
    [0xEF, 0x00, 0x00, 0x01]
}

/// ClassicUO `OutgoingPackets.Send_BuyRequest`（變長）：
/// 0x3B + len(2) + vendor_serial(4) + count(1: 0x02) + [0x1A + u32 + u16]*
fn classicuo_buy_request(vendor_serial: u32, items: &[(u32, u16)]) -> Vec<u8> {
    let mut body = Vec::new();
    if items.is_empty() {
        body.push(0x00);
    } else {
        body.push(0x02);
        for &(serial, amount) in items {
            body.push(0x1A);
            body.extend_from_slice(&serial.to_be_bytes());
            body.extend_from_slice(&amount.to_be_bytes());
        }
    }
    let total = 1 + 2 + 4 + body.len();
    let mut packet = vec![0x3B];
    packet.extend_from_slice(&(total as u16).to_be_bytes());
    packet.extend_from_slice(&vendor_serial.to_be_bytes());
    packet.extend_from_slice(&body);
    packet
}

fn decode_one(codec: &mut UoCodec, chunk: &[u8]) -> Option<UoPacket> {
    let mut src = BytesMut::from(chunk);
    match codec.decode(&mut src) {
        Ok(packet) => packet,
        Err(e) => {
            eprintln!("   ↳ decode Err: {e}");
            None
        }
    }
}

#[test]
fn decode_client_buy_request_after_seed() {
    let mut codec = UoCodec::new();
    // 1) 建立 Seed 狀態
    let _ = decode_one(&mut codec, &minimal_seed());

    // 2) 對照組：client→server DoubleClick（0x06 + u32 serial）
    let control = decode_one(&mut codec, &[0x06, 0x00, 0x00, 0x00, 0x42]);
    eprintln!("📥 對照 DoubleClick(0x06) -> {control:?}");
    assert!(
        matches!(control, Some(UoPacket::DoubleClick { .. })),
        "對照組 0x06 應解出 DoubleClick，否則解碼方法無效：{control:?}"
    );

    // 3) 目標：0x3B 買入請求（嘗試多種欄位變體，找出 codec 接受的格式）
    let vendor_serial: u32 = 0x7600_0101;
    let item_serial: u32 = 0x4000_0001;
    let mut base_body = vec![0x02u8, 0x1A];
    base_body.extend_from_slice(&item_serial.to_be_bytes());
    base_body.extend_from_slice(&1u16.to_be_bytes());

    let mut variants: Vec<(&str, Vec<u8>)> = Vec::new();
    let build = |body: &[u8]| {
        let total = 1 + 2 + 4 + body.len();
        let mut p = vec![0x3B];
        p.extend_from_slice(&(total as u16).to_be_bytes());
        p.extend_from_slice(&vendor_serial.to_be_bytes());
        p.extend_from_slice(body);
        p
    };
    variants.push(("ClassicUO: count=0x02 + 0x1A", build(&base_body)));
    let no_marker: Vec<u8> = {
        let mut b = vec![0x02u8];
        b.extend_from_slice(&item_serial.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b
    };
    variants.push(("count=0x02 無 0x1A", build(&no_marker)));
    let count_one: Vec<u8> = {
        let mut b = vec![0x01u8];
        b.extend_from_slice(&item_serial.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b
    };
    variants.push(("count=0x01 無 0x1A", build(&count_one)));
    variants.push(("count=0x00 空", build(&[0x00u8])));

    let mut decoded = None;
    for (label, bytes) in variants {
        let packet = decode_one(&mut codec, &bytes);
        eprintln!("📥 0x3B 變體 [{label}] -> {packet:?}");
        if packet.is_some() && decoded.is_none() {
            decoded = Some((label, packet.unwrap()));
        }
    }
    eprintln!("📥 0x3B 買入 -> {decoded:?}");

    match decoded {
        Some((label, UoPacket::BuyItems { vendor_serial: v, items })) => {
            eprintln!("✅ 命中格式: {label}");
            assert_eq!(v, vendor_serial);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].item_serial, item_serial);
            assert_eq!(items[0].amount, 1);
        }
        other => panic!(
            "所有 0x3B 變體皆未解出 UoPacket::BuyItems，實際 {other:?}；\
             若為 None 表示 codec 靜默吞掉（保護區，僅報告不修）"
        ),
    }
}
