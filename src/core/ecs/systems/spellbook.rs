//! 統一法術書元件與位元遮罩編碼（[W-12]）
//! 支援 Magery / Necromancy / Chivalry / Bushido / Ninjitsu / Spellweaving / Mysticism
//! 七大職業法書，共用伺服器→客戶端 `0xBF` 子命令 `0x001B` 法術書內容封包。

use bevy_ecs::prelude::Component;
use serde::{Deserialize, Serialize};
use tracing::warn;

/// 七大職業法書類型，對應 `0xBF 0x1B` 封包的 `item_id` 與法術偏移基底。
///
/// `item_id` 對齊 ServUO 各法書類別（`Spellbook`/`NecromancerSpellbook`/...）
/// 與 ClassicUO `SpellbookGump.AssignGraphic` 的圖形判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpellbookType {
    /// Magery（魔法）：item_id `0x0EFA`，法術 ID 從 `1` 開始
    Magery,
    /// Necromancy（死靈法術）：item_id `0x2253`，法術 ID 從 `101` 開始
    Necromancy,
    /// Chivalry（聖騎士祈禱）：item_id `0x2252`，法術 ID 從 `201` 開始
    Chivalry,
    /// Bushido（武士道）：item_id `0x238C`，法術 ID 從 `401` 開始
    Bushido,
    /// Ninjitsu（忍術）：item_id `0x23A0`，法術 ID 從 `501` 開始
    Ninjitsu,
    /// Spellweaving（織法術）：item_id `0x2D50`，法術 ID 從 `601` 開始
    Spellweaving,
    /// Mysticism（秘術）：item_id `0x2D9D`，法術 ID 從 `678` 開始
    Mysticism,
}

impl SpellbookType {
    /// 法書圖形 ID（`item_id`），與 `0xBF 0x1B` 封包欄位一致。
    ///
    /// 對齊 ServUO `Spellbook(0xEFA)`／`SpellweavingBook(0x2D50)`／`MysticBook(0x2D9D)`
    /// 與 ClassicUO `AssignGraphic`：`0x0F61` 為闊劍（Broadsword）圖形，不得視為法書。
    pub const fn item_id(self) -> u16 {
        match self {
            SpellbookType::Magery => 0x0EFA,
            SpellbookType::Necromancy => 0x2253,
            SpellbookType::Chivalry => 0x2252,
            SpellbookType::Bushido => 0x238C,
            SpellbookType::Ninjitsu => 0x23A0,
            SpellbookType::Spellweaving => 0x2D50,
            SpellbookType::Mysticism => 0x2D9D,
        }
    }

    /// 由物品圖形 ID 反推法書類型；非法書圖形則回傳 `None`。
    pub const fn from_item_id(item_id: u16) -> Option<SpellbookType> {
        match item_id {
            0x0EFA => Some(SpellbookType::Magery),
            0x2253 => Some(SpellbookType::Necromancy),
            0x2252 => Some(SpellbookType::Chivalry),
            0x238C => Some(SpellbookType::Bushido),
            0x23A0 => Some(SpellbookType::Ninjitsu),
            0x2D50 => Some(SpellbookType::Spellweaving),
            0x2D9D => Some(SpellbookType::Mysticism),
            _ => None,
        }
    }

    /// 該法書對應法術 ID 的偏移基底：bit `n` 代表法術 `scroll_offset + n`。
    pub const fn scroll_offset(self) -> u16 {
        match self {
            SpellbookType::Magery => 1,
            SpellbookType::Necromancy => 101,
            SpellbookType::Chivalry => 201,
            SpellbookType::Bushido => 401,
            SpellbookType::Ninjitsu => 501,
            SpellbookType::Spellweaving => 601,
            SpellbookType::Mysticism => 678,
        }
    }
}

/// 法術書元件：隨物件掛載，記錄該法書已解鎖的 64-bit 法術位元遮罩。
#[derive(Component, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpellbookComponent {
    /// 法書類型，決定 `item_id` 與 `scroll_offset`。
    pub book_type: SpellbookType,
    /// 法術 ID 偏移基底（冗餘快取，與 `book_type` 保持一致）。
    pub scroll_offset: u16,
    /// 64-bit 法術位元遮罩：bit `n` 為 1 代表 `scroll_offset + n` 已解鎖。
    pub bitmask: u64,
}

impl SpellbookComponent {
    /// 建立新法術書元件，所有法術皆為未解鎖。
    pub fn new(book_type: SpellbookType) -> Self {
        Self {
            scroll_offset: book_type.scroll_offset(),
            book_type,
            bitmask: 0,
        }
    }

    /// 該法書類型的完整法術數量（ServUO 滿本遮罩）。
    pub const fn full_spell_count(book_type: SpellbookType) -> u32 {
        match book_type {
            SpellbookType::Magery => 64,
            SpellbookType::Necromancy => 17,
            SpellbookType::Chivalry => 10,
            SpellbookType::Bushido => 6,
            SpellbookType::Ninjitsu => 8,
            SpellbookType::Spellweaving => 16,
            SpellbookType::Mysticism => 16,
        }
    }

    /// 若遮罩為 0（舊存檔／缺元件補建），補成滿本，避免 ClassicUO 認定總頁數為 1 而無法翻頁。
    /// 回傳是否有修補。
    pub fn backfill_if_empty(&mut self) -> bool {
        if self.bitmask != 0 {
            return false;
        }
        let n = Self::full_spell_count(self.book_type);
        self.bitmask = if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
        true
    }

    /// 檢查指定法術 ID 是否已解鎖。超出本法書 64-bit 範圍者視為未解鎖。
    pub fn has_spell(&self, spell_id: u16) -> bool {
        let offset = self.scroll_offset;
        if spell_id < offset || spell_id - offset >= 64 {
            return false;
        }
        (self.bitmask >> (spell_id - offset)) & 1 == 1
    }

    /// 解鎖指定法術 ID。超出 64-bit 範圍者安全忽略。
    pub fn unlock_spell(&mut self, spell_id: u16) {
        let offset = self.scroll_offset;
        if spell_id < offset || spell_id - offset >= 64 {
            warn!(
                "⚠️ 法術 ID {} 超出法書 {:?} 64-bit 範圍（offset={}），略過",
                spell_id, self.book_type, offset
            );
            return;
        }
        self.bitmask |= 1u64 << (spell_id - offset);
    }

    /// 將位元遮罩編碼為 8 位元組 wire 格式，供 `0xBF 0x1B` 封包 `content` 欄位使用。
    ///
    /// 對齊 ServUO `NewSpellbookContent`：逐位元組寫入 `(content >> (i * 8))`
    /// （即 little-endian）；ClassicUO 亦以兩組 4-byte little-endian 讀回。
    pub fn encode_mask(&self) -> [u8; 8] {
        self.bitmask.to_le_bytes()
    }

    /// 列出此法術書目前已收錄的所有法術 ID（依位元索引升冪排列）。
    pub fn unlocked_spells(&self) -> Vec<u16> {
        let mut spells = Vec::new();
        for bit in 0..64u16 {
            if (self.bitmask >> bit) & 1 == 1 {
                spells.push(self.scroll_offset + bit);
            }
        }
        spells
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellbook_item_id_and_offset_match_servuo() {
        let cases = [
            (SpellbookType::Magery, 0x0EFA, 1),
            (SpellbookType::Necromancy, 0x2253, 101),
            (SpellbookType::Chivalry, 0x2252, 201),
            (SpellbookType::Bushido, 0x238C, 401),
            (SpellbookType::Ninjitsu, 0x23A0, 501),
            (SpellbookType::Spellweaving, 0x2D50, 601),
            (SpellbookType::Mysticism, 0x2D9D, 678),
        ];
        for (ty, item_id, offset) in cases {
            assert_eq!(ty.item_id(), item_id, "{:?} item_id 不符", ty);
            assert_eq!(ty.scroll_offset(), offset, "{:?} scroll_offset 不符", ty);
            assert_eq!(
                SpellbookType::from_item_id(item_id),
                Some(ty),
                "{:?} from_item_id 不符",
                ty
            );
        }
        // 0x0F61 為闊劍（Broadsword）圖形，不得誤判為法書（否則雙擊武器會開啟法書）。
        assert_eq!(SpellbookType::from_item_id(0x0F61), None);
    }

    #[test]
    fn encode_mask_is_little_endian_wire_order() {
        let mut comp = SpellbookComponent::new(SpellbookType::Magery);
        comp.unlock_spell(1); // bit 0
        comp.unlock_spell(64); // bit 63
        let bytes = comp.encode_mask();
        // ServUO NewSpellbookContent 以 (content >> (i*8)) 逐位元組寫入 → little-endian。
        assert_eq!(bytes[0], 0x01);
        assert_eq!(bytes[7], 0x80);
        assert_eq!(bytes[1..6], [0u8; 5]);
    }

    #[test]
    fn backfill_empty_mask_gives_nonzero_wire_bytes() {
        let mut comp = SpellbookComponent::new(SpellbookType::Magery);
        assert_eq!(comp.encode_mask(), [0u8; 8]);
        assert!(comp.backfill_if_empty());
        assert_eq!(comp.encode_mask(), [0xFF; 8]);
        assert!(!comp.backfill_if_empty());
        let mut necro = SpellbookComponent::new(SpellbookType::Necromancy);
        necro.backfill_if_empty();
        assert_eq!(necro.bitmask, 0x1FFFF);
    }

    #[test]
    fn has_spell_and_unlock_range() {
        let mut comp = SpellbookComponent::new(SpellbookType::Necromancy);
        assert!(!comp.has_spell(101));
        comp.unlock_spell(101);
        assert!(comp.has_spell(101));
        assert!(!comp.has_spell(164)); // bit 63 = 101+63
        comp.unlock_spell(164);
        assert!(comp.has_spell(164));
        // 超出範圍安全忽略
        comp.unlock_spell(165);
        assert!(!comp.has_spell(165));
        assert_eq!(comp.bitmask, 0x8000_0000_0000_0001);
    }

    #[test]
    fn out_of_range_has_spell_is_false() {
        let comp = SpellbookComponent::new(SpellbookType::Magery);
        assert!(!comp.has_spell(0));
        assert!(!comp.has_spell(65));
    }

    #[test]
    fn unlocked_spells_lists_only_unlocked_ids_in_order() {
        let mut chiv = SpellbookComponent::new(SpellbookType::Chivalry);
        chiv.unlock_spell(205);
        chiv.unlock_spell(201);
        chiv.unlock_spell(210);
        assert_eq!(chiv.unlocked_spells(), vec![201, 205, 210]);
    }
}
