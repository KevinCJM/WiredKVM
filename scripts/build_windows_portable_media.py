#!/usr/bin/env python3
"""Package the Windows x64 target Companion as a small, read-only cable disk.

This builds a FAT12 superfloppy. The firmware supplies write protection via SCSI.
The executable stays unpacked so Explorer can run it directly from the disk.
"""

import argparse
import hashlib
import json
from pathlib import Path
import struct

from pack_dual_setup import FLASH_BYTES, IMAGE_OFFSET, pack

SECTOR = 512
SECTORS_PER_CLUSTER = 4
CLUSTER = SECTOR * SECTORS_PER_CLUSTER
ROOT_ENTRIES = 32
LABEL = b"WIREDKVM   "
README = (
    b"WiredKVM for Windows\r\n\r\n"
    b"Open WIREDKVM.EXE on this drive to start a temporary clipboard session.\r\n"
    b"Keep this drive connected while the application is running.\r\n"
    b"Exit the application before ejecting the drive.\r\n"
)


def verify_windows_x64(data):
    if len(data) < 64 or data[:2] != b"MZ":
        raise ValueError("missing DOS header")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if pe < 64 or pe + 24 > len(data) or data[pe : pe + 4] != b"PE\0\0":
        raise ValueError("invalid PE offset or signature")
    machine, sections, _, _, _, hdr_size, flags = struct.unpack_from(
        "<HHIIIHH", data, pe + 4
    )
    if (
        machine != 0x8664
        or sections == 0
        or not flags & 2
        or flags & 0x2000
        or hdr_size < 112
        or pe + 24 + hdr_size + 40 * sections > len(data)
        or struct.unpack_from("<H", data, pe + 24)[0] != 0x20B
        or struct.unpack_from("<H", data, pe + 24 + 68)[0] not in (2, 3)
    ):
        raise ValueError("expected executable Windows x64 PE32+ (GUI or console)")


def set_fat(fat, cluster, value):
    offset = cluster * 3 // 2
    pair = int.from_bytes(fat[offset : offset + 2], "little")
    pair = (
        ((pair & 0x000F) | (value << 4)) if cluster & 1 else ((pair & 0xF000) | value)
    )
    fat[offset : offset + 2] = pair.to_bytes(2, "little")


def root_entry(name, attr, cluster=0, size=0):
    entry = bytearray(32)
    entry[:11] = name
    entry[11] = attr
    # Stable valid DOS date: 2024-01-01.
    for offset in (16, 18, 24):
        struct.pack_into("<H", entry, offset, 0x5821)
    struct.pack_into("<HI", entry, 26, cluster, size)
    return entry


def filesystem(executable):
    verify_windows_x64(executable)
    files = [(b"WIREDKVMEXE", executable), (b"README  TXT", README)]
    counts = [(len(content) + CLUSTER - 1) // CLUSTER for _, content in files]
    clusters = sum(counts)
    fat_sectors = ((clusters + 2) * 3 + 2 * SECTOR - 1) // (2 * SECTOR)
    root_sectors = ROOT_ENTRIES * 32 // SECTOR
    sectors = 1 + 2 * fat_sectors + root_sectors + clusters * SECTORS_PER_CLUSTER
    if sectors * SECTOR > FLASH_BYTES - IMAGE_OFFSET or clusters >= 4085:
        raise ValueError("Windows Companion does not fit the 4 MiB cable image")
    boot = bytearray(SECTOR)
    boot[:11] = b"\xeb\x3c\x90MSDOS5.0"
    struct.pack_into(
        "<HBHBHHBHHHII",
        boot,
        11,
        SECTOR,
        SECTORS_PER_CLUSTER,
        1,
        2,
        ROOT_ENTRIES,
        sectors,
        0xF8,
        fat_sectors,
        32,
        2,
        0,
        0,
    )
    boot[36] = 0x80
    boot[38] = 0x29
    boot[39:43] = hashlib.sha256(executable).digest()[:4]
    boot[43:54] = LABEL
    boot[54:62] = b"FAT12   "
    boot[510:512] = b"\x55\xaa"
    fat = bytearray(fat_sectors * SECTOR)
    fat[:3] = b"\xf8\xff\xff"
    root = bytearray(root_sectors * SECTOR)
    root[:32] = root_entry(LABEL, 0x08)
    data = bytearray()
    first = 2
    for slot, ((name, content), count) in enumerate(zip(files, counts), 1):
        root[slot * 32 : (slot + 1) * 32] = root_entry(name, 0x21, first, len(content))
        for index in range(first, first + count):
            set_fat(fat, index, index + 1 if index + 1 < first + count else 0xFFF)
        data.extend(content.ljust(count * CLUSTER, b"\0"))
        first += count
    return bytes(boot + fat + fat + root + data)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        "--exe", required=True, type=Path, help="fully built Windows target Companion"
    )
    p.add_argument("--output", required=True, type=Path, help="new WKDUAL01 asset file")
    args = p.parse_args()
    if args.exe.stat().st_size > FLASH_BYTES - IMAGE_OFFSET:
        p.error("executable alone exceeds cable capacity")
    exe = args.exe.read_bytes()
    volume = filesystem(exe)
    asset = pack(volume)
    digest = lambda value: hashlib.sha256(value).hexdigest()
    manifest = {
        "format": "WKDUAL01",
        "mode": "direct-from-cable",
        "targetOS": "windows",
        "architectures": ["x86_64"],
        "filesystem": "FAT12",
        "executable": "WIREDKVM.EXE",
        "executableSHA256": digest(exe),
        "imageSHA256": digest(volume),
        "assetSHA256": digest(asset),
        "imageBytes": len(volume),
        "assetBytes": len(asset),
        "runOnWindowsVerified": False,
    }
    manifest_path = args.output.with_suffix(".json")
    if manifest_path == args.output or manifest_path.exists():
        p.error("manifest output already exists")
    with args.output.open("xb") as out:
        out.write(asset)
    with manifest_path.open("x", encoding="utf-8") as out:
        json.dump(manifest, out, indent=2)
        out.write("\n")
    print(f"{args.output}  {len(asset)} bytes  SHA256 {manifest['assetSHA256']}")


if __name__ == "__main__":
    main()
