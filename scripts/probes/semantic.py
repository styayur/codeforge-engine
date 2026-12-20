"""Live LSP proof against an extracted MCP executable. No simulated providers."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

META = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}}


def query(binary, root, tool, path, line, char, symbol, grant=True):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("CODEFORGE_", "ERGONDESU_ALLOW_", "ERGONDESU_GRANT_", "ERGONDESU_POLICY_FILE"))}
    env.update(ERGONDESU_ALLOW_EXECUTE=str(int(grant)), ERGONDESU_GRANT_WORKSPACES=str(root),
               ERGONDESU_ALLOW_PROGRAMS=",".join([env["ERGONDESU_RUST_ANALYZER"], env["ERGONDESU_NODE"]]))
    args = {"symbol_lookup": {"name": symbol}, "dependency_trace": {"from": {"path": path}},
            "impact_analyze": {"targets": [{"path": path}]}}[tool]
    args.update(root=str(root), semantic=dict(path=path, line=line, character=char))
    request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": tool, "arguments": args, "_meta": META}}
    started = time.monotonic()
    from threading import Timer
    with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                          encoding="utf8", env=env) as process:
        timer = Timer(65, process.kill)
        timer.start()
        try:
            process.stdin.write(json.dumps(request) + "\n")
            process.stdin.flush()
            data = json.loads(process.stdout.readline())["result"]["structuredContent"]
        finally:
            process.stdin.close()
            process.wait(timeout=10)
            timer.cancel()
    value = data["data"]["semantic"] if data["ok"] else data["error"]
    print(json.dumps(dict(tool=tool, elapsed_ms=round(1000*(time.monotonic()-started)),
                          result=value)), flush=True)
    return value


def main(binary):
    print("MCP SHA256", hashlib.sha256(Path(binary).read_bytes()).hexdigest())
    with tempfile.TemporaryDirectory(prefix="ergondesu-") as folder:
        root = Path(folder)
        files = {"Cargo.toml": '[package]\nname="symbols"\nversion="0.1.0"\nedition="2021"\n',
                 "src/lib.rs": "mod source;\npub use source::original as alias;\nmod client;\n",
                 "src/source.rs": "pub fn original() {}\n",
                 "src/client.rs": "pub fn caller() { crate::alias(); }\n",
                 "tsconfig.json": '{"compilerOptions":{"module":"ESNext","moduleResolution":"bundler","baseUrl":".","paths":{"@api":["./index.ts"]}}}',
                 "source.ts": "export function original() {}\n",
                 "index.ts": "export {original as alias} from './source';\n",
                 "client.ts": "import {alias as useIt} from '@api';\nuseIt();\n"}
        for path, content in files.items():
            (root/path).parent.mkdir(exist_ok=True)
            (root/path).write_text(content, encoding="utf8")
        for path, line, char, symbol, expected in [
                ("client.ts", 1, 1, "useIt", "source.ts"),
                ("src/client.rs", 0, 26, "alias", "src/source.rs")]:
            refused = query(binary, root, "symbol_lookup", path, line, char, symbol, False)
            if refused["kind"] != "denied":
                raise RuntimeError("semantic acceptance failed: " + repr(refused))
            for tool in ["symbol_lookup", "dependency_trace", "impact_analyze"]:
                value = query(binary, root, tool, path, line, char, symbol)
                if value["level"] != "semantic":
                    raise RuntimeError("semantic acceptance failed: " + repr(value))
                if {x["path"] for x in value["resolution"]["definitions"]} != {expected}:
                    raise RuntimeError("semantic acceptance failed: " + repr(value))
                if not any(x["from"] == path and x["to"] == expected for x in value["edges"]):
                    raise RuntimeError("semantic acceptance failed: " + repr(value))
                if (root / "Cargo.lock").exists():
                    raise RuntimeError("semantic provider generated a workspace lock file")


if __name__ == "__main__":
    main(sys.argv[1])
