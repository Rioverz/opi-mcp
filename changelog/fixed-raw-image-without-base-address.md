`opi_flash_program` and `opi_flash_and_run` refuse a raw image without `base_address` before anything is sent. With `erase` set, they used to erase the flash first and fail after it.
