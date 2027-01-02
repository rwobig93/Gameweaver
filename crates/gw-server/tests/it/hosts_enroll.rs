//! Woven enrollment: tokens, the enroll and renew routes of the Woven listener, the issued
//! certificates, revocation through disabling and removal, step-up, and authorization of the
//! host routes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{auth_support, authz, harness, woven_support};

use std::sync::Arc;

use auth_support::{Call, TestApp};
use authz::{Relation, Who, authz_cases, case};
use axum::http::{Method, StatusCode, header};
use gw_db::repo::enroll_tokens::{EnrollTokenRepo, SqlEnrollTokenRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::hosts::{HostRepo, HostRow, SqlHostRepo};
use gw_db::repo::roles::{ADMIN_ROLE_ID, RoleRepo, SqlRoleRepo};
use gw_db::repo::woven_certs::{SqlWovenCertRepo, WovenCertRepo};
use gw_server::auth::{now, sha256, timestamp};
use gw_server::jobs::{Job, JobContext, JobDeps, SystemClock};
use gw_server::woven::enroll::{ENROLL_PATH, RENEW_PATH};
use gw_server::woven::hosts::{EnrollTokenCleanup, PeerRejection, WovenPeer};
use harness::with_each_backend;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use serde_json::json;
use totp_rs::{Algorithm, Builder, Secret};
use tower::ServiceExt;
use woven_support::{
    ENROLLMENTS, PUBLIC_HOST, admin_token, age_cert, create_token, csr, csr_with, enroll_body,
    enroll_host, exec, leaf, peer_of, provider, rig, roots, woven, woven_raw,
};

#[tokio::test(flavor = "multi_thread")]
async fn host_routes_follow_the_route_policy() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let body = |_: &authz::Ctx| json!({});
        let post = Method::POST;
        let delete = Method::DELETE;
        let disable = "/api/v1/hosts/{host}/disable";
        let remove = "/api/v1/hosts/{host}";
        let cases = [
            case(
                post.clone(),
                ENROLLMENTS,
                Who::Admin,
                Relation::Own,
                StatusCode::CREATED,
            )
            .with_body(body),
            case(
                post.clone(),
                ENROLLMENTS,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(body),
            case(
                post.clone(),
                ENROLLMENTS,
                Who::Owner,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(body),
            case(
                post.clone(),
                ENROLLMENTS,
                Who::ServiceAccount,
                Relation::Own,
                StatusCode::FORBIDDEN,
            )
            .with_body(body),
            case(
                post.clone(),
                ENROLLMENTS,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(body),
            case(
                post.clone(),
                ENROLLMENTS,
                Who::Disabled,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(body),
            case(
                post.clone(),
                ENROLLMENTS,
                Who::Woven,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            )
            .with_body(body),
            // Disabling: the owner and Admins may; viewers see the host but may not; others
            // and unknown ids get 404.
            case(
                post.clone(),
                disable,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                post.clone(),
                disable,
                Who::ServiceAccount,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                post.clone(),
                disable,
                Who::Unrelated,
                Relation::Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                post.clone(),
                disable,
                Who::Owner,
                Relation::Other,
                StatusCode::NOT_FOUND,
            ),
            case(
                post.clone(),
                disable,
                Who::Admin,
                Relation::Unknown,
                StatusCode::NOT_FOUND,
            ),
            case(
                post.clone(),
                disable,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                post.clone(),
                disable,
                Who::Owner,
                Relation::Own,
                StatusCode::OK,
            ),
            case(
                post.clone(),
                disable,
                Who::Admin,
                Relation::Other,
                StatusCode::OK,
            ),
            // Removal, allowed rows last since they delete the hosts.
            case(
                delete.clone(),
                remove,
                Who::Operator,
                Relation::Own,
                StatusCode::FORBIDDEN,
            ),
            case(
                delete.clone(),
                remove,
                Who::Granted(gw_server::rbac::Level::View),
                Relation::Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                delete.clone(),
                remove,
                Who::Unrelated,
                Relation::Own,
                StatusCode::NOT_FOUND,
            ),
            case(
                delete.clone(),
                remove,
                Who::Owner,
                Relation::Other,
                StatusCode::NOT_FOUND,
            ),
            case(
                delete.clone(),
                remove,
                Who::Admin,
                Relation::Unknown,
                StatusCode::NOT_FOUND,
            ),
            case(
                delete.clone(),
                remove,
                Who::Anonymous,
                Relation::Own,
                StatusCode::UNAUTHORIZED,
            ),
            case(
                delete.clone(),
                remove,
                Who::Owner,
                Relation::Own,
                StatusCode::NO_CONTENT,
            ),
            case(
                delete.clone(),
                remove,
                Who::Admin,
                Relation::Other,
                StatusCode::NO_CONTENT,
            ),
        ];
        authz_cases(&world, &cases).await;
        let hosts = SqlHostRepo::new(world.db().clone());
        assert_eq!(hosts.list().await.unwrap(), Vec::<HostRow>::new());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_enrolls_one_host_with_a_client_certificate_chained_to_the_ca() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let woven_state = world.app.state.woven().unwrap();
        let fingerprint = woven_state.ca().fingerprint().to_owned();
        let cookie = world.session_for(Who::Admin).await.unwrap();
        let reply = create_token(
            &world.app,
            &cookie,
            json!({ "label": "rack 3", "ttl_minutes": 60 }),
        )
        .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
        assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
        let token = reply.body["token"].as_str().unwrap().to_owned();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        let url = format!("https://{PUBLIC_HOST}:7443");
        assert_eq!(reply.body["server_url"], url.as_str());
        assert_eq!(reply.body["ca_sha256"], fingerprint.as_str());
        assert_eq!(
            reply.body["commands"]["linux"],
            format!("/opt/gameweaver/bin/gw-woven enroll --server {url} --ca-sha256 {fingerprint}")
                .as_str()
        );
        assert_eq!(
            reply.body["commands"]["linux_package"],
            format!("/usr/bin/gw-woven enroll --server {url} --ca-sha256 {fingerprint}")
                .as_str()
        );
        assert_eq!(
            reply.body["commands"]["windows"],
            format!(r#"& "$env:ProgramFiles\Gameweaver\Woven\gw-woven.exe" enroll --server {url} --ca-sha256 {fingerprint}"#)
                .as_str()
        );
        // The token is in its own field and in no command.
        let mut rest = reply.body.clone();
        rest.as_object_mut().unwrap().remove("token");
        assert!(!rest.to_string().contains(&token), "{rest}");

        // Only the hash is stored.
        let token_id = reply.body["id"].as_str().unwrap().to_owned();
        let tokens = SqlEnrollTokenRepo::new(db.clone());
        let row = tokens.get(&token_id).await.unwrap();
        let raw: Vec<u8> = (0..32)
            .map(|i| u8::from_str_radix(&token[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        assert_eq!(row.token_hash, sha256(&raw).to_vec());
        assert!(!format!("{row:?}").contains(&token));
        assert!(!row.label.contains(&token) && !row.created_by.contains(&token));

        let enrolled = woven(&world, ENROLL_PATH, &enroll_body(&token, &csr()), 1, None).await;
        assert_eq!(enrolled.status, StatusCode::OK, "{enrolled:?}");
        assert_eq!(enrolled.headers[header::CACHE_CONTROL], "no-store");
        let host_id = enrolled.body["host_id"].as_str().unwrap().to_owned();
        let cert_pem = enrolled.body["cert_pem"].as_str().unwrap().to_owned();
        let bundle = enrolled.body["ca_bundle_pem"].as_str().unwrap().to_owned();
        assert_eq!(bundle, woven_state.ca().bundle_pem());

        // The certificate chains to the CA and is accepted for client authentication only.
        let cert = leaf(&cert_pem);
        WebPkiClientVerifier::builder_with_provider(roots(&bundle), provider())
            .build()
            .unwrap()
            .verify_client_cert(&cert, &[], UnixTime::now())
            .unwrap();
        let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref()).unwrap();
        let eku = parsed.extended_key_usage().unwrap().unwrap().value;
        assert!(eku.client_auth && !eku.server_auth && !eku.any);
        assert!(parsed.subject_alternative_name().unwrap().is_none());
        let cn: Vec<&str> = parsed
            .subject()
            .iter_common_name()
            .map(|cn| cn.as_str().unwrap())
            .collect();
        assert_eq!(cn, [host_id.as_str()]);
        let lifetime = parsed.validity().not_after.timestamp() - now().unix_timestamp();
        assert!(
            (89 * 86_400..=90 * 86_400).contains(&lifetime),
            "{lifetime}"
        );
        // The CA's own key is the one Woven pins.
        let ca = CertificateDer::pem_slice_iter(bundle.as_bytes())
            .next()
            .unwrap()
            .unwrap();
        let (_, ca_parsed) = x509_parser::parse_x509_certificate(ca.as_ref()).unwrap();
        assert_eq!(
            gw_server::auth::hex(&sha256(ca_parsed.public_key().raw)),
            fingerprint
        );

        // The listener certificate chains to the same CA for the public host.
        let server = woven_state.server_identity().await.unwrap();
        WebPkiServerVerifier::builder_with_provider(roots(&bundle), provider())
            .build()
            .unwrap()
            .verify_server_cert(
                &server.chain[0],
                &server.chain[1..],
                &ServerName::try_from(PUBLIC_HOST).unwrap(),
                &[],
                UnixTime::now(),
            )
            .unwrap();

        // The token works once.
        let again = woven(&world, ENROLL_PATH, &enroll_body(&token, &csr()), 1, None).await;
        assert_eq!(again.status, StatusCode::UNAUTHORIZED, "{again:?}");
        assert_eq!(again.body["message"], "enrollment refused");

        // The host belongs to the token's creator, who owns it.
        let host = SqlHostRepo::new(db.clone()).get(&host_id).await.unwrap();
        assert_eq!(host.name, "rack 3");
        assert_eq!(host.owner_id.as_deref(), Some(world.admin.0.id.as_str()));
        assert!(host.enabled);
        assert_eq!(
            SqlGrantRepo::new(db.clone())
                .owner_of("host", &host_id)
                .await
                .unwrap()
                .as_deref(),
            Some(world.admin.0.id.as_str())
        );
        assert_eq!(
            tokens.get(&token_id).await.unwrap().used_by_host.as_deref(),
            Some(host_id.as_str())
        );
        let peer = peer_of(&world, &cert_pem).await.unwrap();
        assert_eq!(peer.host_id, host_id);

        let actions = world.app.audit.actions();
        assert!(actions.contains(&"host.enroll_token_create"), "{actions:?}");
        assert!(actions.contains(&"host.enroll"), "{actions:?}");
        for event in world.app.audit.events() {
            assert!(!event.summary.contains(&token), "{event:?}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enrolling_alone_is_enough_to_learn_the_install_source() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        let role = world.fresh_role().await;
        let (roles, id) = (SqlRoleRepo::new(db.clone()), role.clone());
        db.tx(move |tx| {
            Box::pin(async move {
                roles
                    .set_verbs_in(tx, &id, &["host.enroll".to_owned()])
                    .await
            })
        })
        .await
        .unwrap();
        let (_, password) = world.app.user_with_roles("installer", &[&role]).await;
        let cookie = world.app.login("installer", &password, 90).await.1.unwrap();
        let read = world
            .app
            .send(Call::get("/api/v1/settings").cookie(&cookie).build())
            .await;
        assert_eq!(read.status, StatusCode::FORBIDDEN, "{read:?}");

        let version = env!("CARGO_PKG_VERSION");
        for source in ["server", "release"] {
            let change = [("updates.woven_source".to_owned(), json!(source))].into();
            let prepared = settings.prepare(&change).unwrap();
            settings.apply(prepared, None).await.unwrap();
            let reply = create_token(&world.app, &cookie, json!({})).await;
            assert_eq!(reply.status, StatusCode::CREATED, "{reply:?}");
            // This build has no release address and this world no verified bundle.
            assert_eq!(
                reply.body["install"],
                json!({
                    "default_source": source,
                    "version": version,
                    "server": { "status": "verifying", "commands": null },
                    "release": { "status": "unavailable", "github": null, "gitlab": null },
                })
            );
        }

        let member = world.session_for(Who::Operator).await.unwrap();
        let refused = create_token(&world.app, &member, json!({})).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert!(refused.body["install"].is_null(), "{refused:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_public_host_never_reaches_a_command() {
    with_each_backend(|db, _| async move {
        let (mut world, _) = rig(db).await;
        let cookie = world.session_for(Who::Admin).await.unwrap();
        for (host, server) in [
            ("gw.test; rm -rf /", None),
            ("$(id)", None),
            ("`id`", None),
            ("$env:TEMP", None),
            ("gw.test' ; calc '", None),
            ("gw.test\" & calc", None),
            ("gw.test\nid", None),
            ("gw|test", None),
            ("user@gw.test", None),
            ("gw.test/path", None),
            // Brackets are a file name pattern in a shell, so an IPv6 address is quoted.
            ("2001:db8::1", Some("'https://[2001:db8::1]:7443'")),
            ("192.0.2.1", Some("https://192.0.2.1:7443")),
        ] {
            let mut config = (*world.app.state.config).clone();
            config.woven.public_host = Some(host.into());
            world.app.state.config = Arc::new(config);
            world.app.state = gw_server::woven::start(world.app.state.clone())
                .await
                .unwrap();
            let reply = create_token(&world.app, &cookie, json!({})).await;
            let Some(server) = server else {
                assert_eq!(reply.status, StatusCode::CONFLICT, "{host:?}: {reply:?}");
                assert_eq!(reply.body["code"], "woven_public_host_unset");
                assert!(reply.body["commands"].is_null() && reply.body["install"].is_null());
                continue;
            };
            assert_eq!(reply.status, StatusCode::CREATED, "{host:?}: {reply:?}");
            for os in ["linux", "linux_package", "windows"] {
                let command = reply.body["commands"][os].as_str().unwrap();
                assert!(
                    command.contains(&format!(" enroll --server {server} --ca-sha256 ")),
                    "{command}"
                );
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn used_expired_wrong_and_malformed_tokens_get_the_same_401() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let (expired, created) = admin_token(&world).await;
        exec(
            &db,
            "UPDATE enroll_tokens SET expires_at = ? WHERE id = ?",
            "UPDATE enroll_tokens SET expires_at = $1 WHERE id = $2",
            &timestamp(now() - time::Duration::minutes(1)),
            created["id"].as_str().unwrap(),
        )
        .await;
        let (used, _) = admin_token(&world).await;
        let first = woven(&world, ENROLL_PATH, &enroll_body(&used, &csr()), 2, None).await;
        assert_eq!(first.status, StatusCode::OK);
        let wrong = "ab".repeat(32);
        let mut bodies = Vec::new();
        for token in [
            expired.as_str(),
            used.as_str(),
            wrong.as_str(),
            "not-a-token",
        ] {
            let reply = woven(&world, ENROLL_PATH, &enroll_body(token, &csr()), 2, None).await;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{reply:?}");
            bodies.push((reply.body["code"].clone(), reply.body["message"].clone()));
        }
        assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
        assert_eq!(bodies[0].0, "unauthorized");
        // Only the one successful enrollment created a host besides the world's two.
        assert_eq!(SqlHostRepo::new(db).list().await.unwrap().len(), 3);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_csrs_do_not_consume_the_token() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        let (token, _) = admin_token(&world).await;
        let p384 = woven(
            &world,
            ENROLL_PATH,
            &enroll_body(&token, &csr_with(&PKCS_ECDSA_P384_SHA384)),
            3,
            None,
        )
        .await;
        assert_eq!(p384.status, StatusCode::BAD_REQUEST, "{p384:?}");
        assert!(
            p384.body["message"]
                .as_str()
                .unwrap()
                .contains("P-256 or Ed25519")
        );
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let named = CertificateParams::new(vec!["panel.example.com".to_owned()])
            .unwrap()
            .serialize_request(&key)
            .unwrap()
            .pem()
            .unwrap();
        let reply = woven(&world, ENROLL_PATH, &enroll_body(&token, &named), 3, None).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
        let mut odd = enroll_body(&token, &csr());
        odd["os"] = json!("linux; rm -rf /");
        let reply = woven(&world, ENROLL_PATH, &odd, 3, None).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
        let mut extra = enroll_body(&token, &csr());
        extra["owner"] = json!("someone");
        let reply = woven(&world, ENROLL_PATH, &extra, 3, None).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{reply:?}");
        assert!(!reply.body.to_string().contains(&token));

        let ed = csr_with(&rcgen::PKCS_ED25519);
        let ok = woven(&world, ENROLL_PATH, &enroll_body(&token, &ed), 3, None).await;
        assert_eq!(ok.status, StatusCode::OK, "{ok:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn enrollment_is_throttled_per_address_and_bodies_are_capped() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db).await;
        for _ in 0..20 {
            let reply = woven_raw(&world, ENROLL_PATH, b"{}".to_vec(), 4, None).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        }
        let limited = woven_raw(&world, ENROLL_PATH, b"{}".to_vec(), 4, None).await;
        assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(limited.headers.contains_key(header::RETRY_AFTER));
        let elsewhere = woven_raw(&world, ENROLL_PATH, b"{}".to_vec(), 5, None).await;
        assert_eq!(elsewhere.status, StatusCode::BAD_REQUEST);

        let huge = vec![b' '; 16 * 1024 + 1];
        let reply = woven_raw(&world, ENROLL_PATH, huge, 6, None).await;
        assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn renewal_needs_a_peer_and_two_thirds_of_the_lifetime() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let enrolled = enroll_host(&world, 7).await;
        let cert_pem = enrolled["cert_pem"].as_str().unwrap();
        let peer = peer_of(&world, cert_pem).await.unwrap();
        let body = json!({ "csr_pem": csr() });

        let anonymous = woven(&world, RENEW_PATH, &body, 7, None).await;
        assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
        let early = woven(&world, RENEW_PATH, &body, 7, Some(peer.clone())).await;
        assert_eq!(early.status, StatusCode::CONFLICT, "{early:?}");
        assert_eq!(early.body["code"], "renewal_not_due");

        age_cert(&db, &peer.serial, 61).await;
        let bad = woven(
            &world,
            RENEW_PATH,
            &json!({ "csr_pem": csr_with(&PKCS_ECDSA_P384_SHA384) }),
            7,
            Some(peer.clone()),
        )
        .await;
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        let renewed = woven(&world, RENEW_PATH, &body, 7, Some(peer.clone())).await;
        assert_eq!(renewed.status, StatusCode::OK, "{renewed:?}");
        let new_pem = renewed.body["cert_pem"].as_str().unwrap();
        let new_peer = peer_of(&world, new_pem).await.unwrap();
        assert_eq!(new_peer.host_id, peer.host_id);
        assert_ne!(new_peer.serial, peer.serial);
        assert!(world.app.audit.actions().contains(&"host.cert_renew"));

        // A serial of another host is not accepted.
        let forged = WovenPeer {
            host_id: world.entities.host_own.clone(),
            serial: peer.serial.clone(),
        };
        let reply = woven(&world, RENEW_PATH, &body, 7, Some(forged)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_and_removing_revoke_and_announce() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let woven_state = world.app.state.woven().unwrap();
        let mut revocations = woven_state.subscribe_revocations();
        let enrolled = enroll_host(&world, 8).await;
        let host_id = enrolled["host_id"].as_str().unwrap().to_owned();
        let cert_pem = enrolled["cert_pem"].as_str().unwrap().to_owned();
        let peer = peer_of(&world, &cert_pem).await.unwrap();
        let cookie = world.session_for(Who::Admin).await.unwrap();

        let disabled = world
            .app
            .send(
                Call::post(&format!("/api/v1/hosts/{host_id}/disable"))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(disabled.status, StatusCode::OK, "{disabled:?}");
        assert_eq!(disabled.body["enabled"], false);
        assert_eq!(revocations.try_recv().unwrap(), host_id);
        assert_eq!(
            peer_of(&world, &cert_pem).await,
            Err(PeerRejection::Revoked)
        );
        let certs = SqlWovenCertRepo::new(db.clone());
        assert!(
            certs
                .certs_for_host(&host_id)
                .await
                .unwrap()
                .iter()
                .all(|c| c.revoked_at.is_some())
        );
        age_cert(&db, &peer.serial, 61).await;
        let renew = woven(
            &world,
            RENEW_PATH,
            &json!({ "csr_pem": csr() }),
            8,
            Some(peer),
        )
        .await;
        assert_eq!(renew.status, StatusCode::UNAUTHORIZED);

        let removed = world
            .app
            .send(
                Call::delete(&format!("/api/v1/hosts/{host_id}"))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");
        assert_eq!(revocations.try_recv().unwrap(), host_id);
        assert_eq!(
            peer_of(&world, &cert_pem).await,
            Err(PeerRejection::Unknown)
        );
        assert_eq!(certs.certs_for_host(&host_id).await.unwrap().len(), 0);
        let grants = SqlGrantRepo::new(db.clone())
            .for_scope("host", &host_id)
            .await
            .unwrap();
        assert_eq!(grants.len(), 0, "{grants:?}");
        let actions = world.app.audit.actions();
        assert!(actions.contains(&"host.disable") && actions.contains(&"host.delete"));
    })
    .await;
}

fn totp(secret: &str) -> String {
    let totp = Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_secret(Secret::try_from_base32(secret).unwrap())
        .build()
        .unwrap();
    totp.generate(u64::try_from(now().unix_timestamp()).unwrap())
        .to_string()
}

async fn enroll_mfa(app: &TestApp, cookie: &str, password: &str) {
    let begun = app
        .send(
            Call::post("/api/v1/me/mfa/totp/begin")
                .cookie(cookie)
                .json(json!({ "password": password }))
                .build(),
        )
        .await;
    assert_eq!(begun.status, StatusCode::OK, "{begun:?}");
    let secret = begun.body["secret"].as_str().unwrap().to_owned();
    let confirmed = app
        .send(
            Call::post("/api/v1/me/mfa/totp/confirm")
                .cookie(cookie)
                .json(json!({ "code": totp(&secret) }))
                .build(),
        )
        .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{confirmed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn tokens_and_removal_ask_accounts_with_mfa_for_a_fresh_code() {
    with_each_backend(|db, _| async move {
        let (world, settings) = rig(db.clone()).await;
        let (alice, password) = world.app.user_with_roles("alice", &[ADMIN_ROLE_ID]).await;
        let (login, cookie) = world.app.login("alice", &password, 90).await;
        assert_eq!(login.status, StatusCode::OK);
        let cookie = cookie.unwrap();
        enroll_mfa(&world.app, &cookie, &password).await;
        let remove_own = format!("/api/v1/hosts/{}", world.entities.host_own);

        // Fresh from enrollment: allowed.
        assert_eq!(
            create_token(&world.app, &cookie, json!({})).await.status,
            StatusCode::CREATED
        );
        exec(
            &db,
            "UPDATE sessions SET mfa_verified_at = ? WHERE user_id = ?",
            "UPDATE sessions SET mfa_verified_at = $1 WHERE user_id = $2",
            &timestamp(now() - time::Duration::minutes(11)),
            &alice.id,
        )
        .await;
        let stale = create_token(&world.app, &cookie, json!({})).await;
        assert_eq!(stale.status, StatusCode::FORBIDDEN, "{stale:?}");
        assert_eq!(stale.body["code"], "mfa_stepup_required");
        let stale = world
            .app
            .send(Call::delete(&remove_own).cookie(&cookie).build())
            .await;
        assert_eq!(stale.status, StatusCode::FORBIDDEN, "{stale:?}");
        assert_eq!(stale.body["code"], "mfa_stepup_required");
        assert!(
            SqlHostRepo::new(db.clone())
                .get(&world.entities.host_own)
                .await
                .is_ok()
        );
        // Disabling is protective and needs no step-up.
        let disabled = world
            .app
            .send(
                Call::post(&format!("{remove_own}/disable"))
                    .cookie(&cookie)
                    .build(),
            )
            .await;
        assert_eq!(disabled.status, StatusCode::OK, "{disabled:?}");

        // With the hosts toggle off, the stale session may act.
        let plain_admin = world.session_for(Who::Admin).await.unwrap();
        let toggled = world
            .app
            .send(
                Call::new(Method::PATCH, "/api/v1/settings")
                    .cookie(&plain_admin)
                    .json(json!({ "auth.stepup.hosts": false }))
                    .build(),
            )
            .await;
        assert_eq!(toggled.status, StatusCode::OK, "{toggled:?}");
        assert!(!settings.get::<bool>("auth.stepup.hosts").unwrap());
        assert_eq!(
            create_token(&world.app, &cookie, json!({})).await.status,
            StatusCode::CREATED
        );
        let removed = world
            .app
            .send(Call::delete(&remove_own).cookie(&cookie).build())
            .await;
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{removed:?}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn token_requests_are_validated_and_capped() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let cookie = world.session_for(Who::Admin).await.unwrap();
        for body in [
            json!({ "ttl_minutes": 0 }),
            json!({ "ttl_minutes": 1441 }),
            json!({ "label": "x".repeat(65) }),
            json!({ "label": "line\nbreak" }),
            json!({ "unknown": 1 }),
        ] {
            let reply = create_token(&world.app, &cookie, body.clone()).await;
            assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body} {reply:?}");
        }
        let longest = create_token(&world.app, &cookie, json!({ "ttl_minutes": 1440 })).await;
        assert_eq!(longest.status, StatusCode::CREATED);
        for _ in 1..20 {
            let reply = create_token(&world.app, &cookie, json!({})).await;
            assert_eq!(reply.status, StatusCode::CREATED);
        }
        let capped = create_token(&world.app, &cookie, json!({})).await;
        assert_eq!(capped.status, StatusCode::CONFLICT);
        assert_eq!(capped.body["code"], "enroll_token_limit");

        // Without a public host there is nothing to put in the commands.
        let mut state = world.app.state.clone();
        let mut config = (*state.config).clone();
        config.woven.public_host = None;
        state.config = Arc::new(config);
        let unset = gw_server::woven::start(state).await.unwrap();
        let reply = gw_server::app::build_router(unset)
            .oneshot(
                Call::post(ENROLLMENTS)
                    .cookie(&world.session_for(Who::Admin).await.unwrap())
                    .json(json!({}))
                    .build(),
            )
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::CONFLICT);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cleanup_job_removes_expired_unused_tokens_only() {
    with_each_backend(|db, _| async move {
        let (world, _) = rig(db.clone()).await;
        let (_, expired) = admin_token(&world).await;
        let (_, live) = admin_token(&world).await;
        let (used, used_body) = admin_token(&world).await;
        let reply = woven(&world, ENROLL_PATH, &enroll_body(&used, &csr()), 9, None).await;
        assert_eq!(reply.status, StatusCode::OK);
        let past = timestamp(now() - time::Duration::minutes(1));
        for id in [&expired["id"], &used_body["id"]] {
            exec(
                &db,
                "UPDATE enroll_tokens SET expires_at = ? WHERE id = ?",
                "UPDATE enroll_tokens SET expires_at = $1 WHERE id = $2",
                &past,
                id.as_str().unwrap(),
            )
            .await;
        }
        let deps = JobDeps::new(
            db.clone(),
            Arc::clone(&world.app.state.config),
            Arc::clone(&world.app.state.auth),
        )
        .unwrap();
        let job = EnrollTokenCleanup::new(&deps);
        let ctx = JobContext {
            run_id: "test".into(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: gw_server::jobs::Progress::detached(),
            input: serde_json::Value::Null,
            clock: Arc::new(SystemClock),
        };
        let report = job.run(&ctx).await.unwrap();
        assert!(report.message.starts_with("1 "), "{}", report.message);
        let tokens = SqlEnrollTokenRepo::new(db);
        assert!(tokens.get(expired["id"].as_str().unwrap()).await.is_err());
        assert!(tokens.get(live["id"].as_str().unwrap()).await.is_ok());
        assert!(tokens.get(used_body["id"].as_str().unwrap()).await.is_ok());
        assert!(
            gw_server::jobs::registry::build(&deps)
                .unwrap()
                .iter()
                .any(|job| job.name() == "hosts.enroll_tokens_cleanup")
        );
    })
    .await;
}
