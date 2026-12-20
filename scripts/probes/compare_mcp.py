"""Compare release MCP archives using the same legacy wire and isolated source."""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import threading
import time


def peak_kib(child):
    if os.name != "nt":
        status = Path(f"/proc/{child.pid}/status")
        if status.exists():
            for line in status.read_text().splitlines():
                if line.startswith("VmHWM:"):
                    return int(line.split()[1])
        return None
    class Counters(ctypes.Structure):
        _fields_ = [("cb", ctypes.c_uint32), ("faults", ctypes.c_uint32),
                    ("peak", ctypes.c_size_t), ("rest", ctypes.c_size_t * 7)]
    counters = Counters()
    size = counters.cb = ctypes.sizeof(counters)
    if not ctypes.windll.psapi.GetProcessMemoryInfo(
            ctypes.c_void_p(int(child._handle)), ctypes.byref(counters), size):
        raise ctypes.WinError()
    return counters.peak // 1024


def sample(binary, root):
    env = dict(os.environ, CODEFORGE_ALLOW_EXECUTE="0", CODEFORGE_ALLOW_WRITE="0")
    start = time.perf_counter_ns()
    with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          cwd=root, env=env, encoding="utf-8") as child:
        timer = threading.Timer(90, child.kill)
        timer.start()
        try:
            counter = 0

            def send(method, params, reply=True):
                nonlocal counter
                frame = {"jsonrpc": "2.0", "method": method, "params": params}
                if reply:
                    counter += 1
                    frame["id"] = counter
                child.stdin.write(json.dumps(frame) + "\n")
                child.stdin.flush()
                if not reply:
                    return
                response = json.loads(child.stdout.readline())
                if response.get("id") != counter or "result" not in response:
                    raise RuntimeError("unexpected reply")
                return response["result"]

            init = send("initialize", {"protocolVersion": "2024-11-05",
                        "capabilities": {}, "clientInfo": {"name": "latency", "version": "1"}})
            if init["protocolVersion"] != "2024-11-05":
                raise RuntimeError("legacy handshake mismatch")
            metrics = {"startup_ms": (time.perf_counter_ns() - start) / 1e6}
            send("notifications/initialized", {}, False)
            for name, args in [("tools/list", {}), ("project_inspect", {}),
                               ("code_search", {"query": "remaining"})]:
                start = time.perf_counter_ns()
                if name == "tools/list":
                    reply = send(name, {})
                else:
                    reply = send("tools/call", {"name": name, "arguments": {"root": root, **args}})
                metrics[name + "_ms"] = (time.perf_counter_ns() - start) / 1e6
                if name == "tools/list":
                    if not reply.get("tools"):
                        raise RuntimeError("empty registry")
                elif not json.loads(reply["content"][0]["text"])["ok"]:
                    raise RuntimeError("tool failed")
            metrics["peak_kib"] = peak_kib(child)
            return metrics
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
            finally:
                timer.cancel()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--pairs", type=int, default=7)
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("--pairs must be positive")
    binaries = [args.baseline.resolve(strict=True), args.candidate.resolve(strict=True)]
    results = [{"sha256": hashlib.sha256(p.read_bytes()).hexdigest(), "samples": []}
               for p in binaries]
    with tempfile.TemporaryDirectory() as root:
        Path(root, "lib.rs").write_text("pub fn remaining(n: u32) -> u32 { n }\n")
        for turn in range(args.pairs):
            for i in ((0, 1) if turn % 2 == 0 else (1, 0)):
                results[i]["samples"].append(sample(binaries[i], root))
    for row in results:
        samples = row["samples"]
        row["median"] = {k: statistics.median(s[k] for s in samples)
                         for k in samples[0] if samples[0][k] is not None}
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
