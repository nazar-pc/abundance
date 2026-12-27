mod compact;
pub mod decode;
#[cfg(test)]
mod tests;

use crate::metadata::compact::compact_metadata;
use ab_io_type::metadata::MAX_METADATA_CAPACITY;

/// Maximum nesting depth of I/O type metadata in contracts
pub const MAX_METADATA_DEPTH: usize = 32;

/// Metadata for smart contact methods.
///
/// Metadata encoding consists of this enum variant treated as `u8` followed by optional metadata
/// encoding rules specific to metadata type variant (see variant's description).
///
/// This metadata is enough to fully reconstruct the hierarchy of the type to generate language
/// bindings, auto-generate UI forms, etc.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[repr(u8)]
pub enum ContractMetadataKind {
    /// Main contract metadata.
    ///
    /// Contracts are encoded as follows:
    /// * Encoding of the state type as described in [`IoTypeMetadataKind`]
    /// * Encoding of the `#[slot]` type as described in [`IoTypeMetadataKind`]
    /// * Encoding of the `#[tmp]` type as described in [`IoTypeMetadataKind`]
    /// * Number of methods (u8)
    /// * Metadata of methods, each as defined in one of:
    ///   * [`Self::Init`]
    ///   * [`Self::UpdateStateless`]
    ///   * [`Self::UpdateStatefulRo`]
    ///   * [`Self::UpdateStatefulRw`]
    ///   * [`Self::ViewStateless`]
    ///   * [`Self::ViewStateful`]
    ///
    /// [`IoTypeMetadataKind`]: ab_io_type::metadata::IoTypeMetadataKind
    Contract,
    /// Trait metadata.
    ///
    /// Traits are encoded as follows:
    /// * Length of trait name in bytes (u8)
    /// * Trait name as UTF-8 bytes
    /// * Number of methods (u8)
    /// * Metadata of methods, each as defined in one of:
    ///   * [`Self::UpdateStateless`]
    ///   * [`Self::ViewStateless`]
    ///
    /// Methods of traits have no `#[tmp]` or `#[slot]` arguments, since their types are defined by
    /// a contract.
    Trait,

    /// `#[init]` method.
    ///
    /// Initializers are encoded as follows:
    /// * Length of method name in bytes (u8)
    /// * Method name as UTF-8 bytes
    /// * Number of named arguments (u8, excluding state argument `&self` or `&mut self`, but
    ///   including return type that is not `()` or `Result<(), ContactError>`)
    ///
    /// Each argument is encoded as follows:
    /// * Argument type as u8, one of:
    ///   * [`Self::EnvRo`]
    ///   * [`Self::EnvRw`]
    ///   * [`Self::TmpRo`]
    ///   * [`Self::TmpRw`]
    ///   * [`Self::SlotRo`]
    ///   * [`Self::SlotRw`]
    ///   * [`Self::Input`]
    ///   * [`Self::Output`]
    ///   * [`Self::Return`] (yes, this is considered to be an argument)
    /// * Length of the argument name in bytes (u8, except for [`Self::EnvRo`] and [`Self::EnvRw`])
    /// * Argument name as UTF-8 bytes (except for [`Self::EnvRo`] and [`Self::EnvRw`])
    /// * Only for [`Self::Input`], [`Self::Output`] and [`Self::Return`] recursive metadata of
    ///   argument's type as described in [`IoTypeMetadataKind`] with the following exception:
    ///   * For the last argument of [`Self::Init`] this is skipped since it is statically known to
    ///     be the state: [`Self::Return`] (`Self`) or, without a return value, the last
    ///     [`Self::Output`] (`MaybeData<Self>`), it is present otherwise
    ///
    /// Arguments are in the order that `#[contract]` generates them in: `#[env]`
    /// ([`Self::EnvRo`] or [`Self::EnvRw`]), `#[tmp]` ([`Self::TmpRo`] or [`Self::TmpRw`]),
    /// `#[slot]`s ([`Self::SlotRo`] and [`Self::SlotRw`]), `#[input]`s, `#[output]`s and the
    /// return value. Each of `#[env]`, `#[tmp]` and the return value appears at most once.
    ///
    /// The number of arguments, together with `self` in methods that have it, is at most
    /// [`MAX_TOTAL_METHOD_ARGS`].
    ///
    /// [`IoTypeMetadataKind`]: ab_io_type::metadata::IoTypeMetadataKind
    /// [`MAX_TOTAL_METHOD_ARGS`]: crate::MAX_TOTAL_METHOD_ARGS
    ///
    /// NOTE: [`Self::Return`] is encoded as a separate argument and counts towards the number of
    /// arguments. At the same time, `self` doesn't count towards the number of arguments as it
    /// is implicitly defined by the variant of this struct.
    Init,
    /// Stateless `#[update]` method (doesn't have `self` in its arguments).
    ///
    /// Encoding is the same as [`Self::Init`].
    UpdateStateless,
    /// Stateful read-only `#[update]` method (has `&self` in its arguments).
    ///
    /// Encoding is the same as [`Self::Init`].
    UpdateStatefulRo,
    /// Stateful read-write `#[update]` method (has `&mut self` in its arguments).
    ///
    /// Encoding is the same as [`Self::Init`].
    UpdateStatefulRw,
    /// Stateless `#[view]` method (doesn't have `self` in its arguments).
    ///
    /// Encoding is the same as [`Self::Init`].
    ViewStateless,
    /// Stateful read-only `#[view]` method (has `&self` in its arguments).
    ///
    /// Encoding is the same as [`Self::Init`].
    ViewStateful,

    // TODO: `#[env] can be made implicit assuming the name is of the struct is always the same
    /// Read-only `#[env]` argument.
    ///
    /// Example: `#[env] env: &Env,`
    EnvRo,
    /// Read-write `#[env]` argument.
    ///
    /// Example: `#[env] env: &mut Env<'_>,`
    EnvRw,
    /// Read-only `#[tmp]` argument.
    ///
    /// Example: `#[tmp] tmp: &MaybeData<Tmp>,`
    TmpRo,
    /// Read-write `#[tmp]` argument.
    ///
    /// Example: `#[tmp] tmp: &mut MaybeData<Tmp>,`
    TmpRw,
    // TODO: What if address is mandatory for slots? Then it would be possible to make `#[slot]`
    //  implicit
    /// Read-only `#[slot]` argument, with or without the address of its owner, which doesn't change
    /// metadata.
    ///
    /// Example: `#[slot] slot: &MaybeData<Slot>,` or
    /// `#[slot] (owner, slot): (&Address, &MaybeData<Slot>),`
    SlotRo,
    /// Read-write `#[slot]` argument, with or without the address of its owner, which doesn't
    /// change metadata.
    ///
    /// Example: `#[slot] slot: &mut MaybeData<Slot>,` or
    /// `#[slot] (owner, slot): (&Address, &mut MaybeData<Slot>),`
    SlotRw,
    /// `#[input]` argument.
    ///
    /// Example: `#[input] balance: &Balance,`
    Input,
    /// Explicit `#[output]` argument.
    ///
    /// Example: `#[output] out: &mut VariableBytes<1024>,`
    Output,
    /// `T` of [`Result<T, ContractError>`] return type or simply return type if it is not fallible.
    ///
    /// NOTE: Skipped if return type's `T` is `()`.
    ///
    /// Example: `-> Balance`
    Return,
}

const impl From<ContractMetadataKind> for u8 {
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    fn from(value: ContractMetadataKind) -> Self {
        value as u8
    }
}

const impl TryFrom<u8> for ContractMetadataKind {
    type Error = ();

    #[inline(always)]
    fn try_from(byte: u8) -> Result<Self, Self::Error> {
        Ok(match byte {
            0 => Self::Contract,
            1 => Self::Trait,
            2 => Self::Init,
            3 => Self::UpdateStateless,
            4 => Self::UpdateStatefulRo,
            5 => Self::UpdateStatefulRw,
            6 => Self::ViewStateless,
            7 => Self::ViewStateful,
            8 => Self::EnvRo,
            9 => Self::EnvRw,
            10 => Self::TmpRo,
            11 => Self::TmpRw,
            12 => Self::SlotRo,
            13 => Self::SlotRw,
            14 => Self::Input,
            15 => Self::Output,
            16 => Self::Return,
            _ => {
                return Err(());
            }
        })
    }
}

impl ContractMetadataKind {
    // TODO: Create wrapper type for metadata bytes and move this method there
    /// Produce compact metadata.
    ///
    /// Compact metadata retains the shape but throws some details. Specifically, the following
    /// transformations are applied to metadata (crucially, method names are retained!):
    /// * Struct, field, trait, enum, and enum variant names removed (replaced with 0 bytes names),
    ///   so structs with named fields are the same as tuple structs
    /// * Structs with a single field replaced with the type of the field and structs without fields
    ///   with `()` (see [`IoTypeMetadataKind::compact()`]), so newtypes are the same as the types
    ///   they wrap
    /// * Method argument names removed
    ///
    /// This means that two methods with different argument names, struct field names or newtypes
    /// (like `BlockNumber` instead of `u64`), but the same shape otherwise are considered
    /// identical, allowing for limited future refactoring opportunities without changing compact
    /// metadata shape, which is important for [`MethodFingerprint`] (though
    /// [`Self::compact_external_args()`] is used by it internally).
    ///
    /// [`IoTypeMetadataKind::compact()`]: ab_io_type::metadata::IoTypeMetadataKind::compact
    /// [`MethodFingerprint`]: crate::method::MethodFingerprint
    ///
    /// Returns `None` if the input is invalid, too long or nested deeper than
    /// [`MAX_METADATA_DEPTH`].
    pub const fn compact(metadata: &[u8]) -> Option<([u8; MAX_METADATA_CAPACITY], usize)> {
        compact_metadata(metadata, false)
    }

    // TODO: Create wrapper type for metadata bytes and move this method there
    /// Produce compact metadata for `ExternalArgs`.
    ///
    /// Similar to [`Self::compact()`], but arguments that are not reflected in `ExternalArgs` will
    /// be skipped since they don't impact `ExternalArgs` API. This is used for
    /// [`MethodFingerprint`] derivation.
    ///
    /// [`MethodFingerprint`]: crate::method::MethodFingerprint
    ///
    /// Returns `None` if the input is invalid, too long or nested deeper than
    /// [`MAX_METADATA_DEPTH`].
    pub const fn compact_external_args(
        metadata: &[u8],
    ) -> Option<([u8; MAX_METADATA_CAPACITY], usize)> {
        compact_metadata(metadata, true)
    }
}
