/** Mirrors `content_security_policy` in crates/gw-server/src/http/headers.rs (without a public URL, over http). */
export const SERVER_POLICY =
	"default-src 'none'; script-src 'self'; style-src 'self'; style-src-elem 'self' 'unsafe-inline'; style-src-attr 'none'; img-src 'self' data:; font-src 'self'; manifest-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";
