import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const generated = join(root, "rust/generated");
const target = join(root, "rust/target");
const assets = ["email_compiler.cjs", "email_compiler_bg.wasm"];

if (process.argv.includes("--copy-to-dist")) {
  for (const filename of assets) {
    copyFileSync(join(generated, filename), join(root, "dist", filename));
  }
} else {
  const temporary = mkdtempSync(join(tmpdir(), "email-compiler-wasm-"));
  try {
    execFileSync("cargo", [
      "build", "--locked", "--release", "--target", "wasm32-unknown-unknown",
      "--target-dir", target, "--manifest-path", "rust/Cargo.toml",
    ], { cwd: root, stdio: "inherit" });
    execFileSync("wasm-bindgen", [
      "--target", "nodejs", "--no-typescript", "--out-name", "email_compiler",
      "--out-dir", temporary,
      join(target, "wasm32-unknown-unknown/release/react_email_compiler_wasm.wasm"),
    ], { stdio: "inherit" });
    mkdirSync(generated, { recursive: true });
    copyFileSync(join(temporary, "email_compiler.js"), join(generated, assets[0]));
    copyFileSync(join(temporary, assets[1]), join(generated, assets[1]));
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
}
