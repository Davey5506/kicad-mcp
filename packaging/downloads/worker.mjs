// The Cloudflare Worker that KiCad downloads the plugin from.
//
// KiCad cannot sign in anywhere, so the address holds a secret instead:
//   GET /<LINK_KEY>/repository.json   the address to add in KiCad
//   GET /<LINK_KEY>/packages.json     what repository.json points to
//   GET /<LINK_KEY>/kicad-mcp-plugin-<version>.zip
// The Release workflow uploads with the identity token GitHub gives each run,
// so there is no upload password to store or renew:
//   PUT /upload/kicad-mcp-plugin-<version>.zip
//   PUT /upload/release.json          written by packaging/build_release.py
//
// The files are in the KV namespace FILES. README.md tells how to deploy this.

const ISSUER = "https://token.actions.githubusercontent.com";
const AUDIENCE = "kicad-mcp-downloads";
const REPOSITORY_ID = "1506091257"; // Davey5506/kicad-mcp; survives a rename
const ZIP = /^kicad-mcp-plugin-(\d+\.\d+\.\d+)\.zip$/;
const KEEP = 3; // plugin zips, so that a download under way can finish

const text = (body, status) => new Response(body + "\n", { status });

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const [folder, name, ...rest] = url.pathname.slice(1).split("/");
    if (!name || rest.length) return text("Not found", 404);
    if (request.method === "PUT" && folder === "upload") return upload(request, env, name);
    const reading = request.method === "GET" || request.method === "HEAD";
    if (!reading || !env.LINK_KEY || folder !== env.LINK_KEY) return text("Not found", 404);
    return download(env, name, `${url.origin}/${folder}`);
  },
};

async function download(env, name, base) {
  if (ZIP.test(name)) {
    const zip = await env.FILES.get(name, "stream");
    return zip ? new Response(zip, { headers: { "content-type": "application/zip" } }) : text("Not found", 404);
  }
  const release = await env.FILES.get("release.json", "json");
  if (!release) return text("Not found", 404);
  const { package: plugin, timestamp } = release;
  if (name === "packages.json") {
    const [version] = plugin.versions;
    version.download_url = `${base}/${zipName(version.version)}`;
    return Response.json({ packages: [plugin] });
  }
  if (name === "repository.json") {
    return Response.json({
      $schema: "https://go.kicad.org/pcm/schemas/v1#/definitions/Repository",
      name: plugin.name,
      maintainer: plugin.author,
      // KiCad reads packages.json again when the timestamp changes.
      packages: { url: `${base}/packages.json`, update_timestamp: timestamp },
    });
  }
  return text("Not found", 404);
}

async function upload(request, env, name) {
  const refusal = await refuse(request.headers.get("authorization"));
  if (refusal) return text(refusal, 403);

  if (ZIP.test(name)) {
    await env.FILES.put(name, request.body);
    return text("Stored", 200);
  }
  if (name !== "release.json") return text("Not found", 404);

  // Merges close together can finish out of order: never go back a version.
  const release = await request.json();
  const version = release.package.versions[0].version;
  const current = await env.FILES.get("release.json", "json");
  if (current && compare(version, current.package.versions[0].version) < 0) {
    return text(`Kept the newer ${current.package.versions[0].version}`, 200);
  }
  await env.FILES.put("release.json", JSON.stringify(release));

  const { keys } = await env.FILES.list({ prefix: "kicad-mcp-plugin-" });
  const versions = keys.map((key) => ZIP.exec(key.name)?.[1]).filter((v) => v && v !== version);
  versions.sort(compare).reverse();
  for (const old of versions.slice(KEEP - 1)) await env.FILES.delete(zipName(old));
  return text(`KiCad now offers ${version}`, 200);
}

const zipName = (version) => `kicad-mcp-plugin-${version}.zip`;

function compare(a, b) {
  const [x, y] = [a, b].map((v) => v.split(".").map(Number));
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2];
}

/** Why the upload is not from a release run of the repository, or null if it is. */
async function refuse(authorization) {
  try {
    const parts = authorization.replace(/^Bearer /, "").split(".");
    const [header, claims] = parts.slice(0, 2).map((p) => JSON.parse(new TextDecoder().decode(bytes(p))));
    const { keys } = await (await fetch(`${ISSUER}/.well-known/jwks`)).json();
    const jwk = keys.find((key) => key.kid === header.kid);
    const rsa = { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" };
    const key = await crypto.subtle.importKey("jwk", jwk, rsa, false, ["verify"]);
    const signed = new TextEncoder().encode(`${parts[0]}.${parts[1]}`);
    if (!(await crypto.subtle.verify(rsa, key, bytes(parts[2]), signed))) return "Bad signature";

    const now = Date.now() / 1000;
    if (claims.iss !== ISSUER || claims.aud !== AUDIENCE) return "Token is for something else";
    if (!(claims.exp > now) || claims.nbf > now + 60) return "Token is out of date";
    if (claims.repository_id !== REPOSITORY_ID) return "Token is from another repository";
    const released = claims.ref === "refs/heads/main" || claims.ref.startsWith("refs/tags/v");
    if (claims.event_name !== "push" || !released) return "Only pushes to main and version tags release";
    return null;
  } catch {
    return "No valid GitHub Actions token";
  }
}

const bytes = (base64url) =>
  Uint8Array.from(atob(base64url.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
