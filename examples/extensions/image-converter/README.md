# image-converter (Rust WASM, tier `wasm`)

Example converter guest with a documented degradation: it is std-only and
format-sniffs base64 payloads (PNG/JPEG magic) instead of decoding pixels.
The `image` crate was not pulled into the `wasm32-wasip1` guest unverified,
and M5 invocation has no guest-to-host `fs` callbacks to read files through.
Build: `rustup target add wasm32-wasip1`, then
`cargo build --manifest-path examples/extensions/image-converter/Cargo.toml --target wasm32-wasip1 --release`
and copy the artifact next to `sovera.toml` as `image-converter.wasm`.
Install with `sovera ext install examples/extensions/image-converter`;
grants needed: `fs.read` + `fs.write` on `sovera://local/**`.
Run: invoke via the `sovera-extwasm` companion with a JSON payload.
