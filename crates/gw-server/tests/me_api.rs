//! The account's own preferences, avatar and sessions: validation, the upload limit, image
//! re-encoding, caching headers and the allow, deny and not-found rows of every route.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;
#[path = "support/woven.rs"]
mod woven_support;

use std::io::Cursor;

use auth_support::Call;
use authz::Relation::Own;
use authz::{Who::*, World, authz_cases, case};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use harness::with_each_backend;
use image::{DynamicImage, ImageFormat, RgbaImage};
use serde_json::{Value, json};
use tower::ServiceExt;
use woven_support::rig;

const BOUNDARY: &str = "gw-test-boundary";
const PREFS: &str = "/api/v1/me/preferences";
const PROFILE: &str = "/api/v1/me/profile";
const AVATAR: &str = "/api/v1/me/avatar";
const SESSIONS: &str = "/api/v1/me/sessions";

fn theme(primary: &str) -> Value {
    json!({
        "name": "Mine", "primary": primary, "secondary": "#112233", "tertiary": "#112233",
        "surface": "#112233", "background": "#112233", "title_bar": "#112233",
        "nav_bar": "#112233", "success": "#112233", "error": "#112233", "info": "#112233",
        "warning": "#112233"
    })
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn noise_png(side: u32) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    let image = RgbaImage::from_fn(side, side, |_, _| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [a, b, c, _] = state.to_be_bytes();
        image::Rgba([a, b, c, 255])
    });
    encode(&DynamicImage::ImageRgba8(image), ImageFormat::Png)
}

fn multipart(filename: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn send(
    world: &World,
    cookie: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut call = Call::new(method, path).ip(91).cookie(cookie);
    if let Some(body) = body {
        call = call.json(body);
    }
    let reply = world.app.send(call.build()).await;
    (reply.status, reply.body)
}

async fn upload(world: &World, cookie: &str, filename: &str, bytes: &[u8]) -> (StatusCode, Value) {
    let (mut parts, _) = Call::new(Method::PUT, AVATAR)
        .ip(92)
        .cookie(cookie)
        .build()
        .into_parts();
    parts.headers.insert(
        header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={BOUNDARY}")
            .parse()
            .unwrap(),
    );
    let reply = world
        .app
        .send(Request::from_parts(
            parts,
            Body::from(multipart(filename, bytes)),
        ))
        .await;
    (reply.status, reply.body)
}

async fn fetch_avatar(
    world: &World,
    cookie: &str,
    user: &str,
    extra: Option<(&str, &str)>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let call = Call::get(&format!("/api/v1/users/{user}/avatar"))
        .ip(93)
        .cookie(cookie);
    let (mut parts, _) = call.build().into_parts();
    if let Some((name, value)) = extra {
        parts.headers.insert(
            header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    let response = world
        .app
        .router()
        .oneshot(Request::from_parts(parts, Body::empty()))
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_allows_accounts_and_refuses_everyone_else() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (ok, none, unauth) = (StatusCode::OK, StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED);
        let mut cases = Vec::new();
        for who in [Admin, Operator, Owner, Unrelated] {
            cases.push(case(Method::GET, PREFS, who, Own, ok));
            cases.push(
                case(Method::PATCH, PREFS, who, Own, ok).with_body(|_| json!({ "motion": "full" })),
            );
            cases.push(case(Method::GET, SESSIONS, who, Own, ok));
            cases.push(
                case(Method::PATCH, PROFILE, who, Own, ok)
                    .with_body(|_| json!({ "display_name": "Renamed" })),
            );
            // The harness sends JSON, so a signed-in caller gets past the gate and is told the
            // body must be multipart; the upload itself is covered by the avatar tests.
            cases.push(
                case(Method::PUT, AVATAR, who, Own, StatusCode::BAD_REQUEST)
                    .with_body(|_| json!({})),
            );
            cases.push(case(Method::DELETE, AVATAR, who, Own, StatusCode::NO_CONTENT));
            cases.push(case(Method::GET, "/api/v1/users/{user}/avatar", who, Own, none));
            cases.push(case(
                Method::DELETE,
                "/api/v1/me/sessions/0000000000000000000000000000000000000000000000000000000000000000",
                who,
                Own,
                none,
            ));
        }
        for who in [Anonymous, Disabled, Woven] {
            cases.push(case(Method::GET, PREFS, who, Own, unauth));
            cases.push(case(Method::PATCH, PREFS, who, Own, unauth).with_body(|_| json!({})));
            cases.push(case(Method::GET, SESSIONS, who, Own, unauth));
            cases.push(
                case(Method::PATCH, PROFILE, who, Own, unauth)
                    .with_body(|_| json!({ "display_name": "Renamed" })),
            );
            cases.push(case(Method::PUT, AVATAR, who, Own, unauth).with_body(|_| json!({})));
            cases.push(case(Method::DELETE, AVATAR, who, Own, unauth));
            cases.push(case(Method::GET, "/api/v1/users/{user}/avatar", who, Own, unauth));
            cases.push(case(
                Method::DELETE,
                "/api/v1/me/sessions/00",
                who,
                Own,
                unauth,
            ));
        }
        authz_cases(&world, &cases).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn preferences_round_trip_and_reject_unsafe_values() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let cookie = world.session_for(Owner).await.unwrap();

        let (status, body) = send(&world, &cookie, Method::GET, PREFS, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["theme"], Value::Null);
        assert_eq!(body["custom_themes"].as_array().unwrap().len(), 3);
        assert_eq!(body["avatar_etag"], Value::Null);

        let patch = json!({
            "theme": "custom-1", "gamer_mode": true, "motion": "reduced",
            "density": "compact", "timezone": "Europe/Berlin",
            "custom_themes": [theme("#AABBCC"), null, null]
        });
        let (status, saved) = send(&world, &cookie, Method::PATCH, PREFS, Some(patch)).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let (_, again) = send(&world, &cookie, Method::GET, PREFS, None).await;
        assert_eq!(saved, again);
        assert_eq!(again["custom_themes"][0]["primary"], "#aabbcc");
        assert_eq!(again["timezone"], "Europe/Berlin");

        // A patch changes only what it names, and null clears the theme.
        let (_, cleared) = send(
            &world,
            &cookie,
            Method::PATCH,
            PREFS,
            Some(json!({ "theme": null })),
        )
        .await;
        assert_eq!(cleared["theme"], Value::Null);
        assert_eq!(cleared["motion"], "reduced");

        for bad in [
            json!({ "custom_themes": [theme("red;}"), null, null] }),
            json!({ "custom_themes": [theme("#12345"), null, null] }),
            json!({ "custom_themes": [null] }),
            json!({ "theme": "neon" }),
            json!({ "timezone": "../../etc/passwd" }),
            json!({ "unknown": 1 }),
        ] {
            let (status, body) =
                send(&world, &cookie, Method::PATCH, PREFS, Some(bad.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {body}");
        }
        let (_, kept) = send(&world, &cookie, Method::GET, PREFS, None).await;
        assert_eq!(kept["custom_themes"][0]["primary"], "#aabbcc");

        // Preferences belong to the account that saved them.
        let other = world.session_for(Unrelated).await.unwrap();
        let (_, theirs) = send(&world, &other, Method::GET, PREFS, None).await;
        assert_eq!(theirs["motion"], "system");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn avatars_are_reencoded_limited_and_served_safely() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let cookie = world.session_for(Owner).await.unwrap();
        let admin = world.session_for(Admin).await.unwrap();
        let owner_id = world.owner.0.id.clone();

        // A large JPEG with EXIF becomes a small PNG without it.
        let photo = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            700,
            500,
            image::Rgb([9, 99, 199]),
        ));
        let mut jpeg = encode(&photo, ImageFormat::Jpeg);
        let payload = b"Exif\0\0GWEXIF-gps-secret";
        let mut exif = vec![0xFF, 0xE1];
        exif.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        exif.extend_from_slice(payload);
        jpeg.splice(2..2, exif);
        let (status, prefs) = upload(&world, &cookie, "me.jpg", &jpeg).await;
        assert_eq!(status, StatusCode::OK, "{prefs}");
        let etag = prefs["avatar_etag"].as_str().unwrap().to_owned();

        let (status, headers, bytes) = fetch_avatar(&world, &admin, &owner_id, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/png");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers[header::ETAG].to_str().unwrap(), etag);
        assert!(
            headers[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("max-age=31536000")
        );
        assert!(!bytes.windows(6).any(|w| w == b"GWEXIF"));
        let stored = image::load_from_memory(&bytes).unwrap();
        assert_eq!((stored.width(), stored.height()), (256, 183));

        let (status, _, empty) =
            fetch_avatar(&world, &admin, &owner_id, Some(("if-none-match", &etag))).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert_eq!(empty, Vec::<u8>::new());

        // SVG and other content is refused, whatever the file name says.
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>1</script></svg>";
        let (status, body) = upload(&world, &cookie, "x.png", svg).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        // Over the limit is 413 and names the limit; the old avatar stays.
        let (status, _) = send(
            &world,
            &admin,
            Method::PATCH,
            "/api/v1/settings",
            Some(json!({ "users.avatar_max_bytes": 16384 })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let big = noise_png(120);
        assert!(big.len() > 16384);
        let (status, body) = upload(&world, &cookie, "big.png", &big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
        assert_eq!(body["code"], "avatar_too_large");
        assert!(
            body["message"].as_str().unwrap().contains("16384"),
            "{body}"
        );
        let (_, _, still) = fetch_avatar(&world, &admin, &owner_id, None).await;
        assert_eq!(still, bytes);

        let (status, _) = send(&world, &cookie, Method::DELETE, AVATAR, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, _) = fetch_avatar(&world, &admin, &owner_id, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_list_and_revoke_only_the_callers_other_sessions() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let first = world.session_for(Owner).await.unwrap();
        let second = world.session_for(Owner).await.unwrap();
        let stranger = world.session_for(Unrelated).await.unwrap();

        let (status, list) = send(&world, &first, Method::GET, SESSIONS, None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let entries = list.as_array().unwrap();
        assert_eq!(entries.len(), 2, "{list}");
        let current: Vec<_> = entries.iter().filter(|e| e["current"] == true).collect();
        assert_eq!(current.len(), 1);
        let other = entries.iter().find(|e| e["current"] == false).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let own = current[0]["id"].as_str().unwrap().to_owned();

        let (status, body) = send(
            &world,
            &first,
            Method::DELETE,
            &format!("{SESSIONS}/{own}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, _) = send(
            &world,
            &stranger,
            Method::DELETE,
            &format!("{SESSIONS}/{other}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(
            &world,
            &first,
            Method::DELETE,
            &format!("{SESSIONS}/{other}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&world, &second, Method::GET, SESSIONS, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (_, after) = send(&world, &first, Method::GET, SESSIONS, None).await;
        assert_eq!(after.as_array().unwrap().len(), 1);
    })
    .await;
}
