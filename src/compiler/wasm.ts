import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

interface WasmCompiler {
  try_compile_module(source: string, filename: string, options: string): string | undefined;
  plan_module(source: string, filename: string, options: string): string | undefined;
  prepare_primitives(source: string, options: string): string | undefined;
}

const require = createRequire(import.meta.url);
const bindings = import.meta.url.endsWith("/src/compiler/wasm.ts")
  ? "../../rust/generated/email_compiler.cjs"
  : "./email_compiler.cjs";
let compiler: WasmCompiler | undefined;

export function getWasmCompiler(): WasmCompiler {
  return compiler ??= require(fileURLToPath(new URL(bindings, import.meta.url))) as WasmCompiler;
}
