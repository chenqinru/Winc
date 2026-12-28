// Read the source version, or print the effective build version when run directly.
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

export function workspaceVersion(directory = root) {
  const version = readFileSync(join(directory, "VERSION"), "utf8").trim();
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error(`VERSION is not a semantic version: ${version}`);
  }
  return version;
}

export function buildVersion(env = process.env) {
  const version = env.WINC_BUILD_VERSION?.trim();
  if (!version) return workspaceVersion();
  if (!/^\d+\.\d+\.\d+(?:\.\d+|(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)$/.test(version)) {
    throw new Error(`invalid WINC_BUILD_VERSION: ${version}`);
  }
  return version;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { console.log(buildVersion()); } catch (error) { console.error(error.message); process.exitCode = 1; }
}
