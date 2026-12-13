#!/usr/bin/env python3
"""Exercise public task-scoped packs and their durable replay, without SQL edits.

Every mutation goes through ee. Command logs and isolated stores are retained on
failure. Optional model downloads and ambient EE configuration are disabled.
"""
from __future__ import annotations
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit('usage: pack_task_paths_cli.py /absolute/path/to/ee')
    binary = Path(sys.argv[1]).resolve(strict=True)
    root = Path(tempfile.mkdtemp(prefix='ee-task-pack-')).resolve()
    workspace = root / 'workspace'
    workspace.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith('EE_')}
    env.update(EE_EMBED_DOWNLOAD='off', NO_COLOR='1', HOME=str(root), XDG_STATE_HOME=str(root/'state'),
               XDG_DATA_HOME=str(root/'data'),
               XDG_CONFIG_HOME=str(root/'config'), XDG_CACHE_HOME=str(root/'cache'))
    logfile = root/'commands.jsonl'
    digest = hashlib.sha256()
    with binary.open('rb') as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b''):
            digest.update(chunk)
    print(f'Task pack command log: {logfile}', flush=True)

    def execute(*args: str, ok: bool = True, frames: bool = False):
        cmd = [str(binary), '--workspace', str(workspace), '--json', *args]
        start = time.monotonic_ns()
        out = subprocess.run(cmd, cwd=root, env=env, text=True, capture_output=True,
                             timeout=240, check=False)
        event = dict(command=cmd, exitCode=out.returncode, stdout=out.stdout, stderr=out.stderr,
                     binarySha256=digest.hexdigest(), durationMs=(time.monotonic_ns() - start) // 1_000_000)
        with logfile.open('a') as log:
            log.write(json.dumps(event)+'\n')
        assert (out.returncode == 0) == ok, event
        if not ok:
            return event
        values = [json.loads(line) for line in out.stdout.splitlines() if line.strip()]
        if frames:
            return values
        assert len(values) == 1 and values[0].get('success') is True, event
        return values[0]['data']

    execute('init')
    rules = [
        ('directory', 'src/payments', 'outboxpathcanary DirGuidance: preserve the transactional outbox during invoice delivery.'),
        ('file_pattern', 'tests/*.rs', 'outboxpathcanary TestGuidance: use a deterministic test clock for expiry checks.'),
        ('workspace', None, 'outboxpathcanary GeneralGuidance: retain source provenance when publishing changes.'),
    ]
    for i, (scope, pattern, body) in enumerate(rules):
        saved = execute('remember', f'Independent source observation number {i} about engineering decisions.',
                        '--kind', 'fact', '--level', 'semantic', '--source', f'manual://scope-source-{i}')
        source = saved.get('memoryId') or saved.get('memory_id')
        assert source, saved
        flags = ['--scope-pattern', pattern] if pattern else []
        added = execute('rule', 'add', body, '--scope', scope, *flags, '--maturity', 'validated',
                        '--source-memory', source, '--confidence', '0.95', '--utility', '0.9')
        # DIAGNOSTIC, not an assertion (bd-scoped-pack-selection-red-9-days-gli6r).
        #
        # When an assertion below fails it dumps the pack, whose degraded[] and skipped[] name
        # rule and memory IDs and nothing else. With three rules in play there is then no way to
        # tell WHICH guidance a rejected id belongs to, so a reader cannot distinguish "the
        # directory rule was wrongly excluded" from "the file_pattern rule was correctly excluded
        # and the directory rule never became a candidate". Those have opposite causes and the
        # ambiguity is what left this lane undiagnosed for nine days.
        #
        # Deliberately prints and never asserts: a missing id must not convert a diagnosable
        # failure into a different failure.
        marker = body.split()[1].rstrip(':')
        rule_id = added.get('ruleId') or added.get('rule_id') if isinstance(added, dict) else None
        print(f'IDENTITY: marker={marker} scope={scope} pattern={pattern} '
              f'rule={rule_id} memory={source}', flush=True)
    execute('index', 'rebuild')
    query = 'outboxpathcanary'
    flags = ['--source-mode', 'lexical_only', '--strict-source-mode', '--speed', 'instant',
             '--max-tokens', '6000', '--candidate-pool', '32', '--relevance-floor', '0',
             '--pack-profile', 'verbose', '--no-lod', '--as-of', '2030-01-01T00:00:00Z']

    def pack(paths: list[str], persist: bool = False):
        targets = [part for path in paths for part in ['--task-path', path]]
        data = execute('pack', query, *flags, *targets, *([] if persist else ['--read-only']))
        if persist:
            assert re.fullmatch(r'pack_[0-7][0-9A-HJKMNP-TV-Z]{25}', data['ledgerPackId'])
        else:
            assert 'ledgerPackId' not in data
        return data

    def selected(data):
        return json.dumps(data['pack']['items'])

    none = pack([])
    assert 'taskPaths' not in none['request'], none['request']
    assert 'DirGuidance' not in selected(none) and 'TestGuidance' not in selected(none), none
    assert 'GeneralGuidance' in selected(none), none
    directory = pack(['src/payments/invoice.rs'])
    assert directory['request']['taskPaths'] == ['src/payments/invoice.rs'], directory
    assert 'DirGuidance' in selected(directory) and 'TestGuidance' not in selected(directory), directory
    other = pack(['src/payments-other/invoice.rs'])
    assert 'DirGuidance' not in selected(other), other
    tests = pack(['tests/expiry.rs'])
    assert 'TestGuidance' in selected(tests) and 'DirGuidance' not in selected(tests), tests
    paths = ['src/payments/invoice.rs', 'tests/expiry.rs']
    both = pack(paths)
    assert 'DirGuidance' in selected(both) and 'TestGuidance' in selected(both), both
    for marker, scope in [('DirGuidance', 'directory "src/payments"'), ('TestGuidance', 'file_pattern "tests/*.rs"')]:
        item = next(item for item in both['pack']['items'] if marker in item.get('content', ''))
        assert 'Rule scope: ' + scope in item['why'], item
        assert 'only to matching task targets' in item['why'], item
    reordered = pack(['tests/expiry.rs', './src/payments/invoice.rs', 'tests/expiry.rs'])
    assert reordered['request']['taskPaths'] == paths, reordered
    assert both['pack']['hash'] == reordered['pack']['hash'], (both, reordered)
    equivalent_selection = pack(['src/payments/other.rs'])
    assert 'DirGuidance' in selected(equivalent_selection), equivalent_selection
    assert directory['pack']['hash'] != equivalent_selection['pack']['hash'], 'Task identity must bind even identical selected guidance'

    for bad in ['../private-root/file.rs', '/private-root/file.rs', 'src/*.rs', 'src/../outside.rs']:
        failure = execute('pack', query, *flags, '--task-path', bad, '--read-only', ok=False)
        assert 'private-root' not in failure['stdout'], failure
    outside = root/'outside'
    outside.mkdir()
    (workspace/'escape').symlink_to(outside, target_is_directory=True)
    execute('pack', query, *flags, '--task-path', 'escape/file.rs', '--read-only', ok=False)

    persisted = pack(paths, persist=True)
    assert persisted['request']['taskPaths'] == paths
    pack_id = persisted['ledgerPackId']
    replay = execute('pack', 'replay', pack_id)
    assert replay['pack']['id'] == pack_id and replay['pack']['packHash'] == persisted['pack']['hash']
    assert replay['replay']['status'] == 'available', replay
    def rule_selection(items, id_key):
        assert items and all(item['entityKind'] == 'rule' and 'memoryId' not in item for item in items)
        return [(item['rank'], item[id_key], item['entityRevision'], item['section']) for item in items]

    assert rule_selection(persisted['pack']['items'], 'ruleId') == rule_selection(
        replay['replay']['selectedItems'], 'entityId')
    records = replay['replay']['ledger']['request']['taskPaths']
    assert [record['text'] for record in records] == paths, replay
    assert all(not record['redacted'] and record['hash'].startswith('blake3:') for record in records)
    shown = execute('context-show', pack_id)
    assert shown['pack']['taskPaths'] == records, shown

    # Same query and matching guidance, but a different literal task scope.
    other_paths = ['src/payments/other.rs', 'tests/expiry.rs']
    different_scope = pack(other_paths, persist=True)
    assert different_scope['pack']['hash'] != persisted['pack']['hash']
    other_id = different_scope['ledgerPackId']
    assert other_id != pack_id
    diff = execute('pack', 'diff', pack_id, other_id)
    assert diff['packA']['id'] == pack_id and diff['packB']['id'] == other_id
    compared = diff['diff']
    assert compared['summary']['replayable'] is True and compared['summary']['hashMatch'] is False, compared
    assert 'task_paths_changed' in compared['likelyCauses'], compared
    assert 'memory_or_index_state_changed' not in compared['likelyCauses'], compared
    identical = execute('pack', 'diff', pack_id, pack_id)['diff']
    assert identical['summary']['hashMatch'] is True and identical['likelyCauses'] == ['no_change'], identical

    for options in [('--read-only',), ()]:
        stream = execute('pack', query, *flags, '--task-path', paths[0], '--stream', *options, frames=True)
        header, *items, trailer = stream
        assert header['kind'] == 'header' and header['taskPaths'] == [paths[0]]
        assert all(frame['packId'] == header['packId'] for frame in stream)
        assert items and all(frame['kind'] == 'item' for frame in items)
        assert trailer['kind'] == 'trailer' and trailer['totalItems'] == len(items)
        assert all('ledgerPackId' not in frame for frame in stream[:-1])
        if options:
            assert 'ledgerPackId' not in trailer
            continue
        receipt = trailer['ledgerPackId']
        assert receipt not in (pack_id, other_id)
        saved = execute('pack', 'replay', receipt)
        assert saved['pack']['id'] == receipt and saved['pack']['packHash'] == trailer['packHash']
        selection = saved['replay']['selectedItems']
        assert rule_selection(items, 'ruleId') == rule_selection(selection, 'entityId')
        assert rule_selection(items, 'ruleId') == rule_selection(directory['pack']['items'], 'ruleId')
        assert all(item['why'] and item['provenance'] for item in items)
    assert execute('pack', 'replay', pack_id)['replay']['ledger'] == replay['replay']['ledger']
    print('PASS: literal task scopes, canonical hashes, rejection, durable replay and stream targets', flush=True)


if __name__ == '__main__':
    main()
