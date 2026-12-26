//! Zifencei extension

#[cfg(test)]
mod tests;

use crate::hart::HartConfig;
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V Zifencei instruction
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
pub enum ZifenceiInstruction<Hart>
where
    Hart: HartConfig,
{
    /// Instruction-fetch fence
    FenceI,
}

#[instruction]
const impl<Reg, Hart> Instruction for ZifenceiInstruction<Hart>
where
    Reg: [const] Register,
    Hart: [const] HartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[IsaExtension::new("zifencei", 2, 0)];

    const ALIGNMENT: u8 = align_of::<u32>().strict_cast::<u8>();

    type Hart = Hart;

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn try_decode(instruction: u32) -> Option<Self> {
        let opcode = (instruction & 0b111_1111).truncate::<u8>();
        let funct3 = ((instruction >> 12) & 0b111).truncate::<u8>();

        // MISC-MEM major opcode, funct3=001
        if opcode != 0b000_1111 || funct3 != 0b001 {
            None?;
        }

        // `rd`, `rs1` and the immediate are all reserved and must be ignored by implementations
        // rather than checked, so any encoding with funct3=001 in this opcode is a valid `fence.i`
        Some(Self::FenceI)
    }

    #[inline(always)]
    fn size(&self) -> u8 {
        const { size_of::<u32>().strict_cast::<u8>() }
    }
}

#[instruction]
impl<Reg, Hart> fmt::Display for ZifenceiInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FenceI => write!(f, "fence.i"),
        }
    }
}
