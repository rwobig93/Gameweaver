pub fn check(data: &[u8]) {
    gw_query::fuzz::slp_parse(data);
}
