#!/usr/bin/env python3
"""
HRPC macOS MLX OpenAI-compatible Server (M4 16 GB tuned).

Supports:
  - Aliases:
      qwen4b  -> CrabMeatPot/Huihui-Qwen3.5-4B-abliterated-4bit-mlx (default: nothink, ~3.65 GB peak)
      gemma4  -> McG-221/gemma-4-E4B-it-heretic-mlx-4Bit (default: budget-forced think=192, ~4.74 GB peak)
      qwen9b  -> mlx-community/Qwen3.5-9B-MLX-4bit (default: nothink, ~6.59 GB peak)
  - Two-stage KV-cache-reused (`make_prompt_cache`) budget-forced thinking:
      Stage 1 generates up to `think_budget` CoT tokens, force-appends `</think>` or `<channel|>`,
      and Stage 2 immediately generates clean visible answer tokens on the SAME KV cache (zero re-prefill).
  - Automatic idle unload (`HRPC_MLX_IDLE_UNLOAD_SECS`, default 600s) with `mx.metal.clear_cache()`.
"""

from __future__ import annotations

import json
import os
import re
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

os.environ.setdefault("HF_HOME", "/Volumes/External/hrpc/hf_cache")

HOST = os.environ.get("HRPC_MLX_HOST", "127.0.0.1")
PORT = int(os.environ.get("HRPC_MLX_PORT", "18080"))
IDLE_UNLOAD_SECS = int(os.environ.get("HRPC_MLX_IDLE_UNLOAD_SECS", "600"))
DEFAULT_MODEL_KEY = os.environ.get("HRPC_MLX_MODEL", "qwen4b")

MODEL_ALIASES: dict[str, str] = {
    "qwen4b": "CrabMeatPot/Huihui-Qwen3.5-4B-abliterated-4bit-mlx",
    "gemma4": "McG-221/gemma-4-E4B-it-heretic-mlx-4Bit",
    "qwen9b": "mlx-community/Qwen3.5-9B-MLX-4bit",
}


def resolve_model_id(name: str | None) -> str:
    raw = (name or DEFAULT_MODEL_KEY).strip()
    return MODEL_ALIASES.get(raw.lower(), raw)


def is_gemma4(model_id: str) -> bool:
    return "gemma-4" in model_id.lower() or "gemma4" in model_id.lower()


def list_cached_models() -> list[str]:
    hub = os.path.join(os.environ.get("HF_HOME", "/Volumes/External/hrpc/hf_cache"), "hub")
    out: list[str] = []
    try:
        for name in os.listdir(hub):
            if name.startswith("models--"):
                out.append(name[len("models--") :].replace("--", "/"))
    except OSError:
        return []
    out.sort()
    return out


def strip_thought_blocks(text: str) -> str:
    s = re.sub(r"<think>.*?</think>", "", text, flags=re.DOTALL)
    s = re.sub(r"<\|channel>thought.*?<channel\|>", "", s, flags=re.DOTALL)
    if "<think>" in s:
        s = s.split("<think>", 1)[0]
    if "<|channel>thought" in s:
        s = s.split("<|channel>thought", 1)[0]
    return s.strip()


class MlxEngine:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.model: Any = None
        self.tokenizer: Any = None
        self.model_id: str | None = None
        self.last_used = time.time()

    def ensure_loaded(self, model_id: str) -> None:
        import mlx.core as mx
        import mlx_lm.utils as mlx_utils
        from mlx_lm import load

        # Compatibility alias for Qwen3.5 text-only configs on mlx-lm 0.32.x.
        if hasattr(mlx_utils, "MODEL_REMAPPING"):
            mlx_utils.MODEL_REMAPPING.setdefault("qwen3_5_text", "qwen3_5")

        if self.model is not None and self.model_id == model_id:
            self.last_used = time.time()
            return
        self.unload()
        model, tokenizer = load(model_id)
        self.model = model
        self.tokenizer = tokenizer
        self.model_id = model_id
        self.last_used = time.time()
        mx.eval()

    def unload(self) -> bool:
        if self.model is None:
            return False
        self.model = None
        self.tokenizer = None
        self.model_id = None
        try:
            import gc
            import mlx.core as mx

            gc.collect()
            mx.metal.clear_cache()
        except Exception:
            pass
        return True

    def maybe_idle_unload(self) -> None:
        if IDLE_UNLOAD_SECS <= 0:
            return
        with self._lock:
            if self.model is not None and (time.time() - self.last_used) >= IDLE_UNLOAD_SECS:
                self.unload()

    def _build_prompt(self, messages: list[dict[str, Any]], enable_thinking: bool) -> str:
        tok = self.tokenizer
        if hasattr(tok, "apply_chat_template"):
            try:
                return tok.apply_chat_template(
                    messages,
                    tokenize=False,
                    add_generation_prompt=True,
                    enable_thinking=enable_thinking,
                )
            except TypeError:
                return tok.apply_chat_template(
                    messages,
                    tokenize=False,
                    add_generation_prompt=True,
                )
        return "\n".join(f"{m.get('role', 'user')}: {m.get('content', '')}" for m in messages) + "\nassistant:"

    def generate_chat(
        self,
        model_id: str,
        messages: list[dict[str, Any]],
        max_tokens: int = 256,
        think_budget: int | None = None,
        enable_thinking: bool | None = None,
    ) -> dict[str, Any]:
        import mlx.core as mx
        from mlx_lm.generate import generate_step
        from mlx_lm.models.cache import make_prompt_cache

        gemma = is_gemma4(model_id)
        if enable_thinking is None:
            enable_thinking = gemma
        if think_budget is None:
            think_budget = 192 if enable_thinking else 0

        t0 = time.time()
        with self._lock:
            self.ensure_loaded(model_id)
            tok = self.tokenizer
            model = self.model
            prompt_text = self._build_prompt(messages, enable_thinking=bool(enable_thinking))
            prompt_ids = tok.encode(prompt_text)
            if not isinstance(prompt_ids, list):
                prompt_ids = list(prompt_ids)
            prompt_arr = mx.array(prompt_ids, dtype=mx.uint32)

            eos_ids: set[int] = set()
            if getattr(tok, "eos_token_id", None) is not None:
                eos_ids.add(int(tok.eos_token_id))
            for attr in ("eos_token_ids",):
                vals = getattr(tok, attr, None)
                if vals:
                    eos_ids.update(int(x) for x in vals)

            # Budget-forced two-stage thinking on a single KV cache (no re-prefill).
            if enable_thinking and think_budget > 0:
                cache = make_prompt_cache(model)
                close_tag = "<channel|>" if gemma else "</think>"
                thought_tokens: list[int] = []
                closed = False
                for token, _ in generate_step(prompt_arr, model, max_tokens=think_budget, prompt_cache=cache):
                    tid = int(token)
                    thought_tokens.append(tid)
                    decoded = tok.decode(thought_tokens)
                    if close_tag in decoded:
                        closed = True
                        break
                    if tid in eos_ids:
                        break
                if closed:
                    ans_prompt = mx.array(tok.encode("\n"), dtype=mx.uint32)
                else:
                    ans_prompt = mx.array(tok.encode(f"\n{close_tag}\n"), dtype=mx.uint32)
                answer_tokens: list[int] = []
                for token, _ in generate_step(ans_prompt, model, max_tokens=max_tokens, prompt_cache=cache):
                    tid = int(token)
                    if tid in eos_ids:
                        break
                    answer_tokens.append(tid)
                raw_answer = tok.decode(answer_tokens)
                content = strip_thought_blocks(raw_answer)
                completion_tokens = len(thought_tokens) + len(answer_tokens)
            else:
                out_tokens: list[int] = []
                for token, _ in generate_step(prompt_arr, model, max_tokens=max_tokens):
                    tid = int(token)
                    if tid in eos_ids:
                        break
                    out_tokens.append(tid)
                content = strip_thought_blocks(tok.decode(out_tokens))
                completion_tokens = len(out_tokens)

            self.last_used = time.time()

        elapsed_ms = int((time.time() - t0) * 1000)
        return {
            "id": f"chatcmpl-hrpc-{int(time.time())}",
            "object": "chat.completion",
            "created": int(time.time()),
            "model": model_id,
            "choices": [
                {
                    "index": 0,
                    "message": {"role": "assistant", "content": content},
                    "finish_reason": "stop",
                }
            ],
            "usage": {
                "prompt_tokens": len(prompt_ids),
                "completion_tokens": completion_tokens,
                "total_tokens": len(prompt_ids) + completion_tokens,
            },
            "hrpc_latency_ms": elapsed_ms,
        }


ENGINE = MlxEngine()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt: str, *args: Any) -> None:
        return

    def _send_json(self, code: int, payload: dict[str, Any]) -> None:
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self) -> None:
        if self.path.startswith("/health"):
            self._send_json(
                200,
                {
                    "ok": True,
                    "loaded": ENGINE.model is not None,
                    "active_model": ENGINE.model_id,
                    "idle_unload_secs": IDLE_UNLOAD_SECS,
                    "cached_models": list_cached_models(),
                },
            )
            return
        if self.path.startswith("/v1/models"):
            data = [{"id": v, "object": "model", "alias": k} for k, v in MODEL_ALIASES.items()]
            self._send_json(200, {"object": "list", "data": data})
            return
        self._send_json(404, {"ok": False, "error": "not found"})

    def do_POST(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        if self.path.startswith("/unload"):
            unloaded = False
            with ENGINE._lock:
                unloaded = ENGINE.unload()
            self._send_json(200, {"ok": True, "unloaded": unloaded})
            return
        if self.path.startswith("/v1/chat/completions"):
            try:
                model_id = resolve_model_id(body.get("model"))
                messages = body.get("messages") or []
                max_tokens = int(body.get("max_tokens", 256))
                ctk = body.get("chat_template_kwargs") or {}
                enable_thinking = ctk.get("enable_thinking")
                think_budget = body.get("think_budget")
                if think_budget is not None:
                    think_budget = int(think_budget)
                resp = ENGINE.generate_chat(
                    model_id=model_id,
                    messages=messages,
                    max_tokens=max_tokens,
                    think_budget=think_budget,
                    enable_thinking=enable_thinking,
                )
                self._send_json(200, resp)
            except Exception as exc:
                self._send_json(500, {"ok": False, "error": str(exc)})
            return
        self._send_json(404, {"ok": False, "error": "not found"})


def _idle_loop() -> None:
    while True:
        time.sleep(30)
        ENGINE.maybe_idle_unload()


def main() -> None:
    threading.Thread(target=_idle_loop, daemon=True).start()
    server = ThreadingHTTPServer((HOST, PORT), Handler)
    server.serve_forever()


if __name__ == "__main__":
    main()
