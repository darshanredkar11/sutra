use std::collections::{HashMap, HashSet};

use crate::graph::{BbId, Block, Cfg, EdgeKind};
use crate::ir::{IrNode, LoopKind};

/// Build the control-flow graph for the module-level statements.
///
/// Function and closure bodies are deliberately excluded: each callable
/// scope receives its own graph through build_function_cfgs.
pub fn build_cfg(nodes: &[IrNode]) -> Cfg {
    CfgBuilder::new("<module>".to_string()).finish(nodes)
}

/// Build one independent CFG for every function and closure in the IR tree.
///
/// Nested functions are discovered recursively, but their operations are never
/// inserted into the enclosing function's CFG.
pub fn build_function_cfgs(nodes: &[IrNode]) -> Vec<Cfg> {
    fn collect(nodes: &[IrNode], parent: &str, out: &mut Vec<Cfg>) {
        for node in nodes {
            match node {
                IrNode::Function {
                    name, body, line, ..
                } => {
                    let scope = if parent.is_empty() {
                        format!("{name}@{line}")
                    } else {
                        format!("{parent}::{name}@{line}")
                    };
                    out.push(CfgBuilder::new(scope.clone()).finish(body));
                    collect(body, &scope, out);
                }
                IrNode::Closure { body, line, .. } => {
                    let scope = if parent.is_empty() {
                        format!("<closure>@{line}")
                    } else {
                        format!("{parent}::<closure>@{line}")
                    };
                    out.push(CfgBuilder::new(scope.clone()).finish(body));
                    collect(body, &scope, out);
                }
                IrNode::Conditional {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    collect(then_branch, parent, out);
                    collect(else_branch, parent, out);
                }
                IrNode::Loop { body, .. } => collect(body, parent, out),
                _ => {}
            }
        }
    }

    let mut result = Vec::new();
    collect(nodes, "", &mut result);
    result
}

struct CfgBuilder {
    scope: String,
    blocks: Vec<Block>,
    entry: BbId,
    normal_exit: BbId,
    exceptional_exit: BbId,
    /// (break target, continue target) for the innermost active loop.
    loop_stack: Vec<(BbId, BbId)>,
}

impl CfgBuilder {
    fn new(scope: String) -> Self {
        let mut builder = Self {
            scope,
            blocks: Vec::new(),
            entry: BbId(0),
            normal_exit: BbId(0),
            exceptional_exit: BbId(0),
            loop_stack: Vec::new(),
        };
        builder.entry = builder.add_block();
        builder.normal_exit = builder.add_block();
        builder.exceptional_exit = builder.add_block();
        builder
    }

    fn add_block(&mut self) -> BbId {
        let id = BbId(self.blocks.len());
        self.blocks.push(Block {
            id: id.clone(),
            nodes: Vec::new(),
            edges: Vec::new(),
        });
        id
    }

    fn add_edge(&mut self, from: &BbId, to: &BbId, kind: EdgeKind) {
        self.blocks[from.0].edges.push((to.clone(), kind));
    }

    fn append_node(&mut self, block: &BbId, node: IrNode) {
        self.blocks[block.0].nodes.push(node);
    }

    fn finish(mut self, nodes: &[IrNode]) -> Cfg {
        if let Some(tail) = self.compile_sequence(nodes, Some(self.entry.clone())) {
            let normal_exit = self.normal_exit.clone();
            self.add_edge(&tail, &normal_exit, EdgeKind::Unconditional);
        }

        Cfg {
            scope: self.scope,
            blocks: self.blocks,
            entry: self.entry,
            normal_exit: self.normal_exit,
            exceptional_exit: self.exceptional_exit,
        }
    }

    /// Lower a structured IR sequence into basic blocks.
    ///
    /// None means the preceding operation terminated the current path.
    /// Subsequent IR is still represented in a disconnected block so that
    /// unreachable source remains inspectable without becoming reachable.
    fn compile_sequence(
        &mut self,
        nodes: &[IrNode],
        mut current: Option<BbId>,
    ) -> Option<BbId> {
        for node in nodes {
            match node {
                IrNode::Function { .. } | IrNode::Closure { .. } => {
                    // Callable scopes are compiled independently.
                }
                IrNode::Conditional {
                    condition,
                    then_branch,
                    else_branch,
                    line,
                } => {
                    let branch = current.take().unwrap_or_else(|| self.add_block());
                    self.append_node(
                        &branch,
                        IrNode::Conditional {
                            condition: condition.clone(),
                            then_branch: Vec::new(),
                            else_branch: Vec::new(),
                            line: *line,
                        },
                    );

                    let then_entry = self.add_block();
                    let else_entry = self.add_block();
                    let join = self.add_block();
                    self.add_edge(&branch, &then_entry, EdgeKind::True);
                    self.add_edge(&branch, &else_entry, EdgeKind::False);

                    if let Some(tail) =
                        self.compile_sequence(then_branch, Some(then_entry.clone()))
                    {
                        self.add_edge(&tail, &join, EdgeKind::Unconditional);
                    }
                    if let Some(tail) =
                        self.compile_sequence(else_branch, Some(else_entry.clone()))
                    {
                        self.add_edge(&tail, &join, EdgeKind::Unconditional);
                    }
                    current = Some(join);
                }
                IrNode::Loop {
                    kind,
                    condition,
                    body,
                    line,
                } => {
                    let predecessor = current.take().unwrap_or_else(|| self.add_block());
                    let header = self.add_block();
                    let body_entry = self.add_block();
                    let after = self.add_block();

                    self.append_node(
                        &header,
                        IrNode::Loop {
                            kind: kind.clone(),
                            condition: condition.clone(),
                            body: Vec::new(),
                            line: *line,
                        },
                    );

                    match kind {
                        LoopKind::Infinite => {
                            self.add_edge(&predecessor, &header, EdgeKind::Unconditional);
                            self.add_edge(&header, &body_entry, EdgeKind::Unconditional);
                            self.loop_stack.push((after.clone(), header.clone()));
                            let body_tail =
                                self.compile_sequence(body, Some(body_entry.clone()));
                            self.loop_stack.pop();
                            if let Some(tail) = body_tail {
                                self.add_edge(&tail, &header, EdgeKind::BackEdge);
                            }
                            // The continuation is intentionally disconnected:
                            // an infinite loop has no normal fall-through edge.
                            current = Some(after);
                        }
                        LoopKind::DoWhile => {
                            self.add_edge(
                                &predecessor,
                                &body_entry,
                                EdgeKind::Unconditional,
                            );
                            self.loop_stack.push((after.clone(), header.clone()));
                            let body_tail =
                                self.compile_sequence(body, Some(body_entry.clone()));
                            self.loop_stack.pop();
                            if let Some(tail) = body_tail {
                                self.add_edge(&tail, &header, EdgeKind::Unconditional);
                            }
                            // The condition is evaluated after the first body
                            // execution; the header then chooses repetition or exit.
                            self.add_edge(&header, &body_entry, EdgeKind::BackEdge);
                            self.add_edge(&header, &after, EdgeKind::False);
                            current = Some(after);
                        }
                        LoopKind::For | LoopKind::While => {
                            self.add_edge(&predecessor, &header, EdgeKind::Unconditional);
                            self.add_edge(&header, &body_entry, EdgeKind::True);
                            self.add_edge(&header, &after, EdgeKind::False);
                            self.loop_stack.push((after.clone(), header.clone()));
                            let body_tail =
                                self.compile_sequence(body, Some(body_entry.clone()));
                            self.loop_stack.pop();
                            if let Some(tail) = body_tail {
                                self.add_edge(&tail, &header, EdgeKind::BackEdge);
                            }
                            current = Some(after);
                        }
                    }
                }
                IrNode::Return { .. } => {
                    let block = current.take().unwrap_or_else(|| self.add_block());
                    self.append_node(&block, node.clone());
                    let normal_exit = self.normal_exit.clone();
                    self.add_edge(&block, &normal_exit, EdgeKind::Unconditional);
                    current = None;
                }
                IrNode::Raise { .. } => {
                    let block = current.take().unwrap_or_else(|| self.add_block());
                    self.append_node(&block, node.clone());
                    let exceptional_exit = self.exceptional_exit.clone();
                    self.add_edge(&block, &exceptional_exit, EdgeKind::Exceptional);
                    current = None;
                }
                IrNode::Unresolved { text, .. } => {
                    let transfer = text.trim().trim_end_matches(';').trim();
                    if let Some((break_target, continue_target)) =
                        self.loop_stack.last().cloned()
                    {
                        if transfer == "break" || transfer == "continue" {
                            let block = current.take().unwrap_or_else(|| self.add_block());
                            self.append_node(&block, node.clone());
                            if transfer == "break" {
                                self.add_edge(&block, &break_target, EdgeKind::Unconditional);
                            } else {
                                self.add_edge(&block, &continue_target, EdgeKind::BackEdge);
                            }
                            current = None;
                            continue;
                        }
                    }
                    let block = current.take().unwrap_or_else(|| self.add_block());
                    self.append_node(&block, node.clone());
                    current = Some(block);
                }
                _ => {
                    let block = current.take().unwrap_or_else(|| self.add_block());
                    self.append_node(&block, node.clone());
                    current = Some(block);
                }
            }
        }
        current
    }
}

/// Compute cyclomatic complexity over blocks reachable from the CFG entry.
///
/// Reachability excludes disconnected synthetic exits and unreachable source
/// blocks. For the reachable graph, M = E - N + 2 (one connected component).
pub fn cyclomatic_complexity(cfg: &Cfg) -> usize {
    let by_id: HashMap<usize, &Block> =
        cfg.blocks.iter().map(|block| (block.id.0, block)).collect();
    let mut reachable = HashSet::new();
    let mut pending = vec![cfg.entry.0];

    while let Some(id) = pending.pop() {
        if !reachable.insert(id) {
            continue;
        }
        if let Some(block) = by_id.get(&id) {
            for (target, _) in &block.edges {
                pending.push(target.0);
            }
        }
    }

    if reachable.is_empty() {
        return 1;
    }

    let edge_count = reachable
        .iter()
        .filter_map(|id| by_id.get(id))
        .flat_map(|block| block.edges.iter())
        .filter(|(target, _)| reachable.contains(&target.0))
        .count();

    // The CFG retains separate normal and exceptional exits for analysis.
    // Use a virtual common sink for the McCabe calculation so that a branch
    // whose arms terminate at different exits still contributes one path.
    let reachable_exit_count = [
        cfg.normal_exit.0,
        cfg.exceptional_exit.0,
    ]
    .iter()
    .filter(|exit| reachable.contains(exit))
    .count();
    let virtual_sink_nodes = if reachable_exit_count > 0 { 1 } else { 0 };
    let augmented_edges = edge_count + reachable_exit_count;
    let augmented_nodes = reachable.len() + virtual_sink_nodes;

    (augmented_edges as isize - augmented_nodes as isize + 2).max(1) as usize
}

/// Return the maximum cyclomatic complexity across module initialization and
/// all independently built function/closure CFGs.
pub fn max_cyclomatic_complexity(module_cfg: &Cfg, function_cfgs: &[Cfg]) -> usize {
    std::iter::once(module_cfg)
        .chain(function_cfgs.iter())
        .map(cyclomatic_complexity)
        .max()
        .unwrap_or(1)
}

/// Compute cyclomatic complexity directly from the IR tree.
///
/// This remains available for compatibility while CFG-backed metrics are
/// validated. Each conditional and loop contributes one decision point.
pub fn cyclomatic_complexity_from_ir(nodes: &[IrNode]) -> usize {
    fn walk(nodes: &[IrNode], count: &mut usize) {
        for node in nodes {
            match node {
                IrNode::Conditional {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    *count += 1;
                    walk(then_branch, count);
                    walk(else_branch, count);
                }
                IrNode::Loop { body, .. } => {
                    *count += 1;
                    walk(body, count);
                }
                IrNode::Function { body, .. } | IrNode::Closure { body, .. } => {
                    walk(body, count);
                }
                _ => {}
            }
        }
    }
    let mut count = 1;
    walk(nodes, &mut count);
    count
}

/// Compute nesting depth from a tree of IR nodes.
pub fn nesting_depth(nodes: &[IrNode]) -> usize {
    fn max_depth(nodes: &[IrNode], depth: usize) -> usize {
        let mut max = depth;
        for node in nodes {
            match node {
                IrNode::Conditional {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    let d = (depth + 1)
                        .max(max_depth(then_branch, depth + 1))
                        .max(max_depth(else_branch, depth + 1));
                    max = max.max(d);
                }
                IrNode::Loop { body, .. } => {
                    let d = (depth + 1).max(max_depth(body, depth + 1));
                    max = max.max(d);
                }
                IrNode::Function { body, .. } | IrNode::Closure { body, .. } => {
                    let d = max_depth(body, depth);
                    max = max.max(d);
                }
                _ => {}
            }
        }
        max
    }
    max_depth(nodes, 0)
}

/// Cognitive complexity: each nesting level adds weight.
pub fn cognitive_complexity(nodes: &[IrNode]) -> usize {
    fn walk(nodes: &[IrNode], nesting: usize) -> usize {
        let mut total = 0;
        for node in nodes {
            match node {
                IrNode::Conditional {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    total += 1 + nesting;
                    total += walk(then_branch, nesting + 1);
                    total += walk(else_branch, nesting + 1);
                }
                IrNode::Loop { body, .. } => {
                    total += 2 + nesting;
                    total += walk(body, nesting + 1);
                }
                IrNode::Function { body, .. } | IrNode::Closure { body, .. } => {
                    total += walk(body, nesting);
                }
                _ => {}
            }
        }
        total
    }
    walk(nodes, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{LoopKind, ResourceKind};

    fn conditional(then_branch: Vec<IrNode>, else_branch: Vec<IrNode>) -> IrNode {
        IrNode::Conditional {
            condition: "ready".to_string(),
            then_branch,
            else_branch,
            line: 1,
        }
    }

    fn assert_valid(cfg: &Cfg) {
        let ids: HashSet<usize> = cfg.blocks.iter().map(|block| block.id.0).collect();
        assert!(ids.contains(&cfg.entry.0));
        assert!(ids.contains(&cfg.normal_exit.0));
        assert!(ids.contains(&cfg.exceptional_exit.0));

        for block in &cfg.blocks {
            for (target, _) in &block.edges {
                assert!(
                    ids.contains(&target.0),
                    "block {} points to missing block {}",
                    block.id.0,
                    target.0
                );
            }
        }

        let normal_exit = &cfg.blocks[cfg.normal_exit.0];
        let exceptional_exit = &cfg.blocks[cfg.exceptional_exit.0];
        assert!(normal_exit.edges.is_empty());
        assert!(exceptional_exit.edges.is_empty());
    }

    #[test]
    fn straight_line_code_has_one_entry_to_exit_path() {
        let nodes = vec![IrNode::Unresolved {
            text: "work()".to_string(),
            line: 1,
        }];
        let cfg = build_cfg(&nodes);
        assert_valid(&cfg);
        assert_eq!(cfg.blocks[cfg.entry.0].edges.len(), 1);
        assert_eq!(cyclomatic_complexity(&cfg), 1);
    }

    #[test]
    fn conditional_has_distinct_true_and_false_paths() {
        let cfg = build_cfg(&[conditional(Vec::new(), Vec::new())]);
        assert_valid(&cfg);
        let branch = cfg
            .blocks
            .iter()
            .find(|block| block.edges.iter().any(|(_, edge)| matches!(edge, EdgeKind::True)))
            .expect("conditional branch block");
        assert!(branch.edges.iter().any(|(_, edge)| matches!(edge, EdgeKind::True)));
        assert!(branch.edges.iter().any(|(_, edge)| matches!(edge, EdgeKind::False)));
        assert_eq!(cyclomatic_complexity(&cfg), 2);
    }

    #[test]
    fn branch_to_normal_and_exceptional_exit_counts_as_decision() {
        let cfg = build_cfg(&[conditional(
            vec![IrNode::Raise {
                value: None,
                line: 2,
            }],
            vec![IrNode::Return {
                value: None,
                line: 3,
            }],
        )]);
        assert_valid(&cfg);
        assert_eq!(cyclomatic_complexity(&cfg), 2);
    }

    #[test]
    fn maximum_complexity_is_computed_per_callable_scope() {
        let module = build_cfg(&[]);
        let functions = build_function_cfgs(&[
            IrNode::Function {
                name: "simple".to_string(),
                params: Vec::new(),
                body: Vec::new(),
                line: 1,
            },
            IrNode::Function {
                name: "branching".to_string(),
                params: Vec::new(),
                body: vec![conditional(Vec::new(), Vec::new())],
                line: 2,
            },
        ]);
        assert_eq!(max_cyclomatic_complexity(&module, &functions), 2);
    }

    #[test]
    fn loop_has_a_back_edge_and_a_fallthrough_edge() {
        let cfg = build_cfg(&[IrNode::Loop {
            kind: LoopKind::While,
            condition: "keep_running".to_string(),
            body: vec![IrNode::Unresolved {
                text: "work()".to_string(),
                line: 2,
            }],
            line: 1,
        }]);
        assert_valid(&cfg);
        assert!(cfg.blocks.iter().any(|block| {
            block.edges.iter().any(|(_, edge)| matches!(edge, EdgeKind::BackEdge))
        }));
        assert!(cfg.blocks.iter().any(|block| {
            block.edges.iter().any(|(_, edge)| matches!(edge, EdgeKind::False))
        }));
        assert_eq!(cyclomatic_complexity(&cfg), 2);
    }

    #[test]
    fn do_while_executes_body_before_testing_and_back_edges_to_body() {
        let cfg = build_cfg(&[IrNode::Loop {
            kind: LoopKind::DoWhile,
            condition: "again".to_string(),
            body: vec![IrNode::Unresolved {
                text: "work()".to_string(),
                line: 2,
            }],
            line: 1,
        }]);
        assert_valid(&cfg);
        let reachable: HashSet<usize> = {
            let mut seen = HashSet::new();
            let mut pending = vec![cfg.entry.0];
            while let Some(id) = pending.pop() {
                if seen.insert(id) {
                    if let Some(block) = cfg.blocks.get(id) {
                        pending.extend(block.edges.iter().map(|(target, _)| target.0));
                    }
                }
            }
            seen
        };
        let entry_block = &cfg.blocks[cfg.entry.0];
        assert_eq!(entry_block.edges.len(), 1);
        let first_target = entry_block.edges[0].0.0;
        assert!(reachable.contains(&first_target));
        assert!(cfg.blocks.iter().any(|block| {
            block.edges.iter().any(|(_, edge)| matches!(edge, EdgeKind::BackEdge))
        }));
        assert_eq!(cyclomatic_complexity(&cfg), 2);
    }

    #[test]
    fn break_exits_the_innermost_loop() {
        let cfg = build_cfg(&[IrNode::Loop {
            kind: LoopKind::Infinite,
            condition: String::new(),
            body: vec![IrNode::Unresolved {
                text: "break;".to_string(),
                line: 2,
            }],
            line: 1,
        }]);
        assert_valid(&cfg);
        let break_block = cfg.blocks.iter().find(|block| {
            block.nodes.iter().any(|node| {
                matches!(node, IrNode::Unresolved { text, .. } if text.trim() == "break;")
            })
        }).expect("break block");
        assert!(break_block.edges.iter().any(|(target, _)| {
            cfg.blocks[target.0].edges.iter().any(|(exit, _)| *exit == cfg.normal_exit)
        }));
    }

    #[test]
    fn continue_returns_to_the_loop_header() {
        let cfg = build_cfg(&[IrNode::Loop {
            kind: LoopKind::While,
            condition: "again".to_string(),
            body: vec![IrNode::Unresolved {
                text: "continue".to_string(),
                line: 2,
            }],
            line: 1,
        }]);
        assert_valid(&cfg);
        let continue_block = cfg.blocks.iter().find(|block| {
            block.nodes.iter().any(|node| {
                matches!(node, IrNode::Unresolved { text, .. } if text.trim() == "continue")
            })
        }).expect("continue block");
        assert!(continue_block.edges.iter().any(|(_, edge)| {
            matches!(edge, EdgeKind::BackEdge)
        }));
    }

    #[test]
    fn infinite_loop_has_no_normal_fallthrough() {
        let cfg = build_cfg(&[IrNode::Loop {
            kind: LoopKind::Infinite,
            condition: String::new(),
            body: Vec::new(),
            line: 1,
        }]);
        assert_valid(&cfg);
        let mut reached = HashSet::new();
        let mut pending = vec![cfg.entry.0];
        while let Some(id) = pending.pop() {
            if !reached.insert(id) {
                continue;
            }
            if let Some(block) = cfg.blocks.get(id) {
                pending.extend(block.edges.iter().map(|(target, _)| target.0));
            }
        }
        assert!(!reached.contains(&cfg.normal_exit.0));
    }

    #[test]
    fn return_and_raise_reach_distinct_exits() {
        let normal = build_cfg(&[IrNode::Return {
            value: None,
            line: 1,
        }]);
        assert_valid(&normal);
        assert!(normal.blocks.iter().any(|block| {
            block.edges.iter().any(|(target, _)| *target == normal.normal_exit)
        }));

        let exceptional = build_cfg(&[IrNode::Raise {
            value: None,
            line: 1,
        }]);
        assert_valid(&exceptional);
        assert!(exceptional.blocks.iter().any(|block| {
            block.edges.iter().any(|(target, edge)| {
                *target == exceptional.exceptional_exit
                    && matches!(edge, EdgeKind::Exceptional)
            })
        }));
    }

    #[test]
    fn function_bodies_are_not_flattened_into_the_module_graph() {
        let nodes = vec![IrNode::Function {
            name: "work".to_string(),
            params: Vec::new(),
            body: vec![IrNode::Alloc {
                target: "file".to_string(),
                resource: ResourceKind::File,
                line: 2,
            }],
            line: 1,
        }];
        let module_cfg = build_cfg(&nodes);
        let functions = build_function_cfgs(&nodes);

        assert!(module_cfg.blocks.iter().all(|block| block.nodes.is_empty()));
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0].scope, "work@1");
        assert!(functions[0]
            .blocks
            .iter()
            .any(|block| matches!(block.nodes.first(), Some(IrNode::Alloc { .. }))));
    }

    #[test]
    fn nested_functions_receive_independent_graphs() {
        let nodes = vec![IrNode::Function {
            name: "outer".to_string(),
            params: Vec::new(),
            body: vec![IrNode::Function {
                name: "inner".to_string(),
                params: Vec::new(),
                body: Vec::new(),
                line: 2,
            }],
            line: 1,
        }];
        let functions = build_function_cfgs(&nodes);
        assert_eq!(functions.len(), 2);
        assert_eq!(functions[0].scope, "outer@1");
        assert_eq!(functions[1].scope, "outer@1::inner@2");
    }
}
