"""Disposable OTLP HTTP receiver for deployment smoke tests; synthetic traffic only."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import signal
import sys


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        size = int(self.headers.get("Content-Length", 0))
        assert self.path == "/v1/traces" and 0 < size <= 4 * 1024 * 1024
        assert self.headers["Content-Type"] == "application/x-protobuf"
        body = self.rfile.read(size)
        assert all(secret not in body for secret in (b"synthetic-imap-password", b"synthetic@example.test", b"synthetic-smoke-account"))
        print(json.dumps({"event": "trace_received", "bytes": size}), flush=True)
        self.send_response(200)
        self.send_header("Content-Type", "application/x-protobuf")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *_):
        pass


# As PID 1, explicitly handle SIGTERM so disposable pods can stop immediately.
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
ThreadingHTTPServer(("0.0.0.0", 4318), Handler).serve_forever()
