//! RV64 Zmmul extension (multiplication subset of M extension)

#[cfg(test)]
mod tests;

use crate::hart::HartConfig;
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V RV64 Zmmul instruction
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
pub enum Rv64ZmmulInstruction<Hart>
where
    Hart: HartConfig,
{
    Mul { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Mulh { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Mulhsu { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    Mulhu { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },

    // RV64 Zmmul instructions
    Mulw { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
}

#[instruction]
const impl<Reg, Hart> Instruction for Rv64ZmmulInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: [const] HartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[IsaExtension::new("zmmul", 1, 0)];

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
        let funct7 = ((instruction >> 25) & 0b111_1111).truncate::<u8>();

        match opcode {
            // R-type
            0b011_0011 => {
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let rs2 = Reg::from_bits(rs2_bits)?;
                match (funct3, funct7) {
                    (0b000, 0b000_0001) => Some(Self::Mul { rd, rs1, rs2 }),
                    (0b001, 0b000_0001) => Some(Self::Mulh { rd, rs1, rs2 }),
                    (0b010, 0b000_0001) => Some(Self::Mulhsu { rd, rs1, rs2 }),
                    (0b011, 0b000_0001) => Some(Self::Mulhu { rd, rs1, rs2 }),
                    _ => None,
                }
            }
            // R-type W
            0b011_1011 => {
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let rs2 = Reg::from_bits(rs2_bits)?;
                match (funct3, funct7) {
                    (0b000, 0b000_0001) => Some(Self::Mulw { rd, rs1, rs2 }),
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
impl<Reg, Hart> fmt::Display for Rv64ZmmulInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mul { rd, rs1, rs2 } => write!(f, "mul {rd}, {rs1}, {rs2}"),
            Self::Mulh { rd, rs1, rs2 } => write!(f, "mulh {rd}, {rs1}, {rs2}"),
            Self::Mulhsu { rd, rs1, rs2 } => write!(f, "mulhsu {rd}, {rs1}, {rs2}"),
            Self::Mulhu { rd, rs1, rs2 } => write!(f, "mulhu {rd}, {rs1}, {rs2}"),

            Self::Mulw { rd, rs1, rs2 } => write!(f, "mulw {rd}, {rs1}, {rs2}"),
        }
    }
}
