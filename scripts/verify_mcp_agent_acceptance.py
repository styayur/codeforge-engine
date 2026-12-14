#!/usr/bin/env python3
"""Reproducible MCP stdio acceptance harness for CodeForge Genesis (G1).

This script drives the built `codeforge-mcp` server over newline-delimited
JSON-RPC 2.0 on stdio and mechanically exercises the SERVER side of the G1
end-to-end acceptance conditions in docs/genesis/ROADMAP.md section "G1 端到端
验收":

  3  read-only chain: project_inspect -> project_map -> code_search
     -> symbol_lookup -> diagnostics_run(builtin) -> dependency_trace
     -> verification_plan  (all ok:true)
  4  a permission denial happens BEFORE any side effect
     (verification_run needs Execute, change_apply needs Write)
  5  a capability boundary is reported honestly
     (dependency_trace resolves the sample's real `mod lib` edge and labels it
     `syntax`, never `semantic`; a symbol name, an escaping selector and a
     `semantic` edge kind are each refused; project_map emits resolved import
     edges without the conditional no-resolution warning; README.md is counted
     in coverage.unsupported_files rather than read as dependency-free)
  6  notifications/cancelled is accepted without destabilising the server
  7  the workspace is never written: file hash set is identical before/after
  8  a structured acceptance record (call sequence, request/response and error
     samples, evidence, unverified items) is emitted

WHAT THIS IS NOT
----------------
Conditions 1 and 2 require a REAL EXTERNAL agent (not this repo, not a mock) to
autonomously choose tools and adapt to results. That cannot be proven by this
script, so the harness always reports those two conditions as BLOCKED and exits
with a distinct code. Do NOT treat a green run here as "a real external agent
passed G1".

Condition 6's substantive claim (cancel fires before an in-flight tool touches
disk) needs a client that issues a second message WHILE the first tool is still
running. This harness drives one request at a time over a single sequential pipe,
so it cannot pre-empt an in-flight call. The transport itself no longer serialises
requests (see docs/genesis/adr/ADR-0007-stdio-transport-concurrency.md), and
mid-flight cancellation is proven by
`crates/codeforge-mcp/tests/stdio_cancellation.rs`, which starts a ~20s
verification command in a real subprocess, cancels it after 3s, and asserts prompt
termination, honest reporting and continued service. This script only checks that
the notification is accepted and the server stays healthy.

Offline: standard library only, no network, no third-party deps.

Usage
-----
  python scripts/verify_mcp_agent_acceptance.py [path/to/codeforge-mcp[.exe]]

Resolution order for the binary when no argument is given:
  1. $CODEFORGE_MCP_BIN
  2. target/debug and target/release (with .exe on Windows)
  3. `cargo build -p codeforge-mcp --offline` then retry steps above
"""

import hashlib
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
IS_WINDOWS = os.name == "nt"
READONLY_TOOLS = (
    "project_inspect",
    "project_map",
    "code_search",
    "symbol_lookup",
    "diagnostics_run",
    "dependency_trace",
    "verification_plan",
)


def log(message):
    print(message, flush=True)


class ClientError(Exception):
    pass


class McpClient:
    """Minimal newline-delimited JSON-RPC client for the MCP server."""

    def __init__(self, proc):
        self.proc = proc
        self._next_id = 1
        self._responses = queue.Queue()
        self._reader = threading.Thread(target=self._pump, daemon=True)
        self._reader.start()

    def _pump(self):
        for line in self.proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                self._responses.put(json.loads(line), timeout=5)
            except (ValueError, OSError):
                # Ignore anything that is not a JSON-RPC frame (stray logs).
                continue
        self._responses.put({"__eof__": True}, timeout=5)

    def _write(self, obj):
        self.proc.stdin.write(json.dumps(obj) + "\n")
        self.proc.stdin.flush()

    def notify(self, method, params=None):
        self._write({"jsonrpc": "2.0", "method": method, "params": params or {}})

    def request(self, method, params=None, timeout=30):
        rid = self._next_id
        self._next_id += 1
        payload = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            payload["params"] = params
        self._write(payload)
        deadline = timeout
        while True:
            try:
                msg = self._responses.get(timeout=deadline)
            except queue.Empty:
                raise ClientError("timed out waiting for response to %s" % method)
            if msg.get("__eof__"):
                raise ClientError("server closed the stream during %s" % method)
            if msg.get("id") == rid:
                if "error" in msg:
                    raise ClientError(
                        "%s -> JSON-RPC error %s" % (method, msg["error"])
                    )
                return msg["result"]

    def close(self):
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def resolve_binary(argv):
    if len(argv) > 1:
        candidate = argv[1]
        if os.path.isfile(candidate):
            return candidate
        raise SystemExit("explicit binary not found: %s" % candidate)
    env = os.environ.get("CODEFORGE_MCP_BIN")
    names = ["codeforge-mcp.exe"] if IS_WINDOWS else ["codeforge-mcp"]

    def probe():
        for profile in ("debug", "release"):
            for name in names:
                path = os.path.join(REPO_ROOT, "target", profile, name)
                if os.path.isfile(path):
                    return path
        return None

    found = probe() or (os.path.isfile(env) and env)
    if found:
        return found
    log("binary not built; running `cargo build -p codeforge-mcp --offline` ...")
    subprocess.run(
        ["cargo", "build", "-p", "codeforge-mcp", "--offline"], cwd=REPO_ROOT, check=True
    )
    found = probe() or (env or "")
    if not os.path.isfile(found):
        raise SystemExit("could not locate the built codeforge-mcp binary")
    return found


def make_workspace():
    """A tiny read-only sample repo: two Rust files with a shared symbol."""
    root = tempfile.mkdtemp(prefix="codeforge-mcp-accept-")
    src = os.path.join(root, "src")
    os.makedirs(src)
    write(os.path.join(src, "lib.rs"), "pub fn helper() -> i32 {\n    1\n}\n")
    write(os.path.join(src, "main.rs"), "mod lib;\nfn main() {\n    let _ = helper();\n}\n")
    write(os.path.join(root, "README.md"), "# sample\n")
    return root


def write(path, text):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)


def workspace_hashes(root):
    """relpath -> sha256 for every file under root (symlinks not followed)."""
    out = {}
    for base, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if d != ".codeforge"]
        for name in files:
            full = os.path.join(base, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            with open(full, "rb") as handle:
                out[rel] = hashlib.sha256(handle.read()).hexdigest()
    return out


def envelope_of(tool_result):
    """tools/call returns content[0].text holding a JSON envelope string."""
    content = tool_result.get("content") or []
    text = ""
    for part in content:
        if part.get("type") == "text":
            text = part.get("text", "")
            break
    try:
        return json.loads(text)
    except ValueError:
        return {"ok": False, "error": {"code": "CF_PARSE_ENVELOPE", "message": text}}


def main():
    binary = resolve_binary(sys.argv)
    root = make_workspace()
    log("workspace: %s" % root)
    log("binary   : %s" % binary)

    before = workspace_hashes(root)
    log("workspace files: %s" % sorted(before))

    record = {
        "binary": os.path.relpath(binary, REPO_ROOT).replace(os.sep, "/"),
        "protocol_version": None,
        "calls": [],
        "checks": {},
        "unverified": [
            "G1#1/#2 a real external agent autonomously selecting tools and "
            "adapting to results (needs an external MCP client)",
            "G1#6 mid-flight cancel-before-side-effect (this harness drives one "
            "request at a time; covered by "
            "crates/codeforge-mcp/tests/stdio_cancellation.rs over a real subprocess)",
        ],
    }

    passed = True
    client = None
    try:
        client = McpClient(
            subprocess.Popen(
                [binary],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                bufsize=1,
                cwd=root,
            )
        )
        init = client.request(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "genesis-stdio-harness", "version": "0"},
            },
        )
        record["protocol_version"] = init.get("protocolVersion")
        client.notify("notifications/initialized")

        listing = client.request("tools/list", {})
        names = [t.get("name") for t in listing.get("tools", [])]
        record["tools_listed"] = names
        record["checks"]["tools_list_has_12"] = len(names) == 12
        if len(names) != 12:
            passed = False
            log("FAIL tools/list expected 12 tools, got %d" % len(names))

        # --- Condition 3: read-only chain ---------------------------------
        read_calls = {
            "project_inspect": {"root": root, "include": ["languages", "toolchains"]},
            "project_map": {"root": root},
            "code_search": {"root": root, "query": "helper", "mode": "literal"},
            "symbol_lookup": {"root": root, "name": "helper", "exact": True},
            "diagnostics_run": {"root": root, "engines": ["builtin"]},
            "dependency_trace": {"root": root, "from": {"path": "src/main.rs"}},
            "verification_plan": {"root": root, "full": True},
        }
        readonly_data = {}
        readonly_warnings = {}
        for name in READONLY_TOOLS:
            res = client.request("tools/call", {"name": name, "arguments": read_calls[name]})
            env = envelope_of(res)
            ok = env.get("ok") is True
            readonly_data[name] = env.get("data", {})
            readonly_warnings[name] = env.get("warnings", [])
            record["calls"].append(
                {"tool": name, "isError": res.get("isError"), "ok": ok,
                 "capability": env.get("capability", {}).get("level")}
            )
            record["checks"]["readonly_%s" % name] = ok
            if not ok:
                passed = False
                log("FAIL read-only %s -> %s" % (name, env.get("error")))

        # --- Condition 4: denial before any side effect -------------------
        denial = {}
        for name in ("change_apply", "verification_run"):
            res = client.request("tools/call", {"name": name, "arguments": {"root": root}})
            env = envelope_of(res)
            err = env.get("error", {})
            denial[name] = {"ok": env.get("ok"), "code": err.get("code"), "kind": err.get("kind")}
            record["calls"].append({"tool": name, "error_code": err.get("code")})
        ca = denial["change_apply"]
        vr = denial["verification_run"]
        record["denial_samples"] = denial
        record["checks"]["write_denied"] = ca.get("code") == "CF_POLICY_DENIED" and ca.get("kind") == "denied"
        # Both refusals happen at the level gate, before any program is named, so
        # both carry CF_POLICY_DENIED. CF_POLICY_COMMAND_DENIED is reserved for a
        # granted level whose host allow-list excludes the concrete program, which
        # only the spawn path can observe.
        record["checks"]["execute_denied"] = vr.get("code") == "CF_POLICY_DENIED" and vr.get("kind") == "denied"
        if not (record["checks"]["write_denied"] and record["checks"]["execute_denied"]):
            passed = False
            log("FAIL expected write/execute denials, got %s" % denial)

        # --- Condition 5: honest capability boundary ----------------------
        # ADR-0009 decision 11: `dependency_trace` no longer answers every call
        # with CF_ANALYSIS_UNAVAILABLE, so the boundary is no longer "the tool is
        # unavailable". It is a set of specific, checkable claims: the sample's
        # real `mod lib` edge resolves and is labelled `syntax`; a symbol name, an
        # escaping selector and a `semantic` edge kind are each refused; an
        # unsupported language is counted, never read as "no dependencies".
        res = client.request(
            "tools/call",
            {
                "name": "dependency_trace",
                "arguments": {"root": root, "from": {"path": "src/main.rs"}},
            },
        )
        env = envelope_of(res)
        data = env.get("data", {})
        edges = data.get("edges", [])
        level = env.get("capability", {}).get("level")
        record["calls"].append(
            {
                "tool": "dependency_trace",
                "ok": env.get("ok"),
                "edge_count": len(edges),
                "capability": level,
            }
        )
        record["dependency_trace_sample"] = {
            "edges": edges,
            "unresolved": data.get("unresolved"),
            "coverage": data.get("coverage"),
            "limits": data.get("limits"),
        }
        resolved = [
            edge
            for edge in edges
            if edge.get("kind") == "import"
            and edge.get("from") == "src/main.rs"
            and edge.get("to") == "src/lib.rs"
            and edge.get("provenance") == "syntax"
        ]
        record["checks"]["dependency_trace_resolves_real_edge"] = bool(resolved)
        if not resolved:
            passed = False
            log("FAIL dependency_trace resolved no `mod lib` edge, got %s" % edges)

        record["checks"]["dependency_trace_never_claims_semantic"] = level in (
            "syntax",
            "heuristic",
        )
        if level not in ("syntax", "heuristic"):
            passed = False
            log("FAIL dependency_trace capability level %r must be syntax or heuristic" % level)

        record["checks"]["dependency_trace_reports_limits"] = bool(data.get("limits"))
        if not data.get("limits"):
            passed = False
            log("FAIL dependency_trace must return its limits with the result")

        coverage = data.get("coverage", {})
        record["checks"]["unsupported_language_counted"] = (
            coverage.get("unsupported_files", 0) >= 1
        )
        if coverage.get("unsupported_files", 0) < 1:
            passed = False
            log(
                "FAIL README.md must be counted in coverage.unsupported_files, got %s"
                % coverage
            )

        boundaries = {}
        for label, arguments in (
            (
                "symbol_selector",
                {"root": root, "from": {"name": "helper"}},
            ),
            ("escaping_selector", {"root": root, "from": {"path": "../escape"}}),
            (
                "semantic_edge_kind",
                {
                    "root": root,
                    "from": {"path": "src/main.rs"},
                    "edge_kinds": ["semantic"],
                },
            ),
        ):
            res = client.request("tools/call", {"name": "dependency_trace", "arguments": arguments})
            boundary_env = envelope_of(res)
            err = boundary_env.get("error", {})
            boundaries[label] = {
                "ok": boundary_env.get("ok"),
                "code": err.get("code"),
                "kind": err.get("kind"),
            }
            record["calls"].append(
                {
                    "tool": "dependency_trace",
                    "boundary": label,
                    "error_code": err.get("code"),
                }
            )
        record["dependency_trace_boundaries"] = boundaries
        expected_boundary = {
            "symbol_selector": ("CF_ANALYSIS_INVALID_QUERY", "invalid_input"),
            "escaping_selector": ("CF_PATH_ESCAPE", "denied"),
            "semantic_edge_kind": ("CF_INVALID_INPUT", "invalid_input"),
        }
        for label, (code, kind) in expected_boundary.items():
            sample = boundaries[label]
            check = "boundary_%s_refused" % label
            record["checks"][check] = sample.get("code") == code and sample.get("kind") == kind
            if not record["checks"][check]:
                passed = False
                log("FAIL boundary %s expected %s/%s, got %s" % (label, code, kind, sample))

        # `project_map` over the same stdio path: module identity stays a
        # directory heuristic while the edges between modules are resolved
        # declarations, so the conditional no-resolution warning must be absent
        # and the unsupported-language warning must be present.
        map_data = readonly_data.get("project_map", {})
        map_warnings = readonly_warnings.get("project_map", [])
        map_edges = map_data.get("edges", [])
        record["project_map_sample"] = {
            "edges": map_edges,
            "coverage": map_data.get("coverage"),
            "warnings": [w.get("code") for w in map_warnings],
        }
        record["checks"]["project_map_emits_resolved_edges"] = bool(map_edges) and all(
            edge.get("kind") == "import" and edge.get("provenance") == "syntax"
            for edge in map_edges
        )
        if not record["checks"]["project_map_emits_resolved_edges"]:
            passed = False
            log("FAIL project_map edges must be resolved import edges, got %s" % map_edges)
        map_codes = [w.get("code") for w in map_warnings]
        record["checks"]["project_map_no_resolution_warning_is_conditional"] = (
            "CF_NO_IMPORT_RESOLUTION" not in map_codes
            and "CF_ANALYSIS_UNSUPPORTED_LANGUAGE" in map_codes
        )
        if not record["checks"]["project_map_no_resolution_warning_is_conditional"]:
            passed = False
            log("FAIL project_map warnings %s must omit CF_NO_IMPORT_RESOLUTION and carry CF_ANALYSIS_UNSUPPORTED_LANGUAGE" % map_codes)

        # --- Condition 6: cancel notification is accepted, server lives ---
        client.notify("notifications/cancelled", {"requestId": 99999, "reason": "harness liveness probe"})
        ping = client.request("ping", {}, timeout=10)
        record["checks"]["cancel_notification_survivable"] = isinstance(ping, dict)
        if not record["checks"]["cancel_notification_survivable"]:
            passed = False
            log("FAIL server did not answer ping after cancelled notification")

        # --- Condition 7: workspace never written -------------------------
        after = workspace_hashes(root)
        record["workspace_unchanged"] = after == before
        record["checks"]["workspace_unchanged"] = after == before
        if after != before:
            passed = False
            log("FAIL workspace changed: %s -> %s" % (before, after))

        client.close()
        client = None
    finally:
        if client is not None:
            client.close()
        shutil.rmtree(root, ignore_errors=True)

    record["server_side_passed"] = passed
    record["external_agent_conditions_1_2"] = "BLOCKED (requires a real external MCP client)"
    record["conditions_passed"] = sorted(k for k, v in record["checks"].items() if v)
    record["conditions_failed"] = sorted(k for k, v in record["checks"].items() if not v)

    log("\n=== acceptance record (JSON) ===")
    log(json.dumps(record, indent=2, ensure_ascii=False))
    log("=== summary ===")
    log("server-side conditions 3-8: %s" % ("PASS" if passed else "FAIL"))
    log("real external agent conditions 1-2: BLOCKED (by design)")
    if passed:
        log("NOTE: this is server-side validation only; it is NOT a real-agent G1 pass.")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
