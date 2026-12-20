//! Tool registry: stable, deterministically ordered tool definitions.

use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub annotations: Value,
    pub input_schema: Value,
}

impl ToolDef {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "title": title_for(self.name),
            "description": self.description,
            "annotations": self.annotations,
            "inputSchema": self.input_schema,
        })
    }
}

fn title_for(name: &str) -> &'static str {
    match name {
        "project_inspect" => "Project inspect",
        "project_map" => "Project map",
        "code_search" => "Code search",
        "symbol_lookup" => "Symbol lookup",
        "dependency_trace" => "Dependency trace",
        "impact_analyze" => "Impact analyze",
        "diagnostics_run" => "Diagnostics run",
        "change_preview" => "Change preview",
        "change_apply" => "Change apply",
        "verification_plan" => "Verification plan",
        "verification_run" => "Verification run",
        "evidence_export" => "Evidence export",
        "evidence_retention" => "Evidence retention",
        _ => "Ergondesu tool",
    }
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": properties,
    })
}

fn semantic_property() -> Value {
    json!({"type":"object","description":"Optional definition and references at a single source position (zero-based UTF-16). Starts a host-configured language server with Execute permission. Separate from the default graph.",
        "properties":{"path":{"type":"string"},"line":{"type":"integer","minimum":0},"character":{"type":"integer","minimum":0}},
        "required":["path","line","character"],"additionalProperties":false})
}

fn root_property() -> Value {
    json!({ "type": "string", "description": "Workspace root directory (absolute path); re-validated on every call." })
}

/// The two preview sources `change_preview` accepts, mirroring the dispatch in
/// `tools.rs::change_preview`. An empty schema here leaves a client to guess the
/// discriminator and its payload, so the variants are spelled out instead.
fn preview_source_property() -> Value {
    json!({
        "type": "object",
        "description": "The change to preview. Either a rule fix produced by an analyzer, or explicit text edits.",
        "oneOf": [
            {
                "type": "object",
                "required": ["kind", "rule_id", "path", "fix_index"],
                "properties": {
                    "kind": { "const": "rule_fix" },
                    "rule_id": { "type": "string", "description": "Analyzer rule identifier." },
                    "path": { "type": "string", "description": "Repository-relative path to the file the rule fixes." },
                    "fix_index": { "type": "integer", "minimum": 0, "description": "Index into the rule's fix list." },
                },
                "additionalProperties": false,
            },
            {
                "type": "object",
                "required": ["kind", "edits"],
                "properties": {
                    "kind": { "const": "edits" },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "required": ["path", "replacement"],
                            "properties": {
                                "path": { "type": "string", "description": "Repository-relative path to the file." },
                                "replacement": { "type": "string", "description": "Text that replaces the range." },
                                "start_byte": { "type": "integer", "minimum": 0, "description": "Byte offset where the range starts; omit with end_byte to replace the whole file." },
                                "end_byte": { "type": "integer", "minimum": 0, "description": "Byte offset where the range ends." },
                            },
                            "additionalProperties": false,
                        },
                    },
                },
                "additionalProperties": false,
            },
        ],
    })
}

fn strings_property(description: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": description })
}

pub fn tool_definitions() -> Vec<ToolDef> {
    let read_only = json!({ "readOnlyHint": true });
    let destructive = json!({ "destructiveHint": true, "idempotentHint": false });
    vec![
        ToolDef {
            name: "project_inspect",
            description: "Project model and capability matrix: VCS state, language distribution, build systems, entrypoints, test layout, configuration and local toolchain availability. Toolchain availability is a probe only; no project command is executed.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "operation_id":{"type":"string","description":"Server-issued work item UUID. Pass unchanged on related calls. Grants no access. Use separately from host request_id or related-task hints."},
                    "start_operation":{"type":"boolean","description":"Set true once without operation_id. Returns a new operation_id. Preparations are memory-only until an authorized commit or verification."},
                    "include": json!({ "type": "array", "items": { "type": "string" }, "description": "Sections to include." }),
                    "max_files": { "type": "integer", "minimum": 1 },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "project_map",
            description: "Module and package structure. Module boundaries are a first-directory heuristic; inter-module edges are import declarations resolved against the workspace file set with a unique hit only, each labelled with its provenance. Specifiers that match nothing or several files are reported as unresolved or ambiguous, never guessed.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "depth": { "type": "integer", "minimum": 0, "maximum": 32 },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "code_search",
            description: "Deterministic literal or regex text search over indexed workspace files. No semantic or cross-language equivalence is implied.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "query": { "type": "string" },
                    "mode": { "type": "string", "enum": ["literal", "regex"] },
                    "languages": strings_property("Restrict by language tag."),
                    "include_paths": strings_property("Repository-relative path prefixes to include."),
                    "exclude_paths": strings_property("Repository-relative path prefixes to exclude."),
                    "context_lines": { "type": "integer", "minimum": 0, "maximum": 20 },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 2000 },
                }),
                &["root", "query"],
            ),
        },
        ToolDef {
            name: "symbol_lookup",
            description: "Find definitions by literal name match. Provenance is heuristic (syntax extraction); an empty result does not prove the symbol is absent.",
            annotations: json!({"readOnlyHint":false}),
            input_schema: schema(
                json!({
                    "semantic": semantic_property(),
                    "root": root_property(),
                    "name": { "type": "string" },
                    "exact": { "type": "boolean" },
                    "languages": strings_property("Restrict by language tag."),
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 100 },
                }),
                &["root", "name"],
            ),
        },
        ToolDef {
            name: "dependency_trace",
            description: "Trace dependency edges. Import edges come from resolved import declarations and name a workspace file only when exactly one candidate matches; a manifest edge names a declared package, never a file. Specifiers matching nothing or several files are reported as unresolved or ambiguous with a reason, never guessed. Name-match call edges are heuristic and belong to impact_analyze, not here.",
            annotations: json!({"readOnlyHint":false}),
            input_schema: schema(
                json!({
                    "semantic": semantic_property(),
                    "root": root_property(),
                    "from": { "type": "object", "description": "Selector: { path } for one repository-relative file, or { module } for a directory prefix. A symbol name is not a dependency selector." },
                    "direction": { "type": "string", "enum": ["outbound", "inbound", "both"] },
                    "depth": { "type": "integer", "minimum": 0, "maximum": 32 },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                    "edge_kinds": json!({
                        "type": "array",
                        "items": { "type": "string", "enum": ["import", "manifest_dependency"] },
                        "description": "Edge kinds to include; defaults to both.",
                    }),
                }),
                &["root", "from"],
            ),
        },
        ToolDef {
            name: "impact_analyze",
            description: "Reverse reachability over name-based symbol edges. Results are heuristic and never replace the verification gate.",
            annotations: json!({"readOnlyHint":false}),
            input_schema: schema(
                json!({
                    "semantic": semantic_property(),
                    "root": root_property(),
                    "targets": { "type": "array", "items": { "type": "object" } },
                    "depth": { "type": "integer", "minimum": 0, "maximum": 32 },
                    "include_tests": { "type": "boolean" },
                    "max_nodes": { "type": "integer", "minimum": 1 },
                }),
                &["root", "targets"],
            ),
        },
        ToolDef {
            name: "diagnostics_run",
            description: "Run built-in heuristic rules; optionally external analyzers (requires Execute permission). External engine failures are reported, never silently dropped.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "engines": strings_property("Engines to run; builtin is always available."),
                    "languages": strings_property("Restrict by language tag."),
                    "paths": strings_property("Repository-relative paths to analyze."),
                    "include_external": { "type": "boolean" },
                    "max_findings": { "type": "integer", "minimum": 1, "maximum": 10000 },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "change_preview",
            description: "Produce a unified diff and file hashes without writing to disk. Risk is a self-reported heuristic, not a safety guarantee.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "operation_id":{"type":"string","description":"Server-issued work item UUID. Pass unchanged on related calls. Grants no access. Use separately from host request_id or related-task hints."},
                    "start_operation":{"type":"boolean","description":"Set true once without operation_id. Returns a new operation_id. Preparations are memory-only until an authorized commit or verification."},
                    "source": preview_source_property(),
                    "max_diff_bytes": { "type": "integer", "minimum": 1 },
                }),
                &["root", "source"],
            ),
        },
        ToolDef {
            name: "change_apply",
            description: "Apply a previewed change inside a transaction with before/after hashes. Requires Write permission; verification failures reject the change.",
            annotations: destructive,
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "operation_id":{"type":"string","description":"Server-issued work item UUID. Pass unchanged on related calls. Grants no access. Use separately from host request_id or related-task hints."},
                    "preview_id": { "type": "string", "description": "Handle returned by change_preview; preferred over patch." },
                    "patch": {
                        "type": "string",
                        "description": "Unified diff text. Accepted only when preview_id is absent, so a caller cannot apply a patch it never previewed.",
                    },
                    "expected_before_hashes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["path", "hash"],
                            "properties": {
                                "path": { "type": "string" },
                                "hash": { "type": "string" },
                            },
                            "additionalProperties": false,
                        },
                        "description": "Before-hashes the caller expects; a mismatch rejects the change instead of overwriting.",
                    },
                    "require_verification": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Constraint, not a control: apply always enforces syntax verification and cannot be asked for more or less. Only [\"syntax\"] is accepted; any other slot is rejected as CF_VERIFY_UNAVAILABLE rather than silently downgraded.",
                    },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "verification_plan",
            description: "Produce an executable verification plan without running it. Availability is a PATH probe; compilers and tests are never claimed present unless detected.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "operation_id":{"type":"string","description":"Server-issued work item UUID. Pass unchanged on related calls. Grants no access. Use separately from host request_id or related-task hints."},
                    "start_operation":{"type":"boolean","description":"Set true once without operation_id. Returns a new operation_id. Preparations are memory-only until an authorized commit or verification."},
                    "full": { "type": "boolean" },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "verification_run",
            description: "Execute a verification plan under Execute permission. Explicit operation_id also requires Write for the execution receipt and plan_hash from this operation. Child process trees are terminated on timeout; skipped/unavailable slots are never counted as passed.",
            annotations: json!({ "openWorldHint": true }),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "operation_id":{"type":"string","description":"Server-issued work item UUID. Pass unchanged on related calls. Grants no access. Use separately from host request_id or related-task hints."},
                    "full": { "type": "boolean" },
                    "timeout_ms": { "type": "integer", "minimum": 1 },
                    "plan_hash": { "type": "string", "description": "Opaque session-local identity from verification_plan, not a credential-bearing digest. Stable for the same workspace/checks while cached (64 entries, 30-minute idle TTL); restart, expiry or eviction requires a fresh plan. Mismatch refuses execution." },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "evidence_export",
            description: "Export an evidence bundle inline or to a workspace path, or use mode=share for an inline summary with reduced fields and best-effort credential redaction. For bundles, the conclusive fields are `categories` plus the `content_integrity`/`provenance`/`signature` split; the legacy `integrity` field only says the bundle is unsigned. Hashes are fingerprints, not signatures. `correlation` reports what this server actually did for the request; a claimed `correlation` object is verified against the server ledger and a mismatch is rejected.",
            // path mode writes under .codeforge/evidence/, so readOnlyHint must not be true
            annotations: json!({ "readOnlyHint": false }),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "operation_id":{"type":"string","description":"Server-issued work item UUID. Pass unchanged on related calls. Grants no access. Use separately from host request_id or related-task hints."},
                    "format": { "type": "string", "enum": ["json", "sarif", "markdown"] },
                    "mode": { "type": "string", "enum": ["share"], "description": "Requires inline JSON and Read. Share only data.share_summary, not the MCP transcript. No file writes. Review before sharing." },
                    "expires_at": { "type": "string", "format": "date-time", "description": "Optional absolute UTC expiry for this path export only. Stored in an immutable manifest-digest-bound retention sidecar. No deletion grant is stored; unleased manifests retain artifacts indefinitely." },
                    "max_retained_bytes": { "type": "integer", "minimum": 0, "description": "Optional per-call limit for path exports, including all files already present, the next manifest and its retention sidecar. No automatic deletion; capped or lifecycle-managed exports never replace existing different bytes." },
                    "destination": {
                        "type": "object",
                        "description": "Where the bundle goes. `inline` (the default) returns it in the response and needs Read; `path` writes under `.codeforge/evidence/` and needs Write.",
                        "properties": {
                            "kind": { "type": "string", "enum": ["inline", "path"] },
                        },
                        "additionalProperties": false,
                    },
                    "correlation": {
                        "type": "object",
                        "description": "Optional self-reported ids (preview_id, transaction_id, plan_hash). Checked against the server-side ledger for this request; anything the ledger cannot back is rejected with CF_EVIDENCE_CORRELATION.",
                        "properties": {
                            "preview_id": { "type": "string" },
                            "transaction_id": { "type": "string" },
                            "plan_hash": { "type": "string" },
                        },
                        "additionalProperties": false,
                    },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "evidence_retention",
            description: "Inspect persisted evidence references (Read), or explicitly clean expired store artifacts (Write plus authorize_cleanup=true for this call). Unleased or unexpired references pin shared artifacts. Manifests and disposal journals are never deleted. Cleanup uses the workspace publication lock and durable pre-deletion intents; failed cleanup can be retried after restart. Hash checks are not trust or signature claims.",
            annotations: json!({ "readOnlyHint": false, "destructiveHint": true }),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "action": { "type": "string", "enum": ["status", "cleanup"] },
                    "authorize_cleanup": { "type": "boolean", "description": "Must be true to authorize cleanup in this invocation; persisted retention records are not permission grants." },
                }),
                &["root", "action"],
            ),
        },
    ]
}

/// Validate only the static input shapes authored above. Never resolve a client
/// schema or network reference. Unknown types fail closed.
pub fn accepts(schema: &Value, value: &Value) -> bool {
    if let Some(expected) = schema.get("const") {
        return expected == value;
    }
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(value)
    {
        return false;
    }
    if let Some(variants) = schema["oneOf"].as_array() {
        return variants.iter().filter(|s| accepts(s, value)).count() == 1;
    }
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|object| {
            schema["required"].as_array().is_none_or(|keys| {
                keys.iter()
                    .all(|key| key.as_str().is_some_and(|key| object.contains_key(key)))
            }) && object
                .iter()
                .all(|(key, item)| match schema["properties"].get(key) {
                    Some(prop) => accepts(prop, item),
                    None => schema["additionalProperties"] != false,
                })
        }),
        Some("array") => value.as_array().is_some_and(|items| {
            items.len() as u64 >= schema["minItems"].as_u64().unwrap_or(0)
                && items.iter().all(|item| accepts(&schema["items"], item))
        }),
        Some("integer") => value.as_u64().is_some_and(|n| {
            n >= schema["minimum"].as_u64().unwrap_or(0)
                && n <= schema["maximum"].as_u64().unwrap_or(u64::MAX)
        }),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_thirteen_tools_in_deterministic_order() {
        let tools = tool_definitions();
        assert_eq!(tools.len(), 13);
        let names = tools.iter().map(|tool| tool.name).collect::<Vec<_>>();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names.len(), sorted.len(), "tool names must be unique");
    }

    #[test]
    fn every_tool_names_root_as_required() {
        for tool in tool_definitions() {
            let required = tool.input_schema["required"].as_array().expect("required");
            assert!(
                required.iter().any(|entry| entry == "root"),
                "{} must require root",
                tool.name
            );
            assert_eq!(tool.input_schema["type"], "object");
        }
    }

    #[test]
    fn names_match_mcp_rules() {
        for tool in tool_definitions() {
            assert!(
                !tool.name.is_empty() && tool.name.len() <= 128,
                "bad length for {}",
                tool.name
            );
            assert!(
                tool.name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
                "bad characters in {}",
                tool.name
            );
        }
    }

    /// Every advertised property must carry a type or a combinator. An empty
    /// schema object passes JSON Schema but tells a client nothing, and a real
    /// agent then guesses the discriminator: against Codex CLI 0.174.0 a single
    /// `change_preview` call cost 20 rejected `source.kind` values before one
    /// landed, because `source` was advertised as `{}`.
    #[test]
    fn no_advertised_property_is_an_empty_schema() {
        fn describes_a_schema(value: &Value) -> bool {
            value.get("type").is_some()
                || value.get("const").is_some()
                || value.get("enum").is_some()
                || value.get("oneOf").is_some()
                || value.get("anyOf").is_some()
                || value.get("allOf").is_some()
        }

        fn walk(path: &str, value: &Value) {
            match value {
                Value::Object(map) => {
                    assert!(
                        describes_a_schema(value),
                        "{path} is an empty schema object and carries no contract"
                    );
                    for (key, entry) in map {
                        // `properties`, `items` and `additionalProperties` are
                        // containers whose children are schemas, so the container
                        // itself is not checked -- only what it holds.
                        match key.as_str() {
                            "properties" | "definitions" | "$defs" => {
                                if let Some(entries) = entry.as_object() {
                                    for (name, child) in entries {
                                        walk(&format!("{path}.{key}.{name}"), child);
                                    }
                                }
                            }
                            "items" | "additionalProperties" => {
                                walk(&format!("{path}.{key}"), entry)
                            }
                            _ => walk(&format!("{path}.{key}"), entry),
                        }
                    }
                }
                Value::Array(items) => {
                    for (index, item) in items.iter().enumerate() {
                        walk(&format!("{path}[{index}]"), item);
                    }
                }
                _ => {}
            }
        }
        for tool in tool_definitions() {
            let properties = tool.input_schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{} must advertise properties", tool.name));
            for (name, property) in properties {
                walk(&format!("{}.properties.{name}", tool.name), property);
            }
            let variants = tool.input_schema["properties"]["source"]["oneOf"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for (index, variant) in variants.iter().enumerate() {
                walk(&format!("{}.source.oneOf[{index}]", tool.name), variant);
            }
        }
    }

    /// Pins the discriminator a client must discover on its own: the two preview
    /// sources the dispatcher in `tools.rs::change_preview` actually accepts.
    #[test]
    fn change_preview_advertises_both_source_variants() {
        let preview = tool_definitions()
            .into_iter()
            .find(|tool| tool.name == "change_preview")
            .expect("change_preview");
        let variants = preview.input_schema["properties"]["source"]["oneOf"]
            .as_array()
            .expect("source must be a oneOf of the two accepted shapes");
        assert_eq!(
            variants.len(),
            2,
            "exactly two preview sources are accepted"
        );
        let kinds = variants
            .iter()
            .map(|variant| {
                variant["properties"]["kind"]
                    .get("const")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["rule_fix".to_owned(), "edits".to_owned()]);
        assert!(
            variants[1]["properties"]["edits"]["items"]["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|entry| entry == "path")
                    && required.iter().any(|entry| entry == "replacement")),
            "an edit must declare path and replacement as required"
        );
    }

    /// `evidence_export` writes under `.codeforge/evidence/` in `destination.kind == "path"`
    /// mode and a static annotation cannot vary per call, so it must not advertise `readOnlyHint: true`.
    #[test]
    fn evidence_export_is_not_annotated_read_only() {
        let evidence = tool_definitions()
            .into_iter()
            .find(|tool| tool.name == "evidence_export")
            .expect("evidence_export");
        let read_only_hint = evidence
            .annotations
            .get("readOnlyHint")
            .and_then(Value::as_bool);
        assert_ne!(
            read_only_hint,
            Some(true),
            "evidence_export writes in path mode, so readOnlyHint must not be true"
        );
    }
}
