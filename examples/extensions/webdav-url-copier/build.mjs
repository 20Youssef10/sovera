// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

// Bundles src/main.ts with esbuild, then compiles the bundle to WASM with
// the Javy CLI. Pinned toolchain: esbuild 0.28.2 (npm, see package.json)
// and the Javy CLI 9.1.0 (Bytecode Alliance releases; not vendored here).
// When `javy` is not on PATH the script says so and exits 0, so CI without
// Javy skips the WASM step gracefully instead of failing the job.

import { spawnSync } from "node:child_process";
import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";

const here = dirname(fileURLToPath(import.meta.url));
const bundle = `${here}/dist/main.js`;
const out = `${here}/dist/webdav-url-copier.wasm`;

mkdirSync(`${here}/dist`, { recursive: true });

await esbuild.build({
  entryPoints: [`${here}/src/main.ts`],
  bundle: true,
  platform: "neutral",
  format: "esm",
  outfile: bundle,
});
console.log(`bundled ${bundle}`);

const javyBin = process.platform === "win32" ? "javy.exe" : "javy";
const probe = spawnSync(javyBin, ["--version"], { encoding: "utf8" });
if (probe.error || probe.status !== 0) {
  console.warn(
    "javy not found on PATH; skipping WASM build. " +
      "Install the pinned Javy CLI 9.1.0 from bytecodealliance/javy releases to build the guest.",
  );
  process.exit(0);
}

const build = spawnSync(javyBin, ["build", "-o", out, bundle], { stdio: "inherit" });
if (build.status !== 0) {
  process.exit(build.status ?? 1);
}
console.log(`built ${out}`);
