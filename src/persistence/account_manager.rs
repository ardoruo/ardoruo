//! 帳號領域模型與認證輔助函式
//!
//! 定義帳號與角色領域資料結構，並提供密碼雜湊與會話金鑰產生等共用工具；
//! 實際儲存操作已由 `SqliteAccountStore`（WAL 模式）承擔。

use serde::{Deserialize, Serialize};

/// 帳號狀態
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum AccountStatus {
    Active,
    Banned,
    Suspended,
    Inactive,
}

/// 帳號權限等級
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum AccountAccessLevel {
    Player,
    Counselor,
    GameMaster,
    Seer,
    Administrator,
    Owner,
}

/// 帳號數據結構
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountData {
    pub username: String,
    pub password_hash: String,
    pub email: String,
    pub created_at: u64,
    pub last_login: u64,
    pub status: AccountStatus,
    pub access_level: AccountAccessLevel,
    pub characters: Vec<CharacterData>,
    pub ip_addresses: Vec<String>,
    pub failed_attempts: u8,
    pub last_failed_attempt: u64,
    pub session_key: Option<String>,
    pub session_expiry: Option<u64>,
}

/// 角色數據結構
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CharacterData {
    pub name: String,
    pub entity_id: u64,
    pub created_at: u64,
    pub last_played: u64,
    pub total_play_time: u64,
    pub deleted: bool,
}

pub(super) fn hash_password(password: &str) -> String {
    format!("{:x}", md5::compute(password))
}

pub(super) fn verify_password(password: &str, hash: &str) -> bool {
    hash_password(password) == hash
}

pub(super) fn generate_session_key() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let mut bytes = [0u8; 32];
    rng.fill(&mut bytes);
    hex::encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_password_hashing_and_session_key() {
        let hash = hash_password("secret123");
        assert!(verify_password("secret123", &hash));
        assert!(!verify_password("wrong", &hash));

        let k1 = generate_session_key();
        let k2 = generate_session_key();
        assert_eq!(k1.len(), 64);
        assert_ne!(k1, k2);
    }
}
