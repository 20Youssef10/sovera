# webdav-url-copier (TypeScript to WASM, tier `wasm`)

Copies a local file to `{base_url}/{basename}` with a WebDAV `PUT`
(`net.fetch`); without the grants below the host denies both calls.
Build (Node >= 18): `npm install` (pins esbuild 0.28.2), then
`npm run build` — `build.mjs` bundles with esbuild and compiles with the
Javy CLI 9.1.0 (from bytecodealliance/javy releases; not vendored, and the
script skips the WASM step gracefully when Javy is absent).
Types come from `../pdk-ts/sovera.d.ts`; no JS runtime runs in the host.
Install with `sovera ext install examples/extensions/webdav-url-copier`;
grants needed: `fs.read` on `sovera://local/**` and `net.fetch` on the
WebDAV origin. At M5 the invoke path is one-shot (see `../pdk-ts/README.md`).
