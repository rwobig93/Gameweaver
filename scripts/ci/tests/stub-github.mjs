// Stand-in for GitHub: git over smart HTTP on local bare repositories, and the REST endpoints the
// GitHub scripts call. Used by scripts/ci/tests/github.sh only; listens on 127.0.0.1.
//
// Usage: node scripts/ci/tests/stub-github.mjs <port file> <request log> <repository root>
//   Writes the chosen port to <port file> once listening and appends "METHOD /path STATUS" per
//   request to <request log>. /<owner>/<name>.git is <repository root>/<owner>/<name>.git.
// Env: STUB_TOKEN  the token every API request (Bearer) and push (Basic, any user) must carry
// Control endpoints (no token): GET /__state, POST /__reset (no releases, no faults),
//   POST /__config {"push": bool, "permission": bool} (refuse pushes; report no push permission),
//   POST /__seed {"releases": [...], "assets": [...], "latest": <release id>},
//   POST /__faults [{"on": "create"|"publish"|"<asset name>", "do": <fault>, "times": n}]: the next n
//   such requests go wrong:
//     error     500, nothing is done             lost      done, but the connection breaks
//     starter   502, an empty asset remains      corrupt   201, other bytes are stored
//     rename    201, stored under another name   unhashed  201, stored without a digest
//     limit     403 with Retry-After, nothing is done
// __state has, per release, publishedWith: the names of the whole assets when it became public.
//
// Behaviour follows GitHub: anyone can list the refs of a public repository, a push without
// credentials gets 401 and is repeated with them, list endpoints paginate with per_page and page,
// uploads go to another base address and a duplicate asset name is refused with 422. A release is
// public at once unless "draft" is true; publishing makes it the latest unless make_latest is "false" or
// it is a pre-release, and creates a missing tag. Drafts are not found by "latest".

import { spawn, spawnSync } from "node:child_process";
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
let faults = [];
let latest = null;
let nextId = 1000;

// The fault planned for this request, or undefined.
function fault(on) {
    const f = faults.find((x) => x.on === on && x.times > 0);
    if (f) f.times -= 1;
    return f?.do;
}

const LIMIT = [403, { message: "You have exceeded a secondary rate limit." }, { "Retry-After": "1" }];
const failure = { error: [500, { message: "Server Error" }], limit: LIMIT };

function makePublic(repo, r, makeLatest) {
    const dir = join(repoRoot, `${repo}.git`);
    const ref = `refs/tags/${r.tag_name}`;
    if (spawnSync("git", ["-C", dir, "rev-parse", "--verify", "--quiet", ref]).status !== 0) {
        spawnSync("git", ["-C", dir, "update-ref", ref, "HEAD"]);
    }
    r.publishedWith = assets.filter((a) => a.release === r.id && a.state === "uploaded").map((a) => a.name);
    if (!r.prerelease && makeLatest !== "false") latest = r.id;
}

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

function handleApi(req, send, path, query, body, repo) {
    let m;
    if (path === "" && req.method === "GET") return send(200, { permissions: { pull: true, push: config.permission } });
    if (path === "/moved" && req.method === "GET") return send(301, { message: "Moved Permanently" }, { Location: "/api/landed" });
    if (path === "/releases" && req.method === "GET") return send(200, page(releases, query));
    if (path === "/releases" && req.method === "POST") {
        const { make_latest: makeLatest, ...fields } = json(body) || {};
        if (typeof fields.tag_name !== "string") return send(422, { message: "Validation Failed" });
        if (!["undefined", "boolean"].includes(typeof fields.draft)) return send(422, { message: "draft is not a boolean" });
        const what = fault("create");
        if (failure[what]) return send(...failure[what]);
        const r = { id: nextId++, draft: false, prerelease: false, ...fields };
        releases.unshift(r);
        if (!r.draft) makePublic(repo, r, makeLatest);
        return what === "lost" ? send(0) : send(201, r);
    }
    if (path === "/releases/latest" && req.method === "GET") {
        const r = releases.find((x) => x.id === latest);
        return r ? send(200, r) : send(404, { message: "Not Found" });
    }
    if ((m = path.match(/^\/releases\/assets\/(\d+)$/)) && req.method === "DELETE") {
        const i = assets.findIndex((a) => a.id === Number(m[1]));
        if (i < 0) return send(404, { message: "Not Found" });
        assets.splice(i, 1);
        return send(204, Buffer.alloc(0));
    }
    m = path.match(/^\/releases\/(\d+)(\/assets)?$/);
    const release = m && releases.find((r) => r.id === Number(m[1]));
    if (release && m[2] && req.method === "GET") return send(200, page(assets.filter((a) => a.release === release.id), query));
    if (release && !m[2] && req.method === "GET") return send(200, release);
    if (release && !m[2] && req.method === "PATCH") {
        const { make_latest: makeLatest, ...fields } = json(body) || {};
        const what = fault("publish");
        if (failure[what]) return send(...failure[what]);
        const was = release.draft;
        Object.assign(release, fields);
        if (was && release.draft === false) makePublic(repo, release, makeLatest);
        return what === "lost" ? send(0) : send(200, release);
    }
    return send(404, { message: "Not Found" });
}

function handleUpload(req, send, path, query, body) {
    const m = path.match(/^\/releases\/(\d+)\/assets$/);
    const name = query.get("name");
    if (!m || req.method !== "POST" || !name) return send(404, { message: "Not Found" });
    const release = Number(m[1]);
    if (!releases.some((r) => r.id === release)) return send(404, { message: "Not Found" });
    if (assets.some((a) => a.release === release && a.name === name)) {
        return send(422, { errors: [{ code: "already_exists" }] });
    }
    const what = fault(name);
    if (failure[what]) return send(...failure[what]);
    const asset = { id: nextId++, release, name, state: "uploaded", size: body.length, type: req.headers["content-type"] };
    asset.digest = `sha256:${createHash("sha256").update(body).digest("hex")}`;
    if (what === "starter") Object.assign(asset, { state: "starter", size: 0, digest: null });
    if (what === "corrupt") asset.digest = `sha256:${"0".repeat(64)}`;
    if (what === "rename") asset.name = `x.${name}`;
    if (what === "unhashed") asset.digest = null;
    assets.push(asset);
    if (what === "starter") return send(502, { message: "Bad Gateway" });
    return what === "lost" ? send(0) : send(201, asset);
}

const server = createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
        const body = Buffer.concat(chunks);
        const { pathname, searchParams } = new URL(req.url, "http://127.0.0.1");
        const control = pathname.startsWith("/__");
        // Status 0 breaks the connection without an answer.
        const send = (code, data, headers = {}) => {
            if (!control) appendFileSync(logFile, `${req.method} ${pathname} ${code}\n`);
            if (code === 0) return req.socket.destroy();
            res.writeHead(code, { "Content-Type": "application/json", ...headers });
            res.end(Buffer.isBuffer(data) ? data : JSON.stringify(data));
        };
        if (pathname === "/__state") return send(200, { releases, assets, latest });
        if (pathname === "/__config" && req.method === "POST") return send(200, Object.assign(config, json(body) || {}));
        if (pathname === "/__seed" && req.method === "POST") {
            const seed = json(body) || {};
            releases.push(...(seed.releases || []));
            assets.push(...(seed.assets || []).map((a) => ({ id: nextId++, ...a })));
            if (seed.latest) latest = seed.latest;
            return send(200, {});
        }
        if (pathname === "/__faults" && req.method === "POST") {
            faults = json(body);
            return send(200, {});
        }
        if (pathname === "/__reset" && req.method === "POST") {
            releases.length = 0;
            assets.length = 0;
            faults = [];
            latest = null;
            return send(200, {});
        }
        const rest = pathname.match(/^\/(api|uploads)\/repos\/([^/]+\/[^/]+)(\/.*)?$/);
        if (!rest) return handleGit(req, send, pathname, searchParams, body);
        if (req.headers.authorization !== `Bearer ${token}`) return send(401, { message: "Bad credentials" });
        const handle = rest[1] === "api" ? handleApi : handleUpload;
        return handle(req, send, rest[3] || "", searchParams, body, rest[2]);
    });
});

server.listen(0, "127.0.0.1", () => writeFileSync(portFile, String(server.address().port)));
