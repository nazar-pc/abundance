//! ZveXx configuration instructions

#[cfg(test)]
mod tests;

use crate::hart::{HartConfig, VectorHartConfig};
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V ZveXx configuration instruction.
///
/// These instructions set the vector type (`vtype`) and vector length (`vl`) registers. They use
/// the OP-V major opcode (0b101_0111) with funct3=0b111 (OPCFG).
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
#[doc(hidden)]
pub enum ZveXxConfigInstruction<Hart>
where
    Hart: HartConfig,
{
    /// Set vector length and type from GPR
    ///
    /// `vsetvli rd, rs1, vtypei`
    /// rd = new vl, rs1 = AVL, vtypei = new vtype setting (11-bit immediate)
    Vsetvli { rd: Hart::Reg, rs1: Hart::Reg, vtypei: u16 },
    /// Set vector length and type from immediate AVL
    ///
    /// `vsetivli rd, uimm, vtypei`
    /// rd = new vl, uimm\[4:0] = AVL, vtypei = new vtype setting (10-bit immediate)
    Vsetivli { rd: Hart::Reg, uimm: u8, vtypei: u16 },
    /// Set vector length and type from GPRs
    ///
    /// `vsetvl rd, rs1, rs2`
    /// rd = new vl, rs1 = AVL, rs2 = new vtype value
    Vsetvl { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
}

#[instruction]
const impl<Reg, Hart> Instruction for ZveXxConfigInstruction<Hart>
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

        let rd_bits = ((instruction >> 7) & 0x1f).truncate::<u8>();
        let funct3 = ((instruction >> 12) & 0b111).truncate::<u8>();
        let rs1_bits = ((instruction >> 15) & 0x1f).truncate::<u8>();
        let bit31 = (instruction >> 31) & 1;
        let bit30 = (instruction >> 30) & 1;

        // OPCFG: funct3 = 0b111
        if funct3 != 0b111 {
            None?;
        }

        let rd = Reg::from_bits(rd_bits)?;

        if bit31 == 0 {
            // vsetvli: bit31=0
            // [0|zimm[10:0]|rs1|111|rd|1010_111]
            let rs1 = Reg::from_bits(rs1_bits)?;
            let vtypei = ((instruction >> 20) & 0x7ff).truncate::<u16>();
            Some(Self::Vsetvli { rd, rs1, vtypei })
        } else {
            // bit31=1: vsetivli or vsetvl
            if bit30 == 1 {
                // vsetivli: bits[31:30]=11
                // [11|zimm[9:0]|uimm[4:0]|111|rd|101_0111]

                let uimm = rs1_bits;
                let vtypei = ((instruction >> 20) & 0x3ff).truncate::<u16>();
                Some(Self::Vsetivli { rd, uimm, vtypei })
            } else {
                // vsetvl: bit31=1, bit30=0
                // [1000000|rs2|rs1|111|rd|101_0111]

                // bits[29:25] must be 0b0_0000
                let bits_29_25 = ((instruction >> 25) & 0b1_1111).truncate::<u8>();
                if bits_29_25 != 0 {
                    None?;
                }
                let rs1 = Reg::from_bits(rs1_bits)?;
                let rs2_bits = ((instruction >> 20) & 0x1f).truncate::<u8>();
                let rs2 = Reg::from_bits(rs2_bits)?;
                Some(Self::Vsetvl { rd, rs1, rs2 })
            }
        }
    }

    #[inline(always)]
    fn size(&self) -> u8 {
        const { size_of::<u32>().strict_cast::<u8>() }
    }
}

#[instruction]
impl<Reg, Hart> fmt::Display for ZveXxConfigInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[rustfmt::skip]
        match self {
            Self::Vsetvli { rd, rs1, vtypei } => write!(f, "vsetvli {rd}, {rs1}, {vtypei}"),
            Self::Vsetivli { rd, uimm, vtypei } => write!(f, "vsetivli {rd}, {uimm}, {vtypei}"),
            Self::Vsetvl { rd, rs1, rs2 } => write!(f, "vsetvl {rd}, {rs1}, {rs2}"),
        }
    }
}
