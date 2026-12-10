use ardor_uo::persistence::{PersistenceStorage, StorageConfig};

fn print_usage() {
    eprintln!("用法: cargo run --bin account_admin -- <資料庫路徑> <使用者名稱> <密碼> [電子郵件]");
    eprintln!("");
    eprintln!("範例:");
    eprintln!("  cargo run --bin account_admin -- ./data/test.db admin password123");
    eprintln!(
        "  cargo run --bin account_admin -- ./data/test.db admin password123 admin@example.com"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("錯誤: 參數不足\n");
        print_usage();
        std::process::exit(1);
    }

    let db_path = &args[1];
    let username = &args[2];
    let password = &args[3];
    let email = if args.len() > 4 {
        &args[4]
    } else {
        "cli@created.account"
    };

    let storage = match PersistenceStorage::open(&StorageConfig::new(db_path)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("錯誤: 無法開啟資料庫 '{}': {}", db_path, e);
            std::process::exit(1);
        }
    };

    let store = storage.account_store();

    match store.create_account(username, password, email) {
        Ok(account) => {
            if let Err(e) = storage.flush_sync() {
                eprintln!("⚠️ 資料庫刷盤警告: {}", e);
            }
            println!("✅ 帳號建立成功!");
            println!("   使用者名稱: {}", account.username);
            println!("   電子郵件: {}", account.email);
            println!("   狀態: {:?}", account.status);
            println!("   權限等級: {:?}", account.access_level);
        }
        Err(e) => {
            eprintln!("❌ 帳號建立失敗: {}", e);
            std::process::exit(1);
        }
    }
}
