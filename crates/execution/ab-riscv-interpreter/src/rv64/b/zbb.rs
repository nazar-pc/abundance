//! RV64 Zbb extension

pub mod rv64_zbb_helpers;
#[cfg(test)]
mod tests;

use crate::{
    ExecutableInstruction, ExecutableInstructionCsr, ExecutableInstructionOperands, ExecutionError,
    ExecutionResult, FetchInstructionResult, InstructionFetcher, OpaqueThreadedExecutionResult,
    RegisterFile, Rs1Rs2OperandValues, Rs1Rs2Operands, ThreadedExecutableInstruction,
    ThreadedExecutionResult,
};
use ab_riscv_macros::instruction_execution;
use ab_riscv_primitives::prelude::*;

#[instruction_execution]
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZbbZbkbSharedInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZbbZbkbSharedInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZbbZbkbSharedInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
    Regs: [const] RegisterFile<Reg>,
{
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn execute(
        self,
        Rs1Rs2OperandValues {
            rs1_value,
            rs2_value,
        }: Rs1Rs2OperandValues<Reg::Type>,
        _regs: &mut Regs,
        _env: &mut Env,
        _memory: &mut Memory,
        _program_counter: &PC,
    ) -> ExecutionResult<Reg> {
        match self {
            Self::Andn { rd, rs1: _, rs2: _ } => {
                let value = rs1_value & !rs2_value;
                ExecutionResult::Continue { rd, value }
            }
            Self::Orn { rd, rs1: _, rs2: _ } => {
                let value = rs1_value | !rs2_value;
                ExecutionResult::Continue { rd, value }
            }
            Self::Xnor { rd, rs1: _, rs2: _ } => {
                let value = !(rs1_value ^ rs2_value);
                ExecutionResult::Continue { rd, value }
            }
            Self::Rol { rd, rs1: _, rs2: _ } => {
                let shamt = (rs2_value & 0x3f).truncate::<u32>();
                let value = rs1_value.rotate_left(shamt);
                ExecutionResult::Continue { rd, value }
            }
            Self::Rolw { rd, rs1: _, rs2: _ } => {
                let shamt = (rs2_value & 0x1f).truncate::<u32>();
                let value = i64::from(rs1_value.truncate::<u32>().rotate_left(shamt).cast_signed());
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned(),
                }
            }
            Self::Ror { rd, rs1: _, rs2: _ } => {
                let shamt = (rs2_value & 0x3f).truncate::<u32>();
                let value = rs1_value.rotate_right(shamt);
                ExecutionResult::Continue { rd, value }
            }
            Self::Rori { rd, rs1: _, shamt } => {
                let value = rs1_value.rotate_right(shamt.get());
                ExecutionResult::Continue { rd, value }
            }
            Self::Roriw { rd, rs1: _, shamt } => {
                let value = i64::from(
                    rs1_value
                        .truncate::<u32>()
                        .rotate_right(shamt.get())
                        .cast_signed(),
                );
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned(),
                }
            }
            Self::Rorw { rd, rs1: _, rs2: _ } => {
                let shamt = (rs2_value & 0x1f).truncate::<u32>();
                let value = i64::from(
                    rs1_value
                        .truncate::<u32>()
                        .rotate_right(shamt)
                        .cast_signed(),
                );
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned(),
                }
            }
            Self::Rev8 { rd, rs1: _ } => {
                let value = rs1_value.swap_bytes();
                ExecutionResult::Continue { rd, value }
            }
        }
    }
}

#[instruction_execution]
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZbbInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZbbInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZbbInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
    Regs: [const] RegisterFile<Reg>,
{
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn execute(
        self,
        Rs1Rs2OperandValues {
            rs1_value,
            rs2_value,
        }: Rs1Rs2OperandValues<Reg::Type>,
        _regs: &mut Regs,
        _env: &mut Env,
        _memory: &mut Memory,
        _program_counter: &PC,
    ) -> ExecutionResult<Reg> {
        match self {
            Self::Clz { rd, rs1: _ } => {
                let value = u64::from(rs1_value.leading_zeros());
                ExecutionResult::Continue { rd, value }
            }
            Self::Clzw { rd, rs1: _ } => {
                let value = u64::from(rs1_value.truncate::<u32>().leading_zeros());
                ExecutionResult::Continue { rd, value }
            }
            Self::Ctz { rd, rs1: _ } => {
                let value = u64::from(rs1_value.trailing_zeros());
                ExecutionResult::Continue { rd, value }
            }
            Self::Ctzw { rd, rs1: _ } => {
                let value = u64::from(rs1_value.truncate::<u32>().trailing_zeros());
                ExecutionResult::Continue { rd, value }
            }
            Self::Cpop { rd, rs1: _ } => {
                let value = u64::from(rs1_value.count_ones());
                ExecutionResult::Continue { rd, value }
            }
            Self::Cpopw { rd, rs1: _ } => {
                let value = u64::from(rs1_value.truncate::<u32>().count_ones());
                ExecutionResult::Continue { rd, value }
            }
            Self::Max { rd, rs1: _, rs2: _ } => {
                let a = rs1_value.cast_signed();
                let b = rs2_value.cast_signed();
                let value = a.max(b).cast_unsigned();
                ExecutionResult::Continue { rd, value }
            }
            Self::Maxu { rd, rs1: _, rs2: _ } => {
                let value = rs1_value.max(rs2_value);
                ExecutionResult::Continue { rd, value }
            }
            Self::Min { rd, rs1: _, rs2: _ } => {
                let a = rs1_value.cast_signed();
                let b = rs2_value.cast_signed();
                let value = a.min(b).cast_unsigned();
                ExecutionResult::Continue { rd, value }
            }
            Self::Minu { rd, rs1: _, rs2: _ } => {
                let value = rs1_value.min(rs2_value);
                ExecutionResult::Continue { rd, value }
            }
            Self::Sextb { rd, rs1: _ } => {
                let value = i64::from(rs1_value.truncate::<u8>().cast_signed()).cast_unsigned();
                ExecutionResult::Continue { rd, value }
            }
            Self::Sexth { rd, rs1: _ } => {
                let value = i64::from(rs1_value.truncate::<u16>().cast_signed()).cast_unsigned();
                ExecutionResult::Continue { rd, value }
            }
            Self::Zexth { rd, rs1: _ } => {
                let value = u64::from(rs1_value.truncate::<u16>());
                ExecutionResult::Continue { rd, value }
            }
            Self::Orcb { rd, rs1: _ } => {
                let src = rs1_value;

                ExecutionResult::Continue {
                    rd,
                    value: rv64_zbb_helpers::orc_b(src),
                }
            }
        }
    }
}
