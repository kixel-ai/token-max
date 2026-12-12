use super::*;

/// Readers hand each transcript over in order, and stop when the scan stops early.
#[test]
fn ahead_reads_in_order_and_stops_with_the_scan() {
    let w = crate::test_support::Workspace::new();
    let snapshots: Vec<_> = (0..4 * READERS)
        .map(|i| {
            let file = w.home.join(format!("{i}.jsonl"));
            std::fs::write(&file, "{}\n").unwrap();
            let opened = std::fs::File::open(&file).unwrap();
            let (device, inode) = crate::reader::file_identity(&opened).unwrap();
            crate::model::Snapshot {
                file: file.to_string_lossy().into_owned(),
                device,
                inode,
                bytes: 3,
                ..crate::test_support::make_snapshot("p", &[], 0)
            }
        })
        .collect();
    let init = || |snapshot: &crate::model::Snapshot| snapshot.file.clone();
    let mut ahead = Ahead::new(snapshots.clone(), init);
    for snapshot in &snapshots {
        assert_eq!(ahead.next().unwrap(), snapshot.file);
    }
    assert!(ahead.next().is_none());
    // Every reader is blocked handing over a transcript the scan never takes.
    let mut ahead = Ahead::new(snapshots, init);
    ahead.next().unwrap();
    drop(ahead);
}

#[test]
fn only_a_successful_replacement_allows_discard() {
    let w = crate::test_support::Workspace::new();
    let mut writer = Writer {
        dir: w.home.clone(),
        compressor: zstd::bulk::Compressor::new(LEVEL).unwrap(),
        bytes: vec![],
    };
    assert!(writer.write("entry", b"key", b"effects"));
    assert!(!writer.write(".claude", b"key", b"effects"));
}
