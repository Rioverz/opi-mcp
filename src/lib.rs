//! MCP stdio server for opi-hub, connects at first call, never starts it
//!
//! Library of the opi-mcp binary and the fuzz harness only
//! Takes the environment from the binary and never reads it

mod accept;
mod endpoint;
mod failure;
mod feed;
mod hub;
mod progress;
mod reads;
mod server;
mod state;
mod tools;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use rmcp::ServiceExt;
use rmcp::service::QuitReason;

use crate::accept::{Allowed, Pair};
use crate::endpoint::Endpoint;
use crate::hub::Hub;
use crate::reads::ReadFolders;
use crate::server::Server;

const USAGE: &str = "usage: opi-mcp [--hub <wss://host:port>] [--allow-read <folder>]...
              [--accept-failed-checks <probe>=<chip>]... [--read-only]

An MCP server on stdio for opi-hub. The hub URL is --hub (a blank value is
a usage error), else OPI_HUB_URL. With OPI_HUB_KEY_FILE set, that key file and
its saved pins (opi hub trust saves them) reach the URL, and a key file with no
URL is a usage error; else the URL with the key in the hub's run directory;
else the hub named in its run directory (OPI_HUB_DATA_DIR, else the user's).
opi_flash_program, opi_flash_verify, opi_flash_and_run, opi_elf_symbols,
opi_debug_stop_reason, opi_debug_run_to and opi_debug_stack_trace read files
only inside the --allow-read folders; with none they read no file.
opi_flash_program, opi_flash_verify and opi_flash_and_run refuse a failed target
check unless a --accept-failed-checks pair names the session's probe and target;
the call then also sends accept_failed_checks.
--read-only lists and runs only the tools that read; it refuses
--accept-failed-checks, and an elf on opi_debug_stack_trace.
-V or --version prints the name and version on stdout and exits.";

/// Usage error of --hub with no value or a blank one
const HUB_NEEDS_URL: &str = "--hub needs a URL, not a blank value";

/// Start line of read-only mode
const READ_ONLY_LINE: &str = "opi-mcp: read-only mode: only reading tools are listed and run";

/// Usage error of read-only mode with accepted pairs
const READ_ONLY_CONFLICT: &str =
    "--read-only refuses --accept-failed-checks: read-only mode runs no tool a pair allows";

// Given argument that panics at start (crash record test)
const PANIC_AT_START: &str = "--panic-at-start";

/// Serve MCP on stdio until the client ends and give the exit code
//   environment: process environment that the binary read
//   args:        unread process arguments with the program name first
#[tokio::main]
pub async fn run(
    environment: &BTreeMap<String, OsString>,
    args: impl Iterator<Item = String>,
) -> ExitCode {
    let crash_dir = endpoint::log_dir(environment)
        .ok()
        .map(|log_dir| opi_crash::diagnostics_dir(&log_dir));
    opi_crash::install(
        opi_crash::OPI_MCP_PROGRAM,
        env!("CARGO_PKG_VERSION"),
        crash_dir,
    );
    let (hub, allow_read, accept, read_only) = match parse(args.skip(1)) {
        Ok(Args::Run {
            hub,
            allow_read,
            accept,
            read_only,
        }) => (hub, allow_read, accept, read_only),
        Ok(Args::PanicAtStart) => panic!("opi-mcp panic at start"),
        Ok(Args::Help) => {
            eprintln!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Args::Version) => {
            // Ignored write error, so a closed stdout writes no crash record
            let _ = writeln!(
                std::io::stdout(),
                "{} {}",
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION")
            );
            return ExitCode::SUCCESS;
        }
        Err(problem) => {
            eprintln!("opi-mcp: {problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let folders = match ReadFolders::resolve(&allow_read) {
        Ok(folders) => folders,
        Err(problem) => {
            eprintln!("opi-mcp: {problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if allow_read.is_empty() {
        eprintln!(
            "opi-mcp: no --allow-read folder; opi_flash_program, opi_flash_verify, opi_flash_and_run, \
             opi_elf_symbols, opi_debug_stop_reason, opi_debug_run_to and opi_debug_stack_trace read no file"
        );
    } else {
        eprintln!(
            "opi-mcp: opi_flash_program, opi_flash_verify, opi_flash_and_run, opi_elf_symbols, \
             opi_debug_stop_reason, opi_debug_run_to and opi_debug_stack_trace read files only inside: {}",
            folders.describe()
        );
    }
    let allowed = Allowed::new(accept);
    eprintln!("{}", allowed.describe());
    if read_only {
        eprintln!("{READ_ONLY_LINE}");
    }
    let endpoint = match Endpoint::choose(hub, environment) {
        Ok(endpoint) => endpoint,
        Err(problem) => {
            eprintln!("opi-mcp: {problem}");
            return ExitCode::from(2);
        }
    };
    let hub = Hub::new(endpoint);
    let hub = Arc::new(if read_only { hub.read_only() } else { hub });
    let code = match Server::new(Arc::clone(&hub), folders, allowed, read_only)
        .serve(rmcp::transport::stdio())
        .await
    {
        Ok(running) => match running.waiting().await {
            Ok(QuitReason::Closed | QuitReason::Cancelled) => ExitCode::SUCCESS,
            Ok(reason) => {
                eprintln!("opi-mcp: the MCP service stopped: {reason:?}");
                ExitCode::FAILURE
            }
            Err(error) => {
                eprintln!("opi-mcp: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("opi-mcp: the MCP handshake failed: {error}");
            ExitCode::FAILURE
        }
    };
    hub.close().await;
    code
}

#[derive(Debug, PartialEq, Eq)]
enum Args {
    Run {
        hub: Option<String>,
        allow_read: Vec<PathBuf>,
        accept: Vec<Pair>,
        read_only: bool,
    },
    Help,
    Version,
    // Test only, in no usage text
    PanicAtStart,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut hub = None;
    let mut allow_read = Vec::new();
    let mut accept = Vec::new();
    let mut read_only = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Args::Help),
            "-V" | "--version" => return Ok(Args::Version),
            PANIC_AT_START => return Ok(Args::PanicAtStart),
            "--read-only" => read_only = true,
            "--hub" => hub = Some(hub_url(args.next().ok_or(HUB_NEEDS_URL)?)?),
            "--allow-read" => {
                allow_read.push(PathBuf::from(
                    args.next().ok_or("--allow-read needs a folder")?,
                ));
            }
            "--accept-failed-checks" => {
                let value = args
                    .next()
                    .ok_or("--accept-failed-checks needs <probe>=<chip>")?;
                accept.push(Pair::parse(&value)?);
            }
            other => {
                if let Some(url) = other.strip_prefix("--hub=") {
                    hub = Some(hub_url(url.to_owned())?);
                } else if let Some(folder) = other.strip_prefix("--allow-read=") {
                    allow_read.push(PathBuf::from(folder));
                } else if let Some(value) = other.strip_prefix("--accept-failed-checks=") {
                    accept.push(Pair::parse(value)?);
                } else {
                    return Err(format!("unexpected argument {other:?}"));
                }
            }
        }
    }
    if read_only && !accept.is_empty() {
        return Err(READ_ONLY_CONFLICT.to_owned());
    }
    Ok(Args::Run {
        hub,
        allow_read,
        accept,
        read_only,
    })
}

/// The --hub value as given, refused when blank
fn hub_url(value: String) -> Result<String, String> {
    if value.trim().is_empty() {
        return Err(HUB_NEEDS_URL.to_owned());
    }
    Ok(value)
}

// Most lines of one fuzz input to keep one run short
#[cfg(any(test, feature = "test-support"))]
const MAX_FUZZ_LINES: usize = 16;

/// What one input gave the fuzz entry
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RttRepliesRead {
    /// Reply lines decoded
    pub replies: usize,
    /// Lines after the settings that were no reply
    pub skipped_lines: usize,
    /// Text the RTT read gather took
    pub gathered: String,
    /// Gather text bytes left out below the floor
    pub gather_skipped: u64,
    /// Search found the text
    pub found: bool,
    /// Search answer text that was found or kept
    pub answer: String,
}

/// Settings line, then RTT replies through both folds (fuzz harness)
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn rtt_replies_for_fuzzing(bytes: &[u8]) -> RttRepliesRead {
    let mut read = RttRepliesRead::default();
    // Every line is JSON and other bytes run nothing
    let Ok(input) = std::str::from_utf8(bytes) else {
        return read;
    };
    let mut lines = input.lines();
    let Some(settings) = lines.next().and_then(tools::FuzzSettings::checked) else {
        return read;
    };
    let mut replies = Vec::new();
    for line in lines.take(MAX_FUZZ_LINES) {
        match serde_json::from_str::<opi_protocol::RttText>(line) {
            Ok(reply) => replies.push(reply),
            Err(_) => read.skipped_lines += 1,
        }
    }
    read.replies = replies.len();
    (read.gathered, read.gather_skipped) =
        tools::gather_for_fuzzing(&replies, settings.start, settings.max_bytes, settings.floor);
    (read.found, read.answer) = tools::search_for_fuzzing(&replies, &settings);
    read
}

// Run folder of the tool-call entry, no OS opens a NUL name
#[cfg(any(test, feature = "test-support"))]
const NO_HUB_RUN_DIR: &str = "/\0opi-mcp-fuzz-no-hub";

/// What one tool-call input gave the fuzz entry
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ToolCallsRead {
    /// Lines run, unknown names included
    pub run: usize,
    /// Lines read that were no tool call
    pub skipped: usize,
    /// Names no tool has
    pub unknown: usize,
    /// Error results that name an argument
    pub refused_arguments: usize,
    /// Argument the last of those named
    pub last_argument: String,
    /// Error results that name no argument
    pub other_errors: usize,
    /// Results that are no error
    pub successes: usize,
    /// Text of the last result
    pub last_text: String,
}

#[cfg(any(test, feature = "test-support"))]
impl ToolCallsRead {
    // Count one result by its error flag and argument member
    fn count(&mut self, result: &rmcp::model::CallToolResult) {
        self.last_text = result
            .content
            .iter()
            .filter_map(|block| block.as_text())
            .map(|text| text.text.as_str())
            .collect();
        let argument = result
            .structured_content
            .as_ref()
            .and_then(|value| value.get("argument"))
            .and_then(serde_json::Value::as_str);
        match (result.is_error == Some(true), argument) {
            (true, Some(argument)) => {
                self.refused_arguments += 1;
                argument.clone_into(&mut self.last_argument);
            }
            (true, None) => self.other_errors += 1,
            (false, _) => self.successes += 1,
        }
    }
}

/// Tool calls, one per line, run with no hub (fuzz harness)
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn tool_calls_for_fuzzing(bytes: &[u8]) -> ToolCallsRead {
    let mut read = ToolCallsRead::default();
    // Every line is JSON and other bytes run nothing
    let Ok(input) = std::str::from_utf8(bytes) else {
        return read;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return read;
    };
    let Ok(folders) = ReadFolders::resolve(&[]) else {
        return read;
    };
    let mut calls = Vec::new();
    for line in input.lines().take(MAX_FUZZ_LINES) {
        match fuzz_call(line) {
            Some(call) => calls.push(call),
            None => read.skipped += 1,
        }
    }
    let hub = Hub::new(Endpoint::Discovered(PathBuf::from(NO_HUB_RUN_DIR)));
    let allowed = Allowed::default();
    let cancel = tokio_util::sync::CancellationToken::new();
    let progress = progress::Progress::off();
    runtime.block_on(async {
        for (name, arguments) in calls {
            read.run += 1;
            match tools::call(
                &hub, &folders, &allowed, &name, arguments, &cancel, &progress,
            )
            .await
            {
                Some(result) => read.count(&result),
                None => read.unknown += 1,
            }
        }
    });
    read
}

// Name and arguments of a tool-call line, None when it is no call
#[cfg(any(test, feature = "test-support"))]
fn fuzz_call(line: &str) -> Option<(String, rmcp::model::JsonObject)> {
    let serde_json::Value::Object(mut call) = serde_json::from_str(line).ok()? else {
        return None;
    };
    let serde_json::Value::String(name) = call.remove("name")? else {
        return None;
    };
    // Arguments left out are an empty object, as in the server
    let arguments = match call.remove("arguments") {
        None => rmcp::model::JsonObject::new(),
        Some(serde_json::Value::Object(arguments)) => arguments,
        Some(_) => return None,
    };
    Some((name, arguments))
}

#[cfg(test)]
mod tests;
