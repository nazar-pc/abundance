#![feature(core_io_borrowed_buf)]

use ab_blake3::OUT_LEN;
use ab_contract_file::ContractFile;
use ab_contract_file::instruction::{ContractInstruction, ContractRegisters};
use ab_contracts_common::{ContractError, ExitCode};
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use ab_riscv_benchmarks::Benchmarks;
use ab_riscv_benchmarks::ed25519::{Ed25519PublicKey, Ed25519Signature};
use ab_riscv_benchmarks::host_utils::{
    Blake3HashChunkInternalArgs, Ed25519VerifyInternalArgs, RISCV_CONTRACT_BYTES,
    UNDECODABLE_INSTRUCTION,
};
use ab_riscv_interpreter::basic::{
    BasicEagerInstructions, BasicInstructionFetcher, BasicInterpreterState, BasicMemory,
    IllegalEcallSystemInstructionHandler,
};
use ab_riscv_interpreter::prelude::*;
use ab_riscv_primitives::prelude::Register;
use cast_as::CastFrom;
use ed25519_dalek::{Signer, SigningKey};
use std::collections::HashMap;
use std::io::BorrowedBuf;
use std::slice;

const MEMORY_BASE_ADDRESS: u64 = 0x1000;
const TRAP_ADDRESS: u64 = 0;
const MEMORY_SIZE: usize = 128 * 1024;

enum RunType {
    Lazy,
    Eager,
    EagerThreaded,
}

#[expect(clippy::large_unopt_stack_frames, reason = "Fine for test function")]
fn call_method<IA, CIA>(method_name: &str, create_internal_args: CIA, run_type: RunType) -> IA
where
    IA: TrivialType,
    CIA: FnOnce(u64) -> IA,
{
    let mut methods = HashMap::new();
    let contract_file = ContractFile::parse(RISCV_CONTRACT_BYTES, |contract_file_method| {
        methods.insert(
            contract_file_method.method_metadata_item.method_name,
            contract_file_method.address,
        );
        Ok(())
    })
    .unwrap();

    let mut memory = BasicMemory::<MEMORY_BASE_ADDRESS, MEMORY_SIZE>::default();

    let contract_memory_size = contract_file.contract_memory_size();
    if !contract_file.initialize_contract_memory(
        BorrowedBuf::from(
            memory
                .get_mut_bytes(MEMORY_BASE_ADDRESS, usize::cast_from(contract_memory_size))
                .unwrap(),
        )
        .unfilled(),
    ) {
        panic!(
            "Failed to initialize contract memory of size {contract_memory_size} bytes at base \
            address 0x{MEMORY_BASE_ADDRESS:x}",
        );
    }

    let mut regs = ContractRegisters::<false>::default();
    // The threaded path uses the register file that keeps reads unconditional
    let mut threaded_regs = ContractRegisters::<true>::default();

    // Internal arguments are the end of the memory region
    let internal_args_addr =
        MEMORY_BASE_ADDRESS + u64::cast_from(MEMORY_SIZE) - u64::cast_from(size_of::<IA>());
    // Stack pointer must be 16-byte aligned, according to the psABI
    let stack_pointer = (internal_args_addr - 16).next_multiple_of(16);

    {
        let internal_args = create_internal_args(internal_args_addr);
        // TODO: Use `as_bytes()` once its array length, which depends on a generic parameter, can
        //  be inferred in crates without `gca_const_items`:
        //  https://github.com/rust-lang/rust/issues/166244
        let internal_args_bytes = IA::slice_as_bytes(slice::from_ref(&internal_args));

        memory
            .get_mut_bytes(internal_args_addr, size_of::<IA>())
            .unwrap()
            .copy_from_slice(internal_args_bytes);
    }

    regs.write(Register::A0, internal_args_addr);
    // Stack is between internal arguments and contract memory
    regs.write(Register::SP, stack_pointer);
    threaded_regs.write(Register::A0, internal_args_addr);
    // Stack is between internal arguments and contract memory
    threaded_regs.write(Register::SP, stack_pointer);

    let pc = MEMORY_BASE_ADDRESS + u64::from(methods[method_name.as_bytes()]);
    let (memory, exit_code) = match run_type {
        RunType::Lazy => {
            let instruction_fetcher =
                BasicInstructionFetcher::<ContractInstruction>::new(TRAP_ADDRESS, pc);

            let mut state = BasicInterpreterState {
                regs,
                env: IllegalEcallSystemInstructionHandler,
                memory,
                instruction_fetcher,
            };
            state.execute().unwrap();

            (state.memory, state.regs.read(Register::A0))
        }
        RunType::Eager => {
            // SAFETY: `unimp` never continues to the next instruction, and
            // `ContractInstruction::size()` depends only on the variant
            let instructions = unsafe {
                BasicEagerInstructions::decode(
                    contract_file.get_code(),
                    UNDECODABLE_INSTRUCTION,
                    TRAP_ADDRESS,
                    MEMORY_BASE_ADDRESS
                        + u64::from(contract_file.header().read_only_section_memory_size),
                )
            }
            .unwrap();
            let instruction_fetcher = instructions.fetcher(pc).unwrap();

            let mut state = BasicInterpreterState {
                regs,
                env: IllegalEcallSystemInstructionHandler,
                memory,
                instruction_fetcher,
            };
            state.execute().unwrap();

            (state.memory, state.regs.read(Register::A0))
        }
        RunType::EagerThreaded => {
            // SAFETY: `unimp` never continues to the next instruction, and
            // `ContractInstruction::size()` depends only on the variant
            let instructions = unsafe {
                BasicEagerInstructions::decode(
                    contract_file.get_code(),
                    UNDECODABLE_INSTRUCTION,
                    TRAP_ADDRESS,
                    MEMORY_BASE_ADDRESS
                        + u64::from(contract_file.header().read_only_section_memory_size),
                )
            }
            .unwrap();
            let instruction_fetcher = instructions.fetcher(pc).unwrap();

            ContractInstruction::execute_threaded(
                instruction_fetcher,
                &mut threaded_regs,
                IllegalEcallSystemInstructionHandler,
                &mut memory,
            )
            .outcome
            .unwrap();

            (memory, threaded_regs.read(Register::A0))
        }
    };
    // A method that fails doesn't write its result, which may then look like a valid one
    assert_eq!(
        Result::<(), ContractError>::from(ExitCode::from_u64(exit_code)),
        Ok(())
    );

    Unaligned::<IA>::try_from_bytes_exact(
        memory
            .read_slice(internal_args_addr, u32::try_from(size_of::<IA>()).unwrap())
            .unwrap(),
    )
    .unwrap()
    .as_inner()
}

// TODO: Unlock if it becomes fast enough to run in CI
#[cfg_attr(miri, ignore)]
#[test]
fn blake3_hash_chunk_lazy() {
    let data_to_hash = [1; _];
    let expected_hash = Benchmarks::blake3_hash_chunk(&data_to_hash);

    let internal_args = call_method(
        "benchmarks_blake3_hash_chunk",
        |internal_args_addr| Blake3HashChunkInternalArgs::new(internal_args_addr, data_to_hash),
        RunType::Lazy,
    );
    let actual_hash = internal_args.result();

    assert_eq!(expected_hash, actual_hash);
}

#[test]
fn blake3_hash_chunk_eager() {
    let data_to_hash = [1; _];
    let expected_hash = Benchmarks::blake3_hash_chunk(&data_to_hash);

    let internal_args = call_method(
        "benchmarks_blake3_hash_chunk",
        |internal_args_addr| Blake3HashChunkInternalArgs::new(internal_args_addr, data_to_hash),
        RunType::Eager,
    );
    let actual_hash = internal_args.result();

    assert_eq!(expected_hash, actual_hash);
}

// TODO: Unlock if it becomes fast enough to run in CI
#[cfg_attr(miri, ignore)]
#[test]
fn ed25519_verify_valid_lazy() {
    let signing_key = SigningKey::from([1; _]);
    let public_key = Ed25519PublicKey::from(signing_key.verifying_key());
    let message = [2; OUT_LEN];
    let signature = Ed25519Signature::from(signing_key.sign(&message));

    assert!(Benchmarks::ed25519_verify(
        &public_key,
        &signature,
        &message
    ));

    let internal_args = call_method(
        "benchmarks_ed25519_verify",
        |internal_args_addr| {
            Ed25519VerifyInternalArgs::new(internal_args_addr, public_key, signature, message)
        },
        RunType::Lazy,
    );

    assert!(internal_args.result);
}

// TODO: Unlock if it becomes fast enough to run in CI
#[cfg_attr(miri, ignore)]
#[test]
fn ed25519_verify_invalid_lazy() {
    let signing_key = SigningKey::from([1; _]);
    let public_key = Ed25519PublicKey::from(signing_key.verifying_key());
    let message = [2; OUT_LEN];
    let other_message = [3; OUT_LEN];
    let signature = Ed25519Signature::from(signing_key.sign(&message));

    assert!(!Benchmarks::ed25519_verify(
        &public_key,
        &signature,
        &other_message
    ));

    let internal_args = call_method(
        "benchmarks_ed25519_verify",
        |internal_args_addr| {
            Ed25519VerifyInternalArgs::new(internal_args_addr, public_key, signature, other_message)
        },
        RunType::Lazy,
    );

    assert!(!internal_args.result);
}

// TODO: Unlock if it becomes fast enough to run in CI
#[cfg_attr(miri, ignore)]
#[test]
fn ed25519_verify_valid_eager() {
    let signing_key = SigningKey::from([1; _]);
    let public_key = Ed25519PublicKey::from(signing_key.verifying_key());
    let message = [2; OUT_LEN];
    let signature = Ed25519Signature::from(signing_key.sign(&message));

    assert!(Benchmarks::ed25519_verify(
        &public_key,
        &signature,
        &message
    ));

    let internal_args = call_method(
        "benchmarks_ed25519_verify",
        |internal_args_addr| {
            Ed25519VerifyInternalArgs::new(internal_args_addr, public_key, signature, message)
        },
        RunType::Eager,
    );

    assert!(internal_args.result);
}

// TODO: Unlock if it becomes fast enough to run in CI
#[cfg_attr(miri, ignore)]
#[test]
fn ed25519_verify_invalid_eager() {
    let signing_key = SigningKey::from([1; _]);
    let public_key = Ed25519PublicKey::from(signing_key.verifying_key());
    let message = [2; OUT_LEN];
    let other_message = [3; OUT_LEN];
    let signature = Ed25519Signature::from(signing_key.sign(&message));

    assert!(!Benchmarks::ed25519_verify(
        &public_key,
        &signature,
        &other_message
    ));

    let internal_args = call_method(
        "benchmarks_ed25519_verify",
        |internal_args_addr| {
            Ed25519VerifyInternalArgs::new(internal_args_addr, public_key, signature, other_message)
        },
        RunType::Eager,
    );

    assert!(!internal_args.result);
}

#[cfg_attr(
    all(miri, target_arch = "x86_64", not(target_feature = "avx")),
    ignore = "AVX is not the default feature on x86-64"
)]
#[test]
fn blake3_hash_chunk_eager_threaded() {
    let data_to_hash = [1; _];
    let expected_hash = Benchmarks::blake3_hash_chunk(&data_to_hash);

    let internal_args = call_method(
        "benchmarks_blake3_hash_chunk",
        |internal_args_addr| Blake3HashChunkInternalArgs::new(internal_args_addr, data_to_hash),
        RunType::EagerThreaded,
    );
    let actual_hash = internal_args.result();

    assert_eq!(expected_hash, actual_hash);
}

// TODO: Unlock if it becomes fast enough to run in CI, ignoring it under Miri on x86-64 without
//  AVX instead, since AVX is not the default feature on x86-64
#[cfg_attr(miri, ignore)]
#[test]
fn ed25519_verify_valid_eager_threaded() {
    let signing_key = SigningKey::from([1; _]);
    let public_key = Ed25519PublicKey::from(signing_key.verifying_key());
    let message = [2; OUT_LEN];
    let signature = Ed25519Signature::from(signing_key.sign(&message));

    assert!(Benchmarks::ed25519_verify(
        &public_key,
        &signature,
        &message
    ));

    let internal_args = call_method(
        "benchmarks_ed25519_verify",
        |internal_args_addr| {
            Ed25519VerifyInternalArgs::new(internal_args_addr, public_key, signature, message)
        },
        RunType::EagerThreaded,
    );

    assert!(internal_args.result);
}

// TODO: Unlock if it becomes fast enough to run in CI, ignoring it under Miri on x86-64 without
//  AVX instead, since AVX is not the default feature on x86-64
#[cfg_attr(miri, ignore)]
#[test]
fn ed25519_verify_invalid_eager_threaded() {
    let signing_key = SigningKey::from([1; _]);
    let public_key = Ed25519PublicKey::from(signing_key.verifying_key());
    let message = [2; OUT_LEN];
    let other_message = [3; OUT_LEN];
    let signature = Ed25519Signature::from(signing_key.sign(&message));

    assert!(!Benchmarks::ed25519_verify(
        &public_key,
        &signature,
        &other_message
    ));

    let internal_args = call_method(
        "benchmarks_ed25519_verify",
        |internal_args_addr| {
            Ed25519VerifyInternalArgs::new(internal_args_addr, public_key, signature, other_message)
        },
        RunType::EagerThreaded,
    );

    assert!(!internal_args.result);
}
