"""Synthetic Windows stdio LSP peer. Test only; no provider or network."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

trace = Path(sys.argv[1])
mode = sys.argv[2] if len(sys.argv) > 2 else 'normal'
reader, writer = sys.stdin.buffer, sys.stdout.buffer


def record(event):
    with trace.open('ab') as log:
        log.write(json.dumps(dict(pid=os.getpid(), event=event)).encode() + b'\n')


def receive():
    header = reader.readline(1024)
    if not header:
        sys.exit(0)
    assert header.startswith(b'Content-Length: ') and reader.readline(3) == b'\r\n'
    length = int(header.split(b':')[1])
    assert 0 < length <= 16 * 1024 * 1024
    message = json.loads(reader.read(length))
    record(message)
    return message


def send(**fields):
    data = json.dumps(dict(jsonrpc='2.0', **fields)).encode()
    writer.write(b'Content-Length: %d\r\n\r\n' % len(data) + data)
    writer.flush()


def holder():
    # Explicit standard handles keep both pipes open after the root process exits.
    child = subprocess.Popen([sys.executable, '-I', '-B', '-c', 'import time; time.sleep(60)'],
                             stdin=reader, stdout=writer, stderr=subprocess.DEVNULL)
    record(dict(method='fixture/descendant', childPid=child.pid))


span = dict(start=dict(line=1, character=2), end=dict(line=1, character=7))


def publish(uri, text, version=None):
    issue = dict(range=span, message=text, severity=2, source='unit', code='W42')
    params = dict(uri=uri, diagnostics=[issue])
    if version is not None:
        params['version'] = version
    send(method='textDocument/publishDiagnostics', params=params)


uri = ''
location: dict = {}
item: dict = {}
held = late = first = None
changed = False
while True:
    message = receive()
    method = message['method']
    params = message.get('params')
    request = message.get('id')
    result = None
    if method == 'initialize':
        if mode == 'crash':
            sys.exit(11)
        if mode == 'mute':
            continue
        send(id='config', method='workspace/configuration', params=dict(items=[dict(section='a'), dict(section='b')]))
        config = receive()
        assert config['id'] == 'config' and config['result'] == [None, None]
        result = dict(capabilities=dict(positionEncoding='utf-16', textDocumentSync=1, hoverProvider=True))
    elif method == 'initialized':
        if mode == 'blocked':
            holder()
            time.sleep(60)
        continue
    elif method == 'textDocument/didOpen':
        uri = params['textDocument']['uri']
        first = first or uri
        location = dict(uri=uri, range=span)
        item = dict(name='Orbit', kind=12, selectionRange=span, data=dict(key=42), **location)
        publish(uri, 'Fixture issue', 1)
        continue
    elif method in ('textDocument/didChange', 'textDocument/didClose'):
        if method.endswith('Change'):
            if mode == 'holdcalls':
                item['data']['key'] = 43
            if mode == 'late':
                doc = params['textDocument']
                publish(doc['uri'], 'New issue', doc['version'])
        elif mode == 'stubborn':
            continue
        elif late is not None:
            send(id=late, result=dict(contents='other file'))
            late = None
        if held is not None:
            send(id=held, result=dict(contents='stale'))
            held = None
        continue
    elif method == 'textDocument/didSave':
        continue
    elif method == 'textDocument/definition':
        result = dict(targetUri=uri, targetRange=span, targetSelectionRange=span)
    elif method == 'textDocument/implementation':
        result = location
    elif method == 'textDocument/references':
        result = [location, dict(uri='file:///z:/outside/denied.rs', range=span)]
    elif method == 'textDocument/hover':
        if mode == 'late':
            publish(first, 'Old issue')
        if mode in ('orphan', 'stubborn'):
            holder()
            if mode == 'stubborn':
                continue
            send(id=request, result=dict(contents='last words'))
            time.sleep(0.7)
            sys.exit(12)
        if mode == 'stall' and not changed:
            if held is None:
                held = request
                continue
            late, changed = request, True
            release = Path(str(trace) + '.release')
            while not release.exists():
                time.sleep(0.02)
            continue
        if mode == 'hold' and not changed:
            held, changed = request, True
            continue
        if mode == 'modified' and not changed:
            changed = True
            send(id=request, error=dict(code=-32801, message='modified'))
            continue
        result = dict(contents=dict(kind='plaintext', value='fresh Orbit'), range=span)
    elif method == 'textDocument/documentSymbol':
        result = [item]
    elif method == 'workspace/symbol':
        result = [dict(name='Orbit', kind=12, location=location)]
    elif method == 'textDocument/prepareCallHierarchy':
        result = None if mode == 'noitem' else [item]
    elif method in ('callHierarchy/incomingCalls', 'callHierarchy/outgoingCalls'):
        if mode == 'holdcalls':
            assert params['item']['data'] == item['data']
            if not changed:
                held, changed = request, True
                continue
        if mode != 'nocalls':
            result = [{'from' if method.endswith('incomingCalls') else 'to': item, 'fromRanges': [span]}]
    elif method == 'shutdown':
        if mode == 'stubborn':
            time.sleep(60)
    elif method == 'exit':
        break
    else:
        raise AssertionError(method)
    send(id=request, result=result)
