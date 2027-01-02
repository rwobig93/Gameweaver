# Put Gameweaver behind a reverse proxy

Audience: people who run the Gameweaver server and want HTTPS in front of it.

## Set it up

1. Pick an example below and put your host name in it
2. Set the two [server settings](#server-settings) and restart the server
3. Start the proxy
4. Check it:

   ```bash
   curl -fsS https://gameweaver.example.com/healthz
   ```

   The command ends without an error. Then sign in with a browser

Allow game hosts to reach port 7443.

## When to use a proxy

The server listens on `127.0.0.1:7080` over plain HTTP by default, so the web UI is only reachable from the same machine. The [Docker compose example](install-server-docker.md) is different: it publishes port 7080 to your network until you follow [put it behind a reverse proxy](install-server-docker.md#put-it-behind-a-reverse-proxy). Choose one way to serve it to browsers:

- A reverse proxy that terminates TLS (recommended): certificates renew automatically and the proxy can share ports 80 and 443 with other sites.
- Built-in TLS: add an `[http.tls]` section to `server.toml` and set `http.bind` to a reachable address such as `0.0.0.0:8443`. With `cert_file` and `key_file` the server uses your certificate; with an empty `[http.tls]` it generates a self-signed certificate in the data directory on first start, and browsers warn until you replace it.

```toml
[http.tls]
cert_file = "/etc/gameweaver/tls/fullchain.pem"
key_file = "/etc/gameweaver/tls/privkey.pem"
```

Over plain HTTP, passwords and the setup token can be read on the way. Never expose the plain-HTTP listener to a network you do not control; the server logs a warning at start-up when it listens beyond this machine. On a network you trust, see [use Gameweaver over plain HTTP](getting-started.md#use-gameweaver-over-plain-http).

## Server settings

Set both keys in `server.toml` when a proxy is in front:

| Key | Value | Why |
| --- | --- | --- |
| `http.public_url` | `https://gameweaver.example.com` | The address users type. It limits the WebSocket origin in the Content-Security-Policy and is used for links. |
| `http.trusted_proxies` | `["127.0.0.1"]` or the proxy's address or CIDR range | Only these peers may set `X-Forwarded-For` and `X-Forwarded-Proto`. The server then uses the real client address and sends HSTS. Headers from any other peer are ignored. |

Keep `http.bind` on the loopback address, or on a private interface the proxy reaches, so clients cannot bypass the proxy.

The server sets its own security headers (Content-Security-Policy, HSTS over HTTPS, `X-Frame-Options` and others) and emits no CORS headers. Do not add or override them in the proxy. To trial a stricter policy first, set `http.csp_report_only = true`.

## Requirements for every proxy

- Forward `X-Forwarded-For` and `X-Forwarded-Proto`, and replace any value the client sent. Without the header, a proxy on the same host makes every visitor look local and [IP rules](security.md#limit-which-addresses-can-reach-gameweaver) and automatic blocks do not apply to them.
- Upgrade WebSocket connections on `/api/ws` and keep them open for long periods.
- Do not buffer or cache `/api/` responses.

## Woven port passthrough

Woven hosts connect to the server on port 7443 with mutual TLS, and the server must see the client certificate. Never terminate TLS for this port in the proxy. Either publish `woven.bind` directly, or forward it as raw TCP without inspecting the stream, as each example does.

## Nginx

[packaging/examples/nginx.conf](../../packaging/examples/nginx.conf) terminates TLS on 443 and uses a `stream` block for the Woven port. Check it with `nginx -t`.

## Caddy

[packaging/examples/Caddyfile](../../packaging/examples/Caddyfile) obtains and renews certificates automatically (ACME). The default Caddy build has no TCP proxy, so expose the Woven port directly instead of routing it through Caddy. Check it with `caddy validate --config Caddyfile --adapter caddyfile`.

## Traefik

[packaging/examples/traefik/traefik.yml](../../packaging/examples/traefik/traefik.yml) is the static configuration (entry points, file provider and ACME resolver) and [packaging/examples/traefik/dynamic.yml](../../packaging/examples/traefik/dynamic.yml) defines the web router and a TCP router with `tls.passthrough` for the Woven port. Traefik has no offline validator: start it with these files and watch its log for configuration errors.

## HAProxy

[packaging/examples/haproxy.cfg](../../packaging/examples/haproxy.cfg) terminates TLS in `mode http` and forwards the Woven port in `mode tcp`. Check it with `haproxy -c -f haproxy.cfg`.

The examples forward the Woven port to `127.0.0.1:17443`. Set `woven.bind` to that address when a proxy owns port 7443.

Back to the [user guide](README.md).
