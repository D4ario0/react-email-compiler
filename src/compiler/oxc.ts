import * as ReactEmail from "react-email";
import { evaluateEmailModule, renderEmailModuleExport, type EvaluatedEmailRender } from "../evaluator";
import type { CompilationSession } from "../session";
import { EmailCompilerError } from "./errors";
import { compileTailwindStyles, renderPrimitiveShell } from "./host";
import type { CompileResult, CompilerOptions, PrimitiveShell, TailwindStyles } from "./types";
import { getWasmCompiler } from "./wasm";

interface CompiledModule { code: string; map: string }

interface Analysis {
  classNames: string[];
  dynamicClasses: Record<number, string[]>;
  staticImports: [local: string, imported: string][];
  staticExports: string[];
  wantsShells: boolean;
  diagnostic: { message: string; offset: number | null } | null;
}

interface PrimitiveRequest {
  offset: number;
  primitive: string;
  props: Record<string, unknown>;
  children: string | null;
}

interface HostData {
  shells: Record<number, PrimitiveShell>;
  styles: Record<string, Omit<TailwindStyles, "style"> & { style: [string, string][] }>;
  dynamicClasses: Analysis["dynamicClasses"];
  staticRenders: Record<string, EvaluatedEmailRender>;
  staticBindings: Record<string, string>;
}

function throwDiagnostic(code: string, id: string, diagnostic: NonNullable<Analysis["diagnostic"]>): never {
  const { message, offset } = diagnostic;
  if (offset === null) throw new EmailCompilerError(message, id);
  const lines = Buffer.from(code).subarray(0, offset).toString("utf8").split(/\r\n|[\r\n\u2028\u2029]/);
  throw new EmailCompilerError(message, id, {
    loc: { start: { line: lines.length, column: lines.at(-1)!.length } },
  });
}

function readResult(output: CompiledModule): CompileResult {
  return { code: output.code, map: JSON.parse(output.map) as CompileResult["map"] };
}

function serializeStaticImports(imports: Analysis["staticImports"], id: string): HostData["staticBindings"] | undefined {
  const bindings = Object.create(null) as HostData["staticBindings"];
  for (const [local, imported] of imports) {
    const value = (ReactEmail as unknown as Record<string, unknown>)[imported];
    if (!value || typeof value !== "object") throw new EmailCompilerError(`Unsupported React Email primitive or value: ${imported}`, id);
    try {
      bindings[local] = JSON.stringify(value, (_key, entry: unknown) => {
        if (entry === null || typeof entry === "string" || typeof entry === "boolean") return entry;
        if (typeof entry === "number" && Number.isFinite(entry) && !Object.is(entry, -0)) return entry;
        if (Array.isArray(entry) || (
          typeof entry === "object" &&
          (Object.getPrototypeOf(entry) === Object.prototype || Object.getPrototypeOf(entry) === null)
        )) return entry;
        throw new TypeError("Static import requires compatibility compilation");
      });
    } catch {
      return undefined;
    }
  }
  return bindings;
}

export async function compileWithOxc(
  code: string,
  id: string,
  options: CompilerOptions,
  session: CompilationSession,
): Promise<CompileResult | undefined> {
  // Substitute only raw unpaired UTF-16 code units at Oxc’s UTF-8 boundary.
  const surrogatePattern = /[\uD800-\uDFFF]/gu;
  const substitutions = new Map<string, string>();
  let placeholder = 0xe000;
  const originalSource = code;
  code = code.replace(surrogatePattern, (unit) => {
    const existing = substitutions.get(unit);
    if (existing) return existing;
    while (placeholder <= 0xf8ff && originalSource.includes(String.fromCharCode(placeholder))) placeholder++;
    if (placeholder > 0xf8ff) throw new EmailCompilerError("Unable to encode template UTF-16", id);
    const token = String.fromCharCode(placeholder++);
    substitutions.set(unit, token);
    return token;
  });
  function finish(output: CompiledModule): CompileResult {
    const result = readResult(output);
    for (const [unit, token] of substitutions) {
      result.code = result.code.replaceAll(token, `\\u${unit.charCodeAt(0).toString(16)}`);
    }
    if (substitutions.size > 0 && result.map) result.map.sourcesContent = [originalSource];
    return result;
  }
  const wasm = getWasmCompiler();
  const compilerOptions = {
    runtimeModule: options.runtimeModule ?? "react-email-compiler/runtime",
    renderStaticPrimitives: options.renderStaticPrimitives !== false,
    tailwind: Boolean(options.tailwindConfig),
    evaluate: Boolean(options.evaluateModule) && (options.preRenderStaticExports !== false || options.discoverExports !== false),
    discoverExports: Boolean(options.discoverExports),
  };
  const plan = wasm.plan_module(code, id, JSON.stringify(compilerOptions));
  if (plan === undefined) return undefined;
  const analysis = JSON.parse(plan) as Analysis | CompiledModule;
  if ("code" in analysis) return finish(analysis);
  if (analysis.diagnostic) throwDiagnostic(code, id, analysis.diagnostic);
  const staticBindings = serializeStaticImports(analysis.staticImports, id);
  if (!staticBindings) return undefined;

  const styles = await compileTailwindStyles(new Set(analysis.classNames), options.tailwindConfig, session);
  const host: HostData = {
    shells: {},
    styles: Object.fromEntries([...styles].map(([name, style]) => [
      name, { ...style, style: Object.entries(style.style) },
    ])),
    dynamicClasses: analysis.dynamicClasses,
    staticRenders: {},
    staticBindings,
  };

  let requests: PrimitiveRequest[] = [];
  if (analysis.wantsShells) {
    const prepared = wasm.prepare_primitives(code, JSON.stringify({ ...compilerOptions, host }));
    if (prepared === undefined) return undefined;
    const output = JSON.parse(prepared) as PrimitiveRequest[] | { diagnostic: NonNullable<Analysis["diagnostic"]> };
    if (!Array.isArray(output)) throwDiagnostic(code, id, output.diagnostic);
    requests = output;
  }

  const evaluationOptions = typeof options.evaluateModule === "object" ? options.evaluateModule : undefined;
  const staticExports = options.preRenderStaticExports === false ? [] : analysis.staticExports;
  // Explicit export discovery can share the static renderer’s in-flight bundle.
  const evaluation = options.evaluateModule && (options.discoverExports ?? analysis.staticExports.length > 0)
    ? evaluateEmailModule(code, id, evaluationOptions)
    : undefined;
  const [evaluatedModule, renders] = await Promise.all([
    evaluation,
    Promise.all(staticExports.map(async (name) =>
      [name, await renderEmailModuleExport(code, id, name, {}, evaluationOptions)] as const,
    )),
    Promise.all(requests.map(async ({ offset, primitive, props, children }) => {
      const shell = await renderPrimitiveShell(primitive, props, session, children ?? undefined);
      if (shell) host.shells[offset] = shell;
    })),
  ]);
  host.staticRenders = Object.fromEntries(renders);

  const result = wasm.try_compile_module(code, id, JSON.stringify({ ...compilerOptions, host }));
  if (result === undefined) return undefined;
  const output = JSON.parse(result) as CompiledModule | { diagnostic: NonNullable<Analysis["diagnostic"]> };
  if ("diagnostic" in output) throwDiagnostic(code, id, output.diagnostic);
  return { ...finish(output), ...(evaluatedModule ? { evaluatedModule } : {}) };
}
