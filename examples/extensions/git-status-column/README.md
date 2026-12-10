# git-status-column (Rust WASM, tier `wasm`)

Example palette-command guest: reads one JSON payload on stdin, echoes it
wrapped as a `git-status` command result on stdout (std-only, no callbacks).
Build: `rustup target add wasm32-wasip1`, then
`cargo build --manifest-path examples/extensions/git-status-column/Cargo.toml --target wasm32-wasip1 --release`
and copy the `.wasm` artifact next to `sovera.toml` as `git-status-column.wasm`.
Install with
`sovera ext install examples/extensions/git-status-column --yes-grant-all`
(run it without the flag first to preview the declared capabilities;
nothing is installed until you consent); grants declared in
`sovera.toml`: `ui.palette` and `fs.read` on
`sovera://local/**`. Note the echo-only guest never actually calls
`fs.read` — the grant is declared in the manifest for shape, unused
by this guest (a real column would read the directory it reports on).
Run: invoke via the `sovera-extwasm` companion; check `sovera doctor` first.
As built today no shipped face drives companion invocation (see
`docs/architecture.md` H3); the companion test suite exercises this guest.
