//! Old tool names in the texts a client reads

use serde_json::Value;

/// Tool names of 0.9.0, before the prefix
pub const OLD_NAMES: [&str; 25] = [
    "hub_status",
    "probe_list",
    "target_list",
    "session_list",
    "session_attach",
    "session_acquire",
    "session_detach",
    "debug_halt",
    "debug_run",
    "debug_reset",
    "register_read",
    "memory_read",
    "memory_write",
    "flash_program",
    "events_read",
    "breakpoint_set",
    "breakpoint_clear",
    "debug_wait_halt",
    "debug_run_until",
    "debug_run_to",
    "debug_run_to_text",
    "debug_stop_reason",
    "flash_and_run",
    "rtt_read",
    "elf_symbols",
];

/// Members of an answer that hold text written by the server
const OWN_TEXTS: [&str; 4] = ["next_step", "note", "message", "status"];

/// Old names a text holds as whole words, in the order it holds them
pub fn old_names_in(text: &str) -> Vec<&'static str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter_map(|word| OLD_NAMES.into_iter().find(|name| *name == word))
        .collect()
}

/// Server text in an answer names no tool by its old name
pub fn assert_new_names(tool: &str, answer: &Value) {
    match answer {
        Value::Object(members) => {
            for (name, value) in members {
                match value {
                    Value::String(text) if OWN_TEXTS.contains(&name.as_str()) => {
                        assert!(old_names_in(text).is_empty(), "{tool}: {name}: {text}");
                    }
                    value => assert_new_names(tool, value),
                }
            }
        }
        Value::Array(values) => values
            .iter()
            .for_each(|value| assert_new_names(tool, value)),
        _ => {}
    }
}
