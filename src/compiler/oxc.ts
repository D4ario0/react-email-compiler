import * as ReactEmail from "react-email";
import { evaluateEmailModule, renderEmailModuleExport, type EvaluatedEmailRender } from "../evaluator";
import type { CompilationSession } from "../session";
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

function readResult(output: CompiledModule): CompileResult {
  return { code: output.code, map: JSON.parse(output.map) as CompileResult["map"] };
}

function serializeStaticImports(imports: Analysis["staticImports"]): HostData["staticBindings"] | undefined {
  const bindings = Object.create(null) as HostData["staticBindings"];
  for (const [local, imported] of imports) {
    const value = (ReactEmail as unknown as Record<string, unknown>)[imported];
    if (!value || typeof value !== "object") return undefined;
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
  // Oxc takes UTF-8. Keep raw lone surrogates on the compatibility path.
  if (/[\uD800-\uDFFF]/u.test(code)) return undefined;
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
  if ("code" in analysis) return readResult(analysis);
  const staticBindings = serializeStaticImports(analysis.staticImports);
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
    requests = JSON.parse(prepared) as PrimitiveRequest[];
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
  return { ...readResult(JSON.parse(result) as CompiledModule), ...(evaluatedModule ? { evaluatedModule } : {}) };
}
