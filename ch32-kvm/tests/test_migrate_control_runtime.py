"""Private filesystem and in-memory launchd fixtures. Never access a real installation."""
from pathlib import Path
import plistlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
import migrate_control_runtime as m


class Job:
    def __init__(self):
        self.running = True
        self.calls = []
        self.fail = None

    def loaded(self):
        return self.running

    def step(self, name):
        self.calls.append(name)
        if self.fail == name:
            self.fail = None
            raise ValueError('simulated ' + name)

    def stop(self):
        self.running = False
        self.step('stop')

    def start(self):
        self.running = True
        self.step('start')

    def ready(self, cfg, since):
        self.step('ready')
        assert self.running and since > 0 and 'state_dir' in cfg

    def preflight(self, stage):
        assert (stage / 'candidate/config.txt').is_file()
        self.step('preflight')


class Migration(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(); self.addCleanup(t.cleanup)
        self.root = Path(t.name).resolve()
        self.source = self.root / 'old checkout'
        self.stage = self.root / 'migration'
        self.home = self.root / 'book'; self.home.mkdir()
        self.inst = m.Install(self.home); self.job = Job()
        self.names = {}
        for role in ('native', 'capture', 'relay', 'portable_host', 'touch', 'loader', 'asset', 'windowsAsset', *m.HISTORY):
            p = self.source / ('results' if role == 'touch' else 'build') / role
            m.put(p, ('artifact/' + role).encode()); p.chmod(0o755 if role not in ('asset', 'windowsAsset', *m.HISTORY) else 0o600)
            self.names[role] = str(p)
        keys = (*m.COORDINATOR, 'windowsAsset')
        rt = {k: self.names['relay' if k == 'companion' else k] for k in keys}
        rt['hashes'] = {v: m.digest(Path(v)) for v in rt.values()}
        runtime_path = self.source / 'runtime.json'; m.put(runtime_path, m.encoded(rt))
        self.names['portable_runtime'] = str(runtime_path)
        self.cfg = {k: self.names[k] for k in m.SUPERVISOR}
        self.cfg['state_dir'] = str(self.inst.base / 'state-original')
        self.cfg.update({k + '_sha256': m.digest(Path(self.cfg[k])) for k in m.SUPERVISOR})
        m.put(self.inst.file('config.txt'), ''.join(f'{k}={v}\n' for k, v in self.cfg.items()).encode())
        manifest = {'portable': True, 'runtimePins': self.cfg, 'capturePath': self.names['capture'], **{k: self.names[k] for k in m.HISTORY}}
        m.put(self.inst.file('manifest.json'), m.encoded(manifest))
        m.put(self.inst.file(m.SERVICE), b'supervisor'); self.inst.file(m.SERVICE).chmod(0o755)
        plist = {'Label': m.LABEL, 'RunAtLoad': True, 'KeepAlive': True,
                 'ProgramArguments': [str(self.inst.file(m.SERVICE)), 'run', str(self.inst.file('config.txt'))],
                 'EnvironmentVariables': {'WK_RAW_TOUCH_HELPER': self.names['touch'], 'WK_RAW_TOUCH_PROTOCOL':'2'}}
        m.put(self.inst.plist, plistlib.dumps(plist)); (self.inst.base / 'state-original').mkdir()
        self.original = m.audit(self.inst, self.source)

    def prepare(self):
        return m.prepare(self.inst, self.source, self.stage)

    def go(self, sha, action='activate'):
        return m.transition(self.inst, self.stage, sha, action, self.job)

    def test_prepare_activate_rollback_and_optional_windows_image(self):
        sha = self.prepare(); plan = m.verify(self.inst, self.stage, sha)
        self.assertEqual(self.original, m.audit(self.inst, self.source)); self.assertFalse(Path(plan['bundle']).exists())
        self.assertEqual('activated', self.go(sha)); self.assertEqual(self.job.calls, ['preflight', 'stop', 'start', 'ready'])
        self.assertEqual('candidate active', self.go(sha)); self.assertEqual(self.job.calls.count('stop'), 1)
        current = m.audit(self.inst, Path(plan['bundle']))
        for role in ('native', 'capture', 'relay', 'portable_host', 'loader', 'touch', 'asset', 'windowsAsset', *m.HISTORY):
            self.assertEqual(current['assets'][role]['sha256'], self.original['assets'][role]['sha256'])
        launch = plistlib.loads(self.inst.plist.read_bytes()); self.assertEqual(launch['EnvironmentVariables']['WK_RAW_TOUCH_HELPER'], current['assets']['touch']['source'])
        self.assertEqual(m.load(self.inst.file('manifest.json'))['runtimePins'], m.read_config(self.inst.file('config.txt')))
        self.assertEqual('restored', self.go(sha, 'rollback')); self.assertEqual(m.audit(self.inst,self.source), self.original)

    def test_stage_and_old_pins_are_bound_to_exact_files(self):
        sha = self.prepare()
        (self.stage/'candidate/config.txt').write_bytes(b'wrong')
        with self.assertRaisesRegex(ValueError, 'staged file changed'): self.go(sha)
        self.assertFalse(self.job.calls)

    def test_touch_disagreement_and_drift_block_activation(self):
        sha = self.prepare(); p=self.inst.plist
        orig = p.read_bytes(); plist=plistlib.loads(orig); plist['EnvironmentVariables']['WK_RAW_TOUCH_HELPER']=self.names['loader'];p.write_bytes(plistlib.dumps(plist))
        with self.assertRaisesRegex(ValueError,'touch helper'): self.go(sha)
        p.write_bytes(orig); Path(self.names['asset']).write_bytes(b'drift')
        with self.assertRaisesRegex(ValueError,'asset SHA256 mismatch'): self.go(sha)
        self.assertFalse(self.job.calls)

    def test_failed_permission_probe_preserves_running_service(self):
        sha=self.prepare(); self.job.fail='preflight'
        with self.assertRaisesRegex(ValueError,'preflight'): self.go(sha)
        self.assertEqual(self.job.calls,['preflight']); self.assertTrue(self.job.running); self.assertEqual(self.original,m.audit(self.inst,self.source))

    def test_failed_new_input_restores_original_and_restarts(self):
        sha=self.prepare(); self.job.fail='ready'
        with self.assertRaisesRegex(RuntimeError,'previous installation restored'):self.go(sha)
        self.assertTrue(self.job.running);self.assertEqual(self.job.calls,['preflight','stop','start','ready','stop','start','ready'])
        self.assertEqual(self.original,m.audit(self.inst,self.source))

    def test_partial_transition_repaired_without_replacing_supervisor_or_state(self):
        sha=self.prepare();identity=self.inst.file(m.SERVICE).stat().st_ino
        self.job.running=False;m.replace(self.stage/'candidate/config.txt',self.inst.file('config.txt'))
        self.assertEqual(self.go(sha,'rollback'),'restored');self.assertEqual(identity,self.inst.file(m.SERVICE).stat().st_ino)
        self.assertTrue((self.inst.base/'state-original').is_dir());self.assertEqual(self.original,m.audit(self.inst,self.source))

    def test_rollback_preserves_unrelated_edits(self):
        sha=self.prepare();self.go(sha);self.inst.file('config.txt').write_text('someone edited')
        with self.assertRaisesRegex(ValueError,'changed independently'):self.go(sha,'rollback')
        self.assertEqual(self.inst.file('config.txt').read_text(),'someone edited')

    def test_uncertain_original_files_and_redirected_stages_refused(self):
        target=Path(self.names['capture']); alt=target.with_suffix('.other');target.rename(alt);target.symlink_to(alt)
        with self.assertRaisesRegex(ValueError,'unexpected file'):self.prepare()
        self.assertFalse(self.stage.exists())
        target.unlink();alt.rename(target); self.stage.symlink_to(self.inst.base)
        with self.assertRaises(ValueError):self.prepare()


if __name__ == '__main__':
    unittest.main()
