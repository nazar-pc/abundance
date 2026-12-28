#[cfg(test)]
mod tests;

use crate::chiapos::constants::{PARAM_BC, PARAM_M};
use crate::chiapos::table::REDUCED_BUCKET_SIZE;
use crate::chiapos::table::left_targets::LeftTargets;
use crate::chiapos::table::types::{Position, R};
use core::mem::MaybeUninit;

pub(super) struct Rmap {
    /// `1` for each `r` that was added, `0` for the rest
    presence: [u8; const { usize::from(PARAM_BC) }],
    /// Pointers into `positions`, only initialized for `r`s that were added
    pointers: [MaybeUninit<u16>; const { usize::from(PARAM_BC) }],
    positions: [[Position; 2]; REDUCED_BUCKET_SIZE],
    next_pointer: u16,
}

impl Rmap {
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) fn new() -> Self {
        Self {
            presence: [0; _],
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
        let presence = unsafe { self.presence.get_unchecked_mut(usize::from(r)) };
        // SAFETY: Guaranteed by function contract
        let pointer = unsafe { self.pointers.get_unchecked_mut(usize::from(r)) };

        if *presence == 0 {
            *presence = 1;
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

    /// Bit `m` is set if the target of `r` with this `m` was added.
    ///
    /// Almost all targets are missing and those that are not are impossible to predict, so there
    /// are no branches here. A single chain of dependent operations is intentional, otherwise the
    /// compiler vectorizes it by moving targets out of SIMD registers and bytes into them one by
    /// one, which is slower.
    ///
    /// # Safety
    /// `r` must be in the range `0..PARAM_BC`
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(super) unsafe fn matching_ms(&self, left_targets: &LeftTargets, r: R) -> u64 {
        const {
            assert!(PARAM_M == u64::BITS.strict_cast::<u16>());
        }

        let mut ms = 0;

        for r_target in left_targets.calculate(r).into_iter().rev() {
            // SAFETY: Targets are always limited to `PARAM_BC`
            let presence = *unsafe { self.presence.get_unchecked(usize::from(r_target)) };
            ms = (ms << 1) | u64::from(presence);
        }

        ms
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
