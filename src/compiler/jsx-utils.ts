import * as t from "@babel/types";
import { EmailCompilerError } from "./errors";
import { decodeText, getWasmCompiler } from "./wasm";

export function cleanJsxText(value: string, escape = false): string {
  const units = Uint16Array.from({ length: value.length }, (_, index) => value.charCodeAt(index));
  return decodeText(getWasmCompiler().normalize_jsx_text(units, escape));
}

export function jsxNameToString(
  name: t.JSXIdentifier | t.JSXMemberExpression | t.JSXNamespacedName,
): string {
  if (t.isJSXIdentifier(name)) return name.name;
  if (t.isJSXMemberExpression(name)) {
    return `${jsxNameToString(name.object)}.${jsxNameToString(name.property)}`;
  }
  return `${name.namespace.name}:${name.name.name}`;
}

export function nodeLocationKey(node: t.Node): string | undefined {
  if (node.start === null || node.start === undefined) return undefined;
  if (node.end === null || node.end === undefined) return undefined;
  return `${node.start}:${node.end}`;
}

export function jsxAttributeExpression(
  attribute: t.JSXAttribute,
  id: string,
): t.Expression {
  if (!attribute.value) return t.booleanLiteral(true);
  if (t.isStringLiteral(attribute.value)) return t.stringLiteral(attribute.value.value);
  if (t.isJSXElement(attribute.value) || t.isJSXFragment(attribute.value)) {
    throw new EmailCompilerError("Internal error: JSX attribute value was not lowered", id, attribute.value);
  }
  if (t.isJSXEmptyExpression(attribute.value.expression)) return t.booleanLiteral(true);
  if (!t.isExpression(attribute.value.expression)) {
    throw new EmailCompilerError("Unsupported JSX attribute expression", id, attribute.value.expression);
  }
  return attribute.value.expression;
}
