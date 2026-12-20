#![allow(clippy::unwrap_used, clippy::expect_used)]

use futures_util::StreamExt;

use super::*;

const S: &str = "0190a000-0000-7000-8000-000000000001";

fn transfers() -> Arc<FileTransfers> {
    Arc::new(FileTransfers::default())
}

fn chunk(offset: u64, size: u64, eof: bool) -> ChunkQuery {
    ChunkQuery {
        offset,
        size,
        modified_at: 1_700_000_000_000,
        eof,
    }
}

#[test]
fn a_token_is_used_once() {
    let t = transfers();
    let token = t.issue("u1", S, "a.txt", Direction::Download).unwrap();
    t.redeem(&token, "u1", S, "a.txt", Direction::Download)
        .unwrap();
    let again = t.redeem(&token, "u1", S, "a.txt", Direction::Download);
    assert!(matches!(
        again,
        Err(ApiError::Coded {
            code: "invalid_transfer_token",
            status: StatusCode::FORBIDDEN,
            ..
        })
    ));
}

#[test]
fn a_token_is_bound_to_account_server_path_and_direction_and_spent_by_a_wrong_use() {
    let t = transfers();
    let other = "0190a000-0000-7000-8000-000000000002";
    for (account, server, path, direction) in [
        ("u2", S, "a.txt", Direction::Download),
        ("u1", other, "a.txt", Direction::Download),
        ("u1", S, "b.txt", Direction::Download),
        ("u1", S, "a.txt", Direction::Upload),
    ] {
        let token = t.issue("u1", S, "a.txt", Direction::Download).unwrap();
        assert!(t.redeem(&token, account, server, path, direction).is_err());
        assert!(
            t.redeem(&token, "u1", S, "a.txt", Direction::Download)
                .is_err()
        );
    }
    assert!(
        t.redeem("not-a-token", "u1", S, "a.txt", Direction::Download)
            .is_err()
    );
    assert!(
        t.redeem(&"0".repeat(64), "u1", S, "a.txt", Direction::Download)
            .is_err()
    );
}

#[test]
fn a_token_expires_after_a_minute() {
    let t = transfers();
    let issued = Instant::now();
    let use_at = |token: &str, at| t.redeem_at(token, "u1", S, "a.txt", Direction::Upload, at);
    let token = t
        .issue_at("u1", S, "a.txt", Direction::Upload, issued)
        .unwrap();
    assert!(use_at(&token, issued + TOKEN_TTL).is_err());
    let token = t
        .issue_at("u1", S, "a.txt", Direction::Upload, issued)
        .unwrap();
    let just_in_time = issued + TOKEN_TTL.saturating_sub(Duration::from_secs(1));
    use_at(&token, just_in_time).unwrap();
}

#[test]
fn tokens_are_revoked_by_account_server_or_all() {
    let t = transfers();
    let first = t.issue("u1", S, "a", Direction::Download).unwrap();
    let second = t.issue("u2", S, "a", Direction::Download).unwrap();
    let other = "0190a000-0000-7000-8000-000000000002";
    let third = t.issue("u2", other, "a", Direction::Download).unwrap();
    t.revoke_account("u1");
    assert!(t.redeem(&first, "u1", S, "a", Direction::Download).is_err());
    t.revoke_server(S);
    assert!(
        t.redeem(&second, "u2", S, "a", Direction::Download)
            .is_err()
    );
    let fourth = t.issue("u3", S, "a", Direction::Download).unwrap();
    t.revoke_all();
    assert!(
        t.redeem(&third, "u2", other, "a", Direction::Download)
            .is_err()
    );
    assert!(
        t.redeem(&fourth, "u3", S, "a", Direction::Download)
            .is_err()
    );
    assert_eq!(t.token_count(), 0);
}

#[test]
fn an_account_cannot_hoard_tokens() {
    let t = transfers();
    for _ in 0..MAX_TOKENS_PER_ACCOUNT {
        t.issue("u1", S, "a", Direction::Download).unwrap();
    }
    assert!(t.issue("u1", S, "a", Direction::Download).is_err());
    t.issue("u2", S, "a", Direction::Download).unwrap();
}

#[tokio::test]
async fn chunks_stream_in_order_from_the_right_host_only() {
    let t = transfers();
    let mut reader = t.open_outbound("host-a", 100).unwrap();
    let id = reader.id();
    assert_eq!(
        t.accept_chunk(id, "host-b", chunk(0, 6, false), Bytes::from_static(b"abc"))
            .await,
        Err(ChunkRefusal::Unknown)
    );
    let first = t.accept_chunk(id, "host-a", chunk(0, 6, false), Bytes::from_static(b"abc"));
    first.await.unwrap();
    assert_eq!(
        reader.meta().await,
        Some(FileMeta {
            size: 6,
            modified_at: 1_700_000_000_000
        })
    );
    t.accept_chunk(id, "host-a", chunk(3, 6, true), Bytes::from_static(b"def"))
        .await
        .unwrap();
    assert!(!t.is_open(id));
    let body = reader.collect(100).await.unwrap();
    assert_eq!(body, b"abcdef");
}

#[tokio::test]
async fn a_chunk_that_breaks_the_transfer_aborts_it() {
    let t = transfers();
    let mut reader = t.open_outbound("h", 100).unwrap();
    let id = reader.id();
    t.accept_chunk(id, "h", chunk(0, 6, false), Bytes::from_static(b"abc"))
        .await
        .unwrap();
    assert_eq!(
        t.accept_chunk(id, "h", chunk(4, 6, true), Bytes::from_static(b"ef"))
            .await,
        Err(ChunkRefusal::OutOfOrder)
    );
    assert!(!t.is_open(id));
    assert_eq!(reader.next().await.unwrap().unwrap(), "abc");
    assert!(reader.next().await.unwrap().is_err());
    assert!(reader.next().await.is_none());

    let reader = t.open_outbound("h", 5).unwrap();
    assert_eq!(
        t.accept_chunk(
            reader.id(),
            "h",
            chunk(0, 6, true),
            Bytes::from_static(b"abcdef")
        )
        .await,
        Err(ChunkRefusal::TooLarge)
    );
    let reader = t.open_outbound("h", 50).unwrap();
    assert_eq!(
        t.accept_chunk(
            reader.id(),
            "h",
            chunk(0, 6, true),
            Bytes::from_static(b"abc")
        )
        .await,
        Err(ChunkRefusal::OutOfOrder),
        "eof before the announced size"
    );
}

#[tokio::test]
async fn a_dropped_reader_closes_the_transfer() {
    let t = transfers();
    let reader = t.open_outbound("h", 100).unwrap();
    let id = reader.id();
    drop(reader);
    assert_eq!(
        t.accept_chunk(id, "h", chunk(0, 3, true), Bytes::from_static(b"abc"))
            .await,
        Err(ChunkRefusal::Unknown)
    );
}

#[test]
fn staged_content_is_fetched_once_by_its_host() {
    let t = transfers();
    let guard = t
        .open_inbound("h", Staged::Memory(Bytes::from_static(b"x=1")))
        .unwrap();
    assert!(t.take_inbound(guard.id(), "other").is_none());
    assert_eq!(t.take_inbound(guard.id(), "h").unwrap().len(), 3);
    assert!(t.take_inbound(guard.id(), "h").is_none());
    let guard = t.open_inbound("h", Staged::Memory(Bytes::new())).unwrap();
    let id = guard.id();
    drop(guard);
    assert!(t.take_inbound(id, "h").is_none());
}

#[tokio::test]
async fn an_upload_is_staged_capped_hashed_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut staging = Staging::begin(dir.path(), 8).await.unwrap();
    staging.write(b"hello").await.unwrap();
    let staged = staging.finish().await.unwrap();
    assert_eq!(staged.size(), 5);
    assert_eq!(staged.sha256(), sha256_hex(b"hello"));
    let path = staged.path.clone();
    assert!(path.exists());
    drop(staged);
    assert!(!path.exists());

    let mut staging = Staging::begin(dir.path(), 4).await.unwrap();
    let error = staging.write(b"hello").await.unwrap_err();
    assert!(matches!(
        error,
        ApiError::Coded {
            code: "file_too_large",
            ..
        }
    ));
}

#[test]
fn request_paths_are_validated() {
    assert_eq!(check_path("", true).unwrap(), "");
    assert!(check_path("", false).is_err());
    for bad in [
        "../../etc/passwd",
        "/etc/passwd",
        "C:\\x",
        "a/../../b",
        "a\0b",
    ] {
        let error = check_path(bad, true).unwrap_err();
        assert!(
            matches!(
                error,
                ApiError::Coded {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_path",
                    ..
                }
            ),
            "{bad}"
        );
    }
}

#[test]
fn host_failures_map_to_api_errors() {
    let status = |code| match failure(code, String::new()) {
        ApiError::Coded { status, .. } => status,
        _ => unreachable!(),
    };
    assert_eq!(status("invalid_path"), StatusCode::BAD_REQUEST);
    assert_eq!(status("not_found"), StatusCode::NOT_FOUND);
    assert_eq!(status("stale_file"), StatusCode::CONFLICT);
    assert_eq!(status("untrusted_file"), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(status("file_too_large"), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(status("something_else"), StatusCode::BAD_GATEWAY);
}

#[test]
fn removing_a_server_revokes_only_its_tokens() {
    let t = transfers();
    let other = "0190a000-0000-7000-8000-000000000002";
    let removed = t.issue("u1", S, "a", Direction::Download).unwrap();
    let kept = t.issue("u1", other, "a", Direction::Download).unwrap();
    t.on_invalidation(&Invalidation::Server(S.to_owned()));
    assert!(
        t.redeem(&removed, "u1", S, "a", Direction::Download)
            .is_err()
    );
    t.redeem(&kept, "u1", other, "a", Direction::Download)
        .unwrap();
}
