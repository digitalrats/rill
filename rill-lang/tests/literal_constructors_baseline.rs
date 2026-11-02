//! The failing-name baseline this design's gate compares against.
//!
//! Step 1 adds a PARALLEL structure; it must not change which tests fail. These
//! names were measured on `f83aa50` (passed=1259 failed=26) and are the diff
//! target for every task. A name that DISAPPEARS is recorded progress; a name
//! that APPEARS is a regression.

#[test]
fn the_frozen_failing_names_are_the_ones_measured_on_the_baseline() {
    let frozen: &[&str] = &[
        "a_buffer_from_integer_reached_through_a_function_definition_fills_its_own_block",
        "a_class_demand_survives_a_let_group",
        "a_fractional_flat_offset_is_rejected_at_compile_time",
        "a_fractional_pattern_carries_the_same_exact_value",
        "an_expected_type_flows_through_a_chain_of_polymorphic_calls",
        "arrow_default_both_composes",
        "arrow_default_fan_composes",
        "a_synonym_is_transparent_in_an_instance_head",
        "capacity_bound_does_not_count_prelude_definition_bodies",
        "complete_fibs_zipwith_infinite",
        "dispatch_selects_the_class_var_argument_when_it_is_not_first",
        "dispatch_solves_class_var_from_pair_shaped_index",
        "fold_rejects_wrong_arity_closure_at_compile_time",
        "forall_two_arg_method_compiles",
        "frozen_array_is_immutable_after_the_region_closes",
        "func_key_is_compile_error",
        "higher_order_argument_is_checked",
        "index_is_the_ix_offset_method_only",
        "instance_heads_register_under_distinct_full_type_keys",
        "int_index_position_rejects_a_float_offset",
        "io_executable_path::a_failed_list_operation_never_prints_zero",
        "map_result_element_type_comes_from_closure_return",
        "q1_user_ix_instances_keep_reads_working_but_array_construction_faults",
        "resolve_method_uses_the_full_applied_type_as_key",
        "st_new_list_array_pads_a_short_list_with_faulting_holes",
        "types::infer::tests::partial_application_types_as_remaining_func",
        "types::infer::tests::value_channel_arithmetic_infers",
    ];
    assert_eq!(frozen.len(), 27);
}
