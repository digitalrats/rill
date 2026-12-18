//! `TestRunner` — the value-surface form outside `ProgramRunner`.
//!
//! A `TestRunner` owns a translated core program and its execution context
//! (`Vm`: heap + machine + external world). Running an expression evaluates a
//! named binding, keeps the heap alive afterwards, and exposes the result as an
//! `ArenaRef` plus a materialization operation for ANY live arena ref.

use rill_core::math::Transcendental;

use crate::arena::{Arena, ArenaRef, Value};
use crate::backend::stg::ir::CoreProgram;
use crate::backend::stg::machine;
use crate::backend::stg::materialize::{materialize, MaterializedValue};
use crate::error::CompileError;
use crate::ir::{Fault, Ir};
use crate::program::WorldConfig;
use crate::vm::Vm;

/// Test execution form: keeps the heap alive after evaluation.
#[cfg(any(test, feature = "test-support"))]
pub(crate) struct TestRunner<T: Transcendental, const BUF: usize> {
    prog: CoreProgram,
    vm: Vm<T, BUF>,
    result: Option<ArenaRef>,
}

#[cfg(any(test, feature = "test-support"))]
impl<T: Transcendental, const BUF: usize> TestRunner<T, BUF> {
    /// Build a runner from a compiled IR and a world configuration.
    pub(crate) fn new(ir: &Ir, config: WorldConfig<T>) -> Result<Self, CompileError> {
        let mut vm = Vm::<T, BUF>::new(config);
        vm.seat(ir)?;
        Ok(Self {
            prog: CoreProgram::from_ir(ir),
            vm,
            result: None,
        })
    }

    /// Compile a value expression and build a runner for it.
    pub(crate) fn from_source(
        decls: &str,
        expr: &str,
        mode: crate::mode::Mode,
        config: WorldConfig<T>,
    ) -> Result<Self, CompileError> {
        let ir = crate::compile_eval::<T, BUF>(decls, expr, mode)?;
        Self::new(&ir, config)
    }

    /// Evaluate the named binding, keeping the heap alive and recording the
    /// result ref.
    pub(crate) fn eval(&mut self, name: &str) -> Result<ArenaRef, Fault> {
        let r = machine::eval_program(&self.prog, &mut self.vm, name)?;
        if let Some(old) = self.result.take() {
            self.vm.heap.arena.drop_ref(old);
        }
        self.result = Some(r);
        Ok(r)
    }

    /// The most recent evaluation's result.
    pub(crate) fn result(&self) -> Option<ArenaRef> {
        self.result
    }

    /// Materialize any live arena ref into an owned value.
    pub(crate) fn materialize(&mut self, r: ArenaRef) -> Result<MaterializedValue<T>, Fault> {
        materialize(&self.prog, &mut self.vm, r)
    }

    /// Access to the live value arena.
    pub(crate) fn arena(&self) -> &Arena<Value<T>> {
        self.vm.arena()
    }

    /// Access to the execution context.
    pub(crate) fn vm(&self) -> &Vm<T, BUF> {
        &self.vm
    }

    /// Mutable access to the execution context (parameters, seeding).
    pub(crate) fn vm_mut(&mut self) -> &mut Vm<T, BUF> {
        &mut self.vm
    }
}
