import * as t from "@babel/types";
import { cleanJsxText } from "./jsx-utils";
import type { StaticValue } from "./types";

export function staticValue(expression: t.Expression): StaticValue {
  if (t.isStringLiteral(expression) || t.isNumericLiteral(expression) || t.isBooleanLiteral(expression)) {
    return { known: true, value: expression.value };
  }
  if (t.isNullLiteral(expression)) return { known: true, value: null };
  if (t.isTemplateLiteral(expression) && expression.expressions.length === 0) {
    return { known: true, value: expression.quasis[0]?.value.cooked ?? "" };
  }
  if (t.isUnaryExpression(expression) && ["+", "-"].includes(expression.operator)) {
    const argument = staticValue(expression.argument as t.Expression);
    if (!argument.known || typeof argument.value !== "number") return { known: false };
    return { known: true, value: expression.operator === "-" ? -argument.value : argument.value };
  }
  if (t.isArrayExpression(expression)) {
    const values: unknown[] = [];
    for (const element of expression.elements) {
      if (!element || t.isSpreadElement(element)) return { known: false };
      const item = staticValue(element);
      if (!item.known) return { known: false };
      values.push(item.value);
    }
    return { known: true, value: values };
  }
  if (t.isObjectExpression(expression)) {
    const value: Record<string, unknown> = {};
    for (const property of expression.properties) {
      if (!t.isObjectProperty(property) || property.computed) return { known: false };
      const key = t.isIdentifier(property.key)
        ? property.key.name
        : t.isStringLiteral(property.key) || t.isNumericLiteral(property.key)
          ? String(property.key.value)
          : undefined;
      if (!key || !t.isExpression(property.value)) return { known: false };
      const item = staticValue(property.value);
      if (!item.known) return { known: false };
      value[key] = item.value;
    }
    return { known: true, value };
  }
  return { known: false };
}

export function staticStringChildren(children: t.JSXElement["children"]): string | undefined {
  let result = "";
  for (const child of children) {
    if (t.isJSXText(child)) {
      result += cleanJsxText(child.value);
      continue;
    }
    if (!t.isJSXExpressionContainer(child)) return undefined;
    if (t.isJSXEmptyExpression(child.expression)) continue;
    if (!t.isExpression(child.expression)) return undefined;

    const value = staticValue(child.expression);
    if (!value.known || typeof value.value !== "string") return undefined;
    result += value.value;
  }
  return result;
}

