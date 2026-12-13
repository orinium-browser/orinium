use crate::parser::{Expression, Literal, ObjectProperty, Program, Statement};

impl Program {
    pub fn dump(&self) {
        println!("Program");

        for (i, stmt) in self.body.iter().enumerate() {
            stmt.dump_impl(String::new(), i == self.body.len() - 1);
        }
    }
}

impl Statement {
    fn dump_impl(&self, prefix: String, last: bool) {
        let branch = if last { "└─ " } else { "├─ " };

        let next_prefix = if last {
            format!("{prefix}   ")
        } else {
            format!("{prefix}│  ")
        };

        match self {
            Statement::Empty => println!("{prefix}{branch}Empty"),
            Statement::Block(body) => {
                println!("{prefix}{branch}Block");
                for (index, statement) in body.iter().enumerate() {
                    statement.dump_impl(next_prefix.clone(), index + 1 == body.len());
                }
            }
            Statement::Labeled { label, body } => {
                println!("{prefix}{branch}Label({label})");
                body.dump_impl(next_prefix, true);
            }
            Statement::FunctionDeclaration {
                name, params, body, ..
            } => {
                println!("{prefix}{branch}Function {}({})", name, params.join(", "));

                for (i, stmt) in body.iter().enumerate() {
                    stmt.dump_impl(next_prefix.clone(), i == body.len() - 1);
                }
            }

            Statement::Return(Some(expr)) => {
                println!("{prefix}{branch}Return");

                expr.dump_impl(next_prefix, true);
            }

            Statement::Return(None) => {
                println!("{prefix}{branch}Return");
            }

            Statement::Expression(expr) => {
                expr.dump_impl(prefix, last);
            }

            Statement::VariableDeclaration { declarations, .. } => {
                println!("{prefix}{branch}Var");
                for (index, (name, init)) in declarations.iter().enumerate() {
                    let declaration_last = index + 1 == declarations.len();
                    println!(
                        "{next_prefix}{}{name}",
                        if declaration_last {
                            "└─ "
                        } else {
                            "├─ "
                        }
                    );
                    if let Some(expr) = init {
                        expr.dump_impl(
                            format!(
                                "{next_prefix}{}",
                                if declaration_last { "   " } else { "│  " }
                            ),
                            true,
                        );
                    }
                }
            }
            Statement::PatternDeclaration { binding, init, .. } => {
                println!("{prefix}{branch}Pattern({binding:?})");
                init.dump_impl(next_prefix, true);
            }
            Statement::If {
                test,
                consequent,
                alternate,
            } => {
                println!("{prefix}{branch}If");
                test.dump_impl(
                    next_prefix.clone(),
                    consequent.is_empty() && alternate.is_none(),
                );
                for (index, stmt) in consequent.iter().enumerate() {
                    stmt.dump_impl(
                        next_prefix.clone(),
                        alternate.is_none() && index + 1 == consequent.len(),
                    );
                }
                if let Some(alternate) = alternate {
                    println!("{next_prefix}└─ Else");
                    for (index, stmt) in alternate.iter().enumerate() {
                        stmt.dump_impl(format!("{next_prefix}   "), index + 1 == alternate.len());
                    }
                }
            }
            Statement::While { test, body } => {
                println!("{prefix}{branch}While");
                test.dump_impl(next_prefix.clone(), body.is_empty());
                for (index, stmt) in body.iter().enumerate() {
                    stmt.dump_impl(next_prefix.clone(), index + 1 == body.len());
                }
            }
            Statement::DoWhile { body, test } => {
                println!("{prefix}{branch}DoWhile");
                for statement in body {
                    statement.dump_impl(next_prefix.clone(), false);
                }
                test.dump_impl(next_prefix, true);
            }
            Statement::For {
                init,
                test,
                update,
                body,
            } => {
                println!("{prefix}{branch}For");
                if let Some(init) = init {
                    init.dump_impl(next_prefix.clone(), false);
                }
                if let Some(test) = test {
                    test.dump_impl(next_prefix.clone(), false);
                }
                for update in update {
                    update.dump_impl(next_prefix.clone(), body.is_empty());
                }
                for (index, stmt) in body.iter().enumerate() {
                    stmt.dump_impl(next_prefix.clone(), index + 1 == body.len());
                }
            }
            Statement::ForIn {
                binding,
                kind: _,
                right,
                body,
            } => {
                println!("{prefix}{branch}ForIn({binding:?})");
                right.dump_impl(next_prefix.clone(), body.is_empty());
                for (index, statement) in body.iter().enumerate() {
                    statement.dump_impl(next_prefix.clone(), index + 1 == body.len());
                }
            }
            Statement::ForOf {
                binding,
                kind: _,
                right,
                body,
                is_await,
            } => {
                let label = if *is_await { "ForAwaitOf" } else { "ForOf" };
                println!("{prefix}{branch}{label}({binding:?})");
                right.dump_impl(next_prefix.clone(), body.is_empty());
                for (index, statement) in body.iter().enumerate() {
                    statement.dump_impl(next_prefix.clone(), index + 1 == body.len());
                }
            }
            Statement::Throw(expression) => {
                println!("{prefix}{branch}Throw");
                expression.dump_impl(next_prefix, true);
            }
            Statement::With { object, body } => {
                println!("{prefix}{branch}With");
                object.dump_impl(next_prefix.clone(), false);
                body.dump_impl(next_prefix, true);
            }
            Statement::Debugger => println!("{prefix}{branch}Debugger"),
            Statement::Try {
                block,
                handler,
                finalizer,
            } => {
                println!("{prefix}{branch}Try");
                for statement in block {
                    statement.dump_impl(next_prefix.clone(), false);
                }
                if let Some((binding, body)) = handler {
                    println!(
                        "{next_prefix}├─ Catch{}",
                        binding
                            .as_ref()
                            .map(|binding| format!("({binding})"))
                            .unwrap_or_default()
                    );
                    for statement in body {
                        statement.dump_impl(next_prefix.clone(), false);
                    }
                }
                if let Some(body) = finalizer {
                    println!("{next_prefix}└─ Finally");
                    for (index, statement) in body.iter().enumerate() {
                        statement.dump_impl(next_prefix.clone(), index + 1 == body.len());
                    }
                }
            }
            Statement::Switch {
                discriminant,
                cases,
            } => {
                println!("{prefix}{branch}Switch");
                discriminant.dump_impl(next_prefix.clone(), cases.is_empty());
                for (case_index, (test, body)) in cases.iter().enumerate() {
                    let case_last = case_index + 1 == cases.len();
                    if let Some(test) = test {
                        println!("{next_prefix}{}Case", if case_last { "└─ " } else { "├─ " });
                        test.dump_impl(next_prefix.clone(), body.is_empty());
                    } else {
                        println!(
                            "{next_prefix}{}Default",
                            if case_last { "└─ " } else { "├─ " }
                        );
                    }
                    for (index, statement) in body.iter().enumerate() {
                        statement.dump_impl(next_prefix.clone(), index + 1 == body.len());
                    }
                }
            }
            Statement::Break(label) => println!(
                "{prefix}{branch}Break{}",
                label
                    .as_ref()
                    .map(|label| format!("({label})"))
                    .unwrap_or_default()
            ),
            Statement::Continue(label) => println!(
                "{prefix}{branch}Continue{}",
                label
                    .as_ref()
                    .map(|label| format!("({label})"))
                    .unwrap_or_default()
            ),
            Statement::ImportDeclaration { source, .. } => {
                println!("{prefix}{branch}Import(\"{source}\")")
            }
            Statement::ExportNamedDeclaration { source, .. } => {
                println!(
                    "{prefix}{branch}ExportNamed{}",
                    source
                        .as_ref()
                        .map(|s| format!(" from \"{s}\""))
                        .unwrap_or_default()
                )
            }
            Statement::ExportDefaultDeclaration { .. } => {
                println!("{prefix}{branch}ExportDefault")
            }
            Statement::ExportAllDeclaration { source } => {
                println!("{prefix}{branch}ExportAll(\"{source}\")")
            }
        }
    }
}

impl Expression {
    fn dump_impl(&self, prefix: String, last: bool) {
        let branch = if last { "└─ " } else { "├─ " };

        let next_prefix = if last {
            format!("{prefix}   ")
        } else {
            format!("{prefix}│  ")
        };

        match self {
            Expression::Binary { op, left, right } => {
                println!("{prefix}{branch}Binary({op:?})");

                left.dump_impl(next_prefix.clone(), false);

                right.dump_impl(next_prefix, true);
            }
            Expression::Update {
                arg,
                increment,
                prefix,
            } => {
                let operator = if *increment { "++" } else { "--" };
                let position = if *prefix { "Prefix" } else { "Postfix" };
                println!("{prefix}{branch}{position}Update({operator})");
                arg.dump_impl(next_prefix, true);
            }
            Expression::Conditional {
                test,
                consequent,
                alternate,
            } => {
                println!("{prefix}{branch}Conditional");
                test.dump_impl(next_prefix.clone(), false);
                consequent.dump_impl(next_prefix.clone(), false);
                alternate.dump_impl(next_prefix, true);
            }
            Expression::Sequence(expressions) => {
                println!("{prefix}{branch}Sequence");
                for (index, expression) in expressions.iter().enumerate() {
                    expression.dump_impl(next_prefix.clone(), index + 1 == expressions.len());
                }
            }

            Expression::Identifier(name) => {
                println!("{prefix}{branch}Identifier({name})");
            }

            Expression::Literal(lit) => match lit {
                Literal::Number(n) => {
                    println!("{prefix}{branch}Number({n})");
                }

                Literal::BigInt(n) => {
                    println!("{prefix}{branch}BigInt({n})");
                }

                Literal::String(s) => {
                    println!("{prefix}{branch}String(\"{s}\")");
                }

                Literal::Boolean(b) => {
                    println!("{prefix}{branch}Boolean({b})");
                }

                Literal::Null => {
                    println!("{prefix}{branch}Null");
                }

                Literal::Undefined => {
                    println!("{prefix}{branch}Undefined");
                }
            },
            Expression::RegExpLiteral { pattern, flags } => {
                println!("{prefix}{branch}RegExp(/{pattern}/{flags})");
            }

            Expression::Call { callee, args } => {
                println!("{prefix}{branch}Call");

                let total = args.len() + 1;

                callee.dump_impl(next_prefix.clone(), total == 1);

                for (i, arg) in args.iter().enumerate() {
                    arg.dump_impl(next_prefix.clone(), i == args.len() - 1);
                }
            }

            Expression::OptionalCall { callee, args } => {
                println!("{prefix}{branch}OptionalCall");

                let total = args.len() + 1;
                callee.dump_impl(next_prefix.clone(), total == 1);
                for (i, arg) in args.iter().enumerate() {
                    arg.dump_impl(next_prefix.clone(), i == args.len() - 1);
                }
            }

            Expression::New { callee, args } => {
                println!("{prefix}{branch}New");

                let total = args.len() + 1;
                callee.dump_impl(next_prefix.clone(), total == 1);

                for (i, arg) in args.iter().enumerate() {
                    arg.dump_impl(next_prefix.clone(), i == args.len() - 1);
                }
            }

            Expression::MetaProperty { meta, property } => {
                println!("{prefix}{branch}MetaProperty({meta:?}, {property})");
            }

            Expression::Unary { op, arg } => {
                println!("{prefix}{branch}Unary({op:?})");

                arg.dump_impl(next_prefix, true);
            }

            Expression::Assignment { left, right } => {
                println!("{prefix}{branch}Assignment");

                left.dump_impl(next_prefix.clone(), false);

                right.dump_impl(next_prefix, true);
            }

            Expression::This => {
                println!("{prefix}{branch}This");
            }

            Expression::Super => {
                println!("{prefix}{branch}Super");
            }

            Expression::Hole => {
                println!("{prefix}{branch}Hole");
            }

            Expression::ArrayLiteral(items) => {
                println!("{prefix}{branch}Array");

                for (i, item) in items.iter().enumerate() {
                    item.dump_impl(next_prefix.clone(), i == items.len() - 1);
                }
            }

            Expression::TemplateObject { cooked, raw } => {
                println!("{prefix}{branch}TemplateObject cooked={cooked:?} raw={raw:?}");
            }

            Expression::ObjectLiteral(props) => {
                println!("{prefix}{branch}Object");

                for (i, property) in props.iter().enumerate() {
                    let is_last = i == props.len() - 1;
                    let prop_branch = if is_last { "└─ " } else { "├─ " };
                    match property {
                        ObjectProperty::Data { key, value } => {
                            println!("{next_prefix}{prop_branch}{key}");
                            value.dump_impl(format!("{next_prefix}│  "), true);
                        }
                        ObjectProperty::Getter { key, .. } => {
                            println!("{next_prefix}{prop_branch}get {key}");
                        }
                        ObjectProperty::Setter { key, .. } => {
                            println!("{next_prefix}{prop_branch}set {key}");
                        }
                        ObjectProperty::ComputedData { key, value } => {
                            println!("{next_prefix}{prop_branch}computed");
                            key.dump_impl(format!("{next_prefix}│  "), false);
                            value.dump_impl(format!("{next_prefix}│  "), true);
                        }
                        ObjectProperty::Spread(value) => {
                            println!("{next_prefix}{prop_branch}spread");
                            value.dump_impl(format!("{next_prefix}│  "), true);
                        }
                    }
                }
            }

            Expression::MemberAccess {
                object,
                property,
                computed: _,
            } => {
                println!("{prefix}{branch}MemberAccess");

                object.dump_impl(next_prefix.clone(), false);

                property.dump_impl(next_prefix, true);
            }

            Expression::OptionalMemberAccess {
                object,
                property,
                computed: _,
            } => {
                println!("{prefix}{branch}OptionalMemberAccess");
                object.dump_impl(next_prefix.clone(), false);
                property.dump_impl(next_prefix, true);
            }

            Expression::Function { params, body, .. } => {
                println!("{prefix}{branch}FunctionExpr({})", params.join(", "));

                for (i, stmt) in body.iter().enumerate() {
                    stmt.dump_impl(next_prefix.clone(), i == body.len() - 1);
                }
            }

            Expression::ArrowFunction { params, body } => {
                println!("{prefix}{branch}ArrowFunction({})", params.join(", "));

                for (i, statement) in body.iter().enumerate() {
                    statement.dump_impl(next_prefix.clone(), i == body.len() - 1);
                }
            }

            Expression::Class {
                name,
                super_class,
                constructor,
                methods,
                fields,
            } => {
                println!(
                    "{prefix}{branch}Class({})",
                    name.as_deref().unwrap_or("<anonymous>")
                );
                if let Some(super_class) = super_class {
                    super_class.dump_impl(next_prefix.clone(), false);
                }
                if let Some(constructor) = constructor {
                    println!(
                        "{next_prefix}├─ constructor({})",
                        constructor.params.join(", ")
                    );
                }
                for field in fields.iter() {
                    println!(
                        "{next_prefix}├─ {}{}{}",
                        if field.is_static { "static " } else { "" },
                        field.name,
                        if field.initializer.is_some() {
                            " = <initializer>"
                        } else {
                            ""
                        }
                    );
                }
                for (index, method) in methods.iter().enumerate() {
                    let method_branch = if index + 1 == methods.len() {
                        "└─ "
                    } else {
                        "├─ "
                    };
                    println!(
                        "{next_prefix}{method_branch}{}{}({})",
                        if method.is_static {
                            "static "
                        } else if method.is_generator {
                            "*"
                        } else {
                            ""
                        },
                        method.name,
                        method.params.join(", ")
                    );
                }
            }
            Expression::Yield { value, delegate } => {
                println!("{prefix}{branch}Yield{}", if *delegate { "*" } else { "" });
                value.dump_impl(next_prefix, true);
            }
            Expression::Spread(value) => {
                println!("{prefix}{branch}Spread");
                value.dump_impl(next_prefix, true);
            }
        }
    }
}
