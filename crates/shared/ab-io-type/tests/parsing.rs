//! Tests of parsing `TrivialType` values from bytes.
//!
//! Parsing must reject bytes that are not a valid value of the type. Reading such a value is
//! undefined behavior, which Miri detects, so these tests are also run under Miri.

use ab_io_type::IoType;
use ab_io_type::alignment::Alignment;
use ab_io_type::fixed_capacity_elements::FixedCapacityElements;
use ab_io_type::maybe_data::MaybeData;
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use ab_io_type::variable_bytes::VariableBytes;
use ab_io_type::variable_elements::VariableElements;
use core::mem::MaybeUninit;
use core::num::NonZeroU32;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
struct Header {
    a: u8,
    b: [u8; 3],
    c: u32,
    d: Unaligned<u64>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
struct Tuple(u16, [u8; 2]);

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
struct Empty;

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(transparent)]
struct Newtype(u32);

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
struct Nested {
    header: Header,
    newtype: Newtype,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(u8)]
enum Ctx {
    A,
    B,
    C,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
struct WithCtx {
    value: u8,
    ctx: Ctx,
    rest: [u8; 2],
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
struct WithBool {
    value: u8,
    flag: bool,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(u8)]
enum Msg {
    A([u8; 3]),
    B(u8, Unaligned<u16>),
    C { flag: bool, ctx: Ctx, rest: u8 },
}

/// Number of times the parsing step of [`Counted`] was called
static COUNTED_PARSES: AtomicUsize = AtomicUsize::new(0);

/// Zero-sized type that counts how many times its parsing step is called
#[derive(Debug, Copy, Clone)]
struct Counted;

// SAFETY: Zero-sized, so there is no padding, no uninitialized byte and no interior mutability, and
// the parsing step returns a reference to the beginning of `bytes` and all of `bytes` after it
unsafe impl TrivialType for Counted {
    const ALIGNMENT: Alignment = <() as TrivialType>::ALIGNMENT;
    const METADATA: &[u8] = <() as TrivialType>::METADATA;

    unsafe fn parse_step<const ALIGNED: bool>(bytes: &[u8]) -> Option<(&Unaligned<Self>, &[u8])> {
        COUNTED_PARSES.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `Unaligned<Self>` is zero-sized with alignment 1, so any pointer into `bytes` is
        // a valid reference to it
        let value = unsafe { &*bytes.as_ptr().cast::<Unaligned<Self>>() };
        Some((value, bytes))
    }
}

/// `u32` other than `u32::MAX`, which `unsafe` code relies on
#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
#[trivial_type(validate = Self::is_valid)]
struct NonMax {
    value: u32,
}

impl NonMax {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "`validate` functions take a reference"
    )]
    const fn is_valid(&self) -> bool {
        self.value != u32::MAX
    }

    fn plus_one(self) -> NonZeroU32 {
        // SAFETY: `value` is not `u32::MAX` (type invariant), so adding one doesn't wrap to zero
        unsafe { NonZeroU32::new_unchecked(self.value.wrapping_add(1)) }
    }
}

/// Variant `A` holds a value below 10
#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(u8)]
#[trivial_type(validate = Self::is_valid)]
enum Bounded {
    A(u8),
    B(u8),
}

impl Bounded {
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "`validate` functions take a reference"
    )]
    const fn is_valid(&self) -> bool {
        match *self {
            Self::A(byte) => byte < 10,
            Self::B(_) => true,
        }
    }
}

/// Address of the last value [`Located`] was validated at
static LOCATED_AT: AtomicUsize = AtomicUsize::new(0);

/// Accepts every value, but records the address of the value its `validate` function gets
#[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
#[repr(C)]
#[trivial_type(validate = Self::is_valid)]
struct Located {
    value: u64,
    other: u64,
}

impl Located {
    fn is_valid(&self) -> bool {
        LOCATED_AT.store(core::ptr::from_ref(self).addr(), Ordering::Relaxed);
        true
    }
}

/// Bytes aligned to 8 bytes
#[derive(Debug, PartialEq, Eq)]
#[repr(C, align(8))]
struct Aligned<const N: usize>([u8; N]);

/// Parse the beginning of `bytes`, which don't need to be aligned, returns a copy of the value and
/// the remaining bytes
fn parse<T>(bytes: &[u8]) -> Option<(T, &[u8])>
where
    T: TrivialType,
{
    let (value, remainder) = Unaligned::<T>::try_from_bytes(bytes)?;
    Some((value.as_inner(), remainder))
}

#[test]
fn integers() {
    let value = u32::from_le_bytes([1, 2, 3, 4]);
    assert_eq!(parse::<u32>(&[1, 2, 3, 4]), Some((value, &[][..])));
    assert_eq!(parse::<u32>(&[1, 2, 3, 4, 5]), Some((value, &[5][..])));
    assert_eq!(parse::<u32>(&[1, 2, 3]), None);
    assert_eq!(parse::<u32>(&[]), None);

    assert_eq!(parse::<i8>(&[0xff]), Some((-1, &[][..])));
    assert_eq!(parse::<i128>(&[0xff; 16]), Some((-1, &[][..])));
    assert_eq!(parse::<i128>(&[0xff; 15]), None);

    // Zero-sized, nothing is consumed
    assert_eq!(parse::<()>(&[]), Some(((), &[][..])));
    assert_eq!(parse::<()>(&[1]), Some(((), &[1][..])));
}

#[test]
fn arrays() {
    assert_eq!(
        parse::<[u16; 3]>(&[1, 0, 2, 0, 3, 0, 4]),
        Some(([1, 2, 3], &[4][..]))
    );
    assert_eq!(parse::<[u16; 3]>(&[1, 0, 2, 0, 3]), None);
    assert_eq!(
        parse::<[[u8; 2]; 2]>(&[1, 2, 3, 4]),
        Some(([[1, 2], [3, 4]], &[][..]))
    );
    assert_eq!(parse::<[u8; 0]>(&[1]), Some(([], &[1][..])));
    assert_eq!(parse::<[(); 3]>(&[]), Some(([(); 3], &[][..])));

    // Every element is checked
    assert_eq!(
        parse::<[Ctx; 3]>(&[0, 1, 2]),
        Some(([Ctx::A, Ctx::B, Ctx::C], &[][..]))
    );
    assert_eq!(parse::<[Ctx; 3]>(&[0, 1, 3]), None);
    assert_eq!(parse::<[Ctx; 3]>(&[3, 1, 2]), None);
}

#[test]
fn zero_sized_elements() {
    assert!(parse::<[Counted; 0]>(&[1]).is_some());
    assert_eq!(COUNTED_PARSES.load(Ordering::Relaxed), 0);

    // Elements don't consume bytes, so one of them is checked instead of all of them
    assert!(parse::<[Counted; 1_000_000]>(&[1]).is_some());
    assert_eq!(COUNTED_PARSES.load(Ordering::Relaxed), 1);
    assert!(parse::<FixedCapacityElements<Counted, 1_000_000>>(&[0; 4]).is_some());
    assert_eq!(COUNTED_PARSES.load(Ordering::Relaxed), 2);
}

#[test]
fn structs() {
    let header = Header {
        a: 1,
        b: [2, 3, 4],
        c: 5,
        d: Unaligned::new(6),
    };
    let mut bytes = header.as_bytes().to_vec();
    assert_eq!(parse::<Header>(&bytes), Some((header, &[][..])));
    assert_eq!(parse::<Header>(bytes.split_last().unwrap().1), None);
    bytes.push(9);
    assert_eq!(parse::<Header>(&bytes), Some((header, &[9][..])));

    assert_eq!(
        parse::<Tuple>(&[1, 0, 2, 3, 4]),
        Some((Tuple(1, [2, 3]), &[4][..]))
    );
    assert_eq!(parse::<Empty>(&[]), Some((Empty, &[][..])));
    assert_eq!(parse::<Empty>(&[1]), Some((Empty, &[1][..])));
    assert_eq!(parse::<Newtype>(&[1, 0, 0, 0]), Some((Newtype(1), &[][..])));
    assert_eq!(parse::<Newtype>(&[1, 0, 0]), None);

    let nested = Nested {
        header,
        newtype: Newtype(7),
    };
    assert_eq!(parse::<Nested>(nested.as_bytes()), Some((nested, &[][..])));
}

#[test]
fn struct_with_enum_field() {
    let with_ctx = WithCtx {
        value: 1,
        ctx: Ctx::C,
        rest: [3, 4],
    };
    assert_eq!(parse::<WithCtx>(&[1, 2, 3, 4]), Some((with_ctx, &[][..])));
    assert_eq!(parse::<WithCtx>(&[1, 3, 3, 4]), None);
}

#[test]
fn fieldless_enum() {
    assert_eq!(parse::<Ctx>(&[0]), Some((Ctx::A, &[][..])));
    assert_eq!(parse::<Ctx>(&[1]), Some((Ctx::B, &[][..])));
    assert_eq!(parse::<Ctx>(&[2, 7]), Some((Ctx::C, &[7][..])));
    assert_eq!(parse::<Ctx>(&[]), None);
}

/// Bytes that are not a discriminant of any variant are rejected, a cast to the enum would create
/// an invalid value
#[test]
fn invalid_discriminant() {
    assert!(parse::<Ctx>(&[3]).is_none());
    assert!(parse::<Ctx>(&[7]).is_none());
    assert!(parse::<Ctx>(&[255]).is_none());
    assert!(parse::<Msg>(&[3, 0, 0, 0]).is_none());
    assert!(parse::<Msg>(&[255, 0, 0, 0]).is_none());
}

#[test]
fn data_enum() {
    assert_eq!(
        parse::<Msg>(&[0, 1, 2, 3]),
        Some((Msg::A([1, 2, 3]), &[][..]))
    );
    assert_eq!(
        parse::<Msg>(&[1, 5, 6, 7, 8]),
        Some((
            Msg::B(5, Unaligned::new(u16::from_le_bytes([6, 7]))),
            &[8][..]
        ))
    );
    assert_eq!(
        parse::<Msg>(&[2, 1, 2, 9]),
        Some((
            Msg::C {
                flag: true,
                ctx: Ctx::C,
                rest: 9
            },
            &[][..]
        ))
    );
    assert_eq!(parse::<Msg>(&[2, 1, 2]), None);

    // An invalid field of the selected variant is rejected, the same bytes are accepted for a
    // variant whose fields accept them
    assert_eq!(parse::<Msg>(&[2, 0, 3, 9]), None);
    assert_eq!(
        parse::<Msg>(&[0, 0, 3, 9]),
        Some((Msg::A([0, 3, 9]), &[][..]))
    );
}

/// A constant named like a local of the generated parsing step doesn't change what it returns.
///
/// The parsing methods create their own references, so the step is called directly.
#[test]
fn constant_named_like_a_local() {
    #[derive(Debug, Copy, Clone, PartialEq, Eq, TrivialType)]
    #[repr(u8)]
    #[trivial_type(validate = Self::is_valid)]
    enum Single {
        Only,
    }

    impl Single {
        #[expect(
            clippy::trivially_copy_pass_by_ref,
            reason = "`validate` functions take a reference"
        )]
        const fn is_valid(&self) -> bool {
            true
        }
    }

    // Matches every value of `Single`, a binding with this name in the step would be a constant
    // pattern, and one in the wrapper of the `validate` function wouldn't compile
    #[expect(
        non_upper_case_globals,
        reason = "Named like a local of the generated step"
    )]
    const value: &Unaligned<Single> = &Unaligned::new(Single::Only);

    let bytes = [0, 1];
    // SAFETY: The unaligned flavour has no requirements
    let (parsed, remainder) = unsafe { Single::parse_step::<false>(&bytes) }.unwrap();
    assert_eq!(
        core::ptr::from_ref(parsed).cast::<u8>(),
        <[u8]>::as_ptr(&bytes)
    );
    assert!(!core::ptr::eq(parsed, value));
    assert_eq!(remainder, &[1]);
}

#[test]
fn unaligned() {
    assert_eq!(
        parse::<Unaligned<u64>>(&[1, 0, 0, 0, 0, 0, 0, 0, 2]),
        Some((Unaligned::new(1), &[2][..]))
    );
    assert_eq!(parse::<Unaligned<u64>>(&[1, 0, 0, 0, 0, 0, 0]), None);
    assert_eq!(
        parse::<Unaligned<Ctx>>(&[1]),
        Some((Unaligned::new(Ctx::B), &[][..]))
    );
    assert!(Unaligned::<Ctx>::try_from_bytes(&[3]).is_none());
    assert!(Unaligned::<Msg>::try_from_bytes(&[2, 0, 3, 9]).is_none());
}

#[test]
fn validate() {
    assert_eq!(parse::<NonMax>(&[0xff; 4]), None);
    let (value, remainder) = parse::<NonMax>(&[1, 0, 0, 0]).unwrap();
    assert!(remainder.is_empty());
    assert_eq!(value.plus_one().get(), 2);

    // Every element is checked, in every parsing method
    assert_eq!(
        parse::<[NonMax; 2]>(&[1, 0, 0, 0, 2, 0, 0, 0]),
        Some(([NonMax { value: 1 }, NonMax { value: 2 }], &[][..]))
    );
    assert_eq!(
        parse::<[NonMax; 2]>(&[1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]),
        None
    );
    assert_eq!(parse::<Unaligned<NonMax>>(&[0xff; 4]), None);
    assert_eq!(Unaligned::<NonMax>::try_from_bytes_exact(&[0xff; 4]), None);

    // Containers check it through `try_from_ptr()`
    let mut value = u32::MAX;
    let mut ptr = NonNull::from_mut(&mut value).cast::<NonMax>();
    let mut size = 4;
    // SAFETY: Aligned, the size and capacity of `NonMax`, 4 initialized bytes that are not
    // accessed otherwise
    assert!(unsafe { MaybeData::<NonMax>::try_from_ptr(&ptr, &size, 4) }.is_none());
    // SAFETY: Aligned, the size and capacity of `NonMax`, 4 initialized bytes that are not
    // accessed otherwise
    assert!(unsafe { MaybeData::<NonMax>::try_from_mut_ptr(&mut ptr, &mut size, 4) }.is_none());

    // Enums are checked after the discriminant and fields of the variant
    assert_eq!(parse::<Bounded>(&[0, 10]), None);
    assert_eq!(parse::<Bounded>(&[0, 9]), Some((Bounded::A(9), &[][..])));
    assert_eq!(parse::<Bounded>(&[1, 10]), Some((Bounded::B(10), &[][..])));
    assert_eq!(parse::<Bounded>(&[2, 0]), None);
}

/// The `validate` function gets a reference into the bytes, unless they are parsed as the contents
/// of `Unaligned`, which copies the value, since the bytes could be unaligned
#[test]
fn validate_reference() {
    let value = Located { value: 1, other: 2 };
    let bytes = value.as_bytes();
    let address = <[u8]>::as_ptr(bytes).addr();

    assert_eq!(Located::try_from_bytes(bytes), Some((&value, &[][..])));
    assert_eq!(LOCATED_AT.load(Ordering::Relaxed), address);
    let mut words = [1_u64, 2];
    let words_address = core::ptr::from_ref(&words).addr();
    assert!(Located::try_from_bytes_mut(words.as_bytes_mut()).is_some());
    assert_eq!(LOCATED_AT.load(Ordering::Relaxed), words_address);
    let ptr = NonNull::from_ref(&value);
    // SAFETY: Aligned, the size and capacity of `Located`, 16 initialized bytes that are not
    // written to
    assert!(unsafe { Located::try_from_ptr(&ptr, &Located::SIZE, Located::SIZE) }.is_some());
    assert_eq!(LOCATED_AT.load(Ordering::Relaxed), address);

    assert!(Unaligned::<Located>::try_from_bytes(bytes).is_some());
    assert_ne!(LOCATED_AT.load(Ordering::Relaxed), address);
}

#[test]
fn booleans() {
    assert_eq!(parse::<bool>(&[0]), Some((false, &[][..])));
    assert_eq!(parse::<bool>(&[1, 2]), Some((true, &[2][..])));
    assert_eq!(parse::<bool>(&[]), None);
    // Every other byte is rejected
    for byte in 2..=u8::MAX {
        assert_eq!(parse::<bool>(&[byte]), None);
    }

    // Every element and field is checked
    assert_eq!(
        parse::<[bool; 3]>(&[1, 0, 1]),
        Some(([true, false, true], &[][..]))
    );
    assert_eq!(parse::<[bool; 3]>(&[1, 0, 2]), None);
    assert_eq!(
        parse::<Unaligned<bool>>(&[1]),
        Some((Unaligned::new(true), &[][..]))
    );
    assert_eq!(parse::<Unaligned<bool>>(&[2]), None);
    assert_eq!(
        parse::<WithBool>(&[7, 1]),
        Some((
            WithBool {
                value: 7,
                flag: true
            },
            &[][..]
        ))
    );
    assert_eq!(parse::<WithBool>(&[7, 2]), None);
    assert_eq!(parse::<Msg>(&[2, 2, 2, 9]), None);
    assert_eq!(
        parse::<Msg>(&[0, 2, 2, 9]),
        Some((Msg::A([2, 2, 9]), &[][..]))
    );

    // A value written through an exclusive reference is stored as `0` or `1`
    let mut bytes = [0];
    let (value, _remainder) = bool::try_from_bytes_mut(&mut bytes).unwrap();
    *value = true;
    assert_eq!(bytes, [1]);
}

#[test]
fn aligned_references() {
    let aligned = Aligned([1, 0, 0, 0, 0, 0, 0, 0, 2]);
    let (value, remainder) = u64::try_from_bytes(&aligned.0).unwrap();
    assert_eq!(*value, 1);
    assert_eq!(remainder, &[2]);
    assert_eq!(u64::try_from_bytes(&aligned.0[..7]), None);

    // Misaligned bytes are rejected, unless they are parsed through `Unaligned`
    let (_first, misaligned) = aligned.0.split_first().unwrap();
    assert_eq!(u64::try_from_bytes(misaligned), None);
    assert_eq!(u64::try_from_bytes_exact(misaligned), None);
    assert_eq!(
        Unaligned::<u64>::try_from_bytes(misaligned),
        Some((&Unaligned::new(2 << 56), &[][..]))
    );
    assert_eq!(
        Unaligned::<u64>::try_from_bytes_exact(misaligned),
        Some(&Unaligned::new(2 << 56))
    );

    // Types with alignment 1 are never misaligned
    assert_eq!(
        <[u8; 2]>::try_from_bytes(misaligned),
        Some((&[0, 0], &misaligned[2..]))
    );
}

#[test]
fn exact() {
    let aligned = Aligned([1, 0, 0, 0, 0, 0, 0, 0, 2]);
    assert_eq!(u64::try_from_bytes_exact(&aligned.0[..8]), Some(&1));
    assert_eq!(u64::try_from_bytes_exact(&aligned.0), None);
    assert_eq!(u64::try_from_bytes_exact(&aligned.0[..7]), None);

    // Values in misaligned bytes are parsed through `Unaligned`
    let aligned = Aligned([0, 1, 0, 0, 0, 0, 0, 0, 0, 2]);
    let Aligned(bytes) = &aligned;
    let (_first, misaligned) = bytes.split_first().unwrap();
    assert_eq!(
        Unaligned::<u64>::try_from_bytes_exact(&misaligned[..8]),
        Some(&Unaligned::new(1))
    );
    assert_eq!(Unaligned::<u64>::try_from_bytes_exact(misaligned), None);
    assert_eq!(
        Unaligned::<u64>::try_from_bytes_exact(&misaligned[..7]),
        None
    );

    let mut aligned = Aligned([1, 0, 0, 0, 0, 0, 0, 0, 2]);
    let Aligned(bytes) = &mut aligned;
    assert_eq!(u64::try_from_bytes_mut_exact(&mut bytes[..8]), Some(&mut 1));
    assert_eq!(u64::try_from_bytes_mut_exact(bytes), None);
    assert_eq!(u64::try_from_bytes_mut_exact(&mut bytes[..7]), None);

    // Zero-sized types are parsed from empty input
    assert_eq!(<()>::try_from_bytes_exact(&[]), Some(&()));
    assert_eq!(<()>::try_from_bytes_exact(&[1]), None);
    assert_eq!(<()>::try_from_bytes_mut_exact(&mut []), Some(&mut ()));
    assert_eq!(<()>::try_from_bytes_mut_exact(&mut [1]), None);
    assert_eq!(Empty::try_from_bytes_exact(&[]), Some(&Empty));
}

#[test]
fn exclusive_references() {
    let mut aligned = Aligned([0; 10]);
    let (value, remainder) = u64::try_from_bytes_mut(&mut aligned.0).unwrap();
    *value = 0x0102;
    // Both parts stay usable, interleaved writes don't invalidate each other
    remainder.fill(7);
    *value += 1;
    remainder[0] = 8;
    assert_eq!(aligned, Aligned([3, 1, 0, 0, 0, 0, 0, 0, 8, 7]));

    // Misaligned and short bytes are rejected
    let (_first, misaligned) = aligned.0.split_first_mut().unwrap();
    assert!(u64::try_from_bytes_mut(misaligned).is_none());
    assert!(u64::try_from_bytes_mut(&mut aligned.0[..7]).is_none());

    // Valid values written through the reference are parsed back
    let mut bytes = [0, 0, 0, 0];
    let (with_ctx, remainder) = WithCtx::try_from_bytes_mut(&mut bytes).unwrap();
    assert!(remainder.is_empty());
    with_ctx.ctx = Ctx::C;
    with_ctx.rest = [4, 5];
    assert_eq!(bytes, [0, 2, 4, 5]);
}

/// Types that accept every bit pattern are read with methods that only check size and alignment
#[test]
fn any_bit_pattern_references() {
    let aligned = Aligned([1, 0, 0, 0, 0, 0, 0, 0, 2]);
    let Aligned(bytes) = &aligned;
    assert_eq!(u64::from_bytes(bytes), Some((&1, &[2][..])));
    assert_eq!(u64::from_bytes(&bytes[..8]), Some((&1, &[][..])));
    assert_eq!(u64::from_bytes(&bytes[..7]), None);
    assert_eq!(u64::from_bytes_exact(&bytes[..8]), Some(&1));
    assert_eq!(u64::from_bytes_exact(bytes), None);
    assert_eq!(u64::from_bytes_exact(&bytes[..7]), None);

    // Misaligned bytes are rejected
    let (_first, misaligned) = bytes.split_first().unwrap();
    assert_eq!(u64::from_bytes(misaligned), None);
    assert_eq!(u64::from_bytes_exact(misaligned), None);

    // Types with alignment 1 are never misaligned
    assert_eq!(
        <[u8; 2]>::from_bytes(misaligned),
        Some((&[0, 0], &misaligned[2..]))
    );
    assert_eq!(
        <[u8; 8]>::from_bytes_exact(misaligned),
        Some(&[0, 0, 0, 0, 0, 0, 0, 2])
    );

    // Zero-sized types with alignment 1 are created from any bytes, which all remain, the exact
    // variant only from empty bytes
    assert_eq!(<()>::from_bytes(&[]), Some((&(), &[][..])));
    assert_eq!(<()>::from_bytes(&[1]), Some((&(), &[1][..])));
    assert_eq!(Empty::from_bytes_exact(&[]), Some(&Empty));
    assert_eq!(Empty::from_bytes_exact(&[1]), None);

    // Zero-sized types with a larger alignment are only created from aligned bytes
    assert_eq!(<[u64; 0]>::from_bytes(bytes), Some((&[], &bytes[..])));
    assert_eq!(<[u64; 0]>::from_bytes(misaligned), None);
}

/// Types that accept every bit pattern are read from unaligned memory through `Unaligned`, which
/// only checks the size
#[test]
fn any_bit_pattern_unaligned_reads() {
    let aligned = Aligned([0, 1, 0, 0, 0, 0, 0, 0, 0, 2]);
    let Aligned(bytes) = &aligned;
    let (_first, misaligned) = bytes.split_first().unwrap();
    assert_eq!(
        Unaligned::<u64>::from_bytes(misaligned),
        Some((&Unaligned::new(1), &[2][..]))
    );
    assert_eq!(Unaligned::<u64>::from_bytes(&misaligned[..7]), None);
    assert_eq!(
        Unaligned::<u64>::from_bytes_exact(&misaligned[..8]),
        Some(&Unaligned::new(1))
    );
    assert_eq!(Unaligned::<u64>::from_bytes_exact(misaligned), None);
    assert_eq!(Unaligned::<u64>::from_bytes_exact(&misaligned[..7]), None);

    let bytes = [1, 2, 3, 4, 5, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0, 7];
    let header = Unaligned::new(Header {
        a: 1,
        b: [2, 3, 4],
        c: 5,
        d: Unaligned::new(6),
    });
    assert_eq!(
        Unaligned::<Header>::from_bytes(&bytes),
        Some((&header, &[7][..]))
    );
    assert_eq!(
        Unaligned::<Header>::from_bytes_exact(&bytes[..16]),
        Some(&header)
    );
    assert_eq!(Unaligned::<Header>::from_bytes_exact(&bytes), None);
}

#[test]
fn any_bit_pattern_exclusive_references() {
    let mut aligned = Aligned([0; 10]);
    let Aligned(bytes) = &mut aligned;
    let (value, remainder) = u64::from_bytes_mut(bytes).unwrap();
    *value = 0x0102;
    // Both parts stay usable, interleaved writes don't invalidate each other
    remainder.fill(7);
    *value += 1;
    remainder[0] = 8;
    assert_eq!(*bytes, [3, 1, 0, 0, 0, 0, 0, 0, 8, 7]);
    let value = u64::from_bytes_mut_exact(&mut bytes[..8]).unwrap();
    *value += 1;
    assert_eq!(*bytes, [4, 1, 0, 0, 0, 0, 0, 0, 8, 7]);

    // Bytes after the value with the exact variant, short and misaligned bytes are rejected
    assert!(u64::from_bytes_mut_exact(bytes).is_none());
    assert!(u64::from_bytes_mut(&mut bytes[..7]).is_none());
    assert!(u64::from_bytes_mut_exact(&mut bytes[..7]).is_none());
    let (_first, misaligned) = bytes.split_first_mut().unwrap();
    assert!(u64::from_bytes_mut(misaligned).is_none());
    assert!(u64::from_bytes_mut_exact(&mut misaligned[..8]).is_none());

    let mut aligned = Aligned([0; 16]);
    let Aligned(bytes) = &mut aligned;
    let header = Header::from_bytes_mut_exact(bytes).unwrap();
    header.b = [2, 3, 4];
    header.c = 5;
    assert_eq!(*bytes, [0, 2, 3, 4, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

    // Zero-sized types with alignment 1 are created from any bytes, which all remain, the exact
    // variant only from empty bytes
    assert_eq!(
        <()>::from_bytes_mut(&mut [1]),
        Some((&mut (), &mut [1][..]))
    );
    assert_eq!(Empty::from_bytes_mut_exact(&mut []), Some(&mut Empty));
    assert_eq!(Empty::from_bytes_mut_exact(&mut [1]), None);
}

#[test]
fn any_bit_pattern_byte_writes() {
    let mut value = 0x0102_u64;
    assert_eq!(*value.as_bytes_mut(), 0x0102_u64.to_ne_bytes());
    *value.as_bytes_mut() = 7_u64.to_ne_bytes();
    assert_eq!(value, 7);
}

#[test]
fn any_bit_pattern_slices() {
    let aligned = Aligned([1, 0, 2, 0, 3]);
    let Aligned(bytes) = &aligned;
    let values = [u16::from_le_bytes([1, 0]), u16::from_le_bytes([2, 0])];
    assert_eq!(
        u16::slice_from_bytes(bytes, 2),
        Some((&values[..], &[3][..]))
    );
    assert_eq!(
        u16::slice_from_bytes(&bytes[..4], 2),
        Some((&values[..], &[][..]))
    );
    assert_eq!(u16::slice_from_bytes(bytes, 0), Some((&[][..], &bytes[..])));
    assert_eq!(u16::slice_from_bytes(&bytes[..3], 2), None);
    // The size of the values overflows `usize` and would wrap around to 2 bytes
    assert_eq!(u16::slice_from_bytes(bytes, usize::MAX / 2 + 2), None);

    // Misaligned bytes are rejected, even for no values
    let (_first, misaligned) = bytes.split_first().unwrap();
    assert_eq!(u16::slice_from_bytes(misaligned, 1), None);
    assert_eq!(u16::slice_from_bytes(misaligned, 0), None);

    // Types with alignment 1 are never misaligned
    assert_eq!(
        <[u8; 2]>::slice_from_bytes(misaligned, 2),
        Some((&[[0, 2], [0, 3]][..], &[][..]))
    );

    // Any number of zero-sized values with alignment 1 is created from any bytes, which all remain
    let (values, remainder) = <()>::slice_from_bytes(misaligned, usize::MAX).unwrap();
    assert_eq!(values.len(), usize::MAX);
    assert_eq!(remainder, misaligned);
    // Zero-sized types with a larger alignment are only created from aligned bytes
    assert_eq!(
        <[u64; 0]>::slice_from_bytes(bytes, 2),
        Some((&[[], []][..], &bytes[..]))
    );
    assert_eq!(<[u64; 0]>::slice_from_bytes(misaligned, 2), None);
}

#[test]
fn any_bit_pattern_exclusive_slices() {
    let mut aligned = Aligned([0; 5]);
    let Aligned(bytes) = &mut aligned;
    let (values, remainder) = u16::slice_from_bytes_mut(bytes, 2).unwrap();
    values[1] = 0x0102;
    // Both parts stay usable, interleaved writes don't invalidate each other
    remainder.fill(7);
    values[0] = 0x0304;
    assert_eq!(
        u16::slice_from_bytes(bytes, 2),
        Some((&[0x0304, 0x0102][..], &[7][..]))
    );

    // Short bytes, sizes that overflow `usize` (and would wrap around to 2 bytes) and misaligned
    // bytes are rejected
    assert!(u16::slice_from_bytes_mut(&mut bytes[..3], 2).is_none());
    assert!(u16::slice_from_bytes_mut(bytes, usize::MAX / 2 + 2).is_none());
    let (_first, misaligned) = bytes.split_first_mut().unwrap();
    assert!(u16::slice_from_bytes_mut(misaligned, 1).is_none());
    assert!(u16::slice_from_bytes_mut(misaligned, 0).is_none());

    let (values, remainder) = <()>::slice_from_bytes_mut(misaligned, 3).unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(remainder.len(), 4);
}

#[test]
fn slice_as_bytes() {
    let values = [0x0102_u16, 0x0304];
    assert_eq!(
        u16::slice_as_bytes(&values),
        [0x0102_u16.to_ne_bytes(), 0x0304_u16.to_ne_bytes()].as_flattened()
    );
    assert_eq!(u16::slice_as_bytes(&[]), &[]);
}

#[test]
fn slice_as_bytes_mut() {
    let mut values = [0x0102_u16, 0x0304];
    let bytes = u16::slice_as_bytes_mut(&mut values);
    assert_eq!(
        bytes,
        [0x0102_u16.to_ne_bytes(), 0x0304_u16.to_ne_bytes()].as_flattened()
    );
    bytes.copy_from_slice([7_u16.to_ne_bytes(), 8_u16.to_ne_bytes()].as_flattened());
    assert_eq!(values, [7, 8]);
    assert_eq!(u16::slice_as_bytes_mut(&mut []), &mut []);
}

/// Every parsing method rejects bytes that are not a valid value
#[test]
fn invalid_values_are_rejected() {
    assert_eq!(Ctx::try_from_bytes(&[3]), None);
    assert_eq!(Ctx::try_from_bytes_exact(&[3]), None);
    assert!(Ctx::try_from_bytes_mut(&mut [3]).is_none());
    assert!(Ctx::try_from_bytes_mut_exact(&mut [3]).is_none());

    assert_eq!(WithCtx::try_from_bytes(&[0, 3, 0, 0]), None);
    assert_eq!(WithCtx::try_from_bytes_exact(&[0, 3, 0, 0]), None);
    assert!(WithCtx::try_from_bytes_mut(&mut [0, 3, 0, 0]).is_none());
    assert!(WithCtx::try_from_bytes_mut_exact(&mut [0, 3, 0, 0]).is_none());
}

#[test]
fn read_from_variable_bytes() {
    // Aligned for `u32`, so that both aligned and unaligned reads happen
    let buffer = [
        u32::from_le_bytes([1, 2, 3, 4]),
        u32::from_le_bytes([5, 6, 7, 8]),
    ];
    let buffer = buffer.as_bytes();

    {
        let size = 4;
        let bytes = VariableBytes::<0>::from_buffer(&buffer[..4], &size).unwrap();
        assert_eq!(
            u32::try_from_bytes(bytes.get_initialized()),
            Some((&u32::from_le_bytes([1, 2, 3, 4]), &[][..]))
        );
    }

    {
        let size = 4;
        let bytes = VariableBytes::<0>::from_buffer(&buffer[1..5], &size).unwrap();
        assert_eq!(
            Unaligned::<u32>::try_from_bytes(bytes.get_initialized()),
            Some((&Unaligned::new(u32::from_le_bytes([2, 3, 4, 5])), &[][..]))
        );
    }

    // Not enough bytes
    {
        let size = 3;
        let bytes = VariableBytes::<0>::from_buffer(&buffer[..3], &size).unwrap();
        assert_eq!(u32::try_from_bytes(bytes.get_initialized()), None);
    }

    // Not a valid value
    {
        let size = 1;
        let bytes = VariableBytes::<0>::from_buffer(&[7], &size).unwrap();
        assert_eq!(Ctx::try_from_bytes(bytes.get_initialized()), None);
    }
}

#[test]
fn plain_try_from_ptr() {
    let mut value = 5u64;
    let mut ptr = NonNull::from_mut(&mut value);
    let mut size = 8;
    for capacity in [8, 16] {
        // SAFETY: Aligned, the size of `u64`, which doesn't exceed the capacity, 8 initialized
        // bytes that are not accessed otherwise
        let parsed = unsafe { u64::try_from_ptr(&ptr, &size, capacity) };
        assert_eq!(parsed.as_deref(), Some(&5));
    }
    {
        // SAFETY: Aligned, the size and capacity of `u64`, 8 initialized bytes that are not
        // accessed otherwise
        let mut parsed = unsafe { u64::try_from_mut_ptr(&mut ptr, &mut size, 8) }.unwrap();
        *parsed = 6;
    }
    assert_eq!(value, 6);

    // Invalid contents are rejected
    let mut byte = 3u8;
    let mut ptr = NonNull::from_mut(&mut byte).cast::<Ctx>();
    let mut size = 1;
    // SAFETY: Alignment 1, the size and capacity of `Ctx`, one initialized byte that is not
    // accessed otherwise
    assert!(unsafe { Ctx::try_from_ptr(&ptr, &size, 1) }.is_none());
    // SAFETY: Alignment 1, the size and capacity of `Ctx`, one initialized byte that is not
    // accessed otherwise
    assert!(unsafe { Ctx::try_from_mut_ptr(&mut ptr, &mut size, 1) }.is_none());
    byte = 2;
    let ptr = NonNull::from_mut(&mut byte).cast::<Ctx>();
    {
        // SAFETY: Alignment 1, the size and capacity of `Ctx`, one initialized byte that is not
        // accessed otherwise
        let parsed = unsafe { Ctx::try_from_ptr(&ptr, &1, 1) };
        assert_eq!(parsed.as_deref(), Some(&Ctx::C));
    }
    // A valid discriminant of `Ctx` is not a valid `bool`
    let mut ptr = NonNull::from_mut(&mut byte).cast::<bool>();
    let mut size = 1;
    // SAFETY: Alignment 1, the size and capacity of `bool`, one initialized byte that is not
    // accessed otherwise
    assert!(unsafe { bool::try_from_ptr(&ptr, &size, 1) }.is_none());
    // SAFETY: Alignment 1, the size and capacity of `bool`, one initialized byte that is not
    // accessed otherwise
    assert!(unsafe { bool::try_from_mut_ptr(&mut ptr, &mut size, 1) }.is_none());
}

#[test]
fn maybe_data_try_from_ptr() {
    // Size `0` over uninitialized memory is empty
    let mut uninit = MaybeUninit::<Ctx>::uninit();
    let mut ptr = NonNull::from_mut(&mut uninit).cast::<Ctx>();
    let mut size = 0;
    {
        // SAFETY: Alignment 1, size `0` and the capacity of `Ctx`, valid for reads and writes of
        // one byte that is not accessed otherwise
        let mut maybe_data =
            unsafe { MaybeData::<Ctx>::try_from_mut_ptr(&mut ptr, &mut size, 1) }.unwrap();
        assert_eq!(maybe_data.get(), None);
        maybe_data.replace(Ctx::B);
    }
    assert_eq!(size, 1);
    {
        // SAFETY: Alignment 1, the size and capacity of `Ctx`, one byte initialized by `replace()`
        // above that is not accessed otherwise
        let maybe_data = unsafe { MaybeData::<Ctx>::try_from_ptr(&ptr, &size, 1) }.unwrap();
        assert_eq!(maybe_data.get(), Some(&Ctx::B));
    }

    // Invalid contents are rejected
    let mut byte = 7u8;
    let mut ptr = NonNull::from_mut(&mut byte).cast::<Ctx>();
    let mut size = 1;
    // SAFETY: Alignment 1, the size and capacity of `Ctx`, one initialized byte that is not
    // accessed otherwise
    assert!(unsafe { MaybeData::<Ctx>::try_from_ptr(&ptr, &size, 1) }.is_none());
    // SAFETY: Alignment 1, the size and capacity of `Ctx`, one initialized byte that is not
    // accessed otherwise
    assert!(unsafe { MaybeData::<Ctx>::try_from_mut_ptr(&mut ptr, &mut size, 1) }.is_none());
}

#[test]
fn maybe_data_shared_from_ref_none_arguments() {
    // Arguments of `MaybeData::from_ref(None)`: a dangling pointer, size `0` and capacity of the
    // data, nothing is readable
    let view = MaybeData::<u64>::from_ref(None);
    let ptr = view.as_ptr();
    let size = view.size();
    let capacity = view.capacity();
    assert_eq!(ptr, NonNull::dangling());
    assert_eq!((size, capacity), (0, 8));
    // SAFETY: Aligned, size `0` and the capacity of `u64`, nothing is read
    let parsed = unsafe { MaybeData::<u64>::try_from_ptr(&ptr, &size, capacity) }.unwrap();
    assert_eq!(parsed.get(), None);

    // Size `0` with capacity `0` is empty too
    // SAFETY: Aligned, size and capacity `0`, nothing is read
    let parsed = unsafe { MaybeData::<u64>::try_from_ptr(&ptr, &0, 0) }.unwrap();
    assert_eq!(parsed.get(), None);
}

#[test]
fn variable_elements_try_from_ptr() {
    let mut buffer = [0u8, 1, 2, 1];
    let mut ptr = NonNull::from_mut(&mut buffer).cast::<Ctx>();
    let mut size = 4;
    {
        // SAFETY: Alignment 1, size and capacity 4, 4 initialized bytes that are not accessed
        // otherwise
        let elements =
            unsafe { VariableElements::<Ctx>::try_from_mut_ptr(&mut ptr, &mut size, 4) }.unwrap();
        assert_eq!(
            elements.get_initialized(),
            &[Ctx::A, Ctx::B, Ctx::C, Ctx::B]
        );
    }
    {
        // SAFETY: Alignment 1, size 4 within capacity 8, 4 initialized bytes that are not accessed
        // otherwise
        let elements = unsafe { VariableElements::<Ctx>::try_from_ptr(&ptr, &size, 8) }.unwrap();
        assert_eq!(
            elements.get_initialized(),
            &[Ctx::A, Ctx::B, Ctx::C, Ctx::B]
        );
    }

    // An invalid element in the middle or at the end is rejected
    for invalid in [[0, 3, 2, 1], [0, 1, 2, 7]] {
        buffer = invalid;
        let mut ptr = NonNull::from_mut(&mut buffer).cast::<Ctx>();
        // SAFETY: Alignment 1, size and capacity 4, 4 initialized bytes that are not accessed
        // otherwise
        assert!(unsafe { VariableElements::<Ctx>::try_from_ptr(&ptr, &size, 4) }.is_none());
        // SAFETY: Alignment 1, size and capacity 4, 4 initialized bytes that are not accessed
        // otherwise
        let parsed = unsafe { VariableElements::<Ctx>::try_from_mut_ptr(&mut ptr, &mut size, 4) };
        assert!(parsed.is_none());
    }

    // Size `0` over uninitialized memory is empty
    let mut uninit = [MaybeUninit::<u32>::uninit(); 2];
    let mut ptr = NonNull::from_mut(&mut uninit).cast::<u32>();
    let mut size = 0;
    {
        // SAFETY: Aligned, size `0` within capacity 8, valid for reads and writes of 8 bytes that
        // are not accessed otherwise
        let mut elements =
            unsafe { VariableElements::<u32>::try_from_mut_ptr(&mut ptr, &mut size, 8) }.unwrap();
        assert!(elements.get_initialized().is_empty());
        assert!(elements.append(&[7]));
    }
    assert_eq!(size, 4);
    // SAFETY: Aligned, size 4 within capacity 8, 4 bytes initialized by `append()` above that are
    // not accessed otherwise
    let elements = unsafe { VariableElements::<u32>::try_from_ptr(&ptr, &size, 8) }.unwrap();
    assert_eq!(elements.get_initialized(), &[7]);
}
