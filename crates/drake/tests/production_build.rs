//! A default build carries no test aid that environment variables can switch on.

/// Test aids read from the environment, each with the feature that builds it in.
const TEST_AIDS: &[(&str, bool)] = &[
    ("DRAKE_POPUP_DEMO", cfg!(feature = "test-hooks")),
    ("DRAKE_PERF_SCRIPT", cfg!(feature = "perf-script")),
];

#[test]
fn test_aids_are_absent_without_their_feature() {
    let binary = std::fs::read(env!("CARGO_BIN_EXE_drake")).expect("read the drake binary");
    for (name, enabled) in TEST_AIDS {
        let present = binary
            .windows(name.len())
            .any(|window| window == name.as_bytes());
        assert_eq!(
            present, *enabled,
            "{name} is in the binary: {present}, its feature is on: {enabled}"
        );
    }
}
