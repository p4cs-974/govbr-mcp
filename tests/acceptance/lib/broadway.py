"""Private Broadway display and key driver for the acceptance runner (stdlib only).

Runs one gtk4-broadwayd on 127.0.0.1 with a private XDG_RUNTIME_DIR and drives GTK dialogs (zenity) by sending
key events over the Broadway websocket, the same input path the browser client uses. The host desktop is never
involved: DISPLAY and WAYLAND_DISPLAY are never put in any environment built here.

Dialog detection: a new websocket receives a snapshot of every surface currently drawn. A dialog is "open" when the
snapshot holds at least SNAPSHOT_MIN bytes (measured: one zenity dialog ~3400 bytes, empty display 0). Each key action
(escape, accept_question, type_path) waits until the surface is gone before it returns, so a following dialog is
never confused with the one just closed.

No D-Bus: nothing here starts dbus-daemon or sets DBUS_SESSION_BUS_ADDRESS. GTK is kept off the session bus with
GSETTINGS_BACKEND=memory, GTK_USE_PORTAL=0 and NO_AT_BRIDGE=1 (see env()). `last_press_ts` holds the epoch time at
which the last key group was sent, so the caller can order the dialog answer against other events.
"""
import base64
import os
import shutil
import signal
import socket
import struct
import subprocess
import time

KEY_PRESS, KEY_RELEASE = 7, 8
KEYSYM_TAB, KEYSYM_RETURN, KEYSYM_ESCAPE = 0xFF09, 0xFF0D, 0xFF1B
SNAPSHOT_MIN = 1000        # bytes of snapshot that mean "a surface is drawn" (measured: dialog ~3400, empty 0)
QUIET_S = 0.4              # snapshot is complete after this much silence
IDLE_S = 0.8               # no data at all for this long: the display is empty
SNAPSHOT_MAX_S = 2.5
SETTLE_S = 0.3             # let the dialog take keyboard focus before typing
KEY_GAP_S = 0.05
POLL_S = 0.2


def available():
    """Host capability probe. Never starts anything."""
    bw = shutil.which("gtk4-broadwayd") or shutil.which("broadwayd")
    zen = shutil.which("zenity")
    if not bw:
        return {"ok": False, "reason": "gtk4-broadwayd/broadwayd not found", "broadwayd": None, "zenity": zen}
    if not zen:
        return {"ok": False, "reason": "zenity not found", "broadwayd": bw, "zenity": None}
    return {"ok": True, "reason": "ok", "broadwayd": bw, "zenity": zen}


def _ws_connect(port, timeout=3.0):
    """Minimal RFC 6455 client handshake. Returns (socket, bytes of frame data read after the handshake)."""
    sock = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    key = base64.b64encode(os.urandom(16)).decode()
    req = (f"GET /socket HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
           f"Sec-WebSocket-Protocol: broadway\r\nOrigin: http://127.0.0.1:{port}\r\n\r\n")
    sock.sendall(req.encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            sock.close()
            raise OSError("websocket handshake closed")
        buf += chunk
    head, rest = buf.split(b"\r\n\r\n", 1)
    if not head.startswith(b"HTTP/1.1 101"):
        sock.close()
        raise OSError("websocket handshake refused")
    return sock, len(rest)


def _ws_send(sock, payload):
    """Client frames must be masked (RFC 6455 section 5.3)."""
    mask = os.urandom(4)
    n = len(payload)
    hdr = bytearray([0x82])
    if n < 126:
        hdr.append(0x80 | n)
    else:
        hdr.append(0x80 | 126)
        hdr += struct.pack(">H", n)
    sock.sendall(bytes(hdr) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))


def _keysym(ch):
    code = ord(ch)
    return code if code < 0x100 else 0x01000000 | code


def _pids_with_runtime_dir(rt):
    """Pids (in this PID namespace) whose environment names this private XDG_RUNTIME_DIR."""
    needle = f"XDG_RUNTIME_DIR={rt}".encode() + b"\0"
    found = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit() or int(entry) == os.getpid():
            continue
        try:
            with open(f"/proc/{entry}/environ", "rb") as f:
                if needle in f.read() + b"\0":
                    found.append(int(entry))
        except OSError:
            continue
    return found


class Broadway:
    def __init__(self, runtime_dir, log_dir, display_num=7):
        self.rt = os.path.abspath(runtime_dir)
        self.log_dir = log_dir
        self.n = display_num
        self.port = 8080 + display_num
        self.procs = []
        self.last_wait_s = None      # time spent in the last wait_window()
        self.last_press_ts = None    # epoch time of the last key group sent (press)

    # -- environment -------------------------------------------------------------------------------------------

    def env(self):
        """Variables a child process needs to draw on this display. Never DISPLAY or WAYLAND_DISPLAY."""
        return {
            "GDK_BACKEND": "broadway",
            "BROADWAY_DISPLAY": f":{self.n}",
            "XDG_RUNTIME_DIR": self.rt,
            "GTK_USE_PORTAL": "0",
            "GSETTINGS_BACKEND": "memory",
            "NO_AT_BRIDGE": "1",
        }

    def _daemon_env(self):
        return {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": os.environ.get("HOME", self.rt),
            "LANG": "C.UTF-8",
            "TMPDIR": os.environ.get("TMPDIR", self.rt),
            **self.env(),
        }

    # -- lifecycle ---------------------------------------------------------------------------------------------

    def start(self, timeout=15):
        if self.procs:
            raise RuntimeError("broadway already started")
        os.makedirs(self.rt, mode=0o700, exist_ok=True)
        os.chmod(self.rt, 0o700)
        binary = shutil.which("gtk4-broadwayd") or shutil.which("broadwayd")
        if not binary:
            raise RuntimeError("gtk4-broadwayd/broadwayd not found")
        argv = [binary, f":{self.n}", "--address", "127.0.0.1", "--port", str(self.port)]
        self._spawn(argv, self._daemon_env(), "broadwayd")
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.procs[0].poll() is not None:
                raise RuntimeError("broadwayd exited during start")
            try:
                sock, _ = _ws_connect(self.port, timeout=1.0)
                sock.close()
                return
            except OSError:
                time.sleep(0.1)
        raise RuntimeError("broadwayd did not accept websocket connections")

    def _spawn(self, argv, env, name):
        # The child keeps its own copies of the descriptor; the parent's is closed right after Popen.
        with open(os.path.join(self.log_dir, f"{name}.log"), "ab") as log:
            proc = subprocess.Popen(argv, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                    start_new_session=True, close_fds=True)
        self.procs.append(proc)
        return proc

    def stop(self):
        """Kill and reap everything started here, plus any process still holding this XDG_RUNTIME_DIR.

        Returns the list of pids still alive after cleanup (empty when clean)."""
        for proc in self.procs:
            if proc.poll() is None:
                self._signal(proc, signal.SIGTERM)
        deadline = time.monotonic() + 3
        for proc in self.procs:
            try:
                proc.wait(timeout=max(0.0, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                self._signal(proc, signal.SIGKILL)
                proc.wait(timeout=5)
        for pid in _pids_with_runtime_dir(self.rt):
            _kill_pid(pid)
        end = time.monotonic() + 3
        left = _pids_with_runtime_dir(self.rt)
        while left and time.monotonic() < end:
            time.sleep(0.1)
            left = _pids_with_runtime_dir(self.rt)
        self.procs = []
        return left

    @staticmethod
    def _signal(proc, sig):
        try:
            os.killpg(proc.pid, sig)
        except ProcessLookupError:
            pass

    # -- dialog detection --------------------------------------------------------------------------------------

    def _snapshot(self):
        """Bytes of the current-state burst sent to a new websocket (0 when nothing is drawn)."""
        sock, total = _ws_connect(self.port)
        start = last = time.monotonic()
        sock.settimeout(0.1)
        try:
            while True:
                now = time.monotonic()
                if now - start > SNAPSHOT_MAX_S:
                    break
                if total and now - last >= QUIET_S:
                    break
                if not total and now - start >= IDLE_S:
                    break
                try:
                    data = sock.recv(65536)
                    if not data:
                        break
                    total += len(data)
                    last = time.monotonic()
                except socket.timeout:
                    pass
        finally:
            sock.close()
        return total

    def wait_window(self, timeout=20.0):
        """True when a dialog surface is drawn (snapshot >= SNAPSHOT_MIN)."""
        t0 = time.monotonic()
        deadline = t0 + timeout
        while True:
            if self._snapshot() >= SNAPSHOT_MIN:
                self.last_wait_s = time.monotonic() - t0
                return True
            if time.monotonic() >= deadline:
                self.last_wait_s = time.monotonic() - t0
                return False
            time.sleep(POLL_S)

    def wait_closed(self, timeout=10.0):
        """True when no dialog surface is drawn any more."""
        deadline = time.monotonic() + timeout
        while self._snapshot() >= SNAPSHOT_MIN:
            if time.monotonic() >= deadline:
                return False
            time.sleep(POLL_S)
        return True

    # -- input -------------------------------------------------------------------------------------------------

    def press(self, keysyms):
        """Send key press + release for each keysym over a fresh websocket, with the dialog focused."""
        sock, _ = _ws_connect(self.port)
        try:
            time.sleep(SETTLE_S)
            self.last_press_ts = time.time()
            stamp = int(time.time() * 1000) & 0x7FFFFFFF
            for code in keysyms:
                for cmd in (KEY_PRESS, KEY_RELEASE):
                    # Broadway input message: [cmd, lastSerial, lastTimeStamp, keysym, state], int32 big-endian.
                    _ws_send(sock, struct.pack(">5i", cmd, 0, stamp, code, 0))
                time.sleep(KEY_GAP_S)
            time.sleep(0.5)
        finally:
            sock.close()

    def escape(self, timeout=20.0):
        """Cancel the open dialog (Escape). Zenity: exit 1 for --question and --file-selection.

        Returns True when the dialog was seen, the key sent and the surface gone (wait_closed)."""
        if not self.wait_window(timeout):
            return False
        self.press([KEYSYM_ESCAPE])
        return self.wait_closed()

    def accept_question(self, timeout=20.0):
        """Accept a --question --default-cancel dialog: Tab moves focus to OK, Return activates it."""
        if not self.wait_window(timeout):
            return False
        self.press([KEYSYM_TAB, KEYSYM_RETURN])
        return self.wait_closed()

    def type_path(self, path, timeout=20.0):
        """Type an absolute path into a file chooser, then Return (the chooser opens its location entry)."""
        if not os.path.isabs(path):
            raise ValueError("type_path needs an absolute path")
        if not self.wait_window(timeout):
            return False
        self.press([_keysym(c) for c in path] + [KEYSYM_RETURN])
        return self.wait_closed()


def _kill_pid(pid):
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
