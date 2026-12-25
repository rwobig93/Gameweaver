// Stand-in for GitHub: git over smart HTTP on local bare repositories, and the REST endpoints the
// GitHub scripts call. Used by scripts/ci/tests/github.sh only; listens on 127.0.0.1.
//
// Usage: node scripts/ci/tests/stub-github.mjs <port file> <request log> <repository root>
//   Writes the chosen port to <port file> once listening and appends "METHOD /path STATUS" per
//   request to <request log>. /<owner>/<name>.git is <repository root>/<owner>/<name>.git.
// Env: STUB_TOKEN  the token every API request (Bearer) and push (Basic, any user) must carry
// Control endpoints (no token): GET /__state, POST /__config {"push": bool, "permission": bool}
//   (refuse pushes; report no push permission),
//   POST /__seed {"releases": [...]}
//
// Behaviour follows GitHub: anyone can list the refs of a public repository, a push without
// credentials gets 401 and is repeated with them, list endpoints paginate with per_page and page,
// uploads go to another base address and a duplicate asset name is refused with 422.

import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";

const [portFile, logFile, repoRoot] = process.argv.slice(2);
const token = process.env.STUB_TOKEN;
if (!portFile || !logFile || !repoRoot || !token) {
    console.error("usage: STUB_TOKEN=<t> node stub-github.mjs <port file> <request log> <repository root>");
    process.exit(2);
}

const config = { push: true, permission: true };
const releases = [];
const assets = [];

function json(buf) {
    try {
        return JSON.parse(buf.toString("utf8"));
    } catch {
        return null;
    }
}

function page(list, query) {
    const per = Math.min(Number(query.get("per_page") || 30), 100);
    const n = Number(query.get("page") || 1);
    return list.slice((n - 1) * per, n * per);
}

const pktLine = (s) => (s.length + 4).toString(16).padStart(4, "0") + s;

// Runs a git service on the repository; the response starts with `head`.
function gitService(send, args, type, head, body) {
    const git = spawn("git", args, { stdio: ["pipe", "pipe", "inherit"] });
    const out = [Buffer.from(head)];
    git.stdout.on("data", (c) => out.push(c));
    git.on("close", (code) => send(code === 0 ? 200 : 500, Buffer.concat(out), { "Content-Type": type }));
    git.stdin.on("error", () => {});
    git.stdin.end(body);
}

function handleGit(req, send, path, query, body) {
    const m = path.match(/^\/([A-Za-z0-9-]+\/[A-Za-z0-9._-]+\.git)\/(info\/refs|git-receive-pack)$/);
    const dir = m && join(repoRoot, m[1]);
    if (!m || !existsSync(dir)) return send(404, { message: "Repository not found." });
    const service = m[2] === "info/refs" ? query.get("service") : m[2];
    if (service !== "git-upload-pack" && service !== "git-receive-pack") return send(403, { message: "Forbidden" });
    if (service === "git-receive-pack") {
        const basic = Buffer.from((req.headers.authorization || "").replace(/^Basic /, ""), "base64").toString();
        if (basic.slice(basic.indexOf(":") + 1) !== token) {
            return send(401, { message: "Unauthorized" }, { "WWW-Authenticate": 'Basic realm="GitHub"' });
        }
    }
    const command = service.slice("git-".length);
    if (m[2] === "info/refs") {
        const head = `${pktLine(`# service=${service}\n`)}0000`;
        return gitService(send, [command, "--stateless-rpc", "--advertise-refs", dir], `application/x-${service}-advertisement`, head, "");
    }
    if (!config.push) return send(403, { message: "Permission denied" });
    return gitService(send, [command, "--stateless-rpc", dir], `application/x-${service}-result`, "", body);
}

function handleApi(req, send, path, query) {
    if (path === "" && req.method === "GET") return send(200, { permissions: { pull: true, push: config.permission } });
    if (path === "/moved" && req.method === "GET") return send(301, { message: "Moved Permanently" }, { Location: "/api/landed" });
    if (path === "/releases" && req.method === "GET") return send(200, page(releases, query));
    return send(404, { message: "Not Found" });
}

function handleUpload(req, send, path, query, body) {
    const m = path.match(/^\/releases\/(\d+)\/assets$/);
    const name = query.get("name");
    if (!m || req.method !== "POST" || !name) return send(404, { message: "Not Found" });
    if (assets.some((a) => a.release === Number(m[1]) && a.name === name)) {
        return send(422, { errors: [{ code: "already_exists" }] });
    }
    const digest = `sha256:${createHash("sha256").update(body).digest("hex")}`;
    assets.push({ release: Number(m[1]), name, size: body.length, digest, type: req.headers["content-type"] });
    return send(201, assets.at(-1));
}

const server = createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
        const body = Buffer.concat(chunks);
        const { pathname, searchParams } = new URL(req.url, "http://127.0.0.1");
        const control = pathname.startsWith("/__");
        const send = (code, data, headers = {}) => {
            if (!control) appendFileSync(logFile, `${req.method} ${pathname} ${code}\n`);
            res.writeHead(code, { "Content-Type": "application/json", ...headers });
            res.end(Buffer.isBuffer(data) ? data : JSON.stringify(data));
        };
        if (pathname === "/__state") return send(200, { releases, assets });
        if (pathname === "/__config" && req.method === "POST") return send(200, Object.assign(config, json(body) || {}));
        if (pathname === "/__seed" && req.method === "POST") {
            releases.push(...(json(body)?.releases || []));
            return send(200, {});
        }
        const rest = pathname.match(/^\/(api|uploads)\/repos\/[^/]+\/[^/]+(\/.*)?$/);
        if (!rest) return handleGit(req, send, pathname, searchParams, body);
        if (req.headers.authorization !== `Bearer ${token}`) return send(401, { message: "Bad credentials" });
        const handle = rest[1] === "api" ? handleApi : handleUpload;
        return handle(req, send, rest[2] || "", searchParams, body);
    });
});

server.listen(0, "127.0.0.1", () => writeFileSync(portFile, String(server.address().port)));
