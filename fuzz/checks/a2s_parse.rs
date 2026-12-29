pub fn check(data: &[u8]) {
    gw_query::fuzz::a2s_parse(data);
}
