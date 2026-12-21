#!/usr/bin/env python3
"""测量 macOS 上 1 GiB 文件的顺序读写，或配合两台 Mac 的 Finder 手工核对复制耗时和 SHA-256。"""
import argparse
from contextlib import contextmanager
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time


SIZE = 1 << 30
CHUNK = 8 << 20
NAME = 'Thunderbolt-KVM-1GiB.bin'


class BenchError(Exception):
    pass


@contextmanager
def scratch(parent):
    """Only clean our fixed test file and Finder's sidecar in the fresh private directory."""
    directory = Path(tempfile.mkdtemp(prefix='tb-finder-', dir=parent))
    identity = directory.stat()
    try:
        yield directory
    finally:
        current = directory.lstat()
        if (current.st_dev, current.st_ino) != (identity.st_dev, identity.st_ino):
            raise BenchError('临时目录已被替换，已停止清理。')
        for name in (NAME, '.DS_Store'):
            path = directory / name
            try:
                mode = path.lstat().st_mode
            except FileNotFoundError:
                continue
            if stat.S_ISREG(mode) or stat.S_ISLNK(mode):
                path.unlink()
        try:
            directory.rmdir()
        except OSError as error:
            if error.errno != errno.ENOTEMPTY:
                raise
            print('临时目录中还有额外项目，已保留供检查。', file=sys.stderr)


def fresh_file(path):
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
    return os.fdopen(os.open(path, flags, 0o600), 'wb', buffering=0)


def write_block(file, data):
    remaining = memoryview(data)
    while remaining:
        count = file.write(remaining)
        if not count:
            raise BenchError('写入未完成。')
        remaining = remaining[count:]


def fingerprint(file):
    s = os.fstat(file.fileno())
    if not stat.S_ISREG(s.st_mode):
        raise BenchError('目标必须是普通文件。')
    return s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns


def existing_file(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    return os.fdopen(fd, 'rb', buffering=0)


def read_file(file, size, hasher=None):
    before = fingerprint(file)
    if before[2] != size:
        raise BenchError('文件长度不符，本次测量无效。')
    buffer = bytearray(min(CHUNK, size))
    total = 0
    while total < size:
        count = file.readinto(buffer)
        if not count:
            raise BenchError('读取提前结束。')
        if hasher is not None:
            hasher.update(memoryview(buffer)[:count])
        total += count
    if total != size or before != fingerprint(file):
        raise BenchError('读取期间文件发生变化。')


def random_source(path, size):
    expected = hashlib.sha256()
    with fresh_file(path) as file:
        left = size
        while left:
            block = os.urandom(min(CHUNK, left))
            write_block(file, block)
            expected.update(block)
            left -= len(block)
        os.fsync(file.fileno())
    return verify(path, size, expected.hexdigest())


def parse_digest(value):
    text = value.strip().lower()
    if not re.fullmatch('[0-9a-f]{64}', text):
        raise BenchError('请输入完整的 64 位十六进制 SHA-256。')
    return text


def verify(path, size, expected):
    expected = parse_digest(expected)
    result = hashlib.sha256()
    with existing_file(path) as file:
        read_file(file, size, result)
    actual = result.hexdigest()
    if actual != expected:
        raise BenchError(f'SHA-256 不一致。源 {expected}，目标 {actual}。')
    return actual


def use_direct_io_hint(file):
    # Darwin F_NOCACHE requests uncached I/O for this descriptor only.
    try:
        fcntl.fcntl(file.fileno(), fcntl.F_NOCACHE, 1)
        return 'F_NOCACHE'
    except (AttributeError, OSError):
        return '系统默认缓存'


def timing(kind, size, duration_ns):
    seconds = duration_ns / 1e9
    if seconds <= 0:
        raise BenchError('计时器返回了无效间隔。')
    return f'{kind} {seconds:.3f} s，{size / (1 << 20) / seconds:.1f} MiB/s'


def disk(directory, size):
    path = directory / NAME
    # An incompressible block is generated before timing; the same block is used
    # throughout this sequential file I/O baseline. No sparse allocation or clone.
    block = os.urandom(min(size, CHUNK))
    with fresh_file(path) as file:
        write_hint = use_direct_io_hint(file)
        start = time.monotonic_ns()
        written = 0
        while written < size:
            piece = memoryview(block)[:size - written]
            write_block(file, piece)
            written += len(piece)
        os.fsync(file.fileno())
        write_ns = time.monotonic_ns() - start
    with existing_file(path) as file:
        read_hint = use_direct_io_hint(file)
        start = time.monotonic_ns()
        read_file(file, size)
        read_ns = time.monotonic_ns() - start
    print(f'{size} bytes，顺序文件 I/O，重复随机块')
    print(timing(f'写入含 fsync（{write_hint}）', size, write_ns))
    print(timing(f'读取（{read_hint}）', size, read_ns))


def show_in_finder(path, select=False):
    args = ['/usr/bin/open', '-R', str(path)] if select else ['/usr/bin/open', str(path)]
    result = subprocess.run(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if result.returncode != 0:
        raise BenchError('Finder 无法打开专属测试目录。')


def finder_source(directory, size):
    print('正在生成随机测试文件并从磁盘回读核验。', flush=True)
    sha = random_source(directory / NAME, size)
    print(f'源文件 {size} bytes\nSOURCE_SHA256={sha}', flush=True)
    print('在 Finder 中复制已选中的测试文件。等目标端确认 SHA-256 相同后，再回到此终端。', flush=True)
    show_in_finder(directory / NAME, select=True)
    input('目标校验通过后按回车清理源文件。')


def finder_target(directory, size, expected=None):
    show_in_finder(directory)
    print('Finder 已打开本次空目录。先在源 Mac 的 Finder 复制测试文件。\n'
          '回到此终端按回车开始，随即切回这个 Finder 窗口按 ⌘V。', flush=True)
    input('准备就绪后按回车开始计时。')
    start = time.monotonic_ns()
    input('看到目标文件且 Finder 拷贝进度结束后，回此终端按回车停止计时。')
    elapsed = time.monotonic_ns() - start
    if expected is None:
        expected = input('请输入源终端显示的 SOURCE_SHA256 并按回车。')
    sha = verify(directory / NAME, size, expected)
    print(f'目标文件 {size} bytes\nTARGET_SHA256={sha}\n两端 SHA-256 一致。')
    print(timing('两次人工回车之间（含切换窗口延迟）', size, elapsed))
    print('生成与 SHA-256 校验均在计时之外。')


def local_volume(parent):
    df = subprocess.run(['/bin/df', '-P', str(parent)], capture_output=True, env={**os.environ, 'LC_ALL':'C'})
    rows = df.stdout.splitlines()
    fields = rows[-1].split() if len(rows) >= 2 else []
    if df.returncode or not fields or not re.fullmatch(rb'/dev/r?disk\d+(?:s\d+)*', fields[0]):
        raise BenchError('请选择挂载在本机磁盘设备上的目录。')
    if shutil.disk_usage(parent).free < SIZE:
        raise BenchError('所选卷可用空间不足 1 GiB。')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='mode', required=True)
    for name in ('disk', 'finder-source', 'finder-target'):
        command = commands.add_parser(name)
        command.add_argument('--directory', type=Path, default=Path(tempfile.gettempdir()), help='要测量的本地卷上的已有目录')
        if name == 'finder-target':
            command.add_argument('--sha256', type=parse_digest, help='源文件 SHA-256，省略时在计时结束后输入')
    args = parser.parse_args()
    if sys.platform != 'darwin':
        raise BenchError('此工具适用于 macOS。')
    parent = args.directory.resolve(strict=True)
    if not parent.is_dir():
        raise BenchError('所选目录不存在。')
    if args.mode != 'disk' and not sys.stdin.isatty():
        raise BenchError('Finder 测量需要在交互终端手动操作。')
    local_volume(parent)
    with scratch(parent) as directory:
        if args.mode == 'disk':
            disk(directory, SIZE)
        elif args.mode == 'finder-source':
            finder_source(directory, SIZE)
        else:
            finder_target(directory, SIZE, args.sha256)


if __name__ == '__main__':
    def interrupt(_signum, _frame):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, interrupt)
    signal.signal(signal.SIGHUP, interrupt)
    try:
        main()
    except (KeyboardInterrupt, EOFError):
        sys.exit('测量已中止。')
    except BenchError as error:
        sys.exit(str(error))
    except OSError as error:
        sys.exit('磁盘或 Finder 操作失败（' + (error.strerror or 'I/O error') + '）。')
