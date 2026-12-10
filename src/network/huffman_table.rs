//! UO Huffman 編碼表
//!
//! 從 ServUO 的 Compression.cs 提取：
//! https://github.com/ServUO/ServUO/blob/master/Server/Network/Compression.cs

/// Huffman 編碼表項目
#[derive(Debug, Clone, Copy)]
pub struct HuffmanEncoding {
    pub code: u32,      // 編碼值
    pub bit_length: u8, // 位元長度 (1-32)
}

/// UO 標準 Huffman 編碼表
///
/// 格式: (編碼值, 位元長度)
pub const HUFFMAN_TABLE: [HuffmanEncoding; 256] = [
    // 0x00-0x0F
    HuffmanEncoding {
        code: 0x000,
        bit_length: 2,
    }, // 0x00
    HuffmanEncoding {
        code: 0x01F,
        bit_length: 5,
    }, // 0x01
    HuffmanEncoding {
        code: 0x022,
        bit_length: 6,
    }, // 0x02
    HuffmanEncoding {
        code: 0x034,
        bit_length: 7,
    }, // 0x03
    HuffmanEncoding {
        code: 0x075,
        bit_length: 7,
    }, // 0x04
    HuffmanEncoding {
        code: 0x028,
        bit_length: 6,
    }, // 0x05
    HuffmanEncoding {
        code: 0x03B,
        bit_length: 6,
    }, // 0x06
    HuffmanEncoding {
        code: 0x032,
        bit_length: 7,
    }, // 0x07
    HuffmanEncoding {
        code: 0x0E0,
        bit_length: 8,
    }, // 0x08
    HuffmanEncoding {
        code: 0x062,
        bit_length: 8,
    }, // 0x09
    HuffmanEncoding {
        code: 0x056,
        bit_length: 7,
    }, // 0x0A
    HuffmanEncoding {
        code: 0x079,
        bit_length: 8,
    }, // 0x0B
    HuffmanEncoding {
        code: 0x19D,
        bit_length: 9,
    }, // 0x0C
    HuffmanEncoding {
        code: 0x097,
        bit_length: 8,
    }, // 0x0D
    HuffmanEncoding {
        code: 0x02A,
        bit_length: 6,
    }, // 0x0E
    HuffmanEncoding {
        code: 0x057,
        bit_length: 7,
    }, // 0x0F
    // 0x10-0x1F
    HuffmanEncoding {
        code: 0x071,
        bit_length: 8,
    }, // 0x10
    HuffmanEncoding {
        code: 0x05B,
        bit_length: 8,
    }, // 0x11
    HuffmanEncoding {
        code: 0x1CC,
        bit_length: 9,
    }, // 0x12
    HuffmanEncoding {
        code: 0x0A7,
        bit_length: 8,
    }, // 0x13
    HuffmanEncoding {
        code: 0x025,
        bit_length: 7,
    }, // 0x14
    HuffmanEncoding {
        code: 0x04F,
        bit_length: 7,
    }, // 0x15
    HuffmanEncoding {
        code: 0x066,
        bit_length: 8,
    }, // 0x16
    HuffmanEncoding {
        code: 0x07D,
        bit_length: 8,
    }, // 0x17
    HuffmanEncoding {
        code: 0x191,
        bit_length: 9,
    }, // 0x18
    HuffmanEncoding {
        code: 0x1CE,
        bit_length: 9,
    }, // 0x19
    HuffmanEncoding {
        code: 0x03F,
        bit_length: 7,
    }, // 0x1A
    HuffmanEncoding {
        code: 0x090,
        bit_length: 9,
    }, // 0x1B
    HuffmanEncoding {
        code: 0x059,
        bit_length: 8,
    }, // 0x1C
    HuffmanEncoding {
        code: 0x07B,
        bit_length: 8,
    }, // 0x1D
    HuffmanEncoding {
        code: 0x091,
        bit_length: 8,
    }, // 0x1E
    HuffmanEncoding {
        code: 0x0C6,
        bit_length: 8,
    }, // 0x1F
    // 0x20-0x2F
    HuffmanEncoding {
        code: 0x02D,
        bit_length: 6,
    }, // 0x20 (空格)
    HuffmanEncoding {
        code: 0x186,
        bit_length: 9,
    }, // 0x21
    HuffmanEncoding {
        code: 0x06F,
        bit_length: 8,
    }, // 0x22
    HuffmanEncoding {
        code: 0x093,
        bit_length: 9,
    }, // 0x23
    HuffmanEncoding {
        code: 0x1CC,
        bit_length: 10,
    }, // 0x24
    HuffmanEncoding {
        code: 0x05A,
        bit_length: 8,
    }, // 0x25
    HuffmanEncoding {
        code: 0x1AE,
        bit_length: 10,
    }, // 0x26
    HuffmanEncoding {
        code: 0x1C0,
        bit_length: 10,
    }, // 0x27
    HuffmanEncoding {
        code: 0x148,
        bit_length: 9,
    }, // 0x28
    HuffmanEncoding {
        code: 0x14A,
        bit_length: 9,
    }, // 0x29
    HuffmanEncoding {
        code: 0x082,
        bit_length: 9,
    }, // 0x2A
    HuffmanEncoding {
        code: 0x19F,
        bit_length: 10,
    }, // 0x2B
    HuffmanEncoding {
        code: 0x171,
        bit_length: 9,
    }, // 0x2C
    HuffmanEncoding {
        code: 0x120,
        bit_length: 9,
    }, // 0x2D
    HuffmanEncoding {
        code: 0x0E7,
        bit_length: 9,
    }, // 0x2E
    HuffmanEncoding {
        code: 0x1F3,
        bit_length: 10,
    }, // 0x2F
    // 0x30-0x3F
    HuffmanEncoding {
        code: 0x14B,
        bit_length: 9,
    }, // 0x30
    HuffmanEncoding {
        code: 0x100,
        bit_length: 9,
    }, // 0x31
    HuffmanEncoding {
        code: 0x190,
        bit_length: 9,
    }, // 0x32
    HuffmanEncoding {
        code: 0x013,
        bit_length: 6,
    }, // 0x33
    HuffmanEncoding {
        code: 0x161,
        bit_length: 9,
    }, // 0x34
    HuffmanEncoding {
        code: 0x125,
        bit_length: 9,
    }, // 0x35
    HuffmanEncoding {
        code: 0x133,
        bit_length: 9,
    }, // 0x36
    HuffmanEncoding {
        code: 0x195,
        bit_length: 9,
    }, // 0x37
    HuffmanEncoding {
        code: 0x173,
        bit_length: 9,
    }, // 0x38
    HuffmanEncoding {
        code: 0x1CA,
        bit_length: 9,
    }, // 0x39
    HuffmanEncoding {
        code: 0x086,
        bit_length: 9,
    }, // 0x3A
    HuffmanEncoding {
        code: 0x1E9,
        bit_length: 9,
    }, // 0x3B
    HuffmanEncoding {
        code: 0x0DB,
        bit_length: 9,
    }, // 0x3C
    HuffmanEncoding {
        code: 0x1EC,
        bit_length: 9,
    }, // 0x3D
    HuffmanEncoding {
        code: 0x08B,
        bit_length: 9,
    }, // 0x3E
    HuffmanEncoding {
        code: 0x085,
        bit_length: 9,
    }, // 0x3F
    // 0x40-0x4F
    HuffmanEncoding {
        code: 0x00A,
        bit_length: 5,
    }, // 0x40
    HuffmanEncoding {
        code: 0x096,
        bit_length: 8,
    }, // 0x41
    HuffmanEncoding {
        code: 0x09C,
        bit_length: 8,
    }, // 0x42
    HuffmanEncoding {
        code: 0x1C3,
        bit_length: 9,
    }, // 0x43
    HuffmanEncoding {
        code: 0x19C,
        bit_length: 9,
    }, // 0x44
    HuffmanEncoding {
        code: 0x08F,
        bit_length: 9,
    }, // 0x45
    HuffmanEncoding {
        code: 0x18F,
        bit_length: 9,
    }, // 0x46
    HuffmanEncoding {
        code: 0x091,
        bit_length: 9,
    }, // 0x47
    HuffmanEncoding {
        code: 0x087,
        bit_length: 9,
    }, // 0x48
    HuffmanEncoding {
        code: 0x0C6,
        bit_length: 9,
    }, // 0x49
    HuffmanEncoding {
        code: 0x177,
        bit_length: 9,
    }, // 0x4A
    HuffmanEncoding {
        code: 0x089,
        bit_length: 9,
    }, // 0x4B
    HuffmanEncoding {
        code: 0x0D6,
        bit_length: 9,
    }, // 0x4C
    HuffmanEncoding {
        code: 0x08C,
        bit_length: 9,
    }, // 0x4D
    HuffmanEncoding {
        code: 0x1EE,
        bit_length: 9,
    }, // 0x4E
    HuffmanEncoding {
        code: 0x1EB,
        bit_length: 9,
    }, // 0x4F
    // 0x50-0x5F
    HuffmanEncoding {
        code: 0x084,
        bit_length: 9,
    }, // 0x50
    HuffmanEncoding {
        code: 0x164,
        bit_length: 9,
    }, // 0x51
    HuffmanEncoding {
        code: 0x175,
        bit_length: 9,
    }, // 0x52
    HuffmanEncoding {
        code: 0x1CD,
        bit_length: 9,
    }, // 0x53
    HuffmanEncoding {
        code: 0x05E,
        bit_length: 8,
    }, // 0x54
    HuffmanEncoding {
        code: 0x088,
        bit_length: 9,
    }, // 0x55
    HuffmanEncoding {
        code: 0x12B,
        bit_length: 9,
    }, // 0x56
    HuffmanEncoding {
        code: 0x172,
        bit_length: 9,
    }, // 0x57
    HuffmanEncoding {
        code: 0x10A,
        bit_length: 9,
    }, // 0x58
    HuffmanEncoding {
        code: 0x08D,
        bit_length: 9,
    }, // 0x59
    HuffmanEncoding {
        code: 0x13A,
        bit_length: 9,
    }, // 0x5A
    HuffmanEncoding {
        code: 0x11C,
        bit_length: 9,
    }, // 0x5B
    HuffmanEncoding {
        code: 0x1E1,
        bit_length: 10,
    }, // 0x5C
    HuffmanEncoding {
        code: 0x1E0,
        bit_length: 10,
    }, // 0x5D
    HuffmanEncoding {
        code: 0x187,
        bit_length: 9,
    }, // 0x5E
    HuffmanEncoding {
        code: 0x1DC,
        bit_length: 10,
    }, // 0x5F
    // 0x60-0x6F
    HuffmanEncoding {
        code: 0x1DF,
        bit_length: 10,
    }, // 0x60
    HuffmanEncoding {
        code: 0x074,
        bit_length: 7,
    }, // 0x61 ('a')
    HuffmanEncoding {
        code: 0x19F,
        bit_length: 9,
    }, // 0x62
    HuffmanEncoding {
        code: 0x08D,
        bit_length: 8,
    }, // 0x63
    HuffmanEncoding {
        code: 0x0E4,
        bit_length: 8,
    }, // 0x64
    HuffmanEncoding {
        code: 0x079,
        bit_length: 7,
    }, // 0x65 ('e')
    HuffmanEncoding {
        code: 0x0EA,
        bit_length: 9,
    }, // 0x66
    HuffmanEncoding {
        code: 0x0E1,
        bit_length: 9,
    }, // 0x67
    HuffmanEncoding {
        code: 0x040,
        bit_length: 8,
    }, // 0x68
    HuffmanEncoding {
        code: 0x041,
        bit_length: 7,
    }, // 0x69 ('i')
    HuffmanEncoding {
        code: 0x10B,
        bit_length: 9,
    }, // 0x6A
    HuffmanEncoding {
        code: 0x0B0,
        bit_length: 9,
    }, // 0x6B
    HuffmanEncoding {
        code: 0x06A,
        bit_length: 8,
    }, // 0x6C
    HuffmanEncoding {
        code: 0x0C1,
        bit_length: 8,
    }, // 0x6D
    HuffmanEncoding {
        code: 0x071,
        bit_length: 7,
    }, // 0x6E ('n')
    HuffmanEncoding {
        code: 0x078,
        bit_length: 7,
    }, // 0x6F ('o')
    // 0x70-0x7F
    HuffmanEncoding {
        code: 0x0B1,
        bit_length: 8,
    }, // 0x70
    HuffmanEncoding {
        code: 0x14C,
        bit_length: 9,
    }, // 0x71
    HuffmanEncoding {
        code: 0x043,
        bit_length: 7,
    }, // 0x72 ('r')
    HuffmanEncoding {
        code: 0x076,
        bit_length: 8,
    }, // 0x73 ('s')
    HuffmanEncoding {
        code: 0x066,
        bit_length: 7,
    }, // 0x74 ('t')
    HuffmanEncoding {
        code: 0x04D,
        bit_length: 7,
    }, // 0x75 ('u')
    HuffmanEncoding {
        code: 0x08A,
        bit_length: 9,
    }, // 0x76
    HuffmanEncoding {
        code: 0x02F,
        bit_length: 6,
    }, // 0x77
    HuffmanEncoding {
        code: 0x0C9,
        bit_length: 8,
    }, // 0x78
    HuffmanEncoding {
        code: 0x0CE,
        bit_length: 9,
    }, // 0x79
    HuffmanEncoding {
        code: 0x149,
        bit_length: 9,
    }, // 0x7A
    HuffmanEncoding {
        code: 0x160,
        bit_length: 9,
    }, // 0x7B
    HuffmanEncoding {
        code: 0x1BA,
        bit_length: 10,
    }, // 0x7C
    HuffmanEncoding {
        code: 0x19E,
        bit_length: 10,
    }, // 0x7D
    HuffmanEncoding {
        code: 0x39F,
        bit_length: 10,
    }, // 0x7E
    HuffmanEncoding {
        code: 0x0E5,
        bit_length: 9,
    }, // 0x7F
    // 0x80-0x8F
    HuffmanEncoding {
        code: 0x194,
        bit_length: 9,
    }, // 0x80
    HuffmanEncoding {
        code: 0x184,
        bit_length: 9,
    }, // 0x81
    HuffmanEncoding {
        code: 0x126,
        bit_length: 9,
    }, // 0x82
    HuffmanEncoding {
        code: 0x030,
        bit_length: 7,
    }, // 0x83
    HuffmanEncoding {
        code: 0x06C,
        bit_length: 8,
    }, // 0x84
    HuffmanEncoding {
        code: 0x121,
        bit_length: 9,
    }, // 0x85
    HuffmanEncoding {
        code: 0x1E8,
        bit_length: 9,
    }, // 0x86
    HuffmanEncoding {
        code: 0x1C1,
        bit_length: 10,
    }, // 0x87
    HuffmanEncoding {
        code: 0x11D,
        bit_length: 10,
    }, // 0x88
    HuffmanEncoding {
        code: 0x163,
        bit_length: 10,
    }, // 0x89
    HuffmanEncoding {
        code: 0x385,
        bit_length: 10,
    }, // 0x8A
    HuffmanEncoding {
        code: 0x3DB,
        bit_length: 10,
    }, // 0x8B
    HuffmanEncoding {
        code: 0x17D,
        bit_length: 10,
    }, // 0x8C
    HuffmanEncoding {
        code: 0x106,
        bit_length: 10,
    }, // 0x8D
    HuffmanEncoding {
        code: 0x397,
        bit_length: 10,
    }, // 0x8E
    HuffmanEncoding {
        code: 0x24E,
        bit_length: 10,
    }, // 0x8F
    // 0x90-0x9F
    HuffmanEncoding {
        code: 0x02E,
        bit_length: 7,
    }, // 0x90
    HuffmanEncoding {
        code: 0x098,
        bit_length: 8,
    }, // 0x91
    HuffmanEncoding {
        code: 0x33C,
        bit_length: 10,
    }, // 0x92
    HuffmanEncoding {
        code: 0x32E,
        bit_length: 10,
    }, // 0x93
    HuffmanEncoding {
        code: 0x1E9,
        bit_length: 10,
    }, // 0x94
    HuffmanEncoding {
        code: 0x0BF,
        bit_length: 9,
    }, // 0x95
    HuffmanEncoding {
        code: 0x3DF,
        bit_length: 10,
    }, // 0x96
    HuffmanEncoding {
        code: 0x1DD,
        bit_length: 10,
    }, // 0x97
    HuffmanEncoding {
        code: 0x32D,
        bit_length: 10,
    }, // 0x98
    HuffmanEncoding {
        code: 0x2ED,
        bit_length: 10,
    }, // 0x99
    HuffmanEncoding {
        code: 0x30B,
        bit_length: 10,
    }, // 0x9A
    HuffmanEncoding {
        code: 0x107,
        bit_length: 10,
    }, // 0x9B
    HuffmanEncoding {
        code: 0x2E8,
        bit_length: 10,
    }, // 0x9C
    HuffmanEncoding {
        code: 0x3DE,
        bit_length: 10,
    }, // 0x9D
    HuffmanEncoding {
        code: 0x125,
        bit_length: 10,
    }, // 0x9E
    HuffmanEncoding {
        code: 0x1E8,
        bit_length: 10,
    }, // 0x9F
    // 0xA0-0xAF
    HuffmanEncoding {
        code: 0x0E9,
        bit_length: 9,
    }, // 0xA0
    HuffmanEncoding {
        code: 0x1CD,
        bit_length: 10,
    }, // 0xA1
    HuffmanEncoding {
        code: 0x1B5,
        bit_length: 10,
    }, // 0xA2
    HuffmanEncoding {
        code: 0x165,
        bit_length: 9,
    }, // 0xA3
    HuffmanEncoding {
        code: 0x232,
        bit_length: 10,
    }, // 0xA4
    HuffmanEncoding {
        code: 0x2E1,
        bit_length: 10,
    }, // 0xA5
    HuffmanEncoding {
        code: 0x3AE,
        bit_length: 11,
    }, // 0xA6
    HuffmanEncoding {
        code: 0x3C6,
        bit_length: 11,
    }, // 0xA7
    HuffmanEncoding {
        code: 0x3E2,
        bit_length: 11,
    }, // 0xA8
    HuffmanEncoding {
        code: 0x205,
        bit_length: 10,
    }, // 0xA9
    HuffmanEncoding {
        code: 0x29A,
        bit_length: 10,
    }, // 0xAA
    HuffmanEncoding {
        code: 0x248,
        bit_length: 10,
    }, // 0xAB
    HuffmanEncoding {
        code: 0x2CD,
        bit_length: 10,
    }, // 0xAC
    HuffmanEncoding {
        code: 0x23B,
        bit_length: 10,
    }, // 0xAD
    HuffmanEncoding {
        code: 0x3C5,
        bit_length: 11,
    }, // 0xAE
    HuffmanEncoding {
        code: 0x251,
        bit_length: 10,
    }, // 0xAF
    // 0xB0-0xBF
    HuffmanEncoding {
        code: 0x2E9,
        bit_length: 10,
    }, // 0xB0
    HuffmanEncoding {
        code: 0x252,
        bit_length: 10,
    }, // 0xB1
    HuffmanEncoding {
        code: 0x1EA,
        bit_length: 9,
    }, // 0xB2
    HuffmanEncoding {
        code: 0x3A0,
        bit_length: 11,
    }, // 0xB3
    HuffmanEncoding {
        code: 0x391,
        bit_length: 11,
    }, // 0xB4
    HuffmanEncoding {
        code: 0x23C,
        bit_length: 10,
    }, // 0xB5
    HuffmanEncoding {
        code: 0x392,
        bit_length: 11,
    }, // 0xB6
    HuffmanEncoding {
        code: 0x3D5,
        bit_length: 11,
    }, // 0xB7
    HuffmanEncoding {
        code: 0x233,
        bit_length: 10,
    }, // 0xB8
    HuffmanEncoding {
        code: 0x2CC,
        bit_length: 10,
    }, // 0xB9
    HuffmanEncoding {
        code: 0x390,
        bit_length: 11,
    }, // 0xBA
    HuffmanEncoding {
        code: 0x1BB,
        bit_length: 10,
    }, // 0xBB
    HuffmanEncoding {
        code: 0x3A1,
        bit_length: 11,
    }, // 0xBC
    HuffmanEncoding {
        code: 0x3C4,
        bit_length: 11,
    }, // 0xBD
    HuffmanEncoding {
        code: 0x211,
        bit_length: 10,
    }, // 0xBE
    HuffmanEncoding {
        code: 0x203,
        bit_length: 10,
    }, // 0xBF
    // 0xC0-0xCF
    HuffmanEncoding {
        code: 0x12A,
        bit_length: 9,
    }, // 0xC0
    HuffmanEncoding {
        code: 0x231,
        bit_length: 10,
    }, // 0xC1
    HuffmanEncoding {
        code: 0x3E0,
        bit_length: 11,
    }, // 0xC2
    HuffmanEncoding {
        code: 0x29B,
        bit_length: 10,
    }, // 0xC3
    HuffmanEncoding {
        code: 0x3D7,
        bit_length: 11,
    }, // 0xC4
    HuffmanEncoding {
        code: 0x202,
        bit_length: 10,
    }, // 0xC5
    HuffmanEncoding {
        code: 0x3AD,
        bit_length: 11,
    }, // 0xC6
    HuffmanEncoding {
        code: 0x213,
        bit_length: 10,
    }, // 0xC7
    HuffmanEncoding {
        code: 0x253,
        bit_length: 10,
    }, // 0xC8
    HuffmanEncoding {
        code: 0x32C,
        bit_length: 10,
    }, // 0xC9
    HuffmanEncoding {
        code: 0x23D,
        bit_length: 10,
    }, // 0xCA
    HuffmanEncoding {
        code: 0x23F,
        bit_length: 10,
    }, // 0xCB
    HuffmanEncoding {
        code: 0x32F,
        bit_length: 10,
    }, // 0xCC
    HuffmanEncoding {
        code: 0x11C,
        bit_length: 10,
    }, // 0xCD
    HuffmanEncoding {
        code: 0x384,
        bit_length: 10,
    }, // 0xCE
    HuffmanEncoding {
        code: 0x31C,
        bit_length: 10,
    }, // 0xCF
    // 0xD0-0xDF
    HuffmanEncoding {
        code: 0x17C,
        bit_length: 10,
    }, // 0xD0
    HuffmanEncoding {
        code: 0x30A,
        bit_length: 10,
    }, // 0xD1
    HuffmanEncoding {
        code: 0x2E0,
        bit_length: 10,
    }, // 0xD2
    HuffmanEncoding {
        code: 0x276,
        bit_length: 10,
    }, // 0xD3
    HuffmanEncoding {
        code: 0x250,
        bit_length: 10,
    }, // 0xD4
    HuffmanEncoding {
        code: 0x3E3,
        bit_length: 11,
    }, // 0xD5
    HuffmanEncoding {
        code: 0x396,
        bit_length: 10,
    }, // 0xD6
    HuffmanEncoding {
        code: 0x18F,
        bit_length: 10,
    }, // 0xD7
    HuffmanEncoding {
        code: 0x204,
        bit_length: 10,
    }, // 0xD8
    HuffmanEncoding {
        code: 0x206,
        bit_length: 10,
    }, // 0xD9
    HuffmanEncoding {
        code: 0x230,
        bit_length: 10,
    }, // 0xDA
    HuffmanEncoding {
        code: 0x265,
        bit_length: 10,
    }, // 0xDB
    HuffmanEncoding {
        code: 0x212,
        bit_length: 10,
    }, // 0xDC
    HuffmanEncoding {
        code: 0x23E,
        bit_length: 10,
    }, // 0xDD
    HuffmanEncoding {
        code: 0x3AC,
        bit_length: 11,
    }, // 0xDE
    HuffmanEncoding {
        code: 0x393,
        bit_length: 11,
    }, // 0xDF
    // 0xE0-0xEF
    HuffmanEncoding {
        code: 0x3E1,
        bit_length: 11,
    }, // 0xE0
    HuffmanEncoding {
        code: 0x1DE,
        bit_length: 10,
    }, // 0xE1
    HuffmanEncoding {
        code: 0x3D6,
        bit_length: 11,
    }, // 0xE2
    HuffmanEncoding {
        code: 0x31D,
        bit_length: 10,
    }, // 0xE3
    HuffmanEncoding {
        code: 0x3E5,
        bit_length: 11,
    }, // 0xE4
    HuffmanEncoding {
        code: 0x3E4,
        bit_length: 11,
    }, // 0xE5
    HuffmanEncoding {
        code: 0x207,
        bit_length: 10,
    }, // 0xE6
    HuffmanEncoding {
        code: 0x3C7,
        bit_length: 11,
    }, // 0xE7
    HuffmanEncoding {
        code: 0x277,
        bit_length: 10,
    }, // 0xE8
    HuffmanEncoding {
        code: 0x3D4,
        bit_length: 11,
    }, // 0xE9
    HuffmanEncoding {
        code: 0x0C0,
        bit_length: 8,
    }, // 0xEA
    HuffmanEncoding {
        code: 0x162,
        bit_length: 10,
    }, // 0xEB
    HuffmanEncoding {
        code: 0x3DA,
        bit_length: 10,
    }, // 0xEC
    HuffmanEncoding {
        code: 0x124,
        bit_length: 10,
    }, // 0xED
    HuffmanEncoding {
        code: 0x1B4,
        bit_length: 10,
    }, // 0xEE
    HuffmanEncoding {
        code: 0x264,
        bit_length: 10,
    }, // 0xEF
    // 0xF0-0xFF
    HuffmanEncoding {
        code: 0x33D,
        bit_length: 10,
    }, // 0xF0
    HuffmanEncoding {
        code: 0x1D1,
        bit_length: 10,
    }, // 0xF1
    HuffmanEncoding {
        code: 0x1AF,
        bit_length: 10,
    }, // 0xF2
    HuffmanEncoding {
        code: 0x39E,
        bit_length: 10,
    }, // 0xF3
    HuffmanEncoding {
        code: 0x24F,
        bit_length: 10,
    }, // 0xF4
    HuffmanEncoding {
        code: 0x373,
        bit_length: 11,
    }, // 0xF5
    HuffmanEncoding {
        code: 0x249,
        bit_length: 10,
    }, // 0xF6
    HuffmanEncoding {
        code: 0x372,
        bit_length: 11,
    }, // 0xF7
    HuffmanEncoding {
        code: 0x167,
        bit_length: 9,
    }, // 0xF8
    HuffmanEncoding {
        code: 0x210,
        bit_length: 10,
    }, // 0xF9
    HuffmanEncoding {
        code: 0x23A,
        bit_length: 10,
    }, // 0xFA
    HuffmanEncoding {
        code: 0x1B8,
        bit_length: 10,
    }, // 0xFB
    HuffmanEncoding {
        code: 0x3AF,
        bit_length: 11,
    }, // 0xFC
    HuffmanEncoding {
        code: 0x18E,
        bit_length: 10,
    }, // 0xFD
    HuffmanEncoding {
        code: 0x2EC,
        bit_length: 10,
    }, // 0xFE
    HuffmanEncoding {
        code: 0x062,
        bit_length: 7,
    }, // 0xFF
];
