//! Native `node:worker_threads.Worker` backed by dedicated OS threads, each owning an
//! isolated Boa [`Context`] and [`State`] with bidirectional `parentPort` messaging.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};

use boa_engine::{Context, JsArgs, JsResult, JsValue};
use serde_json::{json, Value};

use super::h2_net::next_h2_id;
use super::support::*;
use crate::{with_state, Job, Pump};

/// Reserved native route ID inside a worker thread for `worker_threads.parentPort`.
pub(crate) const PARENT_PORT_ROUTE_ID: u64 = 1;

static NEXT_THREAD_ID: AtomicU64 = AtomicU64::new(1);

struct WorkerHandle {
    worker_pump: Pump,
}

static WORKERS: OnceLock<Mutex<HashMap<u64, WorkerHandle>>> = OnceLock::new();
static PARENT_PUMPS: OnceLock<Mutex<HashMap<u64, Pump>>> = OnceLock::new();

fn workers() -> &'static Mutex<HashMap<u64, WorkerHandle>> {
    WORKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parent_pumps() -> &'static Mutex<HashMap<u64, Pump>> {
    PARENT_PUMPS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `__ggsWorkerSpawn({ script, eval, workerData, cwd })` -> `{ id, threadId }`
pub(super) fn worker_spawn(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let spec = crate::json_of(context, args.get_or_undefined(0)).unwrap_or(Value::Null);
    let script = spec["script"].as_str().unwrap_or("").to_owned();
    let is_eval = spec["eval"].as_bool().unwrap_or(false);
    let worker_data = spec.get("workerData").cloned().unwrap_or(Value::Null);
    let cwd = spec["cwd"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| with_state(|state| state.package_root.clone()));

    let worker_id = next_h2_id();
    let thread_id = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
    let parent_pump = with_state(|state| state.pump());

    let (tx, rx) = mpsc::channel();
    let wake: Arc<(Mutex<bool>, Condvar)> = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_pump = Pump::new(tx, Arc::clone(&wake));

    workers().lock().unwrap().insert(
        worker_id,
        WorkerHandle {
            worker_pump: worker_pump.clone(),
        },
    );
    parent_pumps()
        .lock()
        .unwrap()
        .insert(worker_id, parent_pump.clone());

    let spawn_res = std::thread::Builder::new()
        .name(format!("ggs-worker-{thread_id}"))
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let exit_code = crate::run_worker_thread(
                worker_id,
                thread_id,
                cwd,
                script,
                is_eval,
                worker_data,
                worker_pump,
                rx,
                wake,
                parent_pump.clone(),
            );
            workers().lock().unwrap().remove(&worker_id);
            parent_pumps().lock().unwrap().remove(&worker_id);
            parent_pump.send_job(Job::Native {
                id: worker_id,
                event: "exit",
                data: json!({ "code": exit_code }),
                bytes: None,
            });
        });

    if let Err(e) = spawn_res {
        workers().lock().unwrap().remove(&worker_id);
        parent_pumps().lock().unwrap().remove(&worker_id);
        return Err(error(format!("ERR_WORKER_INIT_FAILED|spawn worker: {e}")));
    }

    JsValue::from_json(&json!({ "id": worker_id, "threadId": thread_id }), context)
}

/// `__ggsWorkerPostMessage(workerId, payloadJson)` — parent -> worker
pub(super) fn worker_post_message(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let worker_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let payload = crate::json_of(context, args.get_or_undefined(1)).unwrap_or(Value::Null);
    if let Some(handle) = workers().lock().unwrap().get(&worker_id) {
        handle.worker_pump.send_job(Job::Native {
            id: PARENT_PORT_ROUTE_ID,
            event: "message",
            data: payload,
            bytes: None,
        });
    }
    Ok(JsValue::undefined())
}

/// `__ggsWorkerTerminate(workerId)` — parent terminates worker
pub(super) fn worker_terminate(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let worker_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(handle) = workers().lock().unwrap().remove(&worker_id) {
        handle.worker_pump.send_job(Job::Quit);
    }
    Ok(JsValue::undefined())
}

/// `__ggsParentPortPostMessage(workerId, payloadJson)` — worker -> parent
pub(super) fn parent_port_post_message(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let worker_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    let payload = crate::json_of(context, args.get_or_undefined(1)).unwrap_or(Value::Null);
    if let Some(parent_pump) = parent_pumps().lock().unwrap().get(&worker_id) {
        parent_pump.send_job(Job::Native {
            id: worker_id,
            event: "message",
            data: payload,
            bytes: None,
        });
    }
    Ok(JsValue::undefined())
}

/// `__ggsParentPortClose(workerId)` — worker closes its parentPort (exits loop)
pub(super) fn parent_port_close(
    _: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let worker_id = args.get_or_undefined(0).to_number(context).unwrap_or(0.0) as u64;
    if let Some(handle) = workers().lock().unwrap().get(&worker_id) {
        handle.worker_pump.send_job(Job::Quit);
    }
    Ok(JsValue::undefined())
}
