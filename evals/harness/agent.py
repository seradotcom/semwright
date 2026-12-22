"""Model-agnostic tool loop for evals.

A provider turns (system, messages, tools) into the next assistant step; the loop executes tool calls
through a caller-supplied function and records every step. Providers:

- `anthropic`: Messages API, key in ANTHROPIC_API_KEY, or in GitHub Actions a short-lived token
  from workload identity federation (see `FederatedToken`).
- `openai`: Chat Completions API, key in OPENAI_API_KEY.
- `scripted`: a fixed reference plan (a generator) used by CI to prove the task and its checks.

Only the standard library is used so the harness runs anywhere Python 3.10+ does.
"""
from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import Callable, Iterator

DEFAULT_MAX_TURNS = 30
REQUEST_TIMEOUT = 600


@dataclass
class ToolCall:
    id: str
    name: str
    args: dict


@dataclass
class Step:
    text: str
    calls: list[ToolCall]
    input_tokens: int | None = None
    output_tokens: int | None = None
    stop: str = "end_turn"
    cache_read_tokens: int | None = None  # both are part of input_tokens
    cache_write_tokens: int | None = None


@dataclass
class Transcript:
    provider: str
    model: str
    turns: int = 0
    stop: str = "unknown"
    input_tokens: int | None = None
    output_tokens: int | None = None
    cache_read_tokens: int | None = None
    cache_write_tokens: int | None = None
    events: list[dict] = field(default_factory=list)
    final_text: str = ""


def _post(url: str, headers: Callable[[], dict], body: dict, attempts: int = 5) -> dict:
    """`headers` is called for every attempt, so a retry never sends an expired token."""
    data = json.dumps(body).encode()
    for attempt in range(attempts):
        request = urllib.request.Request(url, data=data, headers={"content-type": "application/json", **headers()})
        try:
            with urllib.request.urlopen(request, timeout=REQUEST_TIMEOUT) as response:
                return json.loads(response.read())
        except urllib.error.HTTPError as error:
            if error.code in (429, 500, 502, 503, 529) and attempt < attempts - 1:
                time.sleep(2 ** attempt * 5)
                continue
            # Only the provider's error type is kept: the body can echo request details and the
            # message ends up in run records that CI uploads.
            raise RuntimeError(f"model API returned HTTP {error.code} ({_error_type(error)})") from None
    raise RuntimeError("model API kept failing")


def _error_type(error: urllib.error.HTTPError) -> str:
    try:
        body = json.loads(error.read(65536))
        kind = body.get("error", {}).get("type") if isinstance(body, dict) else None
    except (ValueError, OSError, AttributeError):
        kind = None
    return kind if isinstance(kind, str) and kind.replace("_", "").isalnum() and len(kind) <= 64 else "unknown error"


class FederatedToken:
    """Anthropic access token exchanged for the GitHub Actions identity token of this job.

    No key is stored. Each access token lives about ten minutes, so it is renewed during a run.
    GitHub's identity token is accepted once, so every exchange asks for a new one."""

    AUDIENCE = "https://api.anthropic.com"
    EXCHANGE = "https://api.anthropic.com/v1/oauth/token"
    RENEW_BEFORE_S = 180
    ATTEMPTS = 3
    IDS = {
        "federation_rule_id": "ANTHROPIC_FEDERATION_RULE_ID",
        "organization_id": "ANTHROPIC_ORGANIZATION_ID",
        "service_account_id": "ANTHROPIC_SERVICE_ACCOUNT_ID",
        "workspace_id": "ANTHROPIC_WORKSPACE_ID",
    }

    def __init__(self):
        self.ids = {name: os.environ.get(variable, "") for name, variable in self.IDS.items()}
        self.request_url = os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL", "")
        self.request_token = os.environ.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "")
        missing = [self.IDS[name] for name, value in self.ids.items() if not value]
        if not self.request_url or not self.request_token:
            missing.append("the id-token: write permission of a GitHub Actions job")
        if missing:
            raise RuntimeError("no Anthropic credentials: set ANTHROPIC_API_KEY, or for federation " + ", ".join(missing))
        self.token, self.renew_at = "", 0.0

    def _identity(self) -> str:
        url = f"{self.request_url}&audience={urllib.parse.quote(self.AUDIENCE, safe='')}"
        request = urllib.request.Request(url, headers={"authorization": f"Bearer {self.request_token}"})
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return json.loads(response.read())["value"]
        except urllib.error.HTTPError as error:
            raise RuntimeError(f"GitHub identity token request returned HTTP {error.code}") from None

    def _exchange(self) -> dict:
        for attempt in range(self.ATTEMPTS):
            try:
                return _post(self.EXCHANGE, dict, {
                    "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
                    "assertion": self._identity(),
                    **self.ids,
                }, attempts=1)
            except (RuntimeError, OSError):
                if attempt == self.ATTEMPTS - 1:
                    raise
                time.sleep(2 ** attempt * 2)

    def get(self) -> str:
        if time.monotonic() >= self.renew_at:
            started = time.monotonic()
            reply = self._exchange()
            self.token = reply["access_token"]
            self.renew_at = started + max(int(reply["expires_in"]) - self.RENEW_BEFORE_S, 0)
        return self.token


class AnthropicProvider:
    name = "anthropic"

    def __init__(self, model: str, max_tokens: int = 16000):  # includes the model's thinking
        self.model, self.max_tokens = model, max_tokens
        self.key = os.environ.get("ANTHROPIC_API_KEY")
        self.federated = None if self.key else FederatedToken()
        self.messages: list[dict] = []

    def start(self, system: str, prompt: str, tools: list) -> None:
        self.system = system
        self.tools = [{"name": t.name, "description": t.description, "input_schema": t.input_schema} for t in tools]
        self.messages = [{"role": "user", "content": prompt}]

    def _auth(self) -> dict:
        return {"x-api-key": self.key} if self.key else {"authorization": f"Bearer {self.federated.get()}"}

    def step(self) -> Step:
        # Each turn resends the whole conversation; the cache makes the repeated part cheap.
        body = {"model": self.model, "max_tokens": self.max_tokens, "cache_control": {"type": "ephemeral"},
                "system": self.system, "tools": self.tools, "messages": self.messages}
        reply = _post("https://api.anthropic.com/v1/messages", lambda: {**self._auth(), "anthropic-version": "2023-06-01"}, body)
        self.messages.append({"role": "assistant", "content": reply["content"]})
        text = "".join(block.get("text", "") for block in reply["content"] if block["type"] == "text")
        calls = [ToolCall(block["id"], block["name"], block.get("input") or {}) for block in reply["content"] if block["type"] == "tool_use"]
        usage = reply.get("usage", {})
        read, written = usage.get("cache_read_input_tokens") or 0, usage.get("cache_creation_input_tokens") or 0
        # The API reports only the uncached part as input_tokens; records keep the full prompt size.
        sent = None if usage.get("input_tokens") is None else usage["input_tokens"] + read + written
        stop = reply.get("stop_reason") or "end_turn"
        # A reply cut short (max_tokens, refusal) can hold incomplete calls, so none of them run.
        return Step(text, calls if stop == "tool_use" else [], sent, usage.get("output_tokens"), stop, read, written)

    def results(self, results: list[tuple[ToolCall, str, bool]]) -> None:
        self.messages.append({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": call.id, "content": text, "is_error": is_error} for call, text, is_error in results
        ]})


class OpenAIProvider:
    name = "openai"

    def __init__(self, model: str, max_tokens: int = 4096):
        self.model, self.max_tokens = model, max_tokens
        self.key = os.environ.get("OPENAI_API_KEY")
        if not self.key:
            raise RuntimeError("OPENAI_API_KEY is not set")

    def start(self, system: str, prompt: str, tools: list) -> None:
        self.tools = [{"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.input_schema}} for t in tools]
        self.messages = [{"role": "system", "content": system}, {"role": "user", "content": prompt}]

    def step(self) -> Step:
        body = {"model": self.model, "max_completion_tokens": self.max_tokens, "tools": self.tools, "messages": self.messages}
        reply = _post("https://api.openai.com/v1/chat/completions", lambda: {"authorization": f"Bearer {self.key}"}, body)
        message = reply["choices"][0]["message"]
        finish = reply["choices"][0].get("finish_reason")
        self.messages.append({key: value for key, value in message.items() if key in ("role", "content", "tool_calls")})
        calls = []
        for call in message.get("tool_calls") or []:
            try:
                args = json.loads(call["function"]["arguments"] or "{}")
            except json.JSONDecodeError:
                args = {"__unparseable__": call["function"]["arguments"]}
            calls.append(ToolCall(call["id"], call["function"]["name"], args))
        usage = reply.get("usage", {})
        cut_short = finish in ("length", "content_filter")
        return Step(message.get("content") or "", [] if cut_short else calls, usage.get("prompt_tokens"),
                    usage.get("completion_tokens"), finish if cut_short else "end_turn")

    def results(self, results: list[tuple[ToolCall, str, bool]]) -> None:
        for call, text, _is_error in results:
            self.messages.append({"role": "tool", "tool_call_id": call.id, "content": text})


class ScriptedProvider:
    """Replays a reference plan. The plan is a generator: it yields (tool name, args) and receives the
    tool result text for each call, so later calls can use refs returned by earlier ones."""

    name = "scripted"

    def __init__(self, model: str, plan: Callable[[], Iterator[tuple[str, dict]]]):
        self.model, self.plan = model, plan
        self.counter = 0

    def start(self, system: str, prompt: str, tools: list) -> None:
        self.generator = self.plan()
        self.pending = None

    def _next(self, value):
        try:
            return self.generator.send(value) if value is not None else next(self.generator)
        except StopIteration:
            return None

    def step(self) -> Step:
        planned = self._next(self.pending)
        self.pending = None
        if planned is None:
            return Step("Done.", [])
        self.counter += 1
        name, args = planned
        return Step("", [ToolCall(f"call_{self.counter}", name, args)])

    def results(self, results: list[tuple[ToolCall, str, bool]]) -> None:
        self.pending = results[-1][1]


def provider_for(name: str, model: str, plan=None):
    if name == "anthropic":
        return AnthropicProvider(model)
    if name == "openai":
        return OpenAIProvider(model)
    if name == "scripted":
        return ScriptedProvider(model, plan)
    raise ValueError(f"unknown provider {name}")


def run_loop(provider, system: str, prompt: str, tools: list, execute: Callable, max_turns: int = DEFAULT_MAX_TURNS) -> Transcript:
    """`execute(tool, args)` returns an object with `.text` and `.status` ('ok', 'error', ...)."""
    by_name = {tool.name: tool for tool in tools}
    transcript = Transcript(provider.name, provider.model)
    provider.start(system, prompt, tools)
    for _ in range(max_turns):
        step = provider.step()
        transcript.turns += 1
        for attribute in ("input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens"):
            value = getattr(step, attribute)
            if value is not None:
                setattr(transcript, attribute, (getattr(transcript, attribute) or 0) + value)
        if step.text:
            transcript.events.append({"type": "text", "text": step.text})
        if not step.calls:
            transcript.stop, transcript.final_text = step.stop, step.text
            return transcript
        results = []
        for call in step.calls:
            tool = by_name.get(call.name)
            started = time.monotonic()
            if tool is None:
                text, status = json.dumps({"error": {"code": "NotFound", "message": f"unknown tool {call.name}"}}), "error"
            else:
                outcome = execute(tool, call.args)
                text, status = outcome.text, outcome.status
            transcript.events.append({
                "type": "tool", "name": call.name, "args": call.args, "status": status,
                "result": text, "ms": round((time.monotonic() - started) * 1000),
            })
            results.append((call, text, status != "ok"))
        provider.results(results)
    transcript.stop = "max_turns"
    return transcript
