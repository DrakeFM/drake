#[path = "../../build/stamp.rs"]
mod stamp;
#[path = "../../build/tuning.rs"]
mod tuning;

fn main() {
    stamp::emit();
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    tuning::generate(&root, Some(&["scheduler", "perf", "daemon"]), &[]);
}
