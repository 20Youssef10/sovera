// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Deterministic failure and latency injection around a [`MemoryVfs`].

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use sovera_vfs::{BackendCaps, Entry, VfsBackend, VfsError, VfsPath};

use crate::memory::MemoryVfs;

/// One outcome consumed by the next `read_dir` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Script {
    /// Run the call against the wrapped backend.
    Ok,
    /// Fail the call with this error without touching the wrapped backend.
    Error(VfsError),
    /// Sleep for this many milliseconds, then run the call.
    DelayMillis(u64),
}

/// A [`VfsBackend`] that replays a script of outcomes around a [`MemoryVfs`].
///
/// Each `read_dir` pops one [`Script`]. An exhausted script delegates to the
/// inner backend. `scheme` and `capabilities` are delegated unchanged, so the
/// wrapper is transparent apart from the injected outcomes.
#[derive(Debug)]
pub struct ScriptedVfs {
    inner: MemoryVfs,
    script: Mutex<VecDeque<Script>>,
}

impl ScriptedVfs {
    /// Wraps `inner`, consuming `script` in order, one entry per `read_dir`.
    pub fn new(inner: MemoryVfs, script: impl IntoIterator<Item = Script>) -> Self {
        Self {
            inner,
            script: Mutex::new(script.into_iter().collect()),
        }
    }

    /// Returns the wrapped backend, for seeding or direct inspection.
    pub fn inner(&self) -> &MemoryVfs {
        &self.inner
    }
}

#[async_trait::async_trait]
impl VfsBackend for ScriptedVfs {
    fn scheme(&self) -> &'static str {
        self.inner.scheme()
    }

    fn capabilities(&self) -> BackendCaps {
        self.inner.capabilities()
    }

    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
        // Keep the lock scope tiny: it must never be held across an await.
        let next = {
            let Ok(mut script) = self.script.lock() else {
                return Err(VfsError::Io("script lock poisoned".to_owned()));
            };
            script.pop_front()
        };

        match next {
            Some(Script::Error(error)) => Err(error),
            Some(Script::DelayMillis(milliseconds)) => {
                tokio::time::sleep(Duration::from_millis(milliseconds)).await;
                self.inner.read_dir(path).await
            }
            Some(Script::Ok) | None => self.inner.read_dir(path).await,
        }
    }
}
