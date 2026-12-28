//! Arguments of the tools, each parsed whole with unknown members refused

use opi_protocol::{
    AccessWidth, ImageFormat, MAX_MEMORY_BLOCK_BYTES, ResetAfterProgram, SessionId, TargetTransport,
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::address::Address;
use super::pick::session_schema;
use super::short::detail_schema;
use super::{
    after_program_schema, format_schema, limit_schema, target_page, timeout_schema,
    transport_schema, width_schema, word_width,
};
use crate::accept::{Receipt, receipt_schema};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DetailArgs {
    #[serde(default)]
    #[schemars(schema_with = "detail_schema")]
    pub(super) detail: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionArgs {
    #[schemars(description = "The session's id, `sess-` and 32 hex digits.")]
    #[schemars(with = "String")]
    pub(super) session_id: SessionId,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    #[schemars(
        description = "Run one instruction and halt; false when left out. Not idempotent: read the pc before retrying a lost step."
    )]
    #[serde(default)]
    pub(super) step: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct HaltArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    /// Probe's wait for the halt to take effect, opi-hub default if left out
    #[serde(default)]
    pub(super) timeout_ms: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ResetArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    #[schemars(description = "Stay halted at the reset vector after the reset.")]
    #[serde(default)]
    pub(super) halt: bool,
    /// Wait for the halt, with halt true only, opi-hub default if left out
    #[serde(default)]
    pub(super) timeout_ms: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AttachArgs {
    #[schemars(
        description = "The probe's selector, as `opi_probe_list` gives it; left out, the one available probe."
    )]
    #[serde(default)]
    pub(super) probe: Option<String>,
    #[schemars(description = "The target's name; opi-hub identifies it when left out.")]
    #[serde(default)]
    pub(super) target: Option<String>,
    #[schemars(
        description = "swd, jtag, cjtag or cjtag_short; opi-hub's default when left out. A probe that cannot drive cJTAG refuses (transport_select_failed); use jtag or swd then."
    )]
    #[serde(default)]
    #[schemars(schema_with = "transport_schema")]
    pub(super) transport: Option<TargetTransport>,
    #[schemars(description = "Attach with the target held in reset.")]
    #[serde(default)]
    pub(super) under_reset: bool,
    #[schemars(
        description = "Probe clock in kHz; the probe's own clock when left out. opi-hub refuses \
                       0 and values it cannot set."
    )]
    #[serde(default)]
    pub(super) speed_khz: Option<u32>,
    #[schemars(
        description = "Serve the firmware's semihosting calls (printf and exit through the \
                       debugger); debug builds only, since such a build faults with no debugger."
    )]
    #[serde(default)]
    pub(super) semihosting: bool,
    #[serde(default)]
    #[schemars(schema_with = "detail_schema")]
    pub(super) detail: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisterArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    #[schemars(description = "The register's name, for example pc or sp.")]
    pub(super) name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    /// First address, a number or 0x hex string, for example 0x20000000
    pub(super) address: Address,
    #[schemars(
        description = "How many bytes, at most the maximum; a session can allow less (its \
                       max_memory_block_bytes). opi-hub refuses a longer read rather than cut it, \
                       so read a longer range in blocks.",
        range(min = 1, max = MAX_MEMORY_BLOCK_BYTES)
    )]
    pub(super) length: usize,
    #[schemars(description = "Bits per access: 8, 16 or 32; the probe's choice when left out.")]
    #[serde(default)]
    #[schemars(schema_with = "width_schema")]
    pub(super) width: Option<AccessWidth>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    /// First address, a number or 0x hex string, for example 0x20000000
    pub(super) address: Address,
    #[schemars(description = "The bytes, as hex digits, two per byte.")]
    pub(super) data: String,
    #[schemars(description = "Bits per access: 8, 16 or 32; the probe's choice when left out.")]
    #[serde(default)]
    #[schemars(schema_with = "width_schema")]
    pub(super) width: Option<AccessWidth>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "tool arguments, all independent"
)]
pub(super) struct FlashArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    /// Image file path on this machine, inside the --allow-read folders
    pub(super) path: String,
    /// Image format: elf, hex or raw; a raw image must be a file named .bin
    #[schemars(schema_with = "format_schema")]
    pub(super) format: ImageFormat,
    /// Raw image start, a number or 0x hex string, for example 0x08000000
    #[serde(default)]
    pub(super) base_address: Option<Address>,
    #[schemars(
        description = "Read the flash back after programming; opi-hub's default when left out."
    )]
    #[serde(default)]
    pub(super) verify: Option<bool>,
    #[schemars(
        description = "Erase the whole main flash first; false when left out. opi-hub checks the\nimage only after this erase, so an image it refuses, such as an ELF for another\ncore type, leaves the flash erased."
    )]
    #[serde(default)]
    pub(super) erase: bool,
    #[schemars(
        description = "Keep the bytes the image does not write: a program erases every sector the\nimage touches, whole, and this reads the rest of those sectors first and\nwrites it back. Halt the core first if the firmware writes flash. After\nerase true there is nothing to keep in main flash. A sector whose old bytes\ncannot be read fails the program, and the kept bytes are lost if the program\nfails after its erase. A target whose flash erases only the whole chip\nrefuses it before the program erases anything. opi-hub's default when left out."
    )]
    #[serde(default)]
    pub(super) restore_unwritten: Option<bool>,
    #[schemars(
        description = "Compare each sector with the image first and skip those that match; false when\nleft out."
    )]
    #[serde(default)]
    pub(super) preverify: bool,
    #[schemars(
        description = "Names of ELF sections not to write; the result's warnings say what became of\neach. One that shares a load segment with a section that is written is written\ntoo. The old bytes of a section left out are still erased where it shares a sector\nwith the image; restore_unwritten true keeps them, but not after\nerase true. Only for format elf."
    )]
    #[serde(default)]
    pub(super) skip_sections: Vec<String>,
    #[schemars(
        description = "Try true when programming fails with timeouts; false when left out."
    )]
    #[serde(default)]
    pub(super) disable_double_buffering: bool,
    #[serde(default)]
    #[schemars(schema_with = "after_program_schema")]
    pub(super) reset: Option<ResetAfterProgram>,
    #[serde(default)]
    #[schemars(schema_with = "receipt_schema")]
    pub(super) accept_failed_checks: Option<Receipt>,
    /// Compare only and write nothing, set by `opi_flash_verify` alone
    #[serde(skip)]
    pub(super) compare: bool,
}

/// The arguments of `FlashArgs` that say what to compare
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct VerifyArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    session_id: Option<SessionId>,
    /// Image file path on this machine, inside the --allow-read folders
    path: String,
    /// Image format: elf, hex or raw. A raw image must be a file named .bin
    #[schemars(schema_with = "format_schema")]
    format: ImageFormat,
    /// Raw image start, a number or 0x hex string, for example 0x08000000
    #[serde(default)]
    base_address: Option<Address>,
    #[schemars(
        description = "Names of ELF sections not to compare. One that shares a load segment with a\nsection that is compared is compared too. Only for format elf."
    )]
    #[serde(default)]
    skip_sections: Vec<String>,
    #[serde(default)]
    #[schemars(schema_with = "receipt_schema")]
    accept_failed_checks: Option<Receipt>,
}

impl From<VerifyArgs> for FlashArgs {
    fn from(args: VerifyArgs) -> Self {
        Self {
            session_id: args.session_id,
            path: args.path,
            format: args.format,
            base_address: args.base_address,
            verify: None,
            erase: false,
            restore_unwritten: None,
            preverify: false,
            skip_sections: args.skip_sections,
            disable_double_buffering: false,
            reset: None,
            accept_failed_checks: args.accept_failed_checks,
            compare: true,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetListArgs {
    #[schemars(
        description = "Part of a target, package or family name; every target when blank or\nleft out."
    )]
    #[serde(default)]
    pub(super) query: Option<String>,
    #[schemars(description = "How many targets in the page.")]
    #[serde(default)]
    #[schemars(schema_with = "limit_schema", default = "target_page")]
    pub(super) limit: Option<usize>,
    #[schemars(description = "How many matches to skip, as `next_offset` gives it.")]
    #[serde(default)]
    pub(super) offset: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BreakpointArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    /// Instruction address, a number or 0x hex string, for example 0x08000000
    pub(super) address: Address,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WaitArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    #[schemars(schema_with = "timeout_schema")]
    pub(super) timeout_ms: u64,
    #[serde(default)]
    #[schemars(schema_with = "detail_schema")]
    pub(super) detail: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunUntilArgs {
    #[serde(default)]
    #[schemars(schema_with = "session_schema")]
    pub(super) session_id: Option<SessionId>,
    /// Breakpoint address, a number or 0x hex string, for example 0x08000000
    pub(super) address: Address,
    #[schemars(description = "Word to watch and the value to stop at, for example \
                       {\"address\": \"0x20000100\", \"at_least\": 1}")]
    pub(super) until: UntilArgs,
    #[schemars(schema_with = "timeout_schema")]
    pub(super) timeout_ms: u64,
    #[serde(default)]
    #[schemars(schema_with = "detail_schema")]
    pub(super) detail: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub(super) struct UntilArgs {
    /// Word address, a number or 0x hex string, for example 0x20000000
    pub(super) address: Address,
    /// Word width in bits; 32 when left out
    #[serde(default = "word_width")]
    #[schemars(schema_with = "width_schema")]
    pub(super) width: AccessWidth,
    /// Stop at this value or more, unsigned, a number or 0x hex string, for example 1
    pub(super) at_least: Address,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SymbolsArgs {
    /// ELF file path on this machine, inside the --allow-read folders
    pub(super) elf: String,
    /// Exact symbol name when no address is given
    #[serde(default)]
    pub(super) name: Option<String>,
    #[schemars(
        description = "Address, a number or 0x hex string, for example 0x20000000, when no name \
                       is given"
    )]
    #[serde(default)]
    pub(super) address: Option<Address>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct EventsArgs {
    #[schemars(description = "At most this many events, the oldest first; all when left out.")]
    #[serde(default)]
    pub(super) limit: Option<usize>,
}
