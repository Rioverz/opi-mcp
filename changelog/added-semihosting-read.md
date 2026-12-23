`opi_session_attach` takes `semihosting` true to serve a debug build's semihosting calls, and the new
`opi_semihosting_read` returns the firmware's console text, one stream per answer, and its exit.
