"""
helios-agent BFCL Handler
=========================

Plugs helios-agent into the Berkeley Function Calling Leaderboard (BFCL) evaluation
framework as a first-class model handler.

Architecture
------------
BFCL calls `inference(test_question, func_docs, ...)` for each test case and
expects raw tool-call JSON back.  Since helios is an agent (not a raw model API),
we bypass the full agent loop and call the underlying provider directly —
the same provider helios uses at runtime — so the results reflect exactly what
the model produces when exposed to the helios prompt format.

Two evaluation modes
--------------------
1. **Direct provider mode** (default, fast):
   Calls the configured helios provider (Anthropic, Bedrock, OpenAI, Gemini, etc.)
   directly using Python's `requests` library.  No Rust binary required.

2. **Binary proxy mode** (--mode binary):
   Passes prompts through the compiled helios binary in one-shot mode.
   Slower but tests the full stack end-to-end including Rust serialization.

Usage
-----
    # Direct mode — fast, uses API keys from environment
    python handler.py --mode direct --model claude-haiku-4-5 --test-category simple_python

    # Binary mode — full-stack
    python handler.py --mode binary --test-category simple_python,parallel

Environment variables
---------------------
    ANTHROPIC_API_KEY, OPENAI_API_KEY, GROQ_API_KEY, GEMINI_API_KEY,
    DEEPSEEK_API_KEY, XAI_API_KEY, AZURE_OPENAI_API_KEY, AWS credentials
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

# ── Provider detection (mirrors helios-cli/src/main.rs) ─────────────────────

def detect_provider() -> tuple[str, str]:
    """Return (provider_name, api_key) by scanning environment variables."""
    checks = [
        ("anthropic",  "ANTHROPIC_API_KEY"),
        ("openai",     "OPENAI_API_KEY"),
        ("openrouter", "OPENROUTER_API_KEY"),
        ("gemini",     "GEMINI_API_KEY"),
        ("groq",       "GROQ_API_KEY"),
        ("deepseek",   "DEEPSEEK_API_KEY"),
        ("xai",        "XAI_API_KEY"),
        ("azure",      "AZURE_OPENAI_API_KEY"),
    ]
    for provider, env_var in checks:
        val = os.environ.get(env_var, "")
        if val:
            return provider, val

    # AWS Bedrock
    home = Path.home()
    if (home / ".aws" / "credentials").exists():
        return "bedrock", ""

    return "ollama", ""


def default_model(provider: str) -> str:
    return {
        "anthropic":  "claude-haiku-4-5",
        "openai":     "gpt-4o-mini",
        "groq":       "llama-3.3-70b-versatile",
        "deepseek":   "deepseek-chat",
        "gemini":     "gemini-2.0-flash",
        "xai":        "grok-3-mini",
        "bedrock":    "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "openrouter": "openai/gpt-4o-mini",
        "azure":      "gpt-4o-mini",
    }.get(provider, "llama3.2")


# ── Tool schema conversion ────────────────────────────────────────────────────

import re as _re

def _sanitize_tool_name(name: str) -> str:
    """
    Sanitize a tool name to be valid for all providers.
    Bedrock requires [a-zA-Z0-9_-]+ — no dots, no spaces.
    Replace dots and spaces with underscores.
    """
    sanitized = _re.sub(r'[^a-zA-Z0-9_-]', '_', name)
    # Ensure it doesn't start with a digit
    if sanitized and sanitized[0].isdigit():
        sanitized = '_' + sanitized
    return sanitized or 'tool'

# Keep a mapping from sanitized → original name for response parsing
_name_map: dict[str, str] = {}

def bfcl_func_to_openai_tool(func_doc: dict) -> dict:
    """Convert BFCL function documentation to OpenAI tool schema."""
    orig_name = func_doc.get("name", "unknown")
    safe_name = _sanitize_tool_name(orig_name)
    _name_map[safe_name] = orig_name
    params = func_doc.get("parameters", {"type": "object", "properties": {}})
    # BFCL uses "dict" for type, OpenAI expects "object"
    if isinstance(params, dict) and params.get("type") == "dict":
        params = {**params, "type": "object"}
    return {
        "type": "function",
        "function": {
            "name":        safe_name,
            "description": func_doc.get("description", ""),
            "parameters":  params,
        }
    }


def bfcl_func_to_anthropic_tool(func_doc: dict) -> dict:
    """Convert BFCL function documentation to Anthropic tool schema."""
    orig_name = func_doc.get("name", "unknown")
    safe_name = _sanitize_tool_name(orig_name)
    _name_map[safe_name] = orig_name
    params = func_doc.get("parameters", {"type": "object", "properties": {}})
    if isinstance(params, dict) and params.get("type") == "dict":
        params = {**params, "type": "object"}
    return {
        "name":         safe_name,
        "description":  func_doc.get("description", ""),
        "input_schema": params,
    }


# ── Direct provider calls ─────────────────────────────────────────────────────

def call_anthropic(
    model: str,
    api_key: str,
    messages: list[dict],
    tools: list[dict],
    system: str = "",
) -> dict:
    """Call Anthropic Messages API directly."""
    import requests

    headers = {
        "x-api-key":        api_key,
        "anthropic-version": "2023-06-01",
        "anthropic-beta":   "prompt-caching-2024-07-31",
        "content-type":     "application/json",
    }

    body: dict[str, Any] = {
        "model":      model,
        "max_tokens": 1024,
        "messages":   messages,
        "stream":     False,
    }
    if system:
        body["system"] = system
    if tools:
        anthropic_tools = [bfcl_func_to_anthropic_tool(t) for t in tools]
        body["tools"] = anthropic_tools

    resp = requests.post(
        "https://api.anthropic.com/v1/messages",
        headers=headers,
        json=body,
        timeout=60,
    )
    resp.raise_for_status()
    return resp.json()


def call_openai_compat(
    model: str,
    api_key: str,
    base_url: str,
    messages: list[dict],
    tools: list[dict],
) -> dict:
    """Call any OpenAI-compatible endpoint."""
    import requests

    headers = {
        "Authorization": f"Bearer {api_key}",
        "Content-Type":  "application/json",
    }

    body: dict[str, Any] = {
        "model":      model,
        "max_tokens": 1024,
        "messages":   messages,
        "stream":     False,
    }
    if tools:
        body["tools"] = [bfcl_func_to_openai_tool(t) for t in tools]

    url = f"{base_url.rstrip('/')}/v1/chat/completions"
    resp = requests.post(url, headers=headers, json=body, timeout=60)
    resp.raise_for_status()
    return resp.json()


def call_gemini(
    model: str,
    api_key: str,
    messages: list[dict],
    tools: list[dict],
    system: str = "",
) -> dict:
    """Call Google Gemini REST API."""
    import requests

    contents = []
    for msg in messages:
        role = "user" if msg["role"] == "user" else "model"
        contents.append({"role": role, "parts": [{"text": msg.get("content", "")}]})

    body: dict[str, Any] = {
        "contents":        contents,
        "generationConfig": {"maxOutputTokens": 1024},
    }
    if system:
        body["systemInstruction"] = {"parts": [{"text": system}]}
    if tools:
        declarations = [
            {
                "name":        t.get("name", ""),
                "description": t.get("description", ""),
                "parameters":  t.get("parameters", {}),
            }
            for t in tools
        ]
        body["tools"] = [{"functionDeclarations": declarations}]

    url = f"https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    resp = requests.post(url, json=body, timeout=60)
    resp.raise_for_status()
    return resp.json()


# ── Response parsing ──────────────────────────────────────────────────────────

def parse_anthropic_response(resp: dict) -> str:
    """Extract tool calls or text from an Anthropic response."""
    content = resp.get("content", [])
    tool_calls = []
    text_parts = []

    for block in content:
        btype = block.get("type", "")
        if btype == "tool_use":
            tool_calls.append({
                "name":      block.get("name", ""),
                "arguments": block.get("input", {}),
            })
        elif btype == "text":
            text_parts.append(block.get("text", ""))

    if tool_calls:
        return json.dumps(tool_calls) if len(tool_calls) > 1 else json.dumps(tool_calls[0])
    return " ".join(text_parts)


def parse_openai_response(resp: dict) -> str:
    """Extract tool calls or text from an OpenAI-compat response."""
    choices = resp.get("choices", [])
    if not choices:
        return ""

    msg = choices[0].get("message", {})
    tool_calls = msg.get("tool_calls", [])

    if tool_calls:
        parsed = []
        for tc in tool_calls:
            fn = tc.get("function", {})
            args_raw = fn.get("arguments", "{}")
            try:
                args = json.loads(args_raw)
            except json.JSONDecodeError:
                args = args_raw
            parsed.append({"name": fn.get("name", ""), "arguments": args})
        return json.dumps(parsed) if len(parsed) > 1 else json.dumps(parsed[0])

    return msg.get("content", "")


def parse_gemini_response(resp: dict) -> str:
    """Extract function calls or text from a Gemini response."""
    candidates = resp.get("candidates", [])
    if not candidates:
        return ""

    parts = candidates[0].get("content", {}).get("parts", [])
    tool_calls = []
    text_parts = []

    for part in parts:
        if "functionCall" in part:
            fc = part["functionCall"]
            tool_calls.append({
                "name":      fc.get("name", ""),
                "arguments": fc.get("args", {}),
            })
        elif "text" in part:
            text_parts.append(part["text"])

    if tool_calls:
        return json.dumps(tool_calls) if len(tool_calls) > 1 else json.dumps(tool_calls[0])
    return " ".join(text_parts)


# ── System prompt (mirrors helios-cli build_system_prompt) ───────────────────

HELIOS_SYSTEM_PROMPT = """You are Helios, a helpful AI assistant with access to tools.
Be concise and direct. When you use tools, briefly explain what you are doing.
When a user asks you to call a function or tool, call it with the exact parameters specified.
Always prefer using tools when they are available and relevant.
"""


# ── Main handler class ────────────────────────────────────────────────────────

class HeliosHandler:
    """
    BFCL-compatible model handler for helios-agent.

    Implements the same interface as BFCL's built-in handlers so it can be
    dropped into the BFCL evaluation pipeline.
    """

    def __init__(
        self,
        model_name: str | None = None,
        provider:   str | None = None,
        mode:       str = "direct",  # "direct" | "binary"
        temperature: float = 0.0,
    ):
        self.mode = mode
        self.temperature = temperature

        if provider is None:
            self.provider, self.api_key = detect_provider()
        else:
            self.provider = provider.lower()
            self.api_key  = os.environ.get(
                {
                    "anthropic":  "ANTHROPIC_API_KEY",
                    "openai":     "OPENAI_API_KEY",
                    "groq":       "GROQ_API_KEY",
                    "deepseek":   "DEEPSEEK_API_KEY",
                    "gemini":     "GEMINI_API_KEY",
                    "xai":        "XAI_API_KEY",
                    "azure":      "AZURE_OPENAI_API_KEY",
                }.get(self.provider, "HELIOS_API_KEY"),
                "",
            )

        self.model = model_name or default_model(self.provider)

        # Base URL for OpenAI-compat providers
        self.base_url = {
            "openai":     "https://api.openai.com",
            "groq":       "https://api.groq.com/openai",
            "deepseek":   "https://api.deepseek.com",
            "xai":        "https://api.x.ai",
            "openrouter": "https://openrouter.ai/api",
            "ollama":     "http://localhost:11434",
        }.get(self.provider, os.environ.get("HELIOS_BASE_URL", "https://api.openai.com"))

        # Path to compiled helios binary (for binary mode)
        repo_root = Path(__file__).parent.parent.parent
        self.helios_bin = str(repo_root / "target" / "release" / "helios.exe")
        if not Path(self.helios_bin).exists():
            self.helios_bin = str(repo_root / "target" / "release" / "helios")

        print(f"[HeliosHandler] provider={self.provider} model={self.model} mode={self.mode}")

    # ── BFCL interface ────────────────────────────────────────────────────────

    def inference(
        self,
        test_question: list[dict],   # list of {"role": ..., "content": ...}
        func_docs:     list[dict],   # BFCL function documentation
        test_category: str = "",
        **kwargs,
    ) -> list[str]:
        """
        Run inference for a single BFCL test case.
        Returns a list of response strings (one per question in the batch).
        """
        results = []
        for question in test_question:
            if isinstance(question, list):
                messages = question
            elif isinstance(question, dict):
                messages = [question]
            else:
                messages = [{"role": "user", "content": str(question)}]

            try:
                if self.mode == "binary":
                    result = self._inference_binary(messages, func_docs)
                else:
                    result = self._inference_direct(messages, func_docs)
            except Exception as e:
                result = json.dumps({"error": str(e)})

            results.append(result)
        return results

    def decode_ast(self, result: str, language: str = "Python") -> list:
        """
        Parse a raw inference result into the BFCL AST format.
        Expected output: [{"func_name": ..., "arguments": {...}}, ...]
        """
        result = result.strip()

        # Try direct JSON parse
        try:
            parsed = json.loads(result)
            if isinstance(parsed, dict):
                return [self._normalise_tool_call(parsed)]
            if isinstance(parsed, list):
                return [self._normalise_tool_call(tc) for tc in parsed]
        except json.JSONDecodeError:
            pass

        # Try extracting JSON from markdown code block
        code_match = re.search(r"```(?:json)?\s*([\s\S]*?)```", result)
        if code_match:
            try:
                parsed = json.loads(code_match.group(1).strip())
                if isinstance(parsed, dict):
                    return [self._normalise_tool_call(parsed)]
                if isinstance(parsed, list):
                    return [self._normalise_tool_call(tc) for tc in parsed]
            except json.JSONDecodeError:
                pass

        # Try extracting first {...} block
        brace_match = re.search(r"\{.*\}", result, re.DOTALL)
        if brace_match:
            try:
                parsed = json.loads(brace_match.group())
                return [self._normalise_tool_call(parsed)]
            except json.JSONDecodeError:
                pass

        # Fallback: return raw
        return [{"func_name": "unknown", "arguments": {"raw": result}}]

    def decode_execute_ast(self, result: str, language: str = "Python") -> list:
        """Same as decode_ast but for executable format."""
        return self.decode_ast(result, language)

    # ── Internal inference ────────────────────────────────────────────────────

    def _inference_direct(self, messages: list[dict], func_docs: list[dict]) -> str:
        """Call the provider API directly (fast path)."""
        if self.provider == "anthropic":
            resp = call_anthropic(
                model=self.model,
                api_key=self.api_key,
                messages=messages,
                tools=func_docs,
                system=HELIOS_SYSTEM_PROMPT,
            )
            return parse_anthropic_response(resp)

        elif self.provider == "gemini":
            resp = call_gemini(
                model=self.model,
                api_key=self.api_key,
                messages=messages,
                tools=func_docs,
                system=HELIOS_SYSTEM_PROMPT,
            )
            return parse_gemini_response(resp)

        elif self.provider == "bedrock":
            return self._inference_bedrock(messages, func_docs)

        else:
            # All OpenAI-compat providers
            resp = call_openai_compat(
                model=self.model,
                api_key=self.api_key,
                base_url=self.base_url,
                messages=[{"role": "system", "content": HELIOS_SYSTEM_PROMPT}] + messages,
                tools=func_docs,
            )
            return parse_openai_response(resp)

    def _inference_bedrock(self, messages: list[dict], func_docs: list[dict]) -> str:
        """Call AWS Bedrock Converse API via boto3."""
        try:
            import boto3
        except ImportError:
            return json.dumps({"error": "boto3 not installed — run: pip install boto3"})

        region = os.environ.get("AWS_DEFAULT_REGION", "us-east-1")
        client = boto3.client("bedrock-runtime", region_name=region)

        # Build Bedrock messages — skip empty content, handle tool call history
        b_messages = []
        for msg in messages:
            role = msg.get("role", "user")
            text = msg.get("content", "") or ""
            if role == "system":
                continue
            if role in ("user", "tool"):
                if text:  # skip empty user messages
                    b_messages.append({"role": "user", "content": [{"text": text}]})
            elif role == "assistant":
                parts = []
                if text:  # only add text block if non-empty
                    parts.append({"text": text})
                tool_calls = msg.get("tool_calls", [])
                for tc in tool_calls:
                    fn   = tc.get("function", {})
                    name = _sanitize_tool_name(fn.get("name", "tool"))
                    args_raw = fn.get("arguments", "{}")
                    try:
                        args = json.loads(args_raw) if isinstance(args_raw, str) else args_raw
                    except Exception:
                        args = {}
                    parts.append({"toolUse": {"toolUseId": tc.get("id","call_0"), "name": name, "input": args}})
                if parts:
                    b_messages.append({"role": "assistant", "content": parts})

        # Build tool config — use sanitized names for Bedrock
        tool_config = None
        if func_docs:
            specs = []
            for t in func_docs:
                orig_name = t.get("name", "tool")
                safe_name = _sanitize_tool_name(orig_name)
                _name_map[safe_name] = orig_name
                params = t.get("parameters", {"type": "object", "properties": {}})
                # BFCL uses "dict" type, Bedrock needs "object"
                if isinstance(params, dict) and params.get("type") == "dict":
                    params = {**params, "type": "object"}
                specs.append({
                    "toolSpec": {
                        "name":        safe_name,
                        "description": t.get("description", ""),
                        "inputSchema": {"json": params},
                    }
                })
            tool_config = {"tools": specs}

        kwargs: dict[str, Any] = {
            "modelId": self.model,
            "system":  [{"text": HELIOS_SYSTEM_PROMPT}],
            "messages": b_messages,
            "inferenceConfig": {"maxTokens": 1024},
        }
        if tool_config:
            kwargs["toolConfig"] = tool_config

        try:
            resp = client.converse(**kwargs)
        except Exception as e:
            return json.dumps({"error": str(e)})

        # Parse response
        output = resp.get("output", {}).get("message", {})
        content = output.get("content", [])
        tool_uses = []
        for block in content:
            if "toolUse" in block:
                tu = block["toolUse"]
                tool_uses.append({
                    "name":      tu.get("name", ""),
                    "arguments": tu.get("input", {}),
                })
        if tool_uses:
            return json.dumps(tool_uses) if len(tool_uses) > 1 else json.dumps(tool_uses[0])

        # Text response
        for block in content:
            if "text" in block:
                return block["text"]
        return ""

    def _inference_binary(self, messages: list[dict], func_docs: list[dict]) -> str:
        """
        Run inference through the compiled helios binary.
        Formats the prompt to ask helios to make a specific tool call
        and parses the output for tool call JSON.
        """
        if not Path(self.helios_bin).exists():
            return json.dumps({"error": f"helios binary not found: {self.helios_bin}"})

        # Build a structured prompt from messages + tool docs
        tool_desc = "\n".join(
            f"- {t.get('name', '?')}: {t.get('description', '')}"
            for t in func_docs
        )
        user_content = next(
            (m["content"] for m in reversed(messages) if m.get("role") == "user"),
            str(messages)
        )

        prompt = (
            f"Available functions:\n{tool_desc}\n\n"
            f"Task: {user_content}\n\n"
            f"Call the most appropriate function and output ONLY a JSON object with "
            f"'name' and 'arguments' keys. No explanation."
        )

        try:
            proc = subprocess.run(
                [self.helios_bin, prompt],
                capture_output=True,
                timeout=30,
                env=os.environ.copy(),
            )
            raw = (proc.stdout or b"").decode("utf-8", errors="replace").strip()
            # Strip ANSI codes
            raw = re.sub(r'\x1b\[[0-9;]*[mGKHFJ]', '', raw).strip()
            return raw
        except subprocess.TimeoutExpired:
            return json.dumps({"error": "timeout"})
        except Exception as e:
            return json.dumps({"error": str(e)})

    @staticmethod
    def _normalise_tool_call(tc: dict) -> dict:
        """Normalise a tool call dict to BFCL's expected format."""
        name = (
            tc.get("func_name")
            or tc.get("name")
            or tc.get("function", {}).get("name", "unknown")
        )
        # Restore original dotted name if we sanitized it
        name = _name_map.get(name, name)

        args = (
            tc.get("arguments")
            or tc.get("args")
            or tc.get("parameters")
            or tc.get("input")
            or {}
        )
        if isinstance(args, str):
            try:
                args = json.loads(args)
            except json.JSONDecodeError:
                args = {"raw": args}
        return {"func_name": name, "arguments": args}


# ── CLI entry point ───────────────────────────────────────────────────────────

if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description="helios BFCL handler — smoke test")
    parser.add_argument("--model",    type=str, default=None)
    parser.add_argument("--provider", type=str, default=None)
    parser.add_argument("--mode",     type=str, default="direct", choices=["direct", "binary"])
    args = parser.parse_args()

    handler = HeliosHandler(
        model_name=args.model,
        provider=args.provider,
        mode=args.mode,
    )

    # Smoke test: single function call
    test_func = {
        "name":        "get_weather",
        "description": "Get the current weather for a location",
        "parameters": {
            "type": "object",
            "properties": {
                "location": {"type": "string", "description": "City name"},
                "unit":     {"type": "string", "enum": ["celsius", "fahrenheit"]},
            },
            "required": ["location"],
        }
    }

    test_msg = [{"role": "user", "content": "What's the weather in Tokyo in Celsius?"}]

    print(f"\nSmoke test: get_weather(Tokyo, celsius)")
    print(f"Provider: {handler.provider}  Model: {handler.model}")
    print("-" * 50)

    t0 = time.perf_counter()
    raw = handler._inference_direct(test_msg, [test_func])
    elapsed = (time.perf_counter() - t0) * 1000

    print(f"Raw response ({elapsed:.0f}ms):\n  {raw}")

    parsed = handler.decode_ast(raw)
    print(f"Parsed AST:\n  {json.dumps(parsed, indent=2)}")

    # Validate
    if parsed and parsed[0].get("func_name") == "get_weather":
        args = parsed[0].get("arguments", {})
        location_ok = "tokyo" in str(args.get("location", "")).lower()
        unit_ok = args.get("unit", "celsius") == "celsius"
        print(f"\nResult: {'PASS' if location_ok and unit_ok else 'FAIL'}")
        print(f"  location={args.get('location')!r} (expect Tokyo)")
        print(f"  unit={args.get('unit')!r} (expect celsius)")
    else:
        print(f"\nResult: FAIL (could not parse tool call)")
        print(f"  got: {parsed}")
