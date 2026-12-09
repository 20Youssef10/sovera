// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! P-E1 published budget: in-process Lua host round-trip latency.
//!
//! Ceiling philosophy (ADR-0018 D4): latency is *published*
//! (`BUDGET name=P-E1 ...` lines), not gated against the spec targets
//! (< 50 ms wake / < 16 ms interactive return including one WASM companion
//! IPC round-trip — that path needs the companion process and reference
//! hardware, and is deferred under waiver M6-PERF-01). This test measures
//! the Lua tier only (no companion needed) and asserts completion plus a
//! generous 5 s sanity ceiling.

#![cfg(feature = "lua")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use sovera_core::{GrantStore, MountTable, Store};
use sovera_ext::gateway::CapabilityGateway;
use sovera_ext::{Capability, ExtensionManifest, ExtensionTier, LuaHost};
use sovera_testkit::MemoryVfs;
use sovera_vfs::VfsBackend;

const EXT_ID: &str = "dev.example.budget-lua";

fn budget_host() -> LuaHost {
    let grants = Arc::new(GrantStore::open_in_memory().expect("grant store"));
    let store = Arc::new(Store::open_in_memory().expect("audit store"));
    let gateway = Arc::new(CapabilityGateway::new(grants, store));
    gateway.register_manifest(ExtensionManifest {
        id: EXT_ID.to_owned(),
        name: "Budget Lua".to_owned(),
        version: "0.1.0".to_owned(),
        api: "0".to_owned(),
        tier: ExtensionTier::Script,
        entry: "main.lua".to_owned(),
        capabilities: vec![Capability::UiPalette],
    });
    gateway.set_enabled(EXT_ID, true);

    let backend: Arc<dyn VfsBackend> = Arc::new(MemoryVfs::new());
    let mounts = MountTable::with_default_backend(backend);
    LuaHost::new(gateway, mounts)
}

#[tokio::test]
async fn p_e1_lua_trivial_script_latency_is_published() {
    let host = budget_host();

    // Warm-up: first run pays VM construction; the published number is a
    // subsequent steady-state run of the same trivial script.
    let warmed = host
        .run_script(EXT_ID, "return 40 + 2")
        .await
        .expect("warm-up script completes");
    assert_eq!(warmed, "42");

    let started = Instant::now();
    let result = host
        .run_script(EXT_ID, "return 40 + 2")
        .await
        .expect("trivial script completes");
    let elapsed = started.elapsed();

    eprintln!("BUDGET name=P-E1 value={} unit=ms", elapsed.as_millis());
    assert_eq!(
        result, "42",
        "trivial script must return its computed value"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "trivial Lua script took {elapsed:?}; 5 s sanity ceiling exceeded \
         (published measurement only; spec target includes companion IPC \
         on reference hardware)"
    );
}
