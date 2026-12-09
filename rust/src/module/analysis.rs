use oxc_ast_visit::walk;
use oxc_syntax::operator::UnaryOperator;
use serde_json::{Map, Number, Value};

use super::*;

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    class_names: Vec<String>,
    dynamic_classes: HashMap<u32, Vec<String>>,
    static_imports: Vec<(String, String)>,
    static_exports: Vec<String>,
    wants_shells: bool,
    diagnostic: Option<Diagnostic>,
}

#[derive(Serialize)]
pub(crate) struct Diagnostic {
    pub message: std::borrow::Cow<'static, str>,
    pub offset: Option<u32>,
}

impl Analysis {
    pub(super) fn needs_host(&self, options: &Options) -> bool {
        self.diagnostic.is_some()
            || self.wants_shells
            || !self.static_imports.is_empty()
            || !self.static_exports.is_empty()
            || (options.evaluate && options.discover_exports)
            || (options.tailwind && !self.class_names.is_empty())
    }
}

pub(super) fn analyze<'a>(
    program: &Program<'a>,
    allocator: &'a Allocator,
    scoping: &Scoping,
    options: &Options,
) -> Option<Analysis> {
    let mut result = Analysis::default();
    for statement in &program.body {
        if options.evaluate
            && let Some((function, true)) = component(statement)
            && function.params.items.is_empty()
            && function.params.rest.is_none()
        {
            result
                .static_exports
                .push(function.id.as_ref()?.name.to_string());
        }
        let Statement::ImportDeclaration(import) = statement else {
            continue;
        };
        if import.source.value.as_str() != Some("react-email") {
            continue;
        }
        for specifier in import.specifiers.iter().flatten() {
            let ImportDeclarationSpecifier::ImportSpecifier(specifier) = specifier else {
                result.diagnostic = Some(Diagnostic {
                    message: "Namespace and default imports from react-email are not supported"
                        .into(),
                    offset: Some(specifier.span().start),
                });
                return Some(result);
            };
            let imported = specifier.imported.name();
            match imported.as_str() {
                "Tailwind" if !options.tailwind => {
                    result.diagnostic = Some(Diagnostic {
                        message: "This template uses <Tailwind>, but the plugin has no tailwindConfig option".into(),
                        offset: None,
                    });
                    return Some(result);
                }
                "CodeBlock" | "Markdown" if !options.render_static_primitives => {
                    result.diagnostic = Some(Diagnostic {
                        message: "CodeBlock and Markdown require renderStaticPrimitives because parsing runs at build time".into(),
                        offset: None,
                    });
                    return Some(result);
                }
                name if !PRIMITIVES.contains(&name) => {
                    result
                        .static_imports
                        .push((specifier.local.name.to_string(), name.to_owned()));
                }
                "Html" | "Preview" | "Tailwind" => {}
                _ if options.render_static_primitives => result.wants_shells = true,
                _ => {}
            }
        }
    }

    let mut classes = ClassNames {
        allocator,
        scoping,
        tailwind: options.tailwind,
        bindings: HashMap::new(),
        seen: HashSet::new(),
        result: &mut result,
        valid: true,
    };
    classes.visit_program(program);
    AttributeClasses(&mut classes).visit_program(program);
    (classes.valid || result.diagnostic.is_some()).then_some(result)
}

struct ClassNames<'a, 'context> {
    allocator: &'a Allocator,
    scoping: &'context Scoping,
    tailwind: bool,
    bindings: HashMap<SymbolId, Vec<String>>,
    seen: HashSet<String>,
    result: &'context mut Analysis,
    valid: bool,
}

impl<'a> ClassNames<'a, '_> {
    fn candidates(&self, value: &Expression<'a>) -> Vec<String> {
        match value.without_parentheses() {
            Expression::StringLiteral(value) => value
                .value
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect(),
            Expression::TemplateLiteral(value) if value.expressions.is_empty() => value
                .quasis
                .first()
                .and_then(|quasi| quasi.value.cooked)
                .and_then(JSStr::as_str)
                .map(str::to_owned)
                .into_iter()
                .collect(),
            Expression::ConditionalExpression(value) => {
                let mut candidates = self.candidates(&value.consequent);
                candidates.extend(self.candidates(&value.alternate));
                candidates
            }
            Expression::Identifier(id) => id
                .reference_id
                .get()
                .and_then(|reference| self.scoping.get_reference(reference).symbol_id())
                .and_then(|symbol| self.bindings.get(&symbol))
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn record(&mut self, pattern: &BindingPattern<'a>, expression: &Expression<'a>) {
        let BindingPattern::BindingIdentifier(binding) = pattern else {
            return;
        };
        let Some(symbol) = binding.symbol_id.get() else {
            return;
        };
        let candidates = self.candidates(expression);
        if !candidates.is_empty() {
            self.bindings.insert(symbol, candidates);
        }
    }

    fn class_name(&mut self, name: String) {
        if self.seen.insert(name.clone()) {
            self.result.class_names.push(name);
        }
    }
}

impl<'a> Visit<'a> for ClassNames<'a, '_> {
    fn visit_assignment_pattern(&mut self, pattern: &AssignmentPattern<'a>) {
        self.record(&pattern.left, &pattern.right);
        walk::walk_assignment_pattern(self, pattern);
    }

    fn visit_formal_parameter(&mut self, parameter: &FormalParameter<'a>) {
        if let Some(value) = &parameter.initializer {
            self.record(&parameter.pattern, value);
        }
        walk::walk_formal_parameter(self, parameter);
    }

    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let Some(value) = &declarator.init {
            self.record(&declarator.id, value);
        }
        walk::walk_variable_declarator(self, declarator);
    }
}

struct AttributeClasses<'visitor, 'a, 'context>(&'visitor mut ClassNames<'a, 'context>);

impl<'a> Visit<'a> for AttributeClasses<'_, 'a, '_> {
    fn visit_jsx_spread_child(&mut self, child: &JSXSpreadChild<'a>) {
        self.0.result.diagnostic.get_or_insert(Diagnostic {
            message: "JSX spread children are not supported".into(),
            offset: Some(child.span.start),
        });
    }

    fn visit_jsx_attribute(&mut self, attr: &JSXAttribute<'a>) {
        let classes = &mut self.0;
        if matches!(&attr.name, JSXAttributeName::Identifier(name) if name.name == "dangerouslySetInnerHTML")
        {
            classes.result.diagnostic.get_or_insert(Diagnostic {
                message: "dangerouslySetInnerHTML is not supported in email templates".into(),
                offset: Some(attr.span.start),
            });
        }
        if matches!(&attr.name, JSXAttributeName::Identifier(name) if name.name == "className") {
            match &attr.value {
                Some(JSXAttributeValue::StringLiteral(value)) => {
                    if let Some(name) = value
                        .value
                        .as_str()
                        .and_then(|value| decode_jsx(value, classes.allocator))
                        .and_then(JSStr::as_str)
                    {
                        classes.class_name(name.to_owned());
                    } else {
                        classes.valid = false;
                    }
                }
                Some(JSXAttributeValue::ExpressionContainer(container)) => {
                    let Some(expression) = container.expression.as_expression() else {
                        classes.valid = false;
                        return;
                    };
                    let candidates = classes.candidates(expression);
                    if classes.tailwind && candidates.is_empty() {
                        classes.result.diagnostic.get_or_insert(Diagnostic {
                            message: "Dynamic Tailwind className values need statically discoverable string defaults".into(),
                            offset: Some(attr.span.start),
                        });
                    }
                    for candidate in &candidates {
                        classes.class_name(candidate.clone());
                    }
                    classes
                        .result
                        .dynamic_classes
                        .insert(attr.span.start, candidates);
                }
                _ => classes.valid = false,
            }
        }
        walk::walk_jsx_attribute(self, attr);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrimitiveRequest {
    offset: u32,
    primitive: String,
    props: Value,
    children: Option<String>,
}

pub(super) struct PrimitiveRequests<'visitor, 'a, 'config> {
    pub lower: &'visitor mut Lower<'a, 'config>,
    pub requests: Vec<PrimitiveRequest>,
    pub diagnostic: Option<Diagnostic>,
    pub valid: bool,
}

impl<'a> Visit<'a> for PrimitiveRequests<'_, 'a, '_> {
    fn visit_jsx_element(&mut self, element: &JSXElement<'a>) {
        if !self.valid || self.diagnostic.is_some() {
            return;
        }
        let primitive = match &element.opening_element.name {
            JSXElementName::IdentifierReference(id) => self
                .lower
                .symbol(id)
                .and_then(|symbol| self.lower.email.get(&symbol).copied()),
            _ => None,
        };
        if let Some(primitive) = primitive {
            let parser = matches!(primitive, "CodeBlock" | "Markdown");
            let Some(props) = self.lower.props(
                element
                    .opening_element
                    .attributes
                    .clone_in_with_semantic_ids(self.lower.ast.allocator()),
            ) else {
                self.valid = false;
                return;
            };
            if !matches!(primitive, "Html" | "Preview" | "Tailwind") {
                match static_value(&self.lower.object(props)) {
                    Some(props) => {
                        let children = if primitive == "Markdown" {
                            static_children(&element.children, self.lower.ast.allocator())
                        } else {
                            None
                        };
                        if primitive == "Markdown" && children.is_none() {
                            self.diagnostic = Some(Diagnostic { message: "Markdown requires static string children so Markdown parsing can run at build time".into(), offset: Some(element.span.start) });
                            return;
                        }
                        self.requests.push(PrimitiveRequest {
                            offset: element.span.start,
                            primitive: primitive.to_owned(),
                            props,
                            children,
                        });
                    }
                    None if parser => {
                        self.diagnostic = Some(Diagnostic {
                            message: if primitive == "Markdown" {
                                "Markdown requires statically analyzable props"
                            } else {
                                "CodeBlock requires statically analyzable props"
                            }
                            .into(),
                            offset: Some(element.span.start),
                        });
                        return;
                    }
                    None => {}
                }
            }
        }
        walk::walk_jsx_element(self, element);
    }
}

fn static_children(children: &[JSXChild<'_>], allocator: &Allocator) -> Option<String> {
    let mut result = String::new();
    for child in children {
        match child {
            JSXChild::Text(text) => {
                let value = decode_jsx(text.value.as_str(), allocator)?;
                result.push_str(
                    &String::from_utf16(&clean_text(value.encode_utf16().collect(), false)).ok()?,
                );
            }
            JSXChild::ExpressionContainer(container) => {
                if let Some(value) = container.expression.as_expression() {
                    result.push_str(static_value(value)?.as_str()?);
                }
            }
            _ => return None,
        }
    }
    Some(result)
}

fn static_value(expression: &Expression<'_>) -> Option<Value> {
    Some(match expression.without_parentheses() {
        Expression::StringLiteral(value) => Value::String(value.value.as_str()?.to_owned()),
        Expression::BooleanLiteral(value) => Value::Bool(value.value),
        Expression::NumericLiteral(value) => Value::Number(Number::from_f64(value.value)?),
        Expression::NullLiteral(_) => Value::Null,
        Expression::TemplateLiteral(value) if value.expressions.is_empty() => {
            Value::String(value.quasis.first()?.value.cooked?.as_str()?.to_owned())
        }
        Expression::UnaryExpression(value) => {
            let number = static_value(&value.argument)?.as_f64()?;
            Value::Number(Number::from_f64(match value.operator {
                UnaryOperator::UnaryPlus => number,
                UnaryOperator::UnaryNegation => -number,
                _ => return None,
            })?)
        }
        Expression::ArrayExpression(value) => Value::Array(
            value
                .elements
                .iter()
                .map(|element| static_value(element.as_expression()?))
                .collect::<Option<_>>()?,
        ),
        Expression::ObjectExpression(value) => {
            let mut properties = Map::new();
            for property in &value.properties {
                let ObjectPropertyKind::ObjectProperty(property) = property else {
                    return None;
                };
                let key = match &property.key {
                    PropertyKey::StringLiteral(key) if key.span == SPAN => {
                        key.value.as_str()?.to_owned()
                    }
                    PropertyKey::StaticIdentifier(key) => key.name.to_string(),
                    PropertyKey::StaticStringLiteral(key) => key.value.as_str()?.to_owned(),
                    PropertyKey::StaticNumericLiteral(_) => {
                        property.key.static_name()?.as_str()?.to_owned()
                    }
                    _ => return None,
                };
                if key == "__proto__" || key.is_empty() {
                    return None;
                }
                properties.insert(key, static_value(&property.value)?);
            }
            Value::Object(properties)
        }
        _ => return None,
    })
}
