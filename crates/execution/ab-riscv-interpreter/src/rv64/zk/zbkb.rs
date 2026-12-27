//! RV64 Zbkb extension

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
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZbkbInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZbkbInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZbkbInstruction<Hart>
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
            Self::Pack { rd, rs1: _, rs2: _ } => {
                // Pack lower 32 bits of rs1 into lower 32 bits of rd,
                // lower 32 bits of rs2 into upper 32 bits of rd.
                let lo = rs1_value & 0x0000_0000_FFFF_FFFFu64;
                let hi = (rs2_value & 0x0000_0000_FFFF_FFFFu64) << 32;
                ExecutionResult::Continue { rd, value: lo | hi }
            }
            Self::Packh { rd, rs1: _, rs2: _ } => {
                // Pack low byte of rs1 into bits [7:0], low byte of rs2 into bits [15:8].
                // Upper bits of rd are zeroed.
                let lo = rs1_value & 0xFF;
                let hi = (rs2_value & 0xFF) << 8;
                ExecutionResult::Continue { rd, value: lo | hi }
            }
            Self::Packw { rd, rs1: _, rs2: _ } => {
                // Pack low 16 bits of rs1 into bits [15:0] of the 32-bit result,
                // low 16 bits of rs2 into bits [31:16], then sign-extend to 64 bits.
                let lo = rs1_value & 0xFFFF;
                let hi = (rs2_value & 0xFFFF) << 16;
                let word = (lo | hi).truncate::<u32>();
                let value = i64::from(word.cast_signed()).cast_unsigned();
                ExecutionResult::Continue { rd, value }
            }
            Self::Brev8 { rd, rs1: _ } => {
                // Reverse bits within each byte of rs1
                let bytes = rs1_value.to_le_bytes();
                let value = u64::from_le_bytes([
                    bytes[0].reverse_bits(),
                    bytes[1].reverse_bits(),
                    bytes[2].reverse_bits(),
                    bytes[3].reverse_bits(),
                    bytes[4].reverse_bits(),
                    bytes[5].reverse_bits(),
                    bytes[6].reverse_bits(),
                    bytes[7].reverse_bits(),
                ]);
                ExecutionResult::Continue { rd, value }
            }
        }
    }
}
