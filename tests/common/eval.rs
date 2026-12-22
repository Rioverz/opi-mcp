//! Read-only eval: the sample ELF and the tool calls behind each question

use opi_symbols::test_elf::TestElf;
use serde_json::{Value, json};

use super::{OTHER_TARGET, STB_GLOBAL, STT_FUNC, STT_OBJECT, TARGET, TEXT};

const ELF_SYMBOLS: &str = "opi_elf_symbols";
const TARGET_LIST: &str = "opi_target_list";

const RESET_HANDLER: &str = "reset_handler";
const MAIN: &str = "main";
const UART_SEND: &str = "uart_send";
const TIMER_ISR: &str = "timer_isr";
const UPTIME_MS: &str = "uptime_ms";
const RX_BUFFER: &str = "rx_buffer";
const RX_HEAD: &str = "rx_head";
const CONFIG: &str = "config";
const STATE: &str = "state";

/// Four Thumb functions and five objects, no two overlap
pub fn sample_elf() -> TestElf {
    let function = (STB_GLOBAL << 4) | STT_FUNC;
    let object = (STB_GLOBAL << 4) | STT_OBJECT;
    TestElf::new()
        .symbol(RESET_HANDLER, 0x0800_0101, 16, function, TEXT)
        .symbol(MAIN, 0x0800_0201, 96, function, TEXT)
        .symbol(UART_SEND, 0x0800_0261, 40, function, TEXT)
        .symbol(TIMER_ISR, 0x0800_0301, 24, function, TEXT)
        .symbol(UPTIME_MS, 0x2000_0000, 4, object, TEXT)
        .symbol(RX_BUFFER, 0x2000_0010, 64, object, TEXT)
        .symbol(RX_HEAD, 0x2000_0050, 2, object, TEXT)
        .symbol(CONFIG, 0x2000_0054, 12, object, TEXT)
        .symbol(STATE, 0x2000_0060, 1, object, TEXT)
}

/// One tool call of an eval question
pub struct EvalCall {
    pub tool: &'static str,
    pub arguments: Value,
}

fn by_name(elf: &str, name: &str) -> EvalCall {
    EvalCall {
        tool: ELF_SYMBOLS,
        arguments: json!({"elf": elf, "name": name}),
    }
}

fn by_address(elf: &str, address: &str) -> EvalCall {
    EvalCall {
        tool: ELF_SYMBOLS,
        arguments: json!({"elf": elf, "address": address}),
    }
}

fn target(name: &str) -> EvalCall {
    EvalCall {
        tool: TARGET_LIST,
        arguments: json!({"query": name}),
    }
}

/// Calls that answer each pair of evals/read-only.xml, in its order
///
/// An address taken from an earlier answer is written out
pub fn eval_calls(elf: &str) -> Vec<Vec<EvalCall>> {
    vec![
        vec![by_name(elf, MAIN), by_name(elf, UART_SEND)],
        vec![by_name(elf, RX_BUFFER), by_address(elf, "0x20000050")],
        vec![by_name(elf, MAIN), by_address(elf, "0x08000260")],
        vec![by_name(elf, RESET_HANDLER), by_name(elf, TIMER_ISR)],
        vec![by_address(elf, "0x2000005c"), by_address(elf, "0x20000060")],
        vec![
            by_name(elf, UPTIME_MS),
            by_name(elf, RX_HEAD),
            by_name(elf, CONFIG),
        ],
        vec![
            by_name(elf, RESET_HANDLER),
            by_name(elf, MAIN),
            by_name(elf, UART_SEND),
            by_name(elf, TIMER_ISR),
        ],
        vec![by_name(elf, RX_BUFFER), by_name(elf, TIMER_ISR)],
        vec![target(TARGET), target(OTHER_TARGET)],
        vec![target(TARGET), target(OTHER_TARGET)],
    ]
}
