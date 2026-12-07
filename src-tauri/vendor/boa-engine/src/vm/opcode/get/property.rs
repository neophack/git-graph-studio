use crate::{
    Context, JsResult,
    builtins::typed_array::TypedArray,
    object::{internal_methods::InternalMethodPropertyContext, shape::slot::SlotAttributes},
    property::PropertyKey,
    string::StaticJsStrings,
    vm::opcode::{Operation, VaryingOperand},
};

/// `GetPropertyByName` implements the Opcode Operation for `Opcode::GetPropertyByName`
///
/// Operation:
///  - Get a property by name from an object an push it on the stack.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GetPropertyByName;

impl GetPropertyByName {
    #[inline(always)]
    pub(crate) fn operation(
        (dst, receiver, value, index): (
            VaryingOperand,
            VaryingOperand,
            VaryingOperand,
            VaryingOperand,
        ),
        context: &mut Context,
    ) -> JsResult<()> {
        // GGS-patch: avoid cloning `receiver` and `object` on the hot object+IC-hit path,
        // and look up primitive string `.length` / prototype methods directly on
        // `%String.prototype%` without allocating a boxed `String` object per access.
        let val = context.vm.get_register(value.into());
        let object = match val.as_object() {
            Some(obj) => obj,
            None => {
                if let Some(s) = val.as_string() {
                    let ic = &context.vm.frame().code_block().ic[usize::from(index)];
                    if ic.name == StaticJsStrings::LENGTH {
                        context.vm.set_register(dst.into(), s.len().into());
                        return Ok(());
                    }
                    let is_digit = matches!(
                        ic.name.get(0),
                        Some(b) if (u16::from(b'0')..=u16::from(b'9')).contains(&b)
                    );
                    if !ic.name.is_empty() && !is_digit {
                        let string_proto =
                            context.intrinsics().constructors().string().prototype();
                        let proto_borrowed = string_proto.borrow();
                        if let Some((shape, slot)) = ic.match_or_reset(proto_borrowed.shape()) {
                            let mut result = if slot.attributes.contains(SlotAttributes::PROTOTYPE)
                            {
                                let prototype =
                                    shape.prototype().expect("prototype should have value");
                                let prototype = prototype.borrow();
                                prototype.properties().storage[slot.index as usize].clone()
                            } else {
                                proto_borrowed.properties().storage[slot.index as usize].clone()
                            };
                            drop(proto_borrowed);
                            if slot.attributes.has_get() && result.is_object() {
                                let receiver = context.vm.get_register(receiver.into()).clone();
                                result = result.as_object().expect("should contain getter").call(
                                    &receiver,
                                    &[],
                                    context,
                                )?;
                            }
                            context.vm.set_register(dst.into(), result);
                            return Ok(());
                        }
                        let shape_seen = proto_borrowed.shape().clone();
                        drop(proto_borrowed);

                        let receiver = context.vm.get_register(receiver.into()).clone();
                        let key: PropertyKey = ic.name.clone().into();
                        let prop_ctx = &mut InternalMethodPropertyContext::new(context);
                        let result = string_proto.__get__(&key, receiver, prop_ctx)?;
                        let slot = *prop_ctx.slot();
                        if slot.is_cachable() {
                            let ic = &context.vm.frame().code_block.ic[usize::from(index)];
                            ic.set(&shape_seen, slot);
                        }
                        context.vm.set_register(dst.into(), result);
                        return Ok(());
                    }
                }
                val.clone().to_object(context)?
            }
        };

        let ic = &context.vm.frame().code_block().ic[usize::from(index)];
        let object_borrowed = object.borrow();
        if let Some((shape, slot)) = ic.match_or_reset(object_borrowed.shape()) {
            let mut result = if slot.attributes.contains(SlotAttributes::PROTOTYPE) {
                let prototype = shape.prototype().expect("prototype should have value");
                let prototype = prototype.borrow();
                prototype.properties().storage[slot.index as usize].clone()
            } else {
                object_borrowed.properties().storage[slot.index as usize].clone()
            };

            drop(object_borrowed);
            if slot.attributes.has_get() && result.is_object() {
                let receiver = context.vm.get_register(receiver.into()).clone();
                result = result.as_object().expect("should contain getter").call(
                    &receiver,
                    &[],
                    context,
                )?;
            }
            context.vm.set_register(dst.into(), result);
            return Ok(());
        }

        // GGS-patch: the slot describes the shape the lookup SAW — a getter it runs may
        // reshape the object (a lazy property redefining itself as data), and caching the
        // post-getter shape with the pre-getter slot poisons every later read of that
        // layout ("not a callable function" on a plain value).
        let shape_seen = object_borrowed.shape().clone();
        drop(object_borrowed);

        let receiver = context.vm.get_register(receiver.into()).clone();
        let key: PropertyKey = ic.name.clone().into();

        let context = &mut InternalMethodPropertyContext::new(context);
        let result = object.__get__(&key, receiver, context)?;

        // Cache the property.
        let slot = *context.slot();
        if slot.is_cachable() {
            let ic = &context.vm.frame().code_block.ic[usize::from(index)];
            ic.set(&shape_seen, slot);
        }

        context.vm.set_register(dst.into(), result);
        Ok(())
    }
}

impl Operation for GetPropertyByName {
    const NAME: &'static str = "GetPropertyByName";
    const INSTRUCTION: &'static str = "INST - GetPropertyByName";
    const COST: u8 = 4;
}

/// `GetPropertyByValue` implements the Opcode Operation for `Opcode::GetPropertyByValue`
///
/// Operation:
///  - Get a property by value from an object an push it on the stack.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GetPropertyByValue;

impl GetPropertyByValue {
    #[inline(always)]
    pub(crate) fn operation(
        (dst, key, receiver, object): (
            VaryingOperand,
            VaryingOperand,
            VaryingOperand,
            VaryingOperand,
        ),
        context: &mut Context,
    ) -> JsResult<()> {
        // GGS-patch: fast path for non-negative integer indexing on dense `Array` and
        // `TypedArray` before `to_property_key` / `to_object`.
        let key_val = context.vm.get_register(key.into());
        let obj_val = context.vm.get_register(object.into());
        if let Some(index) = key_val.as_i32().filter(|&i| i >= 0)
            && let Some(object) = obj_val.as_object()
        {
            if object.is_array() {
                let object_borrowed = object.borrow();
                if let Some(element) = object_borrowed
                    .properties()
                    .get_dense_property(index as u32)
                {
                    context.vm.set_register(dst.into(), element);
                    return Ok(());
                }
            } else if let Some(ta) = object.downcast_ref::<TypedArray>() {
                let element = ta.get_element_fast(index as usize);
                context.vm.set_register(dst.into(), element);
                return Ok(());
            }
        }

        let key = key_val.clone();
        let object = obj_val.clone();
        let object = object.to_object(context)?;
        let key = key.to_property_key(context)?;

        // Fast Path
        if object.is_array()
            && let PropertyKey::Index(index) = &key
        {
            let object_borrowed = object.borrow();
            if let Some(element) = object_borrowed.properties().get_dense_property(index.get()) {
                context.vm.set_register(dst.into(), element);
                return Ok(());
            }
        }

        let receiver = context.vm.get_register(receiver.into());

        // Slow path:
        let result = object.__get__(
            &key,
            receiver.clone(),
            &mut InternalMethodPropertyContext::new(context),
        )?;

        context.vm.set_register(dst.into(), result);
        Ok(())
    }
}

impl Operation for GetPropertyByValue {
    const NAME: &'static str = "GetPropertyByValue";
    const INSTRUCTION: &'static str = "INST - GetPropertyByValue";
    const COST: u8 = 4;
}

/// `GetPropertyByValuePush` implements the Opcode Operation for `Opcode::GetPropertyByValuePush`
///
/// Operation:
///  - Get a property by value from an object an push the key and value on the stack.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GetPropertyByValuePush;

impl GetPropertyByValuePush {
    #[inline(always)]
    pub(crate) fn operation(
        (dst, key, receiver, object): (
            VaryingOperand,
            VaryingOperand,
            VaryingOperand,
            VaryingOperand,
        ),
        context: &mut Context,
    ) -> JsResult<()> {
        let key_value = context.vm.get_register(key.into()).clone();
        let object = context.vm.get_register(object.into()).clone();
        let object = object.to_object(context)?;
        let key_value = key_value.to_property_key(context)?;

        // Fast Path
        if object.is_array()
            && let PropertyKey::Index(index) = &key_value
        {
            let object_borrowed = object.borrow();
            if let Some(element) = object_borrowed.properties().get_dense_property(index.get()) {
                context.vm.set_register(key.into(), key_value.into());
                context.vm.set_register(dst.into(), element);
                return Ok(());
            }
        }

        let receiver = context.vm.get_register(receiver.into());

        // Slow path:
        let result = object.__get__(
            &key_value,
            receiver.clone(),
            &mut InternalMethodPropertyContext::new(context),
        )?;

        context.vm.set_register(key.into(), key_value.into());
        context.vm.set_register(dst.into(), result);
        Ok(())
    }
}

impl Operation for GetPropertyByValuePush {
    const NAME: &'static str = "GetPropertyByValuePush";
    const INSTRUCTION: &'static str = "INST - GetPropertyByValuePush";
    const COST: u8 = 4;
}
