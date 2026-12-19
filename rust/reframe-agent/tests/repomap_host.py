"""Offline Windows package smoke: python -I -B repomap_host.py HOST NEW_FIXTURE_DIR.

Use a trusted CI host and an absent disposable directory under the pipeline gate.
No live profiles, provider turns or blanket approvals. Requires Git for Windows.
"""
import _winapi
import ctypes
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import uuid


def fixture(root):
    root.mkdir()
    state = root / 'ptyhost'
    state.mkdir()
    key = secrets.token_hex(32)
    (state / 'token').write_text(key, encoding='ascii')
    env = {k: v for k, v in os.environ.items() if k.upper() in {
        'WINDIR', 'SYSTEMROOT', 'TEMP', 'TMP', 'PATH', 'SYSTEMDRIVE', 'PROGRAMFILES'}}
    env.update(USERPROFILE=str(root), HOME=str(root), LOCALAPPDATA=str(root),
               REFRAME_PTYHOST_DIR=str(state), REFRAME_PTYHOST_VERSION='map-smoke',
               REFRAME_AGENT_CONFIG=str(root / 'config.json'))
    subprocess.run(['git', 'init', '--quiet', '--template='], cwd=root, env=env, check=True)
    for path, text in {
        '.gitignore': 'ignored.ts\n',
        'ignored.ts': 'export function IGNORE_ME() {}',
        'entry.ts': 'export function run() { return Core(); }',
        'core.ts': 'export function Core() { return 7; }',
        'focus.rs': 'pub fn Orbit() {}',
        'many.py': ''.join(f'def example_{i}(): pass\n' for i in range(340)),
    }.items():
        (root / path).write_text(text, encoding='ascii')
    subprocess.run(['git', 'add', 'core.ts'], cwd=root, env=env, check=True)
    return state, key, env


def check(pipe, key, root):
    params = dict(sessionId=str(uuid.uuid4()), conversation=str(uuid.uuid4()), instance=1,
                  profile=str(root), cwd=str(root), provider='chatgpt', model='gpt-6.2-sol')

    def send(**message):
        pipe.write((json.dumps(message) + '\n').encode())

    def receive():
        return json.loads(pipe.readline(1048576))

    def service(i, method, **extra):
        send(type='svc', id=i, service='agent', method=method, params={**params, **extra})

    def hook(command):
        return [dict(matcher='RepoMap', hooks=[dict(type='command', command=command)])]

    def events():
        return [json.loads(line) for line in (root / 'events.jsonl').read_bytes().splitlines()]

    def local(i, suffix='', denied='', block=None, veto=False):
        pre = 'cat >> events.jsonl'
        if veto:
            pre += ''' && printf '%s' '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny"}}' '''
        config = {'hooks': {'PreToolUse': hook(pre), 'PostToolUse': hook('cat >> events.jsonl'),
                            'PermissionDenied': hook('cat >> events.jsonl')}}
        if block:
            config['permissions'] = {'deny': [block]}
        (root / 'config.json').write_text(json.dumps(config), encoding='ascii')
        options = dict(max_tokens=8192, focus_files=[], focus_symbols=['Orbit'])
        if suffix:
            options[suffix[3:]] = True
        before = len(events()) if (root / 'events.jsonl').exists() else 0
        service(i, 'submit', text='/repomap --tokens=8192 --focus-symbols Orbit' + suffix)
        pending = {i}
        prompts = 0
        done = None
        while pending or done is None:
            msg = receive()
            if msg['type'] == 'svc-result':
                assert msg['ok'], (i, msg.get('error'))
                pending.remove(msg['id'])
            if msg['type'] != 'agent':
                continue
            assert msg['instance'] == 1 and msg['sessionId'] == params['sessionId']
            data = msg['data']
            if data['kind'] == 'approve':
                if prompts == 0:
                    assert data['name'] == 'Enable MCP and hook commands for this session worker'
                    assert data['input']['configuration'] == config
                else:
                    assert not denied and prompts == 1 and data['name'] == 'RepoMap' and data['input'] == options
                prompts += 1
                service(i + prompts, 'answer', token=data['token'], approved=True)
                pending.add(i + prompts)
            elif data['kind'] == 'done':
                done = data
            else:
                assert data['kind'] == 'status'
        assert prompts == (1 if denied else 2), (i, prompts, done.get('error'))
        records = events()[before:]
        expected = [] if block else ['PreToolUse']
        expected.append('PermissionDenied' if denied else 'PostToolUse')
        assert [e['hook_event_name'] for e in records] == expected
        assert len({e['tool_use_id'] for e in records}) == 1
        assert all(e['tool_name'] == 'RepoMap' and e['tool_input'] == options for e in records)
        if denied:
            assert denied in done['error'] and denied in records[-1]['reason'] and not done.get('local')
            return ''
        assert not done.get('error') and done['local'] == records[-1]['tool_response']
        return done['local']

    send(type='hello', protocol=1, token=key)
    assert receive()['type'] == 'welcome'
    try:
        service(1, 'open')
        reply = receive()
        assert reply['type'] == 'svc-result' and reply['id'] == 1 and reply['ok']
        first = local(10)
        assert len(first) > 6000 and '4 files ranked (4 total)' in first and 'false\n\nfocus.rs:' in first
        assert 'IGNORE_ME' not in first and all(s in first for s in ('core.ts:', 'entry.ts:', 'example_339', 'pub fn Orbit'))
        print('PASS tracked, untracked, ignored, symbol focus, hook/pipe output identical:', len(first), flush=True)
        assert 'Cache hit: true' in local(20)
        (root / 'focus.rs').write_text('pub fn Comet() {}', encoding='ascii')
        changed = local(30)
        assert 'Cache hit: false' in changed and 'pub fn Comet' in changed and 'Orbit' not in changed
        assert 'Cached entries: 2' in local(40, ' --stats')
        assert 'Cache invalidated and rebuilt.' in local(50, ' --invalidate')
        assert 'Cached entries: 1' in local(60, ' --stats')
        print('PASS cross-turn hit, same-size replacement, stats and explicit invalidation', flush=True)
        local(70, denied='denied by PreToolUse hook', veto=True)
        for i, tool in enumerate(('Read', 'Glob', 'Grep', 'RepoMap'), 8):
            local(i * 10, denied='denied by permission policy', block=tool)
        print('PASS hook veto and four static denials before tool prompt; PermissionDenied matched', flush=True)
    finally:
        send(type='shutdown')


def main(host, root):
    if not __debug__ or not host.is_absolute() or not root.is_absolute():
        raise ValueError('Require assertions and absolute paths')
    state, key, env = fixture(root)
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.FindFirstChangeNotificationW.restype = ctypes.c_void_p
    h = ctypes.c_void_p(kernel.FindFirstChangeNotificationW(str(state), 1, 19))
    proc = subprocess.Popen([host], cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
    try:
        while not (state / 'hosts' / f'{proc.pid}.json').exists():
            assert kernel.WaitForSingleObject(h, 10000) == 0 and kernel.FindNextChangeNotification(h)
        prefix = hashlib.sha256(str(state).lower().encode()).hexdigest()[:16]
        name = rf'\\.\pipe\reframe-ptyhost-{prefix}-{proc.pid}'
        _winapi.WaitNamedPipe(name, 10000)
        with open(name, 'r+b', buffering=0) as pipe:
            check(pipe, key, root)
    finally:
        kernel.FindCloseChangeNotification(h)
        assert proc.wait(timeout=30) == 0


if __name__ == '__main__':
    main(*map(Path, sys.argv[1:]))
