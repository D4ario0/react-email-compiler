import traverse from "@babel/traverse";
import * as t from "@babel/types";
import { lowerJsx } from "./jsx";
import { jsxAttributeExpression, jsxNameToString, nodeLocationKey } from "./jsx-utils";

function compileTextProps(
  attributes: Array<t.JSXAttribute | t.JSXSpreadAttribute>,
  id: string,
): t.ObjectExpression {
  const properties: Array<t.ObjectProperty | t.SpreadElement> = [];
  for (const attribute of attributes) {
    if (t.isJSXSpreadAttribute(attribute)) {
      properties.push(t.spreadElement(attribute.argument));
      continue;
    }
    const name = jsxNameToString(attribute.name);
    if (["className", "key", "ref", "dangerouslySetInnerHTML"].includes(name)) continue;
    properties.push(t.objectProperty(t.stringLiteral(name), jsxAttributeExpression(attribute, id)));
  }
  return t.objectExpression(properties);
}

export function lowerTextAst(
  ast: t.File,
  id: string,
  reactEmailBindings: Map<string, string>,
  importedBindings: Map<string, string>,
  staticPrimitiveText: Map<string, string>,
): void {
  const context = { id, text: true, reactEmailBindings, importedBindings };
  traverse(ast, {
    JSXElement: {
      exit(path) {
        const staticText = staticPrimitiveText.get(nodeLocationKey(path.node) ?? "");
        if (staticText !== undefined) {
          path.replaceWith(t.stringLiteral(staticText));
          return;
        }

        const { attributes } = path.node.openingElement;
        path.replaceWith(lowerJsx(path, {
          ...context,
          props: () => compileTextProps(attributes, id),
        }));
      },
    },
    JSXFragment: {
      exit(path) {
        path.replaceWith(lowerJsx(path, context));
      },
    },
  });
}

export function extractTextFunctions(
  ast: t.File,
  componentNames: Set<string>,
): t.FunctionDeclaration[] {
  const functions: t.FunctionDeclaration[] = [];
  for (const statement of ast.program.body) {
    const declaration =
      t.isExportNamedDeclaration(statement) || t.isExportDefaultDeclaration(statement)
        ? statement.declaration
        : statement;
    if (!t.isFunctionDeclaration(declaration) || !declaration.id) continue;
    if (!componentNames.has(declaration.id.name)) continue;

    const clone = t.cloneNode(declaration, true);
    clone.id = t.identifier(`${declaration.id.name}$text`);
    functions.push(clone);
  }
  return functions;
}
