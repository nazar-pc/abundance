//! Zcb compressed instruction execution

#[cfg(test)]
mod tests;

use crate::{
    ExecutableInstruction, ExecutableInstructionCsr, ExecutableInstructionOperands, ExecutionError,
    ExecutionResult, FetchInstructionResult, InstructionFetcher, OpaqueThreadedExecutionResult,
    PackedAddress, ProgramCounter, RegisterFile, Rs1Rs2OperandValues, Rs1Rs2Operands,
    SystemInstructionHandler, ThreadedExecutableInstruction, ThreadedExecutionResult,
    VirtualMemory,
};
use ab_riscv_macros::instruction_execution;
use ab_riscv_primitives::prelude::*;

#[instruction_execution]
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZcbInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZcbInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZcbInstruction<Hart>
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
        regs: &mut Regs,
        _env: &mut Env,
        memory: &mut Memory,
        program_counter: &PC,
    ) -> ExecutionResult<Reg> {
        ExecutionResult::ContinueNoWrite
    }
}

#[instruction_execution]
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZcbOnlyInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZcbOnlyInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZcbOnlyInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
    Regs: [const] RegisterFile<Reg>,
    Memory: [const] VirtualMemory,
    PC: [const] ProgramCounter<Reg::Type, Memory>,
    Env: [const] SystemInstructionHandler<Reg, Regs, Memory, PC>,
{
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic_const::no_panic(const))]
    fn execute(
        self,
        Rs1Rs2OperandValues {
            rs1_value,
            rs2_value,
        }: Rs1Rs2OperandValues<Reg::Type>,
        regs: &mut Regs,
        _env: &mut Env,
        memory: &mut Memory,
        _program_counter: &PC,
    ) -> ExecutionResult<Reg> {
        match self {
            Self::CLbu { rd, rs1: _, uimm } => {
                let addr = rs1_value.wrapping_add(u64::from(uimm));
                let value = memory.read::<u8>(addr)?;
                ExecutionResult::Continue {
                    rd,
                    value: u64::from(value),
                }
            }
            Self::CLh { rd, rs1: _, uimm } => {
                let addr = rs1_value.wrapping_add(u64::from(uimm));
                let value = i64::from(memory.read::<i16>(addr)?);
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned(),
                }
            }
            Self::CLhu { rd, rs1: _, uimm } => {
                let addr = rs1_value.wrapping_add(u64::from(uimm));
                let value = memory.read::<u16>(addr)?;
                ExecutionResult::Continue {
                    rd,
                    value: u64::from(value),
                }
            }
            Self::CSb {
                rs1: _,
                rs2: _,
                uimm,
            } => {
                let addr = rs1_value.wrapping_add(u64::from(uimm));
                memory.write(addr, rs2_value.truncate::<u8>())?;
                ExecutionResult::ContinueNoWrite
            }
            Self::CSh {
                rs1: _,
                rs2: _,
                uimm,
            } => {
                let addr = rs1_value.wrapping_add(u64::from(uimm));
                memory.write(addr, rs2_value.truncate::<u16>())?;

                ExecutionResult::ContinueNoWrite
            }
            Self::CZextB { rd } => {
                let value = regs.read(rd) & 0xff;
                ExecutionResult::Continue { rd, value }
            }
            Self::CSextB { rd } => {
                let value = i64::from(regs.read(rd).truncate::<u8>().cast_signed());
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned(),
                }
            }
            Self::CZextH { rd } => {
                let value = regs.read(rd) & 0xffff;
                ExecutionResult::Continue { rd, value }
            }
            Self::CSextH { rd } => {
                let value = i64::from(regs.read(rd).truncate::<u16>().cast_signed());
                ExecutionResult::Continue {
                    rd,
                    value: value.cast_unsigned(),
                }
            }
            Self::CZextW { rd } => {
                let value = regs.read(rd) & 0xffff_ffff;
                ExecutionResult::Continue { rd, value }
            }
            Self::CNot { rd } => {
                let value = !regs.read(rd);
                ExecutionResult::Continue { rd, value }
            }
            Self::CMul { rd, rs2: _ } => {
                let value = regs.read(rd).wrapping_mul(rs2_value);
                ExecutionResult::Continue { rd, value }
            }
        }
    }
}
