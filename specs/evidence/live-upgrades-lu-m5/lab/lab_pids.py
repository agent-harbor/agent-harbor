# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

import os, glob, sys
# PIDs of this uid's processes whose environment holds the exact entry given
# (the lab's own unique home directory), never a name pattern.
mark = sys.argv[1].encode()
for p in glob.glob('/proc/[0-9]*'):
    try:
        if os.stat(p).st_uid != os.getuid():
            continue
        if mark in open(p + '/environ', 'rb').read().split(b'\0'):
            print(p[6:])
    except Exception:
        pass
