extern crate alloc;

use crate::basic::{BasicInterpreterState, BasicRegisters};
use crate::rv32::a::ReservationSet;
use crate::v::vector_registers::{VectorRegisterFile, VectorRegisters, VectorRegistersExt};
use crate::zawrs::WrsHandler;
use crate::zifencei::FenceIHandler;
use crate::zkr::{ZkrSeedPoll, ZkrSeedSource};
use crate::{
    Address, BasicInt, CsrError, Csrs, ExecutableInstruction, ExecutionError, ExecutionResult,
    FetchInstructionResult, InstructionFetcher, PackedAddress, ProgramCounter, RegisterFile,
    Rs1Rs2OperandValues, Rs1Rs2Operands, SystemInstructionHandler, ThreadedExecutableInstruction,
    ThreadedExecutionResult, VirtualMemory, VirtualMemoryError,
};
use ab_riscv_primitives::prelude::*;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use cast_as::CastFrom;
use core::ops::ControlFlow;

/// Hart configuration used in tests
pub(crate) type TestHart = BasicVectorHart<Reg<u64>, { Elen::L64 }, { Vlen::L256 }>;

pub(crate) const TEST_BASE_ADDR: u64 = 0x1000;
pub(crate) const TRAP_ADDRESS: u64 = 0;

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
#[derive(Clone)]
pub(crate) struct TestInstructionFetcher<I> {
    instructions: Vec<Option<I>>,
    return_trap_address: u64,
    base_address: u64,
    pc: u64,
}

impl<I> ProgramCounter<u64, TestMemory> for TestInstructionFetcher<I>
where
    I: Instruction<Hart = TestHart>,
{
    #[inline(always)]
    fn get_pc(&self) -> u64 {
        self.pc
    }

    #[inline(always)]
    unsafe fn try_set_pc_relative(&mut self, instruction_size: u8, offset: i32) -> bool {
        let old_pc = self.old_pc(instruction_size);
        self.pc = old_pc.wrapping_add_signed(i64::from(offset));

        true
    }

    #[cold]
    #[inline(never)]
    unsafe fn failed_branch(
        &mut self,
        _memory: &TestMemory,
    ) -> Result<ControlFlow<()>, ExecutionError<u64>> {
        // Every target is accepted above, so there is never one to report on
        unreachable!("`try_set_pc_relative()` never refuses a target")
    }

    fn set_pc(
        &mut self,
        _memory: &TestMemory,
        pc: u64,
    ) -> Result<ControlFlow<()>, ExecutionError<u64>> {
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
    I: Instruction<Hart = TestHart>,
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
            .get(usize::try_from(self.pc - self.base_address).unwrap() / size_of::<u16>())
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
        self.pc = self.pc.wrapping_add(u64::from(instruction_size));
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
        return_trap_address: u64,
        base_address: u64,
        pc: u64,
    ) -> Self
    where
        I: Instruction<Hart = TestHart>,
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

struct CsrState {
    privilege_level: PrivilegeLevel,
    csrs: BTreeMap<u16, u64>,
    prepare_csr_read: fn(csr_index: u16, raw_value: u64) -> Result<u64, CsrError>,
    prepare_csr_write: fn(csr_index: u16, write_value: u64) -> Result<u64, CsrError>,
}

impl Default for CsrState {
    #[inline(always)]
    fn default() -> Self {
        Self {
            privilege_level: PrivilegeLevel::Machine,
            csrs: BTreeMap::new(),
            prepare_csr_read: |csr_index, _| Err(CsrError::IllegalRead { csr_index }),
            prepare_csr_write: |csr_index, _| Err(CsrError::IllegalWrite { csr_index }),
        }
    }
}

struct VectorState {
    vregs: VectorRegisterFile<TestHart>,
    vs_dirty_count: u32,
    vector_allowed: bool,
}

impl Default for VectorState {
    fn default() -> Self {
        Self {
            vregs: VectorRegisterFile::default(),
            vs_dirty_count: 0,
            vector_allowed: true,
        }
    }
}

struct SeedState {
    sequence: Vec<ZkrSeedPoll>,
    index: usize,
}

impl Default for SeedState {
    fn default() -> Self {
        Self {
            sequence: vec![ZkrSeedPoll::Wait],
            index: 0,
        }
    }
}

#[derive(Default)]
pub(crate) struct Env {
    csr: CsrState,
    vector: VectorState,
    seed: SeedState,
    reservation: Option<u64>,
}

impl ZkrSeedSource for Env {
    fn poll_seed(&mut self) -> ZkrSeedPoll {
        // SAFETY: Protected internal invariant
        let poll = *unsafe { self.seed.sequence.get_unchecked(self.seed.index) };
        if self.seed.index + 1 < self.seed.sequence.len() {
            self.seed.index += 1;
        }
        poll
    }
}

impl ReservationSet<Reg<u64>> for Env {
    fn reservation(&self) -> Option<u64> {
        self.reservation
    }

    fn set_reservation(&mut self, address: u64) {
        self.reservation = Some(address);
    }

    fn clear_reservation(&mut self) {
        self.reservation = None;
    }
}

impl Csrs<Reg<u64>> for Env {
    fn privilege_level(&self) -> PrivilegeLevel {
        self.csr.privilege_level
    }

    fn read_csr(&self, csr_index: u16) -> Result<u64, CsrError> {
        self.csr
            .csrs
            .get(&csr_index)
            .copied()
            .ok_or(CsrError::IllegalRead { csr_index })
    }

    fn write_csr(&mut self, csr_index: u16, value: u64) -> Result<(), CsrError> {
        let stored_value = self
            .csr
            .csrs
            .get_mut(&csr_index)
            .ok_or(CsrError::IllegalWrite { csr_index })?;
        *stored_value = value;
        Ok(())
    }
}

const impl VectorRegisters for Env
where
    Self: Csrs<Reg<u64>>,
{
    type Hart = TestHart;

    fn read_vregs(&self) -> &VectorRegisterFile<Self::Hart> {
        &self.vector.vregs
    }

    fn write_vregs(&mut self) -> &mut VectorRegisterFile<Self::Hart> {
        &mut self.vector.vregs
    }

    fn vector_instructions_allowed(&self) -> bool {
        self.vector.vector_allowed
    }

    fn mark_vs_dirty(&mut self) {
        self.vector.vs_dirty_count += 1;
    }
}

impl VectorRegistersExt for Env {}

impl<Regs, I> SystemInstructionHandler<Reg<u64>, Regs, TestMemory, TestInstructionFetcher<I>>
    for Env
where
    I: Instruction<Hart = TestHart>,
{
    #[inline(always)]
    fn handle_ecall(
        &mut self,
        _regs: &mut Regs,
        _memory: &mut TestMemory,
        program_counter: &TestInstructionFetcher<I>,
    ) -> ExecutionResult<Reg<u64>> {
        ExecutionResult::Err(ExecutionError::EcallUnsupported {
            address: crate::PackedAddress::new(
                program_counter.old_pc(
                    Rv64Instruction::<TestHart>::Ecall {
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

impl Env {
    pub(crate) fn set_privilege_level(&mut self, privilege_level: PrivilegeLevel) {
        self.csr.privilege_level = privilege_level;
    }

    pub(crate) fn set_prepare_csr_read_write(
        &mut self,
        prepare_csr_read: fn(csr_index: u16, raw_value: u64) -> Result<u64, CsrError>,
        prepare_csr_write: fn(csr_index: u16, write_value: u64) -> Result<u64, CsrError>,
    ) {
        self.csr.prepare_csr_read = prepare_csr_read;
        self.csr.prepare_csr_write = prepare_csr_write;
    }

    /// Invoke the configurable read closure set via [`Self::set_prepare_csr_read_write()`].
    ///
    /// Used by `Zicsr`'s own tests to let a mock CSR-handling instruction, composed together with
    /// `ZicsrInstruction`, simulate arbitrary/synthetic CSRs.
    pub(crate) fn prepare_csr_read(&self, csr_index: u16, raw_value: u64) -> Result<u64, CsrError> {
        (self.csr.prepare_csr_read)(csr_index, raw_value)
    }

    /// Invoke the configurable write closure set via [`Self::set_prepare_csr_read_write()`].
    ///
    /// Used by `Zicsr`'s own tests to let a mock CSR-handling instruction, composed together with
    /// `ZicsrInstruction`, simulate arbitrary/synthetic CSRs.
    pub(crate) fn prepare_csr_write(
        &mut self,
        csr_index: u16,
        write_value: u64,
    ) -> Result<u64, CsrError> {
        (self.csr.prepare_csr_write)(csr_index, write_value)
    }

    /// Initialize a single CSR (without this attempts to read or write this `csr_index` will fail)
    pub(crate) fn init_csr(&mut self, csr_index: u16, value: u64) {
        self.csr.csrs.insert(csr_index, value);
    }

    /// Script the sequence of [`ZkrSeedPoll`]s returned by successive
    /// [`ZkrSeedSource::poll_seed()`] calls. The last entry repeats once the sequence is
    /// exhausted.
    pub(crate) fn set_seed_poll_sequence(&mut self, sequence: Vec<ZkrSeedPoll>) {
        assert_ne!(sequence, []);
        self.seed.sequence = sequence;
        self.seed.index = 0;
    }

    /// Initialize all vector CSRs with default values
    pub(crate) fn init_vector_csrs(&mut self) {
        // Initialize all vector CSRs
        self.init_csr(VectorCsr::Vstart.to_csr_index(), 0);
        self.init_csr(VectorCsr::Vxsat.to_csr_index(), 0);
        self.init_csr(VectorCsr::Vxrm.to_csr_index(), 0);
        self.init_csr(VectorCsr::Vcsr.to_csr_index(), 0);
        self.init_csr(VectorCsr::Vl.to_csr_index(), 0);
        self.init_csr(VectorCsr::Vtype.to_csr_index(), 1u64 << (u64::BITS - 1));
        self.init_csr(
            VectorCsr::Vlenb.to_csr_index(),
            u64::from(TestHart::VECTOR_LENGTHS.vlen.bytes()),
        );
        // Fill them with default values
        self.initialize_vector_state();
    }

    /// Configure whether vector instructions are allowed
    pub(crate) fn set_vector_allowed(&mut self, vector_allowed: bool) {
        self.vector.vector_allowed = vector_allowed;
    }

    /// Get the current vector dirty count value
    pub(crate) fn vs_dirty_count(&self) -> u32 {
        self.vector.vs_dirty_count
    }
}

pub(crate) type TestInterpreterState<Instruction> = BasicInterpreterState<
    BasicRegisters<Reg<u64>, false>,
    Env,
    TestMemory,
    TestInstructionFetcher<Instruction>,
>;

pub(crate) fn initialize_state<I, Instructions>(
    instructions: Instructions,
) -> TestInterpreterState<I>
where
    I: Instruction<Hart = TestHart>,
    Instructions: IntoIterator<Item = I>,
{
    BasicInterpreterState {
        regs: BasicRegisters::default(),
        env: Env::default(),
        memory: TestMemory::new(8192, TEST_BASE_ADDR),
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
    I: Instruction<Hart = TestHart>
        + ExecutableInstruction<
            BasicRegisters<Reg<u64>, false>,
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

/// Same as [`execute()`], but driven by tail-call-threaded dispatch instead of an explicit loop.
///
/// The fetcher is moved into the handler chain and dropped there, so this hands over a clone of
/// the state's one and leaves the state itself intact for the test to inspect. Where [`execute()`]
/// advances the state's fetcher, the program counter comes back as part of the result here.
pub(crate) fn execute_threaded<I>(state: &mut TestInterpreterState<I>) -> ThreadedExecutionResult<I>
where
    I: Instruction<Hart = TestHart>
        + for<'a> ThreadedExecutableInstruction<
            BasicRegisters<Reg<u64>, false>,
            &'a mut Env,
            TestMemory,
            TestInstructionFetcher<I>,
        >,
{
    I::execute_threaded(
        state.instruction_fetcher.clone(),
        &mut state.regs,
        &mut state.env,
        &mut state.memory,
    )
}
