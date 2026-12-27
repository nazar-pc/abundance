//! RV64 Zknd extension

#[cfg(test)]
mod tests;

use crate::hart::HartConfig;
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use ab_riscv_macros::instruction;
use core::fmt;

/// AES key schedule round constant number
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u8)]
pub enum Rv64ZkndKsRnum {
    R0 = 0x0,
    R1 = 0x1,
    R2 = 0x2,
    R3 = 0x3,
    R4 = 0x4,
    R5 = 0x5,
    R6 = 0x6,
    R7 = 0x7,
    R8 = 0x8,
    R9 = 0x9,
    Final = 0xA,
}

const impl From<Rv64ZkndKsRnum> for u8 {
    #[inline(always)]
    fn from(rnum: Rv64ZkndKsRnum) -> Self {
        rnum as u8
    }
}

const impl From<Rv64ZkndKsRnum> for usize {
    #[inline(always)]
    fn from(rnum: Rv64ZkndKsRnum) -> Self {
        usize::from(rnum as u8)
    }
}

impl fmt::Display for Rv64ZkndKsRnum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&(*self as u8), f)
    }
}

impl Rv64ZkndKsRnum {
    /// Round constants `RC[0..=9]`, indexed by rnum (0-based).
    /// `RC[rnum]` corresponds to FIPS 197 `Rcon[rnum+1]`.
    const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

    /// Create from raw bits
    #[inline(always)]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0x0 => Some(Self::R0),
            0x1 => Some(Self::R1),
            0x2 => Some(Self::R2),
            0x3 => Some(Self::R3),
            0x4 => Some(Self::R4),
            0x5 => Some(Self::R5),
            0x6 => Some(Self::R6),
            0x7 => Some(Self::R7),
            0x8 => Some(Self::R8),
            0x9 => Some(Self::R9),
            0xA => Some(Self::Final),
            _ => None,
        }
    }

    /// Round constant (unless final)
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
    pub const fn constant(self) -> Option<u8> {
        if matches!(self, Rv64ZkndKsRnum::Final) {
            None
        } else {
            Some(Self::RCON[usize::from(self)])
        }
    }
}

/// RISC-V RV64 instructions shared between Zknd and Zkne extensions (AES key schedule).
///
/// Not an extension on its own, only exists such that both Zknd and Zkne can inherit it.
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
pub enum Rv64ZkndZkneSharedInstruction<Hart>
where
    Hart: HartConfig,
{
    /// AES key schedule step 1 (rnum in 0..=10)
    Aes64Ks1i {
        rd: Hart::Reg,
        rs1: Hart::Reg,
        rnum: Rv64ZkndKsRnum,
    },
    /// AES key schedule step 2
    Aes64Ks2 { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
}

#[instruction]
const impl<Reg, Hart> Instruction for Rv64ZkndZkneSharedInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: [const] HartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[];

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
            // R-type: OP opcode (0x33)
            //   aes64ks2: funct7=0b011_1111, funct3=0 -> MATCH=0x7e00_0033
            0b011_0011 => {
                if funct3 != 0b000 {
                    None?;
                }
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let rs2 = Reg::from_bits(rs2_bits)?;
                match funct7 {
                    0b011_1111 => Some(Self::Aes64Ks2 { rd, rs1, rs2 }),
                    _ => None,
                }
            }
            // I-type: OP-IMM opcode (0x13), funct3=0b001
            //   aes64ks1i: imm[11:5]=0b001_1000, imm[4]=1, imm[3:0]=rnum     -> MATCH=0x3100_1013+
            0b001_0011 => {
                if funct3 != 0b001 {
                    None?;
                }
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let imm12 = instruction >> 20;
                if (imm12 >> 5) == 0b001_1000 && (imm12 & 0b1_0000) != 0 {
                    // bits[11:5]=0b0011000, bit[4]=1, bits[3:0]=rnum
                    let rnum = Rv64ZkndKsRnum::from_bits((imm12 & 0xf).truncate::<u8>())?;
                    Some(Self::Aes64Ks1i { rd, rs1, rnum })
                } else {
                    None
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
impl<Reg, Hart> fmt::Display for Rv64ZkndZkneSharedInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Aes64Ks1i { rd, rs1, rnum } => write!(f, "aes64ks1i {rd}, {rs1}, {rnum}"),
            Self::Aes64Ks2 { rd, rs1, rs2 } => write!(f, "aes64ks2 {rd}, {rs1}, {rs2}"),
        }
    }
}

/// RISC-V RV64 Zknd instructions (AES decryption and key schedule)
#[instruction(
    reorder = [Aes64Ds, Aes64Dsm, Aes64Im],
    inherit = [Rv64ZkndZkneSharedInstruction],
)]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
pub enum Rv64ZkndInstruction<Hart>
where
    Hart: HartConfig,
{
    /// AES final round decryption: InvShiftRows + InvSubBytes, no MixColumns
    Aes64Ds { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    /// AES middle round decryption: InvShiftRows + InvSubBytes + InvMixColumns
    Aes64Dsm { rd: Hart::Reg, rs1: Hart::Reg, rs2: Hart::Reg },
    /// AES inverse MixColumns on each 32-bit word of rs1
    Aes64Im { rd: Hart::Reg, rs1: Hart::Reg },
}

#[instruction]
const impl<Reg, Hart> Instruction for Rv64ZkndInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: [const] HartConfig<Reg = Reg>,
{
    const OWN_ISA_EXTENSIONS: &'static [IsaExtension] = &[IsaExtension::new("zknd", 1, 0)];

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
            // R-type: OP opcode (0x33)
            //   aes64ds:  funct7=0b001_1101, funct3=0 -> MATCH=0x3a00_0033
            //   aes64dsm: funct7=0b001_1111, funct3=0 -> MATCH=0x3e00_0033
            0b011_0011 => {
                if funct3 != 0b000 {
                    None?;
                }
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let rs2 = Reg::from_bits(rs2_bits)?;
                match funct7 {
                    0b001_1101 => Some(Self::Aes64Ds { rd, rs1, rs2 }),
                    0b001_1111 => Some(Self::Aes64Dsm { rd, rs1, rs2 }),
                    _ => None,
                }
            }
            // I-type: OP-IMM opcode (0x13), funct3=0b001
            //   aes64im:   imm[11:0]=0x300  (funct7=0b001_1000, rs2=0b0_0000) -> MATCH=0x3000_1013
            0b001_0011 => {
                if funct3 != 0b001 {
                    None?;
                }
                let rd = Reg::from_bits(rd_bits)?;
                let rs1 = Reg::from_bits(rs1_bits)?;
                let imm12 = instruction >> 20;
                if imm12 == 0x300 {
                    Some(Self::Aes64Im { rd, rs1 })
                } else {
                    None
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
impl<Reg, Hart> fmt::Display for Rv64ZkndInstruction<Hart>
where
    Reg: fmt::Display + Copy,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Aes64Ds { rd, rs1, rs2 } => write!(f, "aes64ds {rd}, {rs1}, {rs2}"),
            Self::Aes64Dsm { rd, rs1, rs2 } => write!(f, "aes64dsm {rd}, {rs1}, {rs2}"),
            Self::Aes64Im { rd, rs1 } => write!(f, "aes64im {rd}, {rs1}"),
        }
    }
}
