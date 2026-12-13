"""Answer the commissioned radio's UART commands on a newly allocated fixture PTY."""

import errno
import fcntl
import os
import select
import signal
import struct
import time

TIOCGPTN = 0x80045430
TIOCSPTLCK = 0x40045431
ORIGINAL = b"0,446.1250,446.1250,0000,4,0000"
PROGRAMMED = b"0,446.1500,446.1500,0000,5,0000"
MONITOR = b"0,446.1500,446.1500,0000,0,0000"
SET_GROUP = b"AT+DMOSETGROUP="
SET_FILTER = b"AT+SETFILTER=1,1,1"


def exchange(master):
    """Confirm only the fixture's exact program, monitor, and restore commands."""
    stopping = False

    def stop(_signum, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    index = struct.unpack("I", fcntl.ioctl(master, TIOCGPTN, bytes(4)))[0]
    fcntl.ioctl(master, TIOCSPTLCK, struct.pack("i", 0))
    print(f"SA818_PTY {index}", flush=True)

    current = ORIGINAL
    reject_monitor = True
    received = []
    buffer = b""
    while not stopping:
        if not select.select([master], [], [], 0.05)[0]:
            continue
        try:
            buffer += os.read(master, 256)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            # The controller releases its slave between requests.
            time.sleep(0.02)
            continue
        while b"\n" in buffer:
            line, buffer = buffer.split(b"\n", 1)
            command = line.strip()
            if command == b"AT+DMOCONNECT":
                reply = b"+DMOCONNECT:0"
            elif command == b"AT+DMOREADGROUP":
                reply = b"+DMOREADGROUP=" + current
                received.append(command)
            elif command.startswith(SET_GROUP):
                group = command.removeprefix(SET_GROUP)
                if group == MONITOR and reject_monitor:
                    reject_monitor = False
                    reply = b"+DMOSETGROUP:1"
                else:
                    current = group
                    reply = b"+DMOSETGROUP:0"
                received.append(command)
            elif command == SET_FILTER:
                reply = b"+DMOSETFILTER:0"
                received.append(command)
            else:
                raise AssertionError(f"unexpected SA818 command {command!r}")
            os.write(master, reply + b"\r\n")
        if len(buffer) > 256:
            raise AssertionError("unterminated SA818 command")

    expected = [
        b"AT+DMOREADGROUP",
        SET_GROUP + PROGRAMMED,
        SET_FILTER,
        SET_GROUP + MONITOR,
        SET_GROUP + PROGRAMMED,
        b"AT+DMOREADGROUP",
        SET_GROUP + MONITOR,
        SET_GROUP + PROGRAMMED,
        SET_GROUP + MONITOR,
        SET_GROUP + PROGRAMMED,
        b"AT+DMOREADGROUP",
    ]
    assert received == expected, received
    print(
        "Verified SA818 program, rejected monitor rollback, COS suspension, "
        "DSP resume, and exact restore on cancel",
        flush=True,
    )


def main():
    master = os.open("/fixture/ptmx", os.O_RDWR | os.O_NOCTTY)
    try:
        exchange(master)
    finally:
        os.close(master)


if __name__ == "__main__":
    main()
