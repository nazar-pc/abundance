//! RV64 Zmmul extension (multiplication subset of M extension)

use crate::{
    ExecutableInstruction, ExecutableInstructionCsr, ExecutableInstructionOperands, ExecutionError,
    ExecutionResult, FetchInstructionResult, InstructionFetcher, OpaqueThreadedExecutionResult,
    RegisterFile, Rs1Rs2OperandValues, Rs1Rs2Operands, ThreadedExecutableInstruction,
    ThreadedExecutionResult,
};
use ab_riscv_macros::instruction_execution;
use ab_riscv_primitives::prelude::*;

#[instruction_execution]
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZmmulInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZmmulInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZmmulInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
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
            Self::Mul { rd, rs1: _, rs2: _ } => {
                let value = rs1_value.wrapping_mul(rs2_value);
                ExecutionResult::Continue { rd, value }
            }
            Self::Mulh { rd, rs1: _, rs2: _ } => {
                // Signed × signed: multiply and take upper 64 bits
                let (_lo, prod) = rs1_value
                    .cast_signed()
                    .carrying_mul(rs2_value.cast_signed(), 0);
                ExecutionResult::Continue {
                    rd,
                    value: prod.cast_unsigned(),
                }
            }
            Self::Mulhsu { rd, rs1: _, rs2: _ } => {
                // Signed × unsigned: widen to i128, take upper 64 bits
                let prod = i128::from(rs1_value.cast_signed()) * i128::from(rs2_value);
                let value = prod >> 64;
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned().truncate::<u64>(),
                }
            }
            Self::Mulhu { rd, rs1: _, rs2: _ } => {
                // Unsigned × unsigned: widen to u128, take upper 64 bits
                let prod = u128::from(rs1_value) * u128::from(rs2_value);
                let value = prod >> 64;
                ExecutionResult::Continue {
                    rd,
                    value: value.truncate::<u64>(),
                }
            }

            // RV64 R-type W
            Self::Mulw { rd, rs1: _, rs2: _ } => {
                let prod = rs1_value
                    .truncate::<u32>()
                    .cast_signed()
                    .wrapping_mul(rs2_value.truncate::<u32>().cast_signed());
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(prod).cast_unsigned(),
                }
            }
        }
    }
}
