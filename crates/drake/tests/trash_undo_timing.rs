//! Timing of a trash undo: trash N files with the real trash helper, then undo
//! them through a real reversal child, and time it.
//! `DRAKE_MEASURE_N` (default 1000), `DRAKE_MEASURE_EXE` wraps the child.
#![cfg(all(feature = "gui", feature = "test-hooks"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use drake::ops::edit::FileEdit;
use drake::ops::jobs::Direction;
use drake::ops::reversal_helper::client::{self as rclient, ReversalRequest, ReversalResult};
use drake::ops::transfer::Progress;
use drake::ops::trash_batch::client::{self, Config};
use drake::ops::trash_batch::wire::Operand;

#[test]
#[ignore = "opt-in timing measurement, not a pass/fail gate"]
fn trash_undo_timing() {
    let n: usize = std::env::var("DRAKE_MEASURE_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let exe: PathBuf = std::env::var_os("DRAKE_MEASURE_EXE")
        .map_or_else(|| env!("CARGO_BIN_EXE_drake").into(), PathBuf::from);
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("measure-undo-{}", uuid::Uuid::new_v4()));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let files: Vec<PathBuf> = (0..n)
        .map(|i| {
            let p = work.join(format!("t{i:05}.txt"));
            std::fs::write(&p, "x\n").unwrap();
            p
        })
        .collect();
    let env: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
        ("XDG_DATA_HOME".into(), root.join("data").into_os_string()),
        ("HOME".into(), root.join("home").into_os_string()),
    ];
    let cfg = Config {
        exe: env!("CARGO_BIN_EXE_drake").into(),
        stall: Duration::from_secs(10),
        grace: Duration::from_secs(2),
        env: env.clone(),
        cohort: None,
    };
    let ops: Vec<Operand> = files
        .iter()
        .map(|p| Operand {
            path: p.clone(),
            expect: None,
        })
        .collect();
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let t = Instant::now();
    let report = drake::TOKIO.block_on(client::run_with(
        cfg,
        uuid::Uuid::new_v4(),
        ops,
        Arc::new(Progress::new()),
        rx,
    ));
    let trash_s = t.elapsed().as_secs_f64();
    assert_eq!(report.trashed().len(), n);

    let request = ReversalRequest {
        id: uuid::Uuid::new_v4(),
        direction: Direction::Undo,
        edit: FileEdit::TrashBatch {
            srcs: report.trashed(),
        },
        retry: None,
        cohort: rclient::current_cohort(),
    };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let t = Instant::now();
    let (result, child) = drake::TOKIO.block_on(async move {
        let _tx = tx;
        rclient::run_with_exe(exe, env, request, Arc::new(Progress::new()), rx).await
    });
    let undo_s = t.elapsed().as_secs_f64();
    child.ack();
    assert!(matches!(result, ReversalResult::Done { .. }), "{result:?}");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), n);
    println!(
        "MEASURE n={n} trash_s={trash_s:.2} undo_s={undo_s:.2} undo_ms_per_file={:.2}",
        undo_s * 1000.0 / f64::from(u32::try_from(n).unwrap_or(u32::MAX))
    );
    let _ = std::fs::remove_dir_all(&root);
}
