#!/usr/bin/env python3
"""Summarize Synaps API JSONL by idle gap, offline. Only aggregate JSON is emitted."""

import argparse
import json
import re
import sys
from bisect import bisect_right
from collections import Counter, defaultdict


MINUTES = (0, 2, 5, 10, 15, 30, 45, 60)
BANDS = ('0-2', '2-5', '5-10', '10-15', '15-30', '30-45', '45-60', '60+')
CHANGES = ('route', 'model', 'system', 'tools', 'settings', 'history', 'affinity')
LEGACY_WARNING = ('Legacy approximation: cache reads may be default zeros, streams '
                  'may be partial and matching context sizes do not prove prefix equality.')


def uint(value):
    return type(value) is int and 0 <= value < 2**64


def tokens(row):
    usage = row.get('usage')
    if isinstance(usage, dict):
        parts = [usage.get(k) for k in ('input', 'cache_read', 'cache_write')]
        if all(map(uint, parts)) and 0 < sum(parts) < 2**64:
            return sum(parts), parts[1]
    return None


def percentiles(values):
    values = sorted(values)
    n = len(values)
    return {'n': n, 'p50': values[(50 * n - 1) // 100] if n else None,
            'p95': values[(95 * n - 1) // 100] if n else None}


def summarize(samples):
    n = len(samples)
    prompt, read, first, idle, sends, duration = zip(*samples)
    cold = sum(10 * r < p for p, r in zip(prompt, read))
    return {'n': n, 'near_cold': cold, 'near_cold_fraction': cold / n,
            'weighted_read_share': sum(read) / sum(prompt),
            'non_read_tokens_per_request': (sum(prompt) - sum(read)) / n,
            'ttft_ms': percentiles(t for t in first if t is not None),
            'idle_ms': percentiles(idle), 'send_to_send_ms': percentiles(sends),
            'total_ms': percentiles(duration)}


def exclusion(row, reuse, legacy):
    """Reject unusable endpoints, not just unusable current requests."""
    if row.get('keepwarm', False) is not False or row.get('compaction', False) is not False:
        return 'maintenance'
    if 'cache_reuse' in row:
        terminal = reuse.get('terminal')
        if terminal in ('failed', 'retry', 'canceled', 'dropped'):
            return terminal
        if terminal != 'completed' or type(reuse.get('affinity')) is not bool:
            return 'unknown'
        if reuse.get('retried') is not False:
            return 'retry' if reuse.get('retried') is True else 'unknown'
        if not uint(reuse.get('sequence')):
            return 'unknown'
        if reuse.get('failover') is not False:
            return 'failover' if reuse.get('failover') is True else 'unknown'
        if reuse.get('status') != 'reported':
            return 'invalid' if reuse.get('status') == 'invalid' else 'unknown'
    elif not legacy:
        return 'legacy_unscored'
    if not uint(row.get('attempt')) or not row['attempt']:
        return 'unknown'
    if row['attempt'] != 1 or row.get('refusal_retries_used', 0) != 0:
        return 'retry'
    if row.get('rollover', False) is not False:
        return 'rollover'
    window = row.get('rollover_window', 1)
    if not uint(window) or not window or not tokens(row):
        return 'invalid'
    if not uint(row.get('total_ms')) or row['total_ms'] > row['ts']:
        return 'invalid_timing'
    return None


def compare(row, reuse, previous):
    if any(row.get(k) != previous.get(k) for k in
           ('session_id', 'model', 'rollover_window', 'thinking', 'effort')):
        return 'changed'
    old, new = previous.get('context'), row.get('context')
    if 'cache_reuse' not in row or (old is not None and new is not None):
        for context in (old, new):
            if not isinstance(context, dict) or not all(
                    uint(context.get(k)) for k in ('messages', 'tools', 'system_bytes')):
                return 'unknown'
        if (old['tools'] != new['tools'] or old['system_bytes'] != new['system_bytes']
                or new['messages'] < old['messages']):
            return 'changed'
    if 'cache_reuse' not in row:
        return None
    # Equal token totals don't prove adjacency when the bounded writer drops rows.
    if reuse['sequence'] != previous['cache_reuse']['sequence'] + 1:
        return 'unmatched_previous'
    if reuse['affinity'] != previous['cache_reuse']['affinity']:
        return 'changed'
    changes = reuse.get('changes')
    if not isinstance(changes, dict):
        return 'unknown'
    if any(flag is True for flag in changes.values()):
        return 'changed'
    if not changes.keys() >= set(CHANGES) or any(flag is not False for flag in changes.values()):
        return 'unknown'
    for field, expected in zip(('previous_input', 'previous_read'), tokens(previous)):
        value = reuse.get(field)
        if value is None:
            return 'unknown'
        if not uint(value) or value != expected:
            return 'unmatched_previous'
    return None


# Only public route labels. Keep custom deployments distinct without printing them.
PUBLIC_MODEL = re.compile(
    r'(?:xai-auth|xai)/grok-(?:latest|4\.[0-9](?:-latest)?)|'
    r'openai-codex/gpt-[56](?:\.[0-9])?-(?:astra|sol|luna|terra|codex)|'
    r'muse/muse-wonder-1\.0|(?:anthropic/)?claude-(?:haiku|sonnet|opus|fable)-[45](?:-[0-9])?')


def labels(model, aliases):
    provider, sep, name = model.partition('/')
    if PUBLIC_MODEL.fullmatch(model):
        return (provider, name) if sep else ('anthropic', model)
    if not sep:
        provider = 'unqualified'
    elif provider not in ('xai-auth', 'xai', 'openai-codex', 'muse', 'anthropic', 'local'):
        provider = aliases.setdefault(('provider', provider), f'provider-{len(aliases) + 1}')
    return provider, aliases.setdefault(('model', model), f'model-{len(aliases) + 1}')


def report(lines, legacy=False, size_bands=False):
    skipped, previous, aliases = Counter(), {}, {}
    counts = defaultdict(Counter)
    bins = defaultdict(lambda: defaultdict(list))
    for line in lines:
        try:
            row = json.loads(line)
        except (ValueError, RecursionError):
            row = None
        if not isinstance(row, dict) or not uint(row.get('ts')):
            skipped['malformed'] += 1
            previous.clear()  # An unplaceable request could interrupt any pair.
            continue
        runtime = row.get('runtime_session_id')
        if not isinstance(runtime, str) or not runtime.strip():
            skipped['no_runtime_id'] += 1
            continue
        worker = row.get('worker', False)
        handle = row.get('worker_handle')
        if type(worker) is not bool or (worker and not (isinstance(handle, str) and handle.strip())):
            skipped['unknown_role_or_handle'] += 1
            for key in previous:
                if key[0] == runtime:
                    previous[key] = None
            continue
        lane = (runtime, handle if worker else None)
        model = row.get('model')
        if not isinstance(model, str) or not model.strip():
            skipped['no_model'] += 1
            previous[lane] = None
            continue
        reuse = row.get('cache_reuse')
        if not isinstance(reuse, dict):
            reuse = {}
        arm = reuse.get('affinity')
        mode = 'strict' if 'cache_reuse' in row else 'legacy'
        group = (*labels(model, aliases), 'worker' if worker else 'foreground',
                 arm if type(arm) is bool else None, mode)
        if size_bands:
            usage = tokens(row)
            size = None if not usage else ('<32k', '32k-128k', '128k+')[
                bisect_right((32000, 128000), usage[0])]
            group += (size,)
        tally = counts[group]
        tally['requests'] += 1
        # Never skip over a failed attempt, maintenance request or lane transition.
        is_first = lane not in previous
        prior = previous.get(lane)
        reason = exclusion(row, reuse, legacy)
        previous[lane] = None if reason else row
        if reason is None:
            if not prior or ('cache_reuse' in prior) != ('cache_reuse' in row):
                reason = 'first' if is_first else 'no_baseline'
            else:
                reason = compare(row, reuse, prior)
        if reason:
            tally[reason] += 1
            continue
        gap = row['ts'] - row['total_ms'] - prior['ts']
        idle = reuse.get('idle_ms') if mode == 'strict' else gap
        if idle is None:
            tally['unknown'] += 1
            continue
        if gap < 0 or not uint(idle):
            tally['invalid_timing'] += 1
            previous[lane] = None
            continue
        first = row.get('ttft_ms')
        if not uint(first) or not 0 < first <= row['total_ms']:
            first = None
        band = bisect_right(MINUTES, idle // 60000) - 1
        bins[group][band].append((*tokens(row), first, idle, gap + prior['total_ms'], row['total_ms']))
        tally['scored'] += 1

    groups = []
    for key, tally in counts.items():
        intervals = [{'idle_minutes': BANDS[i], **summarize(samples)}
                     for i, samples in sorted(bins[key].items())]
        group = dict(zip(('provider', 'model', 'role', 'affinity', 'mode', 'prompt_tokens'), key))
        groups.append(dict(group, counts=tally, bins=intervals))
    result = {'skipped': skipped, 'groups': groups}
    if legacy:
        result['warning'] = LEGACY_WARNING
    return result


def read_lines(paths):
    for path in paths:
        if path == '-':
            yield from sys.stdin.buffer
        else:
            with open(path, 'rb') as source:
                yield from source


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False,
        epilog='Example: python3 scripts/cache-gaps.py api-log.jsonl.1 api-log.jsonl')
    parser.add_argument('logs', nargs='+', help='API logs oldest first, or - for stdin')
    parser.add_argument('--size-bands', action='store_true',
                        help='split by prompt tokens: <32k, 32k to <128k, 128k+')
    parser.add_argument('--approximate-legacy', action='store_true',
                        help='also estimate rows without cache_reuse in separate groups. ' + LEGACY_WARNING)
    args, extras = parser.parse_known_args()
    if extras:
        parser.error('Unknown option. See --help or use -- before paths starting with a dash.')
    try:
        result = report(read_lines(args.logs), args.approximate_legacy, args.size_bands)
    except OSError:
        sys.exit('Cannot read input. Check each log path and permissions or use - for stdin.')
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
