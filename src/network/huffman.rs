//! UO 協議的 Huffman 壓縮/解壓縮實現
//!
//! 參考來源：
//! - ClassicUO: https://github.com/ClassicUO/ClassicUO
//! - ServUO: https://github.com/ServUO/ServUO

use std::io;
use thiserror::Error;

use crate::network::huffman_table::{HUFFMAN_TABLE as UO_HUFFMAN_TABLE, HuffmanEncoding};

/// Huffman 壓縮錯誤類型
#[derive(Debug, Error)]
pub enum HuffmanError {
    #[error("解壓縮時遇到無效的位元流")]
    InvalidBitStream,
    #[error("解壓縮時遇到未知的編碼")]
    UnknownEncoding,
    #[error("IO 錯誤: {0}")]
    Io(#[from] io::Error),
}

/// Huffman 解碼樹節點
enum HuffmanNode {
    Leaf(u8),                                   // 葉節點對應原始字節
    Branch(Box<HuffmanNode>, Box<HuffmanNode>), // 0/1 分支
}

/// Huffman 壓縮表
pub struct HuffmanTable {
    encodings: [HuffmanEncoding; 256], // 256 個字節的編碼表
    decoding_tree: HuffmanNode,        // 解碼用的二元樹
}

/// 位元讀取器輔助結構
struct BitReader<'a> {
    data: &'a [u8],
    bit_position: usize, // 當前位元位置 (0 = 第一個字節的最高位)
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit_position: 0,
        }
    }

    /// 讀取一個位元 (0 或 1)
    fn read_bit(&mut self) -> Option<u8> {
        if self.bit_position / 8 >= self.data.len() {
            return None;
        }

        let byte = self.data[self.bit_position / 8];
        let bit_index = 7 - (self.bit_position % 8); // 最高位優先
        let bit = (byte >> bit_index) & 1;

        self.bit_position += 1;
        Some(bit)
    }

    /// 讀取多個位元
    fn read_bits(&mut self, count: usize) -> Option<u32> {
        let mut result = 0;
        for _ in 0..count {
            let bit = self.read_bit()?;
            result = (result << 1) | bit as u32;
        }
        Some(result)
    }

    /// 獲取當前位元位置
    fn position(&self) -> usize {
        self.bit_position
    }
}

/// 位元寫入器輔助結構
struct BitWriter {
    data: Vec<u8>,
    current_byte: u8,
    bit_position: u8, // 當前字節中的位元位置 (0-7)
}

impl BitWriter {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            current_byte: 0,
            bit_position: 0,
        }
    }

    /// 寫入一個位元
    fn write_bit(&mut self, bit: u8) {
        self.current_byte = (self.current_byte << 1) | (bit & 1);
        self.bit_position += 1;

        if self.bit_position == 8 {
            self.data.push(self.current_byte);
            self.current_byte = 0;
            self.bit_position = 0;
        }
    }

    /// 寫入多個位元
    fn write_bits(&mut self, bits: u32, count: u8) {
        for i in (0..count).rev() {
            let bit = ((bits >> i) & 1) as u8;
            self.write_bit(bit);
        }
    }

    /// 完成寫入並返回結果
    fn finish(mut self) -> Vec<u8> {
        if self.bit_position > 0 {
            // 填充剩餘位元
            self.current_byte <<= 8 - self.bit_position;
            self.data.push(self.current_byte);
        }
        self.data
    }
}

impl HuffmanTable {
    /// 建立新的 Huffman 表（使用 UO 標準編碼表）
    pub fn new() -> Self {
        // 使用 huffman_table.rs 中的 UO_HUFFMAN_TABLE 常量
        let decoding_tree = Self::build_decoding_tree(&UO_HUFFMAN_TABLE);

        Self {
            encodings: UO_HUFFMAN_TABLE,
            decoding_tree,
        }
    }

    /// 建立解碼樹
    fn build_decoding_tree(encodings: &[HuffmanEncoding; 256]) -> HuffmanNode {
        let mut root = HuffmanNode::Branch(
            Box::new(HuffmanNode::Leaf(0)), // 臨時值
            Box::new(HuffmanNode::Leaf(0)),
        );

        // 為每個字節建立解碼路徑
        for (byte, encoding) in encodings.iter().enumerate() {
            if encoding.bit_length == 0 {
                continue;
            }

            let mut current = &mut root;
            for i in (0..encoding.bit_length).rev() {
                let bit = ((encoding.code >> i) & 1) as u8;

                match current {
                    HuffmanNode::Branch(left, right) => {
                        if bit == 0 {
                            if i == 0 {
                                **left = HuffmanNode::Leaf(byte as u8);
                            } else if matches!(**left, HuffmanNode::Leaf(_)) {
                                // 已經有葉節點，需要擴展
                                let _leaf = std::mem::replace(
                                    left,
                                    Box::new(HuffmanNode::Branch(
                                        Box::new(HuffmanNode::Leaf(0)),
                                        Box::new(HuffmanNode::Leaf(0)),
                                    )),
                                );
                            }
                            current = left;
                        } else {
                            if i == 0 {
                                **right = HuffmanNode::Leaf(byte as u8);
                            } else if matches!(**right, HuffmanNode::Leaf(_)) {
                                // 已經有葉節點，需要擴展
                                let _leaf = std::mem::replace(
                                    right,
                                    Box::new(HuffmanNode::Branch(
                                        Box::new(HuffmanNode::Leaf(0)),
                                        Box::new(HuffmanNode::Leaf(0)),
                                    )),
                                );
                            }
                            current = right;
                        }
                    }
                    HuffmanNode::Leaf(_) => {
                        // 不應該發生，因為我們從分支開始
                        break;
                    }
                }
            }
        }

        root
    }

    /// 壓縮數據
    pub fn compress(&self, data: &[u8]) -> Vec<u8> {
        let mut writer = BitWriter::new();

        for &byte in data {
            let encoding = self.encodings[byte as usize];
            writer.write_bits(encoding.code, encoding.bit_length);
        }

        writer.finish()
    }

    /// 解壓縮數據
    pub fn decompress(
        &self,
        compressed: &[u8],
        expected_len: Option<usize>,
    ) -> Result<Vec<u8>, HuffmanError> {
        let mut reader = BitReader::new(compressed);
        let mut result = Vec::new();

        // 如果指定了預期長度，預分配空間
        if let Some(len) = expected_len {
            result.reserve(len);
        }

        while let Some(byte) = self.decode_byte(&mut reader) {
            result.push(byte);

            // 如果達到預期長度，停止解壓
            if let Some(len) = expected_len
                && result.len() >= len
            {
                break;
            }
        }

        Ok(result)
    }

    /// 解碼一個字節
    fn decode_byte(&self, reader: &mut BitReader) -> Option<u8> {
        let mut current = &self.decoding_tree;

        loop {
            match current {
                HuffmanNode::Leaf(byte) => {
                    return Some(*byte);
                }
                HuffmanNode::Branch(left, right) => {
                    let bit = reader.read_bit()?;
                    current = if bit == 0 { left } else { right };
                }
            }
        }
    }
}

/// 全域 Huffman 表實例
static HUFFMAN_INSTANCE: once_cell::sync::Lazy<HuffmanTable> =
    once_cell::sync::Lazy::new(HuffmanTable::new);

/// 壓縮數據（使用全域 Huffman 表）
pub fn compress(data: &[u8]) -> Vec<u8> {
    HUFFMAN_INSTANCE.compress(data)
}

/// 解壓縮數據（使用全域 Huffman 表）
pub fn decompress(compressed: &[u8], expected_len: Option<usize>) -> Result<Vec<u8>, HuffmanError> {
    HUFFMAN_INSTANCE.decompress(compressed, expected_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_basic_compression() {
        let data = b"Hello World!";
        let compressed = compress(data);
        let decompressed = decompress(&compressed, Some(data.len())).unwrap();

        assert_eq!(data, &decompressed[..]);
    }

    #[test]
    fn test_empty_data() {
        let data = b"";
        let compressed = compress(data);
        let decompressed = decompress(&compressed, Some(0)).unwrap();

        assert!(decompressed.is_empty());
    }

    #[test]
    fn test_repeated_data() {
        let data = b"AAAAAAA";
        let compressed = compress(data);
        let decompressed = decompress(&compressed, Some(data.len())).unwrap();

        assert_eq!(data, &decompressed[..]);
    }
}
