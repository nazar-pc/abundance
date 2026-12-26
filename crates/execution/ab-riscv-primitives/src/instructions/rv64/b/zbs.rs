//! RV64 Zbs extension

#[cfg(test)]
mod tests;

use crate::hart::HartConfig;
use crate::instructions::utils::Shamt;
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V RV64 Zbs instruction (Single-bit instructions)
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
pub enum Rv64ZbsInstruction<Hart>
where
    Hart: HartConfig,
{
    // Single-Bit Set
    Bset { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Bseti { rd: Hart::Reg, rs1: Hart::Reg, shamt: Shamt<u64> },

    // Single-Bit Clear
    Bclr { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Bclri { rd: Hart::Reg, rs1: Hart::Reg, shamt: Shamt<u64> },

    // Single-Bit Invert
    Binv { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Binvi { rd: Hart::Reg, rs1: Hart::Reg, shamt: Shamt<u64> },

    // Single-Bit Extract
    Bext { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Bexti { rd: Hart::Reg, rs1: Hart::Reg, shamt: Shamt<u64> },
}

#[instruction]
const impl<Reg, Hart> Instruction for Rv64ZbsInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: [const] HartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[IsaExtension::new("zbs", 1, 0)];

    const ALIGNMENT: u8 = align_of::<u32>().strict_cast::<u8>();

    type Hart = Hart;

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn try_decode(instruction: u32) -> Option<Self> {
        let opcode = (instruction & 0b111_1111).truncate::<u8>();
        let rd_bits = ((instruction >> 7) & 0x1f).truncate::<u8>();
        let funct3 = ((instruction >> 12) & 0b111).truncate::<u8>();
        let rs1_bits = ((instruction >> 15) & 0x1f).truncate::<u8>();
        let rs2_bits = ((instruction >> 20) & 0x1f).truncate::<u8>();
        let shamt = Shamt::<u64>::new(((instruction >> 20) & 0x3f).truncate::<u8>())?;
        let funct7 = ((instruction >> 25) & 0b111_1111).truncate::<u8>();
        let funct6 = ((instruction >> 26) & 0b11_1111).truncate::<u8>();

        match opcode {
            // R-type instructions
            0b011_0011 => {
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let rs2 = Reg::from_bits(rs2_bits)?;
                match (funct3, funct7) {
                    (0b001, 0b001_0100) => Some(Self::Bset { rd, rs1, rs2 }),
                    (0b001, 0b010_0100) => Some(Self::Bclr { rd, rs1, rs2 }),
                    (0b001, 0b011_0100) => Some(Self::Binv { rd, rs1, rs2 }),
                    (0b101, 0b010_0100) => Some(Self::Bext { rd, rs1, rs2 }),
                    _ => None,
                }
            }
            // I-type instructions
            0b001_0011 => {
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                match (funct3, funct6) {
                    (0b001, 0b00_1010) => Some(Self::Bseti { rd, rs1, shamt }),
                    (0b001, 0b01_0010) => Some(Self::Bclri { rd, rs1, shamt }),
                    (0b001, 0b01_1010) => Some(Self::Binvi { rd, rs1, shamt }),
                    (0b101, 0b01_0010) => Some(Self::Bexti { rd, rs1, shamt }),
                    _ => None,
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
impl<Reg, Hart> fmt::Display for Rv64ZbsInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bset { rd, rs1, rs2 } => write!(f, "bset {rd}, {rs1}, {rs2}"),
            Self::Bseti { rd, rs1, shamt } => write!(f, "bseti {rd}, {rs1}, {shamt}"),
            Self::Bclr { rd, rs1, rs2 } => write!(f, "bclr {rd}, {rs1}, {rs2}"),
            Self::Bclri { rd, rs1, shamt } => write!(f, "bclri {rd}, {rs1}, {shamt}"),
            Self::Binv { rd, rs1, rs2 } => write!(f, "binv {rd}, {rs1}, {rs2}"),
            Self::Binvi { rd, rs1, shamt } => write!(f, "binvi {rd}, {rs1}, {shamt}"),
            Self::Bext { rd, rs1, rs2 } => write!(f, "bext {rd}, {rs1}, {rs2}"),
            Self::Bexti { rd, rs1, shamt } => write!(f, "bexti {rd}, {rs1}, {shamt}"),
        }
    }
}
