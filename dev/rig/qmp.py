#!/usr/bin/env python3
"""Send QMP commands to the rig VM and print each reply as one JSON line.

    qmp.py SOCKET '{"execute": "query-status"}' ...

Exits non-zero when qemu answers any command with an error.
"""

import json
import socket
import sys


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    path, commands = sys.argv[1], sys.argv[2:]
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(30)
    sock.connect(path)
    stream = sock.makefile("rw")
    stream.readline()
    status = 0
    for i, command in enumerate(['{"execute": "qmp_capabilities"}', *commands]):
        stream.write(command + "\n")
        stream.flush()
        while True:
            line = stream.readline()
            if not line:
                # `quit` closes the socket, sometimes before its reply.
                return status
            reply = json.loads(line)
            if "event" not in reply:
                break
        if "error" in reply:
            status = 1
        if i:
            print(json.dumps(reply), flush=True)
    return status


if __name__ == "__main__":
    sys.exit(main())
