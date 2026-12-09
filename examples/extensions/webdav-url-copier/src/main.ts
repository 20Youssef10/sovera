// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

/// <reference path="../../pdk-ts/sovera.d.ts" />

/**
 * webdav-url-copier (TypeScript, authored for tier `wasm` via Javy).
 *
 * Copies one local file to a WebDAV base URL: reads `path`, PUTs it to
 * `{base_url}/{basename}` with `net.fetch`, and reports the status. Both
 * calls are grant-gated (deny without `fs.read` on the file and `net.fetch`
 * on the origin), which is the asserted M5 behaviour for this example.
 * At M5 the companion invoke path is one-shot payload-in/result-out, so
 * this handler is the typed guest body; host callbacks light it up fully
 * when the guest-to-host ABI lands (see ../pdk-ts/README.md).
 */
export function handle(payload: SoveraInvokePayload): SoveraInvokeResult {
  const path = payload.path ?? "";
  const baseUrl = (payload.base_url ?? "").replace(/\/+$/, "");
  if (!path || !baseUrl) {
    return { ok: false, error: "payload requires {path, base_url}" };
  }

  const name = path.split(/[\\/]/).pop() ?? path;
  const content = sovera.fs.read(path);
  const url = `${baseUrl}/${encodeURIComponent(name)}`;
  const response = sovera.net.fetch(url, { method: "PUT", body: content });

  sovera.log(`webdav-url-copier: PUT ${url} -> ${response.status}`);
  return { ok: response.ok, url, status: response.status };
}

export default handle;
