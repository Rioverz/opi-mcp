`opi_debug_run_until` now halts earlier on a slow debug link, by the poll and read times it measures, so it is less likely to run past the value with `overshot` true and no hits.
A fast counter on a slow link leaves more hits to count and can need a longer `timeout_ms`.
