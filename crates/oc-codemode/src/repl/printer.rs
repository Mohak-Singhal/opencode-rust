//! JavaScript closure source printer used by REPL persistence.

use crate::ast::{
    Expr, Function, FunctionBody, FunctionKind, Lit, LitValue, LogicalOp, ObjectMember, Pat,
    PropKey as AstPropKey, Stmt, Template, UnaryOp, UpdateOp,
};

// ---------------------------------------------------------------------------
// Closure source printer
// ---------------------------------------------------------------------------

fn quote_units(units: &[u16]) -> String {
    let mut out = String::with_capacity(units.len() + 2);
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x0A => out.push_str("\\n"),
            0x0D => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0C => out.push_str("\\f"),
            0x0B => out.push_str("\\v"),
            0x00 => out.push_str("\\0"),
            0x20..=0x7E => out.push(u as u8 as char),
            _ => {
                // Try a valid surrogate pair first.
                if (0xD800..0xDC00).contains(&u)
                    && i + 1 < units.len()
                    && (0xDC00..0xE000).contains(&units[i + 1])
                {
                    let pair =
                        ((u as u32 - 0xD800) << 10) + (units[i + 1] as u32 - 0xDC00) + 0x10000;
                    if let Some(c) = char::from_u32(pair) {
                        out.push(c);
                        i += 2;
                        continue;
                    }
                }
                out.push_str(&format!("\\u{u:04X}"));
            }
        }
        i += 1;
    }
    out.push('"');
    out
}

fn raw_template(units: &[u16]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&units[i + 1])
        {
            let pair = ((u as u32 - 0xD800) << 10) + (units[i + 1] as u32 - 0xDC00) + 0x10000;
            if let Some(c) = char::from_u32(pair) {
                out.push(c);
                i += 2;
                continue;
            }
        }
        if u < 0x80 && (u as u8).is_ascii_graphic() || u == 0x20 {
            out.push(u as u8 as char);
        } else {
            out.push_str(&format!("\\u{u:04X}"));
        }
        i += 1;
    }
    out
}

/// Prints a closure's function as source an expression parser accepts anywhere a
/// function expression is legal. Every compound expression is fully
/// parenthesized, so precedence never needs tracking. Constructs outside the
/// printer's coverage fail the snapshot.
pub fn print_function(f: &Function) -> Result<String, String> {
    let params: Vec<String> = f.params.iter().map(print_pat).collect::<Result<_, _>>()?;
    let body = match &f.body {
        FunctionBody::Block(block) => print_block(block)?,
        FunctionBody::Expr(expr) => format!("({})", print_expr(expr)?),
    };
    let name =
        f.id.as_ref()
            .map(|i| i.name.to_string())
            .unwrap_or_default();
    let async_kw = if f.is_async { "async " } else { "" };
    let gen_kw = if f.is_generator { "*" } else { "" };
    Ok(match f.kind {
        FunctionKind::Arrow => {
            format!("{async_kw}({params}) => {body}", params = params.join(", "))
        }
        _ => {
            if f.is_generator {
                format!(
                    "{async_kw}function{gen_kw} {name}({params}) {body}",
                    params = params.join(", ")
                )
            } else if name.is_empty() {
                format!(
                    "{async_kw}function({params}) {body}",
                    params = params.join(", ")
                )
            } else {
                format!(
                    "{async_kw}function {name}({params}) {body}",
                    params = params.join(", ")
                )
            }
        }
    })
}

fn print_block(block: &crate::ast::Block) -> Result<String, String> {
    let mut out = String::from("{");
    for stmt in &block.body {
        out.push_str(&print_stmt(stmt)?);
        out.push('\n');
    }
    out.push('}');
    Ok(out)
}

fn print_stmt_as_block(stmt: &Stmt) -> Result<String, String> {
    Ok(format!("{{{}}}", print_stmt(stmt)?))
}

fn print_var_decl(decl: &crate::ast::VarDecl) -> Result<String, String> {
    let mut parts = Vec::new();
    for d in &decl.declarations {
        let pat = print_pat(&d.id)?;
        match &d.init {
            Some(init) => parts.push(format!("{pat} = {}", print_expr(init)?)),
            None => parts.push(pat),
        }
    }
    Ok(format!("{} {}", decl.kind.as_str(), parts.join(", ")))
}

fn print_stmt(stmt: &Stmt) -> Result<String, String> {
    Ok(match stmt {
        Stmt::Expr { expr, .. } => format!("{};", print_expr(expr)?),
        Stmt::Block(block) => print_block(block)?,
        Stmt::Empty(_) => ";".into(),
        Stmt::Return { argument, .. } => match argument {
            Some(a) => format!("return {};", print_expr(a)?),
            None => "return;".into(),
        },
        Stmt::Labeled { label, body, .. } => {
            format!("{}: {}", label.name, print_stmt(body)?)
        }
        Stmt::Break { label, .. } => match label {
            Some(l) => format!("break {};", l.name),
            None => "break;".into(),
        },
        Stmt::Continue { label, .. } => match label {
            Some(l) => format!("continue {};", l.name),
            None => "continue;".into(),
        },
        Stmt::If {
            test,
            consequent,
            alternate,
            ..
        } => {
            let head = format!(
                "if ({}) {}",
                print_expr(test)?,
                print_stmt_as_block(consequent)?
            );
            match alternate {
                Some(alt) => format!("{head} else {}", print_stmt_as_block(alt)?),
                None => head,
            }
        }
        Stmt::Switch {
            discriminant,
            cases,
            ..
        } => print_switch(discriminant, cases)?,
        Stmt::Throw { argument, .. } => format!("throw {};", print_expr(argument)?),
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => print_try(block, handler, finalizer)?,
        Stmt::While { test, body, .. } => {
            format!(
                "while ({}) {}",
                print_expr(test)?,
                print_stmt_as_block(body)?
            )
        }
        Stmt::DoWhile { body, test, .. } => {
            format!(
                "do {} while ({});",
                print_stmt_as_block(body)?,
                print_expr(test)?
            )
        }
        Stmt::For {
            init,
            test,
            update,
            body,
            ..
        } => print_for(init, test, update, body)?,
        Stmt::ForIn {
            left, right, body, ..
        } => {
            let l = print_head(left)?;
            format!(
                "for ({l} in {}) {}",
                print_expr(right)?,
                print_stmt_as_block(body)?
            )
        }
        Stmt::ForOf {
            left,
            right,
            is_await,
            body,
            ..
        } => {
            let l = print_head(left)?;
            let kw = if *is_await { "for await" } else { "for" };
            format!(
                "{kw} ({l} of {}) {}",
                print_expr(right)?,
                print_stmt_as_block(body)?
            )
        }
        Stmt::FunctionDecl(f) => print_function(f)?,
        Stmt::VarDecl(d) => format!("{};", print_var_decl(d)?),
        Stmt::ClassDecl(_) => {
            return Err("classes cannot be persisted in a REPL snapshot yet".into());
        }
        Stmt::Import(_) | Stmt::Export(_) => {
            return Err("imports/exports cannot be persisted in a REPL snapshot".into());
        }
        Stmt::Unsupported { .. } => {
            return Err("unsupported syntax cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_switch(discriminant: &Expr, cases: &[crate::ast::SwitchCase]) -> Result<String, String> {
    let mut out = format!("switch ({}) {{", print_expr(discriminant)?);
    for case in cases {
        match &case.test {
            Some(t) => out.push_str(&format!("case {}:", print_expr(t)?)),
            None => out.push_str("default:"),
        }
        for s in &case.consequent {
            out.push_str(&print_stmt(s)?);
        }
    }
    out.push('}');
    Ok(out)
}

fn print_try(
    block: &crate::ast::Block,
    handler: &Option<crate::ast::CatchClause>,
    finalizer: &Option<crate::ast::Block>,
) -> Result<String, String> {
    let mut out = format!("try {}", print_block(block)?);
    if let Some(h) = handler {
        match &h.param {
            Some(p) => out.push_str(&format!(
                " catch ({}) {}",
                print_pat(p)?,
                print_block(&h.body)?
            )),
            None => out.push_str(&format!(" catch {}", print_block(&h.body)?)),
        }
    }
    if let Some(fin) = finalizer {
        out.push_str(&format!(" finally {}", print_block(fin)?));
    }
    Ok(out)
}

fn print_for(
    init: &Option<crate::ast::ForInit>,
    test: &Option<Expr>,
    update: &Option<Expr>,
    body: &Stmt,
) -> Result<String, String> {
    Ok({
        let init_s = match init {
            None => String::new(),
            Some(crate::ast::ForInit::Var(d)) => print_var_decl(d)?,
            Some(crate::ast::ForInit::Expr(e)) => print_expr(e)?,
        };
        let test_s = test
            .as_ref()
            .map(print_expr)
            .transpose()?
            .unwrap_or_default();
        let upd_s = update
            .as_ref()
            .map(print_expr)
            .transpose()?
            .unwrap_or_default();
        format!(
            "for ({init_s}; {test_s}; {upd_s}) {}",
            print_stmt_as_block(body)?
        )
    })
}

fn print_head(head: &crate::ast::ForHead) -> Result<String, String> {
    use crate::ast::ForHead;
    Ok(match head {
        ForHead::Var(d) => print_var_decl(d)?,
        ForHead::Pat(p) => print_pat(p)?,
    })
}

fn print_pat(pat: &Pat) -> Result<String, String> {
    Ok(match pat {
        Pat::Ident(i) => i.name.to_string(),
        Pat::Member(m) => print_member(m)?,
        Pat::Object { properties, .. } => {
            let mut parts = Vec::new();
            for prop in properties {
                use crate::ast::ObjectPatMember;
                match prop {
                    ObjectPatMember::Rest { argument, .. } => {
                        parts.push(format!("...{}", print_pat(argument)?));
                    }
                    ObjectPatMember::Prop(p) => {
                        let key = print_ast_prop_key(&p.key)?;
                        let value = print_pat(&p.value)?;
                        if p.shorthand {
                            parts.push(key);
                        } else {
                            parts.push(format!("{key}: {value}"));
                        }
                    }
                }
            }
            format!("{{{}}}", parts.join(", "))
        }
        Pat::Array { elements, .. } => {
            let mut parts = Vec::new();
            for e in elements {
                match e {
                    Some(p) => parts.push(print_pat(p)?),
                    None => parts.push(String::new()),
                }
            }
            format!("[{}]", parts.join(", "))
        }
        Pat::Rest { argument, .. } => format!("...{}", print_pat(argument)?),
        Pat::Assign { left, right, .. } => {
            format!("{} = {}", print_pat(left)?, print_expr(right)?)
        }
    })
}

fn print_ast_prop_key(key: &AstPropKey) -> Result<String, String> {
    Ok(match key {
        AstPropKey::Ident(i) => i.name.to_string(),
        AstPropKey::Lit(l) => print_lit(l)?,
        AstPropKey::Computed(e) => format!("[{}]", print_expr(e)?),
        AstPropKey::Private(_) => {
            return Err("private names cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_lit(lit: &Lit) -> Result<String, String> {
    Ok(match &lit.value {
        LitValue::Null => "null".into(),
        LitValue::Bool(b) => b.to_string(),
        LitValue::Number(n) => {
            if n.is_nan() {
                "NaN".into()
            } else if *n == f64::INFINITY {
                "Infinity".into()
            } else if *n == f64::NEG_INFINITY {
                "(-Infinity)".into()
            } else {
                crate::number::to_string(*n)
            }
        }
        LitValue::String(units) => quote_units(units),
        LitValue::Regex { pattern, flags } => format!("/{pattern}/{flags}"),
        LitValue::BigInt(digits) => format!("{digits}n"),
    })
}

fn print_template(t: &Template) -> Result<String, String> {
    let mut out = String::from("`");
    for (i, quasi) in t.quasis.iter().enumerate() {
        out.push_str(&raw_template(&quasi.raw));
        if i < t.expressions.len() {
            out.push_str("${");
            out.push_str(&print_expr(&t.expressions[i])?);
            out.push('}');
        }
    }
    out.push('`');
    Ok(out)
}

fn print_member(m: &crate::ast::Member) -> Result<String, String> {
    use crate::ast::MemberProp;
    let obj = print_expr(&m.object)?;
    let opt = if m.optional { "?." } else { "." };
    Ok(match &m.property {
        MemberProp::Ident(i) => format!("({obj}){opt}{}", i.name),
        MemberProp::Computed(e) => format!(
            "({obj}){}[{}]",
            if m.optional { "?." } else { "" },
            print_expr(e)?
        ),
        MemberProp::Private(_) => {
            return Err("private members cannot be persisted in a REPL snapshot".into());
        }
    })
}

fn print_args(args: &[crate::ast::ExprOrSpread]) -> Result<String, String> {
    let mut parts = Vec::new();
    for a in args {
        use crate::ast::ExprOrSpread;
        match a {
            ExprOrSpread::Expr(e) => parts.push(print_expr(e)?),
            ExprOrSpread::Spread { argument, .. } => {
                parts.push(format!("...{}", print_expr(argument)?));
            }
        }
    }
    Ok(parts.join(", "))
}

fn print_expr(expr: &Expr) -> Result<String, String> {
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
