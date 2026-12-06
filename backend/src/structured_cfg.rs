use quote::ToTokens;
use serde_json::{json, Value};
use syn::visit::{self, Visit};
use syn::{Block, Expr, ItemFn, Stmt};

#[derive(Default)]
struct FunctionCfg {
    function: String,
    nodes: Vec<Value>,
    edges: Vec<Value>,
    next_id: usize,
    loop_targets: Vec<(usize, usize, Option<String>)>,
    break_targets: Vec<(usize, Option<String>)>,
    function_exit: Option<usize>,
    path_conditions: Vec<String>,
}

impl FunctionCfg {
    fn node(&mut self, kind: &str, label: &str) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.push(json!({
            "id": id,
            "function": self.function,
            "kind": kind,
            "label": label,
            "path_conditions": self.path_conditions
        }));
        id
    }

    fn edge(&mut self, from: usize, to: usize, branch: &str) {
        self.edges.push(json!({
            "from": from,
            "to": to,
            "function": self.function,
            "branch": branch,
            "path_conditions": self.path_conditions
        }));
    }

    fn sequence(&mut self, block: &Block) -> (Option<usize>, Vec<usize>) {
        let initial_path_depth = self.path_conditions.len();
        let mut entry = None;
        let mut exits = Vec::new();
        for statement in &block.stmts {
            let (next_entry, next_exits) = match statement {
                Stmt::Local(local) => {
                    let binding = self.node("statement", "local_binding");
                    if let Some(initializer) = &local.init {
                        let (initializer_entry, initializer_exits) =
                            self.expression(&initializer.expr);
                        if let Some((_, diverge_block)) = &initializer.diverge {
                            let pattern = local.pat.to_token_stream().to_string();
                            let branch =
                                self.node("branch", &format!("let_else_pattern: {pattern}"));
                            for exit in initializer_exits {
                                self.edge(exit, branch, "pattern_test");
                            }

                            let success_condition = format!("let({pattern}) matches");
                            self.path_conditions.push(success_condition.clone());
                            self.edge(branch, binding, "pattern_success");
                            self.path_conditions.pop();

                            self.path_conditions
                                .push(format!("let({pattern}) does_not_match"));
                            let (diverge_entry, diverge_exits) = self.expression(diverge_block);
                            if let Some(entry) = diverge_entry {
                                self.edge(branch, entry, "pattern_failure");
                            }
                            if let Some(function_exit) = self.function_exit {
                                for exit in diverge_exits {
                                    self.edge(exit, function_exit, "let_else_diverge");
                                }
                            }
                            self.path_conditions.pop();

                            // Only the successful pattern remains true for the
                            // rest of this lexical block.
                            self.path_conditions.push(success_condition);
                            (initializer_entry.or(Some(branch)), vec![binding])
                        } else {
                            if let Some(entry) = initializer_entry {
                                for exit in initializer_exits {
                                    self.edge(exit, binding, "bind");
                                }
                                (Some(entry), vec![binding])
                            } else {
                                (Some(binding), vec![binding])
                            }
                        }
                    } else {
                        (Some(binding), vec![binding])
                    }
                }
                Stmt::Item(_) => {
                    let id = self.node("statement", "item_declaration");
                    (Some(id), vec![id])
                }
                Stmt::Macro(_) => {
                    let id = self.node("statement", "macro_invocation");
                    (Some(id), vec![id])
                }
                Stmt::Expr(expression, _) => self.expression(expression),
            };
            if let Some(next_id) = next_entry {
                if entry.is_none() {
                    entry = Some(next_id);
                }
                for previous in exits {
                    self.edge(previous, next_id, "next");
                }
            }
            exits = next_exits;
        }
        // A let-else success predicate remains true for the rest of this
        // lexical block, but must not leak into a sibling or enclosing block.
        self.path_conditions.truncate(initial_path_depth);
        (entry, exits)
    }

    fn expression(&mut self, expression: &Expr) -> (Option<usize>, Vec<usize>) {
        match expression {
            Expr::Binary(binary)
                if matches!(&binary.op, syn::BinOp::And(_) | syn::BinOp::Or(_)) =>
            {
                let left_label = binary.left.to_token_stream().to_string();
                let operator = if matches!(&binary.op, syn::BinOp::And(_)) {
                    "&&"
                } else {
                    "||"
                };
                let evaluate_rhs_when = if operator == "&&" { "true" } else { "false" };
                let short_circuit_when = if operator == "&&" { "false" } else { "true" };
                let (left_entry, left_exits) = self.expression(&binary.left);
                let branch =
                    self.node("branch", &format!("short_circuit: {left_label} {operator}"));
                let join = self.node("join", "short_circuit_join");
                for exit in left_exits {
                    self.edge(exit, branch, "short_circuit_test");
                }

                self.path_conditions
                    .push(format!("({left_label}) == {evaluate_rhs_when}"));
                let (right_entry, right_exits) = self.expression(&binary.right);
                if let Some(entry) = right_entry {
                    self.edge(branch, entry, "evaluate_rhs");
                    for exit in right_exits {
                        self.edge(exit, join, "rhs_complete");
                    }
                } else {
                    self.edge(branch, join, "rhs_empty");
                }
                self.path_conditions.pop();

                self.path_conditions
                    .push(format!("({left_label}) == {short_circuit_when}"));
                self.edge(branch, join, "short_circuit");
                self.path_conditions.pop();

                (left_entry.or(Some(branch)), vec![join])
            }
            Expr::Try(try_expression) => {
                let operand = try_expression.expr.to_token_stream().to_string();
                let (operand_entry, operand_exits) = self.expression(&try_expression.expr);
                let branch = self.node("branch", &format!("try_operator: {operand}"));
                let join = self.node("join", "try_success_join");
                for exit in operand_exits {
                    self.edge(exit, branch, "try_result_test");
                }

                self.path_conditions
                    .push(format!("try({operand}) == success"));
                self.edge(branch, join, "try_success");
                self.path_conditions.pop();

                self.path_conditions
                    .push(format!("try({operand}) == residual_return"));
                if let Some(function_exit) = self.function_exit {
                    self.edge(branch, function_exit, "try_residual_return");
                }
                self.path_conditions.pop();

                (operand_entry.or(Some(branch)), vec![join])
            }
            Expr::If(branch) => {
                let predicate = branch.cond.to_token_stream().to_string();
                let (condition_entry, condition_exits) = self.expression(&branch.cond);
                let condition_label = format!("if_condition: {predicate}");
                let condition = self.node("branch", &condition_label);
                for exit in condition_exits {
                    self.edge(exit, condition, "condition_test");
                }
                let join = self.node("join", "if_join");

                self.path_conditions
                    .push(format!("if({predicate}) == true"));
                let (then_entry, then_exits) = self.sequence(&branch.then_branch);
                if let Some(entry) = then_entry {
                    self.edge(condition, entry, "true");
                    for exit in then_exits {
                        self.edge(exit, join, "join");
                    }
                } else {
                    self.edge(condition, join, "true_empty");
                }
                self.path_conditions.pop();

                self.path_conditions
                    .push(format!("if({predicate}) == false"));
                if let Some((_, else_expression)) = &branch.else_branch {
                    let (else_entry, else_exits) = self.expression(else_expression);
                    if let Some(entry) = else_entry {
                        self.edge(condition, entry, "false");
                        for exit in else_exits {
                            self.edge(exit, join, "join");
                        }
                    } else {
                        self.edge(condition, join, "false_empty");
                    }
                } else {
                    self.edge(condition, join, "false");
                }
                self.path_conditions.pop();
                (condition_entry.or(Some(condition)), vec![join])
            }
            Expr::Match(expression) => {
                let selector_expression = expression.expr.to_token_stream().to_string();
                let selector_label = format!("match_selector: {selector_expression}");
                let selector = self.node("branch", &selector_label);
                let join = self.node("join", "match_join");
                let pattern_nodes = expression
                    .arms
                    .iter()
                    .map(|arm| {
                        let pattern = arm.pat.to_token_stream().to_string();
                        self.node("branch", &format!("match_pattern: {pattern}"))
                    })
                    .collect::<Vec<_>>();

                if let Some(first_pattern) = pattern_nodes.first() {
                    self.edge(selector, *first_pattern, "dispatch");
                }

                let mut prior_pattern_failures = Vec::<String>::new();
                for (index, arm) in expression.arms.iter().enumerate() {
                    let outer_path_depth = self.path_conditions.len();
                    for failure in &prior_pattern_failures {
                        self.path_conditions.push(failure.clone());
                    }

                    let pattern = arm.pat.to_token_stream().to_string();
                    let pattern_node = pattern_nodes[index];
                    let next_pattern = pattern_nodes.get(index + 1).copied();
                    let pattern_condition =
                        format!("match({selector_expression}) matches {pattern}");
                    let pattern_failure =
                        format!("match({selector_expression}) does_not_match {pattern}");

                    if let Some(next_pattern) = next_pattern {
                        self.path_conditions.push(pattern_failure.clone());
                        self.edge(pattern_node, next_pattern, "pattern_failure");
                        self.path_conditions.pop();
                    }

                    self.path_conditions.push(pattern_condition.clone());
                    if let Some((_, guard)) = &arm.guard {
                        let guard_expression = guard.to_token_stream().to_string();
                        let guard_node =
                            self.node("branch", &format!("match_guard: {guard_expression}"));
                        self.edge(pattern_node, guard_node, "pattern_success");

                        self.path_conditions
                            .push(format!("guard({guard_expression}) == true"));
                        let (arm_entry, arm_exits) = self.expression(&arm.body);
                        if let Some(entry) = arm_entry {
                            self.edge(guard_node, entry, "guard_true");
                            for exit in arm_exits {
                                self.edge(exit, join, "join");
                            }
                        }
                        self.path_conditions.pop();

                        if let Some(next_pattern) = next_pattern {
                            self.path_conditions
                                .push(format!("guard({guard_expression}) == false"));
                            self.edge(guard_node, next_pattern, "guard_false");
                            self.path_conditions.pop();
                        }
                        // A guarded arm falls through when its pattern fails,
                        // or when its pattern matches and its guard evaluates false.
                        // Preserve that disjunction for all subsequent arms.
                        prior_pattern_failures.push(format!(
                            "{pattern_failure} OR ({pattern_condition} AND guard({guard_expression}) == false)"
                        ));
                    } else {
                        let (arm_entry, arm_exits) = self.expression(&arm.body);
                        if let Some(entry) = arm_entry {
                            self.edge(pattern_node, entry, "pattern_success");
                            for exit in arm_exits {
                                self.edge(exit, join, "join");
                            }
                        }
                        prior_pattern_failures.push(pattern_failure);
                    }
                    self.path_conditions.truncate(outer_path_depth);
                }
                if expression.arms.is_empty() {
                    self.edge(selector, join, "empty_match");
                }
                (Some(selector), vec![join])
            }
            Expr::While(loop_expression) => self.while_expression(
                &loop_expression.cond,
                loop_expression
                    .label
                    .as_ref()
                    .map(|label| label.name.ident.to_string()),
                &loop_expression.body,
            ),
            Expr::ForLoop(loop_expression) => {
                // Iterator construction can call user code or fail; include it
                // before entering the loop rather than representing only a label.
                let (iterator_entry, iterator_exits) = self.expression(&loop_expression.expr);
                let (loop_entry, loop_exits) = self.loop_expression(
                    &format!("for_iterator: {}", loop_expression.expr.to_token_stream()),
                    loop_expression
                        .label
                        .as_ref()
                        .map(|label| label.name.ident.to_string()),
                    &loop_expression.body,
                    true,
                );
                if let Some(header) = loop_entry {
                    for exit in iterator_exits {
                        self.edge(exit, header, "iterator_ready");
                    }
                }
                (iterator_entry.or(loop_entry), loop_exits)
            }
            Expr::Loop(loop_expression) => self.loop_expression(
                "loop_header",
                loop_expression
                    .label
                    .as_ref()
                    .map(|label| label.name.ident.to_string()),
                &loop_expression.body,
                false,
            ),
            Expr::Block(block) => {
                if let Some(label) = block.label.as_ref() {
                    let label_name = label.name.ident.to_string();
                    let join = self.node("join", &format!("labeled_block_exit ['{label_name}]"));
                    self.break_targets.push((join, Some(label_name)));
                    let (entry, exits) = self.sequence(&block.block);
                    self.break_targets.pop();
                    for exit in exits {
                        self.edge(exit, join, "block_exit");
                    }
                    (entry.or(Some(join)), vec![join])
                } else {
                    let (entry, exits) = self.sequence(&block.block);
                    if entry.is_some() {
                        (entry, exits)
                    } else {
                        let id = self.node("statement", "empty_block");
                        (Some(id), vec![id])
                    }
                }
            }
            Expr::Return(return_expression) => {
                let value = return_expression
                    .expr
                    .as_deref()
                    .map(|expression| self.expression(expression));
                let id = self.node("terminal", "return");
                if let Some((entry, exits)) = value {
                    if let Some(entry) = entry {
                        for exit in exits {
                            self.edge(exit, id, "return_value");
                        }
                        if let Some(function_exit) = self.function_exit {
                            self.edge(id, function_exit, "return_exit");
                        }
                        (Some(entry), Vec::new())
                    } else {
                        if let Some(function_exit) = self.function_exit {
                            self.edge(id, function_exit, "return_exit");
                        }
                        (Some(id), Vec::new())
                    }
                } else {
                    if let Some(function_exit) = self.function_exit {
                        self.edge(id, function_exit, "return_exit");
                    }
                    (Some(id), Vec::new())
                }
            }
            Expr::Break(break_expression) => {
                let value = break_expression
                    .expr
                    .as_deref()
                    .map(|expression| self.expression(expression));
                let id = self.node("terminal", "break");
                let target = self.resolve_break_target(
                    break_expression
                        .label
                        .as_ref()
                        .map(|label| label.ident.to_string()),
                );
                if let Some((entry, exits)) = value {
                    if let Some(entry) = entry {
                        for exit in exits {
                            self.edge(exit, id, "break_value");
                        }
                        if let Some(loop_exit) = target {
                            self.edge(id, loop_exit, "break");
                        }
                        (Some(entry), Vec::new())
                    } else {
                        if let Some(loop_exit) = target {
                            self.edge(id, loop_exit, "break");
                        }
                        (Some(id), Vec::new())
                    }
                } else {
                    if let Some(loop_exit) = target {
                        self.edge(id, loop_exit, "break");
                    }
                    (Some(id), Vec::new())
                }
            }
            Expr::Continue(continue_expression) => {
                let id = self.node("terminal", "continue");
                let target = self.resolve_loop_target(
                    continue_expression
                        .label
                        .as_ref()
                        .map(|label| label.ident.to_string()),
                );
                if let Some((loop_header, _, _)) = target {
                    self.edge(id, loop_header, "continue");
                }
                (Some(id), Vec::new())
            }
            _ => {
                let label = match expression {
                    Expr::Call(_) => "function_call",
                    Expr::MethodCall(_) => "method_call",
                    Expr::Assign(_) => "assignment",
                    Expr::Binary(_) => "binary_expression",
                    Expr::Unary(_) => "unary_expression",
                    Expr::Path(_) => "path_expression",
                    Expr::Lit(_) => "literal",
                    Expr::Await(_) => "await",
                    _ => "expression",
                };
                let id = self.node("statement", label);
                (Some(id), vec![id])
            }
        }
    }

    fn resolve_break_target(&self, label: Option<String>) -> Option<usize> {
        match label {
            Some(label) => self
                .break_targets
                .iter()
                .rev()
                .find(|(_, candidate)| candidate.as_deref() == Some(label.as_str()))
                .map(|(exit, _)| *exit),
            None => self.loop_targets.last().map(|(_, exit, _)| *exit),
        }
    }

    fn resolve_loop_target(&self, label: Option<String>) -> Option<(usize, usize, Option<String>)> {
        match label {
            Some(label) => self
                .loop_targets
                .iter()
                .rev()
                .find(|(_, _, candidate)| candidate.as_deref() == Some(label.as_str()))
                .cloned(),
            None => self.loop_targets.last().cloned(),
        }
    }

    fn while_expression(
        &mut self,
        condition: &Expr,
        rust_label: Option<String>,
        body: &Block,
    ) -> (Option<usize>, Vec<usize>) {
        let condition_text = condition.to_token_stream().to_string();
        let (condition_entry, condition_exits) = self.expression(condition);
        let header = self.node("loop_header", &format!("while_condition: {condition_text}"));
        let exit = self.node(
            "join",
            &format!("loop_exit [while_condition: {condition_text}]"),
        );
        let condition_entry = condition_entry.unwrap_or(header);
        for condition_exit in condition_exits {
            self.edge(condition_exit, header, "condition_test");
        }

        // Continue in a while loop re-evaluates the condition, not the body header.
        self.loop_targets
            .push((condition_entry, exit, rust_label.clone()));
        self.break_targets.push((exit, rust_label));
        self.path_conditions
            .push(format!("while.body({condition_text})"));
        let (body_entry, body_exits) = self.sequence(body);
        if let Some(body_entry) = body_entry {
            self.edge(header, body_entry, "loop_body");
            for body_exit in body_exits {
                self.edge(body_exit, condition_entry, "backedge_condition");
            }
        }
        self.path_conditions.pop();

        self.path_conditions
            .push(format!("while.exit(!({condition_text}))"));
        self.edge(header, exit, "loop_exit");
        self.path_conditions.pop();
        self.loop_targets.pop();
        self.break_targets.pop();
        (Some(condition_entry), vec![exit])
    }

    fn loop_expression(
        &mut self,
        label: &str,
        rust_label: Option<String>,
        body: &Block,
        condition_can_exit: bool,
    ) -> (Option<usize>, Vec<usize>) {
        let display_label = rust_label
            .as_deref()
            .map(|name| format!("{label} ['{name}]"))
            .unwrap_or_else(|| label.to_string());
        let header = self.node("loop_header", &display_label);
        let exit = self.node("join", &format!("loop_exit [{display_label}]"));
        self.loop_targets.push((header, exit, rust_label.clone()));
        self.break_targets.push((exit, rust_label));
        self.path_conditions.push(format!("{label}:body"));
        let (body_entry, body_exits) = self.sequence(body);
        if let Some(entry) = body_entry {
            self.edge(header, entry, "loop_body");
            for body_exit in body_exits {
                self.edge(body_exit, header, "backedge");
            }
        }
        self.path_conditions.pop();
        if condition_can_exit {
            self.path_conditions.push(format!("{label}:exit"));
            self.edge(header, exit, "loop_exit");
            self.path_conditions.pop();
        }
        self.loop_targets.pop();
        self.break_targets.pop();
        (Some(header), vec![exit])
    }

    fn finish(mut self, body: &Block) -> (Vec<Value>, Vec<Value>) {
        let entry = self.node("entry", "function_entry");
        let exit = self.node("exit", "function_exit");
        self.function_exit = Some(exit);
        let (body_entry, body_exits) = self.sequence(body);
        self.connect_function_body(entry, exit, body_entry, body_exits);
        (self.nodes, self.edges)
    }

    fn finish_expression(mut self, body: &Expr) -> (Vec<Value>, Vec<Value>) {
        let entry = self.node("entry", "closure_entry");
        let exit = self.node("exit", "closure_exit");
        self.function_exit = Some(exit);
        let (body_entry, body_exits) = self.expression(body);
        self.connect_function_body(entry, exit, body_entry, body_exits);
        (self.nodes, self.edges)
    }

    fn connect_function_body(
        &mut self,
        entry: usize,
        exit: usize,
        body_entry: Option<usize>,
        body_exits: Vec<usize>,
    ) {
        if let Some(body_entry) = body_entry {
            self.edge(entry, body_entry, "entry");
            for body_exit in body_exits {
                self.edge(body_exit, exit, "exit");
            }
        } else {
            self.edge(entry, exit, "empty_function");
        }
    }
}

#[derive(Default)]
struct CfgCollector {
    nodes: Vec<Value>,
    edges: Vec<Value>,
    next_nested_scope_id: usize,
}

impl<'ast> Visit<'ast> for CfgCollector {
    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let builder = FunctionCfg {
            function: node.sig.ident.to_string(),
            ..FunctionCfg::default()
        };
        let (mut nodes, mut edges) = builder.finish(&node.block);
        self.nodes.append(&mut nodes);
        self.edges.append(&mut edges);
        visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let builder = FunctionCfg {
            function: format!("method:{}", node.sig.ident),
            ..FunctionCfg::default()
        };
        let (mut nodes, mut edges) = builder.finish(&node.block);
        self.nodes.append(&mut nodes);
        self.edges.append(&mut edges);
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_expr_closure(&mut self, node: &'ast syn::ExprClosure) {
        let scope_id = self.next_nested_scope_id;
        self.next_nested_scope_id += 1;
        let signature = node.inputs.to_token_stream().to_string();
        let builder = FunctionCfg {
            function: format!("closure:{scope_id}:|{signature}|"),
            ..FunctionCfg::default()
        };
        let (mut nodes, mut edges) = builder.finish_expression(&node.body);
        self.nodes.append(&mut nodes);
        self.edges.append(&mut edges);
        visit::visit_expr_closure(self, node);
    }

    fn visit_expr_async(&mut self, node: &'ast syn::ExprAsync) {
        let scope_id = self.next_nested_scope_id;
        self.next_nested_scope_id += 1;
        let builder = FunctionCfg {
            function: format!("async_block:{scope_id}"),
            ..FunctionCfg::default()
        };
        let (mut nodes, mut edges) = builder.finish(&node.block);
        self.nodes.append(&mut nodes);
        self.edges.append(&mut edges);
        visit::visit_expr_async(self, node);
    }
}

pub fn analyze(file: &syn::File) -> (Vec<Value>, Vec<Value>) {
    let mut collector = CfgCollector::default();
    collector.visit_file(file);
    (collector.nodes, collector.edges)
}

#[cfg(test)]
mod tests {
    #[test]
    fn labeled_break_and_continue_target_the_named_outer_loop() {
        let syntax = syn::parse_file(
            "fn nested() { 'outer: loop { 'inner: loop { continue 'outer; break 'outer; } } }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        let outer_header = nodes
            .iter()
            .find(|node| {
                node["kind"] == "loop_header"
                    && node["label"]
                        .as_str()
                        .is_some_and(|label| label.contains("'outer"))
            })
            .unwrap()["id"]
            .as_u64()
            .unwrap() as usize;
        let outer_exit = nodes
            .iter()
            .find(|node| {
                node["kind"] == "join"
                    && node["label"].as_str().is_some_and(|label| {
                        label.contains("loop_exit") && label.contains("'outer")
                    })
            })
            .unwrap()["id"]
            .as_u64()
            .unwrap() as usize;
        let continue_node = nodes
            .iter()
            .find(|node| node["label"] == "continue")
            .unwrap()["id"]
            .as_u64()
            .unwrap() as usize;
        let break_node = nodes.iter().find(|node| node["label"] == "break").unwrap()["id"]
            .as_u64()
            .unwrap() as usize;
        assert!(edges.iter().any(|edge| {
            edge["from"] == continue_node
                && edge["to"] == outer_header
                && edge["branch"] == "continue"
        }));
        assert!(edges.iter().any(|edge| {
            edge["from"] == break_node && edge["to"] == outer_exit && edge["branch"] == "break"
        }));
    }

    #[test]
    fn labeled_block_break_targets_the_block_exit() {
        let syntax = syn::parse_file(
            "fn labeled_block() { 'done: { if ready() { break 'done; } finish(); } after(); }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        let block_exit = nodes
            .iter()
            .find(|node| {
                node["label"]
                    .as_str()
                    .is_some_and(|label| label == "labeled_block_exit ['done]")
            })
            .unwrap()["id"]
            .as_u64()
            .unwrap() as usize;
        let break_node = nodes.iter().find(|node| node["label"] == "break").unwrap()["id"]
            .as_u64()
            .unwrap() as usize;
        assert!(edges.iter().any(|edge| {
            edge["from"] == break_node && edge["to"] == block_exit && edge["branch"] == "break"
        }));
    }

    #[test]
    fn while_and_for_headers_include_condition_and_iterator_evaluation() {
        let syntax = syn::parse_file(
            "fn loops(values: Vec<i32>) { while ready() && check() { tick(); } for value in values.into_iter() { use_value(value); } }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| node["label"]
            .as_str()
            .is_some_and(|label| label.starts_with("short_circuit:"))));
        assert!(edges.iter().any(|edge| edge["branch"] == "condition_test"));
        assert!(edges
            .iter()
            .any(|edge| edge["branch"] == "backedge_condition"));
        assert!(edges.iter().any(|edge| edge["branch"] == "iterator_ready"));
    }

    #[test]
    fn closure_return_and_try_operator_use_the_closure_exit() {
        let syntax = syn::parse_file(
            "fn outer() { let callback = |value: Result<i32, ()>| -> Result<i32, ()> { if value.is_err() { return Err(()); } let inner = value?; Ok(inner) }; }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        let closure_nodes: Vec<_> = nodes
            .iter()
            .filter(|node| {
                node["function"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("closure:"))
            })
            .collect();
        assert!(!closure_nodes.is_empty());
        let closure_exit = closure_nodes
            .iter()
            .find(|node| node["kind"] == "exit" && node["label"] == "closure_exit")
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        let closure_return = closure_nodes
            .iter()
            .find(|node| node["kind"] == "terminal" && node["label"] == "return")
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        assert!(edges.iter().any(|edge| {
            edge["from"] == closure_return
                && edge["to"] == closure_exit
                && edge["branch"] == "return_exit"
        }));
        assert!(edges
            .iter()
            .any(|edge| { edge["to"] == closure_exit && edge["branch"] == "try_residual_return" }));
        let closure_function = closure_nodes
            .iter()
            .find(|node| node["id"].as_u64() == Some(closure_exit))
            .unwrap()["function"]
            .clone();
        let outer_function = nodes
            .iter()
            .find(|node| node["function"] == "outer" && node["kind"] == "exit")
            .unwrap()["function"]
            .clone();
        assert_ne!(closure_function, outer_function);
    }

    #[test]
    fn nested_execution_scopes_receive_distinct_cfg_identities() {
        let syntax = syn::parse_file(
            "fn outer() { let first = |x| x + 1; let second = |x| x + 2; let a = async { one() }; let b = async { two() }; }",
        )
        .unwrap();
        let (nodes, _) = super::analyze(&syntax);
        let mut closure_scopes = nodes
            .iter()
            .filter_map(|node| node["function"].as_str())
            .filter(|name| name.starts_with("closure:"))
            .collect::<Vec<_>>();
        closure_scopes.sort_unstable();
        closure_scopes.dedup();
        assert_eq!(closure_scopes.len(), 2);
        let mut async_scopes = nodes
            .iter()
            .filter_map(|node| node["function"].as_str())
            .filter(|name| name.starts_with("async_block:"))
            .collect::<Vec<_>>();
        async_scopes.sort_unstable();
        async_scopes.dedup();
        assert_eq!(async_scopes.len(), 2);
    }

    #[test]
    fn async_block_has_an_independent_return_boundary() {
        let syntax = syn::parse_file(
            "async fn outer() { let future = async { if ready() { return; } finish(); }; await_future(future).await; }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        let async_nodes: Vec<_> = nodes
            .iter()
            .filter(|node| {
                node["function"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("async_block:"))
            })
            .collect();
        let async_exit = async_nodes
            .iter()
            .find(|node| node["kind"] == "exit" && node["label"] == "function_exit")
            .unwrap()["id"]
            .as_u64()
            .unwrap();
        let return_node = async_nodes
            .iter()
            .find(|node| node["kind"] == "terminal" && node["label"] == "return")
            .unwrap()["id"]
            .clone();
        assert!(edges.iter().any(|edge| {
            edge["from"] == return_node
                && edge["to"] == async_exit
                && edge["branch"] == "return_exit"
        }));
        let async_function = async_nodes
            .iter()
            .find(|node| node["id"].as_u64() == Some(async_exit))
            .unwrap()["function"]
            .clone();
        let outer_function = nodes
            .iter()
            .find(|node| {
                (node["function"] == "outer" || node["function"] == "method:outer")
                    && node["kind"] == "exit"
            })
            .unwrap()["function"]
            .clone();
        assert_ne!(async_function, outer_function);
    }

    #[test]
    fn emits_branch_labeled_edges_and_join_nodes() {
        let syntax =
            syn::parse_file("fn decide(input: bool) { if input { run(); } else { stop(); } }")
                .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| node["kind"] == "branch"));
        assert!(nodes.iter().any(|node| node["kind"] == "join"));
        assert!(edges.iter().any(|edge| edge["branch"] == "true"));
        assert!(edges.iter().any(|edge| edge["branch"] == "false"));
    }

    #[test]
    fn preserves_if_predicates_and_match_patterns_in_cfg_labels() {
        let syntax = syn::parse_file(
            "fn decide(input: Option<bool>) { if input.is_some() { run(); } match input { Some(true) => run(), _ => stop() } }",
        )
        .unwrap();
        let (nodes, _) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| node["label"]
            .as_str()
            .unwrap_or_default()
            .contains("is_some")));
        assert!(nodes.iter().any(|node| {
            node["label"]
                .as_str()
                .unwrap_or_default()
                .contains("match_pattern:")
                && node["label"].as_str().unwrap_or_default().contains("Some")
        }));
    }

    #[test]
    fn records_nested_path_conditions_on_cfg_nodes_and_edges() {
        let syntax = syn::parse_file(
            "fn guarded(input: bool, allowed: bool) { if input { if allowed { run(); } else { stop(); } } }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| {
            node["label"] == "function_call"
                && node["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|value| value == "if(input) == true")
                            && conditions
                                .iter()
                                .any(|value| value == "if(allowed) == false")
                    })
        }));
        assert!(edges.iter().any(|edge| {
            edge["branch"] == "false"
                && edge["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions
                            .iter()
                            .any(|value| value == "if(allowed) == false")
                    })
        }));
    }

    #[test]
    fn emits_let_else_success_and_divergence_edges() {
        let syntax = syn::parse_file(
            "fn check() { let Some(value) = maybe() else { return; }; use_value(value); }",
        )
        .unwrap();
        let (_, edges) = super::analyze(&syntax);
        assert!(edges.iter().any(|edge| edge["branch"] == "pattern_success"));
        assert!(edges.iter().any(|edge| edge["branch"] == "pattern_failure"));
        assert!(edges.iter().any(|edge| edge["branch"] == "return_exit"));
    }

    #[test]
    fn models_let_else_initializer_before_pattern_branch() {
        let syntax = syn::parse_file(
            "fn parse(input: Option<i32>) { let Some(value) = input else { return; }; consume(value); }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        let branch_id = nodes
            .iter()
            .find(|node| {
                node["label"]
                    .as_str()
                    .is_some_and(|label| label.starts_with("let_else_pattern:"))
            })
            .and_then(|node| node["id"].as_u64())
            .unwrap();
        assert!(edges
            .iter()
            .any(|edge| { edge["to"] == branch_id && edge["branch"] == "pattern_test" }));
        assert!(edges.iter().any(|edge| {
            edge["from"] == branch_id
                && edge["branch"] == "pattern_success"
                && edge["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition
                                .as_str()
                                .is_some_and(|value| value.contains("matches"))
                        })
                    })
        }));
        assert!(edges.iter().any(|edge| {
            edge["from"] == branch_id
                && edge["branch"] == "pattern_failure"
                && edge["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition
                                .as_str()
                                .is_some_and(|value| value.contains("does_not_match"))
                        })
                    })
        }));
        assert!(nodes.iter().any(|node| {
            node["label"] == "function_call"
                && node["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition
                                .as_str()
                                .is_some_and(|value| value.contains("matches"))
                        })
                    })
        }));
        assert!(nodes.iter().any(|node| {
            node["label"] == "return"
                && node["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition
                                .as_str()
                                .is_some_and(|value| value.contains("does_not_match"))
                        }) && !conditions.iter().any(|condition| {
                            condition
                                .as_str()
                                .is_some_and(|value| value.contains("matches"))
                        })
                    })
        }));
    }

    #[test]
    fn preserves_match_guard_predicates_in_path_conditions() {
        let syntax = syn::parse_file(
            "fn decide(value: Option<i32>) { match value { Some(number) if number > 0 => run(), _ => stop() } }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| {
            node["path_conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition
                            .as_str()
                            .is_some_and(|value| value.contains("guard"))
                            && condition
                                .as_str()
                                .is_some_and(|value| value.contains("number > 0"))
                    })
                })
        }));
        assert!(edges.iter().any(|edge| {
            edge["path_conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition
                            .as_str()
                            .is_some_and(|value| value.contains("number > 0"))
                    })
                })
        }));
        assert!(nodes.iter().any(|node| {
            node["label"] == "function_call"
                && node["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition.as_str().is_some_and(|value| {
                                value.contains("does_not_match")
                                    && value.contains("Some")
                                    && value.contains("number")
                            })
                        })
                    })
        }));
    }

    #[test]
    fn models_match_pattern_fallthrough_and_guard_failure_edges() {
        let syntax = syn::parse_file(
            "fn decide(value: Option<i32>) { match value { Some(number) if number > 0 => run(), _ => stop() } }",
        )
        .unwrap();
        let (_, edges) = super::analyze(&syntax);
        assert!(edges.iter().any(|edge| edge["branch"] == "pattern_failure"));
        assert!(edges.iter().any(|edge| edge["branch"] == "guard_true"));
        assert!(edges.iter().any(|edge| edge["branch"] == "guard_false"));
    }

    #[test]
    fn propagates_guard_failure_into_fallback_arm_path_conditions() {
        let syntax = syn::parse_file(
            "fn decide(value: Option<i32>) { match value { Some(number) if number > 0 => run(), _ => stop() } }",
        )
        .unwrap();
        let (nodes, _) = super::analyze(&syntax);
        let fallback_call = nodes
            .iter()
            .find(|node| {
                node["label"] == "function_call"
                    && node["path_conditions"]
                        .as_array()
                        .is_some_and(|conditions| {
                            conditions.iter().any(|condition| {
                                condition
                                    .as_str()
                                    .is_some_and(|value| value.contains(" OR "))
                            })
                        })
            })
            .expect("fallback call node with guarded fallthrough path must exist");
        assert!(fallback_call["path_conditions"]
            .as_array()
            .is_some_and(|conditions| {
                conditions.iter().any(|condition| {
                    condition.as_str().is_some_and(|value| {
                        value.contains(" OR ")
                            && value.contains("does_not_match")
                            && value.contains("guard(")
                            && value.contains("== false")
                    })
                })
            }));
    }

    #[test]
    fn models_short_circuit_rhs_execution_as_path_sensitive_branches() {
        let syntax = syn::parse_file(
            "fn guarded(value: Option<i32>) { if value.is_some() && consume(value.unwrap()) { run(); } if ready() || fallback() { finish(); } }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| node["label"]
            .as_str()
            .is_some_and(|label| label.starts_with("short_circuit:"))));
        assert!(edges.iter().any(|edge| edge["branch"] == "evaluate_rhs"
            && edge["path_conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition
                            .as_str()
                            .is_some_and(|value| value.contains("value") && value.ends_with("true"))
                    })
                })));
        assert!(edges.iter().any(|edge| edge["branch"] == "short_circuit"
            && edge["path_conditions"]
                .as_array()
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition
                            .as_str()
                            .is_some_and(|value| value.contains("ready") && value.ends_with("true"))
                    })
                })));
    }

    #[test]
    fn evaluates_return_and_break_values_before_their_terminal_edges() {
        let syntax = syn::parse_file(
            "fn finish() { return persist(); } fn loop_value() { loop { break compute(); } }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        let call_nodes = nodes
            .iter()
            .filter(|node| node["label"] == "function_call")
            .filter_map(|node| node["id"].as_u64())
            .collect::<Vec<_>>();
        let terminal_nodes = nodes
            .iter()
            .filter(|node| {
                node["kind"] == "terminal"
                    && (node["label"] == "return" || node["label"] == "break")
            })
            .filter_map(|node| node["id"].as_u64())
            .collect::<Vec<_>>();
        assert_eq!(call_nodes.len(), 2);
        assert_eq!(terminal_nodes.len(), 2);
        assert!(edges.iter().any(|edge| edge["branch"] == "return_value"));
        assert!(edges.iter().any(|edge| edge["branch"] == "break_value"));
        for terminal in terminal_nodes {
            assert!(edges.iter().any(|edge| edge["to"] == terminal
                && (edge["branch"] == "return_value" || edge["branch"] == "break_value")));
        }
    }

    #[test]
    fn models_try_operator_success_and_early_residual_return_paths() {
        let syntax = syn::parse_file(
            "fn parse() -> Result<(), Error> { let value = load()?; use_value(value); Ok(()) }",
        )
        .unwrap();
        let (nodes, edges) = super::analyze(&syntax);
        assert!(nodes.iter().any(|node| node["label"]
            .as_str()
            .is_some_and(|label| label.starts_with("try_operator:"))));
        assert!(edges.iter().any(|edge| edge["branch"] == "try_success"));
        assert!(edges
            .iter()
            .any(|edge| edge["branch"] == "try_residual_return"
                && edge["path_conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition
                                .as_str()
                                .is_some_and(|value| value.contains("residual_return"))
                        })
                    })));
    }

    #[test]
    fn emits_loop_backedges_and_terminal_return_nodes() {
        let syntax = syn::parse_file("fn repeat() { while ready() { work(); } return; }").unwrap();
        let (_, edges) = super::analyze(&syntax);
        // A while-loop returns to condition evaluation, so this edge is
        // intentionally distinct from an unconditional loop backedge.
        assert!(edges
            .iter()
            .any(|edge| edge["branch"] == "backedge_condition"));
        assert!(edges.iter().any(|edge| edge["branch"] == "loop_exit"));
        assert!(edges.iter().any(|edge| edge["branch"] == "return_exit"));
    }
}
