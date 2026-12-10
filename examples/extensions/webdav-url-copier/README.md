# webdav-url-copier (TypeScript to WASM, tier `wasm`)

Copies a local file to `{base_url}/{basename}` with a WebDAV `PUT`
(`net.fetch`); without the grants below the host denies both calls.
Build (Node >= 18): `npm install` (pins esbuild 0.28.2), then
`npm run build` — `build.mjs` bundles with esbuild and compiles with the
Javy CLI 9.1.0 (from bytecodealliance/javy releases; not vendored, and the
script skips the WASM step gracefully when Javy is absent).
Types come from `../pdk-ts/sovera.d.ts`; no JS runtime runs in the host.
Install with
`sovera ext install examples/extensions/webdav-url-copier --yes-grant-all`
(preview the capabilities first by omitting the flag; nothing is
installed until you consent); grants needed: `fs.read` on
`sovera://local/**` and `net.fetch` on the
WebDAV origin. The invoke path began one-shot at M5; post-M5 guest→host
callbacks (ADR-0018 D2) make the `fs.*`/`net.fetch` calls live through
the protocol-v2 ABI where a face wires the host (see `../pdk-ts/README.md`
and `docs/architecture.md` H3 for the current face-wiring status).
