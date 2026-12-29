import assert from "node:assert/strict";
import { verify } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { releaseAssets, releasePlatforms } from "../../../release/common/collect-assets.mjs";
import { msiVersion } from "../../../release/common/config.mjs";
import { verificationKey, verifyFeed } from "../../../release/common/update-signing.mjs";
import { buildVersion, workspaceVersion } from "../../../release/common/version.mjs";
import { buildInputs, forkVersion, makeAppcast } from "./release-updates.mjs";

const env = {
  GITHUB_REF_TYPE: "tag",
  GITHUB_REF_NAME: "v0.4.0-svn.3",
  GITHUB_REPOSITORY: "example/Winc",
  WINC_UPDATE_PRIVATE_KEY: Buffer.alloc(32, 7).toString("base64"),
};

test("tagged build versions preserve the source version fields and MSI ordering", () => {
  const versions = ["v0.4.0-svn.3", "v0.4.0-svn.4", "v0.4.0-svn.255", "v0.4.1-svn.1"].map(forkVersion);
  assert.deepEqual(versions, ["0.4.0.3", "0.4.0.4", "0.4.0.255", "0.4.1.1"]);
  assert.deepEqual(versions.map(msiVersion), ["0.4.3", "0.4.4", "0.4.255", "0.4.257"]);
  assert.equal(msiVersion("0.4.0"), "0.4.0");
  assert.equal(msiVersion("0.4.0-beta.3"), "0.4.0.3");
  assert.equal(buildVersion({}), workspaceVersion());
  assert.equal(buildVersion({ WINC_BUILD_VERSION: " " }), workspaceVersion());
  assert.equal(buildVersion({ WINC_BUILD_VERSION: versions[0] }), versions[0]);
  assert.throws(() => buildVersion({ WINC_BUILD_VERSION: "0.4" }), /invalid WINC_BUILD_VERSION/);
  for (const bad of ["v0.4.0-svn.0", "v0.4.0-svn.03", "v0.4.0-svn.256", "v0.4.256-svn.1", "v0.4.0-svn.3\n"]) {
    assert.throws(() => forkVersion(bad));
  }
  assert.ok(releaseAssets("linux-x64", versions[0]).some((asset) => asset.name === "winc-0.4.0.3-1-x86_64.pkg.tar.zst"));
  assert.ok(releaseAssets("linux-arm64", versions[0]).some((asset) => asset.name === "winc-0.4.0.3-1-aarch64.pkg.tar.zst"));
  assert.ok(!releaseAssets("linux-x64", "0.4.0-beta.3").some((asset) => asset.directory === "arch"));
});

test("only tagged builds with a valid fork secret configure updates", () => {
  const inputs = buildInputs(env);
  assert.equal(inputs.version, "0.4.0.3");
  assert.equal(inputs.update_channels, "stable=https://github.com/example/Winc/releases/latest/download");
  assert.equal(inputs.update_download_url, "https://github.com/example/Winc/releases/latest");
  assert.equal(inputs.remote_servers_url, "https://github.com/example/Winc/releases/download/v0.4.0-svn.3");
  assert.equal(inputs.extra_arches, '["x64"]');
  const arm64 = buildInputs({ ...env, INCLUDE_ARM64: "true" });
  assert.equal(arm64.extra_arches, '["x64","arm64"]');
  assert.equal(arm64.update_channels, inputs.update_channels);
  assert.equal(Buffer.from(inputs.update_public_key, "base64").length, 32);
  assert.ok(!JSON.stringify(inputs).includes(env.WINC_UPDATE_PRIVATE_KEY));
  const disabled = buildInputs({ ...env, WINC_UPDATE_PRIVATE_KEY: " " });
  assert.deepEqual(disabled, {
    version: "0.4.0.3", update_channels: "", update_public_key: "", update_download_url: "",
    remote_servers_url: "", extra_arches: '["x64"]',
  });
  const branch = buildInputs({ ...env, GITHUB_REF_TYPE: "branch", GITHUB_REF_NAME: "dev", INCLUDE_ARM64: "true" });
  assert.equal(branch.version, "");
  assert.equal(branch.update_channels, "");
  assert.equal(branch.extra_arches, '["x64","arm64"]');
  assert.throws(() => buildInputs({ ...env, WINC_UPDATE_PRIVATE_KEY: "invalid" }), /32-byte/);
  assert.throws(() => buildInputs({ ...env, GITHUB_REPOSITORY: "DEEIX-AI/Winc" }), /personal fork/);
});

test("all six feeds contain verified signatures for their specific update assets", () => {
  const folder = mkdtempSync(join(tmpdir(), "winc-release-test-"));
  try {
    const { version, update_public_key: publicKey } = buildInputs(env);
    const signingEnv = { ...env, WINC_BUILD_VERSION: version, WINC_UPDATE_PUBLIC_KEY: publicKey };
    const key = verificationKey(publicKey);
    const files = [
      "appcast-macos-arm64.xml", "appcast-macos-x86_64.xml", "appcast-linux.xml", "appcast-linux-arm64.xml",
      "appcast-windows.xml", "appcast-windows-arm64.xml",
    ];
    assert.equal(releasePlatforms.length, files.length);
    for (const [index, platform] of releasePlatforms.entries()) {
      const specs = releaseAssets(platform, version);
      for (const spec of specs.filter((asset) => asset.update)) {
        writeFileSync(join(folder, spec.name), `test package: ${spec.name}`);
      }
      const { feed, packages, path } = makeAppcast(platform, folder, signingEnv);
      assert.equal(path, join(folder, files[index]));
      assert.ok(verifyFeed(feed, key));
      assert.ok(!verifyFeed(feed.replace("0.4.0.3", "0.4.0.9"), key));
      assert.equal(packages.length, platform.startsWith("windows-") ? 2 : 1);
      const os = platform.split("-")[0];
      const arch = platform.endsWith("-x64") ? "x86_64" : os === "macos" ? "arm64" : "aarch64";
      for (const { asset, file, signature, length } of packages) {
        assert.ok(feed.includes(`url="https://github.com/example/Winc/releases/download/v0.4.0-svn.3/${asset.name}" length="${length}"`));
        assert.ok(feed.includes(`sparkle:os="${os}" arch="${arch}"`));
        assert.ok(feed.includes(`sparkle:edSignature="${signature}"`));
        if (platform.startsWith("windows-")) assert.ok(feed.includes(`installer="${asset.directory}"`));
        assert.ok(verify(null, readFileSync(file), key, Buffer.from(signature, "base64")));
        assert.ok(!verify(null, Buffer.from("changed package"), key, Buffer.from(signature, "base64")));
      }
    }
    assert.throws(() => makeAppcast("linux-x64", folder, { ...signingEnv, WINC_UPDATE_PUBLIC_KEY: "wrong" }), /public key/);
    assert.throws(() => makeAppcast("linux-x64", folder, { ...signingEnv, WINC_BUILD_VERSION: "0.4.0.4" }), /release tag/);
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});
