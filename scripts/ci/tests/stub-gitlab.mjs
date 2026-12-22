// In-memory stand-in for the GitLab REST endpoints the publishing scripts call: generic package
// upload and download, the Packages API (list, files, delete) and the Releases and Release links
// APIs. Used by scripts/ci/tests/publish-release.sh only; listens on 127.0.0.1.
//
// Usage: node scripts/ci/tests/stub-gitlab.mjs <port file> <request log>
//   Writes the chosen port to <port file> once listening and appends "METHOD /path" per API request
//   to <request log>.
// Env: STUB_TOKEN  the JOB-TOKEN value every API request must carry (401 otherwise)
// Control endpoints (no token): GET /__state, POST /__config {"duplicates": bool, "delete": bool},
//   POST /__seed {"packages": [{"name", "version", "created_at", "files": [{"file_name", "content"}]}]}
//
// Behaviour follows the GitLab docs: generic uploads add files to the package of that name and
// version, a duplicate file name is refused with 403 when duplicates are not allowed, downloads
// return the newest file of a name, list endpoints paginate with per_page and page, link names and
// URLs are unique per release.

import { createHash } from "node:crypto";
import { appendFileSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";

const [portFile, logFile] = process.argv.slice(2);
const token = process.env.STUB_TOKEN;
if (!portFile || !logFile || !token) {
    console.error("usage: STUB_TOKEN=<t> node stub-gitlab.mjs <port file> <request log>");
    process.exit(2);
}

const config = { duplicates: true, delete: true };
const packages = [];
const releases = new Map();
let nextId = 1;
const now = () => new Date().toISOString();

function findOrCreatePackage(name, version, createdAt) {
    let p = packages.find((x) => x.name === name && x.version === version);
    if (!p) {
        p = { id: nextId++, name, version, package_type: "generic", status: "default", created_at: createdAt || now(), files: [] };
        packages.push(p);
    }
    return p;
}

function addFile(p, fileName, data) {
    const f = {
        id: nextId++,
        package_id: p.id,
        file_name: fileName,
        size: data.length,
        file_sha256: createHash("sha256").update(data).digest("hex"),
        created_at: now(),
        data,
    };
    p.files.push(f);
    return f;
}

const publicFile = ({ data, ...rest }) => rest;
const publicPackage = ({ files, ...rest }) => rest;

function page(list, query) {
    const per = Math.min(Number(query.get("per_page") || 20), 100);
    const n = Number(query.get("page") || 1);
    return list.slice((n - 1) * per, n * per);
}

function send(res, code, body, type = "application/json") {
    const data = body === undefined ? "" : Buffer.isBuffer(body) ? body : JSON.stringify(body);
    res.writeHead(code, { "Content-Type": type });
    res.end(data);
}

function json(buf) {
    try {
        return JSON.parse(buf.toString("utf8"));
    } catch {
        return null;
    }
}

function handleApi(req, res, path, query, body) {
    const m = (re) => path.match(re);
    let r;
    if ((r = m(/^\/packages\/generic\/([^/]+)\/([^/]+)\/([^/]+)$/))) {
        const [, name, version, fileName] = r.map(decodeURIComponent);
        if (req.method === "PUT") {
            const p = findOrCreatePackage(name, version);
            if (!config.duplicates && p.files.some((f) => f.file_name === fileName)) {
                return send(res, 403, { message: "403 Forbidden - Duplicate package is not allowed" });
            }
            const f = addFile(p, fileName, body);
            return send(res, 201, query.get("select") === "package_file" ? publicFile(f) : { message: "201 Created" });
        }
        if (req.method === "GET") {
            const p = packages.find((x) => x.name === name && x.version === version);
            const f = p?.files.filter((x) => x.file_name === fileName).at(-1);
            return f ? send(res, 200, f.data, "application/octet-stream") : send(res, 404, { message: "404 Not Found" });
        }
    }
    if (path === "/packages" && req.method === "GET") {
        const list = packages.filter(
            (p) =>
                (!query.get("package_type") || p.package_type === query.get("package_type")) &&
                (!query.get("package_name") || p.name.includes(query.get("package_name"))) &&
                (!query.get("package_version") || p.version === query.get("package_version")),
        );
        return send(res, 200, page(list, query).map(publicPackage));
    }
    if ((r = m(/^\/packages\/(\d+)\/package_files$/)) && req.method === "GET") {
        const p = packages.find((x) => x.id === Number(r[1]));
        return p ? send(res, 200, page(p.files, query).map(publicFile)) : send(res, 404, { message: "404 Not Found" });
    }
    if ((r = m(/^\/packages\/(\d+)\/package_files\/(\d+)$/)) && req.method === "DELETE") {
        if (!config.delete) return send(res, 403, { message: "403 Forbidden" });
        const p = packages.find((x) => x.id === Number(r[1]));
        const i = p ? p.files.findIndex((f) => f.id === Number(r[2])) : -1;
        if (i < 0) return send(res, 404, { message: "404 Not Found" });
        p.files.splice(i, 1);
        return send(res, 204);
    }
    if ((r = m(/^\/packages\/(\d+)$/)) && req.method === "DELETE") {
        if (!config.delete) return send(res, 403, { message: "403 Forbidden" });
        const i = packages.findIndex((x) => x.id === Number(r[1]));
        if (i < 0) return send(res, 404, { message: "404 Not Found" });
        packages.splice(i, 1);
        return send(res, 204);
    }
    if (path === "/releases" && req.method === "POST") {
        const b = json(body);
        if (!b?.tag_name) return send(res, 400, { message: "tag_name is missing" });
        if (releases.has(b.tag_name)) return send(res, 409, { message: "Release already exists" });
        releases.set(b.tag_name, { tag_name: b.tag_name, name: b.name, description: b.description, links: [] });
        return send(res, 201, releases.get(b.tag_name));
    }
    if ((r = m(/^\/releases\/([^/]+)$/))) {
        const rel = releases.get(decodeURIComponent(r[1]));
        if (!rel) return send(res, 404, { message: "404 Not Found" });
        if (req.method === "GET") return send(res, 200, rel);
        if (req.method === "PUT") {
            const b = json(body) || {};
            if (b.name !== undefined) rel.name = b.name;
            if (b.description !== undefined) rel.description = b.description;
            return send(res, 200, rel);
        }
    }
    if ((r = m(/^\/releases\/([^/]+)\/assets\/links(?:\/(\d+))?$/))) {
        const rel = releases.get(decodeURIComponent(r[1]));
        if (!rel) return send(res, 404, { message: "404 Not Found" });
        const clash = (b, id) => rel.links.some((l) => l.id !== id && (l.name === b.name || l.url === b.url));
        if (!r[2] && req.method === "GET") return send(res, 200, page(rel.links, query));
        if (!r[2] && req.method === "POST") {
            const b = json(body);
            if (!b?.name || !b?.url) return send(res, 400, { message: "name and url are required" });
            if (clash(b)) return send(res, 400, { message: { name: ["has already been taken"] } });
            const l = { id: nextId++, name: b.name, url: b.url, link_type: b.link_type || "other", direct_asset_path: b.direct_asset_path };
            rel.links.push(l);
            return send(res, 201, l);
        }
        const l = rel.links.find((x) => x.id === Number(r[2]));
        if (r[2] && req.method === "PUT" && l) {
            const b = json(body) || {};
            if (clash({ name: b.name ?? l.name, url: b.url ?? l.url }, l.id)) return send(res, 400, { message: "taken" });
            Object.assign(l, b);
            return send(res, 200, l);
        }
    }
    return send(res, 404, { message: "404 Not Found (stub)" });
}

const server = createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
        const body = Buffer.concat(chunks);
        const url = new URL(req.url, "http://127.0.0.1");
        if (url.pathname === "/__state") {
            return send(res, 200, {
                packages: packages.map((p) => ({ ...publicPackage(p), files: p.files.map(publicFile) })),
                releases: [...releases.values()],
            });
        }
        if (url.pathname === "/__config" && req.method === "POST") {
            Object.assign(config, json(body) || {});
            return send(res, 200, config);
        }
        if (url.pathname === "/__seed" && req.method === "POST") {
            for (const s of json(body)?.packages || []) {
                const p = findOrCreatePackage(s.name, s.version, s.created_at);
                for (const f of s.files || []) addFile(p, f.file_name, Buffer.from(f.content));
            }
            return send(res, 200, {});
        }
        const prefix = url.pathname.match(/^\/api\/v4\/projects\/(\d+)(\/.*)$/);
        if (!prefix) return send(res, 404, { message: "404 Not Found (stub)" });
        appendFileSync(logFile, `${req.method} ${url.pathname}\n`);
        if (req.headers["job-token"] !== token) return send(res, 401, { message: "401 Unauthorized" });
        return handleApi(req, res, prefix[2], url.searchParams, body);
    });
});

server.listen(0, "127.0.0.1", () => writeFileSync(portFile, String(server.address().port)));
