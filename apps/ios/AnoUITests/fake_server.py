"""UI テスト用の、決まった答えを返す模擬の Responses API。

    python3 apps/ios/AnoUITests/fake_server.py

発言に write・fetch・slow を含めると、ファイルの書き込み・承認の要る呼び出し・
遅い返答になる。ふだんはこの Mac からだけ接続できる。実機から試すときは、
この Mac のアドレス（192.168.x.x）を引数で渡す。
"""
import json, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
MD = "こんにちは。これは**読み上げ**と表示を確かめるための返答です。\n\n## 箇条書き\n\n- 一つ目の項目です。\n- 二つ目は[リンク](https://example.com)です。\n\n```swift\nprint(\"コードは読みません\")\n```\n\n| 名前 | 値 |\n|---|---|\n| A | 1 |\n\n以上で、今日の報告を終わります。"
class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"
    def log_message(self, f, *a): print(f % a, flush=True)
    def do_GET(self):
        b = json.dumps({"data": [{"id": "fake-model"}, {"id": "other-model"}]}).encode() if self.path.endswith("/models") else b"{}"
        self.send_response(200 if self.path.endswith("/models") else 404); self.send_header("content-type", "application/json"); self.end_headers(); self.wfile.write(b)
    def do_POST(self):
        p = json.loads(self.rfile.read(int(self.headers["content-length"])))
        last = p["input"][-1]
        print("tools:", sorted(t.get("name", "") for t in p.get("tools", [])), flush=True)
        print("last:", json.dumps(last, ensure_ascii=False)[:1500], flush=True)
        text = ""
        if last.get("role") == "user":
            c = last["content"]; text = c if isinstance(c, str) else c[0].get("text", "")
        call = lambda n, a: [{"type": "function_call", "id": "f", "call_id": "c%d" % time.time_ns(), "name": n, "arguments": json.dumps(a, ensure_ascii=False)}]
        out = None
        # 本物のモデルと同じく、tool は tool_search で選んでから使う。
        before = json.dumps(p["input"][-2:-1])
        if "write" in text: out = call("tool_search", {"query": "workspace_write"})
        elif "fetch" in text: out = call("tool_search", {"query": "web_fetch"})
        elif "tool_search" in before and "workspace_write" in before: out = call("workspace_write", {"path": "memo.txt", "content": "iPhone から書きました\n"})
        elif "tool_search" in before: out = call("web_fetch", {"url": "https://example.com/"})
        self.send_response(200); self.send_header("content-type", "text/event-stream"); self.end_headers()
        ev = lambda o: (self.wfile.write(f"event: {o['type']}\ndata: {json.dumps(o, ensure_ascii=False)}\n\n".encode()), self.wfile.flush())
        if out is None:
            answer = MD if last.get("role") == "user" else "tool の結果を受け取りました。作業はこれで完了です。"
            for i in range(0, len(answer), 4):
                ev({"type": "response.output_text.delta", "delta": answer[i:i+4]}); time.sleep(0.15 if "slow" in text else 0.02)
            out = [{"type": "message", "id": "m", "role": "assistant", "content": [{"type": "output_text", "text": answer}]}]
            ev({"type": "response.output_text.done", "text": answer})
        for o in out: ev({"type": "response.output_item.done", "item": o})
        ev({"type": "response.completed", "response": {"id": "r", "status": "completed", "output": out, "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}}})
ThreadingHTTPServer((sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1", 18234), H).serve_forever()
