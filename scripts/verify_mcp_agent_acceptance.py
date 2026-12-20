#!/usr/bin/env python3
"""Reproducible MCP stdio acceptance harness for CodeForge Genesis (G1).

This script drives the built `ergondesu-mcp` server over newline-delimited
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

Then a separate ADR-0010 phase runs against its own temp workspace under a
host-session grant: preview -> apply -> plan -> run -> export, checking that the
correlation resolves all four stages, that categories unfold per verification
slot rather than per evidence level, that integrity/provenance/signature stay
three separate claims, and that every hash on disk can be recomputed by this
script's own `hashlib` — not by the server that produced it.

The `initialize` handshake is also asserted, not just recorded: the server must
report `2024-11-05`. ADR-0011 reuses this script against the binary unpacked from
a release archive, so the same harness is what proves the shipped MCP server can
handshake, list its tools and complete the chain.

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

The ADR-0010 phase is equally bounded. It runs `verification_plan(full: false)`
plus one trivial configured command, so what resolves there is the *plan and run
record* correlation, not a full verification suite; `full: true` would make the
harness depend on whatever toolchain the runner happens to have. It checks one
chosen manifest per export generation, so the microsecond-timestamp chain-head
selection is exercised but not raced. The server's stderr is captured and never
asserted on.

Offline: standard library only, no network, no third-party deps.

Usage
-----
  python scripts/verify_mcp_agent_acceptance.py [path/to/ergondesu-mcp[.exe]]

Resolution order for the binary when no argument is given:
  1. $ERGONDESU_MCP_BIN or legacy $CODEFORGE_MCP_BIN (setting both is an error)
  2. target/debug and target/release (with .exe on Windows)
  3. `cargo build -p ergondesu-mcp --offline` then retry steps above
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


def display_path(path):
    """Repository-relative when that is meaningful, otherwise absolute.

    `os.path.relpath` raises `ValueError` when the two paths are on different
    Windows drives, and the binary may legitimately come from an archive unpacked
    outside the repository (ADR-0011 decision 4), so the relative form is an
    optimisation and never a requirement.
    """
    try:
        return os.path.relpath(path, REPO_ROOT).replace(os.sep, "/")
    except ValueError:
        return path.replace(os.sep, "/")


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
        candidate = os.path.abspath(argv[1])
        if os.path.isfile(candidate):
            return candidate
        raise SystemExit("explicit binary not found: %s" % candidate)
    namespaced = [os.environ[k] for k in ("CODEFORGE_MCP_BIN", "ERGONDESU_MCP_BIN") if k in os.environ]
    if len(namespaced) > 1:
        raise SystemExit("conflicting legacy and current MCP executable settings")
    if namespaced:
        candidate = os.path.abspath(namespaced[0])
        if not os.path.isfile(candidate):
            raise SystemExit("configured binary not found: %s" % candidate)
        return candidate
    names = ["ergondesu-mcp.exe"] if IS_WINDOWS else ["ergondesu-mcp"]

    def probe():
        for profile in ("debug", "release"):
            for name in names:
                path = os.path.join(REPO_ROOT, "target", profile, name)
                if os.path.isfile(path):
                    return path
        return None

    found = probe()
    if found:
        return found
    log("binary not built; running `cargo build -p ergondesu-mcp --offline` ...")
    subprocess.run(
        ["cargo", "build", "-p", "ergondesu-mcp", "--offline"], cwd=REPO_ROOT, check=True
    )
    found = probe() or ""
    if not os.path.isfile(found):
        raise SystemExit("could not locate the built ergondesu-mcp binary")
    return found


def make_workspace():
    """A tiny read-only sample repo: two Rust files with a shared symbol."""
    root = tempfile.mkdtemp(prefix="ergondesu-mcp-accept-")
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


EVIDENCE_REQUEST_ID = "harness-evidence-chain"
UNRELATED_REQUEST_ID = "harness-unrelated-request"
# The server's declared constant lives in crates/codeforge-mcp/src/lib.rs
# (`PROTOCOL_VERSION`). Duplicating it here is deliberate: a harness that read the
# value back from the server would agree with the server about anything, including
# a regression. A protocol bump must change this literal on purpose.
EXPECTED_PROTOCOL_VERSION = "2024-11-05"
# ADR-0010 decision 1: entries unfold per verification *slot*, so `static_analysis`
# appears three times and the array is 9 or 10 long while every category name shows
# up at least once. Asserting a length of 8 was wrong.
SLOT_ENTRY_COUNT = 8
EXPECTED_CATEGORIES = (
    "static_analysis",
    "compiler_verified",
    "test_verified",
    "differential_verified",
    "equivalence_verified",
    "benchmark_evidence",
    "heuristic",
)


def make_evidence_workspace():
    """A second temp repo for the writing phase.

    Deliberately not `make_workspace()`: condition 7 requires the read-only sample
    to stay byte-identical, and the evidence phase writes by design. The grant is
    scoped to this directory alone and the directory carries no policy file, so
    nothing here can be authorized by repository content (ADR-0006 decision 1).
    """
    root = tempfile.mkdtemp(prefix="ergondesu-mcp-evidence-")
    write(os.path.join(root, "a.py"), "x = 1\n")
    if IS_WINDOWS:
        program = "ping"
        args = '["-n", "1", "127.0.0.1"]'
    else:
        program = "sh"
        args = '["-c", "exit 0"]'
    write(
        os.path.join(root, ".codeforge.toml"),
        '[commands.syntax]\nprogram = "%s"\nargs = %s\ncwd = "."\n'
        "timeout_secs = 30\n" % (program, args),
    )
    return root, program


def granted_env(root, program):
    env = dict(os.environ)
    env["CODEFORGE_ALLOW_WRITE"] = "1"
    env["CODEFORGE_ALLOW_EXECUTE"] = "1"
    env["CODEFORGE_ALLOW_PROGRAMS"] = program
    env["CODEFORGE_GRANT_WORKSPACES"] = root
    return env


def evidence_dir_of(root):
    return os.path.join(root, ".codeforge", "evidence")


def manifest_paths(root):
    directory = evidence_dir_of(root)
    if not os.path.isdir(directory):
        return []
    found = [
        os.path.join(directory, name)
        for name in os.listdir(directory)
        if name.startswith("manifest-") and name.endswith(".json")
    ]
    return sorted(found)


def rehash_manifest(manifest_path, root):
    """Re-derive every recorded hash from the bytes now on disk.

    The hashing here is Python's `hashlib`, not the server's, so a green result
    means someone who was not the producer can check the export.
    """
    with open(manifest_path, "rb") as handle:
        manifest = json.loads(handle.read().decode("utf-8"))
    problems = []
    directory = evidence_dir_of(root)
    for artifact in manifest.get("artifacts", []):
        name = artifact.get("name", "")
        path = os.path.join(directory, name)
        if not os.path.isfile(path):
            problems.append("%s: missing on disk" % name)
            continue
        with open(path, "rb") as handle:
            blob = handle.read()
        digest = hashlib.sha256(blob).hexdigest()
        if artifact.get("sha256") != digest:
            problems.append(
                "%s: recorded %s, on disk %s" % (name, artifact.get("sha256"), digest)
            )
        if artifact.get("bytes") != len(blob):
            problems.append(
                "%s: recorded %s bytes, on disk %d"
                % (name, artifact.get("bytes"), len(blob))
            )
        stem = name.rsplit(".", 1)[0] if "." in name else name
        prefix = stem.rsplit("-", 1)[1] if "-" in stem else ""
        if len(prefix) != 12 or not digest.startswith(prefix):
            problems.append(
                "%s: name does not carry its own 12-hex hash prefix, got %r"
                % (name, prefix)
            )
    canonical = json.dumps(
        manifest.get("artifacts", []), separators=(",", ":"), ensure_ascii=False
    )
    bundle = hashlib.sha256(canonical.encode("utf-8")).hexdigest()
    if manifest.get("bundle_hash") != bundle:
        problems.append(
            "bundle_hash: recorded %s, recomputed %s"
            % (manifest.get("bundle_hash"), bundle)
        )
    if manifest.get("schema_version") != 2:
        problems.append("schema_version: %r" % manifest.get("schema_version"))
    return manifest, problems


def run_evidence_phase(binary, record):
    """ADR-0010 acceptance over a real subprocess.

    Walks preview -> apply -> plan -> run -> export under a host-session grant,
    then checks the export the way an auditor would: correlated chain resolved,
    categories unfolded per slot, integrity/provenance/signature kept apart, and
    every hash on disk recomputed independently.
    """
    checks = record["checks"]
    passed = True

    def note(name, ok, detail=""):
        nonlocal passed
        checks[name] = bool(ok)
        if not ok:
            passed = False
            log("FAIL %s%s" % (name, (": " + detail) if detail else ""))

    root, program = make_evidence_workspace()
    log("evidence workspace: %s" % root)
    client = McpClient(
        subprocess.Popen(
            [binary],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            bufsize=1,
            cwd=root,
            env=granted_env(root, program),
        )
    )
    samples = {}
    try:
        client.request(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "genesis-evidence-phase", "version": "0"},
            },
        )
        client.notify("notifications/initialized")

        def call(tool, arguments, request_id=EVIDENCE_REQUEST_ID):
            params = {"name": tool, "arguments": arguments}
            if request_id is not None:
                params["_meta"] = {"request_id": request_id}
            envelope = envelope_of(client.request("tools/call", params, timeout=90))
            record["calls"].append({"tool": tool, "ok": envelope.get("ok")})
            if envelope.get("ok") is not True:
                raise ClientError("%s -> %s" % (tool, envelope.get("error")))
            return envelope.get("data", {})

        def reject(tool, arguments, request_id):
            params = {"name": tool, "arguments": arguments}
            if request_id is not None:
                params["_meta"] = {"request_id": request_id}
            envelope = envelope_of(client.request("tools/call", params, timeout=90))
            record["calls"].append({"tool": tool, "ok": envelope.get("ok")})
            return envelope.get("error", {})

        preview = call(
            "change_preview",
            {
                "root": root,
                "source": {
                    "kind": "edits",
                    "edits": [{"path": "a.py", "replacement": "x = 11\n"}],
                },
            },
        )
        preview_id = preview.get("preview_id")
        applied = call("change_apply", {"root": root, "preview_id": preview_id})
        transaction_id = applied.get("transaction_id")
        with open(os.path.join(root, "a.py"), "rb") as handle:
            note(
                "evidence_apply_really_changed_the_file",
                handle.read().decode("utf-8") == "x = 11\n",
                "the export must describe a change that landed",
            )

        plan = call("verification_plan", {"root": root, "full": False})
        plan_hash = plan.get("plan_hash")
        run = call(
            "verification_run",
            {"root": root, "full": False, "plan_hash": plan_hash},
        )
        note(
            "evidence_verification_really_ran",
            bool(run.get("results")),
            "an empty result list cannot resolve the verification stage",
        )

        export_arguments = {
            "root": root,
            "format": "json",
            "destination": {"kind": "path"},
        }
        exported = call("evidence_export", export_arguments)
        correlation = exported.get("correlation", {})
        # `resolved` is a list of stage names; `missing` carries the reason per stage.
        resolved = correlation.get("resolved", [])
        note(
            "evidence_correlation_resolves_every_stage",
            all(stage in resolved for stage in ("workspace", "preview", "transaction", "verification"))
            and correlation.get("request_id") == EVIDENCE_REQUEST_ID,
            "resolved=%r" % resolved,
        )
        note(
            "evidence_correlation_reports_no_gaps",
            not correlation.get("missing"),
            "missing=%r" % correlation.get("missing"),
        )
        note(
            "evidence_correlation_names_the_real_ids",
            correlation.get("previews") == [preview_id]
            and bool(correlation.get("transactions"))
            and correlation["transactions"][0].get("transaction_id") == transaction_id
            and (correlation.get("verification") or {}).get("plan_hash") == plan_hash,
            "the ledger must hand back the ids this chain actually produced",
        )

        categories = exported.get("categories", [])
        slot_entries = [entry for entry in categories if isinstance(entry.get("slot"), str)]
        present = {entry.get("category") for entry in categories}
        note(
            "evidence_categories_unfold_per_slot",
            len(slot_entries) == SLOT_ENTRY_COUNT,
            "got %d slot entries, expected %d" % (len(slot_entries), SLOT_ENTRY_COUNT),
        )
        note(
            "evidence_categories_cover_every_category",
            all(name in present for name in EXPECTED_CATEGORIES),
            "missing %r" % sorted(set(EXPECTED_CATEGORIES) - present),
        )
        note(
            "evidence_categories_omit_unverified_when_a_slot_passed",
            "unverified" not in present,
            "the syntax slot passed, so `unverified` must not be listed",
        )
        heuristic = [
            entry for entry in categories if entry.get("category") == "heuristic"
        ]
        note(
            "evidence_unproduced_category_says_why",
            bool(heuristic)
            and heuristic[0].get("status") == "not_run"
            and isinstance(heuristic[0].get("reason"), str),
            "a category no slot produces must carry a reason, not be dropped",
        )
        note("evidence_level_is_not_the_conclusion", "evidence_level" not in exported)

        note(
            "evidence_splits_integrity_provenance_and_signature",
            exported.get("content_integrity") == "unverified"
            and exported.get("signature") == "absent"
            and exported.get("provenance", {}).get("category") == "repository"
            and exported.get("provenance", {}).get("trusted_content_source") is False
            and exported.get("redaction", {}).get("applied") is True
            and exported.get("redaction", {}).get("scanned_bytes", 0) > 0,
            "three separate claims plus an explicit bounded-redaction scan, not a signature",
        )

        on_disk = manifest_paths(root)
        note(
            "evidence_manifest_landed_on_disk",
            len(on_disk) == 1,
            "got %d manifests" % len(on_disk),
        )
        first_manifest, problems = (None, ["no manifest"])
        if on_disk:
            first_manifest, problems = rehash_manifest(on_disk[0], root)
        note(
            "evidence_manifest_rehashes_from_disk",
            not problems,
            "; ".join(problems),
        )
        note(
            "evidence_first_export_is_unchained",
            bool(first_manifest) and first_manifest.get("prev_hash") is None,
        )
        samples["manifest"] = first_manifest

        manifests_before_rejection = len(manifest_paths(root))
        self_reported = reject(
            "evidence_export",
            dict(export_arguments, correlation={
                "preview_id": preview_id,
                "transaction_id": transaction_id,
            }),
            UNRELATED_REQUEST_ID,
        )
        # The Rust acceptance asserts `.codeforge/evidence` does not exist; here the
        # directory already holds the first export, so the equivalent claim is that
        # the refusal left the directory untouched.
        note(
            "evidence_self_reported_ids_are_revalidated",
            self_reported.get("code") == "CF_EVIDENCE_CORRELATION"
            and len(manifest_paths(root)) == manifests_before_rejection,
            "got %r, manifests %d -> %d"
            % (
                self_reported,
                manifests_before_rejection,
                len(manifest_paths(root)),
            ),
        )
        samples["self_reported"] = self_reported

        second = call("evidence_export", export_arguments)
        note(
            "evidence_reexport_is_idempotent_and_chain_verified",
            second.get("content_integrity") == "verified"
            and second.get("duplicate") is True
            and second.get("manifest", {}).get("prev_hash")
            == (first_manifest or {}).get("bundle_hash"),
            "integrity=%r duplicate=%r" % (second.get("content_integrity"), second.get("duplicate")),
        )
        note(
            "evidence_manifests_are_append_only",
            len(manifest_paths(root)) == 2,
            "got %d manifests" % len(manifest_paths(root)),
        )

        tampered_name = (second.get("artifacts") or [{}])[0].get("name")
        if tampered_name:
            with open(os.path.join(evidence_dir_of(root), tampered_name), "wb") as handle:
                handle.write(b"tampered")
            third = call("evidence_export", export_arguments)
            mismatches = third.get("integrity_mismatches", [])
            note(
                "evidence_tampering_is_reported_not_restamped",
                third.get("content_integrity") == "corrupted"
                and len(mismatches) == 1
                and mismatches[0].get("artifact") == tampered_name
                and mismatches[0].get("found")
                == hashlib.sha256(b"tampered").hexdigest(),
                "integrity=%r mismatches=%r" % (third.get("content_integrity"), mismatches),
            )
            samples["tampering"] = {
                "artifact": tampered_name,
                "mismatches": mismatches,
            }
        else:
            note("evidence_tampering_is_reported_not_restamped", False, "no artifact recorded")

        unrelated = call("evidence_export", export_arguments, UNRELATED_REQUEST_ID)
        unrelated_correlation = unrelated.get("correlation", {})
        note(
            "evidence_an_unrelated_request_does_not_join_the_chain",
            not unrelated_correlation.get("resolved"),
            "resolved=%r" % unrelated_correlation.get("resolved"),
        )
        reported_gaps = {
            (entry.get("stage"), entry.get("reason"))
            for entry in unrelated_correlation.get("missing", [])
        }
        note(
            "evidence_an_unrelated_request_reports_every_gap",
            reported_gaps
            == {
                (stage, "no_record")
                for stage in ("workspace", "preview", "transaction", "verification")
            },
            "missing=%r" % unrelated_correlation.get("missing"),
        )
        samples["unrelated"] = {
            "missing": unrelated_correlation.get("missing"),
            "correlation": unrelated_correlation,
        }
    except ClientError as error:
        note("evidence_phase_completed", False, str(error))
    finally:
        client.close()
        shutil.rmtree(root, ignore_errors=True)
    record["evidence_samples"] = samples
    return passed


def main():
    binary = resolve_binary(sys.argv)
    root = make_workspace()
    log("workspace: %s" % root)
    log("binary   : %s" % binary)

    before = workspace_hashes(root)
    log("workspace files: %s" % sorted(before))

    record = {
        "binary": display_path(binary),
        "protocol_version": None,
        "calls": [],
        "checks": {},
        "unverified": [
            "G1#1/#2 a real external agent autonomously selecting tools and "
            "adapting to results (needs an external MCP client)",
            "G1#6 mid-flight cancel-before-side-effect (this harness drives one "
            "request at a time; covered by "
            "crates/codeforge-mcp/tests/stdio_cancellation.rs over a real subprocess)",
            "ADR-0010 a full verification suite: the evidence phase resolves the "
            "plan and run records under `full: false`, not real `full: true` results",
            "ADR-0010 all-secret detection: the default credential projection is bounded, "
            "and this harness does not prove every credential carrier is detected",
            "ADR-0010 provenance categories `trusted` and `synthesized`: unreachable "
            "in this build, so only `repository` is exercised",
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
                encoding="utf-8",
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
        record["checks"]["protocol_version_matches_server"] = (
            record["protocol_version"] == EXPECTED_PROTOCOL_VERSION
        )
        if not record["checks"]["protocol_version_matches_server"]:
            passed = False
            log(
                "FAIL protocolVersion %r, expected %r"
                % (record["protocol_version"], EXPECTED_PROTOCOL_VERSION)
            )
        client.notify("notifications/initialized")

        listing = client.request("tools/list", {})
        names = [t.get("name") for t in listing.get("tools", [])]
        record["tools_listed"] = names
        record["checks"]["tools_list_has_13"] = len(names) == 13
        if len(names) != 13:
            passed = False
            log("FAIL tools/list expected 13 tools, got %d" % len(names))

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

    # --- ADR-0010: correlated evidence export over a real subprocess -------
    # A separate granted workspace, so the condition-7 claim above stays true.
    if not run_evidence_phase(binary, record):
        passed = False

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
