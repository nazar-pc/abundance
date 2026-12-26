//! Zicsr extension

#[cfg(test)]
mod tests;

use crate::hart::HartConfig;
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V Zicsr instruction (Control and Status Register)
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
pub enum ZicsrInstruction<Hart>
where
    Hart: HartConfig,
{
    Csrrw { rd: Hart::Reg, rs1: Hart::Reg, csr_index: u16 },
    Csrrs { rd: Hart::Reg, rs1: Hart::Reg, csr_index: u16 },
    Csrrc { rd: Hart::Reg, rs1: Hart::Reg, csr_index: u16 },
    Csrrwi { rd: Hart::Reg, zimm: u8, csr_index: u16 },
    Csrrsi { rd: Hart::Reg, zimm: u8, csr_index: u16 },
    Csrrci { rd: Hart::Reg, zimm: u8, csr_index: u16 },
}

#[instruction]
const impl<Reg, Hart> Instruction for ZicsrInstruction<Hart>
where
    Reg: [const] Register,
    Hart: [const] HartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[IsaExtension::new("zicsr", 2, 0)];

    const ALIGNMENT: u8 = align_of::<u32>().strict_cast::<u8>();

    type Hart = Hart;

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn try_decode(instruction: u32) -> Option<Self> {
        let opcode = (instruction & 0b111_1111).truncate::<u8>();
        let rd_bits = ((instruction >> 7) & 0x1f).truncate::<u8>();
        let funct3 = ((instruction >> 12) & 0b111).truncate::<u8>();
        let rs1_bits = ((instruction >> 15) & 0x1f).truncate::<u8>();
        let csr_bits = ((instruction >> 20) & 0x0fff).truncate::<u16>();

        match opcode {
            0b111_0011 => {
                let rd = Reg::from_bits(rd_bits)?;
                match funct3 {
                    0b001 => {
                        let rs1 = Reg::from_bits(rs1_bits)?;
                        Some(Self::Csrrw {
                            rd,
                            rs1,
                            csr_index: csr_bits,
                        })
                    }
                    0b010 => {
                        let rs1 = Reg::from_bits(rs1_bits)?;
                        Some(Self::Csrrs {
                            rd,
                            rs1,
                            csr_index: csr_bits,
                        })
                    }
                    0b011 => {
                        let rs1 = Reg::from_bits(rs1_bits)?;
                        Some(Self::Csrrc {
                            rd,
                            rs1,
                            csr_index: csr_bits,
                        })
                    }
                    0b101 => Some(Self::Csrrwi {
                        rd,
                        zimm: rs1_bits,
                        csr_index: csr_bits,
                    }),
                    0b110 => Some(Self::Csrrsi {
                        rd,
                        zimm: rs1_bits,
                        csr_index: csr_bits,
                    }),
                    0b111 => Some(Self::Csrrci {
                        rd,
                        zimm: rs1_bits,
                        csr_index: csr_bits,
                    }),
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
impl<Reg, Hart> fmt::Display for ZicsrInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Csrrw { rd, rs1, csr_index } => write!(f, "csrrw {rd}, {csr_index}, {rs1}"),
            Self::Csrrs { rd, rs1, csr_index } => write!(f, "csrrs {rd}, {csr_index}, {rs1}"),
            Self::Csrrc { rd, rs1, csr_index } => write!(f, "csrrc {rd}, {csr_index}, {rs1}"),
            Self::Csrrwi {
                rd,
                zimm,
                csr_index,
            } => write!(f, "csrrwi {rd}, {csr_index}, {zimm}"),
            Self::Csrrsi {
                rd,
                zimm,
                csr_index,
            } => write!(f, "csrrsi {rd}, {csr_index}, {zimm}"),
            Self::Csrrci {
                rd,
                zimm,
                csr_index,
            } => write!(f, "csrrci {rd}, {csr_index}, {zimm}"),
        }
    }
}
