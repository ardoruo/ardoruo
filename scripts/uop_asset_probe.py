#!/usr/bin/env python3
"""Read-only probe for Ultima Online UOP art/gump assets and tiledata.mul."""

import argparse
import os
import pathlib
import struct
import sys
import zlib

DEFAULT_UO_DIR = pathlib.Path(os.environ["UO_DIR"]) if os.environ.get("UO_DIR") else None
UOP_MAGIC = 0x50594D
LAND_GROUPS = 512
LAND_GROUP_ENTRIES = 32
STATIC_OFFSET = 0x4000
MALE_GUMP_BASE = 50000
FEMALE_GUMP_BASE = 60000


def create_hash(s: str) -> int:
    """Port of ClassicUO UOFileUop.CreateHash (32-bit wrapped arithmetic)."""
    b = s.encode("ascii")
    length = len(b)
    eax = ecx = edx = 0
    ebx = edi = esi = (length + 0xDEADBEEF) & 0xFFFFFFFF

    i = 0
    while i + 12 < length:
        edi = (
            ((b[i + 7] << 24) | (b[i + 6] << 16) | (b[i + 5] << 8) | b[i + 4]) + edi
        ) & 0xFFFFFFFF
        esi = (
            ((b[i + 11] << 24) | (b[i + 10] << 16) | (b[i + 9] << 8) | b[i + 8]) + esi
        ) & 0xFFFFFFFF
        edx = (
            ((b[i + 3] << 24) | (b[i + 2] << 16) | (b[i + 1] << 8) | b[i]) - esi
        ) & 0xFFFFFFFF

        edx = ((edx + ebx) ^ (esi >> 28) ^ ((esi << 4) & 0xFFFFFFFF)) & 0xFFFFFFFF
        esi = (esi + edi) & 0xFFFFFFFF
        edi = ((edi - edx) ^ (edx >> 26) ^ ((edx << 6) & 0xFFFFFFFF)) & 0xFFFFFFFF
        edx = (edx + esi) & 0xFFFFFFFF
        esi = ((esi - edi) ^ (edi >> 24) ^ ((edi << 8) & 0xFFFFFFFF)) & 0xFFFFFFFF
        edi = (edi + edx) & 0xFFFFFFFF
        ebx = ((edx - esi) ^ (esi >> 16) ^ ((esi << 16) & 0xFFFFFFFF)) & 0xFFFFFFFF
        esi = (esi + edi) & 0xFFFFFFFF
        edi = ((edi - ebx) ^ (ebx >> 13) ^ ((ebx << 19) & 0xFFFFFFFF)) & 0xFFFFFFFF
        ebx = (ebx + esi) & 0xFFFFFFFF
        esi = ((esi - edi) ^ (edi >> 28) ^ ((edi << 4) & 0xFFFFFFFF)) & 0xFFFFFFFF
        edi = (edi + ebx) & 0xFFFFFFFF
        i += 12

    rem = length - i
    if rem > 0:
        if rem >= 12:
            esi = (esi + ((b[i + 11] << 24) & 0xFFFFFFFF)) & 0xFFFFFFFF
        if rem >= 11:
            esi = (esi + (b[i + 10] << 16)) & 0xFFFFFFFF
        if rem >= 10:
            esi = (esi + (b[i + 9] << 8)) & 0xFFFFFFFF
        if rem >= 9:
            esi = (esi + b[i + 8]) & 0xFFFFFFFF
        if rem >= 8:
            edi = (edi + ((b[i + 7] << 24) & 0xFFFFFFFF)) & 0xFFFFFFFF
        if rem >= 7:
            edi = (edi + (b[i + 6] << 16)) & 0xFFFFFFFF
        if rem >= 6:
            edi = (edi + (b[i + 5] << 8)) & 0xFFFFFFFF
        if rem >= 5:
            edi = (edi + b[i + 4]) & 0xFFFFFFFF
        if rem >= 4:
            ebx = (ebx + ((b[i + 3] << 24) & 0xFFFFFFFF)) & 0xFFFFFFFF
        if rem >= 3:
            ebx = (ebx + (b[i + 2] << 16)) & 0xFFFFFFFF
        if rem >= 2:
            ebx = (ebx + (b[i + 1] << 8)) & 0xFFFFFFFF
        if rem >= 1:
            ebx = (ebx + b[i]) & 0xFFFFFFFF

        esi = ((esi ^ edi) - ((edi >> 18) ^ ((edi << 14) & 0xFFFFFFFF))) & 0xFFFFFFFF
        ecx = ((esi ^ ebx) - ((esi >> 21) ^ ((esi << 11) & 0xFFFFFFFF))) & 0xFFFFFFFF
        edi = ((edi ^ ecx) - ((ecx >> 7) ^ ((ecx << 25) & 0xFFFFFFFF))) & 0xFFFFFFFF
        esi = ((esi ^ edi) - ((edi >> 16) ^ ((edi << 16) & 0xFFFFFFFF))) & 0xFFFFFFFF
        edx = ((esi ^ ecx) - ((esi >> 28) ^ ((esi << 4) & 0xFFFFFFFF))) & 0xFFFFFFFF
        edi = ((edi ^ edx) - ((edx >> 18) ^ ((edx << 14) & 0xFFFFFFFF))) & 0xFFFFFFFF
        eax = ((esi ^ edi) - ((edi >> 8) ^ ((edi << 24) & 0xFFFFFFFF))) & 0xFFFFFFFF
        return (edi << 32) | eax

    return (esi << 32) | eax


class UopIndex:
    """Read-only UOP hash index mirroring ClassicUO UOFileUop."""

    HEADER_FMT = "<IIIqIi"
    BLOCK_HEADER_FMT = "<iq"
    ENTRY_FMT = "<qiiiQIh"

    def __init__(self, path: pathlib.Path) -> None:
        self.path = path
        self.entries = {}
        self._load()

    def _load(self) -> None:
        with self.path.open("rb") as f:
            header_data = f.read(struct.calcsize(self.HEADER_FMT))
            magic, _version, _timestamp, next_block, _block_size, _count = (
                struct.unpack(self.HEADER_FMT, header_data)
            )
            if magic != UOP_MAGIC:
                raise ValueError(
                    f"Invalid UOP magic 0x{magic:X} in {self.path} (expected 0x{UOP_MAGIC:X})"
                )

            block_hdr_size = struct.calcsize(self.BLOCK_HEADER_FMT)
            entry_size = struct.calcsize(self.ENTRY_FMT)

            while next_block > 0:
                f.seek(next_block)
                files_count, next_block = struct.unpack(
                    self.BLOCK_HEADER_FMT, f.read(block_hdr_size)
                )
                raw_entries = f.read(files_count * entry_size)
                for (
                    offset,
                    header_len,
                    comp_len,
                    decomp_len,
                    entry_hash,
                    _data_hash,
                    flag,
                ) in struct.iter_unpack(self.ENTRY_FMT, raw_entries):
                    if offset == 0 or decomp_len == 0:
                        continue
                    self.entries[entry_hash] = (
                        offset + header_len,
                        comp_len,
                        decomp_len,
                        flag,
                    )

    def has_pattern(self, pattern: str) -> bool:
        return create_hash(pattern) in self.entries

    def read_pattern(self, pattern: str):
        info = self.entries.get(create_hash(pattern))
        if info is None:
            return None
        payload_offset, comp_len, decomp_len, flag = info
        with self.path.open("rb") as f:
            f.seek(payload_offset)
            data = f.read(comp_len if flag == 1 else decomp_len)
        if flag == 1:
            return zlib.decompress(data)
        return data


class TileData:
    """Read-only tiledata.mul parser mirroring ClassicUO TileDataLoader."""

    LAND_ENTRY_FMT = "<QH20s"
    STATIC_ENTRY_FMT = "<QBBiHHHB20s"

    def __init__(self, path: pathlib.Path) -> None:
        self.path = path
        self.land_size = LAND_GROUPS * (
            4 + LAND_GROUP_ENTRIES * struct.calcsize(self.LAND_ENTRY_FMT)
        )
        self.static_entry_size = struct.calcsize(self.STATIC_ENTRY_FMT)
        self.static_group_size = 4 + LAND_GROUP_ENTRIES * self.static_entry_size
        self.file_size = self.path.stat().st_size

    def get_static(self, graphic_id: int):
        group = graphic_id // LAND_GROUP_ENTRIES
        index_in_group = graphic_id % LAND_GROUP_ENTRIES
        offset = (
            self.land_size
            + group * self.static_group_size
            + 4
            + index_in_group * self.static_entry_size
        )
        if offset + self.static_entry_size > self.file_size:
            return None
        with self.path.open("rb") as f:
            f.seek(offset)
            raw = f.read(self.static_entry_size)
        flags, weight, layer, count, anim_id, hue, light, height, raw_name = (
            struct.unpack(self.STATIC_ENTRY_FMT, raw)
        )
        name = raw_name.split(b"\x00", 1)[0].decode("ascii", errors="replace").strip()
        return {
            "flags": flags,
            "weight": weight,
            "layer": layer,
            "count": count,
            "anim_id": anim_id,
            "hue": hue,
            "light": light,
            "height": height,
            "name": name,
        }


def parse_id(value: str) -> int:
    try:
        parsed = int(value, 0)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"invalid graphic id: {value}") from exc
    if parsed < 0 or parsed > 0xFFFF:
        raise argparse.ArgumentTypeError(f"graphic id out of range 0..0xFFFF: {value}")
    return parsed


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Read-only probe for UO artLegacyMUL.uop, gumpartLegacyMUL.uop, and tiledata.mul."
    )
    parser.add_argument(
        "ids",
        nargs="+",
        type=parse_id,
        help="Static graphic ID(s) in hex (e.g. 0x457E) or decimal.",
    )
    parser.add_argument(
        "--uo-dir",
        type=pathlib.Path,
        default=DEFAULT_UO_DIR,
        help="UO client install directory (default: $UO_DIR)",
    )
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="Also report land (0..0x3FFF) and static (0..0xFFFF) art coverage counts.",
    )
    args = parser.parse_args()

    if args.uo_dir is None:
        parser.error("必須以 --uo-dir 或環境變數 UO_DIR 指定 UO 客戶端目錄")

    art_uop = UopIndex(args.uo_dir / "artLegacyMUL.uop")
    gump_uop = UopIndex(args.uo_dir / "gumpartLegacyMUL.uop")
    tiledata = TileData(args.uo_dir / "tiledata.mul")

    if args.self_check:
        land_hits = sum(
            1
            for i in range(STATIC_OFFSET)
            if art_uop.has_pattern(f"build/artlegacymul/{i:08d}.tga")
        )
        static_hits = sum(
            1
            for i in range(0x10000)
            if art_uop.has_pattern(f"build/artlegacymul/{STATIC_OFFSET + i:08d}.tga")
        )
        print(f"self-check: land_hits={land_hits}/16384 static_hits={static_hits}/65536")

    any_art_absent = False
    for graphic_id in args.ids:
        art_index = STATIC_OFFSET + graphic_id
        art_payload = art_uop.read_pattern(f"build/artlegacymul/{art_index:08d}.tga")
        if art_payload is None:
            any_art_absent = True
            art_str = "ABSENT"
        else:
            if len(art_payload) >= 8:
                art_flags, width, height = struct.unpack_from("<IHH", art_payload, 0)
                art_str = (
                    f"PRESENT {len(art_payload)} bytes flags=0x{art_flags:x} {width}x{height}"
                )
            else:
                art_str = f"PRESENT {len(art_payload)} bytes (truncated header)"

        td = tiledata.get_static(graphic_id)
        if td is None:
            td_str = "ABSENT"
            gump_str = "N/A"
        else:
            anim_id = int(td["anim_id"])
            td_str = (
                f"layer={td['layer']} animId={anim_id} count={td['count']} "
                f"name={td['name']!r}"
            )
            male_id = MALE_GUMP_BASE + anim_id
            female_id = FEMALE_GUMP_BASE + anim_id
            male_status = (
                "PRESENT"
                if gump_uop.has_pattern(f"build/gumpartlegacymul/{male_id:08d}.tga")
                else "ABSENT"
            )
            female_status = (
                "PRESENT"
                if gump_uop.has_pattern(f"build/gumpartlegacymul/{female_id:08d}.tga")
                else "ABSENT"
            )
            gump_str = f"{male_id}={male_status} {female_id}={female_status}"

        print(f"0x{graphic_id:04X}: art={art_str} | tiledata: {td_str} | gump: {gump_str}")

    return 1 if any_art_absent else 0


if __name__ == "__main__":
    sys.exit(main())
