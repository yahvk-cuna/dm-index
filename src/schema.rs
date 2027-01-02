use std::collections::BTreeMap;

use anyhow::Result;
use schemars::{JsonSchema, schema_for};

use crate::cli::SchemaTarget;
use crate::db::{CacheCleanJson, CacheLsJson};
use crate::query::{
    ChildOut, FileOutline, FindRow, GetJsonSchema, IndexStatusJson, JsonEnvelope,
    MacroJsonEnvelope, ProcOutputItem, RefOut, SchemaItem, TypeReport,
};

/// Combined JSON Schema mapping every command's `--json` output shape.
#[derive(JsonSchema)]
#[schemars(rename = "DmIndexSchemas")]
#[allow(dead_code)]
pub struct AllCommandSchemas {
    pub index: IndexStatusJson,
    pub status: IndexStatusJson,
    pub find: JsonEnvelope<FindRow>,
    pub file: FileOutline,
    #[schemars(rename = "type")]
    pub type_cmd: JsonEnvelope<TypeReport>,
    pub proc: JsonEnvelope<ProcOutputItem>,
    #[schemars(rename = "macro")]
    pub macro_cmd: MacroJsonEnvelope,
    pub get: GetJsonSchema,
    pub refs: JsonEnvelope<RefOut>,
    pub children: JsonEnvelope<ChildOut>,
    pub sql: JsonEnvelope<BTreeMap<String, serde_json::Value>>,
    #[schemars(rename = "sql-schema")]
    pub sql_schema: JsonEnvelope<SchemaItem>,
    #[schemars(rename = "cache-ls")]
    pub cache_ls: CacheLsJson,
    #[schemars(rename = "cache-prune")]
    pub cache_prune: CacheCleanJson,
    #[schemars(rename = "cache-clear")]
    pub cache_clear: CacheCleanJson,
}

pub fn cmd_schema(target: Option<SchemaTarget>, json: bool) -> Result<String> {
    let schema = match target {
        None => schema_for!(AllCommandSchemas),
        Some(SchemaTarget::Index) => schema_for!(IndexStatusJson),
        Some(SchemaTarget::Status) => schema_for!(IndexStatusJson),
        Some(SchemaTarget::Find) => schema_for!(JsonEnvelope<FindRow>),
        Some(SchemaTarget::File) => schema_for!(FileOutline),
        Some(SchemaTarget::Type) => schema_for!(JsonEnvelope<TypeReport>),
        Some(SchemaTarget::Proc) => schema_for!(JsonEnvelope<ProcOutputItem>),
        Some(SchemaTarget::Macro) => schema_for!(MacroJsonEnvelope),
        Some(SchemaTarget::Get) => schema_for!(GetJsonSchema),
        Some(SchemaTarget::Refs) => schema_for!(JsonEnvelope<RefOut>),
        Some(SchemaTarget::Children) => schema_for!(JsonEnvelope<ChildOut>),
        Some(SchemaTarget::Sql) => schema_for!(JsonEnvelope<BTreeMap<String, serde_json::Value>>),
        Some(SchemaTarget::SqlSchema) => schema_for!(JsonEnvelope<SchemaItem>),
        Some(SchemaTarget::CacheLs) => schema_for!(CacheLsJson),
        Some(SchemaTarget::CachePrune) => schema_for!(CacheCleanJson),
        Some(SchemaTarget::CacheClear) => schema_for!(CacheCleanJson),
    };
    if json {
        let mut out = serde_json::to_string_pretty(&schema)?;
        out.push('\n');
        return Ok(out);
    }
    let val = serde_json::to_value(&schema)?;
    Ok(render_compact_schema(&val, target.is_none()))
}

fn format_ts_type(
    node: &serde_json::Value,
    defs: &serde_json::Map<String, serde_json::Value>,
    inline_envelopes: bool,
) -> String {
    if let Some(ref_str) = node.get("$ref").and_then(|v| v.as_str())
        && let Some(name) = ref_str.strip_prefix("#/$defs/")
    {
        if inline_envelopes
            && name.starts_with("JsonEnvelope")
            && let Some(def) = defs.get(name)
        {
            return format_envelope_shorthand(def, defs, inline_envelopes);
        }
        return name.to_owned();
    }

    if let Some(variants) = node.get("anyOf").and_then(|v| v.as_array()) {
        return variants
            .iter()
            .map(|v| format_ts_type(v, defs, inline_envelopes))
            .collect::<Vec<_>>()
            .join(" | ");
    }

    if let Some(variants) = node.get("oneOf").and_then(|v| v.as_array()) {
        return variants
            .iter()
            .map(|v| format_ts_type(v, defs, inline_envelopes))
            .collect::<Vec<_>>()
            .join(" | ");
    }

    if let Some(enum_vals) = node.get("enum").and_then(|v| v.as_array()) {
        return enum_vals
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join(" | ");
    }

    if let Some(const_val) = node.get("const") {
        return const_val.to_string();
    }

    if let Some(ty) = node.get("type") {
        match ty {
            serde_json::Value::String(s) => {
                return format_single_json_type(s, node, defs, inline_envelopes);
            }
            serde_json::Value::Array(arr) => {
                let mut parts: Vec<String> = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(s) = item.as_str() {
                        parts.push(format_single_json_type(s, node, defs, inline_envelopes));
                    }
                }
                return parts.join(" | ");
            }
            _ => {}
        }
    }

    "any".to_owned()
}

fn format_single_json_type(
    ty: &str,
    node: &serde_json::Value,
    defs: &serde_json::Map<String, serde_json::Value>,
    inline_envelopes: bool,
) -> String {
    match ty {
        "string" => "string".to_owned(),
        "boolean" => "bool".to_owned(),
        "null" => "null".to_owned(),
        "integer" => "int".to_owned(),
        "number" => "float".to_owned(),
        "array" => {
            if let Some(prefix) = node.get("prefixItems").and_then(|v| v.as_array()) {
                let elems = prefix
                    .iter()
                    .map(|p| format_ts_type(p, defs, inline_envelopes))
                    .collect::<Vec<_>>()
                    .join(", ");
                return format!("[{elems}]");
            }
            match node.get("items") {
                Some(items) => {
                    let inner = format_ts_type(items, defs, inline_envelopes);
                    if inner.contains(" | ") {
                        format!("({inner})[]")
                    } else {
                        format!("{inner}[]")
                    }
                }
                None => "any[]".to_owned(),
            }
        }
        "object" => {
            if let Some(add_props) = node.get("additionalProperties") {
                if add_props == &serde_json::Value::Bool(true) {
                    return "Record<string, any>".to_owned();
                }
                if add_props.is_object() {
                    let vty = format_ts_type(add_props, defs, inline_envelopes);
                    return format!("Record<string, {vty}>");
                }
            }
            if node.get("properties").is_some() {
                return "object".to_owned();
            }
            "Record<string, any>".to_owned()
        }
        other => other.to_owned(),
    }
}

fn format_envelope_shorthand(
    def: &serde_json::Value,
    defs: &serde_json::Map<String, serde_json::Value>,
    inline_envelopes: bool,
) -> String {
    if let Some(items_prop) = def
        .get("properties")
        .and_then(|p| p.get("items"))
        .and_then(|i| i.get("items"))
    {
        let inner = format_ts_type(items_prop, defs, inline_envelopes);
        return format!("JsonEnvelope<{inner}>");
    }
    "JsonEnvelope<any>".to_owned()
}

fn render_object_def(
    out: &mut String,
    name: &str,
    node: &serde_json::Value,
    defs: &serde_json::Map<String, serde_json::Value>,
    inline_envelopes: bool,
) {
    if let Some(variants) = node.get("anyOf").and_then(|v| v.as_array()) {
        let union = variants
            .iter()
            .map(|v| format_ts_type(v, defs, inline_envelopes))
            .collect::<Vec<_>>()
            .join(" | ");
        out.push_str(&format!("type {name} = {union}\n"));
        return;
    }

    if let Some(enum_vals) = node.get("enum").and_then(|v| v.as_array()) {
        let union = enum_vals
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join(" | ");
        out.push_str(&format!("type {name} = {union}\n"));
        return;
    }

    let Some(props) = node.get("properties").and_then(|p| p.as_object()) else {
        let ty = format_ts_type(node, defs, inline_envelopes);
        out.push_str(&format!("type {name} = {ty}\n"));
        return;
    };

    let required: std::collections::HashSet<&str> = node
        .get("required")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    out.push_str(&format!("type {name} = {{\n"));
    for (field, schema) in props {
        let opt = if required.contains(field.as_str()) {
            ""
        } else {
            "?"
        };
        let ts_ty = format_ts_type(schema, defs, inline_envelopes);
        out.push_str(&format!("  {field}{opt}: {ts_ty}\n"));
    }
    out.push_str("}\n");
}

fn render_compact_schema(root: &serde_json::Value, is_all: bool) -> String {
    let empty = serde_json::Map::new();
    let defs = root
        .get("$defs")
        .and_then(|d| d.as_object())
        .unwrap_or(&empty);

    let mut out = String::new();

    if is_all {
        if let Some(props) = root.get("properties").and_then(|p| p.as_object()) {
            out.push_str("// command -> --json output type\n");
            for (cmd, schema) in props {
                let ts_ty = format_ts_type(schema, defs, true);
                out.push_str(&format!("{cmd}: {ts_ty}\n"));
            }
            out.push('\n');
        }
        out.push_str(
            "type JsonEnvelope<T> = {\n  truncated: bool\n  total: int\n  shown: int\n  items: T[]\n  ambiguous?: AmbiguousEntry[]\n  missing?: string[]\n}\n\n",
        );
        for (name, def) in defs {
            if name.starts_with("JsonEnvelope") {
                continue;
            }
            render_object_def(&mut out, name, def, defs, true);
            out.push('\n');
        }
    } else {
        let title = root
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or("Output");
        let inline_nested_envelopes = !title.starts_with("JsonEnvelope");
        render_object_def(&mut out, title, root, defs, inline_nested_envelopes);
        let emitted_envelope_generic =
            inline_nested_envelopes && defs.keys().any(|k| k.starts_with("JsonEnvelope"));
        if emitted_envelope_generic {
            out.push('\n');
            out.push_str(
                "type JsonEnvelope<T> = {\n  truncated: bool\n  total: int\n  shown: int\n  items: T[]\n  ambiguous?: AmbiguousEntry[]\n  missing?: string[]\n}\n",
            );
        }
        for (name, def) in defs {
            if emitted_envelope_generic && name.starts_with("JsonEnvelope") {
                continue;
            }
            out.push('\n');
            render_object_def(&mut out, name, def, defs, inline_nested_envelopes);
        }
    }

    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::ValueEnum;

    #[test]
    fn all_schema_contains_every_command_key() {
        let out = cmd_schema(None, true).expect("generate combined JSON schema");
        let val: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert!(val.get("$schema").is_some(), "missing $schema");
        let props = val["properties"].as_object().expect("properties object");
        for expected in [
            "index",
            "status",
            "find",
            "file",
            "type",
            "proc",
            "macro",
            "get",
            "refs",
            "children",
            "sql",
            "sql-schema",
            "cache-ls",
            "cache-prune",
            "cache-clear",
        ] {
            assert!(
                props.contains_key(expected),
                "combined schema missing key: {expected}"
            );
        }
        assert_eq!(props.len(), SchemaTarget::value_variants().len());
    }

    #[test]
    fn per_command_schemas_are_valid_json_schema() {
        for target in SchemaTarget::value_variants() {
            let out = cmd_schema(Some(*target), true).expect("generate command JSON schema");
            let val: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
            assert!(
                val.get("$schema").is_some(),
                "missing $schema for {target:?}"
            );
            assert_eq!(val["type"], "object", "expected object root for {target:?}");
            assert!(
                val.get("properties").is_some(),
                "missing properties for {target:?}"
            );
        }
    }

    #[test]
    fn get_schema_marks_var_kind_and_omits_optional_from_required() {
        let out = cmd_schema(Some(SchemaTarget::Get), true).expect("generate get JSON schema");
        let val: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        let req = val["required"].as_array().expect("required array");
        assert!(
            !req.iter().any(|v| v == "missing"),
            "optional skipped field 'missing' should not be required"
        );
        let defs = val["$defs"].as_object().expect("$defs object");
        let get_var_kind = defs.get("GetVarKind").expect("GetVarKind in $defs");
        assert_eq!(get_var_kind["enum"], serde_json::json!(["var"]));
    }

    #[test]
    fn compact_schema_inlines_envelopes_and_covers_all_commands() {
        let out = cmd_schema(None, false).expect("generate compact schema");
        assert!(
            !out.contains("JsonEnvelope2"),
            "numbered envelope leaked:\n{out}"
        );
        assert!(out.contains("type JsonEnvelope<T> = {"));
        assert!(out.contains("find: JsonEnvelope<FindRow>"));
        assert!(out.contains("proc: JsonEnvelope<ProcOutputItem>"));
        assert!(out.contains("sql: JsonEnvelope<Record<string, any>>"));
        assert!(out.contains("missing?: string[]"));
        assert!(out.contains("type GetVarKind = \"var\""));
    }

    #[test]
    fn compact_per_command_schema_renders_concisely() {
        let out = cmd_schema(Some(SchemaTarget::Find), false).expect("generate compact find");
        assert!(out.contains("type JsonEnvelope = {"));
        assert!(out.contains("type FindRow = {"));
        assert!(out.contains("var_type?: string | null"));
    }
}
