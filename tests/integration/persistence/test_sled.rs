use sled::Db;

fn main() {
    let path = "data/ardor_data.db";
    println!("尝试打开数据库: {}", path);

    match sled::open(path) {
        Ok(db) => {
            println!("数据库打开成功");
            drop(db);
            println!("数据库已关闭");
        }
        Err(e) => {
            println!("数据库打开失败: {}", e);
            println!("错误类型: {:?}", e);
        }
    }
}
