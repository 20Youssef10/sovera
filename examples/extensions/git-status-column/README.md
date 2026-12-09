# git-status-column (Rust WASM, tier `wasm`)

Example palette-command guest: reads one JSON payload on stdin, echoes it
wrapped as a `git-status` command result on stdout (std-only, no callbacks).
Build: `rustup target add wasm32-wasip1`, then
`cargo build --manifest-path examples/extensions/git-status-column/Cargo.toml --target wasm32-wasip1 --release`
and copy the `.wasm` artifact next to `sovera.toml` as `git-status-column.wasm`.
Install with `sovera ext install examples/extensions/git-status-column`;
grants needed: `ui.palette` (declared) and `fs.read` on `sovera://local/**`.
Run: invoke via the `sovera-extwasm` companion; check `sovera doctor` first.
