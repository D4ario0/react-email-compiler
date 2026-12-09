import type { NodePath } from "@babel/traverse";
import * as t from "@babel/types";
import { concatIR, expressionIR, generateIR, staticIR } from "../ir";
import { isEmailComponentImport } from "./components";
import {
  RUNTIME_BUTTON, RUNTIME_ELEMENT, RUNTIME_ESCAPE, RUNTIME_HTML, RUNTIME_IMG, RUNTIME_PREVIEW,
  RUNTIME_PRIMITIVE, RUNTIME_RAW, RUNTIME_SECTION, RUNTIME_TEXT_COMPONENT, RUNTIME_TEXT_ELEMENT,
  RUNTIME_TEXT_PRIMITIVE, RUNTIME_TEXT_VALUE,
} from "./constants";
import { EmailCompilerError } from "./errors";
import { cleanJsxText, jsxNameToString } from "./jsx-utils";
import type { PrimitiveShell } from "./types";

function memberExpressionFromJsx(name: t.JSXMemberExpression): t.MemberExpression {
  const object = t.isJSXIdentifier(name.object)
    ? t.identifier(name.object.name)
    : memberExpressionFromJsx(name.object);
  return t.memberExpression(object, t.identifier(name.property.name));
}

function propertyKeyName(property: t.TSPropertySignature): string | undefined {
  if (t.isIdentifier(property.key)) return property.key.name;
  if (t.isStringLiteral(property.key)) return property.key.value;
  return undefined;
}

function containsReactNode(node: t.Node | null | undefined): boolean {
  if (!node) return false;
  if (t.isTSTypeReference(node)) {
    if (t.isIdentifier(node.typeName) && node.typeName.name === "ReactNode") return true;
    if (
      t.isTSQualifiedName(node.typeName) &&
      t.isIdentifier(node.typeName.left) &&
      node.typeName.left.name === "React" &&
      node.typeName.right.name === "ReactNode"
    ) {
      return true;
    }
  }

  const keys = t.VISITOR_KEYS[node.type] ?? [];
  return keys.some((key) => {
    const child = (node as unknown as Record<string, unknown>)[key];
    return Array.isArray(child)
      ? child.some((entry) => t.isNode(entry) && containsReactNode(entry))
      : t.isNode(child) && containsReactNode(child);
  });
}

export function collectReactNodeTypes(program: t.Program): Map<string, Set<string>> {
  const result = new Map<string, Set<string>>();

  for (const statement of program.body) {
    const declaration = t.isExportNamedDeclaration(statement) ? statement.declaration : statement;
    let members: Array<t.TSTypeElement> | undefined;
    let declarationName: string | undefined;
    if (t.isTSTypeAliasDeclaration(declaration) && t.isTSTypeLiteral(declaration.typeAnnotation)) {
      members = declaration.typeAnnotation.members;
      declarationName = declaration.id.name;
    } else if (t.isTSInterfaceDeclaration(declaration)) {
      members = declaration.body.body;
      declarationName = declaration.id.name;
    }
    if (!members || !declarationName) continue;

    const names = new Set<string>();
    for (const member of members) {
      if (!t.isTSPropertySignature(member) || !containsReactNode(member.typeAnnotation?.typeAnnotation)) continue;
      const name = propertyKeyName(member);
      if (name) names.add(name);
    }
    result.set(declarationName, names);
  }

  return result;
}

function safeBindingsForFunction(path: NodePath, reactNodeTypes: Map<string, Set<string>>): Set<string> {
  const functionPath = path.getFunctionParent();
  if (!functionPath) return new Set();
  const parameter = functionPath.node.params[0];
  if (!t.isObjectPattern(parameter)) return new Set();

  const annotation = parameter.typeAnnotation?.typeAnnotation;
  const safeProperties = new Set<string>(["children"]);
  if (t.isTSTypeReference(annotation) && t.isIdentifier(annotation.typeName)) {
    for (const property of reactNodeTypes.get(annotation.typeName.name) ?? []) {
      safeProperties.add(property);
    }
  }

  const bindings = new Set<string>();
  for (const property of parameter.properties) {
    if (!t.isObjectProperty(property)) continue;
    const key = t.isIdentifier(property.key)
      ? property.key.name
      : t.isStringLiteral(property.key)
        ? property.key.value
        : undefined;
    if (!key || !safeProperties.has(key)) continue;

    if (t.isIdentifier(property.value)) bindings.add(property.value.name);
    if (t.isAssignmentPattern(property.value) && t.isIdentifier(property.value.left)) bindings.add(property.value.left.name);
  }

  return bindings;
}

interface LoweringContext {
  id: string;
  text?: boolean;
  reactEmailBindings: Map<string, string>;
  importedBindings: Map<string, string>;
  reactNodeTypes?: Map<string, Set<string>>;
  generated?: WeakSet<t.Node>;
  shell?: PrimitiveShell | undefined;
  props?: () => t.ObjectExpression;
}

const primitiveRenderers: ReadonlyMap<string, string> = new Map([
  ["Button", RUNTIME_BUTTON],
  ["Html", RUNTIME_HTML],
  ["Img", RUNTIME_IMG],
  ["Preview", RUNTIME_PREVIEW],
  ["Section", RUNTIME_SECTION],
]);

function call(name: string, args: t.Expression[]): t.CallExpression {
  return t.callExpression(t.identifier(name), args);
}

function concat(parts: t.Expression[]): t.Expression {
  return generateIR(concatIR(parts.map((part) =>
    t.isStringLiteral(part) ? staticIR(part.value) : expressionIR(part),
  )));
}

export function lowerJsx(
  path: NodePath<t.JSXElement | t.JSXFragment>,
  context: LoweringContext,
): t.Expression {
  const { id, generated, shell, text = false } = context;
  const safeBindings = context.reactNodeTypes && safeBindingsForFunction(path, context.reactNodeTypes);

  function lowerDynamic(expression: t.Expression): t.Expression {
    if (text) return call(RUNTIME_TEXT_VALUE, [expression]);
    if (generated?.has(expression)) return expression;
    if (t.isIdentifier(expression) && safeBindings?.has(expression.name)) {
      return call(RUNTIME_RAW, [expression]);
    }
    if (t.isConditionalExpression(expression)) {
      return t.conditionalExpression(
        expression.test, lowerDynamic(expression.consequent), lowerDynamic(expression.alternate),
      );
    }
    if (t.isLogicalExpression(expression, { operator: "&&" })) {
      return t.conditionalExpression(expression.left, lowerDynamic(expression.right), t.stringLiteral(""));
    }
    if (t.isLogicalExpression(expression, { operator: "??" })) {
      const value = t.identifier("__nullishValue");
      return t.callExpression(t.arrowFunctionExpression([value], t.conditionalExpression(
        t.binaryExpression("!=", value, t.nullLiteral()),
        lowerDynamic(value),
        lowerDynamic(expression.right),
      )), [expression.left]);
    }
    if (
      t.isCallExpression(expression) && t.isMemberExpression(expression.callee) &&
      t.isIdentifier(expression.callee.property, { name: "map" })
    ) {
      const callback = expression.arguments[0];
      if (
        (t.isArrowFunctionExpression(callback) || t.isFunctionExpression(callback)) &&
        t.isExpression(callback.body) && generated?.has(callback.body)
      ) {
        return call(RUNTIME_RAW, [expression]);
      }
    }
    return call(RUNTIME_ESCAPE, [expression]);
  }

  const parts: t.Expression[] = [];
  for (const child of path.node.children as t.Node[]) {
    if (t.isExpression(child)) {
      parts.push(lowerDynamic(child));
    } else if (t.isJSXText(child)) {
      parts.push(t.stringLiteral(cleanJsxText(child.value, !text)));
    } else if (t.isJSXSpreadChild(child)) {
      throw new EmailCompilerError("JSX spread children are not supported", id, child);
    } else if (t.isJSXExpressionContainer(child)) {
      if (t.isJSXEmptyExpression(child.expression)) continue;
      if (!t.isExpression(child.expression)) {
        throw new EmailCompilerError("Unsupported JSX child expression", id, child);
      }
      parts.push(lowerDynamic(child.expression));
    } else {
      throw new EmailCompilerError("Unsupported JSX child", id, child);
    }
  }

  const children = concat(parts);
  const name = t.isJSXElement(path.node) ? path.node.openingElement.name : undefined;
  const nameString = name ? jsxNameToString(name) : "";
  const props = () => context.props!();

  function lowerElement(): t.Expression {
    if (!name || (t.isJSXMemberExpression(name) && nameString === "React.Fragment")) return children;
    if (t.isJSXIdentifier(name)) {
      if (/^[a-z]/.test(nameString)) {
        return call(text ? RUNTIME_TEXT_ELEMENT : RUNTIME_ELEMENT, [t.stringLiteral(nameString), props(), children]);
      }
      const primitive = context.reactEmailBindings.get(nameString);
      if (primitive) {
        if (text) return call(RUNTIME_TEXT_PRIMITIVE, [t.stringLiteral(primitive), props(), children]);
        if (primitive === "Tailwind") return children;
        if (shell) {
          const prefix = t.stringLiteral(shell.prefix);
          const suffix = t.stringLiteral(shell.suffix);
          return concat(shell.consumesChildren ? [prefix, suffix] : [prefix, children, suffix]);
        }
        const renderer = primitiveRenderers.get(primitive);
        return renderer
          ? call(renderer, [props(), children])
          : call(RUNTIME_PRIMITIVE, [t.stringLiteral(primitive), props(), children]);
      }
      const importedFrom = context.importedBindings.get(nameString);
      if (importedFrom && !isEmailComponentImport(importedFrom)) {
        throw new EmailCompilerError(
          `Component <${nameString}> must be imported from another .email.tsx module`, id, name,
        );
      }
    } else if (text || !t.isJSXMemberExpression(name)) {
      const message = text ? "Unsupported JSX element in text renderer" : "Unsupported JSX element";
      throw new EmailCompilerError(`${message}: ${nameString}`, id, name);
    }

    const callee = t.isJSXMemberExpression(name) ? memberExpressionFromJsx(name) : t.identifier(nameString);
    const componentProps = props();
    componentProps.properties.push(t.objectProperty(t.identifier("children"), children));
    return text
      ? call(RUNTIME_TEXT_COMPONENT, [callee, componentProps])
      : t.callExpression(callee, [componentProps]);
  }

  const result = lowerElement();
  generated?.add(result);
  return result;
}
