use std::cell::Cell;

use boa_gc::GcRefCell;
use boa_macros::{Finalize, Trace};

use crate::{
    JsString,
    object::shape::{Shape, WeakShape, slot::Slot},
};

#[cfg(test)]
mod tests;

/// Number of shapes cached per property access site (4-way Polymorphic Inline Cache).
const PIC_SIZE: usize = 4;

/// A 4-way polymorphic inline cache entry for a property access.
///
/// GGS-patch: upgraded from a 1-slot monomorphic IC (which thrashed on every bimorphic /
/// polymorphic access and called `borrow_mut()` + `WeakShape::upgrade()` on every hit) to
/// a 4-way PIC with a lock-free `Cell<[usize; 4]>` shape-address pre-filter and a
/// read-only `borrow()` on hit.
#[derive(Clone, Debug, Trace, Finalize)]
pub(crate) struct InlineCache {
    /// The property that is accessed.
    pub(crate) name: JsString,

    /// Up to `PIC_SIZE` cached `WeakShape`s (traced by GC).
    pub(crate) shapes: GcRefCell<[Option<WeakShape>; PIC_SIZE]>,

    /// Matching `Slot` metadata for each cached shape (plain `Copy` value, no GC pointers).
    #[unsafe_ignore_trace]
    pub(crate) slots: [Cell<Option<Slot>>; PIC_SIZE],

    /// Raw `Shape::to_addr_usize()` mirrors (`0` = empty) scanned in registers before
    /// touching `GcRefCell`.
    #[unsafe_ignore_trace]
    pub(crate) addrs: Cell<[usize; PIC_SIZE]>,

    /// Round-robin eviction cursor when all `PIC_SIZE` entries are occupied.
    #[unsafe_ignore_trace]
    pub(crate) next_evict: Cell<u8>,
}

impl InlineCache {
    pub(crate) const fn new(name: JsString) -> Self {
        Self {
            name,
            shapes: GcRefCell::new([const { None }; PIC_SIZE]),
            slots: [const { Cell::new(None) }; PIC_SIZE],
            addrs: Cell::new([0; PIC_SIZE]),
            next_evict: Cell::new(0),
        }
    }

    #[inline]
    pub(crate) fn set(&self, shape: &Shape, slot: Slot) {
        let addr = shape.to_addr_usize();
        let mut addrs = self.addrs.get();
        let mut target = None;
        for (i, &existing) in addrs.iter().enumerate() {
            if existing == addr {
                target = Some(i);
                break;
            }
        }
        let idx = target.unwrap_or_else(|| {
            if let Some(empty) = addrs.iter().position(|&a| a == 0) {
                empty
            } else {
                let cursor = (self.next_evict.get() as usize) % PIC_SIZE;
                self.next_evict.set(((cursor + 1) % PIC_SIZE) as u8);
                cursor
            }
        });
        addrs[idx] = addr;
        self.addrs.set(addrs);
        self.slots[idx].set(Some(slot));
        self.shapes.borrow_mut()[idx] = Some(shape.into());
    }

    /// Returns `Some((Shape, Slot))` if any cached entry matches `shape`.
    ///
    /// Fast path scans 4 `usize` addresses in registers (zero `GcRefCell` borrows on miss,
    /// read-only `borrow()` on hit). Stale weak entries are cleared lazily.
    #[inline(always)]
    pub(crate) fn match_or_reset(&self, shape: &Shape) -> Option<(Shape, Slot)> {
        let target_addr = shape.to_addr_usize();
        let addrs = self.addrs.get();
        let hit = if addrs[0] == target_addr {
            0
        } else if addrs[1] == target_addr {
            1
        } else if addrs[2] == target_addr {
            2
        } else if addrs[3] == target_addr {
            3
        } else {
            return None;
        };

        let upgraded = {
            let shapes = self.shapes.borrow();
            if let (Some(weak), Some(slot)) = (shapes[hit].as_ref(), self.slots[hit].get()) {
                weak.upgrade()
                    .filter(|s| s.to_addr_usize() == target_addr)
                    .map(|s| (s, slot))
            } else {
                None
            }
        };
        if upgraded.is_some() {
            return upgraded;
        }
        let mut new_addrs = addrs;
        new_addrs[hit] = 0;
        self.addrs.set(new_addrs);
        self.slots[hit].set(None);
        self.shapes.borrow_mut()[hit] = None;
        None
    }
}
