#!/usr/bin/env python3
"""Localhost-only (127.0.0.1) mock ArkWeb DevTools HTTP + RFC 6455 WebSocket server for Batch C & D tests."""
import base64
import hashlib
import json
import socket
import struct
import threading
from typing import Callable, Dict, List, Optional

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class MockArkWebServer:
    def __init__(self, scenario: dict):
        self.scenario = scenario
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", 0))
        self._sock.listen(16)
        self.port = self._sock.getsockname()[1]
        self._stop = threading.Event()
        self._clients: List[socket.socket] = []
        self._lock = threading.Lock()
        self.received_methods: List[str] = []
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def update_scenario(self, patch: dict):
        with self._lock:
            self.scenario.update(patch)

    def push_ws_event(self, method: str, params: dict):
        payload = json.dumps({"method": method, "params": params}, ensure_ascii=False).encode("utf-8")
        with self._lock:
            dead = []
            for cli in self._clients:
                try:
                    self._send_ws_frame(cli, 0x1, payload)
                except OSError:
                    dead.append(cli)
            for d in dead:
                self._clients.remove(d)

    def close(self):
        self._stop.set()
        try:
            self._sock.close()
        except OSError:
            pass
        with self._lock:
            for cli in self._clients:
                try:
                    cli.close()
                except OSError:
                    pass
            self._clients.clear()
        self._thread.join(timeout=2)

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.close()

    def _accept_loop(self):
        self._sock.settimeout(0.2)
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            t = threading.Thread(target=self._handle_conn, args=(conn,), daemon=True)
            t.start()

    def _handle_conn(self, conn: socket.socket):
        conn.settimeout(3.0)
        try:
            req_data = b""
            while b"\r\n\r\n" not in req_data and len(req_data) < 16384:
                chunk = conn.recv(4096)
                if not chunk:
                    conn.close()
                    return
                req_data += chunk
            header_text = req_data.split(b"\r\n\r\n", 1)[0].decode("latin1")
            lines = header_text.split("\r\n")
            req_line = lines[0].split(" ")
            path = req_line[1] if len(req_line) > 1 else "/"
            headers: Dict[str, str] = {}
            for line in lines[1:]:
                if ":" in line:
                    k, v = line.split(":", 1)
                    headers[k.strip().lower()] = v.strip()

            if headers.get("upgrade", "").lower() == "websocket":
                self._serve_websocket(conn, path, headers)
                return

            with self._lock:
                sc = dict(self.scenario)

            if sc.get("http_redirect"):
                resp = (
                    "HTTP/1.1 302 Found\r\n"
                    "Location: http://192.0.2.99:9222/json/list\r\n"
                    "Content-Length: 0\r\n\r\n"
                )
                conn.sendall(resp.encode("latin1"))
                conn.close()
                return

            if path in ("/json/list", "/json"):
                targets = sc.get("targets")
                host_hdr = headers.get("host", f"127.0.0.1:{self.port}")
                if targets is None:
                    ws_url = sc.get(
                        "ws_url_override",
                        f"ws://{host_hdr}/devtools/page/target-main-1",
                    )
                    targets = [{
                        "id": "target-main-1",
                        "type": "page",
                        "title": "Debug H5 Form",
                        "url": sc.get("page_url", "https://debug.example.invalid/form?token=SECRET_TARGET_URL"),
                        "webSocketDebuggerUrl": ws_url,
                    }]
                body = json.dumps(targets, ensure_ascii=False).encode("utf-8")
                head = (
                    "HTTP/1.1 200 OK\r\n"
                    "Content-Type: application/json; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    "Connection: close\r\n\r\n"
                ).encode("latin1")
                conn.sendall(head + body)
            else:
                conn.sendall(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            conn.close()
        except OSError:
            try:
                conn.close()
            except OSError:
                pass

    def _serve_websocket(self, conn: socket.socket, path: str, headers: Dict[str, str]):
        key = headers.get("sec-websocket-key", "")
        accept = base64.b64encode(
            hashlib.sha1((key + WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        handshake = (
            "HTTP/1.1 101 Switching Protocols\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
        ).encode("latin1")
        conn.sendall(handshake)
        with self._lock:
            self._clients.append(conn)

        conn.settimeout(0.5)
        try:
            while not self._stop.is_set():
                frame = self._recv_ws_frame(conn)
                if frame is None:
                    continue
                opcode, payload = frame
                if opcode == 0x8:
                    self._send_ws_frame(conn, 0x8, b"")
                    break
                if opcode == 0x9:
                    self._send_ws_frame(conn, 0xA, payload)
                    continue
                if opcode != 0x1:
                    continue
                msg = json.loads(payload.decode("utf-8"))
                self._dispatch_cdp(conn, msg)
        except OSError:
            pass
        finally:
            with self._lock:
                if conn in self._clients:
                    self._clients.remove(conn)
            try:
                conn.close()
            except OSError:
                pass

    def _dispatch_cdp(self, conn: socket.socket, msg: dict):
        req_id = msg.get("id")
        method = msg.get("method", "")
        params = msg.get("params", {})
        with self._lock:
            self.received_methods.append(method)
            sc = dict(self.scenario)

        unsupported = sc.get("unsupported_domains", [])
        domain = method.split(".", 1)[0]
        if domain in unsupported or method in unsupported:
            self._reply(conn, req_id, error={"code": -32601, "message": f"'{method}' wasn't found"})
            return

        if method == "Page.getFrameTree":
            self._reply(conn, req_id, result={
                "frameTree": {
                    "frame": {
                        "id": sc.get("main_frame_id", "frame-main"),
                        "loaderId": sc.get("loader_id", "loader-1"),
                        "url": sc.get("page_url", "https://debug.example.invalid/form"),
                        "securityOrigin": sc.get("security_origin", "https://debug.example.invalid"),
                    },
                    "childFrames": sc.get("child_frames", []),
                }
            })
            return

        if method in ("Page.enable", "Runtime.enable", "Network.enable"):
            self._reply(conn, req_id, result={})
            # Emit pre-configured initial events after domain enable if configured
            for ev in sc.get(f"on_{method}", []):
                self._send_event(conn, ev["method"], ev["params"])
            return

        if method == "Runtime.evaluate":
            expr = params.get("expression", "")
            if "__HM_BUILD_probe__" in expr or "hmBuildId" in expr:
                val = {
                    "build_id": sc.get("observed_build", "web-fixture-a"),
                    "events": sc.get("bridge_events", []),
                }
                self._reply(conn, req_id, result={"result": {"type": "object", "value": val}})
            elif "__HM_GEOM_probe__" in expr:
                geom = sc.get("geometry")
                self._reply(conn, req_id, result={"result": {"type": "object", "value": geom}})
                # Optionally fire post-action events stored in scenario
                for ev in sc.get("post_geom_events", []):
                    self._send_event(conn, ev["method"], ev["params"])
            else:
                self._reply(conn, req_id, result={"result": {"type": "undefined"}})
            return

        self._reply(conn, req_id, result={})

    def _reply(self, conn: socket.socket, req_id: int, result=None, error=None):
        body = {"id": req_id}
        if error is not None:
            body["error"] = error
        else:
            body["result"] = result if result is not None else {}
        self._send_ws_frame(conn, 0x1, json.dumps(body, ensure_ascii=False).encode("utf-8"))

    def _send_event(self, conn: socket.socket, method: str, params: dict):
        payload = json.dumps({"method": method, "params": params}, ensure_ascii=False).encode("utf-8")
        self._send_ws_frame(conn, 0x1, payload)

    @staticmethod
    def _send_ws_frame(conn: socket.socket, opcode: int, payload: bytes):
        header = bytearray([0x80 | (opcode & 0x0F)])
        n = len(payload)
        if n < 126:
            header.append(n)
        elif n < 65536:
            header.append(126)
            header.extend(struct.pack(">H", n))
        else:
            header.append(127)
            header.extend(struct.pack(">Q", n))
        conn.sendall(bytes(header) + payload)

    @staticmethod
    def _recv_exact(conn: socket.socket, n: int) -> Optional[bytes]:
        buf = bytearray()
        while len(buf) < n:
            try:
                chunk = conn.recv(n - len(buf))
            except socket.timeout:
                if not buf:
                    return None
                continue
            if not chunk:
                raise OSError("eof")
            buf.extend(chunk)
        return bytes(buf)

    def _recv_ws_frame(self, conn: socket.socket):
        head = self._recv_exact(conn, 2)
        if head is None:
            return None
        b0, b1 = head[0], head[1]
        opcode = b0 & 0x0F
        masked = (b1 & 0x80) != 0
        assert masked, "RFC 6455 requires client-to-server frames to be masked"
        length = b1 & 0x7F
        if length == 126:
            ext = self._recv_exact(conn, 2)
            assert ext is not None
            length = struct.unpack(">H", ext)[0]
        elif length == 127:
            ext = self._recv_exact(conn, 8)
            assert ext is not None
            length = struct.unpack(">Q", ext)[0]
        mask_key = self._recv_exact(conn, 4)
        assert mask_key is not None
        raw = self._recv_exact(conn, length) if length > 0 else b""
        assert raw is not None
        unmasked = bytes(b ^ mask_key[i % 4] for i, b in enumerate(raw))
        return opcode, unmasked
