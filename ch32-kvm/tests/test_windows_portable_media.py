"""Recover the portable Windows executable through the on-disk FAT chain."""

import hashlib
from pathlib import Path
import struct
import sys
import unittest
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from build_windows_portable_media import filesystem, verify_windows_x64
from pack_dual_setup import pack, FLASH_BYTES, IMAGE_OFFSET


def fixture(n):
    data = bytearray(b"p" * n)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 60, 128)
    data[128:132] = b"PE\0\0"
    struct.pack_into("<HHIIIHH", data, 132, 0x8664, 1, 0, 0, 0, 240, 2)
    struct.pack_into("<H", data, 152, 0x20B)
    struct.pack_into("<H", data, 220, 2)
    return bytes(data)


class WindowsMedia(unittest.TestCase):
    def test_filesystem_and_payload_independently(self):
        exe = fixture(672344)
        volume = filesystem(exe)
        asset = pack(volume)
        self.assertEqual(asset[:8], b"WKDUAL01")
        self.assertEqual(
            zlib.crc32(asset[IMAGE_OFFSET:]), struct.unpack_from("<I", asset, 16)[0]
        )
        size, spc, reserved, nfats, roots, sectors, _, fatlen = struct.unpack_from(
            "<HBHBHHBH", volume, 11
        )
        self.assertEqual((size, nfats, sectors * size), (512, 2, len(volume)))
        self.assertEqual(volume[510:512], b"\x55\xaa")
        fat = volume[reserved * size : (reserved + fatlen) * size]
        self.assertEqual(
            fat, volume[(reserved + fatlen) * size : (reserved + fatlen * 2) * size]
        )
        root = (reserved + nfats * fatlen) * size
        data_start = root + ((roots * 32 + size - 1) // size) * size
        files = {}
        for offset in range(root, root + roots * 32, 32):
            name = volume[offset : offset + 11]
            if not name[0]:
                break
            attr = volume[offset + 11]
            if attr & 8:
                continue
            self.assertTrue(attr & 1)
            current, length = struct.unpack_from("<HI", volume, offset + 26)
            buf = bytearray()
            seen = set()
            while current < 0xFF8:
                self.assertNotIn(current, seen)
                self.assertGreaterEqual(current, 2)
                seen.add(current)
                pos = data_start + (current - 2) * size * spc
                buf += volume[pos : pos + size * spc]
                idx = current * 3 // 2
                pair = int.from_bytes(fat[idx : idx + 2], "little")
                current = (pair >> 4) if current & 1 else (pair & 0xFFF)
            files[name] = bytes(buf[:length])
        self.assertEqual(set(files), {b"WIREDKVMEXE", b"README  TXT"})
        self.assertEqual(
            hashlib.sha256(files[b"WIREDKVMEXE"]).digest(), hashlib.sha256(exe).digest()
        )
        self.assertIn(b"Exit", files[b"README  TXT"])

    def test_rejects_wrong_architecture_and_dll(self):
        for field, value in [(132, 0xAA64), (150, 0x2002), (152, 0x10B), (220, 1)]:
            data = bytearray(fixture(500))
            struct.pack_into("<H", data, field, value)
            with self.subTest(offset=field), self.assertRaises(ValueError):
                verify_windows_x64(data)
        with self.assertRaises(ValueError):
            verify_windows_x64(b"not an exe")

    def test_capacity_bound(self):
        with self.assertRaises(ValueError):
            filesystem(fixture(FLASH_BYTES))


if __name__ == "__main__":
    unittest.main()
