pub const DAEMON_PROTOCOL: u32 = 2;

pub const PROTOCOL_FINGERPRINT: u64 = 0x30a0_1c2d_dc30_f203;

#[cfg(test)]
mod tests {
    use super::*;

    fn fnv(sources: &[&str]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for source in sources {
            for b in source.bytes().chain([0]) {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
        hash
    }

    #[test]
    fn protocol_sources_match_the_recorded_version() {
        let current = fnv(&[
            include_str!("ipc.rs"),
            include_str!("command.rs"),
            include_str!("state.rs"),
            include_str!("event.rs"),
        ]);
        assert_eq!(
            current, PROTOCOL_FINGERPRINT,
            "the daemon protocol sources changed: bump DAEMON_PROTOCOL if the wire changed, \
             then set PROTOCOL_FINGERPRINT to {current:#x}"
        );
    }
}
