#!/usr/bin/env python3
"""A fake cronchk ping API for the cronchk.sh tests.

Use only the Python standard library. The server listens on 127.0.0.1.

    python3 fake-server.py --port-file FILE [--port N]

With port 0 (the default), the system selects a free port. The server writes
the port to FILE when it is ready.

Ping API:
    POST /api/v1/ping       Record the request and answer with the next status
                            of the queue (202 when the queue is empty).
    POST (other paths)      Record the request and answer 404.

Control API:
    GET  /_fake/requests    The recorded requests, as a JSON list. Each item has
                            "method", "path", "headers" (names in lowercase),
                            "body" (text, with U+FFFD for bytes that are not
                            UTF-8), "utf8" (true if the body is valid UTF-8),
                            "json" (the parsed body, or null) and "json_error".
    POST /_fake/statuses    Set the queue of statuses. Body: "503,429,202".
                            Status 200 answers HTML, as another web server.
    POST /_fake/reset       Remove the recorded requests and the queue.
"""

import argparse
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOCK = threading.Lock()
REQUESTS = []
STATUSES = []


class Handler(BaseHTTPRequestHandler):
    server_version = "fake-cronchk"

    def log_message(self, format, *args):  # noqa: A002 - the base class name.
        """Write no access log: the test output must stay clean."""

    def read_body(self):
        length = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(length) if length > 0 else b""

    def answer(self, status, payload, extra_headers=None):
        # Compact JSON, as the real server (serde_json) writes it.
        data = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        for name, value in (extra_headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/_fake/requests":
            with LOCK:
                self.answer(200, REQUESTS)
            return
        self.answer(404, {"ok": False, "error": "no such path"})

    def do_POST(self):
        body = self.read_body()
        if self.path == "/_fake/statuses":
            text = body.decode("ascii").strip()
            with LOCK:
                STATUSES[:] = [int(item) for item in text.split(",") if item.strip()]
            self.answer(200, {"ok": True})
            return
        if self.path == "/_fake/reset":
            with LOCK:
                REQUESTS.clear()
                STATUSES.clear()
            self.answer(200, {"ok": True})
            return
        self.record(body)

    def record(self, body):
        """Record the request. Answer 404 for a path that is not the ping API,
        else the next status of the queue."""
        try:
            text = body.decode("utf-8")
            utf8 = True
        except UnicodeDecodeError:
            text = body.decode("utf-8", errors="replace")
            utf8 = False
        try:
            parsed = json.loads(text)
            json_error = None
        except ValueError as error:
            parsed = None
            json_error = str(error)
        with LOCK:
            REQUESTS.append(
                {
                    "method": self.command,
                    "path": self.path,
                    "headers": {name.lower(): value for name, value in self.headers.items()},
                    "body": text,
                    "utf8": utf8,
                    "json": parsed,
                    "json_error": json_error,
                }
            )
            if self.path != "/api/v1/ping":
                status = 404
            else:
                status = STATUSES.pop(0) if STATUSES else 202
        if status == 202:
            payload = parsed if isinstance(parsed, dict) else {}
            self.answer(
                202,
                {
                    "ok": True,
                    "job": payload.get("job"),
                    "run_id": payload.get("run_id"),
                    "status": "running",
                    "deadline": "2026-12-10T03:15:00Z",
                },
            )
            return
        if status == 200:
            # Another web server at a wrong URL: HTML, not the ping API.
            data = b"<html>not cronchk</html>"
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        headers = {"Retry-After": "1"} if status in (429, 503) else None
        self.answer(status, {"ok": False, "error": f"fake error {status}"}, headers)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--port-file", required=True)
    args = parser.parse_args()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    # Write the port to a new file, then rename it, so that a reader never
    # sees a part of the number.
    tmp = args.port_file + ".tmp"
    with open(tmp, "w", encoding="ascii") as handle:
        handle.write(str(server.server_address[1]))
    os.replace(tmp, args.port_file)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
