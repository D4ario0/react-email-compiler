import { CompilationSession } from "../session";
import { EmailCompilerError } from "./errors";
import { compileWithOxc } from "./oxc";
import type { CompileResult, CompilerOptions } from "./types";

export { EmailCompilerError } from "./errors";
export type { CompileResult, CompilerOptions } from "./types";

export async function compileEmailModule(
  code: string,
  id: string,
  options: CompilerOptions = {},
): Promise<CompileResult> {
  if (!/\.email\.tsx(?:\?.*)?$/.test(id)) {
    throw new EmailCompilerError("Only .email.tsx modules can be compiled", id);
  }

  const session = options.compilationSession ?? new CompilationSession();
  session.beginModule();

  const native = await compileWithOxc(code, id, options, session);
  if (native) return native;

  const { compileCompatibilityModule } = await import("./compatibility");
  return compileCompatibilityModule(code, id, options, session);
}
