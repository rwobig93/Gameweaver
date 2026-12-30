use std::fs;
use std::io::Cursor;

use gw_common::archive::{ArchiveKind, ExtractOptions, Limits, LinkPolicy, extract};
use gw_common::paths::Confined;

/// The first byte picks the format and the link policy; extraction runs in a temporary root
/// with small limits and must neither fail half way nor write beside the root.
pub fn check(data: &[u8]) {
    let Some((&selector, bytes)) = data.split_first() else {
        return;
    };
    let kind = match selector % 4 {
        0 => ArchiveKind::Zip,
        1 => ArchiveKind::Tar,
        2 => ArchiveKind::TarGz,
        _ => ArchiveKind::TarXz,
    };
    let options = ExtractOptions {
        limits: Limits {
            max_entries: 256,
            max_total_bytes: 4 << 20,
            max_file_bytes: 4 << 20,
            max_ratio: 200,
        },
        links: if selector & 0x80 != 0 {
            LinkPolicy::Skip
        } else {
            LinkPolicy::Reject
        },
        strip_components: usize::from(selector >> 4 & 3),
        keep_times: true,
    };
    let tmp = tempfile::tempdir().expect("temp dir");
    let root = tmp.path().join("root");
    fs::create_dir(&root).expect("root");
    let dest = Confined::open_root(&root).expect("confined root");
    let result = extract(Cursor::new(bytes), kind, &dest, "out", &options);
    let beside: Vec<_> = fs::read_dir(tmp.path()).expect("list").collect();
    assert_eq!(beside.len(), 1, "something was written beside the root");
    if result.is_err() {
        assert_eq!(
            fs::read_dir(&root).expect("list").count(),
            0,
            "a failed extraction left files"
        );
    }
}
