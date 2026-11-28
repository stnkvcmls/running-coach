"""Stand-in for the Anthropic and Gemini REST APIs, used to prove the AI paths of the rewrite.

Both the Python original and the Rust build are pointed at their OWN instance of this server
(ANTHROPIC_BASE_URL / GOOGLE_GEMINI_BASE_URL), so each run leaves a log of exactly what the app sent
upstream. `compare_routes.py --stubs` diffs those logs (same prompt bytes = same behaviour) next to the
HTTP answers.

Usage: python ai_stub.py PORT LOGFILE [RULES.json]

Every request is appended to LOGFILE as one JSON line: {"n", "provider", "method", "path", "query",
"auth", "version", "body"}. Only the headers that carry meaning are kept (not user-agent / x-stainless-*).

Replies are chosen by RULES.json, a list of {"match": "<substring of the request body>", ...}; the first
rule whose substring occurs in the raw body wins, and the last rule (no "match") is the default.
Rule fields (all optional):
  "status": HTTP status to answer with (default 200); non-2xx answers an error body of the provider's shape.
  "text": reply text (default "Stub reply.\\n**Summary:** stub summary")
  "tool": {"name": ..., "input": {...}}: answer with a tool call (Anthropic tool_use / Gemini functionCall)
  "json": a Python value answered as the model's JSON text (Gemini structured output)
  "delay": seconds to wait before answering
Without a rules file every request gets the default text.
"""
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DEFAULT_TEXT = "Stub reply.\n**Summary:** stub summary"
LOCK = threading.Lock()
COUNT = [0]


def load_rules(path):
    if not path:
        return [{}]
    return json.loads(open(path, encoding="utf-8").read())


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    rules = [{}]
    log_path = ""

    def log_message(self, *a):  # silence
        pass

    def _read(self):
        n = int(self.headers.get("content-length") or 0)
        return self.rfile.read(n) if n else b""

    def _send(self, status, body: bytes, ctype="application/json"):
        self.send_response(status)
        self.send_header("content-type", ctype)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _sse(self, chunks):
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.send_header("transfer-encoding", "chunked")
        self.end_headers()
        for c in chunks:
            data = c.encode("utf-8")
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()
        self.wfile.write(b"0\r\n\r\n")

    def do_POST(self):
        raw = self._read()
        path, _, query = self.path.partition("?")
        try:
            body = json.loads(raw)
        except Exception:
            body = {"_raw": raw.decode("utf-8", "replace")}
        provider = "anthropic" if path.startswith("/v1/messages") else "gemini"
        with LOCK:
            COUNT[0] += 1
            n = COUNT[0]
            entry = {
                "n": n, "provider": provider, "method": "POST", "path": path, "query": query,
                "auth": self.headers.get("x-api-key") or self.headers.get("x-goog-api-key"),
                "version": self.headers.get("anthropic-version"), "body": body,
            }
            with open(self.log_path, "a", encoding="utf-8") as f:
                f.write(json.dumps(entry, ensure_ascii=False) + "\n")
        text_body = raw.decode("utf-8", "replace")
        rule = next((r for r in self.rules if "match" not in r or r["match"] in text_body), {})
        if rule.get("delay"):
            time.sleep(rule["delay"])
        status = rule.get("status", 200)
        if status >= 300:
            if provider == "anthropic":
                err = {"type": "error", "error": {"type": "api_error", "message": f"stub error {status}"}}
            else:
                err = {"error": {"code": status, "message": f"stub error {status}", "status": "STUB"}}
            return self._send(status, json.dumps(err).encode())
        streaming = bool(body.get("stream")) if provider == "anthropic" else path.endswith(":streamGenerateContent")
        text = rule.get("text", DEFAULT_TEXT)
        if "json" in rule:
            text = json.dumps(rule["json"])
        tool = rule.get("tool")
        model = body.get("model") or path.rsplit("/", 1)[-1].split(":")[0]
        if provider == "anthropic":
            return self._anthropic(streaming, model, text, tool, n)
        return self._gemini(streaming, model, text, tool)

    def _anthropic(self, streaming, model, text, tool, n):
        content = []
        if text and not tool:
            content.append({"type": "text", "text": text})
        elif tool:
            if text:
                content.append({"type": "text", "text": text})
            content.append({"type": "tool_use", "id": f"toolu_stub{n}", "name": tool["name"], "input": tool.get("input", {})})
        usage = {"input_tokens": 1, "output_tokens": 1}
        msg = {"id": f"msg_stub{n}", "type": "message", "role": "assistant", "model": model, "content": content,
               "stop_reason": "tool_use" if tool else "end_turn", "stop_sequence": None, "usage": usage}
        if not streaming:
            return self._send(200, json.dumps(msg).encode())

        def ev(name, data):
            return f"event: {name}\ndata: {json.dumps(data)}\n\n"

        start = dict(msg, content=[])
        out = [ev("message_start", {"type": "message_start", "message": start})]
        for i, block in enumerate(content):
            if block["type"] == "text":
                out.append(ev("content_block_start", {"type": "content_block_start", "index": i, "content_block": {"type": "text", "text": ""}}))
                for piece in _pieces(block["text"]):
                    out.append(ev("content_block_delta", {"type": "content_block_delta", "index": i, "delta": {"type": "text_delta", "text": piece}}))
            else:
                out.append(ev("content_block_start", {"type": "content_block_start", "index": i, "content_block": {"type": "tool_use", "id": block["id"], "name": block["name"], "input": {}}}))
                out.append(ev("content_block_delta", {"type": "content_block_delta", "index": i, "delta": {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}}))
            out.append(ev("content_block_stop", {"type": "content_block_stop", "index": i}))
        out.append(ev("message_delta", {"type": "message_delta", "delta": {"stop_reason": msg["stop_reason"], "stop_sequence": None}, "usage": {"output_tokens": 1}}))
        out.append(ev("message_stop", {"type": "message_stop"}))
        self._sse(out)

    def _gemini(self, streaming, model, text, tool):
        parts = []
        if text and not tool:
            parts.append({"text": text})
        elif tool:
            parts.append({"functionCall": {"name": tool["name"], "args": tool.get("input", {})}})

        def cand(ps, last):
            c = {"content": {"role": "model", "parts": ps}, "index": 0}
            if last:
                c["finishReason"] = "STOP"
            return {"candidates": [c], "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2},
                    "modelVersion": model}

        if not streaming:
            return self._send(200, json.dumps(cand(parts, True)).encode())
        chunks = []
        if parts and "text" in parts[0]:
            pieces = _pieces(parts[0]["text"])
            for i, p in enumerate(pieces):
                chunks.append(f"data: {json.dumps(cand([{'text': p}], i == len(pieces) - 1))}\r\n\r\n")
        else:
            chunks.append(f"data: {json.dumps(cand(parts, True))}\r\n\r\n")
        self._sse(chunks)


def _pieces(text, size=12):
    return [text[i:i + size] for i in range(0, len(text), size)] or [""]


def main():
    port, log = int(sys.argv[1]), sys.argv[2]
    Handler.rules = load_rules(sys.argv[3] if len(sys.argv) > 3 else "")
    Handler.log_path = log
    open(log, "w").close()
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()


if __name__ == "__main__":
    main()
