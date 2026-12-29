use crate::chiapos::constants::PARAM_BC;
use crate::chiapos::table::left_targets::LeftTargets;
use crate::chiapos::table::rmap::Rmap;
use crate::chiapos::table::rmap::presence::{Presence, PresenceBytes, PresenceRows};
use crate::chiapos::table::types::{Position, R};

#[test]
fn test_rmap_basic() {
    test_rmap_basic_impl::<PresenceBytes>();
    test_rmap_basic_impl::<PresenceRows>();
}

fn test_rmap_basic_impl<RPresence>()
where
    RPresence: Presence,
{
    let mut rmap = Rmap::<RPresence>::new();

    // SAFETY: All `r` values are in `0..PARAM_BC` range and added before they are read
    unsafe {
        rmap.add(R::from(0), Position::from(100));
        assert_eq!(
            rmap.get(R::from(0)),
            [Position::from(100), Position::SENTINEL]
        );

        rmap.add(R::from(0), Position::from(101));
        assert_eq!(
            rmap.get(R::from(0)),
            [Position::from(100), Position::from(101)]
        );

        // Ignored as duplicate `r`
        rmap.add(R::from(0), Position::from(102));
        assert_eq!(
            rmap.get(R::from(0)),
            [Position::from(100), Position::from(101)]
        );

        rmap.add(R::from(1), Position::from(200));
        assert_eq!(
            rmap.get(R::from(1)),
            [Position::from(200), Position::SENTINEL]
        );
    }
}

#[test]
fn test_rmap_zero_when_full() {
    let mut rmap = Rmap::<PresenceBytes>::new();

    // SAFETY: All `r` values are in `0..PARAM_BC` range and added before they are read
    unsafe {
        rmap.add(R::from(3), Position::from(500));
        rmap.add(R::from(3), Position::from(501));
        // Ignored as duplicate `r`
        rmap.add(R::from(3), Position::from(0));
        assert_eq!(
            rmap.get(R::from(3)),
            [Position::from(500), Position::from(501)]
        );
    }
}

#[test]
fn test_rmap_matching_ms() {
    test_rmap_matching_ms_impl::<PresenceBytes>();
    test_rmap_matching_ms_impl::<PresenceRows>();
}

fn test_rmap_matching_ms_impl<RPresence>()
where
    RPresence: Presence,
{
    for odd_parity in [false, true] {
        let left_targets = LeftTargets::new(odd_parity);

        for r in [0, 1, 126, 127, 7000, PARAM_BC - 1].map(R::from) {
            let targets = left_targets.calculate(r);

            let mut rmap = Rmap::<RPresence>::new();
            rmap.finish();
            // SAFETY: `r` is in `0..PARAM_BC` range
            assert_eq!(unsafe { rmap.matching_ms(&left_targets, r) }, 0);

            for m in [0, 7, 8, 31, 32, 63_u16] {
                let target = targets[usize::from(m)];
                // SAFETY: `r` and all targets are in `0..PARAM_BC` range, `m` is in `0..PARAM_M`
                // range
                unsafe {
                    assert_eq!(left_targets.calculate_single(r, m), target);
                    rmap.add(target, Position::from(u32::from(m)));
                }
            }
            rmap.finish();

            assert_eq!(
                // SAFETY: `r` is in `0..PARAM_BC` range
                unsafe { rmap.matching_ms(&left_targets, r) },
                (1 << 0) | (1 << 7) | (1 << 8) | (1 << 31) | (1 << 32) | (1 << 63)
            );
        }
    }
}
