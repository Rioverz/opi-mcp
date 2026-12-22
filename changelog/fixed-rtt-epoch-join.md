One answer of `opi_rtt_read`, or of `opi_flash_and_run` without `text`, no longer joins text from before and after an RTT re-attach or lost bytes.
The call now ends there with `stopped` `epoch`, and the next `opi_rtt_read` gives the later text, with `lost` for the bytes in between.
