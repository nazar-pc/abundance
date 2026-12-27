//! RISC-V general purpose registers

#[cfg(test)]
mod tests;

use core::marker::{Destruct, PhantomData};
use core::ops::{
    Add, AddAssign, BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not, Shl, Shr,
    Sub, SubAssign,
};
use core::{fmt, ptr};

/// Register type.
///
/// `u32` for RV32 and `u64` for RV64.
pub const trait RegType
where
    Self: const Default
        + const Destruct
        + const From<bool>
        + const From<u8>
        + const From<u16>
        + const From<u32>
        + const Eq
        + const Ord
        + const Add<Output = Self>
        + const AddAssign
        + const Sub<Output = Self>
        + const SubAssign
        + const BitAnd<Output = Self>
        + const BitAndAssign
        + const BitOr<Output = Self>
        + const BitOrAssign
        + const BitXor<Output = Self>
        + const BitXorAssign
        + const Not<Output = Self>
        + const Shl<u8, Output = Self>
        + const Shl<u16, Output = Self>
        + const Shl<u32, Output = Self>
        + const Shl<i32, Output = Self>
        + const Shr<u8, Output = Self>
        + const Shr<u16, Output = Self>
        + const Shr<u32, Output = Self>
        + const Shr<i32, Output = Self>
        + fmt::Display
        + fmt::LowerHex
        + fmt::UpperHex
        + fmt::Debug
        + Copy
        + Send
        + Sync
        + Sized
        + 'static,
{
    /// The size of this type in bits
    const BITS: u8;

    /// Convert to `u64`
    fn as_u64(&self) -> u64;

    /// Convert from `u64`, truncating to this type's width
    fn truncate_from_u64(value: u64) -> Self;

    /// Convert to `i64` (sign-extended)
    fn as_i64(&self) -> i64;

    /// Wrapping addition of a signed byte offset, as used for PC-relative control flow
    fn wrapping_add_signed(&self, offset: i32) -> Self;
}

const impl RegType for u32 {
    const BITS: u8 = u32::BITS.strict_cast::<u8>();

    #[inline(always)]
    fn as_u64(&self) -> u64 {
        u64::from(*self)
    }

    #[inline(always)]
    fn truncate_from_u64(value: u64) -> Self {
        value.truncate::<Self>()
    }

    #[inline(always)]
    fn as_i64(&self) -> i64 {
        i64::from(self.cast_signed())
    }

    #[inline(always)]
    fn wrapping_add_signed(&self, offset: i32) -> Self {
        u32::wrapping_add_signed(*self, offset)
    }
}

const impl RegType for u64 {
    const BITS: u8 = u64::BITS.strict_cast::<u8>();

    #[inline(always)]
    fn as_u64(&self) -> u64 {
        *self
    }

    #[inline(always)]
    fn truncate_from_u64(value: u64) -> Self {
        value
    }

    #[inline(always)]
    fn as_i64(&self) -> i64 {
        self.cast_signed()
    }

    #[inline(always)]
    fn wrapping_add_signed(&self, offset: i32) -> Self {
        u64::wrapping_add_signed(*self, i64::from(offset))
    }
}

/// GPR (General Purpose Register)
pub const trait Register:
    fmt::Display
    + fmt::Debug
    + const Default
    + const Eq
    + const Destruct
    + Copy
    + Send
    + Sync
    + Sized
    + 'static
{
    /// XLEN
    // TODO: Make it `final` once supported:
    //  https://internals.rust-lang.org/t/final-associated-constants/24655?u=nazar-pc
    const XLEN: u8 = Self::Type::BITS;
    /// Whether this is RVE variant with the number of general purpose registers reduced to 16
    const RVE: bool;
    /// Zero register
    const ZERO: Self;
    /// Stack pointer register
    const SP: Self;
    /// Return address register
    const RA: Self;
    /// Function argument register a0
    const A0: Self;
    /// Function argument register a1
    const A1: Self;
    /// Register type.
    ///
    /// `u32` for RV32 and `u64` for RV64.
    type Type: const RegType;

    /// Create a register from its bit representation
    fn from_bits(bits: u8) -> Option<Self>;

    /// Convert the register to its bit representation, the inverse of [`Self::from_bits()`]
    fn to_bits(self) -> u8;
}

/// RISC-V general purpose register for RV32E/RV64E.
///
/// Use `Type = u32` for RV32E and `Type = u64` for RV64E.
#[derive(Clone, Copy)]
#[derive_const(Default)]
#[repr(u8)]
pub enum EReg<Type> {
    /// Always zero: `x0`
    #[default]
    Zero = 0,
    /// Return address: `x1`
    Ra = 1,
    /// Stack pointer: `x2`
    Sp = 2,
    /// Global pointer: `x3`
    Gp = 3,
    /// Thread pointer: `x4`
    Tp = 4,
    /// Temporary/alternate return address: `x5`
    T0 = 5,
    /// Temporary: `x6`
    T1 = 6,
    /// Temporary: `x7`
    T2 = 7,
    /// Saved register/frame pointer: `x8`
    S0 = 8,
    /// Saved register: `x9`
    S1 = 9,
    /// Function argument/return value: `x10`
    A0 = 10,
    /// Function argument/return value: `x11`
    A1 = 11,
    /// Function argument: `x12`
    A2 = 12,
    /// Function argument: `x13`
    A3 = 13,
    /// Function argument: `x14`
    A4 = 14,
    /// Function argument: `x15`
    A5 = 15,
    /// Phantom register that can't be constructed and is only used due to type system limitations
    #[doc(hidden)]
    Phantom(!, PhantomData<Type>),
}

impl<Type> fmt::Display for EReg<Type> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zero => write!(f, "zero"),
            Self::Ra => write!(f, "ra"),
            Self::Sp => write!(f, "sp"),
            Self::Gp => write!(f, "gp"),
            Self::Tp => write!(f, "tp"),
            Self::T0 => write!(f, "t0"),
            Self::T1 => write!(f, "t1"),
            Self::T2 => write!(f, "t2"),
            Self::S0 => write!(f, "s0"),
            Self::S1 => write!(f, "s1"),
            Self::A0 => write!(f, "a0"),
            Self::A1 => write!(f, "a1"),
            Self::A2 => write!(f, "a2"),
            Self::A3 => write!(f, "a3"),
            Self::A4 => write!(f, "a4"),
            Self::A5 => write!(f, "a5"),
            Self::Phantom(never, _) => *never,
        }
    }
}

impl<Type> fmt::Debug for EReg<Type> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

const impl<Type> PartialEq for EReg<Type> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        // SAFETY: `Self` is `#[repr(u8)]`, so its first byte is the discriminant
        unsafe { *ptr::from_ref(self).cast::<u8>() == *ptr::from_ref(other).cast::<u8>() }
    }
}

const impl<Type> Eq for EReg<Type> {}

const impl Register for EReg<u32> {
    const RVE: bool = true;
    const ZERO: Self = Self::Zero;
    const SP: Self = Self::Sp;
    const RA: Self = Self::Ra;
    const A0: Self = Self::A0;
    const A1: Self = Self::A1;
    type Type = u32;

    #[inline(always)]
    fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Zero),
            1 => Some(Self::Ra),
            2 => Some(Self::Sp),
            3 => Some(Self::Gp),
            4 => Some(Self::Tp),
            5 => Some(Self::T0),
            6 => Some(Self::T1),
            7 => Some(Self::T2),
            8 => Some(Self::S0),
            9 => Some(Self::S1),
            10 => Some(Self::A0),
            11 => Some(Self::A1),
            12 => Some(Self::A2),
            13 => Some(Self::A3),
            14 => Some(Self::A4),
            15 => Some(Self::A5),
            _ => None,
        }
    }

    #[inline(always)]
    fn to_bits(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::Ra => 1,
            Self::Sp => 2,
            Self::Gp => 3,
            Self::Tp => 4,
            Self::T0 => 5,
            Self::T1 => 6,
            Self::T2 => 7,
            Self::S0 => 8,
            Self::S1 => 9,
            Self::A0 => 10,
            Self::A1 => 11,
            Self::A2 => 12,
            Self::A3 => 13,
            Self::A4 => 14,
            Self::A5 => 15,
        }
    }
}

const impl Register for EReg<u64> {
    const RVE: bool = true;
    const ZERO: Self = Self::Zero;
    const SP: Self = Self::Sp;
    const RA: Self = Self::Ra;
    const A0: Self = Self::A0;
    const A1: Self = Self::A1;
    type Type = u64;

    #[inline(always)]
    fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Zero),
            1 => Some(Self::Ra),
            2 => Some(Self::Sp),
            3 => Some(Self::Gp),
            4 => Some(Self::Tp),
            5 => Some(Self::T0),
            6 => Some(Self::T1),
            7 => Some(Self::T2),
            8 => Some(Self::S0),
            9 => Some(Self::S1),
            10 => Some(Self::A0),
            11 => Some(Self::A1),
            12 => Some(Self::A2),
            13 => Some(Self::A3),
            14 => Some(Self::A4),
            15 => Some(Self::A5),
            _ => None,
        }
    }

    #[inline(always)]
    fn to_bits(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::Ra => 1,
            Self::Sp => 2,
            Self::Gp => 3,
            Self::Tp => 4,
            Self::T0 => 5,
            Self::T1 => 6,
            Self::T2 => 7,
            Self::S0 => 8,
            Self::S1 => 9,
            Self::A0 => 10,
            Self::A1 => 11,
            Self::A2 => 12,
            Self::A3 => 13,
            Self::A4 => 14,
            Self::A5 => 15,
        }
    }
}

/// RISC-V general purpose register for RV32I/RV64I.
///
/// Use `Type = u32` for RV32I and `Type = u64` for RV64I.
#[derive(Clone, Copy)]
#[derive_const(Default)]
#[repr(u8)]
pub enum Reg<Type> {
    /// Always zero: `x0`
    #[default]
    Zero = 0,
    /// Return address: `x1`
    Ra = 1,
    /// Stack pointer: `x2`
    Sp = 2,
    /// Global pointer: `x3`
    Gp = 3,
    /// Thread pointer: `x4`
    Tp = 4,
    /// Temporary/alternate return address: `x5`
    T0 = 5,
    /// Temporary: `x6`
    T1 = 6,
    /// Temporary: `x7`
    T2 = 7,
    /// Saved register/frame pointer: `x8`
    S0 = 8,
    /// Saved register: `x9`
    S1 = 9,
    /// Function argument/return value: `x10`
    A0 = 10,
    /// Function argument/return value: `x11`
    A1 = 11,
    /// Function argument: `x12`
    A2 = 12,
    /// Function argument: `x13`
    A3 = 13,
    /// Function argument: `x14`
    A4 = 14,
    /// Function argument: `x15`
    A5 = 15,
    /// Function argument: `x16`
    A6 = 16,
    /// Function argument: `x17`
    A7 = 17,
    /// Saved register: `x18`
    S2 = 18,
    /// Saved register: `x19`
    S3 = 19,
    /// Saved register: `x20`
    S4 = 20,
    /// Saved register: `x21`
    S5 = 21,
    /// Saved register: `x22`
    S6 = 22,
    /// Saved register: `x23`
    S7 = 23,
    /// Saved register: `x24`
    S8 = 24,
    /// Saved register: `x25`
    S9 = 25,
    /// Saved register: `x26`
    S10 = 26,
    /// Saved register: `x27`
    S11 = 27,
    /// Temporary: `x28`
    T3 = 28,
    /// Temporary: `x29`
    T4 = 29,
    /// Temporary: `x30`
    T5 = 30,
    /// Temporary: `x31`
    T6 = 31,
    /// Phantom register that can't be constructed and is only used due to type system limitations
    #[doc(hidden)]
    Phantom(!, PhantomData<Type>),
}

const impl<Type> From<EReg<Type>> for Reg<Type> {
    #[inline(always)]
    fn from(reg: EReg<Type>) -> Self {
        match reg {
            EReg::Zero => Self::Zero,
            EReg::Ra => Self::Ra,
            EReg::Sp => Self::Sp,
            EReg::Gp => Self::Gp,
            EReg::Tp => Self::Tp,
            EReg::T0 => Self::T0,
            EReg::T1 => Self::T1,
            EReg::T2 => Self::T2,
            EReg::S0 => Self::S0,
            EReg::S1 => Self::S1,
            EReg::A0 => Self::A0,
            EReg::A1 => Self::A1,
            EReg::A2 => Self::A2,
            EReg::A3 => Self::A3,
            EReg::A4 => Self::A4,
            EReg::A5 => Self::A5,
        }
    }
}

impl<Type> fmt::Display for Reg<Type> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zero => write!(f, "zero"),
            Self::Ra => write!(f, "ra"),
            Self::Sp => write!(f, "sp"),
            Self::Gp => write!(f, "gp"),
            Self::Tp => write!(f, "tp"),
            Self::T0 => write!(f, "t0"),
            Self::T1 => write!(f, "t1"),
            Self::T2 => write!(f, "t2"),
            Self::S0 => write!(f, "s0"),
            Self::S1 => write!(f, "s1"),
            Self::A0 => write!(f, "a0"),
            Self::A1 => write!(f, "a1"),
            Self::A2 => write!(f, "a2"),
            Self::A3 => write!(f, "a3"),
            Self::A4 => write!(f, "a4"),
            Self::A5 => write!(f, "a5"),
            Self::A6 => write!(f, "a6"),
            Self::A7 => write!(f, "a7"),
            Self::S2 => write!(f, "s2"),
            Self::S3 => write!(f, "s3"),
            Self::S4 => write!(f, "s4"),
            Self::S5 => write!(f, "s5"),
            Self::S6 => write!(f, "s6"),
            Self::S7 => write!(f, "s7"),
            Self::S8 => write!(f, "s8"),
            Self::S9 => write!(f, "s9"),
            Self::S10 => write!(f, "s10"),
            Self::S11 => write!(f, "s11"),
            Self::T3 => write!(f, "t3"),
            Self::T4 => write!(f, "t4"),
            Self::T5 => write!(f, "t5"),
            Self::T6 => write!(f, "t6"),
            Self::Phantom(never, _) => *never,
        }
    }
}

impl<Type> fmt::Debug for Reg<Type> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

const impl<Type> PartialEq for Reg<Type> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        // SAFETY: `Self` is `#[repr(u8)]`, so its first byte is the discriminant
        unsafe { *ptr::from_ref(self).cast::<u8>() == *ptr::from_ref(other).cast::<u8>() }
    }
}

const impl<Type> Eq for Reg<Type> {}

const impl Register for Reg<u32> {
    const RVE: bool = false;
    const ZERO: Self = Self::Zero;
    const SP: Self = Self::Sp;
    const RA: Self = Self::Ra;
    const A0: Self = Self::A0;
    const A1: Self = Self::A1;
    type Type = u32;

    #[inline(always)]
    fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Zero),
            1 => Some(Self::Ra),
            2 => Some(Self::Sp),
            3 => Some(Self::Gp),
            4 => Some(Self::Tp),
            5 => Some(Self::T0),
            6 => Some(Self::T1),
            7 => Some(Self::T2),
            8 => Some(Self::S0),
            9 => Some(Self::S1),
            10 => Some(Self::A0),
            11 => Some(Self::A1),
            12 => Some(Self::A2),
            13 => Some(Self::A3),
            14 => Some(Self::A4),
            15 => Some(Self::A5),
            16 => Some(Self::A6),
            17 => Some(Self::A7),
            18 => Some(Self::S2),
            19 => Some(Self::S3),
            20 => Some(Self::S4),
            21 => Some(Self::S5),
            22 => Some(Self::S6),
            23 => Some(Self::S7),
            24 => Some(Self::S8),
            25 => Some(Self::S9),
            26 => Some(Self::S10),
            27 => Some(Self::S11),
            28 => Some(Self::T3),
            29 => Some(Self::T4),
            30 => Some(Self::T5),
            31 => Some(Self::T6),
            _ => None,
        }
    }

    #[inline(always)]
    fn to_bits(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::Ra => 1,
            Self::Sp => 2,
            Self::Gp => 3,
            Self::Tp => 4,
            Self::T0 => 5,
            Self::T1 => 6,
            Self::T2 => 7,
            Self::S0 => 8,
            Self::S1 => 9,
            Self::A0 => 10,
            Self::A1 => 11,
            Self::A2 => 12,
            Self::A3 => 13,
            Self::A4 => 14,
            Self::A5 => 15,
            Self::A6 => 16,
            Self::A7 => 17,
            Self::S2 => 18,
            Self::S3 => 19,
            Self::S4 => 20,
            Self::S5 => 21,
            Self::S6 => 22,
            Self::S7 => 23,
            Self::S8 => 24,
            Self::S9 => 25,
            Self::S10 => 26,
            Self::S11 => 27,
            Self::T3 => 28,
            Self::T4 => 29,
            Self::T5 => 30,
            Self::T6 => 31,
        }
    }
}

const impl Register for Reg<u64> {
    const RVE: bool = false;
    const ZERO: Self = Self::Zero;
    const SP: Self = Self::Sp;
    const RA: Self = Self::Ra;
    const A0: Self = Self::A0;
    const A1: Self = Self::A1;
    type Type = u64;

    #[inline(always)]
    fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Zero),
            1 => Some(Self::Ra),
            2 => Some(Self::Sp),
            3 => Some(Self::Gp),
            4 => Some(Self::Tp),
            5 => Some(Self::T0),
            6 => Some(Self::T1),
            7 => Some(Self::T2),
            8 => Some(Self::S0),
            9 => Some(Self::S1),
            10 => Some(Self::A0),
            11 => Some(Self::A1),
            12 => Some(Self::A2),
            13 => Some(Self::A3),
            14 => Some(Self::A4),
            15 => Some(Self::A5),
            16 => Some(Self::A6),
            17 => Some(Self::A7),
            18 => Some(Self::S2),
            19 => Some(Self::S3),
            20 => Some(Self::S4),
            21 => Some(Self::S5),
            22 => Some(Self::S6),
            23 => Some(Self::S7),
            24 => Some(Self::S8),
            25 => Some(Self::S9),
            26 => Some(Self::S10),
            27 => Some(Self::S11),
            28 => Some(Self::T3),
            29 => Some(Self::T4),
            30 => Some(Self::T5),
            31 => Some(Self::T6),
            _ => None,
        }
    }

    #[inline(always)]
    fn to_bits(self) -> u8 {
        match self {
            Self::Zero => 0,
            Self::Ra => 1,
            Self::Sp => 2,
            Self::Gp => 3,
            Self::Tp => 4,
            Self::T0 => 5,
            Self::T1 => 6,
            Self::T2 => 7,
            Self::S0 => 8,
            Self::S1 => 9,
            Self::A0 => 10,
            Self::A1 => 11,
            Self::A2 => 12,
            Self::A3 => 13,
            Self::A4 => 14,
            Self::A5 => 15,
            Self::A6 => 16,
            Self::A7 => 17,
            Self::S2 => 18,
            Self::S3 => 19,
            Self::S4 => 20,
            Self::S5 => 21,
            Self::S6 => 22,
            Self::S7 => 23,
            Self::S8 => 24,
            Self::S9 => 25,
            Self::S10 => 26,
            Self::S11 => 27,
            Self::T3 => 28,
            Self::T4 => 29,
            Self::T5 => 30,
            Self::T6 => 31,
        }
    }
}
