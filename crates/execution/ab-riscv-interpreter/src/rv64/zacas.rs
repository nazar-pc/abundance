//! RV64 Zacas extension

#[cfg(test)]
mod tests;

use crate::rv32::a::amo_helpers;
use crate::{
    ExecutableInstruction, ExecutableInstructionCsr, ExecutableInstructionOperands, ExecutionError,
    ExecutionResult, FetchInstructionResult, InstructionFetcher, OpaqueThreadedExecutionResult,
    PackedAddress, RegisterFile, Rs1Rs2OperandValues, Rs1Rs2Operands,
    ThreadedExecutableInstruction, ThreadedExecutionResult, VirtualMemory,
};
use ab_riscv_macros::instruction_execution;
use ab_riscv_primitives::prelude::*;

#[instruction_execution]
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZacasInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZacasInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZacasInstruction<Hart>
where
    Reg: [const] Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
    Regs: [const] RegisterFile<Reg>,
    Memory: [const] VirtualMemory,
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
            Self::AmocasW {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                let addr = rs1_value;
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if addr / 4096 != (addr + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(addr),
                    });
                }
                // Ignore the upper bits of `rd` when comparing, per spec
                let compare = regs.read(rd).truncate::<u32>();
                let old = amo_helpers::amo_read::<i32, _, _>(memory, addr)?;
                if old.cast_unsigned() == compare {
                    memory.write(addr, rs2_value.truncate::<u32>())?;
                }
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::AmocasD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                let addr = rs1_value;
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if addr / 4096 != (addr + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(addr),
                    });
                }
                let compare = regs.read(rd);
                let old = amo_helpers::amo_read::<u64, _, _>(memory, addr)?;
                if old == compare {
                    memory.write(addr, rs2_value)?;
                }
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmocasQ {
                rd,
                rs1: _,
                rs2,
                rd_hi,
                rs2_hi,
                aq: _,
                rl: _,
            } => {
                let addr = rs1_value;
                // The 16-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if addr / 4096 != (addr + 15) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(addr),
                    });
                }
                // Per spec, when the first register of a pair is `x0`, BOTH halves of that pair
                // read as zero - not just the literal `x0` half. `compare_lo`/`rs2_value` are
                // already 0 in that case since `x0` is hardwired, but `compare_hi`/`swap_hi`
                // need an explicit override since `rd_hi`/`rs2_hi` are real registers.
                let compare_lo = regs.read(rd);
                let compare_hi = if rd == Reg::ZERO { 0 } else { regs.read(rd_hi) };
                let swap_hi = if rs2 == Reg::ZERO {
                    0
                } else {
                    regs.read(rs2_hi)
                };
                let old_lo = amo_helpers::amo_read::<u64, _, _>(memory, addr)?;
                let old_hi = amo_helpers::amo_read::<u64, _, _>(memory, addr + 8)?;
                if old_lo == compare_lo && old_hi == compare_hi {
                    memory.write(addr, rs2_value)?;
                    memory.write(addr + 8, swap_hi)?;
                }
                // Per spec, when `rd == x0` the whole register-pair write (both halves) is
                // skipped, not just the low half (which is a no-op anyway since x0 is
                // hardwired). Only `rd_hi` needs an explicit guard since it's a real register.
                if rd != Reg::ZERO {
                    regs.write(rd_hi, old_hi);
                }
                ExecutionResult::Continue { rd, value: old_lo }
            }
        }
    }
}
