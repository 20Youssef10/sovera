// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Deterministic failure and latency injection around any [`VfsBackend`].
//!
//! [`ScriptedVfs`] is generic over the wrapped backend, so scripted
//! behaviour can be exercised against `MemoryVfs`, `LocalBackend`, a SAF
//! backend or any other implementation. Each operation (`read_dir`,
//! `metadata`, `create_dir`, `remove`, `rename`, `copy_file`, `open_read`,
//! `open_write`) consumes one [`Script`] from its own queue; an exhausted
//! queue delegates to the inner backend unchanged.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use sovera_vfs::{BackendCaps, ConflictPolicy, Entry, RemoveMode, VfsBackend, VfsError, VfsPath};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::memory::MemoryVfs;

/// One outcome consumed by the next call of the scripted operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Script {
    /// Run the call against the wrapped backend.
    Ok,
    /// Fail the call with this error without touching the wrapped backend.
    Error(VfsError),
    /// Sleep for this many milliseconds, then run the call.
    DelayMillis(u64),
}

/// Per-operation script queues for [`ScriptedVfs::with_scripts`].
///
/// Each queue is consumed in order, one entry per call of its operation;
/// an exhausted queue delegates to the wrapped backend. Build with a
/// struct update from the default, naming only the operations under test:
///
/// ```text
/// OperationScripts {
///     metadata: vec![Script::Error(VfsError::NotFound("x".to_owned()))],
///     ..OperationScripts::default()
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct OperationScripts {
    /// Outcomes for successive `read_dir` calls.
    pub read_dir: Vec<Script>,
    /// Outcomes for successive `metadata` calls.
    pub metadata: Vec<Script>,
    /// Outcomes for successive `create_dir` calls.
    pub create_dir: Vec<Script>,
    /// Outcomes for successive `remove` calls.
    pub remove: Vec<Script>,
    /// Outcomes for successive `rename` calls.
    pub rename: Vec<Script>,
    /// Outcomes for successive `copy_file` calls.
    pub copy_file: Vec<Script>,
    /// Outcomes for successive `open_read` calls.
    pub open_read: Vec<Script>,
    /// Outcomes for successive `open_write` calls.
    pub open_write: Vec<Script>,
}

/// A [`VfsBackend`] that replays per-operation scripts around a backend.
///
/// The type parameter defaults to [`MemoryVfs`], so existing call sites
/// that wrap the in-memory fake keep working unchanged; wrapping any other
/// backend is a matter of naming its type. Every operation pops one
/// [`Script`] from its own queue (see [`OperationScripts`]); an exhausted
/// queue delegates, so the wrapper is transparent apart from the injected
/// outcomes.
#[derive(Debug)]
pub struct ScriptedVfs<B = MemoryVfs> {
    inner: B,
    read_dir: Mutex<VecDeque<Script>>,
    metadata: Mutex<VecDeque<Script>>,
    create_dir: Mutex<VecDeque<Script>>,
    remove: Mutex<VecDeque<Script>>,
    rename: Mutex<VecDeque<Script>>,
    copy_file: Mutex<VecDeque<Script>>,
    open_read: Mutex<VecDeque<Script>>,
    open_write: Mutex<VecDeque<Script>>,
}

impl<B> ScriptedVfs<B> {
    /// Wraps `inner`, consuming `script` in order, one entry per `read_dir`.
    ///
    /// This is the original single-queue constructor, kept for source
    /// compatibility; use [`Self::with_scripts`] to script other
    /// operations or to wrap a non-`MemoryVfs` backend with several queues.
    pub fn new(inner: B, script: impl IntoIterator<Item = Script>) -> Self {
        Self::with_scripts(
            inner,
            OperationScripts {
                read_dir: script.into_iter().collect(),
                ..OperationScripts::default()
            },
        )
    }

    /// Wraps `inner` with one outcome queue per operation.
    pub fn with_scripts(inner: B, scripts: OperationScripts) -> Self {
        Self {
            inner,
            read_dir: Mutex::new(scripts.read_dir.into()),
            metadata: Mutex::new(scripts.metadata.into()),
            create_dir: Mutex::new(scripts.create_dir.into()),
            remove: Mutex::new(scripts.remove.into()),
            rename: Mutex::new(scripts.rename.into()),
            copy_file: Mutex::new(scripts.copy_file.into()),
            open_read: Mutex::new(scripts.open_read.into()),
            open_write: Mutex::new(scripts.open_write.into()),
        }
    }

    /// Returns the wrapped backend, for seeding or direct inspection.
    pub fn inner(&self) -> &B {
        &self.inner
    }

    /// Consumes the next outcome of `queue`, sleeping through a delay.
    ///
    /// `Ok(())` means "run the call against the wrapped backend".
    /// The lock is never held across an await: the entry is popped under a
    /// short scoped lock, then the delay (if any) happens unlocked.
    async fn decide(queue: &Mutex<VecDeque<Script>>) -> Result<(), VfsError> {
        let next = {
            let Ok(mut script) = queue.lock() else {
                return Err(VfsError::Io("script lock poisoned".to_owned()));
            };
            script.pop_front()
        };

        match next {
            Some(Script::Error(error)) => Err(error),
            Some(Script::DelayMillis(milliseconds)) => {
                tokio::time::sleep(Duration::from_millis(milliseconds)).await;
                Ok(())
            }
            Some(Script::Ok) | None => Ok(()),
        }
    }
}

#[async_trait::async_trait]
impl<B: VfsBackend> VfsBackend for ScriptedVfs<B> {
    fn scheme(&self) -> &'static str {
        self.inner.scheme()
    }

    fn capabilities(&self) -> BackendCaps {
        self.inner.capabilities()
    }

    async fn read_dir(&self, path: &VfsPath) -> Result<Vec<Entry>, VfsError> {
        Self::decide(&self.read_dir).await?;
        self.inner.read_dir(path).await
    }

    async fn metadata(&self, path: &VfsPath) -> Result<Entry, VfsError> {
        Self::decide(&self.metadata).await?;
        self.inner.metadata(path).await
    }

    async fn create_dir(&self, path: &VfsPath, recursive: bool) -> Result<(), VfsError> {
        Self::decide(&self.create_dir).await?;
        self.inner.create_dir(path, recursive).await
    }

    async fn remove(&self, path: &VfsPath, mode: RemoveMode) -> Result<(), VfsError> {
        Self::decide(&self.remove).await?;
        self.inner.remove(path, mode).await
    }

    async fn rename(&self, from: &VfsPath, to: &VfsPath) -> Result<(), VfsError> {
        Self::decide(&self.rename).await?;
        self.inner.rename(from, to).await
    }

    async fn copy_file(
        &self,
        from: &VfsPath,
        to: &VfsPath,
        policy: ConflictPolicy,
    ) -> Result<u64, VfsError> {
        Self::decide(&self.copy_file).await?;
        self.inner.copy_file(from, to, policy).await
    }

    async fn open_read(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncRead + Unpin + Send>, VfsError> {
        Self::decide(&self.open_read).await?;
        self.inner.open_read(path).await
    }

    async fn open_write(
        &self,
        path: &VfsPath,
    ) -> Result<Box<dyn AsyncWrite + Unpin + Send>, VfsError> {
        Self::decide(&self.open_write).await?;
        self.inner.open_write(path).await
    }
}
