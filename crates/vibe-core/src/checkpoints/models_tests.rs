use std::collections::BTreeMap;

use super::models::{CheckpointError, Decision, Region, RegionId};

#[test]
fn a_region_spans_are_half_open() {
    let region = Region {
        baseline_start: 3,
        baseline_lines: vec!["a\n".to_owned(), "b\n".to_owned()],
        current_start: 5,
        current_lines: vec!["c\n".to_owned()],
    };

    assert_eq!(region.baseline_end(), 5);
    assert_eq!(region.current_end(), 6);
}

#[test]
fn a_region_identity_orders_by_its_pair_and_keys_a_map() {
    let mut sorted = vec![
        RegionId::new(4, 0),
        RegionId::new(2, 3),
        RegionId::new(2, 0),
    ];
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        vec![
            RegionId::new(2, 0),
            RegionId::new(2, 3),
            RegionId::new(4, 0)
        ]
    );

    let mut keyed = BTreeMap::new();
    keyed.insert(RegionId::new(2, 0), "first");
    keyed.insert(RegionId::new(2, 0), "replaced");
    assert_eq!(keyed.get(&RegionId::new(2, 0)), Some(&"replaced"));
    assert_eq!(keyed.len(), 1);
    assert_eq!(RegionId::new(2, 1).to_string(), "2.1");
}

#[test]
fn a_pending_decision_is_refused_rather_than_defaulted() {
    assert_eq!(Decision::Keep.as_keep(), Ok(true));
    assert_eq!(Decision::Revert.as_keep(), Ok(false));
    assert_eq!(
        Decision::Pending.as_keep(),
        Err(CheckpointError::PendingDecision)
    );
}

#[test]
fn an_unknown_region_names_the_path_and_the_region() {
    let error = CheckpointError::UnknownRegion {
        path: "src/main.rs".to_owned(),
        region: RegionId::new(4, 2),
    };

    let message = error.to_string();
    assert!(message.contains("src/main.rs"), "{message}");
    assert!(message.contains("4.2"), "{message}");
}
