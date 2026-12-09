import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

interface WasmCompiler {
  try_compile_module(source: string, filename: string, options: string): string | undefined;
  plan_module(source: string, filename: string, options: string): string | undefined;
  prepare_primitives(source: string, options: string): string | undefined;
  normalize_jsx_text(value: Uint16Array, escape: boolean): Uint16Array;
}

const require = createRequire(import.meta.url);
const bindings = import.meta.url.endsWith("/src/compiler/wasm.ts")
  ? "../../rust/generated/email_compiler.cjs"
  : "./email_compiler.cjs";
let compiler: WasmCompiler | undefined;

export function getWasmCompiler(): WasmCompiler {
  return compiler ??= require(fileURLToPath(new URL(bindings, import.meta.url))) as WasmCompiler;
}

export function decodeText(value: Uint16Array): string {
  let result = "";
  for (let index = 0; index < value.length; index += 8192) {
    result += String.fromCharCode(...value.subarray(index, index + 8192));
  }
  return result;
}
