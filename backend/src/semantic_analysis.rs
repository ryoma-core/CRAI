use std::path::Path;

use serde::Serialize;
use syn::visit::{self, Visit};
use syn::UseTree;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLanguage {
    Rust,
    Cpp,
    C,
    Glsl,
    Hlsl,
    Wgsl,
    Python,
    Json,
    Toml,
    Yaml,
    Xml,
    #[serde(rename = "typescript")]
    TypeScript,
    #[serde(rename = "javascript")]
    JavaScript,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Module,
    TypeAlias,
    Constant,
    Static,
    Class,
    Interface,
    Method,
    Variable,
    Namespace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SemanticSymbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModuleDependency {
    pub source_module: String,
    pub target: String,
    pub dependency_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SemanticAnalysis {
    pub path: String,
    pub language: SourceLanguage,
    pub symbols: Vec<SemanticSymbol>,
    pub dependencies: Vec<ModuleDependency>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalysisError {
    UnsupportedLanguage,
    InvalidUtf8,
    Parse(String),
}

impl std::fmt::Display for AnalysisError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedLanguage => write!(formatter, "unsupported source language"),
            Self::InvalidUtf8 => write!(formatter, "source is not valid UTF-8"),
            Self::Parse(message) => write!(formatter, "source syntax parse failed: {message}"),
        }
    }
}

impl std::error::Error for AnalysisError {}

struct RustSemanticVisitor {
    module_stack: Vec<String>,
    symbols: Vec<SemanticSymbol>,
    dependencies: Vec<ModuleDependency>,
}

impl RustSemanticVisitor {
    fn new() -> Self {
        Self {
            module_stack: Vec::new(),
            symbols: Vec::new(),
            dependencies: Vec::new(),
        }
    }

    fn current_module(&self) -> String {
        if self.module_stack.is_empty() {
            "crate".to_string()
        } else {
            format!("crate::{}", self.module_stack.join("::"))
        }
    }

    fn add_symbol(&mut self, name: String, kind: SymbolKind, public: bool) {
        let qualified_name = format!("{}::{name}", self.current_module());
        self.symbols.push(SemanticSymbol {
            name,
            qualified_name,
            kind,
            public,
        });
    }

    fn add_use_tree(&mut self, tree: &UseTree, prefix: &str) {
        match tree {
            UseTree::Path(path) => {
                let next = if prefix.is_empty() {
                    path.ident.to_string()
                } else {
                    format!("{prefix}::{}", path.ident)
                };
                self.add_use_tree(&path.tree, &next);
            }
            UseTree::Name(name) => {
                let target = if prefix.is_empty() {
                    name.ident.to_string()
                } else {
                    format!("{prefix}::{}", name.ident)
                };
                self.dependencies.push(ModuleDependency {
                    source_module: self.current_module(),
                    target,
                    dependency_kind: "use".to_string(),
                });
            }
            UseTree::Rename(rename) => {
                let target = if prefix.is_empty() {
                    rename.ident.to_string()
                } else {
                    format!("{prefix}::{}", rename.ident)
                };
                self.dependencies.push(ModuleDependency {
                    source_module: self.current_module(),
                    target,
                    dependency_kind: "use".to_string(),
                });
            }
            UseTree::Glob(_) => self.dependencies.push(ModuleDependency {
                source_module: self.current_module(),
                target: format!("{prefix}::*"),
                dependency_kind: "glob_use".to_string(),
            }),
            UseTree::Group(group) => {
                for item in &group.items {
                    self.add_use_tree(item, prefix);
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for RustSemanticVisitor {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.add_symbol(
            item.sig.ident.to_string(),
            SymbolKind::Function,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        self.module_stack.push(item.sig.ident.to_string());
        visit::visit_item_fn(self, item);
        self.module_stack.pop();
    }

    fn visit_expr_call(&mut self, expression: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = expression.func.as_ref() {
            let target = path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if !target.is_empty() {
                self.dependencies.push(ModuleDependency {
                    source_module: self.current_module(),
                    target,
                    dependency_kind: "call".to_string(),
                });
            }
        }
        visit::visit_expr_call(self, expression);
    }

    fn visit_expr_method_call(&mut self, expression: &'ast syn::ExprMethodCall) {
        self.dependencies.push(ModuleDependency {
            source_module: self.current_module(),
            target: expression.method.to_string(),
            dependency_kind: "call".to_string(),
        });
        visit::visit_expr_method_call(self, expression);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.add_symbol(
            item.ident.to_string(),
            SymbolKind::Struct,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.add_symbol(
            item.ident.to_string(),
            SymbolKind::Enum,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_enum(self, item);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.add_symbol(
            item.ident.to_string(),
            SymbolKind::Trait,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_trait(self, item);
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        self.add_symbol(
            item.ident.to_string(),
            SymbolKind::TypeAlias,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_type(self, item);
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.add_symbol(
            item.ident.to_string(),
            SymbolKind::Constant,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_const(self, item);
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.add_symbol(
            item.ident.to_string(),
            SymbolKind::Static,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_static(self, item);
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let name = item.ident.to_string();
        self.add_symbol(
            name.clone(),
            SymbolKind::Module,
            matches!(item.vis, syn::Visibility::Public(_)),
        );
        if let Some((_, items)) = &item.content {
            self.module_stack.push(name);
            for child in items {
                self.visit_item(child);
            }
            self.module_stack.pop();
        } else {
            self.dependencies.push(ModuleDependency {
                source_module: self.current_module(),
                target: name,
                dependency_kind: "mod".to_string(),
            });
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.add_use_tree(&item.tree, "");
    }
}

fn cpp_find_identifier(node: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    if matches!(
        node.kind(),
        "identifier" | "type_identifier" | "namespace_identifier"
    ) {
        return node.utf8_text(source.as_bytes()).ok().map(str::to_string);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(name) = cpp_find_identifier(child, source) {
            return Some(name);
        }
    }
    None
}
fn cpp_node_name(node: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    if let Some(name) = node.child_by_field_name("name") {
        let value = name.utf8_text(source.as_bytes()).ok()?.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    if node.kind() == "function_definition" {
        if let Some(declarator) = node.child_by_field_name("declarator") {
            return cpp_find_identifier(declarator, source);
        }
    }
    None
}

fn walk_cpp_ast(
    node: tree_sitter::Node<'_>,
    source: &str,
    scopes: &mut Vec<String>,
    symbols: &mut Vec<SemanticSymbol>,
    dependencies: &mut Vec<ModuleDependency>,
) {
    let kind = node.kind();
    let name = cpp_node_name(node, source);
    let symbol_kind = match kind {
        "function_definition" => Some(SymbolKind::Function),
        "class_specifier" | "struct_specifier" => Some(SymbolKind::Struct),
        "enum_specifier" => Some(SymbolKind::Enum),
        "namespace_definition" => Some(SymbolKind::Module),
        "alias_declaration" | "type_definition" => Some(SymbolKind::TypeAlias),
        _ => None,
    };
    if let (Some(name), Some(kind)) = (name.clone(), symbol_kind) {
        let scope = if scopes.is_empty() {
            "global".to_string()
        } else {
            scopes.join("::")
        };
        symbols.push(SemanticSymbol {
            qualified_name: format!("{scope}::{name}"),
            name,
            kind,
            public: true,
        });
    }
    if matches!(
        kind,
        "namespace_definition" | "function_definition" | "class_specifier" | "struct_specifier"
    ) {
        if let Some(value) = name.as_ref() {
            scopes.push(value.clone());
        }
    }
    if kind == "call_expression" {
        if let Some(function) = node.child_by_field_name("function") {
            if let Ok(target) = function.utf8_text(source.as_bytes()) {
                dependencies.push(ModuleDependency {
                    source_module: scopes.join("::"),
                    target: target.trim().to_string(),
                    dependency_kind: "call".to_string(),
                });
            }
        }
    }
    if kind == "preproc_include" {
        if let Some(path) = node.child_by_field_name("path") {
            if let Ok(target) = path.utf8_text(source.as_bytes()) {
                let is_system_include = target.trim_start().starts_with('<');
                dependencies.push(ModuleDependency {
                    source_module: scopes.join("::"),
                    target: target.trim_matches(['<', '>', '"']).to_string(),
                    dependency_kind: if is_system_include {
                        "system_include"
                    } else {
                        "include"
                    }
                    .to_string(),
                });
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_cpp_ast(child, source, scopes, symbols, dependencies);
    }
    if matches!(
        kind,
        "namespace_definition" | "function_definition" | "class_specifier" | "struct_specifier"
    ) && name.is_some()
    {
        scopes.pop();
    }
}
fn analyze_cpp_source(path: &str, source: &str) -> Result<SemanticAnalysis, AnalysisError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_cpp::LANGUAGE.into())
        .map_err(|error| AnalysisError::Parse(error.to_string()))?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| AnalysisError::Parse("C++ parser returned no syntax tree".to_string()))?;
    if tree.root_node().has_error() {
        return Err(AnalysisError::Parse(
            "C++ syntax tree contains ERROR or missing nodes".to_string(),
        ));
    }
    let mut symbols = Vec::new();
    let mut dependencies = Vec::new();
    walk_cpp_ast(
        tree.root_node(),
        source,
        &mut Vec::new(),
        &mut symbols,
        &mut dependencies,
    );
    symbols.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    dependencies.sort_by(|a, b| {
        (&a.source_module, &a.target, &a.dependency_kind).cmp(&(
            &b.source_module,
            &b.target,
            &b.dependency_kind,
        ))
    });
    dependencies.dedup();
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language: SourceLanguage::Cpp,
        symbols,
        dependencies,
    })
}

fn graphics_find_identifier(node: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    if matches!(node.kind(), "identifier" | "type_identifier") {
        return node.utf8_text(source.as_bytes()).ok().map(str::to_string);
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if let Some(name) = graphics_find_identifier(child, source) {
            return Some(name);
        }
    }
    None
}
fn walk_graphics_ast(
    node: tree_sitter::Node<'_>,
    source: &str,
    scope: &mut Vec<String>,
    symbols: &mut Vec<SemanticSymbol>,
    dependencies: &mut Vec<ModuleDependency>,
) {
    let kind = node.kind();
    let declaration_kind = match kind {
        "function_definition" | "function_declaration" => Some(SymbolKind::Function),
        "struct_specifier" | "struct_declaration" => Some(SymbolKind::Struct),
        "type_definition" | "alias_declaration" => Some(SymbolKind::TypeAlias),
        _ => None,
    };
    let name = node
        .child_by_field_name("name")
        .and_then(|child| child.utf8_text(source.as_bytes()).ok())
        .map(str::to_string)
        .or_else(|| {
            node.child_by_field_name("declarator")
                .and_then(|child| graphics_find_identifier(child, source))
        });
    if let (Some(name), Some(symbol_kind)) = (name.as_ref(), declaration_kind) {
        let qualified_name = if scope.is_empty() {
            name.clone()
        } else {
            format!("{}::{name}", scope.join("::"))
        };
        symbols.push(SemanticSymbol {
            name: name.clone(),
            qualified_name,
            kind: symbol_kind,
            public: true,
        });
    }

    let scoped_declaration = matches!(
        kind,
        "function_definition" | "function_declaration" | "struct_specifier"
    );
    if scoped_declaration {
        if let Some(name) = name.as_ref() {
            scope.push(name.clone());
        }
    }

    if kind == "call_expression" {
        if let Some(function) = node.child_by_field_name("function") {
            if let Ok(target) = function.utf8_text(source.as_bytes()) {
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target: target.trim().to_string(),
                    dependency_kind: "call".to_string(),
                });
            }
        }
    }
    if kind == "preproc_include" {
        if let Some(path) = node.child_by_field_name("path") {
            if let Ok(target) = path.utf8_text(source.as_bytes()) {
                let is_system_include = target.trim_start().starts_with('<');
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target: target.trim_matches(['<', '>', '"']).to_string(),
                    dependency_kind: if is_system_include {
                        "system_include"
                    } else {
                        "include"
                    }
                    .to_string(),
                });
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_graphics_ast(child, source, scope, symbols, dependencies);
    }
    if scoped_declaration && name.is_some() {
        scope.pop();
    }
}

fn analyze_graphics_source(
    path: &str,
    source: &str,
    language: SourceLanguage,
    grammar: tree_sitter::Language,
) -> Result<SemanticAnalysis, AnalysisError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar)
        .map_err(|e| AnalysisError::Parse(e.to_string()))?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| AnalysisError::Parse("shader parser returned no syntax tree".to_string()))?;
    if tree.root_node().has_error() {
        return Err(AnalysisError::Parse(
            "shader syntax tree contains ERROR or missing nodes".to_string(),
        ));
    }
    let mut symbols = Vec::new();
    let mut dependencies = Vec::new();
    walk_graphics_ast(
        tree.root_node(),
        source,
        &mut Vec::new(),
        &mut symbols,
        &mut dependencies,
    );
    symbols.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    dependencies.sort_by(|a, b| (&a.source_module, &a.target).cmp(&(&b.source_module, &b.target)));
    dependencies.dedup();
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language,
        symbols,
        dependencies,
    })
}

fn collect_wgsl_calls(
    block: &naga::Block,
    source_function: &str,
    functions: &naga::Arena<naga::Function>,
    dependencies: &mut Vec<ModuleDependency>,
) {
    for statement in block.iter() {
        match statement {
            naga::Statement::Call { function, .. } => {
                if let Some(target) = functions[*function].name.as_deref() {
                    dependencies.push(ModuleDependency {
                        source_module: source_function.to_string(),
                        target: target.to_string(),
                        dependency_kind: "call".to_string(),
                    });
                }
            }
            naga::Statement::Block(inner) => {
                collect_wgsl_calls(inner, source_function, functions, dependencies);
            }
            naga::Statement::If { accept, reject, .. } => {
                collect_wgsl_calls(accept, source_function, functions, dependencies);
                collect_wgsl_calls(reject, source_function, functions, dependencies);
            }
            naga::Statement::Switch { cases, .. } => {
                for case in cases {
                    collect_wgsl_calls(&case.body, source_function, functions, dependencies);
                }
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                collect_wgsl_calls(body, source_function, functions, dependencies);
                collect_wgsl_calls(continuing, source_function, functions, dependencies);
            }
            _ => {}
        }
    }
}

fn analyze_wgsl_source(path: &str, source: &str) -> Result<SemanticAnalysis, AnalysisError> {
    let module = naga::front::wgsl::parse_str(source)
        .map_err(|error| AnalysisError::Parse(error.emit_to_string(source)))?;
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    validator
        .validate(&module)
        .map_err(|error| AnalysisError::Parse(error.to_string()))?;
    let mut symbols = Vec::new();
    let mut dependencies = Vec::new();
    for (_, ty) in module.types.iter() {
        if let Some(name) = ty.name.as_deref() {
            symbols.push(SemanticSymbol {
                name: name.to_string(),
                qualified_name: name.to_string(),
                kind: SymbolKind::Struct,
                public: true,
            });
        }
    }
    for (_, function) in module.functions.iter() {
        if let Some(name) = function.name.as_deref() {
            symbols.push(SemanticSymbol {
                name: name.to_string(),
                qualified_name: name.to_string(),
                kind: SymbolKind::Function,
                public: true,
            });
            collect_wgsl_calls(&function.body, name, &module.functions, &mut dependencies);
        }
    }
    for entry in &module.entry_points {
        collect_wgsl_calls(
            &entry.function.body,
            &entry.name,
            &module.functions,
            &mut dependencies,
        );
        symbols.push(SemanticSymbol {
            name: entry.name.clone(),
            qualified_name: entry.name.clone(),
            kind: SymbolKind::Function,
            public: true,
        });
    }
    symbols.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    symbols.dedup_by(|a, b| a.qualified_name == b.qualified_name);
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language: SourceLanguage::Wgsl,
        symbols,
        dependencies,
    })
}

fn walk_markup_ast(
    node: tree_sitter::Node<'_>,
    source: &str,
    _language: SourceLanguage,
    symbols: &mut Vec<SemanticSymbol>,
) {
    if node.kind() == "block_mapping_pair" {
        if let Some(key) = node.child_by_field_name("key") {
            if let Ok(name) = key.utf8_text(source.as_bytes()) {
                let name = name.trim_matches(['"', '\'']);
                if !name.is_empty() {
                    symbols.push(SemanticSymbol {
                        name: name.to_string(),
                        qualified_name: name.to_string(),
                        kind: SymbolKind::Constant,
                        public: true,
                    });
                }
            }
        }
    } else if matches!(node.kind(), "Name" | "tag_name") {
        if let Ok(name) = node.utf8_text(source.as_bytes()) {
            let name = name.trim();
            if !name.is_empty() {
                symbols.push(SemanticSymbol {
                    name: name.to_string(),
                    qualified_name: name.to_string(),
                    kind: SymbolKind::Module,
                    public: true,
                });
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_markup_ast(child, source, _language, symbols);
    }
}
fn analyze_markup_source(
    path: &str,
    source: &str,
    language: SourceLanguage,
    grammar: tree_sitter::Language,
) -> Result<SemanticAnalysis, AnalysisError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar)
        .map_err(|e| AnalysisError::Parse(e.to_string()))?;
    let tree = parser.parse(source, None).ok_or_else(|| {
        AnalysisError::Parse("structured document parser returned no syntax tree".to_string())
    })?;
    if tree.root_node().has_error() {
        return Err(AnalysisError::Parse(
            "structured document contains syntax errors".to_string(),
        ));
    }
    let mut symbols = Vec::new();
    walk_markup_ast(tree.root_node(), source, language, &mut symbols);
    symbols.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    symbols.dedup_by(|a, b| a.qualified_name == b.qualified_name);
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language,
        symbols,
        dependencies: Vec::new(),
    })
}

fn walk_python_ast(
    node: tree_sitter::Node<'_>,
    source: &str,
    scope: &mut Vec<String>,
    symbols: &mut Vec<SemanticSymbol>,
    dependencies: &mut Vec<ModuleDependency>,
) {
    let kind = node.kind();
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(source.as_bytes()).ok())
        .map(str::to_string);
    let symbol_kind = match kind {
        "function_definition" => Some(SymbolKind::Function),
        "class_definition" => Some(SymbolKind::Struct),
        _ => None,
    };
    if let (Some(name), Some(sk)) = (name.clone(), symbol_kind) {
        let q = if scope.is_empty() {
            name.clone()
        } else {
            format!("{}::{name}", scope.join("::"))
        };
        symbols.push(SemanticSymbol {
            name: name.clone(),
            qualified_name: q,
            kind: sk,
            public: !name.starts_with('_'),
        });
        scope.push(name);
    }
    if kind == "call" {
        if let Some(function) = node.child_by_field_name("function") {
            if let Ok(target) = function.utf8_text(source.as_bytes()) {
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target: target.trim().to_string(),
                    dependency_kind: "call".to_string(),
                });
            }
        }
    }
    if kind == "import_statement" || kind == "import_from_statement" {
        if let Ok(text) = node.utf8_text(source.as_bytes()) {
            let trimmed = text.trim();
            let target = if let Some(rest) = trimmed.strip_prefix("from ") {
                rest.split_whitespace().next().unwrap_or_default()
            } else if let Some(rest) = trimmed.strip_prefix("import ") {
                rest.split(',')
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
            } else {
                ""
            };
            if !target.is_empty() {
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target: target.to_string(),
                    dependency_kind: "import".to_string(),
                });
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_python_ast(child, source, scope, symbols, dependencies);
    }
    if symbol_kind.is_some() && name.is_some() {
        scope.pop();
    }
}
fn analyze_python_source(path: &str, source: &str) -> Result<SemanticAnalysis, AnalysisError> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .map_err(|e| AnalysisError::Parse(e.to_string()))?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| AnalysisError::Parse("Python parser returned no syntax tree".to_string()))?;
    if tree.root_node().has_error() {
        return Err(AnalysisError::Parse(
            "Python syntax tree contains ERROR or missing nodes".to_string(),
        ));
    }
    let mut symbols = Vec::new();
    let mut dependencies = Vec::new();
    walk_python_ast(
        tree.root_node(),
        source,
        &mut Vec::new(),
        &mut symbols,
        &mut dependencies,
    );
    symbols.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    dependencies.sort_by(|a, b| a.target.cmp(&b.target));
    dependencies.dedup();
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language: SourceLanguage::Python,
        symbols,
        dependencies,
    })
}
fn analyze_json_source(path: &str, source: &str) -> Result<SemanticAnalysis, AnalysisError> {
    let value: serde_json::Value =
        serde_json::from_str(source).map_err(|e| AnalysisError::Parse(e.to_string()))?;
    fn visit(v: &serde_json::Value, prefix: &str, out: &mut Vec<SemanticSymbol>) {
        match v {
            serde_json::Value::Object(map) => {
                for (k, child) in map {
                    let q = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    out.push(SemanticSymbol {
                        name: k.clone(),
                        qualified_name: q.clone(),
                        kind: SymbolKind::Constant,
                        public: true,
                    });
                    visit(child, &q, out);
                }
            }
            serde_json::Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    visit(child, &format!("{prefix}[{i}]"), out);
                }
            }
            _ => {}
        }
    }
    let mut symbols = Vec::new();
    visit(&value, "", &mut symbols);
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language: SourceLanguage::Json,
        symbols,
        dependencies: Vec::new(),
    })
}
fn analyze_toml_source(path: &str, source: &str) -> Result<SemanticAnalysis, AnalysisError> {
    let value: toml::Value =
        toml::from_str(source).map_err(|e| AnalysisError::Parse(e.to_string()))?;
    fn visit(v: &toml::Value, prefix: &str, out: &mut Vec<SemanticSymbol>) {
        match v {
            toml::Value::Table(map) => {
                for (k, child) in map {
                    let q = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    out.push(SemanticSymbol {
                        name: k.clone(),
                        qualified_name: q.clone(),
                        kind: SymbolKind::Constant,
                        public: true,
                    });
                    visit(child, &q, out);
                }
            }
            toml::Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    visit(child, &format!("{prefix}[{i}]"), out);
                }
            }
            _ => {}
        }
    }
    let mut symbols = Vec::new();
    visit(&value, "", &mut symbols);
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language: SourceLanguage::Toml,
        symbols,
        dependencies: Vec::new(),
    })
}
fn typescript_text(node: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    node.utf8_text(source.as_bytes())
        .ok()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn typescript_symbol_name(node: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    let name = node.child_by_field_name("name")?;
    matches!(
        name.kind(),
        "identifier" | "type_identifier" | "property_identifier" | "private_property_identifier"
    )
    .then(|| typescript_text(name, source))
    .flatten()
}

fn walk_typescript_ast(
    node: tree_sitter::Node<'_>,
    source: &str,
    scope: &mut Vec<String>,
    exported: bool,
    symbols: &mut Vec<SemanticSymbol>,
    dependencies: &mut Vec<ModuleDependency>,
) {
    let kind = node.kind();
    let exported = exported
        || node
            .parent()
            .is_some_and(|parent| parent.kind() == "export_statement");
    let name = typescript_symbol_name(node, source);
    let mut declaration_kind = match kind {
        "function_declaration" | "generator_function_declaration" => Some(SymbolKind::Function),
        "class_declaration" | "abstract_class_declaration" => Some(SymbolKind::Class),
        "interface_declaration" => Some(SymbolKind::Interface),
        "type_alias_declaration" => Some(SymbolKind::TypeAlias),
        "enum_declaration" => Some(SymbolKind::Enum),
        "method_definition" | "method_signature" => Some(SymbolKind::Method),
        "module" | "internal_module" => Some(SymbolKind::Namespace),
        _ => None,
    };
    let mut symbol_name = name.clone();

    if kind == "variable_declarator" {
        let parent = node.parent();
        let declaration = parent.and_then(|value| value.parent());
        let top_level = declaration.is_some_and(|value| {
            matches!(
                value.kind(),
                "program" | "export_statement" | "module" | "internal_module"
            )
        });
        let value_is_function = node.child_by_field_name("value").is_some_and(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            )
        });
        if top_level || value_is_function {
            symbol_name = typescript_symbol_name(node, source);
            if value_is_function {
                declaration_kind = Some(SymbolKind::Function);
            } else {
                let declaration_text = parent
                    .and_then(|value| typescript_text(value, source))
                    .unwrap_or_default();
                declaration_kind = Some(if declaration_text.starts_with("const") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                });
            }
        }
    }

    if let (Some(name), Some(symbol_kind)) = (symbol_name.as_ref(), declaration_kind) {
        let qualified_name = if scope.is_empty() {
            name.clone()
        } else {
            format!("{}::{name}", scope.join("::"))
        };
        let has_private_modifier = name.starts_with('#') || {
            let mut cursor = node.walk();
            let has_modifier = node.children(&mut cursor).any(|child| {
                child.kind() == "accessibility_modifier"
                    && typescript_text(child, source).is_some_and(|value| value != "public")
            });
            has_modifier
        };
        symbols.push(SemanticSymbol {
            name: name.clone(),
            qualified_name,
            kind: symbol_kind,
            public: (exported || matches!(symbol_kind, SymbolKind::Method))
                && !has_private_modifier,
        });
    }

    let scoped_declaration = matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "method_definition"
            | "method_signature"
            | "module"
            | "internal_module"
    ) || (kind == "variable_declarator"
        && declaration_kind == Some(SymbolKind::Function));
    if scoped_declaration {
        if let Some(name) = symbol_name.as_ref() {
            scope.push(name.clone());
        }
    }

    if kind == "import_statement" || kind == "export_statement" {
        if let Some(source_node) = node.child_by_field_name("source") {
            if let Some(target) = typescript_text(source_node, source) {
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target: target
                        .trim_matches(|character| character == '\'' || character == '"')
                        .to_string(),
                    dependency_kind: "import".to_string(),
                });
            }
        }
    }
    if kind == "call_expression" {
        if let Some(function) = node
            .child_by_field_name("function")
            .and_then(|child| typescript_text(child, source))
        {
            if function == "import" || function == "require" {
                if let Some(target) = node
                    .child_by_field_name("arguments")
                    .and_then(|arguments| arguments.named_child(0))
                    .and_then(|argument| typescript_text(argument, source))
                {
                    dependencies.push(ModuleDependency {
                        source_module: scope.join("::"),
                        target: target
                            .trim_matches(|character| character == '\'' || character == '"')
                            .to_string(),
                        dependency_kind: "import".to_string(),
                    });
                }
            } else {
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target: function,
                    dependency_kind: "call".to_string(),
                });
            }
        }
    }
    if kind == "new_expression" {
        let constructor = node
            .child_by_field_name("constructor")
            .or_else(|| node.named_child(0))
            .and_then(|child| typescript_text(child, source));
        if let Some(target) = constructor {
            dependencies.push(ModuleDependency {
                source_module: scope.join("::"),
                target,
                dependency_kind: "call".to_string(),
            });
        }
    }
    if matches!(kind, "jsx_opening_element" | "jsx_self_closing_element") {
        if let Some(target) = node
            .child_by_field_name("name")
            .and_then(|child| typescript_text(child, source))
        {
            if target.chars().next().is_some_and(char::is_uppercase) {
                dependencies.push(ModuleDependency {
                    source_module: scope.join("::"),
                    target,
                    dependency_kind: "call".to_string(),
                });
            }
        }
    }

    let child_exported = exported || kind == "export_statement";
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_typescript_ast(child, source, scope, child_exported, symbols, dependencies);
    }
    if scoped_declaration && symbol_name.is_some() {
        scope.pop();
    }
}

fn analyze_typescript_source(
    path: &str,
    source: &str,
    use_tsx_grammar: bool,
    language: SourceLanguage,
) -> Result<SemanticAnalysis, AnalysisError> {
    let grammar: tree_sitter::Language = if use_tsx_grammar {
        tree_sitter_typescript::LANGUAGE_TSX.into()
    } else {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    };
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar)
        .map_err(|error| AnalysisError::Parse(error.to_string()))?;
    let tree = parser.parse(source, None).ok_or_else(|| {
        AnalysisError::Parse("TypeScript parser returned no syntax tree".to_string())
    })?;
    if tree.root_node().has_error() {
        return Err(AnalysisError::Parse(
            "TypeScript/TSX syntax tree contains ERROR or missing nodes".to_string(),
        ));
    }
    let mut symbols = Vec::new();
    let mut dependencies = Vec::new();
    walk_typescript_ast(
        tree.root_node(),
        source,
        &mut Vec::new(),
        false,
        &mut symbols,
        &mut dependencies,
    );
    symbols.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    symbols.dedup_by(|a, b| a.qualified_name == b.qualified_name && a.kind == b.kind);
    dependencies.sort_by(|a, b| {
        (&a.source_module, &a.target, &a.dependency_kind).cmp(&(
            &b.source_module,
            &b.target,
            &b.dependency_kind,
        ))
    });
    dependencies.dedup();
    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language,
        symbols,
        dependencies,
    })
}

pub fn analyze_source(path: &str, source: &[u8]) -> Result<SemanticAnalysis, AnalysisError> {
    let extension = Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let source = std::str::from_utf8(source).map_err(|_| AnalysisError::InvalidUtf8)?;
    if extension == "wgsl" {
        return analyze_wgsl_source(path, source);
    }
    if matches!(
        extension.as_str(),
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++"
    ) {
        return analyze_cpp_source(path, source);
    }
    if matches!(extension.as_str(), "c" | "h") {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_c::LANGUAGE.into())
            .map_err(|e| AnalysisError::Parse(e.to_string()))?;
        let tree = parser
            .parse(source, None)
            .ok_or_else(|| AnalysisError::Parse("C parser returned no syntax tree".to_string()))?;
        if tree.root_node().has_error() {
            return Err(AnalysisError::Parse(
                "C syntax tree contains ERROR or missing nodes".to_string(),
            ));
        }
        let mut symbols = Vec::new();
        let mut dependencies = Vec::new();
        walk_graphics_ast(
            tree.root_node(),
            source,
            &mut Vec::new(),
            &mut symbols,
            &mut dependencies,
        );
        return Ok(SemanticAnalysis {
            path: path.replace('\\', "/"),
            language: SourceLanguage::C,
            symbols,
            dependencies,
        });
    }
    if matches!(extension.as_str(), "hlsl" | "fx") {
        return analyze_graphics_source(
            path,
            source,
            SourceLanguage::Hlsl,
            tree_sitter_hlsl::LANGUAGE_HLSL.into(),
        );
    }
    if matches!(
        extension.as_str(),
        "glsl" | "vert" | "frag" | "geom" | "tesc" | "tese" | "comp"
    ) {
        return analyze_graphics_source(
            path,
            source,
            SourceLanguage::Glsl,
            tree_sitter_glsl::LANGUAGE_GLSL.into(),
        );
    }
    if matches!(extension.as_str(), "py" | "pyi") {
        return analyze_python_source(path, source);
    }
    if extension == "json" {
        return analyze_json_source(path, source);
    }
    if extension == "toml" {
        return analyze_toml_source(path, source);
    }
    if matches!(extension.as_str(), "yaml" | "yml") {
        return analyze_markup_source(
            path,
            source,
            SourceLanguage::Yaml,
            tree_sitter_yaml::LANGUAGE.into(),
        );
    }
    if extension == "xml" {
        return analyze_markup_source(
            path,
            source,
            SourceLanguage::Xml,
            tree_sitter_xml::LANGUAGE_XML.into(),
        );
    }
    if matches!(extension.as_str(), "ts" | "mts" | "cts") {
        return analyze_typescript_source(path, source, false, SourceLanguage::TypeScript);
    }
    if matches!(extension.as_str(), "tsx" | "js" | "jsx" | "mjs" | "cjs") {
        let language = if matches!(extension.as_str(), "js" | "jsx" | "mjs" | "cjs") {
            SourceLanguage::JavaScript
        } else {
            SourceLanguage::TypeScript
        };
        return analyze_typescript_source(path, source, true, language);
    }
    if extension != "rs" {
        return Err(AnalysisError::UnsupportedLanguage);
    }
    let syntax =
        syn::parse_file(source).map_err(|error| AnalysisError::Parse(error.to_string()))?;
    let mut visitor = RustSemanticVisitor::new();
    for item in &syntax.items {
        visitor.visit_item(item);
    }

    visitor
        .symbols
        .sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    visitor.dependencies.sort_by(|a, b| {
        (&a.source_module, &a.target, &a.dependency_kind).cmp(&(
            &b.source_module,
            &b.target,
            &b.dependency_kind,
        ))
    });
    visitor.dependencies.dedup();

    Ok(SemanticAnalysis {
        path: path.replace('\\', "/"),
        language: SourceLanguage::Rust,
        symbols: visitor.symbols,
        dependencies: visitor.dependencies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_symbols_and_nested_module_names() {
        let source = br#"
            pub struct Engine;
            enum State { Ready, Running }
            pub mod audio {
                pub trait Processor {}
                pub fn render() {}
                type Buffer = Vec<u8>;
            }
            const LIMIT: usize = 8;
            static ENABLED: bool = true;
        "#;
        let result = analyze_source("src/lib.rs", source).expect("valid Rust source");
        assert!(result.symbols.iter().any(|s| {
            s.qualified_name == "crate::Engine" && s.kind == SymbolKind::Struct && s.public
        }));
        assert!(result.symbols.iter().any(|s| {
            s.qualified_name == "crate::audio::render" && s.kind == SymbolKind::Function
        }));
        assert!(result.symbols.iter().any(|s| {
            s.qualified_name == "crate::audio::Processor" && s.kind == SymbolKind::Trait
        }));
        assert!(result
            .symbols
            .iter()
            .any(|s| { s.qualified_name == "crate::State" && s.kind == SymbolKind::Enum }));
    }

    #[test]
    fn extracts_use_dependencies() {
        let source = br#"
            use crate::audio::{Mixer, effects::Reverb};
            use std::sync::*;
        "#;
        let result = analyze_source("src/main.rs", source).expect("valid Rust source");
        assert!(result
            .dependencies
            .iter()
            .any(|d| d.target == "crate::audio::Mixer"));
        assert!(result
            .dependencies
            .iter()
            .any(|d| { d.target == "std::sync::*" && d.dependency_kind == "glob_use" }));
    }

    #[test]
    fn parses_cpp_ast_declarations_and_includes() {
        let source = br#"
            #include <vector>
            namespace audio {
                class Mixer {};
                struct Buffer {};
                enum class State { Ready, Running };
                using Sample = float;
                int render(int frames) { return frames; }
            }
        "#;
        let result = analyze_source("src/audio.cpp", source).expect("valid C++");
        assert_eq!(result.language, SourceLanguage::Cpp);
        for name in [
            "audio::Mixer",
            "audio::Buffer",
            "audio::State",
            "audio::Sample",
            "audio::render",
        ] {
            assert!(
                result
                    .symbols
                    .iter()
                    .any(|symbol| symbol.qualified_name == name),
                "missing {name}"
            );
        }
        assert!(result
            .dependencies
            .iter()
            .any(|dependency| dependency.target == "vector"));
    }

    #[test]
    fn parses_typescript_exports_classes_methods_and_module_dependencies() {
        let source = r#"
import { Button } from "./Button";
export interface Props { label: string; }
export type Mode = "idle" | "busy";
export enum Status { Ready, Busy }
export class Controller {
    start(): void { execute(); }
    private reset(): void {}
}
export function render(props: Props) { return <Button label={props.label} />; }
export const App = (props: Props) => <Button label={props.label} />;
const lazy = () => import("./Lazy");
const common = require("./common.js");
"#;
        let result = analyze_source("src/App.tsx", source.as_bytes()).expect("valid TSX source");
        assert_eq!(result.language, SourceLanguage::TypeScript);
        assert_eq!(
            serde_json::to_value(result.language).unwrap().as_str(),
            Some("typescript")
        );
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == "Props"
                && symbol.kind == SymbolKind::Interface
                && symbol.public));
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == "Mode" && symbol.kind == SymbolKind::TypeAlias));
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == "Status" && symbol.kind == SymbolKind::Enum));
        assert!(result.symbols.iter().any(
            |symbol| symbol.qualified_name == "Controller" && symbol.kind == SymbolKind::Class
        ));
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == "Controller::start"
                && symbol.kind == SymbolKind::Method
                && symbol.public));
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == "Controller::reset"
                && symbol.kind == SymbolKind::Method
                && !symbol.public));
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == "App"
                && symbol.kind == SymbolKind::Function
                && symbol.public));
        assert!(result
            .dependencies
            .iter()
            .any(|dependency| dependency.target == "./Button"
                && dependency.dependency_kind == "import"));
        assert!(result.dependencies.iter().any(
            |dependency| dependency.target == "execute" && dependency.dependency_kind == "call"
        ));
        assert!(result.dependencies.iter().any(
            |dependency| dependency.target == "Button" && dependency.dependency_kind == "call"
        ));
        assert!(result
            .dependencies
            .iter()
            .any(|dependency| dependency.target == "./Lazy"
                && dependency.dependency_kind == "import"));
        assert!(result
            .dependencies
            .iter()
            .any(|dependency| dependency.target == "./common.js"
                && dependency.dependency_kind == "import"));
    }

    #[test]
    fn parses_javascript_jsx_and_rejects_malformed_typescript() {
        let source = b"import { helper } from './helper.js'; export const View = () => <section>{helper()}</section>;";
        let result = analyze_source("src/View.jsx", source).expect("valid JSX source");
        assert_eq!(result.language, SourceLanguage::JavaScript);
        assert_eq!(
            serde_json::to_value(result.language).unwrap().as_str(),
            Some("javascript")
        );
        assert!(result.symbols.iter().any(|symbol| symbol.name == "View"
            && symbol.kind == SymbolKind::Function
            && symbol.public));
        assert!(result
            .dependencies
            .iter()
            .any(|dependency| dependency.target == "./helper.js"
                && dependency.dependency_kind == "import"));
        assert!(analyze_source("src/broken.ts", b"export const = ;").is_err());
    }

    #[test]
    fn parses_graphics_shader_and_c_sources() {
        let shader = analyze_source(
            "shaders/basic.vert",
            b"void main() { gl_Position = vec4(0.0); }",
        )
        .unwrap();
        assert_eq!(shader.language, SourceLanguage::Glsl);
        assert!(shader.symbols.iter().any(|s| s.name == "main"));
        let c = analyze_source(
            "src/main.c",
            b"struct Engine { int value; }; int run(void) { return 0; }",
        )
        .unwrap();
        assert_eq!(c.language, SourceLanguage::C);
        let hlsl = analyze_source(
            "shaders/basic.hlsl",
            b"float4 VSMain(float4 position : POSITION) : SV_POSITION { return position; }",
        )
        .unwrap();
        assert_eq!(hlsl.language, SourceLanguage::Hlsl);
        assert!(hlsl.symbols.iter().any(|symbol| symbol.name == "VSMain"));
    }
    #[test]
    fn parses_yaml_and_xml_structure() {
        let yaml = analyze_source("settings.yaml", b"runtime:\n  model: local\n").unwrap();
        assert_eq!(yaml.language, SourceLanguage::Yaml);
        assert!(yaml.symbols.iter().any(|s| s.name == "runtime"));
        let xml = analyze_source("project.xml", b"<project><name>CRAI</name></project>").unwrap();
        assert_eq!(xml.language, SourceLanguage::Xml);
        assert!(analyze_source("broken.xml", b"<project>").is_err());
    }
    #[test]
    fn parses_python_json_and_toml() {
        let py = analyze_source(
            "engine.py",
            b"import pathlib\nclass Engine:\n    def run(self):\n        pass\n",
        )
        .unwrap();
        assert_eq!(py.language, SourceLanguage::Python);
        assert!(py.symbols.iter().any(|s| s.qualified_name == "Engine::run"));
        let json = analyze_source("config.json", br#"{"runtime":{"model":"local"}}"#).unwrap();
        assert!(json
            .symbols
            .iter()
            .any(|s| s.qualified_name == "runtime.model"));
        let toml = analyze_source("Cargo.toml", b"[package]\nname = \"crai\"\n").unwrap();
        assert!(toml
            .symbols
            .iter()
            .any(|s| s.qualified_name == "package.name"));
        assert!(analyze_source("broken.json", b"{").is_err());
        assert!(analyze_source("broken.py", b"def (").is_err());
    }

    #[test]
    fn parses_wgsl_modules_and_entry_points() {
        let source = br#"
            struct VertexInput { @location(0) position: vec3<f32>, };
            @vertex
            fn vertex_main(input: VertexInput) -> @builtin(position) vec4<f32> {
                return vec4<f32>(input.position, 1.0);
            }
        "#;
        let result = analyze_source("shaders/basic.wgsl", source).expect("valid WGSL");
        assert_eq!(result.language, SourceLanguage::Wgsl);
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.name == "VertexInput"));
        assert!(result
            .symbols
            .iter()
            .any(|symbol| symbol.name == "vertex_main"));
        assert!(analyze_source("shaders/broken.wgsl", b"fn broken( {").is_err());
        let calls = analyze_source(
            "shaders/calls.wgsl",
            b"fn helper() {} @compute @workgroup_size(1) fn compute_main() { helper(); }",
        )
        .unwrap();
        assert!(calls.dependencies.iter().any(|dependency| {
            dependency.source_module == "compute_main"
                && dependency.target == "helper"
                && dependency.dependency_kind == "call"
        }));
        assert!(analyze_source(
            "shaders/invalid-types.wgsl",
            b"@compute @workgroup_size(1) fn invalid() { let value: i32 = \"not an integer\"; }"
        )
        .is_err());
    }

    #[test]
    fn distinguishes_system_headers_from_workspace_includes() {
        let includes = analyze_source(
            "src/main.cpp",
            b"#include <vector>\n#include \"local.hpp\"\n",
        )
        .unwrap();
        assert!(includes.dependencies.iter().any(|dependency| {
            dependency.target == "vector" && dependency.dependency_kind == "system_include"
        }));
        assert!(includes.dependencies.iter().any(|dependency| {
            dependency.target == "local.hpp" && dependency.dependency_kind == "include"
        }));
    }

    #[test]
    fn records_callers_and_import_targets_for_graph_resolution() {
        let cpp = analyze_source(
            "src/audio.cpp",
            b"namespace audio { void helper() {} void render() { helper(); } }",
        )
        .unwrap();
        assert!(cpp.dependencies.iter().any(|dependency| {
            dependency.source_module == "audio::render"
                && dependency.target == "helper"
                && dependency.dependency_kind == "call"
        }));

        let c = analyze_source(
            "src/main.c",
            b"int helper(void) { return 1; } int run(void) { return helper(); }",
        )
        .unwrap();
        assert!(c.dependencies.iter().any(|dependency| {
            dependency.source_module == "run"
                && dependency.target == "helper"
                && dependency.dependency_kind == "call"
        }));

        let python = analyze_source("src/main.py", b"from package.module import Thing\n").unwrap();
        assert!(python.dependencies.iter().any(|dependency| {
            dependency.target == "package.module" && dependency.dependency_kind == "import"
        }));

        let rust = analyze_source("src/lib.rs", b"mod audio;").unwrap();
        assert!(rust.dependencies.iter().any(|dependency| {
            dependency.target == "audio" && dependency.dependency_kind == "mod"
        }));
    }

    #[test]
    fn rejects_invalid_cpp_syntax() {
        assert!(matches!(
            analyze_source("src/broken.cpp", b"namespace { class {"),
            Err(AnalysisError::Parse(_))
        ));
    }

    #[test]
    fn rejects_invalid_rust_and_unsupported_extensions() {
        assert!(matches!(
            analyze_source("src/lib.rs", b"pub fn {"),
            Err(AnalysisError::Parse(_))
        ));
        assert_eq!(
            analyze_source("src/main.cpp", b"int main() {}")
                .unwrap()
                .language,
            SourceLanguage::Cpp
        );
        assert_eq!(
            analyze_source("src/main.py", b"def main(): pass")
                .unwrap()
                .language,
            SourceLanguage::Python
        );
    }
}
