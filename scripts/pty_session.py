"""Drive the real Den binary through a controlling PTY on Linux/macOS."""
import errno
import fcntl
import os
from pathlib import Path
import select
import signal
import struct
import subprocess
import sys
import termios
import time


class Session:
    def __init__(self, path, extra_env=None, *, binary="target/debug/den", rows=12,
                 columns=60, on_output=None, argument=None, cwd=None):
        self.master, self.slave = os.openpty()
        self.original = termios.tcgetattr(self.slave)
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))

        def controlling_terminal():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        argv = [str(Path(binary).resolve()), str(path) if argument is None else argument]
        if sys.platform == "darwin":
            # Darwin revokes the slave when the controlling session leader
            # exits. Let a supervisor outlive Den long enough to check it.
            argv = [sys.executable, str(Path(__file__).resolve()), *argv]
        try:
            self.child = subprocess.Popen(
                argv,
                stdin=self.slave, stdout=self.slave,
                stderr=self.slave, preexec_fn=controlling_terminal, cwd=cwd,
                env={**os.environ, "TERM": "xterm-256color",
                     "XDG_STATE_HOME": str(path.parent / "state"),
                     "XDG_CONFIG_HOME": str(path.parent / "config"), **(extra_env or {})},
            )
        except BaseException:
            os.close(self.master)
            os.close(self.slave)
            raise
        self.output = b""
        self.on_output = on_output

    def drain(self, seconds=0.1):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            ready, _, _ = select.select([self.master], [], [], max(0, deadline - time.monotonic()))
            if not ready:
                break
            try:
                chunk = os.read(self.master, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            self.output += chunk
            if self.on_output is not None:
                self.on_output(chunk)

    def wait_until(self, predicate, description):
        deadline = time.monotonic() + 8
        while not predicate():
            self.drain(0.05)
            if time.monotonic() > deadline:
                raise AssertionError(f"Missing {description}; output: {self.output[-3000:]!r}")
            if self.child.poll() is not None:
                raise AssertionError(f"Editor exited early: {self.output[-3000:]!r}")

    def wait_for(self, marker, since=0):
        self.wait_until(lambda: self.output.find(marker, since) != -1, repr(marker))

    def send(self, data, *, drain=True):
        # Keep the write bounded; callers drain between longer bursts.
        assert os.write(self.master, data) == len(data), "short PTY input write"
        if drain:
            self.drain()

    def finish(self, expected=0):
        deadline = time.monotonic() + 8
        while self.child.poll() is None and time.monotonic() < deadline:
            self.drain(0.05)
        assert self.child.poll() is not None, f"Editor did not exit; output: {self.output[-3000:]!r}"
        self.drain()
        assert self.child.returncode == expected, self.output[-3000:]
        if sys.platform != "darwin":
            assert termios.tcgetattr(self.slave) == self.original, "Terminal attributes not restored"
        assert b"\x1b[?1049l" in self.output, "Alternate screen not restored"
        assert b"\x1b[?2004l" in self.output, "Paste mode not restored"
        assert b"\x1b[<u" in self.output, "Keyboard flags not restored"
        assert b"\x1b[0 q" in self.output, "Cursor style not reset"

    def close(self):
        if self.child.poll() is None:
            if sys.platform == "darwin":
                os.killpg(self.child.pid, signal.SIGKILL)
            else:
                self.child.kill()
            self.child.wait()
        os.close(self.master)
        os.close(self.slave)


def supervise(argv):
    original = termios.tcgetattr(0)
    editor = subprocess.Popen(argv)

    def forward(signum, _):
        editor.send_signal(signum)

    for signum in (signal.SIGTERM, signal.SIGWINCH):
        signal.signal(signum, forward)
    status = editor.wait()
    restored = termios.tcgetattr(0)
    if sys.platform == "darwin" and restored[3] & termios.PENDIN:
        # XNU sets PENDIN when TCSANOW switches back to canonical mode.
        # FIONREAD lets the line discipline reprocess pending input and clear
        # that flag without reading bytes or setting any terminal attributes.
        fcntl.ioctl(0, termios.FIONREAD, struct.pack("i", 0))
        restored = termios.tcgetattr(0)
    if restored != original:
        print(f"Terminal attributes not restored: expected {original!r}, got {restored!r}",
              file=sys.stderr)
        return 125
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    sys.exit(supervise(sys.argv[1:]))
