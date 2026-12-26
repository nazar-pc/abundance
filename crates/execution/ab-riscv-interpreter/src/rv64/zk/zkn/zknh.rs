//! RV64 Zknh extension

pub mod rv64_zknh_helpers;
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
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZknhInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZknhInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZknhInstruction<Hart>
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
            rs2_value: _,
        }: Rs1Rs2OperandValues<Reg::Type>,
        _regs: &mut Regs,
        _env: &mut Env,
        _memory: &mut Memory,
        _program_counter: &PC,
    ) -> ExecutionResult<Reg> {
        match self {
            Self::Sha256Sig0 { rd, rs1: _ } => {
                let x = rs1_value.truncate::<u32>();

                let res32 = rv64_zknh_helpers::sha256sig0(x);

                ExecutionResult::Continue {
                    rd,
                    value: i64::from(res32.cast_signed()).cast_unsigned(),
                }
            }
            Self::Sha256Sig1 { rd, rs1: _ } => {
                let x = rs1_value.truncate::<u32>();

                let res32 = rv64_zknh_helpers::sha256sig1(x);

                ExecutionResult::Continue {
                    rd,
                    value: i64::from(res32.cast_signed()).cast_unsigned(),
                }
            }
            Self::Sha256Sum0 { rd, rs1: _ } => {
                let x = rs1_value.truncate::<u32>();

                let res32 = rv64_zknh_helpers::sha256sum0(x);

                ExecutionResult::Continue {
                    rd,
                    value: i64::from(res32.cast_signed()).cast_unsigned(),
                }
            }
            Self::Sha256Sum1 { rd, rs1: _ } => {
                let x = rs1_value.truncate::<u32>();

                let res32 = rv64_zknh_helpers::sha256sum1(x);

                ExecutionResult::Continue {
                    rd,
                    value: i64::from(res32.cast_signed()).cast_unsigned(),
                }
            }
            Self::Sha512Sig0 { rd, rs1: _ } => {
                let x = rs1_value;

                ExecutionResult::Continue {
                    rd,
                    value: rv64_zknh_helpers::sha512sig0(x),
                }
            }
            Self::Sha512Sig1 { rd, rs1: _ } => {
                let x = rs1_value;

                ExecutionResult::Continue {
                    rd,
                    value: rv64_zknh_helpers::sha512sig1(x),
                }
            }
            Self::Sha512Sum0 { rd, rs1: _ } => {
                let x = rs1_value;

                ExecutionResult::Continue {
                    rd,
                    value: rv64_zknh_helpers::sha512sum0(x),
                }
            }
            Self::Sha512Sum1 { rd, rs1: _ } => {
                let x = rs1_value;

                ExecutionResult::Continue {
                    rd,
                    value: rv64_zknh_helpers::sha512sum1(x),
                }
            }
        }
    }
}
