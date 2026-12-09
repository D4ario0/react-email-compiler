import type { TailwindConfig } from "react-email";
import type { EvaluatedEmailModule, EvaluateEmailModuleOptions } from "../evaluator";
import type { CompilationSession } from "../session";

export interface CompilerOptions {
  evaluateModule?: boolean | EvaluateEmailModuleOptions;
  discoverExports?: boolean;
  preRenderStaticExports?: boolean;
  renderStaticPrimitives?: boolean;
  runtimeModule?: string;
  tailwindConfig?: TailwindConfig;
  compilationSession?: CompilationSession;
}

export interface CompileResult {
  code: string;
  evaluatedModule?: EvaluatedEmailModule;
  map: {
    version: number;
    file?: string;
    sourceRoot?: string;
    sources: string[];
    sourcesContent?: (string | null)[];
    names: string[];
    mappings: string;
  } | null;
}

export interface TailwindStyles {
  residualClassName?: string;
  style: Record<string, string>;
}

export interface PrimitiveShell {
  prefix: string;
  suffix: string;
  text?: string;
  consumesChildren?: boolean;
}
