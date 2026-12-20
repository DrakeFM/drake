#[path = "../../build/stamp.rs"]
mod stamp;
#[path = "../../build/tuning.rs"]
mod tuning;

fn main() {
    stamp::emit();
    let root = std::path::PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"),
    )
    .join("../..");
    tuning::generate(&root, None, &["scheduler", "perf"]);
}
