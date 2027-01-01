"""Synthetic API records only; never open a user log."""

import json
import runpy
import subprocess
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts' / 'cache-gaps.py'
gaps = runpy.run_path(str(SCRIPT))


def row(ts, sequence=None, **fields):
    return dict({'ts': ts, 'total_ms': 1000, 'ttft_ms': 100, 'attempt': 1,
                 'runtime_session_id': 'runtime-private', 'session_id': 'session-private',
                 'model': 'xai-auth/grok-latest',
                 'usage': {'input': 10, 'cache_read': 90, 'cache_write': 0},
                 'context': {'messages': 2, 'tools': 4, 'system_bytes': 100},
                 'cache_reuse': {'status': 'reported', 'terminal': 'completed',
                                 'sequence': ts // 2000 if sequence is None else sequence,
                                 'retried': False, 'affinity': False, 'failover': False, 'idle_ms': 1000,
                                 'previous_input': 100, 'previous_read': 90,
                                 'changes': dict.fromkeys(gaps['CHANGES'], False)}}, **fields)


def report(*rows, legacy=False):
    return gaps['report'](map(json.dumps, rows), legacy)


class CacheGaps(unittest.TestCase):
    def test_weighted_read_share(self):
        stats = gaps['summarize']([(100, 10, 20, 100, 200, 100),
                                   (900, 0, None, 100, 200, 100)])
        self.assertEqual(stats['weighted_read_share'], 0.01)
        self.assertEqual(stats['near_cold_fraction'], 0.5)
        self.assertEqual(stats['non_read_tokens_per_request'], 495)
        self.assertEqual(stats['ttft_ms'], {'n': 1, 'p50': 20, 'p95': 20})

    def test_idle_boundaries_and_clocks(self):
        rows = [row(10000, sequence=1, total_ms=3500)]
        for key in ('changes', 'previous_input', 'previous_read', 'idle_ms'):
            del rows[0]['cache_reuse'][key]
        for minute in (0, 2, 5, 10, 15, 30, 45, 60):
            rows.append(row(rows[-1]['ts'] + minute * 60000 + 1000, sequence=len(rows) + 1))
            rows[-1]['cache_reuse']['idle_ms'] = minute * 60000
        group, = report(*rows)['groups']
        self.assertEqual(group['counts'], {'requests': 9, 'first': 1, 'scored': 8})
        self.assertEqual([b['idle_minutes'] for b in group['bins']],
                         ['0-2', '2-5', '5-10', '10-15', '15-30', '30-45', '45-60', '60+'])
        first = group['bins'][0]
        self.assertEqual(first['idle_ms']['p50'], 0)
        self.assertEqual(first['send_to_send_ms']['p50'], 3500)
        self.assertEqual(first['total_ms']['p50'], 1000)
        self.assertEqual(gaps['percentiles'](range(1, 21)), {'n': 20, 'p50': 10, 'p95': 19})

    def test_explicit_zero_and_missing_timing(self):
        new = row(302999, sequence=2, usage={'input': 70, 'cache_read': 0, 'cache_write': 30}, ttft_ms=None)
        new['cache_reuse'].update(idle_ms=300000, previous_input=100, previous_read=90)
        stats, = report(row(2000), new)['groups'][0]['bins']
        self.assertEqual(stats['near_cold'], 1)
        self.assertEqual(stats['idle_minutes'], '5-10')
        self.assertEqual(stats['ttft_ms'], {'n': 0, 'p50': None, 'p95': None})
        self.assertEqual(stats['non_read_tokens_per_request'], 100)

    def test_invalid_endpoints_break_the_chain(self):
        for changes in ({'attempt': 2}, {'rollover': True}, {'compaction': True},
                        {'keepwarm': True}, {'usage': {}}, {'total_ms': -1},
                        {'cache_reuse': None}, {'usage': {'input': 5, 'cache_write': 0}}):
            with self.subTest(changes=changes):
                for group in report(row(2000), row(4000, **changes), row(6000))['groups']:
                    self.assertFalse(group['bins'])
        for bad in (False, None, -1, 0.0, '0', 2**64):
            new = row(4000)
            new['usage']['cache_read'] = bad
            self.assertFalse(report(row(2000), new)['groups'][0]['bins'])

    def test_terminal_and_evidence(self):
        for fields, reason in [({'terminal': t}, t) for t in ('retry', 'failed', 'dropped', 'canceled')] + [
                ({'status': 'unknown'}, 'unknown'), ({'status': 'invalid'}, 'invalid'),
                ({'failover': True}, 'failover'), ({'idle_ms': -1}, 'invalid_timing'),
                ({'previous_read': 5}, 'unmatched_previous'), ({'changes': {}}, 'unknown'),
                ({'changes': None}, 'unknown')]:
            with self.subTest(fields=fields):
                new = row(4000)
                new['cache_reuse'].update(fields)
                group, = report(row(2000), new, legacy=True)['groups']
                self.assertEqual(group['counts'][reason], 1)
                self.assertFalse(group['bins'])

    def test_no_strict_fallback(self):
        for key in ('idle_ms', 'previous_input', 'previous_read', 'changes', 'sequence', 'retried'):
            new = row(4000)
            del new['cache_reuse'][key]
            group, = report(row(2000), new, legacy=True)['groups']
            self.assertEqual(group['counts']['unknown'], 1, key)
            self.assertFalse(group['bins'])

    def test_missing_or_retried_predecessor_with_identical_totals(self):
        start = row(2000, sequence=1)
        resend = row(902000, sequence=2)  # hosted search fallback: fresh attempt 1
        resend['cache_reuse']['retried'] = True
        last = row(904000, sequence=3)
        retained, = report(start, resend, last)['groups']
        self.assertEqual(retained['counts']['retry'], 1)
        self.assertFalse(retained['bins'])
        dropped, = report(start, last)['groups']
        self.assertEqual(dropped['counts']['unmatched_previous'], 1)
        self.assertFalse(dropped['bins'])

    def test_changes_and_transitions(self):
        for key in (*gaps['CHANGES'], 'account'):
            new = row(4000)
            new['cache_reuse']['changes'][key] = True
            group, = report(row(2000), new)['groups']
            self.assertEqual(group['counts']['changed'], 1, key)
            self.assertFalse(group['bins'])
        switched = row(4000)
        switched['cache_reuse']['affinity'] = True
        for new in (row(4000, model='openai-codex/gpt-6-astra'), row(4000, rollover_window=2),
                    row(4000, session_id='different'), switched, row(2500)):
            for group in report(row(2000), new, row(6000))['groups']:
                self.assertFalse(group['bins'])

    def test_workers_do_not_share_a_parent_lane(self):
        def worker(ts, handle, runtime='worker1'):
            record = row(ts, worker=True, worker_handle=handle, runtime_session_id=runtime,
                         parent_session_id='parent', parent_runtime_session_id='parent-runtime')
            record['cache_reuse']['idle_ms'] = 2000
            return record
        data = report(worker(2000, 'a'), worker(4000, 'b'), worker(5000, 'a', 'worker2'),
                      row(6000), worker(7000, 'b'), worker(8000, None))
        workers, foreground = data['groups']
        self.assertEqual(workers['counts'], {'requests': 4, 'first': 3, 'scored': 1})
        self.assertEqual(workers['bins'][0]['idle_ms']['p50'], 2000)
        self.assertEqual(foreground['counts']['first'], 1)
        self.assertEqual(data['skipped']['unknown_role_or_handle'], 1)
        broken = report(worker(2000, 'x'), worker(3000, None), worker(4000, 'x'))
        self.assertFalse(broken['groups'][0]['bins'])

    def test_legacy_separate_opt_in_only(self):
        old = [row(t) for t in (2000, 4000, 6000, 8000)]
        for r in old:
            del r['cache_reuse']
        old[2]['context']['messages'] = 1
        del old[3]['runtime_session_id']
        self.assertFalse(report(*old)['groups'][0]['bins'])
        data = report(*old, row(10000), row(12000), legacy=True)
        self.assertIn('approximation', data['warning'])
        self.assertEqual(data['skipped']['no_runtime_id'], 1)
        approx, strict = data['groups']
        self.assertEqual((approx['mode'], strict['mode']), ('legacy', 'strict'))
        self.assertEqual(approx['counts']['changed'], 1)
        self.assertEqual(approx['counts']['scored'], 1)
        self.assertEqual(strict['counts']['scored'], 1)

    def test_size_bands_do_not_change_pairing(self):
        rows = [row(t) for t in (2000, 4000, 6000)]
        rows[1]['usage']['input'] = 31910
        rows[2]['usage']['input'] = 127910
        rows[2]['cache_reuse']['previous_input'] = 32000
        groups = gaps['report'](map(json.dumps, rows), size_bands=True)['groups']
        self.assertEqual([g['prompt_tokens'] for g in groups], ['<32k', '32k-128k', '128k+'])
        self.assertEqual(sum(len(g['bins']) for g in groups), 2)

    def test_cli_error_does_not_echo_path(self):
        for path in (str(SCRIPT / 'private-canary.jsonl'), '--private-canary'):
            result = subprocess.run([sys.executable, '-ISB', str(SCRIPT), '-', path],
                                    input=b'', capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(result.stdout)
            self.assertTrue(result.stderr)
            self.assertNotIn(b'private-canary', result.stderr)
            self.assertNotIn(b'Traceback', result.stderr)

    def test_cli_aggregates_only(self):
        data = row(2000, model='private/secret', request_id='private', worker=True,
                   worker_agent='private', worker_handle='private', trace_request_id='private')
        result = subprocess.run([sys.executable, '-ISB', str(SCRIPT), '-'], capture_output=True,
                                input=b'private invalid\n[]\n' + json.dumps(data).encode(), check=True)
        self.assertNotIn(b'private', result.stdout + result.stderr)
        self.assertNotIn(b'secret', result.stdout)
        self.assertEqual(json.loads(result.stdout)['skipped']['malformed'], 2)


if __name__ == '__main__':
    unittest.main()
