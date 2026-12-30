#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use gw_common::hash::{HashAlgorithm, Hasher};

use super::*;
use crate::files::transfer::{ContentStream, Fetched};

/// Content a fetch serves: the announced length and the pieces.
type Served = (Option<u64>, Vec<Vec<u8>>);

/// Records chunks sent and serves fixed content for fetches.
#[derive(Default)]
struct MemoryLink {
    chunks: Mutex<Vec<(Uuid, ChunkInfo, usize)>>,
    received: Mutex<Vec<u8>>,
    content: Mutex<Option<Served>>,
}

struct Pieces(Vec<Vec<u8>>);

impl ContentStream for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, TransferError>> {
        let piece = if self.0.is_empty() {
            None
        } else {
            Some(self.0.remove(0))
        };
        Box::pin(std::future::ready(Ok(piece)))
    }
}

impl TransferLink for MemoryLink {
    fn send_chunk(
        &self,
        id: Uuid,
        chunk: ChunkInfo,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<(), TransferError>> {
        self.chunks.lock().unwrap().push((id, chunk, bytes.len()));
        self.received.lock().unwrap().extend_from_slice(&bytes);
        Box::pin(std::future::ready(Ok(())))
    }

    fn fetch(&self, _id: Uuid) -> BoxFuture<'_, Result<Fetched, TransferError>> {
        let content = self.content.lock().unwrap().take();
        Box::pin(std::future::ready(match content {
            Some((length, pieces)) => {
                Ok((length, Box::new(Pieces(pieces)) as Box<dyn ContentStream>))
            }
            None => Err(TransferError("refused (410 Gone)".into())),
        }))
    }
}

#[derive(Default)]
struct Stub {
    cancel: CancellationToken,
    touches: AtomicU32,
    progress: Mutex<Vec<(String, Option<u8>)>>,
}

impl Activity for Stub {
    fn token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn touch(&self) {
        self.touches.fetch_add(1, Ordering::SeqCst);
    }

    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
    ) -> BoxFuture<'a, Result<(), CommandError>> {
        self.progress
            .lock()
            .unwrap()
            .push((phase.to_owned(), percent));
        Box::pin(std::future::ready(Ok(())))
    }
}

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Hasher::new(HashAlgorithm::Sha256);
    hasher.update(bytes);
    hasher.finalize().to_hex()
}

struct Fixture {
    dir: tempfile::TempDir,
    link: Arc<MemoryLink>,
    handlers: FileHandlers,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join("probe");
        fs::write(&probe, b"").unwrap();
        let owner = gw_common::fs_meta::owner(&fs::File::open(&probe).unwrap()).unwrap();
        fs::remove_file(&probe).unwrap();
        let link = Arc::new(MemoryLink::default());
        let handlers = FileHandlers::new(TrustedOwners::new(vec![owner]))
            .with_link(Arc::clone(&link) as Arc<dyn TransferLink>);
        Self {
            dir,
            link,
            handlers,
        }
    }

    fn root(&self) -> Arc<Confined> {
        Arc::new(open_root(self.dir.path()).unwrap())
    }

    fn serve(&self, length: Option<u64>, pieces: Vec<&[u8]>) {
        *self.link.content.lock().unwrap() =
            Some((length, pieces.into_iter().map(<[u8]>::to_vec).collect()));
    }
}

#[tokio::test]
async fn a_file_is_sent_in_ordered_chunks_with_its_size_and_time() {
    let fx = Fixture::new();
    let body: Vec<u8> = (0..(2 * MAX_TRANSFER_CHUNK_BYTES + 100))
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    fs::write(fx.dir.path().join("world.dat"), &body).unwrap();
    let stub = Stub::default();
    let id = Uuid::new_v4();
    let data = fx
        .handlers
        .send(&stub, fx.root(), "world.dat".into(), id, u64::MAX)
        .await
        .unwrap();
    let Some(ResultData::FileSent {
        size_bytes,
        modified_at,
    }) = data
    else {
        panic!("unexpected {data:?}");
    };
    assert_eq!(size_bytes, body.len() as u64);
    let chunks = fx.link.chunks.lock().unwrap().clone();
    let offsets: Vec<_> = chunks.iter().map(|(_, c, _)| c.offset).collect();
    let step = MAX_TRANSFER_CHUNK_BYTES as u64;
    assert_eq!(offsets, [0, step, 2 * step]);
    assert!(
        chunks
            .iter()
            .all(|(i, c, _)| *i == id && c.size == size_bytes)
    );
    assert!(chunks.iter().all(|(_, c, _)| c.modified_at == modified_at));
    assert_eq!(
        chunks.iter().map(|(_, c, _)| c.eof).collect::<Vec<_>>(),
        [false, false, true]
    );
    assert_eq!(*fx.link.received.lock().unwrap(), body);
    assert_eq!(stub.touches.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn an_empty_file_is_one_final_chunk() {
    let fx = Fixture::new();
    fs::write(fx.dir.path().join("empty.txt"), b"").unwrap();
    fx.handlers
        .send(
            &Stub::default(),
            fx.root(),
            "empty.txt".into(),
            Uuid::new_v4(),
            10,
        )
        .await
        .unwrap();
    let chunks = fx.link.chunks.lock().unwrap().clone();
    assert_eq!(chunks.len(), 1);
    assert!(chunks[0].1.eof);
    assert_eq!(chunks[0].2, 0);
}

#[tokio::test]
async fn untrusted_and_oversized_files_are_never_sent() {
    let fx = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret"), b"host secret").unwrap();
    fs::hard_link(outside.path().join("secret"), fx.dir.path().join("planted")).unwrap();
    fs::write(fx.dir.path().join("big"), vec![0u8; 64]).unwrap();
    let stub = Stub::default();
    let error = fx
        .handlers
        .send(&stub, fx.root(), "planted".into(), Uuid::new_v4(), u64::MAX)
        .await
        .unwrap_err();
    assert_eq!(error.code, "untrusted_file");
    let error = fx
        .handlers
        .send(&stub, fx.root(), "big".into(), Uuid::new_v4(), 63)
        .await
        .unwrap_err();
    assert_eq!(error.code, codes::FILE_TOO_LARGE);
    let error = fx
        .handlers
        .send(
            &stub,
            fx.root(),
            "../secret".into(),
            Uuid::new_v4(),
            u64::MAX,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalid_path");
    assert!(fx.link.chunks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fetched_content_is_written_and_reported() {
    let fx = Fixture::new();
    let body = b"motd=hello\nmax-players=8\n";
    fx.serve(Some(body.len() as u64), vec![&body[..10], &body[10..]]);
    let rule = WriteRule {
        expected_modified_at: None,
        overwrite: false,
    };
    let data = fx
        .handlers
        .receive(
            &Stub::default(),
            fx.root(),
            "server.properties".into(),
            Uuid::new_v4(),
            body.len() as u64,
            sha256(body),
            rule,
        )
        .await
        .unwrap();
    let Some(ResultData::FileWritten {
        size_bytes,
        modified_at,
    }) = data
    else {
        panic!("unexpected {data:?}");
    };
    assert_eq!(size_bytes, body.len() as u64);
    let root = fx.root();
    assert_eq!(
        modified_at,
        files::modified_at(&root, "server.properties").unwrap()
    );
    assert_eq!(
        fs::read(fx.dir.path().join("server.properties")).unwrap(),
        body
    );
}

#[tokio::test]
async fn stale_mismatched_or_refused_writes_leave_the_file_alone() {
    let fx = Fixture::new();
    let path = fx.dir.path().join("cfg.ini");
    fs::write(&path, b"a=1\n").unwrap();
    let now = files::modified_at(&fx.root(), "cfg.ini").unwrap();
    let new = b"a=2\n";
    let write = |rule: WriteRule, sha: String, size: u64| {
        let (handlers, root) = (fx.handlers.clone(), fx.root());
        async move {
            handlers
                .receive(
                    &Stub::default(),
                    root,
                    "cfg.ini".into(),
                    Uuid::new_v4(),
                    size,
                    sha,
                    rule,
                )
                .await
        }
    };
    let stale = WriteRule {
        expected_modified_at: Some(now - 5_000),
        overwrite: false,
    };
    fx.serve(Some(4), vec![new]);
    let error = write(stale, sha256(new), 4).await.unwrap_err();
    assert_eq!(error.code, codes::STALE_FILE);

    let current = WriteRule {
        expected_modified_at: Some(now),
        overwrite: false,
    };
    fx.serve(Some(4), vec![new]);
    let error = write(current, sha256(b"different"), 4).await.unwrap_err();
    assert_eq!(error.code, "hash_mismatch");

    fx.serve(Some(4), vec![b"a=2\nextra"]);
    let error = write(current, sha256(new), 4).await.unwrap_err();
    assert_eq!(error.code, codes::SIZE_MISMATCH);

    fx.serve(Some(5), vec![new]);
    let error = write(current, sha256(new), 4).await.unwrap_err();
    assert_eq!(error.code, codes::SIZE_MISMATCH);

    let error = write(current, sha256(new), 4).await.unwrap_err();
    assert_eq!(error.code, codes::TRANSFER_FAILED);
    assert_eq!(fs::read(&path).unwrap(), b"a=1\n");

    fx.serve(Some(4), vec![new]);
    write(current, sha256(new), 4).await.unwrap();
    assert_eq!(fs::read(&path).unwrap(), new);
    let names: Vec<_> = fs::read_dir(fx.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no temporary files left: {names:?}");
}

#[tokio::test]
async fn without_a_link_transfers_are_unavailable_and_cancel_is_honored() {
    let fx = Fixture::new();
    fs::write(fx.dir.path().join("a"), b"x").unwrap();
    let handlers = FileHandlers::new(TrustedOwners::default());
    let error = handlers
        .send(&Stub::default(), fx.root(), "a".into(), Uuid::new_v4(), 10)
        .await
        .unwrap_err();
    assert_eq!(error.code, codes::TRANSFER_UNAVAILABLE);

    let stub = Stub::default();
    stub.cancel.cancel();
    let error = fx
        .handlers
        .send(&stub, fx.root(), "a".into(), Uuid::new_v4(), 10)
        .await
        .unwrap_err();
    assert!(error.is_canceled());
}

#[tokio::test]
async fn an_uploaded_or_renamed_world_is_not_the_one_a_first_start_left_unfinished() {
    for upload in [true, false] {
        let fx = Fixture::new();
        let dir = fx.dir.path();
        fs::create_dir(dir.join(".gameweaver")).unwrap();
        fs::create_dir(dir.join("saves")).unwrap();
        let marker = dir.join(".gameweaver/first-start");
        fs::write(&marker, "saves/world.zip").unwrap();
        fs::write(dir.join("saves/mine.zip"), "world").unwrap();
        if upload {
            let body = b"world";
            for path in ["saves/other.zip", "saves/world.zip"] {
                assert!(marker.exists(), "{path}");
                fx.serve(Some(5), vec![body]);
                let rule = WriteRule {
                    expected_modified_at: None,
                    overwrite: false,
                };
                fx.handlers
                    .receive(
                        &Stub::default(),
                        fx.root(),
                        path.into(),
                        Uuid::new_v4(),
                        5,
                        sha256(body),
                        rule,
                    )
                    .await
                    .unwrap();
            }
        } else {
            files::rename(&fx.root(), "saves/mine.zip", "saves/world.zip").unwrap();
        }
        assert!(!marker.exists(), "upload: {upload}");
        assert_eq!(fs::read(dir.join("saves/world.zip")).unwrap(), b"world");
    }
}
