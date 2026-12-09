import { readFile } from "node:fs/promises";
import { createRequire, SourceMap } from "node:module";

const adapters = ["vite", "rollup", "rolldown", "esbuild", "webpack", "rspack", "bun", "farm"];

for (const adapter of adapters) {
  const module = await import(`react-email-compiler/${adapter}`);
  if (typeof module.default !== "function") {
    throw new TypeError(`react-email-compiler/${adapter} does not export a plugin factory`);
  }
}

const runtime = await import(new URL("../dist/runtime.mjs", import.meta.url));
const value = runtime.compiledEmailValue("<p>ok</p>", () => "ok");
const result = await runtime.renderEmailValue(value);
if (result !== "<p>ok</p>") throw new Error("Internal runtime build is invalid");

const runtimeSource = await readFile(new URL("../dist/runtime.mjs", import.meta.url), "utf8");
if (/from\s*["'](?:react|react-dom|react-email|@react-email\/render)/.test(runtimeSource)) {
  throw new Error("The generated runtime imports React or React Email");
}

console.log("verified package exports and React-free runtime");

const { compileEmailModule } = await import("react-email-compiler");
const unicode = "café 🌈 \ud800";
const { code, map } = await compileEmailModule(
  `export function Email({ name }) { return <p>Hi, {name ?? <>guest &amp; friend</>}. ${unicode}</p>; }`,
  "Smoke.email.tsx",
  { runtimeModule: new URL("../dist/runtime.mjs", import.meta.url).href },
);
const { Email } = await import(`data:text/javascript;base64,${Buffer.from(code).toString("base64")}`);
const compiled = Email({ name: "<Ada>" });
if (
  await runtime.renderEmailValue(compiled) !== `<p>Hi, &lt;Ada&gt;. ${unicode}</p>` ||
  await runtime.renderEmailValue(Email({})) !== `<p>Hi, guest &amp; friend. ${unicode}</p>` ||
  !runtime.toPlainTextEmailValue(compiled).includes(`Hi, <Ada>. ${unicode}`) ||
  !map?.mappings
) {
  throw new Error("Packaged WebAssembly compiler produced an invalid result");
}

// Exercise a valid expression deeper than the JSON parser's default nesting limit.
const depth = 150;
await compileEmailModule(
  `export function Email({ ready }) {
    return <p>{${"ready ? ".repeat(depth)}"ok"${' : "fallback"'.repeat(depth)}}</p>;
  }`,
  "Deep.email.tsx",
);

// Verify the production API uses Oxc for a module with an aliased input and
// a lexical shadow. Comparing with the direct Wasm result detects fallback.
const oxcSource = `
  import { Text as Label } from "react-email";
  function Local({ children }) { return <strong>{children}</strong>; }
  function Shadow({ Label, label }) { return <Label>{label}</Label>; }
  export function NativeEmail({ label }) {
    return <><i title="&copy;">&copy; &#x1F600; &#xD800;</i><Label>🌈</Label><Shadow Label={Local} label={label} /></>;
  }
`;
const oxcId = "Native.email.tsx";
const runtimeModule = new URL("../dist/runtime.mjs", import.meta.url).href;
const wasm = createRequire(import.meta.url)("../dist/email_compiler.cjs");
const { try_compile_module } = wasm;
const native = try_compile_module(oxcSource, oxcId, JSON.stringify({
  runtimeModule, renderStaticPrimitives: false, tailwind: false, evaluate: false,
}));
const nativeOutput = await compileEmailModule(oxcSource, oxcId, {
  runtimeModule, renderStaticPrimitives: false,
});
if (!native || nativeOutput.code !== JSON.parse(native).code || !nativeOutput.map?.mappings) {
  throw new Error("Packaged compiler did not use the Oxc module pass");
}
const { NativeEmail } = await import(`data:text/javascript;base64,${Buffer.from(nativeOutput.code).toString("base64")}`);
const nativeValue = NativeEmail({ label: "<Ada>" });
if (
  !String(nativeValue).startsWith('<i title="©">© 😀 \ud800</i>') ||
  !String(nativeValue).endsWith("<strong>&lt;Ada&gt;</strong>") ||
  !runtime.toPlainTextEmailValue(nativeValue).includes("<Ada>")
) {
  throw new Error("Oxc module pass produced invalid HTML or plain text");
}

const mappingSource = "export function MapEmail({ value }) { return <p>🌈 {value}</p>; }";
const mapping = await compileEmailModule(mappingSource, "Mapping.email.tsx");
const lines = mapping.code.split("\n");
const line = lines.findIndex((line) => line.includes("__reactEmailEscape(value)"));
const column = line < 0 ? -1 : lines[line].lastIndexOf("value");
if (
  line < 0 || column < 0 || !mapping.map ||
  new SourceMap(mapping.map).findEntry(line, column).originalColumn !== mappingSource.lastIndexOf("value")
) {
  throw new Error("Oxc source map lost the UTF-16 column after an astral character");
}

const hostedSource = `
  import { Markdown, Tailwind, Text } from "react-email";
  export function HostedEmail({ className = "p-4" }) {
    return <Tailwind><Text className={className}>Hello</Text><Markdown>{"# Host"}</Markdown></Tailwind>;
  }
`;
let emittedHostedCode;
wasm.try_compile_module = (...args) => {
  const result = try_compile_module(...args);
  if (result && JSON.parse(args[2]).host) emittedHostedCode = JSON.parse(result).code;
  return result;
};
let hosted;
try {
  hosted = await compileEmailModule(hostedSource, "Hosted.email.tsx", { runtimeModule, tailwindConfig: {} });
} finally {
  wasm.try_compile_module = try_compile_module;
}
if (hosted.code !== emittedHostedCode) throw new Error("Hosted template fell back to Babel");
const { HostedEmail } = await import(`data:text/javascript;base64,${Buffer.from(hosted.code).toString("base64")}`);
const hostedValue = HostedEmail({});
if (!String(hostedValue).includes("padding:1rem") || !String(hostedValue).includes(">Host</h1>")) {
  throw new Error("Oxc host analysis lost a Tailwind class or a Markdown shell");
}

console.log("verified packaged WebAssembly, Oxc compilation, and build-time host analysis");

const invalidSource = 'const emoji = "🌈"; import Email from "react-email";';
const invalidId = "Invalid.email.tsx";
const invalidPlan = wasm.plan_module(invalidSource, invalidId, JSON.stringify({
  runtimeModule, renderStaticPrimitives: true, tailwind: false, evaluate: false,
}));
const expectedDiagnostic = "Namespace and default imports from react-email are not supported";
if (!invalidPlan || JSON.parse(invalidPlan).diagnostic?.message !== expectedDiagnostic) {
  throw new Error("Oxc did not report the invalid React Email import");
}
try {
  await compileEmailModule(invalidSource, invalidId);
  throw new Error("Expected an invalid React Email import error");
} catch (error) {
  if (
    error?.name !== "EmailCompilerError" ||
    error.location?.column !== invalidSource.indexOf("Email") + 1
  ) throw error;
}
