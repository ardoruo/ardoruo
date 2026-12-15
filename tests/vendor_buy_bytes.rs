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
            // 固定回退：ArdorUO 無權威名稱表映射時 desc=""，nameLen=1 含 NUL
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
    // + entry0(price=3, nameLen=1, NUL) + entry1(price=25, nameLen=6, "Bread\0") = 25 bytes
    assert_eq!(buy_buf[0], 0x74);
    assert_eq!(u16::from_be_bytes([buy_buf[1], buy_buf[2]]) as usize, buy_buf.len());
    assert_eq!(&buy_buf[3..7], &buy_container_serial.to_be_bytes());
    assert_eq!(buy_buf[7], 2);
    // entry 0: price=3, desc="" -> nameLen = 0+1 = 1, 0x00
    assert_eq!(&buy_buf[8..12], &3i32.to_be_bytes());
    assert_eq!(buy_buf[12], 1);
    assert_eq!(buy_buf[13], 0x00);
    // entry 1: price=25, desc="Bread" -> nameLen = 5+1 = 6, b"Bread\0"
    assert_eq!(&buy_buf[14..18], &25i32.to_be_bytes());
    assert_eq!(buy_buf[18], 6);
    assert_eq!(&buy_buf[19..25], b"Bread\0");
    assert_eq!(buy_buf.len(), 25);

    // 0x9E VendorSellList 維持原結構不變
    assert_eq!(sell_buf[0], 0x9E);
    assert_eq!(&sell_buf[3..7], &0x0100_0001u32.to_be_bytes());
    assert_eq!(sell_buf.len(), 23);
}
