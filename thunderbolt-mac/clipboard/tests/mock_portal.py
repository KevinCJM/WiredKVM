#!/usr/bin/env python3
"""No mount or network. Exercise engine scheduling against the portal IPC contract."""
from pathlib import Path
import sys
import json

spool = Path(sys.argv[1]); root = Path(__file__).resolve().parent
mount = root/'isolated-mount'

def event(kind, **fields):
    print(json.dumps(dict(event=kind, **fields)), flush=True)

if (root/'deny').exists():
    event('unavailable');sys.exit()
if (root/'stall').exists():
    import time
    while (root/'stall').exists(): time.sleep(.03)
event('ready',mount=str(mount))
for line in sys.stdin:
    msg = json.loads(line); token = msg['id']; cmd = msg['op']
    if cmd == 'offer':
        (root/'offer').write_text(token)
        (root/'source_stage').write_text(str(spool/msg['stage']))
        event('offered',id=token,paths=[str(mount/token/f['relative']) for f in msg['files']])
    elif cmd == 'verified':
        (root/'prefix-next').write_text(str(msg['bytes']));(root/'prefix-next').replace(root/'prefix')
        if (root/'drop-reader').exists():
            (root/'drop-reader').unlink();event('cancel',id=token)
    elif cmd in ('complete','fail','retire'):
        (root/cmd).write_text(token)
