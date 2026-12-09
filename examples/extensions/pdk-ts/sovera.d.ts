// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

/**
 * PDK v0 type declarations for the SOVERA extension host API (ADR-0017 D4).
 *
 * This is an authoring-only surface: TypeScript compiles to JavaScript, then
 * to WASM through Javy; there is no JS runtime in the host. The declarations
 * are ambient globals (`sovera`, payload/result shapes) so examples can use
 * a triple-slash reference instead of bundling a types package:
 *
 * ```ts
 * /// <reference path="../../pdk-ts/sovera.d.ts" />
 * ```
 *
 * The shapes mirror the host API table in ADR-0017 D4: `fs.list/read/write/
 * mkdir`, `ui.palette.register/list`, `net.fetch` (GET/PUT by default deny,
 * grant-gated), and `log`. At M5 the companion invocation is one-shot
 * (stdin JSON payload, stdout JSON result), so host calls in a guest need
 * the post-M5 guest-to-host callback ABI; the types already describe the
 * intended calls so guest code stays stable when callbacks land.
 */

interface SoveraFs {
  /** Lists a directory or scope; returns entry names. */
  list(path: string): string[];
  /** Reads a file as text (host caps reads at 16 MiB). */
  read(path: string): string;
  /** Writes text (or bytes) to a file, creating parent directories is host-defined. */
  write(path: string, content: string | Uint8Array): void;
  /** Creates a directory. */
  mkdir(path: string): void;
}

interface SoveraUiPalette {
  /** Registers a palette command; requires the declared `ui.palette` capability. */
  register(name: string): void;
  /** Lists palette commands registered by this extension. */
  list(): string[];
}

interface SoveraNetRequestInit {
  method?: string;
  body?: string | Uint8Array;
  headers?: Record<string, string>;
}

interface SoveraNetResponse {
  status: number;
  ok: boolean;
  body: string;
}

interface SoveraNet {
  /** Grant-gated network fetch (default deny); host caps bodies at 16 MiB. */
  fetch(url: string, init?: SoveraNetRequestInit): SoveraNetResponse;
}

interface SoveraHost {
  fs: SoveraFs;
  ui: { palette: SoveraUiPalette };
  net: SoveraNet;
  /** Audited log line; always allowed. */
  log(message: string): void;
}

/** The host object injected into guests. */
declare const sovera: SoveraHost;

/** One-shot invoke payload delivered to a guest on stdin. */
interface SoveraInvokePayload {
  command?: string;
  path?: string;
  base_url?: string;
  [key: string]: unknown;
}

/** One-shot invoke result written by a guest to stdout. */
interface SoveraInvokeResult {
  ok: boolean;
  [key: string]: unknown;
}
