pub mod cfg;
pub mod dataflow;
pub mod refgraph;
pub mod fsm;

use crate::ir::IrNode;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BbId(pub usize);

#[derive(Debug, Clone, PartialEq)]
pub enum EdgeKind {
    True,
    False,
    Unconditional,
    BackEdge,
    Exceptional,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub id: BbId,
    pub nodes: Vec<IrNode>,
    pub edges: Vec<(BbId, EdgeKind)>,
}

#[derive(Debug, Clone)]
pub struct Cfg {
    /// Human-readable identity of the module, function, or closure scope.
    pub scope: String,
    pub blocks: Vec<Block>,
    pub entry: BbId,
    pub normal_exit: BbId,
    pub exceptional_exit: BbId,
}

pub struct Graphs {
    /// CFG for statements evaluated at module initialization time.
    pub cfg: Cfg,
    /// Independent CFG for each discovered function and closure.
    pub function_cfgs: Vec<Cfg>,
    pub def_use: dataflow::DefUse,
    pub ref_graph: refgraph::RefGraph,
}
