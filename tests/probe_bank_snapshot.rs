//! 唯讀探針：解碼真實 DB 中指定玩家的 `PersistedPlayerItems` 快照，
//! 印出裝備／背包／銀行箱的件數與金幣明細，用來確認「銀行金幣消失」是否已反映在持久化資料中。
//!
//! 不寫檔、不開埠、不啟動伺服器。DB 路徑由環境變數 `ARDOR_PROBE_DB` 指定（請給副本）。

use ardor_uo::core::ecs::components::decode_persisted_player_items;
use ardor_uo::persistence::entity_repository::EntityData;
use ardor_uo::persistence::sqlite_entity_store::SqliteEntityStore;

const ITEM_ID_GOLD: u16 = 0x0EED;

fn dump(label: &str, items: &[ardor_uo::core::ecs::components::PersistedBackpackItem]) -> u32 {
    let gold: u32 = items
        .iter()
        .filter(|e| e.item.item_id == ITEM_ID_GOLD)
        .map(|e| u32::from(e.item.amount))
        .sum();
    println!(
        "  {label}: 件數={} 金幣合計={} | 明細={:?}",
        items.len(),
        gold,
        items
            .iter()
            .map(|e| (e.item.item_id, e.item.amount, e.serial))
            .collect::<Vec<_>>()
    );
    gold
}

#[test]
fn probe_real_db_bank_snapshot() {
    let Ok(path) = std::env::var("ARDOR_PROBE_DB") else {
        eprintln!("未設定 ARDOR_PROBE_DB，略過");
        return;
    };
    let store = SqliteEntityStore::open(&path).expect("應能開啟 DB 副本");
    let cases = [
        ("mimi  ", 627_783_866u64, 0x256B_38BAu32),
        ("allen ", 229_533_334u64, 0x0DAE_6696u32),
        ("newtest", 372_495_037u64, 0x1633_D2BDu32),
    ];

    for (name, entity_id, player_serial) in cases {
        let EntityData { components, .. } = store.load_entity_data(entity_id).expect("應能讀取實體");
        let Some(raw) = components.get("PersistedPlayerItems") else {
            println!("{name} entity={entity_id}: 無 PersistedPlayerItems");
            continue;
        };
        let items = decode_persisted_player_items(raw).expect("應能解碼快照");

        let bp = ardor_uo::core::item_network::backpack_serial(player_serial);
        let bank_new = ardor_uo::core::item_network::bank_box_serial(player_serial);
        let bank_old = 0x6000_0000u32 | (player_serial & 0x3FFF_FFFF);

        println!("=== {name} entity={entity_id} serial=0x{player_serial:08X} ===");
        println!(
            "  序列號: backpack=0x{bp:08X} bank_old=0x{bank_old:08X} bank_new=0x{bank_new:08X} | 舊式撞號={} 新式撞號={}",
            bp == bank_old,
            bp == bank_new
        );
        println!("  equipped: {} 件", items.equipped.len());
        dump("backpack", &items.backpack);
        dump("bank_box", &items.bank_box);
    }
}
