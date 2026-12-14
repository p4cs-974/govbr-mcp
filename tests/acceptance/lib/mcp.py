"""Newline-delimited JSON-RPC 2.0 stdio client for MCP servers (stdlib only).

Every frame in both directions goes to <log_dir>/<name>.wire.jsonl; the server's
stderr goes to <log_dir>/<name>.stderr. Nothing here prints server output.
"""

import json
import os
import select
import signal
import subprocess
import threading
import time

PROTOCOL_VERSION = "2025-06-18"
CLIENT_INFO = {"name": "govbr-accept", "version": "1"}
WRITE_TIMEOUT_S = 10  # a server that stops reading stdin fails the request instead of blocking forever


class McpError(Exception):
    pass


def _parse_json(text):
    try:
        return json.loads(text)
    except ValueError:
        return None


def _extract_data(result):
    """structuredContent, else JSON parsed from the first text item, else None."""
    if "structuredContent" in result:
        return result["structuredContent"]
    content = result.get("content") or []
    for item in content:
        if isinstance(item, dict) and item.get("type") == "text":
            return _parse_json(item.get("text", ""))
    return None


class McpServer:
    def __init__(self, argv, env, log_dir, name, cwd=None):
        self.argv = list(argv)
        self.env = dict(env)
        self.cwd = cwd
        self.name = name
        os.makedirs(log_dir, exist_ok=True)
        self.stderr_path = os.path.join(log_dir, f"{name}.stderr")
        self.wire_path = os.path.join(log_dir, f"{name}.wire.jsonl")
        self._proc = None
        self._wire = None
        self._stderr = None
        self._reader = None
        self._wire_lock = threading.Lock()
        self._send_lock = threading.Lock()
        self._cond = threading.Condition()
        self._responses = {}
        self._server_lines = []  # raw server->client lines, for leak scans
        self._eof = False
        self._next_id = 0
        self._closed = False
        self.reader_error = None  # exception type that ended the reader thread, if any

    # -- lifecycle -------------------------------------------------------------

    def start(self):
        self._wire = open(self.wire_path, "w", encoding="utf-8")
        self._stderr = open(self.stderr_path, "wb")
        self._proc = subprocess.Popen(
            self.argv,
            env=self.env,
            cwd=self.cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
            start_new_session=True,
        )
        os.set_blocking(self._proc.stdin.fileno(), False)  # _write_all bounds every write with select()
        self._reader = threading.Thread(target=self._read_loop, daemon=True)
        self._reader.start()

    def close(self, timeout=10):
        """Close stdin, wait for exit, escalate to SIGTERM then SIGKILL. Returns rc."""
        if self._closed:
            return self._proc.returncode
        self._closed = True
        try:
            self._proc.stdin.close()
        except OSError:
            pass
        try:
            rc = self._proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self._killpg(signal.SIGTERM)
            try:
                rc = self._proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self._killpg(signal.SIGKILL)
                rc = self._proc.wait()
        self._killpg(signal.SIGKILL)  # reap leftover children of the server
        self._reader.join(timeout=5)
        self._wire.close()
        self._stderr.close()
        return rc

    def _killpg(self, sig):
        try:
            os.killpg(self._proc.pid, sig)
        except ProcessLookupError:
            pass

    def stderr_bytes(self):
        return os.path.getsize(self.stderr_path) if os.path.exists(self.stderr_path) else 0

    def server_frames_text(self):
        with self._cond:
            return "\n".join(self._server_lines)

    # -- MCP operations --------------------------------------------------------

    def initialize(self, timeout=15):
        req = self._request(
            "initialize",
            {"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": CLIENT_INFO},
        )
        resp = self._require(req, timeout, "initialize")
        self._notify("notifications/initialized")
        return resp["result"]

    def list_tools(self, timeout=15):
        names, cursor = [], None
        while True:
            params = {} if cursor is None else {"cursor": cursor}
            req = self._request("tools/list", params)
            result = self._require(req, timeout, "tools/list")["result"]
            names.extend(t["name"] for t in result.get("tools", []))
            cursor = result.get("nextCursor")
            if not cursor:
                return names

    def call_tool(self, name, args, timeout=60):
        req = self.call_tool_async(name, args)
        resp = self.wait_response(req, timeout)
        if resp is None:
            raise McpError(f"tools/call {name}: no response within {timeout}s")
        if "error" in resp:
            return {"raw": resp["error"], "data": None, "text": "", "is_error": True}
        result = resp["result"]
        texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
        return {
            "raw": result,
            "data": _extract_data(result),
            "text": "\n".join(texts),
            "is_error": bool(result.get("isError")),
        }

    def call_tool_async(self, name, args):
        return self._request("tools/call", {"name": name, "arguments": args or {}})

    def wait_response(self, req_id, timeout):
        """Return the JSON-RPC response for req_id, or None on timeout."""
        deadline = time.monotonic() + timeout
        with self._cond:
            while req_id not in self._responses:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self._eof:
                    break
                self._cond.wait(remaining)
            return self._responses.get(req_id)

    def cancel(self, req_id, reason="acceptance cancel"):
        self._notify("notifications/cancelled", {"requestId": req_id, "reason": reason})

    # -- transport -------------------------------------------------------------

    def _request(self, method, params):
        self._next_id += 1
        req_id = self._next_id
        self._send({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        return req_id

    def _notify(self, method, params=None):
        frame = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            frame["params"] = params
        self._send(frame)

    def _send(self, obj):
        data = json.dumps(obj, ensure_ascii=False).encode("utf-8") + b"\n"
        with self._send_lock:
            self._log("in", obj)
            self._write_all(data)

    def _write_all(self, data):
        """Write to the server's stdin without blocking past WRITE_TIMEOUT_S (select on the fd, raw writes)."""
        fd = self._proc.stdin.fileno()
        view = memoryview(data)
        deadline = time.monotonic() + WRITE_TIMEOUT_S
        while view:
            left = deadline - time.monotonic()
            if left <= 0:
                raise McpError(f"{self.name}: o servidor não lê a entrada dentro de {WRITE_TIMEOUT_S} s")
            _, writable, _ = select.select([], [fd], [], left)
            if not writable:
                continue
            try:
                view = view[os.write(fd, view):]
            except BlockingIOError:
                continue
            except OSError as exc:  # EPIPE: the server closed its stdin side or exited
                raise McpError(f"{self.name}: write to server failed ({type(exc).__name__})") from exc

    def _require(self, req_id, timeout, what):
        resp = self.wait_response(req_id, timeout)
        if resp is None:
            raise McpError(f"{what}: no response within {timeout}s")
        if "error" in resp:
            raise McpError(f"{what}: JSON-RPC error {resp['error'].get('code')}")
        return resp

    def _log(self, direction, frame):
        line = json.dumps({"dir": direction, "t": round(time.time(), 3), "frame": frame}, ensure_ascii=False)
        with self._wire_lock:
            self._wire.write(line + "\n")
            self._wire.flush()

    def _read_loop(self):
        try:
            for raw in iter(self._proc.stdout.readline, b""):
                line = raw.decode("utf-8", errors="replace").rstrip("\r\n")
                if not line.strip():
                    continue
                msg = _parse_json(line)
                self._log("out", msg if msg is not None else {"non_json": line})
                with self._cond:
                    self._server_lines.append(line)
                if not isinstance(msg, dict):
                    continue
                if "method" in msg and "id" in msg:
                    # Server->client request: refuse it so the server never blocks on us.
                    self._send({"jsonrpc": "2.0", "id": msg["id"],
                                "error": {"code": -32601, "message": "not supported by acceptance client"}})
                elif "id" in msg and ("result" in msg or "error" in msg):
                    with self._cond:
                        self._responses[msg["id"]] = msg
                        self._cond.notify_all()
        except Exception as exc:  # any failure ends the stream; waiters must not sit until their timeout
            self.reader_error = type(exc).__name__
        finally:
            with self._cond:
                self._eof = True
                self._cond.notify_all()


def scan(texts, markers):
    """Count occurrences of each marker across texts. Counts only, never context."""
    return {m: sum(t.count(m) for t in texts) for m in markers if m}
