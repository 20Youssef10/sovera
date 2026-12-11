// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Recycle-bin (trash) removal policy for the operations engine.
//!
//! This module is policy-only: it resolves a requested
//! [`RemoveMode`](sovera_vfs::RemoveMode) against a backend's
//! [`TrashCaps`] and the user's behaviour configuration *before* any
//! backend sees a removal. It deliberately contains no listing,
//! restoring or discarding passthroughs — faces call the
//! `VfsBackend` trash methods directly through their backend seam
//! (using the [`TrashEntry`]/[`TrashId`] types re-exported here),
//! so this crate's single policy function stays the one place where
//! "trash by default" can never silently mean "delete permanently".
//!
//! # Why the policy exists
//!
//! Several backends legitimately degrade
//! [`RemoveMode::Trash`](sovera_vfs::RemoveMode::Trash) to a
//! permanent removal (the `VfsBackend` contract documents that
//! licence, and SAF/Android-local/archive backends without a bin
//! exercise it). Without this policy, a face honouring
//! `trash_by_default = true` on such a backend would destroy user
//! files irreversibly while believing they were recycled. The
//! resolution below makes that degradation explicit: it happens
//! only after the user has confirmed a permanent deletion, or
//! when the user has explicitly opted out of the trash altogether.
//!
//! # Confirmation ownership
//!
//! `permanent_confirmed` is caller-owned. A face shows its
//! confirmation dialogue (unless the user's
//! `BehaviourConfig::confirm_permanent_delete` preference says not
//! to ask, in which case the face folds that preference into the
//! boolean it passes) and forwards the outcome here. Keeping the
//! boolean separate from the configuration struct lets faces fold
//! their dialogue result and the configuration preference in one
//! place, and keeps this function a pure, exhaustively testable
//! truth table.

use sovera_vfs::{RemoveMode, VfsError};

/// Re-exported so faces need only one import path for the policy
/// and the bin types it keys on.
pub use sovera_vfs::{TrashCaps, TrashEntry, TrashId};

/// Resolves a requested removal mode against backend recycle-bin
/// support and the user's trash preference.
///
/// Truth table (`requested` is the face's explicit choice):
///
/// | Requested | Backend bin (`caps.supported()`, i.e. `list`) | `trash_by_default` | `permanent_confirmed` | Result |
/// |---|---|---|---|---|
/// | `Permanent` | any | any | any | `Ok(Permanent)` |
/// | `Trash` | yes | any | any | `Ok(Trash)` |
/// | `Trash` | no | `true` | `false` | `Err(PermissionDenied)` |
/// | `Trash` | no | `true` | `true` | `Ok(Permanent)` |
/// | `Trash` | no | `false` | any | `Ok(Permanent)` |
///
/// Notes on the less obvious rows:
///
/// - An explicit `Permanent` request is always honoured as-is: the
///   face has already made an irreversible choice, and the
///   confirmation machinery below exists only for the case where a
///   *trash* request would degrade.
/// - `caps.supported()` mirrors the `list` capability bit only
///   (see `TrashCaps::supported`): a backend that can list a real
///   bin is treated as having one, even if restore is unavailable
///   (undo simply records no inverse there; see the ops module).
/// - With no bin available, a trash-by-default user must confirm
///   before the deletion becomes permanent — the error names that
///   requirement so faces can present the confirmation dialogue
///   instead of a generic failure.
/// - A user who set `trash_by_default = false` has opted out of
///   the trash, so a `Trash` request degrades straight to
///   `Permanent`: the ask-before-permanent safeguard applies to
///   the trash-by-default path, where permanence would surprise.
///
/// # Errors
///
/// Returns [`VfsError::PermissionDenied`] in exactly the one row
/// above: a `Trash` request, no recycle bin, trash-by-default on,
/// and no permanent-deletion confirmation.
pub fn resolve_remove_mode(
    requested: RemoveMode,
    caps: TrashCaps,
    trash_by_default: bool,
    permanent_confirmed: bool,
) -> Result<RemoveMode, VfsError> {
    match requested {
        // Explicit permanent choices are honoured unconditionally.
        RemoveMode::Permanent => Ok(RemoveMode::Permanent),
        RemoveMode::Trash => {
            if caps.supported() {
                // A real, listable recycle bin exists here.
                Ok(RemoveMode::Trash)
            } else if trash_by_default && !permanent_confirmed {
                // No bin, trash-by-default on, and nobody has agreed
                // to permanence: refuse rather than silently destroy.
                Err(VfsError::PermissionDenied(
                    "permanent deletion requires confirmation because no recycle bin \
                     is available on this backend; a trash deletion here would \
                     delete the entry permanently"
                        .to_owned(),
                ))
            } else {
                // Either the user confirmed the permanent deletion, or
                // the user opted out of the trash entirely
                // (`trash_by_default = false`), so permanence is the
                // expected outcome rather than a surprise.
                Ok(RemoveMode::Permanent)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use sovera_vfs::{RemoveMode, VfsError};

    use super::{resolve_remove_mode, TrashCaps};

    #[test]
    fn permanent_requests_are_always_honoured() {
        for caps in [TrashCaps::full(), TrashCaps::unsupported()] {
            for trash_by_default in [true, false] {
                for permanent_confirmed in [true, false] {
                    assert_eq!(
                        resolve_remove_mode(
                            RemoveMode::Permanent,
                            caps,
                            trash_by_default,
                            permanent_confirmed,
                        ),
                        Ok(RemoveMode::Permanent),
                        "caps={caps:?} trash_by_default={trash_by_default} \
                         permanent_confirmed={permanent_confirmed}"
                    );
                }
            }
        }
    }

    #[test]
    fn trash_requests_stay_trash_where_a_bin_is_listable() {
        // `supported()` mirrors the `list` bit only, so a
        // list-only backend still counts as having a bin here.
        for caps in [TrashCaps::full(), TrashCaps::new(true, false, false, false)] {
            for trash_by_default in [true, false] {
                for permanent_confirmed in [true, false] {
                    assert_eq!(
                        resolve_remove_mode(
                            RemoveMode::Trash,
                            caps,
                            trash_by_default,
                            permanent_confirmed,
                        ),
                        Ok(RemoveMode::Trash),
                        "caps={caps:?} trash_by_default={trash_by_default} \
                         permanent_confirmed={permanent_confirmed}"
                    );
                }
            }
        }
    }

    #[test]
    fn trash_request_without_bin_needs_confirmation_on_trash_by_default_path() {
        // `supported()` keys on `list` alone: even a backend that
        // claims restore/discard/empty but cannot list has no
        // usable bin for this policy and must ask.
        for caps in [
            TrashCaps::unsupported(),
            TrashCaps::new(false, true, true, true),
        ] {
            let error = resolve_remove_mode(RemoveMode::Trash, caps, true, false)
                .expect_err("unconfirmed degraded trash deletion must be refused");
            match error {
                VfsError::PermissionDenied(message) => {
                    assert!(
                        message.contains("permanent deletion"),
                        "message must name permanent deletion: {message}"
                    );
                    assert!(
                        message.contains("requires confirmation"),
                        "message must name the confirmation requirement: {message}"
                    );
                    assert!(
                        message.contains("no recycle bin is available"),
                        "message must state that no recycle bin is available: {message}"
                    );
                }
                other => panic!("expected PermissionDenied, got {other:?}"),
            }
        }
    }

    #[test]
    fn trash_request_without_bin_degrades_to_permanent_when_confirmed_or_opted_out() {
        // Confirmed permanent deletion on the trash-by-default path.
        assert_eq!(
            resolve_remove_mode(RemoveMode::Trash, TrashCaps::unsupported(), true, true),
            Ok(RemoveMode::Permanent)
        );
        // User opted out of the trash_by_default path entirely:
        // permanence is expected, with or without confirmation.
        for permanent_confirmed in [true, false] {
            assert_eq!(
                resolve_remove_mode(
                    RemoveMode::Trash,
                    TrashCaps::unsupported(),
                    false,
                    permanent_confirmed,
                ),
                Ok(RemoveMode::Permanent),
                "permanent_confirmed={permanent_confirmed}"
            );
        }
    }
}
