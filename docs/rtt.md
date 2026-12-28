# Reading RTT text

`opi_rtt_read` reads the text a target prints over RTT (Real-Time Transfer, a debug channel that moves text through a
RAM buffer). `opi_debug_run_to_text` runs the target until a given text shows up. Read this page for cursors, timing and
the `control_block` argument.

## Contents

- [opi_rtt_read](#opi_rtt_read)
- [control_block](#control_block)
- [opi_debug_run_to_text](#opi_debug_run_to_text)

## opi_rtt_read

`opi_rtt_read` reads the text a target prints on an RTT up channel as an observer: it never takes control,
so it works on a session another client controls. The server keeps its own cursor per session and
channel: `from` `next` (the default) continues where its last read there stopped, and is `oldest`
on the first call. On the channel of `opi_flash_and_run`, `next` leaves out text from before the flash and, when no read
worked before the image reset again, its first epoch; from `oldest` gives it. `oldest` is the oldest text
opi-hub still keeps, `latest` only what comes next, and a number is a byte offset. A call returns at the first
of `max_bytes` taken, `idle_ms` with no new byte
after at least one, an epoch change or a gap, or `timeout_ms`, and gives `text`, `next` (the offset after it), `lost`
(bytes the hub no longer had), `epoch`, `stopped` and `attached`. An epoch change means the target's RTT
attached again, after a reset for example; text never spans two epochs. The hub waits at most 10 s per read, so a
longer call reads again, and `idle_ms` may run over by up to one read's wait. `timeout_ms` starts when the connection
to the hub stands; the connect has its own limits: up to 29 s for one try, 36 s for two, and up to 44 s more for the
status and the subscribe on the server's shared connection ([sessions.md](sessions.md#cancelling-a-call)). The pick of a
session, the wait for a channel another call reads, the RTT subscribe with its search of RAM, and the reads are in
`timeout_ms`. The time of an attach the pick starts does not count, and neither does that of the connection this read
opens for itself, or opens again before any read was answered, or that of the run of a halted `opi_debug_run_to_text`
start. The pick's waits get at least 1 s, and one not ended by
then is an error. A hub read, or the unsubscribe of a block change, that does not answer ends the call at most 1 s after
`timeout_ms`, with the text taken so far; a subscribe that does not answer by then is an error when there is no text.
When the connection drops after a read was answered, the call connects once more unless `timeout_ms` has passed; that
connect is not cut, so the call can end later. When a read fails after some text, the answer is that text with `next`
after it, and `ended_by` gives the message of the failure; with no text the failure is the answer. Each session and channel
read gets its own hub connection, so a waiting read never holds up other tools; two calls on the same
session and channel run one after the other, and the second answers `timeout` with no text and `busy` true
if its `timeout_ms` ends first. `opi_debug_run_to_text` holds the channel for its whole wait, `opi_flash_and_run` from
before its flash to its end. The server subscribes that
connection, and a target channel in block mode stalls while nobody is subscribed: before the first
`opi_rtt_read` or `opi_debug_run_to_text` of a channel, after a cancel until the next, for a
moment while the block changes (until the next call when that change was cut), and after a refused
change until a call succeeds.

## control_block

On a chip with a large RAM, where the scan of all RAM is too slow, pass `control_block`, the address
`opi_elf_symbols` gives for `_SEGGER_RTT`. A halted `opi_debug_run_to_text` start whose first read runs out of
`timeout_ms` while the hub searches RAM for the block runs nothing, and its answer says so and names
`control_block`. Any other first read cut while the hub searches answers a timeout error that names `control_block`:
`opi_rtt_read` and `opi_debug_run_to_text` in its `note`, `opi_flash_and_run` in its `next_step`.
The server keeps the block per session and channel, and a call without one uses it; a
different block unsubscribes and subscribes again with the cursor kept. The hub refuses a block other than
the one another client holds for the session, or than the old one it still holds just after a cut
change: the error is the hub's text, and the next call tries the named block again.
A wrong address leaves `attached` false or is refused as a corrupted block.

## opi_debug_run_to_text

`opi_debug_run_to_text` runs the target until a text shows on an RTT up channel and answers with it, in one
call. `text` is plain text (no pattern), 1 to 256 bytes, and only text the hub gets after the call starts
counts. Text a halted target printed before the call may first reach the hub during the run, and then it
counts. The call reads the status once: a halted core is run once the
start offset is read (one read from `latest`); one that is running or in state `unknown` is not halted first; any
other run state returns that state's `opi_debug_stop_reason` fields with `found` false, and nothing is read or sent. It
then reads the channel from that offset as `opi_rtt_read` does, each read waiting at most 100 ms, with one
status read per 100 ms while there is no match, so a match is seen up to one poll after the hub has the
text. That 100 ms is the same value as the hub's poll; it is not measured in opi-mcp. Every reply has `found`, `text`, `skipped`, `next`, `lost`, `epoch`, `attached` and `summary`. `text`
is at most `max_bytes`: the newest text up to the end of the matching line, or of the match when its newline
has not come yet, or of all text read when the reply's offsets are not exact; `skipped` counts the bytes before it that were left out; `next`, the offset after `text`,
is kept as the cursor, so a following `opi_rtt_read` continues right after it. Found halts the core (`halt`
true, the default): the first hub call after the read that held the match is the halt, then one status read,
and the reply adds the `opi_debug_stop_reason` fields and `halt_ms`, the ms from this server getting that read's
answer to the halt's answer; it leaves out the time the text waited in the target and the hub before the read
(up to about one drain tick and one read wait), so the core runs on past the text a little. An exact stop on a
code location is `opi_debug_run_to` or `opi_breakpoint_set`, not text. The halt and the status read after it have
their own bounds (the halt's, and a read end of at least 1 s, or the call's end when that is later), so a match
at the end of `timeout_ms` still halts and the call may take that much longer. A halt or status read that fails
after the match answers that failure
with `found`, `text` and the cursor fields added, and `halt_ms` when the halt was answered. No halt is sent
for a found on the start read of a halted start (nothing was run) or after a seen stop. With `halt` false
found leaves the target running.
A found with no halt, a timeout, and a channel another call holds read the status once more, which can take up to 1 s,
and the summary gives the state and the step for it.
A target that stops first (halted, locked up, detached) returns `found` false, the `opi_debug_stop_reason` fields
of that status and the newest text read. A timeout returns `found` false and `halted` from that
status, null when it was not read or the core's state is not known; the target is left as it is. A read or status read that fails after
some text returns `found` false, that text, `ended_by` with the message of the failure, and `halted` null unless a stop
was seen; the summary gives the ms to the failure. When only the read of the pc fails after a stop, the answer has that
text and `ended_by` too, with `halted` true and `stop_reason`. Text read before a gap or an epoch change is left out
and counts in `skipped`. With no text the failure is the answer, and its message says when this
call ran the target. When `timeout_ms` ends before the run, another call holds the channel the whole
`timeout_ms`, or the unsubscribe of a block change does not answer in time, nothing is run.
When the target halts first, the call reads on for up to 1.5 s, starting no further read after `timeout_ms`, until
opi-hub says it has read all text printed before the halt; then the last lines are in the answer and a match in them
counts. A read already in flight when those 1.5 s end still runs to its own end, so the answer can come later, also
past `timeout_ms`. The wait is that long because opi-hub reads a target halted soon after `opi_debug_reset` or
`opi_flash_and_run`, before it has found the RTT block, at the first block address it knows right after the halt and at
a second one about 1 s later. Known limit: when opi-hub has not said so by then, the answer says the last lines may not
be read yet. The next `opi_rtt_read` gets them when opi-hub was only late, for example with a long backlog on a slow
probe. On a halted core opi-hub tries each block address it knows once. When none has a block, for example at a halt
before the firmware has set up RTT, or after a failed read, it reads no more until the core runs or `opi_rtt_read` names a new `control_block`.
When a channel some client asked for is not in the image, the answer says this too, although the other channels may be
read to the end. When a read fails in that wait, `ended_by` says so instead. When something else runs the core again in
that wait, the answer still gives the halt seen first. In both cases, with no text the failure is the answer.
When the hub knows no block address to try after a reset or flash, RTT waits until
the core runs. Its status and RTT reads, and
the unsubscribe of a block change, end as `opi_debug_wait_halt`'s do; the run is never dropped.

## See also

[tools.md](tools.md), [opi_flash_and_run](tools.md#opi_flash_and_run), [cancelling a
call](sessions.md#cancelling-a-call).
