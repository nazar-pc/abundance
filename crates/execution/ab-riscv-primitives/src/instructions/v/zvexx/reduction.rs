//! ZveXx integer reduction instructions

#[cfg(test)]
mod tests;

use crate::hart::{HartConfig, VectorHartConfig};
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use crate::registers::vector::VReg;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V ZveXx integer reduction instruction.
///
/// Reduction operations take a vector source `vs2`, an initial scalar value in element 0 of `vs1`,
/// and write the scalar result to element 0 of `vd`.
///
/// Single-width reductions use OPMVV (funct3=0b010). Widening reductions use OPIVV (funct3=0b000).
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
#[doc(hidden)]
pub enum ZveXxReductionInstruction<Hart>
where
    Hart: HartConfig,
{
    /// Sum reduction: `vredsum.vs vd, vs2, vs1, vm`
    Vredsum { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// AND reduction: `vredand.vs vd, vs2, vs1, vm`
    Vredand { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// OR reduction: `vredor.vs vd, vs2, vs1, vm`
    Vredor { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// XOR reduction: `vredxor.vs vd, vs2, vs1, vm`
    Vredxor { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// Unsigned minimum reduction: `vredminu.vs vd, vs2, vs1, vm`
    Vredminu { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// Signed minimum reduction: `vredmin.vs vd, vs2, vs1, vm`
    Vredmin { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// Unsigned maximum reduction: `vredmaxu.vs vd, vs2, vs1, vm`
    Vredmaxu { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// Signed maximum reduction: `vredmax.vs vd, vs2, vs1, vm`
    Vredmax { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// Widening unsigned sum reduction: `vwredsumu.vs vd, vs2, vs1, vm`
    Vwredsumu { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// Widening signed sum reduction: `vwredsum.vs vd, vs2, vs1, vm`
    Vwredsum { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
}

#[instruction]
const impl<Reg, Hart> Instruction for ZveXxReductionInstruction<Hart>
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

        // OP-V major opcode
        if opcode != 0b101_0111 {
            None?;
        }

        let vd_bits = ((instruction >> 7) & 0x1f).truncate::<u8>();
        let funct3 = ((instruction >> 12) & 0b111).truncate::<u8>();
        let vs1_bits = ((instruction >> 15) & 0x1f).truncate::<u8>();
        let vs2_bits = ((instruction >> 20) & 0x1f).truncate::<u8>();
        let vm = ((instruction >> 25) & 1) != 0;
        let funct6 = ((instruction >> 26) & 0b11_1111).truncate::<u8>();

        let vd = VReg::from_bits(vd_bits)?;
        let vs2 = VReg::from_bits(vs2_bits)?;
        if vs2.is_mask(vm) {
            None?;
        }
        let vs1 = VReg::from_bits(vs1_bits)?;
        if vs1.is_mask(vm) {
            None?;
        }

        match funct3 {
            // OPMVV: single-width integer reductions
            0b010 => match funct6 {
                0b00_0000 => Some(Self::Vredsum { vd, vs2, vs1, vm }),
                0b00_0001 => Some(Self::Vredand { vd, vs2, vs1, vm }),
                0b00_0010 => Some(Self::Vredor { vd, vs2, vs1, vm }),
                0b00_0011 => Some(Self::Vredxor { vd, vs2, vs1, vm }),
                0b00_0100 => Some(Self::Vredminu { vd, vs2, vs1, vm }),
                0b00_0101 => Some(Self::Vredmin { vd, vs2, vs1, vm }),
                0b00_0110 => Some(Self::Vredmaxu { vd, vs2, vs1, vm }),
                0b00_0111 => Some(Self::Vredmax { vd, vs2, vs1, vm }),
                _ => None,
            },
            // OPIVV: widening integer reductions
            0b000 => match funct6 {
                0b11_0000 => Some(Self::Vwredsumu { vd, vs2, vs1, vm }),
                0b11_0001 => Some(Self::Vwredsum { vd, vs2, vs1, vm }),
                _ => None,
            },
            _ => None,
        }
    }

    #[inline(always)]
    fn size(&self) -> u8 {
        const { size_of::<u32>().strict_cast::<u8>() }
    }
}

#[instruction]
impl<Reg, Hart> fmt::Display for ZveXxReductionInstruction<Hart>
where
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[rustfmt::skip]
        match self {
            Self::Vredsum { vd, vs2, vs1, vm } => write!(f, "vredsum.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredand { vd, vs2, vs1, vm } => write!(f, "vredand.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredor { vd, vs2, vs1, vm } => write!(f, "vredor.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredxor { vd, vs2, vs1, vm } => write!(f, "vredxor.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredminu { vd, vs2, vs1, vm } => write!(f, "vredminu.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredmin { vd, vs2, vs1, vm } => write!(f, "vredmin.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredmaxu { vd, vs2, vs1, vm } => write!(f, "vredmaxu.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vredmax { vd, vs2, vs1, vm } => write!(f, "vredmax.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vwredsumu { vd, vs2, vs1, vm } => write!(f, "vwredsumu.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::Vwredsum { vd, vs2, vs1, vm } => write!(f, "vwredsum.vs {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
        }
    }
}

/// Format mask suffix for display
#[inline(always)]
fn mask_suffix(vm: &bool) -> &'static str {
    if *vm { "" } else { ", v0.t" }
}
