//! Typed answers: output schema reader, its check and the member list
//!
//! Reads only the JSON Schema keywords listed in `keyword`, any other is
//! an error, so a schema this reader does not understand never passes

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::{ToolResult, type_name};

/// Tools whose success is typed, the other tools answer text only
pub const TYPED_TOOLS: [&str; 17] = [
    "opi_target_list",
    "opi_session_acquire",
    "opi_session_detach",
    "opi_debug_halt",
    "opi_debug_run",
    "opi_debug_reset",
    "opi_register_read",
    "opi_memory_read",
    "opi_memory_write",
    "opi_flash_program",
    "opi_flash_verify",
    "opi_events_read",
    "opi_breakpoint_set",
    "opi_breakpoint_clear",
    "opi_rtt_read",
    "opi_debug_stack_trace",
    "opi_semihosting_read",
];

/// Dialect a tool schema names
const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// Where a `$ref` may point
const DEFS: &str = "#/$defs/";

const TYPES: [&str; 7] = [
    "array", "boolean", "integer", "null", "number", "object", "string",
];

/// Schemas of the golden tool list, None for a text-only tool
///
/// The served list equals the golden, checked in tests/tools.rs
static GOLDEN_SCHEMAS: LazyLock<BTreeMap<String, Option<OutputSchema>>> = LazyLock::new(|| {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/tools.json");
    let tools: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    output_schemas(&tools)
});

/// Output schema of each listed tool, None where the tool has none
pub fn output_schemas(tools: &[Value]) -> BTreeMap<String, Option<OutputSchema>> {
    tools
        .iter()
        .map(|tool| {
            let name = tool["name"].as_str().unwrap().to_owned();
            let schema = tool.get("outputSchema").map(|schema| {
                OutputSchema::read(schema).unwrap_or_else(|problem| panic!("{name}: {problem}"))
            });
            (name, schema)
        })
        .collect()
}

/// Success of a tool has the form its golden schema tells
pub fn assert_form(tool: &str, result: &ToolResult) {
    let schema = GOLDEN_SCHEMAS
        .get(tool)
        .unwrap_or_else(|| panic!("{tool} is not in the golden tool list"));
    assert_form_of(tool, schema.as_ref(), result);
}

/// Typed: structured content fits the schema, its JSON is the one text
/// block. Text only: no structured content
pub fn assert_form_of(tool: &str, schema: Option<&OutputSchema>, result: &ToolResult) {
    assert_eq!(
        schema.is_some(),
        TYPED_TOOLS.contains(&tool),
        "{tool} has an outputSchema"
    );
    let whole = &result.0;
    let Some(schema) = schema else {
        assert!(
            whole.get("structuredContent").is_none(),
            "{tool} is text only: {whole}"
        );
        return;
    };
    let structured = whole
        .get("structuredContent")
        .unwrap_or_else(|| panic!("{tool} has no structuredContent: {whole}"));
    assert_eq!(
        whole["content"].as_array().map(Vec::len),
        Some(1),
        "{tool}: {whole}"
    );
    assert_eq!(result.text(), structured.to_string(), "{tool}: text");
    schema
        .check(structured)
        .unwrap_or_else(|problem| panic!("{tool}: {problem}: {structured}"));
}

/// Failure of a tool keeps its error shape, its golden schema admits it
pub fn assert_error_form(tool: &str, result: &ToolResult) {
    let schema = GOLDEN_SCHEMAS
        .get(tool)
        .unwrap_or_else(|| panic!("{tool} is not in the golden tool list"));
    assert_error_form_of(tool, schema.as_ref(), result);
}

/// Structured error with the same JSON as text, for a typed tool one that
/// fits the error branch of its schema and not the success branch
pub fn assert_error_form_of(tool: &str, schema: Option<&OutputSchema>, result: &ToolResult) {
    let whole = &result.0;
    assert_eq!(whole["isError"], true, "{tool}: {whole}");
    let error = whole
        .get("structuredContent")
        .unwrap_or_else(|| panic!("{tool} failed with no structuredContent: {whole}"));
    assert_eq!(result.text(), error.to_string(), "{tool}: text");
    if let Some(schema) = schema {
        schema
            .check_error(error)
            .unwrap_or_else(|problem| panic!("{tool}: {problem}: {error}"));
    }
}

/// Output schema whose every keyword this reader knows
///
/// An object root with two `anyOf` branches, the success shape and the
/// error shape. Stock clients check a failure against the schema too
#[derive(Debug)]
pub struct OutputSchema {
    root: Value,
    success: Value,
    error: Value,
}

/// How a value is held against a schema
#[derive(Clone, Copy, PartialEq, Eq)]
enum Members {
    /// As JSON Schema says, a member the schema does not name is fine
    Open,
    /// Every member must be named by the schema
    Named,
}

impl OutputSchema {
    /// Read the whole schema, unreached parts too
    pub fn read(root: &Value) -> Result<Self, String> {
        let mut schema = Self {
            root: root.clone(),
            success: Value::Null,
            error: Value::Null,
        };
        if root["type"] != "object" {
            return Err(format!("the root is not an object schema: {root}"));
        }
        schema.known(root, "")?;
        let branches = root["anyOf"].as_array().map(Vec::as_slice);
        let Some([one, other]) = branches else {
            return Err("the root has no success and error branch".to_owned());
        };
        let [one, other] = [one, other].map(|branch| schema.resolved(branch).clone());
        if one["type"] != "object" || other["type"] != "object" {
            return Err("a branch is not an object schema".to_owned());
        }
        let is_error = |branch: &Value| branch["required"] == json!(["message"]);
        (schema.success, schema.error) = match (is_error(&one), is_error(&other)) {
            (false, true) => (one, other),
            (true, false) => (other, one),
            _ => return Err("not one branch requires only message".to_owned()),
        };
        Ok(schema)
    }

    /// Value fits the success branch, has no member it leaves out, and does
    /// not read as an error
    pub fn check(&self, value: &Value) -> Result<(), String> {
        self.fits(&self.success, value, "", Members::Named)?;
        match self.fits(&self.error, value, "", Members::Open) {
            Ok(()) => Err("a success fits the error branch".to_owned()),
            Err(_) => Ok(()),
        }
    }

    /// Value fits the error branch and does not read as a success
    pub fn check_error(&self, value: &Value) -> Result<(), String> {
        self.fits(&self.error, value, "", Members::Open)?;
        match self.fits(&self.success, value, "", Members::Open) {
            Ok(()) => Err("an error fits the success branch".to_owned()),
            Err(_) => Ok(()),
        }
    }

    /// Error branch, the same for every tool
    pub fn error(&self) -> &Value {
        &self.error
    }

    /// The schema a `$ref` points to, else the schema itself
    fn resolved<'a>(&'a self, schema: &'a Value) -> &'a Value {
        schema.get("$ref").map_or(schema, |reference| {
            self.definition(reference).expect("read checked the $ref")
        })
    }

    /// One line per member of a success: path, ? when not required, types
    ///
    /// Example: `board.serial?: string`, `words[]: string`
    pub fn members(&self) -> Vec<String> {
        let mut lines = Vec::new();
        self.list(&self.success, "", &mut lines);
        lines.sort_unstable();
        lines
    }

    fn known(&self, schema: &Value, at: &str) -> Result<(), String> {
        if *schema == Value::Bool(true) {
            return Ok(());
        }
        let keywords = schema
            .as_object()
            .ok_or_else(|| format!("{at}: not a schema: {schema}"))?;
        for (name, value) in keywords {
            self.keyword(keywords, name, value, at)?;
        }
        Ok(())
    }

    fn keyword(
        &self,
        schema: &Map<String, Value>,
        name: &str,
        value: &Value,
        at: &str,
    ) -> Result<(), String> {
        let fine = match name {
            "$schema" => at.is_empty() && value == DIALECT,
            "description" => value.is_string(),
            "type" => {
                let types = types(value);
                !types.is_empty() && types.iter().all(|name| TYPES.contains(name))
            }
            "format" => value.as_str().and_then(format_max).is_some(),
            "minimum" => value.is_number(),
            "$ref" => self.definition(value).is_some(),
            "required" => value.as_array().is_some_and(|names| {
                names.iter().all(|name| {
                    name.as_str()
                        .zip(schema.get("properties"))
                        .is_some_and(|(name, properties)| properties.get(name).is_some())
                })
            }),
            "items" => return self.known(value, &format!("{at}[]")),
            "anyOf" if at.is_empty() => {
                for branch in value.as_array().into_iter().flatten() {
                    self.known(branch, "anyOf")?;
                }
                value.is_array()
            }
            "properties" | "$defs" => {
                let parts = value
                    .as_object()
                    .ok_or_else(|| format!("{at}: {name} is not an object"))?;
                for (part, schema) in parts {
                    self.known(schema, &format!("{at}.{part}"))?;
                }
                true
            }
            _ => return Err(format!("{at}: unknown keyword {name}")),
        };
        if fine {
            Ok(())
        } else {
            Err(format!("{at}: {name} does not read: {value}"))
        }
    }

    fn definition(&self, reference: &Value) -> Option<&Value> {
        self.root["$defs"].get(reference.as_str()?.strip_prefix(DEFS)?)
    }

    fn fits(&self, schema: &Value, value: &Value, at: &str, named: Members) -> Result<(), String> {
        if schema.get("$ref").is_some() {
            self.fits(self.resolved(schema), value, at, named)?;
        }
        if let Some(allowed) = schema.get("type") {
            let allowed = types(allowed);
            if !allowed.iter().any(|name| is_type(value, name)) {
                return Err(format!("{at}: {value} is not {}", allowed.join("|")));
            }
        }
        if value.is_number() {
            if let Some(max) = schema["format"].as_str().and_then(format_max)
                && value.as_u64().is_none_or(|number| number > max)
            {
                return Err(format!("{at}: {value} is not {}", schema["format"]));
            }
            if let Some(minimum) = schema["minimum"].as_f64()
                && value.as_f64().unwrap() < minimum
            {
                return Err(format!("{at}: {value} is below {minimum}"));
            }
        }
        if let Some(items) = schema.get("items") {
            for (n, item) in value.as_array().into_iter().flatten().enumerate() {
                self.fits(items, item, &format!("{at}[{n}]"), named)?;
            }
        }
        let Some(members) = value.as_object() else {
            return Ok(());
        };
        for name in names(&schema["required"]) {
            if !members.contains_key(name) {
                return Err(format!("{at}: {name} is missing"));
            }
        }
        if let Some(properties) = schema.get("properties") {
            for (name, member) in members {
                match properties.get(name) {
                    Some(declared) => {
                        self.fits(declared, member, &format!("{at}.{name}"), named)?;
                    }
                    None if named == Members::Open => {}
                    None => return Err(format!("{at}: {name} is not in the schema")),
                }
            }
        }
        Ok(())
    }

    fn list(&self, schema: &Value, at: &str, lines: &mut Vec<String>) {
        let schema = self.resolved(schema);
        let required = names(&schema["required"]);
        for (name, member) in schema["properties"].as_object().into_iter().flatten() {
            let path = format!("{at}{name}");
            let mark = if required.contains(&name.as_str()) {
                ""
            } else {
                "?"
            };
            lines.push(format!("{path}{mark}: {}", self.type_text(member)));
            self.list(member, &format!("{path}."), lines);
        }
        if let Some(items) = schema.get("items") {
            let path = format!("{}[]", at.trim_end_matches('.'));
            lines.push(format!("{path}: {}", self.type_text(items)));
            self.list(items, &format!("{path}."), lines);
        }
    }

    /// Types joined with |, any where the schema names none
    fn type_text(&self, schema: &Value) -> String {
        match self.resolved(schema).get("type") {
            Some(allowed) => {
                let sorted: BTreeSet<&str> = types(allowed).into_iter().collect();
                Vec::from_iter(sorted).join("|")
            }
            None => "any".to_owned(),
        }
    }
}

/// Type names of a `type` keyword, one name or an array of them
fn types(value: &Value) -> Vec<&str> {
    value
        .as_str()
        .map_or_else(|| names(value), |name| vec![name])
}

/// Strings of an array, empty for anything else
fn names(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// Largest value of an integer format, None for a format not known
fn format_max(format: &str) -> Option<u64> {
    match format {
        "uint32" => Some(u32::MAX.into()),
        "uint" | "uint64" => Some(u64::MAX),
        _ => None,
    }
}

fn is_type(value: &Value, name: &str) -> bool {
    match name {
        "integer" => value.is_u64() || value.is_i64(),
        _ => type_name(value) == name,
    }
}
