//! Import and export declaration nodes.

use super::*;

/// acorn's `parseModuleExportName`: an identifier, or a string literal without lone surrogates.
#[derive(Debug, Clone)]
pub enum ModuleName {
    Ident(Ident),
    Str { value: Utf16, loc: Loc },
}

impl ModuleName {
    pub fn loc(&self) -> Loc {
        match self {
            ModuleName::Ident(i) => i.loc,
            ModuleName::Str { loc, .. } => *loc,
        }
    }

    /// The name as a string (an identifier's name or the literal's value).
    pub fn name(&self) -> String {
        match self {
            ModuleName::Ident(i) => i.name.to_string(),
            ModuleName::Str { value, .. } => String::from_utf16_lossy(value),
        }
    }
}

/// `ImportAttribute` (`with { type: "json" }`): the key is an identifier or a string literal, the value a string.
#[derive(Debug, Clone)]
pub struct ImportAttr {
    pub key: ModuleName,
    pub value: Lit,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum ImportSpec {
    /// `import x from`
    Default { local: Ident, loc: Loc },
    /// `import * as x from`
    Namespace { local: Ident, loc: Loc },
    /// `import { a as b } from` (without `as`, `local` is the same node as `imported`).
    Named {
        imported: ModuleName,
        local: Ident,
        loc: Loc,
    },
}

impl ImportSpec {
    pub fn local(&self) -> &Ident {
        match self {
            ImportSpec::Default { local, .. }
            | ImportSpec::Namespace { local, .. }
            | ImportSpec::Named { local, .. } => local,
        }
    }

    pub fn loc(&self) -> Loc {
        match self {
            ImportSpec::Default { loc, .. }
            | ImportSpec::Namespace { loc, .. }
            | ImportSpec::Named { loc, .. } => *loc,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportDecl {
    pub specifiers: Vec<ImportSpec>,
    /// The module specifier (a string literal).
    pub source: Lit,
    pub attributes: Vec<ImportAttr>,
    pub loc: Loc,
}

/// `ExportSpecifier`: without `as`, `exported` is the same node as `local`.
#[derive(Debug, Clone)]
pub struct ExportSpec {
    pub local: ModuleName,
    pub exported: ModuleName,
    pub loc: Loc,
}

/// What `export default` exports: a function or class declaration, or an expression.
#[derive(Debug, Clone)]
pub enum ExportDefault {
    Decl(Stmt),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ExportDecl {
    Named {
        declaration: Option<Stmt>,
        specifiers: Vec<ExportSpec>,
        source: Option<Lit>,
        attributes: Vec<ImportAttr>,
        loc: Loc,
    },
    Default {
        declaration: ExportDefault,
        loc: Loc,
    },
    All {
        exported: Option<ModuleName>,
        source: Lit,
        attributes: Vec<ImportAttr>,
        loc: Loc,
    },
}

impl ExportDecl {
    pub fn loc(&self) -> Loc {
        match self {
            ExportDecl::Named { loc, .. }
            | ExportDecl::Default { loc, .. }
            | ExportDecl::All { loc, .. } => *loc,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            ExportDecl::Named { .. } => "ExportNamedDeclaration",
            ExportDecl::Default { .. } => "ExportDefaultDeclaration",
            ExportDecl::All { .. } => "ExportAllDeclaration",
        }
    }
}
