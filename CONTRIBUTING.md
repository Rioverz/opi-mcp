# Contributing to opi-mcp

Thanks for helping with opi-mcp. This page covers how to build and test a change, what a pull request should look like, and how to write the commit message.

## Build and test

The toolchain is pinned in `rust-toolchain.toml`.

The tests run a real opi-hub in the test process with a scripted worker. Build `opi-scripted-worker` from the pinned opi-hub commit and point `OPI_SCRIPTED_WORKER` at it. The tests need no probe or board.

Two setup steps the list needs: add the Windows target with `rustup target add x86_64-pc-windows-gnu`, which the cross clippy line needs, and install `cargo-deny`, which the deny line needs.

From the repository root:

```
cargo build --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings
cargo clippy --locked --lib --features test-support -- -D warnings
cargo deny check
cargo test --locked
```

`.github/workflows/ci.yml` runs these on every pull request and by hand; keep the two lists the same. `cargo deny check` reads the advisory database from github.com, so a new advisory can turn an untouched pull request red; the answer is a `deny.toml` change in its own change, not a skipped check.

A change to the tool list or to a result shape changes a golden file, and that diff is reviewed as a contract change. [Golden files](#golden-files) explains how they work.

## Golden files

Three goldens in `tests/golden` hold what a client reads: `tools.json` the tool list, `results.json` the shape of each tool's success result (real calls, `tests/baseline.rs`) and `errors.json` the view of each failure arm (`src/failure/tests.rs`). A test fails when its answer differs from its golden. `OPI_BLESS=1 cargo test` writes them anew; that diff is a contract change and is reviewed as one. Shapes are recorded, not values: a machine word such as a flash `outcome` or a `run_state` is recorded as `string`, and its words are the hub contract's.

## Release build

Line tables are split out of the shipped binary for offline crash resolve. On Linux, with GNU binutils:

```
cargo build --release --locked
objcopy --only-keep-debug target/release/opi-mcp target/release/opi-mcp.debug
objcopy --strip-debug --add-gnu-debuglink=target/release/opi-mcp.debug target/release/opi-mcp
```

On Windows cargo places `opi_mcp.pdb` beside `opi-mcp.exe` in `target/release`.

## Third-party licences

`licenses/INDEX.md` is generated from `Cargo.lock`; do not edit it by hand. It lists every dependency licence, and the licence texts sit beside it in `licenses/`. The hub client's four TLS crates take licences outside the `deny.toml` allow list: `ring` (`Apache-2.0 AND ISC`; only the ISC part is outside), `untrusted` and `rustls-webpki` (`ISC`) and `subtle` (`BSD-3-Clause`). `deny.toml` holds the allowed licences and the crates with an exception, these four among them; change its copies in opi-cli and opi-hub together.

## Pull requests

- Make one change per pull request.
- Run `cargo fmt` and `cargo clippy` before you push.
- If users can see the change, add a changelog fragment under `changelog/`. `changelog/README.md` describes the form.

## Commit messages

- Write the subject in the imperative, in 72 characters or fewer, with no type prefix.
- Leave a blank line, then a body that says why the change is needed.
- Add no trailers.
- We squash pull requests, and the squash subject is the PR title, so write the title like a commit subject.

## AI-assisted contributions

AI-assisted changes are welcome. The author reviews and tests the change first and answers for it, as for any other change. Keep to one change per pull request.

## Licence

A pull request is a contribution intentionally submitted for inclusion in this project, so it is licensed under the Apache License 2.0, as Section 5 of that license says.
