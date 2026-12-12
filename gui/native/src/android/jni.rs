// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 SOVERA contributors

//! Real JNI bridge to the Java helpers (ADR-0016 D4/D5, docs/m4-security.md).
//!
//! SAF-5: a `JNIEnv` is borrowed from the native call frame, used locally and
//! dropped before the frame returns. The `JavaVM` and `GlobalRef`s are the
//! only cached JNI objects; native threads attach through the `JavaVM` on
//! every call. All cached slots are replaceable and cleared on detach, so a
//! re-attach after Activity recreation cannot retain a stale root View.
//!
//! Unsafe sites in `sovera-gui-native` are [`env_from_raw`] and the
//! foreign-pointer borrow in `promote_raw_activity` (both here), plus
//! `super::a11y::construct_injecting_adapter` — three in total, each
//! narrowly scoped and carrying its safety argument. Every
//! `extern "system"` entry point in this module wraps its work in
//! `catch_unwind` (see `run_guarded`), matching the a11y module's rule
//! that no Rust unwind may cross into the JVM.
//!
//! Descriptor ownership stays in `sovera-vfs`: this adapter validates the
//! detached `jint` (never returning a negative fd) and satisfies the
//! detach-and-transfer terms of `SafJni::open`. The conversion itself is
//! `sovera_vfs::saf::owned_fd_from_jint`, an `unsafe fn` (WS2 C-1) whose
//! caller must guarantee a valid, exclusively owned, detached descriptor —
//! a contract only `SafBackend`'s `open` closures can discharge, which is
//! why the single unsafe block lives there and not in this adapter.

#![allow(unsafe_code)]

use super::contract::{
    JniBridgeError, SAF_GRANT_READ, SAF_GRANT_WRITE, SafRequestKind, SafRoot, facade,
    select_default_root,
};
use jni::JNIEnv;
use jni::JavaVM;
use jni::objects::{GlobalRef, JClass, JObject, JObjectArray, JString, JThrowable};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jclass, jint};
use sovera_vfs::saf::{SafBackend, SafCaps, SafChild, SafJni, SafKind, SafMode};
use sovera_vfs::{BackendRegistry, VfsError};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static VM: Mutex<Option<Arc<JavaVM>>> = Mutex::new(None);
static SAF_BRIDGE_CLASS: Mutex<Option<Arc<GlobalRef>>> = Mutex::new(None);
static ACTIVITY: Mutex<Option<Arc<GlobalRef>>> = Mutex::new(None);

/// Unowned Activity global-reference pointer handed over by the scaffold
/// before a `JNIEnv` is available. Zero means "not supplied".
static RAW_ACTIVITY: AtomicUsize = AtomicUsize::new(0);

/// Unowned `AndroidApp::vm_as_ptr()` supplied for first-launch JNI access.
static RAW_VM: AtomicUsize = AtomicUsize::new(0);

/// Unsafe site (JNI borrow): borrow a `JNIEnv` from the calling thread's native frame.
///
/// # Safety / invariant
///
/// `raw` is the `JNIEnv*` the JVM passes as the first argument of a JNI native
/// method. It is valid **only** on the calling thread and **only** until that
/// native method returns. The returned `JNIEnv` is never stored, never sent to
/// another thread, and is dropped inside the same call frame.
pub(crate) fn env_from_raw<'local>(
    raw: *mut jni::sys::JNIEnv,
) -> Result<JNIEnv<'local>, JniBridgeError> {
    // SAFETY: `raw` is the JVM-owned environment pointer for this native call.
    // The borrow is local to the call frame; no JNIEnv or local reference is
    // cached, and no other thread ever observes this value (SAF-5).
    unsafe { JNIEnv::from_raw(raw) }
        .map_err(|error| JniBridgeError::Jni(format!("invalid JNI environment: {error}")))
}

/// Loads an application class through the Activity's class loader.
///
/// `JNIEnv::find_class` on a thread attached from native code resolves
/// against the system class loader, so application classes are not found
/// there. Loading through `Activity.getClassLoader().loadClass(...)` uses
/// the APK class loader regardless of the calling thread. Any pending Java
/// exception is cleared before returning an error so returning to Java or
/// detaching the thread cannot abort the process in ART.
fn load_app_class<'local>(
    env: &mut JNIEnv<'local>,
    activity: &JObject<'_>,
    class_name: &str,
) -> Result<JClass<'local>, JniBridgeError> {
    let loader = match env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])
    {
        Ok(value) => match value.l() {
            Ok(object) => object,
            Err(error) => {
                let _ = env.exception_clear();
                return Err(JniBridgeError::Jni(format!(
                    "Activity.getClassLoader result for {class_name}: {error}"
                )));
            }
        },
        Err(error) => {
            let _ = env.exception_clear();
            return Err(JniBridgeError::Jni(format!(
                "Activity.getClassLoader for {class_name}: {error}"
            )));
        }
    };
    if loader.is_null() {
        return Err(JniBridgeError::Jni(format!(
            "Activity class loader is null for {class_name}"
        )));
    }

    let jni_name = match env.new_string(class_name) {
        Ok(value) => value,
        Err(error) => {
            let _ = env.exception_clear();
            return Err(JniBridgeError::Jni(format!(
                "allocate class name {class_name}: {error}"
            )));
        }
    };
    let class_value = match env.call_method(
        &loader,
        "loadClass",
        "(Ljava/lang/String;)Ljava/lang/Class;",
        &[(&jni_name).into()],
    ) {
        Ok(value) => value,
        Err(error) => {
            let _ = env.exception_clear();
            return Err(JniBridgeError::Jni(format!(
                "loadClass {class_name}: {error}"
            )));
        }
    };
    let class_object = match class_value.l() {
        Ok(object) => object,
        Err(error) => {
            let _ = env.exception_clear();
            return Err(JniBridgeError::Jni(format!(
                "loadClass result {class_name}: {error}"
            )));
        }
    };
    if class_object.is_null() {
        return Err(JniBridgeError::Jni(format!(
            "loadClass {class_name} returned null"
        )));
    }
    Ok(JClass::from(class_object))
}

/// Caches the `JavaVM`, a class ref for `SafBridge` and an Activity ref.
/// Replacement is allowed so `SoveraBridge.init` can run again after detach.
pub fn install_java_vm(env: &mut JNIEnv<'_>, activity: &JObject<'_>) -> Result<(), JniBridgeError> {
    let vm = env
        .get_java_vm()
        .map_err(|error| JniBridgeError::Jni(format!("getJavaVM failed: {error}")))?;
    let class = load_app_class(env, activity, "com.exapps.sovera.SafBridge")?;
    let class_ref = env
        .new_global_ref(class)
        .map_err(|error| JniBridgeError::Jni(format!("SafBridge class ref failed: {error}")))?;
    let activity_ref = env
        .new_global_ref(activity)
        .map_err(|error| JniBridgeError::Jni(format!("Activity ref failed: {error}")))?;

    let old_vm = VM
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Arc::new(vm));
    let old_class = SAF_BRIDGE_CLASS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Arc::new(class_ref));
    let old_activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Arc::new(activity_ref));
    drop((old_vm, old_class, old_activity));
    Ok(())
}

/// Clears every cached JNI object so a later attach starts clean.
pub fn detach_java_vm() {
    // Clear the unowned raw pointers too: after detach they may name a
    // destroyed Activity/VM, and the promotion window must not resurrect
    // them (`android_main` re-supplies both on every launch).
    RAW_ACTIVITY.store(0, Ordering::SeqCst);
    RAW_VM.store(0, Ordering::SeqCst);
    let vm = VM.lock().unwrap_or_else(|e| e.into_inner()).take();
    let class = SAF_BRIDGE_CLASS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let activity = ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()).take();
    // GlobalRef::drop needs an attached thread; this runs on the JNI call
    // thread from `SoveraBridge.nativeDetach`.
    drop((vm, class, activity));
}

/// The cached Activity, when attached.
pub fn activity() -> Option<Arc<GlobalRef>> {
    ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Borrows a `JNIEnv` for the current thread without caching it, and hands
/// the caller the cached `SafBridge` class ref.
fn with_jni<T>(
    operation: impl FnOnce(&mut JNIEnv<'_>, &GlobalRef) -> Result<T, VfsError>,
) -> Result<T, VfsError> {
    // The cached class ref is passed as a `&GlobalRef`; each operation borrows
    // its `&JObject` view only for the duration of its JNI call.
    // Clone the JavaVM and drop the slot lock before running the operation:
    // Java callbacks re-enter Rust (e.g. nativeAttach -> install_java_vm)
    // and would deadlock on the non-reentrant VM mutex.
    let vm = {
        let vm_guard = VM.lock().unwrap_or_else(|e| e.into_inner());
        vm_guard
            .as_ref()
            .ok_or_else(|| VfsError::Unsupported("JNI VM is not attached".into()))?
            .clone()
    };
    let class = SAF_BRIDGE_CLASS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| VfsError::Unsupported("SafBridge class is not registered".into()))?;
    match vm.get_env() {
        Ok(mut env) => operation(&mut env, class.as_ref()),
        Err(_) => {
            let mut guard = vm
                .attach_current_thread()
                .map_err(|error| VfsError::Io(format!("attachCurrentThread failed: {error}")))?;
            operation(&mut *guard, class.as_ref())
        }
    }
}

/// Maps a pending Java throwable to a typed `VfsError` and clears it.
fn pending_exception(env: &mut JNIEnv<'_>, operation: &str) -> VfsError {
    if !env.exception_check().unwrap_or(false) {
        return VfsError::Io(format!("{operation}: JNI call failed"));
    }
    let throwable: JThrowable<'_> = env
        .exception_occurred()
        .unwrap_or_else(|_| JObject::null().into());
    let _ = env.exception_clear();
    if throwable.is_null() {
        return VfsError::Io(format!("{operation}: Java exception"));
    }
    // Match by class name instead of `is_instance_of` descriptor lookups:
    // resolving application classes by name from a native thread uses the
    // system class loader, fails, and would leave a second pending
    // exception behind (which aborts the process in ART).
    let class_name = env.get_object_class(&throwable).ok().and_then(|class| {
        let value = env
            .call_method(&class, "getName", "()Ljava/lang/String;", &[])
            .ok()?;
        let object = value.l().ok()?;
        let string = JString::from(object);
        let text = env.get_string(&string).ok()?;
        Some(String::from(text))
    });
    // The probes above may have touched the JVM; never return to Java or
    // detach with an exception still pending.
    let _ = env.exception_clear();
    let kind = match class_name.as_deref() {
        Some("java.lang.SecurityException") => {
            VfsError::PermissionDenied(format!("{operation}: SecurityException"))
        }
        Some("com.exapps.sovera.SafBridge$NotFoundException") => {
            VfsError::NotFound(format!("{operation}: document not found"))
        }
        Some("java.lang.UnsupportedOperationException") => {
            VfsError::Unsupported(format!("{operation}: provider lacks support"))
        }
        _ => VfsError::Io(format!("{operation}: Java exception")),
    };
    let _ = env.delete_local_ref(JObject::from(throwable));
    kind
}

fn java_strings(env: &mut JNIEnv<'_>, array: &JObjectArray<'_>) -> Result<Vec<String>, VfsError> {
    let length = env
        .get_array_length(array)
        .map_err(|_| pending_exception(env, "read URI array"))?;
    let mut values = Vec::with_capacity(length as usize);
    for index in 0..length {
        let element = env
            .get_object_array_element(array, index)
            .map_err(|_| pending_exception(env, "read URI element"))?;
        // `AutoLocal` owns exactly this local ref and deletes it on drop, so
        // there is no manual `delete_local_ref` and no double free. The
        // `JString` is only a borrowed view of the element, never a second
        // owner of the reference.
        let element = env.auto_local(element);
        if !element.is_null() {
            // JObject is not Copy/Clone. `From<&JObject> for &JString` is a
            // repr(transparent) borrowed view (jni-rs jstring.rs:43): it
            // creates no local ref, and AutoLocal keeps sole ownership of the
            // element and deletes it once on drop.
            let object: &JObject<'_> = element.as_ref();
            let jstring: &JString<'_> = <&JString>::from(object);
            let text = env
                .get_string(jstring)
                .map_err(|_| pending_exception(env, "read URI string"))?;
            values.push(String::from(text));
        }
    }
    Ok(values)
}

fn java_string(env: &mut JNIEnv<'_>, value: JString<'_>) -> Result<String, VfsError> {
    let text = env
        .get_string(&value)
        .map_err(|_| pending_exception(env, "read Java string"))?;
    Ok(String::from(text))
}

fn new_string<'local>(
    env: &mut JNIEnv<'local>,
    value: &str,
    operation: &str,
) -> Result<JString<'local>, VfsError> {
    env.new_string(value)
        .map_err(|_| pending_exception(env, operation))
}

fn envelope_error(fields: &[String]) -> VfsError {
    let code = fields.get(1).map(String::as_str).unwrap_or("IO");
    let message = fields.get(2).cloned().unwrap_or_default();
    match code {
        super::contract::SAF_ERR_NOT_FOUND => VfsError::NotFound(message),
        super::contract::SAF_ERR_PERMISSION_DENIED => VfsError::PermissionDenied(message),
        super::contract::SAF_ERR_UNSUPPORTED => VfsError::Unsupported(message),
        _ => VfsError::Io(message),
    }
}

fn parse_kind(token: &str) -> SafKind {
    match token {
        super::contract::SAF_KIND_DIR => SafKind::Dir,
        super::contract::SAF_KIND_VIRTUAL => SafKind::Virtual,
        _ => SafKind::File,
    }
}

/// Exact `SafJni` implementation over `com.exapps.sovera.SafBridge`.
#[derive(Debug, Default, Clone, Copy)]
pub struct AndroidSafBridge;

pub fn saf_bridge() -> &'static AndroidSafBridge {
    static BRIDGE: AndroidSafBridge = AndroidSafBridge;
    &BRIDGE
}

impl SafJni for AndroidSafBridge {
    fn open(&self, uri: &str, mode: SafMode) -> Result<i32, VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate URI")?;
            let jni_mode = new_string(env, mode.as_str(), "allocate mode")?;
            let result = env.call_static_method(
                class,
                "open",
                "(Ljava/lang/String;Ljava/lang/String;)I",
                &[(&jni_uri).into(), (&jni_mode).into()],
            );
            let fd = match result {
                Ok(value) => value
                    .i()
                    .map_err(|_| pending_exception(env, "SafBridge.open"))?,
                Err(_) => return Err(pending_exception(env, "SafBridge.open")),
            };
            // SAF-4: a negative fd is never handed to owned_fd_from_jint.
            if fd < 0 {
                return Err(VfsError::Io("SafBridge.open returned a negative fd".into()));
            }
            Ok(fd)
        })
    }

    fn list(&self, uri: &str) -> Result<Vec<SafChild>, VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate folder URI")?;
            let result = env.call_static_method(
                class,
                "list",
                "(Ljava/lang/String;)[Ljava/lang/String;",
                &[(&jni_uri).into()],
            );
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.list")),
            };
            let array = JObjectArray::from(
                value
                    .l()
                    .map_err(|_| pending_exception(env, "SafBridge.list envelope"))?,
            );
            if array.is_null() {
                return Err(VfsError::Io("SafBridge.list returned no envelope".into()));
            }
            let flat = java_strings(env, &array)?;
            if flat.is_empty() {
                return Err(VfsError::Io(
                    "SafBridge.list returned an empty envelope".into(),
                ));
            }
            if flat[0] == "err" {
                return Err(envelope_error(&flat));
            }
            if flat[0] != "ok" {
                return Err(VfsError::Io(
                    "SafBridge.list returned an unknown tag".into(),
                ));
            }
            const FIELDS: usize = 7;
            let body = &flat[1..];
            if body.len() % FIELDS != 0 {
                return Err(VfsError::Io(format!(
                    "SafBridge.list returned {} fields (not a multiple of {FIELDS})",
                    body.len()
                )));
            }
            let mut children = Vec::with_capacity(body.len() / FIELDS);
            for row in body.chunks_exact(FIELDS) {
                children.push(SafChild {
                    name: row[0].clone(),
                    uri: row[1].clone(),
                    kind: parse_kind(&row[2]),
                    size: row[3].parse::<u64>().unwrap_or(0),
                    modified: if row[4].is_empty() {
                        None
                    } else {
                        Some(row[4].parse::<i64>().unwrap_or(0))
                    },
                    writable: row[5] == "1",
                    deletable: row[6] == "1",
                });
            }
            Ok(children)
        })
    }

    fn persist(&self, uri: &str) -> Result<(), VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate URI")?;
            match env.call_static_method(
                class,
                "persist",
                "(Ljava/lang/String;)V",
                &[(&jni_uri).into()],
            ) {
                Ok(_) => Ok(()),
                Err(_) => Err(pending_exception(env, "SafBridge.persist")),
            }
        })
    }

    fn release(&self, uri: &str) -> Result<(), VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate URI")?;
            match env.call_static_method(
                class,
                "release",
                "(Ljava/lang/String;)V",
                &[(&jni_uri).into()],
            ) {
                Ok(_) => Ok(()),
                Err(_) => Err(pending_exception(env, "SafBridge.release")),
            }
        })
    }

    fn delete(&self, uri: &str) -> Result<(), VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate URI")?;
            match env.call_static_method(
                class,
                "delete",
                "(Ljava/lang/String;)V",
                &[(&jni_uri).into()],
            ) {
                Ok(_) => Ok(()),
                Err(_) => Err(pending_exception(env, "SafBridge.delete")),
            }
        })
    }

    fn create(&self, parent: &str, name: &str, kind: SafKind) -> Result<String, VfsError> {
        with_jni(|env, class| {
            let jni_parent = new_string(env, parent, "allocate parent")?;
            let jni_name = new_string(env, name, "allocate name")?;
            let jni_kind = new_string(env, kind.as_str(), "allocate kind")?;
            let result = env.call_static_method(
                class,
                "create",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[(&jni_parent).into(), (&jni_name).into(), (&jni_kind).into()],
            );
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.create")),
            };
            let uri = JString::from(
                value
                    .l()
                    .map_err(|_| pending_exception(env, "SafBridge.create URI"))?,
            );
            if uri.is_null() {
                return Err(VfsError::Io("SafBridge.create returned no URI".into()));
            }
            java_string(env, uri)
        })
    }

    fn rename(&self, uri: &str, name: &str) -> Result<String, VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate URI")?;
            let jni_name = new_string(env, name, "allocate name")?;
            let result = env.call_static_method(
                class,
                "rename",
                "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[(&jni_uri).into(), (&jni_name).into()],
            );
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.rename")),
            };
            let renamed = JString::from(
                value
                    .l()
                    .map_err(|_| pending_exception(env, "SafBridge.rename URI"))?,
            );
            if renamed.is_null() {
                return Err(VfsError::Io("SafBridge.rename returned no URI".into()));
            }
            java_string(env, renamed)
        })
    }

    fn copy(&self, source: &str, target_parent: &str, name: &str) -> Result<String, VfsError> {
        with_jni(|env, class| {
            let jni_source = new_string(env, source, "allocate source")?;
            let jni_parent = new_string(env, target_parent, "allocate parent")?;
            let jni_name = new_string(env, name, "allocate name")?;
            let result = env.call_static_method(
                class,
                "copy",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[
                    (&jni_source).into(),
                    (&jni_parent).into(),
                    (&jni_name).into(),
                ],
            );
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.copy")),
            };
            let copied = JString::from(
                value
                    .l()
                    .map_err(|_| pending_exception(env, "SafBridge.copy URI"))?,
            );
            if copied.is_null() {
                return Err(VfsError::Io("SafBridge.copy returned no URI".into()));
            }
            java_string(env, copied)
        })
    }

    fn staging_available(&self) -> bool {
        // The SafBridge staging statics ship in the same APK as this
        // adapter, so availability is static truth: `trash_caps()` must
        // answer without touching JNI. A detached bridge surfaces as a
        // typed error from the staging calls themselves.
        true
    }

    fn stage_for_trash(&self, uri: &str) -> Result<String, VfsError> {
        with_jni(|env, class| {
            let jni_uri = new_string(env, uri, "allocate URI")?;
            let result = env.call_static_method(
                class,
                "stageForTrash",
                "(Ljava/lang/String;)Ljava/lang/String;",
                &[(&jni_uri).into()],
            );
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.stageForTrash")),
            };
            let stage_id = JString::from(
                value
                    .l()
                    .map_err(|_| pending_exception(env, "SafBridge.stageForTrash result"))?,
            );
            if stage_id.is_null() {
                return Err(VfsError::Io(
                    "SafBridge.stageForTrash returned no stage id".into(),
                ));
            }
            let text = java_string(env, stage_id)?;
            if text.is_empty() {
                // Java never throws: an empty id is its typed refusal
                // (the origin document is untouched in that case).
                return Err(VfsError::Io(
                    "SafBridge.stageForTrash refused the document".into(),
                ));
            }
            Ok(text)
        })
    }

    fn list_staging(&self) -> Result<String, VfsError> {
        with_jni(|env, class| {
            let result = env.call_static_method(class, "listStaging", "()Ljava/lang/String;", &[]);
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.listStaging")),
            };
            let object = match value.l() {
                Ok(object) => object,
                Err(_) => return Err(pending_exception(env, "SafBridge.listStaging result")),
            };
            if object.is_null() {
                return Ok(String::from("[]"));
            }
            let text = java_string(env, JString::from(object))?;
            if text.is_empty() {
                Ok(String::from("[]"))
            } else {
                Ok(text)
            }
        })
    }

    fn restore_staging(&self, stage_id: &str) -> Result<(), VfsError> {
        staging_bool_call("restoreStaging", stage_id)
    }

    fn discard_staging(&self, stage_id: &str) -> Result<(), VfsError> {
        staging_bool_call("discardStaging", stage_id)
    }

    fn empty_staging(&self) -> Result<(), VfsError> {
        with_jni(|env, class| {
            let result = env.call_static_method(class, "emptyStaging", "()Z", &[]);
            let value = match result {
                Ok(value) => value,
                Err(_) => return Err(pending_exception(env, "SafBridge.emptyStaging")),
            };
            let done = value
                .z()
                .map_err(|_| pending_exception(env, "SafBridge.emptyStaging result"))?;
            if done {
                Ok(())
            } else {
                Err(VfsError::Io(
                    "SafBridge.emptyStaging reported remaining entries".into(),
                ))
            }
        })
    }
}

/// One `(String) -> boolean` SafBridge staging call (`restoreStaging` /
/// `discardStaging`): Java reports every failure as `false` (it never
/// throws), which maps here to a typed `Io` — the URIs and names behind
/// the failure never cross this boundary in either direction.
fn staging_bool_call(method: &str, stage_id: &str) -> Result<(), VfsError> {
    with_jni(|env, class| {
        let jni_id = new_string(env, stage_id, "allocate stage id")?;
        let result =
            env.call_static_method(class, method, "(Ljava/lang/String;)Z", &[(&jni_id).into()]);
        let value = match result {
            Ok(value) => value,
            Err(_) => return Err(pending_exception(env, method)),
        };
        let done = value.z().map_err(|_| pending_exception(env, method))?;
        if done {
            Ok(())
        } else {
            Err(VfsError::Io(format!(
                "SafBridge.{method} refused the staged entry"
            )))
        }
    })
}

/// Typed backend-registration seam for `gui/android`.
#[derive(Clone)]
pub struct AndroidSafMount {
    backend: SafBackend,
    jni: Arc<AndroidSafBridge>,
}

impl AndroidSafMount {
    pub fn new(caps: SafCaps) -> Self {
        let jni = Arc::new(AndroidSafBridge);
        Self {
            backend: SafBackend::new(Arc::clone(&jni) as Arc<dyn SafJni>, caps),
            jni,
        }
    }

    pub fn backend(&self) -> Arc<dyn sovera_vfs::VfsBackend> {
        Arc::new(self.backend.clone())
    }

    pub fn jni(&self) -> Arc<dyn SafJni> {
        Arc::clone(&self.jni) as Arc<dyn SafJni>
    }

    pub fn register(&self, registry: &mut BackendRegistry) -> Result<(), VfsError> {
        registry.register(self.backend())
    }
}

pub fn register_android_saf(
    registry: &mut BackendRegistry,
    caps: SafCaps,
) -> Result<AndroidSafMount, VfsError> {
    let mount = AndroidSafMount::new(caps);
    mount.register(registry)?;
    Ok(mount)
}

// ---------------------------------------------------------------------------
// Concrete Java-bridge attacher (scaffold seam `JavaBridgeAttacher`).
// ---------------------------------------------------------------------------

/// Structural mirror of `sovera_gui_android::seams::JavaBridgeAttacher`.
///
/// The scaffold trait cannot be implemented in this crate: `gui/android`
/// already depends on `sovera-gui-native`, so adding the reverse dependency
/// would be a Cargo cycle. See the delivery report for the one-line adapter
/// the scaffold must add in `gui/android/src/bridge.rs`.
pub trait JavaBridgeAttacher: Send + Sync {
    /// Calls `SoveraBridge.init(Activity)` on the current JNI thread.
    fn attach(&self);
}

/// Concrete attacher. Holds no JNI state of its own; the Activity is the
/// cached GlobalRef installed by `nativeAttach` (or explicitly supplied by
/// the scaffold via [`set_java_activity`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct JniBridgeAttacher;

impl JavaBridgeAttacher for JniBridgeAttacher {
    fn attach(&self) {
        if let Err(error) = attach_java_bridge() {
            eprintln!("sovera JNI JavaBridgeAttacher::attach failed: {error}");
        }
    }
}

/// Supplies an already-owned Activity GlobalRef (e.g. from a JNI callback).
pub fn set_java_activity(activity: GlobalRef) {
    let previous = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Arc::new(activity));
    drop(previous);
}

/// Structural mirror of `sovera_gui_android::seams::JavaActivitySupplier`.
///
/// The scaffold trait cannot be implemented here without a Cargo cycle
/// (`gui/android` already depends on this crate); see the delivery report.
pub trait JavaActivitySupplier: Send + Sync {
    /// Consumes the opaque, unowned Activity pointer (`handle.raw()`).
    fn set_activity(&self, raw: usize);
}

/// Concrete supplier installed by the scaffold wrapper.
#[derive(Debug, Default, Clone, Copy)]
pub struct JniJavaActivitySupplier;

impl JavaActivitySupplier for JniJavaActivitySupplier {
    fn set_activity(&self, raw: usize) {
        if let Err(error) = set_java_activity_from_ptr(raw) {
            eprintln!("sovera JNI JavaActivitySupplier failed: {error}");
        }
    }
}

/// SAFE raw-pointer hand-off from `AndroidApp::activity_as_ptr()`.
///
/// The pointer is an **unowned JNI global reference** owned by
/// `android_activity`. We only remember it here; no reference is deleted,
/// wrapped in `AutoLocal` or transferred. A new, independently owned
/// `GlobalRef` is created later by [`promote_raw_activity`] using JNI's
/// `NewGlobalRef`, so there are never two Rust owners of the original ref.
pub fn set_java_activity_from_ptr(raw: usize) -> Result<(), JniBridgeError> {
    if raw == 0 {
        return Err(JniBridgeError::Jni("null Activity global ref".into()));
    }
    RAW_ACTIVITY.store(raw, Ordering::SeqCst);
    // On re-attach the VM is already cached; promote immediately so the
    // Activity is owned before `attach_java_bridge()` runs.
    if VM.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        promote_raw_activity()?;
    }
    Ok(())
}

/// Supplies `AndroidApp::vm_as_ptr()` for first-launch JNI access.
///
/// `NewGlobalRef` and the `SoveraBridge.init` call need a `JNIEnv`, obtainable
/// only from this borrowed `JavaVM*`. No ownership of the VM is taken here.
pub fn set_java_vm_from_ptr(raw: usize) -> Result<(), JniBridgeError> {
    if raw == 0 {
        return Err(JniBridgeError::Jni("null JavaVM pointer".into()));
    }
    RAW_VM.store(raw, Ordering::SeqCst);
    promote_raw_activity()
}

/// Copies the unowned Activity global ref into a fresh GlobalRef we own.
fn promote_raw_activity() -> Result<(), JniBridgeError> {
    let raw_activity = RAW_ACTIVITY.load(Ordering::SeqCst);
    if raw_activity == 0 {
        return Ok(());
    }
    let vm_cached = VM.lock().unwrap_or_else(|e| e.into_inner()).is_some();

    // SAFETY (the same sanctioned foreign-JNI-pointer borrow family as
    // `env_from_raw`): both pointers come from `AndroidApp::{vm_as_ptr,
    // activity_as_ptr}` and stay valid for the NativeActivity's lifetime.
    // `JavaVM::from_raw` only borrows the VM (we never call `destroy()`).
    // `JObject` is a *non-owning* view: in the pinned jni 0.21.1 `JObject`
    // has no `Drop` impl and never calls DeleteLocalRef/DeleteGlobalRef, so
    // this borrowed view cannot free the original global reference (the
    // `from_raw` contract in that version speaks of local references with
    // no other wrapper; our invariant is stronger and stated here —
    // non-owning view plus `NewGlobalRef`). `NewGlobalRef` below creates a
    // separate ref that this crate alone owns and deletes; the original is
    // never deleted, wrapped twice, or handed to a second owner.
    let (vm, borrowed) = unsafe {
        let borrowed = JObject::from_raw(raw_activity as jni::sys::jobject);
        if vm_cached {
            (None, borrowed)
        } else {
            let raw_vm = RAW_VM.load(Ordering::SeqCst);
            if raw_vm == 0 {
                return Err(JniBridgeError::NotAttached);
            }
            let vm = JavaVM::from_raw(raw_vm as *mut jni::sys::JavaVM)
                .map_err(|error| JniBridgeError::Jni(format!("JavaVM::from_raw: {error}")))?;
            (Some(vm), borrowed)
        }
    };

    let promote = |env: &mut JNIEnv<'_>| {
        let owned = env
            .new_global_ref(&borrowed)
            .map_err(|error| JniBridgeError::Jni(format!("NewGlobalRef failed: {error}")))?;
        let previous = ACTIVITY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Arc::new(owned));
        drop(previous);
        RAW_ACTIVITY.store(0, Ordering::SeqCst);
        Ok(())
    };

    if let Some(vm) = vm {
        // Run inside each arm so a JNIEnv never outlives its AttachGuard.
        let result = match vm.get_env() {
            Ok(mut env) => promote(&mut env),
            Err(_) => {
                let mut guard = vm.attach_current_thread().map_err(|error| {
                    JniBridgeError::Jni(format!("attachCurrentThread: {error}"))
                })?;
                promote(&mut *guard)
            }
        };
        result?;
        let previous = VM
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Arc::new(vm));
        drop(previous);
        Ok(())
    } else {
        with_jni_env(promote)
    }
}

fn with_jni_env<T>(
    operation: impl FnOnce(&mut JNIEnv<'_>) -> Result<T, JniBridgeError>,
) -> Result<T, JniBridgeError> {
    // Clone the JavaVM and drop the slot lock before running the operation:
    // SoveraBridge.init re-enters Rust through nativeAttach ->
    // install_java_vm, which locks the VM slot again on this same thread.
    let vm = {
        let vm_guard = VM.lock().unwrap_or_else(|e| e.into_inner());
        vm_guard
            .as_ref()
            .ok_or(JniBridgeError::NotAttached)?
            .clone()
    };
    match vm.get_env() {
        Ok(mut env) => operation(&mut env),
        Err(_) => {
            let mut guard = vm
                .attach_current_thread()
                .map_err(|error| JniBridgeError::Jni(format!("attachCurrentThread: {error}")))?;
            // DerefMut to the underlying JNIEnv; the guard stays alive until
            // after the operation returns, so the attachment is not dropped
            // while JNI calls are in flight.
            operation(&mut *guard)
        }
    }
}

/// Calls `SoveraBridge.init(Activity)` after the facade, a11y and SAF seams
/// are installed. Returns an error (never panics) when no Activity is cached.
pub fn attach_java_bridge() -> Result<(), JniBridgeError> {
    // First launch: the scaffold has supplied only the unowned pointer, so
    // copy it into a GlobalRef owned by us before using it.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SoveraBridge")?;
        match env.call_static_method(
            class,
            "init",
            "(Landroid/app/Activity;)V",
            &[activity.as_obj().into()],
        ) {
            Ok(_) => Ok(()),
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.init");
                Err(JniBridgeError::Jni(error.to_string()))
            }
        }
    })
}

/// Calls `SoveraBridge.dispose()` → `nativeDetach()` through JNI.
pub fn dispose_java_bridge() -> Result<(), JniBridgeError> {
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SoveraBridge")?;
        match env.call_static_method(class, "dispose", "()V", &[]) {
            Ok(_) => Ok(()),
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.dispose");
                Err(JniBridgeError::Jni(error.to_string()))
            }
        }
    })
}

/// Calls `SafBridge.reconcilePermissions()` for the on-resume path.
pub fn reconcile_saf_permissions() -> Result<(), JniBridgeError> {
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SafBridge")?;
        match env.call_static_method(class, "reconcilePermissions", "()V", &[]) {
            Ok(_) => Ok(()),
            Err(_) => {
                let error = pending_exception(env, "SafBridge.reconcilePermissions");
                Err(JniBridgeError::Jni(error.to_string()))
            }
        }
    })
}

/// Launches `ACTION_OPEN_DOCUMENT_TREE` via `SafBridge.requestTree()`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the `default_root_path`
/// pattern (activity class loader, pending exceptions cleared). Returns
/// `Ok(true)` only when the picker was actually launched, `Ok(false)` when
/// the Java launcher is not registered yet (registration is posted to the
/// UI thread during `SafBridge.init`), and `Err` when no Activity is
/// attached. The result is delivered asynchronously through
/// `nativeOnSafResult`, as for every other SAF request.
pub fn request_open_tree() -> Result<bool, JniBridgeError> {
    // First launch may have supplied only the unowned Activity pointer;
    // promotion is a no-op once the global ref is cached.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SafBridge")?;
        let value = match env.call_static_method(class, "requestTree", "()Z", &[]) {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "SafBridge.requestTree");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        value
            .z()
            .map_err(|error| JniBridgeError::Jni(format!("SafBridge.requestTree result: {error}")))
    })
}

/// Launches the tree picker seeded at a filesystem path via
/// `SafBridge.requestTreeForPath(String)`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the [`volumes_json`]
/// pattern (activity class loader, pending exceptions cleared). The
/// parameter is the grant contract's `initial_uri`: a filesystem *path*
/// (Java builds the tree document URI for it) or a ready-made
/// `content://` tree/document URI (passed through). All
/// `DocumentsContract` construction is Java-side, where
/// `SafBridge.requestTreeForPath` builds the tree document URI
/// (`DocumentsContract.buildTreeDocumentUri`) that the
/// AndroidX `OpenDocumentTree` contract forwards as
/// `DocumentsContract.EXTRA_INITIAL_URI` on API 26+ (this app's minSdk,
/// so no version guard is needed here). Returns `true` only when the
/// picker was actually launched or posted; `false` when no Activity is
/// attached, the Java launcher is not registered yet, or the call
/// failed — in which case the error is logged data-free (the path/URI
/// is never logged, SAF-3) and the caller may retry. The result still
/// arrives asynchronously through `nativeOnSafResult`, and the root
/// registered is whichever location the user chose. This is not a
/// Java&nbsp;&rarr;&nbsp;Rust native entry point, so it adds nothing to
/// `jni_entry_points`.
pub fn request_tree_grant(initial_uri: &str) -> bool {
    match request_tree_grant_impl(initial_uri) {
        Ok(launched) => launched,
        Err(error) => {
            eprintln!("sovera JNI request_tree_grant unavailable: {error}");
            false
        }
    }
}

fn request_tree_grant_impl(initial_uri: &str) -> Result<bool, JniBridgeError> {
    // First launch may have supplied only the unowned Activity pointer;
    // promotion is a no-op once the global ref is cached.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SafBridge")?;
        let jni_uri = new_string(env, initial_uri, "allocate initial URI")
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        let value = match env.call_static_method(
            class,
            "requestTreeForPath",
            "(Ljava/lang/String;)Z",
            &[(&jni_uri).into()],
        ) {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "SafBridge.requestTreeForPath");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        value.z().map_err(|error| {
            JniBridgeError::Jni(format!("SafBridge.requestTreeForPath result: {error}"))
        })
    })
}

/// Resolves the app-owned default root via `SoveraBridge.defaultRootPath()`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call, following the `attach_java_bridge` /
/// `dispose_java_bridge` pattern: the class is loaded through the Activity
/// class loader and the string result is normalised by the pure
/// [`select_default_root`] selector, so a null/empty Java result yields the
/// `"/"` last resort rather than an empty root. Returns `NotAttached` when
/// no Activity is cached yet; callers log and fall back, never panic. This
/// is not a Java&nbsp;&rarr;&nbsp;Rust native entry point, so it adds nothing to
/// `jni_entry_points`.
pub fn default_root_path() -> Result<String, JniBridgeError> {
    // First launch may have supplied only the unowned Activity pointer;
    // promotion is a no-op once the global ref is cached.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SoveraBridge")?;
        let value =
            match env.call_static_method(class, "defaultRootPath", "()Ljava/lang/String;", &[]) {
                Ok(value) => value,
                Err(_) => {
                    let error = pending_exception(env, "SoveraBridge.defaultRootPath");
                    return Err(JniBridgeError::Jni(error.to_string()));
                }
            };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.defaultRootPath result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(select_default_root(None, None));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        // Java already applies external-then-internal selection; re-applying
        // the pure selector here guarantees an empty string can never slip
        // through as a root if the Java side regresses.
        Ok(select_default_root(Some(&text), None))
    })
}

/// Fetches the storage-volumes snapshot via `SoveraBridge.volumesJson()`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call, following the
/// [`default_root_path`] pattern: the class is loaded through the
/// Activity class loader and pending Java exceptions are cleared
/// into [`JniBridgeError`]s. The Java side never throws and returns
/// `"[]"` for every failure (including no attached Activity), so a
/// null or empty Java result is normalised to `"[]"` here as a
/// safeguard. Returns `NotAttached` when no Activity is cached yet;
/// callers log data-free and fall back to the empty snapshot, never
/// panic. This is not a Java&nbsp;&rarr;&nbsp;Rust native entry point, so
/// it adds nothing to `jni_entry_points`. The snapshot string is
/// parsed by `sovera_core::roots`, keeping all `StorageVolume`
/// knowledge on the Java side.
pub fn volumes_json() -> Result<String, JniBridgeError> {
    // First launch may have supplied only the unowned Activity pointer;
    // promotion is a no-op once the global ref is cached.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SoveraBridge")?;
        let value = match env.call_static_method(class, "volumesJson", "()Ljava/lang/String;", &[])
        {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.volumesJson");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.volumesJson result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(String::from("[]"));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        if text.is_empty() {
            Ok(String::from("[]"))
        } else {
            Ok(text)
        }
    })
}

/// Fetches the installed-apps snapshot via `SoveraBridge.installedAppsJson()`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the [`volumes_json`]
/// pattern, returning the JSON array string (`"[]"` on every failure,
/// including no attached Activity). Parsing lives in `gui/android`'s
/// `seams::parse_installed_apps_json`; this is not a Java&nbsp;&rarr;&nbsp;Rust
/// native entry point, so it adds nothing to `jni_entry_points`.
pub fn installed_apps_json() -> String {
    match installed_apps_json_impl() {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("sovera JNI installed_apps_json unavailable: {error}");
            String::from("[]")
        }
    }
}

fn installed_apps_json_impl() -> Result<String, JniBridgeError> {
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SoveraBridge")?;
        let value =
            match env.call_static_method(class, "installedAppsJson", "()Ljava/lang/String;", &[]) {
                Ok(value) => value,
                Err(_) => {
                    let error = pending_exception(env, "SoveraBridge.installedAppsJson");
                    return Err(JniBridgeError::Jni(error.to_string()));
                }
            };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.installedAppsJson result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(String::from("[]"));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        if text.is_empty() {
            Ok(String::from("[]"))
        } else {
            Ok(text)
        }
    })
}

/// Fetches the System catalogue snapshot via
/// `SoveraBridge.systemEntriesJson()`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the [`volumes_json`]
/// pattern, returning the JSON array string (`"[]"` on every failure).
/// Parsing lives in `gui/android`'s `seams::parse_system_entries_json`.
pub fn system_entries_json() -> String {
    match system_entries_json_impl() {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("sovera JNI system_entries_json unavailable: {error}");
            String::from("[]")
        }
    }
}

fn system_entries_json_impl() -> Result<String, JniBridgeError> {
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.SoveraBridge")?;
        let value =
            match env.call_static_method(class, "systemEntriesJson", "()Ljava/lang/String;", &[]) {
                Ok(value) => value,
                Err(_) => {
                    let error = pending_exception(env, "SoveraBridge.systemEntriesJson");
                    return Err(JniBridgeError::Jni(error.to_string()));
                }
            };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "SoveraBridge.systemEntriesJson result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(String::from("[]"));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        if text.is_empty() {
            Ok(String::from("[]"))
        } else {
            Ok(text)
        }
    })
}

/// Fetches one MediaStore Library page via `MediaBridge.query(...)`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call, following the [`volumes_json`]
/// pattern: the class is loaded through the Activity class loader and
/// pending Java exceptions are cleared into [`JniBridgeError`]s. The Java
/// side never throws: it returns a JSON array of
/// `{uri,path,name,size,modified}` items, the empty array `"[]"` for
/// no-host/unknown-collection/other failures, or the object
/// `{"error":"security"}` when the provider refused access — the caller
/// (the Android `MediaLibraryProvider`) maps that marker to a typed
/// `PermissionDenied` instead of guessing from an empty page. A null or
/// empty Java result is normalised to `"[]"` here as a safeguard. Returns
/// `NotAttached` when no Activity is cached yet. This is not a
/// Java&nbsp;&rarr;&nbsp;Rust native entry point, so it adds nothing to
/// `jni_entry_points`.
pub fn media_query(collection: &str, limit: i32, since_sec: i64) -> String {
    match media_query_impl(collection, limit, since_sec) {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("sovera JNI media_query unavailable: {error}");
            String::from("[]")
        }
    }
}

fn media_query_impl(
    collection: &str,
    limit: i32,
    since_sec: i64,
) -> Result<String, JniBridgeError> {
    // First launch may have supplied only the unowned Activity pointer;
    // promotion is a no-op once the global ref is cached.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.MediaBridge")?;
        let jni_collection = new_string(env, collection, "allocate collection")
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        let args: &[jni::objects::JValueGen<&JObject<'_>>] =
            &[(&jni_collection).into(), limit.into(), since_sec.into()];
        let value = match env.call_static_method(
            class,
            "query",
            "(Ljava/lang/String;IJ)Ljava/lang/String;",
            args,
        ) {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.query");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.query result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(String::from("[]"));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        if text.is_empty() {
            Ok(String::from("[]"))
        } else {
            Ok(text)
        }
    })
}

/// Fetches the persisted media-grant state via
/// `MediaBridge.hasMediaPermissions()`, following the [`volumes_json`]
/// pattern.
///
/// The Java side returns `{"images":bool,"audio":bool,"video":bool}` and
/// never throws; a null/empty Java result is normalised here to the
/// all-false object so callers can parse unconditionally. This is the
/// seed for the GUI-side permission cache (refreshed at install and on
/// every permission-dialog result); it is not a Java&nbsp;&rarr;&nbsp;Rust
/// native entry point, so it adds nothing to `jni_entry_points`.
pub fn media_permissions_json() -> Result<String, JniBridgeError> {
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.MediaBridge")?;
        let value =
            match env.call_static_method(class, "hasMediaPermissions", "()Ljava/lang/String;", &[])
            {
                Ok(value) => value,
                Err(_) => {
                    let error = pending_exception(env, "MediaBridge.hasMediaPermissions");
                    return Err(JniBridgeError::Jni(error.to_string()));
                }
            };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.hasMediaPermissions result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(String::from(
                "{\"images\":false,\"audio\":false,\"video\":false}",
            ));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        if text.is_empty() {
            Ok(String::from(
                "{\"images\":false,\"audio\":false,\"video\":false}",
            ))
        } else {
            Ok(text)
        }
    })
}

/// Launches the media runtime-permission dialog via
/// `MediaBridge.requestMediaPermissions()`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the [`request_tree_grant`]
/// pattern. Returns `true` only when the dialog was actually launched or
/// posted; `false` when no Activity is attached or the Java launcher is
/// not registered yet (registration is posted to the UI thread during
/// bridge init) — in which case the error is logged data-free and the
/// caller may retry. The outcome arrives asynchronously through
/// `nativeOnPermissionsResult`. This is not a Java&nbsp;&rarr;&nbsp;Rust
/// native entry point, so it adds nothing to `jni_entry_points`.
pub fn request_media_permissions() -> bool {
    match request_media_permissions_impl() {
        Ok(launched) => launched,
        Err(error) => {
            eprintln!("sovera JNI request_media_permissions unavailable: {error}");
            false
        }
    }
}

fn request_media_permissions_impl() -> Result<bool, JniBridgeError> {
    // First launch may have supplied only the unowned Activity pointer;
    // promotion is a no-op once the global ref is cached.
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.MediaBridge")?;
        let value = match env.call_static_method(class, "requestMediaPermissions", "()Z", &[]) {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.requestMediaPermissions");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        value.z().map_err(|error| {
            JniBridgeError::Jni(format!(
                "MediaBridge.requestMediaPermissions result: {error}"
            ))
        })
    })
}

/// Fetches the MediaStore trash page via `MediaBridge.queryTrashed(limit)`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the [`media_query`]
/// pattern: the Java union query carries
/// `QUERY_ARG_MATCH_TRASHED = MATCH_ONLY` (API 30+) and returns items in
/// the same JSON shape as `media_query` plus a `"trashed":true` field
/// (which the existing library payload parser already tolerates as an
/// unknown key). Below API 30, or on any failure, the Java side returns
/// `"[]"`; a `SecurityException` there still yields the
/// `{"error":"security"}` marker. This is not a Java&nbsp;&rarr;&nbsp;Rust
/// entry point, so it adds nothing to `jni_entry_points`.
pub fn media_query_trashed(limit: i32) -> String {
    match media_query_trashed_impl(limit) {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("sovera JNI media_query_trashed unavailable: {error}");
            String::from("[]")
        }
    }
}

fn media_query_trashed_impl(limit: i32) -> Result<String, JniBridgeError> {
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.MediaBridge")?;
        let args: &[jni::objects::JValueGen<&JObject<'_>>] = &[limit.into()];
        let value =
            match env.call_static_method(class, "queryTrashed", "(I)Ljava/lang/String;", args) {
                Ok(value) => value,
                Err(_) => {
                    let error = pending_exception(env, "MediaBridge.queryTrashed");
                    return Err(JniBridgeError::Jni(error.to_string()));
                }
            };
        let object = match value.l() {
            Ok(object) => object,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.queryTrashed result");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        if object.is_null() {
            return Ok(String::from("[]"));
        }
        let text = java_string(env, JString::from(object))
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        if text.is_empty() {
            Ok(String::from("[]"))
        } else {
            Ok(text)
        }
    })
}

/// Launches the MediaStore trash/restore consent dialog via
/// `MediaBridge.createTrashRequest(urisCsv, trash)`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the
/// [`request_media_permissions`] pattern. `uris_csv` is a comma-separated
/// list of media item URIs (the Java side owns all `Uri`/`PendingIntent`
/// construction); `trash = true` trashes, `false` restores — both are
/// `MediaStore.createTrashRequest`, whose dialog returns `RESULT_OK`
/// only after the operation has completely finished (official
/// reference). Returns `true` only when the dialog was launched or
/// posted; `false` below API 30, on invalid input, or while the Java
/// launcher is not registered yet. The outcome arrives asynchronously
/// through `nativeOnConsentResult` with kind `"trash"`/`"restore"`.
pub fn media_trash_request(uris_csv: &str, trash: bool) -> bool {
    match media_trash_request_impl(uris_csv, trash) {
        Ok(launched) => launched,
        Err(error) => {
            eprintln!("sovera JNI media_trash_request unavailable: {error}");
            false
        }
    }
}

fn media_trash_request_impl(uris_csv: &str, trash: bool) -> Result<bool, JniBridgeError> {
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.MediaBridge")?;
        let jni_uris = new_string(env, uris_csv, "allocate media URIs")
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        let args: &[jni::objects::JValueGen<&JObject<'_>>] = &[(&jni_uris).into(), trash.into()];
        let value = match env.call_static_method(
            class,
            "createTrashRequest",
            "(Ljava/lang/String;Z)Z",
            args,
        ) {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.createTrashRequest");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        value.z().map_err(|error| {
            JniBridgeError::Jni(format!("MediaBridge.createTrashRequest result: {error}"))
        })
    })
}

/// Launches the MediaStore permanent-delete consent dialog via
/// `MediaBridge.createDeleteRequest(urisCsv)`.
///
/// Rust&nbsp;&rarr;&nbsp;Java static call following the
/// [`request_media_permissions`] pattern (`MediaStore.createDeleteRequest`,
/// API 30+; on approval the provider deletes the items before the result
/// is delivered). Returns `true` only when launched or posted. The
/// outcome arrives through `nativeOnConsentResult` with kind `"delete"`.
pub fn media_delete_request(uris_csv: &str) -> bool {
    match media_delete_request_impl(uris_csv) {
        Ok(launched) => launched,
        Err(error) => {
            eprintln!("sovera JNI media_delete_request unavailable: {error}");
            false
        }
    }
}

fn media_delete_request_impl(uris_csv: &str) -> Result<bool, JniBridgeError> {
    promote_raw_activity()?;
    let activity = ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or(JniBridgeError::NotAttached)?;
    with_jni_env(|env| {
        let class = load_app_class(env, activity.as_obj(), "com.exapps.sovera.MediaBridge")?;
        let jni_uris = new_string(env, uris_csv, "allocate media URIs")
            .map_err(|error| JniBridgeError::Jni(error.to_string()))?;
        let args: &[jni::objects::JValueGen<&JObject<'_>>] = &[(&jni_uris).into()];
        let value = match env.call_static_method(
            class,
            "createDeleteRequest",
            "(Ljava/lang/String;)Z",
            args,
        ) {
            Ok(value) => value,
            Err(_) => {
                let error = pending_exception(env, "MediaBridge.createDeleteRequest");
                return Err(JniBridgeError::Jni(error.to_string()));
            }
        };
        value.z().map_err(|error| {
            JniBridgeError::Jni(format!("MediaBridge.createDeleteRequest result: {error}"))
        })
    })
}

// ---------------------------------------------------------------------------
// Java -> Rust entry points
// ---------------------------------------------------------------------------

/// Runs one JNI entry's work under `catch_unwind`.
///
/// No Rust unwind may cross the `extern "system"` boundary (that is UB):
/// a panic is caught here, logged, and reported as a defined bridge error
/// instead of unwinding into the JVM — the same discipline the a11y
/// module's `nativeInjectA11y` entry already follows.
fn run_guarded(operation: &str, work: impl FnOnce() -> Result<(), JniBridgeError>) {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log_bridge_error(operation, error),
        Err(_) => log_bridge_error(
            operation,
            JniBridgeError::Jni("panicked; caught at the JNI boundary".into()),
        ),
    }
}

fn native_attach_impl(
    env: *mut jni::sys::JNIEnv,
    activity: JObject<'static>,
) -> Result<(), JniBridgeError> {
    let mut env = env_from_raw(env)?;
    install_java_vm(&mut env, &activity)?;
    if let Some(bridge) = facade() {
        bridge.on_bridge_attached();
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_SoveraBridge_nativeAttach(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    activity: JObject<'static>,
) {
    run_guarded("nativeAttach", || native_attach_impl(env, activity));
}

/// `SoveraBridge.nativeDetach()` — clears cached VM/class/Activity refs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_SoveraBridge_nativeDetach(
    _env: *mut jni::sys::JNIEnv,
    _class: jclass,
) {
    run_guarded("nativeDetach", || {
        detach_java_vm();
        Ok(())
    });
}

/// Boolean-returning sibling of [`run_guarded`]: same `catch_unwind`
/// discipline, but the guarded answer crosses back to Java and a panic (or
/// a missing facade, decided by the caller) reads as `JNI_FALSE` —
/// "not consumed", the safe default that lets the activity finish.
fn run_guarded_bool(operation: &str, work: impl FnOnce() -> bool) -> jboolean {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(true) => JNI_TRUE,
        Ok(false) => JNI_FALSE,
        Err(_) => {
            log_bridge_error(
                operation,
                JniBridgeError::Jni("panicked; caught at the JNI boundary".into()),
            );
            JNI_FALSE
        }
    }
}

/// `SoveraBridge.nativeOnBackPressed() -> boolean`.
///
/// The one synchronous Java → Rust entry point (see
/// [`super::contract::JniFacade::on_back_pressed`]): called on the Android
/// UI thread from the host activity's back callback while dispatch is
/// blocked on the answer. `true` is returned only when the installed
/// facade consumed the press (the mobile `tab_back` chain); no facade, an
/// unhandled press and a panic all read as `false` so Java runs the
/// default chain and the activity finishes — never a guessed `true`.
/// No `JNIEnv` work is needed: the facade answers from plain Rust state.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_SoveraBridge_nativeOnBackPressed(
    _env: *mut jni::sys::JNIEnv,
    _class: jclass,
) -> jboolean {
    run_guarded_bool("nativeOnBackPressed", || {
        facade()
            .map(|bridge| bridge.on_back_pressed())
            .unwrap_or(false)
    })
}

fn read_grant_flags(env: &mut JNIEnv<'_>, array: JObject<'static>) -> Vec<jint> {
    if array.is_null() {
        return Vec::new();
    }
    let array = jni::objects::JIntArray::from(array);
    let length = match env.get_array_length(&array) {
        Ok(length) => length,
        Err(_) => {
            // Every helper here clears before returning: a pending
            // exception on return-to-Java or thread-detach aborts in ART.
            let _ = env.exception_clear();
            return Vec::new();
        }
    };
    let mut values = vec![0i32; length as usize];
    if env.get_int_array_region(&array, 0, &mut values).is_err() {
        let _ = env.exception_clear();
        return Vec::new();
    }
    values
}

fn native_on_saf_result_impl(
    env: *mut jni::sys::JNIEnv,
    request_code: jint,
    result_code: jint,
    uris: JObject<'static>,
    flags: JObject<'static>,
) -> Result<(), JniBridgeError> {
    let request = SafRequestKind::from_request_code(request_code)
        .ok_or_else(|| JniBridgeError::Jni(format!("unknown SAF request code {request_code}")))?;
    let mut env = env_from_raw(env)?;
    if result_code == 0 {
        if let Some(bridge) = facade() {
            bridge.on_saf_result(request, &[]);
        }
        return Ok::<(), JniBridgeError>(());
    }
    let array = JObjectArray::from(uris);
    let values =
        java_strings(&mut env, &array).map_err(|error| JniBridgeError::Jni(error.to_string()))?;
    let grant_flags = read_grant_flags(&mut env, flags);
    if let Some(bridge) = facade() {
        bridge.on_saf_result(request, &values);
        // Typed root-registration seam: `gui/android` maps `SafRoot` to
        // `SafCaps` and calls the SAF backend's register_root/add_root
        // once that API lands (documented in the delivery report).
        for (index, uri) in values.iter().enumerate() {
            let bits = grant_flags.get(index).copied().unwrap_or(0);
            // URI string and grant bitmask are forwarded unchanged; the
            // facade performs `try_saf`/`register_root`/`persist_grant`.
            bridge.on_saf_root(SafRoot {
                uri: uri.clone(),
                request,
                granted_flags: bits,
                writable: bits & SAF_GRANT_WRITE != 0,
                persistable: bits & SAF_GRANT_READ != 0,
                list_tree: request == SafRequestKind::OpenTree,
            });
        }
    }
    Ok(())
}

/// `SafBridge.nativeOnSafResult(int, int, String[], int[])`.
///
/// The `int[]` carries the grant bits actually held for each returned URI,
/// so the Activity Result path can register accurate root capabilities.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_SafBridge_nativeOnSafResult(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    request_code: jint,
    result_code: jint,
    uris: JObject<'static>,
    flags: JObject<'static>,
) {
    run_guarded("nativeOnSafResult", || {
        native_on_saf_result_impl(env, request_code, result_code, uris, flags)
    });
}

fn native_on_saf_permissions_impl(
    env: *mut jni::sys::JNIEnv,
    uris: JObject<'static>,
    flags: JObject<'static>,
) -> Result<(), JniBridgeError> {
    let mut env = env_from_raw(env)?;
    let array = JObjectArray::from(uris);
    let values =
        java_strings(&mut env, &array).map_err(|error| JniBridgeError::Jni(error.to_string()))?;
    // Per-URI grant bits parallel to `values` (WS8 MEDIUM-2): a null,
    // empty or short `int[]` reads back as no bits, which downstream
    // treats conservatively as "unknown" (never as a write claim).
    let grant_flags = read_grant_flags(&mut env, flags);
    if let Some(bridge) = facade() {
        bridge.on_saf_permissions_changed(&values, &grant_flags);
    }
    Ok(())
}

/// `SafBridge.nativeOnSafPermissions(String[], int[])`.
///
/// The `int[]` carries the live READ/WRITE grant bits for each URI in the
/// `String[]` (computed Java-side by `reconcilePermissions` via
/// `grantedFlags`, which probes the URI and its tree ancestor), so restored
/// roots keep their write capability instead of silently losing it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_SafBridge_nativeOnSafPermissions(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    uris: JObject<'static>,
    flags: JObject<'static>,
) {
    run_guarded("nativeOnSafPermissions", || {
        native_on_saf_permissions_impl(env, uris, flags)
    });
}

fn native_on_saf_failure_impl(
    env: *mut jni::sys::JNIEnv,
    request_code: jint,
    message: JString<'static>,
) -> Result<(), JniBridgeError> {
    // Unknown codes are rejected rather than guessed (SAF-2), exactly as
    // on the success path: coercing them to `OpenDocument` misattributed
    // the failure and fed the wrong kind to auto-pick consumption logic.
    let request = SafRequestKind::from_request_code(request_code)
        .ok_or_else(|| JniBridgeError::Jni(format!("unknown SAF request code {request_code}")))?;
    let mut env = env_from_raw(env)?;
    let text =
        java_string(&mut env, message).map_err(|error| JniBridgeError::Jni(error.to_string()))?;
    if let Some(bridge) = facade() {
        bridge.on_saf_failure(request, &text);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_SafBridge_nativeOnSafFailure(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    request_code: jint,
    message: JString<'static>,
) {
    run_guarded("nativeOnSafFailure", || {
        native_on_saf_failure_impl(env, request_code, message)
    });
}

fn native_on_permissions_result_impl(
    env: *mut jni::sys::JNIEnv,
    permissions: JObject<'static>,
    grant_results: JObject<'static>,
) -> Result<(), JniBridgeError> {
    let mut env = env_from_raw(env)?;
    // Null arrays (should not occur — Java always sends arrays, possibly
    // empty for a cancelled dialog) read as "no change", never as a denial
    // of permissions that were not in the request.
    let values = if permissions.is_null() {
        Vec::new()
    } else {
        let array = JObjectArray::from(permissions);
        java_strings(&mut env, &array).map_err(|error| JniBridgeError::Jni(error.to_string()))?
    };
    let grants = read_grant_flags(&mut env, grant_results);
    if let Some(bridge) = facade() {
        bridge.on_permissions_result(&values, &grants);
    }
    Ok(())
}

/// `MediaBridge.nativeOnPermissionsResult(String[], int[])`.
///
/// The `int[]` carries `PackageManager.PERMISSION_GRANTED` (0) /
/// `PERMISSION_DENIED` (-1) per permission name, verbatim from the
/// `RequestMultiplePermissions` callback, so the facade can update its
/// per-collection media-grant cache without re-probing Java.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_MediaBridge_nativeOnPermissionsResult(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    permissions: JObject<'static>,
    grant_results: JObject<'static>,
) {
    run_guarded("nativeOnPermissionsResult", || {
        native_on_permissions_result_impl(env, permissions, grant_results)
    });
}

fn native_on_consent_result_impl(
    env: *mut jni::sys::JNIEnv,
    kind: JString<'static>,
    success: jni::sys::jboolean,
) -> Result<(), JniBridgeError> {
    let mut env = env_from_raw(env)?;
    // A null kind (should not occur — Java always sends one of the three
    // consent kinds from its registered launchers) is dropped rather than
    // guessed at.
    if kind.is_null() {
        return Ok(());
    }
    let text =
        java_string(&mut env, kind).map_err(|error| JniBridgeError::Jni(error.to_string()))?;
    if let Some(bridge) = facade() {
        bridge.on_consent_result(&text, success != 0);
    }
    Ok(())
}

/// `MediaBridge.nativeOnConsentResult(String, boolean)`.
///
/// `kind` is `"trash"` / `"restore"` / `"delete"` (one registered
/// `StartIntentSenderForResult` launcher per kind on the Java side, so
/// process-death restore rebinds the right launcher automatically);
/// `success` is `true` only on `RESULT_OK`, when the consented MediaStore
/// operation has completely finished.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_exapps_sovera_MediaBridge_nativeOnConsentResult(
    env: *mut jni::sys::JNIEnv,
    _class: jclass,
    kind: JString<'static>,
    success: jni::sys::jboolean,
) {
    run_guarded("nativeOnConsentResult", || {
        native_on_consent_result_impl(env, kind, success)
    });
}

/// Last-resort diagnostic. Never logs a URI (docs/m4-security.md SAF-3).
fn log_bridge_error(operation: &str, error: JniBridgeError) {
    eprintln!("sovera JNI {operation}: {error}");
}
