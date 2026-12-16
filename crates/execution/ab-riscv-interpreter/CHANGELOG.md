# 0.4.0

Breaking changes:

* Newer nightly Rust is required, `nightly-2026-12-16` is guaranteed to work, later versions will likely work too

# 0.3.0

Threaded execution is faster: common instruction handlers take about 30% fewer native instructions, raising the CoreMark
score from ~2950 to ~3050, and vector instructions are faster too. The new `BasicEagerInstructionFetcher` decodes the
whole program upfront instead of on every fetch, and most `unsafe` code is gone. Undefined behavior reachable from safe
code in vector instructions, a wrong program counter at the return trap and many Ssstrict vector issues are fixed.
Custom instructions and `ecall`/`ebreak` handlers return where execution continues instead of moving the program
counter, `InstructionFetcher` is an `unsafe` trait and `vl`/`vtype` are stored together as `VectorConfig`.

Breaking changes:

* Nightly Rust is required, `nightly-2026-11-19` is guaranteed to work, later versions will likely work too
* Minor changes in `InstructionFetcher` API for improved performance of threaded execution
* `ExecutableInstruction::execute()`, `SystemInstructionHandler::handle_ecall()` and `handle_ebreak()` take the program
  counter by shared reference, and the handlers return `ExecutionResult`: instructions and handlers no longer move the
  program counter, they return where execution continues (`ExecutionResult::Jump` to a trap vector, for example)
* `InstructionFetcher::peek_instruction()`, `peeked_instruction()` and `fetch_instruction()` are `unsafe`, see
  `InstructionFetcher` for when fetching is allowed
* `InstructionFetcher` is an `unsafe` trait, because execution relies on its implementations for soundness, see its
  documentation for what an implementation promises
* `BasicInterpreterState::execute()` and `ThreadedExecutableInstruction::execute_threaded()` start with
  `set_pc(get_pc())`: calling them again after they returned picks up where they stopped, and with
  `BasicInstructionFetcher` a misaligned start or one at the return trap fails or stops right away instead of being
  fetched from
* `vtype` and `vl` are stored and accessed together as `VectorConfig`, which keeps `vl <= VLMAX` by construction:
  `VectorRegistersExt::vector_config()` and `set_vector_config()` replace the separate `vl`/`vtype` accessors and
  setters, and `VectorRegisters::compute_vl()` and `vlmax_for_vtype()` are removed (`VLMAX` is `Vtype::vlmax()` now)
* `VectorRegisters` takes `ELEN` and `VLEN` from `VectorHartConfig::VECTOR_LENGTHS` of its `Hart` associated type, which
  must match hart configuration of vector instructions, `VectorRegistersExt` no longer has a register type parameter
* Vector types (`VectorConfig`, `VectorRegisterFile`, `VRegGroup` and others) are generic over hart configuration
  instead of `ELEN`/`VLEN`
* `impl_vector_registers_for_mut_ref!` is removed, `&mut T` implements vector register traits generically instead
* `BasicRegister` is a safe trait whose `offset()` returns `RegisterOffset`, which is always below 32, and
  `BasicRegister::N` is removed: `BasicRegisters` always has 32 slots, so RVE register files have 16 unused slots.
  `BasicEagerInstructions::fetcher()` (returns `None` for a program counter that is not a decoded instruction) and
  `OpaqueThreadedExecutionResult::new()` are safe functions
* `BasicMemory` impls require its region not to wrap around the end of the address space (`BASE_ADDR + SIZE` must fit
  into `u64`), so such memory can't be constructed, and `BasicMemory` can only be used with concrete `BASE_ADDR` and
  `SIZE`, not with generic parameters
* `VectorRegisterFile` (and so environments executing vector instructions) doesn't compile for harts with `ELEN` other
  than 32 or 64 bits, as required by Zve* extensions

New features:

* `BasicEagerInstructions` and `BasicEagerInstructionFetcher` (behind the `alloc` feature, only available on 64-bit host
  targets): a high-performance generic instruction fetcher that decodes the whole program upfront into a single heap
  allocation
* Several examples with various levels of complexity
* `VectorRegisterFile` has safe element accessors through register groups validated against the vector configuration
  (`VRegGroup`), whose bounds checks the compiler eliminates

Improvements:

* `BasicMemory` resolves an address into an offset with a wrapping rather than checked subtraction, which folds the
  below-the-base-address case into the bounds check that follows it instead of branching on it separately - one
  comparison instead of two on every memory access, with identical behavior as long as the memory region doesn't reach
  the end of the address space, which is now checked at compile time
* Shorter critical path of threaded execution: handlers read their instruction through the fetcher and load operands
  from the decoded stream, which takes about 30% fewer native instructions in common handlers on x86-64 (11 instead of
  17 for `add`, and `jalr` no longer needs a stack frame) and raises the CoreMark score from ~2950 to ~3050
* Faster vector instructions with improved APIs: arithmetic loops are compiled separately for each `SEW`, which helps
  auto-vectorization, unmasked unit-stride loads and stores and unmasked `vslideup`/`vslidedown` are copied as whole
  slices, and the compiler knows that element widths and register counts are powers of two
* Most `unsafe` code is gone, including all of it in vector instruction implementations outside of the register file,
  with absence of panics still verified by the `no-panic` feature
* Non-memory vector instructions raise an illegal instruction exception for a non-zero `vstart`, which they never
  produce, as the spec permits

Fixes:

* `BasicInstructionFetcher::get_pc()`, and so `ThreadedExecutionResult::program_counter`, was the address after a jump
  to the return trap instead of the trap itself, and calling `execute()` again continued after that jump
* Undefined behavior reachable from safe code: an inconsistent `vl`/`vtype` pair or an overridden `vlmax_for_vtype()`
  in an environment, a `VirtualMemory::read_slice()` implementation returning more bytes than requested in `vlm.v`, and
  widening instructions with `ELEN` above 64
* Shift instructions with an immediate shift amount not below `XLEN` (32 for W versions) constructed manually rather
  than decoded panicked in debug builds and produced wrong results in release builds
* Failed to compile for RV32 and RV64 targets with Zbkx or Zknd enabled, and for RV32 targets with Zkne enabled
* Ssstrict fixes (all matching Sail):
    * Vector memory addresses wrap around modulo `2^XLEN` (previously modulo `2^64`, which is wrong on RV32)
    * `vsetvl{i}` saturates AVL instead of truncating it to 32 bits
    * `vlm.v`, `vsm.v` and `vmv<nr>r.v` raise an illegal instruction exception with `vill` set
    * Whole register and mask loads/stores honor `vstart`
    * Vector loads and stores with `EEW` above `ELEN` are rejected
    * `vwsll` checks `ELEN` and destination overlap
    * `vzext`/`vsext` reject any destination overlap with a fractional source `EMUL`
    * Overlapping vector sources with different EEWs are rejected
    * `vcompress.vm` rejects a mask register in any register of the destination group, not only in the first one

# 0.2.0

Breaking changes:

* `SystemInstructionHandler::handle_ebreak()` now takes `program_counter: &mut PC` (replacing the previous by-value
  `pc`) and an `instruction_size`, and returns `Result<ControlFlow<()>, ExecutionError<Reg::Type>>`, matching
  `handle_ecall()` - needed so an implementation can dispatch a Breakpoint trap (redirect `program_counter`) instead of
  only observing where the breakpoint fired

New features:

* Implemented new extensions (pass all ACT4 tests):
    * Zifencei
    * Ssstrict

Fixes:

* Ssstrict fixes:
    * Reject unaligned addresses in Zalrsc implementation
    * Reject AMOs whose misaligned access crosses the atomicity granule
    * AMO instructions (`Zaamo`, `Zabha`, `Zacas`) now report a Store/AMO fault instead of a Load fault when their read
      half faults out of bounds - the two halves of an AMO's read-modify-write access are a single atomic operation and
      must be classified identically regardless of which physical half a fault surfaces on
    * `sc`/`sc.d` now check their target address for a Store/AMO access fault even when the reservation check itself
      fails, matching a successful `sc`'s own fault behavior - only the write is skipped on failure, not the fault check
    * Segment vector loads/stores (`vlseg*`/`vsseg*` and their strided/indexed/fault-only-first variants) now reject
      encodings where `NFIELDS * EMUL > 8`, per spec - previously only the `vd`/`vs3` register-group-fits-in-32 bound
      was checked, silently accepting reserved encodings that exceed the maximum allowed field-group size
    * Zvbc's `vclmul`/`vclmulh` now reject any SEW other than 64 - per spec these carry-less multiply instructions are
      only defined at SEW=64, and any other SEW is a reserved encoding
    * Narrowing shift/clip instructions (`vnsra`/`vnsrl`/`vnclip`/`vnclipu`) now reject a destination that overlaps only
      the high part of the wide source register group - only aliasing the low part (`vd == vs2`) is legal per spec; any
      other overlap was previously accepted instead of rejected as reserved

# 0.1.0

Breaking changes:

* Migrate from `generic_const_exprs` to `generic_const_args` family of nightly features

New features:

* Implemented new extensions (pass all ACT4 tests):
    * A
    * Zaamo
    * Zabha
    * Zacas
    * Zalrsc
    * Zawrs
    * Zkr
    * Zvbb
    * Zvbc
    * Zvkb
* Implemented new extensions (in good shape, but ACT4 tests are currently non-existing):
    * Zalasr
* Completely panic-free implementation of everything
* `const` implementations of almost all APIs and execution of most extensions (except vector)

Improvements:

* Many API improvements around type safety and correctness
* Improved documentation

Fixes:

* ZveXx (Zve64x, etc.) extension saw numerous fixes and now passes all ACT4 tests

# 0.0.4

New features:

* Implement `c.unimp` pseudo-instruction
* Introduce `RegisterFile` trait that allows customizing registers data structure with `BasicRegisters` that contains
  implementation that previously existed in primitives

Improvements:

* Replace `state` argument in `ExecutableInstruction::execute()` with explicit arguments, opening paths for further
  optimizations in the future, `InterpreterState` moved to `basic::BasicInterpreterState`
* Modify some code that prevented inlining in the interpreter with explicit loops
* Better `xperm4`/`xperm8` helpers with SIMD

Fixes:

* Make `BasicInstructionFetcher` support 16-bit instruction at the very end of the address space

# 0.0.3

New features:

* Implemented new extensions (pass all ACT4 tests):
    * Zbkb
    * Zbkx
    * Zca
    * Zcb
    * Zicond
    * Zkn
    * Zknd
    * Zkne
* Implemented new extensions (in good shape, but ACT4 tests are currently non-existing):
    * Zcmp

Improvements:

* Used hardware intrinsics for RV32 and RV64 in many more cases
* Added prelude module with re-export of everything for much more manageable imports

Fixes:

* Fixed hardware intrinsics support for RV32 and RV64 (some are now checked in CI)

# 0.0.2

New features:

* Zicsr extension support
* Experimental Zve32x/Zve64x extension support (known to be buggy)
* Extensible state infrastructure that allowed to support CSRs, vector extensions and can be used to introduce floating
  point support and other features in the future, while keeping it zero cost to those who don't need it
* RV32 support, including all extensions previously supported on RV64

Improvements:

* Customizable handlers for fence instructions (was hardcoded to no-op before)
* Substantially simplified error handling for common cases
* Extended virtual memory API to support vector extensions
* Improved developer experience with helper modules for reusable parts of the implementation (more improvements coming
  later)
* Slightly improved performance
* RISC-V Architectural Certification Tests pass successfully for everything except vector extensions

Fixes:

* Fixed Zbc instruction execution

# 0.0.1

Initial release
