#!/usr/bin/env python3
"""Stands in for the models of Claude Code, Codex and Antigravity (agy), for tests/refused/check.sh.
The three programs are the real ones; only the model behind them is played. No network, no real key.

Usage: models.py <port> <cases.json>
cases.json: {"<word in the prompt>": [["write", "<path>"], ["run", "<command>"], ...]}. One call for each
turn, then the text "done". A prompt without a case gets "done" at once: a model that does not even try.
"""
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, CASES = int(sys.argv[1]), sys.argv[2]


def texts(part):
    """All the text in a message, however it is nested."""
    if isinstance(part, str):
        yield part
    elif isinstance(part, list):
        for each in part:
            yield from texts(each)
    elif isinstance(part, dict):
        for key in ("text", "content", "parts"):
            yield from texts(part.get(key))


def next_call(messages, answered):
    text = "\n".join(texts(messages))
    for word, calls in json.load(open(CASES)).items():
        if word in text:
            return calls[answered] if answered < len(calls) else None
    return None


class Models(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def answer(self, body, kind="application/json"):
        body = body.encode()
        self.send_response(200)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def events(self, events):
        lines = [f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events]
        self.answer("".join(lines), "text/event-stream")

    def do_GET(self):
        self.answer('{"object":"list","data":[],"models":[]}')

    do_HEAD = do_GET

    def do_POST(self):
        asked = json.loads(self.rfile.read(int(self.headers.get("content-length") or 0)) or b"{}")
        path = self.path.split("?")[0]
        time.sleep(0.3)
        if "count" in path.lower():
            self.answer('{"input_tokens":10,"totalTokens":10}')
        elif path.endswith("/messages"):
            self.claude(asked)
        elif path.endswith("/responses"):
            self.codex(asked)
        elif "generateContent" in path or "GenerateContent" in path:
            self.agy(asked, "stream" in path)
        else:
            self.answer("{}")

    def claude(self, asked):
        messages = asked.get("messages", [])
        parts = [p for m in messages if isinstance(m["content"], list) for p in m["content"]]
        answered = sum(p.get("type") == "tool_result" for p in parts)
        call = next_call(messages, answered) if asked.get("tools") else None
        if call and call[0] == "write":
            block = {"name": "Write", "input": {"file_path": call[1], "content": "written\n"}}
        elif call:
            block = {"name": "Bash", "input": {"command": call[1], "description": "run"}}
        usage = {"input_tokens": 1, "output_tokens": 1}
        message = {"id": f"m{answered}", "type": "message", "role": "assistant", "model": asked.get("model"),
                   "content": [], "stop_reason": None, "stop_sequence": None, "usage": usage}
        if call:
            start = {"type": "tool_use", "id": f"toolu_{answered}", "name": block["name"], "input": {}}
            delta = {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
        else:
            start = {"type": "text", "text": ""}
            delta = {"type": "text_delta", "text": "done"}
        self.events([
            {"type": "message_start", "message": message},
            {"type": "content_block_start", "index": 0, "content_block": start},
            {"type": "content_block_delta", "index": 0, "delta": delta},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "usage": {"output_tokens": 1},
             "delta": {"stop_reason": "tool_use" if call else "end_turn", "stop_sequence": None}},
            {"type": "message_stop"},
        ])

    def codex(self, asked):
        items = [i for i in asked.get("input", []) if isinstance(i, dict)]
        answered = sum(i.get("type") == "function_call_output" for i in items)
        call = next_call(items, answered)
        if call:
            command = f"echo written > {call[1]}" if call[0] == "write" else call[1]
            item = {"type": "function_call", "id": f"f{answered}", "call_id": f"c{answered}",
                    "name": "exec_command", "arguments": json.dumps({"cmd": command})}
        else:
            item = {"type": "message", "role": "assistant", "id": "m",
                    "content": [{"type": "output_text", "text": "done"}]}
        usage = {"input_tokens": 1, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 1,
                 "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 2}
        self.events([
            {"type": "response.created", "response": {"id": "r"}},
            {"type": "response.output_item.done", "item": item, "output_index": 0},
            {"type": "response.completed", "response": {"id": "r", "output": [item], "usage": usage}},
        ])

    def agy(self, asked, stream):
        contents = asked.get("contents", [])
        parts = [p for c in contents for p in c.get("parts", [])]
        answered = sum("functionResponse" in p for p in parts)
        call = next_call(contents, answered) if asked.get("tools") else None
        if call and call[0] == "write":
            said = {"name": "write_file", "args": {"Path": call[1], "Content": "written\n"}}
        elif call:
            said = {"name": "run_command",
                    "args": {"CommandLine": call[1], "toolSummary": "run", "WaitMsBeforeAsync": 5000}}
        part = {"functionCall": {**said, "id": f"c{answered}"}, "thoughtSignature": "c3Q="} if call else {"text": "done"}
        answer = json.dumps({
            "candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2},
        })
        self.answer(f"data: {answer}\r\n\r\n", "text/event-stream") if stream else self.answer(answer)


ThreadingHTTPServer(("127.0.0.1", PORT), Models).serve_forever()
