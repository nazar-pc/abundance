//! RISC-V vector registers

use crate::instructions::v::VRegGroupSize;
use core::fmt;

/// RISC-V vector register (v0-v31)
#[derive(Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u8)]
pub enum VReg {
    /// Vector register v0 (also used as mask register)
    V0 = 0,
    /// Vector register v1
    V1 = 1,
    /// Vector register v2
    V2 = 2,
    /// Vector register v3
    V3 = 3,
    /// Vector register v4
    V4 = 4,
    /// Vector register v5
    V5 = 5,
    /// Vector register v6
    V6 = 6,
    /// Vector register v7
    V7 = 7,
    /// Vector register v8
    V8 = 8,
    /// Vector register v9
    V9 = 9,
    /// Vector register v10
    V10 = 10,
    /// Vector register v11
    V11 = 11,
    /// Vector register v12
    V12 = 12,
    /// Vector register v13
    V13 = 13,
    /// Vector register v14
    V14 = 14,
    /// Vector register v15
    V15 = 15,
    /// Vector register v16
    V16 = 16,
    /// Vector register v17
    V17 = 17,
    /// Vector register v18
    V18 = 18,
    /// Vector register v19
    V19 = 19,
    /// Vector register v20
    V20 = 20,
    /// Vector register v21
    V21 = 21,
    /// Vector register v22
    V22 = 22,
    /// Vector register v23
    V23 = 23,
    /// Vector register v24
    V24 = 24,
    /// Vector register v25
    V25 = 25,
    /// Vector register v26
    V26 = 26,
    /// Vector register v27
    V27 = 27,
    /// Vector register v28
    V28 = 28,
    /// Vector register v29
    V29 = 29,
    /// Vector register v30
    V30 = 30,
    /// Vector register v31
    V31 = 31,
}

impl VReg {
    /// Create a vector register from its 5-bit encoding
    #[inline(always)]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::V0),
            1 => Some(Self::V1),
            2 => Some(Self::V2),
            3 => Some(Self::V3),
            4 => Some(Self::V4),
            5 => Some(Self::V5),
            6 => Some(Self::V6),
            7 => Some(Self::V7),
            8 => Some(Self::V8),
            9 => Some(Self::V9),
            10 => Some(Self::V10),
            11 => Some(Self::V11),
            12 => Some(Self::V12),
            13 => Some(Self::V13),
            14 => Some(Self::V14),
            15 => Some(Self::V15),
            16 => Some(Self::V16),
            17 => Some(Self::V17),
            18 => Some(Self::V18),
            19 => Some(Self::V19),
            20 => Some(Self::V20),
            21 => Some(Self::V21),
            22 => Some(Self::V22),
            23 => Some(Self::V23),
            24 => Some(Self::V24),
            25 => Some(Self::V25),
            26 => Some(Self::V26),
            27 => Some(Self::V27),
            28 => Some(Self::V28),
            29 => Some(Self::V29),
            30 => Some(Self::V30),
            31 => Some(Self::V31),
            _ => None,
        }
    }

    /// Return the 5-bit encoding of this register
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    pub const fn to_bits(self) -> u8 {
        self as u8
    }

    /// Whether this register can be the base of a register group of `group` registers.
    ///
    /// The base of a register group must be a multiple of the group size.
    #[inline(always)]
    pub const fn is_group_aligned(self, group: VRegGroupSize) -> bool {
        self.to_bits().is_multiple_of(group.get())
    }

    /// Whether this register is the mask of an instruction with mask bit `vm`.
    ///
    /// The mask is read with EEW=1, so an encoding that also reads the same register as a regular
    /// vector source (with EEW of at least 8) is reserved (`norm:vreg_source_eew_rsv`).
    #[inline(always)]
    pub const fn is_mask(self, vm: bool) -> bool {
        !vm && self == Self::V0
    }
}

impl fmt::Display for VReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.to_bits())
    }
}

impl fmt::Debug for VReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

// TODO: CSR composition?
/// Vector CSR addresses
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
pub enum VectorCsr {
    /// Vector start element index (URW)
    Vstart,
    /// Fixed-point saturation flag (URW)
    Vxsat,
    /// Fixed-point rounding mode (URW)
    Vxrm,
    /// Vector control and status register (URW)
    Vcsr,
    /// Vector length (URO)
    Vl,
    /// Vector data type register (URO)
    Vtype,
    /// VLEN/8 (vector register length in bytes) (URO)
    Vlenb,
}

impl VectorCsr {
    /// Try to match a CSR index to a vector CSR
    #[inline(always)]
    pub const fn from_csr_index(index: u16) -> Option<Self> {
        match index {
            0x008 => Some(Self::Vstart),
            0x009 => Some(Self::Vxsat),
            0x00A => Some(Self::Vxrm),
            0x00F => Some(Self::Vcsr),
            0xC20 => Some(Self::Vl),
            0xC21 => Some(Self::Vtype),
            0xC22 => Some(Self::Vlenb),
            _ => None,
        }
    }

    /// Convert vector CSR to its corresponding CSR index
    #[inline(always)]
    pub const fn to_csr_index(self) -> u16 {
        match self {
            Self::Vstart => 0x008,
            Self::Vxsat => 0x009,
            Self::Vxrm => 0x00A,
            Self::Vcsr => 0x00F,
            Self::Vl => 0xC20,
            Self::Vtype => 0xC21,
            Self::Vlenb => 0xC22,
        }
    }
}
