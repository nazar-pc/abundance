use crate::metadata::ContractMetadataKind;

#[test]
fn check_repr() {
    let known_variants = [
        (ContractMetadataKind::Contract, 0),
        (ContractMetadataKind::Trait, 1),
        (ContractMetadataKind::Init, 2),
        (ContractMetadataKind::UpdateStateless, 3),
        (ContractMetadataKind::UpdateStatefulRo, 4),
        (ContractMetadataKind::UpdateStatefulRw, 5),
        (ContractMetadataKind::ViewStateless, 6),
        (ContractMetadataKind::ViewStateful, 7),
        (ContractMetadataKind::EnvRo, 8),
        (ContractMetadataKind::EnvRw, 9),
        (ContractMetadataKind::TmpRo, 10),
        (ContractMetadataKind::TmpRw, 11),
        (ContractMetadataKind::SlotRo, 12),
        (ContractMetadataKind::SlotRw, 13),
        (ContractMetadataKind::Input, 14),
        (ContractMetadataKind::Output, 15),
        (ContractMetadataKind::Return, 16),
    ];

    for (kind, repr_byte) in known_variants {
        assert_eq!(u8::from(kind), repr_byte);
        assert_eq!(ContractMetadataKind::try_from(repr_byte), Ok(kind));
    }

    for byte in u8::try_from(known_variants.len()).unwrap()..=u8::MAX {
        assert_eq!(ContractMetadataKind::try_from(byte), Err(()));
    }
}
