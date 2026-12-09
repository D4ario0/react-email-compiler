//! Module-level JSX lowering on Oxc's native AST.
use std::collections::{HashMap, HashSet};

use oxc_allocator::{Allocator, CloneIn, GetAllocator, ReplaceWith, TakeIn, Vec as ArenaVec};
use oxc_ast::{ast::*, builder::AstBuilder};
use oxc_ast_visit::{Visit, VisitMut, walk_mut};
use oxc_codegen::{Codegen, CodegenOptions};
use oxc_parser::Parser;
use oxc_semantic::{Scoping, SemanticBuilder};
use oxc_span::{GetSpan, GetSpanMut, SPAN, SourceType, Span};
use oxc_str::{JSStr, JSStrBuilder};
use oxc_syntax::{
    operator::{BinaryOperator, LogicalOperator},
    reference::ReferenceId,
    scope::ScopeFlags,
    symbol::SymbolId,
    xml_entities::{decode_entities, decode_entity},
};
use serde::{Deserialize, Serialize};

use crate::clean_text;

mod analysis;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    runtime_module: String,
    render_static_primitives: bool,
    tailwind: bool,
    evaluate: bool,
    #[serde(default)]
    discover_exports: bool,
    host: Option<HostData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostData {
    shells: HashMap<u32, Shell>,
    styles: HashMap<String, TailwindStyle>,
    dynamic_classes: HashMap<u32, Vec<String>>,
    static_renders: HashMap<String, StaticRender>,
    static_bindings: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shell {
    prefix: String,
    suffix: String,
    text: Option<String>,
    #[serde(default)]
    consumes_children: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct TailwindStyle {
    residual_class_name: Option<String>,
    style: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct StaticRender {
    html: String,
    text: String,
}

#[derive(Serialize)]
pub struct Compiled {
    code: String,
    map: String,
}

const PRIMITIVES: &[&str] = &[
    "Body",
    "Button",
    "CodeBlock",
    "CodeInline",
    "Column",
    "Container",
    "Font",
    "Head",
    "Heading",
    "Hr",
    "Html",
    "Img",
    "Link",
    "Markdown",
    "Preview",
    "Row",
    "Section",
    "Tailwind",
    "Text",
];

const RUNTIME_IMPORTS: &str = "
    attachTextRenderer as __reactEmailAttachText,
    compiledEmailValue as __reactEmailCompiledValue,
    renderCompiledEmailText as __reactEmailRenderText,
    buttonPrimitive as __reactEmailButton,
    tailwindClassProps as __reactEmailClassProps,
    htmlPrimitive as __reactEmailHtml,
    imgPrimitive as __reactEmailImg,
    previewPrimitive as __reactEmailPreview,
    sectionPrimitive as __reactEmailSection,
    element as __reactEmailElement,
    escapeText as __reactEmailEscape,
    primitive as __reactEmailPrimitive,
    raw as __reactEmailRaw,
    textComponent as __reactEmailTextComponent,
    textElement as __reactEmailTextElement,
    textPrimitive as __reactEmailTextPrimitive,
    textValue as __reactEmailTextValue
";

#[derive(Default)]
struct JsxSearch(bool);

impl<'a> Visit<'a> for JsxSearch {
    fn visit_jsx_element(&mut self, _: &JSXElement<'a>) {
        self.0 = true;
    }

    fn visit_jsx_fragment(&mut self, _: &JSXFragment<'a>) {
        self.0 = true;
    }
}

fn component<'a, 'b>(statement: &'b Statement<'a>) -> Option<(&'b Function<'a>, bool)> {
    let (function, exported) = match statement {
        Statement::FunctionDeclaration(function) => (&**function, false),
        Statement::ExportDeclaration(export) => match &export.declaration {
            Declaration::FunctionDeclaration(function) => (&**function, true),
            _ => return None,
        },
        Statement::ExportDefaultDeclaration(export) => match &export.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(function) => (&**function, true),
            _ => return None,
        },
        _ => return None,
    };
    let mut search = JsxSearch::default();
    function.body.as_ref()?;
    search.visit_function(function, ScopeFlags::Function);
    search.0.then_some((function, exported))
}

fn is_email_import(source: &str) -> bool {
    let base = source.rsplit('/').next().unwrap_or(source);
    let stem = base.strip_suffix(".email").or_else(|| {
        let (base, extension) = base.rsplit_once('.')?;
        matches!(
            extension,
            "tsx"
                | "ts"
                | "jsx"
                | "js"
                | "mtsx"
                | "ctsx"
                | "mjsx"
                | "cjsx"
                | "mts"
                | "cts"
                | "mjs"
                | "cjs"
        )
        .then(|| base.strip_suffix(".email"))
        .flatten()
    });
    stem.is_some_and(|stem| {
        let mut bytes = stem.bytes();
        bytes
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
            && bytes.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-' | b'.'))
    })
}

fn decode_jsx<'a>(value: &'a str, allocator: &'a Allocator) -> Option<JSStr<'a>> {
    // Preserve Babel's diagnostics for invalid numeric character references.
    for (start, _) in value.match_indices("&#") {
        if let Some((entity, _)) = value[start + 1..].split_once(';')
            && decode_entity(entity).is_none()
        {
            return None;
        }
    }
    let mut decoded = None;
    decode_entities(value, &mut decoded, value.len(), allocator);
    Some(decoded.map_or_else(|| value.into(), JSStrBuilder::into_js_str))
}

fn unparenthesize(mut expression: Expression<'_>) -> Expression<'_> {
    while let Expression::ParenthesizedExpression(parenthesized) = expression {
        expression = parenthesized.unbox().expression;
    }
    expression
}

type Props<'a> = ArenaVec<'a, ObjectPropertyKind<'a>>;

struct Lower<'a, 'config> {
    ast: AstBuilder<'a>,
    options: &'config Options,
    scoping: &'config Scoping,
    email: &'config HashMap<SymbolId, &'a str>,
    external: &'config HashMap<SymbolId, &'a str>,
    static_bindings: &'config HashMap<SymbolId, Expression<'a>>,
    react_node_types: &'config HashMap<&'a str, HashSet<&'a str>>,
    generated: HashSet<Span>,
    safe_children: HashMap<SymbolId, &'a str>,
    text: bool,
    unsupported: bool,
    diagnostic: Option<analysis::Diagnostic>,
}

impl<'a> Lower<'a, '_> {
    fn string(&self, value: &str, span: Span) -> Expression<'a> {
        self.literal(self.ast.allocator().alloc_str(value).into(), span)
    }

    fn literal(&self, value: JSStr<'a>, span: Span) -> Expression<'a> {
        Expression::StringLiteral(StringLiteral::boxed(span, value, None, &self.ast))
    }

    fn identifier(&self, name: &str) -> Expression<'a> {
        Expression::Identifier(IdentifierReference::boxed(
            SPAN,
            self.ast.allocator().alloc_str(name),
            &self.ast,
        ))
    }

    fn call(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Expression<'a>>,
        span: Span,
    ) -> Expression<'a> {
        self.call_expression(self.identifier(name), args, span)
    }

    fn call_expression(
        &self,
        callee: Expression<'a>,
        args: impl IntoIterator<Item = Expression<'a>>,
        span: Span,
    ) -> Expression<'a> {
        let mut arguments = ArenaVec::new_in(&self.ast);
        arguments.extend(args.into_iter().map(Argument::from));
        Expression::CallExpression(CallExpression::boxed(
            span, callee, None, arguments, false, &self.ast,
        ))
    }

    fn property(&self, name: &str, value: Expression<'a>) -> ObjectPropertyKind<'a> {
        let key = PropertyKey::from(self.string(name, SPAN));
        ObjectPropertyKind::ObjectProperty(ObjectProperty::boxed(
            SPAN, key, value, false, &self.ast,
        ))
    }

    fn object(&self, props: Props<'a>) -> Expression<'a> {
        Expression::ObjectExpression(ObjectExpression::boxed(SPAN, props, &self.ast))
    }

    fn spread(&self, value: Expression<'a>, span: Span) -> ObjectPropertyKind<'a> {
        ObjectPropertyKind::SpreadProperty(SpreadElement::boxed(span, value, &self.ast))
    }

    fn style_properties(&self, style: &TailwindStyle) -> Props<'a> {
        let mut props = ArenaVec::new_in(&self.ast);
        props.extend(
            style
                .style
                .iter()
                .map(|(name, value)| self.property(name, self.string(value, SPAN))),
        );
        props
    }

    fn concat(&self, parts: Vec<Expression<'a>>, span: Span) -> Expression<'a> {
        let mut merged = Vec::new();
        let mut literal = None;
        for part in parts {
            if let Expression::StringLiteral(string) = &part {
                if !string.value.is_empty() {
                    literal
                        .get_or_insert_with(|| JSStrBuilder::new_in(&self.ast))
                        .push_js_str(string.value);
                }
                continue;
            }
            if let Some(literal) = literal.take() {
                merged.push(self.literal(literal.into_js_str(), SPAN));
            }
            merged.push(part);
        }
        if let Some(literal) = literal {
            merged.push(self.literal(literal.into_js_str(), SPAN));
        }
        merged
            .into_iter()
            .reduce(|left, right| {
                Expression::BinaryExpression(BinaryExpression::boxed(
                    span,
                    left,
                    BinaryOperator::Addition,
                    right,
                    &self.ast,
                ))
            })
            .unwrap_or_else(|| self.string("", span))
    }

    fn dynamic(&mut self, mut expression: Expression<'a>) -> Expression<'a> {
        self.visit_expression(&mut expression);
        self.wrap_dynamic(expression)
    }

    fn wrap_dynamic(&mut self, expression: Expression<'a>) -> Expression<'a> {
        let span = expression.span();
        if self.text {
            return self.call("__reactEmailTextValue", [expression], span);
        }
        let inner = expression.without_parentheses();
        if self.generated.contains(&inner.span()) {
            return expression;
        }
        if matches!(inner, Expression::Identifier(id) if self.symbol(id).is_some_and(|symbol| self.safe_children.contains_key(&symbol)))
        {
            return self.call("__reactEmailRaw", [expression], span);
        }

        // The original syntax tree is retained for tests and operands that are not JSX.
        match unparenthesize(expression) {
            Expression::ConditionalExpression(conditional) => {
                let conditional = conditional.unbox();
                let yes = self.wrap_dynamic(conditional.consequent);
                let no = self.wrap_dynamic(conditional.alternate);
                Expression::ConditionalExpression(ConditionalExpression::boxed(
                    span,
                    conditional.test,
                    yes,
                    no,
                    &self.ast,
                ))
            }
            Expression::LogicalExpression(logical) if logical.operator == LogicalOperator::And => {
                let logical = logical.unbox();
                let yes = self.wrap_dynamic(logical.right);
                Expression::ConditionalExpression(ConditionalExpression::boxed(
                    span,
                    logical.left,
                    yes,
                    self.string("", SPAN),
                    &self.ast,
                ))
            }
            Expression::LogicalExpression(logical)
                if logical.operator == LogicalOperator::Coalesce =>
            {
                let logical = logical.unbox();
                let right = self.wrap_dynamic(logical.right);
                let helper = if self
                    .safe_children
                    .values()
                    .any(|name| *name == "__nullishValue")
                {
                    "__reactEmailRaw"
                } else {
                    "__reactEmailEscape"
                };
                let wrapper = format!(
                    "(__nullishValue => __nullishValue != null ? {helper}(__nullishValue) : fallback)(input)"
                );
                let source = self.ast.allocator().alloc_str(&wrapper);
                let mut expression = Parser::new(self.ast.allocator(), source, SourceType::tsx())
                    .parse_expression()
                    .expect("generated nullish wrapper");
                ClearSpans.visit_expression(&mut expression);
                let Expression::CallExpression(call) = &mut expression else {
                    unreachable!()
                };
                let mut callee = unparenthesize(call.callee.take_in(&self.ast));
                let Expression::ArrowFunctionExpression(arrow) = &mut callee else {
                    unreachable!()
                };
                let ArrowFunctionBody::ConditionalExpression(conditional) = &mut arrow.body else {
                    unreachable!()
                };
                conditional.alternate = right;
                call.callee = callee;
                call.arguments[0] = Argument::from(logical.left);
                call.span = span;
                expression
            }
            expression => {
                let raw_map = matches!(
                    &expression,
                    Expression::CallExpression(call)
                    if matches!(&call.callee, Expression::StaticMemberExpression(member) if member.property.name == "map")
                    && matches!(call.arguments.first(), Some(Argument::ArrowFunctionExpression(arrow))
                        if arrow.body.as_expression().is_some_and(|body| self.generated.contains(&body.without_parentheses().span())))
                );
                self.call(
                    if raw_map {
                        "__reactEmailRaw"
                    } else {
                        "__reactEmailEscape"
                    },
                    [expression],
                    span,
                )
            }
        }
    }

    fn children(
        &mut self,
        children: ArenaVec<'a, JSXChild<'a>>,
        span: Span,
    ) -> Option<Expression<'a>> {
        let mut parts = Vec::new();
        for child in children {
            let expression = match child {
                JSXChild::Text(text) => {
                    let value = decode_jsx(text.value.as_str(), self.ast.allocator())?;
                    let units = clean_text(value.encode_utf16().collect(), !self.text);
                    let mut value = JSStrBuilder::with_capacity_in(units.len(), &self.ast);
                    value.push_utf16(&units);
                    self.literal(value.into_js_str(), text.span)
                }
                JSXChild::Element(element) => {
                    let element_span = element.span;
                    let lowered = self.element(element.unbox())?;
                    if self.text {
                        self.call("__reactEmailTextValue", [lowered], element_span)
                    } else {
                        lowered
                    }
                }
                JSXChild::Fragment(fragment) => {
                    let fragment_span = fragment.span;
                    let lowered = self.children(fragment.unbox().children, fragment_span)?;
                    if self.text {
                        self.call("__reactEmailTextValue", [lowered], fragment_span)
                    } else {
                        lowered
                    }
                }
                JSXChild::ExpressionContainer(container) => {
                    let Some(expression) = Expression::try_from(container.unbox().expression).ok()
                    else {
                        continue;
                    };
                    self.dynamic(expression)
                }
                JSXChild::Spread(_) => return None,
            };
            parts.push(expression);
        }
        Some(self.concat(parts, span))
    }

    fn props(&mut self, attrs: ArenaVec<'a, JSXAttributeItem<'a>>) -> Option<Props<'a>> {
        let mut props = ArenaVec::new_in(&self.ast);
        let mut static_class_value = None;
        let mut dynamic_class_value = None;
        let mut style = None;
        for attr in attrs {
            let attr = match attr {
                JSXAttributeItem::SpreadAttribute(spread) => {
                    let mut spread = spread.unbox();
                    self.visit_expression(&mut spread.argument);
                    props.push(self.spread(spread.argument, spread.span));
                    continue;
                }
                JSXAttributeItem::Attribute(attr) => attr.unbox(),
            };
            let JSXAttributeName::Identifier(name) = attr.name else {
                return None;
            };
            let name = name.name.as_str();
            if matches!(name, "key" | "ref")
                || (self.text && matches!(name, "className" | "dangerouslySetInnerHTML"))
            {
                continue;
            }
            if name == "dangerouslySetInnerHTML"
                || (name == "className" && self.options.tailwind && self.options.host.is_none())
            {
                return None;
            }
            let static_class = matches!(&attr.value, Some(JSXAttributeValue::StringLiteral(_)));
            if !self.text && name == "className" && attr.value.is_none() {
                return None;
            }
            let mut value = match attr.value {
                None => {
                    Expression::BooleanLiteral(BooleanLiteral::boxed(attr.span, true, &self.ast))
                }
                Some(JSXAttributeValue::StringLiteral(value)) => self.literal(
                    decode_jsx(value.value.as_str()?, self.ast.allocator())?,
                    value.span,
                ),
                Some(JSXAttributeValue::ExpressionContainer(value)) => {
                    Expression::try_from(value.unbox().expression).ok()?
                }
                _ => return None,
            };
            self.visit_expression(&mut value);
            match (self.text, name, static_class) {
                (false, "className", true) => static_class_value = Some(value),
                (false, "className", false) => dynamic_class_value = Some((value, attr.span.start)),
                (false, "style", _) => style = Some(value),
                _ => props.push(self.property(name, value)),
            }
        }
        if let Some((class, start)) = dynamic_class_value {
            props.push(self.dynamic_class_prop(class, start, &mut style));
        } else if let Some(class) = static_class_value {
            props.extend(self.static_class_prop(class, &mut style));
        }
        props.extend(style.map(|style| self.property("style", style)));
        Some(props)
    }

    fn static_class_prop(
        &self,
        class: Expression<'a>,
        style: &mut Option<Expression<'a>>,
    ) -> Option<ObjectPropertyKind<'a>> {
        let Expression::StringLiteral(literal) = &class else {
            unreachable!()
        };
        if literal.value.is_empty() {
            return None;
        }
        let compiled = self
            .options
            .host
            .as_ref()
            .and_then(|host| host.styles.get(literal.value.as_str()?));
        let Some(compiled) = compiled else {
            return Some(self.property("className", class));
        };
        if !compiled.style.is_empty() {
            let mut styles = self.style_properties(compiled);
            styles.extend(style.take().map(|style| self.spread(style, SPAN)));
            *style = Some(self.object(styles));
        }
        compiled
            .residual_class_name
            .as_ref()
            .map(|name| self.property("className", self.string(name, SPAN)))
    }

    fn dynamic_class_prop(
        &self,
        class: Expression<'a>,
        offset: u32,
        style: &mut Option<Expression<'a>>,
    ) -> ObjectPropertyKind<'a> {
        let Some(host) = self
            .options
            .host
            .as_ref()
            .filter(|host| !host.styles.is_empty())
        else {
            return self.property("className", class);
        };
        let Some(candidates) = host
            .dynamic_classes
            .get(&offset)
            .filter(|values| !values.is_empty())
        else {
            return self.property("className", class);
        };
        let empty = TailwindStyle::default();
        let mut table = ArenaVec::new_in(&self.ast);
        for candidate in candidates {
            let compiled = host.styles.get(candidate).unwrap_or(&empty);
            let mut entry = ArenaVec::new_in(&self.ast);
            entry.extend(
                compiled
                    .residual_class_name
                    .as_ref()
                    .map(|name| self.property("className", self.string(name, SPAN))),
            );
            entry.push(self.property("style", self.object(self.style_properties(compiled))));
            table.push(self.property(candidate, self.object(entry)));
        }
        let style = style
            .take()
            .unwrap_or_else(|| Expression::NullLiteral(NullLiteral::boxed(SPAN, &self.ast)));
        self.spread(
            self.call(
                "__reactEmailClassProps",
                [class, self.object(table), style],
                SPAN,
            ),
            SPAN,
        )
    }

    fn element(&mut self, element: JSXElement<'a>) -> Option<Expression<'a>> {
        let span = element.span;
        let opening = element.opening_element.unbox();
        let (name, intrinsic, symbol) = match &opening.name {
            JSXElementName::Identifier(name) => (
                name.name.as_str(),
                name.name
                    .as_str()
                    .starts_with(|ch: char| ch.is_ascii_lowercase()),
                None,
            ),
            JSXElementName::IdentifierReference(name) => {
                (name.name.as_str(), false, self.symbol(name))
            }
            JSXElementName::MemberExpression(member)
                if matches!(
                    &member.object, JSXMemberExpressionObject::IdentifierReference(id) if id.name == "React"
                ) && member.property.name == "Fragment" =>
            {
                return self.children(element.children, span);
            }
            _ => return None,
        };
        let primitive = symbol.and_then(|symbol| self.email.get(&symbol).copied());
        let shell = self
            .options
            .host
            .as_ref()
            .and_then(|host| primitive.and_then(|_| host.shells.get(&span.start)));
        let parser_primitive = matches!(primitive, Some("CodeBlock" | "Markdown"));
        let children = self.children(element.children, span)?;
        if self.text
            && parser_primitive
            && let Some(text) = shell.and_then(|shell| shell.text.as_deref())
        {
            return Some(self.string(text, span));
        }
        if !self.text && primitive == Some("Tailwind") {
            return Some(children);
        }
        if let (false, Some(shell)) = (self.text, shell) {
            let mut parts = vec![self.string(&shell.prefix, span)];
            if !shell.consumes_children {
                parts.push(children);
            }
            parts.push(self.string(&shell.suffix, SPAN));
            return Some(self.concat(parts, span));
        }
        if !self.text && parser_primitive {
            return None;
        }
        let mut props = self.props(opening.attributes)?;

        if intrinsic {
            return Some(self.call(
                if self.text {
                    "__reactEmailTextElement"
                } else {
                    "__reactEmailElement"
                },
                [self.string(name, SPAN), self.object(props), children],
                span,
            ));
        }
        if let Some(primitive) = primitive {
            if self.text {
                return Some(self.call(
                    "__reactEmailTextPrimitive",
                    [self.string(primitive, SPAN), self.object(props), children],
                    span,
                ));
            }
            let helper = match primitive {
                "Button" => "__reactEmailButton",
                "Html" => "__reactEmailHtml",
                "Img" => "__reactEmailImg",
                "Preview" => "__reactEmailPreview",
                "Section" => "__reactEmailSection",
                _ => {
                    return Some(self.call(
                        "__reactEmailPrimitive",
                        [self.string(primitive, SPAN), self.object(props), children],
                        span,
                    ));
                }
            };
            return Some(self.call(helper, [self.object(props), children], span));
        }
        if let Some(source) = symbol.and_then(|symbol| self.external.get(&symbol))
            && !is_email_import(source)
        {
            self.diagnostic = Some(analysis::Diagnostic {
                message: format!(
                    "Component <{name}> must be imported from another .email.tsx module"
                )
                .into(),
                offset: Some(opening.name.span().start),
            });
            return None;
        }
        props.push(self.property("children", children));
        Some(if self.text {
            self.call(
                "__reactEmailTextComponent",
                [self.identifier(name), self.object(props)],
                span,
            )
        } else {
            self.call(name, [self.object(props)], span)
        })
    }
}

#[derive(Default)]
struct ReactNodeSearch(bool);

impl<'a> Visit<'a> for ReactNodeSearch {
    fn visit_ts_type_reference(&mut self, reference: &TSTypeReference<'a>) {
        self.0 |= match &reference.type_name {
            TSTypeName::IdentifierReference(name) => name.name == "ReactNode",
            TSTypeName::QualifiedName(name) => {
                name.right.name == "ReactNode"
                    && matches!(&name.left, TSTypeName::IdentifierReference(left) if left.name == "React")
            }
            _ => false,
        };
        oxc_ast_visit::walk::walk_ts_type_reference(self, reference);
    }
}

fn react_node_properties<'a>(signatures: &[TSSignature<'a>]) -> HashSet<&'a str> {
    signatures
        .iter()
        .filter_map(|signature| {
            let TSSignature::TSPropertySignature(property) = signature else {
                return None;
            };
            let mut search = ReactNodeSearch::default();
            search.visit_ts_type_annotation(property.type_annotation.as_ref()?);
            if !search.0 {
                return None;
            }
            match &property.key {
                PropertyKey::StaticIdentifier(key) => Some(key.name.as_str()),
                PropertyKey::StringLiteral(key) => key.value.as_str(),
                _ => None,
            }
        })
        .collect()
}

fn collect_react_node_types<'a>(program: &Program<'a>) -> HashMap<&'a str, HashSet<&'a str>> {
    program
        .body
        .iter()
        .filter_map(|statement| {
            let declaration = match statement {
                Statement::ExportDeclaration(export) => &export.declaration,
                _ => statement.as_declaration()?,
            };
            match declaration {
                Declaration::TSInterfaceDeclaration(interface) => Some((
                    interface.id.name.as_str(),
                    react_node_properties(&interface.body.body),
                )),
                Declaration::TSTypeAliasDeclaration(alias) => {
                    let TSType::TSTypeLiteral(literal) = &alias.type_annotation else {
                        return None;
                    };
                    Some((
                        alias.id.name.as_str(),
                        react_node_properties(&literal.members),
                    ))
                }
                _ => None,
            }
        })
        .collect()
}

impl<'a> Lower<'a, '_> {
    fn symbol(&self, reference: &IdentifierReference<'_>) -> Option<SymbolId> {
        self.scoping
            .get_reference(reference.reference_id.get()?)
            .symbol_id()
    }

    fn safe_children(&self, params: &FormalParameters<'a>) -> HashMap<SymbolId, &'a str> {
        let Some(first) = params.items.first() else {
            return HashMap::new();
        };
        let BindingPattern::ObjectPattern(pattern) = &first.pattern else {
            return HashMap::new();
        };
        let typed_properties = first.type_annotation.as_ref().and_then(|annotation| {
            let TSType::TSTypeReference(reference) = &annotation.type_annotation else {
                return None;
            };
            let TSTypeName::IdentifierReference(name) = &reference.type_name else {
                return None;
            };
            self.react_node_types.get(name.name.as_str())
        });
        pattern
            .properties
            .iter()
            .filter_map(|prop| {
                let name = match &prop.key {
                    PropertyKey::StaticIdentifier(key) => key.name.as_str(),
                    PropertyKey::StringLiteral(key) => key.value.as_str()?,
                    _ => return None,
                };
                if name != "children" && !typed_properties.is_some_and(|props| props.contains(name))
                {
                    return None;
                }
                let binding = match &prop.value {
                    BindingPattern::AssignmentPattern(default) => &default.left,
                    binding => binding,
                };
                let BindingPattern::BindingIdentifier(identifier) = binding else {
                    return None;
                };
                Some((identifier.symbol_id.get()?, identifier.name.as_str()))
            })
            .collect()
    }
}

#[derive(Default)]
struct ReactFragments(HashSet<ReferenceId>);

impl<'a> Visit<'a> for ReactFragments {
    fn visit_jsx_element_name(&mut self, name: &JSXElementName<'a>) {
        if let JSXElementName::MemberExpression(member) = name
            && member.property.name == "Fragment"
            && let JSXMemberExpressionObject::IdentifierReference(id) = &member.object
            && id.name == "React"
            && let Some(reference) = id.reference_id.get()
        {
            self.0.insert(reference);
        }
    }
}

impl<'a> VisitMut<'a> for Lower<'a, '_> {
    fn visit_expression(&mut self, expression: &mut Expression<'a>) {
        if self.unsupported {
            return;
        }
        let span = expression.span();
        if let Expression::Identifier(reference) = expression
            && let Some(value) = self
                .symbol(reference)
                .and_then(|symbol| self.static_bindings.get(&symbol))
        {
            *expression = value.clone_in(self.ast.allocator());
            *expression.span_mut() = span;
        } else if expression.is_jsx() {
            expression.replace_with(|original| {
                let lowered = match original {
                    Expression::JSXElement(element) => self.element(element.unbox()),
                    Expression::JSXFragment(fragment) => {
                        self.children(fragment.unbox().children, span)
                    }
                    _ => unreachable!(),
                };
                if let Some(mut lowered) = lowered {
                    *lowered.span_mut() = span;
                    self.generated.insert(span);
                    lowered
                } else {
                    self.unsupported = true;
                    self.string("", span)
                }
            });
        } else {
            walk_mut::walk_expression(self, expression);
        }
    }

    fn visit_object_property(&mut self, property: &mut ObjectProperty<'a>) {
        if property.shorthand
            && let Expression::Identifier(reference) = &property.value
            && self
                .symbol(reference)
                .is_some_and(|symbol| self.static_bindings.contains_key(&symbol))
        {
            property.shorthand = false;
        }
        walk_mut::walk_object_property(self, property);
    }

    fn visit_function(&mut self, function: &mut Function<'a>, flags: ScopeFlags) {
        let current = self.safe_children(&function.params);
        let previous = std::mem::replace(&mut self.safe_children, current);
        walk_mut::walk_function(self, function, flags);
        self.safe_children = previous;
    }

    fn visit_arrow_function_expression(&mut self, function: &mut ArrowFunctionExpression<'a>) {
        let current = self.safe_children(&function.params);
        let previous = std::mem::replace(&mut self.safe_children, current);
        walk_mut::walk_arrow_function_expression(self, function);
        self.safe_children = previous;
    }
}

// Synthetic boilerplate has no corresponding original-source coordinates.
struct ClearSpans;

impl<'a> VisitMut<'a> for ClearSpans {
    fn visit_span(&mut self, span: &mut Span) {
        *span = SPAN;
    }
}

struct StaticBodies<'a, 'config> {
    ast: &'config Lower<'a, 'config>,
    renders: &'config HashMap<String, StaticRender>,
}

impl<'a> VisitMut<'a> for StaticBodies<'a, '_> {
    fn visit_function(&mut self, function: &mut Function<'a>, flags: ScopeFlags) {
        let Some(name) = function.id.as_ref().map(|id| id.name.as_str()) else {
            return walk_mut::walk_function(self, function, flags);
        };
        let (source, text) = name
            .strip_suffix("$text")
            .map_or((name, false), |source| (source, true));
        let Some(rendered) = self.renders.get(source) else {
            return walk_mut::walk_function(self, function, flags);
        };
        let Some(body) = &mut function.body else {
            return;
        };
        let value = self
            .ast
            .string(if text { &rendered.text } else { &rendered.html }, SPAN);
        body.directives.clear();
        body.statements.clear();
        body.statements
            .push(Statement::ReturnStatement(ReturnStatement::boxed(
                SPAN,
                Some(value),
                &self.ast.ast,
            )));
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum PassOutput {
    Module(Compiled),
    Analysis(analysis::Analysis),
    Failure { diagnostic: analysis::Diagnostic },
    Primitives(Vec<analysis::PrimitiveRequest>),
}

pub enum Pass {
    Plan,
    PreparePrimitives,
    Compile,
}

pub fn compile(source: &str, filename: &str, options: &Options, pass: Pass) -> Option<PassOutput> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::tsx()).parse();
    if let Some(error) = parsed.diagnostics.first() {
        return Some(PassOutput::Failure {
            diagnostic: analysis::Diagnostic {
                message: error.to_string().into(),
                offset: error.labels.first().map(|label| label.offset()),
            },
        });
    }
    let mut program = parsed.program;
    let semantic = SemanticBuilder::new()
        .with_build_nodes(false)
        .build(&program);
    let scoping = semantic.semantic.into_scoping();
    if matches!(pass, Pass::Plan) {
        let analysis = analysis::analyze(&program, &allocator, &scoping, options)?;
        if analysis.needs_host(options) {
            return Some(PassOutput::Analysis(analysis));
        }
    }
    let react_node_types = collect_react_node_types(&program);
    let mut fragments = ReactFragments::default();
    fragments.visit_program(&program);
    let mut email = HashMap::new();
    let mut external = HashMap::new();
    let mut static_bindings = HashMap::new();
    let mut exported_aliases = HashSet::new();
    for statement in &program.body {
        if let Statement::ExportNamedDeclaration(export) = statement
            && !export.export_kind.is_type()
        {
            exported_aliases.extend(
                export
                    .specifiers
                    .iter()
                    .map(|specifier| specifier.local.name().as_str()),
            );
        }
        let Statement::ImportDeclaration(import) = statement else {
            continue;
        };
        let source = import.source.value.as_str()?;
        if source == "react" && import.specifiers.is_none() {
            return None;
        }
        for specifier in import.specifiers.iter().flatten() {
            let symbol = specifier.local().symbol_id.get()?;
            if source == "react"
                && scoping
                    .get_resolved_reference_ids(symbol)
                    .iter()
                    .any(|reference| {
                        !fragments.0.contains(reference)
                            && scoping.get_reference(*reference).is_value()
                    })
            {
                return Some(PassOutput::Failure {
                    diagnostic: analysis::Diagnostic {
                        message: "React runtime APIs are not supported in .email.tsx files".into(),
                        offset: Some(import.span.start),
                    },
                });
            }
            if source != "react-email" {
                external.insert(symbol, source);
                continue;
            }
            let ImportDeclarationSpecifier::ImportSpecifier(specifier) = specifier else {
                return None;
            };
            let primitive = specifier.imported.name().as_str();
            if !PRIMITIVES.contains(&primitive) {
                let host = options.host.as_ref()?;
                let value = host.static_bindings.get(specifier.local.name.as_str())?;
                let source = allocator.alloc_str(value);
                let mut value = Parser::new(&allocator, source, SourceType::tsx())
                    .parse_expression()
                    .ok()?;
                ClearSpans.visit_expression(&mut value);
                static_bindings.insert(symbol, value);
                continue;
            }
            if (primitive == "Tailwind" && !options.tailwind)
                || (options.host.is_none()
                    && options.render_static_primitives
                    && !matches!(primitive, "Html" | "Preview" | "Tailwind"))
                || (!options.render_static_primitives
                    && matches!(primitive, "CodeBlock" | "Markdown"))
            {
                return None;
            }
            email.insert(symbol, primitive);
        }
    }

    let mut text_functions = ArenaVec::new_in(&&allocator);
    let mut wrappers = String::new();
    let mut names = HashSet::new();
    let ast = AstBuilder::new(&allocator);
    let mut text = Lower {
        ast,
        options,
        scoping: &scoping,
        email: &email,
        external: &external,
        static_bindings: &static_bindings,
        react_node_types: &react_node_types,
        generated: HashSet::new(),
        safe_children: HashMap::new(),
        text: true,
        unsupported: false,
        diagnostic: None,
    };
    if matches!(pass, Pass::PreparePrimitives) {
        text.text = false;
        let mut visitor = analysis::PrimitiveRequests {
            lower: &mut text,
            requests: Vec::new(),
            diagnostic: None,
            valid: true,
        };
        visitor.visit_program(&program);
        if let Some(diagnostic) = visitor.diagnostic {
            return Some(PassOutput::Failure { diagnostic });
        }
        return (visitor.valid && !visitor.lower.unsupported)
            .then_some(PassOutput::Primitives(visitor.requests));
    }
    for statement in &program.body {
        let Some((function, exported)) = component(statement) else {
            continue;
        };
        let id = function.id.as_ref()?;
        let name = id.name.as_str();
        if !names.insert(name)
            || (options.host.is_none()
                && options.evaluate
                && exported
                && function.params.items.is_empty()
                && function.params.rest.is_none())
        {
            return None;
        }
        let mut renderer = function.clone_in_with_semantic_ids(&allocator);
        renderer.id.as_mut()?.name = allocator.alloc_str(&format!("{name}$text")).into();
        text.visit_function(&mut renderer, ScopeFlags::Function);
        text_functions.push(Statement::FunctionDeclaration(oxc_allocator::Box::new_in(
            renderer,
            &&allocator,
        )));
        if exported || exported_aliases.contains(name) {
            wrappers.push_str(&format!(
                "const {name}$html = {name};\n{name} = (...args) => __reactEmailCompiledValue({name}$html(...args), () => __reactEmailRenderText({name}, args[0]));\n"
            ));
        }
        let static_flag = if options
            .host
            .as_ref()
            .is_some_and(|host| host.static_renders.contains_key(name))
        {
            ", true"
        } else {
            ""
        };
        wrappers.push_str(&format!(
            "__reactEmailAttachText({name}, {name}$text{static_flag});\n"
        ));
    }

    if let Some(diagnostic) = text.diagnostic {
        return Some(PassOutput::Failure { diagnostic });
    }
    if text.unsupported {
        return None;
    }
    let mut html = Lower {
        text: false,
        generated: HashSet::new(),
        ..text
    };
    html.visit_program(&mut program);
    if let Some(diagnostic) = html.diagnostic {
        return Some(PassOutput::Failure { diagnostic });
    }
    if html.unsupported {
        return None;
    }
    program.body.retain(|statement| !matches!(statement, Statement::ImportDeclaration(import) if import.source.value.as_str() == Some("react-email")));
    for statement in &mut program.body {
        let Statement::ImportDeclaration(import) = statement else {
            continue;
        };
        if import.source.value.as_str() != Some("react") {
            continue;
        }
        import.import_kind = ImportOrExportKind::Type;
        for specifier in import.specifiers.iter_mut().flatten() {
            if let ImportDeclarationSpecifier::ImportSpecifier(specifier) = specifier {
                specifier.import_kind = ImportOrExportKind::Value;
            }
        }
    }
    let runtime = serde_json::to_string(&options.runtime_module).ok()?;
    let boilerplate = allocator.alloc_str(&format!(
        "import {{ {RUNTIME_IMPORTS} }} from {runtime};\n{wrappers}"
    ));
    let mut generated = Parser::new(&allocator, boilerplate, SourceType::tsx())
        .parse()
        .program;
    ClearSpans.visit_program(&mut generated);
    let import = generated.body.remove(0);
    program.body.insert(0, import);
    program.body.extend(text_functions);
    if let Some(host) = &options.host {
        StaticBodies {
            ast: &html,
            renders: &host.static_renders,
        }
        .visit_program(&mut program);
    }
    program.body.extend(generated.body);
    let result = Codegen::new()
        .with_options(CodegenOptions {
            source_map_path: Some(filename.into()),
            ..Default::default()
        })
        .build(&program);
    Some(PassOutput::Module(Compiled {
        code: result.code,
        map: result.map?.to_json_string(),
    }))
}
