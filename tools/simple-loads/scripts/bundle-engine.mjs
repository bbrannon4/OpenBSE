// Build the OpenBSE engine and copy it into src-tauri/binaries so the desktop
// app bundles it (Tauri picks up `binaries/openbse*` as a resource).
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "..", "..", "..");
const exe = process.platform === "win32" ? "openbse.exe" : "openbse";

execFileSync("cargo", ["build", "--release", "-p", "openbse-cli"], { cwd: repoRoot, stdio: "inherit" });

const built = join(repoRoot, "target", "release", exe);
if (!existsSync(built)) {
  console.error(`Engine not found at ${built}`);
  process.exit(1);
}
const dest = join(here, "..", "src-tauri", "binaries", exe);
copyFileSync(built, dest);
console.log(`Bundling engine: ${dest}`);
