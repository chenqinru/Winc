import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { releaseAssets, requireFile } from "../../../release/common/collect-assets.mjs";
import { msiVersion } from "../../../release/common/config.mjs";
import { publicKey, signBytes, signFeed, signingKey, verificationKey, verifyFeed } from "../../../release/common/update-signing.mjs";

export function forkVersion(tag) {
  const match = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)-svn\.([1-9]\d*)$/.exec(tag ?? "");
  if (!match || match[0] !== tag) throw new Error("expected an SVN release tag vMAJOR.MINOR.PATCH-svn.N");
  const version = match.slice(1).join(".");
  msiVersion(version);
  return version;
}

function releasesUrl(repository) {
  if (!/^[A-Za-z0-9-]+\/[A-Za-z0-9_.-]+$/.test(repository ?? "")
      || repository !== repository.trim()
      || /\/(?:\.|\.\.)$/.test(repository)
      || repository.toLowerCase() === "deeix-ai/winc") {
    throw new Error("expected a personal fork in GITHUB_REPOSITORY");
  }
  return `https://github.com/${repository}/releases`;
}

export function buildInputs(env) {
  const tagged = env.GITHUB_REF_TYPE === "tag";
  const version = tagged ? forkVersion(env.GITHUB_REF_NAME) : "";
  const enabled = tagged && Boolean(env.WINC_UPDATE_PRIVATE_KEY?.trim());
  const releases = enabled ? releasesUrl(env.GITHUB_REPOSITORY) : "";
  const latest = enabled ? `${releases}/latest` : "";
  return {
    version,
    update_channels: enabled ? `stable=${latest}/download` : "",
    update_public_key: enabled ? publicKey(signingKey(env)) : "",
    update_download_url: latest,
    remote_servers_url: enabled ? `${releases}/download/${env.GITHUB_REF_NAME}` : "",
    extra_arches: JSON.stringify(enabled || env.INCLUDE_ARM64 === "true" ? ["x64", "arm64"] : ["x64"]),
  };
}

export function makeAppcast(platform, assets, env) {
  const tag = env.GITHUB_REF_NAME;
  const version = forkVersion(tag);
  if (env.WINC_BUILD_VERSION && env.WINC_BUILD_VERSION !== version) {
    throw new Error("WINC_BUILD_VERSION does not match the release tag");
  }
  const base = `${releasesUrl(env.GITHUB_REPOSITORY)}/download/${tag}`;
  const key = signingKey(env);
  const publicEdKey = publicKey(key);
  if (env.WINC_UPDATE_PUBLIC_KEY !== undefined && env.WINC_UPDATE_PUBLIC_KEY !== publicEdKey) {
    throw new Error("the update key does not match the public key used for the build");
  }
  const specs = releaseAssets(platform, version);
  const os = platform.split("-")[0];
  const arch = platform.endsWith("-x64") ? "x86_64" : os === "macos" ? "arm64" : "aarch64";
  const packages = specs.filter((asset) => asset.update).map((asset) => {
    const file = join(assets, asset.name);
    requireFile(file);
    const bytes = readFileSync(file);
    // signBytes immediately verifies the detached signature against these same package bytes.
    return { asset, file, length: bytes.length, signature: signBytes(bytes, key) };
  });
  const items = packages.map(({ asset, length, signature }) => {
    const installer = os === "windows" ? ` installer="${asset.directory}"` : "";
    const minimum = os === "macos" ? "      <sparkle:minimumSystemVersion>11.0</sparkle:minimumSystemVersion>\n" : "";
    const url = `${base}/${encodeURIComponent(asset.name)}`;
    return `    <item>
      <title>${version}</title>
      <sparkle:version>${version}</sparkle:version>
      <sparkle:shortVersionString>${version}</sparkle:shortVersionString>
${minimum}      <enclosure url="${url}" length="${length}" type="application/octet-stream"
        sparkle:os="${os}" arch="${arch}"${installer} sparkle:edSignature="${signature}"/>
    </item>`;
  });
  const xml = `<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>Winc SVN</title>
${items.join("\n")}
  </channel>
</rss>
`;
  const feed = signFeed(xml, key);
  if (!verifyFeed(feed, verificationKey(publicEdKey))) throw new Error("invalid appcast signature");
  return { feed, packages, path: join(assets, specs.find((asset) => asset.feed).name) };
}

function verifyWithSparkle({ path, packages }, env) {
  const seed = env.WINC_UPDATE_PRIVATE_KEY.trim();
  const childEnv = { ...env };
  delete childEnv.WINC_UPDATE_PRIVATE_KEY;
  const tools = execFileSync("cargo", ["xtask", "sparkle"], { env: childEnv, encoding: "utf8" }).trim();
  const verify = (args) => {
    try {
      // Pass the key to Sparkle only on stdin.
      execFileSync(join(tools, "sign_update"), ["--ed-key-file", "-", "--verify", ...args], {
        env: childEnv, input: `${seed}\n`, stdio: ["pipe", "pipe", "pipe"],
      });
    } catch {
      throw new Error(`Sparkle rejected the signature for ${args[0]}`);
    }
  };
  for (const { file, signature } of packages) verify([file, signature]);
  verify([path]);
}

function main(env, [command, platform, assets]) {
  if (command === "prepare") {
    if (!env.GITHUB_OUTPUT) throw new Error("GITHUB_OUTPUT is required");
    const lines = Object.entries(buildInputs(env)).map(([key, value]) => `${key}=${value}\n`);
    appendFileSync(env.GITHUB_OUTPUT, lines.join(""));
  } else if (command === "sign" && platform && assets) {
    const appcast = makeAppcast(platform, assets, env);
    writeFileSync(appcast.path, appcast.feed);
    if (platform.startsWith("macos-") && process.platform === "darwin") verifyWithSparkle(appcast, env);
    console.log(`Verified ${appcast.path} and ${appcast.packages.length} update package(s)`);
  } else {
    throw new Error("expected prepare or sign <platform> <assets directory>");
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { main(process.env, process.argv.slice(2)); }
  catch (error) { console.error(error.message); process.exitCode = 1; }
}
