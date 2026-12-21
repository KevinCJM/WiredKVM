#!/usr/bin/env python3
"""Independently read the FAT12 device payload and inspect the actual target PE imports."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import zlib


def inspect_media(asset, executable, objdump, fsck):
    def require(test, message):
        if not test:
            raise ValueError(message)

    full = asset.read_bytes()
    magic, version, size, crc, header_crc = struct.unpack_from("<8sIIII", full)
    vol = full[4096:]
    require(
        magic == b"WKDUAL01" and version == 1 and size == len(vol),
        "bad program envelope",
    )
    require(
        zlib.crc32(vol) == crc and zlib.crc32(full[:20]) == header_crc,
        "bad envelope CRC",
    )
    with tempfile.NamedTemporaryFile() as disk:
        disk.write(vol)
        disk.flush()
        subprocess.run([fsck, "-n", disk.name], check=True)
    sec, spc, reserved, copies, roots, sectors, _, fat_sectors = struct.unpack_from(
        "<HBHBHHBH", vol, 11
    )
    require(
        sec == 512 and sectors * sec == len(vol) and copies == 2 and roots > 0,
        "bad BPB",
    )
    require(vol[54:62] == b"FAT12   " and vol[510:512] == b"\x55\xaa", "not FAT12")
    fat = vol[reserved * sec : (reserved + fat_sectors) * sec]
    require(
        fat == vol[(reserved + fat_sectors) * sec : (reserved + 2 * fat_sectors) * sec],
        "FATs differ",
    )
    root = (reserved + copies * fat_sectors) * sec
    start = root + ((roots * 32 + sec - 1) // sec) * sec
    directories = {}
    for at in range(root, root + roots * 32, 32):
        name = vol[at : at + 11]
        if not name[0]:
            break
        if vol[at + 11] & 8:
            continue
        require(name not in directories, "duplicate root entry")
        require(vol[at + 11] & 1, "writable root entry")
        directories[name] = struct.unpack_from("<HI", vol, at + 26)
    require(
        set(directories) == {b"WIREDKVMEXE", b"README  TXT"},
        "unexpected distribution files",
    )
    cur, length = directories[b"WIREDKVMEXE"]
    seen = set()
    body = bytearray()
    while cur < 0xFF8:
        require(2 <= cur < 0xFF0 and cur not in seen, "invalid FAT chain")
        seen.add(cur)
        pos = start + (cur - 2) * sec * spc
        end = pos + sec * spc
        require(end <= len(vol), "cluster outside volume")
        body.extend(vol[pos:end])
        idx = cur * 3 // 2
        require(idx + 2 <= len(fat), "FAT entry outside table")
        pair = int.from_bytes(fat[idx : idx + 2], "little")
        cur = pair >> 4 if cur & 1 else pair & 0xFFF
    require(len(body) >= length, "premature end of chain")
    payload = bytes(body[:length])
    require(payload == executable.read_bytes(), "extracted EXE differs")
    with tempfile.NamedTemporaryFile(suffix=".exe") as target:
        target.write(payload)
        target.flush()
        pe = subprocess.check_output([objdump, "-p", target.name], text=True)
    require("file format coff-x86-64" in pe, "unexpected executable architecture")
    imports = sorted(
        {s.casefold() for s in re.findall(r"(?im)^\s*DLL Name:\s*(\S+)\s*$", pe)}
    )
    system = {
        "kernel32.dll",
        "user32.dll",
        "shell32.dll",
        "ole32.dll",
        "ntdll.dll",
        "hid.dll",
        "cfgmgr32.dll",
        "setupapi.dll",
        "ws2_32.dll",
        "userenv.dll",
        "bcryptprimitives.dll",
        "advapi32.dll",
        "gdi32.dll",
        "shlwapi.dll",
        "oleaut32.dll",
        "comctl32.dll",
        "wtsapi32.dll",
        "secur32.dll",
        "ucrtbase.dll",
        "bcrypt.dll",
    }
    require(
        imports
        and all(
            s in system or re.fullmatch(r"api-ms-win-[\w-]+\.dll", s) for s in imports
        ),
        f"unexpected external DLL dependencies: {imports}",
    )
    return {
        "assetBytes": len(full),
        "imageBytes": len(vol),
        "executableBytes": length,
        "assetSHA256": hashlib.sha256(full).hexdigest(),
        "extractedExeSHA256": hashlib.sha256(payload).hexdigest(),
        "imports": imports,
        "physicalWindowsTest": False,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["asset", "exe", "objdump"]:
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--fsck", default="/sbin/fsck_msdos", type=Path)
    a = parser.parse_args()
    print(json.dumps(inspect_media(a.asset, a.exe, a.objdump, a.fsck), indent=2))


if __name__ == "__main__":
    main()
