//! The N-API host: how a `.node` addon loads in the pretend Node runtime. Boa is the JS
//! engine and THIS process is the embedding host, so the addon's `napi_*` surface binds
//! against us exactly the way it binds against node.exe — napi-rs resolves the symbols
//! from the host image at `napi_register_module_v1` time (`napi-sys`' `find_node_library`
//! probes the executable first), and this module IS that surface: one `#[no_mangle]`
//! export per N-API function, bridging `napi_value` handles to Boa values.
//!
//! What is implemented here is what a napi-rs 3 module actually touches: registration
//! (`napi_create_function` + `napi_set_named_property`), calls (`napi_get_cb_info`, the
//! value constructors and readers, the property set), errors (the pending-exception
//! model), promises (the async functions settle through `napi_create_promise` /
//! `napi_resolve_deferred`), threadsafe functions — the async completion path, whose
//! calls arrive from the addon's worker threads and are drained on the JS thread
//! (`drain_threadsafe_calls`, hooked into the run loop, woken through the shared
//! condvar) — and async work (`napi_create_async_work` & co., napi-rs's `AsyncTask`
//! seam): `execute` runs on a host-spawned runner thread, `complete` is delivered on
//! the JS thread beside the threadsafe calls (`drain_async_completions`). The rest of
//! the N-API catalogue answers as honest stubs — `napi-sys` tolerates a missing symbol
//! by stubbing it, and a stubbed call returns `napi_generic_failure`, which napi-rs
//! surfaces as an error, never a crash.
//!
//! Every entry except the threadsafe-function call/ref/release trio runs on the JS
//! thread (registration from `require`, callbacks from Boa, the tsfn drain); the trio is
//! called from the addon's own workers and touches only the Send registry and queue.
//! One environment serves every addon, one context lives for the process: the handle
//! arena is a plain grow-only Vec of rooted Boa values.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;

use boa_engine::{
    Context, JsError, JsNativeError, JsObject, JsResult, JsString, JsValue, NativeFunction,
};

/* ---------- the environment, the handle arena ---------- */

struct NapiEnv {
    context: *mut Context,
    handles: Vec<JsValue>,
    pending: Option<JsValue>,
}

// One environment per JS thread — a `napi_env` names one Boa context, and a Boa context
// never leaves its thread. A process hosts one JS thread in `ggs-node`, but a test binary
// runs several runtimes side by side: a process-wide environment bound them all to
// whichever context installed first, and an addon then ran against a foreign (or freed)
// heap. The pointer is a leaked Box so a `napi_env` stays valid for the thread's life;
// `release_thread_env` drops its Boa handles while the context is still alive.
thread_local! {
    static ENV: std::cell::Cell<*mut NapiEnv> = const { std::cell::Cell::new(std::ptr::null_mut()) };
}

impl NapiEnv {
    fn handle(&mut self, value: JsValue) -> *mut c_void {
        self.handles.push(value);
        self.handles.len() as *mut c_void // 1-based, so a napi_value is never null
    }

    /// The arena's current depth: the mark a scope releases back to.
    fn mark(&self) -> usize {
        self.handles.len()
    }

    /// Release every handle created since `mark` — N-API's own lifetime rule: a
    /// `napi_value` lives until its scope closes (a callback's implicit scope, an explicit
    /// handle scope), and what must outlive it is a reference. Scopes nest strictly
    /// (a callback that calls into JS that calls another callback returns first), so a
    /// stack of marks is the whole bookkeeping. Before this the arena only ever grew:
    /// every argument, result and intermediate of every engine call stayed rooted for the
    /// process's life — a long git-graph session's commit-list strings among them — and
    /// no collection could reclaim any of it.
    fn release_to(&mut self, mark: usize) {
        if mark < self.handles.len() {
            self.handles.truncate(mark);
        }
    }
}

/// A scope token as a non-null pointer, and back: the mark the scope releases to.
fn scope_token(mark: usize) -> *mut c_void {
    (mark + 1) as *mut c_void
}

fn scope_mark(token: *mut c_void) -> Option<usize> {
    (token as usize).checked_sub(1)
}

/// This thread's environment, when the `env` the addon passed is it.
unsafe fn env_mut<'a>(env: *mut c_void) -> Option<&'a mut NapiEnv> {
    let raw = ENV.with(|slot| slot.get());
    if raw.is_null() || raw as *mut c_void != env {
        return None;
    }
    Some(&mut *raw)
}

unsafe fn any_env<'a>() -> &'a mut NapiEnv {
    let raw = ENV.with(|slot| slot.get());
    assert!(
        !raw.is_null(),
        "the N-API environment is not created on this thread"
    );
    &mut *raw
}

/// Drop this thread's Boa handles, on the thread, while its context is still alive (the
/// run loop's teardown calls this beside its own state drop). The environment itself stays
/// allocated: an addon may still hold the `napi_env` pointer, and a later call through it
/// must find an empty environment, not freed memory.
pub(crate) fn release_thread_env() {
    let raw = ENV.with(|slot| slot.get());
    if raw.is_null() {
        return;
    }
    unsafe {
        (*raw).handles.clear();
        (*raw).pending = None;
    }
    let owner = std::thread::current().id();
    TSFNS
        .lock()
        .unwrap()
        .iter_mut()
        .filter(|slot| slot.as_ref().is_some_and(|tsfn| tsfn.owner == owner))
        .for_each(|slot| *slot = None);
    // The thread is going away: its functions' Boa values die with its context. The
    // finalizers are skipped — they would call back into an environment being torn down.
    RETIRED.lock().unwrap().retain(|tsfn| tsfn.owner != owner);
}

/// The calling thread's handle-arena depth (0 without an environment) — the run loop takes
/// it before each step so a contained panic can release what the step's abandoned
/// callbacks never did (see [`release_handles_to`]).
pub(crate) fn handle_mark() -> usize {
    let raw = ENV.with(|slot| slot.get());
    if raw.is_null() {
        return 0;
    }
    unsafe { (*raw).mark() }
}

/// Release the calling thread's handles back to `mark`, and drop any pending exception a
/// panicking call left behind — the run loop's cleanup after a contained panic.
pub(crate) fn release_handles_to(mark: usize) {
    let raw = ENV.with(|slot| slot.get());
    if raw.is_null() {
        return;
    }
    unsafe {
        (*raw).release_to(mark);
        (*raw).pending = None;
    }
}

unsafe fn context<'a>() -> &'a mut Context {
    &mut *any_env().context
}

// The value a `napi_value` handle names — every napi_* reader funnels through here.
//
unsafe fn value_of(handle: *mut c_void) -> Option<JsValue> {
    if handle.is_null() {
        return None;
    }
    let index = handle as usize;
    any_env().handles.get(index.checked_sub(1)?).cloned()
}

/* ---------- statuses, the constants the addon's headers expect ---------- */

const NAPI_OK: u32 = 0;
const NAPI_GENERIC_FAILURE: u32 = 1;
const NAPI_INVALID_ARG: u32 = 2;
const NAPI_PENDING_EXCEPTION: u32 = 10;

const NAPI_UNDEFINED: u32 = 0;
const NAPI_NULL: u32 = 1;
const NAPI_BOOLEAN: u32 = 2;
const NAPI_NUMBER: u32 = 3;
const NAPI_STRING: u32 = 4;
const NAPI_SYMBOL: u32 = 5;
const NAPI_OBJECT: u32 = 6;
const NAPI_FUNCTION: u32 = 7;

// `napi_node_version`, spelled so the reader can take every field: three numbers and
// the release string napi-rs turns into a `CStr`.
//
#[repr(C)]
pub struct NodeVersion {
    major: u32,
    minor: u32,
    patch: u32,
    release: *const c_char,
}

// The statics below hand these out across every thread the addon reads them on; the
// pointers name process-lifetime statics.
unsafe impl Sync for NodeVersion {}

// `napi_extended_error_info`: an honest empty answer (no extended info), never a null
// dereference on an error path that reads it.
//
#[repr(C)]
pub struct ExtendedErrorInfo {
    error_message: *const c_char,
    engine_reserved: *mut c_void,
    engine_error_code: u32,
    error_code: u32,
}

unsafe impl Sync for ExtendedErrorInfo {}

macro_rules! ok_or_pending {
    ($env:expr, $work:expr) => {
        // The closure gives the block's `?` operators a Result to unwrap into; a failure
        // becomes the pending exception, the answer N-API expects.
        match (|| -> Result<u32, JsError> { Ok($work) })() {
            Ok(out) => out,
            Err(error) => {
                let value = error_to_value(error);
                if let Some(env) = env_mut($env) {
                    env.pending = Some(value);
                }
                return NAPI_PENDING_EXCEPTION;
            }
        }
    };
}

unsafe fn error_to_value(error: JsError) -> JsValue {
    error.to_opaque(context())
}

/* ---------- registration: the host's entry into the addon ---------- */

// Create (or rebind) this thread's environment to the thread's Boa context. Called on the
// JS thread at bootstrap, before an addon's registration, and by the tsfn drain.
pub(crate) fn install(context: *mut Context) {
    ENV.with(|slot| {
        let raw = slot.get();
        if raw.is_null() {
            slot.set(Box::into_raw(Box::new(NapiEnv {
                context,
                handles: Vec::new(),
                pending: None,
            })));
        } else {
            unsafe { (*raw).context = context };
        }
    });
}

type RegisterFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;

// Load the addon and run its `napi_register_module_v1` — the same handshake node.exe
// performs. The exports object the registration builds is the module `require` returns.
//
pub(crate) fn load_and_register(
    library: &libloading::Library,
    context: &mut Context,
) -> Result<JsObject, String> {
    install(context as *mut Context);
    let register: libloading::Symbol<RegisterFn> = unsafe {
        library
            .get(b"napi_register_module_v1\0")
            .map_err(|_| "carries no napi_register_module_v1: not a Node-API addon".to_owned())?
    };
    let env = unsafe { any_env() as *mut NapiEnv as *mut c_void };
    let mark = unsafe { any_env().mark() };
    let exports = JsObject::with_object_proto(context.intrinsics());
    let exports_handle = unsafe { any_env().handle(exports.clone().into()) };
    let returned = unsafe { register(env, exports_handle) };
    let module = if returned.is_null() {
        Ok(exports)
    } else {
        match unsafe { value_of(returned) } {
            Some(value) => value
                .as_object()
                .ok_or("the addon's registration did not answer an object"),
            None => Ok(exports),
        }
    };
    // The registration ran in its own scope (Node opens one around it too): whatever it
    // built is reachable from the module object now, not from the arena.
    unsafe { any_env().release_to(mark) };
    let module = module?;
    // A failed registration leaves a pending exception: surface it as the load error, the
    // way a throw during require surfaces in Node.
    if let Some(pending) = unsafe { any_env().pending.take() } {
        return Err(format!(
            "the addon's registration threw: {}",
            pending.display()
        ));
    }
    Ok(module)
}

/* ---------- the callbacks the addon registers: the Boa side ---------- */

struct Callback {
    function: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void,
    data: *mut c_void,
}

struct CallbackInfo {
    this: *mut c_void,
    argv: Vec<*mut c_void>,
    data: *mut c_void,
}

unsafe impl Send for Callback {}
unsafe impl Send for CallbackInfo {}

// One addon callback as a Boa native function: the `napi_callback_info` is built per
// call, the addon runs, and a pending exception crosses back as the call's error — the
// whole N-API control-flow model in one closure.
//
unsafe fn callback_trampoline(
    callback: &Callback,
    this: &JsValue,
    args: &[JsValue],
    // The context Boa hands the native is the environment's own single context; the
    // bridge reaches it through the environment, which also serves the calls the addon
    // makes from outside a callback (the registration, the tsfn drain).
    _context: &mut Context,
) -> JsResult<JsValue> {
    let env = any_env() as *mut NapiEnv as *mut c_void;
    // The callback's implicit handle scope: everything it creates is released when it
    // returns, after its answer has been read out of the arena.
    let mark = any_env().mark();
    let this_handle = any_env().handle(this.clone());
    let mut argv = Vec::with_capacity(args.len());
    for argument in args {
        argv.push(any_env().handle(argument.clone()));
    }
    let info = CallbackInfo {
        this: this_handle,
        argv,
        data: callback.data,
    };
    let result = (callback.function)(env, &info as *const CallbackInfo as *mut c_void);
    let outcome = if let Some(pending) = any_env().pending.take() {
        Err(JsError::from_opaque(pending))
    } else if result.is_null() {
        Ok(JsValue::undefined())
    } else {
        value_of(result).ok_or_else(|| {
            JsError::from_native(
                JsNativeError::error()
                    .with_message("the addon answered an invalid napi_value".to_owned()),
            )
        })
    };
    any_env().release_to(mark);
    outcome
}

/* ---------- threadsafe functions: async completion across threads ---------- */

struct Tsfn {
    /// The JS callback the calls deliver to (rooted; the drain runs on the JS thread).
    js_callback: JsValue,
    maybe_call_to_js:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void)>,
    context: *mut c_void,
    refs: AtomicUsize,
    /// The JS thread that created the function: only its drain delivers the calls (its
    /// context owns `js_callback`), and only it drops the function's Boa values.
    owner: ThreadId,
    /// That thread's run-loop wake, so a worker's call does not wait out an idle tick.
    wake: Option<Wake>,
    /// The addon's `thread_finalize_cb` and its data, run on the owner thread once the
    /// function is retired — where napi-rs frees what it attached to the function.
    finalize: Option<(TsfnFinalizer, SendPtr)>,
}

unsafe impl Send for Tsfn {}

type Wake = Arc<(Mutex<bool>, Condvar)>;

static TSFNS: Mutex<Vec<Option<Tsfn>>> = Mutex::new(Vec::new());
/// Functions retired by their last release, awaiting their owner thread's drain: the
/// release may run on an addon worker, where dropping a Boa value is unsound.
static RETIRED: Mutex<Vec<Tsfn>> = Mutex::new(Vec::new());

/// A raw addon pointer crossing threads: the pointer is opaque to this side (the addon
/// owns what it names), so the wrapper carries only Send.
#[derive(Clone, Copy)]
struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}

static TSFN_QUEUE: Mutex<Vec<(usize, SendPtr)>> = Mutex::new(Vec::new());

thread_local! {
    static THREAD_WAKE: std::cell::RefCell<Option<Wake>> = const { std::cell::RefCell::new(None) };
}

/// The calling JS thread's run-loop wake handle — set once at the loop's start, captured
/// by every threadsafe function the thread creates.
pub(crate) fn set_wake(wake: Wake) {
    THREAD_WAKE.with(|slot| *slot.borrow_mut() = Some(wake));
}

fn wake(wake: &Wake) {
    let (flag, condvar) = &**wake;
    let mut guard = flag.lock().unwrap();
    *guard = true;
    condvar.notify_all();
}

/// Deliver this thread's queued threadsafe calls, on the JS thread — the run loop calls
/// this between its jobs and timers, and a request blocked on a pending promise calls it
/// while it waits. Each delivery runs the addon's `maybe_call_to_js` converter (which
/// resolves or rejects the deferred the async call owns). Calls of functions another JS
/// thread owns stay queued for that thread.
pub(crate) fn drain_threadsafe_calls(context: &mut Context) {
    let owner = std::thread::current().id();
    // Functions retired since the last drain are finalized and die here, on their own
    // thread.
    let retired: Vec<Tsfn> = {
        let mut retired = RETIRED.lock().unwrap();
        let (mine, others) = std::mem::take(&mut *retired)
            .into_iter()
            .partition(|tsfn| tsfn.owner == owner);
        *retired = others;
        mine
    };
    if !retired.is_empty() {
        install(context as *mut Context);
        let env = unsafe { any_env() as *mut NapiEnv as *mut c_void };
        let mark = unsafe { any_env().mark() };
        for tsfn in &retired {
            if let Some((finalize, data)) = tsfn.finalize {
                unsafe { finalize(env, data.0, tsfn.context) };
            }
        }
        unsafe { any_env().release_to(mark) };
        drop(retired);
    }
    let batch: Vec<(usize, SendPtr)> = {
        let functions = TSFNS.lock().unwrap();
        let mut queue = TSFN_QUEUE.lock().unwrap();
        let (mine, others) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|(id, _)| match functions.get(*id) {
                Some(Some(tsfn)) => tsfn.owner == owner,
                // A call to a retired function is nobody's: drop it with the batch.
                _ => true,
            });
        *queue = others;
        mine
    };
    if batch.is_empty() {
        return;
    }
    install(context as *mut Context);
    for (id, data) in batch {
        // Copy the delivery's parts out and drop the registry lock BEFORE the converter
        // runs: napi-rs's `call_js_cb` re-enters the registry (it releases the function,
        // reads its context), and a std Mutex held across that re-entry deadlocks the JS
        // thread — the promise never settles.
        let delivery = {
            let functions = TSFNS.lock().unwrap();
            match functions.get(id) {
                Some(Some(tsfn)) => Some((
                    tsfn.maybe_call_to_js,
                    tsfn.js_callback.clone(),
                    tsfn.context,
                )),
                _ => None,
            }
        };
        let Some((converter, callback, tsfn_context)) = delivery else {
            continue;
        };
        let env = unsafe { any_env() as *mut NapiEnv as *mut c_void };
        // Each delivery is its own scope, as each `call_js_cb` is in Node.
        let mark = unsafe { any_env().mark() };
        match converter {
            Some(converter) => {
                let callback_handle = unsafe { any_env().handle(callback) };
                unsafe { converter(env, callback_handle, tsfn_context, data.0) };
            }
            // No converter: Node calls the JS function with no arguments.
            None => {
                if let Some(function) = callback.as_object() {
                    let _ = function.call(&JsValue::undefined(), &[], context);
                }
            }
        }
        unsafe { any_env().release_to(mark) };
        // A pending exception the delivery raised has nowhere to go (Node reports it as
        // uncaught); clear it so the next delivery's API calls do not see it.
        if let Some(pending) = unsafe { any_env().pending.take() } {
            eprintln!(
                "[ggs-node] a threadsafe-function delivery threw: {}",
                pending.display()
            );
        }
    }
}

/* ---------- the N-API surface ---------- */

fn utf8_or_latin1(ptr: *const c_char, length: isize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if length == -1 {
            Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
        } else {
            // `.cast`, not `as`: c_char is u8 on arm64/riscv Linux and i8 elsewhere, so an
            // `as *const u8` is a real conversion on one target and a clippy-fatal no-op
            // on the other (the aarch64-linux clippy run of 2026-09-29).
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), length as usize);
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

// Every export is `extern "C"`, and a Rust panic may not unwind across that boundary: the
// runtime turns it into an abort (0xC0000409 on Windows) — the whole backend gone over one
// failed call. A panic here is rarely the host's own: `napi_call_function` runs the
// package's JS, and a Boa compiler edge panicking inside that call would unwind straight
// through the addon's frames. The body runs under `catch_unwind`, and a panic answers
// `napi_generic_failure`, which napi-rs surfaces as a thrown error at the call site.
macro_rules! napi_fn {
    ($(#[$doc:meta])* $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty $body:block) => {
        $(#[$doc])*
        #[no_mangle]
        pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> $ret { $body })) {
                Ok(status) => status,
                Err(payload) => {
                    eprintln!(
                        "[ggs-node] {} panicked: {}; the call fails instead of the backend",
                        stringify!($name),
                        crate::panic_message(payload.as_ref()),
                    );
                    NAPI_GENERIC_FAILURE
                }
            }
        }
    };
}

napi_fn!(napi_get_version(_env: *mut c_void, result: *mut u32) -> u32 {
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = 10;
    NAPI_OK
});

napi_fn!(napi_get_node_version(_env: *mut c_void, result: *mut *const NodeVersion) -> u32 {
    // The whole `napi_node_version` shape: napi-rs's detection reads (major, minor,
    // patch) and dereferences `release` — a three-word answer segfaults its reader.
    static VERSION: NodeVersion = NodeVersion {
        major: 24,
        minor: 0,
        patch: 0,
        release: c"ggs-node".as_ptr(),
    };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = &VERSION;
    NAPI_OK
});

napi_fn!(napi_get_last_error_info(_env: *mut c_void, result: *mut *const ExtendedErrorInfo) -> u32 {
    static EMPTY: ExtendedErrorInfo = ExtendedErrorInfo {
        error_message: c"no extended error information".as_ptr(),
        engine_reserved: std::ptr::null_mut(),
        engine_error_code: 0,
        error_code: 0,
    };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = &EMPTY;
    NAPI_OK
});

/* ----- the value constructors and readers ----- */

napi_fn!(napi_get_undefined(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let value = JsValue::undefined();
    *result = any_env().handle(value);
    NAPI_OK
});

napi_fn!(napi_get_null(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = any_env().handle(JsValue::null());
    NAPI_OK
});

napi_fn!(napi_get_global(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let global = context().global_object().clone();
    *result = any_env().handle(global.into());
    NAPI_OK
});

napi_fn!(napi_get_boolean(env: *mut c_void, truthy: bool, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = any_env().handle(JsValue::from(truthy));
    NAPI_OK
});

napi_fn!(napi_create_object(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let object = JsObject::with_object_proto(context().intrinsics());
    *result = any_env().handle(object.into());
    NAPI_OK
});

napi_fn!(napi_create_array(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let array = boa_engine::object::builtins::JsArray::new(context());
    *result = any_env().handle(array.into());
    NAPI_OK
});

napi_fn!(napi_create_array_with_length(env: *mut c_void, length: usize, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let array = boa_engine::object::builtins::JsArray::new(context());
    array
        .set(crate::key("length"), JsValue::from(length as u32), false, context())
        .ok();
    *result = any_env().handle(array.into());
    NAPI_OK
});

napi_fn!(napi_create_double(env: *mut c_void, value: f64, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = any_env().handle(JsValue::from(value));
    NAPI_OK
});

napi_fn!(napi_create_int32(env: *mut c_void, value: i32, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = any_env().handle(JsValue::from(value));
    NAPI_OK
});

napi_fn!(napi_create_uint32(env: *mut c_void, value: u32, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = any_env().handle(JsValue::from(value));
    NAPI_OK
});

napi_fn!(napi_create_int64(env: *mut c_void, value: i64, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = any_env().handle(JsValue::from(value as f64));
    NAPI_OK
});

napi_fn!(napi_create_string_utf8(env: *mut c_void, text: *const c_char, length: isize, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let Some(text) = utf8_or_latin1(text, length) else { return NAPI_INVALID_ARG };
    *result = any_env().handle(crate::text(text));
    NAPI_OK
});

napi_fn!(napi_create_string_latin1(env: *mut c_void, text: *const c_char, length: isize, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() || text.is_null() { return NAPI_INVALID_ARG; }
    let decoded: String = unsafe {
        let bytes = if length == -1 {
            CStr::from_ptr(text).to_bytes()
        } else {
            std::slice::from_raw_parts(text.cast::<u8>(), length as usize)
        };
        // ISO-8859-1 maps each byte 0x00..=0xFF directly to its Unicode scalar value.
        bytes.iter().map(|&b| b as char).collect()
    };
    *result = any_env().handle(crate::text(decoded));
    NAPI_OK
});

napi_fn!(napi_create_string_utf16(env: *mut c_void, text: *const u16, length: isize, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let length = if length == -1 {
        let mut count = 0;
        unsafe {
            while *text.add(count) != 0 {
                count += 1;
            }
        }
        count
    } else {
        length as usize
    };
    let units = unsafe { std::slice::from_raw_parts(text, length) };
    let text = String::from_utf16_lossy(units);
    *result = any_env().handle(crate::text(text));
    NAPI_OK
});

napi_fn!(napi_typeof(env: *mut c_void, value: *mut c_void, result: *mut u32) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let kind = if value.is_undefined() {
        NAPI_UNDEFINED
    } else if value.is_null() {
        NAPI_NULL
    } else if value.is_boolean() {
        NAPI_BOOLEAN
    } else if value.is_number() {
        NAPI_NUMBER
    } else if value.is_string() {
        NAPI_STRING
    } else if value.is_symbol() {
        NAPI_SYMBOL
    } else if value.is_object() {
        if value.as_object().is_some_and(|object| object.is_callable()) {
            NAPI_FUNCTION
        } else {
            NAPI_OBJECT
        }
    } else {
        NAPI_OBJECT
    };
    *result = kind;
    NAPI_OK
});

napi_fn!(napi_coerce_to_bool(env: *mut c_void, value: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let truthy = value.to_boolean();
    *result = any_env().handle(JsValue::from(truthy));
    NAPI_OK
});

napi_fn!(napi_coerce_to_number(env: *mut c_void, value: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let number = value.to_number(context())?;
        *result = any_env().handle(JsValue::from(number));
        NAPI_OK
    })
});

napi_fn!(napi_coerce_to_string(env: *mut c_void, value: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let text = value.to_string(context())?;
        *result = any_env().handle(JsValue::from(text));
        NAPI_OK
    })
});

napi_fn!(napi_get_value_bool(env: *mut c_void, value: *mut c_void, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let Some(truthy) = value.as_boolean() else { return NAPI_INVALID_ARG };
    if !result.is_null() { *result = truthy; }
    NAPI_OK
});

napi_fn!(napi_get_value_double(env: *mut c_void, value: *mut c_void, result: *mut f64) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let Some(number) = value.as_number() else { return NAPI_INVALID_ARG };
    if !result.is_null() { *result = number; }
    NAPI_OK
});

napi_fn!(napi_get_value_int32(env: *mut c_void, value: *mut c_void, result: *mut i32) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let Some(number) = value.as_number() else { return NAPI_INVALID_ARG };
    if !result.is_null() { *result = number as i32; }
    NAPI_OK
});

napi_fn!(napi_get_value_uint32(env: *mut c_void, value: *mut c_void, result: *mut u32) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let Some(number) = value.as_number() else { return NAPI_INVALID_ARG };
    if !result.is_null() { *result = number as u32; }
    NAPI_OK
});

napi_fn!(napi_get_value_int64(env: *mut c_void, value: *mut c_void, result: *mut i64) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let Some(number) = value.as_number() else { return NAPI_INVALID_ARG };
    if !result.is_null() { *result = number as i64; }
    NAPI_OK
});

// The two-call string read: a null buffer asks for the size (in UTF-16 units + the NUL),
// a buffer copies into it. Latin1 shares the shape with its own table.
//
unsafe fn read_value_string(
    env: *mut c_void,
    value: *mut c_void,
    buffer: *mut c_char,
    buffer_size: isize,
    written: *mut usize,
    utf16_units: bool,
) -> u32 {
    let Some(_) = env_mut(env) else {
        return NAPI_INVALID_ARG;
    };
    let Some(value) = value_of(value) else {
        return NAPI_INVALID_ARG;
    };
    ok_or_pending!(env, {
        let text = value.to_string(context())?.to_std_string_escaped();
        if buffer.is_null() {
            let length = if utf16_units {
                text.encode_utf16().count()
            } else {
                text.len()
            };
            if !written.is_null() {
                *written = length;
            }
            return Ok(NAPI_OK);
        }
        let size = buffer_size.max(0) as usize;
        // A zero-size buffer has no room even for the terminator: Node writes nothing.
        // Writing the NUL anyway put a byte past the addon's buffer.
        if size == 0 {
            if !written.is_null() {
                *written = 0;
            }
            return Ok(NAPI_OK);
        }
        let capacity = size - 1;
        if utf16_units {
            let target = buffer as *mut u16;
            let mut copied = 0usize;
            for unit in text.encode_utf16().take(capacity) {
                *target.add(copied) = unit;
                copied += 1;
            }
            *target.add(copied) = 0;
            if !written.is_null() {
                *written = copied;
            }
        } else {
            let bytes = text.as_bytes();
            let copied = bytes.len().min(capacity);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast::<u8>(), copied);
            *buffer.add(copied) = 0;
            if !written.is_null() {
                *written = copied;
            }
        }
        NAPI_OK
    })
}

napi_fn!(napi_get_value_string_utf8(env: *mut c_void, value: *mut c_void, buffer: *mut c_char, buffer_size: isize, written: *mut usize) -> u32 {
    read_value_string(env, value, buffer, buffer_size, written, false)
});

napi_fn!(napi_get_value_string_latin1(env: *mut c_void, value: *mut c_void, buffer: *mut c_char, buffer_size: isize, written: *mut usize) -> u32 {
    read_value_string(env, value, buffer, buffer_size, written, false)
});

napi_fn!(napi_get_value_string_utf16(env: *mut c_void, value: *mut c_void, buffer: *mut c_char, buffer_size: isize, written: *mut usize) -> u32 {
    read_value_string(env, value, buffer, buffer_size, written, true)
});

/* ----- properties ----- */

unsafe fn object_of(handle: *mut c_void) -> Option<JsObject> {
    value_of(handle)?.as_object()
}

napi_fn!(napi_set_named_property(env: *mut c_void, object: *mut c_void, name: *const c_char, value: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(name) = utf8_or_latin1(name, -1) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        target.set(crate::key(&name), value, false, context())?;
        NAPI_OK
    })
});

napi_fn!(napi_get_named_property(env: *mut c_void, object: *mut c_void, name: *const c_char, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(name) = utf8_or_latin1(name, -1) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let value = target.get(crate::key(&name), context())?;
        *result = any_env().handle(value);
        NAPI_OK
    })
});

napi_fn!(napi_has_named_property(env: *mut c_void, object: *mut c_void, name: *const c_char, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(name) = utf8_or_latin1(name, -1) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let present = target.has_property(crate::key(&name), context())?;
        if !result.is_null() { *result = present; }
        NAPI_OK
    })
});

napi_fn!(napi_set_property(env: *mut c_void, object: *mut c_void, key: *mut c_void, value: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(key) = value_of(key) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let property = key.to_property_key(context())?;
        target.set(property, value, false, context())?;
        NAPI_OK
    })
});

napi_fn!(napi_get_property(env: *mut c_void, object: *mut c_void, key: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(key) = value_of(key) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let property = key.to_property_key(context())?;
        let value = target.get(property, context())?;
        *result = any_env().handle(value);
        NAPI_OK
    })
});

napi_fn!(napi_has_property(env: *mut c_void, object: *mut c_void, key: *mut c_void, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(key) = value_of(key) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let property = key.to_property_key(context())?;
        let present = target.has_property(property, context())?;
        if !result.is_null() { *result = present; }
        NAPI_OK
    })
});

napi_fn!(napi_has_own_property(env: *mut c_void, object: *mut c_void, key: *mut c_void, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(key) = value_of(key) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let property = key.to_property_key(context())?;
        let present = target.has_own_property(property, context())?;
        if !result.is_null() { *result = present; }
        NAPI_OK
    })
});

napi_fn!(napi_delete_property(env: *mut c_void, object: *mut c_void, key: *mut c_void, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(key) = value_of(key) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let property = key.to_property_key(context())?;
        target.delete_property_or_throw(property, context())?;
        if !result.is_null() { *result = true; }
        NAPI_OK
    })
});

napi_fn!(napi_get_property_names(env: *mut c_void, object: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let keys: Vec<JsValue> = target
            .own_property_keys(context())?
            .into_iter()
            .map(JsValue::from)
            .collect();
        let array = boa_engine::object::builtins::JsArray::from_iter(keys, context());
        *result = any_env().handle(array.into());
        NAPI_OK
    })
});

napi_fn!(napi_get_array_length(env: *mut c_void, array: *mut c_void, result: *mut u32) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(array) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let length = target.get(crate::key("length"), context())?;
        if !result.is_null() { *result = length.as_number().unwrap_or(0.0) as u32; }
        NAPI_OK
    })
});

napi_fn!(napi_set_element(env: *mut c_void, object: *mut c_void, index: u32, value: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        target.set(index, value, false, context())?;
        NAPI_OK
    })
});

napi_fn!(napi_get_element(env: *mut c_void, object: *mut c_void, index: u32, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let value = target.get(index, context())?;
        *result = any_env().handle(value);
        NAPI_OK
    })
});

napi_fn!(napi_has_element(env: *mut c_void, object: *mut c_void, index: u32, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let present = target.has_property(index, context())?;
        if !result.is_null() { *result = present; }
        NAPI_OK
    })
});

napi_fn!(napi_delete_element(env: *mut c_void, object: *mut c_void, index: u32, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let key = JsValue::from(index).to_property_key(context())?;
        target.delete_property_or_throw(key, context())?;
        if !result.is_null() { *result = true; }
        NAPI_OK
    })
});

napi_fn!(napi_get_prototype(env: *mut c_void, object: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let prototype = target
        .prototype()
        .map(JsValue::from)
        .unwrap_or_else(JsValue::null);
    *result = any_env().handle(prototype);
    NAPI_OK
});

napi_fn!(napi_instanceof(env: *mut c_void, object: *mut c_void, constructor: *mut c_void, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(object) else { return NAPI_INVALID_ARG };
    let Some(construct) = value_of(constructor) else { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let truthy = value.instance_of(&construct, context())?;
        if !result.is_null() { *result = truthy; }
        NAPI_OK
    })
});

napi_fn!(napi_strict_equals(_env: *mut c_void, left: *mut c_void, right: *mut c_void, result: *mut bool) -> u32 {
    let (Some(left), Some(right)) = (value_of(left), value_of(right)) else {
        return NAPI_INVALID_ARG;
    };
    if !result.is_null() { *result = left.strict_equals(&right); }
    NAPI_OK
});

/* ----- functions, calls, the callback info ----- */

type NapiCallback = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;

// One addon callback as a Boa function object — shared by `napi_create_function` and
// the method/accessor slots of `napi_define_properties`.
//
unsafe fn bridged_function(name: &str, callback: NapiCallback, data: *mut c_void) -> JsObject {
    let captured = Callback {
        function: callback,
        data,
    };
    let native = NativeFunction::from_closure(
        move |this: &JsValue, args: &[JsValue], context: &mut Context| {
            callback_trampoline(&captured, this, args, context)
        },
    );
    JsObject::from(
        boa_engine::object::FunctionObjectBuilder::new(context().realm(), native)
            .name(JsString::from(name))
            .build(),
    )
}

napi_fn!(napi_create_function(env: *mut c_void, name: *const c_char, _length: isize, callback: Option<NapiCallback>, data: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let Some(callback) = callback else { return NAPI_INVALID_ARG };
    let name = utf8_or_latin1(name, -1).unwrap_or_default();
    let function = bridged_function(&name, callback, data);
    *result = any_env().handle(function.into());
    NAPI_OK
});

// `napi_property_descriptor`, laid out as the addon's headers define it.
//
#[repr(C)]
pub struct PropertyDescriptor {
    utf8name: *const c_char,
    name: *mut c_void,
    method: Option<NapiCallback>,
    getter: Option<NapiCallback>,
    setter: Option<NapiCallback>,
    value: *mut c_void,
    attributes: i32,
    data: *mut c_void,
}

const NAPI_WRITABLE: i32 = 1;
const NAPI_ENUMERABLE: i32 = 2;
const NAPI_CONFIGURABLE: i32 = 4;

napi_fn!(napi_define_properties(env: *mut c_void, object: *mut c_void, count: usize, properties: *const PropertyDescriptor) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(target) = object_of(object) else { return NAPI_INVALID_ARG };
    if count > 0 && properties.is_null() { return NAPI_INVALID_ARG };
    let properties = if count == 0 { &[][..] } else { std::slice::from_raw_parts(properties, count) };
    ok_or_pending!(env, {
        for property in properties {
            let (key, name) = if !property.utf8name.is_null() {
                let name = utf8_or_latin1(property.utf8name, -1).unwrap_or_default();
                (crate::key(&name), name)
            } else {
                let Some(key) = value_of(property.name) else { return Ok(NAPI_INVALID_ARG) };
                let name = key.to_string(context())?.to_std_string_escaped();
                (key.to_property_key(context())?, name)
            };
            let enumerable = property.attributes & NAPI_ENUMERABLE != 0;
            let configurable = property.attributes & NAPI_CONFIGURABLE != 0;
            let mut descriptor = boa_engine::property::PropertyDescriptor::builder()
                .enumerable(enumerable)
                .configurable(configurable);
            if property.getter.is_some() || property.setter.is_some() {
                // An accessor pair: N-API ignores `writable` for accessors.
                if let Some(getter) = property.getter {
                    descriptor = descriptor.get(bridged_function(&name, getter, property.data));
                }
                if let Some(setter) = property.setter {
                    descriptor = descriptor.set(bridged_function(&name, setter, property.data));
                }
            } else {
                let value = match property.method {
                    Some(method) => bridged_function(&name, method, property.data).into(),
                    None => value_of(property.value).unwrap_or_else(JsValue::undefined),
                };
                descriptor = descriptor
                    .value(value)
                    .writable(property.attributes & NAPI_WRITABLE != 0);
            }
            target.define_property_or_throw(key, descriptor.build(), context())?;
        }
        NAPI_OK
    })
});

napi_fn!(napi_get_cb_info(env: *mut c_void, info: *mut c_void, argc: *mut usize, argv: *mut *mut c_void, this_arg: *mut *mut c_void, data: *mut *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(info) = (info as *const CallbackInfo).as_ref() else { return NAPI_INVALID_ARG };
    let provided = if argc.is_null() { 0 } else { *argc };
    if !argv.is_null() {
        // Node fills EVERY slot of the caller's buffer: v8's FunctionCallbackInfo[i]
        // answers `undefined` past the argument count, and Node hands that to the addon.
        // napi-rs 3 reads its declared arguments unconditionally (`cb.get_arg(i)`), so a
        // call that omits a trailing `Option<T>` must still read `undefined` there, never
        // the buffer's null placeholder — the 1.1.0 engine's `request(repo, json, id?)`
        // hit exactly that.
        let undefined = slot.handle(JsValue::undefined());
        for at in 0..provided {
            *argv.add(at) = match info.argv.get(at) {
                Some(handle) => *handle,
                None => undefined,
            };
        }
    }
    if !argc.is_null() {
        *argc = info.argv.len();
    }
    if !this_arg.is_null() {
        *this_arg = info.this;
    }
    if !data.is_null() {
        *data = info.data;
    }
    NAPI_OK
});

napi_fn!(napi_call_function(env: *mut c_void, receiver: *mut c_void, function: *mut c_void, argc: usize, argv: *mut *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(function) = object_of(function) else { return NAPI_INVALID_ARG };
    let Some(receiver) = value_of(receiver) else { return NAPI_INVALID_ARG };
    if argc > 0 && argv.is_null() { return NAPI_INVALID_ARG };
    let mut arguments = Vec::with_capacity(argc);
    for at in 0..argc {
        arguments.push(value_of(*argv.add(at)).unwrap_or_else(JsValue::undefined));
    }
    ok_or_pending!(env, {
        let answer = function.call(&receiver, &arguments, context())?;
        if !result.is_null() {
            *result = any_env().handle(answer);
        }
        NAPI_OK
    })
});

napi_fn!(napi_new_instance(env: *mut c_void, constructor: *mut c_void, argc: usize, argv: *mut *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(constructor) = object_of(constructor) else { return NAPI_INVALID_ARG };
    if argc > 0 && argv.is_null() { return NAPI_INVALID_ARG };
    let mut arguments = Vec::with_capacity(argc);
    for at in 0..argc {
        arguments.push(value_of(*argv.add(at)).unwrap_or_else(JsValue::undefined));
    }
    ok_or_pending!(env, {
        let answer = constructor.construct(&arguments, None, context())?;
        if !result.is_null() {
            *result = any_env().handle(JsValue::from(answer));
        }
        NAPI_OK
    })
});

napi_fn!(napi_get_new_target(_env: *mut c_void, _info: *mut c_void, result: *mut *mut c_void) -> u32 {
    // The trampoline serves plain functions, never class constructors: no new.target.
    if !result.is_null() { *result = std::ptr::null_mut(); }
    NAPI_OK
});

/* ----- exceptions ----- */

unsafe fn throw_message(env: *mut c_void, message: Option<String>, kind: &str) -> u32 {
    let Some(slot) = env_mut(env) else {
        return NAPI_INVALID_ARG;
    };
    let message = message.unwrap_or_else(|| "an addon error".to_owned());
    let native = match kind {
        "TypeError" => JsNativeError::typ(),
        "RangeError" => JsNativeError::range(),
        _ => JsNativeError::error(),
    }
    .with_message(message);
    let value = JsValue::from(native.to_opaque(context()));
    slot.pending = Some(value);
    NAPI_OK
}

napi_fn!(napi_throw_error(env: *mut c_void, _code: *const c_char, message: *const c_char) -> u32 {
    throw_message(env, utf8_or_latin1(message, -1), "Error")
});

napi_fn!(napi_throw_type_error(env: *mut c_void, _code: *const c_char, message: *const c_char) -> u32 {
    throw_message(env, utf8_or_latin1(message, -1), "TypeError")
});

napi_fn!(napi_throw_range_error(env: *mut c_void, _code: *const c_char, message: *const c_char) -> u32 {
    throw_message(env, utf8_or_latin1(message, -1), "RangeError")
});

napi_fn!(napi_create_error(env: *mut c_void, _code: *mut c_void, message: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let text = value_of(message)
        .and_then(|value| value.as_string().map(|text| text.to_std_string_escaped()))
        .unwrap_or_default();
    let error = JsValue::from(JsNativeError::error().with_message(text).to_opaque(context()));
    *result = any_env().handle(error);
    NAPI_OK
});

napi_fn!(napi_create_type_error(env: *mut c_void, _code: *mut c_void, message: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let text = value_of(message)
        .and_then(|value| value.as_string().map(|text| text.to_std_string_escaped()))
        .unwrap_or_default();
    let error = JsValue::from(JsNativeError::typ().with_message(text).to_opaque(context()));
    *result = any_env().handle(error);
    NAPI_OK
});

napi_fn!(napi_create_range_error(env: *mut c_void, _code: *mut c_void, message: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let text = value_of(message)
        .and_then(|value| value.as_string().map(|text| text.to_std_string_escaped()))
        .unwrap_or_default();
    let error = JsValue::from(JsNativeError::range().with_message(text).to_opaque(context()));
    *result = any_env().handle(error);
    NAPI_OK
});

napi_fn!(napi_throw(env: *mut c_void, error: *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(error) else { return NAPI_INVALID_ARG };
    slot.pending = Some(value);
    NAPI_OK
});

napi_fn!(napi_is_exception_pending(env: *mut c_void, result: *mut bool) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    if !result.is_null() {
        *result = slot.pending.is_some();
    }
    NAPI_OK
});

napi_fn!(napi_get_and_clear_last_exception(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let pending = slot.pending.take().unwrap_or_else(JsValue::undefined);
    *result = any_env().handle(pending);
    NAPI_OK
});

napi_fn!(napi_is_error(_env: *mut c_void, value: *mut c_void, result: *mut bool) -> u32 {
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    let truthy = value
        .as_object()
        .and_then(|object| {
            let name = object.get(crate::key("name"), context()).ok()?;
            name.as_string().map(|text| text.to_std_string_escaped())
        })
        .is_some_and(|name| name.ends_with("Error"));
    if !result.is_null() { *result = truthy; }
    NAPI_OK
});

/* ----- promises: the async functions' settlement ----- */

struct Deferred {
    resolve: JsObject,
    reject: JsObject,
}

napi_fn!(napi_create_promise(env: *mut c_void, deferred: *mut *mut c_void, promise: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if deferred.is_null() || promise.is_null() { return NAPI_INVALID_ARG };
    ok_or_pending!(env, {
        let mut settle: Option<(JsObject, JsObject)> = None;
        let made = boa_engine::object::builtins::JsPromise::new(
            |resolvers: &boa_engine::builtins::promise::ResolvingFunctions, _context| {
                settle = Some((
                    resolvers.resolve.clone().into(),
                    resolvers.reject.clone().into(),
                ));
                Ok(JsValue::undefined())
            },
            context(),
        );
        let Some((resolve, reject)) = settle else {
            return Err(JsError::from_native(
                JsNativeError::error().with_message("the promise executor never ran".to_owned()),
            ));
        };
        *deferred = Box::into_raw(Box::new(Deferred { resolve, reject })) as *mut c_void;
        *promise = any_env().handle(made.into());
        NAPI_OK
    })
});

unsafe fn settle_deferred(
    env: *mut c_void,
    deferred: *mut c_void,
    value: *mut c_void,
    resolve: bool,
) -> u32 {
    let Some(_) = env_mut(env) else {
        return NAPI_INVALID_ARG;
    };
    if deferred.is_null() {
        return NAPI_INVALID_ARG;
    }
    let Some(value) = value_of(value) else {
        return NAPI_INVALID_ARG;
    };
    // N-API frees the deferred when it is settled — the addon never touches it again.
    // Borrowing it instead leaked the box and its two rooted resolvers (and through them
    // the promise and everything its reactions held) once per async engine call.
    let settle = Box::from_raw(deferred as *mut Deferred);
    let function = if resolve {
        &settle.resolve
    } else {
        &settle.reject
    };
    let _ = function.call(&JsValue::undefined(), &[value], context());
    NAPI_OK
}

napi_fn!(napi_resolve_deferred(env: *mut c_void, deferred: *mut c_void, value: *mut c_void) -> u32 {
    settle_deferred(env, deferred, value, true)
});

napi_fn!(napi_reject_deferred(env: *mut c_void, deferred: *mut c_void, value: *mut c_void) -> u32 {
    settle_deferred(env, deferred, value, false)
});

napi_fn!(napi_is_promise(env: *mut c_void, value: *mut c_void, result: *mut bool) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    // An object whose constructor name says Promise — what a registration-time probe asks.
    let truthy = value
        .as_object()
        .and_then(|object| {
            let constructor = object.get(crate::key("constructor"), context()).ok()?;
            constructor
                .as_object()
                .and_then(|named| named.get(crate::key("name"), context()).ok())
                .and_then(|name| name.as_string().map(|text| text.to_std_string_escaped()))
                .map(|name| name == "Promise")
        })
        .unwrap_or(false);
    if !result.is_null() { *result = truthy; }
    NAPI_OK
});

/* ----- handle scopes: marks over the arena; references: rooted boxes ----- */

// A scope's token is the arena mark it releases back to (see `NapiEnv::release_to`). A
// close with a mark above the arena's depth (an outer scope already released it, or a
// foreign token) releases nothing.
napi_fn!(napi_open_handle_scope(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    *result = scope_token(slot.mark());
    NAPI_OK
});

napi_fn!(napi_close_handle_scope(env: *mut c_void, scope: *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(mark) = scope_mark(scope) else { return NAPI_INVALID_ARG };
    slot.release_to(mark);
    NAPI_OK
});

// An escapable scope reserves one slot BELOW its mark — the slot `napi_escape_handle`
// promotes a value into, so the escaped handle survives the scope's close.
napi_fn!(napi_open_escapable_handle_scope(env: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    slot.handles.push(JsValue::undefined());
    *result = scope_token(slot.mark());
    NAPI_OK
});

napi_fn!(napi_close_escapable_handle_scope(env: *mut c_void, scope: *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(mark) = scope_mark(scope) else { return NAPI_INVALID_ARG };
    slot.release_to(mark);
    NAPI_OK
});

napi_fn!(napi_escape_handle(env: *mut c_void, scope: *mut c_void, value: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(slot) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG; }
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    // The reserved slot sits just below the scope's mark; its 1-based handle is the mark.
    let Some(reserved) = scope_mark(scope).and_then(|mark| mark.checked_sub(1)) else {
        return NAPI_INVALID_ARG;
    };
    let Some(target) = slot.handles.get_mut(reserved) else { return NAPI_INVALID_ARG };
    *target = value;
    *result = (reserved + 1) as *mut c_void;
    NAPI_OK
});

struct Reference {
    value: JsValue,
    count: usize,
}

napi_fn!(napi_create_reference(env: *mut c_void, value: *mut c_void, count: u32, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(value) = value_of(value) else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    let reference = Box::into_raw(Box::new(Reference { value, count: count as usize })) as *mut c_void;
    *result = reference;
    NAPI_OK
});

napi_fn!(napi_delete_reference(_env: *mut c_void, reference: *mut c_void) -> u32 {
    if reference.is_null() { return NAPI_INVALID_ARG };
    unsafe { drop(Box::from_raw(reference as *mut Reference)); }
    NAPI_OK
});

napi_fn!(napi_reference_ref(env: *mut c_void, reference: *mut c_void, result: *mut u32) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(slot) = (reference as *mut Reference).as_mut() else { return NAPI_INVALID_ARG };
    slot.count += 1;
    if !result.is_null() { *result = slot.count as u32; }
    NAPI_OK
});

napi_fn!(napi_reference_unref(env: *mut c_void, reference: *mut c_void, result: *mut u32) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(slot) = (reference as *mut Reference).as_mut() else { return NAPI_INVALID_ARG };
    slot.count = slot.count.saturating_sub(1);
    if !result.is_null() { *result = slot.count as u32; }
    NAPI_OK
});

napi_fn!(napi_get_reference_value(env: *mut c_void, reference: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(slot) = (reference as *const Reference).as_ref() else { return NAPI_INVALID_ARG };
    if result.is_null() { return NAPI_INVALID_ARG };
    *result = any_env().handle(slot.value.clone());
    NAPI_OK
});

/* ----- threadsafe functions ----- */

type TsfnConverter = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void);
type TsfnFinalizer = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

napi_fn!(napi_create_threadsafe_function(
    env: *mut c_void,
    js_function: *mut c_void,
    _async_resource: *mut c_void,
    _async_resource_name: *const c_char,
    _max_queue_size: usize,
    initial_thread_count: usize,
    thread_finalize_data: *mut c_void,
    thread_finalize_cb: Option<TsfnFinalizer>,
    tsfn_context: *mut c_void,
    maybe_call_to_js: Option<TsfnConverter>,
    result: *mut *mut c_void
) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() || initial_thread_count == 0 { return NAPI_INVALID_ARG };
    let js_callback = if js_function.is_null() {
        JsValue::undefined()
    } else {
        value_of(js_function).unwrap_or_else(JsValue::undefined)
    };
    let mut functions = TSFNS.lock().unwrap();
    let entry = Tsfn {
        js_callback,
        maybe_call_to_js,
        context: tsfn_context,
        refs: AtomicUsize::new(initial_thread_count),
        owner: std::thread::current().id(),
        wake: THREAD_WAKE.with(|slot| slot.borrow().clone()),
        finalize: thread_finalize_cb.map(|callback| (callback, SendPtr(thread_finalize_data))),
    };
    let id = if let Some(slot) = functions.iter().position(Option::is_none) {
        functions[slot] = Some(entry);
        slot
    } else {
        let slot = functions.len();
        functions.push(Some(entry));
        slot
    };
    *result = (id + 1) as *mut c_void;
    NAPI_OK
});

napi_fn!(napi_get_threadsafe_function_context(_func: *mut c_void, result: *mut *mut c_void) -> u32 {
    let id = (_func as usize).checked_sub(1).unwrap_or(usize::MAX);
    let functions = TSFNS.lock().unwrap();
    let Some(Some(tsfn)) = functions.get(id) else { return NAPI_INVALID_ARG };
    if !result.is_null() { *result = tsfn.context; }
    NAPI_OK
});

// The call any addon worker thread makes to hand a completion to the JS thread. Callable
// from any thread: the queue and the wake are the only shared state it touches.
//
napi_fn!(napi_call_threadsafe_function(func: *mut c_void, data: *mut c_void, _mode: napi_threadsafe_function_call_mode) -> u32 {
    let id = (func as usize).checked_sub(1).unwrap_or(usize::MAX);
    let owner_wake = {
        let functions = TSFNS.lock().unwrap();
        match functions.get(id) {
            Some(Some(tsfn)) => tsfn.wake.clone(),
            _ => return NAPI_GENERIC_FAILURE,
        }
    };
    TSFN_QUEUE.lock().unwrap().push((id, SendPtr(data)));
    if let Some(owner_wake) = owner_wake {
        wake(&owner_wake);
    }
    NAPI_OK
});

napi_fn!(napi_acquire_threadsafe_function(func: *mut c_void) -> u32 {
    let id = (func as usize).checked_sub(1).unwrap_or(usize::MAX);
    let functions = TSFNS.lock().unwrap();
    let Some(Some(tsfn)) = functions.get(id) else { return NAPI_GENERIC_FAILURE };
    tsfn.refs.fetch_add(1, Ordering::SeqCst);
    NAPI_OK
});

napi_fn!(napi_release_threadsafe_function(func: *mut c_void, _mode: napi_threadsafe_function_release_mode) -> u32 {
    let id = (func as usize).checked_sub(1).unwrap_or(usize::MAX);
    let mut functions = TSFNS.lock().unwrap();
    let Some(Some(tsfn)) = functions.get(id) else { return NAPI_GENERIC_FAILURE };
    if tsfn.refs.fetch_sub(1, Ordering::SeqCst) <= 1 {
        // The last release retires the slot. The function's Boa value and its finalizer
        // belong to the owner thread: they wait in RETIRED for its next drain (this release
        // may run on an addon worker), and the owner is woken to get there.
        if let Some(tsfn) = functions[id].take() {
            let owner_wake = tsfn.wake.clone();
            RETIRED.lock().unwrap().push(tsfn);
            if let Some(owner_wake) = owner_wake {
                wake(&owner_wake);
            }
        }
    }
    NAPI_OK
});

// `napi_(un)ref_threadsafe_function` are rooting hints — whether the function keeps the
// event loop alive — never lifetime operations. Treating them as such retired functions
// whose completions were still in flight; the hints are pure no-ops here (this host's
// loop runs for the process anyway), and only `napi_release_threadsafe_function`'s last
// thread count retires a slot.
//
napi_fn!(napi_ref_threadsafe_function(_env: *mut c_void, _func: *mut c_void) -> u32 {
    NAPI_OK
});

napi_fn!(napi_unref_threadsafe_function(_env: *mut c_void, _func: *mut c_void) -> u32 {
    NAPI_OK
});

/* ----- async work: the Node-API 1 task seam (napi-rs's AsyncTask) ----- */

// The status a cancelled work's `complete` is called with. It follows napi-sys 3's
// numbering (11) — the crate every addon this host loads resolves its `napi_*` symbols
// through, and the spelling its `complete` callbacks compare against — where Node's own
// header counts 10. Only addon code ever reads the value, so the addon's spelling is
// the one that must cross.
const NAPI_CANCELLED: u32 = 11;

type AsyncExecute = unsafe extern "C" fn(*mut c_void, *mut c_void);
type AsyncComplete = unsafe extern "C" fn(*mut c_void, u32, *mut c_void);

// One async work: the host's lifecycle bookkeeping beside the addon's task data. The
// runner thread copies `execute`/`complete`/`data` into itself at spawn time (queue runs
// on the JS thread, where the struct is safe to read) and, once `execute` has returned,
// never touches the struct again — `napi_delete_async_work` is legitimately called from
// INSIDE `complete` (napi-rs's task runtime does exactly that), which runs on the JS
// thread after the runner has moved on, so freeing there must be sound.
struct AsyncWork {
    /// 0 created, 1 queued, 2 running, 3 done, 4 cancelled. Shared via `Arc` so deleting
    /// the work after cancel/complete can never race a still-starting runner thread.
    state: Arc<std::sync::atomic::AtomicU8>,
    execute: Option<AsyncExecute>,
    complete: Option<AsyncComplete>,
    data: *mut c_void,
    owner: ThreadId,
    wake: Option<Wake>,
}

// The `complete` halves waiting for their owning JS thread — an addon's async task
// finishing on a worker (its `execute`), the promise-settling completion to run where
// the environment lives. Drained beside the threadsafe calls (see
// [`drain_async_completions`]).
static ASYNC_COMPLETIONS: Mutex<Vec<(ThreadId, AsyncComplete, u32, SendPtr)>> =
    Mutex::new(Vec::new());

napi_fn!(napi_create_async_work(
    env: *mut c_void,
    _async_resource_name: *mut c_void,
    _async_resource: *mut c_void,
    execute: Option<AsyncExecute>,
    complete: Option<AsyncComplete>,
    data: *mut c_void,
    result: *mut *mut c_void
) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() || execute.is_none() || complete.is_none() {
        return NAPI_INVALID_ARG;
    }
    let work = Box::into_raw(Box::new(AsyncWork {
        state: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        execute,
        complete,
        data,
        owner: std::thread::current().id(),
        wake: THREAD_WAKE.with(|slot| slot.borrow().clone()),
    }));
    *result = work as *mut c_void;
    NAPI_OK
});

napi_fn!(napi_queue_async_work(env: *mut c_void, work: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if work.is_null() {
        return NAPI_INVALID_ARG;
    }
    let work_ref = unsafe { &*(work as *const AsyncWork) };
    // Created → Queued: only the JS thread queues, so a plain CAS failure means the
    // addon queued one work twice — Node refuses that, and so does this host.
    if work_ref
        .state
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return NAPI_GENERIC_FAILURE;
    }
    // Clone the `Arc<AtomicU8>` and copy everything the runner needs while still on the JS thread.
    let state = Arc::clone(&work_ref.state);
    let execute = work_ref.execute;
    let complete = work_ref.complete;
    let data = SendPtr(work_ref.data);
    let owner = work_ref.owner;
    let owner_wake = work_ref.wake.clone();
    let env_ptr = SendPtr(ENV.with(|slot| slot.get()) as *mut c_void);
    spawn_async_runner::spawn(spawn_async_runner::Runner {
        state,
        execute,
        complete,
        data,
        owner,
        owner_wake,
        env_ptr,
    });
    NAPI_OK
});

/// The runner half of a queued async work — everything the thread needs, spelled as one
/// owned struct so the capture set is explicit (raw pointers wrapped in [`SendPtr`]).
mod spawn_async_runner {
    use super::{wake, AsyncComplete, AsyncExecute, SendPtr, ThreadId, ASYNC_COMPLETIONS};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;

    pub(super) struct Runner {
        pub(super) state: Arc<AtomicU8>,
        pub(super) execute: Option<AsyncExecute>,
        pub(super) complete: Option<AsyncComplete>,
        pub(super) data: SendPtr,
        pub(super) owner: ThreadId,
        pub(super) owner_wake: Option<Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>>,
        pub(super) env_ptr: SendPtr,
    }

    pub(super) fn spawn(runner: Runner) {
        std::thread::spawn(move || run(runner));
    }

    fn run(runner: Runner) {
        let state = &runner.state;
        // Queued → Running: `napi_cancel_async_work` may no longer win past this point.
        if state
            .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return; // cancelled between queue and start; the canceller delivers complete
        }
        let Some(execute) = runner.execute else { return };
        // The addon's `execute` must not touch the environment (Node's own contract); a
        // panic inside it leaves the task's box in an unknown state, so the completion is
        // withheld rather than run against freed memory — the promise stays pending, the
        // backend keeps serving.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { execute(runner.env_ptr.0, runner.data.0) };
        }))
        .is_err();
        if panicked {
            eprintln!("[ggs-node] an async work's execute panicked; its completion is withheld");
            state.store(3, Ordering::SeqCst);
            return;
        }
        state.store(3, Ordering::SeqCst);
        let Some(complete) = runner.complete else { return };
        ASYNC_COMPLETIONS
            .lock()
            .unwrap()
            .push((runner.owner, complete, super::NAPI_OK, runner.data));
        if let Some(handle) = runner.owner_wake.as_ref() {
            wake(handle);
        }
    }
}

napi_fn!(napi_cancel_async_work(env: *mut c_void, work: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    let Some(work) = (work as *mut AsyncWork).as_ref() else {
        return NAPI_INVALID_ARG;
    };
    // Only a queued-not-yet-started work cancels (queue spawns its runner at once, so
    // the window is honest but small); anything else — running, finished, never queued —
    // is what Node answers with a failure too.
    if work
        .state
        .compare_exchange(1, 4, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return NAPI_GENERIC_FAILURE;
    }
    if let Some(complete) = work.complete {
        ASYNC_COMPLETIONS.lock().unwrap().push((
            std::thread::current().id(),
            complete,
            NAPI_CANCELLED,
            SendPtr(work.data),
        ));
        if let Some(handle) = work.wake.as_ref() {
            wake(handle);
        }
    }
    NAPI_OK
});

napi_fn!(napi_delete_async_work(env: *mut c_void, work: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if work.is_null() {
        return NAPI_INVALID_ARG;
    }
    let state = unsafe { (*(work as *mut AsyncWork)).state.load(Ordering::SeqCst) };
    // A queued or running work is not the addon's to free (Node refuses the same call);
    // created, done and cancelled are.
    if state == 1 || state == 2 {
        return NAPI_GENERIC_FAILURE;
    }
    unsafe { drop(Box::from_raw(work as *mut AsyncWork)); }
    NAPI_OK
});

// An async context is resource bookkeeping for async hooks — diagnostics this host keeps
// none of. A dummy context pointer and a no-op destroy keep an addon that allocates one
// working, the way the uv event loop stubs below do.
//
napi_fn!(napi_async_init(env: *mut c_void, _binding: *mut c_void, _resource_name: *mut c_void, result: *mut *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    *result = std::ptr::dangling_mut::<c_void>();
    NAPI_OK
});

napi_fn!(napi_async_destroy(env: *mut c_void, _context: *mut c_void) -> u32 {
    let Some(_) = env_mut(env) else { return NAPI_INVALID_ARG };
    NAPI_OK
});

/// Deliver this thread's queued async-work completions, on the JS thread — called beside
/// [`drain_threadsafe_calls`] (the run loop's steps, and the settle loop a blocked
/// request drives): each completion runs the addon's `complete` callback, which settles
/// the promise the work's task handed out, so it must precede the microtask drain.
pub(crate) fn drain_async_completions(context: &mut Context) {
    let owner = std::thread::current().id();
    let batch: Vec<(AsyncComplete, u32, SendPtr)> = {
        let mut queue = ASYNC_COMPLETIONS.lock().unwrap();
        let (mine, others) = std::mem::take(&mut *queue)
            .into_iter()
            .partition(|(thread, _, _, _)| *thread == owner);
        *queue = others;
        mine.into_iter().map(|(_, complete, status, data)| (complete, status, data)).collect()
    };
    if batch.is_empty() {
        return;
    }
    install(context as *mut Context);
    for (complete, status, data) in batch {
        let env = unsafe { any_env() as *mut NapiEnv as *mut c_void };
        // Each completion is its own scope, as each is in Node; a `complete` that throws
        // has nowhere for the exception to go (the promise's rejection is its own
        // business), so it is reported and cleared like a tsfn delivery's.
        let mark = unsafe { any_env().mark() };
        unsafe { complete(env, status, data.0) };
        unsafe { any_env().release_to(mark) };
        if let Some(pending) = unsafe { any_env().pending.take() } {
            eprintln!(
                "[ggs-node] an async-work completion threw: {}",
                pending.display()
            );
        }
    }
}

// `napi-sys` binds this beside the N-API catalogue; napi-rs's runtime probes it. A host
// without libuv answers a dummy loop and a no-op run — the threadsafe queue above is the
// event loop here.
//
#[no_mangle]
pub unsafe extern "C" fn napi_get_uv_event_loop(_env: *mut c_void, loop_: *mut *mut c_void) -> u32 {
    if !loop_.is_null() {
        *loop_ = std::ptr::dangling_mut::<c_void>();
    }
    NAPI_OK
}

#[no_mangle]
pub extern "C" fn uv_run(_loop: *mut c_void, _mode: i32) -> i32 {
    0
}

#[no_mangle]
pub extern "C" fn uv_default_loop() -> *mut c_void {
    std::ptr::dangling_mut::<c_void>()
}

/// The exit code of an addon's `napi_fatal_error` — the shell convention for an abort,
/// and distinct from the Windows fastfail code `ext_process` reads as a commit-memory
/// abort, so the status surface names the real reason.
const FATAL_ERROR_EXIT: i32 = 134;

// `napi_fatal_error` is declared no-return in the headers: the addon calls it where it
// cannot go on, and the code after the call is unreachable to its compiler. The stub that
// returned `napi_generic_failure` resumed it there — undefined behaviour inside the addon.
// Node prints the location and message and aborts; this host prints them to the backend
// log and exits with its own code.
#[no_mangle]
pub unsafe extern "C" fn napi_fatal_error(
    location: *const c_char,
    location_len: usize,
    message: *const c_char,
    message_len: usize,
) -> ! {
    // NAPI_AUTO_LENGTH is SIZE_MAX, which reads as -1: the NUL-terminated spelling.
    let location = utf8_or_latin1(location, location_len as isize).unwrap_or_default();
    let message = utf8_or_latin1(message, message_len as isize).unwrap_or_default();
    eprintln!("[ggs-node] FATAL ERROR (a native addon gave up): {location} {message}");
    std::process::exit(FATAL_ERROR_EXIT)
}

/* ----- the long tail: honest stubs, so a probe degrades instead of crashing ----- */

macro_rules! napi_stub {
    ($($name:ident),*) => {
        $(#[no_mangle]
        pub unsafe extern "C" fn $name() -> u32 {
            eprintln!("[ggs-node] Node-API symbol {} is not served by this host", stringify!($name));
            NAPI_GENERIC_FAILURE
        })*
    };
}

// Env cleanup hooks run at environment teardown; this host's environment lives for the
// process, so registering one is accepted and never fired — the honest no-op.
//
napi_fn!(napi_add_env_cleanup_hook(_env: *mut c_void, _hook: *mut c_void, _arg: *mut c_void) -> u32 {
    NAPI_OK
});

napi_fn!(napi_remove_env_cleanup_hook(_env: *mut c_void, _hook: *mut c_void, _arg: *mut c_void) -> u32 {
    NAPI_OK
});

napi_stub!(
    napi_create_symbol,
    napi_create_external,
    napi_create_external_arraybuffer,
    napi_create_external_buffer,
    napi_create_arraybuffer,
    napi_create_buffer,
    napi_create_buffer_copy,
    napi_create_typedarray,
    napi_create_dataview,
    napi_get_arraybuffer_info,
    napi_get_buffer_info,
    napi_get_typedarray_info,
    napi_get_dataview_info,
    napi_detach_arraybuffer,
    napi_is_detached_arraybuffer,
    napi_is_array,
    napi_is_arraybuffer,
    napi_is_buffer,
    napi_is_dataview,
    napi_is_typedarray,
    napi_adjust_external_memory,
    napi_define_class,
    napi_wrap,
    napi_unwrap,
    napi_remove_wrap,
    napi_get_value_external,
    napi_run_script,
    napi_make_callback,
    napi_open_callback_scope,
    napi_close_callback_scope,
    napi_make_callback_external_buffers,
    napi_fatal_exception,
    napi_module_register,
    napi_set_instance_data,
    napi_get_instance_data,
    napi_object_freeze,
    napi_object_seal,
    napi_get_all_property_names,
    napi_object_get_own_property_names
);

// The integer types the threadsafe-function release/call modes expect — spelled here so
// the signatures above read the way the addon's headers define them.
#[allow(non_camel_case_types)]
type napi_threadsafe_function_call_mode = i32;
#[allow(non_camel_case_types)]
type napi_threadsafe_function_release_mode = i32;

#[cfg(test)]
mod tests {
    use super::*;

    /// This thread's environment over a fresh context, as the run loop installs it.
    fn env_over(context: &mut Context) -> *mut c_void {
        install(context as *mut Context);
        ENV.with(|slot| slot.get()) as *mut c_void
    }

    /// An async work runs its `execute` on the runner thread and its `complete` on the
    /// owning JS thread's drain — the seam napi-rs's `AsyncTask` rides (git-graph-rs
    /// 1.1.0's engine binding): before the family was served, the addon's every async
    /// export failed at `napi_create_async_work` and the extension found no repositories.
    #[test]
    fn an_async_work_completes_on_the_owning_thread() {
        use std::sync::atomic::AtomicBool;
        static EXECUTED: AtomicBool = AtomicBool::new(false);
        static COMPLETED: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn execute(_env: *mut c_void, _data: *mut c_void) {
            EXECUTED.store(true, Ordering::SeqCst);
        }
        unsafe extern "C" fn complete(_env: *mut c_void, status: u32, _data: *mut c_void) {
            assert_eq!(status, NAPI_OK);
            COMPLETED.store(true, Ordering::SeqCst);
        }
        let mut context = Context::default();
        let env = env_over(&mut context);
        let mut work = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                napi_create_async_work(
                    env,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    Some(execute),
                    Some(complete),
                    std::ptr::null_mut(),
                    &mut work,
                )
            },
            NAPI_OK
        );
        assert_eq!(unsafe { napi_queue_async_work(env, work) }, NAPI_OK);
        // A second queue of the same work is refused, as Node refuses it.
        assert_eq!(
            unsafe { napi_queue_async_work(env, work) },
            NAPI_GENERIC_FAILURE
        );
        // The runner is a thread of its own: wait for `execute`, then drain the
        // completion HERE, the way the run loop does between jobs.
        for _ in 0..500 {
            if EXECUTED.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(EXECUTED.load(Ordering::SeqCst), "the runner executed");
        for _ in 0..500 {
            drain_async_completions(&mut context);
            if COMPLETED.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            COMPLETED.load(Ordering::SeqCst),
            "the completion was delivered on the owning thread"
        );
        // Done work is the addon's to free — napi-rs deletes from inside `complete`.
        assert_eq!(unsafe { napi_delete_async_work(env, work) }, NAPI_OK);
        release_thread_env();
    }

    fn number(env: *mut c_void, value: f64) -> *mut c_void {
        let mut handle = std::ptr::null_mut();
        assert_eq!(
            unsafe { napi_create_double(env, value, &mut handle) },
            NAPI_OK
        );
        handle
    }

    /// A closed scope releases every handle created inside it — before, scopes were
    /// tokens and the arena only ever grew, rooting every value an addon touched.
    #[test]
    fn a_closed_handle_scope_releases_what_it_created() {
        let mut context = Context::default();
        let env = env_over(&mut context);
        let base = handle_mark();
        let mut scope = std::ptr::null_mut();
        assert_eq!(unsafe { napi_open_handle_scope(env, &mut scope) }, NAPI_OK);
        for at in 0..100 {
            number(env, f64::from(at));
        }
        assert_eq!(handle_mark(), base + 100);
        assert_eq!(unsafe { napi_close_handle_scope(env, scope) }, NAPI_OK);
        assert_eq!(handle_mark(), base, "the scope released its handles");
        release_thread_env();
    }

    /// An escaped handle outlives its escapable scope, which releases everything else.
    #[test]
    fn an_escaped_handle_survives_its_scope() {
        let mut context = Context::default();
        let env = env_over(&mut context);
        let base = handle_mark();
        let mut scope = std::ptr::null_mut();
        assert_eq!(
            unsafe { napi_open_escapable_handle_scope(env, &mut scope) },
            NAPI_OK
        );
        for at in 0..10 {
            number(env, f64::from(at));
        }
        let kept = number(env, 42.0);
        let mut escaped = std::ptr::null_mut();
        assert_eq!(
            unsafe { napi_escape_handle(env, scope, kept, &mut escaped) },
            NAPI_OK
        );
        assert_eq!(
            unsafe { napi_close_escapable_handle_scope(env, scope) },
            NAPI_OK
        );
        assert_eq!(
            handle_mark(),
            base + 1,
            "only the escape slot outlives the scope"
        );
        assert_eq!(
            unsafe { value_of(escaped) }.and_then(|v| v.as_number()),
            Some(42.0)
        );
        release_thread_env();
    }

    /// An addon callback's handles die with the callback (its implicit scope), however
    /// many it created and however often JS calls it.
    #[test]
    fn a_callback_releases_its_handles_when_it_returns() {
        unsafe extern "C" fn busy(env: *mut c_void, _info: *mut c_void) -> *mut c_void {
            let mut last = std::ptr::null_mut();
            for at in 0..50 {
                unsafe { napi_create_double(env, f64::from(at), &mut last) };
            }
            last
        }
        let mut context = Context::default();
        let env = env_over(&mut context);
        let function = unsafe { bridged_function("busy", busy, std::ptr::null_mut()) };
        let base = handle_mark();
        for _ in 0..10 {
            let answer = function
                .call(&JsValue::undefined(), &[JsValue::from(1)], &mut context)
                .unwrap();
            assert_eq!(
                answer.as_number(),
                Some(49.0),
                "the answer was read before the release"
            );
        }
        assert_eq!(handle_mark(), base, "ten calls left no handle behind");
        let _ = env;
        release_thread_env();
    }

    /// A zero-size buffer gets nothing written — not even the terminator, which landed a
    /// byte past the addon's buffer.
    #[test]
    fn a_zero_size_string_buffer_is_never_written() {
        let mut context = Context::default();
        let env = env_over(&mut context);
        let mut text = std::ptr::null_mut();
        assert_eq!(
            unsafe { napi_create_string_utf8(env, c"hello".as_ptr(), -1, &mut text) },
            NAPI_OK
        );
        let mut buffer = [0x55u8; 4];
        let mut written = 7usize;
        let status = unsafe {
            napi_get_value_string_utf8(env, text, buffer.as_mut_ptr().cast(), 0, &mut written)
        };
        assert_eq!(status, NAPI_OK);
        assert_eq!(buffer, [0x55; 4], "nothing written");
        assert_eq!(written, 0);
        release_thread_env();
    }

    #[test]
    fn napi_create_string_latin1_preserves_high_bytes() {
        let mut context = Context::default();
        let env = env_over(&mut context);
        let raw = [0x63u8, 0xE9, 0xFF]; // "céÿ" in ISO-8859-1
        let mut handle = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                napi_create_string_latin1(env, raw.as_ptr().cast(), raw.len() as isize, &mut handle)
            },
            NAPI_OK
        );
        let value = unsafe { value_of(handle) }.expect("string handle");
        let text = value.as_string().expect("js string").to_std_string_escaped();
        assert_eq!(text, "c\u{00E9}\u{00FF}");
        release_thread_env();
    }

    #[test]
    fn tsfn_slots_are_reused_after_release() {
        let mut context = Context::default();
        let env = env_over(&mut context);
        let mut first = std::ptr::null_mut();
        let mut second = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                napi_create_threadsafe_function(
                    env,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    0,
                    1,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null_mut(),
                    None,
                    &mut first,
                )
            },
            NAPI_OK
        );
        assert_eq!(unsafe { napi_release_threadsafe_function(first, 0) }, NAPI_OK);
        assert_eq!(
            unsafe {
                napi_create_threadsafe_function(
                    env,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    0,
                    1,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null_mut(),
                    None,
                    &mut second,
                )
            },
            NAPI_OK
        );
        assert_eq!(first, second, "released TSFN slot should be reused");
        let _ = unsafe { napi_release_threadsafe_function(second, 0) };
        RETIRED.lock().unwrap().clear();
        release_thread_env();
    }
}
