"""Run a command with a pseudo-terminal as its stdin/stdout/stderr and controlling tty.

The child gets its own session; TIOCSCTTY in preexec_fn makes the PTY its controlling
terminal. The parent never writes to the PTY, so a prompt in the child just waits
until the timeout (the installer must not prompt). Output is read continuously so the
child cannot block on a full PTY buffer.
"""

import fcntl
import os
import pty
import re
import select
import signal
import subprocess
import termios
import time

# CSI, OSC and two-byte escape sequences.
ANSI_RE = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]")
PROBE_ARGV = ["/bin/sh", "-c", "test -t 0 && test -t 1 && echo TTY_OK"]
DRAIN_GRACE = 0.3  # seconds to keep reading after the child exits


def _make_controlling_tty():
    # Runs in the child after setsid (start_new_session); fd 0 is the PTY slave.
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


def _kill_group(pgid, sig):
    try:
        os.killpg(pgid, sig)
    except ProcessLookupError:
        pass


def _run(argv, env, cwd, timeout, log_path=None):
    master, slave = pty.openpty()
    try:
        proc = subprocess.Popen(
            argv,
            env=env,
            cwd=cwd,
            stdin=slave,
            stdout=slave,
            stderr=slave,
            start_new_session=True,
            close_fds=True,
            preexec_fn=_make_controlling_tty,
        )
    except BaseException:
        os.close(master)  # Popen failed: nothing will read or close the master
        raise
    finally:
        os.close(slave)

    chunks = []
    timed_out = False
    deadline = time.monotonic() + timeout
    exited_at = None
    try:
        while True:
            now = time.monotonic()
            if now >= deadline:
                timed_out = True
                break
            if exited_at is None and proc.poll() is not None:
                exited_at = now
            if exited_at is not None and now - exited_at > DRAIN_GRACE:
                break
            ready, _, _ = select.select([master], [], [], 0.05)
            if ready:
                try:
                    data = os.read(master, 65536)
                except OSError:  # EIO: every slave fd is closed
                    break
                if not data:
                    break
                chunks.append(data)
    finally:
        # Kill the whole group: on timeout, and after a normal exit to reap stray children.
        _kill_group(proc.pid, signal.SIGKILL)
        try:
            rc = proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            rc = None
        os.close(master)

    raw = b"".join(chunks)
    if log_path:
        with open(log_path, "wb") as fh:
            fh.write(raw)
    text = ANSI_RE.sub("", raw.decode("utf-8", errors="replace")).replace("\r\n", "\n")
    return {"rc": rc, "output": text, "timed_out": timed_out}


def probe_tty(env, cwd=None):
    """True when, under the same PTY setup, the child has a tty on stdin and stdout."""
    res = _run(PROBE_ARGV, env, cwd, timeout=10)
    return res["rc"] == 0 and "TTY_OK" in res["output"]


def run_pty(argv, env, cwd=None, timeout=60, log_path=None):
    isatty = probe_tty(env, cwd=cwd)
    result = _run(argv, env, cwd, timeout, log_path)
    result["isatty"] = isatty
    return result
