use super::RunMarker;

#[test]
fn new_unique_markers_differ_within_one_process() {
    assert_ne!(RunMarker::new_unique(), RunMarker::new_unique());
}

#[test]
fn new_unique_marker_is_accepted_by_parse() {
    let marker = RunMarker::new_unique();

    assert_eq!(RunMarker::parse(marker.as_str()), Some(marker));
}

#[test]
fn parse_accepts_the_digit_and_hyphen_shape() {
    assert_eq!(
        RunMarker::parse("mcao-12-345-6").map(|marker| marker.as_str().to_owned()),
        Some("mcao-12-345-6".to_owned())
    );
}

#[test]
fn parse_rejects_values_new_unique_cannot_produce() {
    let overlong = format!("mcao-{}", "1".repeat(100));
    let rejected = [
        "",
        "mcao-",
        "mcao-1 ",
        "mcao-1\n",
        "mcao-1/2",
        "mcao-1=2",
        "MCAO-1",
        "mcao_1",
        "1",
        "other-1",
        overlong.as_str(),
    ];

    for value in rejected {
        assert_eq!(RunMarker::parse(value), None, "{value:?}");
    }
}
