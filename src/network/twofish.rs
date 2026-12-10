//! UO 協議的 Twofish 加密實現
//!
//! Twofish 是一種對稱加密算法，由 Bruce Schneier 等人設計，
//! 是 AES 競賽的最終入圍者之一。UO 協議使用 Twofish 進行加密通信。

use rand::Rng;
use thiserror::Error;
use twofish::Twofish;
use twofish::cipher::generic_array::GenericArray;
use twofish::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};

/// Twofish 加密錯誤類型
#[derive(Debug, Error)]
pub enum TwofishError {
    #[error("加密錯誤: {0}")]
    EncryptionError(String),

    #[error("解密錯誤: {0}")]
    DecryptionError(String),

    #[error("無效的密鑰長度")]
    InvalidKeyLength,

    #[error("無效的初始化向量長度")]
    InvalidIvLength,

    #[error("數據長度不是塊大小的倍數")]
    InvalidDataLength,
}

/// Twofish 加密結果類型
pub type TwofishResult<T> = Result<T, TwofishError>;

/// Twofish 加密器
pub struct TwofishCipher {
    key: [u8; 16], // 128 位密鑰
    cipher: Twofish,
}

impl TwofishCipher {
    /// 創建新的 Twofish 加密器
    pub fn new(key: &[u8]) -> TwofishResult<Self> {
        if key.len() != 16 {
            return Err(TwofishError::InvalidKeyLength);
        }

        let mut key_array = [0u8; 16];
        key_array.copy_from_slice(key);

        // 擴展密鑰到 32 字節 (Twofish 需要 256 位密鑰)
        let mut extended_key = [0u8; 32];
        extended_key[..16].copy_from_slice(&key_array);
        extended_key[16..].copy_from_slice(&key_array);

        let key_array_ga = GenericArray::from(extended_key);
        let cipher = Twofish::new(&key_array_ga);

        Ok(Self {
            key: key_array,
            cipher,
        })
    }

    /// 從十六進制字符串創建密鑰
    pub fn from_hex(hex_key: &str) -> TwofishResult<Self> {
        let key = hex::decode(hex_key).map_err(|e| TwofishError::EncryptionError(e.to_string()))?;

        Self::new(&key)
    }

    /// 生成隨機密鑰
    pub fn random() -> Self {
        let mut key = [0u8; 16];
        rand::thread_rng().fill(&mut key);

        // 擴展密鑰到 32 字節 (Twofish 需要 256 位密鑰)
        let mut extended_key = [0u8; 32];
        extended_key[..16].copy_from_slice(&key);
        extended_key[16..].copy_from_slice(&key);

        let key_array_ga = GenericArray::from(extended_key);
        let cipher = Twofish::new(&key_array_ga);

        Self { key, cipher }
    }

    /// 加密數據 (CBC 模式)
    pub fn encrypt(&self, data: &[u8]) -> TwofishResult<Vec<u8>> {
        // 生成隨機初始化向量
        let mut iv = [0u8; 16];
        rand::thread_rng().fill(&mut iv);

        // 填充數據以使其長度為 16 的倍數
        let padded_data = self.pad_data(data);

        // 加密數據 (CBC 模式)
        let mut encrypted_data = Vec::with_capacity(padded_data.len());
        let mut prev_block = iv;

        for chunk in padded_data.chunks(16) {
            let mut block = [0u8; 16];
            block.copy_from_slice(chunk);

            // XOR 與前一個塊
            for i in 0..16 {
                block[i] ^= prev_block[i];
            }

            // 加密塊
            let mut block_array = GenericArray::from(block);
            self.cipher.encrypt_block(&mut block_array);
            let block_bytes: [u8; 16] = block_array.into();

            // 添加到結果
            encrypted_data.extend_from_slice(&block_bytes);
            prev_block = block_bytes;
        }

        // 將 IV 添加到加密數據的前面
        let mut result = Vec::with_capacity(iv.len() + encrypted_data.len());
        result.extend_from_slice(&iv);
        result.extend_from_slice(&encrypted_data);

        Ok(result)
    }

    /// 解密數據 (CBC 模式)
    pub fn decrypt(&self, encrypted_data: &[u8]) -> TwofishResult<Vec<u8>> {
        // 檢查數據長度
        if encrypted_data.len() < 16 {
            return Err(TwofishError::DecryptionError("數據太短".to_string()));
        }

        if !(encrypted_data.len() - 16).is_multiple_of(16) {
            return Err(TwofishError::InvalidDataLength);
        }

        // 從加密數據中提取 IV
        let iv = &encrypted_data[0..16];
        let ciphertext = &encrypted_data[16..];

        // 解密數據 (CBC 模式)
        let mut decrypted_data = Vec::with_capacity(ciphertext.len());
        let mut prev_block = iv.to_vec();

        for chunk in ciphertext.chunks(16) {
            let mut block = [0u8; 16];
            block.copy_from_slice(chunk);

            // 保存當前加密塊用於下一輪
            let current_encrypted_block = block;

            // 解密塊
            let mut block_array = GenericArray::from(block);
            self.cipher.decrypt_block(&mut block_array);
            let mut block_bytes: [u8; 16] = block_array.into();

            // XOR 與前一個塊
            for i in 0..16 {
                block_bytes[i] ^= prev_block[i];
            }

            // 添加到結果
            decrypted_data.extend_from_slice(&block_bytes);
            prev_block = current_encrypted_block.to_vec();
        }

        // 移除填充
        let unpadded_data = self.unpad_data(&decrypted_data)?;

        Ok(unpadded_data)
    }

    /// 獲取密鑰的十六進制表示
    pub fn key_hex(&self) -> String {
        hex::encode(self.key)
    }

    // PKCS#7 填充
    fn pad_data(&self, data: &[u8]) -> Vec<u8> {
        let block_size = 16;
        let padding_size = block_size - (data.len() % block_size);
        let padding_byte = padding_size as u8;

        let mut padded_data = Vec::with_capacity(data.len() + padding_size);
        padded_data.extend_from_slice(data);
        padded_data.extend(std::iter::repeat_n(padding_byte, padding_size));

        padded_data
    }

    // PKCS#7 去除填充
    fn unpad_data(&self, data: &[u8]) -> TwofishResult<Vec<u8>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }

        let padding_size = data[data.len() - 1] as usize;
        if padding_size > 16 || padding_size == 0 {
            return Err(TwofishError::DecryptionError("無效的填充".to_string()));
        }

        // 檢查填充是否有效
        for i in 1..=padding_size {
            if data[data.len() - i] != padding_size as u8 {
                return Err(TwofishError::DecryptionError("無效的填充".to_string()));
            }
        }

        Ok(data[0..(data.len() - padding_size)].to_vec())
    }
}

/// 使用默認密鑰加密數據
pub fn encrypt(data: &[u8], key: &[u8]) -> TwofishResult<Vec<u8>> {
    let cipher = TwofishCipher::new(key)?;
    cipher.encrypt(data)
}

/// 使用默認密鑰解密數據
pub fn decrypt(encrypted_data: &[u8], key: &[u8]) -> TwofishResult<Vec<u8>> {
    let cipher = TwofishCipher::new(key)?;
    cipher.decrypt(encrypted_data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypt_decrypt() {
        let key = b"0123456789ABCDEF"; // 16 字節密鑰
        let data = b"Hello, World! This is a test of Twofish encryption.";

        let cipher = TwofishCipher::new(key).unwrap();
        let encrypted = cipher.encrypt(data).unwrap();
        let decrypted = cipher.decrypt(&encrypted).unwrap();

        assert_eq!(data, &decrypted[..]);
    }

    #[test]
    fn test_random_key() {
        let cipher = TwofishCipher::random();
        let data = b"Testing with random key";

        let encrypted = cipher.encrypt(data).unwrap();
        let decrypted = cipher.decrypt(&encrypted).unwrap();

        assert_eq!(data, &decrypted[..]);
    }

    #[test]
    fn test_hex_key() {
        let hex_key = "0123456789ABCDEF0123456789ABCDEF";
        let cipher = TwofishCipher::from_hex(hex_key).unwrap();
        let data = b"Testing with hex key";

        let encrypted = cipher.encrypt(data).unwrap();
        let decrypted = cipher.decrypt(&encrypted).unwrap();

        assert_eq!(data, &decrypted[..]);
    }

    #[test]
    fn test_invalid_key_length() {
        let key = b"too_short";
        let result = TwofishCipher::new(key);

        assert!(result.is_err());
        match result {
            Err(TwofishError::InvalidKeyLength) => (),
            _ => panic!("Expected InvalidKeyLength error"),
        }
    }

    #[test]
    fn test_empty_data() {
        let key = b"0123456789ABCDEF";
        let data = b"";

        let cipher = TwofishCipher::new(key).unwrap();
        let encrypted = cipher.encrypt(data).unwrap();
        let decrypted = cipher.decrypt(&encrypted).unwrap();

        assert_eq!(data, &decrypted[..]);
    }

    #[test]
    fn test_padding() {
        let cipher = TwofishCipher::random();

        // 測試不同長度的數據
        for len in 1..32 {
            let data = vec![0x42; len];
            let padded = cipher.pad_data(&data);

            // 檢查填充後的長度是否為 16 的倍數
            assert_eq!(padded.len() % 16, 0);

            // 檢查原始數據是否保持不變
            assert_eq!(&data[..], &padded[..len]);

            // 檢查填充值是否正確
            let padding_value = padded[padded.len() - 1];
            for i in 1..=padding_value as usize {
                assert_eq!(padded[padded.len() - i], padding_value);
            }

            // 測試去除填充
            let unpadded = cipher.unpad_data(&padded).unwrap();
            assert_eq!(data, unpadded);
        }
    }
}
