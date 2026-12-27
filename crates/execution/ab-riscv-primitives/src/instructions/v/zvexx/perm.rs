//! ZveXx permutation instructions

#[cfg(test)]
mod tests;

use crate::hart::{HartConfig, VectorHartConfig};
use crate::instructions::{ImplementedExtension, Instruction, IsaExtension};
use crate::registers::general_purpose::Register;
use crate::registers::vector::VReg;
use ab_riscv_macros::instruction;
use core::fmt;

/// RISC-V ZveXx permutation instruction
///
/// Includes integer scalar moves, slides, gathers, compress, and whole
/// register moves. Floating-point scalar moves and floating-point slides
/// are excluded (they belong to Zve64f/Zve64d).
///
/// All instructions use the OP-V major opcode (0b101_0111).
#[instruction]
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[rustfmt::skip]
#[doc(hidden)]
pub enum ZveXxPermInstruction<Hart>
where
    Hart: HartConfig,
{
    /// `vmv.x.s rd, vs2` - Copy scalar element 0 of vs2 to GPR rd
    ///
    /// funct6=01_0000, OPMVV, vs1=0_0000, vm=1
    VmvXS { rd: Hart::Reg, vs2: VReg },
    /// `vmv.s.x vd, rs1` - Copy scalar GPR rs1 to element 0 of vd
    ///
    /// funct6=01_0000, OPMVX, vs2=0_0000, vm=1
    VmvSX { vd: VReg, rs1: Hart::Reg },
    /// `vslideup.vx vd, vs2, rs1, vm` - Slide elements up by scalar amount
    ///
    /// funct6=00_1110, OPIVX
    VslideupVx { vd: VReg,  vs2: VReg, rs1: Hart::Reg, vm: bool },
    /// `vslideup.vi vd, vs2, uimm, vm` - Slide elements up by immediate amount
    ///
    /// funct6=00_1110, OPIVI
    VslideupVi { vd: VReg,  vs2: VReg, uimm: u8, vm: bool },
    /// `vslidedown.vx vd, vs2, rs1, vm` - Slide elements down by scalar amount
    ///
    /// funct6=00_1111, OPIVX
    VslidedownVx { vd: VReg,  vs2: VReg, rs1: Hart::Reg, vm: bool },
    /// `vslidedown.vi vd, vs2, uimm, vm` - Slide elements down by immediate amount
    ///
    /// funct6=00_1111, OPIVI
    VslidedownVi { vd: VReg,  vs2: VReg, uimm: u8, vm: bool },
    /// `vslide1up.vx vd, vs2, rs1, vm` - Slide up by 1 and insert scalar at element 0
    ///
    /// funct6=00_1110, OPMVX
    Vslide1upVx { vd: VReg,  vs2: VReg, rs1: Hart::Reg, vm: bool },
    /// `vslide1down.vx vd, vs2, rs1, vm` - Slide down by 1 and insert scalar at top
    ///
    /// funct6=00_1111, OPMVX
    Vslide1downVx { vd: VReg,  vs2: VReg, rs1: Hart::Reg, vm: bool },
    /// `vrgather.vv vd, vs2, vs1, vm` - Gather elements from vs2 using indices in vs1
    ///
    /// funct6=00_1100, OPIVV
    VrgatherVv { vd: VReg,  vs2: VReg, vs1: VReg, vm: bool },
    /// `vrgather.vx vd, vs2, rs1, vm` - Gather elements from vs2 using scalar index
    ///
    /// funct6=00_1100, OPIVX
    VrgatherVx { vd: VReg,  vs2: VReg, rs1: Hart::Reg, vm: bool },
    /// `vrgather.vi vd, vs2, uimm, vm` - Gather elements from vs2 using immediate index
    ///
    /// funct6=00_1100, OPIVI
    VrgatherVi { vd: VReg,  vs2: VReg, uimm: u8, vm: bool },
    /// `vrgatherei16.vv vd, vs2, vs1, vm` - Gather with 16-bit indices
    ///
    /// funct6=00_1110, OPIVV
    Vrgatherei16Vv { vd: VReg,  vs2: VReg, vs1: VReg, vm: bool },
    /// `vmerge.vvm vd, vs2, vs1, v0` / `vmv.v.v vd, vs1` (when vm=1)
    ///
    /// funct6=01_0111, OPIVV
    VmergeVvm { vd: VReg, vs2: VReg, vs1: VReg, vm: bool },
    /// `vmerge.vxm vd, vs2, rs1, v0` / `vmv.v.x vd, rs1` (when vm=1)
    ///
    /// funct6=01_0111, OPIVX
    VmergeVxm { vd: VReg, vs2: VReg, rs1: Hart::Reg, vm: bool },
    /// `vmerge.vim vd, vs2, simm5, v0` / `vmv.v.i vd, simm5` (when vm=1)
    ///
    /// funct6=01_0111, OPIVI
    VmergeVim { vd: VReg, vs2: VReg, simm5: i8, vm: bool },
    /// `vcompress.vm vd, vs2, vs1` - Compress active elements from vs2 under mask vs1
    ///
    /// funct6=01_0111, OPMVV, vm=1 (always unmasked)
    VcompressVm { vd: VReg,  vs2: VReg, vs1: VReg },
    /// `vmv1r.v vd, vs2` - Whole register move (1 register)
    ///
    /// funct6=10_0111, OPIVI, simm5=0_0000, vm=1
    Vmv1rV { vd: VReg, vs2: VReg },
    /// `vmv2r.v vd, vs2` - Whole register move (2 registers)
    ///
    /// funct6=10_0111, OPIVI, simm5=0_0001, vm=1
    Vmv2rV { vd: VReg, vs2: VReg },
    /// `vmv4r.v vd, vs2` - Whole register move (4 registers)
    ///
    /// funct6=10_0111, OPIVI, simm5=0_0011, vm=1
    Vmv4rV { vd: VReg, vs2: VReg },
    /// `vmv8r.v vd, vs2` - Whole register move (8 registers)
    ///
    /// funct6=10_0111, OPIVI, simm5=0_0111, vm=1
    Vmv8rV { vd: VReg, vs2: VReg },
}

#[instruction]
const impl<Reg, Hart> Instruction for ZveXxPermInstruction<Hart>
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

        match funct6 {
            // 01_0000: vmv.x.s (OPMVV) / vmv.s.x (OPMVX)
            0b01_0000 => match funct3 {
                // OPMVV
                0b010 => {
                    // vmv.x.s rd, vs2 - vs1=00000, vm=1
                    if vs1_bits != 0 || !vm {
                        None?;
                    }
                    let rd = Reg::from_bits(vd_bits)?;
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    Some(Self::VmvXS { rd, vs2 })
                }
                // OPMVX
                0b110 => {
                    // vmv.s.x vd, rs1 - vs2=00000, vm=1
                    if vs2_bits != 0 || !vm {
                        None?;
                    }
                    let vd = VReg::from_bits(vd_bits)?;
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::VmvSX { vd, rs1 })
                }
                _ => None,
            },
            // 00_1100: vrgather
            0b00_1100 => match funct3 {
                // OPIVV
                0b000 => {
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let vs1 = VReg::from_bits(vs1_bits)?;
                    if vs1.is_mask(vm) {
                        None?;
                    }
                    Some(Self::VrgatherVv { vd, vs2, vs1, vm })
                }
                // OPIVX
                0b100 => {
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::VrgatherVx { vd, vs2, rs1, vm })
                }
                // OPIVI
                0b011 => {
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let uimm = vs1_bits;
                    Some(Self::VrgatherVi { vd, vs2, uimm, vm })
                }
                _ => None,
            },
            // 00_1110: vslideup / vslide1up / vrgatherei16
            0b00_1110 => match funct3 {
                // OPIVV
                0b000 => {
                    // vrgatherei16.vv
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let vs1 = VReg::from_bits(vs1_bits)?;
                    if vs1.is_mask(vm) {
                        None?;
                    }
                    Some(Self::Vrgatherei16Vv { vd, vs2, vs1, vm })
                }
                // OPIVX
                0b100 => {
                    // vslideup.vx
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::VslideupVx { vd, vs2, rs1, vm })
                }
                // OPIVI
                0b011 => {
                    // vslideup.vi
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let uimm = vs1_bits;
                    Some(Self::VslideupVi { vd, vs2, uimm, vm })
                }
                // OPMVX
                0b110 => {
                    // vslide1up.vx
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::Vslide1upVx { vd, vs2, rs1, vm })
                }
                _ => None,
            },
            // 00_1111: vslidedown / vslide1down
            0b00_1111 => match funct3 {
                // OPIVX
                0b100 => {
                    // vslidedown.vx
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::VslidedownVx { vd, vs2, rs1, vm })
                }
                // OPIVI
                0b011 => {
                    // vslidedown.vi
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let uimm = vs1_bits;
                    Some(Self::VslidedownVi { vd, vs2, uimm, vm })
                }
                // OPMVX
                0b110 => {
                    // vslide1down.vx
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::Vslide1downVx { vd, vs2, rs1, vm })
                }
                _ => None,
            },
            // 01_0111: vmerge/vmv.v.* (OPIVV/OPIVX/OPIVI) and vcompress (OPMVV)
            0b01_0111 => match funct3 {
                // OPIVV: vmerge.vvm / vmv.v.v
                0b000 => {
                    // When unmasked (vm=1), this is `vmv.v.v`, which has no mask/second source
                    // operand: `vs2` is fixed to `v0` by the encoding, and any other value is
                    // reserved
                    if vm && vs2_bits != 0 {
                        None?;
                    }
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let vs1 = VReg::from_bits(vs1_bits)?;
                    if vs1.is_mask(vm) {
                        None?;
                    }
                    Some(Self::VmergeVvm { vd, vs2, vs1, vm })
                }
                // OPMVV: vcompress.vm
                0b010 => {
                    if !vm {
                        None?;
                    }
                    let vd = VReg::from_bits(vd_bits)?;
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let vs1 = VReg::from_bits(vs1_bits)?;
                    if vs1.is_mask(vm) {
                        None?;
                    }
                    Some(Self::VcompressVm { vd, vs2, vs1 })
                }
                // OPIVI: vmerge.vim / vmv.v.i
                0b011 => {
                    // When unmasked (vm=1), this is `vmv.v.i`: `vs2` is fixed to `v0` by the
                    // encoding, and any other value is reserved
                    if vm && vs2_bits != 0 {
                        None?;
                    }
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    // sign-extend 5-bit
                    let simm5 = (vs1_bits.cast_signed() << 3) >> 3;
                    Some(Self::VmergeVim { vd, vs2, simm5, vm })
                }
                // OPIVX: vmerge.vxm / vmv.v.x
                0b100 => {
                    // When unmasked (vm=1), this is `vmv.v.x`: `vs2` is fixed to `v0` by the
                    // encoding, and any other value is reserved
                    if vm && vs2_bits != 0 {
                        None?;
                    }
                    let vd = VReg::from_bits(vd_bits)?;
                    if vd.is_mask(vm) {
                        None?;
                    }
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let rs1 = Reg::from_bits(vs1_bits)?;
                    Some(Self::VmergeVxm { vd, vs2, rs1, vm })
                }
                _ => None,
            },
            // 10_0111: vmvNr.v (whole register move)
            0b10_0111 => match funct3 {
                // OPIVI
                0b011 => {
                    // vm must be 1
                    if !vm {
                        None?;
                    }
                    let vd = VReg::from_bits(vd_bits)?;
                    let vs2 = VReg::from_bits(vs2_bits)?;
                    if vs2.is_mask(vm) {
                        None?;
                    }
                    let nr_hint = vs1_bits;
                    match nr_hint {
                        0b00000 => Some(Self::Vmv1rV { vd, vs2 }),
                        0b00001 => Some(Self::Vmv2rV { vd, vs2 }),
                        0b00011 => Some(Self::Vmv4rV { vd, vs2 }),
                        0b00111 => Some(Self::Vmv8rV { vd, vs2 }),
                        _ => None,
                    }
                }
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
impl<Reg, Hart> fmt::Display for ZveXxPermInstruction<Hart>
where
    Reg: fmt::Display,
    Hart: HartConfig<Reg = Reg>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[rustfmt::skip]
        match self {
            Self::VmvXS { rd, vs2 } => write!(f, "vmv.x.s {rd}, {vs2}"),
            Self::VmvSX { vd, rs1 } => write!(f, "vmv.s.x {vd}, {rs1}"),
            Self::VslideupVx { vd, vs2, rs1, vm } => write!(f, "vslideup.vx {vd}, {vs2}, {rs1}{}", mask_suffix(vm)),
            Self::VslideupVi { vd, vs2, uimm, vm } => write!(f, "vslideup.vi {vd}, {vs2}, {uimm}{}", mask_suffix(vm)),
            Self::VslidedownVx { vd, vs2, rs1, vm } => write!(f, "vslidedown.vx {vd}, {vs2}, {rs1}{}", mask_suffix(vm)),
            Self::VslidedownVi { vd, vs2, uimm, vm } => write!(f, "vslidedown.vi {vd}, {vs2}, {uimm}{}", mask_suffix(vm)),
            Self::Vslide1upVx { vd, vs2, rs1, vm } => write!(f, "vslide1up.vx {vd}, {vs2}, {rs1}{}", mask_suffix(vm)),
            Self::Vslide1downVx { vd, vs2, rs1, vm } => write!(f, "vslide1down.vx {vd}, {vs2}, {rs1}{}", mask_suffix(vm)),
            Self::VrgatherVv { vd, vs2, vs1, vm } => write!(f, "vrgather.vv {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::VrgatherVx { vd, vs2, rs1, vm } => write!(f, "vrgather.vx {vd}, {vs2}, {rs1}{}", mask_suffix(vm)),
            Self::VrgatherVi { vd, vs2, uimm, vm } => write!(f, "vrgather.vi {vd}, {vs2}, {uimm}{}", mask_suffix(vm)),
            Self::Vrgatherei16Vv { vd, vs2, vs1, vm } => write!(f, "vrgatherei16.vv {vd}, {vs2}, {vs1}{}", mask_suffix(vm)),
            Self::VmergeVvm { vd, vs2, vs1, vm } => {
                if *vm {
                    write!(f, "vmv.v.v {vd}, {vs1}")
                } else {
                    write!(f, "vmerge.vvm {vd}, {vs2}, {vs1}, v0")
                }
            }
            Self::VmergeVxm { vd, vs2, rs1, vm } => {
                if *vm {
                    write!(f, "vmv.v.x {vd}, {rs1}")
                } else {
                    write!(f, "vmerge.vxm {vd}, {vs2}, {rs1}, v0")
                }
            }
            Self::VmergeVim { vd, vs2, simm5, vm } => {
                if *vm {
                    write!(f, "vmv.v.i {vd}, {simm5}")
                } else {
                    write!(f, "vmerge.vim {vd}, {vs2}, {simm5}, v0")
                }
            }
            Self::VcompressVm { vd, vs2, vs1 } => write!(f, "vcompress.vm {vd}, {vs2}, {vs1}"),
            Self::Vmv1rV { vd, vs2 } => write!(f, "vmv1r.v {vd}, {vs2}"),
            Self::Vmv2rV { vd, vs2 } => write!(f, "vmv2r.v {vd}, {vs2}"),
            Self::Vmv4rV { vd, vs2 } => write!(f, "vmv4r.v {vd}, {vs2}"),
            Self::Vmv8rV { vd, vs2 } => write!(f, "vmv8r.v {vd}, {vs2}"),
        }
    }
}

/// Format mask suffix for display
#[inline(always)]
fn mask_suffix(vm: &bool) -> &'static str {
    if *vm { "" } else { ", v0.t" }
}
