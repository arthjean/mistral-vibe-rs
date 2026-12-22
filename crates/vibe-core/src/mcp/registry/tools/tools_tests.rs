use super::*;

#[test]
fn persisted_disable_entries_resolve_onto_the_published_name() {
    let registered = vec!["docs_search".to_owned(), "docs_read".to_owned()];
    let configured = BTreeSet::from([
        "docs_search".to_owned(),
        "read".to_owned(),
        "mcp_docs_read".to_owned(),
        "absent".to_owned(),
    ]);

    assert_eq!(
        normalize_disabled_tools("docs", &registered, &configured),
        BTreeSet::from(["docs_search".to_owned(), "docs_read".to_owned()]),
        "a preference written before the rename must still disable its tool"
    );
}

#[test]
fn a_remote_name_outranks_the_published_name_it_collides_with() {
    let registered = vec!["docs_search".to_owned(), "docs_docs_search".to_owned()];
    let configured = BTreeSet::from(["docs_search".to_owned()]);

    assert_eq!(
        normalize_disabled_tools("docs", &registered, &configured),
        BTreeSet::from(["docs_docs_search".to_owned()])
    );
}
