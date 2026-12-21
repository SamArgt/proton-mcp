"""Measure native Codex tool outputs using loopback MCP and Responses fixtures."""

import base64
import hashlib
import json
import os
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import tiktoken


def compact(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True)


def reference(i):
    return base64.urlsafe_b64encode(hashlib.shake_256(str(i).encode()).digest(120)).decode()


PART = reference("part")
CASES = [
    ("mail_search", {"limit": 10}),
    ("mail_search", {"limit": 50}),
    ("mail_read", {"message_ref": reference(0)}),
    ("mail_get_attachment", {"part_ref": PART, "link_only": True}),
    ("mail_get_attachment", {"part_ref": PART, "link_only": False}),
]


def fixture(name, args):
    sender = "billing@example.org"
    if name == "mail_search":
        index = dict(state="ready", sync_state="synchronized", updated_at=1796031000,
                     last_synced_at=1796030990, indexed=50, header_only=0, pending=0,
                     failed=0, truncated=0, storage=dict(database_bytes=262144,
                     max_database_bytes=1073741824, full=False))
        hits = [dict(message_ref=reference(i), sender=sender, subject=f"Invoice {50-i}",
                     received_at="2026-11-30T09:15:00Z", unread=True, starred=False,
                     has_attachments=True) for i in range(args["limit"])]
        page = dict(sort="received_desc", messages=hits, index=index)
        if len(hits) < 50:
            page["next_cursor"] = reference("cursor")
        return page, []
    if name == "mail_read":
        envelope = dict(sender=sender, subject="Invoice 50", recipients=["buyer@example.org"])
        return dict(**args, envelope=envelope, text="Please review the invoice.\n" * 40,
                    truncated=False), []
    data = hashlib.shake_256(b"attachment").digest(4096)
    uri = f"proton-mail://attachment/{PART}"
    mime = "application/octet-stream"
    metadata = dict(part_ref=PART, uri=uri, filename="invoice.bin", mime_type=mime,
                    size_bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    if args["link_only"]:
        return metadata, [dict(type="resource_link", uri=uri, name="invoice.bin", mimeType=mime)]
    resource = dict(uri=uri, mimeType=mime, blob=base64.b64encode(data).decode())
    return metadata, [dict(type="resource", resource=resource)]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/mcp":
            if "id" not in request:
                self.send_response(202)
                self.end_headers()
                return
            result = self.mcp(request)
            body = compact(dict(jsonrpc="2.0", id=request["id"], result=result)).encode()
            if request["method"] == "tools/call":
                self.server.rows.append((len(body), result))
            mime = "application/json"
        elif self.path == "/v1/responses":
            body = self.stream_events(request).encode()
            mime = "text/event-stream"
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def mcp(self, request):
        method = request["method"]
        params = request.get("params", {})
        if method == "initialize":
            return dict(protocolVersion=params["protocolVersion"], capabilities={"tools": {}},
                        serverInfo=dict(name="fixture", version="1"))
        if method == "tools/list":
            return dict(tools=[dict(name=name, annotations={"readOnlyHint": True}, inputSchema=dict(type="object"),
                                    outputSchema=dict(type="object"))
                               for name in sorted(set(name for name, _ in CASES))])
        assert method == "tools/call"
        case = params["name"], params["arguments"]
        assert case == CASES[len(self.server.rows)]
        payload, extra = fixture(*case)
        return dict(content=[dict(type="text", text=compact(payload)), *extra],
                    structuredContent=payload, isError=False)

    def stream_events(self, request):
        outputs = [i["output"] for i in request["input"] if i["type"] == "function_call_output"]
        n = len(outputs)
        # Record each tool result at its first appearance in the next request.
        if n != len(self.server.rows) or n > len(CASES):
            raise ValueError("Unexpected call sequence")
        if n:
            self.server.outputs.append(outputs[-1])
        if n < len(CASES):
            name, args = CASES[n]
            item = dict(type="function_call", namespace="mcp__fixture", name=name,
                        arguments=compact(args), call_id=f"call_{n}")
        else:
            item = dict(type="message", role="assistant", content=[dict(type="output_text", text="Done")])
        events = [dict(type="response.output_item.done", item=item),
                  dict(type="response.completed", response=dict(id=f"resp_{n}"))]
        return "".join(f"data: {compact(event)}\n\n" for event in events)


def main():
    encoder = tiktoken.get_encoding("o200k_base")
    def tokens(value):
        return len(encoder.encode(value if isinstance(value, str) else compact(value)))

    with tempfile.TemporaryDirectory() as home, ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.rows = []
        server.outputs = []
        url = f"http://127.0.0.1:{server.server_port}"
        Path(home, "config.toml").write_text(f"""
model_provider = "fixture"
model = "gpt-5.4"
[model_providers.fixture]
name = "Fixture"
base_url = "{url}/v1"
wire_api = "responses"
[mcp_servers.fixture]
url = "{url}/mcp"
""")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = dict(PATH=os.environ["PATH"], HOME=home, CODEX_HOME=home)
        subprocess.run(["codex", "--version"], env=env, cwd=home, check=True)
        subprocess.run(["codex", "exec", "--ephemeral", "--skip-git-repo-check",
                        "--sandbox", "read-only", "Run fixture"], cwd=home, env=env,
                       stdin=subprocess.DEVNULL, check=True, timeout=30)
        server.shutdown()
        print("case bytes text structured extra forwarded exact_copy truncation visible_refs")
        for label, (size, result), output in zip(
            ("search10", "search50", "read", "link", "embed"),
            server.rows, server.outputs, strict=True
        ):
            text, *extra = result["content"]
            _, separator, payload = output.partition("Output:\n")
            if not separator:
                raise ValueError("Unexpected Codex output format")
            print(label, size, tokens(text["text"]), tokens(result["structuredContent"]),
                  sum(map(tokens, extra)), tokens(payload), payload == text["text"],
                  "tokens truncated" in payload, payload.count('"message_ref"'))


if __name__ == "__main__":
    main()
