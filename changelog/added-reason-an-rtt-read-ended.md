When a read of `opi_rtt_read`, `opi_debug_run_to_text` or `opi_flash_and_run` fails after some text arrived, the call now answers with that text, and the new field `ended_by` gives the reason.
