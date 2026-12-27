extern crate alloc;

use crate::basic::{BasicInterpreterState, BasicRegisters};
use crate::rv32::a::ReservationSet;
use crate::zawrs::WrsHandler;
use crate::zifencei::FenceIHandler;
use crate::{
    Address, BasicInt, ExecutableInstruction, ExecutionError, ExecutionResult,
    FetchInstructionResult, InstructionFetcher, PackedAddress, ProgramCounter, RegisterFile,
    Rs1Rs2OperandValues, Rs1Rs2Operands, SystemInstructionHandler, VirtualMemory,
    VirtualMemoryError,
};
use ab_riscv_primitives::prelude::*;
use alloc::vec;
use alloc::vec::Vec;
use cast_as::CastFrom;
use core::ops::ControlFlow;

pub(crate) const TEST_BASE_ADDR: u32 = 0x1000;
const TRAP_ADDRESS: u32 = 0;

/// Simple test memory implementation
pub(crate) struct TestMemory {
    data: Vec<u8>,
    base_addr: u64,
}

impl TestMemory {
    fn new(size: usize, base_addr: u64) -> Self {
        Self {
            data: vec![0; size],
            base_addr,
        }
    }
}

impl VirtualMemory for TestMemory {
    fn read<T>(&self, address: u64) -> Result<T, VirtualMemoryError>
    where
        T: BasicInt,
    {
        let offset = address
            .checked_sub(self.base_addr)
            .ok_or(VirtualMemoryError::OutOfBoundsRead { address })?;

        if offset.saturating_add(u64::cast_from(size_of::<T>())) > u64::cast_from(self.data.len()) {
            return Err(VirtualMemoryError::OutOfBoundsRead { address });
        }

        // SAFETY: Only reading basic integers from initialized memory
        unsafe {
            Ok(self
                .data
                .as_ptr()
                .cast::<T>()
                .byte_add(usize::try_from(offset).unwrap())
                .read_unaligned())
        }
    }

    unsafe fn read_unchecked<T>(&self, address: u64) -> T
    where
        T: BasicInt,
    {
        // SAFETY: Guaranteed by function contract
        unsafe {
            let offset = usize::try_from(address.unchecked_sub(self.base_addr)).unwrap();
            self.data
                .as_ptr()
                .cast::<T>()
                .byte_add(offset)
                .read_unaligned()
        }
    }

    fn read_slice(&self, address: u64, len: u32) -> Result<&[u8], VirtualMemoryError> {
        let offset = address
            .checked_sub(self.base_addr)
            .ok_or(VirtualMemoryError::OutOfBoundsRead { address })?;

        if offset > u64::cast_from(self.data.len()) {
            return Err(VirtualMemoryError::OutOfBoundsRead { address });
        }

        self.data
            .get(usize::try_from(offset).unwrap()..)
            .and_then(|data| data.get(..usize::cast_from(len)))
            .ok_or(VirtualMemoryError::OutOfBoundsRead { address })
    }

    fn read_slice_up_to(&self, address: u64, len: u32) -> &[u8] {
        let Some(offset) = address.checked_sub(self.base_addr) else {
            return &[];
        };

        if offset > u64::cast_from(self.data.len()) {
            return &[];
        }

        let remaining = self
            .data
            .get(usize::try_from(offset).unwrap()..)
            .unwrap_or_default();
        remaining.get(..usize::cast_from(len)).unwrap_or(remaining)
    }

    fn write<T>(&mut self, address: u64, value: T) -> Result<(), VirtualMemoryError>
    where
        T: BasicInt,
    {
        let offset = address
            .checked_sub(self.base_addr)
            .ok_or(VirtualMemoryError::OutOfBoundsWrite { address })?;

        if offset.saturating_add(u64::cast_from(size_of::<T>())) > u64::cast_from(self.data.len()) {
            return Err(VirtualMemoryError::OutOfBoundsWrite { address });
        }

        // SAFETY: Only writing basic integers to initialized memory
        unsafe {
            self.data
                .as_mut_ptr()
                .cast::<T>()
                .byte_add(usize::try_from(offset).unwrap())
                .write_unaligned(value);
        }

        Ok(())
    }

    fn write_slice(&mut self, address: u64, data: &[u8]) -> Result<(), VirtualMemoryError> {
        let offset = address
            .checked_sub(self.base_addr)
            .ok_or(VirtualMemoryError::OutOfBoundsWrite { address })?;

        if offset > u64::cast_from(self.data.len()) {
            return Err(VirtualMemoryError::OutOfBoundsWrite { address });
        }

        let len = data.len();
        self.data
            .get_mut(usize::try_from(offset).unwrap()..)
            .and_then(|data| data.get_mut(..len))
            .ok_or(VirtualMemoryError::OutOfBoundsWrite { address })?
            .copy_from_slice(data);

        Ok(())
    }
}

/// Custom instruction handler for tests that returns instructions from a sequence
pub(crate) struct TestInstructionFetcher<I> {
    instructions: Vec<Option<I>>,
    return_trap_address: u32,
    base_address: u32,
    pc: u32,
}

impl<I> ProgramCounter<u32, TestMemory> for TestInstructionFetcher<I>
where
    I: Instruction<Hart = BasicHart<Reg<u32>>>,
{
    #[inline(always)]
    fn get_pc(&self) -> u32 {
        self.pc
    }

    #[inline(always)]
    unsafe fn try_set_pc_relative(&mut self, instruction_size: u8, offset: i32) -> bool {
        let old_pc = self.old_pc(instruction_size);
        self.pc = old_pc.wrapping_add_signed(offset);

        true
    }

    #[cold]
    #[inline(never)]
    unsafe fn failed_branch(
        &mut self,
        _memory: &TestMemory,
    ) -> Result<ControlFlow<()>, ExecutionError<u32>> {
        // Every target is accepted above, so there is never one to report on
        unreachable!("`try_set_pc_relative()` never refuses a target")
    }

    fn set_pc(
        &mut self,
        _memory: &TestMemory,
        pc: u32,
    ) -> Result<ControlFlow<()>, ExecutionError<u32>> {
        self.pc = pc;

        Ok(ControlFlow::Continue(()))
    }
}

// SAFETY: Fetching is a checked lookup with no `unsafe` code, so it is sound at any program
// counter. The program counter is a plain field that only methods taking `&mut self` write.
// `peeked_instruction()` returns `peeked` itself, which is the instruction `peek_instruction()`
// returned.
unsafe impl<I> InstructionFetcher<I, TestMemory> for TestInstructionFetcher<I>
where
    I: Instruction<Hart = BasicHart<Reg<u32>>>,
{
    type Peeked = I;

    #[inline(always)]
    unsafe fn peeked_instruction<'a>(&'a self, peeked: &'a I) -> &'a I {
        peeked
    }

    #[inline]
    unsafe fn peek_instruction(&mut self, _memory: &TestMemory) -> FetchInstructionResult<I> {
        if self.pc == self.return_trap_address {
            return FetchInstructionResult::Break;
        }

        let Some(&maybe_instruction) = self
            .instructions
            .get(usize::cast_from(self.pc - self.base_address) / size_of::<u16>())
        else {
            return FetchInstructionResult::Break;
        };

        let Some(instruction) = maybe_instruction else {
            return FetchInstructionResult::Err(ExecutionError::IllegalInstruction {
                address: PackedAddress::new(self.pc),
            });
        };
        FetchInstructionResult::Instruction(instruction)
    }

    #[inline]
    unsafe fn advance(&mut self, instruction_size: u8) {
        self.pc = self.pc.wrapping_add(u32::from(instruction_size));
    }

    #[inline]
    unsafe fn fetch_instruction(&mut self, memory: &TestMemory) -> FetchInstructionResult<I> {
        // SAFETY: Same requirements as for this method, which the caller upholds
        let result = unsafe { self.peek_instruction(memory) };

        if let FetchInstructionResult::Instruction(instruction) = result {
            // SAFETY: The instruction was just peeked successfully, and this is the only place that
            // moves past it
            unsafe {
                self.advance(instruction.size());
            }
        }

        result
    }
}

impl<I> TestInstructionFetcher<I> {
    /// Create a new instance
    #[inline(always)]
    fn new<Instructions>(
        instructions: Instructions,
        return_trap_address: u32,
        base_address: u32,
        pc: u32,
    ) -> Self
    where
        I: Instruction<Hart = BasicHart<Reg<u32>>>,
        Instructions: IntoIterator<Item = I>,
    {
        Self {
            instructions: instructions
                .into_iter()
                .flat_map(|instruction| {
                    let maybe_second = match instruction.size() {
                        2 => None,
                        4 => {
                            // Intentionally trigger illegal instruction on the second half-word
                            Some(None)
                        }
                        instruction_size => {
                            panic!("Unexpected instruction size {instruction_size}");
                        }
                    };

                    [Some(instruction)].into_iter().chain(maybe_second)
                })
                .collect(),
            return_trap_address,
            base_address,
            pc,
        }
    }
}

#[derive(Default)]
pub(crate) struct Env {
    reservation: Option<u32>,
}

impl ReservationSet<Reg<u32>> for Env {
    fn reservation(&self) -> Option<u32> {
        self.reservation
    }

    fn set_reservation(&mut self, address: u32) {
        self.reservation = Some(address);
    }

    fn clear_reservation(&mut self) {
        self.reservation = None;
    }
}

impl<Regs, I> SystemInstructionHandler<Reg<u32>, Regs, TestMemory, TestInstructionFetcher<I>>
    for Env
where
    I: Instruction<Hart = BasicHart<Reg<u32>>>,
{
    #[inline(always)]
    fn handle_ecall(
        &mut self,
        _regs: &mut Regs,
        _memory: &mut TestMemory,
        program_counter: &TestInstructionFetcher<I>,
    ) -> ExecutionResult<Reg<u32>> {
        ExecutionResult::Err(ExecutionError::EcallUnsupported {
            address: crate::PackedAddress::new(
                program_counter.old_pc(
                    Rv32Instruction::<BasicHart<Reg<u32>>>::Ecall {
                        rs1: Reg::Zero,
                        rs2: Reg::Zero,
                    }
                    .size(),
                ),
            ),
        })
    }
}

impl WrsHandler for Env {}

impl FenceIHandler for Env {}

pub(crate) type TestInterpreterState<Instruction> = BasicInterpreterState<
    BasicRegisters<Reg<u32>, false>,
    Env,
    TestMemory,
    TestInstructionFetcher<Instruction>,
>;

pub(crate) fn initialize_state<I, Instructions>(
    instructions: Instructions,
) -> TestInterpreterState<I>
where
    I: Instruction<Hart = BasicHart<Reg<u32>>>,
    Instructions: IntoIterator<Item = I>,
{
    BasicInterpreterState {
        regs: BasicRegisters::default(),
        env: Env::default(),
        memory: TestMemory::new(8192, u64::from(TEST_BASE_ADDR)),
        instruction_fetcher: TestInstructionFetcher::new(
            instructions,
            TRAP_ADDRESS,
            TEST_BASE_ADDR,
            TEST_BASE_ADDR,
        ),
    }
}

pub(crate) fn execute<I>(
    state: &mut TestInterpreterState<I>,
) -> Result<(), ExecutionError<Address<I>>>
where
    I: Instruction<Hart = BasicHart<Reg<u32>>>
        + ExecutableInstruction<
            BasicRegisters<Reg<u32>, false>,
            Env,
            TestMemory,
            TestInstructionFetcher<I>,
        >,
{
    loop {
        // SAFETY: `TestInstructionFetcher` checks the program counter on every fetch, so fetching
        // is allowed at any program counter
        let fetched = unsafe { state.instruction_fetcher.fetch_instruction(&state.memory) };
        let instruction = match fetched {
            FetchInstructionResult::Instruction(instruction) => instruction,
            FetchInstructionResult::Continue => {
                continue;
            }
            FetchInstructionResult::Break => {
                break;
            }
            FetchInstructionResult::Err(error) => {
                return Err(error);
            }
        };

        let Rs1Rs2Operands { rs1, rs2 } = instruction.get_rs1_rs2_operands();
        let rs1rs2_values = Rs1Rs2OperandValues {
            rs1_value: state.regs.read(rs1),
            rs2_value: state.regs.read(rs2),
        };

        match instruction.execute(
            rs1rs2_values,
            &mut state.regs,
            &mut state.env,
            &mut state.memory,
            &state.instruction_fetcher,
        ) {
            ExecutionResult::Continue { rd, value } => {
                state.regs.write(rd, value);
            }
            ExecutionResult::ContinueNoWrite => {}
            ExecutionResult::Branch { offset } => {
                let control_flow = state.instruction_fetcher.set_pc_relative(
                    &state.memory,
                    instruction.size(),
                    offset,
                )?;
                if control_flow.is_break() {
                    break;
                }
            }
            ExecutionResult::Jump { target } => {
                if state
                    .instruction_fetcher
                    .set_pc(&state.memory, target)?
                    .is_break()
                {
                    break;
                }
            }
            ExecutionResult::Break => {
                break;
            }
            ExecutionResult::Err(error) => {
                return Err(error);
            }
        }
    }

    Ok(())
}
