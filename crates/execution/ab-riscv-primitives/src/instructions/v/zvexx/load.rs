//! ZveXx vector load instructions

#[cfg(test)]
mod tests;

use crate::hart::{HartConfig, VectorHartConfig};
use crate::instructions::v::{Eew, V, VRegGroupSize};
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use crate::registers::vector::VReg;
use ab_riscv_macros::instruction;
use core::fmt;

/// Number of fields per segment for load/store instructions
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u8)]
pub enum Nf {
    /// 1 field per segment
    N1 = 1,
    /// 2 fields per segment
    N2 = 2,
    /// 3 fields per segment
    N3 = 3,
    /// 4 fields per segment
    N4 = 4,
    /// 5 fields per segment
    N5 = 5,
    /// 6 fields per segment
    N6 = 6,
    /// 7 fields per segment
    N7 = 7,
    /// 8 fields per segment
    N8 = 8,
}

impl fmt::Display for Nf {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.fields_per_segment(), f)
    }
}

impl Nf {
    /// Maximum allowed value for `Nf`
    pub const MAX: Self = Nf::N8;

    /// Create a new instance.
    ///
    /// `nf` must be in the range `1..=8` or `None` is returned.
    #[inline(always)]
    pub const fn new(nf: u8) -> Option<Self> {
        match nf {
            1 => Some(Nf::N1),
            2 => Some(Nf::N2),
            3 => Some(Nf::N3),
            4 => Some(Nf::N4),
            5 => Some(Nf::N5),
            6 => Some(Nf::N6),
            7 => Some(Nf::N7),
            8 => Some(Nf::N8),
            _ => None,
        }
    }

    /// Returns the number of fields per segment for the load/store instruction.
    ///
    /// Always in `1..=8` range.
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    pub const fn fields_per_segment(&self) -> u8 {
        *self as u8
    }
}

/// `vm` and `nf` fields for segmented load/store instructions.
///
/// This is a more compact representation that fits within a single byte rather than two when
/// storing these separately.
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
pub struct SegVmNf(u8);

impl SegVmNf {
    /// Create a new instance
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
    pub const fn new(vm: bool, nf: Nf) -> Self {
        Self((nf.fields_per_segment() << 1) | u8::from(vm))
    }

    /// Extracts the `vm` field from the `SegVmNf` representation
    #[inline(always)]
    pub const fn vm(&self) -> bool {
        self.0 & 1 == 1
    }

    /// Extracts the `nf` field from the `SegVmNf` representation
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
    pub const fn nf(&self) -> Nf {
        // SAFETY: Protected internal invariant
        unsafe { Nf::new(self.0 >> 1).unwrap_unchecked() }
    }
}

/// `nreg` field for load/store instructions
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u8)]
pub enum LoadStoreNreg {
    /// 1 register
    N1 = 1,
    /// 2 registers
    N2 = 2,
    /// 4 registers
    N4 = 4,
    /// 8 registers
    N8 = 8,
}

impl fmt::Display for LoadStoreNreg {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.num_registers(), f)
    }
}

impl LoadStoreNreg {
    /// Create a new instance
    #[inline(always)]
    pub const fn new(n: u8) -> Option<Self> {
        match n {
            1 => Some(Self::N1),
            2 => Some(Self::N2),
            4 => Some(Self::N4),
            8 => Some(Self::N8),
            _ => None,
        }
    }

    /// Get the number of registers
    #[inline(always)]
    pub const fn num_registers(&self) -> VRegGroupSize {
        match self {
            Self::N1 => VRegGroupSize::R1,
            Self::N2 => VRegGroupSize::R2,
            Self::N4 => VRegGroupSize::R4,
            Self::N8 => VRegGroupSize::R8,
        }
    }
}

/// RISC-V ZveXx vector load instruction.
///
/// Encoded under the LOAD-FP major opcode (0x07). All loads use rs1 (GPR) as a base address and vd
/// (vector register) as a destination.
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
#[doc(hidden)]
pub enum ZveXxLoadInstruction<Hart>
where
    Hart: HartConfig,
{
    /// Unit-stride load: `vle{eew}.v vd, (rs1), vm`
    ///
    /// mop=00, lumop=00000, nf=000
    Vle { vd: VReg, rs1: Hart::Reg, vm: bool, eew: Eew },
    /// Unit-stride fault-only-first load: `vle{eew}ff.v vd, (rs1), vm`
    ///
    /// mop=00, lumop=10000, nf=000
    Vleff { vd: VReg, rs1: Hart::Reg, vm: bool, eew: Eew },
    /// Unit-stride mask load: `vlm.v vd, (rs1)`
    ///
    /// mop=00, lumop=01011, nf=000, eew=e8, vm=1
    Vlm { vd: VReg, rs1: Hart::Reg },
    /// Strided load: `vlse{eew}.v vd, (rs1), rs2, vm`
    ///
    /// mop=10, nf=000
    Vlse { vd: VReg, rs1: Hart::Reg, rs2: Hart::Reg, vm: bool, eew: Eew },
    /// Indexed-unordered load: `vluxei{eew}.v vd, (rs1), vs2, vm`
    ///
    /// mop=01, nf=000. eew is the index element width.
    Vluxei { vd: VReg, rs1: Hart::Reg, vs2: VReg, vm: bool, eew: Eew },
    /// Indexed-ordered load: `vloxei{eew}.v vd, (rs1), vs2, vm`
    ///
    /// mop=11, nf=000. eew is the index element width.
    Vloxei { vd: VReg, rs1: Hart::Reg, vs2: VReg, vm: bool, eew: Eew },
    /// Whole-register load: `vl{nreg}re{eew}.v vd, (rs1)`
    ///
    /// mop=00, lumop=01000, vm=1. nreg must be 1, 2, 4, or 8.
    Vlr { vd: VReg, rs1: Hart::Reg, nreg: LoadStoreNreg, eew: Eew },
    /// Unit-stride segment load: `vlseg{nf}e{eew}.v vd, (rs1), vm`
    ///
    /// mop=00, lumop=00000, nf>0
    Vlseg { vd: VReg, rs1: Hart::Reg, eew: Eew, vm_nf: SegVmNf },
    /// Unit-stride fault-only-first segment load: `vlseg{nf}e{eew}ff.v vd, (rs1), vm`
    ///
    /// mop=00, lumop=10000, nf>0
    Vlsegff { vd: VReg, rs1: Hart::Reg, eew: Eew, vm_nf: SegVmNf },
    /// Strided segment load: `vlsseg{nf}e{eew}.v vd, (rs1), rs2, vm`
    ///
    /// mop=10, nf>0
    Vlsseg { vd: VReg, rs1: Hart::Reg, rs2: Hart::Reg, eew: Eew, vm_nf: SegVmNf },
    /// Indexed-unordered segment load: `vluxseg{nf}ei{eew}.v vd, (rs1), vs2, vm`
    ///
    /// mop=01, nf>0
    Vluxseg { vd: VReg, rs1: Hart::Reg, vs2: VReg, eew: Eew, vm_nf: SegVmNf },
    /// Indexed-ordered segment load: `vloxseg{nf}ei{eew}.v vd, (rs1), vs2, vm`
    ///
    /// mop=11, nf>0
    Vloxseg { vd: VReg, rs1: Hart::Reg, vs2: VReg, eew: Eew, vm_nf: SegVmNf },
}

#[instruction]
const impl<Reg, Hart> Instruction for ZveXxLoadInstruction<Hart>
where
    Reg: [const] Register,
    Hart: [const] VectorHartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[];

    const ALIGNMENT: u8 = align_of::<u32>().strict_cast::<u8>();

    type Hart = Hart;

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn try_decode(instruction: u32) -> Option<Self> {
        let opcode = (instruction & 0b111_1111).truncate::<u8>();

        // LOAD-FP major opcode
        if opcode != 0b000_0111 {
            None?;
        }

        let vd_bits = ((instruction >> 7) & 0x1f).truncate::<u8>();
        let width = ((instruction >> 12) & 0b111).truncate::<u8>();
        let rs1_bits = ((instruction >> 15) & 0x1f).truncate::<u8>();
        let rs2_bits = ((instruction >> 20) & 0x1f).truncate::<u8>();
        let vm = ((instruction >> 25) & 1) != 0;
        let mop = ((instruction >> 26) & 0b11).truncate::<u8>();
        let mew = ((instruction >> 28) & 1).truncate::<u8>();
        let nf = ((instruction >> 29) & 0b111).truncate::<u8>();

        // mew must be 0 (reserved for >=128-bit)
        if mew != 0 {
            None?;
        }

        let vd = VReg::from_bits(vd_bits)?;
        if vd.is_mask(vm) {
            None?;
        }
        let rs1 = Reg::from_bits(rs1_bits)?;

        // nf encodes number of fields minus 1 (nf=0 means 1 field)
        let nf_val = nf + 1;

        match mop {
            // Unit-stride
            0b00 => {
                let lumop = rs2_bits;
                match lumop {
                    // Regular unit-stride load
                    0b0_0000 => {
                        let eew = Eew::from_width(width)?;
                        // `EEW > ELEN` is reserved
                        if !Hart::VECTOR_LENGTHS.elen.supports(eew) {
                            None?;
                        }
                        if nf == 0 {
                            Some(Self::Vle { vd, rs1, vm, eew })
                        } else {
                            Some(Self::Vlseg {
                                vd,
                                rs1,
                                eew,
                                vm_nf: SegVmNf::new(vm, Nf::new(nf_val)?),
                            })
                        }
                    }
                    // Whole-register load
                    0b0_1000 => {
                        // vm must be 1 (unmasked)
                        if !vm {
                            None?;
                        }
                        let eew = Eew::from_width(width)?;
                        // `EEW > ELEN` is reserved
                        if !Hart::VECTOR_LENGTHS.elen.supports(eew) {
                            None?;
                        }
                        let nreg = LoadStoreNreg::new(nf_val)?;
                        Some(Self::Vlr { vd, rs1, nreg, eew })
                    }
                    // Mask load
                    0b0_1011 => {
                        // Must be eew=e8, vm=1, nf=0
                        if width != 0b000 || !vm || nf != 0 {
                            None?;
                        }
                        Some(Self::Vlm { vd, rs1 })
                    }
                    // Fault-only-first
                    0b1_0000 => {
                        let eew = Eew::from_width(width)?;
                        // `EEW > ELEN` is reserved
                        if !Hart::VECTOR_LENGTHS.elen.supports(eew) {
                            None?;
                        }
                        if nf == 0 {
                            Some(Self::Vleff { vd, rs1, vm, eew })
                        } else {
                            Some(Self::Vlsegff {
                                vd,
                                rs1,
                                eew,
                                vm_nf: SegVmNf::new(vm, Nf::new(nf_val)?),
                            })
                        }
                    }
                    _ => None,
                }
            }
            // Indexed-unordered
            0b01 => {
                let eew = Eew::from_width(width)?;
                // `EEW > ELEN` is reserved
                if !Hart::VECTOR_LENGTHS.elen.supports(eew) {
                    None?;
                }
                let vs2 = VReg::from_bits(rs2_bits)?;
                if vs2.is_mask(vm) {
                    None?;
                }

                if !Self::implements_extension::<V<_>>()
                    && u32::from(Reg::XLEN) == u32::BITS
                    && eew == Eew::E64
                {
                    None?;
                }

                if nf == 0 {
                    Some(Self::Vluxei {
                        vd,
                        rs1,
                        vs2,
                        vm,
                        eew,
                    })
                } else {
                    Some(Self::Vluxseg {
                        vd,
                        rs1,
                        vs2,
                        eew,
                        vm_nf: SegVmNf::new(vm, Nf::new(nf_val)?),
                    })
                }
            }
            // Strided
            0b10 => {
                let eew = Eew::from_width(width)?;
                // `EEW > ELEN` is reserved
                if !Hart::VECTOR_LENGTHS.elen.supports(eew) {
                    None?;
                }
                let rs2 = Reg::from_bits(rs2_bits)?;
                if nf == 0 {
                    Some(Self::Vlse {
                        vd,
                        rs1,
                        rs2,
                        vm,
                        eew,
                    })
                } else {
                    Some(Self::Vlsseg {
                        vd,
                        rs1,
                        rs2,
                        eew,
                        vm_nf: SegVmNf::new(vm, Nf::new(nf_val)?),
                    })
                }
            }
            // Indexed-ordered
            0b11 => {
                let eew = Eew::from_width(width)?;
                // `EEW > ELEN` is reserved
                if !Hart::VECTOR_LENGTHS.elen.supports(eew) {
                    None?;
                }
                let vs2 = VReg::from_bits(rs2_bits)?;
                if vs2.is_mask(vm) {
                    None?;
                }

                if !Self::implements_extension::<V<_>>()
                    && u32::from(Reg::XLEN) == u32::BITS
                    && eew == Eew::E64
                {
                    None?;
                }

                if nf == 0 {
                    Some(Self::Vloxei {
                        vd,
                        rs1,
                        vs2,
                        vm,
                        eew,
                    })
                } else {
                    Some(Self::Vloxseg {
                        vd,
                        rs1,
                        vs2,
                        eew,
                        vm_nf: SegVmNf::new(vm, Nf::new(nf_val)?),
                    })
                }
            }
            _ => None,
        }
    }

    #[inline(always)]
    fn size(&self) -> u8 {
        const { size_of::<u32>().strict_cast::<u8>() }
    }
}

#[instruction]
impl<Reg, Hart> fmt::Display for ZveXxLoadInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[rustfmt::skip]
        match self {
            Self::Vle { vd, rs1, vm, eew } => write!(f, "vle{eew}.v {vd}, ({rs1}){}", mask_suffix(vm)),
            Self::Vleff { vd, rs1, vm, eew } => write!(f, "vle{eew}ff.v {vd}, ({rs1}){}", mask_suffix(vm)),
            Self::Vlm { vd, rs1 } => write!(f, "vlm.v {vd}, ({rs1})"),
            Self::Vlse { vd, rs1, rs2, vm, eew } => write!(f, "vlse{eew}.v {vd}, ({rs1}), {rs2}{}", mask_suffix(vm)),
            Self::Vluxei { vd, rs1, vs2, vm, eew } => write!(f, "vluxei{eew}.v {vd}, ({rs1}), {vs2}{}", mask_suffix(vm)),
            Self::Vloxei { vd, rs1, vs2, vm, eew } => write!(f, "vloxei{eew}.v {vd}, ({rs1}), {vs2}{}", mask_suffix(vm)),
            Self::Vlr { vd, rs1, nreg, eew } => write!(f, "vl{nreg}re{eew}.v {vd}, ({rs1})"),
            Self::Vlseg { vd, rs1, eew, vm_nf } => write!(f, "vlseg{}e{eew}.v {vd}, ({rs1}){}", vm_nf.nf(), mask_suffix(&vm_nf.vm())),
            Self::Vlsegff { vd, rs1, eew, vm_nf } => write!(f, "vlseg{}e{eew}ff.v {vd}, ({rs1}){}", vm_nf.nf(), mask_suffix(&vm_nf.vm())),
            Self::Vlsseg { vd, rs1, rs2, eew, vm_nf } => write!(f, "vlsseg{}e{eew}.v {vd}, ({rs1}), {rs2}{}", vm_nf.nf(), mask_suffix(&vm_nf.vm())),
            Self::Vluxseg { vd, rs1, vs2, eew, vm_nf } => write!(f, "vluxseg{}ei{eew}.v {vd}, ({rs1}), {vs2}{}", vm_nf.nf(), mask_suffix(&vm_nf.vm())),
            Self::Vloxseg { vd, rs1, vs2, eew, vm_nf } => write!(f, "vloxseg{}ei{eew}.v {vd}, ({rs1}), {vs2}{}", vm_nf.nf(), mask_suffix(&vm_nf.vm())),
        }
    }
}

/// Format mask suffix for display
#[inline(always)]
fn mask_suffix(vm: &bool) -> &'static str {
    if *vm { "" } else { ", v0.t" }
}
