import { createHash } from "node:crypto";
import { createElement, type ElementType } from "react";
import * as ReactEmail from "react-email";
import type { CompilationSession } from "../session";
import { renderWithReactModuleEnvironment } from "./react-render-boundary";
import type { PrimitiveShell, TailwindStyles } from "./types";

function normalizeReactShell(html: string): string {
  return html
    .replace(/^<!DOCTYPE[^>]*>/, "")
    .replaceAll("<!--$-->", "")
    .replaceAll("<!--/$-->", "")
    .replaceAll("<!--html-->", "")
    .replaceAll("<!--head-->", "")
    .replaceAll("<!--body-->", "")
    .replaceAll("<!-- -->", "");
}

export function renderPrimitiveShell(
  primitive: string,
  props: unknown,
  session: CompilationSession,
  staticChildren?: string,
): Promise<PrimitiveShell | undefined> {
  if (["Html", "Preview", "Tailwind"].includes(primitive)) return Promise.resolve(undefined);
  if (!props || typeof props !== "object") return Promise.resolve(undefined);

  const cacheKey = `${primitive}:${JSON.stringify(props)}:${staticChildren ?? ""}`;
  return session.memoize("primitive-shell", cacheKey, async () => {
    const component = (ReactEmail as unknown as Record<string, unknown>)[primitive];
    if (!component) return undefined;
    const marker = `__REACT_EMAIL_COMPILER_CHILD_${createHash("sha1").update(cacheKey).digest("hex").slice(0, 12)}__`;
    const element = ["Hr", "Img", "Font", "CodeBlock"].includes(primitive)
      ? createElement(component as ElementType, props as Record<string, unknown>)
      : createElement(
          component as ElementType,
          props as Record<string, unknown>,
          primitive === "Markdown" ? staticChildren : marker,
        );
    const html = normalizeReactShell(
      await renderWithReactModuleEnvironment(() => ReactEmail.render(element)),
    );
    const markerIndex = html.indexOf(marker);
    if (markerIndex < 0) {
      const text = primitive === "Markdown" || primitive === "CodeBlock"
        ? ReactEmail.toPlainText(html)
        : undefined;
      return { prefix: html, suffix: "", consumesChildren: true, ...(text === undefined ? {} : { text }) };
    }
    if (html.indexOf(marker, markerIndex + marker.length) >= 0) return undefined;
    return {
      prefix: html.slice(0, markerIndex),
      suffix: html.slice(markerIndex + marker.length),
    };
  });
}

export async function compileTailwindStyles(
  classNames: Set<string>,
  config: ReactEmail.TailwindConfig | undefined,
  session: CompilationSession,
): Promise<Map<string, TailwindStyles>> {
  if (!config || classNames.size === 0) return new Map();

  const cacheKey = createHash("sha256")
    .update(
      JSON.stringify(config, (_key, value) =>
        typeof value === "function" ? value.toString() : value,
      ),
    )
    .update("\0")
    .update([...classNames].sort().join("\0"))
    .digest("hex");

  return session.memoize("tailwind-styles", cacheKey, async () => {
    const result = new Map<string, TailwindStyles>();
    const setup = await ReactEmail.setupTailwind({ config });
    const classGroups = new Map([...classNames].map((className) => [
      className, className.trim().split(/\s+/).filter(Boolean),
    ]));
    const utilities = new Set([...classGroups.values()].flat());
    setup.addUtilities([...utilities]);
    const styleSheet = setup.getStyleSheet();
    ReactEmail.sanitizeStyleSheet(styleSheet);
    const residualUtilities = new Set(
      [...utilities].filter((name) => Object.keys(ReactEmail.inlineStyles(styleSheet, [name])).length === 0),
    );

    for (const [className, names] of classGroups) {
      const style = ReactEmail.inlineStyles(styleSheet, names);
      const residual = names.filter((name) => residualUtilities.has(name));
      result.set(className, {
        ...(residual.length > 0 ? { residualClassName: residual.join(" ") } : {}),
        style,
      });
    }

    return result;
  });
}

