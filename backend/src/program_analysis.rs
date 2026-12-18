use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use quote::ToTokens;
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use syn::visit::{self, Visit};
use syn::{Expr, FnArg, ItemFn, Pat};

use crate::{agent_control, AppState};

#[derive(Debug, Clone, Serialize, Default)]
pub struct ProgramAnalysis {
    pub language: &'static str,
    pub data_flow_edges: Vec<DataFlowEdge>,
    pub control_flow: ControlFlowSummary,
    pub taint_findings: Vec<TaintFinding>,
    pub unsafe_findings: Vec<UnsafeFinding>,
    pub backward_slice_variables: Vec<String>,
    pub interprocedural_edges: Vec<InterproceduralEdge>,
    pub interprocedural_backward_slice: Vec<String>,
    pub cfg_nodes: Vec<Value>,
    pub cfg_edges: Vec<Value>,
    pub function_signatures: Vec<FunctionSignature>,
    pub direct_call_sites: Vec<DirectCallSite>,
    pub limitations: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DataFlowEdge {
    pub function: String,
    pub source_variable: String,
    pub target_variable: String,
    pub relation: &'static str,
    pub path_conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ControlFlowSummary {
    pub functions: usize,
    pub branches: usize,
    pub matches: usize,
    pub loops: usize,
    pub early_returns: usize,
    pub representation: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct FunctionSignature {
    pub function: String,
    pub parameters: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectCallSite {
    pub caller: String,
    pub callee: String,
    pub arguments: Vec<Option<String>>,
    pub path_conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InterproceduralEdge {
    pub caller: String,
    pub callee: String,
    pub argument: String,
    pub parameter: String,
    pub path_conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaintFinding {
    pub function: String,
    pub sink: String,
    pub tainted_variables: Vec<String>,
    pub severity: &'static str,
    pub confidence: &'static str,
    pub path_conditions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnsafeFinding {
    pub function: String,
    pub construct: String,
    pub detail: String,
    pub severity: &'static str,
    pub confidence: &'static str,
}

#[derive(Default)]
struct ExprFacts {
    identifiers: BTreeSet<String>,
    source_seen: bool,
}

impl<'ast> Visit<'ast> for ExprFacts {
    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        if node.qself.is_none() && node.path.segments.len() == 1 {
            if let Some(segment) = node.path.segments.first() {
                self.identifiers.insert(segment.ident.to_string());
            }
        }
        visit::visit_expr_path(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Expr::Path(path) = node.func.as_ref() {
            let name = path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if is_source_name(&name) {
                self.source_seen = true;
            }
        }
        for argument in &node.args {
            self.visit_expr(argument);
        }
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let name = node.method.to_string();
        if is_source_name(&name) {
            self.source_seen = true;
        }
        visit::visit_expr_method_call(self, node);
    }
}

fn is_source_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "env::var",
        "args",
        "stdin",
        "read_line",
        "read_to_string",
        "request",
        "query",
        "payload",
        "body",
    ]
    .iter()
    .any(|part| name.contains(part))
}

fn is_sink_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "command::new",
        "process::command",
        "sqlx::query",
        "query_as",
        "fs::write",
        "file::create",
        "tcpstream::connect",
        "openoptions::open",
    ]
    .iter()
    .any(|part| name.contains(part))
}

fn is_sanitizer_candidate_name(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase();
    [
        "shell_escape",
        "escape_shell_arg",
        "sanitize_shell_argument",
        "html_escape",
        "escape_html",
        "urlencoding::encode",
        "percent_encode",
    ]
    .iter()
    .any(|candidate| normalized == *candidate || normalized.ends_with(&format!("::{candidate}")))
}

fn expression_has_sanitizer_candidate(expression: &Expr) -> bool {
    match expression {
        Expr::Call(call) => match call.func.as_ref() {
            Expr::Path(path) => {
                let name = path
                    .path
                    .segments
                    .iter()
                    .map(|segment| segment.ident.to_string())
                    .collect::<Vec<_>>()
                    .join("::");
                is_sanitizer_candidate_name(&name)
            }
            _ => false,
        },
        Expr::MethodCall(call) => is_sanitizer_candidate_name(&call.method.to_string()),
        _ => false,
    }
}

fn simple_ident(expr: &Expr) -> Option<String> {
    if let Expr::Path(path) = expr {
        if path.qself.is_none() && path.path.segments.len() == 1 {
            return path
                .path
                .segments
                .first()
                .map(|segment| segment.ident.to_string());
        }
    }
    None
}

#[derive(Default)]
struct FlowVisitor {
    function: String,
    tainted: BTreeSet<String>,
    edges: Vec<DataFlowEdge>,
    findings: Vec<TaintFinding>,
    unsafe_findings: Vec<UnsafeFinding>,
    control: ControlFlowSummary,
    slice: BTreeSet<(String, String)>,
    path_conditions: Vec<String>,
    next_nested_scope_id: usize,
}

impl FlowVisitor {
    fn record_assignment(&mut self, target: &str, expr: &Expr) {
        let mut facts = ExprFacts::default();
        facts.visit_expr(expr);
        let sanitizer_candidate = expression_has_sanitizer_candidate(expr);
        for source in &facts.identifiers {
            if source != target {
                self.edges.push(DataFlowEdge {
                    function: self.function.clone(),
                    source_variable: source.clone(),
                    target_variable: target.to_string(),
                    relation: if matches!(expr, Expr::Reference(_)) {
                        "reference_alias_dependency"
                    } else if sanitizer_candidate && self.tainted.contains(source) {
                        "sanitization_candidate_dependency"
                    } else {
                        "value_dependency"
                    },
                    path_conditions: self.path_conditions.clone(),
                });
            }
        }
        if facts.source_seen
            || facts
                .identifiers
                .iter()
                .any(|name| self.tainted.contains(name))
        {
            self.tainted.insert(target.to_string());
        } else {
            self.tainted.remove(target);
        }
    }

    fn analyze_closure_scope(&mut self, node: &syn::ExprClosure) {
        let scope_id = self.next_nested_scope_id;
        self.next_nested_scope_id += 1;
        let previous_function =
            std::mem::replace(&mut self.function, format!("closure:{scope_id}"));
        let previous_tainted = std::mem::take(&mut self.tainted);
        let previous_paths = std::mem::take(&mut self.path_conditions);

        let mut facts = ExprFacts::default();
        facts.visit_expr(&node.body);
        let parameters = node
            .inputs
            .iter()
            .filter_map(|input| match input {
                Pat::Ident(pattern) => Some(pattern.ident.to_string()),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        self.tainted = previous_tainted
            .intersection(&facts.identifiers)
            .filter(|name| !parameters.contains(*name))
            .cloned()
            .collect();
        for parameter in &parameters {
            let normalized = parameter.to_ascii_lowercase();
            if [
                "request", "input", "query", "payload", "body", "command", "path", "args",
            ]
            .iter()
            .any(|candidate| normalized.contains(candidate))
            {
                self.tainted.insert(parameter.clone());
            }
        }
        self.control.functions += 1;
        self.visit_expr(&node.body);

        self.tainted = previous_tainted;
        self.path_conditions = previous_paths;
        self.function = previous_function;
    }

    fn analyze_async_scope(&mut self, node: &syn::ExprAsync) {
        let scope_id = self.next_nested_scope_id;
        self.next_nested_scope_id += 1;
        let previous_function =
            std::mem::replace(&mut self.function, format!("async_block:{scope_id}"));
        let previous_tainted = std::mem::take(&mut self.tainted);
        let previous_paths = std::mem::take(&mut self.path_conditions);

        let mut facts = ExprFacts::default();
        facts.visit_block(&node.block);
        self.tainted = previous_tainted
            .intersection(&facts.identifiers)
            .cloned()
            .collect();
        self.control.functions += 1;
        self.visit_block(&node.block);

        self.tainted = previous_tainted;
        self.path_conditions = previous_paths;
        self.function = previous_function;
    }

    fn record_sink(
        &mut self,
        sink: &str,
        args: &syn::punctuated::Punctuated<Expr, syn::token::Comma>,
    ) {
        let mut tainted = BTreeSet::new();
        for arg in args {
            let mut facts = ExprFacts::default();
            facts.visit_expr(arg);
            for identifier in facts.identifiers {
                if self.tainted.contains(&identifier) {
                    tainted.insert(identifier);
                }
            }
            if facts.source_seen {
                tainted.insert("<direct-source>".to_string());
            }
        }
        if !tainted.is_empty() {
            self.slice.extend(
                tainted
                    .iter()
                    .cloned()
                    .map(|name| (self.function.clone(), name)),
            );
            // A tainted value consumed inside a guarded branch also depends on
            // the predicate that controls whether the sink is reached.
            for condition in &self.path_conditions {
                let predicate = condition
                    .split_once('(')
                    .and_then(|(_, value)| value.strip_suffix(')'))
                    .unwrap_or(condition)
                    .trim_start_matches('!')
                    .trim();
                for variable in &tainted {
                    self.edges.push(DataFlowEdge {
                        function: self.function.clone(),
                        source_variable: predicate.to_string(),
                        target_variable: variable.clone(),
                        relation: "control_dependency",
                        path_conditions: self.path_conditions.clone(),
                    });
                }
            }
            self.findings.push(TaintFinding {
                function: self.function.clone(),
                sink: sink.to_string(),
                tainted_variables: tainted.into_iter().collect(),
                severity: "review_required",
                confidence: "heuristic",
                path_conditions: self.path_conditions.clone(),
            });
        }
    }
}

impl<'ast> Visit<'ast> for FlowVisitor {
    fn visit_expr_unsafe(&mut self, node: &'ast syn::ExprUnsafe) {
        let detail = node
            .to_token_stream()
            .to_string()
            .chars()
            .take(512)
            .collect::<String>();
        self.unsafe_findings.push(UnsafeFinding {
            function: self.function.clone(),
            construct: "unsafe_block".to_string(),
            detail,
            severity: "high_review",
            confidence: "syntactic",
        });
        visit::visit_expr_unsafe(self, node);
    }

    fn visit_item_foreign_mod(&mut self, node: &'ast syn::ItemForeignMod) {
        for item in &node.items {
            self.unsafe_findings.push(UnsafeFinding {
                function: self.function.clone(),
                construct: "foreign_function_interface".to_string(),
                detail: item
                    .to_token_stream()
                    .to_string()
                    .chars()
                    .take(512)
                    .collect(),
                severity: "high_review",
                confidence: "syntactic",
            });
        }
        visit::visit_item_foreign_mod(self, node);
    }

    fn visit_expr_closure(&mut self, node: &'ast syn::ExprClosure) {
        self.analyze_closure_scope(node);
    }

    fn visit_expr_async(&mut self, node: &'ast syn::ExprAsync) {
        self.analyze_async_scope(node);
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let previous_function = std::mem::replace(&mut self.function, node.sig.ident.to_string());
        if node.sig.unsafety.is_some() {
            self.unsafe_findings.push(UnsafeFinding {
                function: self.function.clone(),
                construct: "unsafe_function".to_string(),
                detail: "Function exposes an unsafe call contract; callers must uphold its documented invariants.".to_string(),
                severity: "high_review",
                confidence: "syntactic",
            });
        }
        let previous_tainted = std::mem::take(&mut self.tainted);
        let previous_paths = std::mem::take(&mut self.path_conditions);
        self.control.functions += 1;
        for input in &node.sig.inputs {
            if let FnArg::Typed(argument) = input {
                if let Pat::Ident(pattern) = argument.pat.as_ref() {
                    let name = pattern.ident.to_string().to_ascii_lowercase();
                    if [
                        "request", "input", "query", "payload", "body", "command", "path", "args",
                    ]
                    .iter()
                    .any(|candidate| name.contains(candidate))
                    {
                        self.tainted.insert(pattern.ident.to_string());
                    }
                }
            }
        }
        visit::visit_item_fn(self, node);
        self.tainted = previous_tainted;
        self.path_conditions = previous_paths;
        self.function = previous_function;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let previous_function =
            std::mem::replace(&mut self.function, format!("method:{}", node.sig.ident));
        let previous_tainted = std::mem::take(&mut self.tainted);
        let previous_paths = std::mem::take(&mut self.path_conditions);
        self.control.functions += 1;
        for input in &node.sig.inputs {
            if let FnArg::Typed(argument) = input {
                if let Pat::Ident(pattern) = argument.pat.as_ref() {
                    let name = pattern.ident.to_string().to_ascii_lowercase();
                    if [
                        "request", "input", "query", "payload", "body", "command", "path", "args",
                    ]
                    .iter()
                    .any(|candidate| name.contains(candidate))
                    {
                        self.tainted.insert(pattern.ident.to_string());
                    }
                }
            }
        }
        visit::visit_impl_item_fn(self, node);
        self.tainted = previous_tainted;
        self.path_conditions = previous_paths;
        self.function = previous_function;
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        if let (Pat::Ident(pattern), Some(initializer)) = (&node.pat, node.init.as_ref()) {
            self.record_assignment(&pattern.ident.to_string(), &initializer.expr);
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        if let Some(target) = simple_ident(&node.left) {
            self.record_assignment(&target, &node.right);
        }
        visit::visit_expr_assign(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Expr::Path(path) = node.func.as_ref() {
            let sink = path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if is_sink_name(&sink) {
                self.record_sink(&sink, &node.args);
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let sink = node.method.to_string();
        if is_sink_name(&sink) {
            self.record_sink(&sink, &node.args);
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_if(&mut self, node: &'ast syn::ExprIf) {
        self.control.branches += 1;
        self.visit_expr(&node.cond);

        let baseline = self.tainted.clone();
        self.path_conditions
            .push(format!("if.then({})", node.cond.to_token_stream()));
        self.tainted = baseline.clone();
        self.visit_block(&node.then_branch);
        let then_tainted = self.tainted.clone();
        self.path_conditions.pop();

        let else_tainted = if let Some((_, expression)) = &node.else_branch {
            self.path_conditions
                .push(format!("if.else(!{})", node.cond.to_token_stream()));
            self.tainted = baseline.clone();
            self.visit_expr(expression);
            let result = self.tainted.clone();
            self.path_conditions.pop();
            result
        } else {
            baseline
        };

        self.tainted = then_tainted.union(&else_tainted).cloned().collect();
    }

    fn visit_expr_binary(&mut self, node: &'ast syn::ExprBinary) {
        let rhs_condition = match &node.op {
            syn::BinOp::And(_) => "true",
            syn::BinOp::Or(_) => "false",
            _ => {
                visit::visit_expr_binary(self, node);
                return;
            }
        };
        self.visit_expr(&node.left);
        let baseline = self.tainted.clone();
        let predicate = node.left.to_token_stream().to_string();
        self.path_conditions
            .push(format!("short_circuit.rhs_if_{rhs_condition}({predicate})"));
        self.tainted = baseline.clone();
        self.visit_expr(&node.right);
        let rhs_tainted = self.tainted.clone();
        self.path_conditions.pop();
        self.tainted = baseline.union(&rhs_tainted).cloned().collect();
    }

    fn visit_expr_match(&mut self, node: &'ast syn::ExprMatch) {
        self.control.matches += 1;
        self.control.branches += node.arms.len();
        self.visit_expr(&node.expr);
        let baseline = self.tainted.clone();
        let mut merged = BTreeSet::new();
        for (index, arm) in node.arms.iter().enumerate() {
            self.tainted = baseline.clone();
            if let Some((_, guard)) = &arm.guard {
                self.path_conditions.push(format!(
                    "match.arm.{index}({}) if {}",
                    arm.pat.to_token_stream(),
                    guard.to_token_stream()
                ));
                self.visit_expr(guard);
            } else {
                self.path_conditions
                    .push(format!("match.arm.{index}({})", arm.pat.to_token_stream()));
            }
            self.visit_expr(&arm.body);
            merged.extend(self.tainted.iter().cloned());
            self.path_conditions.pop();
        }
        self.tainted = merged;
    }

    fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
        self.control.loops += 1;
        self.visit_expr(&node.expr);
        let baseline = self.tainted.clone();
        self.path_conditions.push(format!(
            "for.body({} in {})",
            node.pat.to_token_stream(),
            node.expr.to_token_stream()
        ));
        self.tainted = baseline.clone();
        self.visit_block(&node.body);
        let body_tainted = self.tainted.clone();
        self.path_conditions.pop();
        self.tainted = baseline.union(&body_tainted).cloned().collect();
    }

    fn visit_expr_while(&mut self, node: &'ast syn::ExprWhile) {
        self.control.loops += 1;
        self.visit_expr(&node.cond);
        let baseline = self.tainted.clone();
        self.path_conditions
            .push(format!("while.body({})", node.cond.to_token_stream()));
        self.tainted = baseline.clone();
        self.visit_block(&node.body);
        let body_tainted = self.tainted.clone();
        self.path_conditions.pop();
        self.tainted = baseline.union(&body_tainted).cloned().collect();
    }

    fn visit_expr_loop(&mut self, node: &'ast syn::ExprLoop) {
        self.control.loops += 1;
        let baseline = self.tainted.clone();
        self.path_conditions.push("loop.body".to_string());
        self.tainted = baseline.clone();
        self.visit_block(&node.body);
        let body_tainted = self.tainted.clone();
        self.path_conditions.pop();
        self.tainted = baseline.union(&body_tainted).cloned().collect();
    }

    fn visit_expr_return(&mut self, node: &'ast syn::ExprReturn) {
        self.control.early_returns += 1;
        visit::visit_expr_return(self, node);
    }
}

#[derive(Default)]
type IndexedFunctionCall = (String, String, Vec<Option<String>>, Vec<String>);

struct FunctionCallIndex {
    current_function: String,
    parameters: BTreeMap<String, Vec<String>>,
    ambiguous_functions: BTreeSet<String>,
    path_conditions: Vec<String>,
    calls: Vec<IndexedFunctionCall>,
    next_nested_scope_id: usize,
}

impl FunctionCallIndex {
    fn register_signature(&mut self, name: String, parameters: Vec<String>) {
        if self.ambiguous_functions.contains(&name) {
            return;
        }
        if self.parameters.remove(&name).is_some() {
            self.ambiguous_functions.insert(name);
        } else {
            self.parameters.insert(name, parameters);
        }
    }
}

impl<'ast> Visit<'ast> for FunctionCallIndex {
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let previous = std::mem::replace(&mut self.current_function, node.sig.ident.to_string());
        let previous_paths = std::mem::take(&mut self.path_conditions);
        let parameters = node
            .sig
            .inputs
            .iter()
            .filter_map(|input| {
                if let FnArg::Typed(argument) = input {
                    if let Pat::Ident(pattern) = argument.pat.as_ref() {
                        if pattern.ident != "self" {
                            return Some(pattern.ident.to_string());
                        }
                    }
                }
                None
            })
            .collect::<Vec<_>>();
        self.register_signature(self.current_function.clone(), parameters);
        visit::visit_item_fn(self, node);
        self.current_function = previous;
        self.path_conditions = previous_paths;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let previous = std::mem::replace(
            &mut self.current_function,
            format!("method:{}", node.sig.ident),
        );
        let previous_paths = std::mem::take(&mut self.path_conditions);
        let parameters = node
            .sig
            .inputs
            .iter()
            .filter_map(|input| {
                if let FnArg::Typed(argument) = input {
                    if let Pat::Ident(pattern) = argument.pat.as_ref() {
                        return Some(pattern.ident.to_string());
                    }
                }
                None
            })
            .collect::<Vec<_>>();
        self.register_signature(self.current_function.clone(), parameters);
        visit::visit_impl_item_fn(self, node);
        self.current_function = previous;
        self.path_conditions = previous_paths;
    }

    fn visit_block(&mut self, node: &'ast syn::Block) {
        let initial_path_depth = self.path_conditions.len();
        for statement in &node.stmts {
            self.visit_stmt(statement);
            if let syn::Stmt::Local(local) = statement {
                if local
                    .init
                    .as_ref()
                    .is_some_and(|initializer| initializer.diverge.is_some())
                {
                    let pattern = local.pat.to_token_stream().to_string();
                    self.path_conditions.push(format!("let({pattern}) matches"));
                }
            }
        }
        self.path_conditions.truncate(initial_path_depth);
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        if let Some(initializer) = &node.init {
            self.visit_expr(&initializer.expr);
            if let Some((_, diverge)) = &initializer.diverge {
                let pattern = node.pat.to_token_stream().to_string();
                self.path_conditions
                    .push(format!("let({pattern}) does_not_match"));
                self.visit_expr(diverge);
                self.path_conditions.pop();
            }
        }
    }

    fn visit_expr_if(&mut self, node: &'ast syn::ExprIf) {
        let predicate = node.cond.to_token_stream().to_string();
        self.visit_expr(&node.cond);
        self.path_conditions.push(format!("if.then({predicate})"));
        self.visit_block(&node.then_branch);
        self.path_conditions.pop();
        if let Some((_, else_expression)) = &node.else_branch {
            self.path_conditions.push(format!("if.else(!{predicate})"));
            self.visit_expr(else_expression);
            self.path_conditions.pop();
        }
    }

    fn visit_expr_binary(&mut self, node: &'ast syn::ExprBinary) {
        let rhs_condition = match &node.op {
            syn::BinOp::And(_) => "true",
            syn::BinOp::Or(_) => "false",
            _ => {
                visit::visit_expr_binary(self, node);
                return;
            }
        };
        self.visit_expr(&node.left);
        let predicate = node.left.to_token_stream().to_string();
        self.path_conditions
            .push(format!("short_circuit.rhs_if_{rhs_condition}({predicate})"));
        self.visit_expr(&node.right);
        self.path_conditions.pop();
    }

    fn visit_expr_match(&mut self, node: &'ast syn::ExprMatch) {
        let selector = node.expr.to_token_stream().to_string();
        self.visit_expr(&node.expr);
        let outer_path_depth = self.path_conditions.len();
        let mut prior_failures = Vec::<String>::new();
        for arm in &node.arms {
            for failure in &prior_failures {
                self.path_conditions.push(failure.clone());
            }
            let pattern = arm.pat.to_token_stream().to_string();
            self.path_conditions
                .push(format!("match({selector}) matches {pattern}"));
            if let Some((_, guard)) = &arm.guard {
                let guard_expression = guard.to_token_stream().to_string();
                self.visit_expr(guard);
                self.path_conditions
                    .push(format!("guard({guard_expression}) == true"));
                self.visit_expr(&arm.body);
                self.path_conditions.truncate(outer_path_depth);
                // A guarded arm is skipped either because its pattern did not
                // match, or because the pattern matched and its guard was false.
                // Keep that disjunction as one path predicate; representing both
                // clauses as separate conditions would incorrectly require both.
                prior_failures.push(format!(
                    "match({selector}) does_not_match {pattern} OR (match({selector}) matches {pattern} AND guard({guard_expression}) == false)"
                ));
            } else {
                self.visit_expr(&arm.body);
                self.path_conditions.truncate(outer_path_depth);
                prior_failures.push(format!("match({selector}) does_not_match {pattern}"));
            }
        }
    }

    fn visit_expr_while(&mut self, node: &'ast syn::ExprWhile) {
        let predicate = node.cond.to_token_stream().to_string();
        self.path_conditions
            .push(format!("while.condition({predicate})"));
        self.visit_expr(&node.cond);
        self.path_conditions.pop();
        self.path_conditions
            .push(format!("while.body({predicate})"));
        self.visit_block(&node.body);
        self.path_conditions.pop();
    }

    fn visit_expr_for_loop(&mut self, node: &'ast syn::ExprForLoop) {
        let iterator = node.expr.to_token_stream().to_string();
        self.visit_expr(&node.expr);
        self.path_conditions.push(format!("for.body({iterator})"));
        self.visit_block(&node.body);
        self.path_conditions.pop();
    }

    fn visit_expr_loop(&mut self, node: &'ast syn::ExprLoop) {
        self.path_conditions.push("loop.body".to_string());
        self.visit_block(&node.body);
        self.path_conditions.pop();
    }

    fn visit_expr_closure(&mut self, node: &'ast syn::ExprClosure) {
        let scope_id = self.next_nested_scope_id;
        self.next_nested_scope_id += 1;
        let previous = std::mem::replace(&mut self.current_function, format!("closure:{scope_id}"));
        let previous_paths = std::mem::take(&mut self.path_conditions);
        visit::visit_expr_closure(self, node);
        self.current_function = previous;
        self.path_conditions = previous_paths;
    }

    fn visit_expr_async(&mut self, node: &'ast syn::ExprAsync) {
        let scope_id = self.next_nested_scope_id;
        self.next_nested_scope_id += 1;
        let previous = std::mem::replace(
            &mut self.current_function,
            format!("async_block:{scope_id}"),
        );
        let previous_paths = std::mem::take(&mut self.path_conditions);
        visit::visit_expr_async(self, node);
        self.current_function = previous;
        self.path_conditions = previous_paths;
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let arguments = node.args.iter().map(simple_ident).collect::<Vec<_>>();
        if !self.current_function.is_empty() {
            self.calls.push((
                self.current_function.clone(),
                format!("method:{}", node.method),
                arguments,
                self.path_conditions.clone(),
            ));
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let Expr::Path(path) = node.func.as_ref() {
            // Resolve only unqualified local names for parameter propagation.
            // Preserve the full qualified spelling in call-site telemetry so
            // unresolved calls remain visible without a false local binding.
            let callee = if path.path.leading_colon.is_none() && path.path.segments.len() == 1 {
                path.path
                    .segments
                    .first()
                    .map(|segment| segment.ident.to_string())
                    .unwrap_or_default()
            } else {
                path.path.to_token_stream().to_string()
            };
            let arguments = node.args.iter().map(simple_ident).collect::<Vec<_>>();
            if !self.current_function.is_empty() && !callee.is_empty() {
                self.calls.push((
                    self.current_function.clone(),
                    callee,
                    arguments,
                    self.path_conditions.clone(),
                ));
            }
        }
        visit::visit_expr_call(self, node);
    }
}

/// Conservative Rust AST analysis. This is a review aid, not a compiler CFG,
/// proof of taint reachability, or substitute for borrow/type checking.
pub fn analyze_rust_source(source: &str) -> Result<ProgramAnalysis, String> {
    let syntax = syn::parse_file(source).map_err(|e| e.to_string())?;
    let (cfg_nodes, cfg_edges) = crate::structured_cfg::analyze(&syntax);
    let mut visitor = FlowVisitor::default();
    visitor.control.representation = "structured_rust_cfg_with_path_labeled_edges";
    visitor.visit_file(&syntax);

    let mut call_index = FunctionCallIndex::default();
    call_index.visit_file(&syntax);
    let mut interprocedural_edges = Vec::new();
    for (caller, callee, arguments, path_conditions) in &call_index.calls {
        if let Some(parameters) = call_index.parameters.get(callee) {
            for (argument, parameter) in arguments.iter().zip(parameters.iter()) {
                if let Some(argument) = argument {
                    interprocedural_edges.push(InterproceduralEdge {
                        caller: caller.clone(),
                        callee: callee.clone(),
                        argument: argument.clone(),
                        parameter: parameter.clone(),
                        path_conditions: path_conditions.clone(),
                    });
                }
            }
        }
    }
    interprocedural_edges.sort_by(|left, right| {
        (
            &left.caller,
            &left.callee,
            &left.argument,
            &left.parameter,
            &left.path_conditions,
        )
            .cmp(&(
                &right.caller,
                &right.callee,
                &right.argument,
                &right.parameter,
                &right.path_conditions,
            ))
    });
    interprocedural_edges.dedup_by(|left, right| {
        left.caller == right.caller
            && left.callee == right.callee
            && left.argument == right.argument
            && left.parameter == right.parameter
            && left.path_conditions == right.path_conditions
    });

    let mut changed = true;
    while changed {
        changed = false;
        for edge in visitor.edges.iter().rev() {
            if visitor
                .slice
                .contains(&(edge.function.clone(), edge.target_variable.clone()))
                && visitor
                    .slice
                    .insert((edge.function.clone(), edge.source_variable.clone()))
            {
                changed = true;
            }
        }
        for edge in &interprocedural_edges {
            if visitor
                .slice
                .contains(&(edge.callee.clone(), edge.parameter.clone()))
                && visitor
                    .slice
                    .insert((edge.caller.clone(), edge.argument.clone()))
            {
                changed = true;
            }
        }
    }

    visitor.edges.sort_by(|a, b| {
        (
            &a.function,
            &a.source_variable,
            &a.target_variable,
            &a.path_conditions,
        )
            .cmp(&(
                &b.function,
                &b.source_variable,
                &b.target_variable,
                &b.path_conditions,
            ))
    });
    visitor.edges.dedup_by(|a, b| {
        a.function == b.function
            && a.source_variable == b.source_variable
            && a.target_variable == b.target_variable
            && a.path_conditions == b.path_conditions
    });
    visitor
        .findings
        .sort_by(|a, b| (&a.function, &a.sink).cmp(&(&b.function, &b.sink)));
    visitor.unsafe_findings.sort_by(|a, b| {
        (&a.function, &a.construct, &a.detail).cmp(&(&b.function, &b.construct, &b.detail))
    });
    visitor.unsafe_findings.dedup_by(|a, b| {
        a.function == b.function && a.construct == b.construct && a.detail == b.detail
    });
    visitor.control.representation = "structured_rust_cfg_with_path_labeled_edges";

    Ok(ProgramAnalysis {
        language: "rust",
        data_flow_edges: visitor.edges,
        control_flow: visitor.control,
        taint_findings: visitor.findings,
        unsafe_findings: visitor.unsafe_findings,
        backward_slice_variables: visitor.slice.iter().map(|(_, variable)| variable.clone()).collect::<BTreeSet<_>>().into_iter().collect(),
        interprocedural_edges,
        interprocedural_backward_slice: visitor.slice.into_iter().map(|(function, variable)| format!("{function}::{variable}")).collect(),
        cfg_nodes,
        cfg_edges,
        function_signatures: call_index.parameters.iter().map(|(function, parameters)| {
            FunctionSignature {
                function: function.clone(),
                parameters: parameters.clone(),
            }
        }).collect(),
        direct_call_sites: call_index.calls.iter().map(|(caller, callee, arguments, path_conditions)| {
            DirectCallSite {
                caller: caller.clone(),
                callee: callee.clone(),
                arguments: arguments.clone(),
                path_conditions: path_conditions.clone(),
            }
        }).collect(),
        limitations: vec![
            "Rust only; other languages are not analyzed by this pass.",
            "CFG nodes and true/false, match-arm, loop, break, continue, and backedge links are derived from Rust syntax; compiler lowering, implicit drop edges, panic/unwind edges, and macro expansion are not modeled.",
            "Taint sources and sinks are conservative name-based heuristics and require human review.",
            "Interprocedural argument-to-parameter slicing is syntax-based, preserves call-site path conditions, and resolves direct named functions plus uniquely named impl methods in the same parsed file; ambiguous method names remain unresolved.",
            "Explicit local reference bindings are reported as reference-alias dependencies, but heap/field/index aliasing, reborrows across control-flow joins, and points-to analysis are not modeled.",
            "Sanitizers, macros, dynamic dispatch, generic monomorphization, and cross-crate call resolution are not modeled.",
            "Unsafe blocks, unsafe function contracts, and FFI declarations are inventoried syntactically; this is an audit queue, not proof of memory unsafety or a substitute for compiler/Miri/sanitizer analysis.",
        ],
    })
}

/// Serializes the existing semantic model and augments Rust files with a
/// conservative data-flow/taint report. Non-Rust language output is unchanged.
pub fn serialize_workspace_analysis(
    analysis: &crate::semantic_analysis::SemanticAnalysis,
    path: &str,
    source: &[u8],
) -> Result<String, String> {
    let mut value = serde_json::to_value(analysis).map_err(|e| e.to_string())?;
    let is_rust = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"));
    if is_rust {
        let text = std::str::from_utf8(source).map_err(|e| e.to_string())?;
        let report = analyze_rust_source(text)?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| "semantic analysis did not serialize as an object".to_string())?;
        object.insert(
            "program_analysis".to_string(),
            serde_json::to_value(report).map_err(|e| e.to_string())?,
        );
    }
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

/// Searches the latest indexed semantic workspace snapshot for symbol definitions.
/// Results are bounded and ranked locally; this does not execute source code.
pub async fn search_project_symbols(
    pool: SqlitePool,
    project_id: String,
    query: String,
    limit: usize,
) -> Result<Value, String> {
    let query_terms = query
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|term| term.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect::<BTreeSet<_>>();
    if query_terms.is_empty() {
        return Ok(json!({"status":"skipped","reason":"no_searchable_terms","results":[]}));
    }

    let scan_id: Option<String> = {
        let mut connection = pool.acquire().await.map_err(|error| error.to_string())?;
        sqlx::query_scalar(
            "SELECT id FROM workspace_scan_runs WHERE project_id=? ORDER BY scanned_at_unix DESC,rowid DESC LIMIT 1",
        )
        .bind(project_id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| error.to_string())?
    };
    let Some(scan_id) = scan_id else {
        return Ok(json!({"status":"unavailable","reason":"project_not_scanned","results":[]}));
    };

    let rows = {
        let mut connection = pool.acquire().await.map_err(|error| error.to_string())?;
        sqlx::query(
            "SELECT path,analysis_json FROM workspace_semantic_files WHERE scan_id=? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000",
        )
        .bind(scan_id.clone())
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| error.to_string())?
    };

    let mut matches = Vec::new();
    let mut malformed_records = 0usize;
    for row in rows {
        let path: String = row.get("path");
        let raw: String = row.get("analysis_json");
        let value: Value = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => {
                malformed_records += 1;
                continue;
            }
        };
        let Some(symbols) = value.get("symbols").and_then(Value::as_array) else {
            continue;
        };
        for symbol in symbols {
            let name = symbol
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let qualified = symbol
                .get("qualified_name")
                .and_then(Value::as_str)
                .unwrap_or(name);
            let name_lower = name.to_lowercase();
            let qualified_lower = qualified.to_lowercase();
            let score = query_terms
                .iter()
                .map(|term| {
                    if name_lower == *term || qualified_lower == *term {
                        4
                    } else if name_lower.starts_with(term) || qualified_lower.starts_with(term) {
                        3
                    } else if name_lower.contains(term) || qualified_lower.contains(term) {
                        2
                    } else {
                        0
                    }
                })
                .sum::<i32>();
            if score > 0 {
                matches.push((score, path.clone(), symbol.clone()));
            }
        }
    }
    matches.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| {
                left.2["qualified_name"]
                    .as_str()
                    .cmp(&right.2["qualified_name"].as_str())
            })
    });
    matches.truncate(limit.clamp(1, 30));
    let results = matches
        .into_iter()
        .map(|(score, path, symbol)| {
            json!({
                "path": path,
                "score": score,
                "symbol": symbol
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "status":"executed",
        "scan_id":scan_id,
        "result_count":results.len(),
        "malformed_records":malformed_records,
        "ranking":"exact_then_prefix_then_substring",
        "results":results
    }))
}

pub async fn analyze_project(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let scan_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM workspace_scan_runs WHERE project_id=? ORDER BY scanned_at_unix DESC,rowid DESC LIMIT 1",
    ).bind(&project_id).fetch_optional(&state.agent_db).await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e.to_string()}))))?;
    let scan_id = scan_id.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Project has no workspace scan"})),
        )
    })?;
    let rows = sqlx::query(
        "SELECT path,analysis_json FROM workspace_semantic_files WHERE scan_id=? AND language='rust' AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000",
    ).bind(&scan_id).fetch_all(&state.agent_db).await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e.to_string()}))))?;
    let mut files = Vec::new();
    let mut data_flow_edges = Vec::new();
    let mut taint_findings = Vec::new();
    let mut backward_slice_variables = BTreeSet::new();
    let mut interprocedural_edges = Vec::new();
    let mut interprocedural_backward_slice = BTreeSet::new();
    let mut cfg_nodes = Vec::new();
    let mut cfg_edges = Vec::new();
    let mut function_signatures = Vec::new();
    let mut direct_call_sites = Vec::new();
    let mut control = ControlFlowSummary {
        representation: "structured_rust_cfg_with_path_labeled_edges",
        ..ControlFlowSummary::default()
    };
    let mut malformed = 0usize;
    for row in rows {
        let path: String = row.get("path");
        let raw: String = row.get("analysis_json");
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            malformed += 1;
            continue;
        };
        if let Some(program) = value.get("program_analysis") {
            if let Some(edges) = program.get("data_flow_edges").and_then(Value::as_array) {
                data_flow_edges.extend(edges.iter().cloned().map(|mut edge| {
                    if let Some(object) = edge.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    edge
                }));
            }
            if let Some(findings) = program.get("taint_findings").and_then(Value::as_array) {
                taint_findings.extend(findings.iter().cloned().map(|mut finding| {
                    if let Some(object) = finding.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    finding
                }));
            }
            if let Some(slice) = program
                .get("backward_slice_variables")
                .and_then(Value::as_array)
            {
                for variable in slice.iter().filter_map(Value::as_str) {
                    backward_slice_variables.insert(variable.to_string());
                }
            }
            if let Some(signatures) = program.get("function_signatures").and_then(Value::as_array) {
                function_signatures.extend(signatures.iter().cloned().map(|mut signature| {
                    if let Some(object) = signature.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    signature
                }));
            }
            if let Some(call_sites) = program.get("direct_call_sites").and_then(Value::as_array) {
                direct_call_sites.extend(call_sites.iter().cloned().map(|mut call_site| {
                    if let Some(object) = call_site.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    call_site
                }));
            }
            if let Some(nodes) = program.get("cfg_nodes").and_then(Value::as_array) {
                cfg_nodes.extend(nodes.iter().cloned().map(|mut node| {
                    if let Some(object) = node.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    node
                }));
            }
            if let Some(edges) = program.get("cfg_edges").and_then(Value::as_array) {
                cfg_edges.extend(edges.iter().cloned().map(|mut edge| {
                    if let Some(object) = edge.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    edge
                }));
            }
            if let Some(edges) = program
                .get("interprocedural_edges")
                .and_then(Value::as_array)
            {
                interprocedural_edges.extend(edges.iter().cloned().map(|mut edge| {
                    if let Some(object) = edge.as_object_mut() {
                        object.insert("path".into(), json!(path));
                    }
                    edge
                }));
            }
            if let Some(slice) = program
                .get("interprocedural_backward_slice")
                .and_then(Value::as_array)
            {
                for item in slice.iter().filter_map(Value::as_str) {
                    interprocedural_backward_slice.insert(format!("{path}::{item}"));
                }
            }
            if let Some(summary) = program.get("control_flow") {
                control.functions += summary
                    .get("functions")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                control.branches +=
                    summary.get("branches").and_then(Value::as_u64).unwrap_or(0) as usize;
                control.matches +=
                    summary.get("matches").and_then(Value::as_u64).unwrap_or(0) as usize;
                control.loops += summary.get("loops").and_then(Value::as_u64).unwrap_or(0) as usize;
                control.early_returns += summary
                    .get("early_returns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
            }
            files.push(path);
        }
    }

    let mut definitions = BTreeMap::<String, Vec<(String, Vec<String>)>>::new();
    for signature in &function_signatures {
        let function = signature
            .get("function")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let path = signature
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let parameters = signature
            .get("parameters")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !function.is_empty() && !path.is_empty() {
            definitions
                .entry(function.to_string())
                .or_default()
                .push((path.to_string(), parameters));
        }
    }

    let mut cross_file_interprocedural_edges = Vec::<Value>::new();
    for call_site in &direct_call_sites {
        let caller = call_site
            .get("caller")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let caller_path = call_site
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let callee = call_site
            .get("callee")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let arguments = call_site
            .get("arguments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(candidates) = definitions.get(callee).filter(|items| items.len() == 1) else {
            continue;
        };
        let (callee_path, parameters) = &candidates[0];
        if callee_path == caller_path {
            continue;
        }
        for (argument, parameter) in arguments.iter().zip(parameters.iter()) {
            if let Some(argument) = argument.as_str() {
                cross_file_interprocedural_edges.push(json!({
                    "caller_path": caller_path,
                    "caller": caller,
                    "callee_path": callee_path,
                    "callee": callee,
                    "argument": argument,
                    "parameter": parameter,
                    "path_conditions": call_site.get("path_conditions").cloned().unwrap_or_else(|| json!([]))
                }));
            }
        }
    }

    let mut slice_changed = true;
    while slice_changed {
        slice_changed = false;
        for edge in &cross_file_interprocedural_edges {
            let callee_key = format!(
                "{}::{}::{}",
                edge["callee_path"].as_str().unwrap_or_default(),
                edge["callee"].as_str().unwrap_or_default(),
                edge["parameter"].as_str().unwrap_or_default()
            );
            if interprocedural_backward_slice.contains(&callee_key) {
                let caller_key = format!(
                    "{}::{}::{}",
                    edge["caller_path"].as_str().unwrap_or_default(),
                    edge["caller"].as_str().unwrap_or_default(),
                    edge["argument"].as_str().unwrap_or_default()
                );
                if interprocedural_backward_slice.insert(caller_key) {
                    slice_changed = true;
                }
            }
        }
    }

    Ok(Json(json!({
        "project_id":project_id,
        "scan_id":scan_id,
        "summary":{
            "analyzed_rust_files":files.len(),
            "data_flow_edges":data_flow_edges.len(),
            "taint_findings":taint_findings.len(),
            "backward_slice_variables":backward_slice_variables.len(),
            "interprocedural_edges":interprocedural_edges.len(),
            "cross_file_interprocedural_edges":cross_file_interprocedural_edges.len(),
            "interprocedural_slice_nodes":interprocedural_backward_slice.len(),
            "cfg_nodes":cfg_nodes.len(),
            "cfg_edges":cfg_edges.len(),
            "functions":control.functions,
            "branches":control.branches,
            "matches":control.matches,
            "loops":control.loops,
            "early_returns":control.early_returns,
            "malformed_records":malformed
        },
        "files":files,
        "control_flow":control,
        "data_flow_edges":data_flow_edges,
        "taint_findings":taint_findings,
        "backward_slice_variables":backward_slice_variables.into_iter().collect::<Vec<_>>(),
        "interprocedural_edges":interprocedural_edges,
        "interprocedural_backward_slice":interprocedural_backward_slice.into_iter().collect::<Vec<_>>(),
        "cross_file_interprocedural_edges":cross_file_interprocedural_edges,
        "cfg_nodes":cfg_nodes,
        "cfg_edges":cfg_edges,
        "limitations":[
            "Analysis currently covers Rust files only.",
            "CFG is syntax-derived and path-labeled; compiler lowering, implicit drop/unwind edges, macro expansion, and cross-crate call resolution are not modeled.",
            "Taint findings are heuristic review candidates, not confirmed vulnerabilities.",
            "Recognized sanitizer names are advisory data-flow annotations only; they never suppress a finding without sink-specific verified semantics.",
            "Interprocedural slicing resolves direct named calls in the same file and unique direct named calls across indexed workspace files; cross-crate dependency boundaries, trait dispatch, macro-generated calls, and alias-mediated calls remain outside the model."
        ]
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_analysis_inventories_unsafe_blocks_functions_and_ffi() {
        let source = r#"
            extern "C" { fn native_call(value: *mut u8); }
            unsafe fn raw_access(pointer: *mut u8) {
                unsafe { *pointer = 1; }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report
            .unsafe_findings
            .iter()
            .any(|finding| finding.construct == "unsafe_function"));
        assert!(report
            .unsafe_findings
            .iter()
            .any(|finding| finding.construct == "unsafe_block"));
        assert!(report
            .unsafe_findings
            .iter()
            .any(|finding| finding.construct == "foreign_function_interface"));
    }

    #[test]
    fn tracks_taint_through_local_assignments_to_command_sink() {
        let source = r#"
            fn launch(request: String) {
                let command = request;
                let args = command;
                std::process::Command::new(args);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert!(report
            .backward_slice_variables
            .contains(&"command".to_string()));
        assert!(report
            .backward_slice_variables
            .contains(&"request".to_string()));
        assert!(!report
            .data_flow_edges
            .iter()
            .any(|edge| edge.source_variable == "new" || edge.source_variable == "var"));
    }

    #[test]
    fn tracks_explicit_reference_aliases_without_claiming_full_points_to_analysis() {
        let source = r#"
            fn launch(request: String) {
                let alias = &request;
                std::process::Command::new(alias);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert!(report.data_flow_edges.iter().any(|edge| {
            edge.relation == "reference_alias_dependency"
                && edge.source_variable == "request"
                && edge.target_variable == "alias"
        }));
        assert!(report.taint_findings[0]
            .tainted_variables
            .contains(&"alias".to_string()));
        assert!(report
            .limitations
            .iter()
            .any(|item| item.contains("heap/field/index aliasing")));
    }

    #[test]
    fn sanitizer_candidates_preserve_taint_and_dependency_evidence() {
        let source = r#"
            fn launch(request: String) {
                let safe_command = shell_escape(request);
                std::process::Command::new(safe_command);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert!(report.data_flow_edges.iter().any(|edge| {
            edge.relation == "sanitization_candidate_dependency"
                && edge.source_variable == "request"
                && edge.target_variable == "safe_command"
        }));
    }

    #[test]
    fn resolves_interprocedural_slices_through_unique_impl_methods() {
        let source = r#"
            struct Worker;
            impl Worker {
                fn execute(&self, command: String) {
                    std::process::Command::new(command);
                }
            }
            fn dispatch(worker: &Worker, request: String) {
                worker.execute(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report.interprocedural_edges.iter().any(|edge| {
            edge.caller == "dispatch"
                && edge.callee == "method:execute"
                && edge.argument == "request"
                && edge.parameter == "command"
        }));
        assert!(report
            .interprocedural_backward_slice
            .iter()
            .any(|item| { item == "dispatch::request" }));
    }

    #[test]
    fn records_path_conditions_for_branch_local_taint_findings() {
        let source = r#"
            fn inspect(request: String, condition: bool) {
                if condition {
                    std::process::Command::new(request);
                } else {
                    let safe = "constant";
                    std::process::Command::new(safe);
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert_eq!(
            report.taint_findings[0].path_conditions,
            vec![format!(
                "if.then({})",
                syn::parse_str::<syn::Expr>("condition")
                    .unwrap()
                    .to_token_stream()
            )]
        );
        assert!(report.data_flow_edges.iter().any(|edge| {
            edge.target_variable == "request"
                && edge.path_conditions.len() == 1
                && edge.path_conditions[0].contains("condition")
        }));
    }

    #[test]
    fn records_negated_else_predicate_for_interprocedural_calls() {
        let source = r#"
            fn helper(input: String) {}
            fn caller(request: String, condition: bool) {
                if condition {
                    helper("constant".to_string());
                } else {
                    helper(request);
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        let call = report
            .direct_call_sites
            .iter()
            .find(|site| {
                site.caller == "caller"
                    && site.callee == "helper"
                    && site
                        .arguments
                        .iter()
                        .any(|argument| argument.as_deref() == Some("request"))
            })
            .expect("else-branch helper call must be indexed");
        assert!(call.path_conditions.iter().any(|condition| {
            condition.starts_with("if.else(!") && condition.contains("condition")
        }));
    }

    #[test]
    fn guarded_match_failure_is_encoded_as_a_disjunction() {
        let source = r#"
            fn helper(input: String) {}
            fn caller(value: Option<String>, request: String) {
                match value {
                    Some(_) if request.is_empty() => helper("constant".to_string()),
                    _ => helper(request),
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        let fallback = report
            .direct_call_sites
            .iter()
            .find(|site| {
                site.caller == "caller"
                    && site.callee == "helper"
                    && site
                        .arguments
                        .iter()
                        .any(|argument| argument.as_deref() == Some("request"))
            })
            .expect("fallback helper call must be indexed");
        assert!(fallback.path_conditions.iter().any(|condition| {
            condition.contains(" OR ")
                && condition.contains("does_not_match")
                && condition.contains("guard(")
                && condition.contains("== false")
        }));
    }

    #[test]
    fn records_loop_predicates_for_taint_findings() {
        let source = r#"
            fn inspect(request: String, ready: bool) {
                while ready {
                    std::process::Command::new(request.clone());
                    break;
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert!(report.taint_findings[0]
            .path_conditions
            .iter()
            .any(|condition| condition.contains("while.body")));
        assert!(report.taint_findings[0]
            .path_conditions
            .iter()
            .any(|condition| condition.contains("ready")));
    }

    #[test]
    fn does_not_resolve_qualified_calls_to_unrelated_local_functions() {
        let source = r#"
            fn helper(input: String) {}
            fn caller(request: String) {
                external::helper(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(!report
            .interprocedural_edges
            .iter()
            .any(|edge| { edge.caller == "caller" && edge.callee == "helper" }));
        assert!(report.direct_call_sites.iter().any(|site| {
            site.caller == "caller"
                && site.callee.contains("external")
                && site.callee.ends_with("helper")
        }));
    }

    #[test]
    fn excludes_explicit_typed_self_from_method_argument_mapping() {
        let source = r#"
            struct Worker;
            impl Worker {
                fn execute(self: Box<Self>, command: String) {}
            }
            fn dispatch(worker: Box<Worker>, request: String) {
                worker.execute(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report.interprocedural_edges.iter().any(|edge| {
            edge.caller == "dispatch"
                && edge.callee == "method:execute"
                && edge.argument == "request"
                && edge.parameter == "command"
        }));
    }

    #[test]
    fn refuses_ambiguous_same_named_impl_method_parameter_resolution() {
        let source = r#"
            struct Worker;
            struct Other;
            impl Worker {
                fn execute(&self, command: String) {
                    std::process::Command::new(command);
                }
            }
            impl Other {
                fn execute(&self, code: i32) {}
            }
            fn dispatch(worker: &Worker, request: String) {
                worker.execute(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(!report
            .interprocedural_edges
            .iter()
            .any(|edge| { edge.caller == "dispatch" && edge.callee == "method:execute" }));
    }

    #[test]
    fn carries_match_guard_and_let_else_conditions_into_call_sites() {
        let source = r#"
            fn consume(input: String) {}
            fn fallback(input: Option<String>) {}
            fn dispatch(value: Option<String>) {
                let Some(request) = value.clone() else { return; };
                match Some(request) {
                    Some(item) if validate(&item) => consume(item),
                    _ => fallback(value),
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        let consume_edge = report
            .interprocedural_edges
            .iter()
            .find(|edge| edge.caller == "dispatch" && edge.callee == "consume")
            .unwrap();
        assert!(consume_edge
            .path_conditions
            .iter()
            .any(|condition| { condition.contains("let(") && condition.contains("matches") }));
        assert!(consume_edge.path_conditions.iter().any(|condition| {
            condition.contains("match(")
                && condition.contains("matches Some")
                && condition.contains("item")
        }));
        assert!(consume_edge
            .path_conditions
            .iter()
            .any(|condition| { condition.contains("guard(") && condition.contains("true") }));
        let fallback_edge = report
            .interprocedural_edges
            .iter()
            .find(|edge| edge.caller == "dispatch" && edge.callee == "fallback")
            .unwrap();
        assert!(fallback_edge
            .path_conditions
            .iter()
            .any(|condition| { condition.contains("guard(") && condition.contains("false") }));
    }

    #[test]
    fn short_circuit_rhs_taint_findings_keep_the_execution_predicate() {
        let source = r#"
            fn inspect(request: String, enabled: bool) {
                let _ = enabled && std::process::Command::new(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert!(report.taint_findings[0]
            .path_conditions
            .iter()
            .any(|condition| {
                condition.contains("short_circuit.rhs_if_true") && condition.contains("enabled")
            }));
    }

    #[test]
    fn short_circuit_rhs_calls_keep_their_interprocedural_path_condition() {
        let source = r#"
            fn consume(input: String) -> bool { true }
            fn caller(enabled: bool, request: String) {
                let _ = enabled && consume(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report.interprocedural_edges.iter().any(|edge| {
            edge.caller == "caller"
                && edge.callee == "consume"
                && edge.path_conditions.iter().any(|condition| {
                    condition.contains("short_circuit.rhs_if_true") && condition.contains("enabled")
                })
        }));
    }

    #[test]
    fn preserves_path_conditions_on_interprocedural_call_edges() {
        let source = r#"
            fn consume(input: String) {}
            fn caller(flag: bool, request: String) {
                if flag {
                    consume(request);
                } else {
                    consume(request);
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        let edges = report
            .interprocedural_edges
            .iter()
            .filter(|edge| edge.caller == "caller" && edge.callee == "consume")
            .collect::<Vec<_>>();
        assert_eq!(edges.len(), 2);
        assert!(edges.iter().any(|edge| {
            edge.path_conditions
                .iter()
                .any(|condition| condition.contains("if.then"))
        }));
        assert!(edges.iter().any(|edge| {
            edge.path_conditions
                .iter()
                .any(|condition| condition.contains("if.else"))
        }));
        assert_eq!(
            report
                .direct_call_sites
                .iter()
                .filter(|site| site.caller == "caller" && site.callee == "consume")
                .count(),
            2
        );
        assert!(report.direct_call_sites.iter().any(|site| {
            site.caller == "caller"
                && site.callee == "consume"
                && site
                    .path_conditions
                    .iter()
                    .any(|condition| condition.contains("if.then"))
        }));
    }

    #[test]
    fn retains_same_data_dependency_under_distinct_control_paths() {
        let source = r#"
            fn inspect(input: bool, request: String) {
                if input {
                    let payload = request.clone();
                    consume(payload);
                } else {
                    let payload = request.clone();
                    consume(payload);
                }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        let dependencies = report
            .data_flow_edges
            .iter()
            .filter(|edge| {
                edge.function == "inspect"
                    && edge.source_variable == "request"
                    && edge.target_variable == "payload"
            })
            .collect::<Vec<_>>();
        assert_eq!(dependencies.len(), 2);
        assert!(dependencies.iter().any(|edge| edge
            .path_conditions
            .iter()
            .any(|value| value.contains("if.then"))));
        assert!(dependencies.iter().any(|edge| edge
            .path_conditions
            .iter()
            .any(|value| value.contains("if.else"))));
    }

    #[test]
    fn backward_slice_does_not_cross_function_boundaries_for_same_variable_names() {
        let source = r#"
            fn first(request: String) {
                let payload = request;
                std::process::Command::new(payload);
            }
            fn second() {
                let unrelated = "constant";
                let payload = unrelated;
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report
            .backward_slice_variables
            .contains(&"request".to_string()));
        assert!(report
            .backward_slice_variables
            .contains(&"payload".to_string()));
        assert!(!report
            .backward_slice_variables
            .contains(&"unrelated".to_string()));
    }

    #[test]
    fn resolves_direct_function_argument_edges_for_interprocedural_slicing() {
        let source = r#"
            fn execute(command: String) {
                std::process::Command::new(command);
            }
            fn dispatch(request: String) {
                execute(request);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report.interprocedural_edges.iter().any(|edge| {
            edge.caller == "dispatch"
                && edge.callee == "execute"
                && edge.argument == "request"
                && edge.parameter == "command"
        }));
        assert!(report
            .interprocedural_backward_slice
            .iter()
            .any(|item| { item == "dispatch::request" }));
    }

    #[test]
    fn closure_taint_and_calls_do_not_leak_into_the_enclosing_function() {
        let source = r#"
            fn execute(value: String) {
                std::process::Command::new(value);
            }
            fn outer(request: String) {
                let alias = String::from("trusted");
                let callback = |request: String| {
                    let alias = request;
                    execute(alias);
                    std::process::Command::new(alias);
                };
                std::process::Command::new(alias);
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.taint_findings.len(), 1);
        assert_eq!(report.taint_findings[0].function, "closure:0");
        assert!(report.interprocedural_edges.iter().any(|edge| {
            edge.caller == "closure:0"
                && edge.callee == "execute"
                && edge.argument == "alias"
                && edge.parameter == "value"
        }));
        assert!(!report
            .interprocedural_edges
            .iter()
            .any(|edge| { edge.caller == "outer" && edge.callee == "execute" }));
    }

    #[test]
    fn async_block_calls_are_attributed_to_an_independent_scope() {
        let source = r#"
            fn worker(input: String) {}
            async fn outer(request: String) {
                let future = async {
                    worker(request);
                };
                future.await;
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(report.interprocedural_edges.iter().any(|edge| {
            edge.caller == "async_block:0"
                && edge.callee == "worker"
                && edge.argument == "request"
                && edge.parameter == "input"
        }));
        assert!(!report
            .interprocedural_edges
            .iter()
            .any(|edge| { edge.caller == "outer" && edge.callee == "worker" }));
    }

    #[test]
    fn ignores_qualified_paths_as_local_data_flow_variables() {
        let source = r#"
            fn platform() {
                let os_name = std::env::consts::OS;
                let copied = os_name;
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert!(!report
            .data_flow_edges
            .iter()
            .any(|edge| edge.source_variable == "OS"));
        assert!(report
            .data_flow_edges
            .iter()
            .any(|edge| { edge.source_variable == "os_name" && edge.target_variable == "copied" }));
    }

    #[test]
    fn summarizes_branches_loops_and_returns() {
        let source = r#"
            fn inspect(input: String) {
                if input.is_empty() { return; }
                for item in input.lines() { let _copy = item; }
                match input.len() { 0 => {}, _ => {} }
            }
        "#;
        let report = analyze_rust_source(source).unwrap();
        assert_eq!(report.control_flow.functions, 1);
        assert_eq!(report.control_flow.branches, 3);
        assert_eq!(report.control_flow.loops, 1);
        assert_eq!(report.control_flow.early_returns, 1);
    }

    #[test]
    fn reports_analysis_limits_instead_of_claiming_complete_cfg() {
        let report = analyze_rust_source("fn main() {}").unwrap();
        assert!(report
            .control_flow
            .representation
            .contains("structured_rust_cfg"));
        assert!(!report.cfg_nodes.is_empty());
        assert!(!report.cfg_edges.is_empty());
        assert!(!report.limitations.is_empty());
    }
}
