#!/usr/bin/env python3
"""Move existing CH32 Book runtime pins into user Application Support.

`audit` reads the active files. `prepare` writes a private, portable backup and
candidate. Only `activate` and `rollback` change the installation. Both run on
Book. Keep the old source paths available until the rollback window is closed.
"""
import argparse
import contextlib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import uuid

from upgrade_portable_autostart import fresh_input_status

LABEL = 'com.wiredkvm.control-autostart'
SERVICE = 'wiredkvm-control-service'
PLIST = LABEL + '.plist'
FILES = ('config.txt', 'manifest.json', PLIST)
SUPERVISOR = ('native', 'capture', 'relay', 'portable_host', 'portable_runtime')
COORDINATOR = ('native', 'capture', 'companion', 'touch', 'loader', 'asset')
HISTORY = ('inputSafetyCandidate', 'captureCandidate')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def strict_file(path):
    path = Path(path)
    require(path.is_absolute() and path.resolve() == path and path.is_file(), f'unexpected file: {path}')
    return path


def digest(path):
    h = hashlib.sha256()
    with strict_file(path).open('rb') as f:
        for part in iter(lambda: f.read(1024 * 1024), b''):
            h.update(part)
    return h.hexdigest()


def encoded(obj):
    return (json.dumps(obj, indent=2, sort_keys=True, ensure_ascii=False) + '\n').encode()


def load(path):
    def pairs(entries):
        out = dict(entries)
        require(len(out) == len(entries), 'duplicate JSON field')
        return out
    return json.loads(strict_file(path).read_bytes(), object_pairs_hook=pairs)


def put(path, data):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with path.open('xb') as f:
        os.fchmod(f.fileno(), 0o600)
        f.write(data)


def copy(src, dst):
    strict_file(src)
    require(not os.path.lexists(dst), f'copy destination exists: {dst}')
    dst.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    # ditto preserves Mach-O signatures, resource forks, quarantine and ACLs.
    subprocess.run(['/usr/bin/ditto', '--rsrc', '--extattr', '--acl', str(src), str(dst)], check=True)
    require(digest(src) == digest(dst) and stat.S_IMODE(src.stat().st_mode) == stat.S_IMODE(dst.stat().st_mode), 'copy verification failed')


class Install:
    def __init__(self, home):
        self.home = Path(home).resolve(strict=True)
        self.base = self.home / 'Library/Application Support/WiredKVM/control-autostart'
        self.plist = self.home / 'Library/LaunchAgents' / PLIST

    def file(self, key):
        return self.plist if key == PLIST else self.base / key


def read_config(path):
    result = {}
    for line in strict_file(path).read_text().splitlines():
        if line and not line.startswith('#'):
            key, value = line.split('=', 1)
            require(key not in result, 'duplicate config key')
            result[key] = value
    require(set(result) == set(SUPERVISOR) | {k + '_sha256' for k in SUPERVISOR} | {'state_dir'}, 'unrecognized portable supervisor config')
    return result


def audit(inst, source):
    source = source.resolve(strict=True)
    cfg, manifest = read_config(inst.file('config.txt')), load(inst.file('manifest.json'))
    require(manifest.get('portable') and manifest.get('runtimePins') == cfg, 'installed manifest disagrees with config')
    require(Path(cfg['state_dir']).parent == inst.base, 'unexpected service state location')
    launch = plistlib.loads(strict_file(inst.plist).read_bytes())
    args = [str(inst.file(SERVICE)), 'run', str(inst.file('config.txt'))]
    require(launch.get('Label') == LABEL and launch.get('ProgramArguments') == args and launch.get('RunAtLoad') and launch.get('KeepAlive'), 'unexpected LaunchAgent identity')
    assets = {}

    def pin(role, name, expected=None):
        path = strict_file(Path(name))
        require(path.is_relative_to(source), f'{role} outside source root')
        sha = digest(path)
        require(expected is None or expected == sha, f'{role} SHA256 mismatch')
        assets[role] = {'source': str(path), 'sha256': sha, 'mode': stat.S_IMODE(path.stat().st_mode)}

    for key in SUPERVISOR:
        pin(key, cfg[key], cfg[key + '_sha256'])
    runtime_file = Path(cfg['portable_runtime'])
    runtime = load(runtime_file)
    require(not runtime.get('diagnosticOnly'), 'diagnostic runtime cannot become active')
    keys = COORDINATOR + (('windowsAsset',) if runtime.get('windowsAsset') else ())
    require(set(runtime) <= set(keys) | {'hashes', 'diagnosticOnly'}, 'unrecognized runtime fields')

    def resolve(name):
        p = Path(name)
        if not p.is_absolute():
            require(p.name == name and name not in ('', '.', '..'), 'invalid relative runtime pin')
            p = runtime_file.parent / p
        return str(p)

    hashes = {resolve(k): v for k, v in runtime['hashes'].items()}
    require(len(hashes) == len(runtime['hashes']) and set(hashes) == {resolve(runtime[k]) for k in keys}, 'runtime hash path set mismatch')
    for key in keys:
        role = 'relay' if key == 'companion' else key
        name = resolve(runtime[key])
        if role in assets:
            require(assets[role]['source'] == name, f'supervisor/coordinator disagree on {role}')
        pin(role, name, hashes[name])
    env = launch.get('EnvironmentVariables', {})
    require(env.get('WK_RAW_TOUCH_HELPER') == assets['touch']['source'] and env.get('WK_RAW_TOUCH_PROTOCOL') == '2', 'LaunchAgent touch helper disagrees with coordinator')
    require(manifest.get('capturePath', cfg['capture']) == cfg['capture'], 'manifest capture path disagrees')
    for key in HISTORY:
        if key in manifest:
            pin(key, manifest[key])
    return {'home': str(inst.home), 'sourceRoot': str(source), 'assets': assets,
            'installed': {k: digest(inst.file(k)) for k in (*FILES, SERVICE)}}


def relative_asset(role, record):
    return Path('files') / role / Path(record['source']).name


def plan_dest(inst, inventory):
    version = hashlib.sha256(encoded(inventory)).hexdigest()[:20]
    return inst.base / 'runtimes' / version


def prepare(inst, source, stage):
    inv = audit(inst, source)
    source = source.resolve(strict=True)
    stage = stage.absolute()
    require(stage == stage.resolve() and not stage.is_relative_to(source) and not stage.is_relative_to(inst.base) and not stage.is_relative_to(inst.plist.parent), 'stage must be a fresh directory outside the old checkout and installation')
    stage.mkdir(mode=0o700, parents=False, exist_ok=False)
    try:
        backup = stage / 'backup'
        candidate = stage / 'candidate'
        final = plan_dest(inst, inv)
        for name in (*FILES, SERVICE):
            copy(inst.file(name), backup / 'installation' / name)
        assets = inv['assets']
        stable = {}
        for role, record in assets.items():
            rel = relative_asset(role, record)
            copy(Path(record['source']), backup / rel)
            if role != 'portable_runtime':
                copy(backup / rel, candidate / 'bundle' / rel)
                stable[role] = str(final / rel)
        cfg = read_config(backup / 'installation/config.txt')
        rt = load(backup / relative_asset('portable_runtime', assets['portable_runtime']))
        keys = COORDINATOR + (('windowsAsset',) if 'windowsAsset' in assets else ())
        rt['hashes'] = {}
        for key in keys:
            role = 'relay' if key == 'companion' else key
            rt[key] = stable[role]
            rt['hashes'][rt[key]] = assets[role]['sha256']
        put(candidate / 'bundle/runtime.json', encoded(rt))
        stable['portable_runtime'] = str(final / 'runtime.json')
        cfg.update({k: stable[k] for k in SUPERVISOR})
        cfg['portable_runtime_sha256'] = digest(candidate / 'bundle/runtime.json')
        cfg['state_dir'] = str(inst.base / ('state-migrated-' + final.name))
        put(candidate / 'config.txt', ''.join(f'{k}={v}\n' for k, v in cfg.items()).encode())
        man = load(backup / 'installation/manifest.json')
        man.update(runtimePins=cfg, capturePath=cfg['capture'], capturePathPreserved=False)
        for key in HISTORY:
            if key in stable:
                man[key] = stable[key]
        put(candidate / 'manifest.json', encoded(man))
        launch = plistlib.loads((backup / 'installation' / PLIST).read_bytes())
        launch['EnvironmentVariables']['WK_RAW_TOUCH_HELPER'] = stable['touch']
        put(candidate / PLIST, plistlib.dumps(launch))
        # Reject unhandled checkout references in configuration used at run time.
        for p in (candidate / 'config.txt', candidate / 'manifest.json', candidate / PLIST, candidate / 'bundle/runtime.json'):
            require((str(source) + '/').encode() not in p.read_bytes(), f'checkout reference remains in {p.name}')
        record = {'schema': 1, 'snapshot': inv, 'bundle': str(final), 'state': cfg['state_dir']}
        record['files'] = {str(f.relative_to(stage)): [digest(f), stat.S_IMODE(f.stat().st_mode)] for f in sorted(stage.rglob('*')) if f.is_file()}
        require(audit(inst, source) == inv, 'installation changed during preparation')
        put(stage / 'plan.json', encoded(record))
        return digest(stage / 'plan.json')
    except BaseException:
        shutil.rmtree(stage)
        raise


def verify(inst, stage, plan_sha):
    stage = strict_file(stage.absolute() / 'plan.json').parent
    require(stage.stat().st_uid == os.getuid() and stat.S_IMODE(stage.stat().st_mode) == 0o700, 'private stage required')
    require(digest(stage / 'plan.json') == plan_sha, 'plan SHA256 mismatch')
    plan = load(stage / 'plan.json')
    inventory = plan['snapshot']
    dest = plan_dest(inst, inventory)
    require(plan['schema'] == 1 and inventory['home'] == str(inst.home) and plan['bundle'] == str(dest) and plan['state'] == str(inst.base / ('state-migrated-' + dest.name)), 'plan does not match installation')
    for rel, (expected, mode) in plan['files'].items():
        require(Path(rel).parts[0] in ('backup', 'candidate') and '..' not in Path(rel).parts, 'invalid plan entry')
        path = stage / rel
        require(digest(path) == expected and stat.S_IMODE(path.stat().st_mode) == mode, f'staged file changed: {rel}')
    require(digest(inst.file(SERVICE)) == inventory['installed'][SERVICE], 'installed supervisor changed')
    return plan


def verify_bundle(path, plan):
    expected = {Path(k).relative_to('candidate/bundle'): v for k, v in plan['files'].items() if k.startswith('candidate/bundle/')}
    actual = {p.relative_to(path) for p in path.rglob('*') if p.is_file()}
    require(path.resolve(strict=True) == path and expected.keys() == actual, 'runtime bundle file set mismatch')
    for rel, (h, mode) in expected.items():
        require(digest(path / rel) == h and stat.S_IMODE((path / rel).stat().st_mode) == mode, f'runtime asset changed: {rel}')


def publish(stage, plan):
    final = Path(plan['bundle'])
    require(final.parent.resolve() == final.parent, 'runtime directory redirected')
    final.parent.mkdir(mode=0o700, exist_ok=True)
    if not final.exists():
        with tempfile.TemporaryDirectory(dir=final.parent, prefix='.prepare-') as tmp:
            path = Path(tmp) / 'runtime'
            for key in plan['files']:
                if key.startswith('candidate/bundle/'):
                    copy(stage / key, path / Path(key).relative_to('candidate/bundle'))
            verify_bundle(path, plan)
            path.rename(final)
    verify_bundle(final, plan)


def replace(src, dest):
    strict_file(dest)
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix='.wk-config-') as d:
        staged = Path(d) / dest.name
        copy(src, staged)
        with staged.open('rb') as f:
            os.fsync(f.fileno())
        os.replace(staged, dest)


class Launchd:
    def __init__(self, inst):
        self.inst = inst
        self.domain = f'gui/{os.getuid()}'
        require(inst.home == Path.home().resolve(), 'launchd applies only to the current user')

    def run(self, *args, check=True):
        return subprocess.run(['/bin/launchctl', *args], text=True, capture_output=True, check=check, timeout=20)

    def loaded(self):
        p = self.run('print', self.domain + '/' + LABEL, check=False)
        if p.returncode:
            require('Could not find service' in p.stderr, 'unable to inspect LaunchAgent: ' + p.stderr.strip())
            return False
        info = p.stdout
        for field, value in [('path', self.inst.plist), ('program', self.inst.file(SERVICE))]:
            require(re.findall(r'^\s*' + field + r' = (.+)$', info, re.M) == [str(value)], 'loaded LaunchAgent ' + field + ' mismatch')
        args = re.findall(r'^\s*arguments = \{\n(.*?)^\s*\}', info, re.M | re.S)
        require(len(args) == 1 and args[0].splitlines() and [s.strip() for s in args[0].splitlines() if s.strip()] == [str(self.inst.file(SERVICE)), 'run', str(self.inst.file('config.txt'))], 'loaded LaunchAgent arguments mismatch')
        return True

    def stop(self):
        self.run('bootout', self.domain + '/' + LABEL)
        until = time.monotonic() + 15
        while self.loaded() and time.monotonic() < until:
            time.sleep(.1)
        require(not self.loaded(), 'LaunchAgent did not stop')

    def start(self):
        self.run('bootstrap', self.domain, str(self.inst.plist))

    def ready(self, cfg, since):
        limit = time.monotonic() + 35
        status = Path(cfg['state_dir']) / 'status.txt'
        while time.monotonic() < limit:
            if self.loaded() and fresh_input_status(status, since) is not None:
                return
            time.sleep(.2)
        raise ValueError('fresh Book input readiness not observed')

    def preflight(self, stage):
        # Run the existing supervisor's no-USB permission probe in its normal
        # Aqua domain, with a disposable state_dir and the final capture path.
        tag = LABEL + '-migration-check-' + uuid.uuid4().hex
        job = self.domain + '/' + tag
        with tempfile.TemporaryDirectory(prefix='wk-migrate-') as temp:
            work = Path(temp).resolve()
            cfg = read_config(stage / 'candidate/config.txt')
            cfg['state_dir'] = str(work / 'state')
            put(work / 'check.txt', ''.join(f'{k}={v}\n' for k, v in cfg.items()).encode())
            log = work / 'check.log'
            p = {'Label': tag, 'ProgramArguments': [str(self.inst.file(SERVICE)), 'check', str(work / 'check.txt')], 'RunAtLoad': True, 'LimitLoadToSessionType': 'Aqua', 'StandardOutPath': str(log), 'StandardErrorPath': str(log)}
            put(work / 'job.plist', plistlib.dumps(p))
            self.run('bootstrap', self.domain, str(work / 'job.plist'))
            try:
                deadline = time.monotonic() + 35
                while time.monotonic() < deadline:
                    result = self.run('print', job)
                    if 'state = not running' in result.stdout and 'last exit code =' in result.stdout:
                        require(re.search(r'last exit code = 0\b', result.stdout) and log.exists() and 'PREFLIGHT_READY ' in log.read_text(), 'capture permission preflight failed')
                        return
                    time.sleep(.2)
                raise ValueError('timed out awaiting capture permission preflight')
            finally:
                self.run('bootout', job)


@contextlib.contextmanager
def exclusive(inst):
    strict_file(inst.file(SERVICE))
    fd = os.open(inst.base, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
    finally:
        os.close(fd)


def verify_original_assets(inv):
    for role, item in inv['assets'].items():
        require(digest(Path(item['source'])) == item['sha256'], f'old {role} unavailable for rollback')


def restore(inst, stage, plan, job):
    inv = plan['snapshot']
    verify_original_assets(inv)
    # After interruption each live file may be old or staged. Reject third-party edits.
    for key in FILES:
        require(digest(inst.file(key)) in {inv['installed'][key], plan['files']['candidate/' + key][0]}, f'installed {key} changed independently')
    if job.loaded():
        job.stop()
    for key in FILES:
        replace(stage / 'backup/installation' / key, inst.file(key))
    require(audit(inst, Path(inv['sourceRoot'])) == inv, 'restored pin graph differs from backup')
    since = time.time_ns() // 1_000_000
    job.start()
    job.ready(read_config(inst.file('config.txt')), since)


def transition(inst, stage, plan_sha, action, job):
    stage = stage.absolute()
    with exclusive(inst):
        plan = verify(inst, stage, plan_sha)
        inv = plan['snapshot']
        if action == 'rollback':
            if all(digest(inst.file(k)) == inv['installed'][k] for k in FILES) and job.loaded():
                require(audit(inst, Path(inv['sourceRoot'])) == inv, 'original pin graph changed')
                job.ready(read_config(inst.file('config.txt')), time.time_ns() // 1_000_000 - 3000)
                return 'original active'
            restore(inst, stage, plan, job)
            return 'restored'
        require(action == 'activate', 'invalid transition')
        if all(digest(inst.file(k)) == plan['files']['candidate/' + k][0] for k in FILES):
            verify_bundle(Path(plan['bundle']), plan)
            require(job.loaded(), 'candidate installed but not loaded; use rollback to recover')
            job.ready(read_config(inst.file('config.txt')), time.time_ns() // 1_000_000 - 3000)
            return 'candidate active'
        require(audit(inst, Path(inv['sourceRoot'])) == inv and job.loaded(), 'original installation must match prepared snapshot and be loaded')
        publish(stage, plan)
        job.preflight(stage)
        verify(inst, stage, plan_sha)
        verify_bundle(Path(plan['bundle']), plan)
        require(audit(inst, Path(inv['sourceRoot'])) == inv and job.loaded(), 'original changed during preflight')
        try:
            job.stop()
            for key in FILES:
                replace(stage / 'candidate' / key, inst.file(key))
            since = time.time_ns() // 1_000_000
            job.start()
            job.ready(read_config(inst.file('config.txt')), since)
            return 'activated'
        except BaseException as failure:
            try:
                restore(inst, stage, plan, job)
            except BaseException as rollback_error:
                raise RuntimeError(f'activation failed ({failure}); rollback needs inspection ({rollback_error}); backup: {stage}') from rollback_error
            raise RuntimeError(f'activation failed; previous installation restored: {failure}') from failure


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    cmds = parser.add_subparsers(dest='action', required=True)
    for name in ('audit', 'prepare', 'verify', 'activate', 'rollback'):
        cmd = cmds.add_parser(name)
        if name in ('audit', 'prepare'):
            cmd.add_argument('--source-root', required=True, type=Path)
        if name != 'audit':
            cmd.add_argument('stage', type=Path)
        if name not in ('audit', 'prepare'):
            cmd.add_argument('--plan-sha256', required=True)
    args = parser.parse_args()
    inst = Install(Path.home())
    if args.action == 'audit':
        print(encoded(audit(inst, args.source_root)).decode(), end='')
    elif args.action == 'prepare':
        print('planSHA256=' + prepare(inst, args.source_root, args.stage))
    elif args.action == 'verify':
        verify(inst, args.stage, args.plan_sha256)
        print('verified')
    else:
        print(transition(inst, args.stage, args.plan_sha256, args.action, Launchd(inst)))


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError) as err:
        sys.exit(str(err))
