pub const SEMVER: &str = env!("CARGO_PKG_VERSION");
pub const GIT_SHA: &str = env!("DRAKE_GIT_SHA");
pub const BUILD_TIME: &str = env!("DRAKE_BUILD_TIME");
pub fn marker() -> String {
    format!("v{SEMVER} ({GIT_SHA} · {BUILD_TIME})")
}
