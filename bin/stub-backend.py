#!/usr/bin/env python3
"""A fake chat-completions server for the selftest.

Records every request it receives and always answers with the same canned SSE
stream, so the selftest can assert on both directions without a GPU.
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CANARY = "Hello from the local Qwen backend."
SEEN_PATH = sys.argv[1] if len(sys.argv) > 1 else "seen.json"
PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 9911

SEEN = []

CHUNKS = [
    {"choices": [{"delta": {"reasoning_content": "The user greeted me."}}]},
    {"choices": [{"delta": {"content": "Hello from "}}]},
    {
        "choices": [
            {"delta": {"content": "the local Qwen backend."}, "finish_reason": "stop"}
        ],
        "usage": {
            "prompt_tokens": 412,
            "completion_tokens": 9,
            "total_tokens": 421,
        },
    },
]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if not self.path.endswith("/models"):
            self.send_response(404)
            self.end_headers()
            return
        body = json.dumps(
            {"object": "list", "data": [{"id": "qwen3.8-27b", "object": "model"}]}
        ).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("content-length", "0"))
        raw = self.rfile.read(length)
        try:
            SEEN.append(json.loads(raw))
            with open(SEEN_PATH, "w") as handle:
                json.dump(SEEN, handle, indent=2)
        except (ValueError, OSError) as error:
            print(f"could not record request: {error}", file=sys.stderr)
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for chunk in CHUNKS:
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.flush()
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
