//! Expression printing for the closure source printer (extracted from
//! `printer.rs`; used by the statement printer in `printer.rs`).

use crate::ast::{Expr, FunctionBody, LogicalOp, ObjectMember, UnaryOp, UpdateOp};

use super::{
    print_args, print_ast_prop_key, print_block, print_function, print_lit, print_member,
    print_pat, print_template,
};

pub(super) fn print_expr(expr: &Expr) -> Result<String, String> {
    Ok(match expr {
        Expr::Ident(i) => i.name.to_string(),
        Expr::Lit(l) => print_lit(l)?,
        Expr::This(_) => "this".into(),
        Expr::Array { elements, .. } => print_array(elements)?,
        Expr::Object { properties, .. } => print_object(properties)?,
        Expr::Function(f) => format!("({})", print_function(f)?),
        Expr::Class(_) => {
            return Err("classes cannot be persisted in a REPL snapshot yet".into());
        }
        Expr::Template(t) => print_template(t)?,
        Expr::TaggedTemplate { tag, quasi, .. } => {
            format!("({}){}", print_expr(tag)?, print_template(quasi)?)
        }
        Expr::Member(m) => print_member(m)?,
        Expr::Super(_) => {
            return Err("super cannot be persisted in a REPL snapshot".into());
        }
        Expr::New {
            callee, arguments, ..
        } => {
            format!("(new {}({}))", print_expr(callee)?, print_args(arguments)?)
        }
        Expr::Call {
            callee,
            arguments,
            optional,
            ..
        } => {
            if *optional {
                format!("({})?.({})", print_expr(callee)?, print_args(arguments)?)
            } else {
                format!("({})({})", print_expr(callee)?, print_args(arguments)?)
            }
        }
        Expr::Update {
            op,
            prefix,
            argument,
            ..
        } => {
            let sym = match op {
                UpdateOp::Increment => "++",
                UpdateOp::Decrement => "--",
            };
            if *prefix {
                format!("({sym}{})", print_expr(argument)?)
            } else {
                format!("({}{sym})", print_expr(argument)?)
            }
        }
        Expr::Await { argument, .. } => format!("(await {})", print_expr(argument)?),
        Expr::Unary { op, argument, .. } => {
            let sym = match op {
                UnaryOp::Minus => "-",
                UnaryOp::Plus => "+",
                UnaryOp::Not => "!",
                UnaryOp::BitNot => "~",
                UnaryOp::Typeof => "typeof ",
                UnaryOp::Void => "void ",
                UnaryOp::Delete => "delete ",
            };
            format!("({sym}{})", print_expr(argument)?)
        }
        Expr::Binary {
            op, left, right, ..
        } => {
            format!(
                "({} {} {})",
                print_expr(left)?,
                op.as_str(),
                print_expr(right)?
            )
        }
        Expr::Logical {
            op, left, right, ..
        } => {
            let sym = match op {
                LogicalOp::And => "&&",
                LogicalOp::Or => "||",
                LogicalOp::Nullish => "??",
            };
            format!("({} {} {})", print_expr(left)?, sym, print_expr(right)?)
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
            ..
        } => {
            format!(
                "({} ? {} : {})",
                print_expr(test)?,
                print_expr(consequent)?,
                print_expr(alternate)?
            )
        }
        Expr::Yield {
            argument, delegate, ..
        } => {
            let star = if *delegate { "*" } else { "" };
            match argument {
                Some(a) => format!("(yield{star} {})", print_expr(a)?),
                None => format!("(yield{star})"),
            }
        }
        Expr::Assign {
            op, left, right, ..
        } => {
            let sym = match op {
                crate::ast::AssignOp::Assign => "=".to_string(),
                crate::ast::AssignOp::Compound(b) => format!("{}=", b.as_str()),
                crate::ast::AssignOp::Logical(l) => match l {
                    LogicalOp::And => "&&=".into(),
                    LogicalOp::Or => "||=".into(),
                    LogicalOp::Nullish => "??=".into(),
                },
            };
            format!("({} {} {})", print_pat(left)?, sym, print_expr(right)?)
        }
        Expr::Sequence { expressions, .. } => {
            let parts: Vec<String> = expressions
                .iter()
                .map(print_expr)
                .collect::<Result<_, _>>()?;
            format!("({})", parts.join(", "))
        }
        Expr::Chain { expression, .. } => format!("({})", print_expr(expression)?),
        Expr::PrivateName(_) => {
            return Err("private names cannot be persisted in a REPL snapshot".into());
        }
        Expr::Import { .. } => {
            return Err("dynamic import cannot be persisted in a REPL snapshot".into());
        }
        Expr::Unsupported { .. } => {
            return Err("unsupported syntax cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_array(elements: &[Option<crate::ast::ExprOrSpread>]) -> Result<String, String> {
    let mut parts = Vec::new();
    for e in elements {
        use crate::ast::ExprOrSpread;
        match e {
            None => parts.push(String::new()),
            Some(ExprOrSpread::Expr(x)) => parts.push(print_expr(x)?),
            Some(ExprOrSpread::Spread { argument, .. }) => {
                parts.push(format!("...{}", print_expr(argument)?));
            }
        }
    }
    Ok(format!("[{}]", parts.join(", ")))
}

fn print_object(properties: &[ObjectMember]) -> Result<String, String> {
    let mut parts = Vec::new();
    for member in properties {
        use crate::ast::PropKind;
        match member {
            ObjectMember::Spread { argument, .. } => {
                parts.push(format!("...{}", print_expr(argument)?));
            }
            ObjectMember::Prop(p) => {
                let key = print_ast_prop_key(&p.key)?;
                if p.method || matches!(p.kind, PropKind::Get | PropKind::Set) {
                    let Expr::Function(f) = &p.value else {
                        return Err("method without function body in REPL printer".into());
                    };
                    let params: Vec<String> =
                        f.params.iter().map(print_pat).collect::<Result<_, _>>()?;
                    let body = match &f.body {
                        FunctionBody::Block(b) => print_block(b)?,
                        FunctionBody::Expr(e) => {
                            format!("{{ return {}; }}", print_expr(e)?)
                        }
                    };
                    let kw = match p.kind {
                        PropKind::Get => "get ",
                        PropKind::Set => "set ",
                        PropKind::Init => "",
                    };
                    parts.push(format!(
                        "{kw}{key}({params}) {body}",
                        params = params.join(", ")
                    ));
                } else if p.shorthand {
                    parts.push(key);
                } else {
                    parts.push(format!("{key}: {}", print_expr(&p.value)?));
                }
            }
        }
    }
    Ok(format!("{{{}}}", parts.join(", ")))
}
