//! Native Rust `EventEmitter` backing for `ggs-node`.
//!
//! Stores listeners in a `NativeObject` (`EventTable`) attached to `this._events` so
//! `emit(event, ...args)` reads arguments directly from the VM stack without rest-array
//! allocations, JS snapshots, or `.apply()`, while preserving full Node.js compatibility
//! including `EventEmitter.call(this)` subclassing, `newListener`, and `once`.

use boa_engine::object::builtins::JsArray;
use boa_engine::property::PropertyDescriptor;
use boa_engine::string::JsStr;
use boa_engine::{
    Context, Finalize, JsArgs, JsData, JsNativeError, JsObject, JsResult, JsString, JsValue,
    NativeFunction, Trace,
};

use crate::key;

#[derive(Clone, Trace, Finalize)]
struct ListenerEntry {
    callback: JsObject,
    once: bool,
}

#[derive(Default, Trace, Finalize, JsData)]
struct EventTable {
    /// Small linear map: most EventEmitters hold 1–6 distinct event names, where a linear
    /// scan over `Vec` is significantly faster than hashing `JsValue` in a `HashMap`.
    entries: Vec<(JsValue, Vec<ListenerEntry>)>,
    max_listeners: Option<i32>,
}

impl EventTable {
    #[inline]
    fn find_idx(&self, event: &JsValue) -> Option<usize> {
        for (i, (k, _)) in self.entries.iter().enumerate() {
            if k.strict_equals(event) {
                return Some(i);
            }
        }
        None
    }
}

#[inline]
fn events_key() -> boa_engine::property::PropertyKey {
    JsString::from(JsStr::latin1(b"_events")).into()
}

/// Fetch or lazily create the `EventTable` on `this._events`.
#[inline]
fn get_or_init_table(this_obj: &JsObject, context: &mut Context) -> JsResult<JsObject> {
    let k = events_key();
    if let Some(desc) = this_obj.borrow().properties().get(&k) {
        if let Some(val) = desc.value() {
            if let Some(obj) = val.as_object() {
                if obj.is::<EventTable>() {
                    return Ok(obj.clone());
                }
            }
        }
    }
    let tbl = JsObject::from_proto_and_data_with_shared_shape(
        context.root_shape(),
        None,
        EventTable::default(),
    );
    let desc = PropertyDescriptor::builder()
        .value(JsValue::from(tbl.clone()))
        .writable(true)
        .enumerable(true)
        .configurable(true)
        .build();
    this_obj.borrow_mut().insert(k, desc);
    Ok(tbl)
}

/// Fast read-only lookup of `this._events` without allocating if missing.
#[inline]
fn get_table_if_present(this_obj: &JsObject) -> Option<JsObject> {
    let k = events_key();
    let borrowed = this_obj.borrow();
    let desc = borrowed.properties().get(&k)?;
    let obj = desc.value()?.as_object()?;
    if obj.is::<EventTable>() {
        Some(obj.clone())
    } else {
        None
    }
}

fn add_listener_impl(
    this: &JsValue,
    args: &[JsValue],
    once: bool,
    prepend: bool,
    context: &mut Context,
) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Err(JsNativeError::typ().with_message(format!("EventEmitter method called on non-object: {}", this.type_of())).into());
    };
    let event = args.get_or_undefined(0).clone();
    let fn_val = args.get_or_undefined(1);
    let Some(callback) = fn_val.as_callable() else {
        return Err(JsNativeError::typ().with_message("listener must be a function").into());
    };
    let tbl = get_or_init_table(&this_obj, context)?;

    // Announce `newListener` before adding (Node semantics).
    let new_listener_val = JsValue::from(JsString::from(JsStr::latin1(b"newListener")));
    if !event.strict_equals(&new_listener_val) {
        let has_nl = {
            let t = tbl.downcast_ref::<EventTable>().unwrap();
            t.find_idx(&new_listener_val)
                .is_some_and(|i| !t.entries[i].1.is_empty())
        };
        if has_nl {
            let _ = ev_emit(this, &[new_listener_val, event.clone(), fn_val.clone()], context)?;
        }
    }

    let mut t = tbl.downcast_mut::<EventTable>().unwrap();
    let entry = ListenerEntry { callback, once };
    if let Some(idx) = t.find_idx(&event) {
        if prepend {
            t.entries[idx].1.insert(0, entry);
        } else {
            t.entries[idx].1.push(entry);
        }
    } else {
        t.entries.push((event, vec![entry]));
    }
    Ok(this.clone())
}

pub(super) fn ev_on(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    add_listener_impl(this, args, false, false, context)
}

pub(super) fn ev_once(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    add_listener_impl(this, args, true, false, context)
}

pub(super) fn ev_prepend(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    add_listener_impl(this, args, false, true, context)
}

pub(super) fn ev_prepend_once(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    add_listener_impl(this, args, true, true, context)
}

pub(super) fn ev_remove(this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Ok(this.clone());
    };
    let Some(tbl) = get_table_if_present(&this_obj) else {
        return Ok(this.clone());
    };
    let event = args.get_or_undefined(0);
    let Some(target_fn) = args.get_or_undefined(1).as_object() else {
        return Ok(this.clone());
    };
    let mut t = tbl.downcast_mut::<EventTable>().unwrap();
    if let Some(idx) = t.find_idx(event) {
        let list = &mut t.entries[idx].1;
        if let Some(pos) = list.iter().position(|e| e.callback == target_fn) {
            list.remove(pos);
        }
        if list.is_empty() {
            t.entries.swap_remove(idx);
        }
    }
    Ok(this.clone())
}

pub(super) fn ev_remove_all(this: &JsValue, args: &[JsValue], _context: &mut Context) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Ok(this.clone());
    };
    let Some(tbl) = get_table_if_present(&this_obj) else {
        return Ok(this.clone());
    };
    let event = args.get_or_undefined(0);
    let mut t = tbl.downcast_mut::<EventTable>().unwrap();
    if event.is_undefined() {
        t.entries.clear();
    } else if let Some(idx) = t.find_idx(event) {
        t.entries.swap_remove(idx);
    }
    Ok(this.clone())
}

pub(super) fn ev_emit(this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Ok(JsValue::from(false));
    };
    let event = args.get_or_undefined(0);
    let call_args = if args.len() > 1 { &args[1..] } else { &[] };

    let Some(tbl) = get_table_if_present(&this_obj) else {
        return unhandled_if_error(event, call_args, context);
    };

    // Fast path: stack snapshot up to 4 listeners without heap allocation.
    enum Dispatch {
        Empty,
        One(JsObject),
        Small([Option<JsObject>; 4], usize),
        Many(Vec<JsObject>),
    }

    let dispatch = {
        let mut t = tbl.downcast_mut::<EventTable>().unwrap();
        let Some(idx) = t.find_idx(event) else {
            return unhandled_if_error(event, call_args, context);
        };
        let list = &mut t.entries[idx].1;
        let len = list.len();
        if len == 0 {
            Dispatch::Empty
        } else if len == 1 {
            let cb = list[0].callback.clone();
            if list[0].once {
                t.entries.swap_remove(idx);
            }
            Dispatch::One(cb)
        } else if len <= 4 {
            let mut arr: [Option<JsObject>; 4] = [None, None, None, None];
            let mut any_once = false;
            for (i, e) in list.iter().enumerate() {
                arr[i] = Some(e.callback.clone());
                if e.once {
                    any_once = true;
                }
            }
            if any_once {
                list.retain(|e| !e.once);
                if list.is_empty() {
                    t.entries.swap_remove(idx);
                }
            }
            Dispatch::Small(arr, len)
        } else {
            let mut vec = Vec::with_capacity(len);
            let mut any_once = false;
            for e in list.iter() {
                vec.push(e.callback.clone());
                if e.once {
                    any_once = true;
                }
            }
            if any_once {
                list.retain(|e| !e.once);
                if list.is_empty() {
                    t.entries.swap_remove(idx);
                }
            }
            Dispatch::Many(vec)
        }
    };

    match dispatch {
        Dispatch::Empty => unhandled_if_error(event, call_args, context),
        Dispatch::One(cb) => {
            cb.call(this, call_args, context)?;
            Ok(JsValue::from(true))
        }
        Dispatch::Small(arr, len) => {
            for slot in arr.into_iter().take(len) {
                if let Some(cb) = slot {
                    cb.call(this, call_args, context)?;
                }
            }
            Ok(JsValue::from(true))
        }
        Dispatch::Many(vec) => {
            for cb in vec {
                cb.call(this, call_args, context)?;
            }
            Ok(JsValue::from(true))
        }
    }
}

#[cold]
fn unhandled_if_error(
    event: &JsValue,
    call_args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    if let Some(s) = event.as_string() {
        if s == JsStr::latin1(b"error") {
            let err_val = call_args.first().cloned().unwrap_or(JsValue::undefined());
            if err_val.as_object().is_some_and(|o| o.is::<boa_engine::builtins::error::Error>()) {
                return Err(boa_engine::JsError::from_opaque(err_val));
            }
            let msg = err_val
                .to_string(context)
                .map(|s| s.to_std_string_escaped())
                .unwrap_or_else(|_| "undefined".to_owned());
            return Err(JsNativeError::error()
                .with_message(format!("Unhandled error. ({msg})"))
                .into());
        }
    }
    Ok(JsValue::from(false))
}

pub(super) fn ev_listener_count(
    this: &JsValue,
    args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Ok(JsValue::from(0));
    };
    let Some(tbl) = get_table_if_present(&this_obj) else {
        return Ok(JsValue::from(0));
    };
    let event = args.get_or_undefined(0);
    let t = tbl.downcast_ref::<EventTable>().unwrap();
    let count = t.find_idx(event).map_or(0, |i| t.entries[i].1.len());
    Ok(JsValue::from(count as i32))
}

pub(super) fn ev_listeners(
    this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Ok(JsArray::new(context).into());
    };
    let Some(tbl) = get_table_if_present(&this_obj) else {
        return Ok(JsArray::new(context).into());
    };
    let event = args.get_or_undefined(0);
    let fns: Vec<JsValue> = {
        let t = tbl.downcast_ref::<EventTable>().unwrap();
        match t.find_idx(event) {
            Some(i) => t.entries[i].1.iter().map(|e| e.callback.clone().into()).collect(),
            None => Vec::new(),
        }
    };
    Ok(JsArray::from_iter(fns, context).into())
}

pub(super) fn ev_event_names(
    this: &JsValue,
    _args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let Some(this_obj) = this.as_object() else {
        return Ok(JsArray::new(context).into());
    };
    let Some(tbl) = get_table_if_present(&this_obj) else {
        return Ok(JsArray::new(context).into());
    };
    let names: Vec<JsValue> = {
        let t = tbl.downcast_ref::<EventTable>().unwrap();
        t.entries.iter().map(|(k, _)| k.clone()).collect()
    };
    Ok(JsArray::from_iter(names, context).into())
}

pub(super) fn ev_set_max_listeners(
    this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    if let Some(this_obj) = this.as_object() {
        if let Ok(n) = args.get_or_undefined(0).to_i32(context) {
            let tbl = get_or_init_table(&this_obj, context)?;
            tbl.downcast_mut::<EventTable>().unwrap().max_listeners = Some(n);
        }
    }
    Ok(this.clone())
}

pub(super) fn ev_get_max_listeners(
    this: &JsValue,
    _args: &[JsValue],
    _context: &mut Context,
) -> JsResult<JsValue> {
    if let Some(this_obj) = this.as_object() {
        if let Some(tbl) = get_table_if_present(&this_obj) {
            if let Some(n) = tbl.downcast_ref::<EventTable>().unwrap().max_listeners {
                return Ok(JsValue::from(n));
            }
        }
    }
    Ok(JsValue::from(10))
}

pub(super) fn install_events_natives(context: &mut Context) -> JsResult<()> {
    let fns: &[(&str, usize, NativeFunction)] = &[
        ("__ggsEvOn", 2, NativeFunction::from_fn_ptr(ev_on)),
        ("__ggsEvOnce", 2, NativeFunction::from_fn_ptr(ev_once)),
        ("__ggsEvPrepend", 2, NativeFunction::from_fn_ptr(ev_prepend)),
        ("__ggsEvPrependOnce", 2, NativeFunction::from_fn_ptr(ev_prepend_once)),
        ("__ggsEvRemove", 2, NativeFunction::from_fn_ptr(ev_remove)),
        ("__ggsEvRemoveAll", 1, NativeFunction::from_fn_ptr(ev_remove_all)),
        ("__ggsEvEmit", 1, NativeFunction::from_fn_ptr(ev_emit)),
        ("__ggsEvCount", 1, NativeFunction::from_fn_ptr(ev_listener_count)),
        ("__ggsEvListeners", 1, NativeFunction::from_fn_ptr(ev_listeners)),
        ("__ggsEvNames", 0, NativeFunction::from_fn_ptr(ev_event_names)),
        ("__ggsEvSetMax", 1, NativeFunction::from_fn_ptr(ev_set_max_listeners)),
        ("__ggsEvGetMax", 0, NativeFunction::from_fn_ptr(ev_get_max_listeners)),
    ];
    for (name, len, func) in fns {
        let f = boa_engine::object::FunctionObjectBuilder::new(context.realm(), func.clone())
            .name(JsString::from(*name))
            .length(*len)
            .constructor(false)
            .build();
        context
            .global_object()
            .set(key(name), f, false, context)?;
    }
    // Also expose helper to pre-init `_events` in `new EventEmitter()` if desired.
    let _ = key("_events");
    Ok(())
}
