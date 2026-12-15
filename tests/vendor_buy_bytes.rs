use ardor_uo::network::codec::{UoCodec, UoPacket, VendorBuyEntry, VendorListEntry};
use bytes::BytesMut;
use tokio_util::codec::Encoder;

fn format_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn probe_vendor_buy_and_sell_packet_bytes() {
    let buy_container_serial = 0x4000_0001u32;
    let buy_entries = vec![
        VendorBuyEntry {
            price: 3,
            // 固定回退：ArdorUO 無權威名稱表映射時 desc=""，nameLen=0（無 NUL，client 回退 ItemData.Name）
            desc: String::new(),
        },
        VendorBuyEntry {
            price: 25,
            desc: "Bread".to_string(),
        },
    ];

    let open_buy = UoPacket::OpenBuyWindow {
        container_serial: buy_container_serial,
        items: buy_entries,
    };
    let mut buy_buf = BytesMut::new();
    UoCodec::new()
        .encode(open_buy, &mut buy_buf)
        .expect("encode UoPacket::OpenBuyWindow");

    let sell_entry = VendorListEntry {
        item_serial: 0x4000_0001,
        item_id: 0x0A28,
        amount: 1,
        weight: 1,
        price: 3,
    };
    let sell_list = UoPacket::VendorSellList {
        vendor_serial: 0x0100_0001,
        items: vec![sell_entry],
    };
    let mut sell_buf = BytesMut::new();
    UoCodec::new()
        .encode(sell_list, &mut sell_buf)
        .expect("encode UoPacket::VendorSellList");

    println!(
        "OpenBuyWindow len={} hex: {}",
        buy_buf.len(),
        format_hex(buy_buf.as_ref())
    );
    println!(
        "VendorSellList len={} hex: {}",
        sell_buf.len(),
        format_hex(sell_buf.as_ref())
    );

    // 斷言 0x74 固定樣本：id(1)+len(2)+container_serial(4)+count(1)
    // + entry0(price=3, nameLen=0, 無 NUL) + entry1(price=25, nameLen=5, "Bread", 無 NUL) = 23 bytes
    assert_eq!(buy_buf[0], 0x74);
    assert_eq!(u16::from_be_bytes([buy_buf[1], buy_buf[2]]) as usize, buy_buf.len());
    assert_eq!(&buy_buf[3..7], &buy_container_serial.to_be_bytes());
    assert_eq!(buy_buf[7], 2);
    // entry 0: price=3, desc="" -> nameLen = 0（無 NUL）
    assert_eq!(&buy_buf[8..12], &3i32.to_be_bytes());
    assert_eq!(buy_buf[12], 0);
    // entry 1: price=25, desc="Bread" -> nameLen = 5, b"Bread"（無 NUL）
    assert_eq!(&buy_buf[13..17], &25i32.to_be_bytes());
    assert_eq!(buy_buf[17], 5);
    assert_eq!(&buy_buf[18..23], b"Bread");
    assert_eq!(buy_buf.len(), 23);

    // 0x9E VendorSellList 版面（屬 Card F2 遺留修正：隨 F3 同步修正此處過期「維持原結構不變」斷言）
    // header(9) + entry(serial(4)+graphic(2)+hue(2)+amount(2)+price(u16)+nameLen(u16)) = 23 bytes
    assert_eq!(sell_buf[0], 0x9E);
    assert_eq!(u16::from_be_bytes([sell_buf[1], sell_buf[2]]) as usize, sell_buf.len());
    assert_eq!(&sell_buf[3..7], &0x0100_0001u32.to_be_bytes());
    assert_eq!(&sell_buf[7..9], &1u16.to_be_bytes());
    assert_eq!(sell_buf.len(), 23);
}

#[test]
fn open_buy_window_0x74_exact_bytes_and_u8_truncation() {
    let overlong = "X".repeat(300);
    let packet = UoPacket::OpenBuyWindow {
        container_serial: 0x4000_0099,
        items: vec![
            VendorBuyEntry {
                price: 123,
                desc: "Iron Ingot".to_string(),
            },
            VendorBuyEntry {
                price: 55,
                desc: String::new(),
            },
            VendorBuyEntry {
                price: 21,
                desc: overlong,
            },
        ],
    };
    let mut buf = BytesMut::new();
    UoCodec::new()
        .encode(packet, &mut buf)
        .expect("encode 0x74 with non-empty, empty, and >255 desc");

    // header(8) + entry0(5+10=15) + entry1(5+0=5) + entry2(5+255=260) = 288
    assert_eq!(buf[0], 0x74);
    assert_eq!(u16::from_be_bytes([buf[1], buf[2]]) as usize, buf.len());
    assert_eq!(buf.len(), 288);
    assert_eq!(&buf[3..7], &0x4000_0099u32.to_be_bytes());
    assert_eq!(buf[7], 3);

    // entry 0: non-empty desc, nameLen=10, no NUL
    assert_eq!(&buf[8..12], &123i32.to_be_bytes());
    assert_eq!(buf[12], 10);
    assert_eq!(&buf[13..23], b"Iron Ingot");

    // entry 1: empty desc, nameLen=0, no NUL
    assert_eq!(&buf[23..27], &55i32.to_be_bytes());
    assert_eq!(buf[27], 0);

    // entry 2: >255 desc truncated to 255, nameLen=255, price & order preserved
    assert_eq!(&buf[28..32], &21i32.to_be_bytes());
    assert_eq!(buf[32], 255);
    assert_eq!(&buf[33..288], vec![b'X'; 255].as_slice());
}
