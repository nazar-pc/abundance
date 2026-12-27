//! RV64 Zaamo extension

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
const impl<Reg, Hart> ExecutableInstructionOperands for Rv64ZaamoInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Env> ExecutableInstructionCsr<Env> for Rv64ZaamoInstruction<Hart>
where
    Reg: Register<Type = u64>,
    Hart: HartConfig<Reg = Reg>,
{
}

#[instruction_execution]
const impl<Reg, Hart, Regs, Env, Memory, PC> ExecutableInstruction<Regs, Env, Memory, PC>
    for Rv64ZaamoInstruction<Hart>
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
        _regs: &mut Regs,
        _env: &mut Env,
        memory: &mut Memory,
        _program_counter: &PC,
    ) -> ExecutionResult<Reg> {
        match self {
            Self::Amoswap {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                memory.write(rs1_value, rs2_value.truncate::<u32>())?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amoadd {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = (old.cast_unsigned()).wrapping_add(rs2_value.truncate::<u32>());
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amoxor {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = old.cast_unsigned() ^ rs2_value.truncate::<u32>();
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amoand {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = old.cast_unsigned() & rs2_value.truncate::<u32>();
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amoor {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = old.cast_unsigned() | rs2_value.truncate::<u32>();
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amomin {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = if old < rs2_value.truncate::<u32>().cast_signed() {
                    old.cast_unsigned()
                } else {
                    rs2_value.truncate::<u32>()
                };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amomax {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = if old > rs2_value.truncate::<u32>().cast_signed() {
                    old.cast_unsigned()
                } else {
                    rs2_value.truncate::<u32>()
                };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amominu {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = if old.cast_unsigned() < rs2_value.truncate::<u32>() {
                    old.cast_unsigned()
                } else {
                    rs2_value.truncate::<u32>()
                };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }
            Self::Amomaxu {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 4-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 3) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<i32, _, _>(memory, rs1_value)?;
                let new = if old.cast_unsigned() > rs2_value.truncate::<u32>() {
                    old.cast_unsigned()
                } else {
                    rs2_value.truncate::<u32>()
                };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue {
                    rd,
                    value: i64::from(old).cast_unsigned(),
                }
            }

            Self::AmoswapD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                memory.write(rs1_value, rs2_value)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmoaddD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                memory.write(rs1_value, old.wrapping_add(rs2_value))?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmoxorD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                memory.write(rs1_value, old ^ rs2_value)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmoandD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                memory.write(rs1_value, old & rs2_value)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmoorD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                memory.write(rs1_value, old | rs2_value)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmominD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                let new = if old.cast_signed() < rs2_value.cast_signed() {
                    old
                } else {
                    rs2_value
                };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmomaxD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                let new = if old.cast_signed() > rs2_value.cast_signed() {
                    old
                } else {
                    rs2_value
                };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmominuD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                let new = if old < rs2_value { old } else { rs2_value };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue { rd, value: old }
            }
            Self::AmomaxuD {
                rd,
                rs1: _,
                rs2: _,
                aq: _,
                rl: _,
            } => {
                // The 8-byte access must not cross a misaligned atomicity granule (4096 bytes)
                // boundary
                if rs1_value / 4096 != (rs1_value + 7) / 4096 {
                    ::core::hint::cold_path();
                    return ExecutionResult::Err(ExecutionError::MisalignedAtomic {
                        address: PackedAddress::new(rs1_value),
                    });
                }
                let old = amo_helpers::amo_read::<u64, _, _>(memory, rs1_value)?;
                let new = if old > rs2_value { old } else { rs2_value };
                memory.write(rs1_value, new)?;
                ExecutionResult::Continue { rd, value: old }
            }
        }
    }
}
