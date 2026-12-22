//! The crate's VALUE-SURFACE test suites.
//!
//! These suites exercise `compile_eval` + `test_eval`, which synthesise
//! `module Eval (entry) where entry = (expr)` — an EXPRESSION, not a program:
//! §5.1's `main :: IO t` contract never applies to that surface. They live
//! INSIDE the crate because the surface is `pub(crate)`: exposing it would put
//! a second, disagreeing entry point on the published API (measured:
//! `main = 42.0` compiles there and is rejected by `compile` +
//! `ProgramRunner`).
//!
//! Suites that run a PROGRAM stay in `tests/`, where they use the real
//! `compile` + `ProgramRunner` path.

mod common;

/// The FFI catalog module a fixture that parses its source BY HAND names.
///
/// `compile_eval` states this dependency itself (it appends `import Rill` to the
/// AST it builds, §5.1 makes `impdecls` a module field). A suite that parses a
/// fragment directly does the same thing through the same production helper
/// ([`crate::add_import`]) — there is no second way to declare an import, so
/// there is no test-only entry point that could drift from the real one.
pub(crate) const CATALOG_MODULE: &str = "Rill";

#[path = "accessor_first_class.rs"]
mod accessor_first_class;
#[path = "arg_checking.rs"]
mod arg_checking;
#[path = "arity_from_the_type.rs"]
mod arity_from_the_type;
#[path = "array_buffer.rs"]
mod array_buffer;
#[path = "array_immutable.rs"]
mod array_immutable;
#[path = "array_matrix.rs"]
mod array_matrix;
#[path = "array_storage.rs"]
mod array_storage;
#[path = "arrow.rs"]
mod arrow;
#[path = "atan2_lang_op.rs"]
mod atan2_lang_op;
#[path = "bang_patterns.rs"]
mod bang_patterns;
#[path = "binding_groups.rs"]
mod binding_groups;
#[path = "bool_data_type.rs"]
mod bool_data_type;
#[path = "bool_values.rs"]
mod bool_values;
#[path = "branching.rs"]
mod branching;
#[path = "buffer_element.rs"]
mod buffer_element;
#[path = "buffer_from_double.rs"]
mod buffer_from_double;
#[path = "buffer_pages.rs"]
mod buffer_pages;
#[path = "builtin_decls.rs"]
mod builtin_decls;
#[path = "builtin_instance_scope.rs"]
mod builtin_instance_scope;
#[path = "builtin_param_names.rs"]
mod builtin_param_names;
#[path = "builtin_params_are_real.rs"]
mod builtin_params_are_real;
#[path = "caf_free_variables.rs"]
mod caf_free_variables;
#[path = "categories.rs"]
mod categories;
#[path = "closures.rs"]
mod closures;
#[path = "collections_capacity.rs"]
mod collections_capacity;
#[path = "collections_list.rs"]
mod collections_list;
#[path = "collections_maybe_either.rs"]
mod collections_maybe_either;
#[path = "compile_errors.rs"]
mod compile_errors;
#[path = "conformance_gaps.rs"]
mod conformance_gaps;
mod conformance_open;
#[path = "constant_expression_is_a_value.rs"]
mod constant_expression_is_a_value;
#[path = "constrained_bodies.rs"]
mod constrained_bodies;
#[path = "constrained_defs.rs"]
mod constrained_defs;
#[path = "constrained_signatures.rs"]
mod constrained_signatures;
#[path = "constructors.rs"]
mod constructors;
#[path = "curried_recursion.rs"]
mod curried_recursion;
#[path = "currying_wires.rs"]
mod currying_wires;
#[path = "data_records.rs"]
mod data_records;
#[path = "data_strict_fields.rs"]
mod data_strict_fields;
#[path = "data_sums.rs"]
mod data_sums;
#[path = "defaulting_requires_numeric.rs"]
mod defaulting_requires_numeric;
#[path = "deferred_dispatch.rs"]
mod deferred_dispatch;
mod derived_list_eq;
#[path = "dictionaries.rs"]
mod dictionaries;
#[path = "ffi.rs"]
mod ffi;
#[path = "ffi_boundary.rs"]
mod ffi_boundary;
#[path = "ffi_partial_application.rs"]
mod ffi_partial_application;
#[path = "forall_monomorphism.rs"]
mod forall_monomorphism;
#[path = "forall_syntax.rs"]
mod forall_syntax;
#[path = "fractional_transformer.rs"]
mod fractional_transformer;
#[path = "func_values.rs"]
mod func_values;
#[path = "graph_compile.rs"]
mod graph_compile;
#[path = "haskell2010_syntax_gaps.rs"]
mod haskell2010_syntax_gaps;
#[path = "head_arg_dispatch.rs"]
mod head_arg_dispatch;
#[path = "hkt_typeclass.rs"]
mod hkt_typeclass;
#[path = "hof.rs"]
mod hof;
#[path = "instance_head_haskell2010.rs"]
mod instance_head_haskell2010;
#[path = "instance_selection.rs"]
mod instance_selection;
#[path = "integer_constructors.rs"]
mod integer_constructors;
#[path = "integration.rs"]
mod integration;
#[path = "io_is_a_region.rs"]
mod io_is_a_region;
#[path = "io_types.rs"]
mod io_types;
#[path = "ix.rs"]
mod ix;
#[path = "ix_nested_bounds.rs"]
mod ix_nested_bounds;
#[path = "kinds.rs"]
mod kinds;
#[path = "klass_variable_kinds.rs"]
mod klass_variable_kinds;
#[path = "lazy_mode.rs"]
mod lazy_mode;
#[path = "linear_lambda.rs"]
mod linear_lambda;
#[path = "local_recursion_rejected.rs"]
mod local_recursion_rejected;
#[path = "main_cells.rs"]
mod main_cells;
#[path = "match_patterns.rs"]
mod match_patterns;
#[path = "module_names.rs"]
mod module_names;
#[path = "module_surface.rs"]
mod module_surface;
mod nested_instances_complete;
#[path = "numeric_kernels.rs"]
mod numeric_kernels;
#[path = "numeric_tracks.rs"]
mod numeric_tracks;
#[path = "od106_show_list.rs"]
mod od106_show_list;
#[path = "od68_derived_context.rs"]
mod od68_derived_context;
#[path = "od77_frame_buffer.rs"]
mod od77_frame_buffer;
#[path = "od_syntax_and_dispatch.rs"]
mod od_syntax_and_dispatch;
#[path = "one_result_one_arity.rs"]
mod one_result_one_arity;
#[path = "operator_syntax.rs"]
mod operator_syntax;
#[path = "param_seed.rs"]
mod param_seed;
#[path = "pattern_matching_conformance.rs"]
mod pattern_matching_conformance;
mod pattern_typing;
#[path = "prelude_shadowing.rs"]
mod prelude_shadowing;
#[path = "product_pattern.rs"]
mod product_pattern;
#[path = "rank_n.rs"]
mod rank_n;
#[path = "ratio.rs"]
mod ratio;
#[path = "region_owns_its_state.rs"]
mod region_owns_its_state;
#[path = "sig_typed_params.rs"]
mod sig_typed_params;
#[path = "signature_rigid_vars.rs"]
mod signature_rigid_vars;
#[path = "smooth.rs"]
mod smooth;
#[path = "st_array.rs"]
mod st_array;
#[path = "st_real.rs"]
mod st_real;
#[path = "state_builtins.rs"]
mod state_builtins;
#[path = "stg_machine.rs"]
mod stg_machine;
#[path = "stg_runtime.rs"]
mod stg_runtime;
#[path = "strict_policy.rs"]
mod strict_policy;
#[path = "string_escapes.rs"]
mod string_escapes;
#[path = "threads_share_only_stm.rs"]
mod threads_share_only_stm;
#[path = "thunk_shape.rs"]
mod thunk_shape;
#[path = "thunk_unify.rs"]
mod thunk_unify;
#[path = "type_annotations.rs"]
mod type_annotations;
#[path = "type_ctor_app.rs"]
mod type_ctor_app;
#[path = "type_list_syntax.rs"]
mod type_list_syntax;
#[path = "type_names.rs"]
mod type_names;
#[path = "type_newtype.rs"]
mod type_newtype;
#[path = "typeclass.rs"]
mod typeclass;
#[path = "unit_type.rs"]
mod unit_type;
#[path = "unit_value.rs"]
mod unit_value;
#[path = "variant_is_a_name.rs"]
mod variant_is_a_name;
#[path = "world_errors.rs"]
mod world_errors;
#[path = "world_seat.rs"]
mod world_seat;

#[path = "array_hash.rs"]
mod array_hash;

#[path = "unboxed_tuple_ast.rs"]
mod unboxed_tuple_ast;

#[path = "builtin_registry.rs"]
mod builtin_registry;
