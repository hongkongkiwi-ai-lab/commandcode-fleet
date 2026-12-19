#!/usr/bin/env node
import { spawnSync } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { fileURLToPath } from "node:url"

const PACKAGE_ROOT = path.dirname(path.dirname(fileURLToPath(import.meta.url)))
const RELEASE_REPO = "hongkongkiwi-ai-lab/commandcode-fleet"

function packageVersion() {
  try {
    return JSON.parse(fs.readFileSync(path.join(PACKAGE_ROOT, "package.json"), "utf8")).version
  } catch {
    return "0.3.0"
  }
}

function targetAsset() {
  const platform = process.platform
  const arch = process.arch
  const targets = {
    "linux/x64": "x86_64-unknown-linux-musl",
    "linux/arm64": "aarch64-unknown-linux-musl",
    "darwin/arm64": "aarch64-apple-darwin",
    "darwin/x64": "x86_64-apple-darwin",
    "win32/x64": "x86_64-pc-windows-msvc",
  }
  const triple = targets[`${platform}/${arch}`]
  if (!triple) throw new Error(`unsupported platform: ${platform}/${arch}`)
  return {
    asset: `commandcode-fleet-v${packageVersion()}-${triple}.tar.gz`,
    binary: platform === "win32" ? "commandcode-fleet.exe" : "commandcode-fleet",
  }
}

async function downloadBinary(version, target) {
  const cacheRoot = process.env.COMMANDCODE_FLEET_HOME || path.join(os.homedir(), ".cache", "commandcode-fleet", "bin")
  const versionDir = path.join(cacheRoot, version)
  const binaryPath = path.join(versionDir, target.binary)
  if (fs.existsSync(binaryPath)) return binaryPath
  fs.mkdirSync(versionDir, { recursive: true })
  const url = `https://github.com/${RELEASE_REPO}/releases/download/v${version}/${target.asset}`
  const response = await fetch(url, { redirect: "follow" })
  if (!response.ok) {
    throw new Error(`failed to download ${url}: HTTP ${response.status}`)
  }
  const archivePath = path.join(versionDir, target.asset)
  fs.writeFileSync(archivePath, Buffer.from(await response.arrayBuffer()))
  const result = spawnSync("tar", ["-xzf", archivePath, "-C", versionDir], { stdio: "inherit" })
  fs.rmSync(archivePath, { force: true })
  if (result.status !== 0) throw new Error(`failed to extract ${target.asset}`)
  if (!fs.existsSync(binaryPath)) {
    const fallback = path.join(versionDir, "commandcode-fleet")
    if (fs.existsSync(fallback)) {
      fs.renameSync(fallback, binaryPath)
    } else {
      throw new Error(`binary ${target.binary} missing from ${target.asset}`)
    }
  }
  if (process.platform !== "win32") fs.chmodSync(binaryPath, 0o755)
  return binaryPath
}

async function main() {
  const override = process.env.COMMANDCODE_FLEET_BINARY
  const target = targetAsset()
  const binary = override && override.trim() ? override.trim() : await downloadBinary(packageVersion(), target)
  const result = spawnSync(binary, process.argv.slice(2), { stdio: "inherit" })
  if (result.error) {
    console.error(`commandcode-fleet: ${result.error.message}`)
    process.exit(1)
  }
  process.exit(result.status ?? 1)
}

main().catch((error) => {
  console.error(`commandcode-fleet: ${error instanceof Error ? error.message : String(error)}`)
  process.exit(1)
})
