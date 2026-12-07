//! This module implements the `StringIterator` object.
//!
//! More information:
//!  - [ECMAScript reference][spec]
//!
//! [spec]: https://tc39.es/ecma262/#sec-string-iterator-objects

use crate::{
    Context, JsData, JsResult, JsString, JsValue,
    builtins::{BuiltInBuilder, IntrinsicObject, iterable::create_iter_result_object},
    context::intrinsics::Intrinsics,
    error::JsNativeError,
    js_string,
    object::JsObject,
    property::Attribute,
    realm::Realm,
    symbol::JsSymbol,
};
use boa_gc::{Finalize, Trace};

/// The `StringIterator` object represents an iteration over a string. It implements the iterator protocol.
///
/// More information:
///  - [ECMAScript reference][spec]
///
/// [spec]: https://tc39.es/ecma262/#sec-string-iterator-objects
#[derive(Debug, Clone, Finalize, Trace, JsData)]
pub(crate) struct StringIterator {
    string: JsString,
    next_index: usize,
}

impl IntrinsicObject for StringIterator {
    fn init(realm: &Realm) {
        BuiltInBuilder::with_intrinsic::<Self>(realm)
            .prototype(
                realm
                    .intrinsics()
                    .objects()
                    .iterator_prototypes()
                    .iterator(),
            )
            .static_method(Self::next, js_string!("next"), 0)
            .static_property(
                JsSymbol::to_string_tag(),
                js_string!("String Iterator"),
                Attribute::CONFIGURABLE,
            )
            .build();
    }

    fn get(intrinsics: &Intrinsics) -> JsObject {
        intrinsics.objects().iterator_prototypes().string()
    }
}

impl StringIterator {
    /// Create a new `StringIterator`.
    pub(crate) fn create_string_iterator(string: JsString, context: &mut Context) -> JsObject {
        JsObject::from_proto_and_data_with_shared_shape(
            context.root_shape(),
            context
                .intrinsics()
                .objects()
                .iterator_prototypes()
                .string(),
            Self {
                string,
                next_index: 0,
            },
        )
    }

    /// GGS-patch: advance the iterator directly without invoking JS `String.prototype.substring`,
    /// returning a zero-alloc static Latin1 `JsString` for U+0000..=U+00FF code points.
    #[inline]
    pub(crate) fn step_value(&mut self) -> Option<JsString> {
        let len = self.string.len();
        let position = self.next_index;
        if position >= len {
            self.string = js_string!();
            return None;
        }
        let code_point = self.string.code_point_at(position);
        self.next_index = position + code_point.code_unit_count();
        if let Some(ch) = code_point.as_char()
            && let Ok(byte) = u8::try_from(ch as u32)
        {
            return Some(JsString::from_latin1_byte(byte));
        }
        let sub = self
            .string
            .as_str()
            .get(position..self.next_index)
            .expect("code point slice must be in bounds");
        Some(JsString::from(sub))
    }

    /// `StringIterator.prototype.next( )`
    pub(crate) fn next(this: &JsValue, _: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
        let object = this.as_object();
        let mut string_iterator = object
            .as_ref()
            .and_then(JsObject::downcast_mut::<Self>)
            .ok_or_else(|| JsNativeError::typ().with_message("`this` is not an ArrayIterator"))?;

        match string_iterator.step_value() {
            Some(result_string) => Ok(create_iter_result_object(
                result_string.into(),
                false,
                context,
            )),
            None => Ok(create_iter_result_object(
                JsValue::undefined(),
                true,
                context,
            )),
        }
    }
}
