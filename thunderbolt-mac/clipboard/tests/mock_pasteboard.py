#!/usr/bin/env python3
"""Private files implement the test pasteboard. No AppKit or Quartz access."""
import json
import os
import shutil
import sys
import time
from pathlib import Path

root = Path(__file__).resolve().parent
board = root / 'info.json'
op = sys.argv[1]


def info():
    return json.loads(board.read_text())


def emit(value):
    print(json.dumps(value), flush=True)


if op == 'watch':
    last = None
    while board.exists() and os.getppid() != 1:
        current = info()
        if current['revision'] != last:
            emit(current)
            last = current['revision']
        time.sleep(.015)
elif op == 'info':
    emit(info())
elif op == 'held':
    emit([])
elif op == 'progress':
    while os.getppid() != 1:
        time.sleep(.1)
elif op == 'export':
    stage = Path(sys.argv[2]); revision = int(sys.argv[3])
    if info()['revision'] != revision:
        sys.exit(1)
    manifest = json.loads((root / 'source.json').read_text())
    for idx, item in enumerate(manifest['items']):
        if 'file' not in item:
            shutil.copytree(root / str(idx), stage / str(idx))
    (stage / 'export.json').write_text(json.dumps(manifest))
elif op == 'promote':
    stage = Path(sys.argv[2]); current = info()
    if not current['owned'] or current['revision'] != int(sys.argv[3]):
        sys.exit(1)
    items = json.loads((stage / 'import.json').read_text())['items']
    (root/'received.json').write_text(json.dumps({'rich':{},'files':[str(stage/str(i)/row['file']) for i,row in enumerate(items)]}))
    current['revision'] += 1
    tmp=root/'promote-tmp';tmp.write_text(json.dumps(current));tmp.replace(board);emit(current)
elif op in ('import','import-portal'):
    stage = Path(sys.argv[2]); current = info()
    if current['revision'] != int(sys.argv[3]) or current['target'] != sys.argv[4]:
        sys.exit(1)
    manifest = json.loads((stage / 'import.json').read_text()) if op=='import' else {'items':[]}
    rich = {}; files = [] if op=='import' else json.loads((stage/'portal.json').read_text())
    for idx, item in enumerate(manifest['items']):
        if item.get('file'):
            files.append(str(stage / str(idx) / item['file']))
        else:
            for j, kind in enumerate(item['types']):
                rich[kind] = (stage / str(idx) / ('r'+str(j))).read_bytes().hex()
    (root / 'ready').touch()
    if (root / 'hold').exists():
        while (root / 'hold').exists() and (stage / 'active').exists():
            time.sleep(.01)
    print('ready', flush=True)
    if sys.stdin.readline().strip() != 'commit' or not (stage / 'active').exists() or (stage / 'cancel').exists():
        sys.exit(1)
    current = info()
    if current['revision'] != int(sys.argv[3]) or current['target'] != sys.argv[4]:
        sys.exit(1)
    (root / 'received.json').write_text(json.dumps(dict(rich=rich,files=files)))
    current.update(revision=current['revision']+1, owned=True)
    tmp = root / 'import-tmp'; tmp.write_text(json.dumps(current)); tmp.replace(board)
    emit(current)
