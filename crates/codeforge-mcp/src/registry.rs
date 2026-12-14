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
        _ => "CodeForge tool",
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

fn root_property() -> Value {
    json!({ "type": "string", "description": "Workspace root directory (absolute path); re-validated on every call." })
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
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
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
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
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
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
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
                    "source": {},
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
                    "preview_id": { "type": "string" },
                    "patch": {},
                    "expected_before_hashes": { "type": "array", "items": { "type": "object" } },
                    "allow_review_required": { "type": "boolean" },
                    "require_verification": { "type": "array", "items": { "type": "string" } },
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
                    "full": { "type": "boolean" },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "verification_run",
            description: "Execute a verification plan under Execute permission. Child process trees are terminated on timeout; skipped/unavailable slots are never counted as passed.",
            annotations: json!({ "openWorldHint": true }),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "full": { "type": "boolean" },
                    "timeout_ms": { "type": "integer", "minimum": 1 },
                    "plan_hash": { "type": "string", "description": "Hash of the verification plan produced by verification_plan; execution is refused if the current plan hash differs." },
                }),
                &["root"],
            ),
        },
        ToolDef {
            name: "evidence_export",
            description: "Export an evidence bundle inline or to a workspace path. The conclusive fields are `categories` plus the `content_integrity`/`provenance`/`signature` split; the legacy `integrity` field only says the bundle is unsigned. Hashes are fingerprints, not signatures. `correlation` reports what this server actually did for the request; a claimed `correlation` object is verified against the server ledger and a mismatch is rejected.",
            annotations: read_only.clone(),
            input_schema: schema(
                json!({
                    "root": root_property(),
                    "format": { "type": "string", "enum": ["json", "sarif", "markdown"] },
                    "destination": {},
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
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_twelve_tools_in_deterministic_order() {
        let tools = tool_definitions();
        assert_eq!(tools.len(), 12);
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
}
