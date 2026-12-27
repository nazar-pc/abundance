use derive_more::Display;

#[derive(Debug, Display, Copy, Clone, Hash, Ord, PartialOrd, Eq, PartialEq)]
pub struct UnknownContractErrorCode(u8);

impl UnknownContractErrorCode {
    /// Get the inner error code
    #[inline(always)]
    pub const fn code(self) -> u8 {
        self.0
    }
}

#[derive(Debug, Display, Copy, Clone, Hash, Ord, PartialOrd, Eq, PartialEq)]
pub struct CustomContractErrorCode(u64);

impl CustomContractErrorCode {
    /// Get the inner error code
    #[inline(always)]
    pub const fn code(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Display, Copy, Clone, Hash, Ord, PartialOrd, Eq, PartialEq)]
pub enum ContractError {
    BadInput,
    BadOutput,
    Forbidden,
    NotFound,
    Conflict,
    InternalError,
    NotImplemented,
    Unknown(UnknownContractErrorCode),
    Custom(CustomContractErrorCode),
}

impl From<CustomContractErrorCode> for ContractError {
    #[inline(always)]
    fn from(error: CustomContractErrorCode) -> Self {
        Self::Custom(error)
    }
}

impl ContractError {
    /// Create contract error with a custom error code.
    ///
    /// Code must be larger than `u8::MAX` or `None` will be returned.
    #[inline(always)]
    pub const fn new_custom_code(code: u64) -> Option<Self> {
        if code > u64::from(u8::MAX) {
            Some(Self::Custom(CustomContractErrorCode(code)))
        } else {
            None
        }
    }

    /// Convert contact error into contract exit code.
    ///
    /// Mosty useful for low-level code.
    #[inline(always)]
    pub const fn exit_code(self) -> ExitCode {
        ExitCode(match self {
            Self::BadInput => 1,
            Self::BadOutput => 2,
            Self::Forbidden => 3,
            Self::NotFound => 4,
            Self::Conflict => 5,
            Self::InternalError => 6,
            Self::NotImplemented => 7,
            Self::Unknown(unknown) => u64::from(unknown.code()),
            Self::Custom(custom) => custom.code(),
        })
    }
}

#[derive(Debug, Display, Copy, Clone, Hash, Ord, PartialOrd, Eq, PartialEq)]
#[repr(C)]
#[must_use = "Code can be Ok or one of the errors, consider converting to Result<(), ContractCode>"]
pub struct ExitCode(u64);

impl From<ContractError> for ExitCode {
    #[inline(always)]
    fn from(error: ContractError) -> Self {
        error.exit_code()
    }
}

impl From<Result<(), ContractError>> for ExitCode {
    #[inline(always)]
    fn from(error: Result<(), ContractError>) -> Self {
        match error {
            Ok(()) => Self(0),
            Err(error) => error.exit_code(),
        }
    }
}

impl From<ExitCode> for Result<(), ContractError> {
    #[inline(always)]
    fn from(value: ExitCode) -> Self {
        Err(match value.0 {
            0 => {
                return Ok(());
            }
            1 => ContractError::BadInput,
            2 => ContractError::BadOutput,
            3 => ContractError::Forbidden,
            4 => ContractError::NotFound,
            5 => ContractError::Conflict,
            6 => ContractError::InternalError,
            7 => ContractError::NotImplemented,
            8..=255 => ContractError::Unknown(UnknownContractErrorCode(
                u8::try_from(value.0).expect("All matched values are within `u8` range; qed"),
            )),
            code => ContractError::Custom(CustomContractErrorCode(code)),
        })
    }
}

impl ExitCode {
    /// Exit code indicating success
    #[inline(always)]
    pub const fn ok() -> Self {
        Self(0)
    }

    /// Convert from `u64`, for example from a register after a call
    #[inline(always)]
    pub const fn from_u64(code: u64) -> Self {
        Self(code)
    }

    /// Convert into `u64`
    #[inline(always)]
    pub const fn into_u64(self) -> u64 {
        self.0
    }
}
