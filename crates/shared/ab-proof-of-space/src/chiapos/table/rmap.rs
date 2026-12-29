pub(super) mod presence;
#[cfg(test)]
mod tests;

use crate::chiapos::constants::PARAM_BC;
use crate::chiapos::table::REDUCED_BUCKET_SIZE;
use crate::chiapos::table::left_targets::LeftTargets;
use crate::chiapos::table::rmap::presence::Presence;
use crate::chiapos::table::types::{Position, R};
use core::mem::MaybeUninit;

pub(super) struct Rmap<RPresence> {
    /// `r`s that were added
    presence: RPresence,
    /// Pointers into `positions`, only initialized for `r`s that were added
    pointers: [MaybeUninit<u16>; const { usize::from(PARAM_BC) }],
    positions: [[Position; 2]; REDUCED_BUCKET_SIZE],
    next_pointer: u16,
}

impl<RPresence> Rmap<RPresence>
where
    RPresence: Presence,
{
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) fn new() -> Self {
        Self {
            presence: RPresence::EMPTY,
            pointers: [MaybeUninit::uninit(); _],
            positions: [[Position::SENTINEL; 2]; _],
            next_pointer: 0,
        }
    }

    /// # Safety
    /// `r` must be in the range `0..PARAM_BC`, there must be at most [`REDUCED_BUCKET_SIZE`] items
    /// inserted
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) unsafe fn add(&mut self, r: R, position: Position) {
        // SAFETY: Guaranteed by function contract
        let was_present = unsafe { self.presence.add(r) };
        // SAFETY: Guaranteed by function contract
        let pointer = unsafe { self.pointers.get_unchecked_mut(usize::from(r)) };

        if !was_present {
            pointer.write(self.next_pointer);
            // SAFETY: It is guaranteed by the function contract that the number of added elements
            // will never exceed `REDUCED_BUCKET_SIZE`, hence allocated pointers will always be
            // within bounds
            let positions = unsafe {
                self.positions
                    .get_unchecked_mut(usize::from(self.next_pointer))
            };
            positions[0] = position;
            self.next_pointer += 1;
            return;
        }

        // SAFETY: `r` is present, so its pointer is initialized and valid
        let positions = unsafe {
            self.positions
                .get_unchecked_mut(usize::from(pointer.assume_init()))
        };
        // The same `r` can appear in the table multiple times, one duplicate is supported here
        if positions[1] == Position::SENTINEL {
            positions[1] = position;
        }
    }

    /// Must be called after the last call to [`Self::add()`] and before the first call to
    /// [`Self::matching_ms()`]
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) fn finish(&mut self) {
        self.presence.finish();
    }

    /// Bit `m` is set if the target of `r` with this `m` was added.
    ///
    /// # Safety
    /// `r` must be in the range `0..PARAM_BC`
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) unsafe fn matching_ms(&self, left_targets: &LeftTargets, r: R) -> u64 {
        // SAFETY: Guaranteed by function contract
        unsafe { self.presence.matching_ms(left_targets, r) }
    }

    /// # Safety
    /// `r` must have been added before
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) unsafe fn get(&self, r: R) -> [Position; 2] {
        // SAFETY: Guaranteed by function contract
        let pointer = unsafe { self.pointers.get_unchecked(usize::from(r)).assume_init() };

        // SAFETY: Internal pointers are always valid
        *unsafe { self.positions.get_unchecked(usize::from(pointer)) }
    }
}
