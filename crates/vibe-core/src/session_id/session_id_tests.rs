use super::*;

#[test]
fn a_minted_identifier_is_uuid_shaped() {
    let minted = generate_session_id(None);
    let segments: Vec<&str> = minted.split('-').collect();
    assert_eq!(
        segments
            .iter()
            .map(|segment| segment.len())
            .collect::<Vec<_>>(),
        vec![8, 4, 4, 4, 12],
        "{minted}"
    );
    assert!(
        minted
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-'),
        "{minted}"
    );
}

#[test]
fn a_rotation_keeps_the_trailing_segment_and_refreshes_the_head() {
    let original = generate_session_id(None);
    let suffix = extract_suffix(&original).to_owned();

    let first = rotate_session_id(&original);
    let second = rotate_session_id(&first);

    assert_eq!(extract_suffix(&first), suffix);
    assert_eq!(extract_suffix(&second), suffix);
    assert_ne!(first, second, "two rotations mint two identifiers");
    assert_ne!(
        first.rsplit_once('-').map(|(head, _)| head),
        second.rsplit_once('-').map(|(head, _)| head),
        "the heads differ"
    );
}

#[test]
fn an_identifier_without_the_shape_still_yields_a_suffix() {
    assert_eq!(extract_suffix("client-named-session"), "session");
    assert_eq!(extract_suffix("bare"), "bare");
    assert_eq!(extract_suffix(""), "");
    assert!(rotate_session_id("bare").ends_with("-bare"));
}

#[test]
fn an_empty_suffix_is_replaced_rather_than_carried() {
    let rotated = rotate_session_id("trailing-");
    assert!(!rotated.ends_with('-'), "{rotated}");
    assert_eq!(extract_suffix(&rotated).len(), 12, "{rotated}");
}
