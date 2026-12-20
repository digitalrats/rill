//! Translation from the value-track `Ir` into the unified STG core program.
//!
//! Every statement becomes one [`crate::backend::stg::ir::StgStmt`]; every
//! constructor, closure and primitive becomes a [`FuncDef`] in the program's
//! single function table, deduplicated by `(name, kind, arity)` so calls share
//! one entry. `CoreProgram::from_ir` is pure and deterministic.

use crate::backend::stg::ir::{
    CoreBlock, CoreBody, CoreDecl, CoreFragment, CoreProgram, CtorKind, FuncDef, FuncId, FuncKind,
    FuncTable, Prim, StgOp, StgStmt,
};
use crate::ir::{Atom, FragmentBody, FragmentIr, Ir, Op, Rhs, Stmt, ValueBlock};

/// Interns function-table entries.
///
/// A linear scan over the (modest) function table keeps `Prim`/`FuncKind`
/// free of `Hash` bounds — in particular `Prim::BufferConst(f64)` cannot be
/// hashed by `Hash` and is compared structurally instead.
struct FuncInterner {
    funcs: Vec<FuncDef>,
}

impl FuncInterner {
    fn new() -> Self {
        Self { funcs: Vec::new() }
    }

    fn intern(&mut self, name: String, kind: FuncKind, arity: usize) -> FuncId {
        if let Some(id) = self
            .funcs
            .iter()
            .position(|f| f.name == name && f.arity == arity && f.kind == kind)
        {
            return FuncId(id as u32);
        }
        let id = FuncId(self.funcs.len() as u32);
        self.funcs.push(FuncDef { name, arity, kind });
        id
    }

    /// Intern a symbol-keyed builtin entry (a `ValueBuiltinOp`/`ValueEffectOp`
    /// translated through `Prim::symbol`).
    fn prim(&mut self, prim: Prim) -> FuncId {
        let name = prim.symbol();
        let arity = prim.arity();
        self.intern(name.clone(), FuncKind::Builtin { symbol: name }, arity)
    }

    /// Intern a payload-carrying representation operation (`Compare`,
    /// literals, buffer kernels, …) under the bridge `FuncKind::Prim`.
    fn op(&mut self, prim: Prim) -> FuncId {
        let name = prim.symbol();
        let arity = prim.arity();
        self.intern(name, FuncKind::Prim(prim), arity)
    }

    /// Intern a builtin entry by its SYMBOL, reading arity from the registry.
    fn builtin(&mut self, symbol: String) -> FuncId {
        let arity = crate::backend::registry::meta(&symbol).map_or(0, |m| m.arity);
        self.intern(symbol.clone(), FuncKind::Builtin { symbol }, arity)
    }
}

/// Translate one fragment body (block graph or primitive body).
fn translate_fragment(frag: &FragmentIr, ir: &Ir, interner: &mut FuncInterner) -> CoreFragment {
    let body = match &frag.body {
        FragmentBody::Blocks {
            value_blocks,
            entry,
        } => CoreBody::Blocks {
            blocks: value_blocks
                .iter()
                .map(|b| translate_block(b, ir, interner))
                .collect(),
            entry: *entry,
        },
        FragmentBody::Builtin { op, arity } => CoreBody::Builtin {
            symbol: Prim::from_builtin(*op).symbol(),
            arity: *arity,
        },
    };
    CoreFragment {
        body,
        num_value_regs: frag.num_value_regs,
        num_capture_cells: frag.num_capture_cells,
    }
}

fn translate_block(block: &ValueBlock, ir: &Ir, interner: &mut FuncInterner) -> CoreBlock {
    let stmts = block
        .instrs
        .iter()
        .map(|s| translate_stmt(s, ir, interner))
        .collect();
    CoreBlock {
        stmts,
        term: block.term.clone(),
    }
}

fn translate_stmt(stmt: &Stmt, ir: &Ir, interner: &mut FuncInterner) -> StgStmt {
    let Stmt::Let { dst, rhs } = stmt;
    match rhs {
        Rhs::Atom(atom) => StgStmt {
            dst: *dst,
            op: StgOp::Copy,
            args: vec![atom.clone()],
        },
        Rhs::Con { tag, fields } => {
            let func = interner.intern(
                format!("__ctor#{tag}"),
                FuncKind::Ctor(CtorKind::Sum(*tag)),
                fields.len(),
            );
            StgStmt {
                dst: *dst,
                op: StgOp::Call(func),
                args: fields.clone(),
            }
        }
        Rhs::Closure {
            fragment,
            captures,
            lazy,
        } => {
            let func = interner.intern(
                format!("fragment#{fragment}"),
                FuncKind::Closure {
                    fragment: *fragment,
                    lazy: *lazy,
                },
                captures.len(),
            );
            StgStmt {
                dst: *dst,
                op: StgOp::Call(func),
                args: captures.clone(),
            }
        }
        Rhs::Prim { op, args } => translate_prim_stmt(*dst, op, args, ir, interner),
    }
}

fn translate_prim_stmt(
    dst: Option<usize>,
    op: &Op,
    args: &[Atom],
    ir: &Ir,
    interner: &mut FuncInterner,
) -> StgStmt {
    use crate::arena::PrimOp;
    let (op, args) = match op {
        Op::Apply { lazy } => (StgOp::Apply { lazy: *lazy }, args.to_vec()),
        Op::Move => (StgOp::Move, args.to_vec()),
        Op::Drop => (StgOp::Drop, args.to_vec()),
        Op::Project(field) => (StgOp::Project(*field as u32), args.to_vec()),
        Op::UpdateField { field } => (StgOp::UpdateField(*field as u32), args.to_vec()),
        Op::Unwrap => (StgOp::Unwrap, args.to_vec()),
        Op::BindCell => (StgOp::BindCell, args.to_vec()),
        Op::ReadCell(cell) => (StgOp::ReadCell(*cell as u32), args.to_vec()),
        Op::WriteCell { cell } => {
            let mut a = args.to_vec();
            a.push(Atom::Reg(*cell));
            (StgOp::WriteCell, a)
        }
        Op::Demand => (StgOp::Force, args.to_vec()),
        Op::Nil => {
            let func = interner.intern("[]".to_string(), FuncKind::Ctor(CtorKind::Nil), 0);
            (StgOp::Call(func), args.to_vec())
        }
        Op::Builtin(bop) => {
            let func = interner.prim(Prim::from_builtin(*bop));
            (StgOp::Call(func), args.to_vec())
        }
        Op::Effect(eop) => {
            let func = interner.prim(Prim::from_effect(*eop));
            (StgOp::Call(func), args.to_vec())
        }
        Op::Compare(cmp) => {
            let func = interner.op(Prim::Compare(*cmp));
            (StgOp::Call(func), args.to_vec())
        }
        Op::Fault => {
            let func = interner.op(Prim::Fault);
            (StgOp::Call(func), args.to_vec())
        }
        Op::SetError => {
            let func = interner.op(Prim::SetError);
            (StgOp::Call(func), args.to_vec())
        }
        Op::ArrayHoleFault => {
            let func = interner.op(Prim::ArrayHoleFault);
            (StgOp::Call(func), args.to_vec())
        }
        Op::StringLit(text) => {
            let func = interner.op(Prim::StringLit(text.clone()));
            (StgOp::Call(func), args.to_vec())
        }
        Op::IntegerLit(v) => {
            let func = interner.op(Prim::IntegerLit(v.clone()));
            (StgOp::Call(func), args.to_vec())
        }
        Op::Opaque(id) => {
            let func = interner.op(Prim::Opaque(*id));
            (StgOp::Call(func), args.to_vec())
        }
        Op::BufferConst(v) => {
            let func = interner.op(Prim::BufferConst(*v));
            (StgOp::Call(func), args.to_vec())
        }
        Op::BufferUn(u) => {
            let func = interner.op(Prim::BufferUn(*u));
            (StgOp::Call(func), args.to_vec())
        }
        Op::BufferBin(b) => {
            let func = interner.op(Prim::BufferBin(*b));
            (StgOp::Call(func), args.to_vec())
        }
        Op::BufferFill => {
            let func = interner.op(Prim::BufferFill);
            (StgOp::Call(func), args.to_vec())
        }
        Op::BufferScan => {
            let func = interner.op(Prim::BufferScan);
            (StgOp::Call(func), args.to_vec())
        }
        Op::CreateBuiltin(i) => {
            let func = interner.op(Prim::CreateBuiltin(*i));
            (StgOp::Call(func), args.to_vec())
        }
        Op::ReadParam(i) => {
            let func = interner.op(Prim::ReadParam(*i));
            (StgOp::Call(func), args.to_vec())
        }
        Op::CallForeign => {
            let func = interner.op(Prim::CallForeign);
            (StgOp::Call(func), args.to_vec())
        }
        Op::CreateBuiltinCallable(PrimOp::Value(vbo)) => {
            let func = interner.prim(Prim::from_builtin(*vbo));
            (StgOp::Call(func), args.to_vec())
        }
        Op::CreateBuiltinCallable(PrimOp::Effect(eop)) => {
            let func = interner.prim(Prim::from_effect(*eop));
            (StgOp::Call(func), args.to_vec())
        }
        Op::BuiltinValue(id) => {
            let symbol = ir
                .builtin_table
                .get(*id as usize)
                .map(|b| b.symbol.clone())
                .unwrap_or_default();
            let func = interner.builtin(symbol);
            (StgOp::Call(func), args.to_vec())
        }
        Op::CreateBuiltinCallable(PrimOp::Builtin { id, .. }) => {
            let symbol = ir
                .builtin_table
                .get(*id as usize)
                .map(|b| b.symbol.clone())
                .unwrap_or_default();
            let func = interner.builtin(symbol);
            (StgOp::Call(func), args.to_vec())
        }
    };
    StgStmt { dst, op, args }
}

impl CoreProgram {
    /// Translate a value-track IR into the unified core program.
    pub(crate) fn from_ir(ir: &Ir) -> CoreProgram {
        let mut interner = FuncInterner::new();
        let fragments: Vec<CoreFragment> = ir
            .fragments
            .iter()
            .map(|f| translate_fragment(f, ir, &mut interner))
            .collect();
        let decls: Vec<CoreDecl> = ir
            .decls
            .iter()
            .map(|d| CoreDecl {
                name: d.name.clone(),
                fragment: d
                    .fragment
                    .as_ref()
                    .map(|f| translate_fragment(f, ir, &mut interner)),
            })
            .collect();
        CoreProgram {
            funcs: FuncTable {
                funcs: interner.funcs,
            },
            decls,
            fragments,
            array_hole_frag: ir.array_hole_frag,
            suspends_calls: ir.suspends_calls(),
            param_names: ir.params.iter().map(|p| p.name.clone()).collect(),
        }
    }
}

#[cfg(test)]
mod translate_tests {
    use super::*;

    #[test]
    fn translate_lowers_atom_con_closure_and_apply() {
        let ir = crate::compile_eval::<f32, 256>(
            "double = \\x -> x * 2.0",
            "double (1.0 + 2.0)",
            crate::Mode::Complete,
        )
        .expect("compile test IR");
        let prog = CoreProgram::from_ir(&ir);
        let body = prog.decl("entry").unwrap().fragment.as_ref().unwrap();
        let blocks = match &body.body {
            CoreBody::Blocks { blocks, .. } => blocks,
            _ => panic!("expected blocks"),
        };
        let ops: Vec<&StgOp> = blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .map(|s| &s.op)
            .collect();
        assert!(
            ops.iter().any(|o| matches!(o, StgOp::Copy)),
            "atom lowering must produce Copy, got {ops:?}"
        );
        assert!(
            ops.iter().any(|o| matches!(
                o,
                StgOp::Call(f)
                    if matches!(
                        prog.func(*f).map(|d| &d.kind),
                        Some(FuncKind::Ctor(CtorKind::Sum(_)))
                    )
            )),
            "con lowering must produce Call(Ctor(Sum)), got {ops:?}"
        );
        assert!(
            ops.iter().any(|o| matches!(o, StgOp::Apply { .. })),
            "application lowering must produce Apply, got {ops:?}"
        );
        // A closure call must exist (the expression has functions).
        assert!(
            prog.funcs
                .funcs
                .iter()
                .any(|d| matches!(d.kind, FuncKind::Closure { .. })),
            "closure entries must be interned"
        );
    }

    #[test]
    fn translate_deduplicates_function_entries() {
        let ir = crate::compile_eval::<f32, 256>(
            "double = \\x -> x * 2.0",
            "double (1.0 + 2.0)",
            crate::Mode::Complete,
        )
        .expect("compile test IR");
        let prog = CoreProgram::from_ir(&ir);
        for (i, f) in prog.funcs.funcs.iter().enumerate() {
            for g in &prog.funcs.funcs[i + 1..] {
                assert!(
                    !(f.name == g.name && f.kind == g.kind && f.arity == g.arity),
                    "duplicate function entry: {f:?}"
                );
            }
        }
    }
}
