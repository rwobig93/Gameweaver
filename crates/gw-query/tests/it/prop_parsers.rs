//! Property tests of the query reply parsers: hostile bytes are refused without panicking and
//! an accepted reply stays within the caps.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;

proptest! {
    #[test]
    fn arbitrary_bytes_never_panic_a_parser(data in proptest::collection::vec(any::<u8>(), 0..2048)) {
        gw_query::fuzz::a2s_parse(&data);
        gw_query::fuzz::slp_parse(&data);
    }

    #[test]
    fn replies_with_a_valid_header_and_hostile_body_never_panic(
        header in proptest::sample::select(vec![b"\xff\xff\xff\xffI".to_vec(), b"\xff\xff\xff\xffD".to_vec(), b"\xff\xff\xff\xffE".to_vec(), b"\xfe\xff\xff\xff".to_vec(), b"\x20\x00".to_vec()]),
        body in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let mut data = header;
        data.extend(body);
        gw_query::fuzz::a2s_parse(&data);
        gw_query::fuzz::slp_parse(&data);
    }
}
