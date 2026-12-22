//! Property tests of certificate request parsing: hostile and damaged requests are refused
//! without panicking, and a request that is accepted always yields the requester's own key.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::OnceLock;

use gw_server::woven::ca::{CsrError, CsrKey, MAX_CSR_PEM};
use proptest::prelude::*;
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, PKCS_ED25519,
};

struct Sample {
    der: Vec<u8>,
    spki: Vec<u8>,
}

fn samples() -> &'static [Sample; 2] {
    static SAMPLES: OnceLock<[Sample; 2]> = OnceLock::new();
    SAMPLES.get_or_init(|| {
        [&PKCS_ECDSA_P256_SHA256, &PKCS_ED25519].map(|alg| {
            let key = KeyPair::generate_for(alg).unwrap();
            let der = CertificateParams::default()
                .serialize_request(&key)
                .unwrap()
                .der()
                .to_vec();
            let spki = CsrKey::from_der(&der).unwrap().spki_der().to_vec();
            Sample { der, spki }
        })
    })
}

fn keys() -> &'static [KeyPair; 2] {
    static KEYS: OnceLock<[KeyPair; 2]> = OnceLock::new();
    KEYS.get_or_init(|| {
        [&PKCS_ECDSA_P256_SHA256, &PKCS_ED25519].map(|alg| KeyPair::generate_for(alg).unwrap())
    })
}

proptest! {
    #[test]
    fn arbitrary_bytes_and_text_are_refused_without_panicking(bytes in proptest::collection::vec(any::<u8>(), 0..400), text in "\\PC{0,200}") {
        prop_assert!(CsrKey::from_der(&bytes).is_err());
        prop_assert!(CsrKey::from_pem(&text).is_err());
        let wrapped = format!("-----BEGIN CERTIFICATE REQUEST-----\n{text}\n-----END CERTIFICATE REQUEST-----\n");
        prop_assert!(CsrKey::from_pem(&wrapped).is_err());
    }

    #[test]
    fn a_damaged_request_is_refused_or_still_carries_the_requesters_key(
        which in 0_usize..2,
        edits in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>(), 0_u8..3), 1..4),
    ) {
        let sample = &samples()[which];
        let mut der = sample.der.clone();
        for (at, byte, kind) in edits {
            let at = at.index(der.len());
            match kind {
                0 => der[at] ^= byte | 1,
                1 => { der.remove(at); }
                _ => der.insert(at, byte),
            }
        }
        // The signature covers the request, so no edit may swap the key for another one.
        if let Ok(key) = CsrKey::from_der(&der) {
            prop_assert_eq!(key.spki_der(), sample.spki.as_slice());
        }
    }

    #[test]
    fn a_truncated_request_is_refused(which in 0_usize..2, cut in any::<prop::sample::Index>()) {
        let der = &samples()[which].der;
        prop_assert!(CsrKey::from_der(&der[..cut.index(der.len())]).is_err());
    }

    #[test]
    fn appended_bytes_are_refused(which in 0_usize..2, extra in proptest::collection::vec(any::<u8>(), 1..16)) {
        let mut der = samples()[which].der.clone();
        der.extend(extra);
        prop_assert_eq!(CsrKey::from_der(&der), Err(CsrError::Malformed));
    }

    #[test]
    fn oversized_text_is_refused_before_parsing(extra in 1_usize..64) {
        prop_assert_eq!(CsrKey::from_pem(&" ".repeat(MAX_CSR_PEM + extra)), Err(CsrError::TooLarge));
    }

    #[test]
    fn only_a_plain_client_request_is_accepted(
        which in 0_usize..2,
        names in proptest::collection::vec("[a-z]{1,8}\\.example\\.com", 0..3),
        ca in 0_u8..3,
        usages in proptest::collection::vec(
            prop_oneof![
                Just(ExtendedKeyUsagePurpose::ClientAuth),
                Just(ExtendedKeyUsagePurpose::ServerAuth),
                Just(ExtendedKeyUsagePurpose::CodeSigning),
                Just(ExtendedKeyUsagePurpose::Any),
            ],
            0..3,
        ),
        digital_signature in any::<bool>(),
    ) {
        let key = &keys()[which];
        let mut params = CertificateParams::new(names.clone()).unwrap();
        params.is_ca = match ca {
            0 => IsCa::NoCa,
            1 => IsCa::ExplicitNoCa,
            _ => IsCa::Ca(BasicConstraints::Unconstrained),
        };
        params.extended_key_usages = usages.clone();
        if digital_signature {
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        }
        let pem = params.serialize_request(key).unwrap().pem().unwrap();
        let plain = names.is_empty()
            && ca < 2
            && usages.iter().all(|u| matches!(u, ExtendedKeyUsagePurpose::ClientAuth));
        match CsrKey::from_pem(&pem) {
            Ok(accepted) => {
                prop_assert!(plain, "accepted a request for names, a CA or another usage");
                prop_assert_eq!(accepted.is_ed25519(), which == 1);
            }
            Err(e) => prop_assert!(!plain || e == CsrError::Request, "{e:?}"),
        }
    }
}
