//! Archive extraction against malicious archives built in the test: zip-slip, absolute and
//! reserved entry paths, symlink and hard-link entries, devices, bombs and limits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gw_common::archive::{
    ArchiveError, ArchiveKind, ExtractOptions, Limits, LinkPolicy, SpecialKind, extract,
    extract_hashed,
};
use gw_common::hash::{HashAlgorithm, digest_reader};
use gw_common::paths::{Confined, FsError, PathError};
use lzma_rust2::{XzOptions, XzWriter};
use zip::write::SimpleFileOptions;

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    parent: PathBuf,
}

impl Fixture {
    /// `<tmp>/root` is the confinement root; `<tmp>` must stay free of anything extracted.
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        Self {
            parent: tmp.path().to_path_buf(),
            _tmp: tmp,
            root,
        }
    }

    fn confined(&self) -> Confined {
        Confined::open_root(&self.root).unwrap()
    }

    /// After a failed extraction: no target, no staging directory, nothing outside the root.
    fn assert_nothing_extracted(&self) {
        let in_root: Vec<_> = fs::read_dir(&self.root).unwrap().collect();
        assert!(in_root.is_empty(), "root not empty: {in_root:?}");
        let beside: Vec<_> = fs::read_dir(&self.parent)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(beside, ["root"], "something escaped the root");
    }
}

fn run(fx: &Fixture, bytes: Vec<u8>, kind: ArchiveKind) -> Result<(), ArchiveError> {
    run_with(fx, bytes, kind, &ExtractOptions::default()).map(|_| ())
}

fn run_with(
    fx: &Fixture,
    bytes: Vec<u8>,
    kind: ArchiveKind,
    options: &ExtractOptions,
) -> Result<gw_common::archive::ExtractReport, ArchiveError> {
    extract(Cursor::new(bytes), kind, &fx.confined(), "out", options)
}

// ---------------------------------------------------------------------------------------------
// Builders

enum Item<'a> {
    File(&'a str, &'a [u8]),
    Dir(&'a str),
    Symlink(&'a str, &'a str),
}

fn zip_of(items: &[Item<'_>], mode: Option<u32>) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let mut opts =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    if let Some(mode) = mode {
        opts = opts.unix_permissions(mode);
    }
    for item in items {
        match item {
            Item::File(name, data) => {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            Item::Dir(name) => w.add_directory(*name, opts).unwrap(),
            Item::Symlink(name, target) => w.add_symlink(*name, *target, opts).unwrap(),
        }
    }
    w.finish().unwrap().into_inner()
}

/// A tar header with a raw (unchecked) name, as a hostile archiver would write it.
fn raw_header(name: &[u8], kind: tar::EntryType, size: u64, mode: u32) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.as_old_mut().name[..name.len()].copy_from_slice(name);
    h.set_entry_type(kind);
    h.set_size(size);
    h.set_mode(mode);
    h
}

fn tar_of(entries: &[(tar::Header, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (header, data) in entries {
        let mut header = header.clone();
        header.set_cksum();
        b.append(&header, *data).unwrap();
    }
    b.into_inner().unwrap()
}

fn tar_link(name: &[u8], target: &[u8], kind: tar::EntryType) -> tar::Header {
    let mut h = raw_header(name, kind, 0, 0o777);
    h.as_old_mut().linkname[..target.len()].copy_from_slice(target);
    h
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

fn xz_with(bytes: &[u8], options: XzOptions) -> Vec<u8> {
    let mut xz = XzWriter::new(Vec::new(), options).unwrap();
    xz.write_all(bytes).unwrap();
    xz.finish().unwrap()
}

fn xz(bytes: &[u8]) -> Vec<u8> {
    xz_with(bytes, XzOptions::with_preset(1))
}

fn read(root: &Path, rel: &str) -> Vec<u8> {
    fs::read(root.join(rel)).unwrap()
}

// ---------------------------------------------------------------------------------------------
// Happy paths

#[test]
fn extracts_zip_tar_and_tar_gz_into_the_target() {
    let zip = zip_of(
        &[
            Item::Dir("bin/"),
            Item::File("bin/server", b"elf"),
            Item::File("cfg/a.ini", b"x=1"),
        ],
        None,
    );
    let tar = tar_of(&[
        (raw_header(b"./", tar::EntryType::Directory, 0, 0o755), b""),
        (
            raw_header(b"./bin/", tar::EntryType::Directory, 0, 0o755),
            b"",
        ),
        (
            raw_header(b"./bin/server", tar::EntryType::Regular, 3, 0o755),
            b"elf",
        ),
        (
            raw_header(b"cfg/a.ini", tar::EntryType::Regular, 3, 0o644),
            b"x=1",
        ),
    ]);
    for (bytes, kind) in [
        (zip, ArchiveKind::Zip),
        (tar.clone(), ArchiveKind::Tar),
        (gzip(&tar), ArchiveKind::TarGz),
        (xz(&tar), ArchiveKind::TarXz),
    ] {
        assert_eq!(ArchiveKind::detect(&bytes), Some(kind));
        let fx = Fixture::new();
        let report = run_with(&fx, bytes, kind, &ExtractOptions::default()).unwrap();
        assert_eq!(report.files, 2, "{kind:?}");
        assert_eq!(read(&fx.root, "out/bin/server"), b"elf");
        assert_eq!(read(&fx.root, "out/cfg/a.ini"), b"x=1");
        let names: Vec<_> = fs::read_dir(&fx.root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["out"], "staging dir renamed, nothing else left");
    }
}

#[test]
fn the_hashes_are_those_of_the_written_files() {
    let options = ExtractOptions {
        strip_components: 1,
        ..ExtractOptions::default()
    };
    let large = vec![7_u8; 200 * 1024];
    let zip = zip_of(
        &[
            Item::Dir("top/empty/"),
            Item::File("top/a", b"abc"),
            Item::File("top/dir/large", &large),
        ],
        None,
    );
    let fx = Fixture::new();
    let (report, hashes) = extract_hashed(
        Cursor::new(zip),
        ArchiveKind::Zip,
        &fx.confined(),
        "out",
        &options,
    )
    .unwrap();
    assert_eq!((report.files, hashes.len()), (2, 2));
    for (path, hash) in hashes {
        let written = read(&fx.root, &format!("out/{path}"));
        let expected = digest_reader(&written[..], HashAlgorithm::Sha256).unwrap();
        assert_eq!(hash, expected, "{path}");
    }
}

#[test]
fn strip_components_drops_the_wrapper_dir() {
    let fx = Fixture::new();
    let zip = zip_of(&[Item::File("server-1.2/run.sh", b"#!")], None);
    let options = ExtractOptions {
        strip_components: 1,
        ..ExtractOptions::default()
    };
    run_with(&fx, zip, ArchiveKind::Zip, &options).unwrap();
    assert_eq!(read(&fx.root, "out/run.sh"), b"#!");
}

#[cfg(unix)]
#[test]
fn set_id_and_sticky_bits_are_dropped() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    let fx = Fixture::new();
    let tar = tar_of(&[(
        raw_header(b"suid", tar::EntryType::Regular, 1, 0o7755),
        b"x",
    )]);
    run(&fx, tar, ArchiveKind::Tar).unwrap();
    assert_eq!(mode(&fx.root.join("out/suid")), 0o755);
    let fx = Fixture::new();
    run(
        &fx,
        zip_of(&[Item::File("suid", b"x")], Some(0o4755)),
        ArchiveKind::Zip,
    )
    .unwrap();
    assert_eq!(mode(&fx.root.join("out/suid")), 0o755);
}

// ---------------------------------------------------------------------------------------------
// Hostile paths

#[test]
fn zip_slip_is_rejected() {
    for name in ["../../evil", "a/../../evil", "..\\..\\evil"] {
        let fx = Fixture::new();
        let err = run(
            &fx,
            zip_of(&[Item::File(name, b"pwn")], None),
            ArchiveKind::Zip,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ArchiveError::InvalidPath {
                    source: PathError::ParentComponent,
                    ..
                }
            ),
            "{name}: {err:?}"
        );
        assert_eq!(err.code(), "archive_invalid_path");
        fx.assert_nothing_extracted();
    }
    let fx = Fixture::new();
    let tar = tar_of(&[(
        raw_header(b"../../evil", tar::EntryType::Regular, 3, 0o644),
        b"pwn",
    )]);
    assert!(run(&fx, tar, ArchiveKind::Tar).is_err());
    fx.assert_nothing_extracted();
}

#[test]
fn absolute_entries_are_rejected() {
    for name in ["/etc/passwd", "C:/Windows/evil.dll", "\\\\server\\share\\x"] {
        let fx = Fixture::new();
        let err = run(
            &fx,
            zip_of(&[Item::File(name, b"pwn")], None),
            ArchiveKind::Zip,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ArchiveError::InvalidPath {
                    source: PathError::NotRelative,
                    ..
                }
            ),
            "{name}: {err:?}"
        );
        fx.assert_nothing_extracted();
    }
    let fx = Fixture::new();
    let tar = tar_of(&[(
        raw_header(b"/etc/passwd", tar::EntryType::Regular, 3, 0o644),
        b"pwn",
    )]);
    let err = run(&fx, tar, ArchiveKind::Tar).unwrap_err();
    assert!(matches!(err, ArchiveError::InvalidPath { .. }), "{err:?}");
    fx.assert_nothing_extracted();
}

#[test]
fn reserved_names_and_streams_are_rejected_on_every_os() {
    for name in ["CON", "dir/nul.txt", "COM1.log", "file.txt:hidden", "name."] {
        let fx = Fixture::new();
        let err = run(
            &fx,
            zip_of(&[Item::File(name, b"x")], None),
            ArchiveKind::Zip,
        )
        .unwrap_err();
        assert!(
            matches!(err, ArchiveError::InvalidPath { .. }),
            "{name}: {err:?}"
        );
        fx.assert_nothing_extracted();
    }
}

fn assert_nul_refused(fx: &Fixture, bytes: Vec<u8>, what: &str) {
    let err = run(fx, bytes, ArchiveKind::Tar).unwrap_err();
    assert!(
        matches!(
            err,
            ArchiveError::InvalidPath {
                source: PathError::ForbiddenChar('\0'),
                ..
            }
        ),
        "{what}: {err:?}"
    );
    assert_eq!(err.code(), "archive_invalid_path");
    fx.assert_nothing_extracted();
}

#[test]
fn tar_names_with_bytes_after_a_nul_are_rejected() {
    // A NUL ends a tar name field, so each of these would otherwise extract under the part
    // before it (`/`, an empty name, `a`, ...) while the field holds a different name. A
    // trailing NUL is padding, not a hidden byte.
    let names: [&[u8]; 6] = [
        b"/\0/",
        b"\0/b",
        b"a\0b",
        b"a/\0/b",
        b"a\0../../evil",
        b"ok\0\0\0\0x",
    ];
    for name in names {
        for kind in [tar::EntryType::Regular, tar::EntryType::Directory] {
            let fx = Fixture::new();
            let data: &[u8] = if kind == tar::EntryType::Regular {
                b"x"
            } else {
                b""
            };
            let tar = tar_of(&[(raw_header(name, kind, data.len() as u64, 0o644), data)]);
            assert_nul_refused(&fx, tar, &format!("{name:?} {kind:?}"));
        }
    }
    // The ustar prefix field is NUL-terminated the same way.
    let fx = Fixture::new();
    let mut header = tar::Header::new_ustar();
    header.as_old_mut().name[..4].copy_from_slice(b"file");
    header.as_ustar_mut().unwrap().prefix[..8].copy_from_slice(b"dir\0evil");
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(1);
    header.set_mode(0o644);
    assert_nul_refused(&fx, tar_of(&[(header, b"x")]), "ustar prefix");
}

#[test]
fn tar_long_names_with_a_nul_are_rejected() {
    // GNU long name: the tar crate drops one trailing NUL; any other NUL stays in the name.
    let fx = Fixture::new();
    let long = b"a\0b\0";
    let tar = tar_of(&[
        (
            raw_header(
                b"././@LongLink",
                tar::EntryType::GNULongName,
                long.len() as u64,
                0o644,
            ),
            &long[..],
        ),
        (raw_header(b"x", tar::EntryType::Regular, 1, 0o644), b"x"),
    ]);
    assert_nul_refused(&fx, tar, "GNU long name");
    // PAX `path` record.
    let fx = Fixture::new();
    let record = b"12 path=a\0b\n";
    let tar = tar_of(&[
        (
            raw_header(b"pax", tar::EntryType::XHeader, record.len() as u64, 0o644),
            &record[..],
        ),
        (raw_header(b"x", tar::EntryType::Regular, 1, 0o644), b"x"),
    ]);
    assert_nul_refused(&fx, tar, "PAX path");
}

#[test]
fn tar_root_and_empty_names_are_ignored_or_refused() {
    // An all-NUL name is empty: refused, not ignored.
    let fx = Fixture::new();
    let tar = tar_of(&[(raw_header(b"\0", tar::EntryType::Regular, 1, 0o644), b"x")]);
    let err = run(&fx, tar, ArchiveKind::Tar).unwrap_err();
    assert!(
        matches!(
            err,
            ArchiveError::InvalidPath {
                source: PathError::Empty,
                ..
            }
        ),
        "{err:?}"
    );
    fx.assert_nothing_extracted();
    // Names that are only slashes name the archive root and are left out; `a/` is a directory.
    let fx = Fixture::new();
    let tar = tar_of(&[
        (raw_header(b"/", tar::EntryType::Regular, 0, 0o644), b""),
        (raw_header(b"//", tar::EntryType::Directory, 0, 0o755), b""),
        (raw_header(b"a/", tar::EntryType::Directory, 0, 0o755), b""),
        (raw_header(b"a/f", tar::EntryType::Regular, 1, 0o644), b"x"),
    ]);
    let report = run_with(&fx, tar, ArchiveKind::Tar, &ExtractOptions::default()).unwrap();
    assert_eq!((report.files, report.dirs), (1, 1));
    assert_eq!(read(&fx.root, "out/a/f"), b"x");
    let names: Vec<_> = fs::read_dir(fx.root.join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["a"]);
}

// ---------------------------------------------------------------------------------------------
// Links and special entries

#[test]
fn symlink_to_etc_is_rejected() {
    let fx = Fixture::new();
    let zip = zip_of(&[Item::Symlink("etc", "/etc")], None);
    let err = run(&fx, zip, ArchiveKind::Zip).unwrap_err();
    assert!(
        matches!(
            err,
            ArchiveError::Refused {
                kind: SpecialKind::Symlink,
                ..
            }
        ),
        "{err:?}"
    );
    fx.assert_nothing_extracted();

    let fx = Fixture::new();
    let tar = tar_of(&[
        (tar_link(b"etc", b"/etc", tar::EntryType::Symlink), b""),
        (
            raw_header(b"etc/passwd", tar::EntryType::Regular, 3, 0o644),
            b"pwn",
        ),
    ]);
    let err = run(&fx, tar, ArchiveKind::Tar).unwrap_err();
    assert!(
        matches!(
            err,
            ArchiveError::Refused {
                kind: SpecialKind::Symlink,
                ..
            }
        ),
        "{err:?}"
    );
    fx.assert_nothing_extracted();
}

#[test]
fn skipped_links_are_reported_and_never_created() {
    let fx = Fixture::new();
    let tar = tar_of(&[
        (tar_link(b"etc", b"/etc", tar::EntryType::Symlink), b""),
        (tar_link(b"hard", b"/etc/shadow", tar::EntryType::Link), b""),
        (raw_header(b"fifo", tar::EntryType::Fifo, 0, 0o644), b""),
        (
            raw_header(b"ok.txt", tar::EntryType::Regular, 2, 0o644),
            b"ok",
        ),
    ]);
    let options = ExtractOptions {
        links: LinkPolicy::Skip,
        ..ExtractOptions::default()
    };
    let report = run_with(&fx, tar, ArchiveKind::Tar, &options).unwrap();
    let kinds: Vec<_> = report.skipped.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        [
            SpecialKind::Symlink,
            SpecialKind::HardLink,
            SpecialKind::Special
        ]
    );
    let names: Vec<_> = fs::read_dir(fx.root.join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["ok.txt"]);
}

#[test]
fn hard_link_and_device_entries_are_rejected() {
    for (header, kind) in [
        (
            tar_link(b"shadow", b"/etc/shadow", tar::EntryType::Link),
            SpecialKind::HardLink,
        ),
        (
            raw_header(b"dev", tar::EntryType::Char, 0, 0o644),
            SpecialKind::Special,
        ),
        (
            raw_header(b"blk", tar::EntryType::Block, 0, 0o644),
            SpecialKind::Special,
        ),
        (
            raw_header(b"fifo", tar::EntryType::Fifo, 0, 0o644),
            SpecialKind::Special,
        ),
    ] {
        let fx = Fixture::new();
        let err = run(&fx, tar_of(&[(header, b"")]), ArchiveKind::Tar).unwrap_err();
        assert!(
            matches!(err, ArchiveError::Refused { kind: k, .. } if k == kind),
            "{err:?}"
        );
        fx.assert_nothing_extracted();
    }
}

#[test]
fn file_times_are_kept_only_when_asked_for_and_only_when_they_are_past() {
    let past = 1_500_000_000;
    let far = u64::MAX;
    let file = |name: &[u8], time: u64| {
        let mut header = raw_header(name, tar::EntryType::Regular, 1, 0o644);
        header.set_mtime(time);
        header
    };
    let mut dir = raw_header(b"saves/", tar::EntryType::Directory, 0, 0o755);
    dir.set_mtime(past);
    let mut broken = file(b"saves/broken", past);
    broken.as_old_mut().mtime = *b"not a number";
    let tar = tar_of(&[
        (dir, b""),
        (file(b"saves/past", past), b"x"),
        (file(b"saves/none", 0), b"x"),
        (file(b"saves/later", 32_503_680_000), b"x"),
        (file(b"saves/far", far), b"x"),
        (broken, b"x"),
    ]);
    let keep = ExtractOptions {
        keep_times: true,
        ..ExtractOptions::default()
    };
    for (options, kept) in [(keep, true), (ExtractOptions::default(), false)] {
        let fx = Fixture::new();
        // File systems store times less precisely than the clock.
        let before = SystemTime::now() - Duration::from_secs(2);
        run_with(&fx, tar.clone(), ArchiveKind::Tar, &options).unwrap();
        let after = SystemTime::now() + Duration::from_secs(2);
        let time = |path: &str| {
            let meta = fs::metadata(fx.root.join("out").join(path)).unwrap();
            meta.modified().unwrap()
        };
        for path in [
            "saves",
            "saves/none",
            "saves/later",
            "saves/far",
            "saves/broken",
        ] {
            assert!((before..after).contains(&time(path)), "{path}");
        }
        let stored = SystemTime::UNIX_EPOCH + Duration::from_secs(past);
        assert_eq!(time("saves/past") == stored, kept);
    }
}

// ---------------------------------------------------------------------------------------------
// Bombs and limits

#[test]
fn zip_bomb_hits_the_ratio_cap() {
    let fx = Fixture::new();
    let zeros = vec![0u8; 8 * 1024 * 1024];
    let bomb = zip_of(&[Item::File("bomb.bin", &zeros)], None);
    assert!(
        bomb.len() < 64 * 1024,
        "fixture compresses well: {}",
        bomb.len()
    );
    let err = run(&fx, bomb, ArchiveKind::Zip).unwrap_err();
    assert!(matches!(err, ArchiveError::Ratio(200)), "{err:?}");
    assert_eq!(err.code(), "archive_ratio");
    fx.assert_nothing_extracted();
}

#[test]
fn tar_gz_bomb_hits_the_ratio_cap() {
    let fx = Fixture::new();
    let zeros = vec![0u8; 8 * 1024 * 1024];
    let tar = tar_of(&[(
        raw_header(
            b"bomb.bin",
            tar::EntryType::Regular,
            zeros.len() as u64,
            0o644,
        ),
        &zeros,
    )]);
    let err = run(&fx, gzip(&tar), ArchiveKind::TarGz).unwrap_err();
    assert!(matches!(err, ArchiveError::Ratio(200)), "{err:?}");
    fx.assert_nothing_extracted();
}

#[test]
fn tar_xz_follows_the_rules_of_tar_gz() {
    let file = |name: &[u8], data: &[u8]| {
        raw_header(name, tar::EntryType::Regular, data.len() as u64, 0o755)
    };
    let refused = |tar: &[u8], options: &ExtractOptions| {
        let fx = Fixture::new();
        let err = run_with(&fx, xz(tar), ArchiveKind::TarXz, options).unwrap_err();
        fx.assert_nothing_extracted();
        err.code()
    };
    let default = ExtractOptions::default();
    let limits = |f: fn(&mut Limits)| {
        let mut options = ExtractOptions::default();
        f(&mut options.limits);
        options
    };
    let zeros = vec![0u8; 8 * 1024 * 1024];
    let two = tar_of(&[(file(b"a", b"xy"), b"xy"), (file(b"b", b"xy"), b"xy")]);
    for (tar, options, code) in [
        (
            tar_of(&[(file(b"../../evil", b"x"), b"x")]),
            &default,
            "archive_invalid_path",
        ),
        (
            tar_of(&[(tar_link(b"l", b"/etc", tar::EntryType::Symlink), b"")]),
            &default,
            "archive_link_or_special",
        ),
        (
            tar_of(&[(tar_link(b"l", b"/etc/shadow", tar::EntryType::Link), b"")]),
            &default,
            "archive_link_or_special",
        ),
        (
            tar_of(&[(file(b"bomb", &zeros), &zeros)]),
            &default,
            "archive_ratio",
        ),
        (
            two.clone(),
            &limits(|l| l.max_entries = 1),
            "archive_too_many_entries",
        ),
        (
            two.clone(),
            &limits(|l| l.max_file_bytes = 1),
            "archive_file_too_large",
        ),
        (two, &limits(|l| l.max_total_bytes = 3), "archive_too_large"),
    ] {
        assert_eq!(refused(&tar, options), code);
    }
}

#[test]
fn an_xz_archive_that_wants_much_memory_is_refused() {
    let data = b"x";
    let tar = tar_of(&[(raw_header(b"a", tar::EntryType::Regular, 1, 0o644), data)]);
    let with_dictionary = |mib: u32| {
        let mut options = XzOptions::with_preset(1);
        options.lzma_options.dict_size = mib << 20;
        xz_with(&tar, options)
    };
    let fx = Fixture::new();
    run(&fx, with_dictionary(64), ArchiveKind::TarXz).unwrap();
    assert_eq!(read(&fx.root, "out/a"), data);
    let fx = Fixture::new();
    let err = run(&fx, with_dictionary(96), ArchiveKind::TarXz).unwrap_err();
    assert!(
        matches!(&err, ArchiveError::Format(why) if why.contains("memory")),
        "{err:?}"
    );
    fx.assert_nothing_extracted();
}

#[test]
fn a_damaged_or_cut_off_xz_archive_leaves_nothing() {
    let noise: Vec<u8> = (0..200_000u32)
        .map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes()[2])
        .collect();
    let header = raw_header(b"a", tar::EntryType::Regular, noise.len() as u64, 0o644);
    let whole = xz(&tar_of(&[(header, &noise)]));
    for len in [6, 12, 13, 40, whole.len() / 2] {
        let fx = Fixture::new();
        assert!(run(&fx, whole[..len].to_vec(), ArchiveKind::TarXz).is_err());
        fx.assert_nothing_extracted();
    }
    let mut damaged = whole;
    let middle = damaged.len() / 2;
    damaged[middle] ^= 0xff;
    let fx = Fixture::new();
    assert!(run(&fx, damaged, ArchiveKind::TarXz).is_err());
    fx.assert_nothing_extracted();
}

#[test]
fn small_compressible_files_are_below_the_ratio_floor() {
    let fx = Fixture::new();
    let text = vec![b' '; 512 * 1024];
    run(
        &fx,
        zip_of(&[Item::File("spaces.txt", &text)], None),
        ArchiveKind::Zip,
    )
    .unwrap();
    assert_eq!(read(&fx.root, "out/spaces.txt").len(), text.len());
}

#[test]
fn entry_count_file_size_and_total_caps_apply() {
    let many: Vec<_> = (0..5).map(|i| format!("f{i}")).collect();
    let items: Vec<_> = many.iter().map(|n| Item::File(n, b"x")).collect();
    let limits = |f: fn(&mut Limits)| {
        let mut options = ExtractOptions::default();
        f(&mut options.limits);
        options
    };

    let fx = Fixture::new();
    let err = run_with(
        &fx,
        zip_of(&items, None),
        ArchiveKind::Zip,
        &limits(|l| l.max_entries = 4),
    )
    .unwrap_err();
    assert!(matches!(err, ArchiveError::TooManyEntries(4)), "{err:?}");
    fx.assert_nothing_extracted();

    let fx = Fixture::new();
    let err = run_with(
        &fx,
        zip_of(&[Item::File("big", &[1u8; 100])], None),
        ArchiveKind::Zip,
        &limits(|l| l.max_file_bytes = 99),
    )
    .unwrap_err();
    assert!(
        matches!(err, ArchiveError::FileTooLarge { limit: 99, .. }),
        "{err:?}"
    );
    fx.assert_nothing_extracted();

    let fx = Fixture::new();
    let err = run_with(
        &fx,
        zip_of(&items, None),
        ArchiveKind::Zip,
        &limits(|l| l.max_total_bytes = 4),
    )
    .unwrap_err();
    assert!(matches!(err, ArchiveError::TooLarge(4)), "{err:?}");
    fx.assert_nothing_extracted();
}

#[test]
fn duplicate_entries_and_existing_targets_are_rejected() {
    let fx = Fixture::new();
    let tar = tar_of(&[
        (
            raw_header(b"a.txt", tar::EntryType::Regular, 1, 0o644),
            b"1",
        ),
        (
            raw_header(b"a.txt", tar::EntryType::Regular, 1, 0o644),
            b"2",
        ),
    ]);
    let err = run(&fx, tar, ArchiveKind::Tar).unwrap_err();
    assert!(
        matches!(err, ArchiveError::Duplicate(ref p) if p == "a.txt"),
        "{err:?}"
    );
    fx.assert_nothing_extracted();

    let fx = Fixture::new();
    fs::create_dir(fx.root.join("out")).unwrap();
    fs::write(fx.root.join("out").join("keep.txt"), b"keep").unwrap();
    let err = run(
        &fx,
        zip_of(&[Item::File("x", b"x")], None),
        ArchiveKind::Zip,
    )
    .unwrap_err();
    assert!(
        matches!(err, ArchiveError::Fs(FsError::Exists { .. })),
        "{err:?}"
    );
    assert_eq!(read(&fx.root, "out/keep.txt"), b"keep");
}

#[test]
fn garbage_is_a_format_error() {
    let fx = Fixture::new();
    let err = run(
        &fx,
        b"PK\x03\x04 not really a zip".to_vec(),
        ArchiveKind::Zip,
    )
    .unwrap_err();
    assert!(matches!(err, ArchiveError::Format(_)), "{err:?}");
    fx.assert_nothing_extracted();
    assert_eq!(ArchiveKind::detect(b"plain text"), None);
}
