from __future__ import annotations

from collections.abc import Callable
import http.server
import json
import socket
import sys
import threading
import time
from typing import Any


PROBE_ANSWER: dict[str, Any] = {"text": "Available."}


def is_model_probe(body: dict[str, Any]) -> bool:
    return body.get("max_tokens") == 1 and not body.get("tools")


def is_utility(body: dict[str, Any]) -> bool:
    return not body.get("tools")


def requested(body: dict[str, Any]) -> bool:
    return bool(body.get("stream"))


def always(_body: dict[str, Any]) -> bool:
    return True


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_: Any) -> None:
        return

    def read_json(self) -> Any:
        length = int(self.headers.get("content-length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            return json.loads(raw or b"{}")
        except json.JSONDecodeError:
            return {}

    def reply(self, status: int, body: Any) -> None:
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def stream(self, events: list[dict[str, Any]]) -> None:
        payload = b"".join(
            b"data: " + json.dumps(event).encode() + b"\n\n" for event in events
        ) + b"data: [DONE]\n\n"
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class Server(http.server.ThreadingHTTPServer):
    def handle_error(self, request: Any, client_address: Any) -> None:
        if isinstance(sys.exc_info()[1], OSError):
            return
        super().handle_error(request, client_address)


class Loopback:
    def __init__(self, handler: type[Handler]) -> None:
        self.server = Server(("127.0.0.1", 0), handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}"

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class ClosedPort:
    def __init__(self) -> None:
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.socket.bind(("127.0.0.1", 0))

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.socket.getsockname()[1]}"

    def close(self) -> None:
        self.socket.close()


class Backend(Loopback):
    def __init__(
        self,
        responses: list[dict[str, Any]] | None = None,
        *,
        stream: Callable[[dict[str, Any]], bool] = requested,
        utility: bool = False,
        probe: bool = False,
        scripted_usage: bool = False,
    ) -> None:
        self.responses: list[dict[str, Any]] = list(responses or [])
        self.utility: list[dict[str, Any]] = []
        self.bodies: list[Any] = []
        self.streams = stream
        self.routes_utility = utility
        self.answers_probe = probe
        self.scripted_usage = scripted_usage
        self.lock = threading.Lock()
        backend = self

        class ChatHandler(Handler):
            def do_GET(self) -> None:  # noqa: N802
                backend.get(self, self.path.split("?", 1)[0].rstrip("/"))

            def do_POST(self) -> None:  # noqa: N802
                body = self.read_json()
                path = self.path.split("?", 1)[0].rstrip("/")
                if path.endswith("/chat/completions"):
                    backend.complete(self, body)
                else:
                    backend.post(self, path, body)

            def do_DELETE(self) -> None:  # noqa: N802
                backend.delete(self, self.path.split("?", 1)[0].rstrip("/"))

        super().__init__(ChatHandler)

    def get(self, handler: Handler, path: str) -> None:
        handler.reply(404, {"error": "not found"})

    def post(self, handler: Handler, path: str, body: Any) -> None:
        handler.reply(404, {"error": "not found"})

    def delete(self, handler: Handler, path: str) -> None:
        handler.reply(404, {"error": "not found"})

    def keep(self, body: Any) -> None:
        self.bodies.append(body)

    def complete(self, handler: Handler, body: Any) -> None:
        with self.lock:
            self.keep(body)
            if self.answers_probe and is_model_probe(body):
                response = PROBE_ANSWER
            elif self.routes_utility and is_utility(body):
                response = self.utility.pop(0) if self.utility else {"text": "Oracle title"}
            else:
                response = self.responses.pop(0) if self.responses else {"text": "Done."}
        if response.get("delay"):
            time.sleep(float(response["delay"]))
        if response.get("status"):
            handler.reply(response["status"], response.get("body", {}))
            return
        model = str(body.get("model", "model"))
        if self.streams(body):
            handler.stream(chunks(response, model))
            return
        answer = completion(response, model)
        if not self.scripted_usage:
            answer["usage"] = usage({})
        handler.reply(200, answer)


def usage(response: dict[str, Any]) -> dict[str, Any]:
    prompt = response.get("promptTokens", 10)
    completion_tokens = response.get("completionTokens", 5)
    body: dict[str, Any] = {
        "prompt_tokens": prompt,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt + completion_tokens,
    }
    if "cachedTokens" in response:
        body["prompt_tokens_details"] = {"cached_tokens": response["cachedTokens"]}
    return body


def tool_calls(response: dict[str, Any]) -> list[dict[str, Any]]:
    return [
        {
            "id": call.get("id", f"call_{index}"),
            "type": "function",
            "index": index,
            "function": {
                "name": call["name"],
                "arguments": call["raw"] if "raw" in call else json.dumps(call.get("arguments", {})),
            },
        }
        for index, call in enumerate(response.get("toolCalls", []))
    ]


def text_pieces(response: dict[str, Any]) -> list[str]:
    text = response.get("text")
    if isinstance(text, list):
        return text
    return [text] if text else []


def finish_reason(response: dict[str, Any]) -> str:
    return "tool_calls" if response.get("toolCalls") else response.get("finish", "stop")


def chunks(response: dict[str, Any], model: str) -> list[dict[str, Any]]:
    served: list[dict[str, Any]] = []

    def chunk(delta: dict[str, Any], finish: str | None = None, with_usage: bool = False) -> None:
        body: dict[str, Any] = {
            "id": "cmpl-oracle",
            "object": "chat.completion.chunk",
            "created": 1_700_000_000,
            "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        }
        if with_usage:
            body["usage"] = usage(response)
        served.append(body)

    chunk({"role": "assistant", "content": ""})
    if response.get("reasoning"):
        chunk({"content": [{"type": "thinking", "thinking": [
            {"type": "text", "text": response["reasoning"]}]}]})
    for piece in text_pieces(response):
        chunk({"content": piece})
    for call in tool_calls(response):
        chunk({"tool_calls": [call]})
    chunk({"content": ""}, finish=finish_reason(response), with_usage=True)
    return served


def completion(response: dict[str, Any], model: str) -> dict[str, Any]:
    message: dict[str, Any] = {"role": "assistant", "content": "".join(text_pieces(response))}
    if response.get("toolCalls"):
        message["tool_calls"] = tool_calls(response)
    return {
        "id": "cmpl-oracle",
        "object": "chat.completion",
        "created": 1_700_000_000,
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason(response)}],
        "usage": usage(response),
    }
