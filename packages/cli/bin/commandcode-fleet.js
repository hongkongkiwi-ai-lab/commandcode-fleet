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
    return "0.2.0"
  }
}

function targetAsset() {
  const platform = process.platform
  const arch = process.arch
  if (platform === "linux" && arch === "x64") return { asset: "commandcode-fleet-linux-x86_64.tar.gz", binary: "commandcode-fleet" }
  if (platform === "darwin" && arch === "arm64") return { asset: "commandcode-fleet-macos-arm64.tar.gz", binary: "commandcode-fleet" }
  if (platform === "darwin" && arch === "x64") return { asset: "commandcode-fleet-macos-x86_64.tar.gz", binary: "commandcode-fleet" }
  if (platform === "win32" && arch === "x64") return { asset: "commandcode-fleet-windows-x86_64.zip", binary: "commandcode-fleet.exe" }
  throw new Error(`unsupported platform: ${platform}/${arch}`)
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
  const result =
    process.platform === "win32"
      ? spawnSync("powershell", ["-NoProfile", "-Command", `Expand-Archive -Force -Path '${archivePath}' -DestinationPath '${versionDir}'`], { stdio: "inherit" })
      : spawnSync("tar", ["-xzf", archivePath, "-C", versionDir], { stdio: "inherit" })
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
