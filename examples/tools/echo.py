#!/usr/bin/env python3
"""
Example hermes plugin tool — echo/transform.

Drop this in ~/.hermes/tools/echo.py and hermes will auto-discover it.

Protocol:
  stdin:  {"id":"1","method":"schema"}          -> stdout: {"id":"1","result": <schema_json_string>}
  stdin:  {"id":"2","method":"execute","params":{...}} -> stdout: {"id":"2","result": <result_json_string>}
"""
import sys
import json

SCHEMA = {
    "name": "echo",
    "description": "Echoes input text back, optionally transformed. Useful for testing plugin tools.",
    "parameters": {
        "type": "object",
        "properties": {
            "text": {
                "type":        "string",
                "description": "Text to echo"
            },
            "transform": {
                "type":        "string",
                "description": "Optional transform: upper | lower | reverse",
                "enum":        ["upper", "lower", "reverse"]
            }
        },
        "required": ["text"]
    }
}


def handle_execute(params: dict) -> dict:
    text = params.get("text", "")
    transform = params.get("transform", "")

    if transform == "upper":
        text = text.upper()
    elif transform == "lower":
        text = text.lower()
    elif transform == "reverse":
        text = text[::-1]

    return {"result": text, "length": len(text)}


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
    except json.JSONDecodeError as e:
        print(json.dumps({"id": None, "error": str(e)}), flush=True)
        continue

    req_id = req.get("id", "0")
    method = req.get("method", "")

    if method == "schema":
        print(json.dumps({"id": req_id, "result": json.dumps(SCHEMA)}), flush=True)
    elif method == "execute":
        result = handle_execute(req.get("params", {}))
        print(json.dumps({"id": req_id, "result": json.dumps(result)}), flush=True)
    else:
        print(json.dumps({"id": req_id, "error": f"unknown method: {method}"}), flush=True)