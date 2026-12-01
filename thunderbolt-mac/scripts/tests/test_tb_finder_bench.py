import contextlib
import hashlib
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import tb_finder_bench as bench


class FinderBenchTests(unittest.TestCase):
    def setUp(self):
        space = tempfile.TemporaryDirectory()
        self.addCleanup(space.cleanup)
        self.parent = Path(space.name).resolve()
        self.stdout = io.StringIO()

    def test_exact_cli_limit_and_source_readback(self):
        self.assertEqual(bench.SIZE, 1_073_741_824)
        with bench.scratch(self.parent) as run:
            content = bench.random_source(run / bench.NAME, 8193)
            self.assertEqual(hashlib.sha256((run / bench.NAME).read_bytes()).hexdigest(), content)
            self.assertEqual((run / bench.NAME).stat().st_size, 8193)
        self.assertFalse(run.exists())

    def test_no_clobber_or_symlink_follow(self):
        elsewhere = self.parent / 'existing'
        elsewhere.write_bytes(b'keep')
        with bench.scratch(self.parent) as run:
            p = run / bench.NAME
            p.symlink_to(elsewhere)
            with self.assertRaises(OSError):
                bench.random_source(p, 4)
            with self.assertRaises(OSError):
                bench.verify(p, 4, hashlib.sha256(b'keep').hexdigest())
        self.assertEqual(elsewhere.read_bytes(), b'keep')

    def test_mismatch_and_wrong_length_are_rejected(self):
        with bench.scratch(self.parent) as run:
            p = run / bench.NAME
            p.write_bytes(b'abc')
            with self.assertRaisesRegex(bench.BenchError, '长度'):
                bench.verify(p, 5, '0' * 64)
            with self.assertRaisesRegex(bench.BenchError, '不一致'):
                bench.verify(p, 3, '0' * 64)

    def test_cleanup_on_failure_preserves_extra_files(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(KeyboardInterrupt):
            with bench.scratch(self.parent) as run:
                (run / bench.NAME).write_bytes(b'owned')
                (run / 'unrelated').write_bytes(b'user')
                raise KeyboardInterrupt
        self.assertFalse((run / bench.NAME).exists())
        self.assertEqual((run / 'unrelated').read_bytes(), b'user')

    def test_disk_baseline_runs_in_fresh_directory(self):
        with bench.scratch(self.parent) as run, contextlib.redirect_stdout(self.stdout):
            bench.disk(run, 16384)
            self.assertEqual((run / bench.NAME).stat().st_size, 16384)
        self.assertNotIn(str(run), self.stdout.getvalue())
        self.assertEqual(self.stdout.getvalue().count('MiB/s'), 2)

    def test_manual_target_stops_timer_before_hash_prompt_and_verification(self):
        data = b'fixture data'
        digest = hashlib.sha256(data).hexdigest()
        calls = []
        with bench.scratch(self.parent) as run:
            def answer(prompt):
                if '开始计时' in prompt:
                    calls.append('start-return')
                    return ''
                if '停止计时' in prompt:
                    (run / bench.NAME).write_bytes(data)
                    calls.append('stop-return')
                    return ''
                calls.append('source-sha')
                return digest
            def tick():
                calls.append('clock')
                return calls.count('clock') * 2_000_000_000
            with contextlib.ExitStack() as stack:
                show = stack.enter_context(patch.object(bench, 'show_in_finder'))
                stack.enter_context(patch('builtins.input', side_effect=answer))
                stack.enter_context(patch.object(bench.time, 'monotonic_ns', side_effect=tick))
                stack.enter_context(contextlib.redirect_stdout(self.stdout))
                bench.finder_target(run, len(data))
                show.assert_called_once_with(run)
        self.assertEqual(calls, ['start-return','clock','stop-return','clock','source-sha'])
        self.assertIn('2.000 s', self.stdout.getvalue())
        self.assertIn('TARGET_SHA256=' + digest, self.stdout.getvalue())
        self.assertNotIn(str(run), self.stdout.getvalue())


if __name__ == '__main__':
    unittest.main()
