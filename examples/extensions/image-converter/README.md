# image-converter (Rust WASM, tier `wasm`)

Real png<->jpeg conversion with the `image` crate (png/jpeg features):
payload `{format_in?, format_out, data_base64}` in, `{format_out, data_base64}`
out (input format guessed from magic bytes; failures return `ok:false`).
Build: `rustup target add wasm32-wasip1`, then
`cargo build --manifest-path examples/extensions/image-converter/Cargo.toml --target wasm32-wasip1 --release`
and copy the `.wasm` artifact next to `sovera.toml` as `image-converter.wasm`.
Install with
`sovera ext install examples/extensions/image-converter --yes-grant-all`
(preview the capabilities first by omitting the flag; nothing is
installed until you consent); grants needed: `fs.read` + `fs.write`
on `sovera://local/**`.
Run: invoke via the `sovera-extwasm` companion with a JSON payload.
Fallback (ADR-0017 D6): if `image` fails to build for `wasm32-wasip1` in CI,
revert to the previous magic-sniff-only guest; `git-status-column` still
covers Rust-WASM in the companion job meanwhile.
