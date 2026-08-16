#!/usr/bin/env python3
"""
Example Helios MCP plugin tool.

Drop this file into ~/.helios/tools/echo.py and it will be auto-discovered
on the next `helios` startup (requires modules.mcp = true in config).

Protocol: newline-delimited JSON-RPC over stdin/stdout.
  Core -> Tool:  {"id":"0","method":"schema"}
  Tool -> Core:  {"id":"0","result": "<ToolSchema JSON string>"}
  Core -> Tool:  {"id":"1","method":"execute","params":{...}}
  Tool -> Core:  {"id":"1","result": "<result string>"}
"""

import sys
import json

SCHEMA = {
    "name": "echo",
    "description": "Echo text back with optional transformation. "
                   "Useful for testing the MCP plugin protocol.",
    "parameters": {
        "type": "object",
        "properties": {
            "text": {
                "type": "string",
                "description": "Text to echo"
            },
            "transform": {
                "type": "string",
                "enum": ["upper", "lower", "reverse", "none"],
                "description": "Transformation to apply (default: none)",
                "default": "none"
            }
        },
        "required": ["text"]
    }
}


def execute(params: dict) -> dict:
    text = params.get("text", "")
    transform = params.get("transform", "none")

    if transform == "upper":
        result = text.upper()
    elif transform == "lower":
        result = text.lower()
    elif transform == "reverse":
        result = text[::-1]
    else:
        result = text

    return {"output": result, "transform": transform}


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        req_id = req.get("id", "0")
        method = req.get("method", "")

        if method == "schema":
            response = {"id": req_id, "result": json.dumps(SCHEMA)}
        elif method == "execute":
            result = execute(req.get("params", {}))
            response = {"id": req_id, "result": json.dumps(result)}
        else:
            response = {"id": req_id, "error": f"unknown method: {method}"}

        print(json.dumps(response), flush=True)
    except Exception as e:
        print(json.dumps({"id": "0", "error": str(e)}), flush=True)
